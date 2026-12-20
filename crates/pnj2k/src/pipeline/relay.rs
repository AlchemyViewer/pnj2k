//! Hands a component's finished lines from the thread that synthesises
//! them to the thread that writes them out.
//!
//! A decode over threads runs the inverse transform of a component on a
//! job of its own, its helper, where it has the jobs. A [`Pipe`] carries
//! the chain's lines from there in batches: the helper fills a batch, a
//! few lines of the component, and leaves it in the pipe; the output
//! thread takes batches through its [`Tap`], in order, and hands each back
//! empty when it has written its lines. A pipe holds [`RING`] batches, so
//! a helper synthesises that far ahead of the output and no further.
//!
//! One thread at a time has the chain: whoever fills a batch. That is the
//! helper while it is there. Where none has come, or it has gone, the
//! output thread fills the batch it needs itself, so that a decode never
//! waits for a job its executor has not started, or runs in turn. A thread
//! with a batch to wait for decodes code-blocks meanwhile, where there are
//! any to claim.
//!
//! A decode gives the warnings and the error of a decode on one thread,
//! which takes a line of each component in turn. A batch keeps each
//! warning met in synthesising its lines with the line it was met on, and
//! the error that ended it; the output thread records and fails with them
//! as it comes to each line, in that same order.

use std::ops::Range;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::ahead::{Ahead, LOCK_BYTES, Shared};
use super::{Chain, Ctx, Input, Lane, Ops};
use crate::error::Warnings;
use crate::limits::grow_exact;
use crate::tier1;
use crate::tile::Contribution;
use crate::{Error, Mode, Warning};

/// The batches a pipe holds: one the output thread writes out, the rest
/// filled and waiting for it or being filled. A thread held up at a pipe
/// decodes a claim of code-blocks meanwhile, and the pipe is deep enough
/// that the thread at its other end has batches to take, or room to fill,
/// until it is back. With three, each end held the other up: on sixteen
/// threads a helper synthesised for under half its time.
pub(crate) const RING: usize = 8;

/// The samples of a batch, where its lines have them: lines enough to be
/// worth a hand-over, and few enough to stay in a core's cache with the
/// other components' beside them.
const BATCH_SAMPLES: usize = 1 << 15;

/// The most lines in a batch, however narrow.
const MOST_LINES: usize = 64;

/// The warnings a batch has room for before it asks for more: the kinds a
/// code-block gives.
const NOTES: usize = 4;

/// The lines in a batch of lines `width` samples wide.
fn lines_in(width: usize) -> usize {
    (BATCH_SAMPLES / width.max(1)).clamp(1, MOST_LINES)
}

/// The bytes a pipe and its tap take for a component whose lines are
/// `width` samples of `sample` bytes: its batches, their warnings, and
/// its lock and condition.
pub(crate) fn pipe_bytes(width: u64, sample: u64) -> u64 {
    // The most samples a batch of lines no wider holds: narrow lines fill
    // it with the most lines, wide ones with their one line at the least.
    let samples = if width >= (BATCH_SAMPLES / MOST_LINES) as u64 {
        width.max(BATCH_SAMPLES as u64)
    } else {
        width * MOST_LINES as u64
    };
    let batch = samples
        .saturating_mul(sample)
        .saturating_add((NOTES * size_of::<(u32, Warning)>()) as u64);
    // Room for every batch among the free and among the filled.
    let own = (size_of::<Pipe<f32>>() + size_of::<Tap<f32>>() + 2 * RING * size_of::<Batch<f32>>())
        as u64;
    batch
        .saturating_mul(RING as u64)
        .saturating_add(own + 2 * LOCK_BYTES)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a pipe carries the lines of: a chain.
pub(crate) trait Source<T> {
    /// Line `y`, as [`Chain::line`] gives it. Lines are asked for in
    /// order.
    fn line(&mut self, y: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error>;
}

impl<T: Lane> Source<T> for Chain<T> {
    fn line(&mut self, y: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        Chain::line(self, y, ops, ctx)
    }
}

#[cfg(test)]
thread_local! {
    /// The batches helpers have filled on this thread, for tests of what a
    /// decode's jobs do: a count of this thread's alone, so that no other
    /// test's decode adds to it.
    pub(crate) static HELPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Lines of a chain, synthesised ahead of their writing out.
#[derive(Debug)]
struct Batch<T> {
    /// Its first line, and the lines it holds.
    first: u32,
    lines: u32,
    /// The lines' samples, line after line.
    samples: Vec<T>,
    /// What ended it short, synthesising the line after its last.
    error: Option<Error>,
    /// Each warning met, with the line it was met on.
    notes: Vec<(u32, Warning)>,
}

impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self {
            first: 0,
            lines: 0,
            samples: Vec::new(),
            error: None,
            notes: Vec::new(),
        }
    }
}

/// What a pipe's two threads share.
#[derive(Debug)]
struct State<T> {
    /// Batches free to fill, and those filled, the oldest first.
    free: Vec<Batch<T>>,
    filled: Vec<Batch<T>>,
    /// The next line to synthesise, and the line past the chain's last.
    next: u32,
    end: u32,
    /// The samples of a line, and the lines of a batch.
    width: usize,
    per: u32,
    /// Whether a thread is filling a batch, and so has the chain.
    filling: bool,
    /// Whether a helper is there to fill the batches.
    helper: bool,
    /// Whether the output thread is at the pipe's other end ([`Pipe::open`]):
    /// a helper waits for room only while it is, not while another band's
    /// output runs and its own has not started.
    tapped: bool,
    /// Whether a batch ended in an error, after which none is filled.
    stopped: bool,
    /// Whether a helper panicked with a batch in hand.
    broken: bool,
    /// Whether the decode has ended.
    over: bool,
}

impl<T> Default for State<T> {
    fn default() -> Self {
        Self {
            free: Vec::new(),
            filled: Vec::new(),
            next: 0,
            end: 0,
            width: 0,
            per: 1,
            filling: false,
            helper: false,
            tapped: false,
            stopped: false,
            broken: false,
            over: false,
        }
    }
}

impl<T> State<T> {
    /// Takes the next batch to fill and the lines it is to hold, where the
    /// chain has lines left, no thread is filling one, and one is free.
    fn begin(&mut self) -> Option<(Batch<T>, u32)> {
        if self.filling || self.stopped || self.next >= self.end {
            return None;
        }
        let mut batch = self.free.pop()?;
        let lines = self.per.min(self.end - self.next);
        batch.first = self.next;
        batch.lines = 0;
        batch.error = None;
        batch.notes.clear();
        self.next += lines;
        self.filling = true;
        Some((batch, lines))
    }

    /// Whether a helper has anything more to do.
    fn spent(&self) -> bool {
        self.over || self.stopped || self.next >= self.end
    }
}

/// A chain's lines on their way from the thread that synthesises them.
#[derive(Debug)]
pub(crate) struct Pipe<T> {
    state: Mutex<State<T>>,
    /// Wakes whichever of the two waits: the output thread for a batch,
    /// the helper for room to fill one.
    turn: Condvar,
}

impl<T> Default for Pipe<T> {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            turn: Condvar::new(),
        }
    }
}

/// The output thread's end of a pipe: the batch it writes out.
#[derive(Debug)]
pub(crate) struct Tap<T> {
    batch: Batch<T>,
    width: usize,
}

impl<T> Default for Tap<T> {
    fn default() -> Self {
        Self {
            batch: Batch::default(),
            width: 0,
        }
    }
}

/// What a thread that fills batches decodes code-blocks with and from.
pub(crate) struct Crew<'a> {
    pub(crate) ahead: &'a Ahead,
    /// The decode's input, whose strict flag is the mode of the batches
    /// filled, and so of the code-blocks decoded to fill them.
    pub(crate) shared: &'a Shared<'a>,
    pub(crate) tile_index: u32,
    pub(crate) t1: &'a mut tier1::Decoder,
    pub(crate) gather: &'a mut Vec<Contribution>,
    /// The band of the tile's rows whose chain it fills batches from.
    pub(crate) band: u8,
}

impl Crew<'_> {
    /// Fills `batch` with `lines` lines of `chain`, `width` samples each,
    /// from its `first`: stopping short with the error that a line gives,
    /// and noting each warning with its line.
    fn fill<T: Lane, S: Source<T>>(
        &mut self,
        chain: &Mutex<S>,
        ops: &Ops<T>,
        batch: &mut Batch<T>,
        lines: u32,
        width: usize,
    ) {
        let _synthesise = crate::timing::scope(crate::timing::Stage::Wavelet);
        // Its own warnings, which the output thread records as it comes
        // to each line: in strict mode the first is the line's error. The
        // code-blocks decoded under them take their mode, which holds them
        // to what a strict decode alone looks for.
        let strict = self.shared.input.strict;
        let mut w = Warnings::new(if strict { Mode::Strict } else { Mode::Lenient });
        let mut ctx = Ctx {
            data: self.shared.input.data,
            tile: self.shared.input.tile,
            tile_index: self.tile_index,
            t1: &mut *self.t1,
            gather: &mut *self.gather,
            w: &mut w,
            layers: self.shared.input.layers,
            cancel: self.shared.cancel,
            level: self.shared.level,
            ahead: Some(self.ahead),
            band: self.band,
            rows: self.shared.rows,
        };
        let mut chain = lock(chain);
        for i in 0..lines {
            let y = batch.first + i;
            let met = ctx.w.len();
            match chain.line(y, ops, &mut ctx) {
                Ok(line) => {
                    let at = i as usize * width;
                    batch.samples[at..at + width].copy_from_slice(&line[..width]);
                }
                Err(e) => batch.error = Some(e),
            }
            // The warnings met on the line, a line that failed after them
            // too.
            for warning in ctx.w.since(met) {
                if batch.notes.try_reserve(1).is_err() {
                    batch.error = Some(Error::OutOfMemory);
                    break;
                }
                batch.notes.push((y, warning.clone()));
            }
            if batch.error.is_some() {
                return;
            }
            batch.lines = i + 1;
        }
    }
}

/// A helper at a pipe; dropped, it leaves the pipe to the output thread,
/// broken where it leaves by a panic with a batch in hand.
struct Helping<'a, T>(&'a Pipe<T>);

impl<T> Drop for Helping<'_, T> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.helper = false;
        if std::thread::panicking() {
            state.broken = true;
        }
        drop(state);
        self.0.turn.notify_all();
    }
}

impl<T: Lane> Pipe<T> {
    /// Storage retained between decodes, with the tap's.
    pub(crate) fn held_bytes(&self, tap: &Tap<T>) -> u64 {
        use crate::limits::held;
        let batch = |b: &Batch<T>| held(&b.samples) + held(&b.notes);
        let state = lock(&self.state);
        held(&state.free)
            + held(&state.filled)
            + state
                .free
                .iter()
                .chain(&state.filled)
                .map(batch)
                .sum::<u64>()
            + batch(&tap.batch)
            + 2 * LOCK_BYTES
    }

    /// Lays the pipe out for a chain's lines `lines`, `width` samples
    /// each, every batch free and with room for its lines, taking only
    /// the room that needs; `tap` is its output end.
    pub(crate) fn lay(
        &mut self,
        tap: &mut Tap<T>,
        lines: Range<u32>,
        width: usize,
    ) -> Result<(), Error> {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        state
            .free
            .try_reserve_exact(RING.saturating_sub(state.free.len()))?;
        state
            .filled
            .try_reserve_exact(RING.saturating_sub(state.filled.len()))?;
        // The batches the last decode left filled or at the tap are free
        // again; one a panic took with it is made anew.
        while let Some(batch) = state.filled.pop() {
            if state.free.len() < RING {
                state.free.push(batch);
            }
        }
        let spent = std::mem::take(&mut tap.batch);
        if state.free.len() < RING && spent.samples.capacity() > 0 {
            state.free.push(spent);
        }
        while state.free.len() < RING {
            state.free.push(Batch::default());
        }
        let per = lines_in(width);
        for batch in &mut state.free {
            grow_exact(&mut batch.samples, per * width, T::default())?;
            batch.notes.clear();
            batch.notes.try_reserve_exact(NOTES)?;
            batch.error = None;
            batch.lines = 0;
        }
        state.next = lines.start;
        state.end = lines.end.max(lines.start);
        state.width = width;
        state.per = per as u32;
        state.filling = false;
        state.helper = false;
        state.tapped = false;
        state.stopped = false;
        state.broken = false;
        state.over = false;
        tap.width = width;
        tap.batch.first = lines.start;
        Ok(())
    }

    /// Marks the output thread at the pipe's other end, as it starts, so
    /// that a helper may wait there for room until the pipe is closed.
    pub(crate) fn open(&self) {
        lock(&self.state).tapped = true;
    }

    /// Ends the pipe's decode, so that a helper waiting at it returns.
    pub(crate) fn close(&self) {
        lock(&self.state).over = true;
        self.turn.notify_all();
    }

    /// A helper's work: fills the pipe's batches from `chain` until its
    /// lines are all synthesised, the decode ends, or, the pipe's output
    /// thread not yet running, the pipe has no room. Between batches it
    /// decodes code-blocks, where the pipe is full and there are any to
    /// claim.
    pub(crate) fn help<S: Source<T>>(&self, chain: &Mutex<S>, ops: &Ops<T>, crew: &mut Crew<'_>) {
        let mut state = lock(&self.state);
        if state.helper || state.spent() {
            return;
        }
        state.helper = true;
        drop(state);
        let _helping = Helping(self);
        #[cfg(test)]
        let mut filled = false;
        loop {
            let (mut batch, lines, width) = {
                let mut state = lock(&self.state);
                loop {
                    if state.spent() {
                        return;
                    }
                    if let Some((batch, lines)) = state.begin() {
                        break (batch, lines, state.width);
                    }
                    // No room, or the output thread fills a batch itself.
                    drop(state);
                    let assisted = crew
                        .ahead
                        .assist(crew.t1, crew.gather, crew.shared, crew.band);
                    state = lock(&self.state);
                    if assisted {
                        continue;
                    }
                    if state.spent() {
                        return;
                    }
                    if !state.filling && !state.free.is_empty() {
                        continue;
                    }
                    // Nothing makes room before the pipe's output thread
                    // runs: a helper scheduled before it returns, so that
                    // an executor running jobs in turn comes to run it.
                    // Another band's output running makes no room here,
                    // and this pipe's may be waiting on this job's thread
                    // for the job to return.
                    if !state.tapped {
                        return;
                    }
                    let _waiting = crate::timing::scope(crate::timing::Stage::Other);
                    state = self
                        .turn
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            #[cfg(test)]
            if std::mem::replace(&mut filled, true) {
                crew.ahead.progressed();
            }
            crew.fill(chain, ops, &mut batch, lines, width);
            #[cfg(test)]
            HELPED.set(HELPED.get() + 1);
            let mut state = lock(&self.state);
            state.filling = false;
            state.stopped |= batch.error.is_some();
            state.filled.push(batch);
            drop(state);
            self.turn.notify_all();
        }
    }
}

impl<T: Lane> Tap<T> {
    /// Line `y` of the chain behind `pipe`, with its warnings recorded and
    /// its error given. Lines must be asked for in order, each once.
    pub(crate) fn line<'a, S: Source<T>>(
        &'a mut self,
        pipe: &Pipe<T>,
        chain: &Mutex<S>,
        ops: &Ops<T>,
        y: u32,
        ctx: &mut Ctx<'_>,
    ) -> Result<&'a [T], Error> {
        // The batch is written out, unless it ended short in an error,
        // which is then this line's.
        if y >= self.batch.first + self.batch.lines && self.batch.error.is_none() {
            self.next(pipe, chain, ops, ctx)?;
            assert_eq!(
                self.batch.first, y,
                "a chain's lines are asked for in order"
            );
        }
        for (line, warning) in &self.batch.notes {
            if *line == y {
                ctx.w.push(warning.clone())?;
            }
        }
        if y >= self.batch.first + self.batch.lines {
            let ended = self.batch.error.take();
            return Err(ended.expect("a batch short of its lines ended in an error"));
        }
        let at = (y - self.batch.first) as usize * self.width;
        Ok(&self.batch.samples[at..at + self.width])
    }

    /// Takes the next batch from `pipe`, handing back the one written
    /// out: the oldest filled, waited for where a helper fills it, or
    /// filled here where none does.
    fn next<S: Source<T>>(
        &mut self,
        pipe: &Pipe<T>,
        chain: &Mutex<S>,
        ops: &Ops<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<(), Error> {
        let mut state = lock(&pipe.state);
        // The batch written out is free for the next to be filled.
        let spent = std::mem::take(&mut self.batch);
        if spent.samples.capacity() > 0 {
            state.free.push(spent);
        }
        loop {
            if state.broken {
                drop(state);
                panic!("a thread running a component's transform panicked");
            }
            if !state.filled.is_empty() {
                self.batch = state.filled.remove(0);
                drop(state);
                // Room for the helper to fill another.
                pipe.turn.notify_all();
                return Ok(());
            }
            ctx.cancelled()?;
            if !state.helper && !state.filling {
                // No helper has come, or it has gone: the batch is filled
                // here, and a helper that comes meanwhile takes the next.
                let Some((mut batch, lines)) = state.begin() else {
                    drop(state);
                    panic!("a line past its chain's last was asked for");
                };
                let width = state.width;
                drop(state);
                let mut crew = Crew {
                    ahead: ctx.ahead.expect("a pipe is laid for a decode over threads"),
                    shared: &Shared {
                        input: Input {
                            data: ctx.data,
                            tile: ctx.tile,
                            layers: ctx.layers,
                            // The mode of the batch and its code-blocks.
                            strict: ctx.w.mode() == Mode::Strict,
                        },
                        cancel: ctx.cancel,
                        level: ctx.level,
                        rows: ctx.rows,
                    },
                    tile_index: ctx.tile_index,
                    t1: &mut *ctx.t1,
                    gather: &mut *ctx.gather,
                    band: ctx.band,
                };
                crew.fill(chain, ops, &mut batch, lines, width);
                let mut state = lock(&pipe.state);
                state.filling = false;
                state.stopped |= batch.error.is_some();
                drop(state);
                pipe.turn.notify_all();
                self.batch = batch;
                return Ok(());
            }
            // A helper fills it. A claim meanwhile, where there is one.
            drop(state);
            let assisted = match ctx.ahead {
                Some(ahead) => {
                    let shared = Shared {
                        input: Input {
                            data: ctx.data,
                            tile: ctx.tile,
                            layers: ctx.layers,
                            strict: ctx.w.mode() == Mode::Strict,
                        },
                        cancel: ctx.cancel,
                        level: ctx.level,
                        rows: ctx.rows,
                    };
                    ahead.assist(ctx.t1, ctx.gather, &shared, ctx.band)
                }
                None => false,
            };
            state = lock(&pipe.state);
            if assisted || state.broken || !state.filled.is_empty() {
                continue;
            }
            if !state.helper && !state.filling {
                continue;
            }
            let _waiting = crate::timing::scope(crate::timing::Stage::Other);
            state = pipe
                .turn
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
mod tests;
