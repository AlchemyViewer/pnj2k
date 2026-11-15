//! j2k, a pure-Rust codec.

use j2k::{
    CpuDecodeParallelism, DecodeSettings, Downscale, J2kDecoder, J2kScratchPool, PixelFormat,
};

use crate::{Decoder, Error, Pixels};

/// j2k as a [`Decoder`], on one thread. It decodes one, three or four
/// components, with at most three levels discarded.
#[derive(Debug, Default)]
pub struct J2k {
    pool: J2kScratchPool,
}

impl Decoder for J2k {
    fn name(&self) -> &'static str {
        "j2k"
    }

    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error> {
        let mut decoder = J2kDecoder::new_with_settings(data, DecodeSettings::lenient())
            .map_err(|e| Error::new(e.to_string()))?;
        decoder.set_cpu_decode_parallelism(CpuDecodeParallelism::Serial);
        let info = decoder.info();
        let (format, channels) = match info.components {
            1 => (PixelFormat::Gray8, 1),
            3 => (PixelFormat::Rgb8, 3),
            4 => (PixelFormat::Rgba8, 4),
            n => {
                return Err(Error::new(format!(
                    "j2k: no 8-bit format for {n} components"
                )));
            }
        };
        let scale = match reduce {
            0 => Downscale::None,
            1 => Downscale::Half,
            2 => Downscale::Quarter,
            3 => Downscale::Eighth,
            r => return Err(Error::new(format!("j2k: cannot discard {r} levels"))),
        };
        let den = 1u32 << reduce;
        let (width, height) = (
            info.dimensions.0.div_ceil(den),
            info.dimensions.1.div_ceil(den),
        );
        let stride = width as usize * channels;
        let mut out = vec![0u8; stride * height as usize];
        decoder
            .decode_scaled_into(&mut self.pool, &mut out, stride, format, scale)
            .map_err(|e| Error::new(e.to_string()))?;
        Ok(Pixels {
            width,
            height,
            channels: channels as u32,
            data: out,
        })
    }
}
