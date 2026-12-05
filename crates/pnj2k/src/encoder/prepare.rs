//! An image made ready to code: its rows read top to bottom, an alpha
//! channel that is opaque everywhere dropped, the colour under fully
//! transparent pixels filled where asked, but for an alpha a JP2 file's
//! palette looks up or its channel definitions make no straight opacity,
//! and the image resized where asked, by nearest pixels where a JP2
//! file's palette looks up any of its components.
//! The caller's rows are read as they are unless a fill or a resize
//! changes them.

use std::sync::OnceLock;

use fearless_simd::Level;

use super::params::{Content, EncodeParams, ImageRef};
use super::vector;
use crate::Error;
use crate::limits::clear_for;
use crate::output::filled;

/// Rows of interleaved 8-bit pixels as an encode reads them, top to
/// bottom.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pixels<'a> {
    samples: &'a [u8],
    /// Samples from a row's first to the next's.
    stride: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Samples from a pixel's first to the next's: the channels coded,
    /// and any left out after them.
    pub(crate) step: u8,
    /// Whether the rows lie bottom to top in `samples`.
    flip: bool,
}

impl<'a> Pixels<'a> {
    /// The rows of `image`, bottom to top where `flip`.
    fn of(image: &ImageRef<'a>, flip: bool) -> Self {
        Self {
            samples: image.samples,
            stride: image.stride,
            width: image.width,
            height: image.height,
            step: image.channels,
            flip,
        }
    }

    /// The samples of pixels `x0..x1` of row `y`.
    pub(crate) fn row(&self, y: usize, x0: usize, x1: usize) -> &'a [u8] {
        let y = if self.flip {
            self.height as usize - 1 - y
        } else {
            y
        };
        let (at, n) = (y * self.stride, usize::from(self.step));
        &self.samples[at + x0 * n..at + x1 * n]
    }

    /// Each row's samples, top to bottom.
    fn rows(&self) -> impl Iterator<Item = &'a [u8]> {
        let w = self.width as usize;
        (0..self.height as usize).map(move |y| self.row(y, 0, w))
    }
}

/// An image made ready to code: the caller's rows as they are, where they
/// are to be coded as they are or with their last channel left out, or
/// packed rows of interleaved 8-bit samples, top to bottom, made from
/// them.
#[derive(Debug, Default)]
pub(crate) struct Prepared {
    samples: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) channels: u8,
    /// The channels of the image as handed in, and its size as coded,
    /// which the layers' sizes are a share of.
    pub(crate) raw_channels: u8,
    pub(crate) raw_width: u32,
    pub(crate) raw_height: u32,
    /// Whether `samples` holds the image to code, and else whether the
    /// caller's rows are read bottom to top.
    copied: bool,
    flip: bool,
    scratch: Vec<u8>,
}

impl Prepared {
    pub(crate) fn run(
        &mut self,
        level: Level,
        image: &ImageRef<'_>,
        params: &EncodeParams,
    ) -> Result<(), Error> {
        let (w, h) = (image.width as usize, image.height as usize);
        let n = usize::from(image.channels);
        let rows = Pixels::of(image, params.flip_rows);
        self.width = image.width;
        self.height = image.height;
        self.channels = image.channels;
        self.raw_channels = image.channels;
        self.copied = false;
        self.flip = params.flip_rows;
        // Whether a JP2 file's palette looks component `c` up: its samples
        // are then indices, and an average of two looks up a colour of
        // neither.
        let looked_up = |c: usize| params.jp2.as_ref().is_some_and(|jp2| jp2.looks_up(c));
        // An alpha a JP2 file's palette looks up holds indices, not
        // opacity: a file without it cannot give the channel they index,
        // and a pixel's index says nothing of whether it is transparent. It
        // is coded as it is, neither dropped nor filled under, each being a
        // saving and no more.
        let alpha = alpha_channel(n).filter(|&alpha| !looked_up(alpha));
        // Nor is a channel a JP2 header calls a colour taken for alpha, and
        // nothing is filled under premultiplied opacity, whose colours are
        // 0 where it is, or under opacity of some colours alone, beside
        // which the others stay seen (Jp2::alpha_use).
        let uses = params.jp2.as_ref().map(|jp2| jp2.alpha_use(n));
        let (drop, fill) = uses.map_or((true, true), |u| (u.drop, u.fill));
        if let Some(alpha) = alpha {
            let opaque = || rows.rows().all(|row| vector::opaque(level, row, n));
            if params.drop_opaque_alpha && drop && opaque() {
                // The alpha is the last channel: it is left out where the
                // pixels are read, with no copy made without it.
                self.channels -= 1;
            } else if params.fill_transparent && fill {
                // Smooth where it is coded lossily; flat costs a lossless
                // encode less.
                self.copy(&rows)?;
                let indices = (0..n).filter(|&c| looked_up(c)).fold(0, |m, c| m | 1 << c);
                let smooth = !params.reversible;
                fill_transparent(&mut self.samples, w, h, n, alpha, smooth, indices)?;
            }
        }
        if let Some((tw, th)) = params.size {
            super::check_resize((self.width, self.height), (tw, th), self.channels)?;
            if (tw, th) != (self.width, self.height) {
                if !self.copied {
                    self.copy(&rows)?;
                    if self.channels < self.raw_channels {
                        self.drop_last()?;
                    }
                }
                // Indices a JP2 file's palette looks up, averaged, look up
                // colours of none of the pixels they came from: such an
                // image is resized as editors resize an indexed one, each
                // pixel made a copy of the image's pixel nearest it.
                let indexed = (0..usize::from(self.channels)).any(looked_up);
                self.resize(tw, th, params.content, indexed)?;
            }
        }
        self.raw_width = self.width;
        self.raw_height = self.height;
        Ok(())
    }

    /// The pixels to code of `image`, which [`run`](Self::run) was given.
    pub(crate) fn pixels<'a>(&'a self, image: &ImageRef<'a>) -> Pixels<'a> {
        if self.copied {
            let n = self.channels;
            return Pixels {
                samples: &self.samples,
                stride: self.width as usize * usize::from(n),
                width: self.width,
                height: self.height,
                step: n,
                flip: false,
            };
        }
        Pixels::of(image, self.flip)
    }

    /// Packs `rows` into `samples`, all their channels.
    fn copy(&mut self, rows: &Pixels<'_>) -> Result<(), Error> {
        let row = rows.width as usize * usize::from(rows.step);
        clear_for(&mut self.samples, row * rows.height as usize)?;
        for row in rows.rows() {
            self.samples.extend_from_slice(row);
        }
        self.copied = true;
        Ok(())
    }

    /// Leaves the last channel out of `samples`, whose pixels have a
    /// channel more than `channels`.
    fn drop_last(&mut self) -> Result<(), Error> {
        let n = usize::from(self.channels) + 1;
        let mut out = std::mem::take(&mut self.scratch);
        clear_for(&mut out, self.samples.len() / n * (n - 1))?;
        for px in self.samples.chunks_exact(n) {
            out.extend_from_slice(&px[..n - 1]);
        }
        self.scratch = std::mem::replace(&mut self.samples, out);
        Ok(())
    }

    /// Resizes `samples` to `tw` by `th`: by [`nearest`] pixels where
    /// `indexed`, else by [`resample`].
    fn resize(&mut self, tw: u32, th: u32, content: Content, indexed: bool) -> Result<(), Error> {
        let mut out = std::mem::take(&mut self.scratch);
        let (from, to) = ((self.width, self.height), (tw, th));
        if indexed {
            nearest(&self.samples, from, self.channels, to, &mut out)?;
        } else {
            resample(&self.samples, from, self.channels, to, content, &mut out)?;
        }
        self.scratch = std::mem::replace(&mut self.samples, out);
        self.width = tw;
        self.height = th;
        Ok(())
    }
}

/// Resizes packed rows of `channels` interleaved channels from `from` to
/// `to` pixels into `out`, each pixel made a copy of the one whose centre
/// is nearest its own: [`Error::OutOfMemory`] where the system refuses
/// what it makes.
fn nearest(
    samples: &[u8],
    from: (u32, u32),
    channels: u8,
    to: (u32, u32),
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let n = usize::from(channels);
    let (w, h) = (from.0 as usize, from.1 as usize);
    let (tw, th) = (to.0 as usize, to.1 as usize);
    // Pixel i's centre, i + 1/2 of `to`, falls in pixel (2i + 1) * from /
    // (2 * to) of `from`, which is below `from`. Sides of at most 32,768
    // keep the product below 2^31.
    let at = |i: usize, to: usize, from: usize| (2 * i + 1) * from / (2 * to);
    let mut across = Vec::new();
    across.try_reserve_exact(tw)?;
    across.extend((0..tw).map(|x| at(x, tw, w) * n));
    clear_for(out, tw * th * n)?;
    for y in 0..th {
        let row = &samples[at(y, th, h) * w * n..][..w * n];
        for &x in &across {
            out.extend_from_slice(&row[x..x + n]);
        }
    }
    Ok(())
}

/// Resamples packed rows of `channels` interleaved channels from `from` to
/// `to` pixels into `out`: colour averaged in linear light, normal vectors
/// renormalised, anything else averaged as it is. Its working memory is a
/// float for each sample of the image, of what it makes and of the image
/// resized along one axis: [`Error::OutOfMemory`] where the system refuses
/// it.
pub(crate) fn resample(
    samples: &[u8],
    from: (u32, u32),
    channels: u8,
    to: (u32, u32),
    content: Content,
    out_px: &mut Vec<u8>,
) -> Result<(), Error> {
    {
        let n = usize::from(channels);
        let (w, h) = (from.0 as usize, from.1 as usize);
        let (tw_, th_) = (to.0 as usize, to.1 as usize);
        let kinds: Vec<Kind> = (0..n).map(|c| kind(content, channels, c)).collect();
        let srgb = Srgb::get();
        // Samples to linear values.
        let mut lin: Vec<f32> = Vec::new();
        lin.try_reserve_exact(w * h * n)?;
        for px in samples[..w * h * n].chunks_exact(n) {
            for (c, &v) in px.iter().enumerate() {
                lin.push(match kinds[c] {
                    Kind::Colour => srgb.linear[usize::from(v)],
                    Kind::Vector => f32::from(v) / 127.5 - 1.0,
                    Kind::Plain => f32::from(v),
                });
            }
        }
        let across = filter(w, tw_);
        let down = filter(h, th_);
        let mut out = filled(tw_ * th_ * n, 0f32)?;
        // Shrink before growing across the other axis, so the intermediate
        // never holds more pixels than the source or destination: columns
        // first where the image grows across and shrinks down, rows first
        // for every other size.
        if tw_ > w && th_ < h {
            let mut mid = filled(w * th_ * n, 0f32)?;
            resample_columns(&lin, w, n, &down, &mut mid);
            resample_rows(&mid, w, th_, n, &across, &mut out);
        } else {
            let mut mid = filled(tw_ * h * n, 0f32)?;
            resample_rows(&lin, w, h, n, &across, &mut mid);
            resample_columns(&mid, tw_, n, &down, &mut out);
        }
        // Normal vectors back to unit length.
        let vector: Vec<usize> = (0..n).filter(|&c| kinds[c] == Kind::Vector).collect();
        if !vector.is_empty() {
            for px in out.chunks_exact_mut(n) {
                let len = vector.iter().map(|&c| px[c] * px[c]).sum::<f32>().sqrt();
                if len > 1e-6 {
                    for &c in &vector {
                        px[c] /= len;
                    }
                }
            }
        }
        clear_for(out_px, out.len())?;
        for px in out.chunks_exact(n) {
            for (c, &v) in px.iter().enumerate() {
                out_px.push(match kinds[c] {
                    Kind::Colour => srgb.code(v),
                    Kind::Vector => ((v + 1.0) * 127.5).round().clamp(0.0, 255.0) as u8,
                    Kind::Plain => v.round().clamp(0.0, 255.0) as u8,
                });
            }
        }
    }
    Ok(())
}

fn resample_rows(
    source: &[f32],
    width: usize,
    height: usize,
    channels: usize,
    filter: &[Vec<(usize, f32)>],
    out: &mut [f32],
) {
    for y in 0..height {
        for (x, taps) in filter.iter().enumerate() {
            for c in 0..channels {
                let mut sum = 0.0;
                for &(i, weight) in taps {
                    sum += source[(y * width + i) * channels + c] * weight;
                }
                out[(y * filter.len() + x) * channels + c] = sum;
            }
        }
    }
}

fn resample_columns(
    source: &[f32],
    width: usize,
    channels: usize,
    filter: &[Vec<(usize, f32)>],
    out: &mut [f32],
) {
    for (y, taps) in filter.iter().enumerate() {
        for x in 0..width {
            for c in 0..channels {
                let mut sum = 0.0;
                for &(i, weight) in taps {
                    sum += source[(i * width + x) * channels + c] * weight;
                }
                out[(y * width + x) * channels + c] = sum;
            }
        }
    }
}

/// How a channel is averaged when resizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// sRGB colour, averaged in linear light.
    Colour,
    /// A normal vector's component, renormalised afterwards.
    Vector,
    /// Anything else, as it is.
    Plain,
}

fn kind(content: Content, channels: u8, c: usize) -> Kind {
    let colour = match channels {
        1 | 2 => c == 0,
        _ => c < 3,
    };
    match content {
        Content::Colour if colour => Kind::Colour,
        Content::Normal if channels >= 3 && c < 3 => Kind::Vector,
        _ => Kind::Plain,
    }
}

/// The alpha channel of an image of `channels` channels, where it has one
/// the encoder knows: grey and alpha, or RGBA. Of an image's components
/// too, whatever it was handed in as: the quality cap leaves that one out.
pub(crate) fn alpha_channel(channels: usize) -> Option<usize> {
    match channels {
        2 => Some(1),
        4 => Some(3),
        _ => None,
    }
}

/// The taps that resample `from` samples to `to`: shrinking averages the
/// source samples each destination sample covers, weighted by how much of
/// each it covers, as the viewer's own scaling and mipmapping do; growing
/// interpolates linearly between the two nearest, edges held.
fn filter(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f64 / to as f64;
    (0..to)
        .map(|x| {
            if to <= from {
                let (a, b) = (x as f64 * scale, (x + 1) as f64 * scale);
                let mut taps = Vec::new();
                let mut i = a.floor() as usize;
                while (i as f64) < b && i < from {
                    let cover = (b.min(i as f64 + 1.0) - a.max(i as f64)) / scale;
                    if cover > 0.0 {
                        taps.push((i, cover as f32));
                    }
                    i += 1;
                }
                taps
            } else {
                let centre = ((x as f64 + 0.5) * scale - 0.5).clamp(0.0, (from - 1) as f64);
                let i = centre.floor() as usize;
                let f = centre - i as f64;
                if f > 0.0 && i + 1 < from {
                    vec![(i, (1.0 - f) as f32), (i + 1, f as f32)]
                } else {
                    vec![(i, 1.0)]
                }
            }
        })
        .collect()
}

/// sRGB's transfer function on 8-bit code values: the formula, which the
/// tables are made from.
fn srgb_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The code value nearest linear light `v`, by the formula.
fn linear_to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let c = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Cells of [0, 1] in which [`Srgb::code`] starts its search.
const CELLS: usize = 4096;

/// sRGB's transfer function as tables, giving what [`srgb_to_linear`] and
/// [`linear_to_srgb`] give, bit for bit, without a power per sample.
struct Srgb {
    /// Each code value's linear light.
    linear: [f32; 256],
    /// `starts[k - 1]`: the least `f32` that [`linear_to_srgb`] takes to
    /// code `k` or above.
    starts: [f32; 255],
    /// For each cell of [0, 1], the code of the cell before's start: no
    /// more than the code of any value whose cell index rounds to it.
    cells: [u8; CELLS + 1],
}

impl Srgb {
    fn get() -> &'static Self {
        static TABLES: OnceLock<Srgb> = OnceLock::new();
        TABLES.get_or_init(|| {
            let linear = std::array::from_fn(|v| srgb_to_linear(v as u8));
            // Positive floats order as their bits: search them for the
            // first that reaches each code.
            let starts = std::array::from_fn(|k| {
                let code = k as u8 + 1;
                let (mut below, mut at) = (0u32, 1f32.to_bits());
                while at - below > 1 {
                    let mid = below + (at - below) / 2;
                    if linear_to_srgb(f32::from_bits(mid)) >= code {
                        at = mid;
                    } else {
                        below = mid;
                    }
                }
                f32::from_bits(at)
            });
            let cells =
                std::array::from_fn(|i| linear_to_srgb(i.saturating_sub(1) as f32 / CELLS as f32));
            Srgb {
                linear,
                starts,
                cells,
            }
        })
    }

    /// The code value [`linear_to_srgb`] gives for `v`: the number of codes
    /// whose start is at or below it, counted on from its cell's.
    fn code(&self, v: f32) -> u8 {
        // Zero, negatives and NaN are code 0, as the formula has them.
        if v.is_nan() || v <= 0.0 {
            return 0;
        }
        let v = v.min(1.0);
        let mut k = self.cells[(v * CELLS as f32) as usize];
        while k < 255 && v >= self.starts[usize::from(k)] {
            k += 1;
        }
        k
    }
}

/// Fills the colour of pixels whose alpha is 0 from the pixels around them
/// (pull-push). Pull: each level of a pyramid, half the size of the one
/// before down to a single pixel, sums the 2x2 pixels under each of its
/// own, each pixel's colour weighted by its alpha. Push: from the coarsest
/// level to the image, a pixel with any weight takes its weighted average,
/// and one with none takes the coarser level's, interpolated bilinearly
/// between the four coarser pixels nearest it where `smooth`, else its
/// parent's alone. Pixels with any alpha keep their colour, and alpha is
/// left as it is.
///
/// The components of `indices`, bit `c` for component `c`, are a JP2
/// palette's indices, whose averages look up colours of none of the pixels
/// averaged: they are copied whole from one pixel with alpha instead. Each
/// pixel of the pyramid picks the pixel its heaviest quarter picks, and
/// one without alpha takes the pick of the finest level above it with
/// weight. Without a pixel with alpha in the image, they are left as they
/// are.
fn fill_transparent(
    samples: &mut [u8],
    w: usize,
    h: usize,
    n: usize,
    alpha: usize,
    smooth: bool,
    indices: u32,
) -> Result<(), Error> {
    // No pixel picked.
    const NONE: u32 = u32::MAX;
    // (colour sums times weight, weight), per level.
    let mut levels: Vec<(usize, usize, Vec<f32>, Vec<f32>)> = Vec::new();
    // Where there are indices, the pixel each level's pixels pick, from
    // the second level on: a pixel of the image has fewer than 2^30.
    let mut picks: Vec<Vec<u32>> = Vec::new();
    // Four bytes a sample: more than a 32-bit address space holds for the
    // largest images, which fail here rather than abort.
    let mut colour = filled(w * h * n, 0f32)?;
    let mut weight = filled(w * h, 0f32)?;
    for (i, px) in samples.chunks_exact(n).enumerate() {
        let a = f32::from(px[alpha]) / 255.0;
        weight[i] = a;
        for c in 0..n {
            colour[i * n + c] = f32::from(px[c]) * a;
        }
    }
    levels.push((w, h, colour, weight));
    while levels.last().is_some_and(|l| l.0 > 1 || l.1 > 1) {
        let (lw, lh, ref col, ref wgt) = *levels.last().expect("a level");
        let (nw, nh) = (lw.div_ceil(2), lh.div_ceil(2));
        let mut c2 = filled(nw * nh * n, 0f32)?;
        let mut w2 = filled(nw * nh, 0f32)?;
        for y in 0..lh {
            for x in 0..lw {
                let (i, j) = (y * lw + x, (y / 2) * nw + x / 2);
                w2[j] += wgt[i];
                for c in 0..n {
                    c2[j * n + c] += col[i * n + c];
                }
            }
        }
        if indices != 0 {
            // The heaviest quarter's pick, or the pixel itself on the
            // image's level.
            let below = picks.last();
            let mut heaviest = filled(nw * nh, 0f32)?;
            let mut pick = filled(nw * nh, NONE)?;
            for y in 0..lh {
                for x in 0..lw {
                    let (i, j) = (y * lw + x, (y / 2) * nw + x / 2);
                    if wgt[i] > heaviest[j] {
                        heaviest[j] = wgt[i];
                        pick[j] = below.map_or(i as u32, |b| b[i]);
                    }
                }
            }
            picks.push(pick);
        }
        levels.push((nw, nh, c2, w2));
    }
    // A pixel of no weight takes its parent's pick, coarsest level first.
    for k in (0..picks.len().saturating_sub(1)).rev() {
        let (lw, lh, pw) = (levels[k + 1].0, levels[k + 1].1, levels[k + 2].0);
        let (finer, coarser) = picks.split_at_mut(k + 1);
        let (here, parent) = (&mut finer[k], &coarser[0]);
        for y in 0..lh {
            for x in 0..lw {
                if here[y * lw + x] == NONE {
                    here[y * lw + x] = parent[(y / 2) * pw + x / 2];
                }
            }
        }
    }
    // Push: every level's average where it has weight, else the coarser
    // level's.
    let top = levels.len() - 1;
    let mut avg = vec![0f32; n];
    {
        let (_, _, ref c, ref wgt) = levels[top];
        if wgt[0] > 0.0 {
            for k in 0..n {
                avg[k] = c[k] / wgt[0];
            }
        }
    }
    let mut coarse = avg;
    let (mut coarse_w, mut coarse_h) = (1usize, 1usize);
    for l in (0..top).rev() {
        let (lw, lh, ref c, ref wgt) = levels[l];
        let across = taps(lw, coarse_w, smooth);
        let down = taps(lh, coarse_h, smooth);
        let mut here = filled(lw * lh * n, 0f32)?;
        for (y, &(y0, y1, fy)) in down.iter().enumerate() {
            for (x, &(x0, x1, fx)) in across.iter().enumerate() {
                let i = y * lw + x;
                if wgt[i] > 0.0 {
                    for k in 0..n {
                        here[i * n + k] = c[i * n + k] / wgt[i];
                    }
                    continue;
                }
                let at = |cy: usize, cx: usize, k: usize| coarse[(cy * coarse_w + cx) * n + k];
                for k in 0..n {
                    let top = at(y0, x0, k) + (at(y0, x1, k) - at(y0, x0, k)) * fx;
                    let bottom = at(y1, x0, k) + (at(y1, x1, k) - at(y1, x0, k)) * fx;
                    here[i * n + k] = top + (bottom - top) * fy;
                }
            }
        }
        coarse = here;
        (coarse_w, coarse_h) = (lw, lh);
    }
    for i in 0..w * h {
        if samples[i * n + alpha] != 0 {
            continue;
        }
        // The pixel whose indices this one takes: one with alpha, which no
        // fill changes.
        let from = picks.first().map_or(NONE, |p| {
            let (x, y) = (i % w, i / w);
            p[(y / 2) * levels[1].0 + x / 2]
        });
        for c in (0..n).filter(|&c| c != alpha) {
            if indices >> c & 1 == 0 {
                samples[i * n + c] = coarse[i * n + c].round().clamp(0.0, 255.0) as u8;
            } else if from != NONE {
                samples[i * n + c] = samples[from as usize * n + c];
            }
        }
    }
    Ok(())
}

/// Where each of `fine` samples lies between the `coarse` samples of the
/// coarser level, whose sample `j` stands for samples `2j` and `2j + 1`:
/// the two it lies between and how far along, held at the edges; or, where
/// not `smooth`, its parent alone.
fn taps(fine: usize, coarse: usize, smooth: bool) -> Vec<(usize, usize, f32)> {
    (0..fine)
        .map(|x| {
            if !smooth {
                return (x / 2, x / 2, 0.0);
            }
            let centre = ((x as f32 - 0.5) / 2.0).clamp(0.0, (coarse - 1) as f32);
            let x0 = centre as usize;
            (x0, (x0 + 1).min(coarse - 1), centre - x0 as f32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every instruction set level the host can run, best first.
    fn levels() -> Vec<Level> {
        let best = Level::new();
        let mut all = vec![best];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            all.extend(best.as_avx512().map(Level::Avx512));
            all.extend(best.as_avx2().map(Level::Avx2));
            all.extend(best.as_sse4_2().map(Level::Sse4_2));
            all.extend(best.as_sse2().map(Level::Sse2));
        };
        all.push(Level::baseline());
        all
    }

    /// The samples an encode of `image` codes, row after row.
    fn coded(p: &Prepared, image: &ImageRef<'_>) -> Vec<u8> {
        let px = p.pixels(image);
        let (n, step) = (usize::from(p.channels), usize::from(px.step));
        (0..px.height as usize)
            .flat_map(|y| px.row(y, 0, px.width as usize).chunks_exact(step))
            .flat_map(|p| p[..n].iter().copied())
            .collect()
    }

    #[test]
    fn an_opaque_alpha_is_dropped() {
        let px: Vec<u8> = (0..4 * 4).flat_map(|i| [i as u8, 2, 3, 255]).collect();
        let image = ImageRef::new(&px, 4, 4, 16, 4);
        let mut p = Prepared::default();
        p.run(Level::new(), &image, &EncodeParams::second_life())
            .unwrap();
        assert_eq!(p.channels, 3);
        assert_eq!(&coded(&p, &image)[..6], &[0, 2, 3, 1, 2, 3]);
    }

    /// Rows padded past their pixels, flipped, of two and four channels,
    /// an alpha that is opaque but at one pixel, which may lie in a
    /// vector's span or past it, and kept or dropped as an encode asks, at
    /// every instruction set level: as packing the rows and dropping by
    /// hand gives.
    #[test]
    fn an_alpha_is_dropped_where_every_pixel_is_opaque() {
        for n in [2usize, 4] {
            let (w, h, stride) = (37usize, 3usize, 37 * n + 5);
            for clear in [None, Some(0), Some(15), Some(16 * 4), Some(w * h - 1)] {
                let mut px: Vec<u8> = (0..stride * h).map(|i| (i * 7) as u8).collect();
                for y in 0..h {
                    for x in 0..w {
                        px[y * stride + x * n + n - 1] = 255;
                    }
                }
                if let Some(at) = clear {
                    px[at / w * stride + at % w * n + n - 1] = 254;
                }
                let image = ImageRef::new(&px, w as u32, h as u32, stride, n as u8);
                for (drop, flip) in [(true, true), (true, false), (false, true)] {
                    let params = EncodeParams::second_life()
                        .into_builder()
                        .drop_opaque_alpha(drop)
                        .flip_rows(flip)
                        .build()
                        .unwrap();
                    let kept = if drop && clear.is_none() { n - 1 } else { n };
                    let want: Vec<u8> = (0..h)
                        .flat_map(|y| {
                            let y = if flip { h - 1 - y } else { y };
                            px[y * stride..y * stride + w * n].chunks_exact(n)
                        })
                        .flat_map(|p| p[..kept].iter().copied())
                        .collect();
                    for level in levels() {
                        let mut p = Prepared::default();
                        p.run(level, &image, &params).unwrap();
                        assert_eq!(usize::from(p.channels), kept);
                        assert_eq!(coded(&p, &image), want, "{n} {clear:?} {flip} {level:?}");
                    }
                }
            }
        }
    }

    /// A dropped alpha is left out of the image a resize works on.
    #[test]
    fn a_dropped_alpha_is_not_resized() {
        let px: Vec<u8> = (0..4 * 2).flat_map(|i| [i as u8 * 30, 0, 9, 255]).collect();
        let image = ImageRef::new(&px, 4, 2, 16, 4);
        let params = EncodeParams::second_life()
            .into_builder()
            .content(Content::Data)
            .resize(2, 2)
            .build()
            .unwrap();
        let mut p = Prepared::default();
        p.run(Level::new(), &image, &params).unwrap();
        assert_eq!(p.channels, 3);
        assert_eq!(
            coded(&p, &image),
            [15, 0, 9, 75, 0, 9, 135, 0, 9, 195, 0, 9]
        );
    }

    #[test]
    fn rows_flip() {
        let px = [1u8, 2, 3, 4];
        let image = ImageRef::new(&px, 1, 4, 1, 1);
        let mut p = Prepared::default();
        p.run(
            Level::new(),
            &image,
            &EncodeParams::second_life()
                .into_builder()
                .flip_rows(true)
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(coded(&p, &image), [4, 3, 2, 1]);
    }

    #[test]
    fn transparent_pixels_take_their_neighbours_colour() {
        // A red square, opaque, in a transparent black field.
        let (w, h) = (8usize, 8usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 2..6 {
            for x in 2..6 {
                px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[200, 10, 10, 255]);
            }
        }
        let image = ImageRef::new(&px, 8, 8, 32, 4);
        let mut p = Prepared::default();
        p.run(
            Level::new(),
            &image,
            &EncodeParams::second_life()
                .into_builder()
                .fill_transparent(true)
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(&coded(&p, &image)[..4], &[200, 10, 10, 0]);
        assert_eq!(
            &coded(&p, &image)[(3 * 8 + 3) * 4..(3 * 8 + 3) * 4 + 4],
            &[200, 10, 10, 255]
        );
    }

    #[test]
    fn the_srgb_tables_give_what_the_formula_gives() {
        let srgb = Srgb::get();
        for v in 0..=255u8 {
            assert_eq!(
                srgb.linear[usize::from(v)].to_bits(),
                srgb_to_linear(v).to_bits()
            );
        }
        // Every code's start and the float below it, the edges of [0, 1]
        // and past them, and a sweep of the floats between.
        let mut values = vec![
            0.0,
            -0.0,
            f32::MIN_POSITIVE,
            1.0,
            1.0 + f32::EPSILON,
            2.0,
            -1.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for &s in &srgb.starts {
            values.extend([s, f32::from_bits(s.to_bits() - 1)]);
        }
        values.extend((0..=1f32.to_bits()).step_by(9973).map(f32::from_bits));
        for v in values {
            assert_eq!(srgb.code(v), linear_to_srgb(v), "{v:e}");
        }
    }

    #[test]
    fn a_lossy_fill_runs_smoothly_between_its_neighbours() {
        // Red on the left, black on the right, transparent between.
        let w = 32;
        let mut px = vec![0u8; w * 4];
        for x in 0..4 {
            px[x * 4..x * 4 + 4].copy_from_slice(&[240, 0, 0, 255]);
        }
        for x in w - 4..w {
            px[x * 4 + 3] = 255;
        }
        let red = |smooth| {
            let mut px = px.clone();
            fill_transparent(&mut px, w, 1, 4, 3, smooth, 0).unwrap();
            px.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect::<Vec<_>>()
        };
        let (smooth, flat) = (red(true), red(false));
        assert!(smooth.windows(2).all(|p| p[0] >= p[1]), "{smooth:?}");
        // No step larger than a sixteenth of the way, where the parent's
        // colour alone jumps a quarter of it.
        let step = |v: &[u8]| v.windows(2).map(|p| p[0].abs_diff(p[1])).max().unwrap();
        assert!(step(&smooth[3..w - 3]) <= 15, "{smooth:?}");
        assert!(step(&flat[3..w - 3]) > 50, "{flat:?}");
    }

    /// A fill copies a palette's indices whole from a pixel with alpha
    /// near the one filled, smooth or not, where an average of them would
    /// look up a colour of none of the pixels around, and fills the
    /// components taken as they are as it did.
    #[test]
    fn a_fill_copies_indices_from_a_pixel_with_alpha() {
        // An index, a component taken as it is and an alpha. Pixels with
        // alpha have indices 10 and 200 on alternate rows of the left
        // half, 30 and 60 of the right; the outer three columns of each
        // side have none, over index 77.
        let (w, h) = (16usize, 8usize);
        let clear = |x: usize| !(3..w - 3).contains(&x);
        let px: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let index = match (clear(x), x < w / 2, y % 2) {
                    (true, ..) => 77,
                    (false, true, 0) => 10,
                    (false, true, _) => 200,
                    (false, false, 0) => 30,
                    (false, false, _) => 60,
                };
                [index, (x * 16 + y) as u8, if clear(x) { 0 } else { 255 }]
            })
            .collect();
        for smooth in [true, false] {
            let fill = |indices| {
                let mut px = px.clone();
                fill_transparent(&mut px, w, h, 3, 2, smooth, indices).unwrap();
                px
            };
            let (copied, averaged) = (fill(1), fill(0));
            for (i, (p, a)) in copied.chunks(3).zip(averaged.chunks(3)).enumerate() {
                let x = i % w;
                assert_eq!(p[1..], a[1..], "pixel {i}, smooth {smooth}");
                let sides: [u8; 2] = if x < w / 2 { [10, 200] } else { [30, 60] };
                if clear(x) {
                    assert!(sides.contains(&p[0]), "pixel {i}, smooth {smooth}: {p:?}");
                } else {
                    assert_eq!(p, &px[i * 3..][..3], "pixel {i}, smooth {smooth}");
                }
            }
            // An average of the indices is none of them.
            let indices = [10, 200, 30, 60];
            assert!(
                averaged.chunks(3).any(|p| !indices.contains(&p[0])),
                "smooth {smooth}"
            );
        }
    }

    #[test]
    fn shrinking_averages_in_linear_light() {
        // Black and white columns shrink to the grey of half the light.
        let px: Vec<u8> = (0..4 * 2)
            .flat_map(|i| if i % 2 == 0 { [0u8; 3] } else { [255u8; 3] })
            .collect();
        let image = ImageRef::new(&px, 4, 2, 12, 3);
        let mut p = Prepared::default();
        p.run(
            Level::new(),
            &image,
            &EncodeParams::second_life()
                .into_builder()
                .resize(2, 1)
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!((p.width, p.height), (2, 1));
        // Half of linear light is sRGB 188, not 128.
        assert!(
            coded(&p, &image).iter().all(|&v| (186..=190).contains(&v)),
            "{:?}",
            coded(&p, &image)
        );
    }

    #[test]
    fn shrinking_rows_before_growing_columns_keeps_data_channels() {
        let px = [0u8, 40, 20, 60, 40, 80, 60, 100];
        let image = ImageRef::new(&px, 2, 4, 2, 1);
        let mut prepared = Prepared::default();
        prepared
            .run(
                Level::new(),
                &image,
                &EncodeParams::builder()
                    .content(Content::Data)
                    .resize(4, 2)
                    .build()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(coded(&prepared, &image), [10, 20, 40, 50, 50, 60, 80, 90]);
    }

    #[test]
    fn opposing_resizes_keep_linear_light_and_unweighted_alpha() {
        let px = [0u8, 0, 0, 0, 255, 255, 255, 255];
        let image = ImageRef::new(&px, 1, 2, 4, 4);
        let resized = crate::encode::resize(&image, 4, 1, Content::Colour).unwrap();
        assert_eq!(resized, [188, 188, 188, 128].repeat(4));
        let resized = crate::encode::resize(&image, 4, 1, Content::Data).unwrap();
        assert_eq!(resized, [128; 16]);
    }

    #[test]
    fn opposing_resizes_renormalise_normals_after_both_passes() {
        let px = [255u8, 128, 128, 128, 255, 128];
        let image = ImageRef::new(&px, 1, 2, 3, 3);
        let resized = crate::encode::resize(&image, 4, 1, Content::Normal).unwrap();
        for normal in resized.as_chunks::<3>().0 {
            assert_eq!(normal, &[218, 218, 128]);
        }
    }

    #[test]
    fn shrunk_normals_stay_unit_length() {
        // Two normals 90 degrees apart average to one at 45, of unit length.
        let px = [255u8, 128, 128, 128, 255, 128];
        let image = ImageRef::new(&px, 2, 1, 6, 3);
        let mut p = Prepared::default();
        let params = EncodeParams::second_life()
            .into_builder()
            .content(Content::Normal)
            .resize(1, 1)
            .build()
            .unwrap();
        p.run(Level::new(), &image, &params).unwrap();
        let v: Vec<f32> = coded(&p, &image)
            .iter()
            .map(|&s| f32::from(s) / 127.5 - 1.0)
            .collect();
        let len = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 0.02, "{v:?}");
    }
}
