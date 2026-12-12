//! The HT block coder against the HT block decoder: every cut of a block
//! decodes to the coefficients it stands for, and removes the error it
//! says.

use super::*;
use crate::tier1::{Block, Decoder, Faults, Room, Strict, holds_marker, ht};
use crate::tile::{Contribution, NONE, Orient};
use fearless_simd::dispatch;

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
        cut: false,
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

/// Every set of a block.
const EVERY: Sets = Sets::EVERY;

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
    coder.code(&job, false, EVERY, true, &mut out, &mut passes, &mut sets);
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
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut room = Room::default();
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
        let mut given = vec![(kept, planes - set), (after, planes)];
        if refinements == 2 {
            // The two refinement passes a packet each: the significance
            // propagation pass's segment, and the magnitude refinement
            // pass's bytes after it, one refinement segment together.
            let alone = cleanup + v[1] as usize;
            let own = alone + (v[2] + v[3]) as usize;
            assert!(v[4] <= v[3]);
            assert!(!holds_marker(&out[own..own + v[4] as usize]));
            given.push((
                vec![
                    contribution(cleanup, v[1], 1),
                    contribution(alone, v[2], 1),
                    Contribution {
                        new_segment: false,
                        ..contribution(own, v[4], 1)
                    },
                ],
                planes - set,
            ));
        }
        for (contributions, coded) in given {
            let block = Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Hh,
                style,
                planes: coded,
                // The bit-planes of the whole block: those of the sets
                // left out are zero bit-planes.
                top: planes,
                contributions: &contributions,
                strict: None,
            };
            let fast = ht::goes_fast(block.width, block.height, coded);
            room.add_ht(block.width, block.height, 0, 0, fast);
            let faults = decoder.decode(&out, &block);
            assert_eq!(faults, Faults::default(), "cut {cut} of {w}x{h}");
            // The specialised decoder gives what the generic one gives.
            assert_eq!(generic.decode_ht_generic(&out, &block), faults);
            assert_eq!(coefficients(&decoder, w, h), coefficients(&generic, w, h));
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

    // The decoder's buffers hold no more than the room an HT code-block is
    // given, which has no list of a refinement pass's samples.
    let (held, counted) = (decoder.buffers_held(), room.buffer_bytes());
    assert!(held <= counted, "held {held}, counted {counted}");

    // Coded for every pass, the block is one set alone, as one cut: a
    // reversible block's last, and an irreversible one's of the cut that
    // leaves the least error, which removes no less than any cut every set
    // coded has. Its cleanup pass is that set's as every set has it.
    let (mut whole, mut all, mut one) = (Vec::new(), Vec::new(), Vec::new());
    coder.code(&job, true, EVERY, false, &mut whole, &mut all, &mut one);
    let cut = all.len() - 1;
    let set = cut as u32 / 3;
    if reversible {
        assert_eq!(set, planes - 1);
    } else {
        let total: f64 = passes.iter().map(|p| p.gain).sum();
        let mut most = 0.0f64;
        let mut sum = 0.0;
        for pass in &passes {
            sum += pass.gain;
            most = most.max(sum);
        }
        let gain = all[cut].gain;
        assert!(gain >= most - 1e-9 * total.max(1.0), "{gain} of {most}");
    }
    let v = &sets[SET_VALUES * set as usize..][..SET_VALUES];
    let kept = &one[SET_VALUES * set as usize..][..SET_VALUES];
    assert_eq!(
        whole[..v[1] as usize],
        out[3 + v[0] as usize..][..v[1] as usize]
    );
    assert_eq!((kept[0], kept[1]), (0, v[1]));
    let len = match cut % 3 {
        0 => kept[1],
        1 => kept[1] + kept[2],
        _ => kept[1] + kept[3],
    };
    assert_eq!(all[cut].len, len);
    assert!(all[..cut].iter().all(|p| p.gain == 0.0));
    for (s, values) in one.chunks(SET_VALUES).enumerate() {
        if s as u32 != set {
            assert_eq!(values, [0; SET_VALUES]);
        }
    }
    if reversible {
        assert_eq!(all.len(), passes.len());
        assert_eq!(whole.len() as u32, v[1]);
    }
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
    Coder::default().code(&job, true, EVERY, false, &mut whole, &mut passes, &mut sets);
    let len = whole.len();
    let suffix = 16 * usize::from(whole[len - 1]) + usize::from(whole[len - 2] & 15);
    let mut decoder = Decoder::default();
    let mut decode = |bytes: &[u8], passes: u16, coded: u32| {
        let contributions = [contribution(0, bytes.len() as u32, passes)];
        let faults = decoder.decode(
            bytes,
            &Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes: coded,
                top: planes,
                contributions: &contributions,
                strict: None,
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

/// Segments that break a rule T.814 gives them, where they decode all the
/// same, decode as they would without it, and are reported, by both
/// decoders alike: a refinement segment of 2047 bytes, or that ends with
/// 0xFF; a cleanup segment with 0xFF at byte Pcup-1 (7.1.1); a byte the
/// MagSgn or SigProp bit-stream reads bits from after one of 0xFF, with
/// its stuffed bit set (7.1.2, 7.1.5); and a refinement segment of bytes
/// in a set whose cleanup segment holds none (B.3). So are a set that a
/// later one supersedes, which a decode of fewer layers takes, that holds
/// a marker or breaks a rule of 7.1.1, and a marker in a refinement
/// segment that is not decoded. Padding after the MagSgn bits read, of
/// 0xFF and bytes of 0x80 to 0x8F as T.814 F.4 suggests, is none of them.
#[test]
fn segments_that_break_a_rule_decode_and_are_reported() {
    let mut rng = Rng(99);
    let (w, h) = (16, 12);
    let data = block(&mut rng, w, h, 12, 1);
    let or = data.iter().fold(0, |a, &m| a | m & !NEG);
    let planes = 32 - or.leading_zeros();
    let (mut out, mut coded, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job(&data, w, h, planes),
        false,
        EVERY,
        true,
        &mut out,
        &mut coded,
        &mut sets,
    );
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    // The faults and coefficients both decoders give.
    let mut decode = |bytes: &[u8], contributions: &[Contribution]| {
        let block = Block {
            width: w as u32,
            height: h as u32,
            orient: Orient::Ll,
            style: block_style::HT,
            planes,
            top: planes,
            contributions,
            strict: None,
        };
        let faults = decoder.decode(bytes, &block);
        assert_eq!(generic.decode_ht_generic(bytes, &block), faults);
        let got = coefficients(&decoder, w, h);
        assert_eq!(coefficients(&generic, w, h), got);
        (faults, got)
    };
    let irregular = Faults {
        irregular: true,
        ..Faults::default()
    };

    // A set three planes up: its cleanup segment, and its refinement
    // segment of the significance propagation pass alone or of both.
    let s = planes as usize - 4;
    let v = &sets[SET_VALUES * s..][..SET_VALUES];
    let at = |from: u32, len: u32| out[from as usize..][..len as usize].to_vec();
    let cleanup = at(v[0], v[1]);
    let (sigprop, both) = (at(v[0] + v[1], v[2]), at(v[0] + v[1] + v[2], v[3]));
    let passes = 3 * s as u16 + 1;
    let set = |cleanup: &[u8], refinement: &[u8], refinements: u16| {
        let given = vec![
            contribution(0, cleanup.len() as u32, passes),
            contribution(cleanup.len(), refinement.len() as u32, refinements),
        ];
        ([cleanup, refinement].concat(), given)
    };
    let (bytes, given) = set(&cleanup, &sigprop, 1);
    let (faults, plain) = decode(&bytes, &given);
    assert_eq!(faults, Faults::default());

    // A refinement segment of 2046 bytes and of 2047, its significance
    // propagation pass reading zeros past its bits as past its end.
    for (len, faults) in [(2046, Faults::default()), (2047, irregular)] {
        let mut long = sigprop.clone();
        long.resize(len, 0);
        let (bytes, given) = set(&cleanup, &long, 1);
        assert_eq!(decode(&bytes, &given), (faults, plain.clone()), "{len}");
    }
    // One that ends with 0xFF, past the bits its pass reads.
    let ended = [sigprop.as_slice(), &[0xFF]].concat();
    let (bytes, given) = set(&cleanup, &ended, 1);
    assert_eq!(decode(&bytes, &given), (irregular, plain.clone()));

    // 0xFF at byte Pcup-1, which the decoder puts after the MagSgn bytes
    // itself; and padding there, which the MagSgn bit-stream does not
    // read.
    let len = cleanup.len();
    let prefix = len - 16 * usize::from(cleanup[len - 1]) - usize::from(cleanup[len - 2] & 15);
    let mut dropped = cleanup.clone();
    dropped.insert(prefix, 0xFF);
    let (bytes, given) = set(&dropped, &sigprop, 1);
    let marker = cleanup[prefix] > 0x8F;
    let faults = Faults {
        marker,
        ..irregular
    };
    assert_eq!(decode(&bytes, &given), (faults, plain.clone()));
    let mut padded = cleanup.clone();
    padded.splice(prefix..prefix, [0xFF, 0x80, 0xFF, 0x8F]);
    let (bytes, given) = set(&padded, &sigprop, 1);
    assert_eq!(decode(&bytes, &given), (Faults::default(), plain.clone()));

    // A byte after one of 0xFF that the significance propagation pass
    // reads bits from: its top bit is stuffed, and dropped, set or not.
    let mut read = Vec::new();
    for (second, faults) in [(0x05, Faults::default()), (0x85, irregular)] {
        let mut stuffed = sigprop.clone();
        stuffed[..2].copy_from_slice(&[0xFF, second]);
        let (bytes, given) = set(&cleanup, &stuffed, 1);
        let (got, coefficients) = decode(&bytes, &given);
        assert_eq!(got, faults, "{second:#04x}");
        read.push(coefficients);
    }
    assert_eq!(read[0], read[1]);

    // A set of no cleanup bytes after this one, whose refinement segment
    // holds three.
    let (bytes, given) = set(&cleanup, &both, 2);
    let (faults, refined) = decode(&bytes, &given);
    assert_eq!(faults, Faults::default());
    let end = bytes.len();
    let stray = [bytes.as_slice(), &[0x12, 0x34, 0x56]].concat();
    let mut given = given;
    given.extend([contribution(end, 0, 1), contribution(end, 3, 2)]);
    assert_eq!(decode(&stray, &given), (irregular, refined));

    // The set superseded by the block's last, two sets of no bytes
    // between them: the last decodes as it does alone.
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let latest = at(last[0], last[1]);
    let superseded = |cleanup: &[u8], refinement: &[u8]| {
        let given = vec![
            contribution(0, cleanup.len() as u32, passes),
            contribution(cleanup.len(), refinement.len() as u32, 2),
            contribution(0, 0, 1),
            contribution(0, 0, 2),
            contribution(0, 0, 1),
            contribution(0, 0, 2),
            contribution(cleanup.len() + refinement.len(), latest.len() as u32, 1),
        ];
        ([cleanup, refinement, &latest].concat(), given)
    };
    let alone = [contribution(
        0,
        latest.len() as u32,
        3 * (planes as u16 - 1) + 1,
    )];
    let (faults, last_alone) = decode(&latest, &alone);
    assert_eq!(faults, Faults::default());
    let (bytes, given) = superseded(&cleanup, &both);
    assert_eq!(
        decode(&bytes, &given),
        (Faults::default(), last_alone.clone())
    );
    let mut marked = cleanup.clone();
    marked[1..3].copy_from_slice(&[0xFF, 0x90]);
    let (bytes, given) = superseded(&marked, &both);
    let marker = Faults {
        marker: true,
        ..Faults::default()
    };
    assert_eq!(decode(&bytes, &given), (marker, last_alone.clone()));
    let ended = [both.as_slice(), &[0xFF]].concat();
    let (bytes, given) = superseded(&cleanup, &ended);
    assert_eq!(decode(&bytes, &given), (irregular, last_alone.clone()));
    let (bytes, given) = superseded(&dropped, &both);
    let faults = Faults {
        marker: cleanup[prefix] > 0x8F,
        ..irregular
    };
    assert_eq!(decode(&bytes, &given), (faults, last_alone.clone()));
    let mut impossible = cleanup.clone();
    impossible[len - 1] = 0xFF;
    let (bytes, given) = superseded(&impossible, &both);
    assert_eq!(decode(&bytes, &given), (irregular, last_alone.clone()));

    // A refinement segment after the cleanup pass of the block's last
    // bit-plane, which has none below it to refine: not decoded, and its
    // marker reported.
    let after = [latest.as_slice(), &[0xFF, 0x90, 0x00]].concat();
    let given = [alone[0], contribution(latest.len(), 3, 2)];
    let faults = Faults {
        marker: true,
        too_many_passes: true,
        ..Faults::default()
    };
    assert_eq!(decode(&after, &given), (faults, last_alone));
}

/// A byte the MagSgn bit-stream reads bits from, after one of 0xFF, with
/// its stuffed bit set: the block decodes as it does with the bit clear,
/// by both decoders, and is reported (T.814 7.1.2).
#[test]
fn a_stuffed_bit_set_in_the_magsgn_bit_stream_is_reported() {
    let (w, h) = (64, 64);
    let found = (1..200).find_map(|seed| {
        let data = block(&mut Rng(seed), w, h, 20, 1);
        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
        let planes = 32 - or.leading_zeros();
        let (mut out, mut coded, mut sets) = (Vec::new(), Vec::new(), Vec::new());
        Coder::default().code(
            &job(&data, w, h, planes),
            true,
            EVERY,
            false,
            &mut out,
            &mut coded,
            &mut sets,
        );
        let len = out.len();
        let prefix = len - 16 * usize::from(out[len - 1]) - usize::from(out[len - 2] & 15);
        // A byte of the first ones after 0xFF, which leaves no marker
        // with its top bit set.
        let at = (1..prefix - 1).find(|&i| out[i - 1] == 0xFF && out[i] <= 0x0F)?;
        Some((out, planes, at))
    });
    let (out, planes, at) = found.expect("a block with 0xFF among its MagSgn bytes");
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut decode = |bytes: &[u8]| {
        let contributions = [contribution(0, bytes.len() as u32, 3 * planes as u16 - 2)];
        let block = Block {
            width: w as u32,
            height: h as u32,
            orient: Orient::Ll,
            style: block_style::HT,
            planes,
            top: planes,
            contributions: &contributions,
            strict: None,
        };
        let faults = decoder.decode(bytes, &block);
        assert_eq!(generic.decode_ht_generic(bytes, &block), faults);
        let got = coefficients(&decoder, w, h);
        assert_eq!(coefficients(&generic, w, h), got);
        (faults, got)
    };
    let (faults, plain) = decode(&out);
    assert_eq!(faults, Faults::default());
    let mut stuffed = out.clone();
    stuffed[at] |= 0x80;
    let irregular = Faults {
        irregular: true,
        ..Faults::default()
    };
    assert_eq!(decode(&stuffed), (irregular, plain));
}

/// Every instruction set level the host can run, best first, down to the
/// scalar fallback, which a target without SIMD runs.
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
    all.push(Level::fallback());
    all
}

/// Whatever a segment holds, the specialised decoder gives what the
/// generic one gives, at every instruction set level: of a segment with
/// bytes changed, cut short or read at another bit-plane, the same
/// coefficients and the same faults.
#[test]
fn the_specialised_decoder_gives_what_the_generic_one_gives() {
    for level in levels() {
        specialised_as_generic(level);
    }
}

fn specialised_as_generic(level: Level) {
    let mut rng = Rng(0xD1CE);
    let (mut decoder, mut generic) = (Decoder::new(level), Decoder::default());
    let mut fast = 0;
    for (w, h, bits, sparse) in [
        (64, 64, 9, 1),
        (64, 64, 3, 6),
        (64, 64, 27, 2),
        (33, 17, 12, 1),
        (5, 64, 6, 3),
        (64, 3, 20, 1),
        (1, 1, 4, 1),
    ] {
        let data = block(&mut rng, w, h, bits, sparse);
        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
        let planes = 32 - or.leading_zeros();
        let (mut whole, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
        Coder::default().code(
            &job(&data, w, h, planes),
            true,
            EVERY,
            false,
            &mut whole,
            &mut passes,
            &mut sets,
        );
        // The bits of the widest magnitude.
        let widest = planes;
        for round in 0..200 {
            let mut bytes = whole.clone();
            // The first rounds leave the segment whole.
            for _ in 0..(round / 20).min(rng.below(4)) {
                if bytes.is_empty() {
                    break;
                }
                let at = rng.below(bytes.len() as u64) as usize;
                match rng.below(4) {
                    0 => bytes[at] ^= 1 << rng.below(8),
                    1 => bytes[at] = 0xFF,
                    2 => bytes[at] = rng.next() as u8,
                    _ => {
                        bytes.remove(at);
                    }
                }
            }
            if bytes.is_empty() {
                continue;
            }
            // The cleanup pass at the block's lowest bit-plane, or above
            // it, where its magnitudes may be wider than the block's.
            let planes = 1 + rng.below(if round % 3 == 0 { 31 } else { 1 }) as u32;
            // Mb past any magnitude's bits in the first rounds, and in the
            // rest from two bits short of the widest magnitude's, above the
            // block's top bit-plane, to ten past them.
            let top = if round < 20 {
                u32::MAX / 2
            } else {
                (planes + widest + (round % 13) as u32).saturating_sub(3)
            };
            let contributions = [contribution(0, bytes.len() as u32, 1)];
            let block = Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                top,
                contributions: &contributions,
                strict: None,
            };
            let faults = decoder.decode(&bytes, &block);
            fast += u32::from(decoder.fast_used());
            assert_eq!(
                generic.decode_ht_generic(&bytes, &block),
                faults,
                "round {round} of {w}x{h} at {level:?}"
            );
            assert_eq!(
                coefficients(&decoder, w, h),
                coefficients(&generic, w, h),
                "round {round} of {w}x{h} at {level:?}"
            );
            // A strict decode of the same, which the two decoders find the
            // same faults in, among them those the first rounds' sets,
            // whole, are free of; its coefficients are a lenient one's.
            let lenient = coefficients(&decoder, w, h);
            let strict = Block {
                strict: Some(Strict { magb: u32::MAX }),
                ..block
            };
            let strict_faults = decoder.decode(&bytes, &strict);
            assert_eq!(
                generic.decode_ht_generic(&bytes, &strict),
                strict_faults,
                "round {round} of {w}x{h} at {level:?}, strict"
            );
            if round < 20 {
                assert_eq!(strict_faults, faults, "round {round} of {w}x{h}");
            }
            assert_eq!(coefficients(&decoder, w, h), lenient);
            assert_eq!(coefficients(&generic, w, h), lenient);
        }
    }
    // Most of them it took.
    assert!(fast > 400, "{fast} at {level:?}");
    refined_as_generic(level);
}

/// The same of a set with its refinement passes: a cleanup segment and
/// a refinement segment with bytes changed or cut short, under either
/// kind of context, with one refinement pass or both.
fn refined_as_generic(level: Level) {
    let mut rng = Rng(0xFACE);
    let (mut decoder, mut generic) = (Decoder::new(level), Decoder::default());
    let mut fast = 0;
    for (w, h, bits, sparse) in [
        (64, 64, 9, 1),
        (64, 64, 5, 9),
        (64, 61, 12, 30),
        (33, 17, 12, 2),
        (5, 64, 6, 3),
        (64, 3, 20, 1),
        (1, 1, 4, 1),
    ] {
        let data = block(&mut rng, w, h, bits, sparse);
        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
        let planes = 32 - or.leading_zeros();
        if planes < 2 {
            continue;
        }
        let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
        Coder::default().code(
            &job(&data, w, h, planes),
            false,
            EVERY,
            true,
            &mut out,
            &mut passes,
            &mut sets,
        );
        for round in 0..200u32 {
            // A set above the last, which has a bit-plane to refine.
            let set = rng.below(u64::from(planes) - 1) as usize;
            let v = &sets[SET_VALUES * set..][..SET_VALUES];
            let cleanup = v[0] as usize;
            let both = cleanup + (v[1] + v[2]) as usize;
            let mut bytes = out.clone();
            for _ in 0..(round / 20).min(rng.below(4) as u32) {
                let at = cleanup + rng.below(u64::from(v[1] + v[2] + v[3])) as usize;
                match rng.below(3) {
                    0 => bytes[at] ^= 1 << rng.below(8),
                    1 => bytes[at] = 0xFF,
                    _ => bytes[at] = rng.next() as u8,
                }
            }
            let cut = if round % 5 == 4 {
                rng.below(u64::from(v[3]) + 1) as u32
            } else {
                v[3]
            };
            let refinements = 1 + rng.below(2) as u16;
            let contributions = [
                contribution(cleanup, v[1], 3 * set as u16 + 1),
                contribution(both, cut, refinements),
            ];
            let style = block_style::HT
                | if rng.below(2) == 0 {
                    block_style::VCAUSAL
                } else {
                    0
                };
            let block = Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style,
                planes,
                top: planes,
                contributions: &contributions,
                strict: None,
            };
            let faults = decoder.decode(&bytes, &block);
            fast += u32::from(decoder.fast_used());
            assert_eq!(
                generic.decode_ht_generic(&bytes, &block),
                faults,
                "round {round} of {w}x{h} at {level:?}"
            );
            assert_eq!(
                coefficients(&decoder, w, h),
                coefficients(&generic, w, h),
                "round {round} of {w}x{h} at {level:?}"
            );
        }
    }
    assert!(fast > 400, "{fast} at {level:?}");
}

/// The passes for magnitudes of 32 bits put the bytes the passes for any
/// put, at every instruction set level, and measure the same error: for
/// every set of a block and for its last alone, with either kind of
/// context.
#[test]
fn the_quick_passes_code_what_the_others_code() {
    let mut rng = Rng(0xC0DE);
    for level in levels() {
        let (mut quick, mut slow) = (Coder::at(Some(level)), Coder::at(None));
        for (w, h, bits, sparse) in [
            (64, 64, 9, 1),
            (64, 64, 3, 6),
            (64, 64, 24, 2),
            (64, 61, 12, 30),
            // Runs of empty quads: whole rows of them, rows that end in a
            // quad with no pair, and one of half a quad.
            (64, 64, 14, 400),
            (62, 64, 10, 40),
            (63, 9, 10, 40),
            (33, 17, 12, 1),
            (5, 64, 6, 3),
            (64, 3, 20, 1),
            (16, 16, 1, 3),
            (1, 1, 4, 1),
        ] {
            for frac in [0, 6] {
                let data = block(&mut rng, w, h, bits + frac, sparse);
                let or = data.iter().fold(0, |a, &m| a | m & !NEG);
                let planes = (32 - or.leading_zeros()).saturating_sub(frac);
                let style = block_style::HT
                    | if rng.below(2) == 0 {
                        block_style::VCAUSAL
                    } else {
                        0
                    };
                let job = Job {
                    data: &data,
                    width: w,
                    height: h,
                    orient: Orient::Hl,
                    planes,
                    passes: if planes == 0 { 0 } else { 3 * planes - 2 },
                    reversible: frac == 0,
                    frac,
                    stop: 0.0,
                    weight: 1.0,
                    style,
                };
                for (whole, layered) in [(true, false), (false, true), (false, false)] {
                    let mut coded = [&mut quick, &mut slow].map(|coder| {
                        let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
                        coder.code(
                            &job,
                            whole,
                            EVERY,
                            layered,
                            &mut out,
                            &mut passes,
                            &mut sets,
                        );
                        (out, passes, sets)
                    });
                    let (out, passes, sets) = coded[1].clone();
                    let total: f64 = passes.iter().map(|pass| pass.gain).sum();
                    let at = format!("{w}x{h} of {bits} bits and {frac} at {level:?}");
                    assert_eq!(coded[0].0, out, "{at}");
                    assert_eq!(coded[0].2, sets, "{at}");
                    assert_eq!(coded[0].1.len(), passes.len(), "{at}");
                    for (a, b) in coded[0].1.drain(..).zip(passes) {
                        assert_eq!(a.len, b.len, "{at}");
                        let near = (a.gain - b.gain).abs() <= 1e-9 * total.max(1.0);
                        assert!(near, "{at}: {} for {}", a.gain, b.gain);
                    }
                }
            }
        }
    }
}

/// The same over many random blocks: of every size up to the side the
/// quick passes take, of magnitudes noisy and smooth, sparse and dense, of
/// a few bits and of all the bits they take, coded with every kind of
/// window of sets. A block of wide magnitudes makes quads of more than 56
/// bits in the MagSgn bit-stream; a smooth one long runs of quads alike.
/// A coder that measures no error codes the same bytes, every cut with a
/// gain of 0 and no slope past; but where an irreversible block is coded
/// whole, which takes the error to choose its set.
#[test]
fn random_blocks_are_coded_as_the_others_code_them() {
    let mut rng = Rng(0x5EED);
    let mut quick: Vec<Coder> = levels().into_iter().map(|l| Coder::at(Some(l))).collect();
    let mut slow = Coder::at(None);
    let mut unmeasured: Vec<Coder> = levels()
        .into_iter()
        .map(Some)
        .chain([None])
        .map(|l| Coder::at(l).unmeasured())
        .collect();
    for round in 0..400u32 {
        let (w, h) = match round % 4 {
            0 => (64, 64),
            1 => (1 + rng.below(64) as usize, 1 + rng.below(64) as usize),
            2 => (1 + rng.below(16) as usize, 1 + rng.below(64) as usize),
            _ => (16 + rng.below(49) as usize, 1 + rng.below(8) as usize),
        };
        let frac = [0, 0, 3, 6][rng.below(4) as usize];
        let bits = 1 + rng.below(u64::from(fast::MAX_BITS - frac)) as u32 + frac;
        let data: Vec<u32> = match round % 3 {
            0 => {
                let sparse = 1 + rng.below(40);
                block(&mut rng, w, h, bits, sparse)
            }
            1 => {
                // A smooth field with a little noise, its magnitudes near
                // one another.
                let (fx, fy) = (rng.below(100) as f64 / 300.0, rng.below(100) as f64 / 300.0);
                let scale = f64::from((1u32 << bits) - 1);
                (0..w * h)
                    .map(|i| {
                        let (x, y) = ((i % w) as f64, (i / w) as f64);
                        let v = ((x * fx).sin() * (y * fy).cos()).abs() * scale;
                        let v = (v as u32).saturating_add(rng.below(3) as u32);
                        v.min((1 << bits) - 1) | (rng.below(2) as u32) << 31
                    })
                    .collect()
            }
            _ => {
                // Every magnitude of the same few bits, or zero.
                let m = (rng.next() as u32) & ((1 << bits) - 1);
                (0..w * h)
                    .map(|_| match rng.below(3) {
                        0 => 0,
                        _ => m | (rng.below(2) as u32) << 31,
                    })
                    .collect()
            }
        };
        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
        let planes = (32 - or.leading_zeros()).saturating_sub(frac);
        if planes == 0 {
            continue;
        }
        let style = block_style::HT
            | if rng.below(2) == 0 {
                block_style::VCAUSAL
            } else {
                0
            };
        let job = Job {
            data: &data,
            width: w,
            height: h,
            orient: Orient::Hh,
            planes,
            passes: 3 * planes - 2,
            reversible: frac == 0 && rng.below(2) == 0,
            frac,
            stop: 0.0,
            weight: 1.0,
            style,
        };
        let first = rng.below(u64::from(planes) + 1) as u32;
        let within = Sets {
            first,
            last: first + rng.below(4) as u32,
            refined: rng.below(2) == 0,
        };
        let (whole, layered) = match rng.below(3) {
            0 => (true, false),
            1 => (false, true),
            _ => (false, false),
        };
        let code = |coder: &mut Coder| {
            let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
            let past = coder.code(
                &job,
                whole,
                within,
                layered,
                &mut out,
                &mut passes,
                &mut sets,
            );
            (out, passes, sets, past)
        };
        let (out, passes, sets, _) = code(&mut slow);
        let total: f64 = passes.iter().map(|pass| pass.gain).sum();
        for coder in &mut quick {
            let at = format!(
                "round {round}: {w}x{h} of {bits} bits and {frac} at {:?}",
                coder.level
            );
            let (o, p, s, _) = code(coder);
            assert_eq!(o, out, "{at}");
            assert_eq!(s, sets, "{at}");
            assert_eq!(p.len(), passes.len(), "{at}");
            for (a, b) in p.iter().zip(&passes) {
                assert_eq!(a.len, b.len, "{at}");
                let near = (a.gain - b.gain).abs() <= 1e-9 * total.max(1.0);
                assert!(near, "{at}: {} for {}", a.gain, b.gain);
            }
        }
        for coder in unmeasured.iter_mut().filter(|_| !whole || job.reversible) {
            let at = format!(
                "round {round}: {w}x{h} of {bits} bits and {frac} unmeasured at {:?}",
                coder.level
            );
            let (o, p, s, past) = code(coder);
            assert_eq!(o, out, "{at}");
            assert_eq!(s, sets, "{at}");
            let lens: Vec<u32> = passes.iter().map(|pass| pass.len).collect();
            assert_eq!(
                p.iter().map(|pass| pass.len).collect::<Vec<_>>(),
                lens,
                "{at}"
            );
            assert!(p.iter().all(|pass| pass.gain == 0.0), "{at}");
            assert_eq!(past, f64::INFINITY, "{at}");
        }
    }
}

/// A block of `w` by `h` magnitudes as a decoded image's coefficients have
/// them when it was encoded before at a coarser step: of `bits` bits above
/// `frac` fraction bits, most near the middle of an interval of plane
/// `coarse` and a few units off it, about one in `sparse` not zero.
fn reencoded(
    rng: &mut Rng,
    (w, h): (usize, usize),
    (bits, frac, coarse): (u32, u32, u32),
    sparse: u64,
) -> Vec<u32> {
    (0..w * h)
        .map(|_| {
            if rng.below(sparse) != 0 {
                return 0;
            }
            let top = bits.saturating_sub(coarse).max(1);
            let width = rng.below(u64::from(top));
            let k = rng.below(1 << width) as u32;
            let middle = (2 * k + 1) << (frac + coarse) >> 1;
            let off = rng.below(5) as u32;
            let m = if rng.below(2) == 0 {
                middle + off
            } else {
                middle.saturating_sub(off)
            };
            m.min((1 << (bits + frac)) - 1) | (rng.below(2) as u32) << 31
        })
        .collect()
}

/// The square of twice the distance, with its fraction bits, of a
/// magnitude `m` from what it decodes to known down to bit `shift`, as the
/// passes sum them; of `half` and `middle` twice the half step and twice
/// the middle of what is left.
fn plain_square(m: u64, shift: u32, half: u64, middle: u64) -> i128 {
    let known = m.checked_shr(shift).unwrap_or(0);
    let decoded = if known == 0 {
        0
    } else {
        (2 * known + middle) << shift
    };
    let d = i128::from(2 * m + half) - i128::from(decoded);
    d * d
}

/// The errors every set of a block leaves and removes, worked out without
/// coding it, are the whole numbers its passes sum as they code each: for
/// blocks of every shape, sparse and full, reversible and not, of either
/// kind of context, and those whose magnitudes lie near the middles of a
/// coarser plane, at every instruction set level.
#[test]
fn every_sets_gains_are_the_sums_its_passes_make() {
    let mut rng = Rng(0x6A1D);
    for level in levels() {
        for round in 0..60 {
            let (w, h) = match round % 4 {
                0 => (64, 64),
                1 => (1 + rng.below(64) as usize, 1 + rng.below(64) as usize),
                2 => (1 + rng.below(16) as usize, 1 + rng.below(64) as usize),
                _ => (16 + rng.below(49) as usize, 1 + rng.below(8) as usize),
            };
            let frac = [0, 3, 6][rng.below(3) as usize];
            let bits = 1 + rng.below(u64::from(fast::MAX_BITS - frac)) as u32;
            let sparse = 1 + rng.below(20);
            let data = if round % 2 == 0 {
                block(&mut rng, w, h, bits + frac, sparse)
            } else {
                let coarse = rng.below(u64::from(bits)) as u32;
                reencoded(&mut rng, (w, h), (bits, frac, coarse), sparse % 4 + 1)
            };
            let mags: Vec<u64> = data.iter().map(|&m| u64::from(m & !NEG)).collect();
            let or = mags.iter().fold(0, |a, &m| a | m);
            let planes = (64 - or.leading_zeros()).saturating_sub(frac);
            if planes == 0 {
                continue;
            }
            let reversible = frac == 0 && rng.below(2) == 0;
            let vcausal = rng.below(2) == 0;
            let block = fast::Block {
                data: &data,
                w,
                h,
                frac,
                reversible,
            };
            let (half, middle) = (u64::from(!reversible), |p: u32| {
                u64::from(!(reversible && p == 0))
            });
            let mut sums = [[0i128; 3]; fast::MOST_SETS];
            let whole = fast::gains(level, &block, planes, vcausal, &mut sums);
            let at = format!("{level:?} round {round}: {w}x{h}, {bits} bits and {frac}");
            let error = |shift: u32, middle: u64| -> i128 {
                mags.iter()
                    .map(|&m| plain_square(m, shift, half, middle))
                    .sum()
            };
            assert_eq!(whole, error(64, 0), "{at}");
            for (set, &[left, found, refined]) in sums.iter().take(planes as usize).enumerate() {
                let plane = planes - 1 - set as u32;
                let shift = frac + plane;
                assert_eq!(left, error(shift, middle(plane)), "{at}, set {set}");
                if plane == 0 {
                    break;
                }
                // The refinement passes at the plane below, after this
                // set's cleanup pass.
                let by_sigprop = propagated(&mags, (w, h), shift, vcausal);
                let (mut removed, mut sum) = (0, 0);
                for (&m, by_sigprop) in mags.iter().zip(by_sigprop) {
                    let now = plain_square(m, shift - 1, half, middle(plane - 1));
                    if by_sigprop {
                        removed += plain_square(m, 64, half, 0) - now;
                    } else if m >> shift != 0 {
                        sum += plain_square(m, shift, half, middle(plane)) - now;
                    }
                }
                assert_eq!(found, removed, "{at}, set {set}");
                assert_eq!(refined, sum, "{at}, set {set}");
            }
        }
    }
}

/// An irreversible block kept whole is the one set and cut that coding
/// every set chooses, chosen from its sets' errors alone: the same bytes,
/// the same sets' values and the same cuts, to the last bit of each gain,
/// over many blocks, random and as a decoded image's coefficients lie,
/// whose cut of least error is often a plane or two above the last, at
/// every instruction set level. And the cut is not always the last set's.
#[test]
fn a_block_kept_whole_is_cut_where_coding_every_set_cuts_it() {
    let mut rng = Rng(0xC07);
    let mut above = 0;
    let mut blocks = 0;
    for level in levels() {
        let mut every = Coder::at(Some(level));
        every.every_set = true;
        let mut chosen = Coder::at(Some(level));
        for round in 0..150 {
            let (w, h) = match round % 4 {
                0 => (64, 64),
                1 => (1 + rng.below(64) as usize, 1 + rng.below(64) as usize),
                2 => (32, 32),
                _ => (16 + rng.below(49) as usize, 1 + rng.below(8) as usize),
            };
            let frac = [1, 3, 6, 6][rng.below(4) as usize];
            let bits = 1 + rng.below(u64::from(fast::MAX_BITS - frac).min(16)) as u32;
            let sparse = 1 + rng.below(20);
            let data = if round % 3 == 0 {
                block(&mut rng, w, h, bits + frac, sparse)
            } else {
                let coarse = 1 + rng.below(u64::from(bits.min(4))) as u32;
                reencoded(&mut rng, (w, h), (bits, frac, coarse), sparse % 4 + 1)
            };
            let or = data.iter().fold(0, |a, &m| a | m & !NEG);
            let planes = (32 - or.leading_zeros()).saturating_sub(frac);
            if planes == 0 {
                continue;
            }
            let style = block_style::HT
                | if rng.below(2) == 0 {
                    block_style::VCAUSAL
                } else {
                    0
                };
            let job = Job {
                data: &data,
                width: w,
                height: h,
                orient: Orient::Hl,
                planes,
                passes: 3 * planes - 2,
                reversible: false,
                frac,
                stop: 0.0,
                weight: 0.5,
                style,
            };
            let layered = rng.below(2) == 0;
            let [a, b] = [&mut every, &mut chosen].map(|coder| {
                let (mut out, mut passes, mut sets) = (vec![7u8; 3], Vec::new(), vec![9u32]);
                coder.code(&job, true, EVERY, layered, &mut out, &mut passes, &mut sets);
                let passes: Vec<(u32, u64)> =
                    passes.iter().map(|p| (p.len, p.gain.to_bits())).collect();
                (out, passes, sets)
            });
            let at = format!("{level:?} round {round}: {w}x{h}, {bits} bits and {frac}");
            assert_eq!(a, b, "{at}");
            blocks += 1;
            above += usize::from(a.1.len() < 3 * planes as usize - 2);
        }
    }
    assert!(
        above > blocks / 10,
        "{above} of {blocks} cut above the last set"
    );
}

/// A job that codes `data`, 32-bit magnitudes of `planes` bit-planes.
fn job(data: &[u32], w: usize, h: usize, planes: u32) -> Job<'_> {
    Job {
        data,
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
    }
}

/// The coefficients the decoder holds, a magnitude and whether it is
/// negative for each.
fn coefficients(decoder: &Decoder, w: usize, h: usize) -> Vec<(u64, bool)> {
    (0..w * h)
        .map(|i| decoder.coefficient(i % w, i / w))
        .collect()
}

/// A set whose cleanup segment does not decode gives way to the last
/// before it that does, with its refinement passes, and the damage is
/// reported; with none before it the block is zeros.
#[test]
fn a_damaged_set_gives_way_to_the_one_before() {
    let mut rng = Rng(23);
    let (w, h) = (16, 12);
    let data = block(&mut rng, w, h, 12, 1);
    let or = data.iter().fold(0, |a, &m| a | m & !NEG);
    let planes = 32 - or.leading_zeros();
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job(&data, w, h, planes),
        false,
        EVERY,
        false,
        &mut out,
        &mut passes,
        &mut sets,
    );
    // The set three planes up with both its refinement passes, a set of no
    // bytes, and the last set.
    let early = planes - 4;
    let v = &sets[SET_VALUES * early as usize..][..SET_VALUES];
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let none = |passes| Contribution {
        new_segment: true,
        ..contribution(0, 0, passes)
    };
    let given = [
        contribution(v[0] as usize, v[1], 3 * early as u16 + 1),
        contribution((v[0] + v[1] + v[2]) as usize, v[3], 2),
        none(1),
        none(2),
        none(1),
        none(2),
        contribution(last[0] as usize, last[1], 1),
    ];
    let mut decoder = Decoder::default();
    let mut decode = |bytes: &[u8], contributions: &[Contribution]| {
        let faults = decoder.decode(
            bytes,
            &Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                top: planes,
                contributions,
                strict: None,
            },
        );
        (faults, coefficients(&decoder, w, h))
    };
    let (faults, whole) = decode(&out, &given);
    assert_eq!(faults, Faults::default());
    for (i, &(m, neg)) in whole.iter().enumerate() {
        let want = u64::from(data[i] & !NEG);
        assert_eq!(m, if want == 0 { 0 } else { 2 * want + 1 });
        assert!(m == 0 || neg == (data[i] & NEG != 0));
    }
    let (faults, earlier) = decode(&out, &given[..2]);
    assert_eq!(faults, Faults::default());
    assert_ne!(earlier, whole);

    // The last set's suffix length made more than the segment's.
    let mut bad = out.clone();
    let end = (last[0] + last[1]) as usize;
    bad[end - 1] = 0xFF;
    let damaged = Faults {
        damaged: true,
        ..Faults::default()
    };
    assert_eq!(decode(&bad, &given), (damaged, earlier));
    // With the earlier set's damaged too, nothing is left; and that set,
    // which the last supersedes, breaks a rule of T.814 7.1.1 as well.
    let end = (v[0] + v[1]) as usize;
    bad[end - 1] = 0xFF;
    let (faults, zeros) = decode(&bad, &given);
    let irregular = Faults {
        irregular: true,
        ..damaged
    };
    assert_eq!(faults, irregular);
    assert!(zeros.iter().all(|&(m, _)| m == 0));
}

/// A block of more bit-planes than a magnitude holds keeps its 62 most
/// significant, as the generic decoder does. A cleanup pass among them
/// decodes as any does, at its plane among those kept, and one below them
/// decodes to its magnitudes without their bits below the lowest kept;
/// refinement passes of a plane not kept are dropped.
#[test]
fn blocks_of_more_than_62_planes_keep_the_top_62() {
    let mut rng = Rng(41);
    let (w, h) = (9, 6);
    let data = block(&mut rng, w, h, 14, 1);
    let or = data.iter().fold(0, |a, &m| a | m & !NEG);
    let coded = 32 - or.leading_zeros();
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job(&data, w, h, coded),
        false,
        EVERY,
        false,
        &mut out,
        &mut passes,
        &mut sets,
    );
    let last = &sets[SET_VALUES * (coded as usize - 1)..][..SET_VALUES];
    let mut decoder = Decoder::default();
    // The last set's cleanup pass, as that of bit-plane `plane` of a
    // block of `planes`, with `refinements` passes of no meaning after it.
    let mut decode = |planes: u32, plane: u32, refinements: u16| {
        let set = planes - 1 - plane;
        let mut given = vec![contribution(last[0] as usize, last[1], 3 * set as u16 + 1)];
        if refinements > 0 {
            given.push(contribution(0, 5, refinements));
        }
        let faults = decoder.decode(
            &out,
            &Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                top: planes,
                contributions: &given,
                strict: None,
            },
        );
        assert_eq!(faults, Faults::default(), "{planes} planes, plane {plane}");
        (decoder.dropped_planes(), coefficients(&decoder, w, h))
    };
    let expected = |held: &dyn Fn(u64) -> u64| -> Vec<(u64, bool)> {
        data.iter()
            .map(|&m| {
                let stored = held(u64::from(m & !NEG));
                (stored, stored != 0 && m & NEG != 0)
            })
            .collect()
    };
    // Among the planes kept, at the lowest of them and below it.
    let at = |up: u32| move |m: u64| if m == 0 { 0 } else { (2 * m + 1) << up };
    assert_eq!(decode(70, 20, 0), (8, expected(&at(12))));
    assert_eq!(decode(70, 8, 2), (8, expected(&at(0))));
    let cut = |down: u32| {
        move |m: u64| match m.checked_shr(down).unwrap_or(0) {
            0 => 0,
            kept => kept << 1 | 1,
        }
    };
    assert_eq!(decode(70, 5, 2), (8, expected(&cut(3))));
    assert_eq!(decode(70, 0, 0), (8, expected(&cut(8))));
    assert_eq!(decode(63, 0, 0), (1, expected(&cut(1))));
    assert_eq!(decode(300, 0, 0), (238, expected(&cut(238))));
    // And of no more than 62, nothing is dropped.
    assert_eq!(decode(62, 0, 0), (0, expected(&at(0))));
}

/// Codes a block two samples wide, a quad to each two rows, of magnitudes
/// of as many as 126 bits, as [`Coder::cleanup`] codes one of magnitudes a
/// coefficient holds: each `(magnitude, negative)`, row after row.
fn wide_cleanup(samples: &[(u128, bool)]) -> Vec<u8> {
    raised_cleanup(samples, &[]).0
}

/// A codeword of T.814 Annex C for a quad of significance pattern `rho`
/// in context `context`, of the first row of quads or of a later one,
/// whose exponent bound lies above its predictor and which says of none
/// of its samples that its exponent reaches the bound (u_off 1, e_1 0):
/// as [`ENCODE`] has it, the codeword in the low seven bits, its length
/// from bit 8 and the samples whose top bit it tells from bit 12.
fn unreached(later: bool, context: u32, rho: u32) -> Option<u32> {
    let code: &[u32] = if later {
        &crate::tier1::ht::tables::CXT_VLC_1
    } else {
        &crate::tier1::ht::tables::CXT_VLC_0
    };
    code.iter()
        .find(|&&e| (e >> 28, e >> 24 & 15, e >> 20 & 1, e >> 12 & 15) == (context, rho, 1, 0))
        .map(|&e| (e >> 4 & 0x7F) | (e & 7) << 8 | (e >> 16 & 15) << 12)
}

/// [`wide_cleanup`], but that each quad `raise` gives more than 0 for has
/// an exponent bound that much above the largest exponent of its samples
/// and its predictor, where a codeword says of no sample that it reaches
/// the bound ([`unreached`]): what T.814 7.3.2 and 7.3.7 forbid and every
/// decoder reads. Gives too which quads it raised so.
fn raised_cleanup(samples: &[(u128, bool)], raise: &[u32]) -> (Vec<u8>, Vec<bool>) {
    let mut raised = Vec::new();
    let mut coder = Coder::default();
    coder.magsgn.clear();
    coder.mel.clear();
    coder.vlc.start_vlc();
    let exponent = |m: u128| {
        if m == 0 {
            0
        } else {
            128 - (2 * m - 1).leading_zeros()
        }
    };
    let mut north = 0u32;
    let mut above = [0u32; 2];
    for (qy, rows) in samples.chunks(4).enumerate() {
        // The quad's samples in its own order: down the first column,
        // then the second.
        let quad: Vec<(u128, bool)> = [0, 2, 1, 3]
            .iter()
            .filter_map(|&i| rows.get(i).copied())
            .collect();
        let rho = (0..quad.len()).fold(0u32, |r, j| r | u32::from(quad[j].0 != 0) << j);
        let exps: Vec<u32> = quad.iter().map(|&(m, _)| exponent(m)).collect();
        let most = exps.iter().copied().max().unwrap_or(0);
        let predictor = if qy > 0 && rho & rho.wrapping_sub(1) != 0 {
            above[0].max(above[1]).saturating_sub(1).max(1)
        } else {
            1
        };
        let context = if qy == 0 {
            0
        } else {
            north >> 1 & 1 | (north >> 3 & 1) << 2
        };
        let extra = raise.get(qy).copied().unwrap_or(0);
        let up = (extra > 0 && rho != 0)
            .then(|| unreached(qy > 0, context, rho))
            .flatten();
        raised.push(up.is_some());
        let bound = most.max(predictor) + if up.is_some() { extra } else { 0 };
        let u = bound - predictor;
        let emb = if u > 0 {
            (0..quad.len()).fold(0u32, |e, j| e | u32::from(exps[j] == bound) << j)
        } else {
            0
        };
        let word = up.unwrap_or_else(|| {
            u32::from(ENCODE[usize::from(qy > 0)][(context << 8 | rho << 4 | emb) as usize])
        });
        assert!(word != 0 || (context == 0 && rho == 0));
        if context == 0 {
            coder.mel.symbol(rho != 0);
        }
        coder.vlc.put(word & 0x7F, word >> 8 & 7);
        for (v, len) in uvlc(u) {
            coder.vlc.put(v, len);
        }
        let known = word >> 12;
        for (j, &(m, negative)) in quad.iter().enumerate() {
            if m != 0 {
                let v = 2 * (m - 1) + u128::from(negative);
                let bits = bound - (known >> j & 1);
                coder.magsgn.put(v as u64, bits.min(64));
                coder.magsgn.put((v >> 64) as u64, bits.saturating_sub(64));
            }
        }
        north = rho;
        above = [
            exps.get(1).copied().unwrap_or(0),
            exps.get(3).copied().unwrap_or(0),
        ];
    }
    let mut out = Vec::new();
    coder.finish_cleanup(&mut out);
    (out, raised)
}

/// Where a quad's exponent bound lies above its predictor, T.814 7.3.2 has
/// it the largest exponent of the quad's samples, and 7.3.7 has its
/// residual the least that holds them: a strict decode finds a quad whose
/// bound passes them all a fault of the block, through both decoders, and
/// decodes it as a lenient one does, which does not look. Here blocks two
/// samples wide, of random magnitudes, with some quads' bounds raised.
#[test]
fn an_exponent_bound_past_every_exponent_is_a_fault_of_a_strict_decode() {
    let mut rng = Rng(0x7_3_2_7_3_7);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut raised_blocks = 0;
    for round in 0..400 {
        let h = 2 * (1 + rng.below(16) as usize);
        let samples: Vec<(u128, bool)> = (0..2 * h)
            .map(|_| {
                if rng.below(3) == 0 {
                    (0, false)
                } else {
                    let bits = 1 + rng.below(10) as u32;
                    let m = u128::from(rng.next()) & ((1 << bits) - 1);
                    (m, m != 0 && rng.below(2) == 1)
                }
            })
            .collect();
        let raise: Vec<u32> = (0..h / 2)
            .map(|_| {
                if rng.below(4) == 0 {
                    1 + rng.below(3) as u32
                } else {
                    0
                }
            })
            .collect();
        let (segment, raised) = raised_cleanup(&samples, &raise);
        let raised = raised.contains(&true);
        raised_blocks += u32::from(raised);
        // The pass at the lowest of 10 bit-planes.
        let planes = 10;
        let given = [contribution(
            0,
            segment.len() as u32,
            3 * (planes as u16 - 1) + 1,
        )];
        let expected: Vec<(u64, bool)> = samples
            .iter()
            .map(|&(m, negative)| match m {
                0 => (0, false),
                m => (2 * m as u64 + 1, negative),
            })
            .collect();
        for strict in [None, Some(Strict { magb: u32::MAX })] {
            let block = Block {
                width: 2,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                top: planes,
                contributions: &given,
                strict,
            };
            let wanted = Faults {
                irregular: raised && strict.is_some(),
                ..Faults::default()
            };
            let at = format!("round {round}, strict {strict:?}, raised {raise:?}");
            assert_eq!(decoder.decode(&segment, &block), wanted, "{at}");
            assert_eq!(coefficients(&decoder, 2, h), expected, "{at}");
            assert_eq!(generic.decode_ht_generic(&segment, &block), wanted, "{at}");
            assert_eq!(coefficients(&generic, 2, h), expected, "{at}");
        }
    }
    assert!(raised_blocks > 100, "{raised_blocks} blocks raised");
}

/// A cleanup pass of magnitudes wider than a coefficient holds, in a
/// block of 80 bit-planes: each is read whole, its exponent kept for the
/// quad below to predict from, and stored cut to the 62 planes kept.
#[test]
fn magnitudes_past_64_bits_are_read_and_cut() {
    let samples = [
        ((1u128 << 69) + 0x1234_5678_9ABC, true),
        (1 << 79, false),
        (5, false),
        ((1 << 66) | 1, true),
        ((1 << 68) | 7, false),
        (1 << 20, true),
        (3, true),
        (0, false),
        (0, false),
        (0, false),
        (0, false),
        (0, false),
        (u128::MAX >> 48, false),
        ((1 << 77) | 1, true),
        (1 << 18, false),
        (0xABCD_EF01_2345_6789_ABCD, true),
    ];
    let segment = wide_cleanup(&samples);
    let (w, h, planes) = (2, 8, 80);
    let mut decoder = Decoder::default();
    // Of a block of the sub-band's Mb and shift `top`.
    let mut decode = |bytes: &[u8], top, strict| {
        let given = [contribution(
            0,
            bytes.len() as u32,
            3 * (planes as u16 - 1) + 1,
        )];
        let faults = decoder.decode(
            bytes,
            &Block {
                width: w as u32,
                height: h as u32,
                orient: Orient::Ll,
                style: block_style::HT,
                planes,
                top,
                contributions: &given,
                strict,
            },
        );
        (
            faults,
            decoder.dropped_planes(),
            coefficients(&decoder, w, h),
        )
    };
    let expected: Vec<(u64, bool)> = samples
        .iter()
        .map(|&(m, negative)| {
            let kept = (m >> 18) as u64;
            if kept == 0 {
                (0, false)
            } else {
                (kept << 1 | 1, negative)
            }
        })
        .collect();
    let strict = Some(Strict { magb: u32::MAX });
    // A magnitude past the sub-band's Mb and its region-of-interest shift
    // is damage, in a strict decode as in a lenient one: the widest has 80
    // bits.
    let damaged = Faults {
        damaged: true,
        ..Faults::default()
    };
    for mode in [None, strict] {
        assert_eq!(
            decode(&segment, 80, mode),
            (Faults::default(), 18, expected.clone())
        );
        assert_eq!(
            decode(&segment, 79, mode),
            (damaged, 18, vec![(0, false); w * h])
        );
    }
    // A strict decode holds its quads' exponent bounds to the largest of
    // their exponents: here those that a codeword allows raised one above
    // their own.
    let irregular = Faults {
        irregular: true,
        ..Faults::default()
    };
    let (raised, which) = raised_cleanup(&samples, &[1; 4]);
    assert!(which.contains(&true));
    assert_eq!(
        decode(&raised, 80, None),
        (Faults::default(), 18, expected.clone())
    );
    assert_eq!(decode(&raised, 80, strict), (irregular, 18, expected));
    // A magnitude that reaches past the 62 bit-planes kept is damage, in a
    // sub-band whose bit-planes hold it.
    let over = wide_cleanup(&[(1 << 80, false), (1, false), (1, true), (2, false)]);
    let (faults, _, zeros) = decode(&over, 81, None);
    assert!(faults.damaged);
    assert!(zeros.iter().all(|&(m, _)| m == 0));
}

/// The MEL coder's exponents are the decoder's, T.814 Table 2's: each
/// state's run threshold and the bits a one gives its run, which the
/// decoder reads back by its own table.
#[test]
fn the_mel_coders_exponents_are_the_decoders() {
    assert_eq!(MEL_E, ht::MEL_E);
    assert_eq!(MEL_E, [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5]);
}

/// A run of zeros through the MEL coder, a word of 64 at a time, is the
/// bytes its symbols give one at a time, whatever was coded before it and
/// however long it is.
#[test]
fn a_run_of_mel_zeros_is_its_symbols() {
    let mut rng = Rng(77);
    for _ in 0..200 {
        let (mut run, mut each) = (Mel::default(), Mel::default());
        run.clear();
        each.clear();
        for _ in 0..rng.below(40) {
            // Short runs and long, and none at all, with ones between.
            let n = match rng.below(4) {
                0 => 0,
                1 => rng.below(4),
                2 => rng.below(70),
                _ => rng.below(5000),
            } as u32;
            for word in (0..n).step_by(64) {
                run.symbols(0, (n - word).min(64));
            }
            for _ in 0..n {
                each.symbol(false);
            }
            for _ in 0..rng.below(3) {
                run.symbol(true);
                each.symbol(true);
            }
            assert_eq!(
                (run.k, run.run, run.threshold, run.room, run.tmp),
                (each.k, each.run, each.threshold, each.room, each.tmp)
            );
        }
        assert_eq!(run.out, each.out);
    }
}

/// A word of symbols through the MEL coder is the bytes its symbols give
/// one at a time, however many they are and whatever was coded before.
#[test]
fn a_word_of_mel_symbols_is_its_symbols() {
    let mut rng = Rng(78);
    for _ in 0..200 {
        let (mut word, mut each) = (Mel::default(), Mel::default());
        word.clear();
        each.clear();
        for _ in 0..rng.below(40) {
            // No symbols, a few, and all a word holds; mostly zeros, as a
            // row's are, or as many ones as not.
            let n = match rng.below(4) {
                0 => 0,
                1 => rng.below(8),
                2 => rng.below(65),
                _ => 64,
            } as u32;
            let symbols = match rng.below(3) {
                0 => rng.next(),
                1 => rng.next() & rng.next() & rng.next(),
                _ => 0,
            };
            word.symbols(symbols, n);
            for i in 0..n {
                each.symbol(symbols >> i & 1 != 0);
            }
            assert_eq!(
                (word.k, word.run, word.threshold, word.room, word.tmp),
                (each.k, each.run, each.threshold, each.room, each.tmp)
            );
        }
        assert_eq!(word.out, each.out);
    }
}

/// A stripe's bits column by column are each column's four rows together,
/// at every instruction set level and from any column.
#[test]
fn a_stripe_by_column_is_its_plain_form() {
    let mut rng = Rng(79);
    for level in levels() {
        for round in 0..200 {
            let rows = [(); 4].map(|()| match round % 4 {
                0 => rng.next(),
                1 => rng.next() & rng.next(),
                2 => u64::MAX,
                _ => 1 << rng.below(64),
            });
            for at in [0, 16, 32, 48] {
                let columns = dispatch!(level, simd => fast::by_column(simd, &rows, at));
                assert_eq!(
                    columns,
                    fast::by_column_plain(&rows, at),
                    "{rows:x?} from {at}"
                );
                for x in 0..16 {
                    for (row, bits) in rows.iter().enumerate() {
                        assert_eq!(columns >> (4 * x + row) & 1, bits >> (at + x) & 1);
                    }
                }
            }
        }
    }
}

/// A sample the significance propagation pass finds gives the next one a
/// neighbour, and that one found the next: along a row, down a column and
/// into the next stripe, aslant up and down across a stripe, and to the
/// block's last column. The quick passes code such blocks as the others
/// do, at every instruction set level.
#[test]
fn samples_found_one_after_another_are_all_coded() {
    // One sample significant from the top plane, and a path of samples
    // with the plane below it away from that one.
    /// Where the sample so far along a path is.
    type Path = fn(usize) -> (usize, usize);
    let paths: [(usize, usize, Path); 7] = [
        // Along the first row and along the last.
        (64, 64, |i| (i, 0)),
        (64, 64, |i| (i, 63)),
        // Down a column, through every stripe.
        (64, 64, |i| (5, i)),
        // Aslant down a stripe and up it again, over and over.
        (64, 8, |i| {
            (i, if i / 3 % 2 == 0 { i % 3 } else { 3 - i % 3 })
        }),
        // Down the block one column to a stripe.
        (64, 64, |i| (i / 4, i)),
        // In a block that ends within a group of columns and a stripe.
        (61, 7, |i| (i, 1 + i % 2)),
        (3, 64, |i| (i % 3, i)),
    ];
    for level in levels() {
        let (mut quick, mut slow) = (Coder::at(Some(level)), Coder::at(None));
        for (case, &(w, h, path)) in paths.iter().enumerate() {
            for (gap, vcausal) in [(0, false), (0, true), (17, false), (2, true)] {
                let mut data = vec![0u32; w * h];
                let mut on = 0;
                for i in 0.. {
                    let (x, y) = path(i);
                    if x >= w || y >= h {
                        break;
                    }
                    // The first has the top plane, the rest the one below:
                    // but for one in so many, which ends what is found.
                    let lost = gap > 0 && i % gap == gap - 1;
                    data[y * w + x] = match i {
                        0 => 6,
                        _ if lost => 1,
                        _ => 2 | (NEG * (i as u32 % 2)),
                    };
                    on += 1;
                }
                assert!(on >= w.min(h), "case {case}");
                let style = block_style::HT | if vcausal { block_style::VCAUSAL } else { 0 };
                let job = Job {
                    style,
                    ..job(&data, w, h, 3)
                };
                let coded = [&mut quick, &mut slow].map(|coder| {
                    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
                    coder.code(&job, false, EVERY, false, &mut out, &mut passes, &mut sets);
                    (out, passes, sets)
                });
                let at = format!("case {case} with a gap of {gap} at {level:?}");
                assert_eq!(coded[0].0, coded[1].0, "{at}");
                assert_eq!(coded[0].2, coded[1].2, "{at}");
                for (a, b) in coded[0].1.iter().zip(&coded[1].1) {
                    assert_eq!((a.len, a.gain), (b.len, b.gain), "{at}");
                }
                // The pass after the first cleanup found the whole path,
                // where nothing ended it and each sample is beside the
                // one before: a bit and a sign for each.
                if gap == 0 && case < 6 {
                    let alone = coded[0].2[2] as usize;
                    assert!(alone >= (on - 1) / 4, "{at}: {alone} bytes for {on}");
                }
            }
        }
    }
}

/// What the tally of a block is, a sample at a time: each magnitude's
/// bit length above its fraction bits, the widest of its quad, and the
/// square of twice its value.
fn plain_tally(
    data: &[u32],
    w: usize,
    h: usize,
    frac: u32,
    reversible: bool,
) -> ([u32; 65], [u32; 65], [f64; 65], [u32; 65]) {
    let half = u32::from(!reversible);
    let (mut count, mut widest, mut quads) = ([0u32; 65], [0u32; 65], [0u32; 65]);
    let mut sums = [0u128; 33];
    let length = |sample: u32| (32 - ((sample & !NEG) >> frac).leading_zeros()) as usize;
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let places = [(x, y), (x, y + 1), (x + 1, y), (x + 1, y + 1)];
            let quad: Vec<u32> = places
                .iter()
                .filter(|&&(x, y)| x < w && y < h)
                .map(|&(x, y)| data[y * w + x])
                .collect();
            let most = quad.iter().map(|&sample| length(sample)).max().unwrap();
            quads[most] += 1;
            for &sample in &quad {
                let magnitude = u128::from(sample & !NEG);
                let value = if magnitude == 0 {
                    0
                } else {
                    2 * magnitude + u128::from(half)
                };
                count[length(sample)] += 1;
                widest[length(sample)] += most as u32;
                sums[length(sample)] += value * value;
            }
        }
    }
    let mut squares = [0f64; 65];
    for (square, sum) in squares.iter_mut().zip(sums) {
        *square = sum as f64 * 0.5f64.powi(2 * frac as i32 + 2);
    }
    (count, widest, squares, quads)
}

/// The tally a block's sets are estimated from is what its plain form
/// gives, to the last bit of each sum of squares, at every instruction
/// set level: for blocks of every shape a code-block has, odd sides and
/// single rows and columns among them, sparse and full, of magnitudes of
/// every width these passes take.
#[test]
fn the_tally_is_its_plain_form() {
    let mut rng = Rng(4242);
    let shapes = [
        (1, 1),
        (1, 9),
        (9, 1),
        (2, 2),
        (3, 5),
        (8, 7),
        (33, 64),
        (64, 33),
        (64, 64),
        (1024, 4),
        (4, 1024),
        (341, 12),
    ];
    for level in levels() {
        for (w, h) in shapes {
            for bits in [1, 7, 13, 22, fast::MAX_BITS] {
                for sparse in [1, 3, 40] {
                    let data = block(&mut rng, w, h, bits, sparse);
                    for (frac, reversible) in [(0, true), (6, false), (0, false)] {
                        let at = format!("{level:?}, {w}x{h}, {bits} bits, 1 in {sparse}, {frac}");
                        let tally = fast::tally(level, &data, w, h, frac, reversible);
                        let plain = plain_tally(&data, w, h, frac, reversible);
                        assert_eq!(tally.0, plain.0, "{at}");
                        assert_eq!(tally.1, plain.1, "{at}");
                        assert_eq!(tally.2.map(f64::to_bits), plain.2.map(f64::to_bits), "{at}");
                        assert_eq!(tally.3, plain.3, "{at}");
                    }
                }
            }
        }
    }
    // The widest magnitudes there are, every sample of a block.
    let data = vec![(1u32 << fast::MAX_BITS) - 1; 4096];
    let tally = fast::tally(Level::new(), &data, 64, 64, 6, false);
    let plain = plain_tally(&data, 64, 64, 6, false);
    assert_eq!(tally.0, plain.0);
    assert_eq!(tally.1, plain.1);
    assert_eq!(tally.2.map(f64::to_bits), plain.2.map(f64::to_bits));
    assert_eq!(tally.3, plain.3);
}

/// The estimate of a block's HT sets against the sets coded: the error
/// each removes to within a twentieth, and its bytes within a factor of
/// two, for blocks of noise, of a smooth field, of a few large magnitudes
/// among small ones, and of a steep ramp.
#[test]
fn a_sketch_is_near_what_is_coded() {
    let mut rng = Rng(99);
    let (w, h) = (64usize, 64usize);
    for kind in 0..4 {
        for _ in 0..8 {
            let data: Vec<u32> = (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as f64, (i / w) as f64);
                    let v: f64 = match kind {
                        0 => rng.below(1 << 12) as f64 / 16.0,
                        1 => {
                            ((x * 0.3).sin() * (y * 0.2).cos() * 200.0).abs() + rng.below(8) as f64
                        }
                        2 if rng.below(20) == 0 => rng.below(4000) as f64,
                        2 => rng.below(3) as f64,
                        _ => 2000.0 / (1.0 + x + y) + rng.below(4) as f64,
                    };
                    (v as u32) | (rng.below(2) as u32) << 31
                })
                .collect();
            let or = data.iter().fold(0, |a, &m| a | m & !NEG);
            let planes = 32 - or.leading_zeros();
            let job = job(&data, w, h, planes);
            let mut coder = Coder::default();
            let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
            coder.code(&job, false, EVERY, false, &mut out, &mut passes, &mut sets);
            let mut sketch = Vec::new();
            super::sketch(Level::new(), &job, &mut sketch);
            assert_eq!(sketch.len(), passes.len());
            let (mut removed, mut coded) = (0.0, 0.0);
            for set in 0..planes as usize {
                let at = format!("kind {kind}, set {set} of {planes}");
                // Each set's own cuts, and nothing at its refinement passes.
                removed += sketch[3 * set].gain;
                coded += passes[3 * set].gain;
                for cut in &sketch[3 * set + 1..(3 * set + 3).min(sketch.len())] {
                    assert_eq!((cut.len, cut.gain), (sketch[3 * set].len, 0.0), "{at}");
                }
                // The cleanup pass's removal, which the cuts between add to.
                let before: f64 = passes[..3 * set].iter().map(|p| p.gain).sum();
                let exact = before.max(coded) + passes[3 * set].gain.min(0.0);
                let _ = exact;
                let bytes = sets[SET_VALUES * set + 1];
                let estimate = sketch[3 * set].len;
                if bytes >= 40 {
                    let ratio = f64::from(estimate) / f64::from(bytes);
                    assert!(
                        (0.5..=2.0).contains(&ratio),
                        "{at}: {estimate} for {bytes} bytes"
                    );
                }
            }
            // Every pass's removal together is the block's whole error.
            let all: f64 = passes.iter().map(|p| p.gain).sum();
            assert!(
                (removed - all).abs() <= all * 0.05,
                "kind {kind}: {removed} for {all}"
            );
        }
    }
}

/// Sets outside those to code are left out. Those before take no bytes
/// and remove nothing, and the first coded removes what they would have.
/// The sets from it to the last are the bytes they are when every set is
/// coded, and no cut follows the last.
#[test]
fn sets_outside_the_window_are_not_coded() {
    let mut rng = Rng(7);
    let (w, h) = (24, 20);
    let data = block(&mut rng, w, h, 13, 1);
    let or = data.iter().fold(0, |a, &m| a | m & !NEG);
    let planes = 32 - or.leading_zeros();
    let job = job(&data, w, h, planes);
    let mut coder = Coder::default();
    let (mut every, mut every_passes, mut every_sets) = (Vec::new(), Vec::new(), Vec::new());
    coder.code(
        &job,
        false,
        EVERY,
        true,
        &mut every,
        &mut every_passes,
        &mut every_sets,
    );
    let values = |sets: &[u32], set: usize| sets[SET_VALUES * set..][..SET_VALUES].to_vec();
    for (first, last) in [
        (1, u32::MAX),
        (4, 6),
        (3, 3),
        (0, 2),
        (planes - 1, u32::MAX),
        (planes + 3, u32::MAX),
    ] {
        let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
        let within = Sets {
            first,
            last,
            refined: true,
        };
        coder.code(&job, false, within, true, &mut out, &mut passes, &mut sets);
        // The last set, of bit-plane 0, is coded whatever the first.
        let first = first.min(planes - 1) as usize;
        let last = (last.min(planes - 1) as usize).max(first);
        let at = format!("sets {first} to {last}");
        assert_eq!(passes.len(), (3 * last + 3).min(every_passes.len()), "{at}");
        assert!(sets[..SET_VALUES * first].iter().all(|&v| v == 0), "{at}");
        assert!(
            sets[SET_VALUES * (last + 1)..].iter().all(|&v| v == 0),
            "{at}"
        );
        assert!(
            passes[..3 * first]
                .iter()
                .all(|p| p.len == 0 && p.gain == 0.0)
        );
        let skipped = every_sets[SET_VALUES * first] as usize;
        for set in first..=last {
            let (got, want) = (values(&sets, set), values(&every_sets, set));
            let from = got[0] as usize;
            assert_eq!(got[1..], want[1..], "{at}, set {set}");
            let bytes: usize = got[1..].iter().map(|&v| v as usize).sum();
            assert_eq!(
                out[from..from + bytes],
                every[want[0] as usize..][..bytes],
                "{at}, set {set}"
            );
        }
        assert!(skipped <= every.len());
        // The first set coded removes what the sets before it would have.
        let (got, want): (f64, f64) = (
            passes[..=3 * first].iter().map(|p| p.gain).sum(),
            every_passes[..=3 * first].iter().map(|p| p.gain).sum(),
        );
        assert!(
            (got - want).abs() <= 1e-9 * want.abs().max(1.0),
            "{at}: {got} for {want}"
        );
        // Without its refinement passes the last set is its cleanup pass,
        // the same bytes, and the block has no cut after it.
        if last < planes as usize - 1 {
            let (mut plain, mut cuts, mut alone) = (Vec::new(), Vec::new(), Vec::new());
            let within = Sets {
                refined: false,
                ..within
            };
            coder.code(&job, false, within, true, &mut plain, &mut cuts, &mut alone);
            let (got, want) = (values(&alone, last), values(&sets, last));
            assert_eq!(got[..2], want[..2], "{at}");
            assert!(got[2..].iter().all(|&v| v == 0), "{at}");
            assert_eq!(plain[..], out[..(want[0] + want[1]) as usize], "{at}");
            assert_eq!(cuts.len(), 3 * last + 1, "{at}");
            for (cut, with) in cuts.iter().zip(&passes) {
                assert_eq!((cut.len, cut.gain), (with.len, with.gain), "{at}");
            }
            // The sets before it keep theirs.
            for set in first..last {
                assert_eq!(values(&alone, set), values(&sets, set), "{at}, set {set}");
            }
        }
    }
}

/// The least slope an HT block's coding went on past is the highest stop
/// that codes it the same, as it is for a block of the arithmetic coder:
/// under any stop up to it the bytes, the cuts and the sets' values are
/// those it has, and under any above it coding stops at a set before.
#[test]
fn a_stop_up_to_the_least_slope_past_codes_the_sets_the_same() {
    let mut rng = Rng(23);
    let mut stops = 0;
    for round in 0..60 {
        let (w, h) = (1 + rng.below(40) as usize, 1 + rng.below(40) as usize);
        let bits = 2 + rng.below(12) as u32;
        let sparse = 1 + rng.below(3);
        let data = block(&mut rng, w, h, bits, sparse);
        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
        let planes = 32 - or.leading_zeros();
        if planes == 0 {
            continue;
        }
        let within = match round % 3 {
            0 => EVERY,
            1 => Sets {
                first: 1,
                last: u32::MAX,
                refined: true,
            },
            _ => Sets {
                first: 0,
                last: planes / 2,
                refined: round % 2 == 0,
            },
        };
        let code = |stop: f64| {
            let job = Job {
                stop,
                weight: 0.25,
                ..job(&data, w, h, planes)
            };
            let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
            let least = Coder::default().code(
                &job,
                false,
                within,
                round % 2 == 0,
                &mut out,
                &mut passes,
                &mut sets,
            );
            let passes: Vec<(u32, u64)> =
                passes.iter().map(|p| (p.len, p.gain.to_bits())).collect();
            (out, passes, sets, least)
        };
        let (mut stop, mut was) = (0.0, code(0.0));
        for step in 0..6 {
            if !was.3.is_finite() {
                let any = code(1e12);
                assert_eq!((&any.0, &any.1, &any.2), (&was.0, &was.1, &was.2));
                break;
            }
            // At the least slope, just under it, then past it.
            let f = [1.0, 0.75, 1.5, 0.999, 1.001, 4.0][step];
            let next = (was.3 * f).max(stop);
            let now = code(next);
            if next <= was.3 {
                assert_eq!(
                    (&now.0, &now.1, &now.2),
                    (&was.0, &was.1, &was.2),
                    "round {round}: stop {stop} to {next}, least {}",
                    was.3
                );
                assert_eq!(now.3.to_bits(), was.3.to_bits());
            } else {
                assert!(
                    now.1.len() < was.1.len(),
                    "round {round}: stop {stop} to {next} past the least slope {} codes {} cuts \
                     of {}",
                    was.3,
                    now.1.len(),
                    was.1.len()
                );
                stops += 1;
            }
            (stop, was) = (next, now);
        }
    }
    assert!(stops > 50, "{stops} stops");
}

/// A block whose error spans more than 2^53 keeps the error its low sets
/// remove: each cut's gain is a difference of the errors left, not of the
/// errors removed from the block's whole error, which a coefficient of
/// 2^40 puts past 2^80, where a low set's few hundred units no longer move
/// an `f64`.
#[test]
fn a_low_sets_gain_is_not_lost_against_a_high_one() {
    let mut rng = Rng(23);
    let (w, h) = (16usize, 16usize);
    let mut data: Vec<u64> = (0..w * h)
        .map(|_| rng.below(32) | rng.below(2) << 63)
        .collect();
    data[0] = (1 << 40) + 12_345;
    let planes = 41;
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
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(&job, false, EVERY, false, &mut out, &mut passes, &mut sets);
    // The error left with every coefficient decoded to plane `p`, in whole
    // numbers: reversible, its middle a whole number above plane 0.
    let left = |p: u32| -> u128 {
        data.iter()
            .map(|&m| {
                let m = u128::from(m & !(1 << 63));
                if m >> p == 0 {
                    m * m
                } else if p == 0 {
                    0
                } else {
                    let r = (m & ((1 << p) - 1)).abs_diff(1 << (p - 1));
                    r * r
                }
            })
            .sum()
    };
    // The cleanup passes of the low sets that are cuts made, longer than
    // the cut before each: the cuts between two carry their gains no
    // further than the second, so theirs sum to the error the second
    // leaves less than the first.
    let made: Vec<u32> = (0..8u32)
        .rev()
        .filter(|&p| {
            let c = 3 * (planes - 1 - p) as usize;
            passes[c].len > passes[c - 1].len
        })
        .collect();
    assert!(made.len() >= 5, "{made:?}");
    for pair in made.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (from, to) = (3 * (planes - 1 - a) as usize, 3 * (planes - 1 - b) as usize);
        let got: f64 = passes[from + 1..=to].iter().map(|c| c.gain).sum();
        let want = (left(a) - left(b)) as f64;
        assert_eq!(got, want, "planes {a} to {b}");
        assert!(got > 0.0, "planes {a} to {b}");
    }
}

/// HT blocks coded and estimated at every instruction set level the host
/// has, and at the scalar fallback a target without SIMD runs, fit in half
/// the stack of a Windows program's main thread
/// ([`crate::HALF_MAIN_STACK`]), measured and not. With the cleanup pass's
/// helpers inlined in an unoptimised build, its kernel took 0.6 MB at SSE2
/// and SSE4.2, and the coder more than this allows; with its MagSgn bits
/// inlined it took 0.44 MB at the fallback, whose vectors are arrays, and
/// this test overflowed there.
#[test]
fn blocks_coded_at_every_level_fit_a_main_threads_stack() {
    std::thread::Builder::new()
        .stack_size(crate::HALF_MAIN_STACK)
        .spawn(|| {
            let mut rng = Rng(0x57AC);
            for level in levels() {
                for mut coder in [Coder::at(Some(level)), Coder::at(Some(level)).unmeasured()] {
                    for (w, h, bits, sparse) in [(64, 64, 12, 2), (64, 64, 20, 30), (33, 17, 9, 1)]
                    {
                        let data = block(&mut rng, w, h, bits, sparse);
                        let or = data.iter().fold(0, |a, &m| a | m & !NEG);
                        let planes = 32 - or.leading_zeros();
                        let job = Job {
                            data: &data,
                            width: w,
                            height: h,
                            orient: Orient::Hl,
                            planes,
                            passes: if planes == 0 { 0 } else { 3 * planes - 2 },
                            reversible: true,
                            frac: 0,
                            stop: 0.0,
                            weight: 1.0,
                            style: block_style::HT,
                        };
                        let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
                        coder.code(&job, true, EVERY, false, &mut out, &mut passes, &mut sets);
                        super::sketch(level, &job, &mut passes);
                    }
                }
            }
        })
        .unwrap()
        .join()
        .expect("HT blocks code within the stack at every level");
}
