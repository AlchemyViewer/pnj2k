//! pnj2k itself, so that the harness times and compares it beside the
//! references.

use pnj2k::{Codestream, DecodeRequest, ImageMut, Mode, PixelFormat};

use crate::{Decoder, Error, Pixels};

/// pnj2k as a [`Decoder`]: one decoder and one output buffer kept between
/// decodes, as an application decoding texture after texture keeps them.
#[derive(Debug, Default)]
pub struct Pnj2k {
    decoder: pnj2k::Decoder,
    pixels: Vec<u8>,
}

fn error(e: pnj2k::Error) -> Error {
    Error::new(e.to_string())
}

impl Pnj2k {
    /// Decodes into the kept buffer, giving the image's shape.
    fn decode_kept(&mut self, data: &[u8], reduce: u8) -> Result<(u32, u32, u32), Error> {
        let cs = Codestream::parse(data, Mode::Lenient).map_err(error)?;
        let req = DecodeRequest::new().reduce(reduce);
        let n = usize::from(cs.info().components);
        if let Some(format) = PixelFormat::from_channels(n, 8) {
            let e = 1u32 << reduce.min(31);
            let info = cs.info();
            let (x0, y0) = (info.x_offset, info.y_offset);
            let w = (x0 + info.width).div_ceil(e) - x0.div_ceil(e);
            let h = (y0 + info.height).div_ceil(e) - y0.div_ceil(e);
            let len = w as usize * h as usize * n;
            if self.pixels.len() < len {
                self.pixels.resize(len, 0);
            }
            let out = ImageMut::new(&mut self.pixels[..len], w, h, w as usize * n);
            self.decoder
                .decode_into(&cs, data, &req.format(format), out)
                .map_err(error)?;
            return Ok((w, h, n as u32));
        }
        // Five components and more: every plane, interleaved here.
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
        "pnj2k"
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
