use super::*;
use crate::tier1::mq::{Mq, spec};
use crate::tier1::{Block as DecBlock, Decoder};
use crate::tile::Contribution;
use proptest::prelude::*;

/// A block of quantised coefficients: sizes, orientation, and magnitudes
/// with signs, mostly small, a few large, many zero.
fn block() -> impl Strategy<Value = (usize, usize, Orient, Vec<u32>)> {
    let sides = prop_oneof![
        3 => (1usize..=64, 1usize..=64),
        1 => (65usize..=1024, 1usize..=4),
        1 => (1usize..=4, 65usize..=1024),
        1 => (65usize..=128, 1usize..=32),
    ];
    (sides, 0usize..4).prop_flat_map(|((w, h), o)| {
        let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][o];
        let sample = prop_oneof![
            6 => Just(0u32),
            3 => 0u32..8,
            1 => 0u32..(1 << 12),
        ]
        .prop_flat_map(|m| (Just(m), any::<bool>()))
        .prop_map(|(m, neg)| if neg && m != 0 { m | NEG } else { m });
        (
            Just(w),
            Just(h),
            Just(orient),
            proptest::collection::vec(sample, w * h),
        )
    })
}

fn planes(data: &[u32], frac: u32) -> u32 {
    let or = data.iter().fold(0, |a, &v| a | (v & !NEG));
    (32 - or.leading_zeros()).saturating_sub(frac)
}

/// The contributions of the first `passes` passes of a block whose passes
/// need `lens` bytes from its start, a codeword segment each under
/// `style` (bypass, or termination on each pass): the bytes the last pass
/// needs, or where `whole` every byte of the last segment.
fn contributions(lens: &[u32], passes: usize, style: u8, whole: bool) -> Vec<Contribution> {
    let mut out = Vec::new();
    let mut k = 0;
    while k < passes {
        let end = (segment_end(style, k as u32) as usize).min(passes);
        let full = (segment_end(style, k as u32) as usize).min(lens.len());
        let start = if k == 0 { 0 } else { lens[k - 1] };
        let stop = if whole { lens[full - 1] } else { lens[end - 1] };
        out.push(Contribution {
            start: start as usize,
            len: stop - start,
            passes: (end - k) as u16,
            layer: 0,
            new_segment: true,
            next: crate::tile::NONE,
            cut: false,
        });
        k = end;
    }
    out
}

/// Decodes `contributions` from `bytes`, giving each coefficient's
/// reconstruction in units of the step.
#[expect(
    clippy::too_many_arguments,
    reason = "a test helper: a code-block's geometry and coding style, spelt out at each call"
)]
fn decode(
    bytes: &[u8],
    contributions: &[Contribution],
    w: usize,
    h: usize,
    orient: Orient,
    planes: u32,
    style: u8,
    reversible: bool,
) -> Vec<f64> {
    let blk = DecBlock {
        width: w as u32,
        height: h as u32,
        orient,
        style,
        planes,
        top: planes,
        contributions,
        strict: None,
    };
    let mut dec = Decoder::default();
    dec.decode_generic(bytes, &blk);
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let (m, _) = dec.coefficient(x, y);
            out.push(if reversible {
                (m >> 1) as f64
            } else {
                m as f64 / 2.0
            });
        }
    }
    out
}

/// Squared error of reconstructions against the coefficients, in units of
/// the step: magnitudes with `frac` fraction bits, taken at the middle of
/// what those leave where irreversible.
fn error(data: &[u32], recon: &[f64], reversible: bool, frac: u32) -> f64 {
    let half = if reversible { 0.0 } else { 0.5 };
    data.iter()
        .zip(recon)
        .map(|(&v, &r)| {
            let m = v & !NEG;
            let x = if m == 0 {
                0.0
            } else {
                (f64::from(m) + half) / f64::from(1u32 << frac)
            };
            (x - r) * (x - r)
        })
        .sum()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Every pass decodes from the length found for it, to what its whole
    /// codeword segments decode to over the same passes, and removes the
    /// squared error the coder says it does, under every code-block style.
    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "a decoded coefficient is an integer or an integer and a half, exactly"
    )]
    fn passes_decode_from_their_lengths(
        (w, h, orient, data) in block(),
        reversible: bool,
        fraction: bool,
        style in 0u8..64,
    ) {
        // Irreversible magnitudes may carry fraction bits below plane 0;
        // those below one step code nothing, and count as zero.
        let frac = if fraction && !reversible { 3 } else { 0 };
        let data: Vec<u32> = data.iter().map(|&v| if (v & !NEG) >> frac == 0 { 0 } else { v }).collect();
        let p = planes(&data, frac);
        prop_assume!(p > 0);
        let total = 3 * p - 2;
        let mut out = Vec::new();
        let mut passes = Vec::new();
        let job = Job { data: &data, width: w, height: h, orient, planes: p, passes: total, reversible, frac, stop: 0.0, weight: 1.0, style };
        Coder::default().code(Level::new(), &job, &mut out, &mut passes);
        prop_assert_eq!(passes.len() as u32, total);
        let lens: Vec<u32> = passes.iter().map(|p| p.len).collect();
        prop_assert_eq!(lens.last().copied(), Some(out.len() as u32));
        prop_assert!(lens.windows(2).all(|l| l[0] <= l[1]));
        // No codeword or segment, nor the bytes a pass needs, ends with
        // 0xFF, which with the next byte could make a marker.
        for &l in &lens {
            prop_assert!(l == 0 || out[l as usize - 1] != 0xFF, "a pass ends with 0xFF at {}", l);
        }
        let mut before = error(&data, &vec![0.0; w * h], reversible, frac);
        let n = (w, h, orient, p, style, reversible);
        let run = |c: &[Contribution]| decode(&out, c, n.0, n.1, n.2, n.3, n.4, n.5);
        for k in 0..total as usize {
            let whole = run(&contributions(&lens, k + 1, style, true));
            let cut = run(&contributions(&lens, k + 1, style, false));
            prop_assert_eq!(&whole, &cut, "pass {} at {} bytes", k, lens[k]);
            let after = error(&data, &whole, reversible, frac);
            let gain = passes[k].gain;
            prop_assert!((before - after - gain).abs() <= 1e-6 * before.max(1.0),
                "pass {}: removed {} but coded {}", k, before - after, gain);
            before = after;
        }
        // Every pass decoded: the coefficients exactly, or to the middle of
        // their last step.
        let last = run(&contributions(&lens, total as usize, style, true));
        for (&v, &r) in data.iter().zip(&last) {
            let m = f64::from((v & !NEG) >> frac);
            let want = if reversible || m == 0.0 { m } else { m + 0.5 };
            prop_assert_eq!(r, want);
        }
    }
}

/// A block one to four columns wide and up to 64 high, of quantised
/// coefficients mostly small with a few large, and many zero or, in
/// sparse blocks, nearly all.
fn narrow_block() -> impl Strategy<Value = (usize, usize, Orient, Vec<u32>)> {
    (1usize..=4, 1usize..=64, 0usize..4, any::<bool>()).prop_flat_map(|(w, h, o, sparse)| {
        let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][o];
        let zero = if sparse { 40 } else { 4 };
        let sample = prop_oneof![
            zero => Just(0u32),
            3 => 0u32..8,
            2 => 0u32..(1 << 12),
        ]
        .prop_flat_map(|m| (Just(m), any::<bool>()))
        .prop_map(|(m, neg)| if neg && m != 0 { m | NEG } else { m });
        (
            Just(w),
            Just(h),
            Just(orient),
            proptest::collection::vec(sample, w * h),
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Coded narrow blocks, whose passes the specialised decoder takes with
    /// a word for each column, decode there as in the generic decoder from
    /// the bytes each pass needs and from the whole codeword, and from all
    /// of their passes to the coefficients coded: their decisions are an
    /// encoder's, as random bytes' are not, and significance spreads as it
    /// does through an image's coefficients.
    #[test]
    fn narrow_blocks_decode_in_the_specialised_decoder((w, h, orient, data) in narrow_block()) {
        let p = planes(&data, 0);
        prop_assume!(p > 0);
        let total = 3 * p - 2;
        let mut out = Vec::new();
        let mut passes = Vec::new();
        let job = Job { data: &data, width: w, height: h, orient, planes: p, passes: total, reversible: true, frac: 0, stop: 0.0, weight: 1.0, style: 0 };
        Coder::default().code(Level::new(), &job, &mut out, &mut passes);
        let lens: Vec<u32> = passes.iter().map(|p| p.len).collect();
        let (mut generic, mut fast) = (Decoder::default(), Decoder::default());
        for k in 1..=total as usize {
            for whole in [false, true] {
                let contributions = contributions(&lens, k, 0, whole);
                let blk = DecBlock {
                    width: w as u32,
                    height: h as u32,
                    orient,
                    style: 0,
                    planes: p,
                    top: p,
                    contributions: &contributions,
                    strict: None,
                };
                let want = generic.decode_generic(&out, &blk);
                let got = fast.decode(&out, &blk);
                prop_assert!(fast.fast_used());
                prop_assert_eq!(got, want, "pass {}", k);
                for y in 0..h {
                    for x in 0..w {
                        let (m, neg) = generic.coefficient(x, y);
                        prop_assert_eq!(fast.coefficient(x, y), (m, neg && m != 0), "({}, {}) pass {}", x, y, k);
                        if k == total as usize {
                            let v = data[y * w + x];
                            prop_assert_eq!(m >> 1, u64::from(v & !NEG), "({}, {})", x, y);
                        }
                    }
                }
            }
        }
    }
}

/// A block of 64-bit magnitudes with signs past 32 bit-planes: mostly
/// zero, some small, a few at the block's depth.
fn deep_block() -> impl Strategy<Value = (usize, usize, Orient, u32, Vec<u64>)> {
    (1usize..=24, 1usize..=24, 0usize..4, 26u32..=50).prop_flat_map(|(w, h, o, depth)| {
        let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][o];
        let top = 1u64 << depth;
        let sample = prop_oneof![
            6 => Just(0u64),
            3 => 0u64..8,
            1 => (top / 2)..top,
        ]
        .prop_flat_map(|m| (Just(m), any::<bool>()))
        .prop_map(|(m, neg)| if neg && m != 0 { m | 1 << 63 } else { m });
        (
            Just(w),
            Just(h),
            Just(orient),
            Just(depth),
            proptest::collection::vec(sample, w * h),
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Code-blocks of 64-bit magnitudes, past what 32 bits hold, decode as
    /// those of 32-bit ones do: every pass from the length found for it,
    /// removing about the squared error the coder says it does, and every
    /// pass to the coefficients.
    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "a decoded coefficient is an integer or an integer and a half, exactly"
    )]
    fn deep_passes_decode_from_their_lengths(
        (w, h, orient, depth, data) in deep_block(),
        reversible: bool,
        style in 0u8..64,
    ) {
        let frac = if reversible { 0 } else { 6 };
        let mag = |v: u64| v & !(1 << 63);
        let data: Vec<u64> = data.iter().map(|&v| if mag(v) >> frac == 0 { 0 } else { v }).collect();
        let or = data.iter().fold(0, |a, &v| a | mag(v));
        let p = (64 - or.leading_zeros()).saturating_sub(frac);
        prop_assume!(p > 0);
        prop_assert!(p + frac <= depth + 1);
        let total = 3 * p - 2;
        let mut out = Vec::new();
        let mut passes = Vec::new();
        let job = Job { data: &data, width: w, height: h, orient, planes: p, passes: total, reversible, frac, stop: 0.0, weight: 1.0, style };
        Coder::default().code(Level::new(), &job, &mut out, &mut passes);
        prop_assert_eq!(passes.len() as u32, total);
        let lens: Vec<u32> = passes.iter().map(|p| p.len).collect();
        let n = (w, h, orient, p, style, reversible);
        let run = |c: &[Contribution]| decode(&out, c, n.0, n.1, n.2, n.3, n.4, n.5);
        let half = if reversible { 0.0 } else { 0.5 };
        let err = |recon: &[f64]| -> f64 {
            data.iter()
                .zip(recon)
                .map(|(&v, &r)| {
                    let m = mag(v);
                    let x = if m == 0 { 0.0 } else { (m as f64 + half) / f64::from(frac).exp2() };
                    (x - r) * (x - r)
                })
                .sum()
        };
        let mut before = err(&vec![0.0; w * h]);
        for k in 0..total as usize {
            let whole = run(&contributions(&lens, k + 1, style, true));
            let cut = run(&contributions(&lens, k + 1, style, false));
            prop_assert_eq!(&whole, &cut, "pass {} at {} bytes", k, lens[k]);
            let after = err(&whole);
            // The figures are summed in f64 past 32 bit-planes.
            prop_assert!((before - after - passes[k].gain).abs() <= 1e-6 * before.max(1.0),
                "pass {}: removed {} but coded {}", k, before - after, passes[k].gain);
            before = after;
        }
        let last = run(&contributions(&lens, total as usize, style, true));
        for (&v, &r) in data.iter().zip(&last) {
            let m = (mag(v) >> frac) as f64;
            let want = if reversible || m == 0.0 { m } else { m + 0.5 };
            prop_assert_eq!(r, want);
        }
    }
}

/// The coefficients of J.10's two code-blocks code to bytes that decode,
/// in the contexts of Tables J.22 and J.23, to the decisions there, and
/// under predictable termination (D.4.2) to the example's own bytes.
#[test]
fn the_worked_example_codes_to_its_bytes() {
    for block in &spec::EXAMPLE {
        let data: Vec<u32> = block
            .coefficients
            .iter()
            .map(|&v| v.unsigned_abs() | if v < 0 { NEG } else { 0 })
            .collect();
        for style in [0, block_style::ERTERM] {
            let job = Job {
                data: &data,
                width: 1,
                height: data.len(),
                orient: block.orient,
                planes: block.planes,
                passes: u32::from(block.passes),
                reversible: true,
                frac: 0,
                stop: 0.0,
                weight: 1.0,
                style,
            };
            let mut out = Vec::new();
            let mut passes = Vec::new();
            Coder::default().code(Level::new(), &job, &mut out, &mut passes);
            assert_eq!(passes.len(), usize::from(block.passes));
            if style == block_style::ERTERM {
                assert_eq!(out, block.bytes);
            }
            out.extend_from_slice(&[0xFF, 0xFF]);
            let mut mq = Mq::new(&out);
            let mut cx = spec::initial();
            for (i, &(label, bit)) in block.decisions.iter().enumerate() {
                assert_eq!(mq.decode(&mut cx[label]), bit, "style {style} decision {i}");
            }
        }
    }
}

#[test]
fn the_specialised_decoder_agrees() {
    // A 64x64 block of a gradient with noise, through the decoder's
    // specialised path.
    let (w, h) = (64usize, 61usize);
    let mut data = Vec::with_capacity(w * h);
    let mut seed = 12345u32;
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let v = ((x * 7 + y * 3) as u32 + (seed >> 24)) % 300;
            data.push(if seed & 1 != 0 { v | NEG } else { v });
        }
    }
    specialised_round_trip(w, h, &data);
}

/// A block of zeros but for a sample in a hundred or so: most columns of
/// its cleanup passes have nothing significant in or around them, and the
/// specialised decoder takes their run-length decisions together, between
/// the columns it decodes one by one.
#[test]
fn the_specialised_decoder_agrees_on_a_sparse_block() {
    let (w, h) = (64usize, 64usize);
    let mut data = vec![0u32; w * h];
    let mut seed = 2024u32;
    for v in &mut data {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        if (seed >> 16).is_multiple_of(97) {
            let m = 1 + (seed >> 8) % 255;
            *v = if seed & 1 != 0 { m | NEG } else { m };
        }
    }
    let set = data.iter().filter(|&&v| v != 0).count();
    assert!((20..100).contains(&set), "{set} samples set");
    specialised_round_trip(w, h, &data);
}

/// Blocks of zeros but for a sample in sixty or so, of whole and of part
/// groups of 16 columns and stripes of four rows: the coder takes the
/// columns between the samples in runs, a run's first column again where
/// the sample before it has just become significant, and the decoder reads
/// back what was coded.
#[test]
fn sparse_blocks_of_part_groups_and_stripes_round_trip() {
    for (w, h) in [
        (64, 61),
        (37, 23),
        (61, 9),
        (17, 5),
        (16, 4),
        (1, 9),
        (64, 3),
    ] {
        let mut data = vec![0u32; w * h];
        let mut seed = 77u32 + (w * 131 + h) as u32;
        for v in &mut data {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            if (seed >> 16).is_multiple_of(61) {
                let m = 1 + (seed >> 8) % 1023;
                *v = if seed & 1 != 0 { m | NEG } else { m };
            }
        }
        // A sample for the block to have a plane, where chance gave none.
        data[w * h / 2] |= 0x155;
        specialised_round_trip(w, h, &data);
    }
}

/// Codes `data`, a block of `w` by `h` coefficients, with and without
/// bypass, and decodes each through the decoder's specialised path to the
/// coefficients coded.
fn specialised_round_trip(w: usize, h: usize, data: &[u32]) {
    let p = planes(data, 0);
    let job = Job {
        data,
        width: w,
        height: h,
        orient: Orient::Hh,
        planes: p,
        passes: 3 * p - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
        style: 0,
    };
    for bypass in [false, true] {
        let style = if bypass { block_style::BYPASS } else { 0 };
        let mut out = Vec::new();
        let mut passes = Vec::new();
        Coder::default().code(Level::new(), &Job { style, ..job }, &mut out, &mut passes);
        let lens: Vec<u32> = passes.iter().map(|p| p.len).collect();
        let contributions = contributions(&lens, lens.len(), style, true);
        let blk = DecBlock {
            width: w as u32,
            height: h as u32,
            orient: Orient::Hh,
            style: if bypass { block_style::BYPASS } else { 0 },
            planes: p,
            top: p,
            contributions: &contributions,
            strict: None,
        };
        let mut dec = Decoder::default();
        dec.decode(&out, &blk);
        assert!(dec.fast_used());
        for y in 0..h {
            for x in 0..w {
                let (m, neg) = dec.coefficient(x, y);
                let v = data[y * w + x];
                assert_eq!(m >> 1, u64::from(v & !NEG), "bypass {bypass} ({x}, {y})");
                if v & !NEG != 0 {
                    assert_eq!(neg, v & NEG != 0);
                }
            }
        }
    }
}

/// A block coded under `stop`: its bytes, each pass's length and gain, and
/// the least slope its coding went on past.
fn stopped(job: &Job<'_>, stop: f64) -> (Vec<u8>, Vec<(u32, u64)>, f64) {
    let (mut out, mut passes) = (Vec::new(), Vec::new());
    let job = Job {
        data: job.data,
        stop,
        ..*job
    };
    let least = Coder::default().code(Level::new(), &job, &mut out, &mut passes);
    let passes = passes.iter().map(|p| (p.len, p.gain.to_bits())).collect();
    (out, passes, least)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// The least slope a block's coding went on past is the highest stop
    /// that codes it the same: under any stop up to it the bytes, lengths
    /// and gains are those it has, and under any above it coding stops
    /// sooner. An encode spread over threads holds a block coded before
    /// its stop was known by this.
    #[test]
    fn a_stop_up_to_the_least_slope_past_codes_a_block_the_same(
        (w, h, orient, data) in block(),
        reversible: bool,
        style in 0u8..64,
        weight in 0.01f64..100.0,
        factors in proptest::collection::vec(0.0f64..3.0, 1..8),
    ) {
        let p = planes(&data, 0);
        prop_assume!(p > 0);
        let job = Job {
            data: &data,
            width: w,
            height: h,
            orient,
            planes: p,
            passes: 3 * p - 2,
            reversible,
            frac: 0,
            stop: 0.0,
            weight,
            style,
        };
        // From every pass coded, each stop a factor of the least slope the
        // last went on past: at or below it, or above, where coding stops
        // sooner and there is a new least to go from.
        let (mut stop, mut was) = (0.0, stopped(&job, 0.0));
        for f in factors {
            if !was.2.is_finite() {
                // Nowhere to stop: every stop codes it so.
                let any = stopped(&job, f * 1e12);
                prop_assert_eq!(&any.0, &was.0);
                prop_assert_eq!(&any.1, &was.1);
                break;
            }
            // A factor of the least slope, or of the stop where that is
            // not below it.
            let next = (was.2 * f.max(0.5)).max(stop);
            let now = stopped(&job, next);
            if next <= was.2 {
                prop_assert_eq!(&now.0, &was.0, "stop {} to {}, least {}", stop, next, was.2);
                prop_assert_eq!(&now.1, &was.1);
                prop_assert_eq!(now.2.to_bits(), was.2.to_bits());
            } else {
                prop_assert!(
                    now.1.len() < was.1.len(),
                    "stop {} to {} past the least slope {} codes {} passes of {}",
                    stop, next, was.2, now.1.len(), was.1.len()
                );
            }
            (stop, was) = (next, now);
        }
    }
}

/// The zero coding contexts worked out in maps are those of Table D.1, as
/// the decoder's tables have them, for every neighbourhood of a sample and
/// every orientation.
#[test]
fn zero_contexts_are_the_tables() {
    use crate::tier1::fast::ZC;
    for orient in 0..3u8 {
        for (window, &want) in ZC[usize::from(orient)].iter().enumerate() {
            // The sample itself is in the window's middle bit.
            if window & 0x10 != 0 {
                continue;
            }
            let at = |b: usize| (window >> b & 1) as u64;
            let around = Around {
                nw: at(0),
                n: at(1),
                ne: at(2),
                w: at(3),
                e: at(5),
                sw: at(6),
                s: at(7),
                se: at(8),
            };
            let z = around.zero_contexts(orient);
            let context = z
                .iter()
                .enumerate()
                .fold(0, |c, (i, &m)| c | ((m & 1) as u8) << i);
            assert_eq!(context, want, "orientation {orient}, window {window:#011b}");
        }
    }
}

/// The sign contexts and flips worked out in maps are those of Table D.3,
/// for every significance and sign of a sample's four nearest neighbours.
#[test]
fn sign_contexts_are_the_table() {
    use crate::tier1::fast::SC;
    for (index, &want) in SC.iter().enumerate() {
        // North, south, west and east, each its significance then its sign.
        let at = |b: usize| (index >> b & 1) as u64;
        let around = Around {
            n: at(0),
            s: at(2),
            w: at(4),
            e: at(6),
            nw: 0,
            ne: 0,
            sw: 0,
            se: 0,
        };
        let (q, flip) = around.sign_contexts([at(1), at(3), at(5), at(7)]);
        let entry = (q[0] & 1) | (q[1] & 1) << 1 | (q[2] & 1) << 2 | (flip & 1) << 3;
        assert_eq!(entry as u8, want, "index {index:#010b}");
    }
}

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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// A block codes to the same bytes, pass lengths and gains at every
    /// instruction set level, whether its lists are closed up by a compress
    /// or by shuffles.
    #[test]
    fn every_level_codes_a_block_the_same(
        (w, h, orient, data) in block(),
        reversible: bool,
        style in 0u8..64,
    ) {
        let p = planes(&data, 0);
        prop_assume!(p > 0);
        let job = Job { data: &data, width: w, height: h, orient, planes: p, passes: 3 * p - 2, reversible, frac: 0, stop: 0.0, weight: 1.0, style };
        let code = |level: Level| {
            let (mut out, mut passes) = (Vec::new(), Vec::new());
            Coder::default().code(level, &job, &mut out, &mut passes);
            let passes: Vec<(u32, u64)> = passes.iter().map(|p| (p.len, p.gain.to_bits())).collect();
            (out, passes)
        };
        let want = code(Level::baseline());
        for level in levels() {
            prop_assert_eq!(&code(level), &want, "{:?}", level);
        }
    }
}

/// A plain model of the samples of a block in the order of the scan: for
/// each word, its 64 samples and the map of their signs.
fn scan_plain<M: Magnitude>(data: &[M], w: usize, h: usize) -> Vec<(Vec<M>, u64)> {
    let mut words = Vec::new();
    for s in 0..h.div_ceil(4) {
        for g in 0..w.div_ceil(GROUP) {
            let (mut word, mut signs) = (vec![M::default(); 64], 0);
            for r in 0..4 {
                for x in 0..GROUP {
                    let (y, x0) = (4 * s + r, GROUP * g + x);
                    if y < h && x0 < w {
                        word[4 * x + r] = data[y * w + x0];
                        signs |= u64::from(data[y * w + x0].sign()) << (4 * x + r);
                    }
                }
            }
            words.push((word, signs));
        }
    }
    words
}

/// Takes `data` into the order of the scan at every level, into a buffer
/// that holds what a block before left there, and checks it against
/// [`scan_plain`].
fn takes_as_plain<M: Magnitude + std::fmt::Debug + PartialEq>(
    data: &[M],
    w: usize,
    h: usize,
    stale: M,
) {
    let want = scan_plain(data, w, h);
    let (stripes, groups) = (h.div_ceil(4), w.div_ceil(GROUP));
    let pitch = groups + 2;
    for level in levels() {
        let mut scan = vec![stale; 64 * stripes * groups];
        let (mut neg, mut inside) = ([0; MAP], [0; MAP]);
        dispatch!(level, simd => take(simd, data, w, h, &mut scan, &mut neg, &mut inside));
        for (i, (word, signs)) in want.iter().enumerate() {
            let (s, g) = (i / groups, i % groups);
            let k = at((s + 1) * pitch + g + 1);
            assert_eq!(
                &scan[64 * i..64 * i + 64],
                word.as_slice(),
                "{w}x{h} word {i} at {level:?}"
            );
            assert_eq!(neg[k], *signs, "{w}x{h} word {i} at {level:?}");
            let has = (0..64).fold(0, |m, p| {
                let (x, y) = (GROUP * g + p / 4, 4 * s + p % 4);
                m | u64::from(x < w && y < h) << p
            });
            assert_eq!(inside[k], has, "{w}x{h} word {i} at {level:?}");
        }
    }
}

/// A small xorshift generator for the tests below.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A block's samples go into the order of the scan as a plain loop puts
/// them, in whole words and part ones, in 32 bits and in 64.
#[test]
fn samples_take_the_order_of_the_scan() {
    let mut rng = Rng(99);
    for (w, h) in [
        (64, 64),
        (16, 4),
        (48, 9),
        (37, 23),
        (1, 1),
        (5, 70),
        (1024, 4),
        (4, 1024),
    ] {
        let narrow: Vec<u32> = (0..w * h).map(|_| rng.next() as u32).collect();
        takes_as_plain(&narrow, w, h, 0xDEAD_BEEF);
        let wide: Vec<u64> = (0..w * h).map(|_| rng.next()).collect();
        takes_as_plain(&wide, w, h, 0xDEAD_BEEF);
    }
}

/// The counts of runs of quiet columns, and the first sample of each
/// column, are what plain loops over the columns make of them; and the run
/// bytes made from the counts carry them in each column's first row, with
/// those joined to one column's count, and a run of one as its decision.
#[test]
fn spans_and_firsts_are_their_plain_forms() {
    let mut rng = Rng(7);
    for round in 0..4000 {
        let m = match round % 3 {
            0 => rng.next(),
            1 => rng.next() & rng.next(),
            _ => rng.next() & rng.next() & rng.next(),
        };
        // Fewer than all 16 columns.
        let c = columns(m) & !(1 << (4 * (round % 16)));
        let spans = spans(c);
        let mut run = 0;
        for x in 0..16 {
            run = if c >> (4 * x) & 1 != 0 { run + 1 } else { 0 };
            assert_eq!(spans >> (4 * x) & 0xF, run, "{c:x} column {x}");
        }
        let first = lowest(m);
        for x in 0..16 {
            let nibble = m >> (4 * x) & 0xF;
            let want = if nibble == 0 {
                0
            } else {
                1 << nibble.trailing_zeros()
            };
            assert_eq!(first >> (4 * x) & 0xF, want, "{m:x} column {x}");
            assert_eq!(spread(c) >> (4 * x) & 0xF, 0xF * (c >> (4 * x) & 1));
        }
        // Up to as many quiet columns met before the word as join its
        // first run, joined to one column's.
        let lead = 1u64 << (4 * (rng.next() % 16));
        let joined = if round % 3 == 0 { 0 } else { round % 50 };
        for level in levels() {
            let bytes = dispatch!(level, simd => run_bytes(simd, spans, lead, joined).to_array());
            for x in 0..16 {
                let count =
                    (spans >> (4 * x) & 0xF) as u32 + if lead == 1 << (4 * x) { joined } else { 0 };
                let want = if count == 1 {
                    (CTX_RUN << 1) as u8
                } else {
                    RUN | count.wrapping_sub(1) as u8
                };
                if count != 0 {
                    assert_eq!(bytes[4 * x], want, "{spans:x} column {x} at {level:?}");
                }
            }
        }
    }
}
