use super::*;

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
            contributions: &[],
        },
    );
    assert_eq!(faults, Faults::default());
    assert_eq!(d.coefficient(4, 2), (0, false));
}

proptest::proptest! {
    /// Any bytes, under any code-block style, at any size and depth, decode
    /// without panicking or reading outside the data, a block of more
    /// bit-planes than [`MAX_PLANES`] to the planes it decodes.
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
        let mut data = Vec::new();
        let mut contributions = Vec::new();
        for (passes, bytes) in chunks {
            let start = data.len();
            data.extend_from_slice(&bytes);
            contributions.push(Contribution {
                start,
                len: bytes.len() as u32,
                passes: passes as u16,
                new_segment: true,
                ..Contribution::default()
            });
        }
        let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][orient];
        let mut d = Decoder::default();
        d.decode(&data, &Block { width, height, orient, style, planes, contributions: &contributions });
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

/// A decoder's buffers, grown block by block, hold no more than
/// [`Room::buffer_bytes`] counts for the largest block, whichever decoder
/// each block went to.
#[test]
fn buffers_hold_what_the_largest_block_needs() {
    let contributions = [Contribution {
        start: 0,
        len: 3,
        passes: 4,
        new_segment: true,
        ..Contribution::default()
    }];
    let mut d = Decoder::default();
    for side in [50, 64] {
        for style in [0, block_style::SEGMARK] {
            let block = Block {
                width: side,
                height: side,
                orient: Orient::Hl,
                style,
                planes: 6,
                contributions: &contributions,
            };
            d.decode(&[0x12, 0x34, 0x56], &block);
        }
    }
    let mut room = Room::default();
    room.add_shape(64, 64);
    let (held, counted) = (d.buffers_held(), room.buffer_bytes());
    assert!(held <= counted, "held {held}, counted {counted}");
}

/// Blocks of different shapes each grow a buffer of their own: a square
/// block the specialised decoder's, a long thin one the generic one's
/// flags, so that the decoder holds more than either block alone counts,
/// and no more than [`Room`] counts for both.
#[test]
fn buffers_hold_what_blocks_of_every_shape_need() {
    let contributions = [Contribution {
        start: 0,
        len: 3,
        passes: 4,
        new_segment: true,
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
            contributions: &contributions,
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
        contributions: &contributions,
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
}
