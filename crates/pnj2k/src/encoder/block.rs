//! Tier-1 encoder for T.800 Annex D. Records each pass's cumulative byte
//! length and the distortion that pass removes. Without BYPASS or TERMALL,
//! all passes share one MQ codeword.
//!
//! With selective arithmetic coding bypass, the first ten passes share an
//! MQ segment. Starting at the fifth coded bit-plane, significance
//! propagation and refinement share a raw segment and cleanup has its own
//! MQ segment. TERMALL gives every pass its own segment. MQ contexts carry
//! over unless RESET is set. See D.6 and Table D.9.
//!
//! Segments are terminated and trimmed to the bytes their last pass needs.
//! Predictable termination retains the full termination pattern from D.4.2
//! (MQ) or D.6 (raw).
//!
//! The coder keeps a block as maps of 64 bits, as the specialised decoder
//! does ([`crate::tier1::fast`]): a word for each 16 columns of a stripe,
//! with bit `4x + r` for row `r` of column `x`, in the order a pass scans
//! them from bit 0. There are maps of the samples significant, of their
//! signs, of those refined, of those the plane's significance propagation
//! pass visited, of the plane's bits and of the samples the block has. A
//! padding word either side of each stripe and a padding stripe above and
//! below stand for the samples beyond the block's edges. The samples are
//! taken into the order of the scan once a block, so that a plane's bits
//! are four compares of 16 lanes to a word.
//!
//! A pass makes a list of its decisions, a byte each, and the arithmetic
//! encoder then codes the list. The list takes no branch on a sample: for a
//! word, which samples the pass codes and the context each is coded in are
//! worked out in the maps for all 64 at once, as bytes in a vector, and the
//! bytes of the samples coded are closed up onto the list by a compress,
//! or where the instruction set has none, by shuffles from a table. The
//! arithmetic encoder, coding a decision a byte, then runs on its own,
//! where finding the next sample had kept the encoder waiting.
//!
//! A sample's context is that of its neighbours as they are when it is
//! coded: those before it in the scan as the pass leaves them, those after
//! it as the pass found them. In a significance propagation pass, which of
//! a word's samples become significant is found as a fixed point: those
//! with their bit set and a significant neighbour as the pass reaches the
//! word, then those with their bit set beside one of them and before it,
//! over again. Every sample a cleanup pass codes with its bit set becomes
//! significant, and a column is coded in run-length mode where all four of
//! its samples are coded and nothing around it is significant, which
//! counts the column before it as the pass leaves it. Such a column with no
//! bit of the plane codes one decision, a 0, and changes nothing; the list
//! holds a run of them as a byte, and as many of a run's decisions as
//! cannot renormalise are one step of the arithmetic encoder
//! ([`MqEncoder::encode_zeros`]). A cleanup pass lists a word by one
//! compress too: a run of quiet columns takes its byte in the place of the
//! first row of its last column, and a column in run-length mode with a
//! bit of the plane takes its first decisions in the places of its first
//! row and of its first sample with the bit, which the samples between
//! them leave free.
//!
//! Distortion uses midpoint reconstruction, E.1 with r = 1/2. The squared
//! terms cancel when computing a pass's error reduction. The result is
//! linear in the coefficient's fraction below the coded plane, so a pass
//! can sum fractions and count decisions instead of using a per-coefficient
//! lookup table.
//!
//! Irreversible coefficients retain fraction bits below plane 0 and use
//! the midpoint of the remaining interval. Reversible coefficients have
//! no fraction bits and reconstruct exactly at the last plane.

use fearless_simd::prelude::*;
use fearless_simd::{
    Level, dispatch, mask8x64, mask32x16, u8x16, u8x64, u32x16, u64x2, u64x4, u64x8,
};

use super::mq::{self, MqEncoder, RawEncoder, Snapshot};
use crate::codestream::block_style;
use crate::tier1::fast::{Cx, INITIAL_CX};
use crate::tier1::{CTX_MAG, CTX_RUN, CTX_SIGN, CTX_UNIFORM};
use crate::tier2::segment_end;
use crate::tile::Orient;

/// The sign bit of a quantised coefficient of 32 bits.
pub(crate) const NEG: u32 = 1 << 31;

/// The columns of a stripe that a word of a map holds.
const GROUP: usize = 16;

/// The first row of each column in a word of a map, and the last.
const TOP: u64 = 0x1111_1111_1111_1111;
const BOTTOM: u64 = 0x8888_8888_8888_8888;

/// The maps a block is kept in.
const MAPS: usize = 6;

/// The words a map has room for, a power of two: the most a block of Part 1
/// takes is 774, a word to each of 256 stripes of a block four samples
/// wide, with the padding. Maps are indexed through [`at`], which can then
/// be past no map's end.
const MAP: usize = 1024;

/// The bytes a list has room for, a power of two: more than a pass of a
/// block of 4096 samples lists, and [`SLACK`] more. Lists are indexed
/// through a mask too.
const LIST: usize = 1 << 14;

/// A list's bytes: room for [`LIST`] and a compress's store of 64 bytes
/// past it.
const ROOM: usize = LIST + 64;

/// The contexts a pass codes in: the 19 of Annex D, whose initial states
/// Table D.7 gives, with room to take a
/// decision's context from its byte on a list with no bounds check.
const CONTEXTS: usize = 32;

/// The contexts at the start of a block, and after a reset.
const INITIAL: [Cx; CONTEXTS] = {
    let mut cx = [Cx::of(0); CONTEXTS];
    let mut i = 0;
    while i < INITIAL_CX.len() {
        cx[i] = INITIAL_CX[i];
        i += 1;
    }
    cx
};

/// The byte on a list that stands for a run of quiet columns, each a
/// decision of 0 in the run-length context, with their count less one in
/// its low six bits; with [`ONE`] as well, the first decisions of a column
/// in run-length mode whose first row has a bit of the plane. Any other
/// byte is a decision: its context times two, and its symbol.
const RUN: u8 = 0x80;

/// With [`RUN`], the byte that stands for a decision of 1 in the
/// run-length context and the first row, 0, in two decisions in the
/// uniform context: the first decisions of a column in run-length mode
/// whose first row has a bit of the plane, which leaves no place for them
/// a byte each before that sample's sign.
const ONE: u8 = 0x40;

/// The most quiet columns a byte of [`RUN`] stands for.
const MOST_QUIET: u32 = 64;

/// For each sample of a word, the byte it takes in its zero coding place
/// where it is its column's first with a bit of the plane, the column in
/// run-length mode: [`ONE`] in the first row, and in the others the second
/// uniform decision, the row's low bit, the first row's places having
/// taken the decision of 1 and the first uniform one.
const HEADERS: [u8; 64] = {
    let mut h = [0; 64];
    let mut p = 0;
    while p < 64 {
        h[p] = if p.is_multiple_of(4) {
            RUN | ONE
        } else {
            (CTX_UNIFORM << 1) as u8 | (p & 1) as u8
        };
        p += 1;
    }
    h
};

/// For each sample of a word, the byte of a map word that holds its
/// column's four bits: where a vector holds the map word in each eight of
/// its bytes, the byte of its 16 that a shuffle within them takes.
const NIBBLE_BYTES: [u8; 64] = {
    let mut b = [0; 64];
    let mut p = 0;
    while p < 64 {
        b[p] = (p / 8) as u8;
        p += 1;
    }
    b
};

/// The first rows of the columns of a word whose four bits lie high in
/// their byte of a map word: the odd ones.
const ODD_COLUMNS: u64 = 0x1010_1010_1010_1010;

/// The bytes a list may take past a pass's decisions: a compress stores
/// 64 bytes where it closes up as few as none.
const SLACK: usize = 64;

/// Word `k` of a map.
#[inline(always)]
const fn at(k: usize) -> usize {
    k & (MAP - 1)
}

/// Byte `n` of a list, which a compress may store 64 bytes from.
#[inline(always)]
const fn on(n: usize) -> usize {
    n & (LIST - 1)
}

/// In each sample's place, the sample above it: `m`'s, and in the first
/// row, the last row of `up`, the word above.
#[inline(always)]
const fn north(m: u64, up: u64) -> u64 {
    (m << 1 & !TOP) | (up >> 3 & TOP)
}

/// In each sample's place, the sample below it: `m`'s, and in the last
/// row, the first row of `down`, the word below.
#[inline(always)]
const fn south(m: u64, down: u64) -> u64 {
    (m >> 1 & !BOTTOM) | (down << 3 & BOTTOM)
}

/// In each sample's place, the sample before it in its row: `m`'s, and in
/// the first column, the last column of `before`, the word before.
#[inline(always)]
const fn west(m: u64, before: u64) -> u64 {
    m << 4 | before >> 60
}

/// In each sample's place, the sample after it in its row: `m`'s, and in
/// the last column, the first column of `after`, the word after.
#[inline(always)]
const fn east(m: u64, after: u64) -> u64 {
    m >> 4 | after << 60
}

/// The samples of a word that come after one of `m`'s in the scan and
/// border it: the one below it, and the next column's three beside it.
#[inline(always)]
const fn later(m: u64) -> u64 {
    (m << 1 & !TOP) | (m << 3 & !BOTTOM) | m << 4 | (m << 5 & !TOP)
}

/// The samples of a word with a sample of `m` in or above or below them,
/// those of `up` and `down`, the words above and below, included.
#[inline(always)]
const fn upright(m: u64, up: u64, down: u64) -> u64 {
    m | north(m, up) | south(m, down)
}

/// The columns of a word with anything in `m`, at their first row.
#[inline(always)]
const fn columns(m: u64) -> u64 {
    (m | m >> 1 | m >> 2 | m >> 3) & TOP
}

/// The four samples of each column `c` has at its first row.
#[inline(always)]
const fn spread(c: u64) -> u64 {
    c | c << 1 | c << 2 | c << 3
}

/// The first sample of each column that `m` has a sample of.
#[inline(always)]
const fn lowest(m: u64) -> u64 {
    m & !((m << 1 & !TOP) | (m << 2 & !(TOP | TOP << 1)) | (m << 3 & BOTTOM))
}

/// For each column of a word, how many columns of `c` end at it one after
/// another, in the column's four bits: `c` has a column at its first row,
/// and fewer than all 16.
#[inline(always)]
const fn spans(c: u64) -> u64 {
    // Counts of up to `w` columns, `w` doubling from 1, and the columns
    // that end `w` of `c` in a row: there a count takes the count `w`
    // columns before it too.
    let (mut count, mut full) = (c, c);
    let mut shift = 4;
    while shift < 64 {
        count += count << shift & spread(full);
        full &= full << shift;
        shift *= 2;
    }
    count
}

/// For each column of a word, in its first row, the byte for the run of
/// quiet columns that `spans` counts ending there, with `joined` columns
/// more in the column of `lead`: a byte of [`RUN`], or for a run of one,
/// the decision itself. The other bytes are not meaningful.
#[inline(always)]
fn run_bytes<S: Simd>(simd: S, spans: u64, lead: u64, joined: u32) -> u8x64<S> {
    let held = u64x8::splat(simd, spans).to_bytes();
    let bytes = simd.swizzle_dyn_within_blocks_u8x64(held, u8x64::from_slice(simd, &NIBBLE_BYTES));
    let counts = mask8x64::from_bitmask(simd, ODD_COLUMNS).select(bytes >> 4, bytes)
        & u8x64::splat(simd, 0xF);
    let counts = counts
        + mask8x64::from_bitmask(simd, lead)
            .select(u8x64::splat(simd, joined as u8), u8x64::splat(simd, 0));
    let one = counts.simd_eq(u8x64::splat(simd, 1));
    one.select(
        u8x64::splat(simd, (CTX_RUN << 1) as u8),
        counts + u8x64::splat(simd, RUN - 1),
    )
}

/// The words of a map around a word: above and below it, before and after
/// it, and those to either side of the words above and below.
#[derive(Clone, Copy)]
struct Near {
    up: u64,
    down: u64,
    before: u64,
    after: u64,
    up_before: u64,
    up_after: u64,
    down_before: u64,
    down_after: u64,
}

impl Near {
    /// The words around word `k` of `map`, whose stripes are `pitch` words
    /// apart; with none below where `causal`, for a vertically causal
    /// block's significance, which takes no account of the stripe below
    /// (D.7).
    #[inline(always)]
    fn of(map: &[u64; MAP], k: usize, pitch: usize, causal: bool) -> Self {
        let (down, down_before, down_after) = if causal {
            (0, 0, 0)
        } else {
            (
                map[at(k + pitch)],
                map[at(k + pitch - 1)],
                map[at(k + pitch + 1)],
            )
        };
        Self {
            up: map[at(k - pitch)],
            down,
            before: map[at(k - 1)],
            after: map[at(k + 1)],
            up_before: map[at(k - pitch - 1)],
            up_after: map[at(k - pitch + 1)],
            down_before,
            down_after,
        }
    }

    /// The samples of a word with a significant neighbour, the word's own
    /// significant samples being `own` and those around it as in `self`.
    #[inline(always)]
    const fn neighbours(&self, own: u64) -> u64 {
        let here = upright(own, self.up, self.down);
        let before = upright(self.before, self.up_before, self.down_before);
        let after = upright(self.after, self.up_after, self.down_after);
        north(own, self.up) | south(own, self.down) | west(here, before) | east(here, after)
    }

    /// The rows above and below the word's stripe, a flag a column at its
    /// first row; and those of the words before and after it.
    #[inline(always)]
    const fn rims(&self) -> (u64, u64, u64) {
        (
            (self.up >> 3 & TOP) | (self.down & TOP),
            (self.up_before >> 3 & TOP) | (self.down_before & TOP),
            (self.up_after >> 3 & TOP) | (self.down_after & TOP),
        )
    }
}

/// The significance each sample of a word sees in its eight neighbours, a
/// map each.
#[derive(Clone, Copy)]
struct Around {
    n: u64,
    s: u64,
    w: u64,
    e: u64,
    nw: u64,
    ne: u64,
    sw: u64,
    se: u64,
}

impl Around {
    /// What each sample of a word sees around it when it is coded: the
    /// word's samples before it as `seen` has them and those after as
    /// `own` does, and the words around it as `near` has them.
    #[inline(always)]
    const fn of(seen: u64, own: u64, near: &Near) -> Self {
        Self {
            n: north(seen, near.up),
            s: south(own, near.down),
            w: west(seen, near.before),
            e: east(own, near.after),
            nw: west(north(seen, near.up), north(near.before, near.up_before)),
            ne: east(north(own, near.up), north(near.after, near.up_after)),
            sw: west(south(seen, near.down), south(near.before, near.down_before)),
            se: east(south(own, near.down), south(near.after, near.down_after)),
        }
    }

    /// The zero coding context (Table D.1) of each sample, as four maps of
    /// the context's bits from the lowest, for a band of orientation
    /// `orient`: 0 for LL and LH, 1 for HL, 2 for HH.
    #[inline(always)]
    const fn zero_contexts(&self, orient: u8) -> [u64; 4] {
        // HL takes the vertical neighbours where LL and LH take the
        // horizontal ones.
        let (h0, h1, v0, v1) = if orient == 1 {
            (self.n, self.s, self.w, self.e)
        } else {
            (self.w, self.e, self.n, self.s)
        };
        // Two horizontal neighbours, or one; the same of the vertical.
        let (h2, h1) = (h0 & h1, h0 ^ h1);
        let (v2, v1) = (v0 & v1, v0 ^ v1);
        // The diagonal ones, d = d0 + 2u with u from 0 to 2: u is 1 where
        // `u1` and 2 where `u2`.
        let (a1, a2) = (self.nw ^ self.ne, self.nw & self.ne);
        let (b1, b2) = (self.sw ^ self.se, self.sw & self.se);
        let d0 = a1 ^ b1;
        let u1 = a2 ^ b2 ^ (a1 & b1);
        let u2 = a2 & b2;
        let d_1 = self.nw | self.ne | self.sw | self.se;
        let d_2 = u1 | u2;
        if orient == 2 {
            let hv_1 = h2 | h1 | v2 | v1;
            let hv_2 = h2 | v2 | (h1 & v1);
            let d_3 = u2 | (u1 & d0);
            let (d2, d1, none) = (u1 & !d0, !d_2 & d0, !d_1);
            [
                !d_3 & ((d2 & hv_1) | (d1 & (hv_2 | !hv_1)) | (none & hv_1 & !hv_2)),
                !d_3 & (d2 | (d1 & !hv_1) | (none & hv_2)),
                !d_3 & (d2 | (d1 & hv_1)),
                d_3,
            ]
        } else {
            let v_1 = v2 | v1;
            [
                !h2 & ((h1 & (v_1 | !d_1)) | (!h1 & !v2 & (v1 | (!d_2 & d_1)))),
                !h2 & ((h1 & (v_1 | d_1)) | (!h1 & !v2 & (v1 | d_2))),
                !h2 & (h1 | v2),
                h2,
            ]
        }
    }

    /// The sign context (Table D.3) of each sample, from its four nearest
    /// neighbours' significance and their signs `signs` (above, below,
    /// before and after it): three maps of the context's offset from the
    /// first sign context from its lowest bit, and a map of the samples
    /// whose sign is coded flipped.
    #[inline(always)]
    const fn sign_contexts(&self, signs: [u64; 4]) -> ([u64; 3], u64) {
        let [n, s, w, e] = signs;
        let (np, nm) = (self.n & !n, self.n & n);
        let (sp, sm) = (self.s & !s, self.s & s);
        let (wp, wm) = (self.w & !w, self.w & w);
        let (ep, em) = (self.e & !e, self.e & e);
        // Where each sum, clamped to one, is 1 and where it is -1.
        let (hp, hm) = ((wp & !em) | (ep & !wm), (wm & !ep) | (em & !wp));
        let (vp, vm) = ((np & !sm) | (sp & !nm), (nm & !sp) | (sm & !np));
        // A negative horizontal sum, or none and a negative vertical one,
        // is taken as its opposite, the sign then flipped.
        let flip = hm | (!hp & vm);
        let h = hp | hm;
        let (up, down) = ((flip & vm) | (!flip & vp), (flip & vp) | (!flip & vm));
        ([(h & !up & !down) | (!h & up), h & !up, h & up], flip)
    }
}

/// A vector's lanes of words of `map`, from word `k`.
#[inline(always)]
fn words<S: Simd, V: SimdInt<S, Element = u64>>(simd: S, map: &[u64; MAP], k: usize) -> V {
    V::from_slice(simd, &map[k..k + V::LEN])
}

/// [`upright`] of a vector's words at once.
#[inline(always)]
fn uprights<S: Simd, V: SimdInt<S, Element = u64>>(m: V, up: V, down: V) -> V {
    m | ((m << 1) & !TOP) | ((up >> 3) & TOP) | ((m >> 1) & !BOTTOM) | ((down << 3) & BOTTOM)
}

/// [`Near::neighbours`] of a vector's words of the map of significant
/// samples `sig`, from word `k`: each word's own samples and those around
/// it as `sig` has them, whose stripes are `pitch` words apart, with none
/// below where `causal`, as [`Near::of`] takes them.
#[inline(always)]
fn neighbours<S: Simd, V: SimdInt<S, Element = u64>>(
    simd: S,
    sig: &[u64; MAP],
    k: usize,
    pitch: usize,
    causal: bool,
) -> V {
    let own: V = words(simd, sig, k);
    let up: V = words(simd, sig, k - pitch);
    let (down, down_before, down_after) = if causal {
        let none = V::simd_from(simd, 0);
        (none, none, none)
    } else {
        (
            words(simd, sig, k + pitch),
            words(simd, sig, k + pitch - 1),
            words(simd, sig, k + pitch + 1),
        )
    };
    let north = ((own << 1) & !TOP) | ((up >> 3) & TOP);
    let south = ((own >> 1) & !BOTTOM) | ((down << 3) & BOTTOM);
    let here = own | north | south;
    let before = uprights(
        words(simd, sig, k - 1),
        words(simd, sig, k - pitch - 1),
        down_before,
    );
    let after = uprights(
        words(simd, sig, k + 1),
        words(simd, sig, k - pitch + 1),
        down_after,
    );
    north | south | (here << 4) | (before >> 60) | (here >> 4) | (after << 60)
}

/// The signs of the four nearest neighbours of each sample of word `k` of
/// the map of signs `neg`: above, below, before and after it.
#[inline(always)]
fn signs(neg: &[u64; MAP], k: usize, pitch: usize) -> [u64; 4] {
    let own = neg[at(k)];
    [
        north(own, neg[at(k - pitch)]),
        south(own, neg[at(k + pitch)]),
        west(own, neg[at(k - 1)]),
        east(own, neg[at(k + 1)]),
    ]
}

/// The bits of `a` and `b` one after the other, `a`'s first, as the zips
/// of two vectors lie: those of the first 32 samples, and of the last.
#[inline(always)]
fn interleave<S: Simd>(simd: S, a: u64, b: u64) -> (u64, u64) {
    let (one, none) = (u8x64::splat(simd, 1), u8x64::splat(simd, 0));
    let a = mask8x64::from_bitmask(simd, a).select(one, none);
    let b = mask8x64::from_bitmask(simd, b).select(one, none);
    (
        simd.zip_low_u8x64(a, b).simd_ne(none).to_bitmask(),
        simd.zip_high_u8x64(a, b).simd_ne(none).to_bitmask(),
    )
}

/// A byte for each of a word's 64 samples: `base`, plus each map's weight
/// where the map has the sample.
#[inline(always)]
fn bytes<S: Simd, const N: usize>(simd: S, base: u8, maps: [(u64, u8); N]) -> u8x64<S> {
    let zero = u8x64::splat(simd, 0);
    let mut v = u8x64::splat(simd, base);
    for (map, weight) in maps {
        v += mask8x64::from_bitmask(simd, map).select(u8x64::splat(simd, weight), zero);
    }
    v
}

/// Puts the bytes of `v` that `chosen` names, a bit each, onto `list` from
/// `n`, in order, and moves `n` past them; `list` has 64 bytes of room
/// beyond them. Where the instruction set has a compress of 64 bytes, by
/// one, which costs less than four of 16; otherwise 16 at a time
/// ([`put16`]).
#[inline(always)]
fn put<S: Simd>(simd: S, list: &mut [u8; ROOM], n: &mut usize, v: u8x64<S>, chosen: u64) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if simd.level().as_avx512().is_some() {
        let i = on(*n);
        v.compress(mask8x64::from_bitmask(simd, chosen))
            .store_slice(&mut list[i..i + 64]);
        *n += chosen.count_ones() as usize;
        return;
    }
    let (low, high) = v.split();
    let (a, b) = low.split();
    let (c, d) = high.split();
    put16(simd, list, n, a, chosen);
    put16(simd, list, n, b, chosen >> 16);
    put16(simd, list, n, c, chosen >> 32);
    put16(simd, list, n, d, chosen >> 48);
}

/// [`put`] of 16 bytes, by the low 16 bits of `chosen`, for instruction
/// sets without a compress: eight bytes at a time by a shuffle from
/// [`CLOSE`], each stored whole after those before it. A compress made of
/// shuffles costs about twice as much, with a shuffle more to splice its
/// halves and the bits of its mask put in a vector and taken back out.
#[inline(always)]
fn put16<S: Simd>(simd: S, list: &mut [u8; ROOM], n: &mut usize, v: u8x16<S>, chosen: u64) {
    let chosen = chosen & 0xFFFF;
    let (low, high) = ((chosen & 0xFF) as usize, (chosen >> 8) as usize);
    let i = on(*n);
    let places = u8x16::from_slice(simd, &CLOSE[8 * low..8 * low + 16]);
    simd.swizzle_dyn_u8x16(v, places)
        .store_slice(&mut list[i..i + 16]);
    *n += low.count_ones() as usize;
    let i = on(*n);
    let places = u8x16::from_slice(simd, &CLOSE[8 * high..8 * high + 16]) + u8x16::splat(simd, 8);
    simd.swizzle_dyn_u8x16(v, places)
        .store_slice(&mut list[i..i + 16]);
    *n += high.count_ones() as usize;
}

/// For each eight bits, the places of the lanes of eight that they name,
/// one after another from the first: eight bytes each, and eight more for
/// a load of 16 from the last.
static CLOSE: [u8; 8 * 256 + 8] = {
    let mut close = [0; 8 * 256 + 8];
    let mut chosen = 0;
    while chosen < 256 {
        let (mut lane, mut to) = (0, 0);
        while lane < 8 {
            if chosen >> lane & 1 != 0 {
                close[8 * chosen + to] = lane as u8;
                to += 1;
            }
            lane += 1;
        }
        chosen += 1;
    }
    close
};

/// Puts `quiet` columns on `list` from `n`, as bytes of [`RUN`] or, for
/// one alone, its decision, and moves `n` past them.
#[inline(always)]
fn flush(list: &mut [u8; ROOM], n: &mut usize, quiet: &mut u32) {
    while *quiet > 0 {
        let take = (*quiet).min(MOST_QUIET);
        list[on(*n)] = if take == 1 {
            (CTX_RUN << 1) as u8
        } else {
            RUN | (take - 1) as u8
        };
        *n += 1;
        *quiet -= take;
    }
}

/// Codes a list of decisions, none a run.
#[inline(always)]
fn code(mq: &mut MqEncoder, out: &mut Vec<u8>, cx: &mut [Cx; CONTEXTS], list: &[u8]) {
    for &d in list {
        mq.encode(
            out,
            &mut cx[usize::from(d >> 1) & (CONTEXTS - 1)],
            u32::from(d & 1),
        );
    }
}

/// Codes the first decisions of a column in run-length mode whose first
/// row has a bit of the plane ([`ONE`]): a 1 in the run-length context,
/// and that row, 0, in two uniform decisions. Out of line, and by value:
/// such columns are few, and a call that took the encoder's address would
/// keep its registers in memory through the whole loop that codes a list.
#[inline(never)]
fn first_row(mut mq: MqEncoder, out: &mut Vec<u8>, cx: &mut [Cx; CONTEXTS]) -> MqEncoder {
    mq.encode(out, &mut cx[CTX_RUN], 1);
    mq.encode(out, &mut cx[CTX_UNIFORM], 0);
    mq.encode(out, &mut cx[CTX_UNIFORM], 0);
    mq
}

/// Codes a list of decisions, runs of quiet columns, and the first
/// decisions of columns in run-length mode whose first row has a bit of
/// the plane.
#[inline(always)]
fn code_runs(mq: &mut MqEncoder, out: &mut Vec<u8>, cx: &mut [Cx; CONTEXTS], list: &[u8]) {
    for &d in list {
        if d & RUN != 0 {
            if d & ONE == 0 {
                mq.encode_zeros(out, &mut cx[CTX_RUN], u32::from(d & !RUN) + 1);
            } else {
                *mq = first_row(*mq, out, cx);
            }
        } else {
            mq.encode(
                out,
                &mut cx[usize::from(d >> 1) & (CONTEXTS - 1)],
                u32::from(d & 1),
            );
        }
    }
}

/// The place in its word of the last sample `rest` has, which it then
/// has no more.
///
/// A sum takes its samples in any order, and so from the last, by lzcnt:
/// tzcnt on a Zen 5 waits for the register it writes, which in a loop over
/// a word's samples holds what the previous sample's load made of it.
#[inline(always)]
fn last(rest: &mut u64) -> usize {
    let lz = rest.leading_zeros();
    *rest &= !(1 << 63 >> lz);
    (63 - lz) as usize
}

/// The sum of the magnitudes below the plane above bit `shift` of the
/// samples `of` names among a word's samples `word`, a sample at a time:
/// for 64-bit magnitudes, whose deep blocks are few.
#[inline(always)]
fn sum<M: Magnitude>(word: &[M], of: u64, shift: u32) -> M::Wide {
    let mut t = M::Wide::default();
    let mut rest = of;
    while rest != 0 {
        t += word[last(&mut rest) & 63].below(shift);
    }
    t
}

/// The sum of a vector's lanes.
#[inline(always)]
fn total<S: Simd>(v: u32x16<S>) -> u64 {
    let (a, b) = v.split();
    let (c, d) = (a + b).split();
    (c + d).as_array().iter().map(|&x| u64::from(x)).sum()
}

/// Puts on `list` from `n` the decisions of the samples `of` of a word, in
/// order, and moves `n` past them: each sample's byte of `zero`, and where
/// it is among `new`, its byte of the sign bytes after it. `pairs` are the
/// bytes of `zero` and of the sign bytes lane by lane, in two vectors,
/// made where any sample is among `new`.
#[inline(always)]
fn entries<S: Simd>(
    simd: S,
    list: &mut [u8; ROOM],
    n: &mut usize,
    zero: u8x64<S>,
    pairs: (u8x64<S>, u8x64<S>),
    of: u64,
    new: u64,
) {
    let new = new & of;
    if new == 0 {
        put(simd, list, n, zero, of);
    } else {
        let (low, high) = interleave(simd, of, new);
        put(simd, list, n, pairs.0, low);
        put(simd, list, n, pairs.1, high);
    }
}

/// A quantised coefficient: its magnitude, with its sign in the top bit,
/// in 32 bits or, for deeper code-blocks, 64.
pub(crate) trait Magnitude: Copy + Default + 'static {
    /// The sums of the figures of a pass's decisions.
    type Wide: Copy + Default + std::ops::AddAssign + Figures;
    /// 1 where the coefficient is negative.
    fn sign(self) -> u32;
    /// The magnitude, without the sign.
    fn magnitude(self) -> u64;
    /// The magnitude below the plane above bit `shift`.
    fn below(self, shift: u32) -> Self::Wide;
    /// The magnitudes as 32-bit ones, where they are.
    fn narrow(data: &[Self]) -> Option<&[u32]>;
    /// Takes the 64 samples of a word, the first 16 of four rows `w` apart
    /// from the start of `rows`, into `word` in the order of the scan, and
    /// gives their signs: a map.
    fn take<S: Simd>(simd: S, rows: &[Self], w: usize, word: &mut [Self]) -> u64;
    /// Bit `shift` of each of the 64 samples of a word, in the order of the
    /// scan: a map.
    fn bits<S: Simd>(simd: S, word: &[Self], shift: u32) -> u64;
    /// Running sums of the magnitudes below the plane of a pass's
    /// decisions, kept as the instruction set holds them until the pass
    /// ends: a figure `t` is twice one, plus `half`.
    type Sums<S: Simd>: Copy;
    /// Sums of no magnitudes.
    fn no_sums<S: Simd>(simd: S) -> Self::Sums<S>;
    /// Adds to each of `sums` the magnitudes below the plane above bit
    /// `shift` of the samples the same one of `of` names among a word's 64
    /// samples. A pass adds a sample's magnitude to a sum once at most.
    fn add_sums<S: Simd, const N: usize>(
        simd: S,
        sums: &mut [Self::Sums<S>; N],
        word: &[Self],
        shift: u32,
        of: [u64; N],
    );
    /// The sum of the figures `t` of `n` decisions whose magnitudes below
    /// the plane `sums` holds: twice those, and `half` for each.
    fn sums<S: Simd>(sums: Self::Sums<S>, n: u64, half: u32) -> Self::Wide;
    /// The buffer of `scan` that holds magnitudes of this width.
    fn buffer(scan: &mut Scan) -> &mut Vec<Self>;
}

impl Magnitude for u32 {
    type Wide = u64;
    #[inline(always)]
    fn sign(self) -> u32 {
        self >> 31
    }
    #[inline(always)]
    fn magnitude(self) -> u64 {
        u64::from(self & !NEG)
    }
    #[inline(always)]
    fn below(self, shift: u32) -> u64 {
        u64::from(self & !NEG & ((2u32 << shift) - 1))
    }
    #[inline(always)]
    fn narrow(data: &[u32]) -> Option<&[u32]> {
        Some(data)
    }
    /// By vectors: the rows' samples interleaved in pairs of rows, and the
    /// pairs interleaved, give each column's four samples one after
    /// another.
    #[inline(always)]
    fn take<S: Simd>(simd: S, rows: &[u32], w: usize, word: &mut [u32]) -> u64 {
        // Not by closures, which the optimiser may leave out of line,
        // compiled without the instruction set.
        let r0 = u32x16::from_slice(simd, &rows[..16]);
        let r1 = u32x16::from_slice(simd, &rows[w..w + 16]);
        let r2 = u32x16::from_slice(simd, &rows[2 * w..2 * w + 16]);
        let r3 = u32x16::from_slice(simd, &rows[3 * w..3 * w + 16]);
        let (a, b) = simd.interleave_u32x16(r0, r1);
        let (c, d) = simd.interleave_u32x16(r2, r3);
        let (a, b) = (
            u64x8::from_bytes(a.to_bytes()),
            u64x8::from_bytes(b.to_bytes()),
        );
        let (c, d) = (
            u64x8::from_bytes(c.to_bytes()),
            u64x8::from_bytes(d.to_bytes()),
        );
        let (first, second) = simd.interleave_u64x8(a, c);
        let (third, fourth) = simd.interleave_u64x8(b, d);
        let quarters = [first, second, third, fourth];
        let neg = u32x16::splat(simd, NEG);
        let mut signs = 0;
        for (q, quarter) in quarters.into_iter().enumerate() {
            let v = u32x16::from_bytes(quarter.to_bytes());
            v.store_slice(&mut word[16 * q..16 * q + 16]);
            signs |= v.simd_ge(neg).to_bitmask() << (16 * q);
        }
        signs
    }
    /// Sixteen samples at a time.
    #[inline(always)]
    fn bits<S: Simd>(simd: S, word: &[u32], shift: u32) -> u64 {
        let (bit, zero) = (u32x16::splat(simd, 1 << shift), u32x16::splat(simd, 0));
        let mut map = 0;
        for q in 0..4 {
            let v = u32x16::from_slice(simd, &word[16 * q..16 * q + 16]);
            map |= (v & bit).simd_ne(zero).to_bitmask() << (16 * q);
        }
        map
    }
    /// Sums in 16 lanes: a lane takes one of the 4096 samples of a block
    /// at most once in a pass. Magnitudes below the plane above bit 18 or
    /// lower are below 2^19, and their sums below 2^31; deeper ones are
    /// summed in two halves of 16 bits, the low halves' in the first
    /// vector and the high halves' in the second, neither passing 2^28.
    type Sums<S: Simd> = [u32x16<S>; 2];
    #[inline(always)]
    fn no_sums<S: Simd>(simd: S) -> [u32x16<S>; 2] {
        [u32x16::splat(simd, 0); 2]
    }
    /// Sixteen samples at a time.
    #[inline(always)]
    fn add_sums<S: Simd, const N: usize>(
        simd: S,
        sums: &mut [[u32x16<S>; 2]; N],
        word: &[u32],
        shift: u32,
        of: [u64; N],
    ) {
        let below = u32x16::splat(simd, (2u32 << shift) - 1);
        let (low, zero) = (u32x16::splat(simd, 0xFFFF), u32x16::splat(simd, 0));
        for q in 0..4 {
            let v = u32x16::from_slice(simd, &word[16 * q..16 * q + 16]) & below;
            for i in 0..N {
                let chosen = mask32x16::from_bitmask(simd, of[i] >> (16 * q)).select(v, zero);
                if shift <= 18 {
                    sums[i][0] += chosen;
                } else {
                    sums[i][0] += chosen & low;
                    sums[i][1] += chosen >> 16;
                }
            }
        }
    }
    #[inline(always)]
    fn sums<S: Simd>([lows, highs]: [u32x16<S>; 2], n: u64, half: u32) -> u64 {
        2 * (total(lows) + (total(highs) << 16)) + n * u64::from(half)
    }
    #[inline(always)]
    fn buffer(scan: &mut Scan) -> &mut Vec<u32> {
        &mut scan.narrow
    }
}

impl Magnitude for u64 {
    type Wide = u128;
    #[inline(always)]
    fn sign(self) -> u32 {
        (self >> 63) as u32
    }
    #[inline(always)]
    fn magnitude(self) -> u64 {
        self & !(1 << 63)
    }
    #[inline(always)]
    fn below(self, shift: u32) -> u128 {
        u128::from(self & !(1 << 63) & ((2u64 << shift) - 1))
    }
    #[inline(always)]
    fn narrow(_: &[u64]) -> Option<&[u32]> {
        None
    }
    /// A sample at a time: the deep blocks these are for are few.
    #[inline(always)]
    fn take<S: Simd>(_: S, rows: &[u64], w: usize, word: &mut [u64]) -> u64 {
        let mut signs = 0;
        for r in 0..4 {
            for (x, &v) in rows[r * w..r * w + 16].iter().enumerate() {
                let p = (4 * x + r) & 63;
                word[p] = v;
                signs |= u64::from(v.sign()) << p;
            }
        }
        signs
    }
    /// A sample at a time: the deep blocks these are for are few.
    #[inline(always)]
    fn bits<S: Simd>(_: S, word: &[u64], shift: u32) -> u64 {
        let mut map = 0;
        for (p, &v) in word.iter().enumerate() {
            map |= (v >> shift & 1) << (p & 63);
        }
        map
    }
    type Sums<S: Simd> = u128;
    #[inline(always)]
    fn no_sums<S: Simd>(_: S) -> u128 {
        0
    }
    #[inline(always)]
    fn add_sums<S: Simd, const N: usize>(
        _: S,
        sums: &mut [u128; N],
        word: &[u64],
        shift: u32,
        of: [u64; N],
    ) {
        for i in 0..N {
            sums[i] += sum(word, of[i], shift);
        }
    }
    #[inline(always)]
    fn sums<S: Simd>(sums: u128, n: u64, half: u32) -> u128 {
        2 * sums + u128::from(n) * u128::from(half)
    }
    #[inline(always)]
    fn buffer(scan: &mut Scan) -> &mut Vec<u64> {
        &mut scan.wide
    }
}

/// The samples of a block in the order of the scan, 64 to a word of a
/// map, the words of each stripe in turn: as 32-bit magnitudes, or 64-bit
/// ones.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    narrow: Vec<u32>,
    wide: Vec<u64>,
}

/// What the sums of a pass's figures give: the squared error it removed.
pub(crate) trait Figures: Sized {
    /// The squared error a pass whose decisions sum to `acc` removed at
    /// `plane`, in units of the step's square, for magnitudes with `frac`
    /// fraction bits.
    fn gain(acc: &Acc<Self>, plane: u32, frac: u32, reversible: bool) -> f64;
}

/// The largest code-block side the coder takes, and the most samples.
pub(crate) const MAX_BLOCK_SIDE: usize = 1024;
pub(crate) const MAX_BLOCK_AREA: usize = 4096;

/// One coded pass: the bytes from the block's start that a decoder needs
/// to decode every pass up to it, and the squared error it removes, in
/// units of the step's square.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PassOut {
    pub(crate) len: u32,
    pub(crate) gain: f64,
}

/// A code-block to code.
pub(crate) struct Job<'a, M = u32> {
    /// Magnitudes, the sign in their top bit, row after row.
    pub(crate) data: &'a [M],
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) orient: Orient,
    /// Bit-planes to code: the highest set bit of any magnitude above its
    /// fraction bits, plus one.
    pub(crate) planes: u32,
    /// Coding passes to code, at most `3 * planes - 2`.
    pub(crate) passes: u32,
    pub(crate) reversible: bool,
    /// Fraction bits below plane 0 in each magnitude.
    pub(crate) frac: u32,
    /// Where coding may stop: after a bit-plane whose passes remove less
    /// weighted squared error per byte than this, the planes below it, which
    /// remove less still, are not coded. A plane that removes none says
    /// nothing of those below it: refinement can add error to coefficients
    /// that sat at the middle of their interval, and the planes after it
    /// still remove plenty. 0 codes every pass.
    pub(crate) stop: f64,
    /// The weight of a unit squared error in the band, for `stop`.
    pub(crate) weight: f64,
    /// The code-block style (T.800 Table A.19).
    pub(crate) style: u8,
}

/// A code-block coder, holding its buffers between blocks.
#[derive(Debug, Default)]
pub(crate) struct Coder {
    /// The block's maps, one after another.
    maps: Vec<u64>,
    scan: Scan,
    /// A pass's decisions.
    list: Vec<u8>,
    snaps: Vec<Snapshot>,
    marks: Vec<u32>,
    lens: Vec<u32>,
}

impl Coder {
    /// Codes `job` onto the end of `out`, one [`PassOut`] per pass onto
    /// `passes`, at instruction set level `level`, leaving only the bytes
    /// its last pass needs.
    ///
    /// Gives the least slope of a bit-plane that the job's `stop` let
    /// coding go on past, infinity where there was none: with any `stop`
    /// up to it the block is coded to the same bytes and passes, since
    /// coding would stop nowhere sooner, and where it stopped it stops
    /// still. An encode spread over threads codes a block before the bound
    /// on the last layer's threshold is known for it, and by this tells
    /// whether the bound it came to would have coded the block otherwise.
    pub(crate) fn code<M: Magnitude>(
        &mut self,
        level: Level,
        job: &Job<'_, M>,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
    ) -> f64 {
        let (w, h) = (job.width, job.height);
        debug_assert!(
            w <= MAX_BLOCK_SIDE && h <= MAX_BLOCK_SIDE && w * h <= MAX_BLOCK_AREA,
            "a code-block of {w}x{h}, larger than Part 1 has"
        );
        if job.planes == 0 || job.passes == 0 || w == 0 || h == 0 {
            return f64::INFINITY;
        }
        let stripes = h.div_ceil(4);
        let groups = w.div_ceil(GROUP);
        // A padding word either side of each stripe, and a padding stripe
        // above and below.
        let pitch = groups + 2;
        let size = (stripes + 2) * pitch;
        debug_assert!(
            size <= MAP,
            "a code-block of {w}x{h} takes maps of {size} words"
        );
        if self.maps.len() < MAPS * MAP {
            self.maps.resize(MAPS * MAP, 0);
        }
        for map in self.maps.as_chunks_mut::<MAP>().0 {
            map[..size].fill(0);
        }
        let room = "room for the maps";
        let (sig, rest) = self.maps.split_first_chunk_mut::<MAP>().expect(room);
        let (neg, rest) = rest.split_first_chunk_mut::<MAP>().expect(room);
        let (inside, rest) = rest.split_first_chunk_mut::<MAP>().expect(room);
        let (refined, rest) = rest.split_first_chunk_mut::<MAP>().expect(room);
        let (visited, rest) = rest.split_first_chunk_mut::<MAP>().expect(room);
        let bits = rest.first_chunk_mut::<MAP>().expect(room);
        let scan = M::buffer(&mut self.scan);
        let words = stripes * groups;
        if scan.len() < 64 * words {
            scan.resize(64 * words, M::default());
        }
        let scan = &mut scan[..64 * words];
        let data = &job.data[..w * h];
        dispatch!(level, simd => take(simd, data, w, h, scan, neg, inside));
        // The most bytes a pass lists: two a sample, the first decisions of
        // a column in run-length mode among them, and a byte for a run of
        // quiet columns, whose samples list none.
        debug_assert!(
            3 * w * h + SLACK <= LIST,
            "a list for a code-block of {w}x{h}"
        );
        if self.list.len() < ROOM {
            self.list.resize(ROOM, 0);
        }
        let mut b = Block {
            sig,
            neg,
            inside,
            refined,
            visited,
            bits,
            size,
            scan,
            list: self
                .list
                .first_chunk_mut::<ROOM>()
                .expect("room for a list"),
            snaps: &mut self.snaps,
            marks: &mut self.marks,
            lens: &mut self.lens,
            groups,
            pitch,
            stripes,
            // LL and LH share zero coding contexts (Table D.1).
            orient: match job.orient {
                Orient::Ll | Orient::Lh => 0,
                Orient::Hl => 1,
                Orient::Hh => 2,
            },
            plane: 0,
            shift: 0,
            frac: job.frac,
            half: u32::from(!job.reversible),
            vcausal: job.style & block_style::VCAUSAL != 0,
            acc: Acc::default(),
        };
        dispatch!(level, simd => b.passes(simd, out, passes, job))
    }
}

/// Takes the samples of a block `w` by `h`, `data`, into the order of the
/// scan, `scan`, and the signs and the samples the block has into their
/// maps: a word of four whole rows of 16 by vectors, and a word at the
/// block's edge a sample at a time, the places it lacks samples for 0.
#[inline(always)]
fn take<S: Simd, M: Magnitude>(
    simd: S,
    data: &[M],
    w: usize,
    h: usize,
    scan: &mut [M],
    neg: &mut [u64; MAP],
    inside: &mut [u64; MAP],
) {
    let (stripes, groups) = (h.div_ceil(4), w.div_ceil(GROUP));
    let pitch = groups + 2;
    for s in 0..stripes {
        let rows = (h - 4 * s).min(4);
        for g in 0..groups {
            let x0 = g * GROUP;
            let n = (w - x0).min(GROUP);
            let i = s * groups + g;
            let word = &mut scan[64 * i..64 * i + 64];
            let signs = if rows == 4 && n == GROUP {
                M::take(simd, &data[4 * s * w + x0..], w, word)
            } else {
                word.fill(M::default());
                let mut signs = 0;
                for r in 0..rows {
                    let row = &data[(4 * s + r) * w + x0..][..n];
                    for (x, &v) in row.iter().enumerate() {
                        let p = (4 * x + r) & 63;
                        word[p] = v;
                        signs |= u64::from(v.sign()) << p;
                    }
                }
                signs
            };
            let k = at((s + 1) * pitch + g + 1);
            neg[k] = signs;
            inside[k] = (u64::MAX >> (64 - 4 * n)) & (TOP * ((1 << rows) - 1));
        }
    }
}

/// What a pass coded, for its distortion: for each kind of decision that
/// changes a reconstruction, how many and the sum of `t`, twice the
/// coefficient's value below the plane above with its fraction bits, plus
/// one for the middle of what those leave (irreversible only).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Acc<W> {
    sig_n: u64,
    sig_t: W,
    one_n: u64,
    one_t: W,
    zero_n: u64,
    zero_t: W,
}

impl<W: Figures> Acc<W> {
    /// The squared error the pass removed at `plane`, in units of the
    /// step's square, for magnitudes with `frac` fraction bits.
    fn gain(&self, plane: u32, frac: u32, reversible: bool) -> f64 {
        W::gain(self, plane, frac, reversible)
    }
}

impl Figures for u64 {
    /// Exactly, in 128-bit integers, for code-blocks of up to 25 planes
    /// and their fraction bits.
    fn gain(acc: &Acc<u64>, plane: u32, frac: u32, reversible: bool) -> f64 {
        acc.exact_gain(plane, frac, reversible)
    }
}

impl Figures for u128 {
    /// In `f64`, for deeper code-blocks, whose sums pass 128 bits once
    /// multiplied out.
    fn gain(acc: &Acc<u128>, plane: u32, frac: u32, reversible: bool) -> f64 {
        if reversible && plane == 0 {
            return (acc.sig_n + acc.zero_n) as f64;
        }
        let p2 = f64::from(plane + 1).exp2();
        let q = f64::from(2 * plane + frac).exp2();
        let (sn, st) = (acc.sig_n as f64, acc.sig_t as f64);
        let (on, ot) = (acc.one_n as f64, acc.one_t as f64);
        let (zn, zt) = (acc.zero_n as f64, acc.zero_t as f64);
        let d = 3.0 * p2 * st - 9.0 * q * sn + p2 * ot - 5.0 * q * on + 3.0 * q * zn - p2 * zt;
        d / (4.0 * f64::from(frac).exp2())
    }
}

impl Acc<u64> {
    fn exact_gain(&self, plane: u32, frac: u32, reversible: bool) -> f64 {
        if reversible && plane == 0 {
            // The last plane is decoded exactly: a coefficient becoming
            // significant was 1 off, and a refinement to 0 corrects the
            // provisional 1 below the plane above.
            return (self.sig_n + self.zero_n) as f64;
        }
        let p2 = 1i128 << (plane + 1);
        let q = 1i128 << (2 * plane + frac);
        let (sn, st) = (i128::from(self.sig_n), i128::from(self.sig_t));
        let (on, ot) = (i128::from(self.one_n), i128::from(self.one_t));
        let (zn, zt) = (i128::from(self.zero_n), i128::from(self.zero_t));
        // 4 x 2^frac times: significance, 4^p (3u - 9/4); refinement to 1,
        // 4^p (u - 5/4); to 0, 4^p (3/4 - u); with u = t / 2^(p+1+frac).
        let d = 3 * p2 * st - 9 * q * sn + p2 * ot - 5 * q * on + 3 * q * zn - p2 * zt;
        d as f64 / f64::from(4u32 << frac)
    }
}

/// One pass's place in the plane order.
#[derive(Clone, Copy)]
enum Kind {
    Significance,
    Refinement,
    Cleanup,
}

/// Where a block's coding stands at the end of a bit-plane: the plane
/// before, which the next plane's slope is counted from, and the least
/// slope of a plane that coding went on past.
struct Planes {
    /// The distortion the passes since the last plane's end removed:
    /// summed apart from the planes before, so that a low plane's few
    /// units are not lost against a high plane's 2^60.
    gain: f64,
    /// The last plane's cleanup pass, by its index among the block's
    /// passes: `usize::MAX` before the first.
    pass: usize,
    /// The bytes from the block's start the output held at the last
    /// plane's end, which count while its codeword segment is open.
    bytes: usize,
    least: f64,
}

impl Planes {
    /// Ends the bit-plane whose cleanup pass is pass `k - 1`, the passes to
    /// it taking `bytes` from the block's start, `passes` holding the
    /// lengths of those before `open`, whose codeword segments are cut to
    /// what they keep. Gives whether coding stops there ([`Job::stop`]),
    /// and lowers `least` to its slope where coding goes on past it.
    ///
    /// The plane before is counted from what its segment keeps once that
    /// is cut, as `bytes` then is: a segment cut back after its flush can
    /// keep fewer bytes than the output held at the plane's end (D.4.2),
    /// and the next plane's count would fall below that.
    #[inline(always)]
    fn end<M>(
        &mut self,
        job: &Job<'_, M>,
        k: u32,
        bytes: usize,
        passes: &[PassOut],
        open: usize,
    ) -> bool {
        let before = if self.pass < open {
            passes[self.pass].len as usize
        } else {
            self.bytes
        };
        let slope = self.gain * job.weight / (bytes - before).max(1) as f64;
        (self.gain, self.pass, self.bytes) = (0.0, k as usize - 1, bytes);
        if k > 1 && slope > 0.0 {
            if slope < job.stop {
                return true;
            }
            // The last plane's slope stops nothing: no pass follows it.
            if k < job.passes {
                self.least = self.least.min(slope);
            }
        }
        false
    }
}

#[inline(always)]
fn pass(k: u32, planes: u32) -> (Kind, u32) {
    let kind = match k % 3 {
        1 => Kind::Significance,
        2 => Kind::Refinement,
        _ => Kind::Cleanup,
    };
    (kind, planes - 1 - k.div_ceil(3))
}

struct Block<'b, M: Magnitude> {
    /// The maps, `pitch` words a stripe (see [`Coder::code`]): the samples
    /// significant, the signs, the samples the block has, those refined,
    /// those the plane's significance propagation pass visited, and the
    /// plane's bits.
    sig: &'b mut [u64; MAP],
    neg: &'b [u64; MAP],
    inside: &'b [u64; MAP],
    refined: &'b mut [u64; MAP],
    visited: &'b mut [u64; MAP],
    bits: &'b mut [u64; MAP],
    /// The words of the maps in use.
    size: usize,
    /// The samples in the order of the scan.
    scan: &'b [M],
    list: &'b mut [u8; ROOM],
    snaps: &'b mut Vec<Snapshot>,
    marks: &'b mut Vec<u32>,
    lens: &'b mut Vec<u32>,
    /// The words of a stripe, and with its padding.
    groups: usize,
    pitch: usize,
    stripes: usize,
    /// The band's orientation, for its zero coding contexts (see
    /// [`Around::zero_contexts`]).
    orient: u8,
    plane: u32,
    /// The bit of a magnitude the plane is: the plane, past the fraction
    /// bits.
    shift: u32,
    frac: u32,
    /// 1 for the middle of what a coefficient's fraction bits leave.
    half: u32,
    /// Whether contexts are vertically causal.
    vcausal: bool,
    acc: Acc<M::Wide>,
}

impl<M: Magnitude> Block<'_, M> {
    #[inline(always)]
    fn passes<S: Simd>(
        &mut self,
        simd: S,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
        job: &Job<'_, M>,
    ) -> f64 {
        let mut cx = INITIAL;
        let start = out.len();
        let mut planes = Planes {
            gain: 0.0,
            pass: usize::MAX,
            bytes: 0,
            least: f64::INFINITY,
        };
        let style = job.style;
        let raw = |k: u32| style & block_style::BYPASS != 0 && k >= 10 && !k.is_multiple_of(3);
        let reset = style & block_style::RESET != 0;
        let segmark = style & block_style::SEGMARK != 0;
        let predictable = style & block_style::ERTERM != 0;
        let mut k = 0;
        let mut stopped = false;
        while k < job.passes && !stopped {
            // One codeword segment.
            let end = segment_end(style, k).min(job.passes);
            let seg = out.len();
            let first = passes.len();
            if raw(k) {
                let mut bits = RawEncoder::new(out);
                self.marks.clear();
                while k < end {
                    // Contexts reset at every pass boundary, raw passes'
                    // included.
                    if reset {
                        cx = INITIAL;
                    }
                    self.acc = Acc::default();
                    let (kind, plane) = pass(k, job.planes);
                    self.at_plane(simd, k, kind, plane);
                    self.raw_pass(simd, kind, &mut bits, out);
                    let g = self.acc.gain(plane, self.frac, job.reversible);
                    planes.gain += g;
                    passes.push(PassOut { len: 0, gain: g });
                    self.marks.push(bits.mark(out));
                    k += 1;
                }
                if predictable {
                    bits.flush_predictable(out);
                } else {
                    bits.flush(out);
                }
                mq::raw_lengths(&out[seg..], self.marks, self.lens);
            } else {
                let mut mq = MqEncoder::new(out);
                self.snaps.clear();
                while k < end {
                    if reset && k > 0 {
                        cx = INITIAL;
                    }
                    self.acc = Acc::default();
                    let (kind, plane) = pass(k, job.planes);
                    self.at_plane(simd, k, kind, plane);
                    self.pass(simd, kind, &mut mq, out, &mut cx);
                    if segmark && matches!(kind, Kind::Cleanup) {
                        // The segmentation symbol, 1010, in the uniform
                        // context (D.5).
                        for d in [1, 0, 1, 0] {
                            mq.encode(out, &mut cx[CTX_UNIFORM], d);
                        }
                    }
                    let g = self.acc.gain(plane, self.frac, job.reversible);
                    planes.gain += g;
                    passes.push(PassOut { len: 0, gain: g });
                    self.snaps.push(mq.snapshot(out));
                    k += 1;
                    // A plane done with more of its segment to come: the
                    // bytes it took as near as the output so far says. One
                    // that ends its segment is weighed once the segment is
                    // cut to what it keeps, below.
                    if matches!(kind, Kind::Cleanup) && k < end {
                        let bytes = out.len() - start;
                        if planes.end(job, k, bytes, passes, first) {
                            stopped = true;
                            break;
                        }
                    }
                }
                if predictable {
                    mq.flush_predictable(out);
                } else {
                    mq.flush(out);
                }
                mq::pass_lengths(&out[seg..], self.snaps, self.lens);
            }
            // The segment keeps only the bytes its last pass needs; under
            // predictable termination, all it was flushed to (D.4.2), which
            // a decoder checking it reads whole.
            if predictable && let Some(last) = self.lens.last_mut() {
                *last = (out.len() - seg) as u32;
            }
            out.truncate(seg + self.lens.last().map_or(0, |&l| l as usize));
            let at = (seg - start) as u32;
            for (p, &len) in passes[first..].iter_mut().zip(self.lens.iter()) {
                p.len = at + len;
            }
            // A plane whose cleanup pass ends the segment, as every pass
            // does under TERMALL: the bytes it took are those the segment
            // keeps. Those the output held before the flush may be more,
            // and the next plane's then fewer.
            if !stopped && matches!(pass(k - 1, job.planes).0, Kind::Cleanup) {
                let bytes = out.len() - start;
                stopped = planes.end(job, k, bytes, passes, passes.len());
            }
        }
        planes.least
    }

    /// Takes the plane of pass `k` of kind `kind`, and the plane's bits
    /// where the pass is its first: a significance propagation pass, or the
    /// cleanup pass of the first plane.
    #[inline(always)]
    fn at_plane<S: Simd>(&mut self, simd: S, k: u32, kind: Kind, plane: u32) {
        let first = k == 0 || matches!(kind, Kind::Significance);
        self.plane = plane;
        self.shift = plane + self.frac;
        if !first {
            return;
        }
        let (groups, pitch, shift) = (self.groups, self.pitch, self.shift);
        for s in 0..self.stripes {
            for g in 0..groups {
                let i = s * groups + g;
                self.bits[at((s + 1) * pitch + g + 1)] =
                    M::bits(simd, &self.scan[64 * i..64 * i + 64], shift);
            }
        }
    }

    /// Codes a significance propagation or refinement pass in raw bits.
    #[inline(always)]
    fn raw_pass<S: Simd>(&mut self, simd: S, kind: Kind, bits: &mut RawEncoder, out: &mut Vec<u8>) {
        let n = match kind {
            Kind::Significance => self.significance_list::<S, true>(simd),
            Kind::Refinement => self.refinement_list::<S, true>(simd),
            Kind::Cleanup => unreachable!("a cleanup pass is never raw"),
        };
        for &d in &self.list[..n] {
            bits.put(out, u32::from(d & 1));
        }
    }

    /// Codes a pass of the arithmetic encoder.
    ///
    /// Each kind of pass is a function of its own, compiled for the
    /// instruction set, with the encoder's registers in a local: the
    /// optimiser keeps a loop's registers better in a function that holds
    /// one kind than in one that holds all three.
    #[inline(always)]
    fn pass<S: Simd>(
        &mut self,
        simd: S,
        kind: Kind,
        mq: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; CONTEXTS],
    ) {
        match kind {
            Kind::Significance => self.significance_pass(simd, mq, out, cx),
            Kind::Refinement => self.refinement_pass(simd, mq, out, cx),
            Kind::Cleanup => self.cleanup_pass(simd, mq, out, cx),
        }
    }

    /// A significance propagation pass of the arithmetic encoder.
    #[inline(never)]
    fn significance_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; CONTEXTS],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let n = self.significance_list::<S, false>(simd);
                let mut held = *enc;
                code(&mut held, out, cx, &self.list[..n]);
                *enc = held;
            },
        );
    }

    /// A magnitude refinement pass of the arithmetic encoder.
    #[inline(never)]
    fn refinement_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; CONTEXTS],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let n = self.refinement_list::<S, false>(simd);
                let mut held = *enc;
                code(&mut held, out, cx, &self.list[..n]);
                *enc = held;
            },
        );
    }

    /// A cleanup pass.
    #[inline(never)]
    fn cleanup_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; CONTEXTS],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let n = self.cleanup_list(simd);
                let mut held = *enc;
                code_runs(&mut held, out, cx, &self.list[..n]);
                *enc = held;
            },
        );
    }

    /// Lists the decisions of a significance propagation pass from the
    /// list's start, giving how many: for each sample coded its bit in its
    /// zero coding context, and where the bit is set its sign. Marks the
    /// samples it makes significant so, and those it codes visited.
    ///
    /// A word's samples coded are those neither significant nor visited
    /// with a significant neighbour when the pass comes to them: those with
    /// one as the pass reaches the word, and those beside and after one
    /// that the pass makes significant. Where `RAW`, a byte of the list
    /// holds the bit to write: the sample's bit, then its sign.
    #[inline(always)]
    fn significance_list<S: Simd, const RAW: bool>(&mut self, simd: S) -> usize {
        let (groups, pitch, stripes) = (self.groups, self.pitch, self.stripes);
        let (shift, half, vcausal, orient) = (self.shift, self.half, self.vcausal, self.orient);
        let (inside, neg, bits, scan) = (self.inside, self.neg, &*self.bits, self.scan);
        let (sig, visited, list) = (&mut *self.sig, &mut *self.visited, &mut *self.list);
        let (mut sig_n, mut sig_t) = (0u64, [M::no_sums(simd)]);
        let mut n = 0;
        // Words at a time by a vector of four, or of two for blocks of two
        // words a stripe or one.
        let lanes = if groups > 2 { 4 } else { 2 };
        for s in 0..stripes {
            // The samples the pass made significant in the word before.
            let mut was = 0;
            for g0 in (0..groups).step_by(lanes) {
                // The samples of the words with a significant neighbour as
                // the pass reaches the first of them. Of the neighbours the
                // pass has made significant since, those of a word are the
                // word before's, which reach its first column alone.
                let start = (s + 1) * pitch + g0 + 1;
                let mut found = [0; 4];
                if lanes == 4 {
                    neighbours::<S, u64x4<S>>(simd, sig, start, pitch, vcausal)
                        .store_slice(&mut found);
                } else {
                    neighbours::<S, u64x2<S>>(simd, sig, start, pitch, vcausal)
                        .store_slice(&mut found[..2]);
                }
                for (j, &found) in found.iter().enumerate().take(groups - g0) {
                    let k = at(start + j);
                    let own = sig[k];
                    let free = inside[k] & !own;
                    // The samples with a significant neighbour as the pass
                    // reaches the word.
                    let before = found | upright(was, 0, 0) >> 60;
                    was = 0;
                    if free & before == 0 {
                        continue;
                    }
                    let near = Near::of(sig, k, pitch, vcausal);
                    // Of those with their bit set, those the pass makes
                    // significant: each with a significant neighbour before
                    // it.
                    let set = free & bits[k];
                    // Two steps before the loop, which ends after them in
                    // most words, so that the branch out of it is foretold.
                    let mut new = set & before;
                    new = set & (before | later(new));
                    new = set & (before | later(new));
                    loop {
                        let more = set & (before | later(new));
                        if more == new {
                            break;
                        }
                        new = more;
                    }
                    let coded = free & (before | later(new));
                    let seen = own | new;
                    let around = Around::of(seen, own, &near);
                    let zero = if RAW {
                        bytes(simd, 0, [(bits[k], 1)])
                    } else {
                        let z = around.zero_contexts(orient);
                        bytes(
                            simd,
                            0,
                            [(bits[k], 1), (z[0], 2), (z[1], 4), (z[2], 8), (z[3], 16)],
                        )
                    };
                    if new == 0 {
                        put(simd, list, &mut n, zero, coded);
                    } else {
                        let sign = if RAW {
                            bytes(simd, 0, [(neg[k], 1)])
                        } else {
                            let (q, flip) = around.sign_contexts(signs(neg, k, pitch));
                            bytes(
                                simd,
                                (CTX_SIGN << 1) as u8,
                                [(neg[k] ^ flip, 1), (q[0], 2), (q[1], 4), (q[2], 8)],
                            )
                        };
                        // A sample's sign follows its bit.
                        let (first, last) = interleave(simd, coded, new);
                        put(simd, list, &mut n, simd.zip_low_u8x64(zero, sign), first);
                        put(simd, list, &mut n, simd.zip_high_u8x64(zero, sign), last);
                        let i = s * groups + g0 + j;
                        sig_n += u64::from(new.count_ones());
                        M::add_sums(simd, &mut sig_t, &scan[64 * i..64 * i + 64], shift, [new]);
                        sig[k] = seen;
                        was = new;
                    }
                    visited[k] = coded;
                }
            }
        }
        self.acc.sig_n += sig_n;
        self.acc.sig_t += M::sums(sig_t[0], sig_n, half);
        n
    }

    /// Lists the decisions of a magnitude refinement pass from the list's
    /// start, giving how many: the bit of each sample significant before
    /// the plane, in the context its neighbours and its refinements before
    /// give it. Where `RAW`, a byte of the list holds the bit to write.
    #[inline(always)]
    fn refinement_list<S: Simd, const RAW: bool>(&mut self, simd: S) -> usize {
        let (groups, pitch, stripes) = (self.groups, self.pitch, self.stripes);
        let (shift, half, vcausal) = (self.shift, self.half, self.vcausal);
        let (sig, visited, bits, scan) = (&*self.sig, &*self.visited, &*self.bits, self.scan);
        let (refined, list) = (&mut *self.refined, &mut *self.list);
        let (mut all_n, mut one_n) = (0u64, 0u64);
        let mut t = [M::no_sums(simd); 2];
        let mut n = 0;
        for s in 0..stripes {
            for g in 0..groups {
                let k = at((s + 1) * pitch + g + 1);
                let own = sig[k];
                // Significant before the plane, so not visited by its
                // significance propagation pass.
                let old = own & !visited[k];
                if old == 0 {
                    continue;
                }
                let byte = if RAW {
                    bytes(simd, 0, [(bits[k], 1)])
                } else {
                    // The first refinement's context tells whether a
                    // neighbour is significant (Table D.4); a later one's
                    // is the third.
                    let any = Near::of(sig, k, pitch, vcausal).neighbours(own);
                    let again = refined[k];
                    bytes(
                        simd,
                        (CTX_MAG << 1) as u8,
                        [(bits[k], 1), (any & !again, 2), (again, 4)],
                    )
                };
                put(simd, list, &mut n, byte, old);
                refined[k] |= old;
                all_n += u64::from(old.count_ones());
                one_n += u64::from((old & bits[k]).count_ones());
                let word = &scan[64 * (s * groups + g)..][..64];
                M::add_sums(simd, &mut t, word, shift, [old & bits[k], old & !bits[k]]);
            }
        }
        self.acc.one_n += one_n;
        self.acc.one_t += M::sums(t[0], one_n, half);
        self.acc.zero_n += all_n - one_n;
        self.acc.zero_t += M::sums(t[1], all_n - one_n, half);
        n
    }

    /// Lists the decisions of a cleanup pass from the list's start, giving
    /// how many, and marks the samples it makes significant so. Cleanup is
    /// the plane's last pass, and the visits it leaves are none.
    ///
    /// A column whose four samples are coded, with nothing around it
    /// significant when the pass comes to it, is coded in run-length mode:
    /// where none of its samples has its bit set, a decision of 0 in the
    /// run-length context, put on the list with those of the quiet columns
    /// after it as a run; otherwise a decision of 1, the first sample with
    /// its bit set in two uniform decisions and its sign in the first sign
    /// context, and the samples after it as in any other column. Another
    /// column's samples coded each take their bit in their zero coding
    /// context and, where it is set, their sign.
    #[inline(always)]
    fn cleanup_list<S: Simd>(&mut self, simd: S) -> usize {
        let (groups, pitch, stripes) = (self.groups, self.pitch, self.stripes);
        let (shift, half, vcausal, orient) = (self.shift, self.half, self.vcausal, self.orient);
        let (inside, neg, bits, scan) = (self.inside, self.neg, &*self.bits, self.scan);
        let (sig, visited, list) = (&mut *self.sig, &mut *self.visited, &mut *self.list);
        let (mut sig_n, mut sig_t) = (0u64, [M::no_sums(simd)]);
        let mut n = 0;
        // The quiet columns met and not yet on the list.
        let mut quiet = 0u32;
        for s in 0..stripes {
            for g in 0..groups {
                let k = at((s + 1) * pitch + g + 1);
                let own = sig[k];
                let coded = inside[k] & !own & !visited[k];
                if coded == 0 {
                    continue;
                }
                let near = Near::of(sig, k, pitch, vcausal);
                // Each sample coded with its bit set becomes significant.
                let new = coded & bits[k];
                let seen = own | new;
                // The columns in run-length mode: all four samples coded,
                // and nothing significant in the rows above and below them
                // or in the columns either side, the one before as the pass
                // leaves it. Those with no bit of the plane are quiet.
                let (rim, rim_before, rim_after) = near.rims();
                let window = west(columns(seen) | rim, columns(near.before) | rim_before)
                    | rim
                    | east(columns(own) | rim, columns(near.after) | rim_after);
                let runs = coded & coded >> 1 & coded >> 2 & coded >> 3 & TOP & !window;
                let ones = runs & columns(new);
                if runs & !ones == columns(coded) {
                    quiet += (runs & !ones).count_ones();
                    continue;
                }
                // The word's entries, listed by one compress, a sample's
                // zero coding byte and then its sign byte. A quiet column's
                // samples have none: a run of quiet columns takes one byte,
                // in the zero coding place of its last column's first row,
                // and a run that ends the word is left to join those after
                // it. A column in run-length mode with a bit of the plane
                // codes its first decisions in the places of its first row
                // and of its first sample with the bit, `first`: the
                // decision of 1 and the first uniform one in the first
                // row's, the second uniform one and the sign in the
                // sample's; where the sample is the first row, a byte of
                // `ONE` for the first three. The samples between have no
                // entries, and those after the sample theirs.
                let quiet_columns = runs & !ones;
                let spans = spans(quiet_columns);
                let ends = quiet_columns & !(quiet_columns >> 4) & !(1 << 60);
                let first = lowest(new & spread(ones));
                // The first rows of columns whose first sample with the bit
                // is below it.
                let heads = ones & !first;
                let skipped = spread(quiet_columns) | ((first - ones) & !ones);
                let listed = (coded & !skipped) | ends;
                let signed = new | heads;
                // The quiet columns met before the word join its first run
                // where nothing of the word comes before the run, and its
                // byte has room for them.
                let lead = ends & ends.wrapping_neg();
                let joins = lead != 0 && listed & (lead - 1) == 0 && quiet <= MOST_QUIET - 15;
                let joined = if joins { quiet } else { 0 };
                quiet -= joined;
                let around = Around::of(seen, own, &near);
                let z = around.zero_contexts(orient);
                let zero = bytes(
                    simd,
                    0,
                    [(bits[k], 1), (z[0], 2), (z[1], 4), (z[2], 8), (z[3], 16)],
                );
                let zero = mask8x64::from_bitmask(simd, first)
                    .select(u8x64::from_slice(simd, &HEADERS), zero);
                let zero = mask8x64::from_bitmask(simd, heads)
                    .select(u8x64::splat(simd, (CTX_RUN << 1 | 1) as u8), zero);
                let quiet_bytes = run_bytes(simd, spans, lead, joined);
                let zero = mask8x64::from_bitmask(simd, ends).select(quiet_bytes, zero);
                // The first uniform decision: whether the sample is in the
                // third row or the fourth.
                let high = (first >> 2 | first >> 3) & TOP;
                let pairs = if new == 0 {
                    (zero, zero)
                } else {
                    // No neighbour of a first sample is significant: its sign
                    // takes the first sign context, unflipped, as these give.
                    let (q, flip) = around.sign_contexts(signs(neg, k, pitch));
                    let sign = bytes(
                        simd,
                        (CTX_SIGN << 1) as u8,
                        [(neg[k] ^ flip, 1), (q[0], 2), (q[1], 4), (q[2], 8)],
                    );
                    let uniform = bytes(simd, (CTX_UNIFORM << 1) as u8, [(high, 1)]);
                    let sign = mask8x64::from_bitmask(simd, heads).select(uniform, sign);
                    (
                        simd.zip_low_u8x64(zero, sign),
                        simd.zip_high_u8x64(zero, sign),
                    )
                };
                flush(list, &mut n, &mut quiet);
                entries(simd, list, &mut n, zero, pairs, listed, signed);
                quiet += (spans >> 60) as u32;
                if new != 0 {
                    let i = s * groups + g;
                    sig_n += u64::from(new.count_ones());
                    M::add_sums(simd, &mut sig_t, &scan[64 * i..64 * i + 64], shift, [new]);
                    sig[k] = seen;
                }
            }
        }
        flush(list, &mut n, &mut quiet);
        visited[..self.size].fill(0);
        self.acc.sig_n += sig_n;
        self.acc.sig_t += M::sums(sig_t[0], sig_n, half);
        n
    }
}

#[cfg(test)]
mod tests;
