//! pnj2k itself, so that the harness times and compares it beside the
//! references.

use pnj2k::{Codestream, DecodeRequest, ImageMut, Mode, PixelFormat};

use crate::{Decoder, Error, Pixels};

/// pnj2k as a [`Decoder`].
///
/// One decoder and its output buffers are kept between decodes, as an
/// application decoding texture after texture keeps them. Five components
/// are decoded as Second Life's viewer decodes its bakes, the first four as
/// RGBA and the fifth on its own, both into buffers.
#[derive(Debug, Default)]
pub struct Pnj2k {
    decoder: pnj2k::Decoder,
    pixels: Vec<u8>,
    rgba: Vec<u8>,
    fifth: Vec<u8>,
    fixed_point: bool,
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "passed to `map_err`, which hands the error over by value"
)]
fn error(e: pnj2k::Error) -> Error {
    Error::new(e.to_string())
}

impl Pnj2k {
    /// pnj2k asked for the irreversible wavelet in 16-bit fixed point
    /// ([`DecodeRequest::fixed_point`]), named `pnj2k-16`.
    #[must_use]
    pub fn fixed_point() -> Self {
        Self {
            fixed_point: true,
            ..Self::default()
        }
    }

    /// Decodes into the kept buffer, giving the image's shape.
    fn decode_kept(&mut self, data: &[u8], reduce: u8) -> Result<(u32, u32, u32), Error> {
        let cs = Codestream::parse(data, Mode::Lenient).map_err(error)?;
        let req = DecodeRequest::new()
            .reduce(reduce)
            .fixed_point(self.fixed_point);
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
                .decode_into(&cs, data, &req.format(format), out)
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
                .decode_into(&cs, data, &rgba, out)
                .map_err(error)?;
            let out = ImageMut::new(&mut self.fifth[..area], w, h, w as usize);
            let fifth = req.components(4..5).format(PixelFormat::Gray8);
            self.decoder
                .decode_into(&cs, data, &fifth, out)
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
        let planes = self.decoder.decode_planes(&cs, data, &req).map_err(error)?;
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
        if self.fixed_point {
            "pnj2k-16"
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
}
