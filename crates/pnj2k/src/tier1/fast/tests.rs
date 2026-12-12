use super::*;
use crate::codestream::block_style;
use crate::tier1::mq::encoder::MqEncoder;
use crate::tier1::mq::{self, Context, spec};
use crate::tier1::{Block as GenericBlock, Decoder};
use crate::tier2::segment_end;
use crate::tile::Contribution;
use proptest::prelude::*;

/// Every instruction set level the host can run, best first: between
/// them they take a refinement pass from a list made by a compress, from
/// one made by a table, and a group at a time.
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

fn with_sentinel(mut v: Vec<u8>) -> Vec<u8> {
    v.extend_from_slice(&[0xFF, 0xFF]);
    v
}

/// A context state as the generic decoder holds it, in this decoder's form.
fn packed(c: Context) -> u8 {
    c.state << 1 | c.mps
}

/// A context as the generic decoder holds it, as the passes hold it.
fn held(c: Context) -> Cx {
    Cx::of(packed(c))
}

proptest! {
    /// The specialised MQ decoder decides as the reference does, on any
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
        let mut fc = INITIAL_CX;
        for &k in &contexts {
            let want = reference.decode(&mut rc[k]);
            let got = fast.decode(&mut d, &mut fc[k]);
            prop_assert_eq!(got, want);
            prop_assert_eq!(fc[k], held(rc[k]));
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
        let mut cx = init.map(held);
        for &(k, d) in &symbols {
            prop_assert_eq!(dec.decode(&mut reg, &mut cx[k]), u32::from(d));
        }
    }

    /// Decisions taken together leave the registers where taking them in
    /// turn does, each the more probable symbol with its state and the
    /// input as they were; and unless all asked for were taken, the
    /// decision after them is not such a one. Short codewords run out into
    /// 1 bits, which leave states where many are taken.
    #[test]
    fn decisions_taken_together_are_those_taken_in_turn(
        bytes in prop_oneof![
            1 => proptest::collection::vec(any::<u8>(), 0..4),
            3 => proptest::collection::vec(any::<u8>(), 0..300),
        ],
        contexts in proptest::collection::vec(0usize..19, 0..2000),
        n in 0u32..=64,
    ) {
        let data = with_sentinel(bytes);
        let (mut mq, mut d) = Mq::new(&data);
        let mut cx = INITIAL_CX;
        // Any decisions first, for any registers and states.
        for &k in &contexts {
            mq.decode(&mut d, &mut cx[k]);
        }
        for &state in &cx {
            let mut together = d;
            let took = together.skip(state, n);
            prop_assert!(took <= n);
            let mut reg = d;
            for _ in 0..took {
                let (next, plain) = in_turn(&mq, reg, state);
                prop_assert!(plain);
                reg = next;
            }
            prop_assert_eq!((reg.a, reg.c), (together.a, together.c));
            if took < n {
                prop_assert!(!in_turn(&mq, reg, state).1);
            }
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

    /// Blocks of a few groups, whose passes run in place, of one group,
    /// whose refinements of a few samples are taken a sample at a time
    /// rather than from a list, and of one sample, decoded with no maps,
    /// decode to what the generic decoder gives: on bytes that are any,
    /// mostly zero or thick with 0xFF.
    #[test]
    fn small_blocks_match_the_generic_decoder(
        width in 1u32..=16,
        height in 1u32..=16,
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        bytes in proptest::collection::vec(
            prop_oneof![3 => any::<u8>(), 2 => Just(0u8), 1 => Just(0xFFu8)],
            0..200,
        ),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }

    /// Narrow blocks, whose stripes share a map's words ([`Narrow`]),
    /// decode to what the generic decoder gives: of every width to
    /// [`NARROW`], whole words of stripes and part ones, many planes, on
    /// bytes that are any, mostly zero or thick with 0xFF.
    #[test]
    fn narrow_blocks_match_the_generic_decoder(
        width in 1u32..=NARROW as u32,
        height in 1u32..=64,
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        bytes in proptest::collection::vec(
            prop_oneof![3 => any::<u8>(), 2 => Just(0u8), 1 => Just(0xFFu8)],
            0..500,
        ),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }

    /// A block of one sample, decoded with no maps, decodes to what the
    /// generic decoder gives, on bytes that end at markers as often as not.
    #[test]
    fn lone_samples_match_the_generic_decoder(
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        bytes in proptest::collection::vec(prop_oneof![1 => Just(0xFFu8), 4 => any::<u8>()], 0..40),
    ) {
        check_block(1, 1, planes, orient, passes, &bytes)?;
    }

    #[test]
    fn marker_search_finds_what_a_pairwise_scan_finds(
        bytes in proptest::collection::vec(prop_oneof![1 => Just(0xFFu8), 1 => any::<u8>()], 0..100)
    ) {
        let want = bytes.windows(2).any(|p| p[0] == 0xFF && p[1] > 0x8F);
        prop_assert_eq!(holds_marker(&bytes), want);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Blocks of one to four columns, those of one, two and four taking
    /// passes of their own (`column`), decode to what the generic decoder
    /// gives: of any height, orientation and depth, on bytes that are any,
    /// mostly zero or thick with 0xFF, cut at any pass. A column of 64
    /// rows, whose last row is a word's last bit, comes up often.
    #[test]
    fn blocks_of_a_few_columns_match_the_generic_decoder(
        width in 1u32..=column::NARROW as u32,
        height in prop_oneof![3 => 1u32..=64, 1 => Just(64u32)],
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        bytes in proptest::collection::vec(
            prop_oneof![3 => any::<u8>(), 2 => Just(0u8), 1 => Just(0xFFu8)],
            0..400,
        ),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }

    /// And on bytes mostly zero, whose decisions leave most samples
    /// insignificant through many planes: long runs of stripes and columns
    /// with nothing significant around them, in the run-length mode.
    #[test]
    fn sparse_narrow_blocks_match_the_generic_decoder(
        width in 1u32..=column::NARROW as u32,
        height in prop_oneof![3 => 1u32..=64, 1 => Just(64u32)],
        planes in 1u32..=16,
        orient in 0usize..4,
        passes in 0u32..48,
        bytes in proptest::collection::vec(prop_oneof![9 => Just(0u8), 1 => any::<u8>()], 0..300),
    ) {
        check_block(width, height, planes, orient, passes, &bytes)?;
    }
}

/// Each index of Table C.2 with either most probable symbol: Qe, and the
/// next indices with the symbol each leaves, a SWITCH of 1 inverting it.
#[test]
fn the_packed_states_follow_table_c2() {
    for (i, &(qe, nmps, nlps, switch)) in spec::TABLE_C2.iter().enumerate() {
        for mps in 0..2 {
            let e = TABLE[i << 1 | usize::from(mps)];
            assert_eq!(e >> 48, u64::from(qe), "index {i}");
            assert_eq!(e as u8, nmps << 1 | mps, "index {i}");
            assert_eq!((e >> 8) as u8, nlps << 1 | (mps ^ switch), "index {i}");
        }
    }
}

/// A context holds its state and that state's Qe, and what follows a state
/// is the contexts of the states Table C.2 gives it.
#[test]
fn a_context_holds_its_states_qe_and_what_follows_it() {
    for i in 0..94u8 {
        let e = TABLE[usize::from(i)];
        let cx = Cx::of(i);
        assert_eq!(cx.state(), i);
        assert_eq!(cx.0 & QE, e & QE, "state {i}");
        assert_eq!(cx.0 & !QE, u64::from(i), "state {i}");
        assert_eq!(
            NEXT[usize::from(i)],
            [Cx::of(e as u8), Cx::of((e >> 8) as u8)],
            "state {i}"
        );
    }
    assert_eq!(INITIAL_CX, INITIAL.map(Cx::of));
}

/// The typed zero coding contexts the passes read are the table's.
#[test]
fn typed_zero_contexts_are_the_table() {
    for (typed, bytes) in ZERO.iter().zip(&ZC) {
        for (window, (&t, &b)) in typed.iter().zip(bytes).enumerate() {
            assert_eq!(t.index(), usize::from(b), "window {window:#x}");
        }
    }
}

/// Tables J.22 and J.23.
#[test]
fn the_worked_example_decodes_to_its_decisions() {
    for block in &spec::EXAMPLE {
        let data = with_sentinel(block.bytes.to_vec());
        let (mut fast, mut reg) = Mq::new(&data);
        let mut cx = spec::initial().map(held);
        for (i, &(label, bit)) in block.decisions.iter().enumerate() {
            assert_eq!(fast.decode(&mut reg, &mut cx[label]), bit, "decision {i}");
        }
    }
}

/// A marker after the first byte (C.3.4): from index 0 the first decision
/// is the less probable symbol, 1 bits shifted in after it, as the
/// reference decoder's registers show.
#[test]
fn a_decision_at_a_marker_shifts_in_one_bits() {
    let data = with_sentinel(vec![0xFF, 0x90]);
    let (mut fast, mut reg) = Mq::new(&data);
    let mut cx = Cx::of(0);
    assert_eq!(fast.decode(&mut reg, &mut cx), 1);
    assert_eq!(cx, Cx::of(1 << 1 | 1));
    assert_eq!((reg.a >> 48, reg.c >> 48), (0xA7FC, 0xA7FB));
}

/// What one decision in the context `state` leaves of the registers `d`,
/// read from where `mq` has read to, and whether it was the more probable
/// symbol with no renormalisation: Qe taken from both registers, and the
/// context and the input as they were.
fn in_turn(mq: &Mq<'_>, d: Reg, state: Cx) -> (Reg, bool) {
    let mut one = Mq {
        data: mq.data,
        pos: mq.pos,
        marker: mq.marker,
        fed: mq.fed,
    };
    let (mut reg, mut cx) = (d, state);
    let bit = one.decode(&mut reg, &mut cx);
    let qe = TABLE[usize::from(state.state())] & QE;
    let plain = bit == u32::from(state.state() & 1)
        && cx == state
        && (reg.a, reg.c) == (d.a.wrapping_sub(qe), d.c.wrapping_sub(qe))
        && (one.pos, one.marker) == (mq.pos, mq.marker);
    (reg, plain)
}

/// A codeword of 1 bits alone decodes as the more probable symbol for
/// ever. Once the run-length context has learnt that, a stripe's 64
/// columns are taken together, to the registers 64 decisions in turn
/// leave.
#[test]
fn a_stripe_of_probable_decisions_is_taken_together() {
    let data = with_sentinel(Vec::new());
    let (mut mq, mut d) = Mq::new(&data);
    let mut cx = INITIAL_CX;
    let mut together = d;
    let mut learnt = 0;
    while together.skip(cx[CTX_RUN], 64) < 64 {
        assert_eq!(mq.decode(&mut d, &mut cx[CTX_RUN]), 0);
        together = d;
        learnt += 1;
        assert!(learnt < 10_000, "no state took a stripe together");
    }
    let state = cx[CTX_RUN];
    // Asked for any number, it takes every decision that is certain and
    // stops at the first that is not.
    let mut all = d;
    let most = all.skip(state, u32::MAX);
    let (mut reg, mut certain) = (d, 0);
    loop {
        let (next, plain) = in_turn(&mq, reg, state);
        if !plain {
            break;
        }
        reg = next;
        certain += 1;
    }
    assert_eq!(most, certain);
    assert_eq!((all.a, all.c), (reg.a, reg.c));
    for i in 0..64 {
        assert_eq!(mq.decode(&mut d, &mut cx[CTX_RUN]), 0, "decision {i}");
    }
    assert_eq!(cx[CTX_RUN], state);
    assert_eq!((together.a, together.c), (d.a, d.c));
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
        top: planes,
        contributions: &contributions,
        strict: None,
    };
    let mut generic = Decoder::default();
    let want = generic.decode_generic(bytes, &blk);
    prop_assert!(Decoder::fits_fast(&blk));
    for level in levels() {
        let mut fast = Decoder::new(level);
        let got = fast.decode(bytes, &blk);
        prop_assert_eq!(got, want, "{:?}", level);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let (m, neg) = generic.coefficient(x, y);
                let got = fast.coefficient(x, y);
                prop_assert_eq!(got, (m, neg && m != 0), "({}, {}) at {:?}", x, y, level);
            }
        }
    }
    Ok(())
}

/// The rows of a block `h` samples tall that its last stripe has, in each
/// column of a group.
fn last_rows(h: usize) -> u64 {
    match h % 4 {
        0 => 0xF,
        short => 0xF & !(0xF >> short),
    }
}

/// The map word and the bit of the sample in row `r` of column `x` of
/// stripe `s`, in a block whose stripes lie as `narrow` has them.
fn place(narrow: Narrow, s: usize, x: usize, r: usize) -> (usize, u64) {
    if narrow.n == 0 {
        (
            group(s, x - x % GROUP),
            sample((4 * (x % GROUP) + r) as u32),
        )
    } else {
        let per = stripes_per_word(narrow.l);
        let column = ((s % per) << narrow.l) + x;
        (1 + s / per, sample((4 * column + r) as u32))
    }
}

/// What a sample is to a refinement pass in the test of its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refining {
    /// Not significant.
    Not,
    /// Significant, and never refined.
    First,
    /// Significant, and refined in a plane before.
    Later,
    /// Made significant by this plane's significance propagation, which
    /// the pass leaves alone.
    Coded,
}

proptest! {
    /// A refinement pass's list is its samples in the order the pass takes
    /// them, each with its place and its context, whatever the block's
    /// size and however few or many of its samples the pass takes: read
    /// here from the block sample by sample, stripe by stripe and column by
    /// column, a sample's neighbours being the eight around it that lie in
    /// the block.
    #[test]
    fn a_refinement_list_is_the_passs_samples_in_order(
        (w, h, kinds) in (
            prop_oneof![1usize..=64, 1usize..=NARROW],
            1usize..=64,
            0u8..=255,
        ).prop_flat_map(|(w, h, dense)| {
            let kind = (any::<u8>(), 0u8..3).prop_map(move |(v, k)| {
                if v > dense {
                    Refining::Not
                } else {
                    [Refining::First, Refining::Later, Refining::Coded][usize::from(k)]
                }
            });
            (Just(w), Just(h), proptest::collection::vec(kind, w * h))
        }),
    ) {
        let stripes = h.div_ceil(4);
        let narrow = Narrow::of(w, stripes, last_rows(h));
        let kind = |x: i64, y: i64| {
            if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                Refining::Not
            } else {
                kinds[y as usize * w + x as usize]
            }
        };
        let (mut sig, mut coded, mut refined) = ([0u64; MAP], [0u64; MAP], [0u64; MAP]);
        let mut want = Vec::new();
        for s in 0..stripes {
            for x in 0..w {
                for r in 0..4 {
                    let y = 4 * s + r;
                    let (xi, yi) = (x as i64, y as i64);
                    let (k, bit) = place(narrow, s, x, r);
                    let own = kind(xi, yi);
                    if own != Refining::Not {
                        sig[k] |= bit;
                    }
                    if own == Refining::Coded {
                        coded[k] |= bit;
                    }
                    if own == Refining::Later {
                        refined[k] |= bit;
                    }
                    if own != Refining::First && own != Refining::Later {
                        continue;
                    }
                    let near = (-1..=1).any(|dy| {
                        (-1..=1).any(|dx| (dx, dy) != (0, 0) && kind(xi + dx, yi + dy) != Refining::Not)
                    });
                    let context = if own == Refining::Later { 2 } else { u16::from(near) };
                    want.push((y * w + x) as u16 | context << CONTEXT);
                }
            }
        }
        let after: [u64; MAP] = std::array::from_fn(|k| refined[k] | (sig[k] & !coded[k]));
        for (level, small) in levels().into_iter().flat_map(|l| [(l, false), (l, true)]) {
            let mut list = vec![0xFFFFu16; entries(w, h)];
            let mut b = Block {
                words: &mut [],
                mags: &mut [],
                back: &mut [],
                list: &mut list,
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                best: level,
                w,
                stride: w + 2,
                stripes,
                last: 0,
                zc: &ZERO[0],
                mag: 0,
                sig,
                coded,
                refined,
            };
            let listed = if narrow.n != 0 {
                dispatch!(passes_level(level), simd => b.listed_narrow(simd, narrow))
            } else {
                dispatch!(passes_level(level), simd => b.listed(simd, small))
            };
            let Some(listed) = listed else {
                prop_assert!(!lists(passes_level(level)), "no list at {:?}", level);
                continue;
            };
            let n = listed.n;
            prop_assert_eq!(b.refined, after, "the samples refined, at {:?}", level);
            let got: Vec<u16> = list[1..=n].iter().rev().copied().collect();
            prop_assert_eq!(&got, &want, "{} by {} at {:?}", w, h, level);
            prop_assert_eq!(context(list[0]), 14, "the entry read past the last, at {:?}", level);
            let taking = |c: usize| want.iter().filter(|&&e| context(e) == c).count() as u32;
            prop_assert_eq!(
                (listed.near, listed.later),
                (taking(15), taking(16)),
                "the entries in contexts 15 and 16, at {:?}",
                level
            );
        }
    }

    /// The contexts a shuffle and a multiplication give 16 samples are
    /// those the bits of their two maps name, whatever the other bits of
    /// the maps are.
    #[test]
    fn contexts_come_from_the_bits_of_two_maps(near in any::<u64>(), again in any::<u64>()) {
        // A sample refined before is in the second map alone.
        let near = near & !again;
        for level in levels() {
            for q in 0..4 {
                let mut got = [0u16; 16];
                dispatch!(level, simd => {
                    let held = u64x4::from_slice(simd, &[near, again, near, again]).to_bytes();
                    contexts16(simd, held, q).store_slice(&mut got);
                });
                for (lane, &entry) in got.iter().enumerate() {
                    let b = 16 * q + lane;
                    let want = ((again >> b & 1) << 1 | (near >> b & 1)) as u16;
                    prop_assert_eq!(entry, want << CONTEXT, "bit {} at {:?}", b, level);
                }
            }
        }
    }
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
        top: 14,
        contributions,
        strict: None,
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

/// A codeword ending 0xFF 0x80, a byte after 0xFF that is no marker, and
/// two cleanup-led passes that read past it: found by the proptest above.
#[test]
fn a_codeword_ending_ff_80_decodes_as_the_generic_decoder_does() {
    let bytes = [
        60, 151, 171, 19, 185, 42, 235, 103, 156, 127, 66, 209, 10, 178, 126, 167, 56, 99, 239,
        174, 60, 138, 226, 104, 216, 117, 76, 108, 117, 237, 14, 218, 183, 128, 17, 219, 103, 45,
        142, 169, 146, 4, 98, 214, 12, 9, 187, 25, 135, 234, 239, 185, 176, 137, 85, 196, 26, 223,
        82, 90, 149, 49, 189, 24, 36, 158, 122, 65, 32, 38, 51, 219, 174, 208, 232, 47, 174, 255,
        128,
    ];
    check_block(47, 28, 2, 1, 2, &bytes).unwrap();
}

/// A codeword long enough to reach every pass, with no 0xFF to end it at a
/// marker: nine planes of refinement after the first, in the three
/// refinement contexts as they repeat and as they change from one sample to
/// the next, in blocks of whole and of part groups and stripes.
#[test]
fn refinements_whose_contexts_repeat_and_change_match_the_generic_decoder() {
    let mut seed = 0x2545_F491u32;
    let bytes: Vec<u8> = (0..24_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 16) % 255) as u8
        })
        .collect();
    for (width, height) in [
        (64, 64),
        (37, 23),
        (16, 4),
        (1, 9),
        (1, 64),
        (2, 32),
        (3, 61),
        (4, 64),
        (6, 18),
        (8, 64),
    ] {
        for orient in 0..4 {
            check_block(width, height, 10, orient, 28, &bytes).unwrap();
        }
    }
}

/// Two bytes after 0xFF with the stuff bit set, the second read where the
/// first has left the code register at or past the interval: its carry
/// runs through bits that are all ones and out of the register, as the
/// generic decoder's does, and the block decodes as the generic one does.
#[test]
fn a_carry_out_of_the_register_decodes_as_the_generic_decoder_does() {
    let bytes = [0x3E, 0x89, 0xFF, 0x80, 0x00, 0x05, 0xFF, 0x80];
    for passes in 7..=10 {
        check_block(7, 5, 4, 0, passes, &bytes).unwrap();
    }
}

/// Bytes after 0xFF with the stuff bit set, which carries into the 0xFF:
/// the carry joins the code register when BYTEIN reads the byte, once the
/// bits before it have been shifted in, so the decisions before then are
/// decided without it.
#[test]
fn a_carry_into_ff_waits_for_bytein() {
    let data = with_sentinel(vec![
        125, 255, 131, 255, 139, 217, 237, 142, 137, 129, 255, 128,
    ]);
    let contexts = [
        12, 7, 17, 4, 14, 16, 10, 6, 10, 6, 17, 9, 17, 11, 1, 1, 8, 14, 4, 0, 4, 18, 11, 3, 3, 13,
        7, 3, 6, 8, 9, 18, 3, 13, 1, 8, 5, 8, 7, 7, 5, 6, 0, 5, 4, 0, 0, 17, 17, 7, 0, 0, 0, 11, 3,
        1, 6, 12, 3, 3, 6, 3, 0, 3, 3, 14, 14, 14, 1, 3, 12, 2, 3, 3, 6, 11, 3, 3, 3, 12, 3, 3, 4,
        3, 7, 7, 11, 7, 14, 3, 4, 7, 7, 16, 15, 11,
    ];
    let mut reference = mq::Mq::new(&data);
    let (mut fast, mut d) = Mq::new(&data);
    let mut rc = super::super::INITIAL;
    let mut fc = INITIAL_CX;
    for (i, &k) in contexts.iter().enumerate() {
        let want = reference.decode(&mut rc[k]);
        assert_eq!(fast.decode(&mut d, &mut fc[k]), want, "decision {i}");
        assert_eq!(fc[k], held(rc[k]), "decision {i}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    /// And on bytes thick with 0xFF and the bytes after it that carry into
    /// it (0x80 to 0x8F), whose carry joins the code register only when
    /// the bits before it have all been shifted in (C.3.4).
    #[test]
    fn mq_matches_the_reference_on_carries_into_ff(
        bytes in proptest::collection::vec(
            prop_oneof![2 => Just(0xFFu8), 2 => 0x80u8..=0x8F, 1 => any::<u8>()],
            0..80,
        ),
        contexts in proptest::collection::vec(0usize..19, 1..2000),
    ) {
        let data = with_sentinel(bytes);
        let mut reference = mq::Mq::new(&data);
        let (mut fast, mut d) = Mq::new(&data);
        let mut rc = super::super::INITIAL;
        let mut fc = INITIAL_CX;
        for &k in &contexts {
            let want = reference.decode(&mut rc[k]);
            let got = fast.decode(&mut d, &mut fc[k]);
            prop_assert_eq!(got, want);
            prop_assert_eq!(fc[k], held(rc[k]));
        }
    }
}

/// Builds contributions for `passes` bypass-coded passes and their
/// backing data. Takes each codeword from `segments` and splits passes
/// at [`segment_end`] boundaries, as Tier-2 does. Segments named in
/// `split` are divided between two contributions to model two layers.
fn bypass_block(passes: u32, segments: &[Vec<u8>], split: &[bool]) -> (Vec<Contribution>, Vec<u8>) {
    let mut data = Vec::new();
    let mut contributions = Vec::new();
    let mut k = 0;
    for (i, bytes) in segments.iter().enumerate() {
        if k >= passes {
            break;
        }
        let n = (segment_end(block_style::BYPASS, k) - k).min(passes - k);
        let start = data.len();
        data.extend_from_slice(bytes);
        let len = bytes.len();
        let mut piece = |start: usize, len: usize, passes: u32, new_segment: bool| {
            contributions.push(Contribution {
                start,
                len: len as u32,
                passes: passes as u16,
                new_segment,
                ..Contribution::default()
            });
        };
        if split.get(i) == Some(&true) && n >= 2 {
            piece(start, len / 2, n / 2, true);
            piece(start + len / 2, len - len / 2, n - n / 2, false);
        } else {
            piece(start, len, n, true);
        }
        k += n;
    }
    (contributions, data)
}

/// A bypass block decodes in the specialised decoder to what the generic
/// decoder gives: coefficients and faults.
fn check_bypass(
    width: u32,
    height: u32,
    planes: u32,
    orient: usize,
    style: u8,
    contributions: &[Contribution],
    data: &[u8],
) -> Result<(), TestCaseError> {
    let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][orient];
    let blk = GenericBlock {
        width,
        height,
        orient,
        style,
        planes,
        top: planes,
        contributions,
        strict: None,
    };
    let mut generic = Decoder::default();
    let want = generic.decode_generic(data, &blk);
    prop_assert!(Decoder::fits_fast(&blk));
    for level in levels() {
        let mut fast = Decoder::new(level);
        let got = fast.decode(data, &blk);
        prop_assert!(fast.fast_used());
        prop_assert_eq!(got, want, "{:?}", level);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let (m, neg) = generic.coefficient(x, y);
                let got = fast.coefficient(x, y);
                prop_assert_eq!(got, (m, neg && m != 0), "({}, {}) at {:?}", x, y, level);
            }
        }
    }
    Ok(())
}

proptest! {
    /// Blocks coded with selective arithmetic coding bypass, alone or with
    /// predictable termination, decode to what the generic decoder gives,
    /// whatever the bytes of each segment, the size, depth, orientation and
    /// pass count, and however layers split the segments.
    #[test]
    fn bypass_blocks_match_the_generic_decoder(
        width in 1u32..=64,
        height in 1u32..=64,
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        erterm in any::<bool>(),
        passes in 0u32..90,
        segments in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..120), 1..30),
        split in proptest::collection::vec(any::<bool>(), 30),
    ) {
        let (contributions, data) = bypass_block(passes, &segments, &split);
        let style = block_style::BYPASS | if erterm { block_style::ERTERM } else { 0 };
        check_bypass(width, height, planes, orient, style, &contributions, &data)?;
    }

    /// And on segments thick with 0xFF, where raw segments stuff a bit after
    /// each and a marker ends one early.
    #[test]
    fn bypass_blocks_thick_with_ff_match_the_generic_decoder(
        width in 1u32..=64,
        height in 1u32..=64,
        planes in 10u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 10u32..90,
        segments in proptest::collection::vec(
            proptest::collection::vec(prop_oneof![2 => Just(0xFFu8), 1 => 0x80u8..=0x90, 2 => any::<u8>()], 0..60),
            1..30,
        ),
    ) {
        let (contributions, data) = bypass_block(passes, &segments, &[]);
        check_bypass(width, height, planes, orient, block_style::BYPASS, &contributions, &data)?;
    }

    /// And narrow ones, whose stripes share a map's words ([`Narrow`]).
    #[test]
    fn narrow_bypass_blocks_match_the_generic_decoder(
        width in 1u32..=NARROW as u32,
        height in 1u32..=64,
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        segments in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..120), 1..30),
        split in proptest::collection::vec(any::<bool>(), 30),
    ) {
        let (contributions, data) = bypass_block(passes, &segments, &split);
        check_bypass(width, height, planes, orient, block_style::BYPASS, &contributions, &data)?;
    }

    /// A block of one sample coded with bypass, whose raw refinements the
    /// arithmetic ones after them follow in their later context.
    #[test]
    fn lone_bypass_samples_match_the_generic_decoder(
        planes in 1u32..=MAX_PLANES,
        orient in 0usize..4,
        passes in 0u32..90,
        segments in proptest::collection::vec(
            proptest::collection::vec(prop_oneof![1 => Just(0xFFu8), 4 => any::<u8>()], 0..12),
            1..30,
        ),
        split in proptest::collection::vec(any::<bool>(), 30),
    ) {
        let (contributions, data) = bypass_block(passes, &segments, &split);
        check_bypass(1, 1, planes, orient, block_style::BYPASS, &contributions, &data)?;
    }
}

/// Shapes that each of this decoder's ways takes: a sample alone
/// ([`lone`]); one, two and four columns, which without bypass take the
/// column passes ([`column`]); narrow blocks of several stripes
/// ([`Narrow`]); blocks of a few groups, whose passes run in place
/// ([`IN_PLACE`]); and wider ones, a group at a time.
const WAYS: [(usize, usize); 22] = [
    (1, 1),
    (1, 3),
    (1, 4),
    (1, 17),
    (1, 64),
    (2, 1),
    (2, 9),
    (2, 64),
    (4, 2),
    (4, 23),
    (4, 64),
    (3, 9),
    (5, 64),
    (8, 33),
    (6, 5),
    (9, 4),
    (16, 16),
    (13, 7),
    (32, 8),
    (17, 20),
    (37, 23),
    (64, 64),
];

/// Blocks the reference coded ([`reference`]) in each style this decoder
/// takes and of each shape its ways take ([`WAYS`]) decode, at every level
/// the host runs, to the coefficients the reference holds, cut after each
/// pass (some of a large block's), their segments split between layers.
/// Every way searches the segments it begins for a marker alike: with one
/// put after a segment's bytes, each gives the same coefficients, the
/// decoder reading the marker as it reads the 0xFF 0xFF it puts there
/// itself (T.800 D.4.1), and a marker fault, as the generic decoder does.
#[test]
fn every_way_decodes_what_the_reference_coded() {
    use crate::tier1::reference::{self, Coefficients, ORIENTS, Rng};
    let (b, e) = (block_style::BYPASS, block_style::ERTERM);
    let mut rng = Rng(0x7E57_F0A1_1A75_0001);
    let mut decoders: Vec<Decoder> = levels().into_iter().map(Decoder::new).collect();
    let mut failures = Vec::new();
    for (w, h) in WAYS {
        for style in [0, e, b, b | e] {
            // Bypass codes raw passes from the eleventh, the fourth plane.
            let least = if style & b != 0 { 5 } else { 1 };
            let planes = least + rng.below(14 - u64::from(least)) as u32;
            let orient = rng.pick(&ORIENTS);
            let c = Coefficients::random(&mut rng, w, h, orient, planes);
            let passes = 3 * planes - 2;
            let coded = reference::encode(&c, style, passes);
            let cuts = if w * h > 256 {
                let mut v: Vec<u32> = (0..6)
                    .map(|_| rng.below(u64::from(passes)))
                    .map(|n| n as u32 + 1)
                    .collect();
                v.extend([10, 11, 12, passes].into_iter().filter(|&n| n <= passes));
                v
            } else {
                (0..=passes).collect()
            };
            for n in cuts {
                // A marker after the bytes of a segment among the first n
                // passes', as often as not.
                let mut marked = coded.clone();
                let segments = coded.segments.iter().filter(|s| s.first < n).count();
                let marker = segments > 0 && rng.below(2) == 0;
                if marker {
                    let s = rng.below(segments as u64) as usize;
                    // Not 0xFF, which would end a raw segment as
                    // T.800 D.6 forbids.
                    let code = 0x90 + rng.below(0x6F) as u8;
                    marked.segments[s].bytes.extend([0xFF, code]);
                }
                let (data, contributions) = reference::contributions(&marked, n, Some(&mut rng));
                let blk = GenericBlock {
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
                    marker,
                    ..Faults::default()
                };
                for d in &mut decoders {
                    let faults = d.decode(&data, &blk);
                    let at = format!(
                        "{w}x{h} {orient:?}, style {style:#04x}, {planes} planes, cut after {n}, at {:?}",
                        d.level
                    );
                    if !d.fast_used() {
                        failures.push(format!("{at}: not decoded here"));
                    } else if let Some(e) = reference::differs(d, (faults, wanted), &c, &want) {
                        failures.push(format!("{at}: {e}"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A map with the samples `at` of a 64 by 64 block set, each as its column
/// and row in the block.
fn map_of(at: &[(usize, usize)]) -> [u64; MAP] {
    let mut map = [0u64; MAP];
    for &(x, y) in at {
        map[group(y / 4, x)] |= sample((4 * (x % GROUP) + y % 4) as u32);
    }
    map
}

/// A pass takes a word's samples from the top bit, and meets them in its
/// own order: a column before the next, a column's rows from its first.
#[test]
fn a_words_samples_are_met_in_the_order_of_a_pass() {
    for first in 0..64u32 {
        for second in first + 1..64 {
            let word = sample(first) | sample(second);
            assert_eq!(word.leading_zeros(), first);
            assert_eq!((word & !sample(first)).leading_zeros(), second);
        }
    }
}

proptest! {
    /// The samples a significance propagation pass looks at in a group are
    /// those that are significant or beside a significant one, across the
    /// groups and stripes around it.
    #[test]
    fn samples_around_significant_ones_come_from_the_map(
        at in proptest::collection::vec((0usize..64, 0usize..64), 0..40),
    ) {
        let map = map_of(&at);
        for s in 0..16 {
            for x0 in (0..64).step_by(GROUP) {
                let found = around(&map, group(s, x0));
                for p in 0..64 {
                    let (x, y) = (x0 + p / 4, 4 * s + p % 4);
                    let want = at.iter().any(|&(u, v)| u.abs_diff(x) <= 1 && v.abs_diff(y) <= 1);
                    prop_assert_eq!(found & sample(p as u32) != 0, want, "({}, {})", x, y);
                }
            }
        }
    }

    /// A row's sign context comes from its window's own bits as it does
    /// from the neighbours taken one at a time.
    #[test]
    fn the_sign_table_by_window_is_the_sign_table(
        f in any::<u32>(),
        west in any::<u32>(),
        east in any::<u32>(),
        r in 0u32..4,
    ) {
        let row = r as i32;
        let bit = |word: u32, shift: u32| word >> shift & 1;
        // The north, south, west and east neighbours' significance and
        // sign, as `SC` is indexed.
        let index = bit(f, window_shift(row - 1, 0))
            | bit(f, sign_shift(row - 1)) << 1
            | bit(f, window_shift(row + 1, 0)) << 2
            | bit(f, sign_shift(row + 1)) << 3
            | bit(f, window_shift(row, -1)) << 4
            | bit(west, sign_shift(row)) << 5
            | bit(f, window_shift(row, 1)) << 6
            | bit(east, sign_shift(row)) << 7;
        prop_assert_eq!(sign_entry(f, west, east, r), u32::from(SC[index as usize]));
    }
}

/// A sample made significant gives a significant neighbour to the sample
/// below it and to those beside it in the next column, which are the ones
/// around it that a pass comes to after it.
#[test]
fn a_significant_sample_reaches_the_samples_after_it() {
    for r in 0..4i32 {
        let mut want = 0u64;
        for (dx, dy) in [(0, 1), (1, -1), (1, 0), (1, 1)] {
            if (0..4).contains(&(r + dy)) {
                want |= sample((4 * dx + r + dy) as u32);
            }
        }
        assert_eq!(GAINS[r as usize], want, "row {r}");
    }
}

proptest! {
    /// In a narrow block's words ([`Narrow`]), the samples a significance
    /// propagation pass looks at are those that are significant or beside a
    /// significant one, and those a refinement finds a neighbour for are
    /// those beside one, across the stripes and words around them; and the
    /// words hold the block's samples and no others.
    #[test]
    fn samples_around_significant_ones_come_from_the_narrow_maps(
        w in 1usize..=NARROW,
        h in 5usize..=64,
        at in proptest::collection::vec((0usize..NARROW, 0usize..64), 0..40),
    ) {
        let at: Vec<_> = at.into_iter().filter(|&(x, y)| x < w && y < h).collect();
        let stripes = h.div_ceil(4);
        let narrow = Narrow::of(w, stripes, last_rows(h));
        prop_assert!(narrow.n != 0);
        let mut map = [0u64; MAP];
        for &(x, y) in &at {
            let (k, bit) = place(narrow, y / 4, x, y % 4);
            map[k] |= bit;
        }
        let mut inside = 0;
        for y in 0..h {
            for x in 0..w {
                let (k, bit) = place(narrow, y / 4, x, y % 4);
                prop_assert!(narrow.inside(k) & bit != 0, "({}, {}) inside", x, y);
                inside += 1;
                let own = at.contains(&(x, y));
                let near = at
                    .iter()
                    .any(|&(u, v)| (u, v) != (x, y) && u.abs_diff(x) <= 1 && v.abs_diff(y) <= 1);
                prop_assert_eq!(narrow.around(&map, k) & bit != 0, own || near, "({}, {})", x, y);
                prop_assert_eq!(narrow.near(&map, k) & bit != 0, near, "({}, {})", x, y);
            }
        }
        let held: u32 = (1..=narrow.n).map(|k| narrow.inside(k).count_ones()).sum();
        prop_assert_eq!(held, inside);
    }
}

/// In a narrow block's words, a sample made significant gives a significant
/// neighbour to the samples around it that a pass comes to after it in its
/// word: below it, beside it in the next column of its stripe and, from its
/// last row, in the stripe below.
#[test]
fn a_significant_sample_reaches_the_samples_after_it_in_narrow_words() {
    for l in 0..4 {
        let w = 1usize << l;
        let narrow = Narrow::of(w, 16, 0xF);
        let samples =
            (0..16).flat_map(|s| (0..w).flat_map(move |x| (0..4).map(move |r| (s, x, r))));
        for (s, x, r) in samples {
            let (k, bit) = place(narrow, s, x, r);
            let mut want = 0;
            for (dx, dy) in (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))) {
                let (u, v) = (x as i64 + dx, (4 * s + r) as i64 + dy);
                if (dx, dy) == (0, 0) || !(0..w as i64).contains(&u) || !(0..64).contains(&v) {
                    continue;
                }
                let (u, v) = (u as usize, v as usize);
                let (there, at) = place(narrow, v / 4, u, v % 4);
                if (v / 4, u, v % 4) > (s, x, r) && there == k {
                    want |= at;
                }
            }
            assert_eq!(
                narrow.gains(bit.leading_zeros()),
                want,
                "{w} wide: ({x}, {})",
                4 * s + r
            );
        }
    }
}

/// A block of `w` by `h` samples, its coefficients in the plane below
/// `plane`, over the buffers given, with nothing significant.
fn block_over<'b>(
    words: &'b mut [u32],
    mags: &'b mut [u32],
    list: &'b mut [u16],
    (w, h): (usize, usize),
    zc: &'static [Zero; 512],
    plane: u32,
) -> Block<'b> {
    let short = h % 4;
    let rows = if short == 0 {
        0xF
    } else {
        0xF & !(0xF >> short)
    };
    Block {
        words,
        mags,
        back: &mut [],
        list,
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        best: Level::new(),
        w,
        stride: w + 2,
        stripes: h.div_ceil(4),
        last: BOTTOM * rows,
        zc,
        mag: 3 << plane,
        sig: [0; MAP],
        coded: [0; MAP],
        refined: [0; MAP],
    }
}

/// What a pass leaves of the arithmetic decoder: its contexts, its
/// registers, how far it has read and whether it has met a marker.
fn left(mq: &Mq<'_>, d: Reg, cx: [Cx; 19]) -> ([Cx; 19], u64, u64, usize, bool) {
    (cx, d.a, d.c, mq.examined(), mq.marker)
}

proptest! {
    /// A refinement pass taken a run of one context at a time decodes as
    /// one taken an entry at a time: the same decisions in the same
    /// contexts, leaving the same magnitudes, contexts and registers, on
    /// lists whose contexts repeat at length and change often.
    #[test]
    fn a_refinement_by_runs_decodes_as_one_entry_at_a_time(
        bytes in proptest::collection::vec(any::<u8>(), 0..300),
        runs in proptest::collection::vec((0u16..3, prop_oneof![1usize..4, 1usize..300]), 0..40),
        states in proptest::array::uniform3(0u8..94),
        plane in 0u32..MAX_PLANES - 1,
        seed in any::<u32>(),
    ) {
        let data = with_sentinel(bytes);
        let (w, h) = (64, 64);
        let mut list = vec![0u16; entries(w, h)];
        let (mut n, mut place) = (0, seed);
        'fill: for &(context, len) in &runs {
            for _ in 0..len {
                if n == w * h {
                    break 'fill;
                }
                place = place.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                n += 1;
                list[n] = (place >> 20) as u16 & PLACE | context << CONTEXT;
            }
        }
        let mut cx = INITIAL_CX;
        for (c, &state) in cx[14..17].iter_mut().zip(&states) {
            *c = Cx::of(state);
        }
        let mut got = Vec::new();
        for by_runs in [false, true] {
            // Magnitudes no plane's refinements take below zero, though a
            // sample may be listed more than once.
            let mut mags = vec![1u32 << 30; w * h];
            let mut list = list.clone();
            let (mut mq, mut d) = Mq::new(&data);
            let mut cx = cx;
            let mut b = block_over(&mut [], &mut mags, &mut list, (w, h), &ZERO[0], plane);
            if by_runs {
                b.refine_runs(&mut mq, &mut d, &mut cx, plane, n);
            } else {
                b.refine(&mut mq, &mut d, &mut cx, plane, n);
            }
            got.push((mags, left(&mq, d, cx)));
        }
        prop_assert_eq!(&got[0], &got[1]);
    }

    /// A significance propagation pass taken a column at a time decodes as
    /// one taken a sample at a time, group by group: the same decisions in
    /// the same contexts, leaving the same words, magnitudes, maps,
    /// contexts and registers, whatever the block's size, the samples
    /// significant, the words and the bytes.
    #[test]
    fn a_significance_pass_by_columns_decodes_as_one_by_samples(
        w in 1usize..=64,
        h in 1usize..=64,
        dense in 0u64..=256,
        orient in 0usize..3,
        seed in any::<u64>(),
        bytes in proptest::collection::vec(any::<u8>(), 0..300),
    ) {
        let data = with_sentinel(bytes);
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let stride = w + 2;
        let mut start = vec![0u32; words(w, h)];
        for s in 0..h.div_ceil(4) {
            for c in 0..w {
                start[(s + 1) * stride + 1 + c] = next() as u32;
            }
        }
        let mut sig = [0u64; MAP];
        for word in &mut sig {
            for p in 0..64 {
                if next() & 0xFF < dense {
                    *word |= sample(p);
                }
            }
        }
        let mut got = Vec::new();
        for by_columns in [false, true] {
            let (mut words, mut mags) = (start.clone(), vec![0u32; w * h]);
            let (mut mq, mut d) = Mq::new(&data);
            let mut cx = INITIAL_CX;
            let mut counts = Vec::new();
            let mut b = block_over(&mut words, &mut mags, &mut [], (w, h), &ZERO[orient], 7);
            for s in 0..b.stripes {
                for x0 in (0..w).step_by(GROUP) {
                    let k = group(s, x0);
                    b.sig[k] = sig[k] & b.inside(s, x0);
                }
            }
            {
                let mut by = Arithmetic { mq: &mut mq, d: &mut d, cx: &mut cx };
                for s in 0..b.stripes {
                    for x0 in (0..w).step_by(GROUP) {
                        let c = if by_columns {
                            b.spread(&mut by, s, x0)
                        } else {
                            b.significance(&mut by, s, x0)
                        };
                        counts.push((c.coded, c.made));
                    }
                }
            }
            let maps = (b.sig, b.coded);
            got.push((words, mags, maps, counts, left(&mq, d, cx)));
        }
        prop_assert_eq!(&got[0], &got[1]);
    }
}

/// Blocks of one, two and four columns 64 high, the last of whose rows is
/// the last bit of a column's word: zero bytes leave samples significant
/// throughout, so that the second last row's context reads the last row
/// significant (found by the sparse proptest above, as a block of one).
#[test]
fn a_column_64_high_reads_its_last_row() {
    for width in [1, 2, 4] {
        for passes in 1..=5 {
            check_block(width, 64, 3, 0, passes, &[0; 15]).unwrap();
        }
    }
}
