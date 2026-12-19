//! The restrictions of Profile 0 and Profile 1 (T.800 A.10, Table A.45),
//! which a parse warns of where a codestream that declares one breaks it.

use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Limits, Mode, Warning};

/// Builds a stream with one 8-bit component per subsampling setting,
/// one layer, reversible 5/3, no quantisation and empty packets.
/// Defaults are a 256x256 image, 128x128 tiles, one decomposition level,
/// 64x64 blocks without style flags, and maximum precinct sizes.
/// These defaults meet both Profile 0 and Profile 1 restrictions.
#[derive(Clone)]
struct Stream {
    rsiz: u16,
    size: (u32, u32),
    origin: (u32, u32),
    tile: (u32, u32),
    tile_origin: (u32, u32),
    sub: Vec<(u8, u8)>,
    levels: u8,
    /// The code-block size exponents as COD holds them, less 2.
    block: (u8, u8),
    style: u8,
    /// Each resolution's precinct size, where they are not maximal.
    precincts: Option<Vec<u8>>,
    /// Marker segments the main header holds besides SIZ, COD and QCD:
    /// CAP, PRF and CPF before COD, the others after QCD.
    main: Vec<(u16, Vec<u8>)>,
    /// Marker segments tile 0's tile-part header holds.
    tile_header: Vec<(u16, Vec<u8>)>,
    /// Whether tile 0's packet headers are packed in a PPT segment.
    ppt: bool,
    /// Whether every tile's packet headers are packed in a PPM segment.
    ppm: bool,
    /// The tiles whose tile-parts follow the main header, in order; every
    /// tile in turn where `None`.
    order: Option<Vec<u16>>,
}

impl Stream {
    fn new(rsiz: u16) -> Self {
        Self {
            rsiz,
            size: (256, 256),
            origin: (0, 0),
            tile: (128, 128),
            tile_origin: (0, 0),
            sub: vec![(1, 1)],
            levels: 1,
            block: (4, 4),
            style: 0,
            precincts: None,
            main: Vec::new(),
            tile_header: Vec::new(),
            ppt: false,
            ppm: false,
            order: None,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = self.rsiz.to_be_bytes().to_vec();
        let (x1, y1) = self.size;
        let (x0, y0) = self.origin;
        let (tw, th) = self.tile;
        let (tx0, ty0) = self.tile_origin;
        for v in [x1, y1, x0, y0, tw, th, tx0, ty0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&(self.sub.len() as u16).to_be_bytes());
        for &(dx, dy) in &self.sub {
            siz.extend_from_slice(&[7, dx, dy]);
        }
        segment(&mut b, 0xFF51, &siz);
        // CAP, PRF and CPF come straight after SIZ (T.800 A.5.2, A.5.3,
        // T.814 A.6), the others after COD and QCD.
        let first = |code: u16| matches!(code, 0xFF50 | 0xFF56 | 0xFF59);
        for (code, body) in self.main.iter().filter(|(c, _)| first(*c)) {
            segment(&mut b, *code, body);
        }
        let mut cod = vec![
            u8::from(self.precincts.is_some()),
            0,
            0,
            1,
            0,
            self.levels,
            self.block.0,
            self.block.1,
            self.style,
            1,
        ];
        cod.extend(self.precincts.iter().flatten());
        segment(&mut b, 0xFF52, &cod);
        let bands = 3 * usize::from(self.levels) + 1;
        let qcd: Vec<u8> = std::iter::once(0x20)
            .chain(std::iter::repeat_n(9 << 3, bands))
            .collect();
        segment(&mut b, 0xFF5C, &qcd);
        for (code, body) in self.main.iter().filter(|(c, _)| !first(*c)) {
            segment(&mut b, *code, body);
        }
        let tiles_x = (u64::from(x1 - tx0)).div_ceil(u64::from(tw)) as u16;
        let tiles_y = (u64::from(y1 - ty0)).div_ceil(u64::from(th)) as u16;
        let all: Vec<u16> = (0..tiles_x * tiles_y).collect();
        // One empty packet per resolution and component.
        let packets = vec![0u8; (usize::from(self.levels) + 1) * self.sub.len()];
        let order = self.order.as_ref().unwrap_or(&all);
        if self.ppm {
            // Zppm, then each tile-part's Nppm and packet headers.
            let mut ppm = vec![0];
            for _ in order {
                ppm.extend_from_slice(&(packets.len() as u32).to_be_bytes());
                ppm.extend_from_slice(&packets);
            }
            segment(&mut b, 0xFF60, &ppm);
        }
        for &t in order {
            let mut header = Vec::new();
            let mut body = if self.ppm {
                Vec::new()
            } else {
                packets.clone()
            };
            if t == 0 {
                for (code, segment_body) in &self.tile_header {
                    segment(&mut header, *code, segment_body);
                }
                if self.ppt {
                    let mut ppt = vec![0];
                    ppt.append(&mut body);
                    segment(&mut header, 0xFF61, &ppt);
                }
            }
            let psot = (12 + header.len() + 2 + body.len()) as u32;
            b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
            b.extend_from_slice(&t.to_be_bytes());
            b.extend_from_slice(&psot.to_be_bytes());
            b.extend_from_slice(&[0, 1]);
            b.extend_from_slice(&header);
            b.extend_from_slice(&[0xFF, 0x93]);
            b.extend_from_slice(&body);
        }
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }
}

fn segment(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// Limits that take an image of 2^31 samples or more a side.
fn wide() -> Limits {
    Limits::default()
        .max_width(u32::MAX)
        .max_height(u32::MAX)
        .max_area(u64::MAX)
}

/// The restrictions a stream breaks, as the warnings of a lenient parse.
fn broken(s: &Stream) -> Vec<Warning> {
    Codestream::parse(&s.bytes(), wide())
        .unwrap()
        .warnings()
        .to_vec()
}

#[test]
fn streams_that_keep_their_profile_parse_cleanly() {
    for rsiz in [0, 1, 2] {
        let s = Stream::new(rsiz);
        let data = s.bytes();
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let image = Decoder::new()
            .decode(&cs, &data, &DecodeRequest::new())
            .unwrap();
        assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
    }
}

/// A codestream that declares Profile 0 or Profile 1 is held to each of
/// the profile's restrictions: each case here breaks one, and warns of it
/// in lenient mode and fails in strict mode. The same codestream declaring
/// no profile parses cleanly in strict mode.
#[test]
fn each_restriction_of_profiles_0_and_1_is_checked() {
    let p0 = Stream::new(1);
    let p1 = Stream::new(2);
    let cases: Vec<(&str, Stream)> = vec![
        // Profile 0: Xsiz < 2^31, the LL band of the one tile 128 wide.
        (
            "image size",
            Stream {
                size: (1 << 31, 128),
                tile: (1 << 31, 128),
                levels: 24,
                ..p0.clone()
            },
        ),
        (
            "tiles",
            Stream {
                tile: (64, 64),
                ..p0.clone()
            },
        ),
        (
            "image and tile origin",
            Stream {
                origin: (1, 0),
                ..p0.clone()
            },
        ),
        (
            "RGN marker segment",
            Stream {
                main: vec![(0xFF5E, vec![0, 0, 38])],
                ..p0.clone()
            },
        ),
        (
            "sub-sampling",
            Stream {
                sub: vec![(3, 1)],
                ..p0.clone()
            },
        ),
        // 16 by 16.
        (
            "code-block size",
            Stream {
                block: (2, 2),
                ..p0.clone()
            },
        ),
        // Selective arithmetic coding bypass.
        (
            "code-block style",
            Stream {
                style: 0x01,
                ..p0.clone()
            },
        ),
        (
            "packed headers",
            Stream {
                ppt: true,
                ..p0.clone()
            },
        ),
        (
            "COD, COC, QCD, QCC",
            Stream {
                tile_header: vec![(0xFF52, vec![0, 0, 0, 1, 0, 1, 4, 4, 0, 1])],
                ..p0.clone()
            },
        ),
        // One tile of 256 by 256 with no levels.
        (
            "LL resolution",
            Stream {
                tile: (256, 256),
                levels: 0,
                ..p0.clone()
            },
        ),
        // The first progression starts at resolution 1.
        (
            "parsability",
            Stream {
                main: vec![(0xFF5F, vec![1, 0, 0, 1, 2, 1, 0, 0, 0, 0, 1, 1, 1, 0])],
                ..p0.clone()
            },
        ),
        (
            "tile-parts",
            Stream {
                order: Some(vec![1, 0, 2, 3]),
                ..p0.clone()
            },
        ),
        // Precincts of 16 by 16 on resolutions of 64 and 128 a side.
        (
            "precinct size",
            Stream {
                precincts: Some(vec![0x44, 0x44]),
                ..p0.clone()
            },
        ),
        // Sampled every 8 down.
        (
            "sub-sampling",
            Stream {
                sub: vec![(1, 8)],
                ..p0.clone()
            },
        ),
        // 64 by 32.
        (
            "code-block size",
            Stream {
                block: (4, 3),
                ..p0.clone()
            },
        ),
        // Reset of context probabilities, and vertically causal contexts.
        (
            "code-block style",
            Stream {
                style: 0x02,
                ..p0.clone()
            },
        ),
        (
            "code-block style",
            Stream {
                style: 0x08,
                ..p0.clone()
            },
        ),
        (
            "packed headers",
            Stream {
                ppm: true,
                ..p0.clone()
            },
        ),
        // A COC, a QCD and a QCC in a tile-part header.
        (
            "COD, COC, QCD, QCC",
            Stream {
                tile_header: vec![(0xFF53, vec![0, 0, 1, 4, 4, 0, 1])],
                ..p0.clone()
            },
        ),
        (
            "COD, COC, QCD, QCC",
            Stream {
                tile_header: vec![(0xFF5C, vec![0x20, 72, 72, 72, 72])],
                ..p0.clone()
            },
        ),
        (
            "COD, COC, QCD, QCC",
            Stream {
                tile_header: vec![(0xFF5D, vec![0, 0x20, 72, 72, 72, 72])],
                ..p0.clone()
            },
        ),
        // Tiles of 128 by 64.
        (
            "tiles",
            Stream {
                tile: (128, 64),
                ..p0.clone()
            },
        ),
        // One tile of 256 by 256 whose fourth component has no levels.
        (
            "LL resolution",
            Stream {
                tile: (256, 256),
                sub: vec![(1, 1); 5],
                main: vec![(0xFF53, vec![3, 0, 0, 4, 4, 0, 1])],
                ..p0.clone()
            },
        ),
        // The first progression starts at component 1.
        (
            "parsability",
            Stream {
                sub: vec![(1, 1); 2],
                main: vec![(0xFF5F, vec![0, 1, 0, 1, 2, 2, 0, 0, 0, 0, 1, 2, 1, 0])],
                ..p0.clone()
            },
        ),
        // A tile-part header's POC whose first starts at resolution 1.
        (
            "parsability",
            Stream {
                tile_header: vec![(0xFF5F, vec![1, 0, 0, 1, 2, 1, 0, 0, 0, 0, 1, 1, 1, 0])],
                ..p0.clone()
            },
        ),
        // Precincts of 64 by 64 on the resolution of 128 a side.
        (
            "precinct size",
            Stream {
                precincts: Some(vec![0x77, 0x66]),
                ..p0.clone()
            },
        ),
        // Profile 1.
        (
            "image size",
            Stream {
                size: (1 << 31, 128),
                tile: (1 << 31, 128),
                levels: 24,
                ..p1.clone()
            },
        ),
        // Not square.
        (
            "tiles",
            Stream {
                tile: (64, 128),
                ..p1.clone()
            },
        ),
        // An origin past 2^31 takes the image past it too.
        (
            "image and tile origin",
            Stream {
                size: ((1 << 31) + 256, 256),
                origin: (1 << 31, 0),
                tile_origin: (1 << 31, 0),
                ..p1.clone()
            },
        ),
        (
            "RGN marker segment",
            Stream {
                main: vec![(0xFF5E, vec![0, 0, 38])],
                ..p1.clone()
            },
        ),
        // 128 by 8.
        (
            "code-block size",
            Stream {
                block: (5, 1),
                ..p1.clone()
            },
        ),
        (
            "LL resolution",
            Stream {
                tile: (256, 256),
                levels: 0,
                ..p1.clone()
            },
        ),
        // Square tiles of 2048 a side, 128 at their lowest resolution, of
        // components sampled every 1, or every 2 and every 1 by 2.
        (
            "tiles",
            Stream {
                size: (4096, 2048),
                tile: (2048, 2048),
                levels: 4,
                ..p1.clone()
            },
        ),
        (
            "tiles",
            Stream {
                size: (4096, 2048),
                tile: (2048, 2048),
                sub: vec![(2, 2), (1, 2)],
                levels: 4,
                ..p1.clone()
            },
        ),
        // 8 by 128.
        (
            "code-block size",
            Stream {
                block: (1, 5),
                ..p1.clone()
            },
        ),
        // A shift of 38 in a tile-part header.
        (
            "RGN marker segment",
            Stream {
                tile_header: vec![(0xFF5E, vec![0, 0, 38])],
                ..p1.clone()
            },
        ),
        // Four tiles of 256 by 256 with no levels.
        (
            "LL resolution",
            Stream {
                size: (512, 512),
                tile: (256, 256),
                levels: 0,
                ..p1.clone()
            },
        ),
        // One tile of 256 by 256 whose fourth component has no levels.
        (
            "LL resolution",
            Stream {
                tile: (256, 256),
                sub: vec![(1, 1); 5],
                main: vec![(0xFF53, vec![3, 0, 0, 4, 4, 0, 1])],
                ..p1.clone()
            },
        ),
    ];
    for (restriction, s) in cases {
        let profile = (s.rsiz - 1) as u8;
        let want = Warning::ProfileRestriction {
            profile,
            restriction,
        };
        let at = format!("Profile {profile}, {restriction}");
        let warnings = broken(&s);
        assert!(warnings.contains(&want), "{at}: {warnings:?}");
        if restriction != "image and tile origin" {
            assert_eq!(warnings, std::slice::from_ref(&want), "{at}");
        }
        let strict = Codestream::parse(
            &s.bytes(),
            pnj2k::ParseOptions::new().mode(Mode::Strict).limits(wide()),
        );
        assert!(matches!(strict, Err(Error::Strict(_))), "{at}");
        let none = Stream { rsiz: 0, ..s };
        assert!(
            Codestream::parse(
                &none.bytes(),
                pnj2k::ParseOptions::new().mode(Mode::Strict).limits(wide())
            )
            .is_ok(),
            "{at}, no profile"
        );
    }
}

/// A codestream that breaks its profile decodes in lenient mode, with the
/// warning on the decode's result.
#[test]
fn a_codestream_that_breaks_its_profile_decodes_leniently() {
    let s = Stream {
        style: 0x01,
        ..Stream::new(1)
    };
    let data = s.bytes();
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let image = Decoder::new()
        .decode(&cs, &data, &DecodeRequest::new())
        .unwrap();
    assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
    let want = Warning::ProfileRestriction {
        profile: 0,
        restriction: "code-block style",
    };
    assert_eq!(image.warnings(), [want]);
}

/// An HTJ2K codestream holds an RGN marker segment's shift to 37 whatever
/// its profile (T.814 A.5), where Part 1 allows 255: a shift of 38, in the
/// main header or a tile-part header, is warned of and fails a strict
/// parse, and decodes leniently; one of 37 parses strictly, as does a
/// shift of 38 in the same codestream of Part 1.
#[test]
fn an_htj2k_codestream_holds_the_rgn_shift_to_37() {
    // Rsiz's bit 14, a CAP marker segment giving Part 15's capabilities
    // (Pcap15, and a Ccap15 whose bit 12 says an RGN marker segment may be
    // present, T.814 A.3.4, and bit 11 that a tile-part header may hold
    // one, A.3.5), and HT code-blocks.
    let ht = Stream {
        style: 0x40,
        main: vec![(0xFF50, vec![0, 2, 0, 0, 0x18, 0])],
        ..Stream::new(1 << 14)
    };
    let rgn = |shift: u8| (0xFF5E, vec![0, 0, shift]);
    let with = |s: &Stream, shift: u8, in_main: bool| {
        let mut s = s.clone();
        if in_main {
            s.main.push(rgn(shift));
        } else {
            s.tile_header.push(rgn(shift));
        }
        s
    };
    let want = Warning::HtRestriction {
        restriction: "RGN marker segment",
    };
    for in_main in [true, false] {
        let s = with(&ht, 38, in_main);
        assert_eq!(
            broken(&s),
            std::slice::from_ref(&want),
            "in the main header: {in_main}"
        );
        let data = s.bytes();
        assert_eq!(
            Codestream::parse(&data, Mode::Strict).err(),
            Some(Error::Strict(want.clone()))
        );
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let image = Decoder::new()
            .decode(&cs, &data, &DecodeRequest::new())
            .unwrap();
        assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
        assert_eq!(image.warnings(), std::slice::from_ref(&want));
        for s in [with(&ht, 37, in_main), with(&Stream::new(0), 38, in_main)] {
            Codestream::parse(&s.bytes(), Mode::Strict).unwrap();
        }
    }
}

/// Each row of Table A.45 at the edge of what it allows, and what a
/// profile does not restrict: these keep their profile, and parse in
/// strict mode.
#[test]
fn what_table_a45_allows_parses_in_strict_mode() {
    let p0 = Stream::new(1);
    let p1 = Stream::new(2);
    let poc_late = vec![1, 0, 0, 1, 2, 1, 0, 0, 0, 0, 1, 1, 1, 0];
    let mut cases: Vec<(&str, Stream)> = Vec::new();
    // Profile 0: t, p and s of the code-block style, alone and together.
    for style in [0x04, 0x10, 0x20, 0x34] {
        let s = Stream {
            style,
            ..p0.clone()
        };
        cases.push(("termination, predictable termination, segmentation", s));
    }
    cases.extend([
        (
            "code-blocks of 32 by 32",
            Stream {
                block: (3, 3),
                ..p0.clone()
            },
        ),
        (
            "a shift of 37",
            Stream {
                main: vec![(0xFF5E, vec![0, 0, 37])],
                ..p0.clone()
            },
        ),
        (
            "an RGN in a tile-part header",
            Stream {
                tile_header: vec![(0xFF5E, vec![0, 0, 37])],
                ..p0.clone()
            },
        ),
        (
            "sampling every 1, 2 and 4",
            Stream {
                sub: vec![(1, 1), (2, 2), (4, 4), (4, 1), (1, 2)],
                ..p0.clone()
            },
        ),
        (
            "one tile of 128 at its lowest resolution",
            Stream {
                tile: (256, 256),
                ..p0.clone()
            },
        ),
        (
            "one tile that is not square",
            Stream {
                size: (200, 100),
                tile: (200, 100),
                ..p0.clone()
            },
        ),
        (
            "one tile larger than the image",
            Stream {
                size: (100, 100),
                tile: (512, 512),
                levels: 0,
                ..p0.clone()
            },
        ),
        (
            "a fifth component with no levels",
            Stream {
                tile: (256, 256),
                sub: vec![(1, 1); 5],
                main: vec![(0xFF53, vec![4, 0, 0, 4, 4, 0, 1])],
                ..p0.clone()
            },
        ),
        (
            "a POC whose first progression starts at 0",
            Stream {
                main: vec![(0xFF5F, vec![0, 0, 0, 1, 1, 1, 0, 1, 0, 0, 1, 2, 1, 0])],
                ..p0.clone()
            },
        ),
        (
            "a tile-part header's POC that starts at 0",
            Stream {
                tile_header: vec![(0xFF5F, vec![0, 0, 0, 1, 2, 1, 2])],
                ..p0.clone()
            },
        ),
        (
            "precincts of 128 by 128",
            Stream {
                precincts: Some(vec![0x77, 0x77]),
                ..p0.clone()
            },
        ),
        (
            "precincts of 64 by 64 on a resolution of 64",
            Stream {
                precincts: Some(vec![0x66, 0x77]),
                ..p0.clone()
            },
        ),
        (
            "four precincts on a resolution of 256",
            Stream {
                tile: (256, 256),
                precincts: Some(vec![0x77, 0x77]),
                ..p0.clone()
            },
        ),
        // Profile 1.
        (
            "tiles of 2048 sampled every 2",
            Stream {
                size: (4096, 2048),
                tile: (2048, 2048),
                sub: vec![(2, 2), (2, 4)],
                levels: 4,
                ..p1.clone()
            },
        ),
        (
            "tiles of 1024",
            Stream {
                size: (2048, 1024),
                tile: (1024, 1024),
                levels: 3,
                ..p1.clone()
            },
        ),
        (
            "one tile that is not square",
            Stream {
                size: (300, 200),
                tile: (300, 200),
                levels: 2,
                ..p1.clone()
            },
        ),
        (
            "an origin off 0",
            Stream {
                origin: (5, 7),
                tile_origin: (3, 2),
                ..p1.clone()
            },
        ),
        (
            "a shift of 37",
            Stream {
                main: vec![(0xFF5E, vec![0, 0, 37])],
                ..p1.clone()
            },
        ),
        (
            "sampling every 3 by 5",
            Stream {
                sub: vec![(3, 5)],
                ..p1.clone()
            },
        ),
        (
            "code-blocks of 4 by 64",
            Stream {
                block: (0, 4),
                ..p1.clone()
            },
        ),
        (
            "code-blocks of 64 by 4",
            Stream {
                block: (4, 0),
                ..p1.clone()
            },
        ),
        (
            "every code-block style",
            Stream {
                style: 0x3F,
                ..p1.clone()
            },
        ),
        (
            "PPT",
            Stream {
                ppt: true,
                ..p1.clone()
            },
        ),
        (
            "PPM",
            Stream {
                ppm: true,
                ..p1.clone()
            },
        ),
        (
            "a COD in a tile-part header",
            Stream {
                tile_header: vec![(0xFF52, vec![0, 0, 0, 1, 0, 1, 4, 4, 0, 1])],
                ..p1.clone()
            },
        ),
        (
            "a fifth component with no levels",
            Stream {
                tile: (256, 256),
                sub: vec![(1, 1); 5],
                main: vec![(0xFF53, vec![4, 0, 0, 4, 4, 0, 1])],
                ..p1.clone()
            },
        ),
        (
            "a POC whose first progression starts late",
            Stream {
                main: vec![(0xFF5F, poc_late)],
                ..p1.clone()
            },
        ),
        (
            "tile-parts out of the tiles' order",
            Stream {
                order: Some(vec![1, 0, 2, 3]),
                ..p1.clone()
            },
        ),
        (
            "precincts of 16 by 16",
            Stream {
                precincts: Some(vec![0x44, 0x44]),
                ..p1.clone()
            },
        ),
    ]);
    for (what, s) in cases {
        let profile = s.rsiz - 1;
        let parsed = Codestream::parse(
            &s.bytes(),
            pnj2k::ParseOptions::new().mode(Mode::Strict).limits(wide()),
        );
        assert!(
            parsed.is_ok(),
            "Profile {profile}, {what}: {:?}",
            parsed.err()
        );
    }
}
