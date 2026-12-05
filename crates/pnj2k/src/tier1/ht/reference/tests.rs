//! The crate's HT decoders against the decoder written from T.814
//! clause 7: on what the encoder codes, on random segments, and on the
//! encoder's segments with bytes changed. Wherever the clause gives a
//! segment a value, both decoders give it, and wherever a procedure of it
//! calls error() for want of bits, or a sample has no value, they report
//! damage; they report a stuffed bit, or a segment that breaks a rule of
//! 7.1.1, where the clause has one. The ordinary suite takes a sample of
//! each, some ten thousand segments; the ignored tests take over a
//! million, in about a minute and a half of a release build.

use super::super::tables::{CXT_VLC_0, CXT_VLC_1};
use super::super::tests::{NEGATIVE, Rng, code, contributions, decode_both, planes_of, samples};
use super::*;
use crate::codestream::block_style;
use crate::encoder::ht::SET_VALUES;
use crate::tier1::{Block, Decoder, Faults};
use crate::tile::Orient;

/// Annex C's codes, which [`decode_cxt_vlc`] matches a bit at a time, are
/// complete prefix codes of at most seven bits for every context, so that
/// it finds a codeword in every seven bits; and each entry's EMB patterns
/// say nothing of a sample that is not significant, and nothing at all of
/// a quad whose residual is 0 (7.3.2).
#[test]
fn annex_c_codes_are_complete_prefix_codes() {
    for table in [&CXT_VLC_TABLE_0[..], &CXT_VLC_TABLE_1[..]] {
        let all = annex_entries(table);
        for c in 0..8 {
            let code: Vec<&Entry> = all.iter().filter(|e| e.context == c).collect();
            // Kraft's sum is 1: every seven bits begin with a codeword.
            let kraft: u32 = code.iter().map(|e| 1 << (7 - e.len)).sum();
            assert_eq!(kraft, 128, "context {c}");
            for (i, a) in code.iter().enumerate() {
                assert!((1..=7).contains(&a.len));
                for b in &code[i + 1..] {
                    let shorter = a.len.min(b.len);
                    let mask = (1 << shorter) - 1;
                    assert_ne!(a.cwd & mask, b.cwd & mask, "context {c}: {a:?} and {b:?}");
                }
                let q = a.quad;
                assert_eq!(q.e_1 & !q.e_k, 0, "{a:?}");
                assert_eq!(q.e_k & !q.rho, 0, "{a:?}");
                assert!(q.u_off == 1 || q.e_k == 0, "{a:?}");
            }
        }
    }
}

/// The tables the decoders and the encoder take, as
/// [`tables`](super::super::tables) packs them, hold Annex C's entries
/// in its order, field for field, as the reference's own copy has them
/// from the Recommendation's text.
#[test]
fn the_tables_the_decoders_take_are_annex_cs() {
    let fields = |e: &Entry| (e.context, e.quad, e.cwd, e.len);
    for (packed, annex) in [
        (&CXT_VLC_0[..], &CXT_VLC_TABLE_0[..]),
        (&CXT_VLC_1[..], &CXT_VLC_TABLE_1[..]),
    ] {
        let (packed, annex) = (entries(packed), annex_entries(annex));
        assert_eq!(packed.len(), annex.len());
        for (i, (p, a)) in packed.iter().zip(&annex).enumerate() {
            assert_eq!(fields(p), fields(a), "entry {i}");
        }
    }
}

/// A set's segments and how many of its passes are decoded: an HT
/// cleanup segment, an HT refinement segment of `refinements` passes, or
/// none where that is 0, and the block's shape, bit-planes and style.
struct Set<'a> {
    cleanup: &'a [u8],
    refinement: &'a [u8],
    refinements: u16,
    /// The sets before it, of placeholder passes or not.
    index: u32,
    shape: (usize, usize),
    planes: u32,
    vcausal: bool,
}

impl Set<'_> {
    /// Z_blk (T.814 B.3).
    fn z_blk(&self) -> u32 {
        if self.refinements == 0 || self.refinement.is_empty() {
            1
        } else {
            1 + u32::from(self.refinements)
        }
    }

    /// The bit-plane its cleanup pass codes, counted from the block's
    /// lowest.
    fn plane(&self) -> u32 {
        self.planes - 1 - self.index
    }

    /// Whether it breaks a rule of T.814 that leaves it decodable, of
    /// those a decoder looks for: 0xFF at the cleanup segment's byte
    /// Pcup-1, a refinement segment of 2047 bytes or more or that ends with
    /// 0xFF (7.1.1), and a stuffed bit set in a byte the MagSgn bit-stream,
    /// or the SigProp bit-stream where it is read, takes bits from (7.1.2,
    /// 7.1.5), which `decoded` says.
    fn irregular(&self, decoded: &Decoded) -> bool {
        let len = self.cleanup.len();
        let suffix =
            16 * usize::from(self.cleanup[len - 1]) + usize::from(self.cleanup[len - 2] & 15);
        let prefix = len - suffix;
        (prefix > 0 && self.cleanup[prefix - 1] == 0xFF)
            || self.refinement.len() > 2046
            || self.refinement.last() == Some(&0xFF)
            || decoded.magsgn_stuffing
            || (self.z_blk() > 1 && decoded.sigprop_stuffing)
    }

    /// Decodes it with both of the crate's decoders, which are held to
    /// give the same: the faults and coefficients.
    fn decode(&self, decoder: &mut Decoder, generic: &mut Decoder) -> (Faults, Vec<(u64, bool)>) {
        let data = [self.cleanup, self.refinement].concat();
        let mut given = vec![(self.cleanup.len() as u32, 3 * self.index as u16 + 1, true)];
        if self.refinements > 0 {
            given.push((self.refinement.len() as u32, self.refinements, true));
        }
        let given = contributions(&given);
        let style = block_style::HT
            | if self.vcausal {
                block_style::VCAUSAL
            } else {
                0
            };
        let blk = Block {
            width: self.shape.0 as u32,
            height: self.shape.1 as u32,
            orient: Orient::Hh,
            style,
            planes: self.planes,
            // The reference knows no Mb: a sub-band whose bit-planes hold
            // any magnitude, which leaves damage to what a decoder holds.
            top: u32::MAX / 2,
            contributions: &given,
            strict: None,
        };
        let (faults, got, _) = decode_both(decoder, generic, &data, &blk);
        (faults, got)
    }

    /// The reference's decode.
    fn reference(&self) -> Result<Decoded, Error> {
        decode(
            self.cleanup,
            self.refinement,
            self.z_blk(),
            self.shape,
            self.vcausal,
        )
    }
}

/// What a comparison of the decoders with the reference found, in how
/// many sets.
#[derive(Debug, Default)]
struct Tally {
    /// Sets the reference decoded and the decoders gave the same of.
    same: u32,
    /// Of those, ones that broke a rule that leaves them decodable.
    irregular: u32,
    /// Sets the reference decoded and the decoders reported damage of, as
    /// they do of magnitudes past the 62 bit-planes they hold or a quad's
    /// exponent bound past 63.
    held: u32,
    /// Sets where the reference found an error, and the decoders damage.
    errors: u32,
}

impl Tally {
    /// Holds each count to at least its figure, so that a sweep shows each
    /// kind of set.
    fn at_least(&self, same: u32, irregular: u32, held: u32, errors: u32) {
        assert!(
            self.same >= same
                && self.irregular >= irregular
                && self.held >= held
                && self.errors >= errors,
            "{self:?}"
        );
    }
}

/// Whether a magnitude of `decoded`, at bit-plane `plane`, is past the 62
/// bit-planes the decoders hold, or a quad's exponent bound past the 63
/// bits their MagSgn reader takes at once.
fn past_what_is_held(decoded: &Decoded, plane: u32) -> bool {
    decoded.widest_bound > 63
        || decoded
            .magnitude
            .iter()
            .any(|&mu| mu != 0 && 128 - (2 * mu + 1).leading_zeros() + plane > 63)
}

/// Holds the decoders' decode of `set` to the reference's.
fn compare(set: &Set<'_>, decoder: &mut Decoder, generic: &mut Decoder, tally: &mut Tally) {
    let (faults, got) = set.decode(decoder, generic);
    let what = || {
        format!(
            "a {}x{} block of {} bit-planes, set {}, Z_blk {}, Lcup {}, Lref {}",
            set.shape.0,
            set.shape.1,
            set.planes,
            set.index,
            set.z_blk(),
            set.cleanup.len(),
            set.refinement.len()
        )
    };
    assert!(
        !faults.too_many_passes && !faults.segmentation,
        "{}",
        what()
    );
    match set.reference() {
        Ok(decoded) if faults.damaged => {
            assert!(
                past_what_is_held(&decoded, set.plane()),
                "damage where the reference decodes: {}",
                what()
            );
            tally.held += 1;
        }
        Ok(decoded) => {
            let want = decoded.coefficients(set.plane());
            assert_eq!(Some(got), want, "{}", what());
            assert_eq!(faults.irregular, set.irregular(&decoded), "{}", what());
            tally.same += 1;
            tally.irregular += u32::from(faults.irregular);
        }
        Err(error) => {
            assert!(faults.damaged, "{error:?} but no damage: {}", what());
            tally.errors += 1;
        }
    }
}

/// The shapes a code-block takes: small ones, odd ones, and the widest
/// and tallest a block of 4096 samples has.
const SHAPES: [(usize, usize); 18] = [
    (1, 1),
    (2, 1),
    (1, 3),
    (3, 2),
    (5, 5),
    (7, 9),
    (8, 8),
    (15, 17),
    (17, 15),
    (31, 33),
    (64, 64),
    (64, 63),
    (65, 3),
    (3, 65),
    (1024, 4),
    (4, 1024),
    (1023, 3),
    (1, 1024),
];

/// Encodes blocks of each of `shapes` with magnitudes of each of
/// `kinds` (the most bits of one, and one in how many not zero), and
/// decodes every set of each, its cleanup pass alone and with its
/// refinement passes: the reference gives what the samples stand for, and
/// the crate's decoders give what the reference gives, with no fault.
/// Gives how many sets were decoded.
fn encoded(shapes: &[(usize, usize)], kinds: &[(u32, u64)], seed: u64) -> u32 {
    let mut rng = Rng(seed);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut sets = 0;
    for &shape in shapes {
        for &(bits, sparse) in kinds {
            let vcausal = rng.below(2) == 0;
            let data = samples(&mut rng, shape.0, shape.1, bits, sparse);
            let planes = planes_of(&data);
            if planes == 0 {
                continue;
            }
            let (out, values) = code(&data, shape, planes, vcausal);
            for index in 0..planes {
                let v = &values[SET_VALUES * index as usize..][..SET_VALUES];
                let cleanup = &out[v[0] as usize..][..v[1] as usize];
                for refinements in 0..=2u16 {
                    let plane = planes - 1 - index;
                    if plane == 0 && refinements > 0 {
                        continue;
                    }
                    let (from, len) = match refinements {
                        0 => (0, 0),
                        1 => (v[1], v[2]),
                        _ => (v[1] + v[2], v[3]),
                    };
                    let set = Set {
                        cleanup,
                        refinement: &out[(v[0] + from) as usize..][..len as usize],
                        refinements,
                        index,
                        shape,
                        planes,
                        vcausal,
                    };
                    let decoded = set.reference().expect("the encoder's sets decode");
                    assert!(!decoded.magsgn_stuffing && !decoded.sigprop_stuffing);
                    let want = decoded.coefficients(plane).expect("held in 64 bits");
                    held_to_the_samples(&want, &data, plane, set.z_blk());
                    let (faults, got) = set.decode(&mut decoder, &mut generic);
                    assert_eq!(faults, Faults::default(), "{shape:?}, set {index}");
                    assert_eq!(
                        got, want,
                        "{shape:?}, set {index}, {refinements} refinements"
                    );
                    sets += 1;
                }
            }
        }
    }
    sets
}

/// Holds the reference's coefficients `want`, of a set whose cleanup pass
/// is at bit-plane `plane` and `z_blk` of whose passes are decoded, to
/// the samples `data` it codes: each the samples' magnitude down to the
/// last plane decoded, with its half bit. Where the SigProp pass is
/// decoded, which samples it visits is the reference's own: one it finds
/// significant has its bit at the plane below set, and one it leaves
/// insignificant is so at the plane.
fn held_to_the_samples(want: &[(u64, bool)], data: &[u32], plane: u32, z_blk: u32) {
    for (&(m, negative), &s) in want.iter().zip(data) {
        let sample = u64::from(s & !NEGATIVE);
        let at = |plane: u32| match sample >> plane {
            0 => 0,
            q => (2 * q + 1) << plane,
        };
        if sample >> plane != 0 || z_blk == 1 {
            let last = if z_blk == 3 { plane - 1 } else { plane };
            assert_eq!(m, at(last), "{sample} at plane {plane}, Z_blk {z_blk}");
        } else {
            assert!(m == 0 || m == at(plane - 1), "{sample} at plane {plane}");
        }
        if m != 0 {
            assert_eq!(negative, s & NEGATIVE != 0);
        }
    }
}

#[test]
fn the_decoders_decode_what_the_encoder_codes_as_the_reference_does() {
    let shapes = [
        (1, 1),
        (3, 2),
        (2, 5),
        (7, 9),
        (16, 16),
        (17, 15),
        (65, 3),
        (3, 65),
        (64, 64),
        (4, 1024),
    ];
    let sets = encoded(&shapes, &[(5, 1), (14, 3), (9, 40)], 0x1234_5678_9ABC_DEF1);
    assert!(sets > 200, "{sets}");
}

/// The same at every shape from 1x1 to 9x9 and of the widest and tallest
/// blocks, of more kinds of magnitudes.
#[test]
#[ignore = "a long sweep: run with --release --run-ignored all"]
fn the_decoders_decode_what_the_encoder_codes_as_the_reference_does_at_length() {
    let mut shapes: Vec<(usize, usize)> =
        (1..=9).flat_map(|w| (1..=9).map(move |h| (w, h))).collect();
    shapes.extend(SHAPES);
    let kinds = [(1, 1), (5, 1), (12, 3), (20, 1), (28, 2), (8, 40)];
    let sets = encoded(&shapes, &kinds, 0x0F1E_2D3C_4B5A_6978);
    assert!(sets > 10_000, "{sets}");
}

/// A shape a code-block may take: small, of any size up to 64x64, a
/// column or a row up to 1024 long, or 64x64.
fn shape(rng: &mut Rng) -> (usize, usize) {
    let kind = rng.below(6);
    let mut side = |n: u64| 1 + rng.below(n) as usize;
    match kind {
        0 => (side(8), side(8)),
        1 => (side(64), side(64)),
        2 => (side(4), side(1024)),
        3 => (side(1024), side(4)),
        4 => (64, 64),
        _ => (side(16), side(16)),
    }
}

/// `len` bytes for a segment, rich in 0xFF and in bytes whose low seven
/// bits are all set, where stuffing and markers lie.
fn bytes(rng: &mut Rng, len: usize) -> Vec<u8> {
    (0..len)
        .map(|_| match rng.below(10) {
            0 => 0xFF,
            1 => 0x7F,
            2 => 0,
            _ => rng.next() as u8,
        })
        .collect()
}

/// Decodes `rounds` random sets, of random shapes, bit-planes and set
/// indices, random cleanup segments of a suffix length that is possible
/// and random refinement segments, with both decoders and the reference.
fn random(rounds: u32, seed: u64) -> Tally {
    let mut rng = Rng(seed);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut tally = Tally::default();
    for _ in 0..rounds {
        let shape = shape(&mut rng);
        let span = if rng.below(4) == 0 { 2000 } else { 120 };
        let lcup = 2 + rng.below(span) as usize;
        let mut cleanup = bytes(&mut rng, lcup);
        let scup = 2 + rng.below(lcup.min(4079) as u64 - 1) as usize;
        cleanup[lcup - 1] = (scup >> 4) as u8;
        cleanup[lcup - 2] = cleanup[lcup - 2] & 0xF0 | (scup & 15) as u8;
        let refinements = rng.below(3) as u16;
        // Now and then one about as long as a refinement segment may be.
        let lref = match (refinements, rng.below(50)) {
            (0, _) => 0,
            (_, 0) => 2040 + rng.below(20) as usize,
            _ => rng.below(60) as usize,
        };
        let refinement = bytes(&mut rng, lref);
        let deepest = if rng.below(4) == 0 { 62 } else { 29 };
        let planes = 1 + rng.below(deepest) as u32;
        let index = rng.below(u64::from(planes)) as u32;
        if index + 1 == planes && refinements > 0 {
            continue;
        }
        let set = Set {
            cleanup: &cleanup,
            refinement: &refinement,
            refinements,
            index,
            shape,
            planes,
            vcausal: rng.below(2) == 0,
        };
        compare(&set, &mut decoder, &mut generic, &mut tally);
    }
    tally
}

#[test]
fn the_decoders_decode_random_segments_as_the_reference_does() {
    let tally = random(8000, 0xFEED_F00D_1357_9BDF);
    tally.at_least(500, 100, 20, 2000);
}

#[test]
#[ignore = "a long sweep: run with --release --run-ignored all"]
fn the_decoders_decode_random_segments_as_the_reference_does_at_length() {
    let tally = random(1_000_000, 0x0123_4567_89AB_CDEF);
    tally.at_least(100_000, 20_000, 5_000, 300_000);
}

/// Encodes `blocks` random blocks and decodes twenty of the sets of each,
/// with one to three bytes changed, put in or taken out of its segments,
/// with both decoders and the reference.
fn changed(blocks: u32, seed: u64) -> Tally {
    let mut rng = Rng(seed);
    let (mut decoder, mut generic) = (Decoder::default(), Decoder::default());
    let mut tally = Tally::default();
    for _ in 0..blocks {
        let shape = shape(&mut rng);
        let vcausal = rng.below(2) == 0;
        let bits = 1 + rng.below(28) as u32;
        let sparse = 1 + rng.below(8);
        let data = samples(&mut rng, shape.0, shape.1, bits, sparse);
        let planes = planes_of(&data);
        if planes < 2 {
            continue;
        }
        let (out, values) = code(&data, shape, planes, vcausal);
        for _ in 0..20 {
            let index = rng.below(u64::from(planes) - 1) as u32;
            let v = &values[SET_VALUES * index as usize..][..SET_VALUES];
            let refinements = rng.below(3) as u16;
            let (from, len) = match refinements {
                0 => (0, 0),
                1 => (v[1], v[2]),
                _ => (v[1] + v[2], v[3]),
            };
            let mut cleanup = out[v[0] as usize..][..v[1] as usize].to_vec();
            let mut refinement = out[(v[0] + from) as usize..][..len as usize].to_vec();
            for _ in 0..=rng.below(3) {
                let target = if refinement.is_empty() || rng.below(3) != 0 {
                    &mut cleanup
                } else {
                    &mut refinement
                };
                if target.is_empty() {
                    continue;
                }
                let at = rng.below(target.len() as u64) as usize;
                match rng.below(5) {
                    0 => target[at] ^= 1 << rng.below(8),
                    1 => target[at] = 0xFF,
                    2 => target[at] = rng.next() as u8,
                    3 => {
                        target.remove(at);
                    }
                    _ => target.insert(at, rng.next() as u8),
                }
            }
            if cleanup.len() < 2 {
                continue;
            }
            let set = Set {
                cleanup: &cleanup,
                refinement: &refinement,
                refinements,
                index,
                shape,
                planes,
                vcausal,
            };
            compare(&set, &mut decoder, &mut generic, &mut tally);
        }
    }
    tally
}

#[test]
fn the_decoders_decode_changed_segments_as_the_reference_does() {
    let tally = changed(60, 0xABCD_1234_5555_7777);
    tally.at_least(150, 5, 0, 300);
}

#[test]
#[ignore = "a long sweep: run with --release --run-ignored all"]
fn the_decoders_decode_changed_segments_as_the_reference_does_at_length() {
    let tally = changed(15_000, 0x7777_5555_1234_ABCD);
    tally.at_least(50_000, 2_000, 0, 100_000);
}
