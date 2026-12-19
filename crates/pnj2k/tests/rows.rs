//! Rows handed out a band at a time as a decode makes them
//! ([`Decoder::decode_rows`]).
#![cfg(feature = "rows")]

use std::sync::atomic::{AtomicBool, Ordering};

use pnj2k::decode::{ImageMut, PixelFormat, RowSink, Rows, ScopedThreads};
use pnj2k::encode::Tiles;
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

/// An image of `channels` channels with edges, gradients and noise, so
/// that every subband holds data.
fn pixels(width: u32, height: u32, channels: u8) -> Vec<u8> {
    let mut v = Vec::new();
    let mut seed = 0x1234_5678u32;
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let edge = if (x / 7 + y / 5 + c) % 3 == 0 { 120 } else { 0 };
                let ramp = (x * 3 + y * 2 + c * 40) % 120;
                v.push((edge + ramp + (seed >> 28)) as u8);
            }
        }
    }
    v
}

/// The codestream `params` makes of `pixels(width, height, channels)`.
fn encode(width: u32, height: u32, channels: u8, params: EncodeParams) -> Vec<u8> {
    let px = pixels(width, height, channels);
    let image = ImageRef::new(
        &px,
        width,
        height,
        width as usize * usize::from(channels),
        channels,
    );
    Encoder::new(params).encode(&image).unwrap()
}

/// The image's pixels, filled from the rows handed out, checked to come
/// top to bottom, each once, in bands of four from a multiple of four.
struct Collect {
    width: u32,
    height: u32,
    format: PixelFormat,
    channels: usize,
    pixels: Vec<u8>,
    next: u32,
}

impl Collect {
    fn new(cs: &Codestream, req: &DecodeRequest<'_>) -> Self {
        let shape = cs.decoded_shape(req).unwrap();
        let (width, height) = (shape.width, shape.height);
        let channels = shape.format.channels();
        Self {
            width,
            height,
            format: shape.format,
            channels,
            pixels: vec![0; width as usize * height as usize * channels],
            next: 0,
        }
    }
}

impl RowSink for Collect {
    fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
        assert_eq!(rows.width(), self.width);
        assert_eq!(rows.format(), self.format);
        assert_eq!(rows.top(), self.next, "the rows in order");
        assert_eq!(rows.top() % 4, 0);
        assert_eq!(rows.height(), (self.height - self.next).min(4));
        let row = self.width as usize * self.channels;
        for k in 0..rows.height() {
            let y = (rows.top() + k) as usize;
            self.pixels[y * row..(y + 1) * row].copy_from_slice(rows.row(k));
        }
        self.next += rows.height();
        Ok(())
    }
}

/// A decode into pixels of `req`.
fn decoded(cs: &Codestream, data: &[u8], req: &DecodeRequest<'_>) -> (u32, u32, Vec<u8>) {
    let shape = cs.decoded_shape(req).unwrap();
    let row = shape.width as usize * shape.format.channels();
    let mut px = vec![0u8; row * shape.height as usize];
    Decoder::new()
        .decode_into(
            cs,
            data,
            req,
            ImageMut::new(&mut px, shape.width, shape.height, row),
        )
        .unwrap();
    (shape.width, shape.height, px)
}

/// Decodes `data` with `req`, handing out rows, and holds them to a decode
/// into pixels, byte for byte. Gives the pixels.
fn check(data: &[u8], req: &DecodeRequest<'_>) -> Vec<u8> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let mut sink = Collect::new(&cs, req);
    Decoder::new()
        .decode_rows(&cs, data, req, &mut sink)
        .unwrap();
    let (w, h, px) = decoded(&cs, data, req);
    assert_eq!((sink.width, sink.height), (w, h));
    assert_eq!(sink.next, h, "every row");
    assert!(sink.pixels == px, "the decode's pixels");
    sink.pixels
}

/// Second Life's textures, one tile of 9/7 with the colour transform.
#[test]
fn second_life_textures_give_the_rows_of_their_pixels() {
    for (w, h, n) in [
        (64, 64, 3),
        (128, 64, 4),
        (256, 256, 3),
        (64, 128, 1),
        (32, 32, 2),
    ] {
        let data = encode(w, h, n, EncodeParams::second_life());
        check(&data, &DecodeRequest::new());
    }
}

/// Heights that leave a band of one to three rows, and images smaller
/// than a band.
#[test]
fn the_last_band_has_the_rows_left() {
    for (w, h) in [(37, 23), (300, 201), (5, 1), (1, 7), (1, 1), (17, 3)] {
        let data = encode(w, h, 3, EncodeParams::second_life());
        check(&data, &DecodeRequest::new());
    }
}

/// The 5/3, and the 9/7 with no colour transform.
#[test]
fn reversible_and_plain_components_give_their_rows() {
    let lossless = EncodeParams::builder().reversible(true).build().unwrap();
    for n in [1, 2, 3, 4] {
        check(&encode(96, 80, n, lossless.clone()), &DecodeRequest::new());
    }
    let lossy = EncodeParams::builder().levels(3).build().unwrap();
    check(&encode(96, 80, 4, lossy), &DecodeRequest::new());
}

/// Tiles stacked one above another hand out their rows as one image's;
/// tiles side by side are decoded first and handed out from there.
#[test]
fn tiles_give_the_rows_of_the_whole_image() {
    for tiles in [
        Tiles::new(200, 48),
        Tiles::new(64, 64),
        Tiles::new(200, 150),
    ] {
        let params = EncodeParams::builder().tiles(tiles).build().unwrap();
        check(&encode(200, 150, 3, params), &DecodeRequest::new());
    }
}

/// A decode spread over threads hands out the same rows.
#[test]
fn threads_hand_out_the_same_rows() {
    let data = encode(512, 384, 4, EncodeParams::second_life());
    let alone = check(&data, &DecodeRequest::new());
    let threads = ScopedThreads::new(4);
    let over = check(&data, &DecodeRequest::new().executor(&threads));
    assert!(alone == over);
}

/// A prefix of a texture, and a decode that discards levels, hand out the
/// rows of the pixels they decode to.
#[test]
fn prefixes_and_discards_hand_out_what_they_decode() {
    let data = encode(256, 256, 3, EncodeParams::second_life());
    for len in [600, 2400, 9600] {
        let prefix = &data[..len.min(data.len())];
        check(prefix, &DecodeRequest::new());
    }
    for reduce in [1, 2, 5] {
        check(&data, &DecodeRequest::new().reduce(reduce));
    }
}

/// A sink's error ends the decode, which gives it.
#[test]
fn a_sinks_error_ends_the_decode() {
    struct Stop(u32);
    impl RowSink for Stop {
        fn rows(&mut self, _: Rows<'_>) -> Result<(), Error> {
            self.0 += 1;
            if self.0 == 3 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }
    }
    let data = encode(64, 64, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut stop = Stop(0);
    let r = Decoder::new().decode_rows(&cs, &data, &DecodeRequest::new(), &mut stop);
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    assert_eq!(stop.0, 3, "no band after the error");
}

/// A sink's error is the decode's whatever it says: one that reads as the
/// decoder's own refusal on `max_decoded_bytes`, after which a decode over
/// threads is made again on fewer, ends the decode as any other.
#[test]
fn a_sinks_refusal_is_not_tried_again() {
    const REFUSAL: Error = Error::LimitExceeded {
        what: "decoded bytes",
        value: 2,
        limit: 1,
    };
    struct RefuseOnce(u32);
    impl RowSink for RefuseOnce {
        fn rows(&mut self, _: Rows<'_>) -> Result<(), Error> {
            self.0 += 1;
            if self.0 == 1 { Err(REFUSAL) } else { Ok(()) }
        }
    }
    let data = encode(128, 128, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let threads = ScopedThreads::new(2);
    let req = DecodeRequest::new().executor(&threads);
    let mut sink = RefuseOnce(0);
    let r = Decoder::new().decode_rows(&cs, &data, &req, &mut sink);
    assert_eq!(r.unwrap_err(), REFUSAL);
    assert_eq!(sink.0, 1, "no band after the error");
}

/// A cancelled decode hands out no more rows, also where the image is
/// decoded before the first of them: here the sink raises the flag as it
/// takes one.
#[test]
fn a_cancelled_decode_hands_out_no_more_rows() {
    struct Cancel<'f>(&'f AtomicBool, u32);
    impl RowSink for Cancel<'_> {
        fn rows(&mut self, _: Rows<'_>) -> Result<(), Error> {
            self.0.store(true, Ordering::Relaxed);
            self.1 += 1;
            Ok(())
        }
    }
    for side in [32, 128] {
        let tiles = Tiles::new(side, side);
        let params = EncodeParams::builder().tiles(tiles).build().unwrap();
        let data = encode(128, 128, 3, params);
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let flag = AtomicBool::new(false);
        let mut sink = Cancel(&flag, 0);
        let req = DecodeRequest::new().cancel(&flag);
        let r = Decoder::new().decode_rows(&cs, &data, &req, &mut sink);
        assert_eq!(r.unwrap_err(), Error::Cancelled, "tiles of {side}");
        assert_eq!(sink.1, 1, "tiles of {side}");
    }
}

/// What rows are not handed out of is refused before anything is decoded;
/// a region is handed out as its decode gives it.
#[test]
fn requests_rows_cannot_take_are_refused() {
    let data = encode(64, 64, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut sink = Collect::new(&cs, &DecodeRequest::new());
    let flipped = DecodeRequest::new().flip_rows(true);
    let r = Decoder::new().decode_rows(&cs, &data, &flipped, &mut sink);
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{r:?}");
    assert_eq!(sink.next, 0, "nothing handed out");
    check(&data, &DecodeRequest::new().region(5, 9, 30, 17));
}
