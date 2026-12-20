//! A decode whose rows are handed out a band at a time as they are made,
//! with the mip levels below them ([`Decoder::decode_rows`]).

use std::sync::{Mutex, PoisonError};

use super::{
    DECODED_BYTES, Decoder, Joined, Path, Shape, comp_area, decoded_shape, has_parts, requested,
    shape, start, tile_path,
};
use crate::codestream::Codestream;
use crate::output::{Decoded, Pixels};
use crate::rows::{BAND, MipFilter, Mips, Outlet, Plan, RowSink, RowTap, Rows, Source, mip_size};
use crate::{DecodeRequest, Error, limits};

/// The most mip levels a decode hands out: an image of up to 2^32 - 1
/// pixels a side has 32.
const MOST_LEVELS: usize = 32;

impl Decoder {
    /// Decodes as [`decode_into`](Self::decode_into) does, handing the
    /// image's rows to `sink` four at a time, top to bottom, with those of
    /// the `levels - 1` mip levels below it, made as `mips` says. Most
    /// decodes of an image one tile across hold four rows of each at a time
    /// and make no image of the decode's size; the others make it first. The
    /// conditions are below.
    ///
    /// Mip level `m` is the image halved `m` times each way, rounded down
    /// and at least 1, as a GPU's mip chain is
    /// ([`Codestream::mip_size`]). With [`MipFilter::Box`], the default,
    /// every level below the first is the rounded mean of each two by two
    /// pixels of the level above, made from its rows as they come: a GPU's
    /// box mips. With [`MipFilter::Wavelet`] it is the codestream's
    /// resolution `m` below the one decoded wherever the codestream has
    /// one, made from the lines a decode of the resolution decoded passes
    /// through, with no second decode: a resolution's size is rounded up
    /// from the image's and may be a pixel wider or higher, and is cut to
    /// the mip's. Such a level sits about half a pixel of its own up and
    /// to the left of a box mip ([`MipFilter::Wavelet`] says why). Below
    /// the codestream's lowest resolution a level is the rounded mean of
    /// each two by two pixels of the level above either way. With
    /// [`Mips::coverage`], each level below the first has its alpha scaled
    /// to bring its coverage at the cutoff near level 0's; those levels are
    /// held whole and handed out once level 0 is done.
    ///
    /// Each level's rows come every row once, a band of four rows from a
    /// row that is a multiple of four, and the levels' bands in the order
    /// they are made. Where the request [flips rows](DecodeRequest::flip_rows)
    /// each level is flipped, its last row first: its bands then come from
    /// the flipped level's last band to its first, and a band that takes
    /// rows from two of the image's waits for the second. The sink is
    /// called on one thread at a time, in that order: with an executor,
    /// maybe one of its threads. The request's
    /// [cancel flag](DecodeRequest::cancel) is checked before each band too.
    ///
    /// The rows are 8-bit pixels of the format the request asks for or its
    /// components give ([`Codestream::decoded_shape`]). A band of four rows
    /// is all the decode holds of each level where all of these hold:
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
    /// Otherwise the image is decoded first and handed out from there, its
    /// mip levels each made from the level above.
    ///
    /// What is held of the levels counts toward
    /// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes) as the
    /// rest of the decode's memory does.
    ///
    /// A decode that holds four rows does not decode tiles at once over
    /// threads, nor rows in two bands; with an executor, code-blocks are
    /// decoded ahead and components synthesised on its threads. An image
    /// made first is decoded over threads as [`decode`](Self::decode) does.
    ///
    /// # Errors
    ///
    /// As [`decode_into`](Self::decode_into); [`Error::InvalidRequest`]
    /// where the request asks for a format of 16-bit samples or RGBA of
    /// fewer channels than four, gives an image with no pixels, asks for no
    /// level, for more levels than the image's size has, or for more than
    /// one where it asks for a region; and the error the sink gives, which
    /// ends the decode.
    pub fn decode_rows(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        levels: u8,
        mips: &Mips,
        sink: &mut dyn RowSink,
    ) -> Result<Decoded, Error> {
        self.timed(|d| {
            // The decode runs unflipped; each level is flipped as it goes out.
            let how = (req.flip_rows, mips.coverage);
            let req = &req.clone().flip_rows(false);
            let shape = rows_shape(cs, req, levels)?;
            let mut sink = Guarded {
                sink,
                error: None,
                req,
            };
            let mut sent = [0u32; MOST_LEVELS];
            let sent = &mut sent[..usize::from(levels)];
            let decoded = if let Some(plans) = passed(cs, req, &shape, levels, mips.filter)? {
                d.cached(req, |d, req| {
                    d.rows_fused(cs, data, req, &shape, &plans, how, &mut sink, &mut *sent)
                })
            } else {
                d.rows_whole(cs, data, req, &shape, levels, how, &mut sink, sent)
            };
            sink.error.map_or(decoded, Err)
        })
    }

    /// Decodes into a band of four rows at a time, handed out with the mip
    /// levels `plans` say.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs, its levels and where its rows go"
    )]
    fn rows_fused(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        shape: &Shape,
        plans: &[Plan],
        how: (bool, Option<u8>),
        sink: &mut dyn RowSink,
        sent: &mut [u32],
    ) -> Result<Decoded, Error> {
        let started = start(cs, data, req)?;
        let comps = started.0.clone();
        let channels = shape.format.channels();
        let stride = (shape.width as usize)
            .checked_mul(channels)
            .ok_or(Error::OutOfMemory)?;
        let len = stride
            .checked_mul(BAND as usize)
            .ok_or(Error::OutOfMemory)?;
        // The band decoded into, what is held of the levels, and the lines.
        let bands = Outlet::bytes(shape.format, plans, how).saturating_add(len as u64);
        let (lines, made) = self.estimated_line_bytes(cs, data, req, true);
        let counted = self.budget(cs, data, req, true, lines.saturating_add(bands))?;
        self.keep_estimate(data, made.as_ref());
        let mut band = Vec::new();
        band.try_reserve_exact(len)?;
        band.resize(len, 0);
        // The colour transform joins the first three where a tile says;
        // each tile sets it as it starts ([`RowTap::tile`]).
        let outlet = Outlet::new(
            sink,
            sent,
            shape.format,
            (comps.start, false),
            self.level,
            plans,
            how,
        )?;
        let outlet = Mutex::new(outlet.within(cs.limits.max_decoded_bytes, counted));
        let run = self.run_pixels(
            cs,
            data,
            req,
            started,
            (&mut band, stride, shape.height),
            counted,
            RowTap::to(&outlet),
        )?;
        outlet
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .finish()?;
        Ok(Decoded {
            format: shape.format,
            reach: run.reach,
            warnings: run.warnings,
        })
    }

    /// Decodes the image whole, then hands out its rows a band at a time,
    /// each mip level made from the one above.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs, its levels and where its rows go"
    )]
    fn rows_whole(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        shape: &Shape,
        levels: u8,
        how: (bool, Option<u8>),
        sink: &mut dyn RowSink,
        sent: &mut [u32],
    ) -> Result<Decoded, Error> {
        let (width, height) = (shape.width, shape.height);
        let plans = halved_plans(width, height, levels);
        // The image and what is held of the levels beside it count against
        // the limit before either is allocated.
        let limit = cs.limits.max_decoded_bytes;
        let held = shape
            .bytes()
            .saturating_add(Outlet::bytes(shape.format, &plans, how));
        limits::check(DECODED_BYTES, held, limit)?;
        let image = self.decode(cs, data, &req.clone().format(shape.format))?;
        // The decoder keeps its buffers for the next decode, but not where
        // they leave the levels no room.
        if held.saturating_add(self.held_bytes()) > limit {
            self.release_cache();
        }
        let Pixels::U8(pixels) = &image.pixels else {
            unreachable!("the format was checked to be of 8 bits");
        };
        let stride = width as usize * shape.format.channels();
        let (comps, _) = requested(cs, req)?;
        let mut outlet = Outlet::new(
            sink,
            sent,
            shape.format,
            (comps.start, false),
            self.level,
            &plans,
            how,
        )?;
        for top in (0..height).step_by(BAND as usize) {
            let count = BAND.min(height - top);
            outlet.base_band(top, count, &pixels[top as usize * stride..], stride)?;
        }
        outlet.finish()?;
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
            #[cfg(feature = "timing")]
            let _outside = crate::timing::outside();
            self.error = self.sink.rows(rows).err();
        }
        match self.error {
            Some(_) => Err(Error::Cancelled),
            None => Ok(()),
        }
    }
}

/// Mip level `level`'s size of a decode of `req`, as
/// [`Codestream::mip_size`] gives it.
pub(crate) fn mip_size_of(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    level: u8,
) -> Result<(u32, u32), Error> {
    let shape = decoded_shape(cs, req)?;
    if usize::from(level) >= MOST_LEVELS {
        return Err(Error::InvalidRequest("no image has so many mip levels"));
    }
    Ok(mip_size(shape.width, shape.height, level))
}

/// The shape of a decode of `req` whose rows are handed out with `levels`
/// mip levels, checked.
fn rows_shape(cs: &Codestream, req: &DecodeRequest<'_>, levels: u8) -> Result<Shape, Error> {
    if levels == 0 {
        return Err(Error::InvalidRequest("a mip chain has at least one level"));
    }
    if levels > 1 && req.region.is_some() {
        return Err(Error::InvalidRequest(
            "a region is handed out without mip levels",
        ));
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
    // A side of n pixels halves to 1 in floor(log2(n)) steps.
    let most = 32 - shape.width.max(shape.height).leading_zeros();
    if u32::from(levels) > most {
        return Err(Error::InvalidRequest(
            "more mip levels than the image's size has",
        ));
    }
    Ok(shape)
}

/// Each level's plan where every level but the first is made from the one
/// above.
fn halved_plans(width: u32, height: u32, levels: u8) -> Vec<Plan> {
    (0..levels)
        .map(|m| {
            let (w, h) = mip_size(width, height, m);
            Plan {
                width: w,
                height: h,
                span: w,
                source: if m == 0 {
                    Source::Decoded
                } else {
                    Source::Halved
                },
            }
        })
        .collect()
}

/// The levels' plans of a decode that writes into a band of rows, each
/// level below the first halved from the one above, or under wavelet mips
/// taken from the resolutions it passes through where it can: none where
/// the decode does not write lines straight into pixels,
/// the image is more than one tile across, a tile has no tile-part, a
/// tile-component it decodes is too deep for line-based decoding, or the
/// colour transform joins components the request leaves out.
fn passed(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    shape: &Shape,
    levels: u8,
    filter: MipFilter,
) -> Result<Option<Vec<Plan>>, Error> {
    let siz = &cs.siz;
    if !shape.fused || siz.tiles_x != 1 || !(0..siz.tiles()).all(|t| has_parts(cs, t)) {
        return Ok(None);
    }
    let (comps, area) = requested(cs, req)?;
    let wanted = |c: usize| comps.contains(&(c as u16));
    let n = siz.components.len();
    for t in 0..siz.tiles() {
        let p = cs.tile_params(t);
        if p.mct && n >= 3 && (comps.start != 0 || comps.end < 3) {
            return Ok(None);
        }
        // All that the decode needs: the colour transform's components are
        // among them, or it returned above.
        let mut joined = Joined::default();
        for c in usize::from(comps.start)..usize::from(comps.end) {
            if tile_path(cs, t, p, req, &wanted, c, &mut joined) == Some(Path::Deep) {
                return Ok(None);
            }
        }
    }
    let (width, height) = (shape.width, shape.height);
    let mut plans = halved_plans(width, height, levels);
    if filter == MipFilter::Box {
        return Ok(Some(plans));
    }
    let below = cs.max_reduce().saturating_sub(req.reduce);
    for (m, plan) in plans.iter_mut().enumerate().skip(1) {
        if m > usize::from(below) {
            break;
        }
        // The codestream's resolution, a pixel wider or higher than the
        // mip where the image's size is odd that far down.
        let reduce = u32::from(req.reduce) + m as u32;
        let Ok(reduce) = u8::try_from(reduce) else {
            break;
        };
        let rect = comp_area(siz, usize::from(comps.start), reduce, area);
        if rect.width() >= plan.width && rect.height() >= plan.height {
            plan.span = rect.width();
            plan.source = Source::Passed { y0: rect.y0 };
        }
    }
    Ok(Some(plans))
}
