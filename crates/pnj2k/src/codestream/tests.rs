use super::*;

/// A tiny codestream: an 8x8 greyscale image whose packets are all empty,
/// so that it decodes to mid-grey.
fn tiny_codestream() -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    // SIZ: 8x8, one tile, one 8-bit unsigned component.
    b.extend_from_slice(&[0xFF, 0x51, 0, 41, 0, 0]);
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&[0, 1, 7, 1, 1]);
    // COD: LRCP, one layer, one level, 64x64 code-blocks, 5/3.
    b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    // QCD: no quantisation, one guard bit.
    b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3]);
    // One tile-part holding two empty packets.
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 16, 0, 1]);
    b.extend_from_slice(&[0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
    b
}

/// Appends a marker segment with its length.
fn seg(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

fn siz(width: u32, height: u32, tile: u32, components: u16) -> Vec<u8> {
    let mut b = vec![0, 0];
    for v in [width, height, 0, 0, tile, tile, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&components.to_be_bytes());
    for _ in 0..components {
        b.extend_from_slice(&[7, 1, 1]);
    }
    b
}

const COD: [u8; 10] = [0, 0, 0, 1, 0, 1, 4, 4, 0, 1];
const QCD: [u8; 5] = [0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3];

/// A main header for an image of `tiles` x 1 tiles of 8x8.
fn main_header(tiles: u32) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8 * tiles, 8, 8, 1));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    b
}

/// A tile-part of `tile` holding `header` segments and `payload`, with
/// its length set to `psot` or, where that is `None`, to its true length,
/// and no count of its tile's tile-parts (TNsot 0).
fn tile_part(tile: u16, header: &[u8], payload: &[u8], psot: Option<u32>) -> Vec<u8> {
    let len = 12 + header.len() + 2 + payload.len();
    let psot = psot.unwrap_or(len as u32);
    let mut b = vec![0xFF, 0x90, 0, 10];
    b.extend_from_slice(&tile.to_be_bytes());
    b.extend_from_slice(&psot.to_be_bytes());
    b.extend_from_slice(&[0, 0]);
    b.extend_from_slice(header);
    b.extend_from_slice(&[0xFF, 0x93]);
    b.extend_from_slice(payload);
    b
}

/// `tp` as its tile's tile-part `index` (TPsot).
fn part_index(mut tp: Vec<u8>, index: u8) -> Vec<u8> {
    tp[10] = index;
    tp
}

fn eoc(mut b: Vec<u8>) -> Vec<u8> {
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

fn lenient(data: &[u8]) -> Codestream {
    Codestream::parse(data, Mode::Lenient).unwrap()
}

#[test]
fn the_tiny_codestream_parses_cleanly() {
    let cs = lenient(&tiny_codestream());
    assert_eq!(cs.warnings(), []);
    assert_eq!(cs.tile_parts.len(), 1);
    let tp = &cs.tile_parts[0];
    assert_eq!(tp.claimed_end - tp.data_start, 2);
    let info = cs.info();
    assert_eq!(
        (info.width, info.height, info.levels, info.layers),
        (8, 8, 1, 1)
    );
    assert_eq!(probe(&tiny_codestream()).unwrap(), info);
    Codestream::parse(&tiny_codestream(), Mode::Strict).unwrap();
}

#[test]
fn not_a_codestream_and_short_data_differ() {
    assert_eq!(probe(b"GIF89a").unwrap_err(), Error::NotJpeg2000);
    assert_eq!(probe(b"").unwrap_err(), Error::Truncated);
    assert_eq!(probe(&[0xFF]).unwrap_err(), Error::Truncated);
    assert_eq!(probe(&jp2::SIGNATURE[..5]).unwrap_err(), Error::Truncated);
    let s = tiny_codestream();
    for cut in 0..60 {
        assert_eq!(
            Codestream::parse(&s[..cut], Mode::Lenient).unwrap_err(),
            Error::Truncated,
            "cut at {cut}"
        );
    }
}

#[test]
fn every_prefix_past_the_main_header_parses() {
    let s = tiny_codestream();
    // The main header ends where the SOT marker begins.
    let sot = s.len() - 18;
    for cut in [sot, sot + 1] {
        assert_eq!(lenient_err(&s[..cut]), Error::Truncated, "cut at {cut}");
    }
    for cut in sot + 2..s.len() {
        let cs = lenient(&s[..cut]);
        let w = cs.warnings();
        assert!(w.contains(&Warning::Truncated), "cut at {cut}: {w:?}");
        assert!(
            w.iter()
                .all(|w| matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. })),
            "cut at {cut}: {w:?}"
        );
        Codestream::parse(&s[..cut], Mode::Strict).unwrap_err();
    }
}

#[test]
fn ff3x_markers_are_skipped_silently() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    b.extend_from_slice(&[0xFF, 0x30]);
    seg(&mut b, markers::COD, &COD);
    b.extend_from_slice(&[0xFF, 0x3F]);
    seg(&mut b, markers::QCD, &QCD);
    let mut header = vec![0xFF, 0x35];
    seg(&mut header, COM, &[0, 1, b'h', b'i']);
    b.extend(tile_part(0, &header, &[0, 0], None));
    let b = eoc(b);
    let cs = Codestream::parse(&b, Mode::Strict).unwrap();
    assert_eq!(cs.comments()[0].text().as_deref(), Some("hi"));
    assert_eq!(probe(&b).unwrap().width, 8);
}

/// A codestream may hold any number of codes that carry no segment
/// (0xFF30 to 0xFF3F) between main header segments, and a decoder skips
/// them (T.800 A.1.3): a long run after a segment whose body holds bytes
/// that read as a marker, a CRG whose offset reads as SOT here, is no sign
/// that its length is wrong, before a COM or before the QCD the main
/// header must hold.
#[test]
fn any_number_of_ff3x_codes_may_follow_a_main_header_segment() {
    let crg: (u16, &[u8]) = (markers::CRG, &[0xFF, 0x90, 0x7F, 0x2E]);
    let com: (u16, &[u8]) = (COM, &[0, 1, b'h', b'i']);
    for run in [8, 9, 100, 5000] {
        let stream = |after: (u16, &[u8]), last: (u16, &[u8])| {
            let mut b = vec![0xFF, 0x4F];
            seg(&mut b, SIZ, &siz(8, 8, 8, 1));
            seg(&mut b, markers::COD, &COD);
            seg(&mut b, crg.0, crg.1);
            for _ in 0..run {
                b.extend_from_slice(&[0xFF, 0x30]);
            }
            seg(&mut b, after.0, after.1);
            seg(&mut b, last.0, last.1);
            eoc([b, tile_part(0, &[], &[0, 0], None)].concat())
        };
        for b in [
            stream((markers::QCD, &QCD), com),
            stream(com, (markers::QCD, &QCD)),
        ] {
            let cs = strict(&b);
            assert_eq!(cs.registration(), [(0xFF90, 0x7F2E)], "{run}");
            assert_eq!(cs.comments()[0].text().as_deref(), Some("hi"), "{run}");
            assert_eq!(lenient(&b).warnings(), [], "{run}");
            assert_eq!(probe(&b).unwrap().width, 8, "{run}");
        }
    }
}

#[test]
fn a_main_header_length_landing_on_an_ff3x_code_in_packet_data_is_bad() {
    // A comment of eight bytes whose length counts 256 more, landing in
    // the packet data on 0xFF3B followed by no marker, as a texture's
    // damaged COM did.
    let mut b = main_header(1);
    let com = b.len();
    b.extend_from_slice(&[0xFF, 0x64, 0x01, 0x06, 0, 1, b'h', b'i']);
    let mut payload = vec![0u8; 300];
    let at = com + 2 + 0x106 - (com + 8 + 14);
    payload[at..at + 4].copy_from_slice(&[0xFF, 0x3B, 0x0C, 0x97]);
    let b = eoc([b, tile_part(0, &[], &payload, None)].concat());
    let cs = lenient(&b);
    assert!(
        matches!(cs.warnings(), [Warning::BadSegmentLength { code: COM, offset }] if *offset == com),
        "{:?}",
        cs.warnings()
    );
    assert_eq!(cs.tile_parts.len(), 1);
    let tp = &cs.tile_parts[0];
    assert_eq!(tp.claimed_end - tp.data_start, payload.len());
}

#[test]
fn unknown_segments_are_skipped_by_length_where_it_lands() {
    let mut b = main_header(1);
    seg(&mut b, 0xFF67, &[1, 2, 3, 4, 5]);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    let cs = lenient(&b);
    let Warning::UnknownMarker {
        code, defined_by, ..
    } = cs.warnings()[0]
    else {
        panic!("{:?}", cs.warnings());
    };
    assert_eq!((code, defined_by), (0xFF67, Some("Part 11")));
    assert_eq!(cs.tile_parts.len(), 1);
    assert!(matches!(
        Codestream::parse(&b, Mode::Strict),
        Err(Error::Strict(Warning::UnknownMarker { code: 0xFF67, .. }))
    ));
}

#[test]
fn an_unknown_segment_with_a_wrong_length_is_searched_past() {
    let mut b = main_header(1);
    // Claims 0x40 bytes but holds 3; the next marker is a comment's.
    b.extend_from_slice(&[0xFF, 0x80, 0x00, 0x40, 9, 9, 9]);
    seg(&mut b, COM, &[0, 1, b'h', b'i']);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    let cs = lenient(&b);
    assert_eq!(cs.warnings().len(), 1);
    assert_eq!(cs.tile_parts.len(), 1);
}

#[test]
fn a_length_past_the_data_reads_to_the_end() {
    let b = [main_header(1), tile_part(0, &[], &[1, 2, 3, 4], Some(1000))].concat();
    let cs = lenient(&b);
    assert!(cs.warnings().contains(&Warning::LengthPastEnd {
        offset: main_header(1).len()
    }));
    assert!(cs.warnings().contains(&Warning::Truncated));
    let tp = &cs.tile_parts[0];
    assert_eq!(
        (tp.data_start, tp.claimed_end),
        (b.len() - 4, main_header(1).len() + 1000)
    );
}

#[test]
fn a_length_that_misses_the_next_marker_is_searched_past() {
    let first = tile_part(0, &[], &[1, 2, 3, 4, 5, 6], Some(17));
    let second = tile_part(1, &[], &[7, 8], None);
    let b = eoc([main_header(2), first, second].concat());
    let cs = lenient(&b);
    assert_eq!(cs.tile_parts.len(), 2);
    assert_eq!(
        cs.tile_parts[0].claimed_end - cs.tile_parts[0].data_start,
        6
    );
    assert_eq!(cs.tiles[1].as_ref().unwrap().parts, [1]);
    assert!(matches!(cs.warnings(), [Warning::LengthMismatch { .. }]));
}

/// A length that lands on a later SOT or EOC marker but spans another
/// tile-part's SOT, which packet data cannot hold, ends the tile-part at
/// that SOT: the tile-parts it spans are read, not taken for its packet
/// data.
#[test]
fn a_length_spanning_tile_parts_ends_at_the_first_sot() {
    let at = main_header(3).len();
    let first = tile_part(0, &[], &[1, 2, 3, 4], None);
    let second = tile_part(1, &[], &[5, 6], None);
    let third = tile_part(2, &[], &[7], None);
    // Landing on the third tile-part's SOT, on EOC, and on the end of data
    // that holds no EOC.
    let over_second = first.len() + second.len();
    let over_both = over_second + third.len();
    for (psot, with_eoc) in [(over_second, true), (over_both, true), (over_both, false)] {
        let mut first = first.clone();
        first[6..10].copy_from_slice(&(psot as u32).to_be_bytes());
        let mut b = [main_header(3), first, second.clone(), third.clone()].concat();
        if with_eoc {
            b = eoc(b);
        }
        let cs = lenient(&b);
        let mismatch = Warning::LengthMismatch { offset: at };
        let mut want = vec![mismatch.clone()];
        if !with_eoc {
            want.push(Warning::Truncated);
        }
        assert_eq!(cs.warnings(), want, "{psot}");
        assert_eq!(cs.tile_parts.len(), 3, "{psot}");
        assert_eq!(
            cs.tile_parts[0].claimed_end - cs.tile_parts[0].data_start,
            4
        );
        for t in 0..3 {
            assert_eq!(cs.tiles[t].as_ref().unwrap().parts, [t as u32]);
        }
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(mismatch)
        );
    }
    // Spanning EOC, landing on the end of the data after it, in an image of
    // the one tile.
    let mut first = first.clone();
    let psot = first.len() + 2 + 4;
    first[6..10].copy_from_slice(&(psot as u32).to_be_bytes());
    let mut b = eoc([main_header(1), first].concat());
    b.extend_from_slice(b"heap");
    assert_eq!(
        lenient(&b).warnings(),
        [
            Warning::LengthMismatch {
                offset: main_header(1).len()
            },
            Warning::TrailingData {
                offset: b.len() - 4
            }
        ]
    );
}

/// In an image of one tile, a length that spans the tile's own tile-parts
/// ends the tile-part at the first SOT in it too: the tile-part it lands
/// on is not the next by its index, or its EOC comes before the tile's
/// count of tile-parts is met. Only where the index and count say no
/// tile-part is missing, which a spanned one makes wrong as well, does
/// lenient mode take the length unsearched; strict mode searches it and
/// fails.
#[test]
fn a_length_spanning_a_tiles_own_tile_parts_ends_at_the_first_sot() {
    let at = main_header(1).len();
    let part = |index: u8, count: u8, psot: Option<u32>| {
        let mut tp = part_index(tile_part(0, &[], &[1, 2, 3], psot), index);
        tp[11] = count;
        tp
    };
    let len = part(0, 0, None).len() as u32;
    // Three tile-parts counted or not, the first's length landing on the
    // third's SOT or on EOC.
    for (count, over) in [(0, 2), (3, 2), (0, 3), (3, 3)] {
        let parts = [
            part(0, count, Some(over * len)),
            part(1, count, None),
            part(2, count, None),
        ];
        let b = eoc([main_header(1), parts.concat()].concat());
        let cs = lenient(&b);
        assert_eq!(
            cs.warnings(),
            [Warning::LengthMismatch { offset: at }],
            "{count} {over}"
        );
        assert_eq!(cs.tiles[0].as_ref().unwrap().parts, [0, 1, 2]);
        Codestream::parse(&b, Mode::Strict).unwrap_err();
    }
    // Two tile-parts each counting one, the first's length landing on EOC:
    // the count is as wrong as the length.
    let b = eoc([main_header(1), part(0, 1, Some(2 * len)), part(1, 1, None)].concat());
    let cs = lenient(&b);
    assert_eq!(cs.warnings(), []);
    assert_eq!(cs.tiles[0].as_ref().unwrap().parts, [0]);
    assert_eq!(
        Codestream::parse(&b, Mode::Strict).unwrap_err(),
        Error::Strict(Warning::LengthMismatch { offset: at })
    );
    // Tile-parts that follow on are taken as they are, in either mode.
    let b = eoc([main_header(1), part(0, 2, None), part(1, 2, None)].concat());
    assert_eq!(strict(&b).tiles[0].as_ref().unwrap().parts, [0, 1]);
}

/// In an image of several tiles, lenient mode takes a tile-part's length
/// unsearched where every tile has a tile-part after it in the order of
/// their indices, or as many as it counts: a tile-part hidden in it would
/// make one of their indices or counts wrong. Packet data that holds an
/// SOT marker, which it cannot, shows which tile-parts are searched: that
/// one ends there. Strict mode searches every tile-part, and a length
/// that spans another tile's tile-part is still found.
#[test]
fn tile_parts_of_several_tiles_that_follow_on_are_taken_unsearched() {
    let stray = [1, 0xFF, 0x90, 2];
    let plain = [1, 2, 3, 4];
    let len = tile_part(0, &[], &plain, None).len();
    let offset = |i: usize| main_header(3).len() + i * len;
    // Three tiles of two tile-parts each, the tiles in turn, every one
    // counting `count`; tile-part `bad` holds `stray`, tile-part `long` a
    // length that runs on by `over` tile-parts.
    let image = |count: u8, bad: Option<usize>, long: Option<(usize, usize)>| {
        let parts: Vec<Vec<u8>> = (0..6)
            .map(|i| {
                let payload = if bad == Some(i) { &stray } else { &plain };
                let psot = long
                    .filter(|&(at, _)| at == i)
                    .map(|(_, over)| ((over + 1) * len) as u32);
                let mut tp =
                    part_index(tile_part((i % 3) as u16, &[], payload, psot), (i / 3) as u8);
                tp[11] = count;
                tp
            })
            .collect();
        eoc([main_header(3), parts.concat()].concat())
    };
    let mismatch = |cs: &Codestream, offset: usize| {
        cs.warnings().first() == Some(&Warning::LengthMismatch { offset })
    };
    // Counted, every tile-part is spared the search, but not in strict
    // mode.
    for bad in 0..6 {
        let b = image(2, Some(bad), None);
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), [], "{bad}");
        assert_eq!(cs.tile_parts.len(), 6);
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(Warning::LengthMismatch {
                offset: offset(bad)
            })
        );
    }
    // Uncounted, the tile-parts before the last of each tile are spared.
    for bad in 0..6 {
        let b = image(0, Some(bad), None);
        assert_eq!(mismatch(&lenient(&b), offset(bad)), bad >= 3, "{bad}");
    }
    // Lengths spanning another tile's tile-part, landing on an SOT or on
    // EOC, counted and not.
    for count in [0, 2] {
        for (long, over) in [(1, 1), (2, 2), (4, 1), (3, 2)] {
            let b = image(count, None, Some((long, over)));
            let cs = lenient(&b);
            assert!(
                mismatch(&cs, offset(long)),
                "{count} {long} {over}: {:?}",
                cs.warnings()
            );
            assert_eq!(cs.tile_parts.len(), 6);
        }
    }
    // A prefix that ends inside the last tile-part, whose tile then has
    // fewer than it counts: the tile-parts before that tile's last whole
    // one are spared.
    for bad in 0..5 {
        let b = image(2, Some(bad), None);
        let cs = lenient(&b[..b.len() - 4]);
        assert_eq!(mismatch(&cs, offset(bad)), bad >= 2, "{bad}");
    }
}

/// An SOP marker segment's packet number (Nsop, T.800 A.8.1) may hold an
/// 0xFF before a byte that makes an SOT or EOC code, its own or the packet
/// body's first: no tile-part ends there, whether its length is searched,
/// is zero, or runs past the data.
#[test]
fn an_sop_packet_number_ends_no_tile_part() {
    // Packet 255 before a body of 0x90, and packet 0xFFD9.
    let payload = [
        0xFF, 0x91, 0, 4, 0, 0xFF, 0x90, 1, 0xFF, 0x91, 0, 4, 0xFF, 0xD9, 2,
    ];
    let parts = |last: Option<u32>| {
        let first = tile_part(0, &[], &payload, None);
        [main_header(2), first, tile_part(1, &[], &payload, last)].concat()
    };
    for last in [None, Some(0)] {
        let b = eoc(parts(last));
        let cs = strict(&b);
        assert_eq!(cs.warnings(), []);
        for tp in &cs.tile_parts {
            assert_eq!(tp.claimed_end - tp.data_start, payload.len());
        }
    }
    let b = parts(None);
    let cut = &b[..b.len() - 1];
    let cs = lenient(cut);
    assert_eq!(
        cs.warnings(),
        [
            Warning::LengthPastEnd {
                offset: main_header(2).len() + 14 + payload.len()
            },
            Warning::Truncated
        ]
    );
    assert_eq!(cs.tile_parts.len(), 2);
}

#[test]
fn zero_lengths_run_to_the_next_tile_part_or_eoc() {
    let first = tile_part(0, &[], &[1, 2, 3], Some(0));
    let last = tile_part(1, &[], &[4], Some(0));
    let b = eoc([main_header(2), first, last].concat());
    let cs = lenient(&b);
    assert_eq!(cs.tile_parts.len(), 2);
    assert_eq!(
        cs.tile_parts[1].claimed_end - cs.tile_parts[1].data_start,
        1
    );
    // Only the first, which is not the last tile-part, is reported.
    assert!(matches!(cs.warnings(), [Warning::LengthMismatch { .. }]));
}

#[test]
fn bytes_after_eoc_are_ignored() {
    let mut b = tiny_codestream();
    b.extend_from_slice(b"heap");
    let cs = lenient(&b);
    assert_eq!(
        cs.warnings(),
        [Warning::TrailingData {
            offset: b.len() - 4
        }]
    );
}

#[test]
fn tile_part_headers_override_and_misplaced_ones_are_ignored() {
    let mut cod = COD;
    cod[5] = 0; // no levels
    let mut header = Vec::new();
    seg(&mut header, markers::COD, &cod);
    seg(&mut header, markers::QCD, &[0x20, 8 << 3]);
    let mut late = Vec::new();
    seg(&mut late, markers::COD, &COD);
    let b = eoc([
        main_header(1),
        tile_part(0, &header, &[0], None),
        part_index(tile_part(0, &late, &[0], None), 1),
    ]
    .concat());
    let cs = lenient(&b);
    let t = cs.tiles[0].as_ref().unwrap();
    assert_eq!(t.params.cod.unwrap().style.levels, 0);
    assert_eq!(t.parts, [0, 1]);
    assert!(matches!(
        cs.warnings(),
        [Warning::MisplacedMarker { code: 0xFF52, .. }]
    ));
    assert_eq!(cs.max_reduce(), 0);
}

/// Each tile-component's code-block style is the one T.800 A.6.1's
/// precedence gives: the tile's COC, the tile's COD, the main header's
/// COC, the main header's COD.
#[test]
fn a_tile_components_code_block_style_follows_a_6_1() {
    // Part 1 code-blocks in the main header's COD, HT ones for component 1
    // in its COC.
    let coc = |c: u8, style: u8| [c, 0, 1, 4, 4, style, 1];
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(24, 8, 8, 2));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::COC, &coc(1, block_style::HT));
    seg(&mut b, markers::QCD, &QCD);
    // Tile 1: HT code-blocks in its COD. Tile 2: the same, and vertically
    // causal Part 1 ones for component 1 in its COC.
    let mut ht = COD;
    ht[8] = block_style::HT;
    let mut one = Vec::new();
    seg(&mut one, markers::COD, &ht);
    let mut two = one.clone();
    seg(&mut two, markers::COC, &coc(1, block_style::VCAUSAL));
    let b = eoc([
        b,
        tile_part(0, &[], &[0], None),
        tile_part(1, &one, &[0], None),
        tile_part(2, &two, &[0], None),
    ]
    .concat());
    let cs = lenient(&b);
    let styles: Vec<_> = (0..3)
        .map(|t| [cs.code_block_style(t, 0), cs.code_block_style(t, 1)])
        .collect();
    let (part1, ht) = (Some(0), Some(block_style::HT));
    assert_eq!(
        styles,
        [[part1, ht], [ht, ht], [ht, Some(block_style::VCAUSAL)]]
    );
    assert_eq!(cs.info().code_block_style, 0);
    // No tile 3, no component 2.
    assert_eq!(cs.code_block_style(3, 0), None);
    assert_eq!(cs.code_block_style(0, 2), None);
    // A prefix that ends before tile 2's tile-part leaves it the main
    // header's.
    let at = b
        .windows(4)
        .rposition(|w| w == [0xFF, 0x90, 0, 10])
        .unwrap();
    let cut = lenient(&b[..at]);
    assert_eq!(cut.code_block_style(2, 0), part1);
    assert_eq!(cut.code_block_style(2, 1), ht);
}

#[test]
fn a_tile_index_past_the_grid_is_skipped() {
    let b = eoc([
        main_header(1),
        tile_part(5, &[], &[0], None),
        tile_part(0, &[], &[0], None),
    ]
    .concat());
    let cs = lenient(&b);
    assert_eq!(cs.tile_parts.len(), 1);
    assert!(matches!(cs.warnings(), [Warning::BadTileIndex { .. }]));
}

#[test]
fn a_segment_overrunning_its_tile_part_ends_the_header() {
    let mut header = Vec::new();
    header.extend_from_slice(&[0xFF, 0x64, 0x01, 0x00, 0, 1]);
    let tp = tile_part(0, &header, &[], Some(20));
    let b = eoc([main_header(1), tp].concat());
    let cs = lenient(&b);
    assert!(cs.tile_parts.is_empty());
    assert_ne!(cs.warnings(), []);
}

/// A tile-part's length (Psot) that lands inside a segment of its header,
/// in its marker, its length or the body its length gives, or on the
/// marker of one, before the end of the data, where the header's lengths
/// run on to SOD, is wrong, as one that lands inside packet data is: the
/// header is read on to SOD by its lengths, the tile-part keeps its packet
/// data and its comments, and its end is searched for from its packet
/// data (`Warning::LengthMismatch`), so that the tile-part a comment
/// holds, on whose SOT marker the length may land, is not read (T.800
/// A.4.2). So for such a segment of a code Part 1 does not assign, and
/// for a comment after a damaged segment, whose tile-part has no packet
/// data. Every prefix warns of nothing more than those and the
/// truncation, reads no tile-part from the comment, but where it ends
/// inside the length of the comment's tile-part on which the length lands,
/// and extended to in turn reaches and decodes as a fresh parse of it
/// does. Where the segment's own length lands on bytes that are no marker
/// or past the end of the codestream, or the tile-part's length on an SOT
/// marker segment of length 0, where a tile-part may begin, the
/// tile-part's length is taken, as before, and the search for its end
/// begins where it lands; a prefix that holds the next tile's tile-part
/// reads it. Strict mode fails on it.
#[test]
fn a_tile_part_length_inside_its_header_gives_way_to_the_headers_lengths() {
    // A tile-part of tile 1 (Psot 15, TPsot 0, TNsot 1), as a comment may
    // hold one.
    let mut embedded = vec![0xFF, 0x90, 0, 10, 0, 1, 0, 0, 0, 15, 0, 1];
    embedded.extend_from_slice(&[0xFF, 0x93, 0]);
    let body = [&[0, 1][..], b"abcd", &embedded, b"efghijklmnop"].concat();
    let mut short = Vec::new();
    seg(&mut short, COM, &[0, 1, b'x']);
    let mut bad = Vec::new();
    seg(&mut bad, markers::COC, &[5, 0, 1, 4, 4, 0, 1]);
    let main = main_header(2);
    let sot = main.len();
    let second = tile_part(1, &[], &[0, 0], None);
    let req = crate::DecodeRequest::new();
    for (case, code, damaged) in [
        ("comment", COM, false),
        ("unknown", 0xFF8A, false),
        ("after damage", COM, true),
    ] {
        let mut holder = Vec::new();
        seg(&mut holder, code, &body);
        let before = if damaged {
            [bad.as_slice(), &short].concat()
        } else {
            short.clone()
        };
        let header = [before.as_slice(), &holder].concat();
        // Where the segment holding the comment's tile-part starts, and
        // where SOD does, from the SOT marker.
        let (at, sod) = (12 + before.len(), 12 + header.len());
        let first = tile_part(0, &header, &[0, 0], None);
        let (data, end) = (sot + sod + 2, sot + first.len());
        for (place, psot) in [
            ("on its marker", at),
            ("inside its marker", at + 1),
            ("inside its length", at + 3),
            ("inside its body", at + 7),
            ("on the SOT its body holds", at + 10),
            ("on SOD", sod),
        ] {
            let name = format!("{case}, {place}");
            let mut first = first.clone();
            first[6..10].copy_from_slice(&(psot as u32).to_be_bytes());
            let b = eoc([main.clone(), first, second.clone()].concat());
            let cs = lenient(&b);
            let mut want = vec![Warning::LengthMismatch { offset: sot }];
            if damaged {
                want.insert(
                    0,
                    Warning::InvalidSegment {
                        code: markers::COC,
                        offset: sot + 12,
                    },
                );
            } else if code != COM {
                want.insert(
                    0,
                    Warning::UnknownMarker {
                        code,
                        offset: sot + at,
                        defined_by: None,
                    },
                );
            }
            assert_eq!(cs.warnings(), want, "{name}");
            let parts = |t: usize| -> Vec<(usize, usize)> {
                let tile = cs.tiles[t].as_ref().unwrap();
                let part = |&i: &u32| {
                    let p = &cs.tile_parts[i as usize];
                    (p.data_start, p.claimed_end)
                };
                tile.parts.iter().map(part).collect()
            };
            let kept = if damaged { vec![] } else { vec![(data, end)] };
            assert_eq!(parts(0), kept, "{name}");
            assert_eq!(parts(1), [(end + 14, end + 16)], "{name}");
            let comments = if damaged {
                0
            } else {
                1 + usize::from(code == COM)
            };
            assert_eq!(cs.comments().len(), comments, "{name}");
            assert!(Codestream::parse(&b, Mode::Strict).is_err(), "{name}");
            let mut grown: Option<Codestream> = None;
            for cut in sot + 2..=b.len() {
                let data = &b[..cut];
                let fresh = lenient(data);
                // A prefix that ends inside the length of the tile-part the
                // segment holds, past its SOT marker segment, on which the
                // length lands, may hold a tile-part that begins there, and
                // takes the length.
                let inner = sot + at + 10;
                if psot != at + 10 || !(inner + 12..inner + 17).contains(&cut) {
                    assert!(
                        fresh.warnings().iter().all(|w| want.contains(w)
                            || matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. })),
                        "{name}, cut at {cut}: {:?}",
                        fresh.warnings()
                    );
                    assert!(
                        fresh.tiles.get(1).is_none_or(|t| t
                            .as_ref()
                            .is_none_or(|t| t.parts.len() < 2 && t.order.is_empty())),
                        "{name}, cut at {cut}"
                    );
                }
                match &mut grown {
                    Some(g) => g.extend(data).unwrap(),
                    None => grown = Some(fresh.clone()),
                }
                let g = grown.as_ref().unwrap();
                assert_eq!(g.warnings(), fresh.warnings(), "{name}, cut at {cut}");
                assert_eq!(g.reach(data), fresh.reach(data), "{name}, cut at {cut}");
                assert_eq!(
                    crate::Decoder::new().decode(g, data, &req),
                    crate::Decoder::new().decode(&fresh, data, &req),
                    "{name}, cut at {cut}"
                );
            }
        }
        // The comment's own length past the tile-part's, on to the second
        // byte of the next tile's SOT marker, which is no marker, or past
        // the end of a codestream that ends with EOC, where the tile-part's
        // length lands on that SOT marker: the tile-part's length is taken,
        // and the comment's tile-part is not searched for in it; a prefix
        // that holds the next tile's tile-part reads it. (A segment of a
        // code Part 1 does not assign whose length is wrong is searched
        // past from where it begins, as ever.)
        if code == COM {
            let past = (end + 1 - (sot + at) - 2) as u16;
            for len in [past, u16::MAX] {
                let name = format!("{case}, length {len}");
                let mut first = first.clone();
                first[at + 2..at + 4].copy_from_slice(&len.to_be_bytes());
                let b = eoc([main.clone(), first, second.clone()].concat());
                let want = if damaged {
                    Warning::InvalidSegment {
                        code: markers::COC,
                        offset: sot + 12,
                    }
                } else {
                    Warning::SegmentOverrun {
                        code,
                        offset: sot + at,
                    }
                };
                for cut in end..=b.len() {
                    let cs = lenient(&b[..cut]);
                    let name = format!("{name}, cut at {cut}");
                    if cut == b.len() {
                        assert_eq!(cs.warnings(), std::slice::from_ref(&want), "{name}");
                        assert!(!cs.truncated, "{name}");
                    } else {
                        assert!(
                            cs.warnings().iter().all(|w| *w == want
                                || matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. })),
                            "{name}: {:?}",
                            cs.warnings()
                        );
                    }
                    assert!(cs.tiles[0].as_ref().unwrap().parts.is_empty(), "{name}");
                    if cut >= end + 14 {
                        let tile = cs.tiles[1].as_ref().unwrap();
                        assert_eq!(tile.parts.len(), 1, "{name}");
                        let part = &cs.tile_parts[tile.parts[0] as usize];
                        assert_eq!(part.data_start, end + 14, "{name}");
                    }
                }
            }
        }
        // The tile-part's length on an SOT marker the comment holds whose own
        // length is 0, where a tile-part may begin: the tile-part's length
        // is taken.
        if case == "comment" {
            let mut first = first.clone();
            first[at + 16..at + 20].copy_from_slice(&[0; 4]);
            first[6..10].copy_from_slice(&((at + 10) as u32).to_be_bytes());
            let b = eoc([main.clone(), first, second.clone()].concat());
            let overrun = Warning::SegmentOverrun {
                code,
                offset: sot + at,
            };
            assert_eq!(lenient(&b).warnings()[0], overrun);
        }
    }
}

#[test]
fn ppm_headers_are_split_among_tile_parts() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(16, 8, 8, 1));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    // Two PPM segments, out of order, the second chunk spanning both.
    seg(&mut b, PPM, &[1, 0xCC]);
    seg(&mut b, PPM, &[0, 0, 0, 0, 2, 0xAA, 0xBB, 0, 0, 0, 2, 0xBB]);
    let b = eoc([
        b,
        tile_part(0, &[], &[1], None),
        tile_part(1, &[], &[2], None),
    ]
    .concat());
    let cs = lenient(&b);
    let bytes =
        |tp: &TilePart| -> Vec<u8> { tp.ppm.iter().flat_map(|r| b[r.clone()].to_vec()).collect() };
    assert_eq!(bytes(&cs.tile_parts[0]), [0xAA, 0xBB]);
    assert_eq!(bytes(&cs.tile_parts[1]), [0xBB, 0xCC]);
    assert_eq!(cs.tile_parts[1].ppm.len(), 2);
    assert_eq!(cs.warnings(), []);
}

/// PPM's bytes are what the tile-parts' Nppm call for: fewer, or in a
/// codestream whole more, are reported, and each tile-part takes what
/// there is.
#[test]
fn ppm_bytes_past_or_short_of_the_nppm_are_reported() {
    let build = |ppm: &[u8]| {
        let mut b = main_header(2);
        let at = b.len();
        seg(&mut b, PPM, ppm);
        let parts = [tile_part(0, &[], &[1], None), tile_part(1, &[], &[2], None)];
        (eoc([b, parts.concat()].concat()), at)
    };
    let whole = [0, 0, 0, 0, 1, 0xAA, 0, 0, 0, 1, 0xBB];
    for (ppm, warned) in [
        (whole.to_vec(), false),
        // The second tile-part's headers cut short, or its Nppm missing.
        (whole[..10].to_vec(), true),
        (whole[..8].to_vec(), true),
        ([&whole[..], &[0]].concat(), true),
    ] {
        let (b, at) = build(&ppm);
        let cs = lenient(&b);
        let expected: &[Warning] = if warned {
            &[Warning::BadSegmentLength {
                code: PPM,
                offset: at,
            }]
        } else {
            &[]
        };
        assert_eq!(cs.warnings(), expected, "{ppm:?}");
        assert_eq!(cs.tile_parts[0].ppm.len(), 1);
        assert_eq!(cs.tile_parts[0].ppm[0], at + 9..at + 10);
        assert_eq!(Codestream::parse(&b, Mode::Strict).is_ok(), !warned);
    }
    // Cut short, the codestream may hold tile-parts for bytes left over.
    let (b, _) = build(&whole);
    let cut = &b[..b.len() - tile_part(1, &[], &[2], None).len() - 2];
    assert_eq!(lenient(cut).warnings(), [Warning::Truncated]);
}

/// Every PPM segment ends with a completed packet header (T.800 A.7.4),
/// and the next carries on only a tile-part's packet headers: a segment
/// that ends inside an Nppm is reported, by where it starts, and the Nppm
/// read across its end. One that ends before or after an Nppm is not.
/// Each tile-part takes the same headers wherever the series is cut.
#[test]
fn a_ppm_segment_ending_inside_an_nppm_is_reported() {
    // Each tile-part's Nppm and its one byte of packet headers.
    let series = [0, 0, 0, 1, 0xAA, 0, 0, 0, 1, 0xBB];
    for cut in 1..series.len() {
        let mut b = main_header(2);
        let at = b.len();
        seg(&mut b, PPM, &[&[0], &series[..cut]].concat());
        seg(&mut b, PPM, &[&[1], &series[cut..]].concat());
        let parts = [tile_part(0, &[], &[1], None), tile_part(1, &[], &[2], None)];
        let b = eoc([b, parts.concat()].concat());
        let cs = lenient(&b);
        let split = Warning::PackedHeaderSplit {
            code: PPM,
            offset: at,
        };
        let inside = matches!(cut, 1..=3 | 6..=8);
        let expected: &[Warning] = if inside {
            std::slice::from_ref(&split)
        } else {
            &[]
        };
        assert_eq!(cs.warnings(), expected, "cut after {cut}");
        let bytes = |tp: &TilePart| -> Vec<u8> {
            tp.ppm.iter().flat_map(|r| b[r.clone()].to_vec()).collect()
        };
        assert_eq!(bytes(&cs.tile_parts[0]), [0xAA], "cut after {cut}");
        assert_eq!(bytes(&cs.tile_parts[1]), [0xBB], "cut after {cut}");
        let strict = Codestream::parse(&b, Mode::Strict).err();
        assert_eq!(strict, inside.then_some(Error::Strict(split)), "{cut}");
    }
}

#[test]
fn ppt_segments_are_ordered_by_index() {
    let mut header = Vec::new();
    seg(&mut header, PPT, &[1, 0x22]);
    seg(&mut header, PPT, &[0, 0x11]);
    let b = eoc([main_header(1), tile_part(0, &header, &[0], None)].concat());
    let cs = lenient(&b);
    let t = cs.tiles[0].as_ref().unwrap();
    let order: Vec<u8> = t.ppt.iter().map(|(_, r)| b[r.start]).collect();
    assert_eq!(order, [0x11, 0x22]);
}

/// A box of `kind` holding `contents`.
fn jp2_box(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let mut b = ((contents.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(contents);
    b
}

const IHDR: [u8; 14] = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0];
const GREY: [u8; 7] = [1, 0, 0, 0, 0, 0, 17];

/// A JP2 file of `boxes` after its signature.
fn jp2_file(boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut f = jp2::SIGNATURE.to_vec();
    for b in boxes {
        f.extend_from_slice(b);
    }
    f
}

fn file_type() -> Vec<u8> {
    jp2_box(b"ftyp", b"jp2 \0\0\0\0jp2 ")
}

fn header(boxes: &[Vec<u8>]) -> Vec<u8> {
    jp2_box(b"jp2h", &boxes.concat())
}

#[test]
fn a_jp2_file_parses_its_codestream() {
    let cs = tiny_codestream();
    let f = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &cs),
    ]);
    let parsed = Codestream::parse(&f, Mode::Strict).unwrap();
    assert_eq!(parsed.warnings(), []);
    assert_eq!(parsed.jp2_header().unwrap().components, 1);
    assert!(probe(&f).unwrap().jp2);
    parsed.check_data(&f).unwrap();
    assert_eq!(parsed.check_data(&cs), Err(Error::DataMismatch));
}

/// Converting to sRGB needs a channel for each of the colour space's
/// colours: a file of one 8-bit component whose colour specification says
/// sRGB is refused as one of a deeper component is, its pixels not taken
/// for grey.
#[test]
fn srgb_needs_a_channel_for_each_colour() {
    let srgb = [1, 0, 0, 0, 0, 0, 16];
    let f = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &srgb)]),
        jp2_box(b"jp2c", &tiny_codestream()),
    ]);
    let cs = Codestream::parse(&f, Mode::Lenient).unwrap();
    let req = crate::DecodeRequest::new().srgb(true);
    assert!(matches!(
        crate::Decoder::new().decode(&cs, &f, &req),
        Err(Error::Invalid { .. })
    ));
}

/// A header box after the codestream box that is damaged, here holding an
/// image header box of no contents, is warned of and passed over: the
/// codestream, which needs nothing past its box, decodes all the same.
#[test]
fn a_damaged_header_after_the_codestream_ends_only_the_search() {
    let f = jp2_file(&[
        file_type(),
        jp2_box(b"jp2c", &tiny_codestream()),
        header(&[jp2_box(b"ihdr", &[])]),
    ]);
    let parsed = Codestream::parse(&f, Mode::Lenient).unwrap();
    assert!(
        parsed
            .warnings()
            .iter()
            .any(|w| matches!(w, Warning::InvalidBox { kind, .. } if *kind == *b"jp2h")),
        "{:?}",
        parsed.warnings()
    );
    assert!(parsed.reach(&f).unwrap().is_complete());
    Codestream::parse(&f, Mode::Strict).unwrap_err();
}

/// A tile-part whose length runs past the end of a whole codestream box
/// ends with the box: its packets are not read from the boxes after it,
/// here a free box holding the bytes of the two empty packets it lacks.
#[test]
fn a_tile_part_ends_with_its_codestream_box() {
    let mut cs = tiny_codestream();
    // Cut after SOD, the tile-part's length still claiming its packets.
    cs.truncate(cs.len() - 4);
    let boxes = [
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &cs),
    ];
    let alone = jp2_file(&boxes);
    let mut followed = alone.clone();
    followed.extend_from_slice(&jp2_box(b"free", &[0, 0, 0xFF, 0xD9]));
    let reach = |f: &[u8]| {
        Codestream::parse(f, Mode::Lenient)
            .unwrap()
            .reach(f)
            .unwrap()
    };
    assert!(!reach(&alone).is_complete());
    assert_eq!(reach(&followed), reach(&alone));
}

/// The warning a lenient parse of `f` gives alone, which a strict parse
/// fails with.
fn jp2_warning(f: &[u8]) -> Warning {
    let w = lenient(f).warnings().to_vec();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(
        Codestream::parse(f, Mode::Strict).map(|_| ()),
        Err(Error::Strict(w[0].clone()))
    );
    w[0].clone()
}

#[test]
fn jp2_boxes_missing_are_warned_of() {
    let cs = tiny_codestream();
    let ihdr = jp2_box(b"ihdr", &IHDR);
    let colr = jp2_box(b"colr", &GREY);
    let f = jp2_file(&[header(&[ihdr.clone(), colr.clone()]), jp2_box(b"jp2c", &cs)]);
    assert_eq!(jp2_warning(&f), Warning::MissingBox { kind: *b"ftyp" });
    let f = jp2_file(&[file_type(), jp2_box(b"jp2c", &cs)]);
    assert_eq!(jp2_warning(&f), Warning::MissingBox { kind: *b"jp2h" });
    let f = jp2_file(&[
        file_type(),
        header(std::slice::from_ref(&ihdr)),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(jp2_warning(&f), Warning::MissingBox { kind: *b"colr" });
    let f = jp2_file(&[
        file_type(),
        header(std::slice::from_ref(&colr)),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(jp2_warning(&f), Warning::MissingBox { kind: *b"ihdr" });
}

#[test]
fn jp2_boxes_out_of_order_are_warned_of() {
    let cs = tiny_codestream();
    let ihdr = jp2_box(b"ihdr", &IHDR);
    let colr = jp2_box(b"colr", &GREY);
    let sig = jp2::SIGNATURE.len();
    // A header box after the codestream box is read all the same.
    let f = jp2_file(&[
        file_type(),
        jp2_box(b"jp2c", &cs),
        header(&[ihdr.clone(), colr.clone()]),
    ]);
    let offset = sig + 20 + 8 + cs.len();
    assert_eq!(
        jp2_warning(&f),
        Warning::MisplacedBox {
            kind: *b"jp2h",
            offset
        }
    );
    let parsed = lenient(&f);
    let h = parsed.jp2_header().unwrap();
    assert_eq!((h.width, h.colour.len()), (8, 1));
    // A second header box is ignored.
    let other = jp2_box(b"ihdr", &[0, 0, 0, 9, 0, 0, 0, 9, 0, 1, 7, 7, 0, 0]);
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr.clone(), colr.clone()]),
        header(&[other.clone(), colr.clone()]),
        jp2_box(b"jp2c", &cs),
    ]);
    let offset = sig + 20 + 8 + ihdr.len() + colr.len();
    assert_eq!(
        jp2_warning(&f),
        Warning::MisplacedBox {
            kind: *b"jp2h",
            offset
        }
    );
    let h = lenient(&f).jp2_header().unwrap().clone();
    assert_eq!((h.width, h.colour.len()), (8, 1));
    // A file type box that does not follow the signature.
    let f = jp2_file(&[
        jp2_box(b"free", &[]),
        file_type(),
        header(&[ihdr.clone(), colr.clone()]),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(
        jp2_warning(&f),
        Warning::MisplacedBox {
            kind: *b"ftyp",
            offset: sig + 8
        }
    );
    // An image header box that is not the header box's first is read; a
    // second is ignored.
    let f = jp2_file(&[
        file_type(),
        header(&[colr.clone(), ihdr.clone()]),
        jp2_box(b"jp2c", &cs),
    ]);
    let offset = sig + 20 + 8 + colr.len();
    assert_eq!(
        jp2_warning(&f),
        Warning::MisplacedBox {
            kind: *b"ihdr",
            offset
        }
    );
    assert_eq!(lenient(&f).jp2_header().unwrap().width, 8);
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr.clone(), colr.clone(), other]),
        jp2_box(b"jp2c", &cs),
    ]);
    let offset = sig + 20 + 8 + ihdr.len() + colr.len();
    assert_eq!(
        jp2_warning(&f),
        Warning::MisplacedBox {
            kind: *b"ihdr",
            offset
        }
    );
    assert_eq!(lenient(&f).jp2_header().unwrap().width, 8);
}

/// An image header box gives SIZ's image size and components (T.800
/// I.5.3.1), and a channel definition box names only the image's channels
/// (I.5.3.6). A box that departs from either is warned of where it
/// starts, which strict mode fails on, and lenient mode decodes the image
/// as the codestream gives it.
#[test]
fn jp2_boxes_that_disagree_with_the_codestream_are_warned_of() {
    let cs = tiny_codestream();
    let ihdr = jp2_box(b"ihdr", &IHDR);
    let colr = jp2_box(b"colr", &GREY);
    let at = jp2::SIGNATURE.len() + 20 + 8;
    let wide = jp2_box(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 9, 0, 1, 7, 7, 0, 0]);
    let tall = jp2_box(b"ihdr", &[0, 0, 0, 9, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
    let more = jp2_box(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 3, 7, 7, 0, 0]);
    for other in [wide, tall, more] {
        let f = jp2_file(&[
            file_type(),
            header(&[other, colr.clone()]),
            jp2_box(b"jp2c", &cs),
        ]);
        let w = jp2_warning(&f);
        assert_eq!(
            w,
            Warning::InvalidBox {
                kind: *b"ihdr",
                offset: at
            }
        );
    }
    // A component mapping of a reserved type, read as direct use, beside
    // a palette of one 8-bit entry.
    let pclr = jp2_box(b"pclr", &[0, 1, 1, 7, 0]);
    let reserved = jp2_box(b"cmap", &[0, 0, 2, 0]);
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr.clone(), colr.clone(), pclr.clone(), reserved]),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(
        jp2_warning(&f),
        Warning::InvalidBox {
            kind: *b"cmap",
            offset: at + ihdr.len() + colr.len() + pclr.len()
        }
    );
    assert_eq!(
        lenient(&f).jp2_header().unwrap().mapping,
        [ComponentMapping::direct(0)]
    );
    // A channel definition of channel 1 in an image of one component.
    let beyond = jp2_box(b"cdef", &[0, 2, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1]);
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr.clone(), colr.clone(), beyond]),
        jp2_box(b"jp2c", &cs),
    ]);
    let w = jp2_warning(&f);
    assert_eq!(
        w,
        Warning::InvalidBox {
            kind: *b"cdef",
            offset: at + ihdr.len() + colr.len()
        }
    );
    let parsed = lenient(&f);
    let image = crate::Decoder::new()
        .decode(&parsed, &f, &crate::DecodeRequest::new())
        .unwrap();
    assert_eq!((image.width(), image.height()), (8, 8));
    // One within the image that restates its one colour, which I.5.3.6
    // has no file hold, is warned of too.
    let within = jp2_box(b"cdef", &[0, 1, 0, 0, 0, 0, 0, 1]);
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr.clone(), colr.clone(), within]),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(
        jp2_warning(&f),
        Warning::InvalidBox {
            kind: *b"cdef",
            offset: at + ihdr.len() + colr.len()
        }
    );
}

/// A channel definition box names each of the image's channels, gives
/// each colour a channel, and no two channels one type and association
/// (T.800 I.5.3.6), or is warned of.
#[test]
fn channel_definitions_must_be_whole_and_distinct() {
    // Two components, of a greyscale image.
    let mut cs = vec![0xFF, 0x4F];
    seg(&mut cs, SIZ, &siz(8, 8, 8, 2));
    seg(&mut cs, markers::COD, &COD);
    seg(&mut cs, markers::QCD, &QCD);
    let cs = eoc([cs, tile_part(0, &[], &[0, 0, 0, 0], None)].concat());
    let ihdr = jp2_box(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 2, 7, 7, 0, 0]);
    let colr = jp2_box(b"colr", &GREY);
    let at = jp2::SIGNATURE.len() + 20 + 8 + ihdr.len() + colr.len();
    let (grey, opacity, none) = ((0, 1), (1, 0), (65535, 65535));
    for (defs, allowed) in [
        (&[grey, opacity][..], true),
        (&[grey, none], true),
        (&[none, grey], true),
        // Channel 1 left out.
        (&[grey], false),
        (&[grey, grey], false),
        (&[opacity, opacity], false),
        // No grey channel.
        (&[opacity, none], false),
    ] {
        let mut body = (defs.len() as u16).to_be_bytes().to_vec();
        for (channel, &(kind, association)) in defs.iter().enumerate() {
            for v in [channel as u16, kind, association] {
                body.extend_from_slice(&v.to_be_bytes());
            }
        }
        let f = jp2_file(&[
            file_type(),
            header(&[ihdr.clone(), colr.clone(), jp2_box(b"cdef", &body)]),
            jp2_box(b"jp2c", &cs),
        ]);
        if allowed {
            assert_eq!(lenient(&f).warnings(), [], "{defs:?}");
        } else {
            assert_eq!(
                jp2_warning(&f),
                Warning::InvalidBox {
                    kind: *b"cdef",
                    offset: at
                },
                "{defs:?}"
            );
        }
    }
    // One channel may be described twice over: grey, grey, then opacity.
    let body = [0, 3, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 0];
    let f = jp2_file(&[
        file_type(),
        header(&[ihdr, colr, jp2_box(b"cdef", &body)]),
        jp2_box(b"jp2c", &cs),
    ]);
    assert_eq!(lenient(&f).warnings(), []);
}

#[test]
fn limits_refuse_large_images() {
    let lim = Limits::default().max_area(63);
    assert!(matches!(
        Codestream::parse(&tiny_codestream(), lim),
        Err(Error::LimitExceeded {
            what: "image area",
            ..
        })
    ));
}

#[test]
fn a_missing_cod_is_refused() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    seg(&mut b, markers::QCD, &QCD);
    let b = eoc([b, tile_part(0, &[], &[0], None)].concat());
    assert!(matches!(
        lenient_err(&b),
        Error::Invalid {
            what: "main header without COD",
            ..
        }
    ));
    assert!(matches!(probe(&b), Err(Error::Invalid { .. })));
}

fn lenient_err(data: &[u8]) -> Error {
    Codestream::parse(data, Mode::Lenient).unwrap_err()
}

proptest::proptest! {
    #[test]
    fn parse_never_panics(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..300)) {
        let _ = Codestream::parse(&bytes, Mode::Lenient);
        let _ = Codestream::parse_main_header(&bytes, Mode::Lenient);
        let _ = probe(&bytes);
    }

    #[test]
    fn parse_never_panics_on_mutated_samples(
        flips in proptest::collection::vec((0usize..90, proptest::num::u8::ANY), 1..6),
        cut in 0usize..100,
    ) {
        let mut s = tiny_codestream();
        for (i, v) in flips {
            if let Some(b) = s.get_mut(i) {
                *b = v;
            }
        }
        s.truncate(cut.max(1));
        let _ = Codestream::parse(&s, Mode::Lenient);
        let _ = Codestream::parse(&s, Mode::Strict);
        let _ = Codestream::parse_main_header(&s, Mode::Lenient);
        let _ = probe(&s);
    }
}

/// The doc sample with `n` unknown segments of no body before its
/// tile-part, each followed by a 0xFF30 marker, so that each is a warning
/// of its own.
fn distinct_warnings(n: usize) -> Vec<u8> {
    let s = tiny_codestream();
    let sot = s.len() - 18;
    let mut b = s[..sot].to_vec();
    for _ in 0..n {
        b.extend_from_slice(&[0xFF, 0x80, 0x00, 0x02, 0xFF, 0x30]);
    }
    b.extend_from_slice(&s[sot..]);
    b
}

#[test]
fn the_first_distinct_warnings_are_kept_up_to_the_cap() {
    let b = distinct_warnings(1000);
    let cs = lenient(&b);
    let w = cs.warnings();
    assert_eq!(w.len(), crate::error::MAX_WARNINGS);
    let sot = tiny_codestream().len() - 18;
    for (i, w) in w.iter().enumerate() {
        assert!(
            matches!(w, Warning::UnknownMarker { code: 0xFF80, offset, .. } if *offset == sot + 6 * i),
            "{i}: {w:?}"
        );
    }
    assert!(matches!(
        Codestream::parse(&b, Mode::Strict),
        Err(Error::Strict(Warning::UnknownMarker { offset, .. })) if offset == sot
    ));
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "times parses and decodes: run with --release"
)]
fn recording_warnings_takes_linear_time() {
    let time = |n: usize| {
        let b = distinct_warnings(n);
        (0..3)
            .map(|_| {
                let t = std::time::Instant::now();
                let cs = lenient(&b);
                crate::Decoder::new()
                    .decode(&cs, &b, &crate::DecodeRequest::new())
                    .unwrap();
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    let (small, large) = (time(20_000), time(80_000));
    // Four times the warnings: linear is four times the time, quadratic
    // sixteen.
    assert!(
        large < small * 8,
        "20000 warnings: {small:?}; 80000: {large:?}"
    );
}

#[test]
fn a_main_header_segment_with_a_wrong_length_ends_at_the_next_marker() {
    for len in [0x0106u16, 0x0004] {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8, 8, 8, 1));
        seg(&mut b, markers::COD, &COD);
        // A comment holding six bytes, whose length is wrong.
        b.extend_from_slice(&[0xFF, 0x64]);
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&[0, 1, b'h', b'i']);
        seg(&mut b, markers::QCD, &QCD);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        let cs = lenient(&b);
        assert!(
            matches!(
                cs.warnings(),
                [Warning::BadSegmentLength { code: 0xFF64, .. }]
            ),
            "{len}: {:?}",
            cs.warnings()
        );
        assert_eq!(cs.tile_parts.len(), 1);
        Codestream::parse(&b, Mode::Strict).unwrap_err();
    }
}

/// A main header segment whose length runs past the end of the data is
/// wrong only where the codestream ends with the data: in a codestream box
/// that is whole, or with an EOC marker the last tile-part's length lands
/// on. Data that ends otherwise may be a prefix cut inside the segment,
/// with an EOC code in it too.
#[test]
fn a_length_past_the_data_is_wrong_only_where_the_codestream_ends() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    seg(&mut b, markers::COD, &COD);
    // A comment holding six bytes, whose length counts 256 more.
    b.extend_from_slice(&[0xFF, 0x64, 0x01, 0x06, 0, 1, b'h', b'i']);
    seg(&mut b, markers::QCD, &QCD);
    let b = [b, tile_part(0, &[], &[0, 0], None)].concat();
    let wrong = |cs: Codestream| {
        let w = cs.warnings();
        assert!(
            matches!(w[0], Warning::BadSegmentLength { code: COM, .. }),
            "{w:?}"
        );
        assert_eq!(cs.tile_parts.len(), 1);
    };
    wrong(lenient(&eoc(b.clone())));
    assert_eq!(lenient_err(&b), Error::Truncated);
    assert_eq!(probe(&b).unwrap().width, 8);
    // A tile-part of length 0 runs to EOC.
    let mut zero = eoc(b.clone());
    let sot = zero.len() - 2 - 16;
    zero[sot + 6..sot + 10].fill(0);
    wrong(lenient(&zero));
    // A tile-part whose length does not land on EOC: no SOT before it,
    // but a code in a comment.
    let mut early = eoc(b.clone());
    early[sot + 9] -= 1;
    assert_eq!(lenient_err(&early), Error::Truncated);
    // A prefix that ends inside the comment, after an SOT code and an EOC
    // code it holds.
    let com = 2 + 43 + 14;
    let cut = [&b[..com + 8], &[0xFF, 0x90, 0, 10, 0xFF, 0xD9]].concat();
    assert_eq!(lenient_err(&cut), Error::Truncated);
    let file = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &b),
    ]);
    wrong(lenient(&file));
    assert_eq!(lenient_err(&file[..file.len() - 1]), Error::Truncated);
}

/// A codestream whose main header segments hold byte pairs a marker
/// begins with, as T.803's do: expounded quantisation steps (0xFF57), a
/// registration offset of 0xFF90 (`p0_03`), a binary comment of markers'
/// codes, EOC's among them (`p0_03`), and packed packet headers (`p1_03`,
/// `ds1_ht_03_b12`), bit-stuffed so that 0xFF is followed by 0x00 to
/// 0x7F. And where its SOT marker starts.
fn marker_like_main_header() -> (Vec<u8>, usize) {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    // The 9/7, one level.
    seg(&mut b, markers::COD, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 0]);
    // Expounded, one guard bit; the steps' bytes hold 0xFF 0x57.
    let mut qcd = vec![0x22];
    for (e, m) in [(8u16, 0x0FFu16), (10, 0x7A0), (10, 0x100), (11, 0x200)] {
        qcd.extend_from_slice(&(e << 11 | m).to_be_bytes());
    }
    seg(&mut b, markers::QCD, &qcd);
    seg(&mut b, CRG, &[0xFF, 0x90, 0x7F, 0x2E]);
    let mut com = vec![0, 0];
    com.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 0]);
    com.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 14, 0, 1]);
    com.extend_from_slice(&[0xFF, 0x64, 0, 5, 0, 1, b'x', 0xFF, 0xD9, b'y']);
    seg(&mut b, COM, &com);
    let headers = [0xFF, 0x5F, 0, 0x2A, 0xFF, 0x52, 0xFF, 0x64, 0x13];
    let mut ppm = vec![0];
    ppm.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    ppm.extend_from_slice(&headers);
    seg(&mut b, PPM, &ppm);
    let sot = b.len();
    (eoc([b, tile_part(0, &[], &[0x55; 6], None)].concat()), sot)
}

/// A prefix that ends inside a main header segment is truncated in either
/// mode, whatever byte pairs a marker begins with the segment holds: a
/// longer prefix holds the rest of it. So is one that ends between its
/// segments, before the SOT marker that ends it: a longer one may hold
/// more of them. A probe of one is truncated before COD ends and reads
/// what the whole codestream's does after, whatever a segment before COD
/// holds. A prefix that holds the SOT marker parses, truncated. A main
/// header read alone ends before a segment the data ends inside.
#[test]
fn a_prefix_ending_in_a_main_header_is_truncated() {
    let (b, sot) = marker_like_main_header();
    let whole = strict(&b);
    assert_eq!(whole.registration(), [(0xFF90, 0x7F2E)]);
    let info = probe(&b).unwrap();
    let cod_end = 2 + 43 + 14;
    for cut in 0..sot + 2 {
        for mode in [Mode::Lenient, Mode::Strict] {
            assert_eq!(
                Codestream::parse(&b[..cut], mode).map(|cs| cs.warnings().to_vec()),
                Err(Error::Truncated),
                "cut at {cut} in {mode:?}"
            );
        }
        let want = if cut < cod_end {
            Err(Error::Truncated)
        } else {
            Ok(info)
        };
        assert_eq!(probe(&b[..cut]), want, "probe cut at {cut}");
    }
    assert_eq!(lenient(&b[..sot + 2]).warnings(), [Warning::Truncated]);
    // An unknown segment the data cuts short is truncated too, in either
    // mode, its body unsearched, whether that begins with a code a main
    // header may hold or with SOT's. So is one whose length lands where the
    // data ends, or ends inside the code of the marker after it, in lenient
    // mode; strict mode fails on the whole segment.
    for body in [
        [0xFF, 0x52, 0, 12, 0xFF, 0x90, 0, 10],
        [0xFF, 0x90, 0, 10, 0, 0, 0, 0],
    ] {
        let mut b = main_header(1);
        let at = b.len();
        seg(&mut b, 0xFF67, &body);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        let unknown = Warning::UnknownMarker {
            code: 0xFF67,
            offset: at,
            defined_by: Some("Part 11"),
        };
        assert_eq!(lenient(&b).warnings(), std::slice::from_ref(&unknown));
        for cut in at + 2..at + 14 {
            let parse = |mode| Codestream::parse(&b[..cut], mode).map(|cs| cs.warnings().to_vec());
            let at = format!("{body:?} cut at {cut}");
            assert_eq!(parse(Mode::Lenient), Err(Error::Truncated), "{at}");
            let whole = cut >= b.len() - 18;
            let strict = if whole {
                Error::Strict(unknown.clone())
            } else {
                Error::Truncated
            };
            assert_eq!(parse(Mode::Strict), Err(strict), "{at}");
            // Read alone, the main header ends before the segment the data
            // ends inside, and after one it holds whole.
            let alone = Codestream::parse_main_header(&b[..cut], Mode::Lenient);
            let read = if whole { vec![unknown.clone()] } else { vec![] };
            let want = [read, vec![Warning::Truncated]].concat();
            assert_eq!(alone.map(|cs| cs.warnings().to_vec()), Ok(want), "{at}");
        }
    }
    // A probe of a prefix that ends inside a segment before COD reads
    // nothing of its body either: here a comment holding a COD segment of
    // five levels, where the main header's gives one.
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    let at = b.len();
    let mut com = vec![0, 0];
    com.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 5, 4, 4, 0, 1]);
    com.extend_from_slice(&[0x55; 8]);
    seg(&mut b, COM, &com);
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    assert_eq!(probe(&b).map(|info| info.levels), Ok(1));
    for cut in at + 2..at + 4 + com.len() {
        assert_eq!(
            probe(&b[..cut]),
            Err(Error::Truncated),
            "probe cut at {cut}"
        );
    }
}

/// A prefix that ends between main header segments, before the SOT marker
/// that ends the main header, is truncated: a later segment, here a COC
/// that leaves the component no levels, may change what a parse gives.
/// The same bytes as a codestream box that is whole hold the main header
/// whole, and parse without their tile-part.
#[test]
fn a_prefix_ending_between_main_header_segments_is_truncated() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    seg(&mut b, markers::COD, &[0, 0, 0, 1, 0, 2, 4, 4, 0, 1]);
    seg(
        &mut b,
        markers::QCD,
        &[
            0x20,
            8 << 3,
            9 << 3,
            9 << 3,
            10 << 3,
            9 << 3,
            9 << 3,
            10 << 3,
        ],
    );
    let cut = b.len();
    seg(&mut b, COC, &[0, 0, 0, 4, 4, 0, 1]);
    let b = eoc([b, tile_part(0, &[], &[0], None)].concat());
    assert_eq!(strict(&b).max_reduce(), 0);
    for mode in [Mode::Lenient, Mode::Strict] {
        assert_eq!(
            Codestream::parse(&b[..cut], mode).map(|cs| cs.max_reduce()),
            Err(Error::Truncated)
        );
    }
    let file = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &b[..cut]),
    ]);
    let cs = lenient(&file);
    assert_eq!(
        (cs.max_reduce(), cs.warnings()),
        (2, &[Warning::Truncated][..])
    );
}

/// A segment body, a comment's Rcom first, that holds the markers of a
/// codestream's tile-parts: an SOT marker segment of tile 1, a COD marker
/// segment, SOD, an SOT marker segment of tile 0 and EOC.
fn marker_like_body() -> Vec<u8> {
    let mut body = vec![0, 0];
    body.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 1, 0, 0, 0, 14, 0, 1]);
    body.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    body.extend_from_slice(&[0xFF, 0x93, 0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 0]);
    body.extend_from_slice(&[0, 1, 0xFF, 0xD9]);
    body
}

/// A prefix that ends inside a tile-part header's marker segment, or its
/// length, is truncated where the data ends, whatever byte pairs a marker
/// begins with the segment holds: here a comment holding a codestream's
/// SOT, SOD, COD and EOC markers, as the comment in tile 29's header of
/// T.803's `p1_04` does, and a segment of a code Part 1 does not define
/// holding the same. Its body is not searched for a tile-part, nor for a
/// segment, so the parse finds no tile-part in it and warns of nothing but
/// the truncation. That holds in an image of one tile and of two, and for
/// a tile-part whose length is 0. A longer prefix, past the segment, reads
/// it as the whole codestream does, which parses clean.
#[test]
fn a_prefix_ending_in_a_tile_part_header_segment_is_truncated() {
    let inner = marker_like_body();
    for (code, tiles, psot) in [
        (COM, 2, None),
        (COM, 1, None),
        (COM, 1, Some(0)),
        (0xFF67, 2, None),
    ] {
        let mut header = Vec::new();
        seg(&mut header, code, &inner);
        let sot = main_header(tiles).len();
        let mut b = [main_header(tiles), tile_part(0, &header, &[0, 0], psot)].concat();
        if tiles == 2 {
            b.extend(tile_part(1, &[], &[0, 0], None));
        }
        let b = eoc(b);
        let whole = lenient(&b);
        let read = if code == COM {
            assert_eq!(strict(&b).comments().len(), 1);
            vec![]
        } else {
            vec![Warning::UnknownMarker {
                code,
                offset: sot + 12,
                defined_by: Some("Part 11"),
            }]
        };
        assert_eq!(whole.warnings(), read, "{code:04X} {tiles} {psot:?}");
        assert_eq!(whole.tile_parts.len(), tiles as usize);
        // Cut inside the segment or its length, and between it and SOD.
        let seg_start = sot + 12;
        let sod = seg_start + header.len();
        let truncated = match psot {
            None => vec![Warning::Truncated, Warning::LengthPastEnd { offset: sot }],
            Some(_) => vec![Warning::Truncated],
        };
        for cut in seg_start..sod + 2 {
            let at = format!("{code:04X} {tiles} {psot:?} cut at {cut}");
            let cs = lenient(&b[..cut]);
            let want = if cut < sod {
                truncated.clone()
            } else {
                [read.clone(), truncated.clone()].concat()
            };
            assert_eq!(cs.warnings(), want, "{at}");
            assert_eq!(cs.tile_parts.len(), 0, "{at}");
            assert!(cs.tiles.iter().skip(1).all(Option::is_none), "{at}");
            assert_eq!(
                Codestream::parse(&b[..cut], Mode::Strict).unwrap_err(),
                Error::Strict(want[0].clone()),
                "{at}"
            );
        }
        // Past SOD, the segment is read as the whole codestream reads it.
        let cs = lenient(&b[..sod + 2]);
        assert_eq!(cs.tile_parts.len(), 1);
        assert!(
            cs.warnings().iter().all(|w| read.contains(w)
                || matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. }))
        );
    }
}

#[test]
fn a_wrong_sot_length_is_a_bad_segment_length() {
    let mut s = tiny_codestream();
    let sot = s.len() - 18;
    s[sot + 3] = 11;
    let cs = lenient(&s);
    assert!(
        cs.warnings().contains(&Warning::BadSegmentLength {
            code: SOT,
            offset: sot
        }),
        "{:?}",
        cs.warnings()
    );
}

#[test]
fn a_main_header_length_landing_on_bytes_that_are_no_marker_is_bad() {
    let mut b = main_header(1);
    let com = b.len();
    seg(&mut b, COM, &[0, 1, b'a', b'b', b'c', b'd']);
    b.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    let bad = Warning::BadSegmentLength {
        code: COM,
        offset: com,
    };
    // The comment runs to the SOT marker after the bytes.
    let whole = eoc([b.clone(), tile_part(0, &[], &[0, 0], None)].concat());
    let cs = lenient(&whole);
    assert_eq!(cs.warnings(), [bad]);
    assert_eq!(cs.comments()[0].data.len(), 8);
    // With no marker after the bytes, the main header ends with the data
    // where the codestream box is whole; other data may be a prefix.
    let file = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &b),
    ]);
    let in_file = Warning::BadSegmentLength {
        code: COM,
        offset: file.len() - b.len() + com,
    };
    assert_eq!(lenient(&file).warnings(), [in_file, Warning::Truncated]);
    assert_eq!(lenient_err(&b), Error::Truncated);
}

#[test]
fn a_tile_part_header_length_landing_on_bytes_that_are_no_marker_is_bad() {
    let mut header = Vec::new();
    // A comment of six bytes whose length counts four of them.
    header.extend_from_slice(&[0xFF, 0x64, 0, 6, 0, 1, b'h', b'i', b'!', b'!']);
    let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
    let cs = lenient(&b);
    assert_eq!(
        cs.warnings(),
        [Warning::BadSegmentLength {
            code: COM,
            offset: main_header(1).len() + 12
        }]
    );
    assert_eq!(cs.tile_parts.len(), 1);
}

/// In a tile-part header that holds no SOD, a segment of a code Part 1 does
/// not assign whose length lands on an SOT or EOC marker lands there, as a
/// comment's does, and the marker ends the header: the walk does not search
/// past it, through the segment's body, for a tile-part header's marker
/// (T.800 A.1). So a whole codestream is not taken for a prefix, no packet
/// data starts inside the segment's body, and the next tile's tile-part,
/// which a length of 0 before it runs to, is read where it lies. A length
/// that lands on no marker is searched past to that SOT marker, not through
/// it. Strict mode fails on the segment.
#[test]
fn an_unknown_segment_landing_on_sot_or_eoc_ends_a_tile_part_header() {
    const UNKNOWN: u16 = 0xFF8A;
    // A header of one segment of `code` holding `body`, its length `less`
    // short of it, with no SOD, in a tile-part of length 0.
    let header = |code: u16, body: &[u8], less: u16| {
        let mut h = Vec::new();
        seg(&mut h, code, body);
        let len = u16::from_be_bytes([h[2], h[3]]) - less;
        h[2..4].copy_from_slice(&len.to_be_bytes());
        let mut tp = tile_part(0, &h, &[], Some(0));
        tp.truncate(12 + h.len());
        tp
    };
    let plain: &[u8] = &[0, 1, b'p', b'l', b'a', b'i', b'n', b' ', b'b', b'y', b't'];
    let sod_inside: &[u8] = &[0, 1, 0xFF, 0x93, 0, 0, 7, 7, 7, 7, 7];
    let at = main_header(1).len();
    let unknown = Warning::UnknownMarker {
        code: UNKNOWN,
        offset: at + 12,
        defined_by: None,
    };
    let after = at + 12 + 4 + plain.len();
    for (case, body) in [("plain", plain), ("an SOD code in its body", sod_inside)] {
        // The last tile-part, its header's segment landing on EOC.
        let b = eoc([main_header(1), header(UNKNOWN, body, 0)].concat());
        let cs = lenient(&b);
        let eoc_inside = Warning::MisplacedMarker {
            code: EOC,
            offset: after,
        };
        assert_eq!(
            cs.warnings(),
            [unknown.clone(), eoc_inside.clone()],
            "{case}"
        );
        assert!(!cs.truncated, "{case}");
        assert!(cs.tiles[0].as_ref().unwrap().parts.is_empty(), "{case}");
        let comment = eoc([main_header(1), header(COM, body, 0)].concat());
        assert_eq!(lenient(&comment).warnings(), [eoc_inside], "{case}");
        assert!(
            matches!(
                Codestream::parse(&b, Mode::Strict),
                Err(Error::Strict(Warning::UnknownMarker { .. }))
            ),
            "{case}"
        );
        // A tile-part before the last, its header's segment landing on the
        // next tile's SOT marker, or, where its body holds no marker, short
        // of it on bytes that are none; the next tile-part's header holds a
        // comment.
        let mut next_header = Vec::new();
        seg(&mut next_header, COM, &[0, 1, b'x']);
        let next = tile_part(1, &next_header, &[0, 0], None);
        let shorts: &[u16] = if body == plain { &[0, 2] } else { &[0] };
        for &less in shorts {
            let first = header(UNKNOWN, body, less);
            let sot = at + first.len();
            let b = eoc([main_header(2), first, next.clone()].concat());
            let cs = lenient(&b);
            let at = format!("{case}, {less} short");
            assert_eq!(
                cs.warnings(),
                [
                    unknown.clone(),
                    Warning::MisplacedMarker {
                        code: SOT,
                        offset: sot
                    },
                    Warning::LengthMismatch {
                        offset: main_header(2).len()
                    }
                ],
                "{at}"
            );
            assert!(cs.tiles[0].as_ref().unwrap().parts.is_empty(), "{at}");
            let tile = cs.tiles[1].as_ref().unwrap();
            assert_eq!(tile.parts.len(), 1, "{at}");
            let part = &cs.tile_parts[tile.parts[0] as usize];
            assert_eq!(
                (part.data_start, part.claimed_end),
                (b.len() - 4, b.len() - 2),
                "{at}"
            );
            assert!(
                matches!(
                    Codestream::parse(&b, Mode::Strict),
                    Err(Error::Strict(Warning::UnknownMarker { .. }))
                ),
                "{at}"
            );
        }
    }
}

#[test]
fn a_tile_part_segment_length_below_two_ends_only_its_header() {
    for len in [0u8, 1] {
        let first = tile_part(0, &[], &[0, 0], None);
        let damaged = tile_part(1, &[0xFF, 0x64, 0, len], &[0, 0], None);
        let at = main_header(2).len() + first.len() + 12;
        let b = eoc([main_header(2), first, damaged].concat());
        let cs = lenient(&b);
        assert_eq!(
            cs.warnings(),
            [Warning::SegmentOverrun {
                code: COM,
                offset: at
            }],
            "{len}"
        );
        assert_eq!(cs.tile_parts.len(), 1);
        assert_eq!(cs.tiles[0].as_ref().unwrap().parts, [0]);
        assert!(matches!(
            Codestream::parse(&b, Mode::Strict),
            Err(Error::Strict(Warning::SegmentOverrun { .. }))
        ));
    }
}

#[test]
fn an_invalid_tile_part_segment_ends_only_its_header() {
    let first = tile_part(0, &[], &[0, 0], None);
    let mut header = Vec::new();
    // A COC for component 5 of an image of one.
    seg(&mut header, markers::COC, &[5, 0, 1, 4, 4, 0, 1]);
    let damaged = tile_part(1, &header, &[0, 0], None);
    let at = main_header(2).len() + first.len() + 12;
    let b = eoc([main_header(2), first, damaged].concat());
    let cs = lenient(&b);
    assert_eq!(
        cs.warnings(),
        [Warning::InvalidSegment {
            code: markers::COC,
            offset: at
        }]
    );
    assert_eq!(cs.tile_parts.len(), 1);
    assert!(matches!(
        Codestream::parse(&b, Mode::Strict),
        Err(Error::Strict(Warning::InvalidSegment { .. }))
    ));
    // What the crate does not decode still fails the parse.
    let mut header = Vec::new();
    seg(
        &mut header,
        markers::COD,
        &[0, 0, 0, 1, 0, 1, 4, 4, 0x80, 1],
    );
    let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
    assert!(matches!(lenient_err(&b), Error::Unsupported(_)));
}

/// A tile-part length (Psot) a test sets, named, worked out from the
/// tile-part's own length: `None` keeps that.
type Length = (&'static str, fn(u32) -> Option<u32>);

/// The tile-part lengths tests set: a tile-part's own, 0, one byte past
/// its end and one byte short of it.
const LENGTHS: [Length; 4] = [
    ("its own", |_| None),
    ("0", |_| Some(0)),
    ("one past", |len| Some(len + 1)),
    ("one short", |len| Some(len - 1)),
];

/// A tile-part header ended by a segment that holds a value the standard
/// does not allow, here a COC for a component the image lacks or a POC
/// whose first progression has an order Table A.32 does not define and
/// whose later ones hold SOT and EOC codes, goes on with a comment that
/// holds a codestream's markers ([`marker_like_body`]), as the comment in
/// tile 29's header of T.803's `p1_04` holds a codestream, with codes
/// 0xFF30 to 0xFF3F about it or not. Neither body is searched for the
/// tile-part's end (T.800 A.4.2): the segments are passed by their lengths
/// to SOD. So the parse warns of what it warns of with the damaged segment
/// made a comment, after `InvalidSegment` once the damaged segment is
/// whole, and has the same tile-parts but the damaged one's: in an image
/// of one tile and of two, whatever the tile-part's length, where the
/// tile-parts' counts spare the search, and for every prefix, raw or in a
/// codestream box that is whole. Strict mode fails on the damage. Extended
/// to each raw prefix in turn, the codestream warns, reaches and decodes as
/// a fresh parse of the prefix does.
#[test]
fn a_tile_part_header_segment_after_a_damaged_one_is_not_searched() {
    let mut poc = vec![0, 0, 0, 1, 2, 1, 9];
    poc.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xD9]);
    let damage: [(u16, &[u8]); 2] = [(markers::COC, &[5, 0, 1, 4, 4, 0, 1]), (POC, &poc)];
    for (code, body) in damage {
        for around in [false, true] {
            let mut segments = Vec::new();
            seg(&mut segments, code, body);
            let damaged = segments.len();
            if around {
                segments.extend_from_slice(&[0xFF, 0x30]);
            }
            seg(&mut segments, COM, &marker_like_body());
            if around {
                segments.extend_from_slice(&[0xFF, 0x3F]);
            }
            let len = (12 + segments.len() + 4) as u32;
            for tiles in [1, 2] {
                for count in [0, 1] {
                    for (_, psot) in LENGTHS {
                        damaged_header_reads_as_a_comment(
                            &segments,
                            damaged,
                            tiles,
                            count,
                            psot(len),
                        );
                    }
                }
            }
        }
    }
}

/// Checks what [`a_tile_part_header_segment_after_a_damaged_one_is_not_searched`]
/// holds of a tile-part header of `segments`, whose first `damaged` bytes
/// are the damaged segment, in an image of `tiles` tiles of 8x8 whose
/// tile-parts give `count` as their tile's count of them, the first of
/// which has the length `psot`, or its own where that is `None`.
fn damaged_header_reads_as_a_comment(
    segments: &[u8],
    damaged: usize,
    tiles: u32,
    count: u8,
    psot: Option<u32>,
) {
    let code = u16::from_be_bytes([segments[0], segments[1]]);
    let mut comment = segments.to_vec();
    comment[..2].copy_from_slice(&COM.to_be_bytes());
    let build = |segments: &[u8]| {
        let mut first = tile_part(0, segments, &[0, 0], psot);
        first[11] = count;
        let mut b = [main_header(tiles), first].concat();
        if tiles == 2 {
            let mut second = tile_part(1, &[], &[0, 0], None);
            second[11] = count;
            b.extend(second);
        }
        eoc(b)
    };
    let (b, made) = (build(segments), build(&comment));
    let ihdr = [
        &8u32.to_be_bytes()[..],
        &(8 * tiles).to_be_bytes(),
        &[0, 1, 7, 7, 0, 0],
    ]
    .concat();
    let jp2h = header(&[jp2_box(b"ihdr", &ihdr), jp2_box(b"colr", &GREY)]);
    let boxed = |data: &[u8]| jp2_file(&[file_type(), jp2h.clone(), jp2_box(b"jp2c", data)]);
    // Each tile's tile-parts, as where their packet data starts and ends.
    let parts = |cs: &Codestream, t: usize| -> Vec<(usize, usize)> {
        let part = |&i: &u32| {
            let p = &cs.tile_parts[i as usize];
            (p.data_start, p.claimed_end)
        };
        let tile = cs.tiles.get(t).and_then(|t| t.as_deref());
        tile.map_or_else(Vec::new, |tile| tile.parts.iter().map(part).collect())
    };
    let req = crate::DecodeRequest::new();
    let sot = main_header(tiles).len();
    let mut grown: Option<Codestream> = None;
    for cut in sot..=b.len() {
        for in_box in [false, true] {
            let at = format!(
                "{code:04X}, {tiles} tiles, count {count}, length {psot:?}, cut at {cut}{}",
                if in_box { ", in a box" } else { "" }
            );
            let (data, other) = if in_box {
                (boxed(&b[..cut]), boxed(&made[..cut]))
            } else {
                (b[..cut].to_vec(), made[..cut].to_vec())
            };
            let invalid = Warning::InvalidSegment {
                code,
                offset: data.len() - cut + sot + 12,
            };
            // The comment's registration is the damaged body's first two
            // bytes, which may be one Table A.44 reserves: a warning the
            // comment alone gives.
            let registration = Warning::InvalidSegment {
                code: COM,
                offset: data.len() - cut + sot + 12,
            };
            let whole = cut >= sot + 12 + damaged;
            let lenient = |d: &[u8]| Codestream::parse(d, Mode::Lenient);
            match (lenient(&data), lenient(&other)) {
                (Ok(cs), Ok(read)) => {
                    let mut want = read.warnings().to_vec();
                    want.retain(|w| *w != registration);
                    if whole {
                        want.insert(0, invalid.clone());
                    }
                    assert_eq!(cs.warnings(), want, "{at}");
                    let first = if whole { vec![] } else { parts(&read, 0) };
                    assert_eq!(parts(&cs, 0), first, "{at}");
                    for t in 1..tiles as usize {
                        assert_eq!(parts(&cs, t), parts(&read, t), "{at}");
                    }
                    if !in_box {
                        match &mut grown {
                            Some(g) => g.extend(&data).unwrap(),
                            None => grown = Some(cs.clone()),
                        }
                        let g = grown.as_ref().unwrap();
                        assert_eq!(g.warnings(), cs.warnings(), "{at}");
                        assert_eq!(g.reach(&data), cs.reach(&data), "{at}");
                        assert_eq!(
                            crate::Decoder::new().decode(g, &data, &req),
                            crate::Decoder::new().decode(&cs, &data, &req),
                            "{at}"
                        );
                    }
                }
                (Err(e), Err(read)) => assert_eq!(e, read, "{at}"),
                (cs, read) => panic!("{at}: {:?} and {:?}", cs.map(|_| ()), read.map(|_| ())),
            }
            let strict = |d: &[u8]| Codestream::parse(d, Mode::Strict).map(|_| ());
            if whole {
                assert_eq!(strict(&data), Err(Error::Strict(invalid)), "{at}");
            } else {
                assert_eq!(strict(&data), strict(&other), "{at}");
            }
        }
    }
}

/// After a damaged segment, a tile-part header's segments are passed by
/// their lengths where those land on markers: a segment of a code Part 1
/// does not define, holding a codestream's markers, as a comment is. A
/// length that lands on bytes that are no marker is searched past from
/// there, as in an undamaged header; one below 2 stops the walk at its
/// segment, from which the search for the tile-part's end begins, past the
/// comment before it; one that runs past
/// the tile-part, and the end of the codestream, gives way to the
/// tile-part's length, and the search begins where that lands, though a
/// prefix that ends inside the segment is truncated there, unsearched;
/// and a header without SOD ends where its length does, or, where that is
/// 0, at the next SOT marker. In each, the parse warns of the damage alone,
/// and of that length of 0, and reads the next tile's tile-part where it
/// lies; and a prefix warns of nothing more than those and the truncation.
#[test]
fn lengths_after_a_damaged_tile_part_header_segment_are_taken_where_they_land_on_markers() {
    let mut bad = Vec::new();
    seg(&mut bad, markers::COC, &[5, 0, 1, 4, 4, 0, 1]);
    let mut comment = Vec::new();
    seg(&mut comment, COM, &marker_like_body());
    let mut unknown = Vec::new();
    seg(&mut unknown, 0xFF67, &marker_like_body());
    // A comment whose length counts two bytes fewer than it holds.
    let short = [0xFF, 0x64, 0, 6, 0, 1, b'a', b'b', b'c', b'd'];
    // A comment whose length runs past its tile-part.
    let long = [0xFF, 0x64, 1, 0, 0, 1, b'a'];
    let main = main_header(2);
    let invalid = Warning::InvalidSegment {
        code: markers::COC,
        offset: main.len() + 12,
    };
    // A length of 0 for a tile-part before the last is wrong.
    let zero = Warning::LengthMismatch { offset: main.len() };
    // The damaged segment and the comment, then `rest`.
    let then = |rest: &[u8]| [bad.as_slice(), &comment, rest].concat();
    for (case, segments, sod, length) in [
        (
            "unknown",
            [bad.as_slice(), &unknown, &comment].concat(),
            true,
            None,
        ),
        ("short", then(&short), true, None),
        ("zero", then(&[0xFF, 0x64, 0, 0]), true, None),
        ("long", then(&long), true, None),
        ("no SOD", then(&[]), false, None),
        ("no SOD, length 0", then(&[]), false, Some(0)),
    ] {
        let mut first = tile_part(0, &segments, &[0, 0], None);
        if !sod {
            // Its length ends where its header does, on the next SOT.
            let len = 12 + segments.len();
            first.truncate(len);
            let len = length.unwrap_or(len as u32);
            first[6..10].copy_from_slice(&len.to_be_bytes());
        }
        let next = main.len() + first.len();
        let b = eoc([main.clone(), first, tile_part(1, &[], &[0, 0], None)].concat());
        let cs = lenient(&b);
        let want = match length {
            None => vec![invalid.clone()],
            Some(_) => vec![invalid.clone(), zero.clone()],
        };
        assert_eq!(cs.warnings(), want, "{case}");
        assert!(cs.tiles[0].as_ref().unwrap().parts.is_empty(), "{case}");
        let tile = cs.tiles[1].as_ref().unwrap();
        assert_eq!(tile.parts.len(), 1, "{case}");
        let part = &cs.tile_parts[tile.parts[0] as usize];
        assert_eq!(
            (part.data_start, part.claimed_end),
            (next + 14, next + 16),
            "{case}"
        );
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(invalid.clone()),
            "{case}"
        );
        for cut in main.len() + 12 + bad.len()..b.len() {
            let w = lenient(&b[..cut]).warnings().to_vec();
            assert!(
                w.iter().all(|w| want.contains(w)
                    || matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. })),
                "{case}, cut at {cut}: {w:?}"
            );
        }
    }
}

/// After a damaged segment in a tile-part header, a later segment's length
/// that lands on bytes that are no marker is searched past from where it
/// lands, as an undamaged header's is, not from where its segment begins:
/// so a comment that holds a tile-part before where its short length lands
/// gives none (T.800 A.4.2). With a tile-part before or after that place,
/// the codestream reads the tiles after the damaged one as it does with
/// the damaged segment taken out, and warns of the damage alone. Every
/// prefix warns of nothing but the damage and the truncation, and
/// extended to in turn warns, reaches and decodes as a fresh parse does.
/// Strict mode fails on the damage.
#[test]
fn a_wrong_length_after_damage_is_searched_from_where_it_lands() {
    let mut embedded = vec![0xFF, 0x90, 0, 10, 0, 1, 0, 0, 0, 15, 0, 1];
    embedded.extend_from_slice(&[0xFF, 0x93, 0]);
    let mut bad = Vec::new();
    seg(&mut bad, markers::COC, &[5, 0, 1, 4, 4, 0, 1]);
    let main = main_header(2);
    let sot = main.len();
    let second = tile_part(1, &[], &[0, 0], None);
    let req = crate::DecodeRequest::new();
    let parts = |cs: &Codestream, t: usize, shift: usize| -> Vec<(usize, usize)> {
        let tile = cs.tiles[t].as_ref().unwrap();
        let part = |&i: &u32| {
            let p = &cs.tile_parts[i as usize];
            (p.data_start - shift, p.claimed_end - shift)
        };
        tile.parts.iter().map(part).collect()
    };
    let invalid = Warning::InvalidSegment {
        code: markers::COC,
        offset: sot + 12,
    };
    // The comment's tile-part before where its length, four bytes short,
    // lands, and after it.
    for (case, before) in [("before", true), ("after", false)] {
        let body = if before {
            [&[0, 1][..], b"abcd", &embedded, b"efghijklmnop"].concat()
        } else {
            [&[0, 1][..], b"abcdefgh", &embedded, b"ijkl"].concat()
        };
        let mut com = Vec::new();
        seg(&mut com, COM, &body);
        let short = if before {
            4
        } else {
            4 + embedded.len() as u16 + 2
        };
        let len = u16::from_be_bytes([com[2], com[3]]) - short;
        com[2..4].copy_from_slice(&len.to_be_bytes());
        let build = |header: &[u8]| {
            let first = tile_part(0, header, &[0, 0], None);
            eoc([main.clone(), first, second.clone()].concat())
        };
        let (b, plain) = (build(&[bad.as_slice(), &com].concat()), build(&com));
        let (cs, read) = (lenient(&b), lenient(&plain));
        if before {
            assert_eq!(cs.warnings(), std::slice::from_ref(&invalid), "{case}");
            let end = b.len() - second.len() - 2;
            assert_eq!(parts(&cs, 1, 0), [(end + 14, end + 16)], "{case}");
        } else {
            assert_eq!(cs.warnings()[0], invalid, "{case}");
        }
        assert!(cs.tiles[0].as_ref().unwrap().parts.is_empty(), "{case}");
        assert_eq!(parts(&cs, 1, bad.len()), parts(&read, 1, 0), "{case}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(invalid.clone()),
            "{case}"
        );
        if !before {
            continue;
        }
        let mut grown: Option<Codestream> = None;
        for cut in sot + 2..=b.len() {
            let data = &b[..cut];
            let fresh = lenient(data);
            assert!(
                fresh.warnings().iter().all(|w| *w == invalid
                    || matches!(w, Warning::Truncated | Warning::LengthPastEnd { .. })),
                "cut at {cut}: {:?}",
                fresh.warnings()
            );
            match &mut grown {
                Some(g) => g.extend(data).unwrap(),
                None => grown = Some(fresh.clone()),
            }
            let g = grown.as_ref().unwrap();
            assert_eq!(g.warnings(), fresh.warnings(), "cut at {cut}");
            assert_eq!(g.reach(data), fresh.reach(data), "cut at {cut}");
            assert_eq!(
                crate::Decoder::new().decode(g, data, &req),
                crate::Decoder::new().decode(&fresh, data, &req),
                "cut at {cut}"
            );
        }
    }
}

/// A comment after a damaged segment in a tile-part header that holds a
/// whole codestream of an image of the same size and tiles, as the comment
/// in tile 29's header of T.803's `p1_04` holds one, gives none of its
/// tile-parts: the image decodes as it does with the comment taken out,
/// its other tile as the codestream was encoded, whatever the damaged
/// tile-part's length. Each prefix warns of nothing but the damage, the
/// truncation and that length, and extended to in turn decodes as a fresh
/// parse of it does.
#[test]
fn a_codestream_in_a_comment_after_a_damaged_segment_gives_no_tile_part() {
    use crate::encode::Tiles;
    let (width, height) = (32u32, 16u32);
    let encode = |seed: u32| {
        let px: Vec<u8> = (0..width * height)
            .map(|i| ((i * 37 + seed) % 251) as u8)
            .collect();
        let params = crate::EncodeParams::builder()
            .tiles(Tiles::new(16, 16))
            .levels(1)
            .reversible(true)
            .build()
            .unwrap();
        let image = crate::ImageRef::new(&px, width, height, width as usize, 1);
        crate::Encoder::new(params).encode(&image).unwrap()
    };
    let (a, other) = (encode(0), encode(100));
    let (main, parts, tail) = tile_parts_of(&a);
    assert_eq!(parts.len(), 2);
    let mut bad = Vec::new();
    seg(&mut bad, markers::COC, &[5, 0, 1, 4, 4, 0, 1]);
    let mut comment = bad.clone();
    seg(&mut comment, COM, &[&[0, 0][..], &other].concat());
    // `a` with `segments` after the SOT marker segment of its first
    // tile-part, whose length is then `psot` of its own, and with no
    // tile-part counting its tile's.
    let with = |segments: &[u8], psot: fn(u32) -> Option<u32>| {
        let tp = parts[0].1;
        let mut first = [&tp[..12], segments, &tp[12..]].concat();
        let len = first.len() as u32;
        first[6..10].copy_from_slice(&psot(len).unwrap_or(len).to_be_bytes());
        first[11] = 0;
        let mut second = parts[1].1.to_vec();
        second[11] = 0;
        [main, &first, &second, tail].concat()
    };
    let samples = |cs: &Codestream, data: &[u8]| {
        let req = crate::DecodeRequest::new();
        let image = crate::Decoder::new().decode(cs, data, &req).unwrap();
        (image.as_u8().unwrap().to_vec(), image.reach().clone())
    };
    let right = |px: &[u8]| -> Vec<u8> {
        let rows = px.chunks(width as usize);
        rows.flat_map(|r| r[16..].to_vec()).collect()
    };
    let encoded = samples(&strict(&a), &a).0;
    let sot = main.len();
    for (name, psot) in LENGTHS {
        let (b, plain) = (with(&comment, psot), with(&bad, psot));
        let at = format!("length {name}");
        let (cs, read) = (lenient(&b), lenient(&plain));
        assert_eq!(cs.warnings(), read.warnings(), "{at}");
        let invalid = Warning::InvalidSegment {
            code: markers::COC,
            offset: sot + 12,
        };
        assert_eq!(cs.warnings()[0], invalid, "{at}");
        let (got, want) = (samples(&cs, &b), samples(&read, &plain));
        assert_eq!(got, want, "{at}");
        assert_eq!(right(&got.0), right(&encoded), "{at}");
        let mut grown: Option<Codestream> = None;
        for cut in sot + 2..=b.len() {
            let data = &b[..cut];
            let fresh = lenient(data);
            assert!(
                fresh.warnings().iter().all(|w| matches!(
                    w,
                    Warning::InvalidSegment { .. }
                        | Warning::Truncated
                        | Warning::LengthPastEnd { .. }
                ) || *w == Warning::LengthMismatch { offset: sot }),
                "{at}, cut at {cut}: {:?}",
                fresh.warnings()
            );
            match &mut grown {
                Some(g) => g.extend(data).unwrap(),
                None => grown = Some(fresh.clone()),
            }
            let g = grown.as_ref().unwrap();
            assert_eq!(
                samples(g, data),
                samples(&fresh, data),
                "{at}, cut at {cut}"
            );
        }
    }
}

/// A POC progression outside Table A.32's bounds is warned of wherever it
/// lies, and read for what its bounds cover.
#[test]
fn poc_bounds_past_table_a32_are_reported() {
    let at = main_header(1).len();
    for (layers, warned) in [(1, false), (0, true)] {
        let mut b = main_header(1);
        seg(&mut b, markers::POC, &[0, 0, 0, layers, 2, 1, 0]);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        let expected: &[Warning] = if warned {
            &[Warning::InvalidSegment {
                code: markers::POC,
                offset: at,
            }]
        } else {
            &[]
        };
        assert_eq!(lenient(&b).warnings(), expected);
        assert_eq!(Codestream::parse(&b, Mode::Strict).is_ok(), !warned);
    }
    // In a tile-part header, it ends nothing.
    let mut header = Vec::new();
    seg(&mut header, markers::POC, &[0, 0, 0, 1, 0, 1, 0]);
    let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
    let cs = lenient(&b);
    assert_eq!(
        cs.warnings(),
        [Warning::InvalidSegment {
            code: markers::POC,
            offset: main_header(1).len() + 12
        }]
    );
    assert_eq!(cs.tile_parts.len(), 1);
}

/// A COD, COC, QCD or QCC marker segment that sets a bit T.800 A.1.3 marks
/// "x", assigned to no field, gives the coding parameters the segment
/// gives with it clear: a high bit of a code-block exponent's byte (Table
/// A.18) or a low bit of a reversible step's (Table A.29), as A.1.3 has a
/// decoder ignore it. A codestream holds such a bit at zero, so the
/// segment is warned of, which strict mode fails on; in a tile-part header
/// that ends nothing.
#[test]
fn bits_marked_x_are_ignored_and_warned_of() {
    let cod = |xcb: u8| [0, 0, 0, 1, 0, 1, xcb, 4, 0, 1];
    let coc = |xcb: u8| [1, 0, 1, xcb, 4, 0, 1];
    let qcd = |low: u8| [0x20, 8 << 3, 9 << 3 | low, 9 << 3, 10 << 3];
    let qcc = |low: u8| [1, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3 | low];
    for in_tile in [false, true] {
        for (code, set, clear) in [
            (markers::COD, cod(0x14).to_vec(), cod(4).to_vec()),
            (markers::COD, cod(0x84).to_vec(), cod(4).to_vec()),
            (COC, coc(0xF4).to_vec(), coc(4).to_vec()),
            (markers::QCD, qcd(1).to_vec(), qcd(0).to_vec()),
            (QCC, qcc(7).to_vec(), qcc(0).to_vec()),
        ] {
            // In the main header in place of its COD or QCD, or after both;
            // or in the tile-part header.
            let stream = |body: &[u8]| {
                let mut main: Vec<(u16, &[u8])> = BOTH.to_vec();
                let mut header = Vec::new();
                match main.iter_mut().find(|(c, _)| *c == code) {
                    _ if in_tile => header.push((code, body)),
                    Some(segment) => segment.1 = body,
                    None => main.push((code, body)),
                }
                codestream(2, &main, &header)
            };
            let at = format!("{code:04X} {set:?}, in a tile-part header {in_tile}");
            let (b, plain) = (stream(&set), stream(&clear));
            // The segment's marker and length, the last in the data.
            let head = [code.to_be_bytes(), (set.len() as u16 + 2).to_be_bytes()].concat();
            let offset = b.windows(4).rposition(|w| w == head).unwrap();
            let invalid = Warning::InvalidSegment { code, offset };
            let cs = lenient(&b);
            assert_eq!(cs.warnings(), std::slice::from_ref(&invalid), "{at}");
            let plain = strict(&plain);
            assert_eq!(cs.tile_params(0), plain.tile_params(0), "{at}");
            assert_eq!(cs.tile_parts.len(), 1, "{at}");
            assert_eq!(
                Codestream::parse(&b, Mode::Strict).unwrap_err(),
                Error::Strict(invalid),
                "{at}"
            );
        }
    }
}

/// The bits T.814 marks "r", which its A.1 has an HTJ2K codestream hold at
/// zero, are read as clear and their segment warned of, as T.800's "x"
/// bits are, which strict mode fails on: in a COD or COC marker segment's
/// code-block style of HT code-blocks, any but the vertically causal bit
/// (Table A.3), and of code-blocks of both kinds, the bypass and
/// termination bits (Table A.4), in a main or tile-part header; and in a
/// CAP marker segment's Ccap15, bits 6 to 10 and the value 01 of bits 15
/// and 14 (Table A.2). The coding parameters are those of the bits clear.
#[test]
fn bits_marked_r_are_ignored_and_warned_of() {
    let expounded = [0x22, 0x40, 0, 0x48, 0, 0x48, 0, 0x50, 0];
    let cod = |style: u8| vec![0, 0, 0, 1, 0, 1, 4, 4, style, 1];
    let coc = |style: u8| vec![1, 0, 1, 4, 4, style, 1];
    let stream = |ccap15: u16, main: &[(u16, Vec<u8>)], header: &[(u16, Vec<u8>)]| {
        let mut body = siz(8, 8, 8, 2);
        body[..2].copy_from_slice(&RSIZ_HT.to_be_bytes());
        let cap = segments::cap_body(ccap15);
        let mut segments = vec![(markers::CAP, &cap[..])];
        segments.extend(main.iter().map(|(c, b)| (*c, b.as_slice())));
        segments.push((markers::QCD, &expounded[..]));
        let header: Vec<(u16, &[u8])> = header.iter().map(|(c, b)| (*c, b.as_slice())).collect();
        codestream_of(&body, &segments, &header)
    };
    let (ht, both, tile_parts) = (0x40, 0xC0, 1 << 11);
    // Ccap15, the main header's coding segments and the tile-part
    // header's, with the reserved bits set and clear, and the segment
    // warned of.
    for (ccap15, clear, main, header, warned) in [
        (
            0,
            0,
            vec![(markers::COD, cod(ht | 1))],
            vec![],
            markers::COD,
        ),
        (
            0,
            0,
            vec![(markers::COD, cod(ht | 0x20))],
            vec![],
            markers::COD,
        ),
        (0, 0, vec![(markers::COD, cod(0x77))], vec![], markers::COD),
        (
            tile_parts,
            tile_parts,
            vec![(markers::COD, cod(ht))],
            vec![(COC, coc(ht | 0x14))],
            COC,
        ),
        (
            0xC000,
            0xC000,
            vec![(markers::COD, cod(both | 5))],
            vec![],
            markers::COD,
        ),
        (
            0xC000,
            0xC000,
            vec![(markers::COD, cod(both)), (COC, coc(both | 4))],
            vec![],
            COC,
        ),
        (
            0x0040,
            0,
            vec![(markers::COD, cod(ht))],
            vec![],
            markers::CAP,
        ),
        (
            0x0400,
            0,
            vec![(markers::COD, cod(ht))],
            vec![],
            markers::CAP,
        ),
        (
            0x07C0,
            0,
            vec![(markers::COD, cod(ht))],
            vec![],
            markers::CAP,
        ),
        (
            0x4000,
            0xC000,
            vec![(markers::COD, cod(ht))],
            vec![],
            markers::CAP,
        ),
    ] {
        let at = format!("{ccap15:#06X} {main:?} {header:?}");
        let b = stream(ccap15, &main, &header);
        let unset = |s: &[(u16, Vec<u8>)]| -> Vec<(u16, Vec<u8>)> {
            s.iter()
                .map(|(c, body)| {
                    let mut body = body.clone();
                    let style = body.len() - 2;
                    body[style] &= if body[style] & 0x80 != 0 { 0xFA } else { 0x48 };
                    (*c, body)
                })
                .collect()
        };
        let plain = strict(&stream(clear, &unset(&main), &unset(&header)));
        let segment = |(c, body): &(u16, Vec<u8>)| {
            let head = [c.to_be_bytes(), (body.len() as u16 + 2).to_be_bytes()].concat();
            b.windows(4).rposition(|w| w == head).unwrap()
        };
        let offset = if warned == markers::CAP {
            segment(&(markers::CAP, segments::cap_body(ccap15).to_vec()))
        } else {
            let set = main
                .iter()
                .chain(&header)
                .find(|(c, _)| *c == warned)
                .unwrap();
            segment(set)
        };
        let invalid = Warning::InvalidSegment {
            code: warned,
            offset,
        };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&invalid), "{at}");
        assert_eq!(cs.tile_params(0), plain.tile_params(0), "{at}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(invalid),
            "{at}"
        );
    }
}

#[test]
fn a_codestream_without_tile_parts_is_reported() {
    let b = eoc(main_header(1));
    assert_eq!(lenient(&b).warnings(), [Warning::NoTileParts]);
    assert!(matches!(
        Codestream::parse(&b, Mode::Strict),
        Err(Error::Strict(Warning::NoTileParts))
    ));
    // A prefix that ends before its first tile-part's SOT marker may hold
    // more of the main header in a longer one; one that holds the marker
    // is truncation alone.
    assert_eq!(lenient_err(&main_header(1)), Error::Truncated);
    let sot = [main_header(1), vec![0xFF, 0x90]].concat();
    assert_eq!(lenient(&sot).warnings(), [Warning::Truncated]);
}

/// Each tile holds a tile-part at least (T.800 B.11). A codestream whole,
/// its EOC marker met, that holds none of some tile is warned of for each
/// such tile, which strict mode refuses, and the tile decodes as missing,
/// each sample mid-grey, the others as they were encoded. A prefix may be
/// followed by the tile's tile-parts in a longer one, and is not warned
/// of.
#[test]
fn a_whole_codestream_missing_a_tiles_tile_parts_is_reported() {
    use crate::encode::Tiles;
    let px: Vec<u8> = (0..32 * 32).map(|i| (i * 37 % 251) as u8).collect();
    let image = crate::ImageRef::new(&px, 32, 32, 32, 1);
    let params = crate::EncodeParams::builder()
        .tiles(Tiles::new(16, 16))
        .reversible(true)
        .build()
        .unwrap();
    let b = crate::Encoder::new(params).encode(&image).unwrap();
    assert_eq!(strict(&b).warnings(), []);
    let (main, parts, tail) = tile_parts_of(&b);
    assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1, 2, 3]);
    for missing in [&[1u16][..], &[3], &[0, 2]] {
        let kept = parts.iter().filter(|p| !missing.contains(&p.0));
        let kept: Vec<u8> = kept.flat_map(|p| p.1.to_vec()).collect();
        let cut = [main, &*kept, tail].concat();
        let warned: Vec<Warning> = missing
            .iter()
            .map(|&t| Warning::MissingTile { tile: t.into() })
            .collect();
        let cs = lenient(&cut);
        assert_eq!(cs.warnings(), warned, "{missing:?}");
        assert_eq!(
            Codestream::parse(&cut, Mode::Strict).unwrap_err(),
            Error::Strict(warned[0].clone()),
            "{missing:?}"
        );
        let req = crate::DecodeRequest::new();
        let decoded = crate::Decoder::new().decode(&cs, &cut, &req).unwrap();
        let samples = decoded.as_u8().unwrap();
        for (i, (&got, &was)) in samples.iter().zip(&px).enumerate() {
            let tile = (i / 32 / 16 * 2 + i % 32 / 16) as u16;
            let want = if missing.contains(&tile) { 128 } else { was };
            assert_eq!(got, want, "{missing:?}, sample {i}");
        }
        // Without its EOC marker, a prefix.
        let prefix = &cut[..cut.len() - 2];
        assert_eq!(
            lenient(prefix).warnings(),
            [Warning::Truncated],
            "{missing:?}"
        );
    }
}

/// A main header read alone parses in lenient mode as a codestream of no
/// tile-part, with `Warning::Truncated`, wherever the data ends once SIZ,
/// COD and QCD are whole: between its marker segments, which `parse`
/// refuses; inside one, which it leaves unread, so that a COC or a comment
/// counts only once whole; and past its end, at the first tile-part, which
/// it does not read. Strict mode refuses that warning, as it does for a
/// prefix that holds the SOT marker. Where EOC ends the main header, it
/// parses as `parse` gives it, in either mode.
#[test]
fn a_main_header_alone_parses_as_a_codestream_of_no_tile_part() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    let siz_end = b.len();
    seg(&mut b, markers::COD, &[0, 0, 0, 1, 0, 2, 4, 4, 0, 1]);
    let qcd = [
        0x20,
        8 << 3,
        9 << 3,
        9 << 3,
        10 << 3,
        9 << 3,
        9 << 3,
        10 << 3,
    ];
    seg(&mut b, markers::QCD, &qcd);
    let qcd_end = b.len();
    // A COC that leaves the component no levels, and a comment.
    seg(&mut b, COC, &[0, 0, 0, 4, 4, 0, 1]);
    let coc_end = b.len();
    seg(&mut b, COM, &[0, 1, b'h', b'i']);
    let header_end = b.len();
    let whole = eoc([b.clone(), tile_part(0, &[], &[0], None)].concat());
    // Where the data ends, and the levels and comments read.
    for (cut, levels, comments) in [
        (qcd_end, 2, 0),
        (qcd_end + 5, 2, 0),
        (coc_end, 0, 0),
        (coc_end + 1, 0, 0),
        (header_end - 1, 0, 0),
        (header_end, 0, 1),
        (header_end + 1, 0, 1),
        (header_end + 2, 0, 1),
        (whole.len(), 0, 1),
    ] {
        let cs = Codestream::parse_main_header(&whole[..cut], Mode::Lenient).unwrap();
        assert_eq!(
            (cs.max_reduce(), cs.comments().len(), cs.warnings()),
            (levels, comments, &[Warning::Truncated][..]),
            "cut at {cut}"
        );
        assert!(cs.tile_parts.is_empty(), "cut at {cut}");
        assert!(cs.truncated, "cut at {cut}");
        assert_eq!(
            Codestream::parse_main_header(&whole[..cut], Mode::Strict).unwrap_err(),
            Error::Strict(Warning::Truncated),
            "cut at {cut}"
        );
    }
    for mode in [Mode::Lenient, Mode::Strict] {
        for cut in [1, siz_end - 1, siz_end, qcd_end - 1] {
            assert_eq!(
                Codestream::parse_main_header(&whole[..cut], mode).unwrap_err(),
                Error::Truncated,
                "{mode:?}, cut at {cut}"
            );
        }
        let empty = eoc(b.clone());
        let warnings = |cs: Codestream| cs.warnings().to_vec();
        assert_eq!(
            Codestream::parse_main_header(&empty, mode).map(warnings),
            Codestream::parse(&empty, mode).map(warnings),
            "{mode:?}"
        );
    }
}

#[test]
fn a_second_cod_or_qcd_in_a_header_is_reported() {
    for (code, body) in [(markers::COD, &COD[..]), (markers::QCD, &QCD[..])] {
        let mut b = main_header(1);
        let at = b.len();
        seg(&mut b, code, body);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::DuplicateSegment { code, offset: at }]
        );
        Codestream::parse(&b, Mode::Strict).unwrap_err();

        let mut header = Vec::new();
        seg(&mut header, code, body);
        let at = main_header(1).len() + 12 + header.len();
        seg(&mut header, code, body);
        let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::DuplicateSegment { code, offset: at }]
        );
    }
}

/// A header holds one COC, one QCC and one RGN at most for each component
/// (T.800 A.6.2, A.6.5, A.6.3): a second for one component is reported,
/// in the main header or a tile-part header, and the later one is used.
/// One for each of two components, or for one component in each of two
/// headers, is not reported.
#[test]
fn a_second_coc_qcc_or_rgn_for_a_component_is_reported() {
    // Each pair is told apart by levels, guard bits or shift.
    let quant = |guard: u8| vec![0, guard << 5, 8 << 3, 9 << 3, 9 << 3, 10 << 3];
    let pairs = [
        (
            markers::COC,
            vec![0, 0, 1, 4, 4, 0, 1],
            vec![0, 0, 0, 4, 4, 0, 1],
        ),
        (markers::QCC, quant(2), quant(3)),
        (markers::RGN, vec![0, 0, 5], vec![0, 0, 6]),
    ];
    // Component 0's levels, guard bits and shift.
    let taken = |cs: &Codestream| {
        let c = &cs.tile_params(0).comps[0];
        (c.style.levels, c.quant.guard_bits, c.roi_shift)
    };
    for (code, first, second) in &pairs {
        let (code, first, second) = (*code, first.as_slice(), second.as_slice());
        let later = match code {
            markers::COC => (0, 1, 0),
            markers::QCC => (1, 3, 0),
            _ => (1, 1, 6),
        };
        // In the main header.
        let mut b = main_header(1);
        seg(&mut b, code, first);
        let at = b.len();
        seg(&mut b, code, second);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        let cs = lenient(&b);
        assert_eq!(
            cs.warnings(),
            [Warning::DuplicateSegment { code, offset: at }],
            "{code:04X}"
        );
        assert_eq!(taken(&cs), later, "{code:04X}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(Warning::DuplicateSegment { code, offset: at })
        );

        // In a tile-part header, a third for the same component too.
        let mut header = Vec::new();
        seg(&mut header, code, first);
        let at = main_header(1).len() + 12 + header.len();
        seg(&mut header, code, first);
        let third = main_header(1).len() + 12 + header.len();
        seg(&mut header, code, second);
        let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
        let cs = lenient(&b);
        assert_eq!(
            cs.warnings(),
            [
                Warning::DuplicateSegment { code, offset: at },
                Warning::DuplicateSegment {
                    code,
                    offset: third
                }
            ],
            "{code:04X}"
        );
        assert_eq!(taken(&cs), later, "{code:04X}");
        Codestream::parse(&b, Mode::Strict).unwrap_err();

        // One in the main header and one in the tile-part header.
        let mut b = main_header(1);
        seg(&mut b, code, first);
        let mut header = Vec::new();
        seg(&mut header, code, second);
        let b = eoc([b, tile_part(0, &header, &[0, 0], None)].concat());
        let cs = strict(&b);
        assert_eq!(taken(&cs), later, "{code:04X}");

        // One for each of two components.
        let mut other = second.to_vec();
        other[0] = 1;
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8, 8, 8, 2));
        seg(&mut b, markers::COD, &COD);
        seg(&mut b, markers::QCD, &QCD);
        seg(&mut b, code, first);
        seg(&mut b, code, &other);
        strict(&eoc([b, tile_part(0, &[], &[0, 0], None)].concat()));
    }
}

/// TLM, PLM, PLT, PPM and PPT number their segments in a header apart: an
/// index given twice in one header is reported, and once in each of two is
/// not.
#[test]
fn an_index_given_twice_in_a_header_is_reported() {
    // A code, its two segments' bodies, and the tile-parts.
    type Case<'a> = (u16, &'a [u8], &'a [u8], &'a [u8]);
    // The first PPM holds the one tile-part's Nppm, so the second holds its
    // index alone, and a PLM is no shorter than its index and a byte. Each
    // TLM gives one of two tile-parts its tile (Ttlm, 8 bits) and length,
    // as T.800 A.7.1 has them.
    let one = tile_part(0, &[], &[0, 0], None);
    let two = [one.clone(), part_index(one.clone(), 1)].concat();
    let tlm: &[u8] = &[3, 0x10, 0, 0, 16];
    let again: [Case<'_>; 3] = [
        (markers::TLM, tlm, tlm, &two),
        (markers::PLM, &[3, 0, 0, 0, 0], &[3, 0], &one),
        (PPM, &[3, 0, 0, 0, 0], &[3], &one),
    ];
    for (code, first, second, parts) in again {
        let mut b = main_header(1);
        seg(&mut b, code, first);
        let at = b.len();
        seg(&mut b, code, second);
        let b = eoc([b.as_slice(), parts].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::DuplicateSegment { code, offset: at }],
            "{code:04X}"
        );
        Codestream::parse(&b, Mode::Strict).unwrap_err();
        // Another index for the second.
        let mut b = main_header(1);
        seg(&mut b, code, first);
        seg(&mut b, code, &[&[4], &second[1..]].concat());
        strict(&eoc([b.as_slice(), parts].concat()));
    }
    for code in [PLT, PPT] {
        let mut header = Vec::new();
        seg(&mut header, code, &[3, 0]);
        let first = tile_part(0, &header, &[0], None);
        let at = main_header(1).len() + first.len() + 12 + header.len();
        seg(&mut header, code, &[3, 0]);
        let second = part_index(tile_part(0, &header, &[0], None), 1);
        let b = eoc([main_header(1), first, second].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::DuplicateSegment { code, offset: at }],
            "{code:04X}"
        );
    }
}

#[test]
fn tile_parts_out_of_order_are_reported() {
    let part = |index: u8| part_index(tile_part(0, &[], &[0], None), index);
    let ordered = eoc([main_header(1), part(0), part(1)].concat());
    assert_eq!(lenient(&ordered).warnings(), []);
    let swapped = eoc([main_header(1), part(1), part(0)].concat());
    let at = main_header(1).len();
    assert_eq!(
        lenient(&swapped).warnings(),
        [
            Warning::TilePartOrder { offset: at },
            Warning::TilePartOrder { offset: at + 15 }
        ]
    );
    assert!(matches!(
        Codestream::parse(&swapped, Mode::Strict),
        Err(Error::Strict(Warning::TilePartOrder { .. }))
    ));
}

/// A tile-part's tile and bytes.
type Part<'a> = (u16, &'a [u8]);

/// A codestream's main header, its tile-parts in the order it holds them,
/// and what follows the last.
fn tile_parts_of(b: &[u8]) -> (&[u8], Vec<Part<'_>>, &[u8]) {
    let at = |i: usize| usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
    let mut first = 2;
    while b[first..first + 2] != [0xFF, 0x90] {
        first += 2 + at(first + 2);
    }
    let mut parts = Vec::new();
    let mut end = first;
    while b[end..end + 2] == [0xFF, 0x90] {
        let len = u32::from_be_bytes(b[end + 6..end + 10].try_into().unwrap()) as usize;
        parts.push((
            u16::from_be_bytes([b[end + 4], b[end + 5]]),
            &b[end..end + len],
        ));
        end += len;
    }
    (&b[..first], parts, &b[end..])
}

/// `main`, a main header, with the series of packet headers its PPM marker
/// segment holds, one for each tile-part (T.800 A.7.4), put in `order`:
/// series `i` where the order names `i`. The same where it holds no PPM.
fn ppm_in_order(main: &[u8], order: &[usize]) -> Vec<u8> {
    let mut out = main[..2].to_vec();
    let mut at = 2;
    while at < main.len() {
        let code = u16::from_be_bytes([main[at], main[at + 1]]);
        let end = at + 2 + usize::from(u16::from_be_bytes([main[at + 2], main[at + 3]]));
        if code == PPM {
            let body = &main[at + 4..end];
            let mut series = Vec::new();
            let mut p = 1;
            while p < body.len() {
                let n = u32::from_be_bytes(body[p..p + 4].try_into().unwrap()) as usize;
                series.push(&body[p..p + 4 + n]);
                p += 4 + n;
            }
            assert_eq!(p, body.len(), "a PPM segment of whole series");
            let reordered: Vec<u8> = order.iter().flat_map(|&i| series[i].to_vec()).collect();
            seg(&mut out, PPM, &[&body[..1], &reordered].concat());
        } else {
            out.extend_from_slice(&main[at..end]);
        }
        at = end;
    }
    out
}

/// A tile's tile-parts come in the order of their index (TPsot, T.800
/// Table A.5), which strict mode holds a codestream to. Lenient mode
/// reads those of a tile that come out of order in the order of their
/// index where the tile's indices are 0 to one less than their number,
/// each once: a codestream whose tiles' tile-parts were each reversed
/// decodes as it was encoded, its packet headers in the packets, in PPT
/// marker segments or in a PPM one, whose Nppm follow the tile-parts in
/// the codestream's order. Where an index is missing or repeated, or a
/// prefix holds only some, they are read in the codestream's order, and a
/// longer prefix, extended to, reads the tile anew.
#[test]
fn tile_parts_out_of_order_are_read_in_the_order_of_their_index() {
    use crate::encode::{Markers, TileParts, Tiles};
    let (width, height) = (48u32, 40u32);
    let px: Vec<u8> = (0..width * height).map(|i| (i * 37 % 251) as u8).collect();
    let image = crate::ImageRef::new(&px, width, height, width as usize, 1);
    let samples = |cs: &Codestream, data: &[u8]| {
        let req = crate::DecodeRequest::new();
        let decoded = crate::Decoder::new().decode(cs, data, &req).unwrap();
        decoded.as_u8().unwrap().to_vec()
    };
    // Where tile 0's tile-parts' packet data starts, in the order they are
    // read.
    let starts = |cs: &Codestream| -> Vec<usize> {
        let tile = cs.tiles[0].as_deref().unwrap();
        let start = |&i: &u32| cs.tile_parts[i as usize].data_start;
        tile.parts.iter().map(start).collect()
    };
    for markers in [Markers::NONE, Markers::PPT, Markers::PPM] {
        let params = crate::EncodeParams::builder()
            .tiles(Tiles::new(32, 32))
            .tile_parts(TileParts::Resolutions)
            .levels(2)
            .reversible(true)
            .markers(markers)
            .build()
            .unwrap();
        let b = crate::Encoder::new(params).encode(&image).unwrap();
        let want = samples(&strict(&b), &b);
        let (main, parts, tail) = tile_parts_of(&b);
        let assemble = |order: &[usize]| {
            let mut out = ppm_in_order(main, order);
            for &i in order {
                out.extend_from_slice(parts[i].1);
            }
            out.extend_from_slice(tail);
            out
        };
        // Tile 0's tile-parts in the order of their index, and the others.
        let first: Vec<usize> = (0..parts.len()).filter(|&i| parts[i].0 == 0).collect();
        let others: Vec<usize> = (0..parts.len()).filter(|&i| parts[i].0 != 0).collect();
        assert_eq!((first.len(), parts.len()), (3, 12), "{markers:?}");

        // Each tile's own reversed, the tiles in turn.
        let mut order: Vec<usize> = (0..parts.len()).collect();
        order.sort_by_key(|&i| (parts[i].0, std::cmp::Reverse(i)));
        let reversed = assemble(&order);
        let cs = lenient(&reversed);
        assert!(
            cs.warnings()
                .iter()
                .all(|w| matches!(w, Warning::TilePartOrder { .. })),
            "{markers:?}: {:?}",
            cs.warnings()
        );
        assert!(starts(&cs).is_sorted_by(|a, b| a > b), "{markers:?}");
        assert_eq!(samples(&cs, &reversed), want, "{markers:?}");
        assert!(matches!(
            Codestream::parse(&reversed, Mode::Strict),
            Err(Error::Strict(Warning::TilePartOrder { .. }))
        ));

        // A prefix that holds two of tile 0's three, of indices 2 and 1,
        // reads them as the codestream holds them, extended to from one
        // that holds the first, so that their packets are kept; extended
        // to the whole, the tile is read anew in the order of the indices,
        // not carried on from those kept.
        let one = ppm_in_order(main, &order).len() + parts[first[2]].1.len();
        let cut = one + parts[first[1]].1.len() + 5;
        let mut cs = lenient(&reversed[..one + 5]);
        cs.extend(&reversed[..cut]).unwrap();
        assert_eq!(starts(&cs).len(), 2, "{markers:?}");
        assert!(starts(&cs).is_sorted(), "{markers:?}");
        let fresh = lenient(&reversed[..cut]);
        assert_eq!(
            samples(&cs, &reversed[..cut]),
            samples(&fresh, &reversed[..cut]),
            "{markers:?}"
        );
        assert!(cs.packets.is_some(), "{markers:?}");
        cs.extend(&reversed).unwrap();
        assert!(starts(&cs).is_sorted_by(|a, b| a > b), "{markers:?}");
        assert_eq!(samples(&cs, &reversed), want, "{markers:?}");

        // Tile 0's index 1 missing, and its index 0 repeated.
        for tile_0 in [
            vec![first[2], first[0]],
            vec![first[2], first[1], first[0], first[0]],
        ] {
            let order = [tile_0.clone(), others.clone()].concat();
            let cs = lenient(&assemble(&order));
            assert_eq!(starts(&cs).len(), tile_0.len(), "{markers:?} {tile_0:?}");
            assert!(starts(&cs).is_sorted(), "{markers:?} {tile_0:?}");
        }
    }
}

/// Where lenient mode reads a tile whose tile-parts came out of order in
/// the order of their indices (TPsot), it takes the tile's COD, COC, QCD,
/// QCC and RGN marker segments from the header of index 0, where T.800
/// A.6.1 to A.6.5 put them, and the progressions its headers' POC marker
/// segments describe in the order of their indices, as it reads the
/// packets; those of the tile-part the codestream holds first are then
/// misplaced. So tile-parts shuffled whole decode as they were encoded:
/// here an encode of one tile in two tile-parts, one for each layer, whose
/// COD and QCD are moved from the main header, which is given others, to
/// the first tile-part's header, and whose two progressions are described
/// in the header of the tile-part that holds their packets, as T.800
/// Figure B.15b has them. Where the indices are not 0 to one less than
/// their number, each once, the tile keeps its first tile-part's, as
/// before. Every prefix of the shuffled codestream, extended to or parsed
/// again in turn, warns, reaches and decodes as a fresh parse does, and
/// strict mode refuses the order.
#[test]
fn a_shuffled_tile_takes_its_coding_segments_from_index_0() {
    use crate::encode::{Layer, ProgressionChange, TileParts};
    let mut levels_0 = COD;
    levels_0[5] = 0;
    let mut cod = Vec::new();
    seg(&mut cod, markers::COD, &levels_0);
    let part = |index: u8, header: &[u8]| part_index(tile_part(0, header, &[0], None), index);
    let at = main_header(1).len();
    // The COD of no level in the header of index 0, read where it comes
    // first or after the one of index 1; one in the header of index 1,
    // where that comes first, is misplaced.
    for (name, parts, levels, warned) in [
        ("in order", vec![part(0, &cod), part(1, &[])], 0, None),
        ("shuffled", vec![part(1, &[]), part(0, &cod)], 0, None),
        (
            "in the first",
            vec![part(1, &cod), part(0, &[])],
            1,
            Some(at + 12),
        ),
    ] {
        let second = at + parts[0].len();
        let b = eoc([main_header(1), parts.concat()].concat());
        let cs = lenient(&b);
        assert_eq!(cs.max_reduce(), levels, "{name}");
        let mut want: Vec<Warning> = if name == "in order" {
            vec![]
        } else {
            vec![
                Warning::TilePartOrder { offset: at },
                Warning::TilePartOrder { offset: second },
            ]
        };
        if let Some(offset) = warned {
            want.push(Warning::MisplacedMarker {
                code: markers::COD,
                offset,
            });
        }
        assert_eq!(cs.warnings(), want, "{name}");
    }
    // Index 0 missing: the first tile-part's COD is taken, as it was.
    let b = eoc([main_header(1), part(1, &cod), part(2, &[])].concat());
    assert_eq!(lenient(&b).max_reduce(), 0);
    // POC marker segments in the headers of index 0 and 1, and of index 1
    // and 2 alone.
    let mut rlcp = Vec::new();
    seg(&mut rlcp, POC, &[0, 0, 0, 1, 1, 1, 1]);
    let mut rpcl = Vec::new();
    seg(&mut rpcl, POC, &[1, 0, 0, 1, 2, 1, 2]);
    let b = eoc([main_header(1), part(1, &rpcl), part(0, &rlcp)].concat());
    let cs = lenient(&b);
    assert_eq!(
        orders(cs.tile_params(0)),
        [Progression::Rlcp, Progression::Rpcl]
    );
    assert!(
        cs.warnings()
            .iter()
            .all(|w| matches!(w, Warning::TilePartOrder { .. }))
    );
    let b = eoc([main_header(1), part(2, &rpcl), part(1, &rlcp), part(0, &[])].concat());
    let cs = lenient(&b);
    assert_eq!(
        orders(cs.tile_params(0)),
        [Progression::Rlcp, Progression::Rpcl]
    );
    let late = Warning::MisplacedMarker {
        code: POC,
        offset: at + 15 + rpcl.len() + 12,
    };
    assert_eq!(cs.warnings().last(), Some(&late));

    // A whole encode.
    let (w, h) = (32u32, 32u32);
    let px: Vec<u8> = (0..w * h).map(|i| (i * 7 % 251 + i / 37) as u8).collect();
    let image = crate::ImageRef::new(&px, w, h, w as usize, 1);
    let params = crate::EncodeParams::builder()
        .reversible(true)
        .levels(2)
        .layers(&[Layer::Bytes(300), Layer::All])
        .tile_parts(TileParts::Layers)
        .progression_changes(&[
            ProgressionChange::new(Progression::Lrcp, 0..33, 0..1, 1),
            ProgressionChange::new(Progression::Rlcp, 0..33, 0..1, 2),
        ])
        .build()
        .unwrap();
    let encoded = crate::Encoder::new(params).encode(&image).unwrap();
    let lrcp: &[u8] = &[0, 0, 0, 1, 33, 1, 0];
    let rlcp: &[u8] = &[0, 0, 0, 2, 33, 1, 1];
    let b = pocs_moved(&encoded, &[Some(lrcp), Some(rlcp)]);
    // The main header's COD and QCD moved to the first tile-part's
    // header, and others in their place: code-blocks of 16 by 16 samples,
    // and a guard bit more or less.
    let (main, parts, tail) = tile_parts_of(&b);
    assert_eq!(parts.len(), 2);
    let (mut out, mut moved) = (main[..2].to_vec(), Vec::new());
    let mut pos = 2;
    while pos < main.len() {
        let code = u16::from_be_bytes([main[pos], main[pos + 1]]);
        let end = pos + 2 + usize::from(u16::from_be_bytes([main[pos + 2], main[pos + 3]]));
        let mut segment = main[pos..end].to_vec();
        if code == markers::COD || code == markers::QCD {
            moved.extend_from_slice(&segment);
            if code == markers::COD {
                (segment[10], segment[11]) = (2, 2);
            } else {
                segment[4] ^= 0x20;
            }
        }
        out.extend_from_slice(&segment);
        pos = end;
    }
    let mut first = parts[0].1[..12].to_vec();
    first.extend_from_slice(&moved);
    first.extend_from_slice(&parts[0].1[12..]);
    let len = first.len() as u32;
    first[6..10].copy_from_slice(&len.to_be_bytes());
    let main = out;
    let second = parts[1].1;
    let req = crate::DecodeRequest::new();
    let decoded = |cs: &Codestream, data: &[u8]| crate::Decoder::new().decode(cs, data, &req);
    let samples =
        |cs: &Codestream, data: &[u8]| decoded(cs, data).unwrap().as_u8().unwrap().to_vec();
    let ordered = [main.as_slice(), &first, second, tail].concat();
    let cs = strict(&ordered);
    assert_eq!(samples(&cs, &ordered), px);
    let shuffled = [main.as_slice(), second, &first, tail].concat();
    let read = lenient(&shuffled);
    assert!(
        read.warnings()
            .iter()
            .all(|w| matches!(w, Warning::TilePartOrder { .. })),
        "{:?}",
        read.warnings()
    );
    assert_eq!(read.tile_params(0), cs.tile_params(0));
    assert_eq!(samples(&read, &shuffled), px);
    assert!(matches!(
        Codestream::parse(&shuffled, Mode::Strict),
        Err(Error::Strict(Warning::TilePartOrder { .. }))
    ));
    let mut grown: Option<Codestream> = None;
    let mut again: Option<Codestream> = None;
    for cut in main.len() + 2..=shuffled.len() {
        let data = &shuffled[..cut];
        let fresh = lenient(data);
        if let (Some(g), Some(a)) = (&mut grown, &mut again) {
            g.extend(data).unwrap();
            a.parse_again(data).unwrap();
        } else {
            (grown, again) = (Some(fresh.clone()), Some(fresh.clone()));
        }
        for (how, cs) in [("extended", &grown), ("parsed again", &again)] {
            let cs = cs.as_ref().unwrap();
            assert_eq!(cs.warnings(), fresh.warnings(), "{how} to {cut}");
            assert_eq!(cs.tile_params(0), fresh.tile_params(0), "{how} to {cut}");
            assert_eq!(cs.reach(data), fresh.reach(data), "{how} to {cut}");
            assert_eq!(decoded(cs, data), decoded(&fresh, data), "{how} to {cut}");
        }
    }
}

/// A tile whose tile-parts are read in the order of their indices reads
/// its packets on through them in that order, so that a prefix that cuts
/// one short ends them there, whatever tile-parts after it in that order
/// the data holds whole: a longer prefix brings more of that one first. So
/// every prefix of a codestream whose tiles' tile-parts were each
/// reversed, extended to or parsed again in turn, warns, reaches and
/// decodes as a fresh parse of it does, with its packet headers in the
/// packets, in PPT marker segments or in a PPM one.
#[test]
fn prefixes_of_shuffled_tile_parts_read_as_fresh_parses() {
    use crate::encode::{Markers, TileParts, Tiles};
    let (width, height) = (48u32, 40u32);
    let px: Vec<u8> = (0..width * height).map(|i| (i * 37 % 251) as u8).collect();
    let image = crate::ImageRef::new(&px, width, height, width as usize, 1);
    let req = crate::DecodeRequest::new();
    let decoded = |cs: &Codestream, data: &[u8]| crate::Decoder::new().decode(cs, data, &req);
    for markers in [Markers::NONE, Markers::PPT, Markers::PPM] {
        let params = crate::EncodeParams::builder()
            .tiles(Tiles::new(32, 32))
            .tile_parts(TileParts::Resolutions)
            .levels(2)
            .reversible(true)
            .markers(markers)
            .build()
            .unwrap();
        let b = crate::Encoder::new(params).encode(&image).unwrap();
        let (main, parts, tail) = tile_parts_of(&b);
        let mut order: Vec<usize> = (0..parts.len()).collect();
        order.sort_by_key(|&i| (parts[i].0, std::cmp::Reverse(i)));
        let mut reversed = ppm_in_order(main, &order);
        let start = reversed.len();
        for &i in &order {
            reversed.extend_from_slice(parts[i].1);
        }
        reversed.extend_from_slice(tail);
        let mut grown: Option<Codestream> = None;
        let mut again: Option<Codestream> = None;
        for cut in start + 2..=reversed.len() {
            let data = &reversed[..cut];
            let fresh = lenient(data);
            if let (Some(g), Some(a)) = (&mut grown, &mut again) {
                g.extend(data).unwrap();
                a.parse_again(data).unwrap();
            } else {
                (grown, again) = (Some(fresh.clone()), Some(fresh.clone()));
            }
            for (how, cs) in [("extended", &grown), ("parsed again", &again)] {
                let cs = cs.as_ref().unwrap();
                let at = format!("{markers:?}, {how} to {cut}");
                assert_eq!(cs.warnings(), fresh.warnings(), "{at}");
                assert_eq!(cs.reach(data), fresh.reach(data), "{at}");
                assert_eq!(decoded(cs, data), decoded(&fresh, data), "{at}");
            }
        }
    }
}

/// TPsot is 0 to 254 (T.800 Table A.5), so that a tile has at most 255
/// tile-parts: a 256th, of index 255, is reported though it comes in
/// order.
#[test]
fn a_tile_part_index_of_255_is_reported() {
    let part = |index: u8| part_index(tile_part(0, &[], &[], None), index);
    let parts = |n: u8| -> Vec<u8> { (0..n).map(part).collect::<Vec<_>>().concat() };
    let most = eoc([main_header(1), parts(255)].concat());
    assert_eq!(strict(&most).tile_parts.len(), 255);
    let past = eoc([main_header(1), parts(255), part(255)].concat());
    let at = main_header(1).len() + parts(255).len();
    assert_eq!(
        lenient(&past).warnings(),
        [Warning::TilePartOrder { offset: at }]
    );
    assert_eq!(
        Codestream::parse(&past, Mode::Strict).unwrap_err(),
        Error::Strict(Warning::TilePartOrder { offset: at })
    );
}

/// A tile-part may count its tile's tile-parts (TNsot), as many as the
/// codestream holds, or not (0): a count of any other is reported once the
/// codestream is whole.
#[test]
fn a_count_of_tile_parts_past_those_held_is_reported() {
    let counted = |count: u8| {
        let mut tp = tile_part(0, &[], &[0, 0], None);
        tp[11] = count;
        tp
    };
    let first = main_header(1).len();
    let second = first + counted(0).len();
    for (counts, warned) in [
        ([0, 0], &[][..]),
        ([2, 2], &[]),
        ([0, 2], &[]),
        ([1, 1], &[first, second]),
        ([2, 3], &[second]),
    ] {
        let parts = [counted(counts[0]), part_index(counted(counts[1]), 1)];
        let b = eoc([main_header(1), parts.concat()].concat());
        let expected: Vec<_> = warned
            .iter()
            .map(|&offset| Warning::TilePartOrder { offset })
            .collect();
        assert_eq!(lenient(&b).warnings(), expected, "{counts:?}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).is_ok(),
            warned.is_empty()
        );
        // Cut short, the codestream may hold more.
        let cut = &b[..b.len() - 2];
        assert_eq!(lenient(cut).warnings(), [Warning::Truncated], "{counts:?}");
    }
}

#[test]
fn bytes_past_a_segments_fields_are_reported() {
    let mut siz_body = siz(8, 8, 8, 1);
    siz_body.push(0);
    let expounded = [0x42, 0x40, 0, 0x48, 0, 0x48, 0, 0x50, 0, 9];
    let cases: [(u16, Vec<u8>); 6] = [
        (markers::COD, [&COD[..], &[0]].concat()),
        (markers::COC, vec![0, 0, 1, 4, 4, 0, 1, 0]),
        (markers::QCD, expounded.to_vec()),
        (markers::QCC, [&[0][..], &expounded].concat()),
        (markers::RGN, vec![0, 0, 3, 0]),
        (markers::POC, vec![0, 0, 0, 1, 2, 1, 0, 0, 0, 0]),
    ];
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz_body);
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    assert_eq!(
        lenient(&b).warnings(),
        [Warning::BadSegmentLength {
            code: SIZ,
            offset: 2
        }]
    );
    for (code, body) in cases {
        // The case's segment in place of the main header's own COD or QCD,
        // or after them.
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8, 8, 8, 1));
        let mut at = b.len();
        seg(
            &mut b,
            markers::COD,
            if code == markers::COD { &body } else { &COD },
        );
        if code != markers::COD {
            at = b.len();
        }
        seg(
            &mut b,
            markers::QCD,
            if code == markers::QCD { &body } else { &QCD },
        );
        if !matches!(code, markers::COD | markers::QCD) {
            at = b.len();
            seg(&mut b, code, &body);
        }
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::BadSegmentLength { code, offset: at }],
            "{code:04X}"
        );
        Codestream::parse(&b, Mode::Strict).unwrap_err();

        let mut header = Vec::new();
        seg(&mut header, code, &body);
        let b = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
        assert_eq!(
            lenient(&b).warnings(),
            [Warning::BadSegmentLength {
                code,
                offset: main_header(1).len() + 12
            }],
            "{code:04X} in a tile-part header"
        );
    }
}

#[test]
fn probe_refuses_every_siz_parse_refuses() {
    let stream = |body: &[u8]| {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, body);
        seg(&mut b, markers::COD, &COD);
        seg(&mut b, markers::QCD, &QCD);
        eoc([b, tile_part(0, &[], &[0, 0], None)].concat())
    };
    let component = |b: &mut Vec<u8>, ssiz: u8, dx: u8| {
        let at = b.len() - 3;
        b[at..].copy_from_slice(&[ssiz, dx, 1]);
    };
    let mut cases = Vec::new();
    for (ssiz, dx) in [(7, 0), (0x7F, 1), (0x26, 1), (0x25, 1)] {
        let mut body = siz(8, 8, 8, 1);
        component(&mut body, ssiz, dx);
        cases.push(body);
    }
    // No components; a tile origin past the image's; 65536 tiles.
    cases.push(siz(8, 8, 8, 0));
    let mut grid = siz(8, 8, 8, 1);
    grid[30..34].copy_from_slice(&1u32.to_be_bytes());
    cases.push(grid);
    cases.push(siz(65535, 2, 1, 1));
    for (i, body) in cases.iter().enumerate() {
        let b = stream(body);
        let parsed = Codestream::parse(&b, Mode::Lenient).map(|cs| cs.info());
        assert_eq!(probe(&b), parsed, "case {i}");
    }
}

#[test]
fn a_probe_walks_a_damaged_main_header_as_a_parse_does() {
    // Each segment before COD in turn given a length three bytes too long:
    // SIZ, a comment, and a marker segment no part defines.
    let stream = |longer: usize| {
        let mut b = vec![0xFF, 0x4F];
        let mut starts = Vec::new();
        for (code, body) in [
            (SIZ, siz(8, 8, 8, 1)),
            (markers::COM, vec![0, 1, b'h', b'i']),
            (0xFF6B, vec![1, 2, 3]),
        ] {
            starts.push(b.len());
            seg(&mut b, code, &body);
        }
        b[starts[longer] + 3] += 3;
        seg(&mut b, markers::COD, &COD);
        seg(&mut b, markers::QCD, &QCD);
        eoc([b, tile_part(0, &[], &[0, 0], None)].concat())
    };
    for longer in 0..3 {
        let b = stream(longer);
        let cs = lenient(&b);
        assert!(
            cs.warnings()
                .iter()
                .any(|w| matches!(w, Warning::BadSegmentLength { .. })),
            "segment {longer}: {:?}",
            cs.warnings()
        );
        assert_eq!(probe(&b), Ok(cs.info()), "segment {longer}");
    }

    // A main header that ends before its COD is refused alike.
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    let b = eoc(b);
    assert_eq!(probe(&b), Err(lenient_err(&b)));
}

#[test]
fn a_probe_takes_the_limits_a_parse_takes() {
    // Wider than the default limits allow.
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(70_000, 8, 70_000, 1));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    let parse = |limits| Codestream::parse(&b, limits).map(|cs| cs.info());
    assert!(matches!(probe(&b), Err(Error::LimitExceeded { .. })));
    assert_eq!(probe(&b), parse(Limits::default()));
    let wide = Limits::default().max_width(70_000);
    assert_eq!(probe_with_limits(&b, wide).unwrap().width, 70_000);
    assert_eq!(probe_with_limits(&b, wide), parse(wide));
    let narrow = Limits::default().max_width(69_999);
    assert!(matches!(
        probe_with_limits(&b, narrow),
        Err(Error::LimitExceeded { .. })
    ));
    assert_eq!(probe_with_limits(&b, narrow), parse(narrow));
}

#[test]
fn a_probe_reports_the_first_cod_where_a_parse_takes_the_later() {
    let mut three = COD;
    three[2..4].copy_from_slice(&3u16.to_be_bytes());
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::COD, &three);
    seg(&mut b, markers::QCD, &QCD);
    let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
    let cs = lenient(&b);
    assert!(matches!(
        cs.warnings(),
        [Warning::DuplicateSegment {
            code: markers::COD,
            ..
        }]
    ));
    assert_eq!(cs.info().layers, 3);
    assert_eq!(probe(&b).unwrap().layers, 1);
}

/// T.801's marker segments (Table A.19) are present only where Rsiz flags
/// the Part 2 capability each carries, and a codestream that flags one is
/// refused. Where Rsiz flags none, as a Part 1 codestream's does, such a
/// segment is one this Recommendation does not specify, which a decoder
/// discards by its length (T.800 A.1): lenient mode skips it with a
/// warning that names Part 2, in a main or tile-part header, and decodes
/// the codestream as it would without it; strict mode refuses it, and a
/// probe reads past it.
#[test]
fn part_2_segments_are_skipped_by_their_length_where_rsiz_flags_no_part_2() {
    let codes = [
        0xFF70, 0xFF71, 0xFF72, 0xFF73, 0xFF74, 0xFF75, 0xFF76, 0xFF77, 0xFF78, 0xFF79, 0xFF5A,
        0xFF5B, 0xFF94,
    ];
    let plain = tiny_codestream();
    let grey = |b: &[u8], cs: &Codestream| {
        let image = crate::Decoder::new()
            .decode(cs, b, &crate::DecodeRequest::new())
            .unwrap();
        image.as_u8().unwrap().to_vec()
    };
    let want = grey(&plain, &lenient(&plain));
    for code in codes {
        // Before the main header's COD, so that a probe meets it too, and
        // in a tile-part header; with Rsiz 0, and with bit 15 alone, which
        // flags no capability.
        let mut main = vec![0xFF, 0x4F];
        seg(&mut main, SIZ, &siz(8, 8, 8, 1));
        let in_main = main.len();
        seg(&mut main, code, &[0, 0, 0]);
        seg(&mut main, markers::COD, &COD);
        seg(&mut main, markers::QCD, &QCD);
        let main = eoc([main, tile_part(0, &[], &[0, 0], None)].concat());
        let mut header = Vec::new();
        seg(&mut header, code, &[0, 0, 0]);
        let in_tile = main_header(1).len() + 12;
        let tile = eoc([main_header(1), tile_part(0, &header, &[0, 0], None)].concat());
        for (mut b, at) in [(main, in_main), (tile, in_tile)] {
            for rsiz in [0u16, 0x8000] {
                b[6..8].copy_from_slice(&rsiz.to_be_bytes());
                let skipped = Warning::UnknownMarker {
                    code,
                    offset: at,
                    defined_by: Some("Part 2"),
                };
                let cs = lenient(&b);
                let warned = std::slice::from_ref(&skipped);
                assert_eq!(cs.warnings(), warned, "{code:04X} at {at}");
                assert_eq!(grey(&b, &cs), want, "{code:04X} at {at}");
                assert_eq!(
                    Codestream::parse(&b, Mode::Strict).unwrap_err(),
                    Error::Strict(skipped),
                    "{code:04X} at {at}"
                );
                assert_eq!(probe(&b).unwrap().width, 8, "{code:04X} at {at}");
            }
            // An Rsiz that flags the capability is refused, in either mode.
            b[6..8].copy_from_slice(&0x8100u16.to_be_bytes());
            let flagged = Error::Unsupported("multiple component transformations (Part 2)");
            assert_eq!(refused(&b), flagged, "{code:04X} at {at}");
        }
    }
}
#[test]
fn part_2_capabilities_in_rsiz_are_refused() {
    let with_rsiz = |rsiz: u16| {
        let mut b = tiny_codestream();
        b[6..8].copy_from_slice(&rsiz.to_be_bytes());
        b
    };
    let b = with_rsiz(0x8001);
    let refused = Error::Unsupported("variable DC offsets (Part 2)");
    assert_eq!(lenient_err(&b), refused);
    assert_eq!(probe(&b), Err(refused));
    assert_eq!(
        lenient_err(&with_rsiz(0x8100)),
        Error::Unsupported("multiple component transformations (Part 2)")
    );
    // Bit 15 alone names no capability that changes decoding, and Rsiz
    // values below it are Part 1's profiles.
    for rsiz in [0x8000, 0x0001, 0x0307] {
        assert_eq!(lenient(&with_rsiz(rsiz)).warnings(), []);
    }
}

#[test]
fn comment_text_is_latin_9() {
    let comment = |registration, data: &[u8]| Comment {
        registration,
        data: data.to_vec(),
    };
    let latin = comment(1, b"caf\xE9 \xA4 \xA6\xA8\xB4\xB8\xBC\xBD\xBE \xA3");
    assert_eq!(
        latin.text().as_deref(),
        Some("caf\u{E9} \u{20AC} \u{160}\u{161}\u{17D}\u{17E}\u{152}\u{153}\u{178} \u{A3}")
    );
    let ascii = comment(1, b"pnj2k");
    assert!(matches!(
        ascii.text(),
        Some(std::borrow::Cow::Borrowed("pnj2k"))
    ));
    assert_eq!(comment(0, b"pnj2k").text(), None);
}

proptest::proptest! {
    /// Every component of a tile takes its parameters as T.800 A.6.1 orders
    /// them: the tile's COC, COD, the main header's COC, COD; the same for
    /// QCC and QCD; the tile's RGN, the main header's.
    #[test]
    fn tile_parameters_follow_t800_precedence(
        main_named in proptest::array::uniform4(proptest::array::uniform3(proptest::bool::ANY)),
        tile_named in proptest::array::uniform4(proptest::array::uniform3(proptest::bool::ANY)),
        tile_cod: bool,
        tile_qcd: bool,
    ) {
        // Each source is told apart by levels, guard bits or shift.
        let coding = |levels: u8| [0, 0, 0, 1, 0, levels, 4, 4, 0, 1];
        let style = |c: u8, levels: u8| vec![c, 0, levels, 4, 4, 0, 1];
        let quant = |guard: u8| {
            let mut q = vec![guard << 5];
            q.extend([9 << 3; 10]);
            q
        };
        let named = |out: &mut Vec<u8>, named: &[[bool; 3]; 4], levels, guard, shift| {
            for (c, &[coc, qcc, rgn]) in named.iter().enumerate() {
                let c = c as u8;
                if coc {
                    seg(out, markers::COC, &style(c, levels));
                }
                if qcc {
                    seg(out, markers::QCC, &[&[c][..], &quant(guard)].concat());
                }
                if rgn {
                    seg(out, markers::RGN, &[c, 0, shift]);
                }
            }
        };
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8, 8, 8, 4));
        seg(&mut b, markers::COD, &coding(0));
        seg(&mut b, markers::QCD, &quant(1));
        named(&mut b, &main_named, 1, 2, 5);
        let mut header = Vec::new();
        if tile_cod {
            seg(&mut header, markers::COD, &coding(2));
        }
        if tile_qcd {
            seg(&mut header, markers::QCD, &quant(3));
        }
        named(&mut header, &tile_named, 3, 4, 6);
        let b = eoc([b, tile_part(0, &header, &[0], None)].concat());
        let cs = lenient(&b);
        proptest::prop_assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
        let p = cs.tile_params(0);
        proptest::prop_assert_eq!(p.comps.len(), 4);
        let (mut fewest, mut fewest_main) = (u8::MAX, u8::MAX);
        for c in 0..4 {
            let ([main_coc, main_qcc, main_rgn], [coc, qcc, rgn]) = (main_named[c], tile_named[c]);
            let levels = if coc { 3 } else if tile_cod { 2 } else { u8::from(main_coc) };
            let guard = if qcc { 4 } else if tile_qcd { 3 } else if main_qcc { 2 } else { 1 };
            let shift = if rgn { 6 } else if main_rgn { 5 } else { 0 };
            let cp = &p.comps[c];
            proptest::prop_assert_eq!(
                (cp.style.levels, cp.quant.guard_bits, cp.roi_shift),
                (levels, guard, shift),
                "component {}", c
            );
            proptest::prop_assert_eq!(p.comps.iter().nth(c), Some(cp));
            let main = &cs.main_params.comps[c];
            proptest::prop_assert_eq!(
                (main.style.levels, main.quant.guard_bits, main.roi_shift),
                (u8::from(main_coc), if main_qcc { 2 } else { 1 }, if main_rgn { 5 } else { 0 }),
                "the main header's component {}", c
            );
            fewest = fewest.min(levels);
            fewest_main = fewest_main.min(main.style.levels);
        }
        proptest::prop_assert_eq!(p.comps.min_levels(), fewest);
        proptest::prop_assert_eq!(cs.main_params.comps.min_levels(), fewest_main);
        proptest::prop_assert_eq!(cs.max_reduce(), fewest);
    }
}

#[test]
fn max_reduce_counts_only_the_levels_components_take() {
    let cod = |levels: u8| [0, 0, 0, 1, 0, levels, 4, 4, 0, 1];
    let qcd = |levels: u8| {
        let mut q = vec![0x20, 8 << 3];
        q.extend(std::iter::repeat_n(9 << 3, 3 * usize::from(levels)));
        q
    };
    let header = |tiles: u32, main: &[u8]| {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8 * tiles, 8, 8, 1));
        seg(&mut b, markers::COD, &cod(0));
        seg(&mut b, markers::QCD, &qcd(2));
        b.extend_from_slice(main);
        b
    };
    // The main header's COC gives the only component one level; its COD's
    // none are no component's.
    let mut coc = Vec::new();
    seg(&mut coc, markers::COC, &[0, 0, 1, 4, 4, 0, 1]);
    let b = eoc([header(1, &coc), tile_part(0, &[], &[0, 0], None)].concat());
    assert_eq!(lenient(&b).max_reduce(), 1);
    // The same COC in the tile's own header.
    let b = eoc([header(1, &[]), tile_part(0, &coc, &[0, 0], None)].concat());
    assert_eq!(lenient(&b).max_reduce(), 1);
    // Every tile sets two levels of its own: the main header's are no
    // tile's.
    let mut two = Vec::new();
    seg(&mut two, markers::COD, &cod(2));
    let b = eoc([
        header(2, &[]),
        tile_part(0, &two, &[0, 0], None),
        tile_part(1, &two, &[0, 0], None),
    ]
    .concat());
    let cs = lenient(&b);
    assert_eq!(cs.max_reduce(), 2);
    let req = crate::DecodeRequest::new().reduce(2);
    crate::Decoder::new().decode(&cs, &b, &req).unwrap();
    // A tile that sets none keeps the main header's.
    let b = eoc([
        header(2, &[]),
        tile_part(0, &two, &[0, 0], None),
        tile_part(1, &[], &[0, 0], None),
    ]
    .concat());
    assert_eq!(lenient(&b).max_reduce(), 0);
}

/// `decoded_shape` refuses a reduction past the levels of a tile-component
/// the decode comes to, with the decode's error: not one of a tile the
/// region misses, and one the colour transform joins to those asked for.
#[test]
fn decoded_shape_refuses_the_reductions_a_decode_refuses() {
    use crate::{DecodeRequest, Decoder};
    let cod = |mct: u8, levels: u8| [0, 0, 0, 1, mct, levels, 4, 4, 0, 1];
    let mut qcd = vec![0x20];
    qcd.extend([9 << 3; 10]);
    let header = |tiles: u32, components: u16, mct: u8| {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(8 * tiles, 8, 8, components));
        seg(&mut b, markers::COD, &cod(mct, 3));
        seg(&mut b, markers::QCD, &qcd);
        b
    };
    let mut one = Vec::new();
    seg(&mut one, markers::COD, &cod(0, 1));
    // Three levels, but one in the second of three tiles.
    let tiles = eoc([
        header(3, 1, 0),
        tile_part(0, &[], &[0, 0], None),
        tile_part(1, &one, &[0, 0], None),
        tile_part(2, &[], &[0, 0], None),
    ]
    .concat());
    // Three levels, but one in the third component, which the colour
    // transform joins to the others, and then none joined.
    let mut coc = Vec::new();
    seg(&mut coc, markers::COC, &[2, 0, 1, 4, 4, 0, 1]);
    let own = |mct| {
        let packets = [0; 2 * 4 * 3];
        eoc([
            header(1, 3, mct),
            coc.clone(),
            tile_part(0, &[], &packets, None),
        ]
        .concat())
    };
    let whole = DecodeRequest::new;
    let first = || whole().components(0..1);
    // Each request with the most levels it can discard.
    let cases = [
        (&tiles, whole(), 1),
        (&tiles, whole().region(0, 0, 1, 1), 3),
        (&tiles, whole().region(1, 0, 1, 1), 1),
        (&own(0), whole(), 1),
        (&own(0), first(), 3),
        (&own(1), first(), 1),
    ];
    for (i, (data, req, most)) in cases.into_iter().enumerate() {
        let cs = lenient(data);
        for reduce in 0..=4 {
            let req = match i {
                // The region's first tile, at each reduction.
                1 => req.clone().region(0, 0, (8 >> reduce).max(1), 1),
                // Its second.
                2 => req.clone().region((8 >> reduce).max(1), 0, 1, 1),
                _ => req.clone(),
            }
            .reduce(reduce);
            let shape = cs.decoded_shape(&req);
            let image = Decoder::new().decode(&cs, data, &req);
            assert_eq!(
                shape.is_ok(),
                reduce <= most,
                "case {i}, {reduce}: {shape:?}"
            );
            let image = image.map(|i| (i.width(), i.height()));
            let shape = shape.map(|s| (s.width, s.height));
            assert_eq!(shape, image, "case {i}, {reduce}");
            #[cfg(feature = "rows")]
            assert_eq!(cs.mip_size(&req, 0), shape, "case {i}, {reduce}");
        }
    }
    // The main header alone, whose levels are every tile's.
    let cs = Codestream::parse_main_header(&tiles, Mode::Lenient).unwrap();
    cs.decoded_shape(&whole().reduce(3)).unwrap();
    cs.decoded_shape(&whole().reduce(4)).unwrap_err();
}

/// A 64x64 RGBA texture as the encoder writes it for Second Life, its
/// pixels drawn from `seed`.
fn texture(seed: u8) -> Vec<u8> {
    let rgba: Vec<u8> = (0..64 * 64u32)
        .flat_map(|i| [(i % 64 * 4) as u8 ^ seed, seed, (i / 64) as u8, 255])
        .collect();
    let image = crate::ImageRef::new(&rgba, 64, 64, 64 * 4, 4);
    crate::Encoder::new(crate::EncodeParams::second_life())
        .encode(&image)
        .unwrap()
}

#[test]
fn data_must_begin_with_every_byte_parsed() {
    let (a, b) = (texture(0), texture(200));
    let sot = |d: &[u8]| d.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
    assert_eq!(a[..sot(&a)], b[..sot(&b)], "the main headers differ");
    let n = 600.min(a.len()).min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let req = crate::DecodeRequest::new();
    let mut cs = lenient(a);
    let decode = |cs: &Codestream, data: &[u8]| crate::Decoder::new().decode(cs, data, &req).err();
    assert_eq!(decode(&cs, a), None);
    // Another texture with the same main header, cut to the same length.
    assert_eq!(decode(&cs, b), Some(Error::DataMismatch));
    assert_eq!(cs.reach(b).err(), Some(Error::DataMismatch));
    // A shorter prefix than was parsed.
    assert_eq!(decode(&cs, &a[..n - 1]), Some(Error::DataMismatch));
    // A longer one of the same data.
    let longer = texture(0);
    assert_eq!(decode(&cs, &longer), None);
    // Packets read by extend are not taken for another texture's.
    cs.extend(a).unwrap();
    assert_eq!(decode(&cs, b), Some(Error::DataMismatch));
    assert_eq!(cs.extend(b), Err(Error::DataMismatch));
}

#[test]
#[ignore = "times the data check against decodes: run with --release --ignored"]
fn the_data_check_costs_little_beside_a_decode() {
    let mut state = 1u32;
    let rgba: Vec<u8> = (0..1024 * 1024 * 4)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let image = crate::ImageRef::new(&rgba, 1024, 1024, 1024 * 4, 4);
    let params = crate::EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    let data = crate::Encoder::new(params).encode(&image).unwrap();
    assert!(data.len() > 1 << 20, "{} bytes", data.len());
    let mut decoder = crate::Decoder::new();
    for len in [600, 32 << 10, 1 << 20] {
        let prefix = &data[..len];
        let cs = lenient(prefix);
        let time = |f: &mut dyn FnMut()| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let checks = 100u32;
        let check = time(&mut || {
            for _ in 0..checks {
                cs.check_data(std::hint::black_box(prefix)).unwrap();
            }
        }) / checks;
        let decode = time(&mut || {
            decoder
                .decode(&cs, prefix, &crate::DecodeRequest::new())
                .unwrap();
        });
        let share = check.as_secs_f64() / decode.as_secs_f64();
        println!(
            "{len} bytes: check {check:?}, decode {decode:?}, {:.3}%",
            share * 100.0
        );
        assert!(share < 0.01, "{len} bytes: {:.3}%", share * 100.0);
    }
}

/// Each layer's end, read in one pass, is the shortest prefix that holds
/// the layer whole, as parsing every prefix finds it: here over tiles,
/// progressions and packed headers, every tile holding packets of each
/// layer.
#[test]
fn layer_ends_are_the_shortest_prefixes_holding_each_layer() {
    use crate::{
        EncodeParams, Encoder,
        encode::{ComponentRef, Components, Layer, Markers, Tiles},
    };

    let (w, h) = (48u32, 40u32);
    let px: Vec<u8> = (0..w * h).map(|i| (i * 37 % 251) as u8).collect();
    let comps = [ComponentRef::new(&*px, w, h, w as usize)];
    let layers = [Layer::Bytes(300), Layer::Bytes(900), Layer::All];
    for (progression, markers) in [
        (Progression::Lrcp, Markers::NONE),
        (Progression::Rpcl, Markers::EPH),
        (Progression::Pcrl, Markers::PPT),
        (Progression::Cprl, Markers::PPM),
    ] {
        let params = EncodeParams::builder()
            .tiles(Tiles::new(32, 24))
            .progression(progression)
            .markers(markers)
            .layers(&layers)
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode(&Components::new(w, h, &comps))
            .unwrap();
        let held = |n: usize| {
            let prefix = &bytes[..n];
            Codestream::parse(prefix, Mode::Lenient)
                .and_then(|cs| cs.reach(prefix))
                .ok()
                .and_then(|r| r.layers(0))
                .unwrap_or(0)
        };
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let ends = cs.layer_ends(&bytes).unwrap();
        assert_eq!(ends.len(), layers.len(), "{progression:?}");
        for (i, &end) in ends.iter().enumerate() {
            let layer = i as u16 + 1;
            let shortest = (0..=bytes.len()).find(|&n| held(n) >= layer).unwrap();
            assert_eq!(end as usize, shortest, "{progression:?} layer {layer}");
        }
    }
}

/// A codestream of one 8x8 tile whose main header holds SIZ with `siz`
/// and then `main`, and whose one tile-part's header holds `header`.
fn codestream_of(siz: &[u8], main: &[(u16, &[u8])], header: &[(u16, &[u8])]) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, siz);
    for &(code, body) in main {
        seg(&mut b, code, body);
    }
    let mut h = Vec::new();
    for &(code, body) in header {
        seg(&mut h, code, body);
    }
    eoc([b, tile_part(0, &h, &[0, 0], None)].concat())
}

/// [`codestream_of`] an 8x8 image of `components` 8-bit components.
fn codestream(components: u16, main: &[(u16, &[u8])], header: &[(u16, &[u8])]) -> Vec<u8> {
    codestream_of(&siz(8, 8, 8, components), main, header)
}

/// The COD and QCD of [`main_header`].
const BOTH: [(u16, &[u8]); 2] = [(markers::COD, &COD), (markers::QCD, &QCD)];

fn strict(data: &[u8]) -> Codestream {
    Codestream::parse(data, Mode::Strict).unwrap()
}

/// The error a parse fails with, which is one in either mode.
fn refused(data: &[u8]) -> Error {
    let err = lenient_err(data);
    assert_eq!(Codestream::parse(data, Mode::Strict).unwrap_err(), err);
    err
}

/// SIZ's fields at the ends of their ranges: Ssiz 1 to 38 bits with its
/// sign bit (T.800 Table A.11), XRsiz and YRsiz 1 to 255 and Csiz 1 to
/// 16 384, which Lsiz 41 to 49 190 holds (Table A.9).
#[test]
fn siz_fields_are_held_to_tables_a9_and_a11() {
    let with = |ssiz: u8, dx: u8, dy: u8| {
        let mut body = siz(8, 8, 8, 1);
        let at = body.len() - 3;
        body[at..].copy_from_slice(&[ssiz, dx, dy]);
        codestream_of(&body, &BOTH, &[])
    };
    for (ssiz, precision, signed) in [
        (0x00, 1, false),
        (0x25, 38, false),
        (0x80, 1, true),
        (0xA5, 38, true),
    ] {
        let b = with(ssiz, 1, 1);
        let cs = strict(&b);
        let want = Component {
            precision,
            signed,
            dx: 1,
            dy: 1,
        };
        assert_eq!(cs.components(), [want], "Ssiz {ssiz:#04X}");
        assert_eq!(probe(&b).unwrap().precision, precision);
    }
    for ssiz in [0x26, 0x7F, 0xA6, 0xFF] {
        let b = with(ssiz, 1, 1);
        let want = Error::Invalid {
            what: "SIZ component precision",
            offset: 2,
        };
        assert_eq!(refused(&b), want, "Ssiz {ssiz:#04X}");
        assert_eq!(probe(&b), Err(want));
    }
    let cs = strict(&with(7, 255, 255));
    assert_eq!((cs.components()[0].dx, cs.components()[0].dy), (255, 255));
    for (dx, dy) in [(0, 1), (1, 0)] {
        let want = Error::Invalid {
            what: "SIZ component subsampling",
            offset: 2,
        };
        assert_eq!(refused(&with(7, dx, dy)), want);
    }

    let b = codestream(1, &BOTH, &[]);
    assert_eq!(u16_at(&b, 4), Some(41));
    assert_eq!(strict(&b).components().len(), 1);
    let b = codestream(16384, &BOTH, &[]);
    assert_eq!(u16_at(&b, 4), Some(49190));
    assert_eq!(strict(&b).components().len(), 16384);
    assert_eq!(probe(&b).unwrap().components, 16384);
    for count in [0, 16385] {
        let b = codestream(count, &BOTH, &[]);
        let want = Error::Invalid {
            what: "SIZ component count",
            offset: 2,
        };
        assert_eq!(refused(&b), want, "Csiz {count}");
        assert_eq!(probe(&b), Err(want));
    }
}

/// Isot numbers tiles 0 to 65 534 (T.800 Table A.5), so an image has at
/// most 65 535: one more is no codestream's, and fewer than the default
/// `Limits::max_tiles` are a limit's to refuse.
#[test]
fn an_image_has_at_most_the_tiles_isot_numbers() {
    let header = |width: u32, height: u32| {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(width, height, 1, 1));
        seg(&mut b, markers::COD, &COD);
        seg(&mut b, markers::QCD, &QCD);
        b
    };
    // 255 by 257 tiles of one sample: 65 535.
    let most = header(255, 257);
    let b = eoc([most.clone(), tile_part(65534, &[], &[0, 0], None)].concat());
    let cs = lenient(&b);
    assert_eq!(cs.info().tiles, 65535);
    assert_eq!(probe(&b).unwrap().tiles, 65535);
    assert_eq!(cs.tile_parts.len(), 1);
    assert_eq!(cs.tiles[65534].as_ref().unwrap().parts, [0]);
    assert!(
        !cs.warnings()
            .iter()
            .any(|w| matches!(w, Warning::BadTileIndex { .. })),
        "{:?}",
        cs.warnings()
    );
    // Isot 65 535 names no tile of it.
    let past = eoc([most.clone(), tile_part(65535, &[], &[0, 0], None)].concat());
    let at = most.len();
    assert!(
        lenient(&past)
            .warnings()
            .contains(&Warning::BadTileIndex { offset: at })
    );
    // 256 by 256 tiles: 65 536.
    let b = eoc([header(256, 256), tile_part(0, &[], &[0, 0], None)].concat());
    let want = Error::Invalid {
        what: "SIZ tile count",
        offset: 2,
    };
    assert_eq!(refused(&b), want);
    assert_eq!(probe(&b), Err(want));
    // The limit refuses what it is set below.
    let fewer = Limits::default().max_tiles(65534);
    let b = eoc(most);
    assert_eq!(
        Codestream::parse(&b, fewer).unwrap_err(),
        Error::LimitExceeded {
            what: "tile count",
            value: 65535,
            limit: 65534
        }
    );
}

/// The order a tile's packets take: its progression volumes' where it has
/// any, and its coding style's otherwise.
fn orders(p: &TileParams) -> Vec<Progression> {
    if p.pocs.is_empty() {
        vec![p.progression]
    } else {
        p.pocs.iter().map(|v| v.progression).collect()
    }
}

/// A tile's progression order is its tile-part header's POC's, else the
/// main header's POC's, else its tile-part header's COD's, else the main
/// header's COD's (T.800 A.6.6).
#[test]
fn the_progression_order_follows_t800_precedence() {
    use Progression::{Cprl, Lrcp, Rlcp, Rpcl};
    let cod = |order: u8| [0, order, 0, 1, 0, 1, 4, 4, 0, 1];
    // Every packet of a tile of one layer, two resolutions and a component.
    let poc = |order: u8| [0, 0, 0, 1, 2, 1, order];
    for (main_poc, want) in [
        (false, [Lrcp, Rpcl, Cprl, Cprl]),
        (true, [Rlcp, Rlcp, Cprl, Cprl]),
    ] {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(32, 8, 8, 1));
        seg(&mut b, markers::COD, &cod(0));
        seg(&mut b, markers::QCD, &QCD);
        if main_poc {
            seg(&mut b, markers::POC, &poc(1));
        }
        // Tile 0 sets nothing; tile 1 a COD; tile 2 a COD and a POC; tile 3
        // a POC.
        let mut tile_cod = Vec::new();
        seg(&mut tile_cod, markers::COD, &cod(2));
        let mut tile_poc = Vec::new();
        seg(&mut tile_poc, markers::POC, &poc(4));
        let headers = [
            Vec::new(),
            tile_cod.clone(),
            [tile_cod, tile_poc.clone()].concat(),
            tile_poc,
        ];
        for (t, header) in headers.iter().enumerate() {
            b.extend(tile_part(t as u16, header, &[0, 0], None));
        }
        let cs = strict(&eoc(b));
        for (t, want) in want.into_iter().enumerate() {
            assert_eq!(
                orders(cs.tile_params(t as u32)),
                [want],
                "tile {t}, main POC {main_poc}"
            );
        }
    }
}

/// A tile's later tile-part headers may hold a POC too, one a header,
/// whose progressions follow those of the headers before it (T.800 A.6.6).
#[test]
fn a_poc_in_a_later_tile_part_header_adds_its_progressions() {
    let mut first = Vec::new();
    seg(&mut first, markers::POC, &[0, 0, 0, 1, 1, 1, 1]);
    let mut second = Vec::new();
    seg(&mut second, markers::POC, &[1, 0, 0, 1, 2, 1, 2]);
    let mut b = main_header(1);
    // The main header's POC is no part of a tile that has its own.
    seg(&mut b, markers::POC, &[0, 0, 0, 1, 2, 1, 4]);
    let b = eoc([
        b,
        tile_part(0, &first, &[0], None),
        part_index(tile_part(0, &second, &[0], None), 1),
    ]
    .concat());
    let cs = strict(&b);
    let p = cs.tile_params(0);
    assert_eq!(orders(p), [Progression::Rlcp, Progression::Rpcl]);
    let bounds: Vec<_> = p.pocs.iter().map(|v| (v.res_start, v.res_end)).collect();
    assert_eq!(bounds, [(0, 1), (1, 2)]);
    assert_eq!(cs.tiles[0].as_ref().unwrap().parts, [0, 1]);
}

/// A tile whose progressions a POC marker segment describes holds one in
/// its first tile-part's header (T.800 A.6.6, B.12.3), whatever the main
/// header holds: one that first comes in a later tile-part's header is
/// warned of as misplaced, which strict mode refuses, and is taken all the
/// same.
#[test]
fn a_tiles_first_poc_comes_in_its_first_tile_part_header() {
    let mut later = Vec::new();
    seg(&mut later, POC, &[0, 0, 0, 1, 2, 1, 1]);
    for main_poc in [false, true] {
        let mut b = main_header(1);
        if main_poc {
            seg(&mut b, POC, &[0, 0, 0, 1, 2, 1, 4]);
        }
        let first = tile_part(0, &[], &[0], None);
        let at = b.len() + first.len() + 12;
        let b = eoc([b, first, part_index(tile_part(0, &later, &[0], None), 1)].concat());
        let misplaced = Warning::MisplacedMarker {
            code: POC,
            offset: at,
        };
        let cs = lenient(&b);
        assert_eq!(
            cs.warnings(),
            std::slice::from_ref(&misplaced),
            "{main_poc}"
        );
        assert_eq!(orders(cs.tile_params(0)), [Progression::Rlcp], "{main_poc}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(misplaced),
            "{main_poc}"
        );
    }
}

/// `b`, an encode of one tile whose main header holds a POC marker
/// segment, with that segment taken out, each tile-part's count of its
/// tile's tile-parts (TNsot) cleared, and `pocs[i]`, where it gives one, a
/// POC marker segment's body, put in the header of tile-part `i`.
fn pocs_moved(b: &[u8], pocs: &[Option<&[u8]>]) -> Vec<u8> {
    let (main, parts, tail) = tile_parts_of(b);
    let mut out = main[..2].to_vec();
    let mut at = 2;
    let mut held = false;
    while at < main.len() {
        let code = u16::from_be_bytes([main[at], main[at + 1]]);
        let end = at + 2 + usize::from(u16::from_be_bytes([main[at + 2], main[at + 3]]));
        if code == POC {
            held = true;
        } else {
            out.extend_from_slice(&main[at..end]);
        }
        at = end;
    }
    assert!(held, "a main header that holds POC");
    for (i, (_, part)) in parts.iter().enumerate() {
        let mut tp = part[..12].to_vec();
        tp[11] = 0;
        if let Some(Some(body)) = pocs.get(i) {
            seg(&mut tp, POC, body);
        }
        tp.extend_from_slice(&part[12..]);
        let len = tp.len() as u32;
        tp[6..10].copy_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&tp);
    }
    out.extend_from_slice(tail);
    out
}

/// Each progression a tile follows is described in a tile-part header
/// before any of its packets appear (T.800 A.6.6, B.12.3). Here a tile of
/// two layers follows LRCP through layer 0 and RLCP through layer 1. Its
/// progressions described in the tile-parts that hold their packets, or
/// before, decode strictly; RLCP's described in a later tile-part than the
/// one that holds its packets is a fault strict mode finds as it reads
/// them, naming that POC marker segment, and lenient mode decodes the
/// codestream as before, with no warning.
#[test]
fn a_progression_is_described_before_its_packets() {
    use crate::encode::{Layer, ProgressionChange, TileParts};
    let (w, h) = (32u32, 32u32);
    let px: Vec<u8> = (0..w * h).map(|i| (i * 7 % 251 + i / 37) as u8).collect();
    let image = crate::ImageRef::new(&px, w, h, w as usize, 1);
    let encode = |tile_parts: TileParts| {
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .levels(2)
            .layers(&[Layer::Bytes(300), Layer::All])
            .tile_parts(tile_parts)
            .progression_changes(&[
                ProgressionChange::new(Progression::Lrcp, 0..33, 0..1, 1),
                ProgressionChange::new(Progression::Rlcp, 0..33, 0..1, 2),
            ])
            .build()
            .unwrap();
        crate::Encoder::new(params).encode(&image).unwrap()
    };
    let lrcp: &[u8] = &[0, 0, 0, 1, 33, 1, 0];
    let rlcp: &[u8] = &[0, 0, 0, 2, 33, 1, 1];
    let both: &[u8] = &[lrcp, rlcp].concat();
    let decode = |b: &[u8], mode: Mode| {
        let cs = Codestream::parse(b, mode).unwrap();
        let req = crate::DecodeRequest::new();
        let image = crate::Decoder::new().decode(&cs, b, &req)?;
        assert!(image.as_u8().unwrap() == px, "{mode:?}");
        Ok::<_, Error>(image.warnings().to_vec())
    };
    // A tile-part a layer: each described in its own (T.800 Figure
    // B.15b), or both in the first and RLCP again in the second.
    let layers = encode(TileParts::Layers);
    for pocs in [[Some(lrcp), Some(rlcp)], [Some(both), Some(rlcp)]] {
        let b = pocs_moved(&layers, &pocs);
        assert_eq!(decode(&b, Mode::Strict), Ok(vec![]), "{pocs:?}");
    }
    // One tile-part holding every packet, LRCP described in its header,
    // then one of no packets whose header describes RLCP.
    let one = pocs_moved(&encode(TileParts::One), &[Some(lrcp)]);
    let mut late = Vec::new();
    seg(&mut late, POC, rlcp);
    let at = one.len() - 2 + 12;
    let mut b = one[..one.len() - 2].to_vec();
    b.extend(part_index(tile_part(0, &late, &[], None), 1));
    let b = eoc(b);
    assert_eq!(strict(&b).warnings(), []);
    assert_eq!(decode(&b, Mode::Lenient), Ok(vec![]));
    assert_eq!(
        decode(&b, Mode::Strict),
        Err(Error::Strict(Warning::MisplacedMarker {
            code: POC,
            offset: at
        }))
    );
}

/// CSpoc and CEpoc are 8 bits each for fewer than 257 components and 16
/// from there, so that Lpoc counts 7 or 9 bytes a progression (T.800
/// Table A.32), and a CEpoc of 0 is 256 at either width.
#[test]
fn poc_component_bounds_widen_at_257_components() {
    let with = |components: u16, poc: &[u8]| {
        codestream(components, &[BOTH[0], BOTH[1], (markers::POC, poc)], &[])
    };
    // Components 255 to the 256th.
    let b = with(256, &[0, 255, 0, 1, 2, 0, 0]);
    let p = strict(&b).tile_params(0).pocs[0];
    assert_eq!((p.comp_start, p.comp_end), (255, 256));
    // Components 256 to the 257th.
    let b = with(257, &[0, 1, 0, 0, 1, 2, 1, 1, 0]);
    let p = strict(&b).tile_params(0).pocs[0];
    assert_eq!((p.comp_start, p.comp_end), (256, 257));
    assert_eq!((p.res_start, p.res_end, p.layer_end), (0, 2, 1));
    // Components 255 to the 256th of 257, by a CEpoc of 0.
    let b = with(257, &[0, 0, 255, 0, 1, 2, 0, 0, 0]);
    let p = strict(&b).tile_params(0).pocs[0];
    assert_eq!((p.comp_start, p.comp_end), (255, 256));
    // Two progressions of 7 bytes are two for 256 components, and no
    // whole number of 9 for 257.
    let two = [0, 0, 0, 1, 1, 1, 0, 1, 0, 0, 1, 2, 1, 0];
    assert_eq!(strict(&with(256, &two)).tile_params(0).pocs.len(), 2);
    let b = with(257, &two);
    let at = b.len() - 2 - tile_part(0, &[], &[0, 0], None).len() - (4 + two.len());
    assert_eq!(
        lenient(&b).warnings(),
        [Warning::BadSegmentLength {
            code: markers::POC,
            offset: at
        }]
    );
}

/// Ccoc, Cqcc and Crgn are 8 bits for fewer than 257 components and 16
/// from there, which Lcoc, Lqcc and Lrgn count (T.800 Tables A.22, A.24
/// and A.31): the same fields after either name a component alike.
#[test]
fn component_indices_widen_at_257_components() {
    // Two levels and 32x32 code-blocks; three guard bits; a shift of 9.
    let style = [0, 2, 3, 3, 0, 1];
    let quant = [
        0x60,
        8 << 3,
        9 << 3,
        9 << 3,
        10 << 3,
        9 << 3,
        9 << 3,
        10 << 3,
    ];
    let region = [0, 9];
    for (components, index) in [(256u16, &[255u8][..]), (257, &[1, 0])] {
        let named = |fields: &[u8]| [index, fields].concat();
        let (coc, qcc, rgn) = (named(&style), named(&quant), named(&region));
        // Lcoc 9 or 10, Lqcc 5 + 3 NL or 6 + 3 NL, Lrgn 5 or 6.
        let wide = index.len();
        assert_eq!(
            (coc.len() + 2, qcc.len() + 2, rgn.len() + 2),
            (8 + wide, 10 + wide, 4 + wide)
        );
        let named: [(u16, &[u8]); 3] = [
            (markers::COC, &coc),
            (markers::QCC, &qcc),
            (markers::RGN, &rgn),
        ];
        for in_tile in [false, true] {
            let b = if in_tile {
                codestream(components, &BOTH, &named)
            } else {
                codestream(components, &[&BOTH[..], &named[..]].concat(), &[])
            };
            let cs = strict(&b);
            let p = cs.tile_params(0);
            let c = usize::from(components) - 1;
            let at = format!("{components} components, in a tile-part header: {in_tile}");
            let cp = &p.comps[c];
            assert_eq!(
                (cp.style.levels, cp.style.xcb, cp.style.ycb),
                (2, 5, 5),
                "{at}"
            );
            assert_eq!((cp.quant.guard_bits, cp.quant.steps.len()), (3, 7), "{at}");
            assert_eq!(cp.roi_shift, 9, "{at}");
            // No other component takes them.
            for other in [0, 1, c - 1] {
                let cp = &p.comps[other];
                assert_eq!(
                    (cp.style.levels, cp.quant.guard_bits, cp.roi_shift),
                    (1, 1, 0),
                    "{at}, component {other}"
                );
            }
        }
    }
}

/// Scod's bits 1 and 2 say whether SOP marker segments may be used and
/// whether EPH markers are (T.800 Table A.13), and a tile's COD is used
/// for it in place of the main header's (A.6.1).
#[test]
fn scod_sop_and_eph_bits_are_read_tile_over_main() {
    let cod = |scod: u8| [scod, 0, 0, 1, 0, 1, 4, 4, 0, 1];
    for (scod, sop, eph) in [
        (0x00, false, false),
        (0x02, true, false),
        (0x04, false, true),
        (0x06, true, true),
    ] {
        let b = codestream(1, &[(markers::COD, &cod(scod)), BOTH[1]], &[]);
        let cs = strict(&b);
        let p = cs.tile_params(0);
        assert_eq!((p.sop, p.eph), (sop, eph), "Scod {scod:#04X}");
    }
    for (main, tile, want) in [
        (0x02, 0x04, (false, true)),
        (0x06, 0x00, (false, false)),
        (0x00, 0x06, (true, true)),
    ] {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, SIZ, &siz(16, 8, 8, 1));
        seg(&mut b, markers::COD, &cod(main));
        seg(&mut b, markers::QCD, &QCD);
        let mut header = Vec::new();
        seg(&mut header, markers::COD, &cod(tile));
        let b = eoc([
            b,
            tile_part(0, &[], &[0, 0], None),
            tile_part(1, &header, &[0, 0], None),
        ]
        .concat());
        let cs = strict(&b);
        let (p0, p1) = (cs.tile_params(0), cs.tile_params(1));
        assert_eq!((p0.sop, p0.eph), (main & 2 != 0, main & 4 != 0));
        assert_eq!((p1.sop, p1.eph), want, "main {main:#04X}, tile {tile:#04X}");
    }
}

/// A main header's marker segments are not a tile-part header's (T.800
/// Table A.2): TLM, PLM, PPM and CRG there are each skipped.
#[test]
fn main_header_segments_in_a_tile_part_header_are_misplaced() {
    for (code, body) in [
        (markers::TLM, &[0, 0x40, 0, 0, 0, 16][..]),
        (markers::PLM, &[0, 1, 2]),
        (PPM, &[0, 0, 0, 0, 1, 0]),
        (markers::CRG, &[0, 0, 0, 0]),
    ] {
        let b = codestream(1, &BOTH, &[(code, body)]);
        let at = main_header(1).len() + 12;
        let want = Warning::MisplacedMarker { code, offset: at };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&want), "{code:04X}");
        assert!(cs.ppm.is_empty() && cs.tile_parts[0].ppm.is_empty());
        assert_eq!(cs.tile_parts.len(), 1);
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(want)
        );
    }
}

/// A main header's CRG gives each component's registration offset, Xcrg
/// then Ycrg (T.800 Table A.42). One that does not hold an offset for
/// each component, or a second one, is left unread: the offsets change no
/// sample, and a decode places every component where the grid does.
#[test]
fn registration_offsets_are_read_from_crg() {
    let two = [0, 1, 0x80, 0, 0xFF, 0xFF, 0, 0];
    let b = codestream(2, &[BOTH[0], BOTH[1], (markers::CRG, &two)], &[]);
    assert_eq!(strict(&b).registration(), [(1, 0x8000), (0xFFFF, 0)]);
    assert_eq!(strict(&codestream(2, &BOTH, &[])).registration(), []);
    let found = |b: &[u8], nth: usize| {
        let at = |i: usize| b[i..].starts_with(&markers::CRG.to_be_bytes());
        (0..b.len()).filter(|&i| at(i)).nth(nth).unwrap()
    };
    // Offsets for one component, or for three, of two.
    for body in [&two[..4], &[0; 12]] {
        let b = codestream(2, &[BOTH[0], BOTH[1], (markers::CRG, body)], &[]);
        let want = Warning::BadSegmentLength {
            code: markers::CRG,
            offset: found(&b, 0),
        };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&want));
        assert_eq!(cs.registration(), []);
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(want)
        );
    }
    // A second one: the first one's offsets stand.
    let main = [
        BOTH[0],
        (markers::CRG, &two[..]),
        BOTH[1],
        (markers::CRG, &[0; 8]),
    ];
    let b = codestream(2, &main, &[]);
    let want = Warning::DuplicateSegment {
        code: markers::CRG,
        offset: found(&b, 1),
    };
    let cs = lenient(&b);
    assert_eq!(cs.warnings(), std::slice::from_ref(&want));
    assert_eq!(cs.registration(), [(1, 0x8000), (0xFFFF, 0)]);
    assert_eq!(
        Codestream::parse(&b, Mode::Strict).unwrap_err(),
        Error::Strict(want)
    );
}

/// A tile-part header's PPT and PLT are not a main header's (T.800 Table
/// A.2): there each is skipped, and the segment before it keeps its
/// length, whether the header's last or not.
#[test]
fn tile_part_header_segments_in_a_main_header_are_misplaced() {
    for (code, body) in [(PPT, &[0, 0][..]), (PLT, &[0, 1])] {
        for last in [false, true] {
            let mut b = vec![0xFF, 0x4F];
            seg(&mut b, SIZ, &siz(8, 8, 8, 1));
            seg(&mut b, markers::COD, &COD);
            if last {
                seg(&mut b, markers::QCD, &QCD);
            }
            let at = b.len();
            seg(&mut b, code, body);
            if !last {
                seg(&mut b, markers::QCD, &QCD);
            }
            b.extend(tile_part(0, &[], &[0], None));
            let b = eoc(b);
            let want = Warning::MisplacedMarker { code, offset: at };
            let cs = lenient(&b);
            assert_eq!(cs.warnings(), std::slice::from_ref(&want), "{code:04X}");
            assert_eq!(cs.tile_parts.len(), 1);
            assert_eq!(
                Codestream::parse(&b, Mode::Strict).unwrap_err(),
                Error::Strict(want)
            );
        }
    }
}

/// Misplaced segments one after another are each skipped by their
/// lengths, and what a skipped one holds is not read: a PPT whose bytes
/// look like a COD of five levels leaves the header's own.
#[test]
fn misplaced_segments_in_a_row_are_each_skipped() {
    let mut b = main_header(1);
    let first = b.len();
    let mut looks_like_cod = vec![0];
    seg(
        &mut looks_like_cod,
        markers::COD,
        &[0, 0, 0, 1, 0, 5, 4, 4, 0, 1],
    );
    seg(&mut b, PPT, &looks_like_cod);
    let second = b.len();
    seg(&mut b, PLT, &[0, 1]);
    b.extend(tile_part(0, &[], &[0], None));
    let cs = lenient(&eoc(b));
    assert_eq!(
        cs.warnings(),
        [
            Warning::MisplacedMarker {
                code: PPT,
                offset: first
            },
            Warning::MisplacedMarker {
                code: PLT,
                offset: second
            },
        ]
    );
    assert_eq!(cs.tile_params(0).comps[0].style.levels, COD[5]);
}

/// A main header's last segment ends on SOT whatever its bytes look
/// like: packed packet headers that read as a COD ending on a marker are
/// the PPM's own.
#[test]
fn a_last_segment_holding_marker_like_bytes_ends_at_its_length() {
    let mut b = main_header(1);
    let mut body = vec![0, 0, 0, 0, 14];
    seg(&mut body, markers::COD, &[0, 0, 0, 1, 0, 5, 4, 4, 0, 1]);
    seg(&mut b, PPM, &body);
    b.extend(tile_part(0, &[], &[], None));
    let cs = Codestream::parse(&eoc(b), Mode::Strict).unwrap();
    assert_eq!(cs.warnings(), []);
    assert_eq!(cs.tile_params(0).comps[0].style.levels, COD[5]);
}

/// A length that runs over the next segment and ends on a misplaced one
/// is still wrong: the segment ends at the main header segment within it
/// that ends on a marker, which is read.
#[test]
fn a_length_ending_on_a_misplaced_segment_past_another_is_wrong() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    let cod = b.len();
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    let ppt = b.len();
    seg(&mut b, PPT, &[0, 0]);
    b.extend(tile_part(0, &[], &[0], None));
    let mut b = eoc(b);
    let over = (ppt - cod - 2) as u16;
    b[cod + 2..cod + 4].copy_from_slice(&over.to_be_bytes());
    let cs = lenient(&b);
    assert_eq!(
        cs.warnings(),
        [
            Warning::BadSegmentLength {
                code: markers::COD,
                offset: cod
            },
            Warning::MisplacedMarker {
                code: PPT,
                offset: ppt
            },
        ]
    );
    assert_eq!(cs.tile_parts.len(), 1);
}

/// COD, COC, QCD, QCC and RGN are for a tile's first tile-part header
/// alone (T.800 A.6.1 to A.6.5): in a later one each is skipped, and the
/// tile keeps the parameters it had.
#[test]
fn coding_segments_in_a_later_tile_part_header_are_misplaced() {
    let mut quant = vec![0x60];
    quant.extend([9 << 3; 4]);
    let cases: [(u16, Vec<u8>); 5] = [
        (markers::COD, vec![0, 2, 0, 1, 0, 0, 4, 4, 0, 1]),
        (markers::COC, vec![0, 0, 0, 4, 4, 0, 1]),
        (markers::QCD, quant.clone()),
        (markers::QCC, [&[0][..], &quant].concat()),
        (markers::RGN, vec![0, 0, 9]),
    ];
    for (code, body) in cases {
        let first = tile_part(0, &[], &[0], None);
        let mut header = Vec::new();
        seg(&mut header, code, &body);
        let at = main_header(1).len() + first.len() + 12;
        let b = eoc([
            main_header(1),
            first,
            part_index(tile_part(0, &header, &[0], None), 1),
        ]
        .concat());
        let want = Warning::MisplacedMarker { code, offset: at };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&want), "{code:04X}");
        assert_eq!(cs.tiles[0].as_ref().unwrap().parts, [0, 1]);
        let p = cs.tile_params(0);
        let cp = &p.comps[0];
        assert_eq!(
            (
                p.progression,
                cp.style.levels,
                cp.quant.guard_bits,
                cp.roi_shift
            ),
            (Progression::Lrcp, 1, 1, 0),
            "{code:04X}"
        );
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(want)
        );
        // In the first tile-part's header, none is out of place.
        let b = eoc([main_header(1), tile_part(0, &header, &[0], None)].concat());
        assert!(strict(&b).warnings().is_empty(), "{code:04X}");
    }
}

/// Packet headers are packed in PPM marker segments or in PPT, never
/// both in one codestream (T.800 Table A.2).
#[test]
fn ppm_and_ppt_together_are_refused() {
    let ppm: (u16, &[u8]) = (PPM, &[0, 0, 0, 0, 2, 0, 0]);
    let ppt: (u16, &[u8]) = (PPT, &[0, 0, 0]);
    let b = codestream(1, &[BOTH[0], BOTH[1], ppm], &[ppt]);
    assert_eq!(
        refused(&b),
        Error::Invalid {
            what: "PPM and PPT together",
            offset: 0
        }
    );
    // Either alone is allowed.
    assert_eq!(
        strict(&codestream(1, &[BOTH[0], BOTH[1], ppm], &[]))
            .ppm
            .len(),
        1
    );
    let cs = strict(&codestream(1, &BOTH, &[ppt]));
    assert_eq!(cs.tiles[0].as_ref().unwrap().ppt.len(), 1);
}

/// A main header holds a QCD (T.800 Table A.2), and SIZ comes straight
/// after SOC (A.5.1).
#[test]
fn a_main_header_without_qcd_or_with_siz_late_is_refused() {
    let none = Error::Invalid {
        what: "main header without QCD",
        offset: 0,
    };
    assert_eq!(refused(&codestream(1, &[BOTH[0]], &[])), none);
    // A QCC for the one component stands in for no QCD, nor does a
    // tile-part header's.
    let qcc = [&[0][..], &QCD].concat();
    let b = codestream(1, &[BOTH[0], (markers::QCC, &qcc)], &[]);
    assert_eq!(refused(&b), none);
    assert_eq!(refused(&codestream(1, &[BOTH[0]], &[BOTH[1]])), none);

    for (code, body) in [(COM, &[0, 1, b'h', b'i'][..]), (markers::COD, &COD)] {
        let mut b = vec![0xFF, 0x4F];
        seg(&mut b, code, body);
        b.extend_from_slice(&main_header(1)[2..]);
        let b = eoc([b, tile_part(0, &[], &[0, 0], None)].concat());
        let late = Error::Invalid {
            what: "SIZ must follow SOC",
            offset: 2,
        };
        assert_eq!(refused(&b), late, "{code:04X}");
    }
}

/// What Part 2 puts in Part 1's own marker segments is refused in either
/// mode, in a main header or a tile-part's: Scod's bits 3 to 5 (T.801
/// Table A.5), an array-based component transformation (Table A.8), a
/// transformation kernel past 1 (Table A.10), a quantisation style past
/// scalar expounded (Table A.12) and a region of interest that is no
/// maximum shift (Table A.16).
#[test]
fn part_2_values_in_part_1_segments_are_refused() {
    let mut cases: Vec<(u16, Vec<u8>, &str)> = Vec::new();
    for bit in 3..6 {
        cases.push((
            markers::COD,
            vec![1 << bit, 0, 0, 1, 0, 1, 4, 4, 0, 1],
            "coding style options outside Part 1",
        ));
    }
    cases.push((
        markers::COD,
        vec![0, 0, 0, 1, 2, 1, 4, 4, 0, 1],
        "array-based component transforms (Part 2)",
    ));
    for kernel in [2, 3, 255] {
        let what = "wavelet kernels other than 9/7 and 5/3 (Part 2)";
        cases.push((markers::COD, vec![0, 0, 0, 1, 0, 1, 4, 4, 0, kernel], what));
        cases.push((markers::COC, vec![0, 0, 1, 4, 4, 0, kernel], what));
    }
    for style in [3u8, 4, 5, 9, 10] {
        let what = "quantisation styles outside Part 1";
        let sqcd = 0x20 | style;
        cases.push((markers::QCD, vec![sqcd, 0x48, 0, 0x48, 0], what));
        cases.push((markers::QCC, vec![0, sqcd, 0x48, 0, 0x48, 0], what));
    }
    for srgn in [1, 2] {
        let mut body = vec![0, srgn];
        body.extend([0; 16]);
        cases.push((
            markers::RGN,
            body,
            "region-of-interest styles other than maxshift (Part 2)",
        ));
    }
    for (code, body, what) in cases {
        let want = Error::Unsupported(what);
        // In place of the main header's own COD or QCD, or after them.
        let cod: &[u8] = if code == markers::COD { &body } else { &COD };
        let qcd: &[u8] = if code == markers::QCD { &body } else { &QCD };
        let mut main: Vec<(u16, &[u8])> = vec![(markers::COD, cod), (markers::QCD, qcd)];
        if !matches!(code, markers::COD | markers::QCD) {
            main.push((code, &*body));
        }
        let at = format!("{code:04X} {body:?}");
        assert_eq!(refused(&codestream(1, &main, &[])), want, "{at}");
        let b = codestream(1, &BOTH, &[(code, &*body)]);
        assert_eq!(refused(&b), want, "{at}, in a tile-part header");
    }
}

/// Code-block style bit 6, which T.814 takes for its block coder, is read
/// in a COD or a COC, in a main header or a tile-part's, and warned of
/// where neither Rsiz nor a CAP marker segment declares it (T.814 A.2,
/// A.3). So it is with bit 7, which lets a tile-component hold Part 1's
/// code-blocks among its HT ones; bit 7 alone is refused.
#[test]
fn part_15_code_block_styles_are_read_or_refused() {
    let headers = |style: u8| {
        let cod = [0, 0, 0, 1, 0, 1, 4, 4, style, 1];
        let coc = [0, 0, 1, 4, 4, style, 1];
        [
            codestream(1, &[(markers::COD, &cod), BOTH[1]], &[]),
            codestream(1, &[BOTH[0], BOTH[1], (markers::COC, &coc)], &[]),
            codestream(1, &BOTH, &[(markers::COD, &cod)]),
            codestream(1, &BOTH, &[(markers::COC, &coc)]),
        ]
    };
    for given in [0x40, 0xC0] {
        for b in headers(given) {
            let cs = lenient(&b);
            assert_eq!(cs.warnings(), [Warning::HtNotDeclared]);
            let style = cs.tile_params(0).comps[0].style.block_style;
            assert_eq!(style, given);
            assert!(matches!(
                Codestream::parse(&b, Mode::Strict),
                Err(Error::Strict(Warning::HtNotDeclared))
            ));
        }
    }
    for b in headers(0x80) {
        let what = "code-block style bit 7 (Part 15)";
        assert_eq!(refused(&b), Error::Unsupported(what));
    }
}

/// Rsiz's bit 14 and a CAP marker segment that gives Part 15's
/// capabilities declare HT code-blocks; a CAP that flags another part's
/// capabilities is refused.
#[test]
fn rsiz_and_cap_declare_ht_code_blocks() {
    let cod = [0, 0, 0, 1, 0, 1, 4, 4, 0x40, 1];
    let stream = |rsiz: u16, cap: Option<&[u8]>| {
        let mut b = vec![0xFF, 0x4F];
        let mut body = siz(8, 8, 8, 1);
        body[..2].copy_from_slice(&rsiz.to_be_bytes());
        seg(&mut b, SIZ, &body);
        if let Some(cap) = cap {
            seg(&mut b, markers::CAP, cap);
        }
        seg(&mut b, markers::COD, &cod);
        seg(&mut b, markers::QCD, &QCD);
        eoc([b, tile_part(0, &[], &[0], None)].concat())
    };
    let cap = segments::cap_body(0);
    assert_eq!(lenient(&stream(0x4000, Some(&cap))).warnings(), []);
    for b in [stream(0, Some(&cap)), stream(0x4000, None)] {
        assert_eq!(lenient(&b).warnings(), [Warning::HtNotDeclared]);
    }
    // A CAP of no capability, which is itself warned of.
    let b = stream(0x4000, Some(&[0, 0, 0, 0]));
    let cap_at = b.windows(2).position(|w| w == [0xFF, 0x50]).unwrap();
    assert_eq!(
        lenient(&b).warnings(),
        [
            Warning::InvalidSegment {
                code: markers::CAP,
                offset: cap_at
            },
            Warning::HtNotDeclared
        ]
    );
    // Part 2's capabilities.
    assert!(matches!(
        lenient_err(&stream(0x4000, Some(&[0x40, 2, 0, 0, 0, 0, 0, 0]))),
        Error::Unsupported(_)
    ));
}

/// An HTJ2K codestream's CAP marker segment says, in Ccap15, which sets of
/// T.814 clause 8 it belongs to (T.814 A.3), and the coding styles its
/// tile-components take, or its RGN marker segments, can show it does
/// not: one where each code-block is an HT one (HTONLY, bits 14 and 15
/// clear) has no tile-component whose SPcod or SPcoc has bit 6 clear; one
/// where each tile-component's are of one kind (HTDECLARED, bit 15 alone)
/// none of bit 7 set; one free of regions (RGNFREE, bit 12 clear) no RGN;
/// one configured in its main header alone (HOMOGENEOUS, bit 11 clear) no
/// coding segment in a tile-part header; and one whose HT code-blocks are
/// reversible (HTREV, bit 5 clear) none of HT code-blocks and the
/// irreversible transform. A COD or COC whose style no tile-component
/// takes says nothing of them. Each set broken is warned of once, naming
/// it, and strict mode refuses it.
#[test]
fn ccap15_is_held_to_the_tile_components_and_rgn_segments() {
    fn slices(s: &[(u16, Vec<u8>)]) -> Vec<(u16, &[u8])> {
        s.iter().map(|(c, b)| (*c, b.as_slice())).collect()
    }
    let cod = |style: u8, reversible: bool| {
        let body = [0, 0, 0, 1, 0, 1, 4, 4, style, u8::from(reversible)];
        (markers::COD, body.to_vec())
    };
    let coc_of = |c: u8, style: u8| (markers::COC, vec![c, 0, 1, 4, 4, style, 1]);
    let coc = |style: u8| coc_of(1, style);
    let rgn = (markers::RGN, vec![0, 0, 3]);
    let expounded = vec![0x22, 0x40, 0, 0x48, 0, 0x48, 0, 0x50, 0];
    let stream = |ccap15: u16, main: &[(u16, Vec<u8>)], header: &[(u16, Vec<u8>)]| {
        let mut body = siz(8, 8, 8, 2);
        body[..2].copy_from_slice(&RSIZ_HT.to_be_bytes());
        let mut segments = vec![(markers::CAP, segments::cap_body(ccap15).to_vec())];
        segments.extend_from_slice(main);
        segments.push((markers::QCD, expounded.clone()));
        codestream_of(&body, &slices(&segments), &slices(header))
    };
    let (ht, mixed, part_1) = (0x40, 0xC0, 0);
    // What each declares, kept.
    for (ccap15, main, header) in [
        (0, vec![cod(ht, true)], vec![]),
        (0, vec![cod(mixed, true)], vec![]),
        (0x8000, vec![cod(ht, true), coc(part_1)], vec![]),
        (0x8000, vec![cod(part_1, false), coc(ht)], vec![]),
        (0xC000, vec![cod(mixed, true), coc(part_1)], vec![]),
        (0x1000, vec![cod(ht, true), rgn.clone()], vec![]),
        (0x0020, vec![cod(ht, false)], vec![]),
        // Styles no tile-component takes: the main header's COD's, which
        // a COC overrides for every component, as the transcoder writes
        // T.803's p0_02, or the one tile's COD.
        (0, vec![cod(part_1, false), coc_of(0, ht), coc(ht)], vec![]),
        (
            0x8000,
            vec![cod(mixed, true), coc_of(0, ht), coc(part_1)],
            vec![],
        ),
        (0x0800, vec![cod(mixed, false)], vec![cod(ht, true)]),
    ] {
        strict(&stream(ccap15, &main, &header));
    }
    // And broken.
    for (ccap15, main, header, broken) in [
        (
            0,
            vec![cod(ht, true), coc(part_1)],
            vec![],
            &["HTONLY set"][..],
        ),
        (0, vec![cod(part_1, true), coc(ht)], vec![], &["HTONLY set"]),
        (
            0x0800,
            vec![cod(ht, true)],
            vec![coc(part_1)],
            &["HTONLY set"],
        ),
        (0x8000, vec![cod(mixed, true)], vec![], &["HTDECLARED set"]),
        (
            0x8000,
            vec![cod(ht, true), coc(mixed)],
            vec![],
            &["HTDECLARED set"],
        ),
        (
            0,
            vec![cod(ht, true), rgn.clone()],
            vec![],
            &["RGNFREE set"],
        ),
        (
            0x0800,
            vec![cod(ht, true)],
            vec![rgn.clone()],
            &["RGNFREE set"],
        ),
        (0, vec![cod(ht, false)], vec![], &["HTREV set"]),
        (
            0x0800,
            vec![cod(ht, true)],
            vec![cod(ht, false)],
            &["HTREV set"],
        ),
        (
            0,
            vec![cod(ht, false), coc(part_1), rgn.clone()],
            vec![],
            &["HTONLY set", "RGNFREE set", "HTREV set"],
        ),
        (
            0x1000,
            vec![cod(ht, true)],
            vec![rgn.clone()],
            &["HOMOGENEOUS set"],
        ),
        (
            0,
            vec![cod(ht, true)],
            vec![coc(part_1)],
            &["HTONLY set", "HOMOGENEOUS set"],
        ),
    ] {
        let b = stream(ccap15, &main, &header);
        let cs = lenient(&b);
        let warned: Vec<Warning> = broken
            .iter()
            .map(|&restriction| Warning::HtRestriction { restriction })
            .collect();
        assert_eq!(cs.warnings(), warned, "{ccap15:#06X}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(warned[0].clone()),
            "{ccap15:#06X}"
        );
    }
}

/// An HTJ2K codestream whose Ccap15 has bit 11 clear belongs to the
/// HOMOGENEOUS set (T.814 A.3.5): no tile-part header holds a COD, COC,
/// RGN, QCD, QCC or POC marker segment, and no PPT marker segment is
/// present (8.5), so that a decoder may take its configuration from the
/// main header alone. Each such segment in a tile-part header is warned
/// of, naming the set, and strict mode refuses it; with bit 11 set, the
/// same codestream parses strictly.
#[test]
fn a_homogeneous_codestream_holds_no_coding_segment_in_a_tile_part_header() {
    let expounded = [0x22, 0x40, 0, 0x48, 0, 0x48, 0, 0x50, 0];
    let cod = [0, 0, 0, 1, 0, 1, 4, 4, 0x40, 1];
    let stream = |ccap15: u16, header: &[(u16, &[u8])]| {
        let mut body = siz(8, 8, 8, 2);
        body[..2].copy_from_slice(&RSIZ_HT.to_be_bytes());
        let cap = segments::cap_body(ccap15);
        let main = [
            (markers::CAP, &cap[..]),
            (markers::COD, &cod[..]),
            (markers::QCD, &expounded[..]),
        ];
        codestream_of(&body, &main, header)
    };
    let qcc = [&[1][..], &expounded].concat();
    let homogeneous = Warning::HtRestriction {
        restriction: "HOMOGENEOUS set",
    };
    strict(&stream(0, &[]));
    for (code, body) in [
        (markers::COD, &cod[..]),
        (COC, &[1, 0, 1, 4, 4, 0x40, 1][..]),
        (markers::RGN, &[0, 0, 3][..]),
        (markers::QCD, &expounded[..]),
        (markers::QCC, &*qcc),
        (POC, &[0, 0, 0, 1, 2, 2, 0][..]),
        (PPT, &[0, 0][..]),
    ] {
        // RGNFREE (bit 12) set, so that an RGN breaks HOMOGENEOUS alone.
        let b = stream(1 << 12, &[(code, body)]);
        assert_eq!(
            lenient(&b).warnings(),
            std::slice::from_ref(&homogeneous),
            "{code:04X}"
        );
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(homogeneous.clone()),
            "{code:04X}"
        );
        strict(&stream(1 << 12 | 1 << 11, &[(code, body)]));
    }
}

/// An HTJ2K codestream whose Ccap15 has bit 13 clear belongs to the
/// SINGLEHT set (T.814 A.3.3): no HT code-block holds more than one HT set
/// (8.3), so that its packet headers give it no passes past the three of
/// its first (B.1). An encode that may give a code-block several sets over
/// its layers says so in bit 13; with the bit cleared, a decode finds the
/// second set as it reads the packets and warns of it, naming the set,
/// and decodes as before, and strict mode refuses it. A parse, which reads
/// no packet, does not. An encode of one set to a code-block keeps the
/// bit clear and decodes strictly.
#[test]
fn a_singleht_codestream_gives_no_ht_code_block_a_second_set() {
    use crate::encode::{BlockStyle, HtSets, Layer};
    let (w, h) = (128u32, 96u32);
    let px: Vec<u8> = (0..w * h)
        .map(|i| ((i % w) * 3 + (i / w) * 5 + (i * 7919) % 23) as u8)
        .collect();
    let image = crate::ImageRef::new(&px, w, h, w as usize, 1);
    let encode = |sets: HtSets| {
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .block_style(BlockStyle::HT)
            .ht_sets(sets)
            .layers(&[Layer::Bytes(1_000), Layer::Bytes(3_000), Layer::All])
            .build()
            .unwrap();
        crate::Encoder::new(params).encode(&image).unwrap()
    };
    // Ccap15 follows SOC, SIZ, and CAP's marker, length and Pcap.
    let ccap15_at = |b: &[u8]| {
        let cap = 4 + usize::from(u16::from_be_bytes([b[4], b[5]]));
        assert_eq!(b[cap..cap + 2], [0xFF, 0x50]);
        cap + 8
    };
    // A decode's warnings, its samples held to the image.
    let decode = |b: &[u8], mode: Mode| {
        let cs = Codestream::parse(b, mode).unwrap();
        let req = crate::DecodeRequest::new();
        let image = crate::Decoder::new().decode(&cs, b, &req)?;
        assert!(image.as_u8().unwrap() == px, "{mode:?}");
        Ok::<_, Error>(image.warnings().to_vec())
    };
    let single = encode(HtSets::Single);
    assert_eq!(single[ccap15_at(&single)] & 0x20, 0);
    assert_eq!(decode(&single, Mode::Strict), Ok(vec![]));

    let mut several = encode(HtSets::Multiple);
    let at = ccap15_at(&several);
    assert_eq!(several[at] & 0x20, 0x20);
    assert_eq!(decode(&several, Mode::Strict), Ok(vec![]));
    several[at] &= !0x20;
    let singleht = Warning::HtRestriction {
        restriction: "SINGLEHT set",
    };
    assert_eq!(strict(&several).warnings(), []);
    assert_eq!(decode(&several, Mode::Lenient), Ok(vec![singleht.clone()]));
    assert_eq!(decode(&several, Mode::Strict), Err(Error::Strict(singleht)));
}

/// Ccap15 is held to the coding style each tile-component of an image of
/// several tiles takes: a main header's COC is taken by a tile whose
/// headers leave its component to the main header's, which a tile with no
/// header of its own does for every component, and by none where every
/// tile names the component itself or gives its own COD. Here an HT
/// codestream that says each code-block is an HT one (HTONLY), whose main
/// header's COC gives component 2 of 3 T.800's code-blocks; tile 0 names
/// component 2 in a COC of HT code-blocks, and tile 1 varies. Its
/// tile-part headers hold segments a codestream of the HOMOGENEOUS set
/// holds none of, so its Ccap15 says it is not one (bit 11).
#[test]
fn ccap15_is_held_to_what_each_of_several_tiles_takes() {
    let (ht, part_1) = (0x40, 0);
    let cod = |style: u8| [0, 0, 0, 1, 0, 1, 4, 4, style, 1].to_vec();
    let coc = |c: u8, style: u8| vec![c, 0, 1, 4, 4, style, 1];
    let expounded = [0x22, 0x40, 0, 0x48, 0, 0x48, 0, 0x50, 0];
    let stream = |second: &[(u16, Vec<u8>)]| {
        let mut b = vec![0xFF, 0x4F];
        let mut body = siz(16, 8, 8, 3);
        body[..2].copy_from_slice(&RSIZ_HT.to_be_bytes());
        seg(&mut b, SIZ, &body);
        seg(&mut b, markers::CAP, &segments::cap_body(1 << 11));
        seg(&mut b, markers::COD, &cod(ht));
        seg(&mut b, COC, &coc(2, part_1));
        seg(&mut b, markers::QCD, &expounded);
        let header = |segments: &[(u16, Vec<u8>)]| {
            let mut h = Vec::new();
            for (code, body) in segments {
                seg(&mut h, *code, body);
            }
            h
        };
        let first = header(&[(COC, coc(2, ht))]);
        b.extend(tile_part(0, &first, &[0; 6], None));
        b.extend(tile_part(1, &header(second), &[0; 6], None));
        eoc(b)
    };
    let htonly = Warning::HtRestriction {
        restriction: "HTONLY set",
    };
    // Tile 1 names component 2 too, or gives its own COD for all three:
    // no tile takes the main header's COC.
    for second in [vec![(COC, coc(2, ht))], vec![(markers::COD, cod(ht))]] {
        strict(&stream(&second));
    }
    // Tile 1 names component 1 alone, leaving component 2 to the main
    // header's COC, or has no header segment, leaving it every component.
    for second in [vec![(COC, coc(1, ht))], vec![]] {
        let b = stream(&second);
        let warnings = lenient(&b).warnings().to_vec();
        assert_eq!(warnings, std::slice::from_ref(&htonly), "{second:?}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(htonly.clone())
        );
    }
}

/// A PRF marker segment gives the number of a profile Rsiz has no room
/// for, where Rsiz's twelve bits for one are all set, and a parse and a
/// probe report it. Where Rsiz names a profile itself the segment has no
/// place; one that holds no number says nothing, and of two the first
/// stands.
#[test]
fn prf_gives_a_profile_number_past_rsiz() {
    let stream = |rsiz: u16, prfs: &[&[u8]]| {
        let mut b = vec![0xFF, 0x4F];
        let mut body = siz(8, 8, 8, 1);
        body[..2].copy_from_slice(&rsiz.to_be_bytes());
        seg(&mut b, SIZ, &body);
        for prf in prfs {
            seg(&mut b, markers::PRF, prf);
        }
        seg(&mut b, markers::COD, &COD);
        seg(&mut b, markers::QCD, &QCD);
        eoc([b, tile_part(0, &[], &[0], None)].concat())
    };
    let numbers = |b: &[u8]| {
        let cs = lenient(b);
        let probed = probe(b).unwrap();
        assert_eq!(probed.profile_number, cs.info().profile_number);
        (cs.info().profile_number, cs.warnings().to_vec())
    };
    // None without the segment, whatever Rsiz says.
    assert_eq!(numbers(&stream(0, &[])), (None, vec![]));
    assert_eq!(numbers(&stream(0x0FFF, &[])), (None, vec![]));
    // 4095 more than the words hold, the least significant first.
    assert_eq!(numbers(&stream(0x0FFF, &[&[0, 1]])), (Some(4096), vec![]));
    assert_eq!(
        numbers(&stream(0x0FFF, &[&[0x12, 0x34, 0, 2]])),
        (Some(4095 + 0x2_1234), vec![])
    );
    // With a CAP marker segment declared in bit 14 as well.
    assert_eq!(numbers(&stream(0x4FFF, &[&[0, 9]])).0, Some(4104));
    let at = |b: &[u8], nth: usize| {
        let found = b.windows(2).enumerate().filter(|(_, w)| *w == [0xFF, 0x56]);
        found.map(|(i, _)| i).nth(nth).unwrap()
    };
    // Rsiz names Profile 1, a cinema profile, or no profile: no place for
    // the segment.
    for rsiz in [0, 2, 3] {
        let b = stream(rsiz, &[&[0, 1]]);
        let misplaced = Warning::MisplacedMarker {
            code: markers::PRF,
            offset: at(&b, 0),
        };
        assert_eq!(numbers(&b), (None, vec![misplaced]), "Rsiz {rsiz:#06X}");
    }
    // No number: an odd length, and a last word of zero.
    for bad in [&[0u8, 1, 0][..], &[0, 1, 0, 0]] {
        let b = stream(0x0FFF, &[bad]);
        let (number, warnings) = numbers(&b);
        assert_eq!(number, None, "{bad:?}");
        assert!(
            warnings.contains(&Warning::BadSegmentLength {
                code: markers::PRF,
                offset: at(&b, 0),
            }),
            "{bad:?}: {warnings:?}"
        );
    }
    // The first of two stands, and the first that is a number.
    let b = stream(0x0FFF, &[&[0, 5], &[0, 6]]);
    let duplicate = Warning::DuplicateSegment {
        code: markers::PRF,
        offset: at(&b, 1),
    };
    assert_eq!(numbers(&b), (Some(4100), vec![duplicate]));
    let b = stream(0x0FFF, &[&[0, 0], &[0, 6]]);
    assert_eq!(numbers(&b).0, Some(4101));
}

/// CAP comes straight after SIZ, PRF after it and CPF after both, before
/// any other marker segment Part 1 defines (T.800 A.5.2, A.5.3, T.814
/// A.6). One that comes after a segment it should come before is warned
/// of and read all the same, and strict mode refuses it. Rsiz's bit 14
/// says the main header holds a CAP (A.5.2, Table A.10): one that holds
/// none is warned of.
#[test]
fn cap_prf_and_cpf_come_first_in_their_order() {
    let cap: (u16, &[u8]) = (markers::CAP, &segments::cap_body(0));
    let prf: (u16, &[u8]) = (markers::PRF, &[0, 9]);
    let cpf: (u16, &[u8]) = (markers::CPF, &[0, 2]);
    let com: (u16, &[u8]) = (COM, &[0, 1, b'h', b'i']);
    // HT code-blocks of the 5/3, as Ccap15 0 declares them.
    let cod: (u16, &[u8]) = (markers::COD, &[0, 0, 0, 1, 0, 1, 4, 4, 0x40, 1]);
    let qcd: (u16, &[u8]) = (markers::QCD, &QCD);
    let stream = |rsiz: u16, main: &[(u16, &[u8])]| {
        let mut body = siz(8, 8, 8, 1);
        body[..2].copy_from_slice(&rsiz.to_be_bytes());
        codestream_of(&body, main, &[])
    };
    let at = |b: &[u8], code: u16| {
        let marker = code.to_be_bytes();
        b.windows(2).position(|w| w == marker).unwrap()
    };
    for main in [
        &[cap, cod, qcd][..],
        &[cap, prf, cod, qcd],
        &[cap, cpf, cod, qcd],
        &[cap, prf, cpf, com, cod, qcd],
    ] {
        let cs = strict(&stream(0x4FFF, main));
        let info = cs.info();
        let given = |segment: (u16, &[u8])| main.contains(&segment);
        assert_eq!(info.profile_number.is_some(), given(prf), "{main:?}");
        assert_eq!(info.corresponding_profile.is_some(), given(cpf), "{main:?}");
    }
    for (main, late) in [
        (&[cod, cap, qcd][..], markers::CAP),
        (&[com, cap, cod, qcd], markers::CAP),
        (&[prf, cap, cod, qcd], markers::CAP),
        (&[cpf, cap, cod, qcd], markers::CAP),
        (&[cap, cpf, prf, cod, qcd], markers::PRF),
        (&[cap, cod, prf, qcd], markers::PRF),
        (&[cap, prf, qcd, cpf, cod], markers::CPF),
    ] {
        let b = stream(0x4FFF, main);
        let misplaced = Warning::MisplacedMarker {
            code: late,
            offset: at(&b, late),
        };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&misplaced), "{main:?}");
        // Read all the same: the HT code-blocks declared, the numbers
        // given.
        let info = cs.info();
        assert_eq!(info.profile_number, main.contains(&prf).then_some(4104));
        assert_eq!(info.corresponding_profile, main.contains(&cpf).then_some(1));
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(misplaced),
            "{main:?}"
        );
    }
    // Bit 14 with no CAP, and Part 1's code-blocks.
    let b = stream(0x4000, &BOTH);
    let missing = Warning::InvalidSegment {
        code: SIZ,
        offset: 2,
    };
    assert_eq!(lenient(&b).warnings(), std::slice::from_ref(&missing));
    assert_eq!(
        Codestream::parse(&b, Mode::Strict).unwrap_err(),
        Error::Strict(missing)
    );
    // A CAP without bit 14, which may say nothing of it.
    strict(&stream(0, &[cap, BOTH[0], BOTH[1]]));
}

/// Each capability T.801 Table A.2 gives a bit of Rsiz, 0 to 11, where
/// bit 15 is set, with bit 14 or without.
#[test]
fn every_part_2_capability_in_rsiz_is_refused() {
    let names = [
        "variable DC offsets (Part 2)",
        "variable scalar quantisation (Part 2)",
        "trellis coded quantisation (Part 2)",
        "visual masking (Part 2)",
        "single sample overlap transforms (Part 2)",
        "arbitrary decomposition styles (Part 2)",
        "arbitrary transformation kernels (Part 2)",
        "whole sample symmetric transformation kernels (Part 2)",
        "multiple component transformations (Part 2)",
        "non-linear point transformations (Part 2)",
        "arbitrary shaped regions of interest (Part 2)",
        "precinct-dependent quantisation (Part 2)",
    ];
    for (bit, what) in names.into_iter().enumerate() {
        for high in [0x8000u16, 0xC000] {
            let rsiz = high | 1 << bit;
            let mut b = tiny_codestream();
            b[6..8].copy_from_slice(&rsiz.to_be_bytes());
            let want = Error::Unsupported(what);
            assert_eq!(refused(&b), want, "Rsiz {rsiz:#06X}");
            assert_eq!(probe(&b), Err(want), "Rsiz {rsiz:#06X}");
        }
    }
}

/// T.807's SEC marker segment (0xFF65) and T.810's JPWL ones (0xFF66 to
/// 0xFF69) are no part of Part 1, as Part 2's are not: each is skipped by
/// its length with a warning that names its part, and strict mode
/// refuses it.
#[test]
fn sec_and_jpwl_marker_segments_are_unknown_and_name_their_parts() {
    for (code, part) in [
        (0xFF65, "Part 8"),
        (0xFF66, "Part 11"),
        (0xFF67, "Part 11"),
        (0xFF68, "Part 11"),
        (0xFF69, "Part 11"),
    ] {
        let unknown: (u16, &[u8]) = (code, &[0, 0, 0, 0]);
        for (b, at) in [
            (
                codestream(1, &[BOTH[0], BOTH[1], unknown], &[]),
                main_header(1).len(),
            ),
            (codestream(1, &BOTH, &[unknown]), main_header(1).len() + 12),
        ] {
            let want = Warning::UnknownMarker {
                code,
                offset: at,
                defined_by: Some(part),
            };
            let cs = lenient(&b);
            assert_eq!(cs.warnings(), std::slice::from_ref(&want));
            assert_eq!(cs.tile_parts.len(), 1);
            assert_eq!(
                Codestream::parse(&b, Mode::Strict).unwrap_err(),
                Error::Strict(want)
            );
        }
    }
}

/// A COM, TLM, PLM, PLT or PPT marker segment shorter than any Annex A
/// allows (Tables A.43, A.33, A.35, A.37 and A.39) is warned of, and fails
/// a strict parse. A comment that has its registration still reads, empty.
#[test]
fn segments_below_their_least_length_are_warned_of() {
    let cases: [(u16, &[u8], bool); 7] = [
        (markers::COM, &[], true),
        (markers::COM, &[0, 1], true),
        (markers::TLM, &[], true),
        (markers::PLM, &[], true),
        (markers::PLM, &[0], true),
        (markers::PLT, &[], false),
        (markers::PPT, &[0], false),
    ];
    for (code, body, in_main) in cases {
        let extra = [(code, body)];
        let main = [BOTH[0], BOTH[1], extra[0]];
        let b = if in_main {
            codestream(1, &main, &[])
        } else {
            codestream(1, &BOTH, &extra)
        };
        let cs = lenient(&b);
        assert!(
            matches!(cs.warnings(), [Warning::BadSegmentLength { code: c, .. }] if *c == code),
            "{code:#06X} of {} bytes: {:?}",
            body.len(),
            cs.warnings()
        );
        assert!(matches!(
            Codestream::parse(&b, Mode::Strict),
            Err(Error::Strict(Warning::BadSegmentLength { .. }))
        ));
        let empty = code == markers::COM && body.len() == 2;
        assert_eq!(cs.comments().len(), usize::from(empty));
    }
    // The least each may be is taken without a word.
    let least = [(markers::COM, &[0, 1, b'a'][..])];
    let main = [BOTH[0], BOTH[1], least[0]];
    assert_eq!(strict(&codestream(1, &main, &[])).comments().len(), 1);
    let main = [BOTH[0], BOTH[1], (markers::PLM, &[0, 0][..])];
    strict(&codestream(1, &main, &[]));
    let least = [(markers::PLT, &[0, 1][..])];
    strict(&codestream(1, &BOTH, &least));
}

/// Rsiz values T.800 Table A.10 reserves "for future use", a COM marker
/// segment's registration other than 0 and 1 (Table A.44), and a CAP
/// marker segment that gives no part's capabilities (Pcap 0, where Table
/// A.11bis has Lcap at least 8) are warned of, naming their segment, and
/// fail a strict parse; nothing else changes, a comment kept as it reads.
#[test]
fn reserved_rsiz_rcom_and_an_empty_cap_are_warned_of() {
    let with_rsiz = |rsiz: u16| {
        let mut body = siz(8, 8, 8, 1);
        body[..2].copy_from_slice(&rsiz.to_be_bytes());
        codestream_of(&body, &BOTH, &[])
    };
    let invalid = |code, offset| Warning::InvalidSegment { code, offset };
    for rsiz in [0, 3, 7, 0x0105, 0x0207, 0x0306, 0x0413, 0x09FF, 0x0FFF] {
        strict(&with_rsiz(rsiz));
    }
    for rsiz in [
        0x0008, 0x0010, 0x0110, 0x0308, 0x0A00, 0x0FFE, 0x1000, 0x2000,
    ] {
        let b = with_rsiz(rsiz);
        let warned = invalid(SIZ, 2);
        assert_eq!(
            lenient(&b).warnings(),
            std::slice::from_ref(&warned),
            "{rsiz:#06X}"
        );
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(warned)
        );
    }
    // A comment, in the main header and a tile-part header.
    for rcom in [0u16, 1, 2, 0xFFFF] {
        let body = [&rcom.to_be_bytes()[..], b"pnj2k"].concat();
        let main = [BOTH[0], BOTH[1], (COM, &*body)];
        for b in [codestream(1, &main, &[]), codestream(1, &BOTH, &main[2..])] {
            let at = b.windows(2).position(|w| w == COM.to_be_bytes()).unwrap();
            let cs = lenient(&b);
            assert_eq!(cs.comments()[0].registration, rcom);
            assert_eq!(cs.comments()[0].data, b"pnj2k");
            if rcom > 1 {
                let warned = invalid(COM, at);
                assert_eq!(cs.warnings(), std::slice::from_ref(&warned), "{rcom}");
                let refused = Codestream::parse(&b, Mode::Strict).unwrap_err();
                assert_eq!(refused, Error::Strict(warned));
            } else {
                strict(&b);
            }
        }
    }
    // A CAP of no capability, in an HTJ2K codestream of no HT code-block.
    let mut body = siz(8, 8, 8, 1);
    body[..2].copy_from_slice(&RSIZ_HT.to_be_bytes());
    for (pcap, warned) in [(&[0, 2, 0, 0, 0x80, 0][..], false), (&[0, 0, 0, 0], true)] {
        let main = [(markers::CAP, pcap), BOTH[0], BOTH[1]];
        let b = codestream_of(&body, &main, &[]);
        if warned {
            let warned = invalid(markers::CAP, 2 + 4 + body.len());
            assert_eq!(lenient(&b).warnings(), std::slice::from_ref(&warned));
            assert_eq!(
                Codestream::parse(&b, Mode::Strict).unwrap_err(),
                Error::Strict(warned)
            );
        } else {
            strict(&b);
        }
    }
}

/// Where each marker segment of code `code` starts among the run of them
/// at `at` in `b`, up to an SOT, SOD or EOC marker.
fn segments_of(b: &[u8], mut at: usize, code: u16) -> Vec<usize> {
    let mut found = Vec::new();
    while at + 4 <= b.len() {
        let c = u16::from_be_bytes([b[at], b[at + 1]]);
        if c == SOT || c == SOD || c == EOC {
            break;
        }
        if c == code {
            found.push(at);
        }
        at += 2 + usize::from(u16::from_be_bytes([b[at + 2], b[at + 3]]));
    }
    found
}

/// The main header's TLM marker segments give each tile-part the
/// codestream holds its tile and length, in the order it holds them (T.800
/// A.7.1). Once the codestream is whole, one that does not is warned of,
/// naming the segment, which fails a strict parse: a length one more than
/// its Psot, a tile index another's, tile-parts in another order than the
/// list's, or one more than it lists. A prefix, which may hold the rest,
/// is not warned of, and a parse again of a codestream of the same main
/// header holds its tile-parts to the same list. Where ST is 0 the
/// tile-parts are the tiles, in order, one each, and a last tile-part's
/// Psot of 0 runs to EOC, the length the list gives it.
#[test]
fn tile_part_lengths_are_those_of_the_tile_parts() {
    use crate::encode::{Layer, Markers, TileParts, Tiles};
    let px: Vec<u8> = (0..32 * 16).map(|i| (i * 13 % 251) as u8).collect();
    let image = crate::ImageRef::new(&px, 32, 16, 32, 1);
    let params = crate::EncodeParams::builder()
        .tiles(Tiles::new(16, 16))
        .tile_parts(TileParts::Layers)
        .layers(&[Layer::Bytes(200), Layer::All])
        .reversible(true)
        .markers(Markers::TLM)
        .build()
        .unwrap();
    let good = crate::Encoder::new(params).encode(&image).unwrap();
    assert_eq!(strict(&good).warnings(), []);
    let tlm = segments_of(&good, 2, markers::TLM);
    assert_eq!(tlm.len(), 1);
    let (at, stlm) = (tlm[0], good[tlm[0] + 5]);
    // Ttlm of 8 bits and Ptlm of 32, the first entry after Stlm.
    assert_eq!(stlm, 0x50);
    let warned = Warning::InvalidSegment {
        code: markers::TLM,
        offset: at,
    };
    let changed = |i: usize, f: fn(u8) -> u8| {
        let mut b = good.clone();
        b[i] = f(b[i]);
        b
    };
    let (main, parts, tail) = tile_parts_of(&good);
    assert_eq!(parts.len(), 4);
    // Tile 1's tile-parts before tile 0's, each tile's in their order.
    let mut swapped: Vec<usize> = (0..4).collect();
    swapped.sort_by_key(|&i| std::cmp::Reverse(parts[i].0));
    let order = |order: &[usize]| {
        let parts: Vec<u8> = order.iter().flat_map(|&i| parts[i].1.to_vec()).collect();
        [main, &*parts, tail].concat()
    };
    for bad in [
        changed(at + 10, |p| p.wrapping_add(1)),
        changed(at + 6, |_| 1),
        order(&swapped),
        order(&[0, 1, 2, 3, 3]),
    ] {
        let cs = lenient(&bad);
        assert!(cs.warnings().contains(&warned), "{:?}", cs.warnings());
        Codestream::parse(&bad, Mode::Strict).unwrap_err();
        let prefix = &bad[..bad.len() - 2];
        assert!(!lenient(prefix).warnings().contains(&warned));
    }
    assert_eq!(
        lenient(&order(&swapped)).warnings(),
        std::slice::from_ref(&warned)
    );
    assert_eq!(parse_each_again(&[&good, &order(&swapped)]), [1, 1]);

    // ST 0 and a 16-bit Ptlm, the last tile-part's length 0.
    let first = tile_part(0, &[], &[0, 0], None);
    let mut last = tile_part(1, &[], &[0, 0, 0], None);
    last[6..10].copy_from_slice(&[0; 4]);
    for (second, held) in [(17u16, true), (0, true), (16, false)] {
        let mut b = main_header(2);
        let at = b.len();
        seg(
            &mut b,
            markers::TLM,
            &[&[0, 0, 0, 16][..], &second.to_be_bytes()].concat(),
        );
        let b = eoc([b, first.clone(), last.clone()].concat());
        if held {
            strict(&b);
        } else {
            let warned = Warning::InvalidSegment {
                code: markers::TLM,
                offset: at,
            };
            assert_eq!(lenient(&b).warnings(), [warned]);
        }
    }
}

/// Each PLT and PLM marker segment ends with a whole packet length, the
/// last of its bytes with bit 7 clear (T.800 A.7.2, A.7.3, Table A.36), and
/// so does each tile-part's series of lengths in PLM: one that ends inside
/// a length is warned of, naming the segment, which fails a strict parse.
/// The lengths are not held to the packets, which the decoder reads
/// itself.
#[test]
fn packet_length_segments_end_with_whole_lengths() {
    use crate::encode::{Layer, Markers, TileParts};
    let px: Vec<u8> = (0..32 * 32).map(|i| (i * 29 % 251) as u8).collect();
    let image = crate::ImageRef::new(&px, 32, 32, 32, 1);
    let params = crate::EncodeParams::builder()
        .tile_parts(TileParts::Layers)
        .layers(&[Layer::Bytes(300), Layer::All])
        .reversible(true)
        .markers(Markers::PLT | Markers::PLM)
        .build()
        .unwrap();
    let good = crate::Encoder::new(params).encode(&image).unwrap();
    assert_eq!(strict(&good).warnings(), []);
    let plm = segments_of(&good, 2, markers::PLM);
    let sot = tile_parts_of(&good).0.len();
    let plt = segments_of(&good, sot + 12, markers::PLT);
    assert_eq!((plm.len(), plt.len()), (1, 1));
    let end = |at: usize| at + 2 + usize::from(u16::from_be_bytes([good[at + 2], good[at + 3]]));
    // The first tile-part's series of PLM's lengths ends after its Nplm.
    let series = plm[0] + 5 + usize::from(good[plm[0] + 5]);
    assert!(series < end(plm[0]) - 1, "a PLM of more than one series");
    for (code, at, byte) in [
        (markers::PLT, plt[0], end(plt[0]) - 1),
        (markers::PLM, plm[0], end(plm[0]) - 1),
        (markers::PLM, plm[0], series),
    ] {
        let mut b = good.clone();
        assert_eq!(b[byte] & 0x80, 0);
        b[byte] |= 0x80;
        let warned = Warning::InvalidSegment { code, offset: at };
        assert_eq!(
            lenient(&b).warnings(),
            std::slice::from_ref(&warned),
            "{code:04X}"
        );
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(warned)
        );
    }
    // A length one more, which no packet has, is not looked at.
    let mut b = good.clone();
    b[end(plt[0]) - 1] ^= 1;
    strict(&b);
}

/// A TLM or PLM marker segment whose length runs past the end of a
/// codestream that ends with the data, as one ending with EOC does, has a
/// wrong length: the parse takes its body to the next marker the search
/// past it finds (`Warning::BadSegmentLength`, which fails a strict
/// parse), and the checks of its contents read that body, never the bytes
/// its length counts past the data. Whole, raw or in a codestream box that
/// is whole, the codestream parses, and every prefix of it ends inside
/// the segment and is truncated, in either mode. The three inputs, found
/// by fuzzing and cut down, parsed with a panic. So with a length that
/// lands on bytes that are no marker: the checks read no further than the
/// marker after it.
#[test]
fn pointer_segments_past_the_data_are_read_as_far_as_the_parse_took_them() {
    // A PLM, a PLM after a SIZ only, and a TLM, each running past the data
    // to EOC.
    let found: [&[u8]; 3] = [
        &[
            0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x32, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
            0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04,
            0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0xFF, 0x57,
            0x00, 0x31, 0x00, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0xFF, 0xD9,
        ],
        &[
            0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x2B, 0x38, 0xFF, 0x57, 0x00, 0x6F, 0x00, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xD9,
        ],
        &[
            0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x2F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x00, 0x00,
            0x00, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03,
            0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03,
            0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0x00, 0x01, 0x01, 0xFF, 0x52, 0x00, 0x0C, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x5C, 0x00, 0x13, 0x00,
            0x00, 0xFF, 0x55, 0x00, 0x1A, 0x00, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0xFF, 0xD9,
        ],
    ];
    let strict_err = |data: &[u8]| Codestream::parse(data, Mode::Strict).unwrap_err();
    // The PLMs: their main headers hold no COD, which a lenient parse
    // finds once their lengths are checked; a strict one fails on the
    // length first.
    for (data, at) in [(found[0], 54), (found[1], 45)] {
        assert!(matches!(
            lenient_err(data),
            Error::Invalid {
                what: "main header without COD",
                ..
            }
        ));
        let bad = Warning::BadSegmentLength {
            code: markers::PLM,
            offset: at,
        };
        assert_eq!(strict_err(data), Error::Strict(bad));
    }
    // The TLM, taken to the SOT marker after its index (Ztlm), lists no
    // tile-part, and is warned of as one that does not give those the
    // codestream holds.
    let cs = lenient(found[2]);
    for w in [
        Warning::BadSegmentLength {
            code: TLM,
            offset: 71,
        },
        Warning::InvalidSegment {
            code: TLM,
            offset: 71,
        },
    ] {
        assert!(cs.warnings().contains(&w), "{w:?}: {:?}", cs.warnings());
    }
    let qcd = Warning::BadSegmentLength {
        code: markers::QCD,
        offset: 65,
    };
    assert_eq!(strict_err(found[2]), Error::Strict(qcd));

    // A PLM of one tile-part's series of one length, and a TLM giving the
    // tile-part its tile and length, each with a length of 256.
    let tp = tile_part(0, &[], &[0, 0], None);
    let psot = tp.len() as u16;
    let plm: (u16, Vec<u8>) = (markers::PLM, vec![0, 1, 5]);
    let tlm: (u16, Vec<u8>) = (TLM, [&[0, 0x10, 0][..], &psot.to_be_bytes()].concat());
    for (code, body) in [plm, tlm] {
        let mut segment = Vec::new();
        seg(&mut segment, code, &body);
        segment[2..4].copy_from_slice(&256u16.to_be_bytes());
        let at = main_header(1).len();
        let b = eoc([main_header(1), segment, tp.clone()].concat());
        let bad = Warning::BadSegmentLength { code, offset: at };
        let cs = lenient(&b);
        assert_eq!(cs.warnings(), std::slice::from_ref(&bad), "{code:04X}");
        assert_eq!(cs.tile_parts.len(), 1, "{code:04X}");
        assert_eq!(
            Codestream::parse(&b, Mode::Strict).unwrap_err(),
            Error::Strict(bad.clone()),
            "{code:04X}"
        );
        let ihdr = [
            &8u32.to_be_bytes()[..],
            &8u32.to_be_bytes(),
            &[0, 1, 7, 7, 0, 0],
        ]
        .concat();
        let jp2h = header(&[jp2_box(b"ihdr", &ihdr), jp2_box(b"colr", &GREY)]);
        // Without its EOC marker, ending inside the box.
        let boxed = jp2_file(&[file_type(), jp2h, jp2_box(b"jp2c", &b[..b.len() - 2])]);
        let cs = lenient(&boxed);
        assert!(
            cs.warnings().contains(&Warning::BadSegmentLength {
                code,
                offset: boxed.len() - b.len() + 2 + at
            }),
            "{code:04X}: {:?}",
            cs.warnings()
        );
        for cut in at..b.len() {
            for mode in [Mode::Lenient, Mode::Strict] {
                assert_eq!(
                    Codestream::parse(&b[..cut], mode).map(|_| ()),
                    Err(Error::Truncated),
                    "{code:04X}, {mode:?}, cut at {cut}"
                );
            }
        }
    }
    // A TLM whose length counts two bytes of the comment after it, where
    // it lands on no marker: its body runs to the comment, as the parse
    // took it, and gives the tile-part its tile and length.
    let mut b = main_header(1);
    let at = b.len();
    seg(
        &mut b,
        TLM,
        &[&[0, 0x10, 0][..], &psot.to_be_bytes()].concat(),
    );
    b[at + 3] += 2;
    seg(&mut b, COM, &[0, 1, b'h', b'i', b'!', b'!']);
    let b = eoc([b, tp].concat());
    let bad = Warning::BadSegmentLength {
        code: TLM,
        offset: at,
    };
    assert_eq!(lenient(&b).warnings(), [bad]);
}

/// A codestream box that is whole keeps its end in data that goes on past
/// it: parsed from a file that ends with the box, the codestream is later
/// given the file with a free box after it, whose bytes are not the
/// packets the tile-part lacks.
#[test]
fn a_whole_codestream_box_keeps_its_end_in_longer_data() {
    let mut cs = tiny_codestream();
    cs.truncate(cs.len() - 4);
    let alone = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &cs),
    ]);
    let mut followed = alone.clone();
    followed.extend_from_slice(&jp2_box(b"free", &[0, 0, 0xFF, 0xD9]));
    let parsed = lenient(&alone);
    assert!(!parsed.reach(&alone).unwrap().is_complete());
    assert_eq!(
        parsed.reach(&followed).unwrap(),
        lenient(&followed).reach(&followed).unwrap()
    );
    assert!(!parsed.reach(&followed).unwrap().is_complete());
}

/// A main header cut short by the end of the data is truncated: a longer
/// prefix may hold the rest. Cut short by the end of a codestream box that
/// is whole, it is invalid, for no longer prefix brings it more.
#[test]
fn a_main_header_a_whole_box_cuts_short_is_invalid() {
    let cs = tiny_codestream();
    for keep in [2, 50] {
        let cut = jp2_file(&[
            file_type(),
            header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
            jp2_box(b"jp2c", &cs[..keep]),
        ]);
        let mut whole = cut.clone();
        whole.extend_from_slice(&jp2_box(b"free", &[0; 4]));
        for f in [&cut, &whole] {
            let invalid = |e: Error| {
                matches!(
                    e,
                    Error::Invalid {
                        what: "codestream box that ends inside the main header",
                        ..
                    }
                )
            };
            assert!(invalid(lenient_err(f)), "{keep}: {:?}", lenient_err(f));
            assert!(invalid(crate::probe(f).unwrap_err()), "{keep}");
        }
        // The same bytes with the box's length still to come.
        let open = &cut[..cut.len() - 1];
        assert_eq!(lenient_err(open), Error::Truncated, "{keep}");
        assert_eq!(crate::probe(open), Err(Error::Truncated), "{keep}");
    }
}

/// The search finds what a search byte by byte finds, at every instruction
/// set the host runs: among bytes a quarter of them 0xFF, which begin
/// markers it takes and many it does not, in and across its blocks, from
/// starts and to ends in and past them. So does the search for SOT and
/// EOC alone, which compares the byte after each 0xFF in its vectors; and
/// the search for where a tile-part ends, which passes over the packet
/// numbers of SOP marker segments.
#[test]
fn the_search_finds_the_first_marker_as_a_byte_search_does() {
    let reference = |data: &[u8], from: usize, end: usize, accept: &dyn Fn(u16) -> bool| {
        let end = end.min(data.len());
        (from..end.saturating_sub(1))
            .find(|&i| data[i] == 0xFF && accept(u16::from_be_bytes([0xFF, data[i + 1]])))
    };
    let best = Level::new();
    let mut levels = vec![best];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        levels.extend(best.as_avx2().map(Level::Avx2));
        levels.extend(best.as_sse4_2().map(Level::Sse4_2));
        levels.extend(best.as_sse2().map(Level::Sse2));
    };
    levels.push(Level::baseline());
    let mut state = 1u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 56) as u8
    };
    let sot_or_eoc = |c: u16| c == SOT || c == EOC;
    let eoc = |c: u16| c == EOC;
    let accepts: [&dyn Fn(u16) -> bool; 2] = [&sot_or_eoc, &eoc];
    for len in [
        0usize, 1, 2, 63, 64, 65, 66, 127, 128, 129, 130, 200, 333, 600,
    ] {
        for _ in 0..12 {
            let mut data: Vec<u8> = (0..len)
                .map(|_| match next() % 8 {
                    0 | 1 => 0xFF,
                    2 => 0x90,
                    3 => 0x8F,
                    4 => 0xD9,
                    _ => next(),
                })
                .collect();
            // SOP marker segments whose packet numbers make an SOT or EOC
            // code, in either byte, with the byte after them.
            for sop in [
                &[0xFF, 0x91, 0, 4, 0xFF, 0x90][..],
                &[0xFF, 0x91, 0, 4, 0, 0xFF, 0xD9],
            ] {
                if len > sop.len() {
                    let at = usize::from(next()) * (len - sop.len()) / 256;
                    data[at..at + sop.len()].copy_from_slice(sop);
                }
            }
            for accept in accepts {
                for from in [
                    0,
                    1,
                    7,
                    63,
                    64,
                    65,
                    128,
                    len / 2,
                    len.saturating_sub(65),
                    len.saturating_sub(2),
                    len.saturating_sub(1),
                    len,
                ] {
                    for end in [len, len.saturating_sub(1), len / 2, 65, len + 5] {
                        let want = reference(&data, from, end, accept);
                        let part = &data[..end.min(len)];
                        for &level in &levels {
                            let got = dispatch!(level, simd => search_in::<_, false>(simd, part, from, &accept));
                            assert_eq!(got, want, "{len} bytes from {from} to {end}, {level:?}");
                            let got = dispatch!(level, simd => search_in::<_, true>(simd, part, from, &accept));
                            assert_eq!(got, want, "{len} bytes from {from} to {end}, {level:?}");
                        }
                        assert_eq!(search(&data, from, end, accept), want);
                        if accept(SOT) {
                            // Past SOP marker segments' packet numbers.
                            let end = end.min(len);
                            let sop = |at: Option<usize>| {
                                at.is_some_and(|at| data[at..at + 4] == [0xFF, 0x91, 0, 4])
                            };
                            let want = (from..end.saturating_sub(1)).find(|&i| {
                                reference(&data, i, end, accept) == Some(i)
                                    && !sop(i.checked_sub(4))
                                    && !sop(i.checked_sub(5))
                            });
                            assert_eq!(find_sot_or_eoc::<false>(&data, from, end), want);
                            assert_eq!(find_sot_or_eoc::<true>(&data, from, end), want);
                        }
                    }
                }
            }
        }
    }
}

/// What `cs` holds, shown, but for its cache identity, of which every
/// parse has its own.
fn shown(cs: &Codestream) -> String {
    let all = format!("{cs:?}");
    let field = "cache_identity: ";
    let at = all.find(field).expect("a codestream shows its identity") + field.len();
    let digits = all[at..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(all.len() - at);
    format!("{}{}", &all[..at], &all[at + digits..])
}

/// Parses `inputs` in turn, in each mode, each in place of the one before
/// ([`Codestream::parse_again`]), and checks that every parse gives what a
/// parse of its own gives, and every one that fails its error, leaving the
/// codestream as it was. Gives how many main headers were taken again in
/// each mode, lenient first.
fn parse_each_again(inputs: &[&[u8]]) -> [u32; 2] {
    [Mode::Lenient, Mode::Strict].map(|mode| {
        let taken = HEADERS_TAKEN.get();
        let mut cs = Codestream::parse(&tiny_codestream(), mode).unwrap();
        for (i, data) in inputs.iter().enumerate() {
            let before = format!("{cs:?}");
            match (Codestream::parse(data, mode), cs.parse_again(data)) {
                (Ok(anew), Ok(())) => {
                    assert_eq!(shown(&cs), shown(&anew), "input {i}, {mode:?}");
                }
                (Err(e), Err(again)) => {
                    assert_eq!(again, e, "input {i}, {mode:?}");
                    assert_eq!(format!("{cs:?}"), before, "input {i}, {mode:?}");
                }
                (anew, again) => panic!(
                    "input {i}, {mode:?}: {:?} parsed anew, {again:?} again",
                    anew.map(|_| ())
                ),
            }
        }
        HEADERS_TAKEN.get() - taken
    })
}

/// Where a texture's main header ends, and the four bytes after it.
fn past_main_header(data: &[u8]) -> usize {
    data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap() + 4
}

/// A parse in place of another gives what a parse of its own gives, of
/// textures whose main headers are the same and of others, whole, cut
/// short and damaged, and of data that is no codestream. A main header
/// the same, to the byte, as the one parsed before, and the four bytes
/// after it, is taken again; one that differs in a byte is not.
#[test]
fn a_parse_again_gives_what_a_parse_gives() {
    let (a, b) = (texture(0), texture(200));
    let end = past_main_header(&a);
    assert_eq!(a[..end], b[..end], "the main headers differ");
    let n = a.len().min(b.len());
    let (half, quarter) = (end.midpoint(n), (3 * end + n) / 4);
    // The tile index, the tile-part's length and a byte of packet data
    // changed, past the main header.
    let past = |at: usize, byte: u8| {
        let mut d = b.clone();
        d[at] = byte;
        d
    };
    let (index, length, packet) = (past(end + 1, 1), past(end + 5, 9), past(b.len() - 9, 0));
    // A byte of the main header, and the length field of the SOT marker
    // segment that ends it, changed.
    let (header, sot) = (past(end - 20, b'#'), past(end - 1, 11));
    let tiny = tiny_codestream();
    let inputs: [&[u8]; 18] = [
        &a,
        &b,
        &a[..half],
        &b[..quarter],
        &a[..end],
        &a[..end - 1],
        &tiny,
        &b,
        &index,
        &length,
        &packet,
        &header,
        &b,
        &sot,
        b"GIF89a",
        &b,
        &a[..=end],
        &a,
    ];
    // Taken again: b after a, the prefixes as long as the main header and
    // the four bytes after it or longer, the inputs damaged past those,
    // and a at the end, its prefix before it. In strict mode, where the
    // parse of sot fails, changing nothing, also b after it.
    assert_eq!(parse_each_again(&inputs), [9, 10]);
}

/// So for codestreams whose tile-parts set coding parameters of their
/// own, or hold PPT marker segments, of several tiles; and none is taken
/// again where the parse warned of anything in the main header, it holds
/// PPM marker segments or it lies in a JP2 file.
#[test]
fn a_parse_again_of_odd_codestreams_gives_what_a_parse_gives() {
    let mut cod = COD;
    cod[5] = 0;
    let mut own = Vec::new();
    seg(&mut own, markers::COD, &cod);
    seg(&mut own, markers::QCD, &[0x20, 8 << 3]);
    let mut ppt = Vec::new();
    seg(&mut ppt, PPT, &[1, 0x22]);
    seg(&mut ppt, PPT, &[0, 0x11]);
    let tiles = |first: &[u8], second: &[u8]| {
        eoc([
            main_header(2),
            tile_part(0, first, &[0], None),
            tile_part(1, second, &[0], None),
        ]
        .concat())
    };
    let (plain, owning, packed) = (tiles(&[], &[]), tiles(&own, &[]), tiles(&ppt, &own));
    let warned = distinct_warnings(2);
    let mut ppm = main_header(2);
    seg(&mut ppm, PPM, &[0, 0, 0, 0, 1, 0xAA, 0, 0, 0, 1, 0xBB]);
    let ppm = eoc([
        ppm,
        tile_part(0, &[], &[1], None),
        tile_part(1, &[], &[2], None),
    ]
    .concat());
    let tiny = tiny_codestream();
    let file = jp2_file(&[
        file_type(),
        header(&[jp2_box(b"ihdr", &IHDR), jp2_box(b"colr", &GREY)]),
        jp2_box(b"jp2c", &tiny),
    ]);
    let inputs: [&[u8]; 14] = [
        &plain, &owning, &packed, &plain, &owning, &warned, &warned, &ppm, &ppm, &file, &file,
        &tiny, &file, &tiny,
    ];
    // Taken again in either mode: owning, packed, plain and owning after
    // plain.
    assert_eq!(parse_each_again(&inputs), [4, 4]);
}

/// The length of the SOT marker segment after the main header is compared
/// with the rest: it tells whether the last segment ends on that marker,
/// and where it does not, a search of the segment's body for one may find
/// another, as in this comment's bytes.
#[test]
fn the_length_after_the_main_header_is_compared_too() {
    let mut b = main_header(1);
    seg(&mut b, COM, &[0, 0, b'a', 0xFF, 0x52, 0, 12, b'z']);
    let b = eoc([b, tile_part(0, &[], &[0], None)].concat());
    let mut other = b.clone();
    other[past_main_header(&b) - 1] = 11;
    assert_eq!(lenient(&b).warnings(), []);
    // The other's comment ends where the search finds a COD marker in it.
    let read = Codestream::parse(&other, Mode::Lenient).map(|cs| cs.warnings().first().cloned());
    assert!(
        matches!(
            read,
            Err(_) | Ok(Some(Warning::BadSegmentLength { code: COM, .. }))
        ),
        "{read:?}"
    );
    assert_eq!(parse_each_again(&[&b, &other]), [0, 0]);
}

/// A panic inside an extension's packet read, which the C API catches,
/// leaves the codestream the headers it had, with a new identity and no
/// packets, so that a decode reads them again and gives what it gave; and
/// it extends again as it would have.
#[test]
fn a_panic_inside_extend_keeps_the_headers_it_had() {
    let a = texture(0);
    let half = &a[..a.len() / 2];
    let mut cs = lenient(half);
    cs.extend(half).unwrap();
    assert!(cs.packets_for(half).is_some());
    let mut decoder = crate::Decoder::new();
    let req = crate::DecodeRequest::new();
    let image = decoder.decode(&cs, half, &req).unwrap();
    let identity = cs.cache_identity(half.len());
    PANIC_IN_READ.set(true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cs.extend(&a)));
    assert!(caught.is_err(), "{caught:?}");
    assert!(!PANIC_IN_READ.get());
    assert_eq!((cs.data_len, cs.info()), (half.len(), lenient(half).info()));
    assert!(cs.packets.is_none());
    assert_ne!(cs.cache_identity(half.len()), identity);
    assert_eq!(decoder.decode(&cs, half, &req).unwrap(), image);
    // What it kept for a parse again holds for them still.
    let mut kept = lenient(half);
    kept.parse_again(half).unwrap();
    PANIC_IN_READ.set(true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| kept.extend(&a)));
    assert!(caught.is_err(), "{caught:?}");
    let taken = HEADERS_TAKEN.get();
    kept.parse_again(half).unwrap();
    assert_eq!(HEADERS_TAKEN.get() - taken, 1);
    assert_eq!(shown(&kept), shown(&lenient(half)));
    cs.extend(&a).unwrap();
    let whole = crate::Decoder::new()
        .decode(&lenient(&a), &a, &req)
        .unwrap();
    assert_eq!(decoder.decode(&cs, &a, &req).unwrap(), whole);
}

/// A parse again has an identity of its own, even of the same data, so
/// that nothing a decoder keeps for one parse is taken for another; and
/// it reads no packets that extend read for the parse before.
#[test]
fn a_parse_again_is_a_parse_of_its_own() {
    let a = texture(0);
    let half = &a[..a.len() / 2];
    let mut cs = lenient(half);
    cs.extend(&a).unwrap();
    assert!(cs.packets_for(&a).is_some());
    let taken = HEADERS_TAKEN.get();
    for data in [&*a, half, half, &a] {
        let before = cs.cache_identity(cs.data_len);
        cs.parse_again(data).unwrap();
        assert!(cs.packets.is_none());
        assert_ne!(cs.cache_identity(data.len()), before);
        assert_eq!(cs.cache_identity(data.len() + 1), None);
    }
    assert_eq!(HEADERS_TAKEN.get() - taken, 3);
    // A clone keeps nothing for parses again, and an extension keeps what
    // the parse before it did.
    let mut clone = cs.clone();
    clone.parse_again(&a).unwrap();
    assert_eq!(HEADERS_TAKEN.get() - taken, 3);
    cs.extend(&a).unwrap();
    cs.parse_again(&a).unwrap();
    assert_eq!(HEADERS_TAKEN.get() - taken, 4);
}

/// Parses the first of each input's `cuts` in place of the input before,
/// and extends over the rest, checking that each step gives what a parse of
/// its own gives, and that one that fails leaves what the codestream held.
/// Gives how many main headers were taken again.
fn stream_each(inputs: &[(&[u8], &[usize])], mode: Mode) -> u32 {
    // But for the packets an extension reads, which a parse does not.
    let headers = |cs: &Codestream| {
        let mut cs = cs.clone();
        cs.packets = None;
        shown(&cs)
    };
    let taken = HEADERS_TAKEN.get();
    let mut cs = Codestream::parse(&tiny_codestream(), mode).unwrap();
    for (i, (file, cuts)) in inputs.iter().enumerate() {
        let mut begun = false;
        for &cut in *cuts {
            let data = &file[..cut.min(file.len())];
            let before = headers(&cs);
            let got = if begun {
                cs.extend(data)
            } else {
                cs.parse_again(data)
            };
            let anew = Codestream::parse(data, mode);
            let case = format!("input {i}, cut at {cut}, {mode:?}");
            match got {
                Ok(()) => {
                    let anew = anew.unwrap();
                    begun = true;
                    assert_eq!(cs.reach(data), anew.reach(data), "{case}");
                    assert_eq!(headers(&cs), shown(&anew), "{case}");
                }
                Err(e) => {
                    // Strict mode fails for a damaged packet too, which an
                    // extension reads and a parse does not.
                    let want = anew.and_then(|anew| anew.reach(data).map(|_| ()));
                    assert_eq!(want, Err(e), "{case}");
                    assert_eq!(headers(&cs), before, "{case}");
                }
            }
        }
    }
    HEADERS_TAKEN.get() - taken
}

/// Textures that come in pieces, one after another through one codestream,
/// parse as each would on its own, and each takes the main header of the one
/// before again where the two are the same: however often that one was
/// extended. One whose main header differs does not, nor does the one after
/// it. Where the parse kept no header, as its data ended too near the
/// header's end, an extension keeps none either.
#[test]
fn an_extension_keeps_the_main_header() {
    let (a, b) = (texture(0), texture(200));
    let grey = vec![77u8; 40 * 24];
    let other = crate::Encoder::new(crate::EncodeParams::second_life())
        .encode(&crate::ImageRef::new(&grey, 40, 24, 40, 1))
        .unwrap();
    let end = past_main_header(&a);
    assert_eq!(a[..end], b[..end]);
    let whole = usize::MAX;
    let pieces = [end, end + 40, 300, whole];
    let lenient = |inputs: &[(&[u8], &[usize])]| stream_each(inputs, Mode::Lenient);
    assert_eq!(lenient(&[(&a, &pieces), (&b, &pieces), (&a, &[whole])]), 2);
    assert_eq!(lenient(&[(&a, &[whole, whole]), (&b, &[whole])]), 1);
    assert_eq!(
        lenient(&[(&a, &pieces), (&other, &[whole]), (&b, &pieces)]),
        0
    );
    let near = [end - 1, 300, whole];
    assert_eq!(lenient(&[(&a, &near), (&b, &[whole]), (&a, &[whole])]), 1);
    // Strict mode takes whole files alone.
    let strict = |inputs: &[(&[u8], &[usize])]| stream_each(inputs, Mode::Strict);
    assert_eq!(strict(&[(&a, &[whole, whole]), (&b, &[whole])]), 1);
}

/// A codestream parsed again for each input decodes as a parse of each
/// does, through one decoder for all: of textures whose main headers are
/// the same and others, whole and cut short, at two discards. Another
/// texture's data cut to the same length is not taken for the data parsed.
#[test]
fn a_parse_again_decodes_as_a_parse_does() {
    let (a, b) = (texture(0), texture(200));
    let grey = vec![77u8; 40 * 24];
    let other = crate::Encoder::new(crate::EncodeParams::second_life())
        .encode(&crate::ImageRef::new(&grey, 40, 24, 40, 1))
        .unwrap();
    let end = past_main_header(&a);
    let n = a.len().min(b.len());
    let (half, quarter) = (end.midpoint(n), (3 * end + n) / 4);
    let inputs: [&[u8]; 10] = [
        &a,
        &b,
        &a[..half],
        &b[..half],
        &other,
        &b,
        &a,
        &b[..quarter],
        &other[..=past_main_header(&other)],
        &b,
    ];
    let mut cs = lenient(&a);
    let (mut again, mut anew) = (crate::Decoder::new(), crate::Decoder::new());
    let taken = HEADERS_TAKEN.get();
    for (i, data) in inputs.iter().enumerate() {
        cs.parse_again(data).unwrap();
        let parsed = lenient(data);
        for reduce in [0, 1] {
            let req = crate::DecodeRequest::new().reduce(reduce);
            assert_eq!(
                again.decode(&cs, data, &req),
                anew.decode(&parsed, data, &req),
                "input {i}, discard {reduce}"
            );
        }
    }
    assert_eq!(HEADERS_TAKEN.get() - taken, 5);
    cs.parse_again(&b[..half]).unwrap();
    let req = crate::DecodeRequest::new();
    assert_eq!(
        again.decode(&cs, &a[..half], &req),
        Err(Error::DataMismatch)
    );
    assert_eq!(cs.reach(&a[..half]).err(), Some(Error::DataMismatch));
}

/// A parse that fails leaves the codestream as it was, decoding the data
/// it parsed before, and takes its main header again after.
#[test]
fn a_parse_again_that_fails_changes_nothing() {
    let a = texture(0);
    let end = past_main_header(&a);
    let mut cs = Codestream::parse(&a, Mode::Strict).unwrap();
    cs.parse_again(&a).unwrap();
    let before = format!("{cs:?}");
    let image = crate::Decoder::new().decode(&cs, &a, &crate::DecodeRequest::new());
    let taken = HEADERS_TAKEN.get();
    for data in [&a[..end + 40], &a[..end - 2], b"\xFF\x4F\xFF\x51"] {
        assert!(cs.parse_again(data).is_err());
        assert_eq!(format!("{cs:?}"), before);
    }
    assert_eq!(
        crate::Decoder::new().decode(&cs, &a, &crate::DecodeRequest::new()),
        image
    );
    cs.parse_again(&a).unwrap();
    assert_eq!(HEADERS_TAKEN.get() - taken, 2);
}

proptest::proptest! {
    /// Parses again of damaged and cut textures, and of the tiny
    /// codestream, in any order, give what parses of their own give.
    #[test]
    fn parses_again_of_damaged_samples_give_what_parses_give(
        edits in proptest::collection::vec(
            (
                0usize..3,
                proptest::collection::vec((0usize..1200, proptest::num::u8::ANY), 0..3),
                proptest::option::of(0usize..900),
            ),
            1..7,
        ),
    ) {
        static SAMPLES: std::sync::LazyLock<[Vec<u8>; 3]> =
            std::sync::LazyLock::new(|| [tiny_codestream(), texture(0), texture(200)]);
        let inputs: Vec<Vec<u8>> = edits
            .into_iter()
            .map(|(sample, flips, cut)| {
                let mut s = SAMPLES[sample].clone();
                for (i, v) in flips {
                    if let Some(b) = s.get_mut(i) {
                        *b = v;
                    }
                }
                s.truncate(cut.unwrap_or(s.len()).max(1));
                s
            })
            .collect();
        let inputs: Vec<&[u8]> = inputs.iter().map(Vec::as_slice).collect();
        parse_each_again(&inputs);
        // The same, each in pieces, extended from one to the next.
        for mode in [Mode::Lenient, Mode::Strict] {
            let cuts: Vec<[usize; 3]> = inputs
                .iter()
                .map(|s| [s.len() / 3, s.len() * 2 / 3, s.len()])
                .collect();
            let pieces: Vec<(&[u8], &[usize])> = inputs
                .iter()
                .zip(&cuts)
                .map(|(&s, cuts)| (s, &cuts[..]))
                .collect();
            stream_each(&pieces, mode);
        }
    }
}

/// The markers of `cs`, parsed from `data`, as (code, count) pairs.
#[cfg(feature = "markers")]
fn marker_counts(cs: &Codestream, data: &[u8]) -> Vec<(u16, u32)> {
    cs.markers(data)
        .unwrap()
        .iter()
        .map(|m| (m.code, m.count))
        .collect()
}

/// The parse's markers are those it meets outside packet data, in the order
/// each is first met: the main header's, each tile-part's SOT, header
/// segments and SOD, the codes 0xFF30 to 0xFF3F, which carry no segment,
/// and EOC.
#[cfg(feature = "markers")]
#[test]
fn markers_are_those_the_parse_meets() {
    let base = tiny_codestream();
    assert_eq!(
        marker_counts(&lenient(&base), &base),
        [
            (SOC, 1),
            (SIZ, 1),
            (markers::COD, 1),
            (markers::QCD, 1),
            (SOT, 1),
            (SOD, 1),
            (EOC, 1)
        ]
    );
    // 0xFF30 before the main header's COD and 0xFF3F before the tile-part's
    // SOD, its length counting it.
    let (sot, sod) = (base.len() - 18, base.len() - 6);
    let mut d = base.clone();
    d.splice(sod..sod, [0xFF, 0x3F]);
    d[sot + 6..sot + 10].copy_from_slice(&18u32.to_be_bytes());
    d.splice(45..45, [0xFF, 0x30]);
    let codes: Vec<u16> = marker_counts(&lenient(&d), &d)
        .iter()
        .map(|&(c, _)| c)
        .collect();
    assert_eq!(
        codes,
        [
            SOC,
            SIZ,
            0xFF30,
            markers::COD,
            markers::QCD,
            SOT,
            0xFF3F,
            SOD,
            EOC
        ]
    );

    // Three tile-parts, one with a COM in its header: each counted.
    let mut com = Vec::new();
    seg(&mut com, markers::COM, &[0, 1, b'x']);
    let b = eoc([
        main_header(3),
        tile_part(0, &[], &[1, 2], None),
        tile_part(1, &com, &[3], None),
        tile_part(2, &[], &[4], None),
    ]
    .concat());
    assert_eq!(
        marker_counts(&lenient(&b), &b),
        [
            (SOC, 1),
            (SIZ, 1),
            (markers::COD, 1),
            (markers::QCD, 1),
            (SOT, 3),
            (SOD, 3),
            (markers::COM, 1),
            (EOC, 1)
        ]
    );
}

/// Where a tile-part's length lands on no marker, the parse searches on to
/// the next tile-part and warns, and its markers are those it met there:
/// every tile-part's, as an undamaged codestream gives them. A walk that
/// followed the lengths alone would stop at the first.
#[cfg(feature = "markers")]
#[test]
fn markers_after_a_length_searched_past_are_the_parses() {
    let parts = [
        tile_part(0, &[], &[1, 2, 3, 4], None),
        tile_part(1, &[], &[5, 6], None),
        tile_part(2, &[], &[7], None),
    ];
    let whole = eoc([main_header(3), parts.concat()].concat());
    let want = marker_counts(&lenient(&whole), &whole);
    let mut first = parts[0].clone();
    let psot = first.len() as u32 + 3;
    first[6..10].copy_from_slice(&psot.to_be_bytes());
    let b = eoc([main_header(3), first, parts[1].clone(), parts[2].clone()].concat());
    let cs = lenient(&b);
    assert!(
        cs.warnings()
            .iter()
            .any(|w| matches!(w, Warning::LengthMismatch { .. })),
        "{:?}",
        cs.warnings()
    );
    assert_eq!(marker_counts(&cs, &b), want);
}

/// A prefix gives the markers its bytes hold, a JP2 file its codestream's,
/// and a codestream extended or parsed again the markers of a parse of the
/// same data; data that does not begin with the bytes parsed is refused.
#[cfg(feature = "markers")]
#[test]
fn markers_follow_the_data_parsed() {
    let base = tiny_codestream();
    let sod = base.len() - 6;
    let prefix = &base[..sod + 3];
    assert_eq!(
        marker_counts(&lenient(prefix), &base),
        [
            (SOC, 1),
            (SIZ, 1),
            (markers::COD, 1),
            (markers::QCD, 1),
            (SOT, 1),
            (SOD, 1)
        ]
    );

    let mut jp2 = jp2::SIGNATURE.to_vec();
    let mut box_ = |kind: &[u8; 4], body: &[u8]| {
        jp2.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        jp2.extend_from_slice(kind);
        jp2.extend_from_slice(body);
    };
    box_(b"ftyp", b"jp2 \0\0\0\0jp2 ");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&8u32.to_be_bytes());
    ihdr.extend_from_slice(&8u32.to_be_bytes());
    ihdr.extend_from_slice(&[0, 1, 7, 7, 0, 0]);
    let mut header = Vec::new();
    header.extend_from_slice(&((ihdr.len() + 8) as u32).to_be_bytes());
    header.extend_from_slice(b"ihdr");
    header.extend_from_slice(&ihdr);
    header.extend_from_slice(&15u32.to_be_bytes());
    header.extend_from_slice(b"colr");
    header.extend_from_slice(&[1, 0, 0, 0, 0, 0, 17]);
    box_(b"jp2h", &header);
    box_(b"jp2c", &base);
    let cs = lenient(&jp2);
    assert_eq!(
        marker_counts(&cs, &jp2),
        marker_counts(&lenient(&base), &base)
    );

    let mut grown = lenient(prefix);
    grown.extend(&base).unwrap();
    assert_eq!(
        marker_counts(&grown, &base),
        marker_counts(&lenient(&base), &base)
    );
    let mut again = lenient(&base);
    again.parse_again(prefix).unwrap();
    assert_eq!(
        marker_counts(&again, prefix),
        marker_counts(&lenient(prefix), prefix)
    );

    let mut other = base.clone();
    other[sod + 2] ^= 1;
    assert!(matches!(
        lenient(&base).markers(&other),
        Err(Error::DataMismatch)
    ));
}

/// The markers of a main header read alone
/// ([`Codestream::parse_main_header`]) are those that parse read: the
/// marker segments the data holds whole, up to the first SOT or EOC
/// marker, raw or in a JP2 file. `markers` parses the data again as the
/// codestream was parsed, alone, where a parse of the whole codestream
/// would find the data truncated.
#[cfg(feature = "markers")]
#[test]
fn markers_of_a_main_header_read_alone_are_its_own() {
    let mut b = vec![0xFF, 0x4F];
    seg(&mut b, SIZ, &siz(8, 8, 8, 1));
    seg(&mut b, markers::COD, &COD);
    seg(&mut b, markers::QCD, &QCD);
    let qcd_end = b.len();
    seg(&mut b, COC, &[0, 0, 0, 4, 4, 0, 1]);
    let coc_end = b.len();
    seg(&mut b, COM, &[0, 1, b'h', b'i']);
    let header_end = b.len();
    let whole = eoc([b.clone(), tile_part(0, &[], &[0, 0], None)].concat());
    let main = [(SOC, 1), (SIZ, 1), (markers::COD, 1), (markers::QCD, 1)];
    let file = |codestream: &[u8]| {
        let ihdr = [
            &8u32.to_be_bytes()[..],
            &8u32.to_be_bytes(),
            &[0, 1, 7, 7, 0, 0],
        ]
        .concat();
        let jp2h = header(&[jp2_box(b"ihdr", &ihdr), jp2_box(b"colr", &GREY)]);
        jp2_file(&[file_type(), jp2h, jp2_box(b"jp2c", codestream)])
    };
    for (cut, read) in [
        (qcd_end, &[][..]),
        (qcd_end + 3, &[]),
        (coc_end, &[(COC, 1)]),
        (header_end - 1, &[(COC, 1)]),
        (header_end, &[(COC, 1), (COM, 1)]),
        (header_end + 5, &[(COC, 1), (COM, 1)]),
    ] {
        let want = [&main[..], read].concat();
        let mut inputs = vec![("raw", whole[..cut].to_vec())];
        // A codestream box that is whole ends the main header between its
        // segments.
        if [qcd_end, coc_end, header_end].contains(&cut) {
            inputs.push(("JP2", file(&whole[..cut])));
        }
        for (name, data) in inputs {
            let cs = Codestream::parse_main_header(&data, Mode::Lenient).unwrap();
            assert_eq!(marker_counts(&cs, &data), want, "{name}, cut at {cut}");
        }
    }
    // A main header the EOC marker ends.
    let empty = eoc(b);
    let cs = Codestream::parse_main_header(&empty, Mode::Lenient).unwrap();
    let want = [&main[..], &[(COC, 1), (COM, 1), (EOC, 1)]].concat();
    assert_eq!(marker_counts(&cs, &empty), want);
}

/// Tile-parts whose lengths end at their headers' ends, with no SOD, each
/// holding a comment: every one is met once, its SOT and its comment
/// counted, however many there are.
#[cfg(feature = "markers")]
#[test]
fn markers_of_many_short_tile_parts_are_each_counted() {
    let base = tiny_codestream();
    let main = &base[..base.len() - 18];
    for repeats in [1000u32, 4000] {
        let mut d = main.to_vec();
        for _ in 0..repeats {
            d.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 18, 0, 0]);
            d.extend_from_slice(&[0xFF, 0x64, 0, 4, 0, 1]);
        }
        d.extend_from_slice(&[0xFF, 0x93, 0xFF, 0xD9]);
        let counts = marker_counts(&lenient(&d), &d);
        let count = |code: u16| counts.iter().find(|m| m.0 == code).map_or(0, |m| m.1);
        assert_eq!(count(SOT), repeats);
        assert_eq!(count(markers::COM), repeats, "{repeats} tile-parts");
    }
}

/// A parse, and one of the main header alone, take a mode, limits or both,
/// and what is left unsaid is lenient under the default limits.
#[test]
fn a_parse_takes_a_mode_limits_or_both() {
    let data = tiny_codestream();
    let few = Limits::new().max_tiles(7);
    let both = ParseOptions::new().mode(Mode::Strict).limits(few);
    let (lenient, default) = (Mode::Lenient, Limits::default());
    for (options, want) in [
        (ParseOptions::new(), (lenient, default)),
        (Mode::Strict.into(), (Mode::Strict, default)),
        (few.into(), (lenient, few)),
        (both, (Mode::Strict, few)),
        (
            ParseOptions::from(Mode::Strict).limits(few),
            (Mode::Strict, few),
        ),
        (
            ParseOptions::from(few).mode(Mode::Strict),
            (Mode::Strict, few),
        ),
    ] {
        let cs = Codestream::parse(&data, options).unwrap();
        assert_eq!((cs.mode(), *cs.limits()), want, "{options:?}");
        if want.0 == lenient {
            let cs = Codestream::parse_main_header(&data, options).unwrap();
            assert_eq!((cs.mode(), *cs.limits()), want, "{options:?}, alone");
        }
    }
    // The limits hold, whichever way they are given.
    let none = Limits::new().max_width(0);
    let over = |r: Result<Codestream, Error>| matches!(r, Err(Error::LimitExceeded { .. }));
    assert!(over(Codestream::parse(&data, none)));
    assert!(over(Codestream::parse(
        &data,
        ParseOptions::new().limits(none)
    )));
    assert!(over(Codestream::parse_main_header(&data, none)));
}

/// The levels to discard for a size are the most whose decodes, as their
/// shapes say, are at least that size: of images off the grid's origin, of
/// components subsampled alike and of ones a decode upsamples, which it
/// refuses where one of them is left no sample, and to sRGB, which gives
/// fewer pixels where every component is subsampled.
#[test]
fn reduce_for_gives_the_smallest_decode_of_at_least_a_size() {
    use crate::encode::{ComponentRef, Components};
    use crate::{DecodeRequest, EncodeParams, Encoder};
    let samples = vec![0u8; 200 * 120];
    for (w, h, x0, y0, separations) in [
        (200, 120, 0, 0, &[(1, 1)][..]),
        (97, 61, 5, 3, &[(1, 1)]),
        (200, 120, 0, 0, &[(2, 2), (2, 2)]),
        (151, 90, 7, 1, &[(1, 1), (2, 2), (2, 2)]),
        (8, 8, 1, 1, &[(1, 1), (2, 2)]),
        (40, 9, 1, 1, &[(1, 1), (1, 4)]),
        (64, 64, 0, 0, &[(2, 2), (4, 4), (4, 4)]),
        (91, 50, 7, 2, &[(2, 4), (6, 2), (4, 2)]),
        (90, 47, 1, 0, &[(3, 3), (6, 3)]),
        (70, 33, 0, 5, &[(2, 1), (2, 1), (2, 1)]),
        (33, 7, 1, 0, &[(1, 1)]),
        (1, 1, 0, 0, &[(1, 1)]),
    ] {
        let sizes = separations.iter().map(|&(dx, dy)| {
            let side = |from: u32, n: u32, d: u32| (from + n).div_ceil(d) - from.div_ceil(d);
            (side(x0, w, dx), side(y0, h, dy), dx, dy)
        });
        let planes: Vec<_> = sizes
            .map(|(w, h, dx, dy)| {
                ComponentRef::new(&*samples, w, h, w as usize).subsampling(dx as u8, dy as u8)
            })
            .collect();
        for levels in [0, 3, 5] {
            let params = EncodeParams::builder().levels(levels).build().unwrap();
            let bytes = Encoder::new(params)
                .encode(&Components::new(w, h, &planes).offset(x0, y0))
                .unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            assert_eq!(cs.max_reduce(), levels);
            let mixed = separations.iter().any(|s| *s != separations[0]);
            let shapes: Vec<_> = (0..=levels)
                .map(|r| {
                    let req = DecodeRequest::new().reduce(r);
                    let least = [req.clone().upsample(mixed), req.srgb(true)].map(|req| {
                        let shape = cs.decoded_shape(&req);
                        assert!(shape.is_ok() || mixed && r > 0, "{shape:?}");
                        shape.map_or((0, 0), |s| (s.width, s.height))
                    });
                    (least[0].0.min(least[1].0), least[0].1.min(least[1].1))
                })
                .collect();
            for width in 0..=w + 1 {
                for height in [0, 1, 2, 5, h / 4, h / 2, h.div_ceil(2), h, h + 1] {
                    let want = shapes
                        .iter()
                        .rposition(|&(w, h)| w >= width.max(1) && h >= height)
                        .unwrap_or(0);
                    let got = cs.reduce_for(width, height);
                    assert_eq!(
                        usize::from(got),
                        want,
                        "{width}x{height} of {w}x{h} at ({x0}, {y0}), {levels} levels: {shapes:?}"
                    );
                }
            }
        }
    }
}
