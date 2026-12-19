use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::*;
use crate::pipeline::REV_I16;
use crate::tile::Tile;
use fearless_simd::Level as Isa;

/// Sample `x` of line `y` of source `c`.
fn sample(c: usize, y: u32, x: usize) -> i16 {
    (y as i16)
        .wrapping_mul(31)
        .wrapping_add(x as i16)
        .wrapping_add(c as i16 * 1000)
}

/// A source of lines `width` samples wide that warns as it gives some
/// lines, fails at one, or panics at one, where it is held until let go.
struct Fake {
    c: usize,
    line: Vec<i16>,
    /// The line it is asked for next: a chain's are asked for in order.
    next: u32,
    warns: Vec<(u32, Warning)>,
    fails: Option<(u32, Error)>,
    panics: Option<u32>,
    /// Holds it at the line it panics at until the sender is dropped.
    held: Option<mpsc::Receiver<()>>,
}

impl Fake {
    fn new(c: usize, first: u32, width: usize) -> Self {
        Self {
            c,
            line: vec![0; width],
            next: first,
            warns: Vec::new(),
            fails: None,
            panics: None,
            held: None,
        }
    }
}

impl Source<i16> for Fake {
    fn line(&mut self, y: u32, _: &Ops<i16>, ctx: &mut Ctx<'_>) -> Result<&[i16], Error> {
        assert_eq!(
            y, self.next,
            "source {} asked for its lines in order",
            self.c
        );
        self.next += 1;
        if self.panics == Some(y)
            && let Some(held) = &self.held
        {
            // Nothing is sent: it ends when the sender is dropped.
            let _ = held.recv();
        }
        assert_ne!(self.panics, Some(y), "the source panics at line {y}");
        for (at, warning) in &self.warns {
            if *at == y {
                ctx.w.push(warning.clone())?;
            }
        }
        if let Some((at, e)) = &self.fails
            && *at == y
        {
            return Err(e.clone());
        }
        for (x, v) in self.line.iter_mut().enumerate() {
            *v = sample(self.c, y, x);
        }
        Ok(&self.line)
    }
}

/// How the batches of a run are filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Helpers {
    /// By the output thread alone: no helper comes.
    None,
    /// By helpers run before the output thread, as far as the pipes have
    /// room, and by the output thread from there.
    Before,
    /// By helpers on threads of their own, beside the output thread.
    Beside,
}

/// Runs `f` with what a thread synthesising lines works with, in `mode`,
/// giving what it gives and the warnings it recorded.
fn with_ctx<R>(
    ahead: &Ahead,
    tile: &Tile,
    mode: Mode,
    f: impl FnOnce(&mut Ctx<'_>) -> R,
) -> (R, Vec<Warning>) {
    let mut t1 = tier1::Decoder::default();
    let mut gather = Vec::new();
    let mut w = Warnings::new(mode);
    let r = f(&mut Ctx {
        data: &[],
        tile,
        tile_index: 0,
        t1: &mut t1,
        gather: &mut gather,
        w: &mut w,
        layers: u16::MAX,
        cancel: None,
        level: Isa::new(),
        ahead: Some(ahead),
        band: 0,
        rows: crate::rows::RowTap::NONE,
    });
    (r, w.into_vec())
}

/// A helper's work at `pipe`, with a decoder of its own.
fn help(pipe: &Pipe<i16>, source: &Mutex<Fake>, ahead: &Ahead, tile: &Tile, mode: Mode) {
    let shared = Shared {
        input: Input {
            data: &[],
            tile,
            layers: u16::MAX,
            strict: mode == Mode::Strict,
        },
        cancel: None,
        level: Isa::new(),
        rows: crate::rows::RowTap::NONE,
    };
    let mut t1 = tier1::Decoder::default();
    let mut gather = Vec::new();
    let mut crew = Crew {
        ahead,
        shared: &shared,
        tile_index: 0,
        t1: &mut t1,
        gather: &mut gather,
        band: 0,
    };
    pipe.help(source, &REV_I16, &mut crew);
}

/// What a run over sources gives: every line of each, a line of each in
/// turn, as far as it got; how it ended; and the warnings it recorded.
type Outcome = (Vec<Vec<i16>>, Result<(), Error>, Vec<Warning>);

/// The sources' lines taken straight from them, as a decode on one thread
/// takes a chain's.
fn alone(mut sources: Vec<Fake>, lines: Range<u32>, mode: Mode) -> Outcome {
    let (ahead, tile) = (Ahead::default(), Tile::default());
    let mut got = Vec::new();
    let (r, warnings) = with_ctx(&ahead, &tile, mode, |ctx| {
        for y in lines {
            for source in &mut sources {
                got.push(source.line(y, &REV_I16, ctx)?.to_vec());
            }
        }
        Ok(())
    });
    (got, r, warnings)
}

/// The pipes of a run, opened as its output thread starts; dropped, it
/// ends them, as a decode's output job does however it ends, so that no
/// helper waits on at one.
struct Closing<'a>(&'a [Pipe<i16>]);

impl<'a> Closing<'a> {
    fn open(pipes: &'a [Pipe<i16>]) -> Self {
        pipes.iter().for_each(Pipe::open);
        Self(pipes)
    }
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.iter().for_each(Pipe::close);
    }
}

/// How long a test gives a thread of a run to end.
const PATIENCE: Duration = Duration::from_secs(10);

/// A run's pipes, their sources and what its threads work with, for
/// threads of no scope to share.
struct Run {
    ahead: Ahead,
    tile: Tile,
    pipes: Vec<Pipe<i16>>,
    sources: Vec<Mutex<Fake>>,
}

/// The sources' lines taken through a pipe each.
///
/// The output side and the helpers run on threads of no scope, and the
/// test's own thread only waits for them, never for longer than
/// [`PATIENCE`]: a run in which a thread waits on, for a wake-up that never
/// comes, say, fails with what was waited for and leaves that thread
/// behind, where a scope, or the test's thread at the pipe itself, would
/// wait with it for good.
fn piped(sources: Vec<Fake>, lines: Range<u32>, mode: Mode, helpers: Helpers) -> Outcome {
    let width = sources[0].line.len();
    let mut pipes: Vec<Pipe<i16>> = sources.iter().map(|_| Pipe::default()).collect();
    let mut taps: Vec<Tap<i16>> = sources.iter().map(|_| Tap::default()).collect();
    for (pipe, tap) in pipes.iter_mut().zip(&mut taps) {
        pipe.lay(tap, lines.clone(), width).unwrap();
    }
    let run = Arc::new(Run {
        ahead: Ahead::default(),
        tile: Tile::default(),
        pipes,
        sources: sources.into_iter().map(Mutex::new).collect(),
    });
    let (give, outcome) = mpsc::channel();
    let (began, beside) = mpsc::channel();
    let output = apart({
        let run = Arc::clone(&run);
        move || {
            if helpers == Helpers::Before {
                for (pipe, source) in run.pipes.iter().zip(&run.sources) {
                    help(pipe, source, &run.ahead, &run.tile, mode);
                }
            }
            // Dropped as the output ends, by a panic too, as a decode's
            // are: the helpers then return.
            let _running = run.ahead.start();
            let _closing = Closing::open(&run.pipes);
            if helpers == Helpers::Beside {
                for i in 0..run.pipes.len() {
                    let run = Arc::clone(&run);
                    let helper = apart(move || {
                        help(&run.pipes[i], &run.sources[i], &run.ahead, &run.tile, mode);
                    });
                    let _ = began.send(helper);
                }
            }
            let mut got = Vec::new();
            let (r, warnings) = with_ctx(&run.ahead, &run.tile, mode, |ctx| {
                for y in lines {
                    let pipes = run.pipes.iter().zip(&run.sources);
                    for (tap, (pipe, source)) in taps.iter_mut().zip(pipes) {
                        got.push(tap.line(pipe, source, &REV_I16, y, ctx)?.to_vec());
                    }
                }
                Ok(())
            });
            let _ = give.send((got, r, warnings));
        }
    });
    let what = format!("{mode:?}, {helpers:?}");
    let unwound = output.recv_timeout(PATIENCE).unwrap_or_else(|_| {
        panic!("the output thread waited on for a line no thread gave: {what}")
    });
    assert!(!unwound, "the output thread panicked: {what}");
    // The output thread has ended, and with it the sender of its helpers.
    for helper in beside.try_iter() {
        let unwound = helper
            .recv_timeout(PATIENCE)
            .unwrap_or_else(|_| panic!("a helper waited on after the run ended: {what}"));
        assert!(!unwound, "a helper panicked: {what}");
    }
    outcome
        .try_recv()
        .expect("an output thread that returns gives its outcome")
}

const EVERY: [Helpers; 3] = [Helpers::None, Helpers::Before, Helpers::Beside];

/// A pipe gives its chain's lines, each once and in order, whoever fills
/// its batches: lines of one sample and of more than a batch holds, one
/// line and more lines than the pipe has batches for.
#[test]
fn a_pipe_gives_its_chains_lines_whoever_fills_its_batches() {
    for (first, count, width) in [
        (0, 1, 1),
        (3, 5, 7),
        (0, 64, 600),
        (17, 200, 600),
        (0, 700, 3),
        (2, 6, 40_000),
    ] {
        let lines = first..first + count;
        for comps in [1, 3] {
            let sources = || (0..comps).map(|c| Fake::new(c, first, width)).collect();
            let want = alone(sources(), lines.clone(), Mode::Lenient);
            assert_eq!(want.0.len(), count as usize * comps);
            for (i, line) in want.0.iter().enumerate() {
                let (c, y) = (i % comps, first + (i / comps) as u32);
                assert!(line.iter().enumerate().all(|(x, &v)| v == sample(c, y, x)));
            }
            for helpers in EVERY {
                let got = piped(sources(), lines.clone(), Mode::Lenient, helpers);
                assert!(got == want, "{count} lines of {width}, {helpers:?}");
            }
        }
    }
}

/// Warnings met in synthesising batches ahead are recorded in the order a
/// decode on one thread meets them, a line of each component in turn; in
/// strict mode the decode fails with the first of them; and an error ends
/// it at its line, with every line before it given.
#[test]
fn warnings_and_errors_are_those_of_one_thread() {
    let marker = |tile| Warning::MarkerInCodeBlock { tile };
    let passes = |tile| Warning::TooManyPasses { tile };
    // Batches of 54 lines: warnings in a later batch of one component
    // come before those of an earlier line of another's later batch.
    let (lines, width) = (0..200u32, 600);
    let sources = |fails: Option<(usize, u32)>| -> Vec<Fake> {
        let mut all: Vec<Fake> = (0..3).map(|c| Fake::new(c, 0, width)).collect();
        all[0].warns = vec![(60, marker(1)), (10, passes(2)), (150, marker(5))];
        all[1].warns = vec![(10, marker(3)), (59, marker(1)), (10, passes(2))];
        all[2].warns = vec![(9, passes(4)), (199, marker(6)), (60, passes(7))];
        if let Some((c, y)) = fails {
            all[c].fails = Some((y, Error::OutOfMemory));
        }
        all
    };
    for mode in [Mode::Lenient, Mode::Strict] {
        for fails in [
            None,
            Some((1, 0)),
            Some((2, 57)),
            Some((0, 108)),
            Some((2, 199)),
        ] {
            let want = alone(sources(fails), lines.clone(), mode);
            match (mode, fails) {
                // The first line fails before any warns.
                (Mode::Strict, Some((_, 0))) | (Mode::Lenient, Some(_)) => {
                    assert_eq!(want.1, Err(Error::OutOfMemory));
                }
                (Mode::Strict, _) => assert_eq!(want.1, Err(Error::Strict(passes(4)))),
                (Mode::Lenient, None) => {
                    let order = [
                        passes(4),
                        passes(2),
                        marker(3),
                        marker(1),
                        passes(7),
                        marker(5),
                        marker(6),
                    ];
                    assert_eq!(want.2, order);
                }
            }
            for helpers in EVERY {
                let got = piped(sources(fails), lines.clone(), mode, helpers);
                assert!(got == want, "{mode:?}, failing at {fails:?}, {helpers:?}");
            }
        }
    }
}

/// Returns once `ready` holds of the pipe's state, failing where it has not
/// come to within ten seconds.
fn until(pipe: &Pipe<i16>, what: &str, ready: impl Fn(&State<i16>) -> bool) {
    let start = Instant::now();
    while !ready(&lock(&pipe.state)) {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::yield_now();
    }
}

/// A pipe, its source and what the threads at it work with, for threads
/// of no scope to share.
struct Rig {
    ahead: Ahead,
    tile: Tile,
    pipe: Pipe<i16>,
    source: Mutex<Fake>,
}

impl Rig {
    /// A pipe laid out for 1000 lines of `fake`, 600 samples wide, and
    /// its tap.
    fn new(fake: Fake) -> (Arc<Self>, Tap<i16>) {
        let (mut pipe, mut tap) = (Pipe::default(), Tap::default());
        pipe.lay(&mut tap, 0..1000, 600).unwrap();
        let rig = Self {
            ahead: Ahead::default(),
            tile: Tile::default(),
            pipe,
            source: Mutex::new(fake),
        };
        (Arc::new(rig), tap)
    }
}

/// Runs `f` on a thread of its own, which says as it ends whether it
/// unwound. The thread is no scope's, so that a test that finds it
/// waiting on fails and leaves it, where a scope would wait with it for
/// good.
fn apart(f: impl FnOnce() + Send + 'static) -> mpsc::Receiver<bool> {
    let (done, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = done.send(r.is_err());
    });
    ended
}

/// A helper run before the output thread fills the batches the pipe has
/// room for and returns, rather than wait for room no thread is there to
/// make: an executor that runs its jobs in turn then comes to the output.
#[test]
fn a_helper_before_the_output_fills_what_there_is_room_for() {
    let (ahead, tile) = (Ahead::default(), Tile::default());
    let (mut pipe, mut tap) = (Pipe::default(), Tap::default());
    pipe.lay(&mut tap, 0..1000, 600).unwrap();
    let source = Mutex::new(Fake::new(0, 0, 600));
    help(&pipe, &source, &ahead, &tile, Mode::Lenient);
    let state = lock(&pipe.state);
    assert_eq!(state.filled.len(), RING);
    assert_eq!(state.next, RING as u32 * state.per);
    assert!(!state.helper && !state.filling);
}

/// A helper run while another band's output thread runs, its own pipe's
/// not yet started, fills the batches the pipe has room for and returns,
/// rather than wait for room only its own output makes: that output may
/// be waiting on the helper's thread, behind it, for an executor that
/// runs a group's jobs in turn on one thread. A helper once waited here
/// while any band's output ran, and such a decode never returned.
#[test]
fn a_helper_whose_output_has_not_started_returns_while_another_band_runs() {
    let (rig, _tap) = Rig::new(Fake::new(0, 0, 600));
    // The other band's output.
    let _running = rig.ahead.start();
    let helper = apart({
        let rig = Arc::clone(&rig);
        move || help(&rig.pipe, &rig.source, &rig.ahead, &rig.tile, Mode::Lenient)
    });
    let unwound = helper
        .recv_timeout(PATIENCE)
        .expect("the helper waited for an output that had not started");
    assert!(!unwound, "the helper should return");
    let state = lock(&rig.pipe.state);
    assert_eq!(state.filled.len(), RING);
    assert!(!state.helper && !state.filling);
}

/// A helper waiting for room in a full pipe returns when the decode ends,
/// its lines never taken.
#[test]
fn a_helper_waiting_for_room_returns_when_the_pipe_closes() {
    let (rig, _tap) = Rig::new(Fake::new(0, 0, 600));
    let running = rig.ahead.start();
    rig.pipe.open();
    let helper = apart({
        let rig = Arc::clone(&rig);
        move || help(&rig.pipe, &rig.source, &rig.ahead, &rig.tile, Mode::Lenient)
    });
    until(&rig.pipe, "the helper never filled the pipe", |state| {
        state.filled.len() == RING && state.helper
    });
    assert!(
        helper.recv_timeout(Duration::from_millis(50)).is_err(),
        "the helper left a decode still running"
    );
    drop(running);
    rig.pipe.close();
    let unwound = helper
        .recv_timeout(Duration::from_secs(10))
        .expect("the helper waited on after the decode ended");
    assert!(!unwound, "the helper should return");
    assert!(!lock(&rig.pipe.state).helper);
}

/// A helper that panics with a batch in hand leaves the pipe broken: the
/// output thread, waiting for the batch, unwinds too rather than wait.
#[test]
fn a_helper_that_panics_unwinds_the_output_thread() {
    // The panic is in the second batch, and held back until the output
    // thread waits for that batch.
    let (go, held) = mpsc::channel();
    let mut fake = Fake::new(0, 0, 600);
    fake.panics = Some(70);
    fake.held = Some(held);
    let (rig, mut tap) = Rig::new(fake);
    let _running = rig.ahead.start();
    let helper = apart({
        let rig = Arc::clone(&rig);
        move || help(&rig.pipe, &rig.source, &rig.ahead, &rig.tile, Mode::Lenient)
    });
    // The helper is at the pipe before the output thread comes. An output
    // thread that came first would fill the batches itself and meet the
    // panic on its own thread, leaving the helper to wait for a batch no
    // thread holds, at a pipe that nothing here closes.
    until(&rig.pipe, "the helper never came", |state| state.helper);
    let output = apart({
        let rig = Arc::clone(&rig);
        move || {
            let _ = with_ctx(&rig.ahead, &rig.tile, Mode::Lenient, |ctx| {
                for y in 0..1000 {
                    tap.line(&rig.pipe, &rig.source, &REV_I16, y, ctx)?;
                }
                Ok::<(), Error>(())
            });
        }
    });
    // The helper holds the second batch, and every other is free: the
    // output thread has written the first out, handed it back, and found
    // none filled.
    until(&rig.pipe, "the output thread never came to wait", |state| {
        state.next == 2 * state.per && state.free.len() == RING - 1
    });
    // Dropped by a wait above that fails too, as it unwinds.
    drop(go);
    let panicked = helper
        .recv_timeout(Duration::from_secs(10))
        .expect("the helper never ended");
    assert!(panicked, "the helper should panic");
    let unwound = output
        .recv_timeout(Duration::from_secs(10))
        .expect("the output thread waited on for a batch no thread fills");
    assert!(unwound, "the output thread should unwind");
}

/// A pipe laid out again for lines no larger keeps its batches, those the
/// last decode left filled and at the tap among them, and allocates none.
#[test]
fn a_pipe_laid_out_again_keeps_its_batches() {
    let (ahead, tile) = (Ahead::default(), Tile::default());
    let (mut pipe, mut tap) = (Pipe::default(), Tap::default());
    let mut held = Vec::new();
    for round in 0..3 {
        pipe.lay(&mut tap, 5..300, 600).unwrap();
        let state = pipe.state.get_mut().unwrap();
        assert_eq!((state.free.len(), state.filled.len()), (RING, 0));
        let mut batches: Vec<_> = state.free.iter().map(|b| b.samples.as_ptr()).collect();
        batches.sort_unstable();
        if round > 0 {
            assert_eq!(batches, held, "round {round}");
        }
        held = batches;
        // A decode ended part way: batches filled, and one at the tap.
        let source = Mutex::new(Fake::new(0, 5, 600));
        help(&pipe, &source, &ahead, &tile, Mode::Lenient);
        let ((), _) = with_ctx(&ahead, &tile, Mode::Lenient, |ctx| {
            tap.line(&pipe, &source, &REV_I16, 5, ctx).unwrap();
        });
        assert!(tap.batch.samples.capacity() > 0);
    }
    let bytes = pipe.held_bytes(&tap);
    assert!(bytes <= pipe_bytes(600, 2), "{bytes} held");
}

/// What a decode counts for a pipe covers what the pipe holds, whatever
/// the width of its lines, and grows with the width.
#[test]
fn a_pipes_count_covers_what_it_holds() {
    let mut last = 0;
    for width in [1usize, 2, 100, 511, 512, 513, 3000, 32_768, 32_769, 70_000] {
        let (mut pipe, mut tap) = (Pipe::<i16>::default(), Tap::default());
        pipe.lay(&mut tap, 0..10, width).unwrap();
        let (held, counted) = (pipe.held_bytes(&tap), pipe_bytes(width as u64, 2));
        assert!(
            held <= counted,
            "width {width}: {held} held, {counted} counted"
        );
        assert!(counted >= last, "width {width}");
        last = counted;
    }
}
