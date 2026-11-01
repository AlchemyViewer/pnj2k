use super::*;
use crate::encoder::mq::pass_lengths;
use crate::tier1::{Block as DecBlock, Decoder};
use crate::tile::Contribution;
use proptest::prelude::*;

/// A block of quantised coefficients: sizes, orientation, and magnitudes
/// with signs, mostly small, a few large, many zero.
fn block() -> impl Strategy<Value = (usize, usize, Orient, Vec<u32>)> {
    (1usize..=64, 1usize..=64, 0usize..4).prop_flat_map(|(w, h, o)| {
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

/// Decodes the first `passes` passes from `bytes`, giving each
/// coefficient's reconstruction in units of the step.
fn decode(
    bytes: &[u8],
    w: usize,
    h: usize,
    orient: Orient,
    planes: u32,
    passes: u32,
    reversible: bool,
) -> Vec<f64> {
    let contributions = [Contribution {
        start: 0,
        len: bytes.len() as u32,
        passes: passes as u16,
        layer: 0,
        new_segment: true,
        next: crate::tile::NONE,
    }];
    let blk = DecBlock {
        width: w as u32,
        height: h as u32,
        orient,
        style: 0,
        planes,
        contributions: &contributions,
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

    /// Every pass decodes from the length found for it, to what the whole
    /// codeword decodes to over the same passes, and removes the squared
    /// error the coder says it does.
    #[test]
    fn passes_decode_from_their_lengths((w, h, orient, data) in block(), reversible: bool, fraction: bool) {
        // Irreversible magnitudes may carry fraction bits below plane 0;
        // those below one step code nothing, and count as zero.
        let frac = if fraction && !reversible { 3 } else { 0 };
        let data: Vec<u32> = data.iter().map(|&v| if (v & !NEG) >> frac == 0 { 0 } else { v }).collect();
        let p = planes(&data, frac);
        prop_assume!(p > 0);
        let total = 3 * p - 2;
        let mut out = Vec::new();
        let mut passes = Vec::new();
        let job = Job { data: &data, width: w, height: h, orient, planes: p, passes: total, reversible, frac, stop: 0.0, weight: 1.0 };
        Coder::default().code(Level::new(), &job, &mut out, &mut passes);
        prop_assert_eq!(passes.len() as u32, total);
        let snaps: Vec<_> = passes.iter().map(|p| p.snap).collect();
        let mut lens = Vec::new();
        pass_lengths(&out, &snaps, &mut lens);
        let mut before = error(&data, &vec![0.0; w * h], reversible, frac);
        for k in 0..total as usize {
            let whole = decode(&out, w, h, orient, p, k as u32 + 1, reversible);
            let cut = decode(&out[..lens[k] as usize], w, h, orient, p, k as u32 + 1, reversible);
            prop_assert_eq!(&whole, &cut, "pass {} at {} bytes", k, lens[k]);
            let after = error(&data, &whole, reversible, frac);
            let gain = passes[k].gain;
            prop_assert!((before - after - gain).abs() <= 1e-6 * before.max(1.0),
                "pass {}: removed {} but coded {}", k, before - after, gain);
            before = after;
        }
        // Every pass decoded: the coefficients exactly, or to the middle of
        // their last step.
        let last = decode(&out, w, h, orient, p, total, reversible);
        for (&v, &r) in data.iter().zip(&last) {
            let m = f64::from((v & !NEG) >> frac);
            let want = if reversible || m == 0.0 { m } else { m + 0.5 };
            prop_assert_eq!(r, want);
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
    let p = planes(&data, 0);
    let mut out = Vec::new();
    let mut passes = Vec::new();
    let job = Job {
        data: &data,
        width: w,
        height: h,
        orient: Orient::Hh,
        planes: p,
        passes: 3 * p - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
    };
    Coder::default().code(Level::new(), &job, &mut out, &mut passes);
    let contributions = [Contribution {
        start: 0,
        len: out.len() as u32,
        passes: (3 * p - 2) as u16,
        layer: 0,
        new_segment: true,
        next: crate::tile::NONE,
    }];
    let blk = DecBlock {
        width: w as u32,
        height: h as u32,
        orient: Orient::Hh,
        style: 0,
        planes: p,
        contributions: &contributions,
    };
    let mut dec = Decoder::default();
    dec.decode(&out, &blk);
    assert!(dec.fast_used());
    for y in 0..h {
        for x in 0..w {
            let (m, neg) = dec.coefficient(x, y);
            let v = data[y * w + x];
            assert_eq!(m >> 1, u64::from(v & !NEG), "({x}, {y})");
            if v & !NEG != 0 {
                assert_eq!(neg, v & NEG != 0);
            }
        }
    }
}
