//! The HT block coder against the HT block decoder: every cut of a block
//! decodes to the coefficients it stands for, and removes the error it
//! says.

use super::*;
use crate::tier1::{Block, Decoder, Faults, holds_marker};
use crate::tile::{Contribution, NONE, Orient};

/// A small generator, the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A block of `w` by `h` magnitudes of at most `bits` bits, the sign in
/// bit 31, of which about one in `sparse` is not zero.
fn block(rng: &mut Rng, w: usize, h: usize, bits: u32, sparse: u64) -> Vec<u32> {
    (0..w * h)
        .map(|_| {
            if rng.below(sparse) != 0 {
                return 0;
            }
            // Magnitudes of every width up to `bits`.
            let width = 1 + rng.below(u64::from(bits)) as u32;
            let m = (rng.next() as u32) & ((1 << width) - 1);
            m | (rng.below(2) as u32) << 31
        })
        .collect()
}

fn contribution(start: usize, len: u32, passes: u16) -> Contribution {
    Contribution {
        start,
        len,
        passes,
        layer: 0,
        new_segment: true,
        next: NONE,
    }
}

/// The samples the significance propagation pass at the plane below
/// `plane` visits, and of those the ones it finds significant, as T.814
/// 7.4 scans them.
fn propagated(data: &[u64], (w, h): (usize, usize), shift: u32, vcausal: bool) -> Vec<bool> {
    let significant: Vec<bool> = data.iter().map(|&m| m >> shift != 0).collect();
    let mut found = vec![false; w * h];
    for y0 in (0..h).step_by(4) {
        for x in 0..w {
            for y in y0..(y0 + 4).min(h) {
                if significant[y * w + x] {
                    continue;
                }
                let mut near = false;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                        if (dx, dy) == (0, 0) || nx < 0 || ny < 0 {
                            continue;
                        }
                        let (nx, ny) = (nx as usize, ny as usize);
                        if nx >= w || ny >= h || vcausal && dy == 1 && y % 4 == 3 {
                            continue;
                        }
                        near |= significant[ny * w + nx] || found[ny * w + nx];
                    }
                }
                if near {
                    found[y * w + x] = data[y * w + x] >> (shift - 1) & 1 != 0;
                }
            }
        }
    }
    found
}

const NEG: u32 = 1 << 31;

/// Codes `data` and decodes each of its cuts, in both of the ways a packet
/// can give it: its set's passes alone, under the zero bit-planes that
/// skip the sets before; and after those sets' placeholder passes.
fn round_trip<M: Magnitude>(data: &[M], (w, h): (usize, usize), frac: u32, vcausal: bool) {
    let mags: Vec<u64> = data.iter().map(|m| m.magnitude()).collect();
    let or = mags.iter().fold(0, |a, &m| a | m);
    let planes = (64 - or.leading_zeros()).saturating_sub(frac);
    let reversible = frac == 0;
    let style = block_style::HT | if vcausal { block_style::VCAUSAL } else { 0 };
    let job = Job {
        data,
        width: w,
        height: h,
        orient: Orient::Hh,
        planes,
        passes: if planes == 0 { 0 } else { 3 * planes - 2 },
        reversible,
        frac,
        stop: 0.0,
        weight: 1.0,
        style,
    };
    let mut coder = Coder::default();
    let (mut out, mut passes, mut sets) = (vec![0xAA; 3], Vec::new(), Vec::new());
    coder.code(&job, false, &mut out, &mut passes, &mut sets);
    if planes == 0 {
        assert!(passes.is_empty() && out.len() == 3);
        return;
    }
    assert_eq!(passes.len() as u32, 3 * planes - 2);
    assert_eq!(sets.len(), SET_VALUES * planes as usize);
    let value = |m: u64| {
        if m == 0 {
            0.0
        } else {
            (m as f64 + if reversible { 0.0 } else { 0.5 }) / f64::from(1u32 << frac)
        }
    };
    let before: f64 = mags.iter().map(|&m| value(m) * value(m)).sum();
    let mut decoder = Decoder::default();
    let mut removed = 0.0;
    let mut last_len = 0;
    for (cut, pass) in passes.iter().enumerate() {
        let (set, refinements) = (cut as u32 / 3, cut as u32 % 3);
        let plane = planes - 1 - set;
        let v = &sets[SET_VALUES * set as usize..][..SET_VALUES];
        let cleanup = 3 + v[0] as usize;
        let (from, len) = match refinements {
            0 => (0, 0),
            1 => (v[1], v[2]),
            _ => (v[1] + v[2], v[3]),
        };
        let segment = &out[cleanup..cleanup + v[1] as usize];
        let refinement = &out[cleanup + from as usize..][..len as usize];
        for bytes in [segment, refinement] {
            assert!(!holds_marker(bytes) && bytes.last() != Some(&0xFF));
        }
        assert!(v[1] >= 2 && len < 2047);

        // What the cut stands for: each coefficient at twice its
        // magnitude, with the half bit of the last plane decoded.
        let shift = frac + plane;
        let found = if refinements > 0 {
            propagated(&mags, (w, h), shift, vcausal)
        } else {
            Vec::new()
        };
        let expected: Vec<u64> = mags
            .iter()
            .enumerate()
            .map(|(i, &m)| {
                let q = m >> shift;
                if q != 0 {
                    if refinements == 2 {
                        let q = m >> (shift - 1);
                        (2 * q + 1) << (plane - 1)
                    } else {
                        (2 * q + 1) << plane
                    }
                } else if refinements > 0 && found[i] {
                    3 << (plane - 1)
                } else {
                    0
                }
            })
            .collect();

        // A segment of no bytes is not decoded, and says what one of
        // zero bits would.
        let mut kept = vec![contribution(cleanup, v[1], 1)];
        if refinements > 0 {
            kept.push(contribution(
                cleanup + from as usize,
                len,
                refinements as u16,
            ));
        }
        let mut after = kept.clone();
        after[0].passes = 3 * set as u16 + 1;
        for (contributions, planes) in [(kept, planes - set), (after, planes)] {
            let faults = decoder.decode(
                &out,
                &Block {
                    width: w as u32,
                    height: h as u32,
                    orient: Orient::Hh,
                    style,
                    planes,
                    contributions: &contributions,
                },
            );
            assert_eq!(faults, Faults::default(), "cut {cut} of {w}x{h}");
            for y in 0..h {
                for x in 0..w {
                    let (m, neg) = decoder.coefficient(x, y);
                    let i = y * w + x;
                    assert_eq!(m, expected[i], "cut {cut} of {w}x{h} at ({x}, {y})");
                    if m != 0 {
                        assert_eq!(neg, data[i].sign() != 0, "cut {cut} at ({x}, {y})");
                    }
                }
            }
        }

        // The error the cuts up to this one remove, where it is one the
        // allocation can make.
        removed += pass.gain;
        if pass.len != last_len {
            last_len = pass.len;
            assert_eq!(pass.len, v[1] + len);
            let left: f64 = mags
                .iter()
                .zip(&expected)
                .map(|(&m, &e)| {
                    // A reversible coefficient decoded down to plane 0,
                    // where its half bit then lies, is exact.
                    let whole = reversible && e & 1 != 0;
                    let r = if whole {
                        (e >> 1) as f64
                    } else {
                        e as f64 / 2.0
                    };
                    (value(m) - r) * (value(m) - r)
                })
                .sum();
            let close = (before - left - removed).abs() <= 1e-9 * before.max(1.0);
            assert!(close, "cut {cut}: {removed} of {}", before - left);
        }
    }

    // Coded for every pass, the block is its last set alone.
    let (mut whole, mut all, mut one) = (Vec::new(), Vec::new(), Vec::new());
    coder.code(&job, true, &mut whole, &mut all, &mut one);
    let last = &sets[SET_VALUES * (planes as usize - 1)..];
    assert_eq!(whole, out[3 + last[0] as usize..][..last[1] as usize]);
    assert_eq!(all.len(), passes.len());
    assert_eq!(all.last().unwrap().len, last[1]);
    assert!(all[..all.len() - 1].iter().all(|p| p.gain == 0.0));
    assert_eq!(one[one.len() - SET_VALUES..], [0, last[1], 0, 0]);
}

#[test]
fn every_cut_decodes_to_what_it_stands_for() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let shapes = [
        (1, 1),
        (2, 2),
        (1, 7),
        (7, 1),
        (3, 5),
        (4, 4),
        (5, 9),
        (8, 8),
        (16, 3),
        (13, 17),
        (32, 32),
        (64, 64),
        (4, 1024),
        (1024, 4),
        (33, 64),
    ];
    for (w, h) in shapes {
        for (bits, sparse) in [(1, 1), (3, 1), (9, 2), (14, 1), (20, 7), (24, 40), (6, 300)] {
            for frac in [0, 6] {
                let data = block(&mut rng, w, h, bits + frac, sparse);
                round_trip(&data, (w, h), frac, rng.below(2) == 0);
            }
        }
    }
}

/// Blocks whose samples take every bit a 32-bit magnitude has, where the
/// residuals reach their extensions and the bit-streams their stuffing.
#[test]
fn deep_and_uniform_blocks_round_trip() {
    let mut rng = Rng(77);
    for (w, h) in [(8, 8), (5, 3), (64, 64)] {
        let ones = vec![0x7FFF_FFFFu32; w * h];
        round_trip(&ones, (w, h), 0, false);
        let alternate: Vec<u32> = (0..w * h)
            .map(|i| if i % 2 == 0 { 0x7FFF_FFFF } else { NEG | 1 })
            .collect();
        round_trip(&alternate, (w, h), 0, true);
        let deep = block(&mut rng, w, h, 31, 1);
        round_trip(&deep, (w, h), 0, false);
        round_trip(&deep, (w, h), 6, false);
    }
    round_trip(&[0u32; 12], (4, 3), 0, false);
    round_trip(&[1u32], (1, 1), 0, false);
    round_trip(&[NEG | 1], (1, 1), 6, false);
}

/// Magnitudes of more than 32 bits, whose residuals take the U-VLC's
/// extension (T.814 Table 3).
#[test]
fn wide_magnitudes_round_trip() {
    let mut rng = Rng(5);
    for (w, h, bits) in [(4, 4, 40), (9, 6, 45), (16, 16, 52), (3, 2, 60)] {
        let data: Vec<u64> = (0..w * h)
            .map(|_| {
                let width = 1 + rng.below(bits) as u32;
                (rng.next() & ((1 << width) - 1)) | rng.below(2) << 63
            })
            .collect();
        round_trip(&data, (w, h), 0, false);
        round_trip(&data, (w, h), 6, true);
    }
}

/// What T.814 gives no meaning to decodes to a block of zeros, and is
/// reported: a cleanup segment too short, one whose last bytes give its
/// MEL and VLC byte-streams no bytes or more than it has, and one whose
/// MagSgn bit-stream runs out. A segment that holds a marker is reported
/// as any code-block's is.
#[test]
fn damaged_segments_decode_to_zeros() {
    let mut rng = Rng(11);
    let (w, h) = (16, 12);
    let data = block(&mut rng, w, h, 12, 1);
    let or = data.iter().fold(0, |a, &m| a | m & !NEG);
    let planes = 32 - or.leading_zeros();
    let job = Job {
        data: &data,
        width: w,
        height: h,
        orient: Orient::Ll,
        planes,
        passes: 3 * planes - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
        style: block_style::HT,
    };
    let (mut whole, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(&job, true, &mut whole, &mut passes, &mut sets);
    let len = whole.len();
    let suffix = 16 * usize::from(whole[len - 1]) + usize::from(whole[len - 2] & 15);
    let mut decoder = Decoder::default();
    let mut decode = |bytes: &[u8], passes: u16, planes: u32| {
        let contributions = [contribution(0, bytes.len() as u32, passes)];
        let faults = decoder.decode(
            bytes,
            &Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                contributions: &contributions,
            },
        );
        let zero = (0..h).all(|y| (0..w).all(|x| decoder.coefficient(x, y).0 == 0));
        (faults, zero)
    };
    let damaged = Faults {
        damaged: true,
        ..Faults::default()
    };
    assert_eq!(decode(&whole, 1, 1), (Faults::default(), false));
    // One byte, and a suffix of none, of one byte and of more than the
    // segment's.
    assert_eq!(decode(&whole[..1], 1, 1), (damaged, true));
    for suffix in [0, 1, len + 1, 4095] {
        let mut bad = whole.clone();
        bad[len - 1] = (suffix >> 4) as u8;
        bad[len - 2] = bad[len - 2] & 0xF0 | (suffix & 15) as u8;
        assert_eq!(decode(&bad, 1, 1), (damaged, true), "a suffix of {suffix}");
    }
    // The MagSgn byte-stream cut to its first byte.
    let cut = [&whole[..1], &whole[len - suffix..]].concat();
    assert_eq!(decode(&cut, 1, 1), (damaged, true));
    // A cleanup pass below the block's last bit-plane.
    let too_many = Faults {
        too_many_passes: true,
        ..Faults::default()
    };
    assert_eq!(decode(&whole, 4, 1), (too_many, true));
    // A marker among the MagSgn bytes: the rest of them misread, at best.
    let mut marked = whole.clone();
    marked[1] = 0xFF;
    marked[2] = 0x93;
    assert!(decode(&marked, 1, 1).0.marker);
}
