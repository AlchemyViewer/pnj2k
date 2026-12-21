//! pnj2k itself, so that the harness times and compares it beside the
//! references.

use pnj2k::{
    Codestream, DecodeRequest, Mode,
    decode::{Executor, ImageMut, PixelFormat},
};

use crate::{Decoder, Error, Pixels};

/// What [`Pnj2k`] runs a decode over threads on, for reports.
pub const EXECUTOR: &str = if cfg!(feature = "parallel") {
    "a rayon pool"
} else {
    "scoped threads"
};

/// A rayon pool, kept between decodes as an application keeps one.
#[cfg(feature = "parallel")]
type Spread = rayon::ThreadPool;

/// Threads started for each tile, where the `parallel` feature is off.
#[cfg(not(feature = "parallel"))]
type Spread = pnj2k::decode::ScopedThreads;

/// An executor of `threads` threads, or `None` where they do not start.
#[cfg(feature = "parallel")]
fn spread(threads: usize) -> Option<Spread> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .ok()
}

/// An executor of `threads` threads.
#[cfg(not(feature = "parallel"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the signature of the rayon form, whose pool may not start"
)]
fn spread(threads: usize) -> Option<Spread> {
    Some(pnj2k::decode::ScopedThreads::new(threads))
}

/// pnj2k as a [`Decoder`].
///
/// One decoder, one codestream parsed again for each texture
/// ([`Codestream::parse_again`]) and its output buffers are kept between
/// decodes, as an application decoding texture after texture keeps them.
/// Five components are decoded as Second Life's viewer decodes its bakes,
/// the first four as RGBA and the fifth on its own, both into buffers.
/// Asked for more than one thread, it keeps what [`EXECUTOR`] names
/// between decodes too.
#[derive(Debug, Default)]
pub struct Pnj2k {
    decoder: pnj2k::Decoder,
    codestream: Option<Codestream>,
    pixels: Vec<u8>,
    rgba: Vec<u8>,
    fifth: Vec<u8>,
    /// Whether the 9/7 wavelet runs in floating point, not the fixed
    /// point a decode runs it in by default.
    floating: bool,
    /// Whether each decode starts from a new decoder, a new parse and new
    /// buffers.
    fresh: bool,
    /// What decodes over more than one thread run on.
    spread: Option<Spread>,
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "passed to `map_err`, which hands the error over by value"
)]
fn error(e: pnj2k::Error) -> Error {
    Error::new(e.to_string())
}

impl Pnj2k {
    /// pnj2k asked for the irreversible wavelet in 32-bit floating point,
    /// not the 16-bit fixed point of its default
    /// ([`DecodeRequest::fixed_point`]), named `pnj2k-float`.
    #[must_use]
    pub fn floating() -> Self {
        Self {
            floating: true,
            ..Self::default()
        }
    }

    /// pnj2k with a decoder, a parse and buffers made anew for each decode,
    /// as a program that keeps none of them between decodes has them,
    /// named `pnj2k-fresh`: every decode allocates what the others keep.
    #[must_use]
    pub fn fresh() -> Self {
        Self {
            fresh: true,
            ..Self::default()
        }
    }

    /// Decodes into the kept buffer, giving the image's shape.
    fn decode_kept(&mut self, data: &[u8], reduce: u8) -> Result<(u32, u32, u32), Error> {
        if self.fresh {
            self.decoder = pnj2k::Decoder::new();
            self.codestream = None;
            (self.pixels, self.rgba, self.fifth) = (Vec::new(), Vec::new(), Vec::new());
        }
        match &mut self.codestream {
            Some(cs) => cs.parse_again(data).map_err(error)?,
            None => self.codestream = Some(Codestream::parse(data, Mode::Lenient).map_err(error)?),
        }
        let Some(cs) = &self.codestream else {
            unreachable!("parsed just now")
        };
        let mut req = DecodeRequest::new()
            .reduce(reduce)
            .fixed_point(!self.floating);
        if let Some(spread) = &self.spread {
            req = req.parallel_in(spread);
        }
        let info = cs.info();
        let n = usize::from(info.components);
        let e = 1u32 << reduce.min(31);
        let (x0, y0) = (info.x_offset, info.y_offset);
        let w = (x0 + info.width).div_ceil(e) - x0.div_ceil(e);
        let h = (y0 + info.height).div_ceil(e) - y0.div_ceil(e);
        let area = w as usize * h as usize;
        if let Some(format) = PixelFormat::from_channels(n, 8) {
            let len = area * n;
            if self.pixels.len() < len {
                self.pixels.resize(len, 0);
            }
            let out = ImageMut::new(&mut self.pixels[..len], w, h, w as usize * n);
            self.decoder
                .decode_into(cs, data, &req.format(format), out)
                .map_err(error)?;
            return Ok((w, h, n as u32));
        }
        if n == 5 && !info.subsampled {
            for (buf, len) in [
                (&mut self.rgba, area * 4),
                (&mut self.fifth, area),
                (&mut self.pixels, area * 5),
            ] {
                if buf.len() < len {
                    buf.resize(len, 0);
                }
            }
            let out = ImageMut::new(&mut self.rgba[..area * 4], w, h, w as usize * 4);
            let rgba = req.clone().components(0..4).format(PixelFormat::Rgba8);
            self.decoder
                .decode_into(cs, data, &rgba, out)
                .map_err(error)?;
            let out = ImageMut::new(&mut self.fifth[..area], w, h, w as usize);
            let fifth = req.components(4..5).format(PixelFormat::Gray8);
            self.decoder
                .decode_into(cs, data, &fifth, out)
                .map_err(error)?;
            let (pixels, _) = self.pixels[..area * 5].as_chunks_mut::<5>();
            let (rgba, _) = self.rgba[..area * 4].as_chunks::<4>();
            for ((px, rgba), &v) in pixels.iter_mut().zip(rgba).zip(&self.fifth[..area]) {
                px[..4].copy_from_slice(rgba);
                px[4] = v;
            }
            return Ok((w, h, 5));
        }
        // Other shapes: every plane, interleaved here.
        let planes = self.decoder.decode_planes(cs, data, &req).map_err(error)?;
        let planes = planes.planes();
        let (w, h) = (planes[0].width(), planes[0].height());
        if planes.iter().any(|p| (p.width(), p.height()) != (w, h)) {
            return Err(Error::new("components differ in size"));
        }
        let len = w as usize * h as usize * n;
        self.pixels.clear();
        self.pixels.resize(len, 0);
        for (c, p) in planes.iter().enumerate() {
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) as usize * n + c;
                    self.pixels[i] = p.get(x, y).clamp(0, 255) as u8;
                }
            }
        }
        Ok((w, h, n as u32))
    }
}

impl Decoder for Pnj2k {
    fn name(&self) -> &str {
        if self.floating {
            "pnj2k-float"
        } else if self.fresh {
            "pnj2k-fresh"
        } else {
            "pnj2k"
        }
    }

    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error> {
        let (width, height, channels) = self.decode_kept(data, reduce)?;
        let len = width as usize * height as usize * channels as usize;
        Ok(Pixels {
            width,
            height,
            channels,
            data: self.pixels[..len].to_vec(),
        })
    }

    fn decode_quietly(&mut self, data: &[u8], reduce: u8) -> Result<(), Error> {
        self.decode_kept(data, reduce).map(|_| ())
    }

    fn set_threads(&mut self, threads: usize) -> bool {
        let now = self.spread.as_ref().map_or(1, Executor::threads);
        if threads != now {
            self.spread = if threads > 1 { spread(threads) } else { None };
        }
        threads == 1 || self.spread.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoder_made_anew_gives_the_pixels_of_one_kept() {
        let rgb: Vec<u8> = (0..96 * 64 * 3).map(|i| (i * 29 % 253) as u8).collect();
        let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
            .encode(&pnj2k::ImageRef::new(&rgb, 96, 64, 96 * 3, 3))
            .unwrap();
        let (mut kept, mut fresh) = (Pnj2k::default(), Pnj2k::fresh());
        assert_eq!((kept.name(), fresh.name()), ("pnj2k", "pnj2k-fresh"));
        let want = kept.decode(&bytes, 0).unwrap();
        // Twice, a decode at another size between: nothing is carried over.
        assert_eq!(fresh.decode(&bytes, 0).unwrap(), want);
        assert_eq!(fresh.decode(&bytes, 1).unwrap().width, 48);
        fresh.decode_quietly(&bytes, 0).unwrap();
        assert_eq!(fresh.decode(&bytes, 0).unwrap(), want);
        // The kept codestream, parsed again, takes nothing of one texture
        // or prefix for another.
        let grey = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
            .encode(&pnj2k::ImageRef::new(&rgb[..40 * 24], 40, 24, 40, 1))
            .unwrap();
        let prefix = &bytes[..bytes.len() / 2];
        for data in [&*grey, prefix, &bytes, prefix, &grey] {
            assert_eq!(
                kept.decode(data, 0).unwrap(),
                fresh.decode(data, 0).unwrap()
            );
        }
    }

    #[test]
    fn a_decode_over_threads_gives_the_pixels_of_one() {
        let rgb: Vec<u8> = (0..256 * 256 * 3).map(|i| (i * 31 % 251) as u8).collect();
        let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
            .encode(&pnj2k::ImageRef::new(&rgb, 256, 256, 256 * 3, 3))
            .unwrap();
        for mut decoder in [Pnj2k::default(), Pnj2k::floating()] {
            let one = decoder.decode(&bytes, 0).unwrap();
            assert_eq!((one.width, one.height, one.channels), (256, 256, 3));
            assert!(decoder.set_threads(4));
            assert_eq!(decoder.decode(&bytes, 0).unwrap(), one);
            assert_eq!(decoder.decode(&bytes, 1).unwrap().width, 128);
            assert!(decoder.set_threads(1));
            assert_eq!(decoder.decode(&bytes, 0).unwrap(), one);
            assert!(!decoder.set_threads(0));
        }
    }
}
