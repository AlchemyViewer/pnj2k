//! PNG images, through the `png` crate.

use std::io::Cursor;

use png::{BitDepth, ColorType, Transformations};

use crate::raster::{Image8, Raster, Samples};

/// The eight bytes every PNG file starts with.
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// How many times its compressed size a PNG's pixels may be. Deflate
/// expands by at most 1032 times; a file claiming more pixels than that
/// cannot hold them, and is refused before its buffer is allocated.
const MAX_EXPANSION: usize = 1100;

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
pub(crate) fn decode(data: &[u8]) -> Result<Image8, String> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let (_, depth) = reader.output_color_type();
    if depth == BitDepth::Sixteen {
        return Err(
            "16-bit samples; the encoder takes 8-bit samples, so convert the image to 8 bits per sample first"
                .to_owned(),
        );
    }
    let size = reader
        .output_buffer_size()
        .ok_or("an image too large to hold")?;
    if size / MAX_EXPANSION > data.len() {
        return Err("the file claims more pixels than its data can hold".to_owned());
    }
    let mut buf = vec![0; size];
    let frame = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let channels = match frame.color_type {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => return Err("a palette that was not expanded".to_owned()),
    };
    let row = frame.width as usize * channels;
    if frame.line_size != row {
        return Err("rows of an unexpected size".to_owned());
    }
    buf.truncate(frame.buffer_size());
    Ok(Image8 {
        width: frame.width,
        height: frame.height,
        channels: channels as u8,
        samples: buf,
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
            assert_eq!(image.samples, &pixels[..12 * channels]);
        }
    }

    #[test]
    fn sixteen_bit_images_are_refused() {
        let raster = Raster {
            width: 1,
            height: 1,
            channels: 1,
            samples: Samples::U16(&[1000]),
        };
        let err = decode(&encode(&raster).unwrap()).unwrap_err();
        assert!(err.contains("16-bit"), "{err}");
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
