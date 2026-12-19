//! Rows handed out a band at a time as a decode makes them, with the mip
//! levels below them ([`Decoder::decode_rows`]).
#![cfg(feature = "rows")]

use pnj2k::decode::{ImageMut, RowSink, Rows, ScopedThreads};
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

/// Every level's pixels, filled from the rows handed out, checked to come
/// top to bottom, each once, in bands of four from a multiple of four.
struct Collect {
    levels: Vec<Level>,
}

struct Level {
    width: u32,
    height: u32,
    channels: usize,
    pixels: Vec<u8>,
    next: u32,
}

impl Collect {
    fn new(cs: &Codestream, req: &DecodeRequest<'_>, levels: u8) -> Self {
        let channels = cs.decoded_shape(req).unwrap().format.channels();
        let levels = (0..levels)
            .map(|m| {
                let (width, height) = cs.mip_size(req, m).unwrap();
                Level {
                    width,
                    height,
                    channels,
                    pixels: vec![0; width as usize * height as usize * channels],
                    next: 0,
                }
            })
            .collect();
        Self { levels }
    }
}

impl RowSink for Collect {
    fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
        let level = &mut self.levels[usize::from(rows.level())];
        assert_eq!(rows.width(), level.width);
        assert_eq!(
            rows.top(),
            level.next,
            "level {}'s rows in order",
            rows.level()
        );
        assert_eq!(rows.top() % 4, 0);
        assert!(rows.height() == 4 || rows.top() + rows.height() == level.height);
        let row = level.width as usize * level.channels;
        for k in 0..rows.height() {
            let y = (rows.top() + k) as usize;
            level.pixels[y * row..(y + 1) * row].copy_from_slice(rows.row(k));
        }
        level.next += rows.height();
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

/// The rounded mean of each two by two pixels of `above`, as each level
/// below the first is made.
fn halved(above: &Level, width: u32, height: u32) -> Vec<u8> {
    let ch = above.channels;
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let (y0, x0) = (2 * y, 2 * x);
            let y1 = if y0 + 1 < above.height { y0 + 1 } else { y0 };
            let x1 = if x0 + 1 < above.width { x0 + 1 } else { x0 };
            for c in 0..ch {
                let at = |x: u32, y: u32| {
                    u32::from(above.pixels[(y * above.width + x) as usize * ch + c])
                };
                out.push(((at(x0, y0) + at(x1, y0) + at(x0, y1) + at(x1, y1) + 2) >> 2) as u8);
            }
        }
    }
    out
}

/// The most levels an image of `width` by `height` has.
fn most(width: u32, height: u32) -> u8 {
    (32 - width.max(height).leading_zeros()) as u8
}

/// Decodes `data` with `req`, handing out rows with every mip level, and
/// holds them: the first level to a decode into pixels, byte for byte, and
/// every other level to the mean of the one above. Gives the levels.
fn check(data: &[u8], req: &DecodeRequest<'_>) -> Vec<Level> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let shape = cs.decoded_shape(req).unwrap();
    let levels = most(shape.width, shape.height);
    let mut sink = Collect::new(&cs, req, levels);
    Decoder::new()
        .decode_rows(&cs, data, req, levels, &mut sink)
        .unwrap();
    let (w, h, base) = decoded(&cs, data, req);
    assert_eq!((sink.levels[0].width, sink.levels[0].height), (w, h));
    assert!(
        sink.levels[0].pixels == base,
        "the first level is the decode's pixels"
    );
    for m in 1..usize::from(levels) {
        let (above, level) = sink.levels.split_at(m);
        let level = &level[0];
        assert_eq!(level.next, level.height, "level {m} whole");
        let want = halved(&above[m - 1], level.width, level.height);
        assert!(
            level.pixels == want,
            "level {m} is the mean of the one above"
        );
    }
    sink.levels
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
    for (a, b) in alone.iter().zip(&over) {
        assert!(a.pixels == b.pixels);
    }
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
    let r = Decoder::new().decode_rows(&cs, &data, &DecodeRequest::new(), 7, &mut stop);
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    assert_eq!(stop.0, 3, "no band after the error");
}

/// What rows or a chain of mip levels cannot be is refused before anything
/// is decoded; a region alone is handed out as its decode gives it.
#[test]
fn requests_a_chain_cannot_take_are_refused() {
    let data = encode(64, 64, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let refused = |req: &DecodeRequest<'_>, levels: u8| {
        let mut sink = Collect::new(&cs, &DecodeRequest::new(), 7);
        let r = Decoder::new().decode_rows(&cs, &data, req, levels, &mut sink);
        assert!(matches!(r, Err(Error::InvalidRequest(_))), "{r:?}");
        assert!(
            sink.levels.iter().all(|l| l.next == 0),
            "nothing handed out"
        );
    };
    refused(&DecodeRequest::new().flip_rows(true), 1);
    refused(&DecodeRequest::new(), 0);
    refused(&DecodeRequest::new(), 8);
    refused(&DecodeRequest::new().region(8, 8, 16, 16), 2);
    let region = DecodeRequest::new().region(5, 9, 30, 17);
    let (w, h, px) = decoded(&cs, &data, &region);
    let mut sink = Collect::new(&cs, &region, 1);
    Decoder::new()
        .decode_rows(&cs, &data, &region, 1, &mut sink)
        .unwrap();
    assert_eq!((sink.levels[0].width, sink.levels[0].height), (w, h));
    assert!(sink.levels[0].pixels == px);
}
