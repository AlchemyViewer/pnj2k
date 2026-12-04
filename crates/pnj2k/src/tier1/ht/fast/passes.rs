//! The specialised HT decoder's significance propagation and magnitude
//! refinement passes (T.814 7.4, 7.5), over the rows its cleanup pass
//! left.
//!
//! Neither pass touches a sample as it reads. Which samples are
//! significant is a word of bits for each row, a bit a column; the passes
//! read their bit-streams against those words and leave words of their
//! own, the samples a pass found significant, their signs, and the
//! refinement bits; and the rows are then changed from the words, sixteen
//! samples at once.
//!
//! The significance propagation pass visits an insignificant sample that
//! has a significant neighbour. Most of those are known before a stripe
//! is read, from the words of its rows and of the rows either side, and
//! the pass goes from one column that has any to the next; a sample the
//! pass finds significant then gives the samples after it, below it and
//! in the next column, a neighbour.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, mask32x16, u8x64, u32x16, u64x8};

use super::{Bits, PAD, Refinement, SIDE, unstuff_backward, unstuff_forward};
use crate::tier1::fast::NEG;

/// A word of bits for each row of a block, a bit a column.
type Rows = [u64; SIDE];

/// The low bits of a number at the ones of a pattern of four bits, the
/// lowest first: by the pattern, then the number.
static DEPOSIT: [[u8; 16]; 16] = deposit();

const fn deposit() -> [[u8; 16]; 16] {
    let mut table = [[0u8; 16]; 16];
    let mut pattern = 0;
    while pattern < 16 {
        let mut bits = 0;
        while bits < 16 {
            let (mut placed, mut next, mut row) = (0, 0, 0);
            while row < 4 {
                if pattern >> row & 1 != 0 {
                    placed |= (bits >> next & 1) << row;
                    next += 1;
                }
                row += 1;
            }
            table[pattern][bits] = placed as u8;
            bits += 1;
        }
        pattern += 1;
    }
    table
}

/// [`DEPOSIT`]'s bits each in a byte of its own, the first row's the
/// lowest: a column's bits as they go into the bytes of four rows.
static SPREAD: [[u32; 16]; 16] = spread();

const fn spread() -> [[u32; 16]; 16] {
    let deposit = deposit();
    let mut table = [[0u32; 16]; 16];
    let mut pattern = 0;
    while pattern < 16 {
        let mut bits = 0;
        while bits < 16 {
            let placed = deposit[pattern][bits] as u32;
            let mut row = 0;
            while row < 4 {
                table[pattern][bits] |= (placed >> row & 1) << (8 * row);
                row += 1;
            }
            bits += 1;
        }
        pattern += 1;
    }
    table
}

/// What the significance propagation pass finds in a column of a stripe,
/// by the column's samples it is to visit before it reads (bits 0 to 3,
/// the first row's the lowest), those of them not yet significant (bits
/// 4 to 7), and the next four bits of its bit-stream (bits 8 to 11): the
/// samples it finds significant, in the low four bits, and from bit 4 the
/// bits it reads. A sample found gives the one below it a neighbour, which
/// the pass then visits where it is not yet significant.
pub(super) static COLUMN: [u8; 4096] = columns();

const fn columns() -> [u8; 4096] {
    let mut table = [0u8; 4096];
    let mut i = 0;
    while i < table.len() {
        let open = i >> 4 & 15;
        let mut visits = i & open;
        let (mut here, mut read) = (0, 0);
        let mut row = 0;
        while row < 4 {
            if visits >> row & 1 != 0 {
                if i >> (8 + read) & 1 != 0 {
                    here |= 1 << row;
                    visits |= 2 << row & open;
                }
                read += 1;
            }
            row += 1;
        }
        table[i] = (here | read << 4) as u8;
        i += 1;
    }
    table
}

/// [`refine`] at `level`: a kernel of its own.
pub(super) fn refine_on(
    level: Level,
    rows: &mut [u32],
    d: &mut [u8],
    after: &Refinement,
    w: usize,
    h: usize,
    plane: u32,
) -> bool {
    dispatch!(level, simd => refine(simd, rows, d, after, w, h, plane))
}

/// Decodes the passes `after` a cleanup pass, which code bit-plane
/// `plane`, into `rows`, the `w` by `h` samples that pass left. Their
/// segment begins `d`, and room for its two bit-streams unstuffed follows
/// it ([`room`](super::room)). Gives whether the SigProp bit-stream took
/// bits from a byte after one of 0xFF whose stuffed bit is set (T.814
/// 7.1.5).
#[inline(always)]
fn refine<S: Simd>(
    simd: S,
    rows: &mut [u32],
    d: &mut [u8],
    after: &Refinement,
    w: usize,
    h: usize,
    plane: u32,
) -> bool {
    let (segment, rest) = d.split_at_mut(after.len + PAD);
    let (forwards, backwards) = rest.split_at_mut(after.len + PAD);
    let segment = &segment[..after.len];
    let significant = significant(simd, rows, w);
    let (mut found, mut negative, mut refined) = ([0; SIDE], [0; SIDE], [0; SIDE]);
    let (limit, _, unstuffed, _) = unstuff_forward(segment, false, forwards);
    let bits = Bits::new(forwards, limit);
    let used = significance(
        simd,
        bits,
        &significant,
        &mut found,
        &mut negative,
        w,
        h,
        after.vcausal,
    );
    let irregular = used > unstuffed;
    // Without a magnitude refinement pass, no sample is refined.
    let mut refining = [0; SIDE];
    if after.passes > 1 {
        let (limit, _, _) = unstuff_backward(segment, 0xFF, 0, 0, backwards);
        refinement(Bits::new(backwards, limit), &significant, &mut refined, h);
        refining = significant;
    }
    apply(simd, rows, w, plane, &refining, &refined, &found, &negative);
    irregular
}

/// The samples of `rows`, `w` to a row, that are significant.
#[inline(always)]
fn significant<S: Simd>(simd: S, rows: &[u32], w: usize) -> Rows {
    let zero = u32x16::splat(simd, 0);
    let mut significant = [0; SIDE];
    for (row, word) in rows.chunks(w).zip(&mut significant) {
        let (sixteens, rest) = row.as_chunks::<16>();
        for (i, samples) in sixteens.iter().enumerate() {
            let some = u32x16::from_slice(simd, samples).simd_ne(zero);
            *word |= some.to_bitmask() << (16 * i);
        }
        for (i, &sample) in rest.iter().enumerate() {
            *word |= u64::from(sample != 0) << (16 * sixteens.len() + i);
        }
    }
    significant
}

/// The bits of column `x` in the four rows of a stripe, the first row's
/// the lowest.
#[inline(always)]
pub(super) fn column(rows: &[u64; 4], x: u32) -> u32 {
    let bit = |row: u64, at: u32| ((row >> x & 1) as u32) << at;
    bit(rows[0], 0) | bit(rows[1], 1) | bit(rows[2], 2) | bit(rows[3], 3)
}

/// The significance propagation pass (T.814 7.4): Part 1's under bypass,
/// but that the signs of a group of four columns follow the group's
/// significance bits. Of the `w` by `h` samples, `significant` are so
/// before the pass; those it finds significant go to `found`, and those
/// of them that are negative to `negative`. Gives the bits it read.
#[expect(
    clippy::too_many_arguments,
    reason = "the words of a pass and its block's shape, from one caller"
)]
#[inline(always)]
fn significance<S: Simd>(
    simd: S,
    mut bits: Bits<'_>,
    significant: &Rows,
    found: &mut Rows,
    negative: &mut Rows,
    w: usize,
    h: usize,
    vcausal: bool,
) -> usize {
    let columns = u64::MAX >> (64 - w);
    for y in (0..h).step_by(4) {
        let rows = (h - y).min(4);
        // The stripe's rows, of those that are in the block.
        let inside = (1 << rows) - 1;
        let mut before = [0; 4];
        before[..rows].copy_from_slice(&significant[y..y + rows]);
        // The row above, with what the pass found in it, and the row
        // below, which vertically causal contexts leave out.
        let above = if y > 0 {
            significant[y - 1] | found[y - 1]
        } else {
            0
        };
        let below = if y + 4 < h && !vcausal {
            significant[y + 4]
        } else {
            0
        };
        // The samples to visit for what is significant before the stripe
        // is read: the insignificant ones with a neighbour that is.
        let near = |over: u64, here: u64, under: u64| {
            let any = over | here | under;
            (any | any << 1 | any >> 1) & !here & columns
        };
        let visit = [
            near(above, before[0], before[1]),
            near(before[0], before[1], before[2]),
            near(before[1], before[2], before[3]),
            near(before[2], before[3], below),
        ];
        let (mut new, mut signed) = ([0; 4], [0; 4]);
        // The columns that have a sample to visit.
        let mut live = visit[0] | visit[1] | visit[2] | visit[3];
        // Where many have, each column's samples to visit and those not
        // yet significant, as the table wants them, a byte a column, all
        // columns at once.
        let many = live.count_ones() >= MANY;
        let mut look = [0u8; 64];
        if many {
            let both = by_column(simd, &visit, 1) | by_column(simd, &before, 16);
            (both ^ u8x64::splat(simd, (inside << 4) as u8)).store_slice(&mut look);
        }
        // The samples of a column that a sample found in the column
        // before it gave a neighbour, and which column that is.
        let (mut given, mut to) = (0, u32::MAX);
        // The group of four columns the pass is in, and what it found
        // there.
        let (mut group, mut finds) = (0, 0);
        while live != 0 {
            let x = live.trailing_zeros();
            live &= live - 1;
            if x >> 2 != group {
                signs(&mut bits, finds, group, &mut signed);
                (group, finds) = (x >> 2, 0);
            }
            // The column's samples that are in the block and were not
            // significant, and of those the ones to visit; and what the
            // pass finds there, a bit read for each sample it visits.
            let gave = if to == x { given } else { 0 };
            let index = if many {
                u32::from(look[(x & 63) as usize]) | gave
            } else {
                let open = !column(&before, x) & inside;
                column(&visit, x) | gave | open << 4
            };
            bits.fill();
            let next = (bits.hold & 15) as usize;
            let found = COLUMN[(index as usize | next << 8) & 4095];
            bits.skip(u32::from(found >> 4));
            let here = u32::from(found & 15);
            if here != 0 {
                for (row, word) in new.iter_mut().enumerate() {
                    *word |= u64::from(here >> row & 1) << x;
                }
                finds |= here << (4 * (x & 3));
                // So have the samples of the next column beside them.
                if x + 1 < w as u32 {
                    given = (here | here << 1 | here >> 1) & 15;
                    to = x + 1;
                    live |= 1 << to;
                }
            }
        }
        signs(&mut bits, finds, group, &mut signed);
        found[y..y + rows].copy_from_slice(&new[..rows]);
        negative[y..y + rows].copy_from_slice(&signed[..rows]);
    }
    bits.read()
}

/// The signs of the samples the significance propagation pass found in
/// group `group` of four columns, in the order it found them, into the
/// stripe's rows of `negative`: `finds` has a bit for each, four to a
/// column, the first row's the lowest. The word holds them all, since a
/// column read before them leaves 52 bits or more and a group has 16
/// samples. The sign of a lone sample is put in place alone; more are
/// read in one take and put in place a column at a time, each column's
/// from the bits the columns before it took, into a byte for each row and
/// from those into the rows. A function, which a closure is not always, so
/// that it is compiled in line.
#[inline(always)]
pub(super) fn signs(bits: &mut Bits<'_>, finds: u32, group: u32, negative: &mut [u64; 4]) {
    if finds & finds.wrapping_sub(1) == 0 {
        if finds != 0 {
            // Its place by `ilog2`, a `leading_zeros`, which unlike
            // `trailing_zeros` waits for nothing on some processors.
            let at = finds.ilog2();
            negative[(at & 3) as usize] |= u64::from(bits.take(1)) << (4 * group + (at >> 2));
        }
        return;
    }
    let read = bits.take(finds.count_ones());
    let mut rows = 0;
    for column in 0..4 {
        let pattern = finds >> (4 * column) & 15;
        let before = (finds & ((1 << (4 * column)) - 1)).count_ones();
        rows |= SPREAD[pattern as usize][(read >> before & 15) as usize] << column;
    }
    for (row, word) in negative.iter_mut().enumerate() {
        *word |= u64::from(rows >> (8 * row) & 15) << (4 * group);
    }
}

/// The fewest columns of a stripe with a sample to visit for which the
/// significance propagation pass finds each column's samples to visit
/// and those not yet significant for all columns at once.
const MANY: u32 = 8;

/// The bits of column `x` of four rows, for every `x`, in byte `x` of a
/// vector: the first row's at `first`, the next row's at twice it, and
/// so on.
#[inline(always)]
pub(super) fn by_column<S: Simd>(simd: S, rows: &[u64; 4], first: u8) -> u8x64<S> {
    // A column's byte of a row word, which each sixteen lanes find in
    // the eight bytes of the word, and its bit in that byte.
    let byte = u8x64::from_fn(simd, |x| (x / 16 * 2 + x % 16 / 8) as u8);
    let bit = u8x64::from_fn(simd, |x| 1 << (x % 8));
    let zero = u8x64::splat(simd, 0);
    let mut columns = zero;
    for (row, &word) in rows.iter().enumerate() {
        let bytes: u8x64<S> = u64x8::splat(simd, word).bitcast();
        let set = (bytes.swizzle_dyn_within_blocks(byte) & bit).simd_ne(zero);
        columns |= set.select(u8x64::splat(simd, first << row), zero);
    }
    columns
}

/// The magnitude refinement pass (T.814 7.5): a bit for each of the
/// `significant` samples of the block's `h` rows, a stripe's column by
/// column, into `refined`.
#[inline(always)]
fn refinement(mut bits: Bits<'_>, significant: &Rows, refined: &mut Rows, h: usize) {
    for y in (0..h).step_by(4) {
        let rows = (h - y).min(4);
        let mut stripe = [0; 4];
        stripe[..rows].copy_from_slice(&significant[y..y + rows]);
        let mut read = [0u64; 4];
        let mut live = stripe[0] | stripe[1] | stripe[2] | stripe[3];
        while live != 0 {
            let x = live.trailing_zeros();
            live &= live - 1;
            let pattern = column(&stripe, x);
            bits.fill();
            let column = bits.take(pattern.count_ones());
            let placed = DEPOSIT[pattern as usize][column as usize & 15];
            for (row, word) in read.iter_mut().enumerate() {
                *word |= u64::from(placed >> row & 1) << x;
            }
        }
        refined[y..y + rows].copy_from_slice(&read[..rows]);
    }
}

/// `value` in the lanes whose bit of `word` is set, and nothing in the
/// rest. A function, which a closure is not, is always compiled with the
/// instructions its caller has.
#[inline(always)]
fn lanes<S: Simd>(simd: S, word: u64, value: u32x16<S>) -> u32x16<S> {
    mask32x16::from_bitmask(simd, word).select(value, u32x16::splat(simd, 0))
}

/// Changes `rows`, `w` samples to a row, for the passes at bit-plane
/// `plane`: the `refining` samples by half that plane, up where
/// `refined` says so and down where not, which leaves each at the middle
/// of what its refinement bit says; and the `found` samples to the middle
/// of that plane, `negative` where that says so.
#[expect(
    clippy::too_many_arguments,
    reason = "the words of two passes, read once from their caller"
)]
#[inline(always)]
fn apply<S: Simd>(
    simd: S,
    rows: &mut [u32],
    w: usize,
    plane: u32,
    refining: &Rows,
    refined: &Rows,
    found: &Rows,
    negative: &Rows,
) {
    let half = u32x16::splat(simd, 1 << plane);
    let whole = u32x16::splat(simd, 2 << plane);
    let middle = u32x16::splat(simd, 3 << plane);
    let sign = u32x16::splat(simd, NEG);
    for (y, row) in rows.chunks_mut(w).enumerate() {
        let (refining, refined) = (refining[y], refined[y]);
        let (found, negative) = (found[y], negative[y]);
        if refining | found == 0 {
            continue;
        }
        let (sixteens, rest) = row.as_chunks_mut::<16>();
        for (i, samples) in sixteens.iter_mut().enumerate() {
            let at = 16 * i;
            if ((refining | found) >> at) as u16 == 0 {
                continue;
            }
            let refined = u32x16::from_slice(simd, samples) + lanes(simd, refined >> at, whole)
                - lanes(simd, refining >> at, half);
            (refined | lanes(simd, found >> at, middle) | lanes(simd, negative >> at, sign))
                .store_slice(samples);
        }
        let at = 16 * sixteens.len();
        for (i, sample) in rest.iter_mut().enumerate() {
            let of = |word: u64, value: u32| if word >> (at + i) & 1 != 0 { value } else { 0 };
            let refined = *sample + of(refined, 2 << plane) - of(refining, 1 << plane);
            *sample = refined | of(found, 3 << plane) | of(negative, NEG);
        }
    }
}
