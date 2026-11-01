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
