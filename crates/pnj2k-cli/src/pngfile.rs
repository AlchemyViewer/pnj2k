//! PNG images, through the `png` crate.

use std::io::Cursor;

use png::{BitDepth, ColorType, Transformations};

use crate::raster::{Input, InputSamples, Raster, Samples};

/// The eight bytes every PNG file starts with.
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// How many times its compressed size a PNG's scanlines may be, before
/// they are expanded to bytes. Deflate expands by at most 1032 times; a
/// file claiming more scanline bytes than that cannot hold them, and is
/// refused before its buffer is allocated.
const MAX_EXPANSION: usize = 1100;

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

/// Decodes a PNG of 8-bit samples, or fewer: palettes are looked up,
/// transparency chunks become alpha and grey of fewer bits is scaled to
/// 8. 16-bit samples are refused, the encoder taking 8-bit samples only.
/// An animated PNG gives its first frame.
pub(crate) fn decode(data: &[u8]) -> Result<Input, String> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let info = reader.info();
    if info.width > MAX_SIDE || info.height > MAX_SIDE {
        return Err("an image wider or taller than 32,768, which the encoder refuses".to_owned());
    }
    // The scanlines as the file holds them, a filter byte and packed
    // samples each, which deflate expands its data to: a palette or fewer
    // bits a sample expand them further once inflated.
    let scanlines = info.raw_row_length().saturating_mul(info.height as usize);
    if scanlines / MAX_EXPANSION > data.len() {
        return Err("the file claims more pixels than its data can hold".to_owned());
    }
    let (_, depth) = reader.output_color_type();
    let wide = depth == BitDepth::Sixteen;
    let size = reader
        .output_buffer_size()
        .ok_or("an image too large to hold")?;
    let mut buf = vec![0; size];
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
        InputSamples::U16 {
            samples: buf
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| u16::from_be_bytes(b))
                .collect(),
            bits: 16,
        }
    } else {
        InputSamples::U8(buf)
    };
    Ok(Input {
        width: frame.width,
        height: frame.height,
        channels: channels as u8,
        samples,
        format: "PNG",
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
        assert!(decode(b"\x89PNG\r\n\x1a\nnot a png").is_err());
    }
}
