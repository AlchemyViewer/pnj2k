//! A decode whose rows are handed out a band at a time as they are made
//! ([`Decoder::decode_rows`]).

use std::sync::Mutex;

use super::{Decoder, Joined, Path, Shape, has_parts, requested, shape, start, tile_path};
use crate::codestream::Codestream;
use crate::output::{Decoded, Pixels};
use crate::rows::{BAND, Outlet, RowSink, RowTap, Rows};
use crate::{DecodeRequest, Error};

impl Decoder {
    /// Decodes as [`decode_into`](Self::decode_into) does, handing the
    /// image's rows to `sink` four at a time, top to bottom. Most decodes
    /// of an image one tile across hold four rows at a time and make no
    /// image of the decode's size; the others make it first. The conditions
    /// are below.
    ///
    /// Every row comes once, a band of four rows from a row that is a
    /// multiple of four. The sink is called on one thread at a time, in that
    /// order: with an executor, maybe one of its threads. The request's
    /// [cancel flag](DecodeRequest::cancel) is checked before each band too.
    ///
    /// The rows are 8-bit pixels of the format the request asks for or its
    /// components give ([`Codestream::decoded_shape`]). A band of four rows
    /// is all the decode holds of the image where all of these hold:
    ///
    /// - Each component asked for is of 8 bits, unsigned and not
    ///   subsampled, with no JP2 palette, channel definitions, conversion to
    ///   sRGB or component registration to apply: the decode writes its lines
    ///   straight into pixels.
    /// - The image is one tile across, and the data has a tile-part of every
    ///   tile. A prefix of an image of several tiles may lack some.
    /// - The request asks for all three components of the colour transform,
    ///   where a tile has one.
    /// - No tile-component is too deep for line-based decoding.
    ///
    /// Otherwise the image is decoded first and handed out from there.
    ///
    /// A decode that holds four rows does not decode tiles at once over
    /// threads, nor rows in two bands; with an executor, code-blocks are
    /// decoded ahead and components synthesised on its threads. An image
    /// made first is decoded over threads as [`decode`](Self::decode) does.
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
        let mut sink = Guarded {
            sink,
            error: None,
            req,
        };
        let mut sent = 0;
        let decoded = if banded(cs, req, &shape)? {
            self.cached(req, |d, req| {
                d.rows_fused(cs, data, req, &shape, &mut sink, &mut sent)
            })
        } else {
            self.rows_whole(cs, data, req, &shape, &mut sink, &mut sent)
        };
        sink.error.map_or(decoded, Err)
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
        let stride = (shape.width as usize)
            .checked_mul(shape.format.channels())
            .ok_or(Error::OutOfMemory)?;
        let len = stride
            .checked_mul(BAND as usize)
            .ok_or(Error::OutOfMemory)?;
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
        // The image counts against the limit before it is allocated.
        let image = self.decode(cs, data, &req.clone().format(shape.format))?;
        let Pixels::U8(pixels) = &image.pixels else {
            unreachable!("the format was checked to be of 8 bits");
        };
        let stride = width as usize * shape.format.channels();
        let mut outlet = Outlet::new(sink, sent, shape.format, width);
        for top in (0..height).step_by(BAND as usize) {
            let count = BAND.min(height - top);
            outlet.base_band(top, count, &pixels[top as usize * stride..], stride)?;
        }
        Ok(Decoded {
            format: image.format,
            reach: image.reach,
            warnings: image.warnings.into(),
        })
    }
}

/// A caller's sink, called no more once it gives an error or the decode is
/// cancelled.
///
/// The sink's error is kept here, and the decode ends as a cancelled one
/// does. Given to the decode as it is, one that reads as the decoder's own
/// refusal on [`max_decoded_bytes`](crate::Limits::max_decoded_bytes) would
/// have it decode again ([`Decoder::cached`]).
struct Guarded<'s> {
    sink: &'s mut dyn RowSink,
    error: Option<Error>,
    req: &'s DecodeRequest<'s>,
}

impl RowSink for Guarded<'_> {
    fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
        self.req.cancelled()?;
        if self.error.is_none() {
            self.error = self.sink.rows(rows).err();
        }
        match self.error {
            Some(_) => Err(Error::Cancelled),
            None => Ok(()),
        }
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
        // All that the decode needs: the colour transform's components are
        // among them, or it returned above.
        let mut joined = Joined::default();
        for c in usize::from(comps.start)..usize::from(comps.end) {
            if tile_path(cs, t, p, req, &wanted, c, &mut joined) == Some(Path::Deep) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
