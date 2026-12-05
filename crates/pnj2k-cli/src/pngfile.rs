//! PNG images, through the `png` crate.

use std::io::Cursor;

use png::{BitDepth, ColorType, Transformations};

use crate::raster::{Input, InputSamples, Raster, Samples, room_for};

/// The eight bytes every PNG file starts with.
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// How many times its compressed size a PNG's scanlines may be, before
/// they are expanded to bytes. Deflate expands by at most 1032 times; a
/// file claiming more scanline bytes than that cannot hold them, and is
/// refused before its buffer is allocated.
const MAX_EXPANSION: usize = 1100;

/// The bytes of expanded samples any PNG may give, whatever its size: a
/// flat image of a palette's colours deflates to a few hundred bytes and
/// expands to thousands of times as many, and is still an image to encode.
const FREE_EXPANSION: usize = 1 << 26;

/// The most bytes of samples a PNG of `len` bytes may expand to:
/// [`MAX_EXPANSION`] times its size and [`FREE_EXPANSION`] more. A larger
/// image is refused before its buffer is allocated, so that a small file
/// cannot take memory out of proportion to it.
fn expanded_limit(len: usize) -> usize {
    len.saturating_mul(MAX_EXPANSION)
        .saturating_add(FREE_EXPANSION)
}

/// The widest and tallest image the encoder takes.
const MAX_SIDE: u32 = 1 << 15;

/// Whether `data` starts like a PNG file.
pub(crate) fn is_png(data: &[u8]) -> bool {
    data.starts_with(SIGNATURE)
}

/// Encodes `raster` as a PNG of one to four channels: grey, grey and
/// alpha, RGB or RGBA.
pub(crate) fn encode(raster: &Raster<'_>) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, raster.width, raster.height);
    encoder.set_color(match raster.channels {
        1 => ColorType::Grayscale,
        2 => ColorType::GrayscaleAlpha,
        3 => ColorType::Rgb,
        _ => ColorType::Rgba,
    });
    let mut writer;
    match raster.samples {
        Samples::U8(v) => {
            encoder.set_depth(BitDepth::Eight);
            writer = encoder.write_header()?;
            writer.write_image_data(v)?;
        }
        Samples::U16(v) => {
            encoder.set_depth(BitDepth::Sixteen);
            writer = encoder.write_header()?;
            let bytes: Vec<u8> = v.iter().flat_map(|s| s.to_be_bytes()).collect();
            writer.write_image_data(&bytes)?;
        }
    }
    writer.finish()?;
    Ok(out)
}

/// Reads the headers of the PNG in `data`, up to its image data.
///
/// An ICC profile is stepped over: nothing here reads one, and the `png`
/// crate would inflate it, to a thousand times its chunk's bytes and as
/// much as 64 MiB.
fn reader(data: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>, String> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(Transformations::EXPAND);
    decoder.set_ignore_iccp_chunk(true);
    decoder.read_info().map_err(|e| e.to_string())
}

/// Whether the PNG in `data` holds an iCCP chunk before its image data,
/// which [`reader`] steps over unread.
fn has_icc_profile(data: &[u8]) -> bool {
    let mut pos = SIGNATURE.len();
    while let Some(head) = data.get(pos..pos.saturating_add(8)) {
        match &head[4..] {
            b"iCCP" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        // The length, the type, the data and the CRC.
        pos = pos.saturating_add(len).saturating_add(12);
    }
    false
}

/// sRGB's gamma, 1/2.2, and chromaticities (IEC 61966-2-1), in the
/// 100,000ths a gAMA and a cHRM chunk give them in: white, red, green,
/// blue, each x then y.
const SRGB_GAMMA: u32 = 45455;
const SRGB_CHROMATICITIES: [u32; 8] = [31270, 32900, 64000, 33000, 30000, 60000, 15000, 6000];

/// How far a gamma or a chromaticity may lie from sRGB's and be taken for
/// it: a writer's rounding, about 1%.
const SRGB_TOLERANCE: u32 = 500;

/// Why the colour of a PNG of `channels`, whose headers are `info`, may not
/// be sRGB's, or for grey that of sRGB's tone curve: the colour spaces a
/// JP2 file written from it says by default. Taken as PNG's third edition
/// ranks the chunks, cICP over iCCP over sRGB over gAMA and cHRM, where
/// `icc` says an iCCP chunk is there. `None` where it says sRGB or nothing.
fn colour_doubt(info: &png::Info<'_>, icc: bool, channels: usize) -> Option<&'static str> {
    let near = |v: u32, srgb: u32| v.abs_diff(srgb) <= SRGB_TOLERANCE;
    if let Some(c) = &info.coding_independent_code_points {
        // BT.709's primaries, sRGB's transfer, RGB, full range.
        let srgb = c.color_primaries == 1
            && c.transfer_function == 13
            && c.matrix_coefficients == 0
            && c.is_video_full_range_image;
        return (!srgb).then_some("its cICP chunk names a colour space other than sRGB");
    }
    if icc {
        return Some("its ICC profile is not carried");
    }
    if info.srgb.is_some() {
        return None;
    }
    if info
        .gama_chunk
        .is_some_and(|g| !near(g.into_scaled(), SRGB_GAMMA))
    {
        return Some("its gamma is not sRGB's");
    }
    // Chromaticities say nothing of grey.
    if channels >= 3
        && let Some(c) = &info.chrm_chunk
    {
        let given = [c.white, c.red, c.green, c.blue]
            .into_iter()
            .flat_map(|(x, y)| [x.into_scaled(), y.into_scaled()]);
        if !given
            .zip(SRGB_CHROMATICITIES)
            .all(|(v, srgb)| near(v, srgb))
        {
            return Some("its chromaticities are not sRGB's");
        }
    }
    None
}

/// Decodes a PNG: palettes are looked up, transparency chunks become
/// alpha and grey of fewer than 8 bits is scaled to 8. 16-bit samples are
/// kept as they are. An animated PNG gives its first frame. Its colour
/// chunks are read only to say where its colour may not be sRGB's
/// ([`Input::colour_doubt`]).
pub(crate) fn decode(data: &[u8]) -> Result<Input, String> {
    let mut reader = reader(data)?;
    let info = reader.info();
    if info.width > MAX_SIDE || info.height > MAX_SIDE {
        return Err("an image wider or taller than 32,768, which the encoder refuses".to_owned());
    }
    // The scanlines as the file holds them, a filter byte and packed
    // samples each, which deflate expands its data to.
    let scanlines = info.raw_row_length().saturating_mul(info.height as usize);
    if scanlines / MAX_EXPANSION > data.len() {
        return Err("the file claims more pixels than its data can hold".to_owned());
    }
    let (_, depth) = reader.output_color_type();
    let wide = depth == BitDepth::Sixteen;
    // The samples as they are handed on: a palette, a transparency chunk
    // and fewer bits a sample expand the scanlines up to 32 times once
    // inflated, so the scanlines' bound does not bound these.
    let size = reader
        .output_buffer_size()
        .ok_or("an image too large to hold")?;
    if size > expanded_limit(data.len()) {
        return Err(format!(
            "the file expands to {size} bytes of samples, more than its {} bytes allow",
            data.len()
        ));
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(size)
        .map_err(|_| format!("no memory for {size} bytes of samples"))?;
    buf.resize(size, 0);
    let frame = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let channels = match frame.color_type {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => return Err("a palette that was not expanded".to_owned()),
    };
    let row = frame.width as usize * channels * if wide { 2 } else { 1 };
    if frame.line_size != row {
        return Err("rows of an unexpected size".to_owned());
    }
    buf.truncate(frame.buffer_size());
    let samples = if wide {
        // Held beside the bytes they are read from, and as many bytes
        // again.
        let pairs = buf.as_chunks::<2>().0;
        let mut samples = room_for(pairs.len())?;
        samples.extend(pairs.iter().map(|&b| u16::from_be_bytes(b)));
        InputSamples::U16 { samples, bits: 16 }
    } else {
        InputSamples::U8(buf)
    };
    Ok(Input {
        width: frame.width,
        height: frame.height,
        channels: channels as u8,
        samples,
        format: "PNG",
        colour_doubt: colour_doubt(reader.info(), has_icc_profile(data), channels),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_bit_images_round_trip() {
        let pixels: Vec<u8> = (0..48).collect();
        for channels in 1..=4 {
            let raster = Raster {
                width: 4,
                height: 3,
                channels,
                samples: Samples::U8(&pixels[..12 * channels]),
            };
            let image = decode(&encode(&raster).unwrap()).unwrap();
            assert_eq!((image.width, image.height), (4, 3));
            assert_eq!(usize::from(image.channels), channels);
            assert_eq!(image.as_u8().unwrap(), &pixels[..12 * channels]);
        }
    }

    #[test]
    fn sixteen_bit_images_are_read_as_16_bits() {
        let raster = Raster {
            width: 2,
            height: 1,
            channels: 1,
            samples: Samples::U16(&[1000, 65535]),
        };
        let image = decode(&encode(&raster).unwrap()).unwrap();
        assert_eq!(
            image.samples,
            InputSamples::U16 {
                samples: vec![1000, 65535],
                bits: 16
            }
        );
    }

    /// A PNG chunk: its length, type, data and CRC.
    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut crc = u32::MAX;
        for &b in kind.iter().chain(body) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&(!crc).to_be_bytes());
        out
    }

    /// A 1-bit image with a palette and a transparency chunk expands 32
    /// times past its scanlines, to RGBA: 32768 a side, its scanlines are
    /// within deflate's reach of a file of 130 KB, and its samples are
    /// 4 GiB. It is refused by its headers, before its buffer is made.
    #[test]
    fn an_expansion_out_of_proportion_is_refused() {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&MAX_SIDE.to_be_bytes());
        ihdr.extend_from_slice(&MAX_SIDE.to_be_bytes());
        // 1 bit a sample, indexed, deflate, adaptive filtering, no interlace.
        ihdr.extend_from_slice(&[1, 3, 0, 0, 0]);
        let mut file = SIGNATURE.to_vec();
        file.extend(chunk(b"IHDR", &ihdr));
        file.extend(chunk(b"PLTE", &[0, 0, 0, 255, 255, 255]));
        file.extend(chunk(b"tRNS", &[0, 255]));
        // A private chunk a reader skips, to the size of the file whose
        // scanlines deflate could hold.
        file.extend(chunk(b"prVt", &vec![0; 130_000]));
        file.extend(chunk(b"IDAT", &[0x78, 0x9C]));
        file.extend(chunk(b"IEND", &[]));
        let scanlines = (MAX_SIDE as usize / 8 + 1) * MAX_SIDE as usize;
        assert!(scanlines / MAX_EXPANSION <= file.len());
        let error = decode(&file).unwrap_err();
        if cfg!(target_pointer_width = "64") {
            assert!(error.contains("expands to 4294967296 bytes"), "{error}");
        } else {
            assert_eq!(error, "an image too large to hold");
        }
    }

    /// A flat image of a palette's colours expands thousands of times, and
    /// decodes: [`FREE_EXPANSION`] takes it whatever its file's size.
    #[test]
    fn a_flat_palette_image_decodes() {
        let (width, height) = (2048u32, 1024u32);
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, height);
        encoder.set_color(ColorType::Indexed);
        encoder.set_depth(BitDepth::One);
        encoder.set_palette(vec![10, 20, 30, 40, 50, 60]);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![0; (width as usize / 8) * height as usize])
            .unwrap();
        writer.finish().unwrap();
        let samples = width as usize * height as usize * 3;
        assert!(samples / MAX_EXPANSION > file.len(), "{}", file.len());
        let image = decode(&file).unwrap();
        assert_eq!(
            (image.width, image.height, image.channels),
            (width, height, 3)
        );
        let pixels = image.as_u8().unwrap();
        assert_eq!(pixels.len(), samples);
        assert!(pixels.as_chunks::<3>().0.iter().all(|p| p == &[10, 20, 30]));
    }

    /// A zlib stream that inflates to `len` zero bytes, `len` a multiple of
    /// 1024: the image data of a black image, as the `png` crate deflates it.
    fn deflated_zeros(len: usize) -> Vec<u8> {
        let (width, height) = (1023u32, (len / 1024) as u32);
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, height);
        encoder.set_color(ColorType::Grayscale);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![0; width as usize * height as usize])
            .unwrap();
        writer.finish().unwrap();
        let (mut stream, mut pos) = (Vec::new(), SIGNATURE.len());
        while let Some(head) = file.get(pos..pos + 8) {
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            if &head[4..] == b"IDAT" {
                stream.extend_from_slice(&file[pos + 8..pos + 8 + len]);
            }
            pos += 12 + len;
        }
        stream
    }

    /// An ICC profile is stepped over, not inflated: a megabyte of one, in
    /// a file of a kilobyte or two, leaves nothing held, and the image is
    /// read.
    #[test]
    fn an_icc_profile_is_stepped_over() {
        let raster = Raster {
            width: 2,
            height: 2,
            channels: 1,
            samples: Samples::U8(&[1, 2, 3, 4]),
        };
        let mut file = encode(&raster).unwrap();
        let mut profile = b"name\0\0".to_vec();
        profile.extend(deflated_zeros(1 << 20));
        // After the signature and IHDR, a chunk of 13 bytes.
        file.splice(33..33, chunk(b"iCCP", &profile));
        assert!(file.len() < 2048, "{}", file.len());
        assert!(reader(&file).unwrap().info().icc_profile.is_none());
        assert_eq!(decode(&file).unwrap().as_u8().unwrap(), [1, 2, 3, 4]);
    }

    /// A PNG of `channels` with `setup`'s colour chunks.
    fn tagged(channels: usize, setup: impl FnOnce(&mut png::Encoder<'_, &mut Vec<u8>>)) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, 2, 2);
        encoder.set_color(if channels == 1 {
            ColorType::Grayscale
        } else {
            ColorType::Rgb
        });
        encoder.set_depth(BitDepth::Eight);
        setup(&mut encoder);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&vec![9; 4 * channels]).unwrap();
        writer.finish().unwrap();
        file
    }

    /// What a PNG says of its colour is read to tell where it may not be
    /// sRGB's, the space a JP2 file is labelled with by default: an ICC
    /// profile, which is stepped over and not carried; a gamma, or for
    /// colour chromaticities, other than sRGB's; not where an sRGB chunk
    /// says sRGB, nor sRGB's own gamma and chromaticities, nor nothing.
    #[test]
    fn colour_other_than_srgbs_is_doubted() {
        use png::{ScaledFloat, SourceChromaticities, SrgbRenderingIntent};
        let doubt = |file: &[u8]| decode(file).unwrap().colour_doubt;
        assert_eq!(doubt(&tagged(3, |_| {})), None);
        let linear = |e: &mut png::Encoder<'_, &mut Vec<u8>>| {
            e.set_source_gamma(ScaledFloat::new(1.0));
        };
        assert_eq!(doubt(&tagged(3, linear)), Some("its gamma is not sRGB's"));
        assert_eq!(doubt(&tagged(1, linear)), Some("its gamma is not sRGB's"));
        let srgb_gamma = |e: &mut png::Encoder<'_, &mut Vec<u8>>| {
            e.set_source_gamma(ScaledFloat::from_scaled(SRGB_GAMMA));
        };
        assert_eq!(doubt(&tagged(3, srgb_gamma)), None);
        assert_eq!(
            doubt(&tagged(3, |e| {
                e.set_source_srgb(SrgbRenderingIntent::Perceptual);
            })),
            None
        );
        let wide = SourceChromaticities::new(
            (0.3127, 0.3290),
            (0.708, 0.292),
            (0.170, 0.797),
            (0.131, 0.046),
        );
        let srgb =
            SourceChromaticities::new((0.3127, 0.3290), (0.64, 0.33), (0.30, 0.60), (0.15, 0.06));
        assert_eq!(
            doubt(&tagged(3, |e| e.set_source_chromaticities(wide))),
            Some("its chromaticities are not sRGB's")
        );
        assert_eq!(
            doubt(&tagged(3, |e| e.set_source_chromaticities(srgb))),
            None
        );
        // Chromaticities say nothing of grey.
        assert_eq!(
            doubt(&tagged(1, |e| e.set_source_chromaticities(wide))),
            None
        );
        let mut file = tagged(3, |_| {});
        let mut profile = b"name\0\0".to_vec();
        profile.extend(deflated_zeros(1024));
        file.splice(33..33, chunk(b"iCCP", &profile));
        assert_eq!(doubt(&file), Some("its ICC profile is not carried"));
    }

    #[test]
    fn damaged_files_are_refused() {
        let raster = Raster {
            width: 8,
            height: 8,
            channels: 3,
            samples: Samples::U8(&[7; 192]),
        };
        let good = encode(&raster).unwrap();
        for n in 0..good.len() {
            let _ = decode(&good[..n]);
        }
        decode(b"\x89PNG\r\n\x1a\nnot a png").unwrap_err();
    }
}
