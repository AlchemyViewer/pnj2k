//! Code-blocks one, two or four samples wide, without bypass.
//!
//! A block of a few columns, as the high resolutions of a narrow texture's
//! subbands give, fills a few of a group's 16 columns, and the group path
//! sets up and works through each stripe's group, its maps and its context
//! words at a cost such a block's few decisions do not repay. Here a word
//! of a bit for each row holds each column of the block's significant
//! samples, row `y` at bit `63 - y`, so that a pass finds its next sample
//! by a count of leading zeros (see the module above), and the samples of
//! a column with a significant neighbour, or with none, are a few shifts
//! of its word and those either side, for the whole column at once.
//!
//! A block one column wide ([`one`]) has no neighbour to either side of a
//! sample, and its passes visit its samples in the order of its rows: each
//! map is one word, a pass finds every sample it codes in it, and a
//! sample's contexts come from the bits either side of its own in the
//! words of the significant samples and of the negative ones.
//!
//! A wider block ([`few`]) takes the samples a pass codes from words that
//! hold the block in the order a pass visits it, made from the column
//! words a map at a time, so that a pass goes from one sample to the next
//! by a count of leading zeros whatever column and stripe the next lies
//! in, with no loop over stripes or columns to mispredict as each runs
//! out. Its samples' contexts come from a context word for each stripe's
//! column, as the group path's do.

use std::hint::select_unpredictable;

use super::{
    CTX_RUN, CTX_SIGN, CTX_UNIFORM, INITIAL_CX, Kind, MAX_SIDE, Mq, SC, Segment, Zero,
    holds_marker, pass, sig, sign_entry, sign_shift, window_shift,
};
use crate::tier1::{SIG_N, SIG_S, ZERO_CODING};

/// The widest block taken here.
pub(super) const NARROW: usize = 4;

/// A column's first row in its word.
const TOP: u64 = 1 << 63;

/// The first stripe's rows in a column's word.
const STRIPE: u64 = 0xF << 60;

/// The first row of each stripe in a column's word, and the first of each
/// unit in a word in pass order ([`scan`]).
const TOPS: u64 = 0x8888_8888_8888_8888;

/// The three rows around row `p` of a column's word `c`, from bit 2: the
/// row above, the row itself and the row below, absent past the column's
/// ends. The word shifted down a row has the row above at the top, and
/// the word itself the row below, which in the other the last row of a
/// block 64 high would lose.
#[inline(always)]
fn field(c: u64, p: u32) -> usize {
    ((c >> 1 << p | c << p >> 1) >> 61) as usize
}

/// Row `p` of a column's word `c`.
#[inline(always)]
fn row(c: u64, p: u32) -> usize {
    (c << p >> 63) as usize
}

/// The rows of a column's word `c` with a set bit above, at or below them.
#[inline(always)]
fn spread(c: u64) -> u64 {
    c | c >> 1 | c << 1
}

/// Zero coding contexts (T.800 Table D.1) for LL and LH, HL, and HH
/// subbands, of a sample of a block one column wide, indexed by its field
/// ([`field`]) of the significant samples: the row below in bit 0 and the
/// row above in bit 2, its only neighbours.
pub(super) static ZC: [[u8; 8]; 3] = {
    let mut t = [[0u8; 8]; 3];
    let mut i = 0;
    while i < 8 {
        let flags = if i & 1 != 0 { SIG_S } else { 0 } | if i & 4 != 0 { SIG_N } else { 0 };
        let mut o = 0;
        while o < 3 {
            t[o][i] = ZERO_CODING[o][flags as usize];
            o += 1;
        }
        i += 1;
    }
    t
};

/// [`SC`] for a sample of a block one column wide, indexed by its fields
/// ([`field`]) of the significant samples from bit 0 and of the negative
/// ones from bit 3: the north neighbour's significance and sign in bits 2
/// and 5, the south's in bits 0 and 3.
static SIGNS: [u8; 64] = {
    let mut t = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        // Each neighbour's significance and sign, as `SC` takes them.
        let north = (i >> 2 & 1) | (i >> 5 & 1) << 1;
        let south = (i & 1) | (i >> 3 & 1) << 1;
        t[i] = SC[north | south << 2];
        i += 1;
    }
    t
};

/// Decodes the passes of a block one sample wide and `h` high (1 to 64),
/// of `planes` bit-planes, into `mags`, as [`super::Block::passes`] does
/// without bypass: giving whether a segment it began holds a marker. `zc`
/// is the subband's zero coding contexts ([`ZC`]).
#[expect(
    clippy::too_many_arguments,
    reason = "a block's magnitudes and their copy that undoes a watched pass, beside its codewords and schedule, as the group path's passes take them"
)]
#[inline(always)]
pub(super) fn one(
    zc: &[u8; 8],
    mags: &mut [u32],
    back: &mut [u32],
    h: usize,
    data: &[u8],
    segments: &[Segment],
    planes: u32,
    limit: u32,
) -> bool {
    debug_assert!((1..=64).contains(&h) && mags.len() == h);
    // The block's rows.
    let inside = u64::MAX << (64 - h);
    let stripes = h.div_ceil(4);
    // The significant samples, the negative ones, those the plane's
    // significance propagation coded and those refined before.
    let (mut sig, mut neg, mut coded, mut refined) = (0u64, 0u64, 0u64, 0u64);
    let mut cx = INITIAL_CX;
    let mut k = 0u32;
    let mut marker = false;
    for seg in segments {
        let bytes = &data[seg.start..seg.end];
        // The segment's own bytes: the 0xFF 0xFF after them are no marker
        // of its.
        let own = &bytes[..bytes.len() - 2];
        let end = k.saturating_add(seg.passes);
        let mut stopped = false;
        let (mut mq, mut d) = Mq::new(bytes);
        while k < end {
            if k >= limit {
                stopped = true;
                break;
            }
            let watched = k >= seg.watch;
            if watched {
                back.copy_from_slice(mags);
            }
            let (kind, plane) = pass(k, planes);
            match kind {
                Kind::Significance => {
                    let mag = 3 << plane;
                    // Insignificant samples with a significant one above or
                    // below; one made significant gives the one below it a
                    // significant neighbour before the pass reaches it.
                    let mut rest = !sig & (sig >> 1 | sig << 1) & inside;
                    coded = rest;
                    while rest != 0 {
                        let p = rest.leading_zeros();
                        let bit = TOP >> p;
                        rest ^= bit;
                        let f = field(sig, p);
                        if mq.decode(&mut d, &mut cx[usize::from(zc[f])]) != 0 {
                            let t = u32::from(SIGNS[f | field(neg, p) << 3]);
                            let n =
                                mq.decode(&mut d, &mut cx[CTX_SIGN + (t & 7) as usize]) ^ (t >> 3);
                            mags[p as usize] = mag | n << 31;
                            sig |= bit;
                            neg |= u64::from(n) << 63 >> p;
                            let below = bit >> 1 & inside & !sig;
                            rest |= below;
                            coded |= below;
                        }
                    }
                }
                Kind::Refinement => {
                    let mut rest = sig & !coded;
                    let again = refined;
                    refined |= rest;
                    if rest != 0 {
                        // The context of row `p`: 14 for a first refinement
                        // with no significant neighbour, 15 with one, and 16
                        // for a later refinement.
                        let later = again;
                        let near = (sig >> 1 | sig << 1) & !again;
                        let context = |p: u32| 14 + (row(later, p) << 1 | row(near, p));
                        let half = 1u32 << plane;
                        let mut p = rest.leading_zeros();
                        rest ^= TOP >> p;
                        let mut ctx = context(p);
                        let mut was = cx[ctx];
                        // As in the group path's refinement, a sample's
                        // context is read before the decision ahead of it
                        // stores its own, and handed on where the two are
                        // one.
                        loop {
                            let after = rest.leading_zeros();
                            let read = after & 63;
                            rest &= !(TOP >> read);
                            let next = context(read);
                            let stored = cx[next];
                            let (bit, now) = mq.decide(&mut d, was);
                            cx[ctx] = now;
                            let m = &mut mags[p as usize];
                            *m = m.wrapping_add(bit << (plane + 1)) - half;
                            if after == u64::BITS {
                                break;
                            }
                            was = select_unpredictable(next == ctx, now, stored);
                            p = after;
                            ctx = next;
                        }
                    }
                }
                Kind::Cleanup => {
                    let mag = 3 << plane;
                    let mut s = 0;
                    while s < stripes {
                        let st = STRIPE >> (4 * s);
                        let mut rows = st & !(sig | coded) & inside;
                        if rows == 0 {
                            s += 1;
                            continue;
                        }
                        // Rows with a significant sample at or beside them,
                        // and those past the block: a stripe with none takes
                        // the run-length mode, which a short last stripe
                        // never does.
                        let near = spread(sig) | !inside;
                        if near & st == 0 {
                            // As many of the run-length decisions of this
                            // stripe and the empty ones after it as are
                            // certain to be 0 are taken together.
                            let run =
                                ((near << (4 * s)).leading_zeros() / 4).min((stripes - s) as u32);
                            let n = d.run(cx[CTX_RUN], run);
                            if n != 0 {
                                s += n;
                                continue;
                            }
                            if mq.decode(&mut d, &mut cx[CTX_RUN]) == 0 {
                                s += 1;
                                continue;
                            }
                            let u = &mut cx[CTX_UNIFORM];
                            let r = mq.decode(&mut d, u) << 1;
                            let r = r | mq.decode(&mut d, u);
                            // No neighbour is significant: the first sign
                            // context, no flip.
                            let n = mq.decode(&mut d, &mut cx[CTX_SIGN]);
                            let y = 4 * s as u32 + r;
                            let bit = TOP >> y;
                            mags[y as usize] = mag | n << 31;
                            sig |= bit;
                            neg |= u64::from(n) << 63 >> y;
                            // The rows after it are coded as in any stripe.
                            rows &= bit - 1;
                        }
                        while rows != 0 {
                            let p = rows.leading_zeros();
                            let bit = TOP >> p;
                            rows ^= bit;
                            let f = field(sig, p);
                            if mq.decode(&mut d, &mut cx[usize::from(zc[f])]) != 0 {
                                let t = u32::from(SIGNS[f | field(neg, p) << 3]);
                                let n = mq.decode(&mut d, &mut cx[CTX_SIGN + (t & 7) as usize])
                                    ^ (t >> 3);
                                mags[p as usize] = mag | n << 31;
                                sig |= bit;
                                neg |= u64::from(n) << 63 >> p;
                            }
                        }
                        s += 1;
                    }
                }
            }
            k += 1;
            if watched && !mq.exact(&d) {
                mags.copy_from_slice(back);
                stopped = true;
                break;
            }
        }
        let unread = holds_marker(&own[mq.examined().min(own.len())..]);
        debug_assert_eq!(
            unread,
            holds_marker(own),
            "a marker before byte {} of a segment the arithmetic decoder read",
            mq.examined()
        );
        marker |= unread;
        if stopped {
            break;
        }
    }
    marker
}

/// Spreads the 32 bits of `a` from bit 31 a nibble at a time to every
/// other nibble from bit 63.
#[inline(always)]
fn spread2(a: u64) -> u64 {
    let x = (a | a << 16) & 0x0000_FFFF_0000_FFFF;
    let x = (x | x << 8) & 0x00FF_00FF_00FF_00FF;
    let x = (x | x << 4) & 0x0F0F_0F0F_0F0F_0F0F;
    x << 4
}

/// Spreads the 16 bits of `a` from bit 15 a nibble at a time to every
/// fourth nibble from bit 63.
#[inline(always)]
fn spread4(a: u64) -> u64 {
    let x = (a | a << 24) & 0x0000_00FF_0000_00FF;
    let x = (x | x << 12) & 0x000F_000F_000F_000F;
    x << 12
}

/// Word `j` of the samples of a block `W` columns wide in the order of a
/// pass, from the block's column words `c`: the units of `64 / W` rows
/// from row `64 / W * j`, a stripe's columns in turn, each the nibble of
/// its four rows.
#[inline(always)]
fn scan<const W: usize>(c: &[u64; NARROW], j: usize) -> u64 {
    let mut out = 0;
    for (x, &c) in c.iter().enumerate().take(W) {
        let unit = if W == 2 {
            spread2(c << (32 * j) >> 32)
        } else {
            spread4(c << (16 * j) >> 48)
        };
        out |= unit >> (4 * x);
    }
    out
}

/// For each column and row of a stripe, of a block `w` columns wide, the
/// samples in the order of a pass that a sample there gives a significant
/// neighbour by becoming significant, of those the pass has yet to reach:
/// the one below it, the next column's beside it and, from the stripe's
/// last row, the first row of the stripe below. Bit 63 is the sample
/// itself, and each after it the sample as many places further on.
const fn gains(w: usize) -> [[u64; 4]; NARROW] {
    let mut t = [[0u64; 4]; NARROW];
    let mut x = 0;
    while x < w {
        let mut r = 0;
        while r < 4 {
            let mut g = 0u64;
            if r < 3 {
                g |= TOP >> 1;
            }
            if x + 1 < w {
                let mut d = 0;
                while d < 3 {
                    // Rows r - 1 to r + 1 of the next column.
                    if r + d >= 1 && r + d <= 4 {
                        g |= TOP >> (3 + d);
                    }
                    d += 1;
                }
            }
            if r == 3 {
                // The first rows of the stripe below, in columns x - 1 to
                // x + 1.
                let mut d = 0;
                while d < 3 {
                    if x + d >= 1 && x + d <= w {
                        g |= TOP >> (4 * w - 7 + 4 * d);
                    }
                    d += 1;
                }
            }
            t[x][r] = g;
            r += 1;
        }
        x += 1;
    }
    t
}

/// For each column and row of a stripe, as [`gains`] has them, the units
/// whose run-length mode a sample there takes away by becoming
/// significant: the next column's in the stripe and, from the stripe's
/// last row, those beside and below in the stripe below, each at its
/// first row.
const fn kills(w: usize) -> [[u64; 4]; NARROW] {
    let mut t = [[0u64; 4]; NARROW];
    let mut x = 0;
    while x < w {
        let mut r = 0;
        while r < 4 {
            let mut k = 0u64;
            if x + 1 < w {
                k |= TOP >> (4 - r);
            }
            if r == 3 {
                let mut d = 0;
                while d < 3 {
                    if x + d >= 1 && x + d <= w {
                        k |= TOP >> (4 * w - 7 + 4 * d);
                    }
                    d += 1;
                }
            }
            t[x][r] = k;
            r += 1;
        }
        x += 1;
    }
    t
}

/// The context words a block of `W` columns keeps: one for each unit of up
/// to 16 stripes, and one of padding either side of each stripe and above
/// and below the block.
const UNITS: usize = (MAX_SIDE as usize / 4 + 2) * (NARROW + 2);

/// Marks row `r` of the unit whose context word is `i` of `cw` significant
/// with sign `n`, telling the units beside it and, from a stripe's first
/// or last row, those of the stripe above or below, `stride` words away:
/// as [`super::Block::set_significant`] marks a group's column.
#[inline(always)]
fn mark(cw: &mut [u32; UNITS], i: usize, stride: usize, r: u32, n: u32) {
    let row = r as i32;
    cw[i] |= sig(r) | n << sign_shift(row);
    cw[i - 1] |= 1 << window_shift(row, 1);
    cw[i + 1] |= 1 << window_shift(row, -1);
    let edge = u32::from(r == 0 || r == 3);
    let first = r == 0;
    let j = select_unpredictable(first, i - stride, i + stride);
    let low = select_unpredictable(first, window_shift(4, -1), window_shift(-1, -1));
    let sign = select_unpredictable(first, sign_shift(4), sign_shift(-1));
    let far = &mut cw[j - 1..j + 2];
    far[0] |= edge << (low + 2);
    far[1] |= edge << (low + 1) | (n & edge) << sign;
    far[2] |= edge << low;
}

/// Decodes the passes of a block `W` samples wide (2 or 4) and `h` high
/// as [`one`] does. `zc` is the subband's zero coding contexts by a
/// context word's window ([`super::ZERO`]).
///
/// The block's samples are taken in the order of a pass from words of a
/// bit for each sample in that order ([`scan`]): a stripe's columns in
/// turn, each column's four rows a nibble, so that a pass finds its next
/// sample by a count of leading zeros whatever column and stripe it lies
/// in. Which samples a pass takes comes from the block's column words, a
/// map at a time; a sample's contexts come from a context word for each
/// unit (a stripe's column), laid out as the group path's are, a stripe's
/// words with one of padding either side, so that a sample's is one load
/// and a shift.
#[expect(
    clippy::too_many_arguments,
    reason = "a block's magnitudes and their copy that undoes a watched pass, beside its codewords and schedule, as the group path's passes take them"
)]
#[inline(always)]
pub(super) fn few<const W: usize>(
    zc: &[Zero; 512],
    mags: &mut [u32],
    back: &mut [u32],
    h: usize,
    data: &[u8],
    segments: &[Segment],
    planes: u32,
    limit: u32,
) -> bool {
    const { assert!(W == 2 || W == 4) };
    let gains = const { gains(W) };
    let kills = const { kills(W) };
    debug_assert!((1..=64).contains(&h) && mags.len() == W * h);
    // The units of a stripe, and its context words.
    let log = W.trailing_zeros();
    let stride = W + 2;
    let words = h.div_ceil(64 / W);
    let inside = u64::MAX << (64 - h);
    let mut inside_scan = [0u64; NARROW];
    for (j, word) in inside_scan.iter_mut().enumerate().take(words) {
        *word = scan::<W>(&[inside; NARROW], j);
    }
    // Each column's significant samples at 1 to `W`, the words either side
    // of the block empty.
    let mut sig = [0u64; NARROW + 2];
    // In pass order: the significant samples, those the plane's
    // significance propagation coded and those refined before.
    let mut sig_scan = [0u64; NARROW];
    let mut coded = [0u64; NARROW];
    let mut refined = [0u64; NARROW];
    let mut cw = [0u32; UNITS];
    // Sample `p` of word `j` in pass order: its unit, the unit's context
    // word, and the sample's column and row.
    let unit = |j: usize, p: u32| 16 * j + (p >> 2) as usize;
    let word = |u: usize| u + 2 * (u >> log) + W + 3;
    let place = |u: usize, p: u32| ((u >> log << 2) + (p & 3) as usize, u & (W - 1));
    let mut cx = INITIAL_CX;
    let mut k = 0u32;
    let mut marker = false;
    for seg in segments {
        let bytes = &data[seg.start..seg.end];
        let own = &bytes[..bytes.len() - 2];
        let end = k.saturating_add(seg.passes);
        let mut stopped = false;
        let (mut mq, mut d) = Mq::new(bytes);
        while k < end {
            if k >= limit {
                stopped = true;
                break;
            }
            let watched = k >= seg.watch;
            if watched {
                back.copy_from_slice(mags);
            }
            let (kind, plane) = pass(k, planes);
            match kind {
                Kind::Significance => {
                    let mag = 3 << plane;
                    // Each column's insignificant samples with a
                    // significant one among the eight around them.
                    let mut found = [0u64; NARROW];
                    for x in 0..W {
                        let (l, v, r) = (sig[x], sig[x + 1], sig[x + 2]);
                        found[x] = (spread(l | r) | v >> 1 | v << 1) & !v & inside;
                    }
                    // Those a sample made significant in a word gives the
                    // next.
                    let mut carried = 0;
                    for j in 0..words {
                        let mut free = !sig_scan[j] & inside_scan[j];
                        let mut rest = scan::<W>(&found, j) | carried & free;
                        let mut seen = rest;
                        carried = 0;
                        while rest != 0 {
                            let p = rest.leading_zeros();
                            let bit = TOP >> p;
                            rest ^= bit;
                            let (u, r) = (unit(j, p), p & 3);
                            let i = word(u);
                            let f = cw[i];
                            let ctx = zc[(f >> (3 * r) & 0x1FF) as usize];
                            if mq.decode(&mut d, &mut cx[ctx.index()]) != 0 {
                                let t = sign_entry(f, cw[i - 1], cw[i + 1], r);
                                let n = mq.decode(&mut d, &mut cx[CTX_SIGN + (t & 7) as usize])
                                    ^ (t >> 3);
                                let (y, x) = place(u, p);
                                mags[y * W + x] = mag | n << 31;
                                mark(&mut cw, i, stride, r, n);
                                sig[x + 1] |= TOP >> y;
                                sig_scan[j] |= bit;
                                free ^= bit;
                                let g = gains[x][r as usize];
                                let more = g >> p & free;
                                rest |= more;
                                seen |= more;
                                carried |= g << 1 << (63 - p);
                            }
                        }
                        coded[j] = seen;
                    }
                }
                Kind::Refinement => {
                    // Each column's samples with a significant one among
                    // the eight around them.
                    let mut near = [0u64; NARROW];
                    for x in 0..W {
                        let (l, v, r) = (sig[x], sig[x + 1], sig[x + 2]);
                        near[x] = spread(l | r) | v >> 1 | v << 1;
                    }
                    let half = 1u32 << plane;
                    for j in 0..words {
                        let mut rest = sig_scan[j] & !coded[j];
                        let later = refined[j];
                        refined[j] = later | rest;
                        if rest == 0 {
                            continue;
                        }
                        let near = scan::<W>(&near, j) & !later;
                        let context =
                            |p: u32| 14 + ((later << p >> 63) << 1 | near << p >> 63) as usize;
                        let at = |p: u32| {
                            let (y, x) = place(unit(j, p), p);
                            y * W + x
                        };
                        let mut p = rest.leading_zeros();
                        rest ^= TOP >> p;
                        let mut ctx = context(p);
                        let mut was = cx[ctx];
                        loop {
                            let after = rest.leading_zeros();
                            let read = after & 63;
                            rest &= !(TOP >> read);
                            let next = context(read);
                            let stored = cx[next];
                            let (bit, now) = mq.decide(&mut d, was);
                            cx[ctx] = now;
                            let m = &mut mags[at(p)];
                            *m = m.wrapping_add(bit << (plane + 1)) - half;
                            if after == u64::BITS {
                                break;
                            }
                            was = select_unpredictable(next == ctx, now, stored);
                            p = after;
                            ctx = next;
                        }
                    }
                }
                Kind::Cleanup => {
                    let mag = 3 << plane;
                    // Each column's samples with nothing significant at or
                    // around them.
                    let mut empty = [0u64; NARROW];
                    for x in 0..W {
                        empty[x] = !spread(sig[x] | sig[x + 1] | sig[x + 2]) & inside;
                    }
                    // Units whose run-length mode a sample made significant
                    // in a word takes away in the next.
                    let mut killed = 0;
                    for j in 0..words {
                        let mut rest = !sig_scan[j] & inside_scan[j] & !coded[j];
                        // The units of whole stripes with nothing
                        // significant in or around them, at their first
                        // rows: those that take the run-length mode as the
                        // pass reaches them, unless a sample made
                        // significant before then takes it away.
                        let e = scan::<W>(&empty, j);
                        let e = e & e << 1;
                        let mut runs = e & e << 2 & TOPS & !killed;
                        killed = 0;
                        while rest != 0 {
                            let p = rest.leading_zeros();
                            let at = TOP >> p;
                            let u = unit(j, p);
                            let i = word(u);
                            if runs & at != 0 {
                                // As many of the run-length decisions of this
                                // unit and those after it in the run as are
                                // certain to be 0 are taken together.
                                let run = ((runs | !TOPS) << p).leading_ones() / 4;
                                let n = d.run(cx[CTX_RUN], run);
                                if n != 0 {
                                    rest &= (TOP >> (p + 4 * n as u32 - 1)) - 1;
                                    continue;
                                }
                                rest &= !(STRIPE >> p);
                                if mq.decode(&mut d, &mut cx[CTX_RUN]) == 0 {
                                    continue;
                                }
                                let uni = &mut cx[CTX_UNIFORM];
                                let r = mq.decode(&mut d, uni) << 1;
                                let r = r | mq.decode(&mut d, uni);
                                // Every neighbour is insignificant: the first
                                // sign context, no flip.
                                let n = mq.decode(&mut d, &mut cx[CTX_SIGN]);
                                let q = p + r;
                                let (y, x) = place(u, q);
                                mags[y * W + x] = mag | n << 31;
                                mark(&mut cw, i, stride, r, n);
                                sig[x + 1] |= TOP >> y;
                                sig_scan[j] |= TOP >> q;
                                let k = kills[x][r as usize];
                                runs &= !(k >> q);
                                killed |= k << 1 << (63 - q);
                                // The unit's rows after it are coded as in
                                // any unit.
                                rest |= STRIPE >> p & ((TOP >> q) - 1);
                                continue;
                            }
                            rest ^= at;
                            let r = p & 3;
                            let f = cw[i];
                            let ctx = zc[(f >> (3 * r) & 0x1FF) as usize];
                            if mq.decode(&mut d, &mut cx[ctx.index()]) != 0 {
                                let t = sign_entry(f, cw[i - 1], cw[i + 1], r);
                                let n = mq.decode(&mut d, &mut cx[CTX_SIGN + (t & 7) as usize])
                                    ^ (t >> 3);
                                let (y, x) = place(u, p);
                                mags[y * W + x] = mag | n << 31;
                                mark(&mut cw, i, stride, r, n);
                                sig[x + 1] |= TOP >> y;
                                sig_scan[j] |= at;
                                let k = kills[x][r as usize];
                                runs &= !(k >> p);
                                killed |= k << 1 << (63 - p);
                            }
                        }
                    }
                }
            }
            k += 1;
            if watched && !mq.exact(&d) {
                mags.copy_from_slice(back);
                stopped = true;
                break;
            }
        }
        let unread = holds_marker(&own[mq.examined().min(own.len())..]);
        debug_assert_eq!(
            unread,
            holds_marker(own),
            "a marker before byte {} of a segment the arithmetic decoder read",
            mq.examined()
        );
        marker |= unread;
        if stopped {
            break;
        }
    }
    marker
}
