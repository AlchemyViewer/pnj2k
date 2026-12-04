//! Converting to sRGB through any colour specification, an ICC profile of
//! any bytes above all, never panics, gives the shape the headers promise,
//! and gives it again alike.
//!
//! The input's first byte chooses the image and the decode: bits 0-1 its
//! channels less 1 (grey, grey and alpha, RGB, RGBA), bit 2 16-bit
//! output, bit 3 strict mode, bit 4 an enumerated colour space, the next
//! four bytes, rather than a profile. The rest is the ICC profile, put in
//! the colour specification box of a JP2 file around a small lossless
//! codestream of that many channels.

#![no_main]

mod held;

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Limits, Mode,
    decode::PixelFormat, encode::Content,
};

/// The side of the image.
const SIDE: u32 = 16;

/// An image of `channels` channels, busy enough that every sample value
/// a conversion's tables hold is met, coded losslessly, once.
fn codestream(channels: u8) -> &'static [u8] {
    static CODESTREAMS: [OnceLock<Vec<u8>>; 4] = [const { OnceLock::new() }; 4];
    CODESTREAMS[usize::from(channels - 1)].get_or_init(|| {
        let n = (SIDE * SIDE) as usize * usize::from(channels);
        let px: Vec<u8> = (0..n).map(|i| (i * 37 % 256) as u8).collect();
        let params = EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .content(Content::Data)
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
    let cs = codestream(channels);
    let mut colr = vec![if a & 16 == 0 { 2 } else { 1 }, 0, 0];
    colr.extend_from_slice(rest);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&SIDE.to_be_bytes());
    ihdr.extend_from_slice(&SIDE.to_be_bytes());
    ihdr.extend_from_slice(&u16::from(channels).to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 0, 0]);
    let mut jp2h = Vec::new();
    boxed(&mut jp2h, b"ihdr", &ihdr);
    boxed(&mut jp2h, b"colr", &colr);
    let mut file = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    boxed(&mut file, b"ftyp", b"jp2 \0\0\0\0jp2 ");
    boxed(&mut file, b"jp2h", &jp2h);
    boxed(&mut file, b"jp2c", cs);
    let limits = Limits::default().max_decoded_bytes(64 << 20);
    let Ok(parsed) = Codestream::parse_with_limits(&file, mode, limits) else {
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
});
