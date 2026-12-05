//! The specialised HT decoder's parts held to the forms they stand for.

use super::*;
use crate::encoder::ht::SET_VALUES;
use crate::tier1::holds_marker;
use crate::tier1::ht::tests::{Rng, code, planes_of, samples};

/// Every instruction set level the host can run, best first.
fn levels() -> Vec<Level> {
    let best = Level::new();
    let mut all = vec![best];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        all.extend(best.as_avx512().map(Level::Avx512));
        all.extend(best.as_avx2().map(Level::Avx2));
        all.extend(best.as_sse4_2().map(Level::Sse4_2));
        all.extend(best.as_sse2().map(Level::Sse2));
    };
    all.push(Level::baseline());
    all
}

/// Where a quad's word says which of its samples reach its bound, and
/// the top bit of each that does.
const TOLD: u32 = 0xFF << (PATTERN + 4);

/// What the two sweeps make of the HT cleanup segment `cup` of a `w` by
/// `h` block, at bit-plane `plane`, with `change` made to the quads' words
/// between them: the rows, the words, and whether the strict second sweep
/// found each quad's bound reached; or nothing where the specialised
/// decoder does not take the segment so changed, or a magnitude has more
/// than `widest` bits.
fn swept(
    level: Level,
    cup: &[u8],
    (w, h): (usize, usize),
    (plane, widest): (u32, u32),
    change: impl FnOnce(&mut [u32]),
) -> Option<(Vec<u32>, Vec<u32>, bool)> {
    swept_into(level, cup, (w, h), (plane, widest), change, None)
}

/// [`swept`], where a lenient second sweep writes the samples to `strip`
/// as a strip holds them ([`Held`]), where it is given, and the rows are
/// then left zeros.
fn swept_into(
    level: Level,
    cup: &[u8],
    (w, h): (usize, usize),
    (plane, widest): (u32, u32),
    change: impl FnOnce(&mut [u32]),
    strip: Option<(&mut [i16], usize)>,
) -> Option<(Vec<u32>, Vec<u32>, bool)> {
    let len = cup.len();
    let mut d = vec![0; room(len, 0)];
    d[..len].copy_from_slice(cup);
    let (d, unstuffed) = d.split_at_mut(len + PAD);
    let prefix = len - suffix_len(&d[..len])?;
    d[len - 1] = 0xFF;
    d[len - 2] |= 15;
    let first = u64::from(d[len - 2] >> 4);
    let held = if first & 7 < 7 { 4 } else { 3 };
    let hold = first & ((1 << held) - 1);
    let (limit, bits, _) = unstuff_backward(&d[prefix..len - 2], d[len - 2], hold, held, unstuffed);
    let codewords = Codewords {
        bits: Bits::new(unstuffed, limit),
        run: 0,
    };
    let mut mel = Mel::new(&d[..len], prefix);
    let qw = w.div_ceil(2);
    let mut quads = vec![0; qw * h.div_ceil(2)];
    let used = first_sweep(codewords, &mut mel, &mut quads, qw)?;
    assert!(used <= bits);
    change(&mut quads);
    let (limit, bits, _, _) = unstuff_forward(&d[..prefix], true, unstuffed);
    let mut rows = vec![0; w * h];
    let shape = (w, h, plane, widest);
    let (used, reached) = match strip {
        Some((out, stride)) => fearless_simd::dispatch!(level, simd => second_sweep::<_, false>(
            simd, &mut Held { out, stride }, &quads, unstuffed, limit, shape
        )),
        None => fearless_simd::dispatch!(level, simd => second_sweep::<_, true>(
            simd, &mut Words { rows: &mut rows, w }, &quads, unstuffed, limit, shape
        )),
    }?;
    (used <= bits).then_some((rows, quads, reached))
}

/// A strict second sweep finds a quad whose exponent bound lies above its
/// predictor and every exponent of its samples where the rule as T.814
/// words it does ([`bounds_reached`]), at every level: over blocks of
/// every shape up to 64 by 64, odd widths and heights among them, of one
/// row of quads and of many, of whole and part groups of four quads, as
/// the encoder codes them and with one quad's residual raised. The quad
/// raised is one with a significant sample at or after the last quad
/// with a residual, so that the quads before it read what they did and
/// none after it has a residual to look at: the block's verdict is the
/// raised quad's.
#[test]
fn the_strict_sweep_finds_the_bounds_t814_finds() {
    let mut rng = Rng(0x7327_3207);
    // Raised quads both found short and both found reached, and of the
    // short ones those in the first row and at an odd edge.
    let (mut short, mut reached, mut first_row, mut edge) = (0, 0, 0, 0);
    for round in 0..1000 {
        let w = 1 + rng.below(64) as usize;
        let tallest = if rng.below(4) == 0 { 2 } else { 64 };
        let h = 1 + rng.below(tallest) as usize;
        let bits = 1 + rng.below(12) as u32;
        let sparse = [1, 2, 3, 8][rng.below(4) as usize];
        let data = samples(&mut rng, w, h, bits, sparse);
        let planes = planes_of(&data);
        if planes == 0 {
            continue;
        }
        let (out, values) = code(&data, (w, h), planes, false);
        let index = rng.below(u64::from(planes)) as usize;
        let v = &values[SET_VALUES * index..][..SET_VALUES];
        let cup = &out[v[0] as usize..][..v[1] as usize];
        let plane = planes - 1 - index as u32;
        let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
        let at = format!("round {round}, {w}x{h}, plane {plane}");
        let (_, quads, _) = swept(Level::new(), cup, (w, h), (plane, u32::MAX), |_| {}).expect(&at);
        let last = quads.iter().rposition(|q| q >> RESIDUAL != 0);
        // Mostly one of a lone significant sample.
        let significant = |i: usize| (quads[i] >> PATTERN & 15).count_ones();
        let lone = rng.below(4) != 0;
        let raisable: Vec<usize> = (last.unwrap_or(0)..quads.len())
            .filter(|&i| significant(i) > 0 && (!lone || significant(i) == 1))
            .collect();
        // What the codeword says of which samples reach the bound and with
        // what top bit: as coded; nothing, so that their bits say; or of
        // each significant sample, a bit at random.
        let raise = (!raisable.is_empty()).then(|| {
            let i = raisable[rng.below(raisable.len() as u64) as usize];
            let rho = quads[i] >> PATTERN & 15;
            let told = match rng.below(4) {
                0 => quads[i] & TOLD,
                1 => 0,
                _ => (rho | (rng.below(16) as u32 & rho) << 4) << (PATTERN + 4),
            };
            (i, 1 + rng.below(3) as u32, told)
        });
        for (n, level) in levels().into_iter().enumerate() {
            let at = format!("{at}, {level:?}");
            // As coded, every bound is reached.
            let (rows, quads, ok) =
                swept(level, cup, (w, h), (plane, u32::MAX), |_| {}).expect(&at);
            assert!(ok, "{at}");
            assert!(bounds_reached(&rows, &quads, w, h, plane), "{at}");
            let Some((i, by, told)) = raise else {
                continue;
            };
            let raised =
                |quads: &mut [u32]| quads[i] = (quads[i] & !TOLD | told) + (by << RESIDUAL);
            let Some((rows, quads, ok)) = swept(level, cup, (w, h), (plane, u32::MAX), raised)
            else {
                continue;
            };
            let want = bounds_reached(&rows, &quads, w, h, plane);
            assert_eq!(ok, want, "{at}, quad {i} raised by {by}");
            if n > 0 {
                continue;
            }
            if ok {
                reached += 1;
            } else {
                short += 1;
                first_row += u32::from(i < qw);
                let odd_edge = w % 2 == 1 && i % qw == qw - 1 || h % 2 == 1 && i / qw == qh - 1;
                edge += u32::from(odd_edge);
            }
        }
    }
    let tally = format!(
        "{short} short, {reached} reached, {first_row} in the first row, {edge} at an odd edge"
    );
    assert!(
        short > 200 && reached > 20 && first_row > 30 && edge > 30,
        "{tally}"
    );
}

/// The second sweep leaves a block to the generic decoder where one of its
/// magnitudes has more bits than a sub-band or a strict decode allows,
/// `widest`, and takes it where none has, at every level: over blocks of
/// every shape up to 64 by 64 and of up to 14 bit-planes, each set's
/// cleanup pass, with `widest` from none to two past the most bits a
/// magnitude of the set has, which the rows the sweep gives with no bound
/// tell.
#[test]
fn the_second_sweep_refuses_magnitudes_past_the_widest() {
    let mut rng = Rng(0x5eed_0b17);
    let (mut refused, mut taken) = (0, 0);
    for round in 0..300 {
        let w = 1 + rng.below(64) as usize;
        let h = 1 + rng.below(64) as usize;
        let bits = 1 + rng.below(14) as u32;
        let sparse = [1, 2, 3, 8][rng.below(4) as usize];
        let data = samples(&mut rng, w, h, bits, sparse);
        let planes = planes_of(&data);
        if planes == 0 {
            continue;
        }
        let (out, values) = code(&data, (w, h), planes, false);
        let index = rng.below(u64::from(planes)) as usize;
        let v = &values[SET_VALUES * index..][..SET_VALUES];
        let cup = &out[v[0] as usize..][..v[1] as usize];
        let plane = planes - 1 - index as u32;
        let at = format!("round {round}, {w}x{h}, plane {plane}");
        let all = (plane, u32::MAX);
        let (rows, _, _) = swept(Level::new(), cup, (w, h), all, |_| {}).expect(&at);
        // The most bits of a magnitude, which a row holds at twice its
        // value and one at the plane.
        let most = rows
            .iter()
            .map(|&r| 32 - ((r & 0x7FFF_FFFF) >> (plane + 1)).leading_zeros())
            .max()
            .unwrap_or(0);
        for widest in 0..most + 3 {
            for level in levels() {
                let got = swept(level, cup, (w, h), (plane, widest), |_| {});
                assert_eq!(
                    got.is_none(),
                    most > widest,
                    "{at}, {widest} of {most}, {level:?}"
                );
                if let Some((got, _, _)) = got {
                    assert_eq!(got, rows, "{at}, {widest}, {level:?}");
                }
            }
            if most > widest {
                refused += 1;
            } else {
                taken += 1;
            }
        }
    }
    assert!(
        refused > 500 && taken > 500,
        "{refused} refused, {taken} taken"
    );
}

/// The second sweep writing a strip's samples itself ([`Held`]) gives
/// each as [`held_i16`] holds the sample it gives the rows ([`Words`]),
/// and leaves the strip's samples outside the block as they were, at
/// every level: over blocks of every shape up to 64 by 64 and of up to 14
/// bit-planes, each set's cleanup pass, groups of eight columns whole and
/// cut by the block's edge, the strip's rows from the block's width to 40
/// samples wider, and the block's first sample anywhere in a row.
#[test]
fn samples_the_sweep_holds_are_its_rows_held() {
    let mut rng = Rng(0x0a6d_5eed);
    let mut cut = 0;
    for round in 0..300 {
        let w = 1 + rng.below(64) as usize;
        let h = 1 + rng.below(64) as usize;
        let bits = 1 + rng.below(14) as u32;
        let sparse = [1, 2, 3, 8][rng.below(4) as usize];
        let data = samples(&mut rng, w, h, bits, sparse);
        let planes = planes_of(&data);
        if planes == 0 {
            continue;
        }
        let (out, values) = code(&data, (w, h), planes, false);
        let index = rng.below(u64::from(planes)) as usize;
        let v = &values[SET_VALUES * index..][..SET_VALUES];
        let cup = &out[v[0] as usize..][..v[1] as usize];
        let plane = planes - 1 - index as u32;
        let stride = w + rng.below(41) as usize;
        let first = rng.below((stride - w + 1) as u64) as usize;
        cut += usize::from(!w.is_multiple_of(8));
        let at = format!("round {round}, {w}x{h}, plane {plane}, {first} of {stride}");
        let all = (plane, u32::MAX);
        let (rows, _, _) = swept(Level::new(), cup, (w, h), all, |_| {}).expect(&at);
        let mut want = vec![-7i16; stride * h + 3];
        for (y, row) in rows.chunks(w).enumerate() {
            for (x, &m) in row.iter().enumerate() {
                want[first + y * stride + x] = crate::transform::kernels::held_i16(m);
            }
        }
        for level in levels() {
            let mut got = vec![-7i16; stride * h + 3];
            let strip = Some((&mut got[first..], stride));
            swept_into(level, cup, (w, h), all, |_| {}, strip).expect(&at);
            assert_eq!(got, want, "{at}, {level:?}");
        }
    }
    assert!(cut > 200, "{cut} blocks cut in a group");
}

/// The specialised decoder finds a marker in a cleanup segment (T.814
/// 7.1.1), 0xFF and a byte above 0x8F, as it unstuffs the segment's
/// bit-streams, where a search of the whole segment finds one: a pair put
/// at every place of segments the encoder made, the second byte above
/// 0x8F or 0x8F, which makes no marker. Near the ends of the MagSgn bytes
/// and of the segment, every second byte. One segment is longer than the
/// most bytes its last two bytes can give the MEL and VLC bytes, so that
/// one with a pair there may still decode.
#[test]
fn a_marker_anywhere_in_a_cleanup_segment_is_found() {
    let mut rng = Rng(0x7_1_1);
    // Pairs the decoder took that are markers, and that are not; and of
    // the markers, those near the ends, and those across the MagSgn and
    // VLC bytes, which a sparse block's MEL bits make likely to decode.
    let (mut found, mut none, mut ends, mut across) = (0, 0, 0, 0);
    let blocks = [
        (64, 64, 13, 1),
        (17, 9, 6, 2),
        (5, 33, 9, 1),
        (64, 8, 4, 3),
        (64, 64, 8, 12),
        (32, 32, 6, 20),
        (48, 16, 10, 6),
    ];
    for (w, h, bits, sparse) in blocks {
        let data = samples(&mut rng, w, h, bits, sparse);
        let planes = planes_of(&data);
        let (out, values) = code(&data, (w, h), planes, false);
        // The lowest plane's set, whose cleanup segment is the longest.
        let index = planes as usize - 1;
        let v = &values[SET_VALUES * index..][..SET_VALUES];
        let cup = &out[v[0] as usize..][..v[1] as usize];
        let len = cup.len();
        let prefix = len - suffix_len(cup).expect("a suffix");
        assert!(!holds_marker(cup));
        let (mut rows, mut quads) = (vec![0; w * h], vec![0; w.div_ceil(2) * h.div_ceil(2)]);
        let alone = Refinement {
            len: 0,
            passes: 0,
            vcausal: false,
        };
        let mut d = vec![0; room(len, 0)];
        for at in 0..len - 1 {
            let edge = at + 4 > len || at + 2 > prefix && at < prefix + 2;
            let seconds: Vec<u8> = if edge {
                (0x8F..=0xFF).collect()
            } else {
                vec![0x8F, 0x90 + rng.below(0x70) as u8]
            };
            for second in seconds {
                d[..len].copy_from_slice(cup);
                d[at] = 0xFF;
                d[at + 1] = second;
                let want = holds_marker(&d[..len]);
                let plane = 0;
                let most = (u32::MAX, false);
                let level = Level::new();
                let got = decode(
                    level, &mut rows, &mut quads, &mut d, len, &alone, w, h, plane, most, None,
                );
                let Some((_, marker, _)) = got else {
                    continue;
                };
                let what = format!("{w}x{h}, 0xFF {second:#04x} at {at} of {len}, Pcup {prefix}");
                assert_eq!(marker, want, "{what}");
                found += u32::from(want);
                none += u32::from(!want);
                ends += u32::from(want && edge);
                across += u32::from(want && at + 1 == prefix);
            }
        }
    }
    let tally = format!("{found} found, {none} none, {ends} near the ends, {across} across");
    assert!(
        found > 400 && none > 200 && ends > 100 && across > 0,
        "{tally}"
    );
}

/// The significance propagation pass's signs of a group of four columns,
/// read at once and put in place a column at a time, go where reading them
/// a sample at a time, as the pass did before, puts them: for every set of
/// samples found in a group, at any group of a row, from any bit of a
/// word, into rows that already hold signs of other groups.
#[test]
fn a_group_s_signs_go_where_a_sample_at_a_time_puts_them() {
    let mut rng = Rng(0x0074_5167);
    for finds in 0..1u32 << 16 {
        let group = rng.below(16) as u32;
        let mut bytes = [0u8; 8 + PAD];
        bytes[..8].copy_from_slice(&rng.next().to_le_bytes());
        let skip = rng.below(40) as u32;
        let held: [u64; 4] = std::array::from_fn(|_| rng.next() & !(15 << (4 * group)));
        let start = || {
            let mut bits = Bits::new(&bytes, 8);
            bits.fill();
            bits.skip(skip);
            bits
        };
        let (mut want, mut before) = (held, start());
        before.fill();
        let mut rest = finds;
        while rest != 0 {
            let at = rest.trailing_zeros();
            rest &= rest - 1;
            want[(at & 3) as usize] |= u64::from(before.take(1)) << (4 * group + (at >> 2));
        }
        let (mut got, mut bits) = (held, start());
        passes::signs(&mut bits, finds, group, &mut got);
        let at = format!("finds {finds:016b}, group {group}, from bit {skip}");
        assert_eq!(got, want, "{at}");
        assert_eq!(bits.read(), before.read(), "{at}");
    }
}

/// The significance propagation pass's column table gives what the pass
/// read a sample at a time, as it did before the table: for every set of
/// samples to visit, of samples not yet significant and of next four bits
/// of the bit-stream, the samples found and the bits read.
#[test]
fn the_column_table_finds_what_a_sample_at_a_time_finds() {
    for i in 0..4096usize {
        let (visit, open, next) = (i as u32 & 15, i as u32 >> 4 & 15, (i >> 8) as u8);
        let bytes = [next, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut bits = Bits::new(&bytes, 1);
        let mut visits = visit & open;
        let mut here = 0;
        bits.fill();
        for row in 0..4 {
            if visits >> row & 1 != 0 && bits.take(1) != 0 {
                here |= 1 << row;
                visits |= 2 << row & open;
            }
        }
        let found = passes::COLUMN[i];
        let at = format!("visit {visit:04b}, open {open:04b}, bits {next:04b}");
        assert_eq!(u32::from(found & 15), here, "{at}");
        assert_eq!(usize::from(found >> 4), bits.read(), "{at}");
    }
}

/// The bits of every column of four rows at once, a byte a column, are
/// those `column` gives a column at a time, at every level: over random
/// rows, sparse and dense, at either place in the byte.
#[test]
fn the_columns_at_once_are_the_columns_one_at_a_time() {
    let mut rng = Rng(0x0042_0c01);
    for round in 0..2000 {
        let rows: [u64; 4] = std::array::from_fn(|_| match round % 3 {
            0 => rng.next(),
            1 => rng.next() & rng.next() & rng.next(),
            _ => 1 << rng.below(64),
        });
        let first = [1u8, 16][round % 2];
        for level in levels() {
            let mut got = [0u8; 64];
            fearless_simd::dispatch!(level, simd => passes::by_column(simd, &rows, first)
                .store_slice(&mut got));
            for (x, &byte) in got.iter().enumerate() {
                let want = passes::column(&rows, x as u32) * u32::from(first);
                assert_eq!(u32::from(byte), want, "{rows:x?}, column {x}, {level:?}");
            }
        }
    }
}
