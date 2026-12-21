//! Rows handed out a band at a time as a decode makes them, with the mip
//! levels below them ([`Decoder::decode_rows`]).
#![cfg(feature = "rows")]

use std::sync::atomic::{AtomicBool, Ordering};

use pnj2k::decode::{ImageMut, MipFilter, Mips, PixelFormat, RowSink, Rows, ScopedThreads};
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
    format: PixelFormat,
    channels: usize,
    pixels: Vec<u8>,
    next: u32,
}

impl Collect {
    fn new(cs: &Codestream, req: &DecodeRequest<'_>, levels: u8) -> Self {
        let format = cs.decoded_shape(req).unwrap().format;
        let channels = format.channels();
        let levels = (0..levels)
            .map(|m| {
                let (width, height) = cs.mip_size(req, m).unwrap();
                Level {
                    width,
                    height,
                    format,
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
        assert_eq!(rows.format(), level.format);
        assert_eq!(
            rows.top(),
            level.next,
            "level {}'s rows in order",
            rows.level()
        );
        assert_eq!(rows.top() % 4, 0);
        assert_eq!(rows.height(), (level.height - level.next).min(4));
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

/// The rounded mean of each two by two pixels of `above`, as the levels
/// below the codestream's lowest resolution are made.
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

/// Decodes `data` with `req`, which discards no level, handing out rows
/// with every mip level, and holds them:
/// the first level to a decode into pixels, byte for byte; each level the
/// codestream has a resolution for, where `passed`, to a decode
/// discarding as many levels, cut to the level's size, within `off` code
/// values; and every other level to the mean of the one above. Gives the
/// levels.
fn check(data: &[u8], req: &DecodeRequest<'_>, passed: bool, off: u8) -> Vec<Level> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let shape = cs.decoded_shape(req).unwrap();
    let levels = most(shape.width, shape.height);
    let mut sink = Collect::new(&cs, req, levels);
    let wavelet = Mips::new().filter(MipFilter::Wavelet);
    Decoder::new()
        .decode_rows(&cs, data, req, levels, &wavelet, &mut sink)
        .unwrap();
    let (w, h, base) = decoded(&cs, data, req);
    assert_eq!((sink.levels[0].width, sink.levels[0].height), (w, h));
    assert!(
        sink.levels[0].pixels == base,
        "the first level is the decode's pixels"
    );
    let lowest = cs.max_reduce();
    for m in 1..usize::from(levels) {
        let (above, level) = sink.levels.split_at(m);
        let level = &level[0];
        assert_eq!(level.next, level.height, "level {m} whole");
        let discard = m as u8;
        if passed && discard <= lowest {
            let (rw, _, reduced) = decoded(&cs, data, &req.clone().reduce(discard));
            let ch = level.channels;
            for y in 0..level.height as usize {
                let got =
                    &level.pixels[y * level.width as usize * ch..][..level.width as usize * ch];
                let want = &reduced[y * rw as usize * ch..][..level.width as usize * ch];
                for (a, b) in got.iter().zip(want) {
                    assert!(a.abs_diff(*b) <= off, "level {m} row {y}: {a} against {b}");
                }
            }
        } else {
            let want = halved(&above[m - 1], level.width, level.height);
            assert!(
                level.pixels == want,
                "level {m} is the mean of the one above"
            );
        }
    }
    sink.levels
}

/// Second Life's textures, one tile of 9/7 with the colour transform:
/// every level the codestream has comes out as a decode of it gives it.
#[test]
fn second_life_textures_give_each_resolution_as_its_own_decode_does() {
    for (w, h, n) in [
        (64, 64, 3),
        (128, 64, 4),
        (256, 256, 3),
        (64, 128, 1),
        (32, 32, 2),
    ] {
        let data = encode(w, h, n, EncodeParams::second_life());
        check(&data, &DecodeRequest::new(), true, 1);
    }
}

/// Sizes off powers of two, where the codestream's resolutions are a pixel
/// wider or higher than the mips, and images too small to have a level.
#[test]
fn odd_sizes_cut_each_resolution_to_its_mip() {
    for (w, h) in [(37, 23), (300, 200), (5, 1), (1, 7), (1, 1), (17, 3)] {
        let data = encode(w, h, 3, EncodeParams::second_life());
        check(&data, &DecodeRequest::new(), true, 1);
    }
}

/// The 5/3, and the 9/7 with no colour transform.
#[test]
fn reversible_and_plain_components_give_their_resolutions() {
    let lossless = EncodeParams::builder().reversible(true).build().unwrap();
    for n in [1, 2, 3, 4] {
        check(
            &encode(96, 80, n, lossless.clone()),
            &DecodeRequest::new(),
            true,
            1,
        );
    }
    let lossy = EncodeParams::builder().levels(3).build().unwrap();
    check(&encode(96, 80, 4, lossy), &DecodeRequest::new(), true, 1);
}

/// Tiles stacked one above another hand out their rows as one image's;
/// tiles side by side are decoded first and handed out from there.
#[test]
fn tiles_give_the_rows_of_the_whole_image() {
    for (tiles, across) in [
        (Tiles::new(200, 48), false),
        (Tiles::new(64, 64), true),
        (Tiles::new(200, 150), false),
    ] {
        let params = EncodeParams::builder().tiles(tiles).build().unwrap();
        check(
            &encode(200, 150, 3, params),
            &DecodeRequest::new(),
            !across,
            1,
        );
    }
}

/// A decode spread over threads hands out the same rows.
#[test]
fn threads_hand_out_the_same_rows() {
    let data = encode(512, 384, 4, EncodeParams::second_life());
    let alone = check(&data, &DecodeRequest::new(), true, 1);
    let threads = ScopedThreads::new(4);
    let over = check(&data, &DecodeRequest::new().parallel_in(&threads), true, 1);
    for (a, b) in alone.iter().zip(&over) {
        assert!(a.pixels == b.pixels);
    }
}

/// A prefix of a texture decodes to rows as it decodes to pixels.
#[test]
fn a_prefix_hands_out_what_it_decodes() {
    let data = encode(256, 256, 3, EncodeParams::second_life());
    for len in [600, 2400, 9600] {
        let prefix = &data[..len.min(data.len())];
        check(prefix, &DecodeRequest::new(), true, 1);
    }
}

/// A decode that discards levels has its own resolution as the first
/// level, and with wavelet mips the levels below from the codestream's
/// resolutions below.
#[test]
fn a_decode_that_discards_levels_starts_its_chain_there() {
    let data = encode(256, 192, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().reduce(2);
    let (w, h, base) = decoded(&cs, &data, &req);
    let mut sink = Collect::new(&cs, &req, most(w, h));
    let wavelet = Mips::new().filter(MipFilter::Wavelet);
    Decoder::new()
        .decode_rows(&cs, &data, &req, most(w, h), &wavelet, &mut sink)
        .unwrap();
    assert!(sink.levels[0].pixels == base);
    let (_, _, quarter) = decoded(&cs, &data, &DecodeRequest::new().reduce(3));
    assert!(sink.levels[1].pixels == quarter);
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
    let r = Decoder::new().decode_rows(
        &cs,
        &data,
        &DecodeRequest::new(),
        7,
        &Mips::new(),
        &mut stop,
    );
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
    let req = DecodeRequest::new().parallel_in(&threads);
    let mut sink = RefuseOnce(0);
    let r = Decoder::new().decode_rows(&cs, &data, &req, 1, &Mips::default(), &mut sink);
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
        let r = Decoder::new().decode_rows(&cs, &data, &req, 1, &Mips::default(), &mut sink);
        assert_eq!(r.unwrap_err(), Error::Cancelled, "tiles of {side}");
        assert_eq!(sink.1, 1, "tiles of {side}");
    }
}

/// What a chain of mip levels cannot be is refused before anything is
/// decoded; a region alone is handed out as its decode gives it.
#[test]
fn requests_a_chain_cannot_take_are_refused() {
    let data = encode(64, 64, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let refused = |req: &DecodeRequest<'_>, levels: u8| {
        let mut sink = Collect::new(&cs, &DecodeRequest::new(), 7);
        let r = Decoder::new().decode_rows(&cs, &data, req, levels, &Mips::new(), &mut sink);
        assert!(matches!(r, Err(Error::InvalidRequest(_))), "{r:?}");
        assert!(
            sink.levels.iter().all(|l| l.next == 0),
            "nothing handed out"
        );
    };
    refused(&DecodeRequest::new(), 0);
    refused(&DecodeRequest::new(), 8);
    refused(&DecodeRequest::new().float_planes(true), 1);
    refused(&DecodeRequest::new().region(8, 8, 16, 16), 2);
    let region = DecodeRequest::new().region(5, 9, 30, 17);
    let (w, h, px) = decoded(&cs, &data, &region);
    let mut sink = Collect::new(&cs, &region, 1);
    Decoder::new()
        .decode_rows(&cs, &data, &region, 1, &Mips::new(), &mut sink)
        .unwrap();
    assert_eq!((sink.levels[0].width, sink.levels[0].height), (w, h));
    assert!(sink.levels[0].pixels == px);
}

/// Every band handed out, in order: its level, first row, and rows.
#[derive(Default)]
struct Bands(Vec<(u8, u32, u32, Vec<u8>)>);

impl RowSink for Bands {
    fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
        let row = rows.width() as usize * rows.format().channels();
        let mut px = Vec::new();
        for k in 0..rows.height() {
            px.extend_from_slice(&rows.row(k)[..row]);
        }
        self.0.push((rows.level(), rows.top(), rows.height(), px));
        Ok(())
    }
}

impl Bands {
    /// Each level's pixels, checking every band of a level comes once, of
    /// four rows from a multiple of four but for the level's last, and
    /// first row to last or, where `flipped`, last to first.
    fn levels(&self, sizes: &[(u32, u32)], channels: usize, flipped: bool) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = sizes
            .iter()
            .map(|&(w, h)| vec![0; w as usize * h as usize * channels])
            .collect();
        let mut next: Vec<Option<u32>> = sizes
            .iter()
            .map(|&(_, h)| Some(if flipped { (h - 1) / 4 * 4 } else { 0 }))
            .collect();
        for (m, top, rows, px) in &self.0 {
            let m = usize::from(*m);
            let (w, h) = sizes[m];
            assert_eq!(Some(*top), next[m], "level {m}'s bands in order");
            assert_eq!(*rows, 4.min(h - top), "level {m}'s band at {top}");
            let row = w as usize * channels;
            out[m][*top as usize * row..][..px.len()].copy_from_slice(px);
            next[m] = if flipped {
                top.checked_sub(4)
            } else {
                Some(top + rows).filter(|&t| t < h)
            };
        }
        assert!(next.iter().all(Option::is_none), "every band handed out");
        out
    }
}

/// `pixels`, rows of `row` bytes, last row first.
fn upside_down(pixels: &[u8], row: usize) -> Vec<u8> {
    pixels.rchunks_exact(row).flatten().copied().collect()
}

/// Each level's size and the decode's channels.
fn sizes(cs: &Codestream, req: &DecodeRequest<'_>, levels: u8) -> (Vec<(u32, u32)>, usize) {
    let channels = cs.decoded_shape(req).unwrap().format.channels();
    let sizes = (0..levels).map(|m| cs.mip_size(req, m).unwrap()).collect();
    (sizes, channels)
}

/// Decodes into bands as `mips` says, flipped where `flip`.
fn bands(data: &[u8], req: &DecodeRequest<'_>, levels: u8, mips: &Mips) -> Bands {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let mut sink = Bands::default();
    Decoder::new()
        .decode_rows(&cs, data, req, levels, mips, &mut sink)
        .unwrap();
    sink
}

/// A flipped decode hands each level out as the unflipped one's upside
/// down, from its last band to its first, as the bands' rows are made:
/// with the decode writing into a band of rows and decoding whole, at
/// heights a multiple of four and not, with each kind of mip.
#[test]
fn flipped_levels_are_the_levels_upside_down() {
    let across = EncodeParams::builder()
        .tiles(Tiles::new(64, 64))
        .build()
        .unwrap();
    for (w, h, n, params) in [
        (64, 64, 3, EncodeParams::second_life()),
        (37, 23, 4, EncodeParams::second_life()),
        (17, 3, 1, EncodeParams::second_life()),
        (1, 7, 2, EncodeParams::second_life()),
        (130, 90, 3, across),
    ] {
        let data = encode(w, h, n, params);
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let levels = most(w, h);
        let (sizes, ch) = sizes(&cs, &req, levels);
        for mips in [
            Mips::new(),
            Mips::new().filter(MipFilter::Wavelet),
            Mips::new().coverage(128),
        ] {
            let down = bands(&data, &req, levels, &mips).levels(&sizes, ch, false);
            let flipped = bands(&data, &req.clone().flip_rows(true), levels, &mips);
            let up = flipped.levels(&sizes, ch, true);
            for (m, (a, b)) in down.iter().zip(&up).enumerate() {
                let row = sizes[m].0 as usize * ch;
                assert!(
                    upside_down(a, row) == *b,
                    "{w}x{h}x{n} {mips:?} level {m} upside down"
                );
            }
        }
    }
}

/// Box mips, the default, make every level below the first the mean of
/// the one above, the first as it is.
#[test]
fn box_mips_are_each_the_mean_of_the_level_above() {
    assert_eq!(Mips::new(), Mips::default());
    assert_eq!(Mips::new().filter, MipFilter::Box);
    for (w, h, n) in [(64, 64, 3), (37, 23, 4), (128, 32, 1), (300, 200, 3)] {
        let data = encode(w, h, n, EncodeParams::second_life());
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let levels = most(w, h);
        let mut sink = Collect::new(&cs, &req, levels);
        Decoder::new()
            .decode_rows(&cs, &data, &req, levels, &Mips::new(), &mut sink)
            .unwrap();
        let (_, _, base) = decoded(&cs, &data, &req);
        assert!(sink.levels[0].pixels == base);
        for m in 1..usize::from(levels) {
            let (above, level) = sink.levels.split_at(m);
            let want = halved(&above[m - 1], level[0].width, level[0].height);
            assert!(level[0].pixels == want, "{w}x{h}x{n} level {m}");
        }
    }
}

/// Alpha for an alpha test: thin bars of opaque on clear, with a soft
/// edge, which a mean thins out level by level.
fn bars(width: u32, height: u32, channels: u8) -> Vec<u8> {
    let mut px = pixels(width, height, channels);
    let alpha = usize::from(channels) - 1;
    for y in 0..height {
        for x in 0..width {
            let d = (x % 9).min(9 - x % 9) * 60 + (y % 13) * 3;
            let at = (y * width + x) as usize * usize::from(channels) + alpha;
            px[at] = 255u32.saturating_sub(d) as u8;
        }
    }
    px
}

/// The share of the pixels of `pixels`, of `channels` channels the last
/// alpha, with alpha at or above `cutoff`.
fn coverage(pixels: &[u8], channels: usize, cutoff: u8) -> f64 {
    let all = pixels.len() / channels;
    let pass = pixels
        .chunks_exact(channels)
        .filter(|p| p[channels - 1] >= cutoff)
        .count();
    pass as f64 / all as f64
}

/// With a coverage cutoff, every level below the first keeps level 0's
/// share of pixels passing the alpha test as near as any scale of its
/// alpha can, colours as made; those levels come after level 0's rows.
/// An image without alpha, and a cutoff of 0, are left as made.
#[test]
fn coverage_keeps_level_zeros_share_passing_the_cutoff() {
    let lossless = EncodeParams::builder().reversible(true).build().unwrap();
    let mut scaled = 0;
    for (w, h, n) in [(64, 64, 4), (90, 50, 2), (37, 23, 4)] {
        let px = bars(w, h, n);
        let image = ImageRef::new(&px, w, h, w as usize * usize::from(n), n);
        let data = Encoder::new(lossless.clone()).encode(&image).unwrap();
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let levels = most(w, h);
        let (sizes, ch) = sizes(&cs, &req, levels);
        for (cutoff, filter) in [(128, MipFilter::Box), (200, MipFilter::Wavelet)] {
            let made = bands(&data, &req, levels, &Mips::new().filter(filter));
            let kept = bands(
                &data,
                &req,
                levels,
                &Mips::new().filter(filter).coverage(cutoff),
            );
            let last0 = kept.0.iter().rposition(|b| b.0 == 0).unwrap();
            assert!(
                kept.0[..last0].iter().all(|b| b.0 == 0),
                "levels below after level 0"
            );
            let made = made.levels(&sizes, ch, false);
            let kept = kept.levels(&sizes, ch, false);
            assert!(made[0] == kept[0]);
            let wanted = coverage(&made[0], ch, cutoff);
            for m in 1..usize::from(levels) {
                let (a, b) = (&made[m], &kept[m]);
                scaled += usize::from(a != b);
                let mut map = [None; 256];
                for (p, q) in a.chunks_exact(ch).zip(b.chunks_exact(ch)) {
                    assert_eq!(p[..ch - 1], q[..ch - 1], "colours as made");
                    let was = map[usize::from(p[ch - 1])].replace(q[ch - 1]);
                    assert!(
                        was.is_none_or(|v| v == q[ch - 1]),
                        "one alpha for one alpha"
                    );
                }
                // Scaled alpha keeps order: the share passing is that of
                // some alpha of the level as made, and the nearest of
                // those.
                let got = coverage(b, ch, cutoff);
                let best = (0..=256u32)
                    .map(|t| {
                        let pass = a.chunks_exact(ch).filter(|p| u32::from(p[ch - 1]) >= t);
                        (pass.count() as f64 / (a.len() / ch) as f64 - wanted).abs()
                    })
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    ((got - wanted).abs() - best).abs() < 1e-12,
                    "{w}x{h}x{n} cutoff {cutoff} level {m}: {got} against {wanted}"
                );
            }
        }
        // A cutoff of 0, which every pixel passes, leaves the levels.
        let made = bands(&data, &req, levels, &Mips::new()).levels(&sizes, ch, false);
        let zero = bands(&data, &req, levels, &Mips::new().coverage(0)).levels(&sizes, ch, false);
        assert!(made == zero, "a cutoff of 0 leaves the levels");
    }
    assert!(scaled > 10, "levels scaled: {scaled}");
    let data = encode(64, 64, 3, EncodeParams::second_life());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let (sizes, ch) = sizes(&cs, &DecodeRequest::new(), 7);
    let req = DecodeRequest::new();
    let made = bands(&data, &req, 7, &Mips::new()).levels(&sizes, ch, false);
    let rgb = bands(&data, &req, 7, &Mips::new().coverage(128)).levels(&sizes, ch, false);
    assert!(made == rgb, "no alpha, nothing scaled");
}
