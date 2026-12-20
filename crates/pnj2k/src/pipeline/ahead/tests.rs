use std::sync::{Arc, mpsc};
use std::time::Instant;

use super::*;
use crate::error::Warnings;
use crate::tile::Tile;

/// A feed of one sample type, its rows `0..rows` of `cols` code-blocks
/// each listed in order, claimed `batch` at a time, none claimed and none
/// passed.
fn one_feed(rows: u32, cols: u32, batch: u32) -> Ahead {
    let mut ahead = Ahead::default();
    // Its rows a cell each, so that a row is claimed from its first block.
    let entry = Entry::new(0, 0, cols, cols);
    let mut places = Vec::new();
    for row in 0..rows {
        places.push(ahead.rows.len() as u32);
        ahead.rows.push(Listed {
            start: f64::from(row) / f64::from(rows),
            feed: 0,
            row,
            batch,
            claims: entry.claims(batch),
            slot: entry.slot(row) as u8,
            part: 0,
        });
    }
    ahead.feeds16.push(Feed {
        cols: (0, cols),
        rows: (0, rows),
        batch,
        places,
        ..Feed::default()
    });
    ahead.index.push(entry);
    let sched = ahead.sched.get_mut().unwrap();
    sched.next = vec![0; rows as usize];
    sched.feeds = vec![State::UNUSED];
    ahead
}

/// Runs `f` with what a transform's request for a row needs beside the
/// list, of a tile with no code-block.
fn with_ctx<R>(f: impl FnOnce(&mut Ctx<'_>) -> R) -> R {
    let tile = Tile::default();
    let mut t1 = tier1::Decoder::default();
    let mut gather = Vec::new();
    let mut w = Warnings::new(Mode::Lenient);
    f(&mut Ctx {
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
        band: 0,
        rows: crate::rows::RowTap::NONE,
    })
}

/// The row and blocks of each claim a worker makes until it finds none.
fn claims(ahead: &Ahead) -> Vec<(u32, u32, u32)> {
    let mut sched = lock(&ahead.sched);
    std::iter::from_fn(|| ahead.claim(&mut sched, 0))
        .map(|c| (c.row, c.first, c.count))
        .collect()
}

/// Returns once the transform waits for a row, failing where it has not
/// come to within ten seconds.
fn waiting(ahead: &Ahead) {
    let start = Instant::now();
    while !lock(&ahead.sched)
        .feeds
        .iter()
        .any(|feed| feed.awaited.iter().any(|&waiting| waiting > 0))
    {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the transform never waited"
        );
        std::thread::yield_now();
    }
}

/// A row's blocks are claimed from its first, a batch at a time, the last
/// claim taking what is left; a row past those the slots hold waits for
/// one of them.
#[test]
fn a_row_is_claimed_in_order_a_batch_at_a_time() {
    let ahead = one_feed(3, 10, 4);
    assert_eq!(
        claims(&ahead),
        [
            (0, 0, 4),
            (0, 4, 4),
            (0, 8, 2),
            (1, 0, 4),
            (1, 4, 4),
            (1, 8, 2)
        ]
    );
    // Row 0, decoded and taken, leaves its slot to row 2.
    let mut sched = lock(&ahead.sched);
    sched.feeds[0].slots[0].left = 0;
    sched.feeds[0].slots[0].taken = true;
    sched.feeds[0].passed = 1;
    drop(sched);
    assert_eq!(claims(&ahead), [(2, 0, 4), (2, 4, 4), (2, 8, 2)]);
}

/// A row past the reach of a worker's look through the list is claimed
/// once the rows before it are: every row here has a slot to take.
#[test]
fn rows_come_within_reach_as_those_before_them_are_claimed() {
    let rows = 3 * LOOK_AHEAD as u32;
    let mut ahead = one_feed(rows, 1, 1);
    // A feed for every row but the first two, which share the first's.
    for row in 2..rows {
        ahead.rows[row as usize].feed = row - 1;
        ahead.index.push(ahead.index[0]);
        let sched = ahead.sched.get_mut().unwrap();
        sched.feeds.push(sched.feeds[0]);
    }
    let all = claims(&ahead);
    assert!(all.iter().map(|c| c.0).eq(0..rows), "{all:?}");
}

/// The code-blocks claimed at once hold a full code-block's samples where
/// the row has them, and are never more than the most a row waits for.
#[test]
fn small_code_blocks_are_claimed_several_at_once() {
    let band = |xcb, ycb, width, height| Band {
        xcb,
        ycb,
        rect: crate::codestream::Rect {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        },
        ..Band::default()
    };
    assert_eq!(batch(&band(6, 6, 1920, 1200)), 1);
    assert_eq!(batch(&band(5, 5, 1920, 1200)), 4);
    assert_eq!(batch(&band(4, 4, 1920, 1200)), MOST_CLAIMED as u32);
    // A subband lower than its code-blocks: theirs are its height.
    assert_eq!(batch(&band(6, 6, 1920, 16)), 4);
    assert_eq!(batch(&band(6, 6, 0, 0)), MOST_CLAIMED as u32);
}

/// A row is claimed as many code-blocks at a time as code the bytes of a
/// claim between them: one where each codes as many, several where they
/// code few, the most a row waits for where they code nothing; and never
/// fewer than its feed's rows are claimed at the least.
#[test]
fn a_row_that_codes_few_bytes_is_claimed_several_blocks_at_once() {
    let most = MOST_CLAIMED as u32;
    let each = |bytes: u64| claim_size(1, 30, 30 * bytes);
    assert_eq!(each(BYTES_PER_CLAIM), 1);
    assert_eq!(each(4 * BYTES_PER_CLAIM), 1);
    assert_eq!(each(BYTES_PER_CLAIM / 2), 2);
    assert_eq!(each(BYTES_PER_CLAIM / 2 + 1), 1);
    assert_eq!(each(BYTES_PER_CLAIM / 4), 4);
    assert_eq!(each(1), most);
    assert_eq!(each(0), most);
    // By the row's bytes between its blocks, however they are shared out.
    assert_eq!(claim_size(1, 30, 10 * BYTES_PER_CLAIM), 3);
    assert_eq!(claim_size(1, 0, 0), most);
    // Small code-blocks, claimed several at once whatever they code.
    assert_eq!(claim_size(4, 30, 30 * BYTES_PER_CLAIM), 4);
    assert_eq!(claim_size(4, 30, 30 * BYTES_PER_CLAIM / 6), 6);
    assert_eq!(claim_size(most, 30, u64::MAX), most);
    assert_eq!(claim_size(most, u64::MAX, 1), most);
}

/// A row's claims take every one of its blocks once, each claim blocks of
/// one cell and no more than a thread claims at once; and they go round
/// the cells, the first claims taking the first blocks of each.
#[test]
fn claims_go_round_a_rows_cells_and_take_each_block_once() {
    for blocks in 1..=70u32 {
        for group in 1..=17u32 {
            for batch in 1..=8u32 {
                let entry = Entry::new(0, 0, blocks, group);
                let claims = entry.claims(batch);
                let what = format!("{blocks} blocks in cells of {group}, {batch} a claim");
                let mut claimed = vec![0u32; blocks as usize];
                for n in 0..claims {
                    let (first, count) = entry.nth(n, batch);
                    assert!((1..=batch).contains(&count), "{what}: claim {n}");
                    assert_eq!(first / group, (first + count - 1) / group, "{what}");
                    for block in first..first + count {
                        claimed[block as usize] += 1;
                    }
                }
                assert!(claimed.iter().all(|&times| times == 1), "{what}");
                let cells = blocks.div_ceil(group);
                for n in 0..cells.min(claims) {
                    assert_eq!(entry.nth(n, batch).0, n * group, "{what}: claim {n}");
                }
            }
        }
    }
    assert_eq!(Entry::new(0, 0, 0, 8).claims(1), 0);
}

/// A subband of code-blocks `1 << xcb` samples wide over columns
/// `x0..x1`, 64 lines high.
fn band_over(xcb: u8, x0: u32, x1: u32) -> Band {
    let bx0 = x0 >> xcb;
    Band {
        xcb,
        ycb: 6,
        rect: crate::codestream::Rect {
            x0,
            y0: 0,
            x1,
            y1: 64,
        },
        bx0,
        bw: x1.div_ceil(1 << xcb) - bx0,
        ..Band::default()
    }
}

/// A row's cells lie side by side over the columns of its code-blocks,
/// cut where code-blocks meet, each as wide as the blocks it holds: the
/// subband's edges cut the first and the last short.
#[test]
fn cells_cover_a_rows_columns_cut_at_code_blocks() {
    // 29 code-blocks of 64, the first from column 100 of its own 64.
    let band = band_over(6, 100, 1900);
    let cut = Cells::new(&band, (0, band.bw));
    assert_eq!(cut.count(), 4);
    let spans: Vec<_> = (0..4).map(|c| cut.span(c)).collect();
    assert_eq!(spans, [(0, 476), (476, 512), (988, 512), (1500, 300)]);
    assert_eq!(cut.cols(), 0..1800);
    assert_eq!((cut.blocks_in(0), cut.blocks_in(3)), (8, 5));
    assert_eq!(
        (cut.of_block(7), cut.of_block(8), cut.of_block(28)),
        (0, 1, 3)
    );
    assert_eq!(cut.samples(3), 300 * 64);

    // A window's code-blocks alone: seven, from the sixth.
    let cut = Cells::new(&band, (5, 12));
    assert_eq!(cut.count(), 1);
    assert_eq!(cut.span(0), (284, 448));
    assert_eq!(cut.cols(), 284..732);

    // Code-blocks wider than a cell are a cell each; none, no cell.
    let wide = band_over(10, 0, 3000);
    let cut = Cells::new(&wide, (0, wide.bw));
    assert_eq!((cut.count(), cut.span(2)), (3, (2048, 952)));
    assert_eq!(Cells::new(&band, (3, 3)).count(), 0);
    assert_eq!(cell_grid(29, 6, 1800), (4, 8, 512));
    assert_eq!(cell_grid(3, 10, 3000), (3, 1, 1024));
    assert_eq!(cell_grid(1, 6, 20), (1, 8, 20));
}

/// A line gathered from a row's cells is the line of the row whole, over
/// any columns the cells cover.
#[test]
fn a_line_gathered_from_cells_is_the_rows() {
    for (band, cols) in [
        (band_over(6, 100, 1900), (0, 29)),
        (band_over(6, 100, 1900), (5, 12)),
        (band_over(4, 7, 1000), (0, 63)),
        (band_over(6, 0, 40), (0, 1)),
    ] {
        let cut = Cells::new(&band, cols);
        let sample = |x: usize, line: usize| (x * 31 + line * 7) as i32;
        let mut cells = Vec::new();
        cut.lay::<i32>(&mut cells).unwrap();
        for (c, cell) in cells.iter_mut().enumerate() {
            let (at, width) = cut.span(c);
            assert_eq!(cell.len(), width * 64);
            for (i, v) in cell.iter_mut().enumerate() {
                *v = sample(at + i % width, i / width);
            }
        }
        let covered = cut.cols();
        for line in [0, 1, 63] {
            for (from, to) in [(0, 0), (0, 1), (3, 500), (470, 480), (0, usize::MAX)] {
                let cols =
                    covered.start + from.min(covered.len())..covered.start + to.min(covered.len());
                let mut out = vec![0; cols.len()];
                cut.gather(&cells, line, cols.clone(), &mut out);
                assert!(out.iter().copied().eq(cols.map(|x| sample(x, line))));
            }
        }
        // Laid out again, cells keep the room they have.
        let before: Vec<_> = cells.iter().map(Vec::as_ptr).collect();
        cut.lay(&mut cells).unwrap();
        assert!(cells.iter().map(Vec::as_ptr).eq(before));
    }
}

/// No more wake-ups are meant than workers wait with none meant for them,
/// however many claims there are to make.
#[test]
fn no_more_wake_ups_are_meant_than_workers_wait() {
    let mut sched = Sched {
        idle: 2,
        ..Sched::default()
    };
    Ahead::wake(&mut sched, 5);
    assert_eq!((sched.roused, sched.owed), (2, 2));
    Ahead::wake(&mut sched, 1);
    assert_eq!((sched.roused, sched.owed), (2, 2));
    // A worker at work finds a freed slot itself: none is woken for it.
    let mut sched = Sched {
        idle: 3,
        busy: 1,
        ..Sched::default()
    };
    Ahead::rouse(&mut sched);
    assert_eq!(sched.owed, 0);
    sched.busy = 0;
    Ahead::rouse(&mut sched);
    assert_eq!(sched.owed, 1);
}

/// A request for an earlier row must not keep its slot occupied after
/// the strip decides to decode that row itself. Unclaimed blocks are
/// skipped; the slot is freed when claimed blocks finish.
///
/// Here a worker has decoded row 0's first block. The transform takes
/// row 1 first, as a region can require, then requests row 0. Row 2 reuses
/// row 0's slot and would otherwise wait for blocks that no thread will
/// decode.
#[test]
fn a_passed_row_a_worker_began_frees_its_slot() {
    let ahead = one_feed(4, 2, 1);
    let claim = ahead.claim(&mut lock(&ahead.sched), 0).unwrap();
    assert_eq!((claim.row, claim.first, claim.count), (0, 0, 1));
    ahead.finish(&mut lock(&ahead.sched), claim, false);
    lock(&ahead.sched).feeds[0].passed = 2;

    let mut samples = Vec::new();
    let taken = with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut samples, &mut []), ctx));
    assert!(!taken.unwrap());
    assert_eq!(lock(&ahead.sched).next[0], 2, "row 0 left to be claimed");
    // Row 1 is passed over too, and row 2 takes the slot row 0 held.
    assert_eq!(claims(&ahead)[0], (2, 0, 1), "row 0's slot still held");
}

/// A request for a row whose slot holds an earlier one the transform never
/// took passes that row over, rather than decode what is left of it, and
/// takes the slot once the blocks claimed of it are decoded.
#[test]
fn a_row_gone_past_gives_its_slot_to_the_row_asked_for() {
    let ahead = Arc::new(one_feed(3, 2, 1));
    let claim = ahead.claim(&mut lock(&ahead.sched), 0).unwrap();
    assert_eq!((claim.row, claim.first), (0, 0));
    // Row 2, asked for with row 0 in its slot, waits for row 0's one
    // claimed block and then decodes its own first: against a tile with no
    // code-block, that panics.
    let transform = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_ctx(|ctx| ahead.take::<i16>(0, 2, (&mut Vec::new(), &mut []), ctx))
            }))
            .is_err()
        }
    });
    waiting(&ahead);
    let sched = lock(&ahead.sched);
    assert_eq!(sched.next[0], 2, "row 0's other block left to be claimed");
    assert_eq!(sched.feeds[0].slots[0].row, 0);
    drop(sched);
    ahead.finish(&mut lock(&ahead.sched), claim, false);
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || done.send(transform.join().unwrap()));
    let unwound = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("the transform slept through the slot coming free");
    assert!(unwound, "the transform should decode row 2's first block");
    let sched = lock(&ahead.sched);
    assert_eq!(sched.feeds[0].slots[0].row, 2);
    assert_eq!(sched.next[2], 1);
}

/// The transform, waiting for a row every block of which workers have
/// claimed, sleeps through the blocks that leave the row unfinished and
/// wakes for the one that makes it whole.
#[test]
fn the_transform_wakes_when_the_row_it_waits_for_is_whole() {
    let ahead = Arc::new(one_feed(1, 3, 1));
    let claimed: Vec<Claim> = {
        let mut sched = lock(&ahead.sched);
        std::iter::from_fn(|| ahead.claim(&mut sched, 0)).collect()
    };
    assert_eq!(claimed.len(), 3);
    let (done, finished) = mpsc::channel();
    std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let taken = with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut Vec::new(), &mut []), ctx));
            let _ = done.send(taken);
        }
    });
    waiting(&ahead);
    for &claim in &claimed[..2] {
        ahead.finish(&mut lock(&ahead.sched), claim, false);
    }
    assert!(
        finished.recv_timeout(Duration::from_millis(50)).is_err(),
        "the row was taken with a block of it still to decode"
    );
    ahead.finish(&mut lock(&ahead.sched), claimed[2], false);
    let taken = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("the transform slept through its row");
    assert!(taken.unwrap());
    let sched = lock(&ahead.sched);
    assert!(sched.feeds[0].slots[0].taken);
    assert_eq!(sched.feeds[0].passed, 1);
    assert_eq!(sched.feeds[0].awaited, [0; HELD]);
}

/// A worker with nothing to claim sleeps until the transform takes a row,
/// whose slot the next row then takes: it wakes to claim that row's
/// blocks. Decoding them against a tile with no code-block makes it panic,
/// which shows it woke and claimed.
#[test]
fn a_waiting_worker_wakes_for_a_slot_the_transform_frees() {
    let mut ahead = one_feed(3, 1, 1);
    ahead.ready(2, Isa::new(), &Room::default(), 0).unwrap();
    // Rows 0 and 1 claimed and decoded, row 2 waiting for a slot.
    for claim in {
        let mut sched = lock(&ahead.sched);
        std::iter::from_fn(|| ahead.claim(&mut sched, 0)).collect::<Vec<_>>()
    } {
        ahead.finish(&mut lock(&ahead.sched), claim, false);
    }
    let ahead = Arc::new(ahead);
    let running = ahead.start();
    let worker = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
            };
            ahead.work(0, &shared);
        }
    });
    let start = Instant::now();
    while lock(&ahead.sched).idle == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the worker never waited"
        );
        std::thread::yield_now();
    }
    let taken = with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut Vec::new(), &mut []), ctx));
    assert!(taken.unwrap());
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || done.send(worker.join().is_err()));
    let panicked = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("the worker slept through the slot coming free");
    assert!(panicked, "the worker should decode row 2's block");
    assert_eq!(lock(&ahead.sched).next[2], 1);
    drop(running);
}

/// Runs `f` on a thread of its own, failing where it has not returned or
/// unwound within ten seconds, as a hang would leave it.
fn within_seconds<F: FnOnce() + Send + 'static>(what: &str, f: F) -> std::thread::Result<()> {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = done.send(r);
    });
    finished
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} hung"))
}

/// The transform, asking for a row whose blocks a worker has claimed and
/// not yet decoded, claims a block of another row rather than wait idle.
/// Decoding it against a tile with no code-block makes it panic, which
/// shows it claimed.
#[test]
fn the_transform_claims_of_another_row_while_it_waits_for_its_own() {
    let ahead = Arc::new(one_feed(2, 1, 1));
    let claim = ahead.claim(&mut lock(&ahead.sched), 0).unwrap();
    assert_eq!((claim.row, claim.first), (0, 0));
    let transform = within_seconds("the transform", {
        let ahead = Arc::clone(&ahead);
        move || {
            let _ = with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut Vec::new(), &mut []), ctx));
        }
    });
    assert!(
        transform.is_err(),
        "the transform should decode row 1's block"
    );
    let sched = lock(&ahead.sched);
    assert_eq!(sched.next[1], 1, "row 1's block was not claimed");
    assert_eq!(sched.feeds[0].slots[1].row, 1);
    // Row 0 still waits for the worker's block.
    assert_eq!(sched.feeds[0].slots[0].left, 1);
    assert!(!sched.feeds[0].slots[0].taken);
}

/// A worker that panics decoding a block it claimed leaves the block
/// undecoded for good: the transform, waiting for the row, unwinds too
/// rather than wait for it. Decoding against a tile with no code-blocks
/// makes the worker's decode panic.
#[test]
fn a_worker_that_panics_unblocks_the_transform() {
    let ahead = Arc::new(one_feed(1, 1, 1));
    let claim = ahead.claim(&mut lock(&ahead.sched), 0).unwrap();
    let worker = within_seconds("the worker", {
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
            };
            let mut t1 = tier1::Decoder::default();
            let _ = ahead.decode(claim, &mut t1, &mut Vec::new(), &shared);
        }
    });
    assert!(worker.is_err(), "the worker's decode should panic");
    assert!(lock(&ahead.sched).failed);
    let transform = within_seconds("the transform", move || {
        let _ = with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut Vec::new(), &mut []), ctx));
    });
    assert!(transform.is_err(), "the transform should unwind");
}

/// A worker's panic reaches a transform already waiting for the row: it
/// wakes and unwinds, rather than sleep on for the block.
#[test]
fn a_worker_that_panics_wakes_the_waiting_transform() {
    let ahead = Arc::new(one_feed(1, 1, 1));
    let claim = ahead.claim(&mut lock(&ahead.sched), 0).unwrap();
    let (done, finished) = mpsc::channel();
    std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_ctx(|ctx| ahead.take::<i16>(0, 0, (&mut Vec::new(), &mut []), ctx))
            }));
            let _ = done.send(r.is_err());
        }
    });
    waiting(&ahead);
    let worker = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
            };
            let mut t1 = tier1::Decoder::default();
            let _ = ahead.decode(claim, &mut t1, &mut Vec::new(), &shared);
        }
    });
    assert!(worker.join().is_err(), "the worker's decode should panic");
    let unwound = finished
        .recv_timeout(Duration::from_secs(10))
        .expect("the transform slept through the worker's panic");
    assert!(unwound, "the transform should unwind");
}

/// A transform that panics still marks itself finished as it unwinds, so
/// that a worker waiting for the work it frees returns.
#[test]
fn a_transform_that_panics_lets_the_workers_return() {
    let mut ahead = one_feed(1, 1, 1);
    ahead.ready(2, Isa::new(), &Room::default(), 0).unwrap();
    // Every block claimed, so that the worker can only wait.
    lock(&ahead.sched).next.fill(1);
    let ahead = Arc::new(ahead);
    let running = ahead.start();
    let worker = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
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

/// The two feeds of one subband in the chains of two bands, tied and
/// listed as a tile's are: the band above needs rows `0..above` and the
/// band below rows `below..rows`, each of `cols` code-blocks claimed one
/// at a time, so that rows `below..above` are at the bands' edge. Feed 0
/// is the band above's.
fn two_bands(above: u32, below: u32, rows: u32, cols: u32) -> Ahead {
    let mut ahead = Ahead {
        bands: 2,
        per: 1,
        ..Ahead::default()
    };
    for (part, needed) in [(0, (0, above)), (1, (below, rows))] {
        ahead.feeds16.push(Feed {
            cols: (0, cols),
            rows: needed,
            per: 1,
            part,
            twin: 1 - u32::from(part),
            edge: (below, above),
            keeps: part == 1,
            ..Feed::default()
        });
    }
    let listed = enter(0, &mut ahead.feeds16, &mut ahead.index).unwrap();
    rows_of(&ahead.feeds16, &mut ahead.rows);
    assert_eq!(ahead.rows.len(), listed);
    ahead.rows.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then((a.feed, a.row).cmp(&(b.feed, b.row)))
    });
    let sched = ahead.sched.get_mut().unwrap();
    sched.next = vec![0; listed];
    sched.feeds = vec![State::UNUSED; 2];
    sched.outputs = 2;
    for (place, row) in ahead.rows.iter_mut().enumerate() {
        let entry = ahead.index[row.feed as usize];
        ahead.feeds16[row.feed as usize].places.push(place as u32);
        row.claims = entry.claims(row.batch);
        let s = entry.slot(row.row);
        if s >= SLOTS {
            sched.feeds[row.feed as usize].slots[s] = Held::of(row.row, row.claims);
        }
    }
    ahead
}

/// The feed and row of each claim a job of band `band` makes until it
/// finds none.
fn band_claims(ahead: &Ahead, band: u8) -> Vec<(u32, u32)> {
    let mut sched = lock(&ahead.sched);
    std::iter::from_fn(|| ahead.claim(&mut sched, band))
        .map(|c| (c.feed, c.row))
        .collect()
}

/// A row both bands need is listed once, by the feed of the band below,
/// and claimed once; a job claims its own band's rows first, and the
/// other band's when its own has none within reach.
#[test]
fn a_row_at_the_bands_edge_is_listed_once_and_each_job_claims_its_own_band_first() {
    // Rows 0..3 above and 2..5 below: row 2 is the edge.
    let ahead = two_bands(3, 2, 5, 2);
    let listed: Vec<(u32, u32)> = ahead.rows.iter().map(|r| (r.feed, r.row)).collect();
    assert_eq!(listed.len(), 5, "{listed:?}");
    assert!(listed.contains(&(1, 2)) && !listed.contains(&(0, 2)));
    // A feed in a band has one slot beside the rows it keeps for both: of
    // the band above, row 0 can be claimed; of the band below, row 2, in
    // the slot kept for it, and row 3.
    let above = [(0, 0), (0, 0)];
    let below = [(1, 2), (1, 2), (1, 3), (1, 3)];
    assert_eq!(band_claims(&ahead, 0), [&above[..], &below[..]].concat());
    let ahead = two_bands(3, 2, 5, 2);
    assert_eq!(band_claims(&ahead, 1), [&below[..], &above[..]].concat());
}

/// The band below comes to a row at the edge first and copies it, leaving
/// it for the band above and for itself; the band above then takes it
/// away, after which the strip that asks for it again decodes it. A band
/// above that comes first leaves it where it is too.
#[test]
fn a_row_at_the_bands_edge_is_kept_until_both_bands_have_it() {
    let edge = SLOTS;
    let take = |ahead: &Ahead, feed: u32| {
        with_ctx(|ctx| ahead.take::<i16>(feed, 2, (&mut Vec::new(), &mut []), ctx)).unwrap()
    };
    let whole = || {
        let ahead = two_bands(3, 2, 5, 1);
        let claimed: Vec<Claim> = {
            let mut sched = lock(&ahead.sched);
            std::iter::from_fn(|| ahead.claim(&mut sched, 1)).collect()
        };
        for claim in claimed.into_iter().filter(|c| c.row == 2) {
            ahead.finish(&mut lock(&ahead.sched), claim, false);
        }
        ahead
    };
    let ahead = whole();
    assert!(take(&ahead, 1));
    let slot = lock(&ahead.sched).feeds[1].slots[edge];
    assert!(slot.taken && slot.row == 2 && !slot.read, "{slot:?}");
    assert!(take(&ahead, 1), "the band below asks again");
    assert!(take(&ahead, 0));
    assert_eq!(lock(&ahead.sched).feeds[1].slots[edge].row, NONE);
    assert_eq!(lock(&ahead.sched).feeds[0].passed, 3);
    assert!(!take(&ahead, 1), "the row was swapped away");
    assert!(!take(&ahead, 0));

    // The band above first: it copies, and the row stays for the other.
    let ahead = whole();
    assert!(take(&ahead, 0));
    let slot = lock(&ahead.sched).feeds[1].slots[edge];
    assert!(!slot.taken && slot.row == 2, "{slot:?}");
    assert!(take(&ahead, 1));
    assert!(lock(&ahead.sched).feeds[1].slots[edge].taken);
}

/// Two bands' transforms that wait for one row at their edge both wake
/// when it is whole: a wake-up for one of them alone would leave the
/// other asleep.
#[test]
fn both_bands_wake_when_the_row_at_their_edge_is_whole() {
    let ahead = Arc::new(two_bands(3, 2, 5, 2));
    let claimed: Vec<Claim> = {
        let mut sched = lock(&ahead.sched);
        std::iter::from_fn(|| ahead.claim(&mut sched, 1)).collect()
    };
    let (done, finished) = mpsc::channel();
    for feed in [0, 1] {
        std::thread::spawn({
            let (ahead, done) = (Arc::clone(&ahead), done.clone());
            move || {
                let taken =
                    with_ctx(|ctx| ahead.take::<i16>(feed, 2, (&mut Vec::new(), &mut []), ctx));
                let _ = done.send(taken);
            }
        });
    }
    let start = Instant::now();
    while lock(&ahead.sched).feeds[1].awaited[SLOTS] < 2 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the transforms never waited"
        );
        std::thread::yield_now();
    }
    let of_edge: Vec<Claim> = claimed.into_iter().filter(|c| c.row == 2).collect();
    assert_eq!(of_edge.len(), 2);
    ahead.finish(&mut lock(&ahead.sched), of_edge[0], false);
    assert!(
        finished.recv_timeout(Duration::from_millis(50)).is_err(),
        "the row was taken with a block of it still to decode"
    );
    ahead.finish(&mut lock(&ahead.sched), of_edge[1], false);
    for _ in 0..2 {
        let taken = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("a band's transform slept through the row at its edge");
        assert!(taken.unwrap());
    }
    assert_eq!(lock(&ahead.sched).feeds[1].awaited, [0; HELD]);
}

/// A thread that panics decoding a block of a row at the bands' edge
/// reaches both bands' transforms waiting for the row: each unwinds.
#[test]
fn a_worker_that_panics_wakes_both_bands_waiting_at_their_edge() {
    let ahead = Arc::new(two_bands(3, 2, 5, 1));
    let claim = {
        let mut sched = lock(&ahead.sched);
        let claimed: Vec<Claim> = std::iter::from_fn(|| ahead.claim(&mut sched, 1)).collect();
        claimed.into_iter().find(|c| c.row == 2).unwrap()
    };
    let (done, finished) = mpsc::channel();
    for feed in [0, 1] {
        std::thread::spawn({
            let (ahead, done) = (Arc::clone(&ahead), done.clone());
            move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    with_ctx(|ctx| ahead.take::<i16>(feed, 2, (&mut Vec::new(), &mut []), ctx))
                }));
                let _ = done.send(r.is_err());
            }
        });
    }
    let start = Instant::now();
    while lock(&ahead.sched).feeds[1].awaited[SLOTS] < 2 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the transforms never waited"
        );
        std::thread::yield_now();
    }
    // The claimed block's decode, against a tile with no code-block.
    let worker = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
            };
            ahead.decode(
                claim,
                &mut tier1::Decoder::default(),
                &mut Vec::new(),
                &shared,
            );
        }
    });
    assert!(worker.join().is_err(), "the worker's decode should panic");
    for _ in 0..2 {
        let unwound = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("a band's transform slept through the worker's panic");
        assert!(unwound);
    }
}

/// Workers wait for work while either band's output thread runs, return
/// between the two where an executor runs them in turn, and the decode is
/// over once both have ended, or one has unwound.
#[test]
fn a_decode_in_two_bands_is_over_when_both_outputs_have_ended() {
    let ahead = two_bands(3, 2, 5, 1);
    assert!(!ahead.running());
    let first = ahead.start();
    let second = ahead.start();
    assert!(ahead.running());
    drop(first);
    assert!(ahead.running() && !lock(&ahead.sched).done);
    drop(second);
    assert!(!ahead.running() && lock(&ahead.sched).done);

    // In turn: no thread writes output between the two bands' jobs, and
    // a worker then has none to wait for, though the decode is not over.
    let ahead = two_bands(3, 2, 5, 1);
    drop(ahead.start());
    let sched = lock(&ahead.sched);
    assert_eq!((sched.active, sched.ended, sched.done), (0, 1, false));
    drop(sched);
    drop(ahead.start());
    assert!(lock(&ahead.sched).done);

    // One that unwinds ends the decode for the other.
    let ahead = two_bands(3, 2, 5, 1);
    let other = ahead.start();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _running = ahead.start();
        panic!("a band's output");
    }));
    assert!(unwound.is_err());
    assert!(lock(&ahead.sched).done);
    drop(other);
}

/// A worker waiting for work while one band's output thread runs returns
/// once that thread ends, the other band's not yet started, though the
/// decode is not over: the other band's output may be waiting on the
/// worker's thread, behind it, for an executor that runs a group's jobs
/// in turn on one thread. A worker once slept on until the decode was
/// over, which then it never was.
#[test]
fn a_worker_waiting_between_two_bands_outputs_returns() {
    let mut ahead = two_bands(3, 2, 5, 1);
    ahead.ready(2, Isa::new(), &Room::default(), 0).unwrap();
    // Every block claimed, so that the worker can only wait.
    {
        let sched = ahead.sched.get_mut().unwrap();
        for (next, row) in sched.next.iter_mut().zip(&ahead.rows) {
            *next = row.claims;
        }
    }
    let ahead = Arc::new(ahead);
    let first = ahead.start();
    let worker = std::thread::spawn({
        let ahead = Arc::clone(&ahead);
        move || {
            let tile = Tile::default();
            let shared = Shared {
                input: Input {
                    data: &[],
                    tile: &tile,
                    layers: u16::MAX,
                    strict: false,
                },
                cancel: None,
                level: Isa::new(),
                rows: crate::rows::RowTap::NONE,
            };
            ahead.work(0, &shared);
        }
    });
    let start = Instant::now();
    while lock(&ahead.sched).idle == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the worker never waited"
        );
        std::thread::yield_now();
    }
    drop(first);
    within_seconds("the worker", move || worker.join().unwrap()).unwrap();
    let sched = lock(&ahead.sched);
    assert_eq!((sched.active, sched.ended, sched.done), (0, 1, false));
}
