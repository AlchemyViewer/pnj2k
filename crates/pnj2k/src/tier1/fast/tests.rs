use super::*;
use crate::tier1::mq::encoder::MqEncoder;
use crate::tier1::mq::{self, Context};
use crate::tier1::{Block as GenericBlock, Decoder, holds_marker};
use crate::tile::Contribution;
use proptest::prelude::*;

fn with_sentinel(mut v: Vec<u8>) -> Vec<u8> {
    v.extend_from_slice(&[0xFF, 0xFF]);
    v
}

/// A context state as the generic decoder holds it, in this decoder's form.
fn packed(c: Context) -> u8 {
    c.state << 1 | c.mps
}

proptest! {
    /// The common-path decoder decides as the reference decoder does, on any
    /// bytes and any sequence of contexts.
    #[test]
    fn mq_matches_the_reference(
        bytes in proptest::collection::vec(any::<u8>(), 0..300),
        contexts in proptest::collection::vec(0usize..19, 1..4000),
    ) {
        let data = with_sentinel(bytes);
        let mut reference = mq::Mq::new(&data);
        let (mut fast, mut d) = Mq::new(&data);
        let mut rc = super::super::INITIAL;
        let mut fc = INITIAL;
        for &k in &contexts {
            let want = reference.decode(&mut rc[k]);
            let got = fast.decode(&mut d, &mut fc[k]);
            prop_assert_eq!(got, want);
            prop_assert_eq!(fc[k], packed(rc[k]));
        }
    }

    /// And on what the encoder writes, where most decisions are the
    /// probable ones.
    #[test]
    fn mq_decodes_what_the_encoder_wrote(
        symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.1)), 0..5000)
    ) {
        let init = [Context::new(0), Context::new(3), Context::new(46), Context::new(4)];
        let mut enc = MqEncoder::new();
        let mut cx = init;
        for &(k, d) in &symbols {
            enc.encode(&mut cx[k], u32::from(d));
        }
        let data = with_sentinel(enc.finish());
        let (mut dec, mut reg) = Mq::new(&data);
        let mut cx = init.map(packed);
        for &(k, d) in &symbols {
            prop_assert_eq!(dec.decode(&mut reg, &mut cx[k]), u32::from(d));
        }
    }

    /// A block decodes to what the generic decoder gives, whatever the
    /// bytes, size, depth, orientation and pass count.
    #[test]
    fn blocks_match_the_generic_decoder(
        width in 1u32..=64,
        height in 1u32..=64,
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        bytes in proptest::collection::vec(any::<u8>(), 0..600),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }

    /// Mostly zero bytes give long runs of insignificant samples, which take
    /// the run-length mode.
    #[test]
    fn sparse_blocks_match_the_generic_decoder(
        width in 1u32..=64,
        height in 1u32..=64,
        planes in 1u32..=16,
        orient in 0usize..4,
        passes in 0u32..48,
        bytes in proptest::collection::vec(prop_oneof![9 => Just(0u8), 1 => any::<u8>()], 0..400),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }

    #[test]
    fn marker_search_finds_what_a_pairwise_scan_finds(
        bytes in proptest::collection::vec(prop_oneof![1 => Just(0xFFu8), 1 => any::<u8>()], 0..100)
    ) {
        let want = bytes.windows(2).any(|p| p[0] == 0xFF && p[1] > 0x8F);
        prop_assert_eq!(holds_marker(&bytes), want);
    }
}

fn check_block(
    width: u32,
    height: u32,
    planes: u32,
    orient: usize,
    passes: u32,
    bytes: &[u8],
) -> Result<(), TestCaseError> {
    let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][orient];
    let contributions = [Contribution {
        len: bytes.len() as u32,
        passes: passes as u16,
        new_segment: true,
        ..Contribution::default()
    }];
    let blk = GenericBlock {
        width,
        height,
        orient,
        style: 0,
        planes,
        contributions: &contributions,
    };
    let mut generic = Decoder::default();
    let want = generic.decode_generic(bytes, &blk);
    let mut fast = Decoder::default();
    prop_assert!(Decoder::fits_fast(&blk));
    let got = fast.decode(bytes, &blk);
    prop_assert_eq!(got, want);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let (m, neg) = generic.coefficient(x, y);
            prop_assert_eq!(fast.coefficient(x, y), (m, neg && m != 0), "({}, {})", x, y);
        }
    }
    Ok(())
}

#[test]
fn a_decoder_reused_on_a_smaller_block_starts_clean() {
    let bytes: Vec<u8> = (0..400u32).map(|i| (i * 37 % 251) as u8).collect();
    let mut fast = Decoder::default();
    let big = [Contribution {
        len: bytes.len() as u32,
        passes: 40,
        new_segment: true,
        ..Contribution::default()
    }];
    let blk = |width, height, contributions| GenericBlock {
        width,
        height,
        orient: Orient::Hh,
        style: 0,
        planes: 14,
        contributions,
    };
    fast.decode(&bytes, &blk(64, 64, &big));
    let none: [Contribution; 0] = [];
    fast.decode(&bytes, &blk(13, 7, &none));
    for y in 0..7 {
        for x in 0..13 {
            assert_eq!(fast.coefficient(x, y), (0, false));
        }
    }
}
