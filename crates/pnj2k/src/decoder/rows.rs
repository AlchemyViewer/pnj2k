//! A decode whose rows are handed out a band at a time as they are made
//! ([`Decoder::decode_rows`]).

use std::sync::Mutex;

use super::{Decoder, Joined, Path, Shape, has_parts, requested, shape, start, tile_path};
use crate::codestream::Codestream;
use crate::output::{Decoded, ImageMut};
use crate::rows::{BAND, Outlet, RowSink, RowTap};
use crate::{DecodeRequest, Error};

impl Decoder {
    /// Decodes as [`decode_into`](Self::decode_into) does, handing the
    /// image's rows to `sink` four at a time, top to bottom: no image of the
    /// decode's size is made where the decode writes lines straight into
    /// pixels.
    ///
    /// Every row comes once, a band of four rows from a row that is a
    /// multiple of four. The sink is called on one thread at a time, in that
    /// order: with an executor, maybe one of its threads.
    ///
    /// The rows are 8-bit pixels of the format the request asks for or its
    /// components give ([`Codestream::decoded_shape`]). Where the decode
    /// writes lines straight into pixels (each component asked for of 8
    /// bits, unsigned and not subsampled, with no JP2 palette or channel
    /// definitions to apply), the image is one tile across, and no
    /// tile-component is too deep for line-based decoding, a band of four
    /// rows is all the decode holds of it. Otherwise the image is decoded
    /// first and handed out from there.
    ///
    /// Tiles are not decoded at once over threads, nor rows in two bands;
    /// with an executor, code-blocks are decoded ahead and components
    /// synthesised on its threads as on one thread's decode.
    ///
    /// # Errors
    ///
    /// As [`decode_into`](Self::decode_into); [`Error::InvalidRequest`]
    /// where the request flips rows, asks for a format of 16-bit samples or
    /// RGBA of fewer channels than four, or gives an image with no pixels;
    /// and the error the sink gives, which ends the decode.
    pub fn decode_rows(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        sink: &mut dyn RowSink,
    ) -> Result<Decoded, Error> {
        let shape = rows_shape(cs, req)?;
        let mut sent = 0;
        if banded(cs, req, &shape)? {
            return self.cached(req, |d, req| {
                d.rows_fused(cs, data, req, &shape, &mut *sink, &mut sent)
            });
        }
        self.rows_whole(cs, data, req, &shape, sink, &mut sent)
    }

    /// Decodes into a band of four rows at a time, handed out as each is
    /// done.
    fn rows_fused(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        shape: &Shape,
        sink: &mut dyn RowSink,
        sent: &mut u32,
    ) -> Result<Decoded, Error> {
        let started = start(cs, data, req)?;
        let stride = shape.width as usize * shape.format.channels();
        let len = BAND as usize * stride;
        // The band, and the lines.
        let (lines, made) = self.estimated_line_bytes(cs, data, req, true);
        let counted = self.budget(cs, data, req, true, lines.saturating_add(len as u64))?;
        self.keep_estimate(data, made.as_ref());
        let mut band = Vec::new();
        band.try_reserve_exact(len)?;
        band.resize(len, 0);
        let outlet = Mutex::new(Outlet::new(sink, sent, shape.format, shape.width));
        let run = self.run_pixels(
            cs,
            data,
            req,
            started,
            (&mut band, stride, shape.height),
            counted,
            RowTap::to(&outlet),
        )?;
        Ok(Decoded {
            format: shape.format,
            reach: run.reach,
            warnings: run.warnings,
        })
    }

    /// Decodes the image whole, then hands out its rows a band at a time.
    fn rows_whole(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        shape: &Shape,
        sink: &mut dyn RowSink,
        sent: &mut u32,
    ) -> Result<Decoded, Error> {
        let (width, height) = (shape.width, shape.height);
        let channels = shape.format.channels();
        let stride = width as usize * channels;
        let len = stride
            .checked_mul(height as usize)
            .ok_or(Error::OutOfMemory)?;
        let mut image = Vec::new();
        image.try_reserve_exact(len)?;
        image.resize(len, 0);
        let req = req.clone().format(shape.format);
        let out = ImageMut::new(&mut image, width, height, stride);
        let decoded = self.decode_into(cs, data, &req, out)?;
        let mut outlet = Outlet::new(sink, sent, shape.format, width);
        for top in (0..height).step_by(BAND as usize) {
            let count = BAND.min(height - top);
            outlet.base_band(top, count, &image[top as usize * stride..], stride)?;
        }
        Ok(decoded)
    }
}

/// The shape of a decode of `req` whose rows are handed out, checked.
fn rows_shape(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<Shape, Error> {
    if req.flip_rows {
        return Err(Error::InvalidRequest("rows handed out are not flipped"));
    }
    let shape = shape(cs, req)?;
    if shape.format.bits() != 8 {
        return Err(Error::InvalidRequest("rows are handed out as 8-bit pixels"));
    }
    if shape.rgba {
        return Err(Error::InvalidRequest(
            "rows are handed out in the channels the components give",
        ));
    }
    if shape.width == 0 || shape.height == 0 {
        return Err(Error::InvalidRequest("the image has no pixels"));
    }
    Ok(shape)
}

/// Whether a decode writes into a band of rows: not where it does not
/// write lines straight into pixels, the image is more than one tile
/// across, a tile has no tile-part, a tile-component it decodes is too deep
/// for line-based decoding, or the colour transform joins components the
/// request leaves out.
fn banded(cs: &Codestream, req: &DecodeRequest<'_>, shape: &Shape) -> Result<bool, Error> {
    let siz = &cs.siz;
    if !shape.fused || siz.tiles_x != 1 || !(0..siz.tiles()).all(|t| has_parts(cs, t)) {
        return Ok(false);
    }
    let (comps, _) = requested(cs, req)?;
    let wanted = |c: usize| comps.contains(&(c as u16));
    let n = siz.components.len();
    for t in 0..siz.tiles() {
        let p = cs.tile_params(t);
        if p.mct && n >= 3 && (comps.start != 0 || comps.end < 3) {
            return Ok(false);
        }
        let mut joined = Joined::default();
        for c in 0..p.comps.len() {
            if tile_path(cs, t, p, req, &wanted, c, &mut joined) == Some(Path::Deep) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
