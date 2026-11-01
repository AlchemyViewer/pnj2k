//! PNG images, through the `png` crate.

use png::{BitDepth, ColorType};

use crate::raster::{Raster, Samples};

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
