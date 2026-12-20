//! Converting to sRGB through any colour specification, an ICC profile of
//! any bytes above all, never panics, gives the shape the headers promise,
//! and gives it again alike.
//!
//! The input's first byte chooses the image and the decode: bits 0-1 its
//! channels less 1 (grey, grey and alpha, RGB, RGBA), bit 2 16-bit
//! output, bit 3 strict mode, bit 4 an enumerated colour space, the next
//! four bytes, rather than a profile, bit 5 a JPH file rather than a JP2
//! one, bit 6 channel definitions that make the last channel opacity. The
//! rest is the colour specification box's contents past its method: the
//! ICC profile, or the colour space. A JP2 file takes an enumerated colour
//! space (method 1) or a restricted profile (method 2) around a small
//! lossless codestream of that many channels; a JPH file, around an HTJ2K
//! one, a parameterised colour space (method 5, T.814 D.4.3: H.273's
//! colour primaries, transfer characteristics and matrix coefficients,
//! two bytes each, and a byte whose top bit is the full range flag) where
//! bit 4 says, or else any input profile (method 3).

#![no_main]

mod held;

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Limits, Mode,
    decode::PixelFormat,
    encode::{BlockStyle, Content},
};

/// The side of the image.
const SIDE: u32 = 16;

/// An image of `channels` channels, busy enough that every sample value
/// a conversion's tables hold is met, coded losslessly, once: in HT
/// code-blocks, as a JPH file holds them, where `ht`.
fn codestream(channels: u8, ht: bool) -> &'static [u8] {
    static CODESTREAMS: [OnceLock<Vec<u8>>; 8] = [const { OnceLock::new() }; 8];
    CODESTREAMS[usize::from(ht) * 4 + usize::from(channels - 1)].get_or_init(|| {
        let n = (SIDE * SIDE) as usize * usize::from(channels);
        let px: Vec<u8> = (0..n).map(|i| (i * 37 % 256) as u8).collect();
        let style = if ht { BlockStyle::HT } else { BlockStyle::NONE };
        let params = EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .content(Content::Data)
            .block_style(style)
            .build()
            .expect("the parameters are in range");
        let row = SIDE as usize * usize::from(channels);
        let image = ImageRef::new(&px, SIDE, SIDE, row, channels);
        Encoder::new(params)
            .encode(&image)
            .expect("the image encodes")
    })
}

fn boxed(out: &mut Vec<u8>, kind: &[u8; 4], contents: &[u8]) {
    out.extend_from_slice(&(contents.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(contents);
}

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, rest @ ..] = input else {
        return;
    };
    if rest.len() > u32::MAX as usize - 64 {
        return;
    }
    let channels = (a & 3) + 1;
    let mode = if a & 8 == 0 {
        Mode::Lenient
    } else {
        Mode::Strict
    };
    let jph = a & 32 != 0;
    let cs = codestream(channels, jph);
    let method = match (jph, a & 16 != 0) {
        (false, false) => 2,
        (false, true) => 1,
        (true, false) => 3,
        (true, true) => 5,
    };
    let mut colr = vec![method, 0, 0];
    colr.extend_from_slice(rest);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&SIDE.to_be_bytes());
    ihdr.extend_from_slice(&SIDE.to_be_bytes());
    ihdr.extend_from_slice(&u16::from(channels).to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 0, 0]);
    let mut jp2h = Vec::new();
    boxed(&mut jp2h, b"ihdr", &ihdr);
    boxed(&mut jp2h, b"colr", &colr);
    if a & 64 != 0 && channels > 1 {
        // Every channel but the last a colour, the first, second and so
        // on; the last opacity, of the whole image.
        let mut cdef = u16::from(channels).to_be_bytes().to_vec();
        for c in 0..u16::from(channels) {
            let (kind, colour) = if c + 1 == u16::from(channels) {
                (1u16, 0u16)
            } else {
                (0, c + 1)
            };
            for field in [c, kind, colour] {
                cdef.extend_from_slice(&field.to_be_bytes());
            }
        }
        boxed(&mut jp2h, b"cdef", &cdef);
    }
    let mut file = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    let brand = if jph { b"jph " } else { b"jp2 " };
    boxed(
        &mut file,
        b"ftyp",
        &[&brand[..], b"\0\0\0\0", brand].concat(),
    );
    boxed(&mut file, b"jp2h", &jp2h);
    boxed(&mut file, b"jp2c", cs);
    let limits = Limits::default().max_decoded_bytes(64 << 20);
    let Ok(parsed) = Codestream::parse(&file, pnj2k::ParseOptions::new().mode(mode).limits(limits))
    else {
        return;
    };
    let mut req = DecodeRequest::new().srgb(true);
    if a & 4 != 0 {
        let format = PixelFormat::from_channels(usize::from(channels), 16);
        req = req.format(format.expect("one to four channels have a format"));
    }
    let shape = parsed.decoded_shape(&req);
    let mut decoder = Decoder::new();
    let first = decoder.decode(&parsed, &file, &req);
    match (&shape, &first) {
        (Ok(s), Ok(image)) => {
            assert_eq!(
                (s.format, s.width, s.height),
                (image.format(), image.width(), image.height())
            );
            assert_eq!((image.width(), image.height()), (SIDE, SIDE));
        }
        (Err(e), Err(f)) => assert_eq!(e, f),
        _ => panic!("the shape {shape:?} and the decode disagree"),
    }
    let again = decoder.decode(&parsed, &file, &req);
    assert_eq!(
        first.map(|i| i.into_pixels()),
        again.map(|i| i.into_pixels())
    );
    // Planes, which convert too.
    let _ = decoder.decode_planes(&parsed, &file, &DecodeRequest::new().srgb(true));
});
