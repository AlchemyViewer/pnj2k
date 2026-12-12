use super::mq::encoder::MqEncoder;
use super::mq::spec;
use super::reference::{Coefficients, ORIENTS, Rng};
use super::*;
use std::ops::RangeInclusive;

#[test]
fn zero_coding_follows_table_d1() {
    // One significant horizontal neighbour, nothing else.
    assert_eq!(ZERO_CODING[0][SIG_W as usize], 5);
    assert_eq!(ZERO_CODING[1][SIG_W as usize], 3);
    assert_eq!(ZERO_CODING[2][SIG_W as usize], 1);
    // Two vertical neighbours.
    assert_eq!(ZERO_CODING[0][(SIG_N | SIG_S) as usize], 4);
    assert_eq!(ZERO_CODING[1][(SIG_N | SIG_S) as usize], 8);
    // Three diagonals.
    let d3 = (SIG_NW | SIG_NE | SIG_SW) as usize;
    assert_eq!(ZERO_CODING[0][d3], 2);
    assert_eq!(ZERO_CODING[2][d3], 8);
    assert_eq!(ZERO_CODING[2][(SIG_NW | SIG_SE | SIG_N) as usize], 7);
}

#[test]
fn sign_contexts_follow_table_d3() {
    assert_eq!(Decoder::sign_context(0), (9, 0));
    assert_eq!(Decoder::sign_context(SIG_W | SIG_N), (13, 0));
    assert_eq!(
        Decoder::sign_context(SIG_W | NEG_W | SIG_N | NEG_N),
        (13, 1)
    );
    assert_eq!(Decoder::sign_context(SIG_S | NEG_S), (10, 1));
    assert_eq!(Decoder::sign_context(SIG_E | SIG_W | NEG_W), (9, 0));
    assert_eq!(Decoder::sign_context(SIG_E | NEG_E | SIG_N), (11, 1));
}

/// Any count of significant neighbours: Table D.1's "x".
const X: RangeInclusive<u32> = 0..=4;

/// A row of Table D.1: the counts of significant horizontal, vertical and
/// diagonal neighbours it takes, and its context label.
type Row = (
    RangeInclusive<u32>,
    RangeInclusive<u32>,
    RangeInclusive<u32>,
    u8,
);

/// Table D.1 for LL and LH subbands.
const D1_LL_LH: [Row; 9] = [
    (2..=2, X, X, 8),
    (1..=1, 1..=4, X, 7),
    (1..=1, 0..=0, 1..=4, 6),
    (1..=1, 0..=0, 0..=0, 5),
    (0..=0, 2..=2, X, 4),
    (0..=0, 1..=1, X, 3),
    (0..=0, 0..=0, 2..=4, 2),
    (0..=0, 0..=0, 1..=1, 1),
    (0..=0, 0..=0, 0..=0, 0),
];

/// Table D.1 for the HL subband.
const D1_HL: [Row; 9] = [
    (X, 2..=2, X, 8),
    (1..=4, 1..=1, X, 7),
    (0..=0, 1..=1, 1..=4, 6),
    (0..=0, 1..=1, 0..=0, 5),
    (2..=2, 0..=0, X, 4),
    (1..=1, 0..=0, X, 3),
    (0..=0, 0..=0, 2..=4, 2),
    (0..=0, 0..=0, 1..=1, 1),
    (0..=0, 0..=0, 0..=0, 0),
];

/// Table D.1 for the HH subband: the count of significant horizontal and
/// vertical neighbours, that of diagonal ones, and the context label.
const D1_HH: [(RangeInclusive<u32>, RangeInclusive<u32>, u8); 9] = [
    (X, 3..=4, 8),
    (1..=4, 2..=2, 7),
    (0..=0, 2..=2, 6),
    (2..=4, 1..=1, 5),
    (1..=1, 1..=1, 4),
    (0..=0, 1..=1, 3),
    (2..=4, 0..=0, 2),
    (1..=1, 0..=0, 1),
    (0..=0, 0..=0, 0),
];

/// Every neighbourhood in every subband takes the label of the first row
/// of Table D.1 it fits, in both decoders' tables: the specialised one's
/// is indexed by a window of NW, N, NE, W, the sample, E, SW, S and SE
/// from bit 0.
#[test]
fn zero_coding_follows_every_row_of_table_d1() {
    for n in 0..256u32 {
        let [nw, north, ne, w, e, sw, s, se] = std::array::from_fn(|b| n >> b & 1);
        let (h, v, d) = (w + e, north + s, nw + ne + sw + se);
        let three = |rows: &[Row]| {
            let fits = |r: &&Row| r.0.contains(&h) && r.1.contains(&v) && r.2.contains(&d);
            rows.iter().find(fits).unwrap().3
        };
        let hh = D1_HH
            .iter()
            .find(|r| r.0.contains(&(h + v)) && r.1.contains(&d))
            .unwrap()
            .2;
        let flags: u32 = [
            (north, SIG_N),
            (s, SIG_S),
            (w, SIG_W),
            (e, SIG_E),
            (nw, SIG_NW),
            (ne, SIG_NE),
            (sw, SIG_SW),
            (se, SIG_SE),
        ]
        .iter()
        .map(|&(significant, flag)| significant * flag)
        .sum();
        for (orient, want) in [three(&D1_LL_LH), three(&D1_HL), hh]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                ZERO_CODING[orient][flags as usize], want,
                "{orient}: {h} {v} {d}"
            );
            for own in 0..2 {
                let window = nw
                    | north << 1
                    | ne << 2
                    | w << 3
                    | own << 4
                    | e << 5
                    | sw << 6
                    | s << 7
                    | se << 8;
                assert_eq!(
                    fast::ZC[orient][window as usize],
                    want,
                    "{orient}: {h} {v} {d}"
                );
            }
        }
    }
}

/// Table D.2: two neighbours, each 0 where insignificant, 1 where
/// significant and positive and -1 where significant and negative, and
/// their contribution.
const D2: [(i32, i32, i32); 9] = [
    (1, 1, 1),
    (-1, 1, 0),
    (0, 1, 1),
    (1, -1, 0),
    (-1, -1, -1),
    (0, -1, -1),
    (1, 0, 1),
    (-1, 0, -1),
    (0, 0, 0),
];

/// Table D.3: the horizontal and vertical contributions, the context label
/// and the XORbit.
const D3: [(i32, i32, usize, u32); 9] = [
    (1, 1, 13, 0),
    (1, 0, 12, 0),
    (1, -1, 11, 0),
    (0, 1, 10, 0),
    (0, 0, 9, 0),
    (0, -1, 10, 1),
    (-1, 1, 11, 1),
    (-1, 0, 12, 1),
    (-1, -1, 13, 1),
];

/// Every state of the four neighbours gives the label and XORbit of
/// Tables D.2 and D.3, in both decoders: the specialised one's table takes
/// the significance and sign of N, S, W and E, two bits each from bit 0,
/// and holds the label's offset from 9 with the XORbit in bit 3.
#[test]
fn sign_contexts_follow_every_row_of_tables_d2_and_d3() {
    let contribution = |a, b| D2.iter().find(|r| (r.0, r.1) == (a, b)).unwrap().2;
    let flag = |state, sig, neg| match state {
        0 => 0,
        1 => sig,
        _ => sig | neg,
    };
    let states = [0, 1, -1];
    for (n, s) in states.into_iter().flat_map(|n| states.map(|s| (n, s))) {
        for (w, e) in states.into_iter().flat_map(|w| states.map(|e| (w, e))) {
            let (h, v) = (contribution(w, e), contribution(n, s));
            let &(_, _, label, xor) = D3.iter().find(|r| (r.0, r.1) == (h, v)).unwrap();
            let flags = flag(n, SIG_N, NEG_N)
                | flag(s, SIG_S, NEG_S)
                | flag(w, SIG_W, NEG_W)
                | flag(e, SIG_E, NEG_E);
            assert_eq!(
                Decoder::sign_context(flags),
                (label, xor),
                "{n} {s} {w} {e}"
            );
            let index =
                flag(n, 1, 2) | flag(s, 1, 2) << 2 | flag(w, 1, 2) << 4 | flag(e, 1, 2) << 6;
            assert_eq!(
                u32::from(fast::SC[index as usize]),
                (label - 9) as u32 | xor << 3,
                "{n} {s} {w} {e}"
            );
        }
    }
}

#[test]
fn initial_states_follow_table_d7() {
    assert_eq!(INITIAL, spec::initial());
    assert_eq!(fast::INITIAL, spec::initial().map(|c| c.state << 1 | c.mps));
}

/// The last block's coefficients, row after row, where every pass of every
/// plane was decoded.
fn values(d: &Decoder, width: usize, height: usize) -> Vec<i32> {
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let (m, neg) = d.coefficient(x, y);
            let v = (m >> 1) as i32;
            out.push(if neg { -v } else { v });
        }
    }
    out
}

fn one_codeword(bytes: &[u8], passes: u16) -> [Contribution; 1] {
    [Contribution {
        len: bytes.len() as u32,
        passes,
        new_segment: true,
        ..Contribution::default()
    }]
}

/// The two code-blocks of J.10, through both decoders.
#[test]
fn the_worked_example_decodes_to_its_coefficients() {
    for block in &spec::EXAMPLE {
        let contributions = one_codeword(block.bytes, block.passes);
        let height = block.coefficients.len();
        let blk = Block {
            width: 1,
            height: height as u32,
            orient: block.orient,
            style: 0,
            planes: block.planes,
            top: block.planes,
            contributions: &contributions,
            strict: None,
        };
        let mut d = Decoder::default();
        assert_eq!(d.decode(block.bytes, &blk), Faults::default());
        assert!(d.fast_used());
        assert_eq!(values(&d, 1, height), block.coefficients);
        assert_eq!(d.decode_generic(block.bytes, &blk), Faults::default());
        assert!(!d.fast_used());
        assert_eq!(values(&d, 1, height), block.coefficients);
        // The example's codeword is terminated as D.4.2 has it, which a
        // strict decode under predictable termination finds it is, with
        // the generic decoder.
        let strict = Block {
            style: block_style::ERTERM,
            strict: Some(Strict { magb: u32::MAX }),
            ..blk
        };
        assert_eq!(d.decode(block.bytes, &strict), Faults::default());
        assert!(!d.fast_used());
        assert_eq!(values(&d, 1, height), block.coefficients);
    }
}

/// Codes `decisions`, each a context label and a bit, into one codeword
/// from Table D.7's states.
fn coded(decisions: &[(usize, u32)]) -> Vec<u8> {
    let mut enc = MqEncoder::new();
    let mut cx = spec::initial();
    for &(label, bit) in decisions {
        enc.encode(&mut cx[label], bit);
    }
    enc.finish()
}

/// The bits `bytes` decode to in the contexts `labels`.
fn decoded(bytes: &[u8], labels: impl Iterator<Item = usize>) -> Vec<u32> {
    let mut data = bytes.to_vec();
    data.extend_from_slice(&[0xFF, 0xFF]);
    let mut mq = Mq::new(&data);
    let mut cx = spec::initial();
    labels.map(|label| mq.decode(&mut cx[label])).collect()
}

/// A column of five in an LL subband with vertically causal contexts (D.7).
/// Row 4, alone in the second stripe, is found at the first plane. At the
/// next, row 3 does not see it: no sample has a significant neighbour for
/// significance propagation, row 4 is refined with none (14), and cleanup
/// finds row 3 by a run (17, 18, 18), its sign with no contribution (9).
/// At the last, row 2 is found beside row 3 (3), its sign under row 3's
/// (10, XORbit 1); rows 3 and 4 are refined (15, 16); cleanup takes row 0
/// (0) and finds row 1 beside row 2 (3, and 10 for its sign).
#[test]
fn vertically_causal_contexts_leave_out_the_next_stripe() {
    let decisions = [
        (17, 0),
        (0, 1),
        (9, 0),
        (14, 1),
        (17, 1),
        (18, 1),
        (18, 1),
        (9, 1),
        (3, 1),
        (10, 1),
        (15, 0),
        (16, 1),
        (0, 0),
        (3, 1),
        (10, 0),
    ];
    let bytes = coded(&decisions);
    let contributions = one_codeword(&bytes, 7);
    let block = |style| Block {
        width: 1,
        height: 5,
        orient: Orient::Ll,
        style,
        planes: 3,
        top: 3,
        contributions: &contributions,
        strict: None,
    };
    let mut d = Decoder::default();
    d.decode(&bytes, &block(block_style::VCAUSAL));
    assert_eq!(values(&d, 1, 5), [0, 1, 1, -2, 7]);
    // Without the style, row 3 sees row 4 and the bytes mean something else.
    d.decode(&bytes, &block(0));
    assert_ne!(values(&d, 1, 5), [0, 1, 1, -2, 7]);
}

/// Table D.4 on a block of two by two in an LL subband, through both
/// decoders. The first sample is found at the first plane and refined
/// alone (14), then again (16) at the plane where the sample diagonal to it
/// is found; that one's first refinement, with only its diagonal neighbour
/// significant, takes 15, and every later one 16.
#[test]
fn refinement_contexts_follow_table_d4() {
    let decisions = [
        (0, 1),
        (9, 0),
        (3, 0),
        (5, 0),
        (1, 0),
        (3, 0),
        (5, 0),
        (1, 0),
        (14, 1),
        (3, 0),
        (5, 0),
        (1, 1),
        (9, 1),
        (16, 0),
        (7, 0),
        (7, 0),
        (16, 1),
        (15, 1),
        (7, 0),
        (7, 0),
        (16, 0),
        (16, 1),
    ];
    let bytes = coded(&decisions);
    let contributions = one_codeword(&bytes, 13);
    let blk = Block {
        width: 2,
        height: 2,
        orient: Orient::Ll,
        style: 0,
        planes: 5,
        top: 5,
        contributions: &contributions,
        strict: None,
    };
    let mut d = Decoder::default();
    d.decode(&bytes, &blk);
    assert!(d.fast_used());
    assert_eq!(values(&d, 2, 2), [26, 0, 0, -7]);
    d.decode_generic(&bytes, &blk);
    assert_eq!(values(&d, 2, 2), [26, 0, 0, -7]);
    // Another label at any of the first three refinements reads other bits.
    let bits = decisions.map(|(_, bit)| bit);
    for (at, label) in [(8, 15), (13, 15), (17, 14), (17, 16)] {
        let mut labels = decisions.map(|(label, _)| label);
        labels[at] = label;
        assert_ne!(decoded(&bytes, labels.into_iter()), bits, "{label} at {at}");
    }
}

#[test]
fn a_block_without_passes_is_zero() {
    let mut d = Decoder::default();
    let faults = d.decode(
        &[],
        &Block {
            width: 5,
            height: 3,
            orient: Orient::Ll,
            style: 0,
            planes: 8,
            top: 8,
            contributions: &[],
            strict: None,
        },
    );
    assert_eq!(faults, Faults::default());
    assert_eq!(d.coefficient(4, 2), (0, false));
}

/// The contributions of `chunks`, each a count of passes and its bytes, as
/// Tier-2 gives them under `style`: each beginning a codeword segment, or
/// going on with the one before where T.800 Tables D.8 and D.9 have that
/// one go on, and split where a segment ends inside it, its bytes all in
/// its first piece.
fn as_tier2_gives(style: u8, chunks: &[(u32, Vec<u8>)]) -> (Vec<u8>, Vec<Contribution>) {
    let mut data = Vec::new();
    let mut out = Vec::new();
    // The next pass, and the first of the segment it would go on.
    let (mut k, mut first) = (0, 0);
    for (passes, bytes) in chunks {
        let (mut start, mut len) = (data.len(), bytes.len());
        data.extend_from_slice(bytes);
        let mut left = *passes;
        while left > 0 {
            let new_segment = k == 0 || segment_end(style, first) <= k;
            if new_segment {
                first = k;
            }
            let take = left.min(segment_end(style, first) - k);
            out.push(Contribution {
                start,
                len: len as u32,
                passes: take as u16,
                new_segment,
                ..Contribution::default()
            });
            (start, len) = (start + len, 0);
            (k, left) = (k + take, left - take);
        }
    }
    (data, out)
}

proptest::proptest! {
    /// Any bytes, under any code-block style, at any size and depth, in
    /// contributions of any passes as Tier-2 gives them, decode without
    /// panicking or reading outside the data, a block of more bit-planes
    /// than [`MAX_PLANES`] to the planes it decodes.
    #[test]
    fn any_data_decodes_under_every_style(
        style in 0u8..0x40,
        width in 1u32..70,
        height in 1u32..70,
        planes in 1u32..=300,
        orient in 0usize..4,
        chunks in proptest::collection::vec(
            (1u32..12, proptest::collection::vec(proptest::num::u8::ANY, 0..40)),
            0..6,
        ),
    ) {
        let (data, contributions) = as_tier2_gives(style, &chunks);
        let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][orient];
        let mut d = Decoder::default();
        d.decode(&data, &Block { width, height, orient, style, planes, top: planes, contributions: &contributions, strict: None });
        let decoded = planes.min(MAX_PLANES);
        proptest::prop_assert_eq!(d.dropped_planes(), planes - decoded);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let (m, _) = d.coefficient(x, y);
                proptest::prop_assert!(m < 1u64 << (decoded + 1));
            }
        }
    }
}

/// A codeword segment of raw and arithmetic passes, which Tier-2 never
/// gives (see [`Block`]), stops a decoder at its first pass of the other
/// coder, and a debug build refuses it: in the generic decoder, and in both
/// of the specialised decoder's ways that take bypass, a block of groups
/// and a lone sample.
#[test]
#[cfg(debug_assertions)]
fn a_segment_of_raw_and_arithmetic_passes_fails_a_debug_build() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let data = [0x55u8; 64];
    let piece = |start: usize, passes: u16| Contribution {
        start,
        len: 32,
        passes,
        new_segment: true,
        ..Contribution::default()
    };
    // Passes 0 to 11 in one segment, of which 10 and 11 are raw; and the
    // raw pair 10 and 11 with the cleanup 12 after them.
    let arithmetic_first = [piece(0, 12)];
    let raw_first = [piece(0, 10), piece(32, 3)];
    for contributions in [&arithmetic_first[..], &raw_first[..]] {
        for (side, generic) in [(8, true), (8, false), (1, false)] {
            let blk = Block {
                width: side,
                height: side,
                orient: Orient::Ll,
                style: block_style::BYPASS,
                planes: 8,
                top: 8,
                contributions,
                strict: None,
            };
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let mut d = Decoder::default();
                if generic {
                    d.decode_generic(&data, &blk)
                } else {
                    d.decode(&data, &blk)
                }
            }));
            let at = format!("{side}x{side}, generic {generic}, {contributions:?}");
            let message = caught.expect_err(&at).downcast::<String>().unwrap();
            assert!(message.contains("raw and arithmetic"), "{at}: {message}");
        }
    }
}

/// A decoder's buffers, grown block by block, hold no more than
/// [`Room::buffer_bytes`] counts for the largest block, whichever decoder
/// each block went to, and whether or not the end of the data cut its
/// contribution short, which the specialised one copies its magnitudes
/// for.
#[test]
fn buffers_hold_what_the_largest_block_needs() {
    let mut d = Decoder::default();
    for side in [50, 64] {
        for style in [0, block_style::SEGMARK] {
            for cut in [false, true] {
                let contributions = [Contribution {
                    start: 0,
                    len: 3,
                    passes: 4,
                    new_segment: true,
                    cut,
                    ..Contribution::default()
                }];
                let block = Block {
                    width: side,
                    height: side,
                    orient: Orient::Hl,
                    style,
                    planes: 6,
                    top: 6,
                    contributions: &contributions,
                    strict: None,
                };
                d.decode(&[0x12, 0x34, 0x56], &block);
            }
        }
    }
    let mut room = Room::default();
    room.add_shape(64, 64);
    let (held, counted) = (d.buffers_held(), room.buffer_bytes());
    assert!(held <= counted, "held {held}, counted {counted}");
}

/// Blocks of different shapes each grow a buffer of their own: a square
/// block the specialised decoder's, its contribution cut short by the end
/// of the data as [`Room::add_shape`] allows for, and a long thin one the
/// generic one's flags, so that the decoder holds more than either block
/// alone counts, and no more than [`Room`] counts for both.
#[test]
fn buffers_hold_what_blocks_of_every_shape_need() {
    let contributions = [Contribution {
        start: 0,
        len: 3,
        passes: 4,
        new_segment: true,
        cut: true,
        ..Contribution::default()
    }];
    let mut d = Decoder::default();
    let mut room = Room::default();
    let mut largest = 0;
    for (width, height) in [(64, 64), (4, 1024)] {
        let block = Block {
            width,
            height,
            orient: Orient::Hl,
            style: 0,
            planes: 6,
            top: 6,
            contributions: &contributions,
            strict: None,
        };
        d.decode(&[0x12, 0x34, 0x56], &block);
        room.add_shape(width, height);
        let mut alone = Room::default();
        alone.add_shape(width, height);
        largest = largest.max(alone.buffer_bytes());
    }
    let (held, counted) = (d.buffers_held(), room.buffer_bytes());
    assert!(
        held > largest,
        "held {held}, the largest block alone {largest}"
    );
    assert!(held <= counted, "held {held}, counted {counted}");
}

/// Predictable termination needs nothing of a decoder, so a block with
/// that style flag alone goes to the specialised decoder as a block with
/// none does; any other flag sends it to the generic one.
#[test]
fn predictable_termination_takes_the_specialised_decoder() {
    let contributions = [Contribution {
        start: 0,
        len: 3,
        passes: 4,
        new_segment: true,
        ..Contribution::default()
    }];
    let block = |style| Block {
        width: 8,
        height: 8,
        orient: Orient::Hl,
        style,
        planes: 6,
        top: 6,
        contributions: &contributions,
        strict: None,
    };
    let mut d = Decoder::default();
    for (style, fast) in [
        (0, true),
        (block_style::ERTERM, true),
        (block_style::ERTERM | block_style::RESET, false),
        (block_style::SEGMARK, false),
    ] {
        d.decode(&[0x12, 0x34, 0x56], &block(style));
        assert_eq!(d.fast_used(), fast, "style {style:#x}");
    }
    // But a strict decode, which checks the termination, leaves it to the
    // generic decoder, under bypass too.
    let strict = Some(Strict { magb: u32::MAX });
    for (style, fast) in [
        (0, true),
        (block_style::BYPASS, true),
        (block_style::ERTERM, false),
        (block_style::ERTERM | block_style::BYPASS, false),
    ] {
        d.decode(
            &[0x12, 0x34, 0x56],
            &Block {
                strict,
                ..block(style)
            },
        );
        assert_eq!(d.fast_used(), fast, "strict, style {style:#x}");
    }
}

/// Codes `blocks` blocks with the reference encoder ([`reference`]), each
/// of a size `size` gives, a style `style` gives, any orientation and up to
/// `planes` bit-planes, usually of every pass and otherwise of fewer, as an
/// encoder that stops early codes; and decodes each, through the decoder
/// that takes it and through the generic one, after each pass of a block
/// of up to 40 and a sample of a longer one's, its segments split between
/// layers at random. One decoder decodes most blocks, after every other
/// block, and a new one the rest. Every decode gives the coefficients the
/// reference holds after the same passes, and no fault.
fn sweep(
    seed: u64,
    blocks: u32,
    size: impl Fn(&mut Rng) -> (usize, usize),
    planes: u32,
    style: impl Fn(&mut Rng) -> u8,
) {
    let mut rng = Rng(seed);
    let mut shared = Decoder::default();
    let mut failures = Vec::new();
    for block in 0..blocks {
        let (w, h) = size(&mut rng);
        let style = style(&mut rng);
        let orient = rng.pick(&ORIENTS);
        let planes = 1 + rng.below(u64::from(planes)) as u32;
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let total = 3 * planes - 2;
        let passes = if rng.below(3) == 0 {
            1 + rng.below(u64::from(total)) as u32
        } else {
            total
        };
        let coded = reference::encode(&c, style, passes);
        let at = format!(
            "block {block}: {w}x{h} {orient:?}, style {style:#04x}, {planes} planes, {passes} passes"
        );
        for n in reference::cuts(&mut rng, passes) {
            let (data, contributions) = reference::contributions(&coded, n, Some(&mut rng));
            let blk = Block {
                width: w as u32,
                height: h as u32,
                orient,
                style,
                planes,
                top: planes,
                contributions: &contributions,
                strict: None,
            };
            let want = coded.after(n, planes, w * h);
            let mut fresh = Decoder::default();
            let mut failed = false;
            for generic in [false, true] {
                let d = if rng.below(4) == 0 {
                    &mut fresh
                } else {
                    &mut shared
                };
                let faults = if generic {
                    d.decode_generic(&data, &blk)
                } else {
                    d.decode(&data, &blk)
                };
                let name = match (generic, d.fast_used()) {
                    (true, _) => "generic",
                    (false, true) => "routed to the specialised decoder",
                    (false, false) => "routed to the generic decoder",
                };
                let faults = (faults, Faults::default());
                if let Some(e) = reference::differs(d, faults, &c, &want) {
                    failures.push(format!("{at}, cut after {n}, {name}: {e}"));
                    failed = true;
                }
            }
            // A strict decode, which holds a block under predictable
            // termination to its terminations, finds none wrong.
            let strict = Block {
                strict: Some(Strict { magb: u32::MAX }),
                ..blk
            };
            for generic in [false, true] {
                let faults = if generic {
                    shared.decode_generic(&data, &strict)
                } else {
                    shared.decode(&data, &strict)
                };
                let faults = (faults, Faults::default());
                if let Some(e) = reference::differs(&shared, faults, &c, &want) {
                    failures.push(format!(
                        "{at}, cut after {n}, strict, generic {generic}: {e}"
                    ));
                    failed = true;
                }
            }
            if failed {
                break;
            }
        }
        if failures.len() >= 20 {
            break;
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Under predictable termination, a strict decode holds each segment that
/// ends with a termination to the end D.4.2 gives an arithmetic one and
/// D.6 a raw one: one that holds its last pass as Tables D.8 and D.9 end
/// it, or the block's last. Blocks the reference coded under every style
/// with the flag decode strictly with no fault, after every pass. The same
/// blocks coded without it, their arithmetic segments flushed (C.2.9) and
/// their raw ones padded with 0s, decode under it to the same
/// coefficients, with [`Faults::termination`] just where a segment so held
/// differs from the one predictable termination makes, and through a
/// lenient decode, which does not look, with no fault.
#[test]
fn a_segment_ending_otherwise_than_predictable_termination_is_a_fault() {
    let mut rng = Rng(0xD042_D600_0000_0001);
    let mut decoder = Decoder::default();
    let mut failures = Vec::new();
    let mut faulty = 0;
    for style in (0..0x40u8).filter(|s| s & block_style::ERTERM != 0) {
        for _ in 0..12 {
            let (w, h) = (1 + rng.below(12) as usize, 1 + rng.below(12) as usize);
            let planes = 1 + rng.below(12) as u32;
            let orient = rng.pick(&ORIENTS);
            let c = Coefficients::random(&mut rng, w, h, orient, planes);
            let total = 3 * planes - 2;
            let predictable = reference::encode(&c, style, total);
            let flushed = reference::encode(&c, style & !block_style::ERTERM, total);
            let at = format!("{w}x{h} {orient:?}, style {style:#04x}, {planes} planes");
            for n in 0..=total {
                // The segments a cut after `n` passes holds whole, where
                // they end with a termination, and whether any of them
                // differs between the two codings.
                let differs = flushed
                    .segments
                    .iter()
                    .zip(&predictable.segments)
                    .filter(|(s, _)| {
                        let end = s.first + s.passes;
                        end <= n && (end >= segment_end(style, s.first) || end == total)
                    })
                    .any(|(f, p)| f.bytes != p.bytes);
                faulty += u32::from(differs);
                let want = predictable.after(n, planes, w * h);
                for (coded, termination) in [(&predictable, false), (&flushed, differs)] {
                    let (data, contributions) = reference::contributions(coded, n, Some(&mut rng));
                    for strict in [None, Some(Strict { magb: u32::MAX })] {
                        let blk = Block {
                            width: w as u32,
                            height: h as u32,
                            orient,
                            style,
                            planes,
                            top: planes,
                            contributions: &contributions,
                            strict,
                        };
                        let wanted = Faults {
                            termination: termination && strict.is_some(),
                            ..Faults::default()
                        };
                        for generic in [false, true] {
                            let faults = if generic {
                                decoder.decode_generic(&data, &blk)
                            } else {
                                decoder.decode(&data, &blk)
                            };
                            let faults = (faults, wanted);
                            if let Some(e) = reference::differs(&decoder, faults, &c, &want) {
                                failures.push(format!(
                                    "{at}, cut after {n}, termination {termination}, \
                                     strict {}, generic {generic}: {e}",
                                    strict.is_some()
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(faulty > 1000, "{faulty} cuts held a segment that differs");
}

/// Under predictable termination an arithmetic segment is D.4.2's
/// codeword, whose value lies within every interval decoding takes it
/// through. Where its last byte follows 0xFF, a byte of 0x80 to 0x8F in
/// its place, its carry bit set, can decode the same decisions and leave
/// the same registers, the value's excess over the interval's top shifted
/// out of the code register. Blocks the reference coded with predictable
/// termination on every pass, with and without bypass, one such
/// segment's last byte replaced by each of those that keeps the block's
/// coefficients, decode in either decoder to the reference's
/// coefficients: with [`Faults::termination`] where the decode is strict,
/// and with no fault where it is lenient. Few such bytes leave the
/// registers as D.4.2's codeword does: five in these blocks, which the
/// registers left alone would take.
#[test]
fn a_segment_whose_value_passes_its_interval_is_a_fault_of_a_strict_decode() {
    let mut rng = Rng(0xD042_CA44_0000_0001);
    let mut decoder = Decoder::default();
    let mut failures = Vec::new();
    // The segments changed.
    let mut changed = 0;
    for block in 0..8_000 {
        let style = block_style::ERTERM
            | block_style::TERMALL
            | if block % 2 == 0 {
                0
            } else {
                block_style::BYPASS
            };
        let (w, h) = (1 + rng.below(16) as usize, 1 + rng.below(16) as usize);
        let planes = 1 + rng.below(12) as u32;
        let orient = rng.pick(&ORIENTS);
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let total = 3 * planes - 2;
        let coded = reference::encode(&c, style, total);
        let want = coded.after(total, planes, w * h);
        for s in (0..coded.segments.len()).filter(|&s| !coded.segments[s].raw) {
            let bytes = &coded.segments[s].bytes;
            let n = bytes.len();
            if n < 2 || bytes[n - 2] != 0xFF {
                continue;
            }
            for to in (0x80..=0x8F).filter(|&b| b != bytes[n - 1]) {
                let mut other = coded.clone();
                other.segments[s].bytes[n - 1] = to;
                let (data, contributions) = reference::contributions(&other, total, None);
                let at = format!(
                    "block {block}: {w}x{h} {orient:?}, style {style:#04x}, {planes} planes, \
                     segment {s} ending {:02X?}, now {to:#04x}",
                    &bytes[n - 2..]
                );
                let blk = |strict| Block {
                    width: w as u32,
                    height: h as u32,
                    orient,
                    style,
                    planes,
                    top: planes,
                    contributions: &contributions,
                    strict,
                };
                // Kept where a lenient decode gives the reference's
                // coefficients: the same decisions.
                let faults = decoder.decode_generic(&data, &blk(None));
                let wanted = Faults::default();
                if reference::differs(&decoder, (faults, wanted), &c, &want).is_some() {
                    continue;
                }
                for strict in [None, Some(Strict { magb: u32::MAX })] {
                    for generic in [false, true] {
                        let faults = if generic {
                            decoder.decode_generic(&data, &blk(strict))
                        } else {
                            decoder.decode(&data, &blk(strict))
                        };
                        let wanted = Faults {
                            termination: strict.is_some(),
                            ..Faults::default()
                        };
                        if let Some(e) = reference::differs(&decoder, (faults, wanted), &c, &want) {
                            let strict = strict.is_some();
                            failures.push(format!("{at}, strict {strict}, generic {generic}: {e}"));
                        }
                    }
                }
                changed += 1;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(changed >= 300, "{changed} segments changed");
}

/// Any style: Table A.19's six flags, each set or not.
fn any_style(rng: &mut Rng) -> u8 {
    rng.below(64) as u8
}

/// Blocks of up to 16 by 16 samples and 12 bit-planes, under every style,
/// decode to what the reference coded, cut after every pass.
#[test]
fn small_blocks_of_every_style_decode_as_coded() {
    let side = |r: &mut Rng| 1 + r.below(16) as usize;
    sweep(
        0x1234_5678_9ABC_DEF1,
        300,
        |r| (side(r), side(r)),
        12,
        any_style,
    );
}

/// So do blocks of the sizes the specialised decoder takes: up to 64 on a
/// side, one to eight columns or 64 rows often.
#[test]
fn blocks_of_the_specialised_decoders_sizes_decode_as_coded() {
    let side = |r: &mut Rng| match r.below(4) {
        0 => 1 + r.below(8) as usize,
        1 => 64,
        _ => 1 + r.below(64) as usize,
    };
    sweep(
        0x0F0F_1234_5555_AAAA,
        60,
        |r| (side(r), side(r)),
        16,
        any_style,
    );
}

/// And blocks of up to 64 bit-planes, of which the generic decoder decodes
/// the 62 most significant ([`MAX_PLANES`]).
#[test]
fn deep_blocks_decode_as_coded() {
    let side = |r: &mut Rng| 1 + r.below(12) as usize;
    sweep(
        0xDEAD_BEEF_0BAD_F00D,
        40,
        |r| (side(r), side(r)),
        64,
        any_style,
    );
}

/// And long, wide and large blocks, past the specialised decoder's sides.
#[test]
fn long_and_wide_blocks_decode_as_coded() {
    sweep(0x7777_1111_3333_9999, 12, long_or_wide, 10, any_style);
}

/// And blocks of the styles the specialised decoder takes, to its 29
/// bit-planes, often of the widths its passes for narrow blocks take apart.
#[test]
fn blocks_of_the_specialised_decoders_styles_decode_as_coded() {
    sweep(0x5151_A5A5_0123_4567, 100, narrow_or_any, 29, fast_style);
}

fn narrow_or_any(r: &mut Rng) -> (usize, usize) {
    let side = |r: &mut Rng| match r.below(6) {
        0 => r.pick(&[1, 2, 3, 4, 5, 8]),
        1 => 64,
        2 => 1 + r.below(16) as usize,
        _ => 1 + r.below(64) as usize,
    };
    (side(r), side(r))
}

/// The bits the first `n` bytes of a codeword give a decoder's code
/// register: eight a byte, but seven after 0xFF (C.3.4).
fn bits_of(bytes: &[u8], n: usize) -> u64 {
    (0..n)
        .map(|i| if i > 0 && bytes[i - 1] == 0xFF { 7 } else { 8 })
        .sum()
}

/// A last contribution that the end of the data cuts short, anywhere in its
/// bytes ([`Contribution::cut`]), decodes to what the reference coded after
/// the passes before it and, of its own, each pass up to the first whose
/// decisions take into the code register more bits than the bytes before
/// the cut give, as the encoder counted them ([`MqEncoder::taken`]): the
/// passes the whole codeword decodes alike. Both decoders give them, in a
/// strict decode too, which holds the cut segment to no termination.
///
/// Where the bytes before the cut leave a pass before the cut contribution
/// short as well, which a decode reads on regardless as it always has, the
/// cut contribution keeps none of its own passes; where it is of raw
/// passes, it is left out whole.
#[test]
fn a_cut_contribution_decodes_the_passes_its_bytes_decide() {
    let mut rng = Rng(0xC07_B10C_5EED_0001);
    let mut shared = Decoder::default();
    let mut failures = Vec::new();
    let mut checked = [0u32; 4];
    for block in 0..400 {
        let (w, h) = if block % 4 == 0 {
            long_or_wide(&mut rng)
        } else {
            narrow_or_any(&mut rng)
        };
        let style = if block % 2 == 0 {
            fast_style(&mut rng)
        } else {
            any_style(&mut rng)
        };
        let orient = rng.pick(&ORIENTS);
        let planes = 1 + rng.below(16) as u32;
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let passes = 3 * planes - 2;
        let coded = reference::encode(&c, style, passes);
        let at = format!("block {block}: {w}x{h} {orient:?}, style {style:#04x}, {planes} planes");
        for n in reference::cuts(&mut rng, passes)
            .into_iter()
            .filter(|&n| n > 0)
        {
            let (data, mut contributions) = reference::contributions(&coded, n, Some(&mut rng));
            let last = contributions.len() - 1;
            let before: u32 = contributions[..last]
                .iter()
                .map(|c| u32::from(c.passes))
                .sum();
            // The segment the cut contribution lies in, and where its
            // bytes begin.
            let seg = coded
                .segments
                .iter()
                .rfind(|s| s.first < n)
                .expect("a segment of the first pass");
            let from = contributions[..=last]
                .iter()
                .rposition(|c| c.new_segment)
                .expect("a contribution begins each segment");
            let seg_start = contributions[from].start;
            let len = contributions[last].len as usize;
            let mut lens: Vec<usize> = (1..len).collect();
            if lens.len() > 12 {
                lens = (0..12)
                    .map(|_| 1 + rng.below(len as u64 - 1) as usize)
                    .collect();
            }
            for cut in lens {
                contributions[last].len = cut as u32;
                contributions[last].cut = true;
                let held = contributions[last].start + cut - seg_start;
                let bits = bits_of(&seg.bytes, held);
                let exact = |k: u32| coded.taken[k as usize].is_some_and(|t| t <= bits);
                let blk = Block {
                    width: w as u32,
                    height: h as u32,
                    orient,
                    style,
                    planes,
                    top: planes,
                    contributions: &contributions,
                    strict: None,
                };
                let kept = if seg.raw {
                    if last != from {
                        continue;
                    }
                    before
                } else {
                    // A pass before the cut contribution that reads past
                    // the bytes left, as it always has, leaves the cut
                    // contribution none of its own, and a segmentation
                    // symbol it decodes wrong ends the block before it:
                    // the passes a decode keeps of a cut contribution are
                    // each, with every pass before, what the whole
                    // codeword decodes.
                    if (seg.first..before).any(|k| !exact(k)) {
                        let decided = shared.decided_passes(&data, &blk);
                        if decided > before {
                            failures.push(format!(
                                "{at}, {n} passes, the last of {} cut to {cut} of {len} bytes \
                                 after a pass read past them: {decided} passes kept, past {before}",
                                contributions[last].passes
                            ));
                        }
                        checked[3] += 1;
                        continue;
                    }
                    (before..n).find(|&k| !exact(k)).unwrap_or(n)
                };
                let kind = if seg.raw {
                    2
                } else {
                    usize::from(kept > before)
                };
                checked[kind] += 1;
                let want = coded.after(kept, planes, w * h);
                // A strict decode, as of a tile cut short as B.11 allows,
                // holds the cut segment to no termination.
                let strict = Block {
                    strict: Some(Strict { magb: u32::MAX }),
                    ..blk
                };
                for (generic, blk) in [
                    (false, &blk),
                    (true, &blk),
                    (false, &strict),
                    (true, &strict),
                ] {
                    let faults = if generic {
                        shared.decode_generic(&data, blk)
                    } else {
                        shared.decode(&data, blk)
                    };
                    let faults = (faults, Faults::default());
                    if let Some(e) = reference::differs(&shared, faults, &c, &want) {
                        failures.push(format!(
                            "{at}, {n} passes, the last of {} cut to {cut} of {len} bytes, \
                             generic {generic}, strict {}, {kept} passes kept: {e}",
                            contributions[last].passes,
                            blk.strict.is_some()
                        ));
                    }
                }
            }
        }
        if failures.len() >= 20 {
            break;
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Cuts that kept none of their own passes, that kept some, of raw
    // passes, and after a pass that read past them, each found.
    assert!(checked.iter().all(|&n| n > 0), "{checked:?}");
}

/// Table D.9's schedule as the reference reads it, against the two pnj2k
/// keeps: under every style, of a block of every count of passes, each
/// codeword segment the reference makes ends where
/// [`segment_end`](crate::tier2::segment_end) says, which Tier-2 reads
/// segments' lengths by and the encoder ends segments at, and its passes
/// are raw where [`raw_pass`] says, which both decoders take raw passes
/// by. The sweeps above hold the rest of the decoders' schedule, [`pass`],
/// to the reference's, and the encoder's round trip holds its own.
#[test]
fn segments_end_where_table_d9_ends_them() {
    for style in 0..0x40u8 {
        for planes in 1..=8u32 {
            let c = Coefficients {
                width: 1,
                height: 1,
                orient: Orient::Ll,
                planes,
                magnitudes: vec![1 << (planes - 1)],
                negative: vec![false],
            };
            for passes in 1..=3 * planes - 2 {
                let coded = reference::encode(&c, style, passes);
                let mut next = 0;
                for seg in &coded.segments {
                    let at = format!("style {style:#04x}, {passes} passes: {seg:?}");
                    let end = segment_end(style, seg.first).min(passes);
                    assert_eq!((seg.first, seg.first + seg.passes), (next, end), "{at}");
                    let bypass = style & block_style::BYPASS != 0;
                    for k in seg.first..end {
                        assert_eq!(raw_pass(bypass, k), seg.raw, "{at}: pass {k}");
                    }
                    next = end;
                }
                assert_eq!(next, passes, "style {style:#04x}");
            }
        }
    }
}

/// A raw segment's last byte is not 0xFF (T.800 D.6). Blocks the
/// reference coded under bypass, alone, with predictable termination, with
/// termination on every pass or with both, with 0xFF put after one raw
/// segment's bytes, decode after every pass through the decoder that takes
/// them and through the generic one to the reference's coefficients, as
/// without the byte, for which the 0xFF a decoder supplies past a
/// segment's end stands in (D.4.1). The fault is [`Faults::termination`],
/// where the cut leaves the segment its last pass as Table D.9 ends it,
/// and none where it does not.
#[test]
fn a_raw_segment_ending_with_ff_is_a_fault() {
    let (b, e, t) = (
        block_style::BYPASS,
        block_style::ERTERM,
        block_style::TERMALL,
    );
    let mut rng = Rng(0xFF00_D6D6_0000_0001);
    let mut decoder = Decoder::default();
    let mut failures = Vec::new();
    for style in [b, b | e, b | t, b | e | t] {
        for _ in 0..25 {
            let (w, h) = (1 + rng.below(20) as usize, 1 + rng.below(20) as usize);
            // Raw passes begin at the eleventh, in the fourth plane.
            let planes = 5 + rng.below(8) as u32;
            let orient = rng.pick(&ORIENTS);
            let c = Coefficients::random(&mut rng, w, h, orient, planes);
            let passes = 3 * planes - 2;
            let mut coded = reference::encode(&c, style, passes);
            let raw: Vec<usize> = (0..coded.segments.len())
                .filter(|&s| coded.segments[s].raw)
                .collect();
            let s = rng.pick(&raw);
            coded.segments[s].bytes.push(0xFF);
            let end = coded.segments[s].first + coded.segments[s].passes;
            let at =
                format!("{w}x{h} {orient:?}, style {style:#04x}, {planes} planes, segment {s}");
            for n in 0..=passes {
                let (data, contributions) = reference::contributions(&coded, n, Some(&mut rng));
                let blk = Block {
                    width: w as u32,
                    height: h as u32,
                    orient,
                    style,
                    planes,
                    top: planes,
                    contributions: &contributions,
                    strict: None,
                };
                let want = coded.after(n, planes, w * h);
                let wanted = Faults {
                    termination: n >= end,
                    ..Faults::default()
                };
                for generic in [false, true] {
                    let faults = if generic {
                        decoder.decode_generic(&data, &blk)
                    } else {
                        decoder.decode(&data, &blk)
                    };
                    let faults = (faults, wanted);
                    if let Some(e) = reference::differs(&decoder, faults, &c, &want) {
                        failures.push(format!("{at}, cut after {n}, generic {generic}: {e}"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The raw segment `s` of a block coded with its padding from 0 and from
/// 1 (`coded`, in that order), as it ends in the coding `first`: whether
/// its last byte is one the stuffing begins after a last 0xFF, all seven
/// of its bits padding; and the bits of padding in that byte, those in
/// which the two codings differ. Where padding from 1 made the byte of the
/// passes' last bits 0xFF, the codings differ in length: the longer ends
/// with the stuffed byte, the shorter with that byte padded from 0, one
/// bit of padding.
fn raw_padding(coded: &[reference::Coded; 2], s: usize, first: usize) -> (bool, u32) {
    let (bytes, other) = (
        &coded[first].segments[s].bytes,
        &coded[first ^ 1].segments[s].bytes,
    );
    if bytes.len() != other.len() {
        let longer = bytes.len() > other.len();
        return (longer, if longer { 7 } else { 1 });
    }
    let Some((&last, &other_last)) = bytes.last().zip(other.last()) else {
        return (false, 0);
    };
    let after_ff = bytes.len() >= 2 && bytes[bytes.len() - 2] == 0xFF;
    let mask = last ^ other_last;
    (after_ff && mask == 0x7F, mask.count_ones())
}

/// Under predictable termination a raw segment's last byte is padded with
/// bits alternating 0 and 1, and where it is 0xFF, which a last byte must
/// not be, a byte follows that holds the stuffed 0 and seven such bits
/// (T.800 D.6). D.6 says the alternation "should start with a 0", which
/// is not a "shall": blocks the reference coded with bypass and
/// predictable termination, with and without termination on every pass,
/// their raw segments' padding alternating from 1, decode in either
/// decoder to the reference's coefficients with no fault, strict or
/// lenient: among them segments padded within a byte, a byte of 0x55
/// after a last 0xFF of the passes' bits, and a last byte made 0xFF by its
/// one bit of padding and followed by a stuffed one.
#[test]
fn a_raw_segment_padded_from_1_passes_a_strict_decode() {
    let mut rng = Rng(0xD6D6_5555_0000_0001);
    let mut decoder = Decoder::default();
    let mut failures = Vec::new();
    // The segments padded within their last byte, padded after a last
    // 0xFF of the passes' bits, and made to end with 0xFF by the padding.
    let (mut padded, mut stuffed, mut made_ff) = (0, 0, 0);
    for block in 0..20_000 {
        if padded >= 40 && stuffed >= 3 && made_ff >= 3 {
            break;
        }
        let style = block_style::BYPASS
            | block_style::ERTERM
            | if block % 2 == 0 {
                0
            } else {
                block_style::TERMALL
            };
        let (w, h) = (1 + rng.below(16) as usize, 1 + rng.below(16) as usize);
        // Raw passes begin at the eleventh, in the fourth plane.
        let planes = 5 + rng.below(8) as u32;
        let orient = rng.pick(&ORIENTS);
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let total = 3 * planes - 2;
        let coded = [0, 1].map(|first| reference::encode_padded(&c, style, total, first));
        let want = coded[1].after(total, planes, w * h);
        let raw = (0..coded[1].segments.len()).filter(|&s| coded[1].segments[s].raw);
        let (mut this_padded, mut this_stuffed, mut this_made_ff) = (0, 0, 0);
        for s in raw {
            let bytes = &coded[1].segments[s].bytes;
            assert_ne!(bytes.last(), Some(&0xFF), "{bytes:02X?}");
            match raw_padding(&coded, s, 1) {
                (true, _) if bytes.len() > coded[0].segments[s].bytes.len() => this_made_ff += 1,
                (true, _) => this_stuffed += 1,
                (false, 0) => {}
                (false, _) => this_padded += 1,
            }
        }
        if this_padded + this_stuffed + this_made_ff == 0 {
            continue;
        }
        let (data, contributions) = reference::contributions(&coded[1], total, None);
        let at = format!("block {block}: {w}x{h} {orient:?}, style {style:#04x}, {planes} planes");
        for strict in [None, Some(Strict { magb: u32::MAX })] {
            let blk = Block {
                width: w as u32,
                height: h as u32,
                orient,
                style,
                planes,
                top: planes,
                contributions: &contributions,
                strict,
            };
            for generic in [false, true] {
                let faults = if generic {
                    decoder.decode_generic(&data, &blk)
                } else {
                    decoder.decode(&data, &blk)
                };
                let wanted = Faults::default();
                if let Some(e) = reference::differs(&decoder, (faults, wanted), &c, &want) {
                    let strict = strict.is_some();
                    failures.push(format!("{at}, strict {strict}, generic {generic}: {e}"));
                }
            }
        }
        padded += this_padded;
        stuffed += this_stuffed;
        made_ff += this_made_ff;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        padded >= 40 && stuffed >= 3 && made_ff >= 3,
        "{padded} padded, {stuffed} stuffed, {made_ff} made 0xFF"
    );
}

/// Under predictable termination a raw segment ends as D.6 has it end:
/// the bits of its last byte past those its passes read alternate, from 0
/// or from 1, and where that byte is 0xFF, a byte follows that holds the
/// stuffed 0 and seven bits alternating. Blocks the reference coded with
/// bypass and predictable termination, whose arithmetic segments end
/// predictably, their padding alternating from 0 or from 1, with the last
/// bit of one raw segment flipped where two bits or more of its last byte
/// are padding, so that they no longer alternate, the byte after a last
/// 0xFF among them, decode in either decoder to the reference's
/// coefficients: with [`Faults::termination`] where the decode is strict,
/// and with no fault where it is lenient.
#[test]
fn a_raw_segment_padded_otherwise_than_d6_is_a_fault_of_a_strict_decode() {
    let style = block_style::BYPASS | block_style::ERTERM;
    let mut rng = Rng(0xD6D6_2A2A_0000_0001);
    let mut decoder = Decoder::default();
    let mut failures = Vec::new();
    // The segments changed within their last byte of the passes' bits,
    // and in the byte after a last 0xFF, of each coding.
    let (mut padded, mut stuffed) = ([0; 2], [0; 2]);
    for _ in 0..20_000 {
        if padded.iter().all(|&n| n >= 20) && stuffed.iter().all(|&n| n >= 3) {
            break;
        }
        let (w, h) = (1 + rng.below(16) as usize, 1 + rng.below(16) as usize);
        // Raw passes begin at the eleventh, in the fourth plane.
        let planes = 5 + rng.below(8) as u32;
        let orient = rng.pick(&ORIENTS);
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let total = 3 * planes - 2;
        let coded = [0, 1].map(|first| reference::encode_padded(&c, style, total, first));
        let want = coded[0].after(total, planes, w * h);
        for first in [0, 1] {
            for s in (0..coded[first].segments.len()).filter(|&s| coded[first].segments[s].raw) {
                let (stuffing, bits) = raw_padding(&coded, s, first);
                let last = coded[first].segments[s].bytes.last().copied();
                // Flipped to 0xFF, it would end with 0xFF, a fault of its own.
                if bits < 2 || last == Some(0xFE) || !stuffing && padded[first] >= 20 {
                    continue;
                }
                let mut changed = coded[first].clone();
                let last = changed.segments[s].bytes.last_mut().unwrap();
                let from = *last;
                *last ^= 1;
                let to = *last;
                let (data, contributions) = reference::contributions(&changed, total, None);
                let at = format!(
                    "{w}x{h} {orient:?}, {planes} planes, padded from {first}, \
                     segment {s} ending {from:#04x}, now {to:#04x}"
                );
                for strict in [None, Some(Strict { magb: u32::MAX })] {
                    let blk = Block {
                        width: w as u32,
                        height: h as u32,
                        orient,
                        style,
                        planes,
                        top: planes,
                        contributions: &contributions,
                        strict,
                    };
                    for generic in [false, true] {
                        let faults = if generic {
                            decoder.decode_generic(&data, &blk)
                        } else {
                            decoder.decode(&data, &blk)
                        };
                        let wanted = Faults {
                            termination: strict.is_some(),
                            ..Faults::default()
                        };
                        if let Some(e) = reference::differs(&decoder, (faults, wanted), &c, &want) {
                            let strict = strict.is_some();
                            failures.push(format!("{at}, strict {strict}, generic {generic}: {e}"));
                        }
                    }
                }
                if stuffing {
                    stuffed[first] += 1;
                } else {
                    padded[first] += 1;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        padded.iter().all(|&n| n >= 20) && stuffed.iter().all(|&n| n >= 3),
        "{padded:?} padded, {stuffed:?} stuffed"
    );
}

/// No codeword segment the reference writes ends with 0xFF, under any
/// style: not an arithmetic one, flushed (C.2.9) or terminated predictably
/// (D.4.2), nor a raw one (D.6), whose padding alternates from 0 under
/// predictable termination.
#[test]
fn no_segment_of_the_references_ends_with_ff() {
    let mut rng = Rng(0x00FF_00FF_1234_4321);
    for _ in 0..200 {
        let style = any_style(&mut rng);
        let planes = 1 + rng.below(16) as u32;
        let (w, h) = (1 + rng.below(9) as usize, 1 + rng.below(9) as usize);
        let orient = rng.pick(&ORIENTS);
        let c = Coefficients::random(&mut rng, w, h, orient, planes);
        let coded = reference::encode(&c, style, 3 * planes - 2);
        for seg in &coded.segments {
            assert_ne!(seg.bytes.last(), Some(&0xFF), "style {style:#04x}: {seg:?}");
        }
    }
}

fn long_or_wide(r: &mut Rng) -> (usize, usize) {
    match r.below(6) {
        0 => (1024, 4),
        1 => (4, 1024),
        2 => (128, 32),
        3 => (32, 128),
        4 => (1 + r.below(256) as usize, 1 + r.below(16) as usize),
        _ => (1 + r.below(16) as usize, 1 + r.below(256) as usize),
    }
}

/// The sweeps above at length: some 11,000 blocks. Minutes in a debug
/// build; under a minute in release.
#[test]
#[ignore = "a long sweep: run in release with --run-ignored all"]
fn every_style_and_shape_decodes_as_coded_at_length() {
    let side = |r: &mut Rng| 1 + r.below(16) as usize;
    sweep(1, 3000, |r| (side(r), side(r)), 12, any_style);
    let side = |r: &mut Rng| match r.below(4) {
        0 => 1 + r.below(8) as usize,
        1 => 64,
        _ => 1 + r.below(64) as usize,
    };
    sweep(2, 1500, |r| (side(r), side(r)), 16, any_style);
    let side = |r: &mut Rng| 1 + r.below(12) as usize;
    sweep(3, 600, |r| (side(r), side(r)), 64, any_style);
    sweep(4, 200, long_or_wide, 10, any_style);
    sweep(5, 6000, narrow_or_any, 29, fast_style);
}

/// A style the specialised decoder takes: none, predictable termination,
/// selective arithmetic coding bypass, or both.
fn fast_style(rng: &mut Rng) -> u8 {
    let (b, e) = (block_style::BYPASS, block_style::ERTERM);
    rng.pick(&[0, e, b, b | e])
}

/// The specialised decoder's passes run at AVX2 on a machine with as much
/// or more, and at the machine's own level on one with less.
#[test]
fn the_passes_run_at_avx2_at_most() {
    use fearless_simd::Level;
    let best = Level::new();
    let level = passes_level(best);
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    assert_eq!(format!("{level:?}"), format!("{best:?}"));
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        assert_eq!(
            matches!(level, Level::Avx2(_)),
            best.as_avx2().is_some(),
            "from {best:?} to {level:?}"
        );
        if let Some(sse) = best.as_sse4_2() {
            let lower = passes_level(Level::Sse4_2(sse));
            assert!(matches!(lower, Level::Sse4_2(_)), "to {lower:?}");
        }
    }
    let baseline = passes_level(Level::baseline());
    assert_eq!(format!("{baseline:?}"), format!("{:?}", Level::baseline()));
    // A decoder keeps the machine's best level, and its passes are taken
    // to theirs as each block is decoded: a refinement pass's list is made
    // at the machine's own.
    assert_eq!(
        format!("{:?}", Decoder::new(best).level),
        format!("{best:?}")
    );
}
