//! JP2 files (T.800 Annex I) around the codestream, read back by the
//! decoder's JP2 reader.

use super::*;
use crate::jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2Header, Palette, Resolution};

/// Parses `bytes` strictly, which fails on any box missing, misplaced or
/// at odds with the codestream, and gives its JP2 header.
fn header_of(bytes: &[u8]) -> Jp2Header {
    let cs = Codestream::parse(bytes, Mode::Strict).expect("parses");
    cs.jp2_header().expect("a JP2 file").clone()
}

/// A restricted ICC profile of `class`: monochrome of gamma 1.8 where
/// `grey`, else three-component matrix-based.
fn icc(class: &[u8; 4], grey: bool) -> Vec<u8> {
    let curve = b"curv\0\0\0\0\0\0\0\x01\x01\xCD".to_vec();
    let xyz = |x: f64, y: f64, z: f64| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for v in [x, y, z] {
            t.extend_from_slice(&((v * 65536.0).round() as i32).to_be_bytes());
        }
        t
    };
    let tags: Vec<(&[u8; 4], Vec<u8>)> = if grey {
        vec![(b"kTRC", curve)]
    } else {
        vec![
            (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
            (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
            (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
            (b"rTRC", curve.clone()),
            (b"gTRC", curve.clone()),
            (b"bTRC", curve),
        ]
    };
    let mut p = vec![0u8; 128];
    p[12..16].copy_from_slice(class);
    p[16..20].copy_from_slice(if grey { b"GRAY" } else { b"RGB " });
    p[20..24].copy_from_slice(b"XYZ ");
    p[36..40].copy_from_slice(b"acsp");
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    let mut offset = 132 + 12 * tags.len();
    let mut data = Vec::new();
    for (sig, t) in &tags {
        p.extend_from_slice(*sig);
        p.extend_from_slice(&(offset as u32).to_be_bytes());
        p.extend_from_slice(&(t.len() as u32).to_be_bytes());
        data.extend_from_slice(t);
        offset += t.len();
    }
    p.extend(data);
    let size = p.len() as u32;
    p[..4].copy_from_slice(&size.to_be_bytes());
    p
}

#[test]
fn the_colour_specification_follows_the_channels() {
    let (w, h) = (24u32, 20u32);
    let opacity = |c: u16| ChannelDefinition::new(c, ChannelDefinition::OPACITY, 0);
    let colour = |c: u16, k: u16| ChannelDefinition::new(c, ChannelDefinition::COLOUR, k);
    // The box lists every channel (T.800 I.5.3.6): those left out take the
    // colours in turn.
    for (channels, defs, want, written) in [
        (1u8, vec![], Colour::GREYSCALE, vec![]),
        (
            2,
            vec![opacity(1)],
            Colour::GREYSCALE,
            vec![colour(0, 1), opacity(1)],
        ),
        (3, vec![], Colour::SRGB, vec![]),
        (
            4,
            vec![opacity(3)],
            Colour::SRGB,
            vec![colour(0, 1), colour(1, 2), colour(2, 3), opacity(3)],
        ),
    ] {
        let px = texture(w, h, channels, u32::from(channels));
        let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
        let params = EncodeParams::builder()
            .reversible(true)
            .jp2(Jp2::new().channels(&defs))
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let h = header_of(&bytes);
        assert_eq!(h.colour, [want], "{channels} channels");
        assert_eq!(h.channels, written);
        assert_eq!(
            (h.width, h.height, h.components),
            (w, 20, u16::from(channels))
        );
        assert_eq!((h.bits_per_component, h.compression), (7, 7));
        assert_eq!(h.component_bits, [] as [u8; 0]);
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{channels} channels");
    }
}

/// A JPH file, which HT code-blocks make of the file, has one opacity
/// channel at most, of the whole image (T.814 D.6.1); a JP2 file may
/// have more, each of its own colours (T.800 I.5.3.6), or one of a single
/// colour.
#[test]
fn a_jph_file_has_one_opacity_channel_of_the_whole_image() {
    let (w, h) = (24u32, 20u32);
    let px = texture(w, h, 5, 3);
    let image = ImageRef::new(&px, w, h, (w * 5) as usize, 5);
    // Red, green and blue, then opacity of red and premultiplied opacity
    // of green, or opacity of red and a channel of no type.
    let two = [
        ChannelDefinition::new(3, ChannelDefinition::OPACITY, 1),
        ChannelDefinition::new(4, ChannelDefinition::PREMULTIPLIED_OPACITY, 2),
    ];
    let of_one = [
        ChannelDefinition::new(3, ChannelDefinition::OPACITY, 1),
        ChannelDefinition::new(4, ChannelDefinition::UNSPECIFIED, 65535),
    ];
    for defs in [&two, &of_one] {
        let params = |style: BlockStyle| {
            EncodeParams::builder()
                .reversible(true)
                .colour_transform(Some(false))
                .block_style(style)
                .jp2(Jp2::new().channels(defs))
                .build()
                .unwrap()
        };
        let err = Encoder::new(params(BlockStyle::HT))
            .encode(&image)
            .unwrap_err();
        assert!(
            matches!(err, Error::InvalidParameter(ref m) if m.contains("T.814 D.6.1")),
            "{err}"
        );
        let bytes = Encoder::new(params(BlockStyle::NONE))
            .encode(&image)
            .unwrap();
        Codestream::parse(&bytes, Mode::Strict).unwrap();
    }
    // One of the whole image is a JPH file's too.
    let one = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 1),
        ChannelDefinition::new(1, ChannelDefinition::OPACITY, 0),
    ];
    let px = texture(w, h, 2, 2);
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let params = EncodeParams::builder()
        .reversible(true)
        .block_style(BlockStyle::HT)
        .jp2(Jp2::new().channels(&one))
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    Codestream::parse(&bytes, Mode::Strict).unwrap();
}

/// A JPH file of grey and opacity whose colour is parameterised needs only
/// its opacity channel defined: the other is its one colour, luma, as
/// where both are defined, and the files are the same.
#[test]
fn a_parameterised_grey_needs_only_its_opacity_defined() {
    let (w, h) = (24u32, 20u32);
    let px = texture(w, h, 2, 2);
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let colour = Colour::Parameterised {
        primaries: 1,
        transfer: 13,
        matrix: 0,
        full_range: true,
    };
    let encode = |defs: &[ChannelDefinition]| {
        let params = EncodeParams::builder()
            .reversible(true)
            .block_style(BlockStyle::HT)
            .jp2(Jp2::new().colour(colour.clone()).channels(defs))
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let grey = ChannelDefinition::new(0, ChannelDefinition::COLOUR, 1);
    let opacity = ChannelDefinition::new(1, ChannelDefinition::OPACITY, 0);
    let alone = encode(&[opacity]);
    assert!(alone == encode(&[grey, opacity]));
    let header = header_of(&alone);
    assert_eq!(header.channels, [grey, opacity]);
    let conversion = crate::colour::Conversion::of(Some(&header), 2).unwrap();
    assert_eq!(conversion.colours(), 1);
}

/// T.814 Table D.3 takes any of H.273's enumerated code points, and a JPH
/// file is written of those its conversion to sRGB does not know too:
/// BT.2100's PQ and HLG, unspecified ones, and XYZ's primaries, over three
/// channels or one. The header reads back as asked for in strict mode; a
/// decode gives the samples, and one to sRGB is refused (`Unsupported`).
#[test]
fn code_points_an_srgb_decode_does_not_convert_are_written() {
    let (w, h) = (16u32, 12u32);
    for (primaries, transfer, matrix, full_range) in [
        (9, 16, 9, false),
        (9, 18, 9, false),
        (2, 2, 2, true),
        (10, 17, 0, true),
    ] {
        let colour = Colour::Parameterised {
            primaries,
            transfer,
            matrix,
            full_range,
        };
        for channels in [3u8, 1] {
            let px = texture(w, h, channels, 5);
            let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
            let params = EncodeParams::builder()
                .reversible(true)
                .colour_transform(Some(false))
                .block_style(BlockStyle::HT)
                .jp2(Jp2::new().colour(colour.clone()))
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            assert_eq!(
                header_of(&bytes).colour,
                std::slice::from_ref(&colour),
                "{colour:?}"
            );
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            let mut decoder = Decoder::new();
            let plain = decoder.decode(&cs, &bytes, &DecodeRequest::new()).unwrap();
            assert_eq!(plain.as_u8().unwrap(), px, "{colour:?}");
            let srgb = decoder.decode(&cs, &bytes, &DecodeRequest::new().srgb(true));
            assert!(matches!(srgb, Err(Error::Unsupported(_))), "{colour:?}");
        }
    }
}

#[test]
fn every_header_box_reads_back_as_written() {
    // Components of 12 and 8 bits, the second signed, on a grid off the
    // origin: BPC 255 and a bits per component box.
    let (w, h) = (30u32, 18u32);
    let a: Vec<u16> = (0..w * h).map(|i| (i * 37 % 4096) as u16).collect();
    let b: Vec<i32> = (0..w * h).map(|i| (i * 11 % 256) as i32 - 128).collect();
    let c: Vec<u16> = (0..w * h).map(|i| (i * 53 % 4096) as u16).collect();
    let comps = [
        ComponentRef::new(&*a, w, h, w as usize).precision(12, false),
        ComponentRef::new(&*b, w, h, w as usize).precision(8, true),
        ComponentRef::new(&*c, w, h, w as usize).precision(12, false),
    ];
    let image = Components::new(w, h, &comps).offset(3, 5);
    let capture = Resolution::new((3, 2, 4), (11, 2, -2));
    let display = Resolution::new((72, 1, 0), (96, 1, 0));
    // The colours in another order than the components'.
    let defs = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 3),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 1),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 2),
    ];
    let profile = icc(b"mntr", false);
    let jp2 = Jp2::new()
        .colour(Colour::Icc(profile.clone()))
        .channels(&defs)
        .capture_resolution(capture)
        .display_resolution(display)
        .colourspace_unknown(true);
    let params = EncodeParams::builder()
        .reversible(true)
        .jp2(jp2)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode_components(&image).unwrap();
    let got = header_of(&bytes);
    assert_eq!(
        (
            got.width,
            got.height,
            got.components,
            got.bits_per_component
        ),
        (w, h, 3, 255)
    );
    assert_eq!(got.component_bits, [11, 0x87, 11]);
    assert!(got.colourspace_unknown);
    assert!(!got.intellectual_property);
    assert_eq!(got.colour, [Colour::Icc(profile)]);
    assert_eq!(got.channels, defs);
    assert_eq!(got.capture_resolution, Some(capture));
    assert_eq!(got.display_resolution, Some(display));
    assert_eq!(got.palette, None);
    // The codestream inside decodes exactly.
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    assert_eq!(
        planes.planes()[1].get(4, 2),
        i64::from(b[(2 * w + 4) as usize])
    );
    // The file is the signature, the file type box, the header box and
    // the codestream box, which runs to the end.
    assert_eq!(&bytes[..12], b"\x00\x00\x00\x0cjP  \r\n\x87\n");
    assert_eq!(
        &bytes[12..32],
        b"\x00\x00\x00\x14ftypjp2 \x00\x00\x00\x00jp2 "
    );
    let jp2h = u32::from_be_bytes(bytes[32..36].try_into().unwrap()) as usize;
    let at = 32 + jp2h;
    assert_eq!(&bytes[at + 4..at + 8], b"jp2c");
    let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!(at + len, bytes.len());
    assert_eq!(&bytes[at + 8..at + 10], [0xFF, 0x4F]);
}

#[test]
fn a_palette_image_decodes_through_its_palette() {
    // Indices of 3 bits into eight entries of an 8-bit, a 12-bit signed
    // and a 1-bit column: red and blue the first, green the third, and
    // the signed one a fourth channel, of no colour, since sRGB takes
    // unsigned channels alone (T.800 Table I.10).
    let (w, h) = (16u32, 12u32);
    let idx: Vec<u8> = (0..w * h).map(|i| (i * 5 % 8) as u8).collect();
    let comps = [ComponentRef::new(&*idx, w, h, w as usize).precision(3, false)];
    let columns = [(8u8, false), (12, true), (1, false)];
    let values: Vec<i64> = (0..8)
        .flat_map(|e| [e * 30, e * 500 - 2048, e % 2])
        .collect();
    let palette = Palette::new(&columns, values.clone());
    let mapping = [
        ComponentMapping::palette(0, 0),
        ComponentMapping::palette(0, 2),
        ComponentMapping::palette(0, 0),
        ComponentMapping::palette(0, 1),
    ];
    let params = EncodeParams::builder()
        .reversible(true)
        .jp2(Jp2::new().palette(palette.clone(), &mapping))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode_components(&Components::new(w, h, &comps))
        .unwrap();
    let got = header_of(&bytes);
    assert_eq!(got.palette, Some(palette));
    assert_eq!(got.mapping, mapping);
    // NE, NPC and B, then entry 0: 0, then -2048 as 12 bits padded above
    // with zeros (T.800 I.5.3.4), then 0.
    let pclr = bytes.windows(4).position(|w| w == b"pclr").unwrap() + 4;
    assert_eq!(bytes[pclr..pclr + 6], [0, 8, 3, 7, 0x8B, 0]);
    assert_eq!(bytes[pclr + 6..pclr + 10], [0x00, 0x08, 0x00, 0x00]);
    assert_eq!(got.colour, [Colour::SRGB]);
    assert_eq!(got.bits_per_component, 2);
    assert_eq!(got.channels[3].kind, ChannelDefinition::UNSPECIFIED);
    // The channels are the palette's columns, looked up.
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let img = Decoder::new()
        .decode(&cs, &bytes, &request().format(PixelFormat::Rgba16))
        .unwrap();
    let px = img.as_u16().unwrap();
    for (i, &e) in idx.iter().enumerate() {
        let e = usize::from(e);
        // An 8-bit column is scaled to 16 bits.
        let want0 = (values[3 * e] * 65535 + 127) / 255;
        assert_eq!(i64::from(px[4 * i]), want0, "pixel {i}");
        assert_eq!(px[4 * i + 2], px[4 * i], "pixel {i}");
    }
}

#[test]
fn an_alpha_channel_dropped_takes_its_definition_with_it() {
    let (w, h) = (16u32, 16u32);
    let mut px = texture(w, h, 4, 9);
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
    let image = ImageRef::new(&px, w, h, (w * 4) as usize, 4);
    let defs = [
        ChannelDefinition::new(0, 0, 1),
        ChannelDefinition::new(1, 0, 2),
        ChannelDefinition::new(2, 0, 3),
        ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0),
    ];
    let jp2 = Jp2::new().channels(&defs);
    for params in [
        EncodeParams::second_life(),
        EncodeParams::builder()
            .drop_opaque_alpha(true)
            .build()
            .unwrap(),
    ] {
        let bytes = Encoder::new(params.into_builder().jp2(jp2.clone()).build().unwrap())
            .encode(&image)
            .unwrap();
        let got = header_of(&bytes);
        assert_eq!(got.components, 3);
        // R, G and B in order are what a reader assumes, so T.800 I.5.3.6
        // has no channel definition box say so.
        assert_eq!(got.channels, []);
        assert!(!bytes.windows(4).any(|w| w == b"cdef"));
        assert_eq!(got.colour, [Colour::SRGB]);
    }
    // Kept, the channel keeps it.
    let bytes = Encoder::new(EncodeParams::builder().jp2(jp2).build().unwrap())
        .encode(&image)
        .unwrap();
    assert_eq!(header_of(&bytes).channels, defs);
}

/// An opaque alpha dropped from an image of a palette takes with it each
/// channel the component mapping makes of it as it is, and their
/// definitions, later channels taking their numbers: the file is the
/// palette's colours alone. One the mapping looks up in the palette is
/// kept, its samples being indices, as one that is not opaque is.
#[test]
fn an_alpha_dropped_takes_the_channels_a_mapping_makes_of_it() {
    let (w, h) = (16u32, 16u32);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 4) as u8, 255]).collect();
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let values: Vec<i64> = (0..4)
        .flat_map(|e| [e * 60, 255 - e * 60, e * 20])
        .collect();
    let palette = Palette::new(&[(8, false); 3], values.clone());
    let (pal, direct) = (ComponentMapping::palette, ComponentMapping::direct);
    let def = ChannelDefinition::new;
    let opacity = ChannelDefinition::OPACITY;
    let encode = |drop: bool, mapping: &[ComponentMapping], defs: &[ChannelDefinition]| {
        let jp2 = Jp2::new().palette(palette.clone(), mapping).channels(defs);
        let params = EncodeParams::builder()
            .reversible(true)
            .drop_opaque_alpha(drop)
            .jp2(jp2)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image)
    };
    // Red, green and blue of the palette and then the alpha; and the alpha
    // first, then blue, green and red.
    let cases = [
        (
            [pal(0, 0), pal(0, 1), pal(0, 2), direct(1)],
            vec![def(3, opacity, 0)],
            vec![],
        ),
        (
            [direct(1), pal(0, 2), pal(0, 1), pal(0, 0)],
            vec![def(0, opacity, 0), def(1, 0, 3), def(2, 0, 2), def(3, 0, 1)],
            vec![def(0, 0, 3), def(1, 0, 2), def(2, 0, 1)],
        ),
    ];
    for (mapping, defs, kept) in cases {
        for drop in [true, false] {
            let bytes = encode(drop, &mapping, &defs).unwrap();
            let got = header_of(&bytes);
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            let img = Decoder::new().decode(&cs, &bytes, &request()).unwrap();
            let n = if drop { 3 } else { 4 };
            assert_eq!(img.format().channels(), n, "{mapping:?}, {drop}");
            for (i, p) in img.as_u8().unwrap().chunks(n).enumerate() {
                let e = i % 4 * 3;
                let want = [values[e], values[e + 1], values[e + 2], 255];
                assert!(p.iter().zip(want).all(|(&p, w)| i64::from(p) == w));
            }
            if drop {
                assert_eq!(got.components, 1);
                let left: Vec<_> = mapping.into_iter().filter(|m| m.component == 0).collect();
                assert_eq!(got.mapping, left);
                assert_eq!(got.channels, kept);
            }
        }
    }
    // The alpha as indices of the third column of a palette of 256
    // entries, opaque at 255: it is kept, and the file is the one an encode
    // that never drops it writes, which a strict parse reads whole and
    // which decodes to the palette's colours.
    let wide: Vec<i64> = (0..256).flat_map(|e| [e, 255 - e, e / 2]).collect();
    let wide = Palette::new(&[(8, false); 3], wide);
    let mapping = [pal(0, 0), pal(0, 1), pal(1, 2)];
    let encode = |drop: bool| {
        let jp2 = Jp2::new().palette(wide.clone(), &mapping);
        let params = EncodeParams::builder()
            .reversible(true)
            .drop_opaque_alpha(drop)
            .jp2(jp2)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let bytes = encode(true);
    assert_eq!(bytes, encode(false));
    let got = header_of(&bytes);
    assert_eq!(got.components, 2);
    assert_eq!(got.palette, Some(wide));
    assert_eq!(got.mapping, mapping);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
    let img = Decoder::new().decode(&cs, &bytes, &request()).unwrap();
    assert_eq!(img.format().channels(), 3);
    for (i, p) in img.as_u8().unwrap().chunks(3).enumerate() {
        let e = (i % 4) as u8;
        assert_eq!(p, [e, 255 - e, 127], "pixel {i}");
    }
}

/// The last channel is taken for alpha as the JP2 header's channel
/// definitions, completed as a written header's are, say it is (T.800
/// I.5.3.6, Table I.16). Under premultiplied opacity, whose colours are 0
/// where it is, and under opacity of red alone, beside which green and
/// blue stay seen, nothing is filled: the file is the one an encode that
/// fills nothing writes. A channel defined as a colour, or left a colour
/// by completing the definitions, is neither dropped nor filled under,
/// opaque or not, so that whether an encode succeeds does not hang on the
/// pixels; opacity of the whole image, and premultiplied opacity opaque
/// everywhere, are.
#[test]
fn an_alpha_is_taken_as_the_channel_definitions_say() {
    let (w, h) = (16u32, 16u32);
    let def = ChannelDefinition::new;
    let (opacity, premultiplied) = (
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    );
    let encode = |px: &[u8], channels: u8, defs: &[ChannelDefinition], fill: bool, drop| {
        let image = ImageRef::new(px, w, h, (w * u32::from(channels)) as usize, channels);
        let params = EncodeParams::builder()
            .reversible(true)
            .fill_transparent(fill)
            .drop_opaque_alpha(drop)
            .jp2(Jp2::new().channels(defs))
            .build()
            .unwrap();
        Encoder::new(params).encode(&image)
    };
    // RGBA whose left half is transparent and black, as premultiplied
    // samples are there.
    let mut rgba = texture(w, h, 4, 3);
    for (i, p) in rgba.chunks_mut(4).enumerate() {
        if i as u32 % w < w / 2 {
            p.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            p[3] = 200;
        }
    }
    let colours = [def(0, 0, 1), def(1, 0, 2), def(2, 0, 3)];
    let with = |last| [&colours[..], &[last]].concat();
    for last in [def(3, premultiplied, 0), def(3, opacity, 1)] {
        let filled = encode(&rgba, 4, &with(last), true, false).unwrap();
        assert!(filled == encode(&rgba, 4, &with(last), false, false).unwrap());
        let (out, ..) = decode_all(&filled, 0);
        assert_eq!(out, rgba, "{last:?}");
    }
    let straight = encode(&rgba, 4, &with(def(3, opacity, 0)), true, false).unwrap();
    assert!(straight != encode(&rgba, 4, &with(def(3, opacity, 0)), false, false).unwrap());
    // Opaque, premultiplied opacity is dropped as opacity is.
    let mut opaque = rgba.clone();
    for a in opaque.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
    let dropped = encode(&opaque, 4, &with(def(3, premultiplied, 0)), false, true).unwrap();
    assert_eq!(header_of(&dropped).components, 3);
    // Grey and opacity, the opacity first: the grey, white everywhere, is
    // kept whether the definitions name it or completing them does; and
    // black on the left, it is no alpha to fill under.
    let white: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i * 7 % 256) as u8, 255])
        .collect();
    let mut black = white.clone();
    for (i, p) in black.chunks_mut(2).enumerate() {
        p[1] = if i as u32 % w < w / 2 { 0 } else { 90 };
    }
    for defs in [
        &[def(0, opacity, 0), def(1, 0, 1)][..],
        &[def(0, opacity, 0)],
    ] {
        for (px, fill, drop) in [(&white, false, true), (&black, true, false)] {
            let bytes = encode(px, 2, defs, fill, drop).unwrap();
            assert_eq!(header_of(&bytes).components, 2, "{defs:?}");
            let (out, ..) = decode_all(&bytes, 0);
            assert_eq!(out, *px, "{defs:?}");
        }
    }
}

/// The fill under transparent pixels takes the alpha for opacity where it
/// is one. An alpha the component mapping looks up in the palette holds
/// indices: a pixel of index 0 is no more transparent than one of any
/// other, so nothing is filled, and every pixel decodes to its palette
/// colours. An alpha the mapping takes as it is still says where the fill
/// goes.
#[test]
fn a_fill_takes_no_alpha_a_palette_looks_up() {
    let (w, h) = (16u32, 16u32);
    let px: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i % 4) as u8, if i % 3 == 0 { 0 } else { 255 }])
        .collect();
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let values: Vec<i64> = (0..256).flat_map(|e| [e, 255 - e, e / 2]).collect();
    let palette = Palette::new(&[(8, false); 3], values);
    let (pal, direct) = (ComponentMapping::palette, ComponentMapping::direct);
    let encode = |fill: bool, mapping: &[ComponentMapping], defs: &[ChannelDefinition]| {
        let jp2 = Jp2::new().palette(palette.clone(), mapping).channels(defs);
        let params = EncodeParams::builder()
            .reversible(true)
            .fill_transparent(fill)
            .jp2(jp2)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let decode = |bytes: &[u8]| {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
        Decoder::new().decode(&cs, bytes, &request()).unwrap()
    };
    // The second component as indices of the palette's third column.
    let mapping = [pal(0, 0), pal(0, 1), pal(1, 2)];
    let bytes = encode(true, &mapping, &[]);
    let img = decode(&bytes);
    assert_eq!(img.format().channels(), 3);
    for (i, p) in img.as_u8().unwrap().chunks(3).enumerate() {
        let e = (i % 4) as u8;
        let third = if i % 3 == 0 { 0 } else { 127 };
        assert_eq!(p, [e, 255 - e, third], "pixel {i}");
    }
    assert!(
        bytes == encode(false, &mapping, &[]),
        "the file a fill makes"
    );
    // The second component as the opacity of the palette's colours: the
    // colour under its 0s is filled, and the rest decodes as it was.
    let mapping = [pal(0, 0), pal(0, 1), pal(0, 2), direct(1)];
    let defs = [ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0)];
    let bytes = encode(true, &mapping, &defs);
    assert!(bytes != encode(false, &mapping, &defs), "nothing filled");
    let img = decode(&bytes);
    assert_eq!(img.format().channels(), 4);
    for (i, p) in img.as_u8().unwrap().chunks(4).enumerate() {
        let e = (i % 4) as u8;
        if i % 3 != 0 {
            assert_eq!(p, [e, 255 - e, e / 2, 255], "pixel {i}");
        }
    }
}

/// A resize averages the samples around each pixel it makes, but those of
/// a component a JP2 palette looks up are indices, whose average looks up
/// a colour of none of them. Such an image is resized by nearest pixels:
/// shrunk and grown, every pixel decodes to the channels of the image's
/// pixel whose centre is nearest its own, whether the palette looks up the
/// colours, beside an alpha taken as it is, or the second component alone.
#[test]
fn a_resize_copies_the_nearest_pixels_of_an_image_a_palette_looks_up() {
    let (w, h) = (16u32, 12u32);
    let source = |x: u32, y: u32| {
        let alpha = if (x + 2 * y).is_multiple_of(3) {
            0
        } else {
            255
        };
        [((x * 37 + y * 11) % 256) as u8, alpha]
    };
    let px: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| source(x, y)))
        .collect();
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let values: Vec<i64> = (0..256).flat_map(|e| [e, 255 - e, e / 2]).collect();
    let palette = Palette::new(&[(8, false); 3], values);
    let (pal, direct) = (ComponentMapping::palette, ComponentMapping::direct);
    let colours = [pal(0, 0), pal(0, 1), pal(0, 2), direct(1)];
    let opacity = [ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0)];
    let second = [direct(0), pal(1, 2)];
    // The channels each mapping makes of a pixel of the image.
    let channels = |mapping: &[ComponentMapping], [e, a]: [u8; 2]| match mapping.len() {
        4 => vec![e, 255 - e, e / 2, a],
        _ => vec![e, a / 2],
    };
    for (mapping, defs) in [(&colours[..], &opacity[..]), (&second[..], &[][..])] {
        for (tw, th) in [(8u32, 6u32), (11, 7), (24, 17)] {
            let jp2 = Jp2::new().palette(palette.clone(), mapping).channels(defs);
            let params = EncodeParams::builder()
                .reversible(true)
                .resize(tw, th)
                .jp2(jp2)
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
            let img = Decoder::new().decode(&cs, &bytes, &request()).unwrap();
            assert_eq!((img.width(), img.height()), (tw, th));
            let n = channels(mapping, [0, 0]).len();
            assert_eq!(img.format().channels(), n);
            let near = |i: u32, to: u32, from: u32| {
                ((f64::from(i) + 0.5) * f64::from(from) / f64::from(to)).floor() as u32
            };
            for (i, p) in img.as_u8().unwrap().chunks(n).enumerate() {
                let (x, y) = (i as u32 % tw, i as u32 / tw);
                let want = channels(mapping, source(near(x, tw, w), near(y, th, h)));
                assert_eq!(p, want, "{mapping:?} at {tw}x{th}: pixel ({x}, {y})");
            }
        }
    }
}

/// Under an alpha taken as it is, a fill gives a pixel of no alpha the
/// indices of a pixel with alpha near it, where an average of the indices
/// around would look up a colour of none of them: every pixel decodes to
/// the colours of a pixel with alpha.
#[test]
fn a_fill_under_palette_colours_copies_a_pixel_with_alpha() {
    let (w, h) = (16u32, 16u32);
    let clear = |x: u32, y: u32| x < 3 || y >= 13;
    let px: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            match (clear(x, y), y % 2) {
                (true, _) => [77, 0],
                (false, 0) => [10, 255],
                (false, _) => [200, 255],
            }
        })
        .collect();
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let values: Vec<i64> = (0..256).flat_map(|e| [e, 255 - e, e / 2]).collect();
    let palette = Palette::new(&[(8, false); 3], values);
    let (pal, direct) = (ComponentMapping::palette, ComponentMapping::direct);
    let mapping = [pal(0, 0), pal(0, 1), pal(0, 2), direct(1)];
    let defs = [ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0)];
    let encode = |fill: bool| {
        let jp2 = Jp2::new()
            .palette(palette.clone(), &mapping)
            .channels(&defs);
        let params = EncodeParams::builder()
            .reversible(true)
            .fill_transparent(fill)
            .jp2(jp2)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let bytes = encode(true);
    assert!(bytes != encode(false), "nothing filled");
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
    let img = Decoder::new().decode(&cs, &bytes, &request()).unwrap();
    let colour = |e: u8| [e, 255 - e, e / 2];
    for (i, p) in img.as_u8().unwrap().chunks(4).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        if clear(x, y) {
            assert_eq!(p[3], 0, "pixel ({x}, {y})");
            assert!(
                p[..3] == colour(10) || p[..3] == colour(200),
                "pixel ({x}, {y}): {p:?}"
            );
        } else {
            let e = if y % 2 == 0 { 10 } else { 200 };
            assert_eq!(p, [colour(e)[0], colour(e)[1], colour(e)[2], 255]);
        }
    }
}

/// An image of channels past its colours holds a channel definition box
/// listing every channel (T.800 I.5.3.6), with or without a definition
/// given: the colours in order, then channels of unspecified type and no
/// association. An image of its colours alone has none.
#[test]
fn auxiliary_channels_are_defined_where_no_definition_is_given() {
    let (w, h) = (16u32, 12u32);
    let colour = |k: u16| ChannelDefinition::new(k, ChannelDefinition::COLOUR, k + 1);
    let auxiliary = |k: u16| {
        ChannelDefinition::new(
            k,
            ChannelDefinition::UNSPECIFIED,
            ChannelDefinition::NO_ASSOCIATION,
        )
    };
    for (channels, space, want) in [
        (1u8, Colour::GREYSCALE, vec![]),
        (2, Colour::GREYSCALE, vec![colour(0), auxiliary(1)]),
        (3, Colour::SRGB, vec![]),
        (
            4,
            Colour::SRGB,
            vec![colour(0), colour(1), colour(2), auxiliary(3)],
        ),
    ] {
        let px = texture(w, h, channels, 3);
        let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
        let params = EncodeParams::builder()
            .reversible(true)
            .jp2(Jp2::new())
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let got = header_of(&bytes);
        assert_eq!(got.colour, [space], "{channels} channels");
        assert_eq!(got.channels, want, "{channels} channels");
        assert_eq!(
            bytes.windows(4).any(|w| w == b"cdef"),
            !want.is_empty(),
            "{channels} channels"
        );
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{channels} channels");
    }
}

#[test]
fn channel_definitions_of_colours_in_order_write_no_box() {
    let (w, h) = (8u32, 8u32);
    let rgb = texture(w, h, 3, 5);
    let image = ImageRef::new(&rgb, w, h, (w * 3) as usize, 3);
    let encode = |defs: &[ChannelDefinition]| {
        let jp2 = Jp2::new().channels(defs);
        Encoder::new(EncodeParams::builder().jp2(jp2).build().unwrap())
            .encode(&image)
            .unwrap()
    };
    let in_order = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 1),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 2),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 3),
    ];
    // Given whole, or in part and completed, the definitions only restate
    // the order a reader assumes.
    for defs in [&in_order[..], &in_order[..1]] {
        let bytes = encode(defs);
        assert!(!bytes.windows(4).any(|w| w == b"cdef"), "{defs:?}");
        assert_eq!(header_of(&bytes).channels, []);
    }
    // Reordered, the box says so.
    let swapped = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 2),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 1),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 3),
    ];
    assert_eq!(header_of(&encode(&swapped)).channels, swapped);
}

#[test]
fn headers_t800_does_not_allow_are_refused() {
    let (w, h) = (8u32, 8u32);
    let grey = texture(w, h, 1, 3);
    let rgb = texture(w, h, 3, 4);
    let refused = |px: &[u8], n: u8, jp2: Jp2| {
        let image = ImageRef::new(px, w, h, (w * u32::from(n)) as usize, n);
        match Encoder::new(EncodeParams::builder().jp2(jp2).build().unwrap()).encode(&image) {
            Err(Error::InvalidParameter(m)) => {
                assert!(m.starts_with("JP2: ") && !m.contains("  "), "{m}");
            }
            other => panic!("{other:?}"),
        }
    };
    let palette = || Palette::new(&[(8, false)], vec![0, 255]);
    // Enumerated spaces JP2 does not allow, and profiles outside the
    // restricted set.
    refused(&rgb, 3, Jp2::new().colour(Colour::Enumerated(12)));
    refused(&rgb, 3, Jp2::new().colour(Colour::Icc(icc(b"prtr", false))));
    refused(&rgb, 3, Jp2::new().colour(Colour::Icc(vec![0; 20])));
    // More colours than channels.
    refused(&grey, 1, Jp2::new().colour(Colour::SRGB));
    refused(
        &grey,
        1,
        Jp2::new().colour(Colour::Icc(icc(b"scnr", false))),
    );
    // Channel definitions of a channel the image lacks, twice, of an
    // unknown kind, or associated with a colour the space lacks.
    refused(
        &grey,
        1,
        Jp2::new().channels(&[ChannelDefinition::new(1, 0, 1)]),
    );
    refused(
        &rgb,
        3,
        Jp2::new().channels(&[
            ChannelDefinition::new(0, 0, 1),
            ChannelDefinition::new(0, 0, 1),
        ]),
    );
    refused(
        &rgb,
        3,
        Jp2::new().channels(&[ChannelDefinition::new(0, 3, 1)]),
    );
    refused(
        &rgb,
        3,
        Jp2::new().channels(&[ChannelDefinition::new(0, 0, 4)]),
    );
    // Two channels of one colour, and so a colour of none; and a colour no
    // channel left out can take.
    refused(
        &rgb,
        3,
        Jp2::new().channels(&[
            ChannelDefinition::new(0, 0, 1),
            ChannelDefinition::new(1, 0, 1),
        ]),
    );
    refused(
        &rgb,
        3,
        Jp2::new().channels(&[
            ChannelDefinition::new(0, 1, 0),
            ChannelDefinition::new(1, 1, 0),
        ]),
    );
    // A resolution of a numerator of 0.
    let none = Resolution {
        vertical_numerator: 0,
        vertical_denominator: 1,
        vertical_exponent: 0,
        horizontal_numerator: 1,
        horizontal_denominator: 1,
        horizontal_exponent: 0,
    };
    refused(&rgb, 3, Jp2::new().capture_resolution(none));
    // Palettes without a mapping, of no entries or too many, of values
    // outside their columns, and mappings past the components or columns.
    refused(&grey, 1, Jp2::new().palette(palette(), &[]));
    // More channels than a channel definition box can describe, refused
    // as that rather than as a missing mapping.
    let long = vec![ComponentMapping::palette(0, 0); 65_536];
    let image = ImageRef::new(&grey, w, h, w as usize, 1);
    match Encoder::new(
        EncodeParams::builder()
            .jp2(Jp2::new().palette(palette(), &long))
            .build()
            .unwrap(),
    )
    .encode(&image)
    {
        Err(Error::InvalidParameter(m)) => {
            assert!(m.contains("65536 channels"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    refused(
        &grey,
        1,
        Jp2::new().palette(
            Palette::new(&[(8, false)], vec![]),
            &[ComponentMapping::palette(0, 0)],
        ),
    );
    refused(
        &grey,
        1,
        Jp2::new().palette(
            Palette::new(&[(8, false)], vec![0; 1025]),
            &[ComponentMapping::palette(0, 0)],
        ),
    );
    refused(
        &grey,
        1,
        Jp2::new().palette(
            Palette::new(&[(8, false)], vec![0, 256]),
            &[ComponentMapping::palette(0, 0)],
        ),
    );
    refused(
        &grey,
        1,
        Jp2::new().palette(
            Palette::new(&[(39, false)], vec![0]),
            &[ComponentMapping::palette(0, 0)],
        ),
    );
    refused(
        &grey,
        1,
        Jp2::new().palette(palette(), &[ComponentMapping::palette(1, 0)]),
    );
    refused(
        &grey,
        1,
        Jp2::new().palette(palette(), &[ComponentMapping::palette(0, 1)]),
    );
    // A resolution of no denominator.
    refused(
        &grey,
        1,
        Jp2::new().display_resolution(Resolution::new((1, 0, 0), (1, 1, 0))),
    );
}

/// Encodes `comps` into a JP2 file with `jp2`'s header, or gives the
/// encoder's refusal.
fn jp2_of(comps: &[ComponentRef<'_>], jp2: Jp2) -> Result<Vec<u8>, Error> {
    let (w, h) = (comps[0].width, comps[0].height);
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .jp2(jp2)
        .build()
        .unwrap();
    Encoder::new(params).encode_components(&Components::new(w, h, comps))
}

/// Holds `r` to a refusal whose message names `clause`, its words one
/// space apart.
fn refused_by(r: Result<Vec<u8>, Error>, clause: &str) {
    match r {
        Err(Error::InvalidParameter(m)) => assert!(m.contains(clause) && !m.contains("  "), "{m}"),
        Ok(_) => panic!("written, where {clause} refuses it"),
        Err(e) => panic!("{e}"),
    }
}

/// sRGB, greyscale and sYCC "shall be used with channels carrying unsigned
/// values only" (T.800 Table I.10): a colour channel of signed values, a
/// component's or a palette column's, given those spaces by default or
/// named, is refused. A signed channel of no colour is taken, and so is a
/// signed colour under an ICC profile, which I.5.3.3 discourages and does
/// not forbid.
#[test]
fn enumerated_colour_spaces_take_unsigned_channels_alone() {
    let (w, h) = (8u32, 8u32);
    let plain: Vec<u8> = texture(w, h, 1, 2);
    let signed: Vec<i32> = (0..w * h).map(|i| (i * 11 % 256) as i32 - 128).collect();
    let u = || ComponentRef::new(&*plain, w, h, w as usize);
    let s = || ComponentRef::new(&*signed, w, h, w as usize).precision(8, true);
    let clause = "T.800 Table I.10";
    // Grey by default, sRGB by default and named, and sYCC.
    refused_by(jp2_of(&[s()], Jp2::new()), clause);
    refused_by(jp2_of(&[u(), s(), u()], Jp2::new()), clause);
    refused_by(
        jp2_of(&[s(), u(), u()], Jp2::new().colour(Colour::SRGB)),
        clause,
    );
    refused_by(
        jp2_of(&[u(), u(), s()], Jp2::new().colour(Colour::SYCC)),
        clause,
    );
    // A signed channel defined as a colour, out of the components' order.
    let defs = [
        ChannelDefinition::new(0, ChannelDefinition::UNSPECIFIED, 65535),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 1),
    ];
    refused_by(jp2_of(&[u(), s()], Jp2::new().channels(&defs)), clause);
    // A signed palette column as a colour.
    let idx: Vec<u8> = (0..w * h).map(|i| (i % 2) as u8).collect();
    let index = || ComponentRef::new(&*idx, w, h, w as usize).precision(1, false);
    let palette = Palette::new(&[(8, false), (8, true)], vec![0, -128, 255, 127]);
    let through = |k: u8| ComponentMapping::palette(0, k);
    let mapping = [through(0), through(1), through(0)];
    refused_by(
        jp2_of(&[index()], Jp2::new().palette(palette.clone(), &mapping)),
        clause,
    );
    // Signed, but of no colour: a component, and a palette column.
    let bytes = jp2_of(&[u(), s()], Jp2::new()).unwrap();
    assert_eq!(
        header_of(&bytes).channels[1].kind,
        ChannelDefinition::UNSPECIFIED
    );
    let mapping = [through(0), through(0), through(0), through(1)];
    jp2_of(&[index()], Jp2::new().palette(palette, &mapping)).unwrap();
    // Under an ICC profile.
    let grey = Colour::Icc(icc(b"mntr", true));
    jp2_of(&[s()], Jp2::new().colour(grey)).unwrap();
}

/// "All opacity channels shall be mapped from unsigned components" (T.800
/// Table I.16): an opacity or premultiplied opacity channel of signed
/// values, a component's or a palette column's, is refused, whatever its
/// association; an unsigned one is taken.
#[test]
fn opacity_comes_of_unsigned_components_alone() {
    let (w, h) = (8u32, 8u32);
    let plain: Vec<u8> = texture(w, h, 1, 3);
    let signed: Vec<i32> = (0..w * h).map(|i| (i * 13 % 256) as i32 - 128).collect();
    let u = || ComponentRef::new(&*plain, w, h, w as usize);
    let s = || ComponentRef::new(&*signed, w, h, w as usize).precision(8, true);
    let clause = "T.800 Table I.16";
    let def = |kind: u16, association: u16| [ChannelDefinition::new(1, kind, association)];
    let (opacity, premultiplied) = (
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    );
    for kind in [opacity, premultiplied] {
        for association in [0, 1] {
            let defs = def(kind, association);
            refused_by(jp2_of(&[u(), s()], Jp2::new().channels(&defs)), clause);
            let bytes = jp2_of(&[u(), u()], Jp2::new().channels(&defs)).unwrap();
            assert_eq!(header_of(&bytes).channels[1], defs[0]);
        }
    }
    // Through a palette: the column's sign is the channel's.
    let idx: Vec<u8> = (0..w * h).map(|i| (i % 2) as u8).collect();
    let index = || ComponentRef::new(&*idx, w, h, w as usize).precision(1, false);
    let mapping = [
        ComponentMapping::palette(0, 0),
        ComponentMapping::palette(0, 1),
    ];
    let palette = |signed: bool| Palette::new(&[(8, false), (8, signed)], vec![0, 0, 255, 127]);
    let jp2 = |signed: bool| {
        Jp2::new()
            .palette(palette(signed), &mapping)
            .channels(&def(opacity, 0))
    };
    refused_by(jp2_of(&[index()], jp2(true)), clause);
    jp2_of(&[index()], jp2(false)).unwrap();
}

/// "There shall be either exactly one opacity channel, exactly one
/// pre-multiplied opacity channel, or neither associated with a single
/// colour channel in an image" (T.800 I.5.3.6): one of the whole image
/// is associated with every colour, so a colour may not have two, of
/// either kind, its own or the image's. Each colour may have its own.
#[test]
fn a_colour_has_one_opacity_channel_at_most() {
    let (w, h) = (8u32, 8u32);
    let plain: Vec<u8> = texture(w, h, 1, 4);
    let u = || ComponentRef::new(&*plain, w, h, w as usize);
    let rgb_and_two = || [u(), u(), u(), u(), u()];
    let (opacity, premultiplied) = (
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    );
    let defs = |a: (u16, u16), b: (u16, u16)| {
        [
            ChannelDefinition::new(3, a.0, a.1),
            ChannelDefinition::new(4, b.0, b.1),
        ]
    };
    for (a, b) in [
        // Both of the whole image, of a colour, or one of each.
        ((opacity, 0), (premultiplied, 0)),
        ((opacity, 1), (premultiplied, 1)),
        ((premultiplied, 3), (opacity, 0)),
        ((opacity, 0), (opacity, 2)),
    ] {
        let jp2 = Jp2::new().channels(&defs(a, b));
        refused_by(jp2_of(&rgb_and_two(), jp2), "T.800 I.5.3.6");
    }
    for (a, b) in [
        ((opacity, 1), (premultiplied, 2)),
        ((opacity, 3), (opacity, 2)),
        ((premultiplied, 0), (ChannelDefinition::UNSPECIFIED, 65535)),
    ] {
        let jp2 = Jp2::new().channels(&defs(a, b));
        let bytes = jp2_of(&rgb_and_two(), jp2).unwrap();
        assert_eq!(header_of(&bytes).channels[3..], defs(a, b));
    }
}

/// The header box of `bytes`, which follows the signature and file type
/// boxes, and the type of the box after it.
fn header_box(bytes: &[u8]) -> (&[u8], &[u8]) {
    let len = u32::from_be_bytes(bytes[32..36].try_into().unwrap()) as usize;
    (&bytes[32..32 + len], &bytes[32 + len + 4..32 + len + 8])
}

/// T.800 Tables I.5, I.11, I.19 and I.20: the image header's HEIGHT, WIDTH,
/// NC, BPC, C, UnkC and IPR; the colour specification's METH, PREC, APPROX
/// and EnumCS; the channel definitions' N, then Cn, Typ and Asoc for each;
/// and each resolution's two numerators and denominators, vertical first,
/// before its two exponents.
#[test]
fn the_header_boxes_are_written_as_annex_i_lays_them_out() {
    let (w, h) = (30u32, 18u32);
    let px = texture(w, h, 4, 2);
    let image = ImageRef::new(&px, w, h, (w * 4) as usize, 4);
    for unknown in [false, true] {
        let jp2 = Jp2::new()
            .channels(&[ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0)])
            .capture_resolution(Resolution::new((3, 2, 4), (11, 2, -2)))
            .display_resolution(Resolution::new((72, 1, 0), (300, 7, -128)))
            .colourspace_unknown(unknown);
        let bytes = Encoder::new(EncodeParams::builder().jp2(jp2).build().unwrap())
            .encode(&image)
            .unwrap();
        let want = [
            &b"\x00\x00\x00\x7Bjp2h"[..],
            b"\x00\x00\x00\x16ihdr\x00\x00\x00\x12\x00\x00\x00\x1E\x00\x04\x07\x07",
            &[u8::from(unknown), 0],
            b"\x00\x00\x00\x0Fcolr\x01\x00\x00\x00\x00\x00\x10",
            b"\x00\x00\x00\x22cdef\x00\x04",
            b"\x00\x00\x00\x00\x00\x01",
            b"\x00\x01\x00\x00\x00\x02",
            b"\x00\x02\x00\x00\x00\x03",
            b"\x00\x03\x00\x01\x00\x00",
            b"\x00\x00\x00\x2Cres ",
            b"\x00\x00\x00\x12resc\x00\x03\x00\x02\x00\x0B\x00\x02\x04\xFE",
            b"\x00\x00\x00\x12resd\x00\x48\x00\x01\x01\x2C\x00\x07\x00\x80",
        ]
        .concat();
        let (header, next) = header_box(&bytes);
        assert_eq!(header, want);
        assert_eq!(next, b"jp2c");
    }
}

/// T.800 I.5.3.1 and I.5.3.2: components that differ in depth or sign
/// write a BPC of 255 and a bits per component box of each one's sign bit
/// over its depth less 1.
#[test]
fn differing_depths_write_bpc_255_and_a_bits_per_component_box() {
    let (w, h) = (30u32, 18u32);
    let grey: Vec<u16> = (0..w * h).map(|i| (i * 37 % 4096) as u16).collect();
    let aux: Vec<i32> = (0..w * h).map(|i| (i * 11 % 256) as i32 - 128).collect();
    let comps = [
        ComponentRef::new(&*grey, w, h, w as usize).precision(12, false),
        ComponentRef::new(&*aux, w, h, w as usize).precision(8, true),
    ];
    let unspecified = ChannelDefinition::new(
        1,
        ChannelDefinition::UNSPECIFIED,
        ChannelDefinition::NO_ASSOCIATION,
    );
    let params = EncodeParams::builder()
        .reversible(true)
        .jp2(Jp2::new().channels(&[unspecified]))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode_components(&Components::new(w, h, &comps))
        .unwrap();
    let want = [
        &b"\x00\x00\x00\x4Djp2h"[..],
        b"\x00\x00\x00\x16ihdr\x00\x00\x00\x12\x00\x00\x00\x1E\x00\x02\xFF\x07\x00\x00",
        b"\x00\x00\x00\x0Abpcc\x0B\x87",
        b"\x00\x00\x00\x0Fcolr\x01\x00\x00\x00\x00\x00\x11",
        b"\x00\x00\x00\x16cdef\x00\x02",
        b"\x00\x00\x00\x00\x00\x01",
        b"\x00\x01\xFF\xFF\xFF\xFF",
    ]
    .concat();
    assert_eq!(header_box(&bytes).0, want);
}

/// T.800 Tables I.12 and I.15: the palette's NE, NPC and each B, then its
/// values entry by entry, each in the low bits of whole bytes; and the
/// mapping's CMP, MTYP and PCOL for each channel, MTYP 1 through the
/// palette and 0 direct with a PCOL of 0.
#[test]
fn a_palette_and_its_mapping_are_written_as_annex_i_lays_them_out() {
    let (w, h) = (8u32, 8u32);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 2) as u8, i as u8]).collect();
    let image = ImageRef::new(&px, w, h, (w * 2) as usize, 2);
    let palette = Palette::new(
        &[(10, false), (8, true), (4, false)],
        vec![513, -2, 5, 1023, 127, 15],
    );
    let mapping = [
        ComponentMapping::palette(0, 0),
        ComponentMapping::palette(0, 1),
        ComponentMapping::palette(0, 2),
        ComponentMapping::direct(1),
    ];
    let unspecified = |c| {
        ChannelDefinition::new(
            c,
            ChannelDefinition::UNSPECIFIED,
            ChannelDefinition::NO_ASSOCIATION,
        )
    };
    let jp2 = Jp2::new()
        .colour(Colour::GREYSCALE)
        .palette(palette, &mapping)
        .channels(&[
            unspecified(1),
            unspecified(2),
            ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0),
        ]);
    let params = EncodeParams::builder()
        .reversible(true)
        .jp2(jp2)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let want = [
        &b"\x00\x00\x00\x7Djp2h"[..],
        b"\x00\x00\x00\x16ihdr\x00\x00\x00\x08\x00\x00\x00\x08\x00\x02\x07\x07\x00\x00",
        b"\x00\x00\x00\x0Fcolr\x01\x00\x00\x00\x00\x00\x11",
        b"\x00\x00\x00\x16pclr\x00\x02\x03\x09\x87\x03",
        b"\x02\x01\xFE\x05",
        b"\x03\xFF\x7F\x0F",
        b"\x00\x00\x00\x18cmap",
        b"\x00\x00\x01\x00",
        b"\x00\x00\x01\x01",
        b"\x00\x00\x01\x02",
        b"\x00\x01\x00\x00",
        b"\x00\x00\x00\x22cdef\x00\x04",
        b"\x00\x00\x00\x00\x00\x01",
        b"\x00\x01\xFF\xFF\xFF\xFF",
        b"\x00\x02\xFF\xFF\xFF\xFF",
        b"\x00\x03\x00\x01\x00\x00",
    ]
    .concat();
    assert_eq!(header_box(&bytes).0, want);
    // The file reads back strictly, and decodes through the palette.
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.warnings(), []);
    let req = request().format(PixelFormat::Rgba8);
    let img = Decoder::new().decode(&cs, &bytes, &req).unwrap();
    let colours = [[128, 126, 85], [255, 255, 255]];
    for (got, src) in img.as_u8().unwrap().chunks(4).zip(px.chunks(2)) {
        let c = colours[usize::from(src[0])];
        assert_eq!(got, [c[0], c[1], c[2], src[1]]);
    }
}

#[test]
fn a_codestream_box_past_32_bits_takes_an_extended_length() {
    let mut b = Vec::new();
    crate::encoder::jp2::codestream_box(&mut b, 100);
    assert_eq!(b, b"\x00\x00\x00\x6cjp2c");
    b.clear();
    let len = u64::from(u32::MAX);
    crate::encoder::jp2::codestream_box(&mut b, len);
    let mut want = b"\x00\x00\x00\x01jp2c".to_vec();
    want.extend_from_slice(&(len + 16).to_be_bytes());
    assert_eq!(b, want);
}
