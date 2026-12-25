use super::*;
use crate::Limits;
use crate::Progression;
use crate::codestream::Component;
use crate::codestream::markers::{COC, PLT, PPT};
use crate::codestream::reader::{Reader, u16_at};
use crate::codestream::segments::{
    parse_coc, parse_cod, parse_poc, parse_qcc, parse_qcd, parse_rgn, parse_siz,
};

/// The bytes `write` writes.
fn bytes(write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    write(&mut out);
    out
}

#[test]
fn a_segment_counts_its_length_and_body() {
    let mut out = vec![9];
    segment(&mut out, COC, |body| body.extend_from_slice(&[1, 2, 3]));
    segment(&mut out, PLT, |_| {});
    assert_eq!(out, [9, 0xFF, 0x53, 0, 5, 1, 2, 3, 0xFF, 0x58, 0, 2]);
}

/// Every body reads back as what it was written from, of an image whose
/// components take one byte and of one whose take two.
#[test]
fn bodies_read_back_as_written() {
    for n in [3usize, 256, 257, 300] {
        let wide = n > 256;
        let component = |c: usize| Component {
            precision: 1 + (c % 38) as u8,
            signed: c.is_multiple_of(3),
            dx: 1 + (c % 4) as u8,
            dy: 1 + (c % 2) as u8,
        };
        let image = Siz {
            rsiz: 0x4002,
            x1: 0x0102,
            y1: 90,
            x0: 5,
            y0: 6,
            tw: 0x0102,
            th: 100,
            tx0: 1,
            ty0: 2,
            tiles_x: 1,
            tiles_y: 1,
            components: (0..n).map(component).collect(),
        };
        let body = bytes(|out| siz(out, &image));
        let read = parse_siz(&body, 0, &Limits::new(), Vec::new()).unwrap();
        assert_eq!(read.0.components, image.components, "{n}");
        assert_eq!(bytes(|out| siz(out, &read.0)), body, "{n}");

        let last = n as u16 - 1;
        for precincts in [false, true] {
            let mut style = CodingStyle {
                levels: 5,
                xcb: 6,
                ycb: 4,
                block_style: 0x08,
                reversible: precincts,
                precincts: [0xFF; 33],
            };
            if precincts {
                style.precincts[..6].copy_from_slice(&[0x07, 0x88, 0x99, 0xAA, 0xBB, 0xCC]);
            }
            let cod = bytes(|out| {
                out.extend_from_slice(&[u8::from(precincts), Progression::Pcrl.to_u8(), 0, 3, 1]);
                spcod(out, &style, precincts);
            });
            let (read, extra, _) = parse_cod(&cod, 0).unwrap();
            assert!(!extra);
            assert_eq!((read.style, read.layers), (style, 3));
            assert_eq!(read.progression, Progression::Pcrl);
            let coc = bytes(|out| {
                super::component(out, last, wide);
                out.push(u8::from(precincts));
                spcod(out, &style, precincts);
            });
            let (c, read, extra, _) = parse_coc(&coc, 0, n).unwrap();
            assert_eq!((c, read, extra), (last, style, false), "{n}");
        }

        for (style, steps) in [
            (0, vec![(8, 0), (9, 0), (31, 0), (10, 0)]),
            (1, vec![(17, 0x7FF)]),
            (2, vec![(17, 0x7FF), (0, 1), (31, 0), (4, 0x400)]),
        ] {
            let body = |out: &mut Vec<u8>| sqcd(out, style, 5, steps.iter().copied());
            let (read, extra, x) = parse_qcd(&bytes(body), 0).unwrap();
            assert_eq!((read.style, read.guard_bits), (style, 5));
            assert_eq!((&read.steps, extra, x), (&steps, false, false));
            let qcc = bytes(|out| {
                super::component(out, last, wide);
                body(out);
            });
            let (c, again, ..) = parse_qcc(&qcc, 0, n).unwrap();
            assert_eq!((c, again), (last, read), "{n}");
        }

        let roi = bytes(|out| rgn(out, last, wide, 37));
        assert_eq!(parse_rgn(&roi, 0, n), Ok((last, 37, false)), "{n}");

        // An end of 256 among them, which one byte gives as 0.
        let pocs: Vec<Poc> = [(0, n as u16), (last, last + 1), (1, 2)]
            .into_iter()
            .zip([Progression::Lrcp, Progression::Rlcp, Progression::Cprl])
            .map(|((comp_start, comp_end), progression)| Poc {
                res_start: 1,
                comp_start,
                layer_end: 0x0102,
                res_end: 33,
                comp_end,
                progression,
                part: 0,
            })
            .collect();
        let body = bytes(|out| pocs.iter().for_each(|p| progression(out, p, wide)));
        assert_eq!(parse_poc(&body, 0, n), Ok((pocs, false, false)), "{n}");
    }
}

#[test]
fn progression_bytes_are_table_a16s() {
    let orders = [
        Progression::Lrcp,
        Progression::Rlcp,
        Progression::Rpcl,
        Progression::Pcrl,
        Progression::Cprl,
    ];
    assert_eq!(orders.map(Progression::to_u8), [0, 1, 2, 3, 4]);
}

#[test]
fn tlm_lists_tile_parts_at_every_index_width() {
    let parts = [(0u16, 14u32), (0x0102, 0x0304_0506)];
    let tlm = |st| bytes(|out| super::tlm(out, 3, st, parts.into_iter()));
    assert_eq!(
        tlm(0),
        [0xFF, 0x55, 0, 12, 3, 0x40, 0, 0, 0, 14, 3, 4, 5, 6]
    );
    assert_eq!(
        tlm(1),
        [0xFF, 0x55, 0, 14, 3, 0x50, 0, 0, 0, 0, 14, 2, 3, 4, 5, 6]
    );
    assert_eq!(
        tlm(2),
        [
            0xFF, 0x55, 0, 16, 3, 0x60, 0, 0, 0, 0, 0, 14, 1, 2, 3, 4, 5, 6
        ]
    );
    // The most tile-parts a segment lists fit its length field, and one
    // more does not.
    for st in 0..=2 {
        let n = tlm_per_segment(st);
        let bytes = |n: usize| 4 + n * (usize::from(st) + 4);
        assert!(bytes(n) <= 65_535 && bytes(n + 1) > 65_535, "{st}");
    }
}

#[test]
fn lengths_are_seven_bits_a_byte() {
    for (len, want) in [
        (0, &[0][..]),
        (127, &[127]),
        (128, &[0x81, 0x00]),
        (16_383, &[0xFF, 0x7F]),
        (16_384, &[0x81, 0x80, 0x00]),
        (u32::MAX, &[0x8F, 0xFF, 0xFF, 0xFF, 0x7F]),
    ] {
        assert_eq!(bytes(|out| push_length(out, len)), want, "{len}");
        assert_eq!(length_bytes(len), want.len(), "{len}");
    }
}

/// A series ends each segment with a whole unit and numbers them, and
/// [`Split`] counts the same segments.
#[test]
fn a_series_ends_segments_on_whole_units() {
    let mut out = vec![7];
    let (mut series, mut split) = (Series::new(PPT, SERIES_BYTES), Split::new(SERIES_BYTES));
    for i in 0..3u8 {
        series.unit(&mut out, 30_000);
        split.unit(30_000);
        out.extend(std::iter::repeat_n(i, 30_000));
    }
    assert_eq!(split.segments(), 2);
    assert_eq!(series.end(&mut out), 2);
    // Two units fit the first segment, the third the second.
    let first = usize::from(u16_at(&out, 3).unwrap());
    assert_eq!(first, 2 + 1 + 60_000);
    assert_eq!(out[5], 0);
    let second = 1 + 2 + first;
    assert_eq!(u16_at(&out, second), Some(PPT));
    assert_eq!(out[second + 4], 1);
    assert_eq!(out.len(), second + 2 + 2 + 1 + 30_000);
    // Units that fill a segment to its last byte, and one byte past it.
    for (last, segments) in [(2, 1), (3, 2)] {
        let mut split = Split::new(10);
        assert!(split.unit(8));
        assert_eq!(split.unit(last), segments == 2);
        assert_eq!(split.segments(), segments);
    }
}

/// A series of no unit writes nothing.
#[test]
fn a_series_of_no_unit_has_no_segment() {
    let mut out = vec![7];
    assert_eq!(Series::new(PLT, 10).end(&mut out), 0);
    assert_eq!(out, [7]);
    assert_eq!(Split::new(10).segments(), 0);
}

/// [`Reader::component`] takes a component index where [`component`]
/// writes one: two bytes from 257 components.
#[test]
fn component_indices_take_what_the_reader_takes() {
    for (n, wide) in [(256, false), (257, true)] {
        let body = bytes(|out| component(out, 200, wide));
        let mut r = Reader::new(&body);
        assert_eq!((r.component(n), r.remaining()), (Some(200), 0));
    }
}
