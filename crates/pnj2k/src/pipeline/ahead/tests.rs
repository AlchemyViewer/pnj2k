use super::*;
use crate::Mode;
use crate::error::Warnings;
use crate::tile::Tile;

/// A feed of one sample type, its rows `0..rows` of `cols` code-blocks
/// each listed in order, none claimed and none passed.
fn one_feed(rows: u32, cols: u32) -> Ahead {
    let mut ahead = Ahead::default();
    let mut first_job = Vec::new();
    for row in 0..rows {
        first_job.push(ahead.jobs.len() as u32);
        for col in 0..cols {
            ahead.jobs.push(Job {
                lane: 0,
                feed: 0,
                row,
                col,
            });
        }
    }
    ahead.feeds16.push(Feed {
        cols: (0, cols),
        rows: (0, rows),
        first_job,
        ..Feed::default()
    });
    let sched = ahead.sched.get_mut().unwrap();
    sched.claimed = vec![false; ahead.jobs.len()];
    sched.passed[0] = vec![0];
    ahead
}

/// A row the strip asks for once past it, which it then decodes itself,
/// leaves its slot to the rows after it even where a worker had begun it:
/// the blocks no worker claimed are passed over, so that the slot frees
/// once those claimed are decoded. Here a worker has decoded the first
/// block of row 0 when the transform, having taken row 1 first as a
/// region's window starting below a level's first line does, asks for row
/// 0; row 2, which takes row 0's slot, would otherwise wait for a block no
/// thread would decode.
#[test]
fn a_passed_row_a_worker_began_frees_its_slot() {
    let ahead = one_feed(4, 2);
    let job = ahead.claim(&mut lock(&ahead.sched)).unwrap();
    assert_eq!((job.row, job.col), (0, 0));
    // Decoded, as Feed::decode counts it off its row.
    lock(&ahead.feeds16[0].slots[0]).left -= 1;
    lock(&ahead.sched).passed[0][0] = 2;

    let tile = Tile::default();
    let mut t1 = tier1::Decoder::default();
    let mut gather = Vec::new();
    let mut w = Warnings::new(Mode::Lenient);
    let mut ctx = Ctx {
        data: &[],
        tile: &tile,
        tile_index: 0,
        t1: &mut t1,
        gather: &mut gather,
        w: &mut w,
        layers: u16::MAX,
        cancel: None,
        level: Isa::new(),
        ahead: None,
    };
    let mut samples = Vec::new();
    assert!(!ahead.take::<i16>(0, 0, &mut samples, &mut ctx).unwrap());
    assert!(lock(&ahead.sched).claimed[..2].iter().all(|&c| c));
    assert!(ahead.feeds16[0].hold(2, 2), "row 0's slot still held");
}

/// Runs `f` on a thread of its own, failing where it has not returned or
/// unwound within ten seconds, as a hang would leave it.
fn within_seconds<F: FnOnce() + Send + 'static>(what: &str, f: F) -> std::thread::Result<()> {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = done.send(r);
    });
    finished
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} hung"))
}

/// A worker that panics decoding a block it claimed leaves the block
/// undecoded for good: the transform, waiting for the row, unwinds too
/// rather than wait for it. Decoding against a tile with no code-blocks
/// makes the worker's decode panic.
#[test]
fn a_worker_that_panics_unblocks_the_transform() {
    let ahead = std::sync::Arc::new(one_feed(1, 1));
    let job = ahead.claim(&mut lock(&ahead.sched)).unwrap();
    let worker = within_seconds("the worker", {
        let ahead = ahead.clone();
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                },
                cancel: None,
                level: Isa::new(),
            };
            let mut t1 = tier1::Decoder::default();
            ahead.decode(job, &mut t1, &mut Vec::new(), &shared);
        }
    });
    assert!(worker.is_err(), "the worker's decode should panic");
    assert!(lock(&ahead.sched).failed);
    let transform = within_seconds("the transform", move || {
        let tile = Tile::default();
        let mut t1 = tier1::Decoder::default();
        let mut gather = Vec::new();
        let mut w = Warnings::new(Mode::Lenient);
        let mut ctx = Ctx {
            data: &[],
            tile: &tile,
            tile_index: 0,
            t1: &mut t1,
            gather: &mut gather,
            w: &mut w,
            layers: u16::MAX,
            cancel: None,
            level: Isa::new(),
            ahead: None,
        };
        let _ = ahead.take::<i16>(0, 0, &mut Vec::new(), &mut ctx);
    });
    assert!(transform.is_err(), "the transform should unwind");
}

/// A transform that panics still marks itself finished as it unwinds, so
/// that a worker waiting for the work it frees returns.
#[test]
fn a_transform_that_panics_lets_the_workers_return() {
    let mut ahead = one_feed(1, 1);
    ahead.ready(2, Isa::new(), &Room::default(), 0).unwrap();
    // Every block claimed, so that the worker can only wait.
    lock(&ahead.sched).claimed.fill(true);
    let ahead = std::sync::Arc::new(ahead);
    let running = ahead.start();
    let worker = std::thread::spawn({
        let ahead = ahead.clone();
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                },
                cancel: None,
                level: Isa::new(),
            };
            ahead.work(0, &shared);
        }
    });
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _running = running;
        panic!("the transform");
    }));
    assert!(unwound.is_err());
    within_seconds("the worker", move || worker.join().unwrap()).unwrap();
}
