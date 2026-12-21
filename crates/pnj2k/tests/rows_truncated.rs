//! [`Decoder::decode_rows`] on codestreams cut short, as a viewer holds
//! textures that are still arriving: every prefix a decode into pixels
//! takes, the rows take too, with the same pixels, reach and warnings.
#![cfg(feature = "rows")]

use pnj2k::decode::{Decoded, ImageMut, MipFilter, Mips, RowSink, Rows, ScopedThreads};
use pnj2k::encode::{BlockStyle, Tiles};
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode, Warning,
};

/// An image of `channels` channels with edges, gradients and noise, so
/// that every subband holds data.
fn pixels(width: u32, height: u32, channels: u8) -> Vec<u8> {
    let mut v = Vec::new();
    let mut seed = 0x9e37_79b9u32;
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let edge = if (x / 9 + y / 6 + c) % 3 == 0 { 110 } else { 0 };
                let ramp = (x * 2 + y * 3 + c * 50) % 130;
                v.push((edge + ramp + (seed >> 28)) as u8);
            }
        }
    }
    v
}

fn encode(width: u32, height: u32, channels: u8, params: EncodeParams) -> Vec<u8> {
    let px = pixels(width, height, channels);
    let stride = width as usize * usize::from(channels);
    let image = ImageRef::new(&px, width, height, stride, channels);
    Encoder::new(params).encode(&image).unwrap()
}

/// Textures of the kinds a viewer streams: Second Life's preset, lossy
/// and lossless, of one to four channels, with HT code-blocks, and tiled
/// side by side (decoded whole before its rows go out).
fn textures() -> Vec<(&'static str, Vec<u8>)> {
    let sl = EncodeParams::second_life;
    let lossless = || sl().into_builder().reversible(true).build().unwrap();
    let ht = sl()
        .into_builder()
        .block_style(BlockStyle::HT)
        .build()
        .unwrap();
    let tiled = sl()
        .into_builder()
        .tiles(Tiles::new(64, 64))
        .build()
        .unwrap();
    vec![
        ("256x256 RGB", encode(256, 256, 3, sl())),
        ("128x96 RGBA", encode(128, 96, 4, sl())),
        ("300x200 RGB", encode(300, 200, 3, sl())),
        ("64x64 grey lossless", encode(64, 64, 1, lossless())),
        ("96x80 grey and alpha", encode(96, 80, 2, sl())),
        ("128x128 RGB lossless", encode(128, 128, 3, lossless())),
        ("128x128 RGB HT", encode(128, 128, 3, ht)),
        ("200x150 RGB tiled", encode(200, 150, 3, tiled)),
    ]
}

/// Where the first tile-part begins: the end of the main header.
fn first_sot(data: &[u8]) -> usize {
    data.windows(2)
        .position(|w| w == [0xFF, 0x90])
        .expect("a tile-part")
}

/// The lengths a test cuts `data` at: about a hundred spread over it, the
/// main header's end and the SOT marker's two bytes after it, the 600 and
/// 2,000 bytes a viewer fetches first, and a byte either side of where
/// each quality layer is whole.
fn cuts(data: &[u8]) -> Vec<usize> {
    let len = data.len();
    let sot = first_sot(data);
    let mut v: Vec<usize> = (1..100).map(|k| len * k / 100).collect();
    v.extend([sot - 1, sot, sot + 1, sot + 2, sot + 3, 600, 2000]);
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let layers = cs.reach(data).unwrap().layers(0).unwrap();
    for layer in 1..=layers {
        let end = layer_end(data, layer);
        v.extend([end - 1, end, end + 1]);
    }
    v.retain(|&n| n > 0 && n < len);
    v.sort_unstable();
    v.dedup();
    v
}

/// The shortest prefix that holds `layer` layers whole at full size.
fn layer_end(data: &[u8], layer: u16) -> usize {
    let holds = |n: usize| {
        Codestream::parse(&data[..n], Mode::Lenient)
            .and_then(|cs| cs.reach(&data[..n]))
            .is_ok_and(|r| r.layers(0).is_some_and(|l| l >= layer))
    };
    let (mut lo, mut hi) = (0, data.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Every level's pixels, from the rows handed out, checked to come top to
/// bottom, each once, in bands of four from a multiple of four.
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

/// The most levels an image of `width` by `height` has.
fn most(width: u32, height: u32) -> u8 {
    (32 - width.max(height).leading_zeros()) as u8
}

/// A decode of `data` into pixels: the pixels, and what it says of them.
fn into_pixels(cs: &Codestream, data: &[u8], req: &DecodeRequest<'_>) -> (Vec<u8>, Decoded) {
    let shape = cs.decoded_shape(req).unwrap();
    let row = shape.width as usize * shape.format.channels();
    let mut px = vec![0u8; row * shape.height as usize];
    let out = ImageMut::new(&mut px, shape.width, shape.height, row);
    let decoded = Decoder::new().decode_into(cs, data, req, out).unwrap();
    (px, decoded)
}

/// Every level `decode_rows` hands out of `data` with `mips`, and what it
/// says.
fn rows_of(
    cs: &Codestream,
    data: &[u8],
    req: &DecodeRequest<'_>,
    mips: &Mips,
) -> (Vec<Level>, Decoded) {
    let shape = cs.decoded_shape(req).unwrap();
    let levels = most(shape.width, shape.height);
    let mut sink = Collect::new(cs, req, levels);
    let decoded = Decoder::new()
        .decode_rows(cs, data, req, levels, mips, &mut sink)
        .unwrap();
    for (m, level) in sink.levels.iter().enumerate() {
        assert_eq!(level.next, level.height, "level {m} whole");
    }
    (sink.levels, decoded)
}

/// The rows of every prefix: the first level is the decode's pixels, byte
/// for byte, with its reach and warnings; strict mode refuses the prefix.
#[test]
fn every_prefix_hands_out_the_rows_it_decodes_to() {
    for (name, data) in textures() {
        let sot = first_sot(&data);
        for n in cuts(&data) {
            let prefix = &data[..n];
            assert!(
                Codestream::parse(prefix, Mode::Strict).is_err(),
                "{name} at {n}: strict mode refuses a prefix"
            );
            let cs = match Codestream::parse(prefix, Mode::Lenient) {
                Ok(cs) => cs,
                Err(e) => {
                    // Until the SOT marker's two bytes are in, the main
                    // header may yet go on: a prefix ending there is
                    // truncated, by design.
                    assert_eq!(e, Error::Truncated, "{name} at {n}");
                    assert!(n < sot + 2, "{name} at {n}: past the header ({sot})");
                    continue;
                }
            };
            let req = DecodeRequest::new();
            let (px, into) = into_pixels(&cs, prefix, &req);
            let (levels, rows) = rows_of(&cs, prefix, &req, &WAVELET);
            assert!(levels[0].pixels == px, "{name} at {n}: the decode's pixels");
            assert_eq!(rows.reach(), into.reach(), "{name} at {n}");
            assert_eq!(rows.warnings(), into.warnings(), "{name} at {n}");
            assert!(
                rows.warnings().contains(&Warning::Truncated),
                "{name} at {n}"
            );
            check_mips(&format!("{name} at {n}"), &cs, prefix, &levels);
        }
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let (_, whole) = rows_of(&cs, &data, &DecodeRequest::new(), &WAVELET);
        assert!(whole.reach().is_complete(), "{name}: the whole texture");
    }
}

/// Mips from the codestream's resolutions, which [`check_mips`] holds to
/// decodes discarding levels.
const WAVELET: Mips = Mips::new().filter(MipFilter::Wavelet);

/// The rounded mean of each two by two pixels of `above`.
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

/// The mip levels of a prefix: each the codestream has a resolution for,
/// where the image is one tile across, within a code value of a decode of
/// the prefix discarding as many levels; the others the means of the
/// level above.
fn check_mips(name: &str, cs: &Codestream, data: &[u8], levels: &[Level]) {
    let info = cs.info();
    let one_across = info.tile_width >= info.width + info.x_offset;
    for m in 1..levels.len() {
        let level = &levels[m];
        let discard = m as u8;
        if one_across && discard <= cs.max_reduce() {
            let req = DecodeRequest::new().reduce(discard);
            let (reduced, _) = into_pixels(cs, data, &req);
            let rw = cs.decoded_shape(&req).unwrap().width as usize;
            let ch = level.channels;
            for y in 0..level.height as usize {
                let got =
                    &level.pixels[y * level.width as usize * ch..][..level.width as usize * ch];
                let want = &reduced[y * rw * ch..][..level.width as usize * ch];
                for (a, b) in got.iter().zip(want) {
                    assert!(
                        a.abs_diff(*b) <= 1,
                        "{name}, level {m} row {y}: {a} against {b}"
                    );
                }
            }
        } else {
            let want = halved(&levels[m - 1], level.width, level.height);
            assert!(
                level.pixels == want,
                "{name}, level {m}: the mean of the one above"
            );
        }
    }
}

/// A codestream parsed once and extended as its bytes arrive, as a viewer
/// streams a texture, hands out the rows a parse of each prefix afresh
/// does, on one thread and over three.
#[test]
fn a_codestream_extended_as_bytes_arrive_hands_out_the_same_rows() {
    let threads = ScopedThreads::new(3);
    for (name, data) in textures() {
        let sot = first_sot(&data);
        let mut cs: Option<Codestream> = None;
        let steps = cuts(&data).into_iter().filter(|&n| n >= sot + 2).step_by(3);
        for n in steps.chain([data.len()]) {
            let prefix = &data[..n];
            match &mut cs {
                Some(cs) => cs.extend(prefix).unwrap(),
                None => cs = Some(Codestream::parse(prefix, Mode::Lenient).unwrap()),
            }
            let extended = cs.as_ref().unwrap();
            let fresh = Codestream::parse(prefix, Mode::Lenient).unwrap();
            let req = DecodeRequest::new();
            let (a, ra) = rows_of(extended, prefix, &req, &WAVELET);
            let (b, rb) = rows_of(&fresh, prefix, &req, &WAVELET);
            let threaded = req.clone().parallel_in(&threads);
            let (c, rc) = rows_of(extended, prefix, &threaded, &WAVELET);
            assert_eq!(ra.reach(), rb.reach(), "{name} at {n}");
            assert_eq!(rc.reach(), rb.reach(), "{name} at {n}");
            for (m, ((a, b), c)) in a.iter().zip(&b).zip(&c).enumerate() {
                assert!(a.pixels == b.pixels, "{name} at {n}, level {m}: extended");
                assert!(c.pixels == b.pixels, "{name} at {n}, level {m}: threads");
            }
        }
    }
}

/// The main header alone is truncated, by design; read as a main header,
/// it hands out the mid-level rows its decode into pixels gives.
#[test]
fn a_main_header_alone_hands_out_mid_level_rows() {
    for (name, data) in textures() {
        let sot = first_sot(&data);
        let header = &data[..sot];
        assert_eq!(
            Codestream::parse(header, Mode::Lenient).err(),
            Some(Error::Truncated),
            "{name}"
        );
        let cs = Codestream::parse_main_header(header, Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let (px, into) = into_pixels(&cs, header, &req);
        let (levels, rows) = rows_of(&cs, header, &req, &Mips::new());
        assert!(levels[0].pixels == px, "{name}");
        assert_eq!(rows.reach(), into.reach(), "{name}");
        assert!(rows.warnings().contains(&Warning::Truncated), "{name}");
        for level in &levels {
            assert!(level.pixels.iter().all(|&v| v == 128), "{name}: mid-grey");
        }
    }
}
