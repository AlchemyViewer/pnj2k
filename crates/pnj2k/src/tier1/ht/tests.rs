//! Which HT set a decoder takes of a code-block's contributions, and what
//! its cleanup pass's magnitudes may hold; and what the tests of the
//! passes share. The passes themselves are tested with the coder that
//! makes them, in `encoder/ht/tests.rs`, and against a decoder written
//! from T.814 clause 7, in `reference/tests.rs`.

use super::*;
use crate::encoder::block::Job;
use crate::encoder::ht::{Coder, SET_VALUES, Sets};
use crate::tile::{NONE, Orient};

/// A small generator, the same on every run.
pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(super) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Where a sample's sign lies, as the encoder takes it.
pub(super) const NEGATIVE: u32 = 1 << 31;

/// A block of `w` by `h` magnitudes of at most `bits` bits, the sign in
/// bit 31, of which about one in `sparse` is not zero.
pub(super) fn samples(rng: &mut Rng, w: usize, h: usize, bits: u32, sparse: u64) -> Vec<u32> {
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

/// The bit-planes the magnitudes of `data` take.
pub(super) fn planes_of(data: &[u32]) -> u32 {
    let or = data.iter().fold(0, |a, &m| a | m & !NEGATIVE);
    32 - or.leading_zeros()
}

/// Codes `data`, a `w` by `h` block of `planes` bit-planes, as an HT set
/// for each bit-plane, each with its refinement passes: the bytes, and
/// [`SET_VALUES`] values for each set, where its segments lie.
pub(super) fn code(
    data: &[u32],
    (w, h): (usize, usize),
    planes: u32,
    vcausal: bool,
) -> (Vec<u8>, Vec<u32>) {
    let job = Job {
        data,
        width: w,
        height: h,
        orient: Orient::Hh,
        planes,
        passes: 3 * planes - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
        style: block_style::HT | if vcausal { block_style::VCAUSAL } else { 0 },
    };
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job,
        false,
        Sets::EVERY,
        true,
        &mut out,
        &mut passes,
        &mut sets,
    );
    (out, sets)
}

/// The coefficients `decoder` holds of the last block, `w` by `h`: a
/// magnitude and whether it is negative for each, row after row.
pub(super) fn coefficients(decoder: &Decoder, w: usize, h: usize) -> Vec<(u64, bool)> {
    (0..w * h)
        .map(|i| decoder.coefficient(i % w, i / w))
        .collect()
}

/// Decodes `blk` with `decoder`, which tries the specialised decoder
/// first, and with the generic decoder alone, holding the two to the same
/// faults and coefficients: those, and whether the specialised decoder
/// took it.
pub(super) fn decode_both(
    decoder: &mut Decoder,
    generic: &mut Decoder,
    data: &[u8],
    blk: &Block<'_>,
) -> (Faults, Vec<(u64, bool)>, bool) {
    let (w, h) = (blk.width as usize, blk.height as usize);
    let faults = decoder.decode(data, blk);
    let got = coefficients(decoder, w, h);
    assert_eq!(
        generic.decode_ht_generic(data, blk),
        faults,
        "the faults of the two decoders"
    );
    assert_eq!(
        coefficients(generic, w, h),
        got,
        "the coefficients of the two decoders"
    );
    (faults, got, decoder.fast_used())
}

/// Contributions of `(bytes, passes, begins a segment)` each.
pub(super) fn contributions(given: &[(u32, u16, bool)]) -> Vec<Contribution> {
    let mut start = 0;
    given
        .iter()
        .map(|&(len, passes, new_segment)| {
            start += len as usize;
            Contribution {
                start: start - len as usize,
                len,
                passes,
                layer: 0,
                new_segment,
                next: NONE,
                cut: false,
            }
        })
        .collect()
}

fn set(index: u32, cleanup: Range<usize>, refinement: Range<usize>, passes: u32) -> Set {
    Set {
        index,
        cleanup,
        refinement,
        refinement_passes: passes,
        outside: false,
    }
}

/// The same, where contributions outside it hold bytes.
fn with_outside(set: Set) -> Set {
    Set {
        outside: true,
        ..set
    }
}

#[test]
fn the_first_bytes_end_with_the_first_cleanup_pass() {
    let found = |given: &[(u32, u16, bool)]| find_set(&contributions(given), u32::MAX);
    // One cleanup pass, and one with its two refinement passes.
    assert_eq!(found(&[(9, 1, true)]), Ok(Some(set(0, 0..1, 1..1, 0))));
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true)]),
        Ok(Some(set(0, 0..1, 1..2, 2)))
    );
    // Placeholder passes, three to a bit-plane skipped, in the cleanup
    // pass's segment or in segments before it.
    assert_eq!(found(&[(9, 7, true)]), Ok(Some(set(2, 0..1, 1..1, 0))));
    assert_eq!(
        found(&[(0, 2, true), (9, 2, false), (4, 1, true), (3, 1, false)]),
        Ok(Some(set(1, 0..2, 2..4, 2)))
    );
    assert_eq!(
        found(&[(0, 3, true), (9, 1, true), (4, 1, true)]),
        Ok(Some(set(1, 1..2, 2..3, 1)))
    );
    // Nothing but placeholders, and nothing at all.
    assert_eq!(found(&[(0, 3, true), (0, 2, true)]), Ok(None));
    assert_eq!(found(&[]), Ok(None));
    // Bytes that end where no cleanup pass lies.
    assert_eq!(found(&[(9, 2, true)]), Err(()));
    assert_eq!(found(&[(0, 1, true), (9, 2, true)]), Err(()));
}

#[test]
fn the_last_set_with_a_cleanup_pass_is_taken() {
    let found = |given: &[(u32, u16, bool)]| find_set(&contributions(given), u32::MAX);
    // A second set takes the first's place, with its own refinement: the
    // first's bytes lie outside it.
    assert_eq!(
        found(&[
            (9, 1, true),
            (4, 2, true),
            (20, 1, true),
            (6, 1, true),
            (5, 1, false)
        ]),
        Ok(Some(with_outside(set(1, 2..3, 3..5, 2))))
    );
    // A set of no bytes skips a bit-plane and is not taken, and neither
    // are refinement passes that follow it, which hold no bytes; where they
    // hold some (T.814 B.3 has them hold none), those lie outside the set.
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true), (0, 1, true), (0, 2, true)]),
        Ok(Some(set(0, 0..1, 1..2, 2)))
    );
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true), (0, 1, true), (3, 2, true)]),
        Ok(Some(with_outside(set(0, 0..1, 1..2, 2))))
    );
    assert_eq!(
        found(&[
            (9, 1, true),
            (0, 2, true),
            (0, 1, true),
            (0, 2, true),
            (30, 1, true)
        ]),
        Ok(Some(with_outside(set(2, 4..5, 5..5, 0))))
    );
}

/// Where a set does not decode, the last before it is taken, with the
/// refinement passes of its own: the sets before set `below`.
#[test]
fn the_set_before_one_is_found() {
    let given = contributions(&[
        (0, 3, true),
        (9, 1, true),
        (4, 2, true),
        (0, 1, true),
        (0, 2, true),
        (20, 1, true),
        (6, 1, true),
    ]);
    assert_eq!(
        find_set(&given, u32::MAX),
        Ok(Some(with_outside(set(3, 5..6, 6..7, 1))))
    );
    assert_eq!(find_set(&given, 3), Ok(Some(set(1, 1..2, 2..3, 2))));
    assert_eq!(find_set(&given, 2), Ok(Some(set(1, 1..2, 2..3, 2))));
    assert_eq!(find_set(&given, 1), Ok(None));
    assert_eq!(find_set(&given, 0), Ok(None));
}

/// A cleanup pass's magnitudes may reach above the code-block's
/// bit-planes, into its zero bit-planes: T.814 counts those among the
/// bit-planes an HT set skips (S_blk = P + P0 + S_skip, B.3) and gives
/// them the magnitude's high bits (7.6), as T.803's HTJ2K codestreams
/// have them. A block's last cleanup pass, taken as the first set of a
/// block of fewer bit-planes, of a sub-band whose bit-planes hold the
/// magnitudes, decodes to the magnitudes it codes, by both decoders and
/// with no fault; only one that reaches past the 62 bit-planes a decoder
/// holds is damage.
#[test]
fn a_cleanup_magnitude_may_reach_into_the_zero_bit_planes() {
    let (w, h) = (16, 12);
    let mut data = samples(&mut Rng(7), w, h, 12, 1);
    data[0] = 0xFFF;
    let planes = planes_of(&data);
    let (out, sets) = code(&data, (w, h), planes, false);
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let segment = &out[last[0] as usize..][..last[1] as usize];
    let given = contributions(&[(last[1], 1, true)]);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    for block in [1, 2, 11, 12, 29, 30, 51, 52] {
        let blk = Block {
            width: w as u32,
            height: h as u32,
            orient: Orient::Hh,
            style: block_style::HT,
            planes: block,
            // Twelve bits of magnitude from the block's top bit-plane.
            top: block + 11,
            contributions: &given,
            strict: None,
        };
        let (faults, got, fast) = decode_both(&mut decoder, &mut generic, segment, &blk);
        // The pass codes the block's top bit-plane, the magnitudes' lowest.
        let plane = block - 1;
        if plane + 13 > 63 {
            // Twice the widest magnitude and its half bit take 13 bits.
            assert!(faults.damaged, "a block of {block} bit-planes");
            assert!(got.iter().all(|&(m, _)| m == 0));
            continue;
        }
        assert_eq!(faults, Faults::default(), "a block of {block} bit-planes");
        let expected: Vec<(u64, bool)> = data
            .iter()
            .map(|&s| match u64::from(s & !NEGATIVE) {
                0 => (0, false),
                m => ((2 * m + 1) << plane, s & NEGATIVE != 0),
            })
            .collect();
        assert_eq!(got, expected, "a block of {block} bit-planes");
        // The specialised decoder takes those whose magnitudes its rows
        // hold, of 29 bit-planes.
        assert_eq!(fast, plane + 13 <= 30, "a block of {block} bit-planes");
    }
}

/// A cleanup pass's magnitudes reach no higher than the sub-band's Mb and
/// its region-of-interest shift (T.814 7.6): a set whose magnitudes do is
/// damaged, through both decoders, in a lenient decode and a strict one,
/// and with no set before it leaves the block's coefficients all zero.
/// The specialised decoder leaves such a block to the generic one. Here
/// twelve bits of magnitude reach up from the block's top bit-plane, the
/// pass's.
#[test]
fn a_cleanup_magnitude_past_mb_is_damage() {
    let (w, h) = (16, 12);
    let mut data = samples(&mut Rng(7), w, h, 12, 1);
    data[0] = 0xFFF;
    let planes = planes_of(&data);
    let (out, sets) = code(&data, (w, h), planes, false);
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let segment = &out[last[0] as usize..][..last[1] as usize];
    let given = contributions(&[(last[1], 1, true)]);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    for block in [1, 2, 11, 12, 18, 19, 29, 30, 51] {
        let blk = |top, strict| Block {
            width: w as u32,
            height: h as u32,
            orient: Orient::Hh,
            style: block_style::HT,
            planes: block,
            top,
            contributions: &given,
            strict,
        };
        // Of a sub-band whose bit-planes hold every magnitude.
        let whole = blk(block + 11, None);
        let (faults, held, fast) = decode_both(&mut decoder, &mut generic, segment, &whole);
        assert_eq!(faults, Faults::default(), "a block of {block} bit-planes");
        assert!(held.iter().any(|&(m, _)| m != 0));
        // Mb and the shift together, from the block's own bit-planes up.
        for top in block..block + 14 {
            for strict in [None, Some(Strict { magb: u32::MAX })] {
                let at =
                    format!("a block of {block} bit-planes, of {top} in its sub-band, {strict:?}");
                let (faults, got, used) =
                    decode_both(&mut decoder, &mut generic, segment, &blk(top, strict));
                let past = top < block + 11;
                let damaged = Faults {
                    damaged: past,
                    ..Faults::default()
                };
                assert_eq!(faults, damaged, "{at}");
                if past {
                    assert!(got.iter().all(|&(m, _)| m == 0), "{at}");
                } else {
                    assert_eq!(got, held, "{at}");
                }
                assert_eq!(used, fast && !past, "{at}");
            }
        }
    }
}

/// A cleanup pass's magnitudes lie below the bound of the MAGBP set the
/// codestream declares (T.814 A.3.7, 8.7.3): a strict decode finds one of
/// more bits a fault of the block, through both decoders, and decodes the
/// block as a lenient one does. Here magnitudes of twelve bits.
#[test]
fn a_cleanup_magnitude_past_magb_is_a_fault_of_a_strict_decode() {
    let (w, h) = (16, 12);
    let mut data = samples(&mut Rng(11), w, h, 12, 1);
    data[0] = 0xFFF;
    let planes = planes_of(&data);
    let (out, sets) = code(&data, (w, h), planes, false);
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let segment = &out[last[0] as usize..][..last[1] as usize];
    let given = contributions(&[(last[1], 1, true)]);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    for block in [1, 12, 18] {
        let blk = |strict| Block {
            width: w as u32,
            height: h as u32,
            orient: Orient::Hh,
            style: block_style::HT,
            planes: block,
            top: block + 40,
            contributions: &given,
            strict,
        };
        let (_, lenient, _) = decode_both(&mut decoder, &mut generic, segment, &blk(None));
        for magb in 8..16 {
            let at = format!("a block of {block} bit-planes, magnitudes of {magb} bits at most");
            let strict = Strict { magb };
            let (faults, got, _) =
                decode_both(&mut decoder, &mut generic, segment, &blk(Some(strict)));
            let irregular = Faults {
                irregular: magb < 12,
                ..Faults::default()
            };
            assert_eq!(faults, irregular, "{at}");
            assert_eq!(got, lenient, "{at}");
        }
    }
}

/// Z_blk (T.814 B.3), which both decoders take from [`Set::passes`]: the
/// cleanup pass alone where the set has no refinement passes or their
/// segment holds no bytes, or where the cleanup pass codes the block's
/// last bit-plane, which leaves none below for them, and the headers gave
/// too many; otherwise it and one or both refinement passes.
#[test]
fn z_blk_counts_the_passes_whose_segments_hold_bytes() {
    let passes = |given: &[(u32, u16, bool)], plane: u32| {
        let given = contributions(given);
        let set = find_set(&given, u32::MAX).unwrap().unwrap();
        set.passes(&given, plane)
    };
    for (given, z_blk) in [
        (&[(9, 1, true)][..], 1),
        (&[(9, 1, true), (4, 1, true)], 2),
        (&[(9, 1, true), (4, 2, true)], 3),
        (&[(9, 1, true), (4, 1, true), (3, 1, false)], 3),
        (&[(9, 1, true), (0, 1, true), (3, 1, false)], 3),
        (&[(9, 1, true), (0, 2, true)], 1),
        (&[(9, 1, true), (0, 1, true), (0, 1, false)], 1),
    ] {
        assert_eq!(passes(given, 5), (z_blk, false), "{given:?}");
        assert_eq!(passes(given, 0), (1, given.len() > 1), "{given:?}");
    }
}

/// The suffix lengths T.814 7.1.1 allows an HT cleanup segment, which both
/// decoders and Tier-2 take from [`suffix_len`]: 2 <= Scup <= min(Lcup,
/// 4079), of a segment of 2 <= Lcup < 65535 bytes.
#[test]
fn suffix_lengths_are_those_t814_allows() {
    // A segment of `len` bytes whose last two give `suffix`.
    let segment = |len: usize, suffix: usize| {
        let mut d = vec![0x55; len];
        d[len - 1] = (suffix >> 4) as u8;
        d[len - 2] = 0x50 | (suffix & 15) as u8;
        d
    };
    assert_eq!(suffix_len(&[]), None);
    assert_eq!(suffix_len(&[0x22]), None);
    for (len, suffix, allowed) in [
        (2, 1, false),
        (2, 2, true),
        (2, 3, false),
        (100, 100, true),
        (100, 101, false),
        (5000, 4079, true),
        (5000, 4080, false),
        (65534, 300, true),
        (65535, 300, false),
    ] {
        let found = suffix_len(&segment(len, suffix));
        assert_eq!(
            found,
            allowed.then_some(suffix),
            "Lcup {len}, Scup {suffix}"
        );
    }
}

/// The MEL decoder as it was, a bit at a time (T.814 7.1.3, 7.3.3), which
/// [`Mel`] is held to.
struct MelBits<'a> {
    data: &'a [u8],
    pos: usize,
    byte: u32,
    bits: u32,
    k: usize,
}

impl MelBits<'_> {
    fn bit(&mut self) -> u32 {
        if self.bits == 0 {
            self.bits = if self.byte == 0xFF { 7 } else { 8 };
            self.byte = self.data.get(self.pos).map_or(0xFF, |&b| b.into());
            self.pos += 1;
        }
        self.bits -= 1;
        self.byte >> self.bits & 1
    }

    fn next_run(&mut self) -> (u32, bool) {
        let e = MEL_E[self.k];
        if self.bit() == 1 {
            self.k = (self.k + 1).min(12);
            (1 << e, false)
        } else {
            let mut run = 0;
            for _ in 0..e {
                run = run << 1 | self.bit();
            }
            self.k = self.k.saturating_sub(1);
            (run, true)
        }
    }
}

/// The MEL decoder, which reads a word filled eight bytes at a time, gives
/// the runs one reading a bit at a time gives: of bytes with and without
/// bytes of 0xFF, of runs of eight or more bytes without, from any byte,
/// and far past their end, where both read ones.
#[test]
fn the_mel_decoder_reads_the_runs_a_bit_at_a_time_reads() {
    let mut rng = Rng(0x7_1_3_7_3_3);
    for round in 0..3000 {
        let len = 1 + rng.below(48) as usize;
        // One byte in this many is 0xFF, or none.
        let ff = [0, 2, 5, 16, 64][rng.below(5) as usize];
        let data: Vec<u8> = (0..len)
            .map(|_| {
                if ff > 0 && rng.below(ff) == 0 {
                    0xFF
                } else {
                    rng.next() as u8
                }
            })
            .collect();
        let prefix = rng.below(len as u64) as usize;
        let mut mel = Mel::new(&data, prefix);
        let mut bits = MelBits {
            data: &data,
            pos: prefix,
            byte: 0,
            bits: 0,
            k: 0,
        };
        for run in 0..200 {
            assert_eq!(
                mel.next_run(),
                bits.next_run(),
                "round {round}, run {run}, {data:02x?} from {prefix}"
            );
        }
    }
}
