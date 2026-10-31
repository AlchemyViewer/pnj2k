//! The decode pipeline, a tile at a time: Tier-2 reads the packets, Tier-1
//! decodes each wanted code-block, and the coefficients are dequantised
//! (T.800 E.1) and, under a region of interest, shifted back down (Annex H)
//! as they are written into their subbands. The inverse wavelet transform
//! then synthesises each tile-component to the resolution asked for, the
//! inverse colour transform joins the first three components (Annex G),
//! and the samples are level shifted, rounded and clamped into their
//! planes (G.1.2).
//!
//! Reversible components are decoded in `i32`, or in `i64` where their
//! precision or bit-planes need more, and irreversible ones in `f32`, or in
//! `f64` past 16 bits.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::codestream::{Codestream, Rect};
use crate::error::Warnings;
use crate::output::{
    self, Decoded, Image, ImageMut, PixelFormat, Pixels, Plane, Planes, Reach, Samples,
};
use crate::tier1::{self, Block, MAX_PLANES};
use crate::tier2::{self, Keep};
use crate::tile::{Tile, TileParams};
use crate::transform::{BandBuf, Coef, synthesize_level};
use crate::{Error, Warning, limits};

/// What to decode, and into what.
///
/// ```
/// let req = pnj2k::DecodeRequest::new()
///     .reduce(2)
///     .components(0..1)
///     .format(pnj2k::PixelFormat::Gray8)
///     .flip_rows(true);
/// # let _ = req;
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct DecodeRequest<'a> {
    reduce: u8,
    components: Option<Range<u16>>,
    format: Option<PixelFormat>,
    flip_rows: bool,
    layers: Option<u16>,
    float_planes: bool,
    cancel: Option<&'a AtomicBool>,
}

impl<'a> DecodeRequest<'a> {
    /// The whole image, every component, at full resolution, in the pixel
    /// format the components suggest.
    pub fn new() -> Self {
        Self::default()
    }

    /// Discards `levels` resolution levels: each side is halved that many
    /// times, rounding up.
    #[must_use]
    pub fn reduce(mut self, levels: u8) -> Self {
        self.reduce = levels;
        self
    }

    /// Decodes only the components in `range`. Components a colour
    /// transform joins to them are decoded as well, but not output.
    #[must_use]
    pub fn components(mut self, range: Range<u16>) -> Self {
        self.components = Some(range);
        self
    }

    /// The pixel format for [`Decoder::decode`] and [`Decoder::decode_into`].
    /// Without one, one to four components give grey, grey and alpha, RGB
    /// or RGBA, 16 bits a channel where any is deeper than 8.
    #[must_use]
    pub fn format(mut self, format: PixelFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// Writes the last row first, as images bottom-up in memory want.
    #[must_use]
    pub fn flip_rows(mut self, flip: bool) -> Self {
        self.flip_rows = flip;
        self
    }

    /// Decodes at most `layers` quality layers.
    #[must_use]
    pub fn layers(mut self, layers: u16) -> Self {
        self.layers = Some(layers);
        self
    }

    /// Gives [`Decoder::decode_planes`] floating-point samples, unrounded
    /// and unclamped, rather than integers.
    #[must_use]
    pub fn float_planes(mut self, float: bool) -> Self {
        self.float_planes = float;
        self
    }

    /// A flag that, once raised, ends the decode with [`Error::Cancelled`].
    /// It is checked between code-blocks and between transform levels.
    #[must_use]
    pub fn cancel(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    fn cancelled(&self) -> Result<(), Error> {
        if self.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Decodes codestreams. One serves any number of decodes, one at a time,
/// and keeps its working memory between them.
///
/// ```
/// # let bytes = pnj2k::doc_sample();
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
/// let mut decoder = pnj2k::Decoder::new();
/// let image = decoder.decode(&cs, &bytes, &pnj2k::DecodeRequest::new())?;
/// assert_eq!(image.format(), pnj2k::PixelFormat::Gray8);
/// assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Debug, Default)]
pub struct Decoder {
    t1: tier1::Decoder,
}

/// A tile-component's samples while it is decoded.
enum Work {
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
}

/// Converts a Tier-1 coefficient (magnitude at twice its value, and sign)
/// to a sample of the transform's type.
trait FromCoefficient: Coef {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self;
}

impl FromCoefficient for i32 {
    fn from_coefficient(mag: u64, neg: bool, _: f64) -> Self {
        let v = (mag >> 1).min(i32::MAX as u64) as i32;
        if neg { -v } else { v }
    }
}

impl FromCoefficient for i64 {
    fn from_coefficient(mag: u64, neg: bool, _: f64) -> Self {
        let v = (mag >> 1) as i64;
        if neg { -v } else { v }
    }
}

impl FromCoefficient for f32 {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self {
        let v = (mag as f64 * half_step) as f32;
        if neg { -v } else { v }
    }
}

impl FromCoefficient for f64 {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self {
        let v = mag as f64 * half_step;
        if neg { -v } else { v }
    }
}

fn ceil_div(v: u32, d: u64) -> u32 {
    u64::from(v).div_ceil(d) as u32
}

/// Integer planes hold components up to this many bits as `i32`.
const I32_PRECISION: u8 = 31;

impl Decoder {
    /// A decoder with no working memory yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes into an image of interleaved pixels.
    ///
    /// For a JP2 file whose header has a palette or channel definitions,
    /// and a request that names no components, the pixels are the file's
    /// channels: palette indices are looked up and colour channels put in
    /// the order the channel definitions give, opacity after them.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] where the request does not fit the
    /// codestream (components of different sizes, more than four
    /// components with no format, more levels discarded than a
    /// tile-component has); [`Error::DataMismatch`] where `data` is not what
    /// `cs` was parsed from; [`Error::LimitExceeded`]; [`Error::Cancelled`];
    /// and in strict mode [`Error::Strict`].
    pub fn decode(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Image, Error> {
        let mut out = self.run(cs, data, req)?;
        out.planes = image_channels(cs, req, std::mem::take(&mut out.planes))?;
        let format = choose_format(&out.planes, req)?;
        let (w, h) = same_size(&out.planes)?;
        let len = w as usize * h as usize * format.channels();
        let mut pixels = if format.bits() == 8 {
            Pixels::U8(vec![0; len])
        } else {
            Pixels::U16(vec![0; len])
        };
        let stride = w as usize * format.channels();
        let mut target = match &mut pixels {
            Pixels::U8(v) => ImageMut::new(v, w, h, stride),
            Pixels::U16(v) => ImageMut::new_u16(v, w, h, stride),
        };
        output::interleave(&out.planes, format, req.flip_rows, &mut target)?;
        Ok(Image {
            width: w,
            height: h,
            format,
            pixels,
            reach: out.reach,
            warnings: out.warnings,
        })
    }

    /// Decodes into a caller's buffer, which must be the image's size.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode), and [`Error::InvalidRequest`] where the
    /// buffer's size, stride or sample width does not fit.
    pub fn decode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        mut out: ImageMut<'_>,
    ) -> Result<Decoded, Error> {
        let mut run = self.run(cs, data, req)?;
        run.planes = image_channels(cs, req, std::mem::take(&mut run.planes))?;
        let format = choose_format(&run.planes, req)?;
        let (w, h) = same_size(&run.planes)?;
        if (w, h) != (out.width, out.height) {
            return Err(Error::InvalidRequest(
                "the buffer's size differs from the image's",
            ));
        }
        output::interleave(&run.planes, format, req.flip_rows, &mut out)?;
        Ok(Decoded {
            format,
            reach: run.reach,
            warnings: run.warnings,
        })
    }

    /// Decodes into one plane a component, each at its own size, precision
    /// and signedness: exact output for any Part 1 image.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode), less the errors about pixel formats.
    pub fn decode_planes(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Planes, Error> {
        self.run(cs, data, req)
    }

    fn run(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Planes, Error> {
        cs.check_data(data)?;
        let mut w = Warnings::new(cs.mode);
        w.extend_from(cs.warnings());
        let siz = &cs.siz;
        let n = siz.components.len();
        let comps = req.components.clone().unwrap_or(0..n as u16);
        if comps.is_empty() || usize::from(comps.end) > n {
            return Err(Error::InvalidRequest(
                "the components asked for are not in the image",
            ));
        }
        if req.reduce > 32 {
            return Err(Error::InvalidRequest(
                "more levels discarded than a codestream can have",
            ));
        }
        let mut planes = Vec::with_capacity(comps.len());
        let mut bytes = 0u64;
        for c in comps.clone() {
            let comp = siz.components[usize::from(c)];
            let dx = u64::from(comp.dx) << req.reduce;
            let dy = u64::from(comp.dy) << req.reduce;
            let rect = Rect {
                x0: ceil_div(siz.x0, dx),
                y0: ceil_div(siz.y0, dy),
                x1: ceil_div(siz.x1, dx),
                y1: ceil_div(siz.y1, dy),
            };
            let wide = comp.precision > if req.float_planes { 16 } else { I32_PRECISION };
            bytes += rect.area() * if wide { 8 } else { 4 };
            planes.push((rect, comp, wide));
        }
        let tile_area =
            u64::from(siz.tw.min(siz.x1 - siz.x0)) * u64::from(siz.th.min(siz.y1 - siz.y0));
        bytes += 2 * 8 * tile_area * n.min(4) as u64;
        limits::check("decoded bytes", bytes, cs.limits.max_decoded_bytes)?;
        let mut planes: Vec<Plane> = planes
            .into_iter()
            .map(|(rect, comp, wide)| {
                let len = rect.area() as usize;
                let samples = match (req.float_planes, wide) {
                    (false, false) => Samples::I32(vec![0; len]),
                    (false, true) => Samples::I64(vec![0; len]),
                    (true, false) => Samples::F32(vec![0.0; len]),
                    (true, true) => Samples::F64(vec![0.0; len]),
                };
                Plane {
                    width: rect.width(),
                    height: rect.height(),
                    x0: rect.x0,
                    y0: rect.y0,
                    precision: comp.precision,
                    signed: comp.signed,
                    samples,
                }
            })
            .collect();
        let mut reach = ReachAcc::new(cs.min_levels());
        for t in 0..siz.tiles() {
            req.cancelled()?;
            self.tile(cs, data, t, req, &comps, &mut planes, &mut reach, &mut w)?;
        }
        Ok(Planes {
            planes,
            reach: reach.finish(),
            warnings: w.into_vec(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn tile(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        planes: &mut [Plane],
        reach: &mut ReachAcc,
        w: &mut Warnings,
    ) -> Result<(), Error> {
        let p = TileParams::resolve(cs, t);
        let n = p.comps.len();
        let wanted = |c: usize| (usize::from(comps.start)..usize::from(comps.end)).contains(&c);
        let joins = p.mct && n >= 3 && (0..3).any(wanted);
        let needed: Vec<bool> = (0..n).map(|c| wanted(c) || (joins && c < 3)).collect();
        let has_parts = cs.tiles[t as usize]
            .as_deref()
            .is_some_and(|t| !t.parts.is_empty());
        if !has_parts {
            reach.missing();
            for c in comps.clone() {
                let c = usize::from(c);
                let comp = cs.siz.components[c];
                let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
                let tc = Rect {
                    x0: p.rect.x0.div_ceil(dx),
                    y0: p.rect.y0.div_ceil(dy),
                    x1: p.rect.x1.div_ceil(dx),
                    y1: p.rect.y1.div_ceil(dy),
                };
                let e = u64::from(1u32) << req.reduce;
                let region = Rect {
                    x0: ceil_div(tc.x0, e),
                    y0: ceil_div(tc.y0, e),
                    x1: ceil_div(tc.x1, e),
                    y1: ceil_div(tc.y1, e),
                };
                let plane = &mut planes[c - usize::from(comps.start)];
                fill(plane, region);
            }
            return Ok(());
        }
        for (c, cp) in p.comps.iter().enumerate() {
            if needed[c] && cp.style.levels < req.reduce {
                return Err(Error::InvalidRequest(
                    "more levels discarded than a tile-component has",
                ));
            }
        }
        let mut tile = Tile::new(cs, &p)?;
        let keep = Keep {
            resolutions: (0..n)
                .map(|c| needed[c].then(|| p.comps[c].style.levels - req.reduce))
                .collect(),
            layers: req.layers.unwrap_or(u16::MAX),
        };
        tier2::read(cs, data, &p, &mut tile, &keep, w)?;
        reach.add(&tile, p.layers);

        let mut work: Vec<Option<(Work, Rect)>> = (0..n).map(|_| None).collect();
        for c in 0..n {
            if needed[c] {
                work[c] = Some(self.component(data, &p, &tile, c, req, w, cs)?);
            }
        }
        if joins && needed[..3].iter().all(|&b| b) {
            let reversible: Vec<bool> = p.comps[..3].iter().map(|c| c.style.reversible).collect();
            let same_size = work[..3].iter().all(|wk| {
                wk.as_ref().map(|(_, r)| (r.width(), r.height()))
                    == work[0].as_ref().map(|(_, r)| (r.width(), r.height()))
            });
            let same_wavelet = reversible.iter().all(|&r| r == reversible[0]);
            if same_size && same_wavelet {
                colour_transform(&mut work[..3]);
            } else {
                w.push(Warning::ColourTransformSkipped { tile: t })?;
            }
        }
        for c in comps.clone() {
            let c = usize::from(c);
            let Some((wk, region)) = work[c].take() else {
                continue;
            };
            let plane = &mut planes[c - usize::from(comps.start)];
            store(plane, region, &wk);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn component(
        &mut self,
        data: &[u8],
        p: &TileParams,
        tile: &Tile,
        c: usize,
        req: &DecodeRequest<'_>,
        w: &mut Warnings,
        cs: &Codestream,
    ) -> Result<(Work, Rect), Error> {
        let tc = &tile.comps[c];
        let cp = &p.comps[c];
        let top = tc.levels - req.reduce;
        let roi = i32::from(cp.roi_shift);
        let max_planes = tc.resolutions[..=usize::from(top)]
            .iter()
            .flat_map(|r| r.bands.iter())
            .map(|b| b.mb + roi)
            .max()
            .unwrap_or(0);
        let precision = cs.siz.components[c].precision;
        let region = tc.resolutions[usize::from(top)].rect;
        let work = if cp.style.reversible {
            if precision > 26 || max_planes > 30 {
                Work::I64(self.decode_component::<i64>(data, p, tile, c, top, req, w)?)
            } else {
                Work::I32(self.decode_component::<i32>(data, p, tile, c, top, req, w)?)
            }
        } else if precision > 16 {
            Work::F64(self.decode_component::<f64>(data, p, tile, c, top, req, w)?)
        } else {
            Work::F32(self.decode_component::<f32>(data, p, tile, c, top, req, w)?)
        };
        Ok((work, region))
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_component<T: FromCoefficient>(
        &mut self,
        data: &[u8],
        p: &TileParams,
        tile: &Tile,
        c: usize,
        top: u8,
        req: &DecodeRequest<'_>,
        w: &mut Warnings,
    ) -> Result<Vec<T>, Error> {
        let tc = &tile.comps[c];
        let cp = &p.comps[c];
        let roi = u32::from(cp.roi_shift);
        let mut bands: Vec<Vec<Vec<T>>> = Vec::with_capacity(usize::from(top) + 1);
        for res in &tc.resolutions[..=usize::from(top)] {
            let mut list = Vec::with_capacity(res.bands.len());
            for band in &res.bands {
                let bw = band.rect.width() as usize;
                let mut buf = vec![T::default(); band.rect.area() as usize];
                let half_step = band.step / 2.0;
                for blk in &band.blocks {
                    if blk.passes == 0 {
                        continue;
                    }
                    req.cancelled()?;
                    let planes = band.mb + roi as i32 - i32::from(blk.zero_planes);
                    if planes <= 0 {
                        continue;
                    }
                    if planes as u32 > MAX_PLANES {
                        return Err(Error::Unsupported("code-blocks of more than 62 bit-planes"));
                    }
                    let faults = self.t1.decode(
                        data,
                        &Block {
                            width: blk.rect.width(),
                            height: blk.rect.height(),
                            orient: band.orient,
                            style: cp.style.block_style,
                            planes: planes as u32,
                            segments: &blk.segments,
                        },
                    );
                    if faults.marker {
                        w.push(Warning::MarkerInCodeBlock { tile: p.index })?;
                    }
                    if faults.too_many_passes {
                        w.push(Warning::TooManyPasses { tile: p.index })?;
                    }
                    if faults.segmentation {
                        w.push(Warning::BadSegmentationSymbol { tile: p.index })?;
                    }
                    let ox = (blk.rect.x0 - band.rect.x0) as usize;
                    let oy = (blk.rect.y0 - band.rect.y0) as usize;
                    for y in 0..blk.rect.height() as usize {
                        let row = (oy + y) * bw + ox;
                        for x in 0..blk.rect.width() as usize {
                            let (mut m, neg) = self.t1.coefficient(x, y);
                            if roi > 0 && roi < 63 && m >> (roi + 1) != 0 {
                                m >>= roi;
                            }
                            buf[row + x] = T::from_coefficient(m, neg, half_step);
                        }
                    }
                }
                list.push(buf);
            }
            bands.push(list);
        }

        let mut cur = std::mem::take(&mut bands[0][0]);
        let mut cur_rect = tc.resolutions[0].rect;
        let (mut out, mut line, mut ext) = (Vec::new(), Vec::new(), Vec::new());
        let levels = tc.resolutions[1..=usize::from(top)].iter().zip(&bands[1..]);
        for (res, coefficients) in levels {
            req.cancelled()?;
            let view = |i: usize| {
                let b = &res.bands[i];
                BandBuf {
                    x0: b.rect.x0,
                    y0: b.rect.y0,
                    width: b.rect.width(),
                    height: b.rect.height(),
                    data: &coefficients[i][..],
                }
            };
            let ll = BandBuf {
                x0: cur_rect.x0,
                y0: cur_rect.y0,
                width: cur_rect.width(),
                height: cur_rect.height(),
                data: &cur,
            };
            let rr = res.rect;
            synthesize_level(
                &ll,
                &view(0),
                &view(1),
                &view(2),
                (rr.x0, rr.y0, rr.x1, rr.y1),
                &mut out,
                &mut line,
                &mut ext,
            );
            std::mem::swap(&mut cur, &mut out);
            cur_rect = rr;
        }
        Ok(cur)
    }
}

/// The image's channels: the planes as decoded, or for a JP2 file with a
/// palette or channel definitions (T.800 I.5.3), its channels.
fn image_channels(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    planes: Vec<Plane>,
) -> Result<Vec<Plane>, Error> {
    match cs.jp2_header() {
        Some(h) if req.components.is_none() => output::jp2_channels(h, planes),
        _ => Ok(planes),
    }
}

fn choose_format(planes: &[Plane], req: &DecodeRequest<'_>) -> Result<PixelFormat, Error> {
    if let Some(f) = req.format {
        if f.channels() != planes.len() {
            return Err(Error::InvalidRequest(
                "the format's channels differ from the components asked for",
            ));
        }
        return Ok(f);
    }
    let bits = if planes.iter().any(|p| p.precision > 8) {
        16
    } else {
        8
    };
    PixelFormat::from_channels(planes.len(), bits).ok_or(Error::InvalidRequest(
        "more than four components need a format or decode_planes",
    ))
}

fn same_size(planes: &[Plane]) -> Result<(u32, u32), Error> {
    let first = (planes[0].width, planes[0].height);
    if planes.iter().any(|p| (p.width, p.height) != first) {
        return Err(Error::InvalidRequest(
            "components of different sizes need decode_planes",
        ));
    }
    Ok(first)
}

/// The DC level shift (T.800 G.1.2) and the range of a component's samples.
fn level(plane: &Plane) -> (i64, i64, i64) {
    let p = u32::from(plane.precision);
    if plane.signed {
        (0, -(1i64 << (p - 1)), (1i64 << (p - 1)) - 1)
    } else {
        (1i64 << (p - 1), 0, (1i64 << p) - 1)
    }
}

/// Writes a tile-component's region of a plane with the DC level: what
/// coefficients that are all zero give.
fn fill(plane: &mut Plane, region: Rect) {
    let (dc, _, _) = level(plane);
    let pw = plane.width as usize;
    for y in region.y0..region.y1 {
        let row = (y - plane.y0) as usize * pw;
        for x in region.x0..region.x1 {
            let i = row + (x - plane.x0) as usize;
            match &mut plane.samples {
                Samples::I32(v) => v[i] = dc as i32,
                Samples::I64(v) => v[i] = dc,
                Samples::F32(v) => v[i] = dc as f32,
                Samples::F64(v) => v[i] = dc as f64,
            }
        }
    }
}

/// Writes a tile-component's samples into its plane: level shift, then
/// rounding and clamping for integer planes.
fn store(plane: &mut Plane, region: Rect, work: &Work) {
    let (dc, lo, hi) = level(plane);
    let pw = plane.width as usize;
    let rw = region.width() as usize;
    let get_int = |i: usize| -> i64 {
        match work {
            Work::I32(v) => i64::from(v[i]),
            Work::I64(v) => v[i],
            Work::F32(v) => {
                let r = v[i].round_ties_even();
                if r.is_finite() { r as i64 } else { 0 }
            }
            Work::F64(v) => {
                let r = v[i].round_ties_even();
                if r.is_finite() { r as i64 } else { 0 }
            }
        }
    };
    let get_float = |i: usize| -> f64 {
        match work {
            Work::I32(v) => f64::from(v[i]),
            Work::I64(v) => v[i] as f64,
            Work::F32(v) => f64::from(v[i]),
            Work::F64(v) => v[i],
        }
    };
    for y in 0..region.height() as usize {
        let row = (region.y0 - plane.y0) as usize + y;
        let base = row * pw + (region.x0 - plane.x0) as usize;
        for x in 0..rw {
            let src = y * rw + x;
            let i = base + x;
            match &mut plane.samples {
                Samples::I32(v) => v[i] = (get_int(src).saturating_add(dc)).clamp(lo, hi) as i32,
                Samples::I64(v) => v[i] = (get_int(src).saturating_add(dc)).clamp(lo, hi),
                Samples::F32(v) => v[i] = (get_float(src) + dc as f64) as f32,
                Samples::F64(v) => v[i] = get_float(src) + dc as f64,
            }
        }
    }
}

/// The inverse colour transform (T.800 G.2 and G.3) on the first three
/// components: the RCT for reversible components, the ICT otherwise.
fn colour_transform(work: &mut [Option<(Work, Rect)>]) {
    let [a, b, c] = work else {
        return;
    };
    let (Some((a, _)), Some((b, _)), Some((c, _))) = (a, b, c) else {
        return;
    };
    // Bring the three to one sample type.
    let wide_int = [&*a, &*b, &*c].iter().any(|w| matches!(w, Work::I64(_)));
    let wide_float = [&*a, &*b, &*c].iter().any(|w| matches!(w, Work::F64(_)));
    for w in [&mut *a, &mut *b, &mut *c] {
        widen(w, wide_int, wide_float);
    }
    match (a, b, c) {
        (Work::I32(y), Work::I32(u), Work::I32(v)) => rct(y, u, v),
        (Work::I64(y), Work::I64(u), Work::I64(v)) => rct(y, u, v),
        (Work::F32(y), Work::F32(u), Work::F32(v)) => {
            for ((y, u), v) in y.iter_mut().zip(u.iter_mut()).zip(v.iter_mut()) {
                let (r, g, b) = ict(f64::from(*y), f64::from(*u), f64::from(*v));
                (*y, *u, *v) = (r as f32, g as f32, b as f32);
            }
        }
        (Work::F64(y), Work::F64(u), Work::F64(v)) => {
            for ((y, u), v) in y.iter_mut().zip(u.iter_mut()).zip(v.iter_mut()) {
                (*y, *u, *v) = ict(*y, *u, *v);
            }
        }
        _ => {}
    }
}

fn widen(w: &mut Work, int: bool, float: bool) {
    match w {
        Work::I32(v) if int => *w = Work::I64(v.iter().map(|&s| i64::from(s)).collect()),
        Work::F32(v) if float => *w = Work::F64(v.iter().map(|&s| f64::from(s)).collect()),
        _ => {}
    }
}

fn rct<T>(y: &mut [T], u: &mut [T], v: &mut [T])
where
    T: Copy
        + std::ops::Add<Output = T>
        + std::ops::Sub<Output = T>
        + std::ops::Shr<u32, Output = T>,
{
    for ((y, u), v) in y.iter_mut().zip(u.iter_mut()).zip(v.iter_mut()) {
        let g = *y - ((*u + *v) >> 2);
        let r = *v + g;
        let b = *u + g;
        (*y, *u, *v) = (r, g, b);
    }
}

fn ict(y: f64, cb: f64, cr: f64) -> (f64, f64, f64) {
    (
        y + 1.402 * cr,
        y - 0.344_136 * cb - 0.714_136 * cr,
        y + 1.772 * cb,
    )
}

/// Reach over a decode's tiles.
struct ReachAcc {
    layers: Vec<u16>,
    complete: bool,
}

impl ReachAcc {
    fn new(levels: u8) -> Self {
        Self {
            layers: vec![u16::MAX; usize::from(levels) + 1],
            complete: true,
        }
    }

    fn missing(&mut self) {
        self.layers.fill(0);
        self.complete = false;
    }

    fn add(&mut self, tile: &Tile, layers: u16) {
        for (d, slot) in self.layers.iter_mut().enumerate() {
            let mut least = layers;
            for tc in &tile.comps {
                let Some(top) = usize::from(tc.levels).checked_sub(d) else {
                    continue;
                };
                for res in &tc.resolutions[..=top] {
                    for p in &res.precincts {
                        least = least.min(p.complete);
                    }
                }
            }
            *slot = (*slot).min(least);
        }
        let whole = tile
            .comps
            .iter()
            .flat_map(|c| &c.resolutions)
            .flat_map(|r| &r.precincts)
            .all(|p| p.complete >= layers);
        self.complete &= whole;
    }

    fn finish(self) -> Reach {
        Reach {
            layers: self
                .layers
                .into_iter()
                .map(|l| if l == u16::MAX { 0 } else { l })
                .collect(),
            complete: self.complete,
        }
    }
}

#[cfg(test)]
mod tests;
