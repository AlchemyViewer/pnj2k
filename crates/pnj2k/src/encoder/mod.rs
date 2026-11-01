//! The encoder: an image to a codestream in Second Life's upload profile
//! (T.800 Annexes A to G run forwards).
//!
//! An encode applies the DC level shift and the colour transform,
//! transforms each component with the wavelet, quantises each code-block's
//! coefficients and codes them, and then decides which coding passes each
//! quality layer takes: a threshold on the slope of each code-block's
//! distortion-rate hull, searched for a layer at a time so that the layer,
//! with every header byte counted, lands on its size.

mod alloc;
mod block;
mod forward;
mod kernels;
mod mq;
mod packets;
mod params;
mod prepare;
mod vector;
mod weights;
mod write;

pub use params::{Content, EncodeParams, ImageRef, Weighting};

use fearless_simd::Level;

use crate::Error;
use crate::tile::Orient;
use block::{Coder, Job, PassOut};
use forward::{Forward, band_scale};
use weights::{Gains, ICT_ENERGY, RCT_ENERGY};

/// Code-block size exponent: 64x64.
pub(crate) const BLOCK_SHIFT: u32 = 6;

/// The most samples per side the encoder takes.
const MAX_SIDE: u32 = 1 << 15;

/// Decomposition levels: 5 at every size, as Second Life's viewers
/// expect.
const LEVELS: u8 = 5;

/// The quantisation step of a band of unit energy gain, in 8-bit code
/// values: fine enough that every layer's rate is decided by truncation.
const BASE_STEP: f64 = 1.0;

/// A subband's place and coding parameters.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Band {
    pub(crate) comp: u16,
    pub(crate) orient: Orient,
    /// Its decomposition level, from 1; LL's is the last level.
    pub(crate) level: u8,
    /// Its area in the component's plane, as the transform left it.
    pub(crate) x0: usize,
    pub(crate) y0: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// Code-blocks across and down, and the first's index.
    pub(crate) bw: u32,
    pub(crate) bh: u32,
    pub(crate) blocks: u32,
    /// The quantisation step's exponent and mantissa (QCD), and the
    /// magnitude bit-planes they give with the guard bits (Mb).
    pub(crate) eps: u8,
    pub(crate) mant: u16,
    pub(crate) mb: u8,
    /// The image's weighted squared error a unit squared error in one of
    /// the band's quantised coefficients makes.
    pub(crate) weight: f64,
    /// The visual weight within `weight`, which the quality cap leaves out.
    pub(crate) visual: f64,
}

/// A coded code-block: where its codeword lies, and its hull.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Block {
    pub(crate) planes: u8,
    pub(crate) data: usize,
    /// Its first point in [`Coded::hull`], and how many it has.
    pub(crate) hull: u32,
    pub(crate) points: u8,
    /// Under bypass, where its passes' lengths start in [`Coded::lens`].
    pub(crate) lens: u32,
}

/// A point of a code-block's distortion-rate hull: the passes up to it,
/// the bytes they take, and its slope as a 16-bit log.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub(crate) passes: u8,
    pub(crate) len: u32,
    pub(crate) slope: u16,
}

/// Every code-block of an image, coded.
#[derive(Debug, Default)]
pub(crate) struct Coded {
    pub(crate) bands: Vec<Band>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) hull: Vec<Point>,
    pub(crate) data: Vec<u8>,
    /// Whether the blocks are coded with selective arithmetic coding
    /// bypass.
    pub(crate) bypass: bool,
    /// Under bypass, the bytes each block's passes need, pass by pass from
    /// its first: its packets give the length of each codeword segment.
    pub(crate) lens: Vec<u32>,
    /// Per component and resolution, its bands' first index and count.
    pub(crate) res_bands: Vec<(u32, u8)>,
    pub(crate) comps: u16,
    pub(crate) levels: u8,
    pub(crate) guard_bits: u8,
}

impl Coded {
    /// Component `comp`'s bands at resolution `r`, and the first's index.
    pub(crate) fn res(&self, comp: usize, r: usize) -> (usize, &[Band]) {
        let (start, n) = self.res_bands[comp * (usize::from(self.levels) + 1) + r];
        let start = start as usize;
        (start, &self.bands[start..start + usize::from(n)])
    }

    pub(crate) fn points(&self, b: &Block) -> &[Point] {
        &self.hull[b.hull as usize..b.hull as usize + usize::from(b.points)]
    }
}

/// What an encode made: each layer's target and size, for measurement.
///
/// Outside semantic versioning: it serves the repository's measurement
/// tools, behind the `unstable-measure` feature, and may change or go in
/// any release.
#[derive(Clone, Debug, Default)]
#[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
#[cfg_attr(not(feature = "unstable-measure"), allow(unreachable_pub, dead_code))]
pub struct Report {
    /// Each layer's size target, cumulative from the codestream's start;
    /// `None` for an unbounded last layer.
    pub targets: Vec<Option<u64>>,
    /// The bytes up to the end of each layer's packets; the last also counts
    /// EOC, so it is the codestream's length.
    pub ends: Vec<u64>,
    /// Each layer's slope threshold.
    pub thresholds: Vec<u16>,
    /// The components coded, after an opaque alpha was dropped.
    pub components: u16,
    /// Whether the colour transform was used.
    pub colour_transform: bool,
    /// The bytes of the packet length marker segments.
    pub plt_bytes: u64,
    /// The bytes before the first packet.
    pub header_bytes: u64,
}

/// An encoder: one per thread, keeping its working memory between images.
///
/// ```
/// let pixels = vec![128u8; 16 * 16 * 3];
/// let image = pnj2k::ImageRef::new(&pixels, 16, 16, 16 * 3, 3);
/// let mut encoder = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life());
/// let bytes = encoder.encode(&image)?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
/// assert_eq!(cs.info().levels, 5);
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Debug)]
pub struct Encoder {
    params: EncodeParams,
    level: Level,
    forward: Forward,
    coder: Coder,
    prepared: prepare::Prepared,
    /// One plane per component: `f32` for the 9/7, 16-bit for the 5/3.
    planes_f: Vec<Vec<f32>>,
    planes_i: Vec<Vec<i16>>,
    coded: Coded,
    passes: Vec<PassOut>,
    lens: Vec<u32>,
    quantised: Vec<u32>,
    alloc: alloc::Allocator,
    /// Bytes of hull segments coded so far by their slope, for the bound on
    /// the last layer's threshold.
    forecast: Vec<u64>,
    /// The codestream of a second try, where an encode makes two.
    spare: Vec<u8>,
    /// What the last encode made.
    #[cfg_attr(not(feature = "unstable-measure"), allow(dead_code))]
    report: Report,
}

impl Encoder {
    /// An encoder for `params`, at the best instruction set level the CPU
    /// has.
    pub fn new(params: EncodeParams) -> Self {
        Self {
            params,
            level: Level::new(),
            forward: Forward::default(),
            coder: Coder::default(),
            prepared: prepare::Prepared::default(),
            planes_f: Vec::new(),
            planes_i: Vec::new(),
            coded: Coded::default(),
            passes: Vec::new(),
            lens: Vec::new(),
            quantised: Vec::new(),
            alloc: alloc::Allocator::default(),
            forecast: Vec::new(),
            spare: Vec::new(),
            report: Report::default(),
        }
    }

    /// The parameters.
    pub fn params(&self) -> &EncodeParams {
        &self.params
    }

    /// Replaces the parameters, keeping the working memory.
    pub fn set_params(&mut self, params: EncodeParams) {
        self.params = params;
    }

    /// Encodes `image` as a codestream.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] for:
    ///
    /// - an image of no samples, of more than 32,768 per side, or of no or
    ///   more than 16 channels;
    /// - a buffer too short for the image's rows, or a stride whose rows no
    ///   buffer can hold;
    /// - a size to resize to of no samples or more than 32,768 per side;
    /// - a rate that is not finite and positive, or a quality cap that is
    ///   negative or not finite;
    /// - a comment with a character ISO/IEC 8859-15 does not have, or longer
    ///   than 65,531 bytes;
    /// - coded data longer than one tile-part can hold, 4 GiB.
    pub fn encode(&mut self, image: &ImageRef<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes `image` into `out`, replacing what it holds and reusing its
    /// allocation.
    ///
    /// # Errors
    ///
    /// As [`encode`](Self::encode), leaving `out` empty.
    pub fn encode_into(&mut self, image: &ImageRef<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        let result = check(image)
            .and_then(|()| self.params.check())
            .and_then(|()| {
                let params = self.params.clone();
                let mut prepared = std::mem::take(&mut self.prepared);
                let result = prepared
                    .run(image, &params)
                    .and_then(|()| self.encode_prepared(&prepared, &params, out));
                self.prepared = prepared;
                result
            });
        if result.is_err() {
            out.clear();
        }
        result
    }

    /// What the last encode made. Outside semantic versioning, as
    /// [`Report`] is.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    pub fn report(&self) -> &Report {
        &self.report
    }

    fn encode_prepared(
        &mut self,
        img: &prepare::Prepared,
        params: &EncodeParams,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let colour = img.channels >= 3;
        let mct = match (params.content, params.reversible, colour) {
            (Content::Normal, true, true) => return self.encode_normal_map(img, params, out),
            (Content::Colour, _, true) => true,
            _ => false,
        };
        self.transform(img, mct, !params.reversible);
        self.code(img, params, mct, out)
    }

    /// Encodes a lossless normal map with whichever of the RCT on or off
    /// gives the smaller file. Above [`RCT_BOTH_SAMPLES`], the two are told
    /// apart by an estimate of the bits each leaves the first three
    /// components as the wavelet transforms them, before either is coded;
    /// where the estimates lie within [`RCT_MARGIN`] of each other, and for
    /// a smaller image, both are coded and the smaller kept.
    fn encode_normal_map(
        &mut self,
        img: &prepare::Prepared,
        params: &EncodeParams,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        if u64::from(img.width) * u64::from(img.height) > RCT_BOTH_SAMPLES {
            self.transform(img, false, false);
            let off = rct_estimate(&self.planes_i[..3]);
            self.transform(img, true, false);
            let on = rct_estimate(&self.planes_i[..3]);
            if on.abs_diff(off) as f64 > RCT_MARGIN * on.min(off) as f64 {
                if on > off {
                    self.transform(img, false, false);
                }
                return self.code(img, params, on < off, out);
            }
        } else {
            self.transform(img, true, false);
        }
        self.code(img, params, true, out)?;
        let first = std::mem::take(&mut self.report);
        let mut spare = std::mem::take(&mut self.spare);
        self.transform(img, false, false);
        // Where it has too much coded data for a tile-part, the transform
        // stays on.
        let off = self.code(img, params, false, &mut spare);
        if off.is_ok() && spare.len() < out.len() {
            out.clear();
            out.extend_from_slice(&spare);
        } else {
            self.report = first;
        }
        self.spare = spare;
        Ok(())
    }

    /// Level shifts the image into one plane per component, the first three
    /// through the colour transform where `mct`, and transforms each with
    /// the wavelet.
    fn transform(&mut self, img: &prepare::Prepared, mct: bool, irreversible: bool) {
        let (w, h) = (img.width as usize, img.height as usize);
        let comps = usize::from(img.channels);
        self.fill_planes(img, mct, irreversible);
        if irreversible {
            for p in &mut self.planes_f[..comps] {
                self.forward.irreversible(self.level, p, w, h, LEVELS);
            }
        } else {
            for p in &mut self.planes_i[..comps] {
                self.forward.reversible(self.level, p, w, h, LEVELS);
            }
        }
    }

    /// Codes the planes [`transform`](Self::transform) left, lays out the
    /// layers and writes the codestream into `out`.
    fn code(
        &mut self,
        img: &prepare::Prepared,
        params: &EncodeParams,
        mct: bool,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let (w, h) = (img.width as usize, img.height as usize);
        let irreversible = !params.reversible;
        self.layout(img, params, mct);
        let targets = targets(img, params);
        // The last lossy layer's budget bounds what any layer can take; a
        // lossless encode takes everything. Below 64 KB the budget is left
        // alone: skipping saves little there, and the fill after each
        // layer's search may want points far below its threshold. The
        // quality cap ends each block's hull but skips nothing: a plane's
        // slope, taken over its passes, is no guide to the slopes of the
        // passes at the cap.
        let budget = targets
            .iter()
            .rev()
            .find_map(|t| *t)
            .filter(|&b| irreversible && params.skip_passes && b >= MIN_SKIP_BUDGET);
        let cap = params.quality_cap.filter(|_| irreversible);
        self.code_blocks(w, h, irreversible, budget, cap);
        self.set_guard_bits(irreversible);
        let header = write::Header {
            width: img.width,
            height: img.height,
            reversible: params.reversible,
            mct,
            comment: params.comment_text(),
        };
        let done = self
            .alloc
            .run(&self.coded, &targets, params, &header, out)?;
        self.report = Report {
            targets: targets.iter().map(|t| t.map(u64::from)).collect(),
            ends: done.ends,
            thresholds: done.thresholds,
            components: img.channels.into(),
            colour_transform: mct,
            plt_bytes: done.plt_bytes,
            header_bytes: done.header_bytes,
        };
        Ok(())
    }

    /// Level shifts the prepared samples into one plane per component, the
    /// first three through the colour transform where `mct`.
    fn fill_planes(&mut self, img: &prepare::Prepared, mct: bool, irreversible: bool) {
        let (w, h) = (img.width as usize, img.height as usize);
        let n = usize::from(img.channels);
        fn planes<T: Copy + Default>(planes: &mut Vec<Vec<T>>, n: usize, len: usize) {
            if planes.len() < n {
                planes.resize_with(n, Vec::new);
            }
            for p in &mut planes[..n] {
                p.clear();
                p.resize(len, T::default());
            }
        }
        if irreversible {
            planes(&mut self.planes_f, n, w * h);
        } else {
            planes(&mut self.planes_i, n, w * h);
        }
        for y in 0..h {
            let px = &img.samples[y * w * n..(y + 1) * w * n];
            let row = y * w..(y + 1) * w;
            let first = if mct { 3 } else { 0 };
            if irreversible {
                let p = &mut self.planes_f;
                if mct {
                    let (a, rest) = p.split_at_mut(1);
                    let (b, c) = rest.split_at_mut(1);
                    let (l, cb, cr) = (
                        &mut a[0][row.clone()],
                        &mut b[0][row.clone()],
                        &mut c[0][row.clone()],
                    );
                    vector::ict_from_u8(self.level, l, cb, cr, px, n);
                }
                for (c, plane) in p.iter_mut().enumerate().take(n).skip(first) {
                    kernels::f32_from_u8(&mut plane[row.clone()], px, n, c);
                }
            } else {
                let p = &mut self.planes_i;
                if mct {
                    let (a, rest) = p.split_at_mut(1);
                    let (b, c) = rest.split_at_mut(1);
                    let (l, cb, cr) = (
                        &mut a[0][row.clone()],
                        &mut b[0][row.clone()],
                        &mut c[0][row.clone()],
                    );
                    kernels::rct_from_u8(l, cb, cr, px, n);
                }
                for (c, plane) in p.iter_mut().enumerate().take(n).skip(first) {
                    kernels::int_from_u8(&mut plane[row.clone()], px, n, c);
                }
            }
        }
    }

    /// Lays out every component's bands and code-blocks, with their steps
    /// and weights.
    fn layout(&mut self, img: &prepare::Prepared, params: &EncodeParams, mct: bool) {
        let comps = usize::from(img.channels);
        let levels = LEVELS;
        let irreversible = !params.reversible;
        let gains = Gains::new(levels, irreversible);
        let regions = regions(img.width as usize, img.height as usize, levels);
        let coded = &mut self.coded;
        coded.bands.clear();
        coded.blocks.clear();
        coded.hull.clear();
        coded.data.clear();
        coded.bypass = params.bypass;
        coded.lens.clear();
        coded.res_bands.clear();
        coded.comps = comps as u16;
        coded.levels = levels;
        let mut blocks = 0u32;
        for c in 0..comps {
            for r in 0..=usize::from(levels) {
                let start = coded.bands.len() as u32;
                // Resolution r holds level L's LL band at r = 0, else level
                // L - r + 1's three high-pass bands.
                let orients: &[Orient] = if r == 0 {
                    &[Orient::Ll]
                } else {
                    &[Orient::Hl, Orient::Lh, Orient::Hh]
                };
                let level = if r == 0 { levels } else { levels - r as u8 + 1 };
                for &orient in orients {
                    let (x0, y0, width, height) = band_area(&regions, level, orient);
                    let gain = gains.band(level, orient);
                    let (eps, mant, delta) = if irreversible {
                        step(BASE_STEP / gain.sqrt(), orient)
                    } else {
                        (0, 0, 1.0)
                    };
                    let colour = colour_weight(mct, irreversible, c);
                    let visual = visual_weight(params, mct, c, level, orient);
                    let bw = width.div_ceil(1 << BLOCK_SHIFT) as u32;
                    let bh = height.div_ceil(1 << BLOCK_SHIFT) as u32;
                    coded.bands.push(Band {
                        comp: c as u16,
                        orient,
                        level,
                        x0,
                        y0,
                        width,
                        height,
                        bw,
                        bh,
                        blocks,
                        eps,
                        mant,
                        mb: 0,
                        weight: delta * delta * gain * colour * visual,
                        visual,
                    });
                    blocks += bw * bh;
                }
                coded
                    .res_bands
                    .push((start, (coded.bands.len() as u32 - start) as u8));
            }
        }
        coded.blocks.resize(blocks as usize, Block::default());
    }

    /// Quantises and codes every code-block of an image `w` by `h`, keeping
    /// each one's codeword and the points of its hull.
    ///
    /// Passes no layer is expected to take are not coded. The coarse
    /// resolutions of every component go first, so that by the finest,
    /// which hold most of the samples and most of the passes, the hulls of
    /// the rest bound the last layer's threshold from below: the threshold
    /// at which the blocks coded so far would already fill the layer's
    /// `budget`, which more blocks only raise. A block stops after a
    /// bit-plane whose slope falls an octave below the bound; an LL block
    /// codes every pass. With the quality `cap`, a mean squared error per
    /// sample, each block's hull ends at its band's floor: the slope below
    /// which passes would take the image's plain error under the cap,
    /// weighted as the band's slopes are.
    fn code_blocks(
        &mut self,
        w: usize,
        h: usize,
        irreversible: bool,
        budget: Option<u32>,
        cap: Option<f64>,
    ) {
        let regions = regions(w, h, self.coded.levels);
        let frac = if irreversible { kernels::FRAC } else { 0 };
        self.forecast.clear();
        self.forecast.resize(FORECAST_BUCKETS, 0);
        let mut bound = 0;
        let mut since = 0;
        let comps = usize::from(self.coded.comps);
        let order: Vec<usize> = (0..=usize::from(self.coded.levels))
            .flat_map(|r| (0..comps).map(move |c| (r, c)))
            .flat_map(|(r, c)| {
                let (first, bands) = self.coded.res(c, r);
                first..first + bands.len()
            })
            .collect();
        for bi in order {
            let band = self.coded.bands[bi];
            let c = usize::from(band.comp);
            // The cap holds the image's plain error, so a band weighted
            // down has its floor lowered with its slopes.
            let floor = cap.map_or(0, |mse| alloc::visually_lossless(mse * band.visual));
            // The multiplier that takes the band's samples, as the
            // transform left them, to quantised magnitudes with their
            // fraction bits.
            let m = if irreversible {
                let (xh, yh) = band.orient.offsets();
                let scale = band_scale(&regions, band.level, xh == 1, yh == 1);
                let delta = step_size(band.eps, band.mant, band.orient);
                (scale / delta * f64::from(1u32 << frac)) as f32
            } else {
                1.0
            };
            for by in 0..band.bh as usize {
                for bx in 0..band.bw as usize {
                    let x0 = bx << BLOCK_SHIFT;
                    let y0 = by << BLOCK_SHIFT;
                    let cw = (band.width - x0).min(1 << BLOCK_SHIFT);
                    let ch = (band.height - y0).min(1 << BLOCK_SHIFT);
                    self.quantised.resize(cw * ch, 0);
                    let mut or = 0;
                    for y in 0..ch {
                        let src = (band.y0 + y0 + y) * w + band.x0 + x0;
                        let out = &mut self.quantised[y * cw..(y + 1) * cw];
                        or |= if irreversible {
                            let row = &self.planes_f[c][src..src + cw];
                            vector::quantise_f32(self.level, out, row, m)
                        } else {
                            kernels::quantise_i16(out, &self.planes_i[c][src..src + cw])
                        };
                    }
                    let planes = (32 - or.leading_zeros()).saturating_sub(frac);
                    let index = band.blocks as usize + by * band.bw as usize + bx;
                    let data = self.coded.data.len();
                    self.passes.clear();
                    let job = Job {
                        data: &self.quantised,
                        width: cw,
                        height: ch,
                        orient: band.orient,
                        planes,
                        passes: if planes == 0 { 0 } else { 3 * planes - 2 },
                        reversible: !irreversible,
                        frac,
                        stop: if band.orient == Orient::Ll || bound == 0 {
                            0.0
                        } else {
                            slope_of(bound) / 2.0
                        },
                        weight: band.weight,
                        bypass: self.coded.bypass,
                    };
                    self.coder
                        .code(self.level, &job, &mut self.coded.data, &mut self.passes);
                    self.lens.clear();
                    self.lens.extend(self.passes.iter().map(|p| p.len));
                    let lens = self.coded.lens.len() as u32;
                    if self.coded.bypass {
                        self.coded.lens.extend_from_slice(&self.lens);
                    }
                    let hull = self.coded.hull.len() as u32;
                    hull_points(
                        &self.passes,
                        &self.lens,
                        band.weight,
                        !irreversible,
                        floor,
                        &mut self.coded.hull,
                    );
                    self.coded.blocks[index] = Block {
                        planes: planes as u8,
                        data,
                        hull,
                        points: (self.coded.hull.len() as u32 - hull) as u8,
                        lens,
                    };
                    if let Some(budget) = budget {
                        let mut last = 0;
                        for p in &self.coded.hull[hull as usize..] {
                            let bucket = (usize::from(p.slope) * FORECAST_BUCKETS) >> 16;
                            self.forecast[bucket] += u64::from(p.len - last);
                            last = p.len;
                        }
                        since += 1;
                        if since >= 16 {
                            since = 0;
                            bound = bound.max(lower_bound(&self.forecast, budget));
                        }
                    }
                }
            }
        }
    }

    /// The fewest guard bits that give every band enough magnitude
    /// bit-planes for its code-blocks, and each band's Mb. One QCD serves
    /// every component, so a reversible band's exponent is the most
    /// bit-planes its code-blocks have in any component, with one guard
    /// bit.
    fn set_guard_bits(&mut self, irreversible: bool) {
        let coded = &mut self.coded;
        let per_comp = coded.bands.len() / usize::from(coded.comps.max(1));
        let mut most = vec![0u8; per_comp];
        for (i, band) in coded.bands.iter().enumerate() {
            let first = band.blocks as usize;
            let blocks = &coded.blocks[first..first + (band.bw * band.bh) as usize];
            let planes = blocks.iter().map(|b| b.planes).max().unwrap_or(0);
            let m = &mut most[i % per_comp];
            *m = (*m).max(planes);
        }
        let mut guard = 1u8;
        for (i, band) in coded.bands.iter_mut().enumerate() {
            let planes = most[i % per_comp];
            if irreversible {
                guard = guard.max((planes + 1).saturating_sub(band.eps));
            } else {
                band.eps = planes;
            }
        }
        for band in &mut coded.bands {
            band.mb = guard + band.eps - 1;
        }
        coded.guard_bits = guard;
    }
}

fn check(image: &ImageRef<'_>) -> Result<(), Error> {
    if image.width == 0 || image.height == 0 {
        return Err(Error::InvalidRequest("an image of no samples"));
    }
    if image.width > MAX_SIDE || image.height > MAX_SIDE {
        return Err(Error::InvalidRequest(
            "an image more than 32768 samples per side",
        ));
    }
    if image.channels == 0 || image.channels > 16 {
        return Err(Error::InvalidRequest(
            "an image of no or more than 16 channels",
        ));
    }
    let row = image.width as usize * usize::from(image.channels);
    if image.stride < row {
        return Err(Error::InvalidRequest("a stride shorter than a row"));
    }
    let need = image
        .stride
        .checked_mul(image.height as usize - 1)
        .and_then(|n| n.checked_add(row))
        .ok_or(Error::InvalidRequest("a stride past any buffer"))?;
    if image.samples.len() < need {
        return Err(Error::InvalidRequest("a buffer too short for the image"));
    }
    Ok(())
}

/// Resizes `image` to `width` by `height`, as an encode asked to resize it
/// does: colour averaged in linear light, normal maps' vectors
/// renormalised, data averaged as it is. Shrinking averages the pixels each
/// new pixel covers; growing interpolates linearly. Colour is averaged
/// without weighting by alpha, so the colour under transparent pixels
/// bleeds into the visible pixels beside them. Gives packed rows of the
/// image's channels.
///
/// ```
/// let pixels = [0u8, 0, 0, 255, 255, 255];
/// let image = pnj2k::ImageRef::new(&pixels, 2, 1, 6, 3);
/// let half = pnj2k::resize(&image, 1, 1, pnj2k::Content::Colour)?;
/// // Half the light, in sRGB.
/// assert_eq!(half, [188, 188, 188]);
/// # Ok::<(), pnj2k::Error>(())
/// ```
///
/// # Errors
///
/// [`Error::InvalidRequest`] for an image `Encoder::encode` refuses, or a
/// size of no samples or more than 32,768 per side.
pub fn resize(
    image: &ImageRef<'_>,
    width: u32,
    height: u32,
    content: Content,
) -> Result<Vec<u8>, Error> {
    check(image)?;
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(Error::InvalidRequest("a size to resize to out of range"));
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let n = usize::from(image.channels);
    let mut packed = Vec::with_capacity(w * h * n);
    for y in 0..h {
        packed.extend_from_slice(&image.samples[y * image.stride..y * image.stride + w * n]);
    }
    let mut out = Vec::new();
    prepare::resample(
        &packed,
        (image.width, image.height),
        image.channels,
        (width, height),
        content,
        &mut out,
    );
    Ok(out)
}

/// Each level's region, from the image itself: level `j` splits region
/// `j - 1`, leaving its low-pass band as region `j`.
fn regions(w: usize, h: usize, levels: u8) -> Vec<(usize, usize)> {
    let mut regions = vec![(w, h)];
    for _ in 0..levels {
        let &(rw, rh) = regions.last().expect("the image");
        regions.push((rw.div_ceil(2), rh.div_ceil(2)));
    }
    regions
}

/// A band's place in its component's plane after the transform: the
/// corner of the region its level split.
fn band_area(
    regions: &[(usize, usize)],
    level: u8,
    orient: Orient,
) -> (usize, usize, usize, usize) {
    let (rw, rh) = regions[usize::from(level.max(1)) - 1];
    let (lw, lh) = regions[usize::from(level)];
    let (xh, yh) = orient.offsets();
    let (x0, width) = if xh == 1 { (lw, rw - lw) } else { (0, lw) };
    let (y0, height) = if yh == 1 { (lh, rh - lh) } else { (0, lh) };
    (x0, y0, width, height)
}

/// The quantisation step nearest `delta` that QCD can carry for a band of
/// orientation `orient` of an 8-bit component: its exponent, mantissa and
/// value (E.1.1.1).
fn step(delta: f64, orient: Orient) -> (u8, u16, f64) {
    let rb = 8 + gain_bits(orient);
    let mut e = delta.log2().floor() as i32;
    let mut mant = ((delta / f64::from(e).exp2() - 1.0) * 2048.0).round() as i32;
    if mant >= 2048 {
        mant = 0;
        e += 1;
    }
    let eps = (rb - e).clamp(0, 31) as u8;
    (eps, mant as u16, step_size(eps, mant as u16, orient))
}

/// The step a decoder takes from QCD's exponent and mantissa.
fn step_size(eps: u8, mant: u16, orient: Orient) -> f64 {
    let rb = 8 + gain_bits(orient);
    f64::from(rb - i32::from(eps)).exp2() * (1.0 + f64::from(mant) / 2048.0)
}

/// log2 of a band's nominal gain (E.1.1.1): one for each direction it is
/// high-pass in.
fn gain_bits(orient: Orient) -> i32 {
    let (x, y) = orient.offsets();
    (x + y) as i32
}

/// The squared error weight of component `c` from the inverse colour
/// transform: 1 for a component outside it.
fn colour_weight(mct: bool, irreversible: bool, c: usize) -> f64 {
    if !mct || c >= 3 {
        1.0
    } else if irreversible {
        ICT_ENERGY[c]
    } else {
        RCT_ENERGY[c]
    }
}

/// The visual weight of a band of component `c`, an error weight: for
/// [`Weighting::Distance`], Annex J's contrast sensitivity weight squared,
/// from Table J.25 for the colour transform's components and from Table
/// J.24 for a grey image's; for [`Weighting::Chroma`], [`CHROMA_WEIGHTS`]
/// for the chroma components and 1 for luminance; and, in place of either,
/// the chroma weights `EncodeParams::chroma_weights` gives, where it gives
/// them. Data, normal maps, lossless encodes and LL bands are weighted 1,
/// and so is alpha, which is never weighted: a cut-out's edge is seen at
/// every distance.
fn visual_weight(params: &EncodeParams, mct: bool, c: usize, level: u8, orient: Orient) -> f64 {
    // Alpha follows the colour transform's three components, or grey.
    let alpha = if mct { c >= 3 } else { c >= 1 };
    if params.reversible || params.content != Content::Colour || orient == Orient::Ll || alpha {
        return 1.0;
    }
    let chroma = mct && (c == 1 || c == 2);
    if let Some(w) = params.chroma_weights {
        return if chroma {
            w[usize::from(level.clamp(1, 5)) - 1]
        } else {
            1.0
        };
    }
    match params.weighting {
        Weighting::Off => 1.0,
        Weighting::Chroma if chroma => CHROMA_WEIGHTS[usize::from(level.clamp(1, 5)) - 1],
        Weighting::Chroma => 1.0,
        Weighting::Distance(ppd) => {
            let table = if mct {
                &weights::COLOUR[c]
            } else {
                &weights::ONE_COMPONENT
            };
            let a = table.weight(level, orient, f64::from(ppd));
            a * a
        }
    }
}

/// [`Weighting::Chroma`]'s squared error weights for the chroma components'
/// bands, decomposition levels 1 to 5. Measured on a sample of Second Life
/// textures: of the profiles tried, the one whose decodes did best against
/// an OpenJPEG-based viewer's uploads by PSNR, SSIM and SSIMULACRA 2
/// together, at every layer and at full size and three discards. Weighting
/// the finest level alone, by a contrast sensitivity, did worse: the
/// metrics reward luminance's share of every level.
const CHROMA_WEIGHTS: [f64; 5] = [0.15, 0.3, 0.3, 0.3, 0.3];

/// Each layer's size target, cumulative from the codestream's start: 600
/// and 2000 bytes, then four times more up to the rate's share of the raw
/// image, which is the last lossy layer; then, when lossless, one more
/// with no limit (`None`). When the share is under 2000 bytes the lossy
/// layers are 600 bytes and the share, and when it is under 600 the only
/// lossy layer is 600 bytes, above the share. No target is above
/// `u32::MAX`. The raw image is the one handed in, at the size coded: an
/// opaque alpha dropped leaves its share to the colour.
fn targets(img: &prepare::Prepared, params: &EncodeParams) -> Vec<Option<u32>> {
    let raw = u64::from(img.raw_width) * u64::from(img.raw_height) * u64::from(img.raw_channels);
    // A target holds at most u32::MAX bytes.
    let max = (raw as f64 * params.rate).min(f64::from(u32::MAX)) as u64;
    let mut t = vec![FIRST_LAYER];
    let mut b = SECOND_LAYER;
    while b < max {
        t.push(b);
        let next = b.saturating_mul(4);
        if next == b {
            break;
        }
        b = next;
    }
    if t.last().is_some_and(|&l| l < max) {
        t.push(max);
    }
    let mut out: Vec<Option<u32>> = t
        .into_iter()
        .map(|v| Some(u32::try_from(v).unwrap_or(u32::MAX)))
        .collect();
    if params.reversible {
        out.push(None);
    }
    out
}

/// The first two layers' sizes, the previews Second Life's viewers fetch
/// first.
const FIRST_LAYER: u64 = 600;
const SECOND_LAYER: u64 = 2000;

/// The most samples of a lossless normal map that is coded with the RCT
/// both on and off whatever the estimates say: 64x64, one code-block per
/// band, where coding twice costs little and the headers outweigh what the
/// estimate counts.
const RCT_BOTH_SAMPLES: u64 = 64 * 64;

/// How far apart, as a fraction of the smaller, the estimates of a
/// lossless normal map's bits with the RCT on and off must be for the
/// smaller to be coded alone. On a sample of Second Life textures, the
/// estimates chose the larger file only where they lay within 2.3% of each
/// other.
const RCT_MARGIN: f64 = 0.05;

/// An estimate of the bits Tier-1 codes for the planes the 5/3 left, in
/// tenths of a bit: the bits of each nonzero coefficient's magnitude and
/// its sign, and a tenth of a bit for each zero.
fn rct_estimate(planes: &[Vec<i16>]) -> u64 {
    planes
        .iter()
        .flat_map(|p| p.iter())
        .map(|&c| match c.unsigned_abs() {
            0 => 1,
            m => 10 * u64::from(17 - m.leading_zeros()),
        })
        .sum()
}

/// Buckets of the histogram of hull bytes by slope.
const FORECAST_BUCKETS: usize = 1 << 12;

/// The smallest last layer whose budget bounds which passes are coded.
const MIN_SKIP_BUDGET: u32 = 1 << 16;

/// A lower bound on the last layer's threshold, from the bytes of the hull
/// segments coded so far by slope: the lowest slope of the highest bucket
/// whose bytes, with those of the buckets above it, exceed `budget`. Any
/// threshold below it takes every one of those segments and overfills the
/// layer; headers only add to a layer's size and more blocks only add
/// segments, so the last layer's threshold is never below it. 0 while the
/// segments coded so far fit.
fn lower_bound(forecast: &[u64], budget: u32) -> u16 {
    let mut total = 0u64;
    for (bucket, &bytes) in forecast.iter().enumerate().rev() {
        total += bytes;
        if total > u64::from(budget) {
            // The bucket's own lowest slope: its segments lie at or above
            // it, the threshold may lie anywhere within it.
            return (bucket << 16 >> FORECAST_BUCKETS.trailing_zeros()) as u16;
        }
    }
    0
}

/// The slope a 16-bit log stands for.
fn slope_of(log: u16) -> f64 {
    ((f64::from(log) - 32768.0) / 256.0).exp2()
}

/// A slope in squared error per byte as a 16-bit log: 256 steps per
/// octave, 32768 at one, 65535 for passes that remove error in no bytes,
/// and 1 for a slope of zero or less.
pub(crate) fn log_slope(slope: f64) -> u16 {
    if slope.is_infinite() {
        u16::MAX
    } else if slope <= 0.0 {
        1
    } else {
        (slope.log2() * 256.0 + 32768.0).round().clamp(1.0, 65534.0) as u16
    }
}

/// A code-block's hull (Taubman and Marcellin, section 8.2), from the
/// passes coded, their lengths and the distortion each removes, weighted:
/// the points whose slopes fall strictly and stay above `floor`, appended
/// to `out`. A reversible block's last pass always ends a point, so that a
/// threshold of zero takes every pass: where the passes after the last
/// point remove no error and add no bytes, the last point takes them;
/// where they add bytes, they are a point of their own at the lowest
/// slope.
fn hull_points(
    passes: &[PassOut],
    lens: &[u32],
    weight: f64,
    reversible: bool,
    floor: u16,
    out: &mut Vec<Point>,
) {
    let start = out.len();
    // (passes, bytes, distortion removed) of the points so far, the origin
    // first.
    let mut pts: Vec<(u8, u32, f64)> = vec![(0, 0, 0.0)];
    // Only error removed in no bytes is infinitely steep; no error removed
    // in no bytes is flat.
    let slope = |a: (u8, u32, f64), b: (u8, u32, f64)| {
        let gain = b.2 - a.2;
        if b.1 != a.1 {
            gain / f64::from(b.1 - a.1)
        } else if gain > 0.0 {
            f64::INFINITY
        } else {
            0.0
        }
    };
    let mut d = 0.0;
    for (k, (p, &len)) in passes.iter().zip(lens).enumerate() {
        d += p.gain * weight;
        let new = (k as u8 + 1, len, d);
        if d <= pts.last().expect("the origin").2 {
            continue;
        }
        while pts.len() >= 2 {
            let (a, b) = (pts[pts.len() - 2], pts[pts.len() - 1]);
            if slope(b, new) >= slope(a, b) {
                pts.pop();
            } else {
                break;
            }
        }
        pts.push(new);
    }
    let total = passes.len() as u8;
    if reversible && total > 0 && pts.last().is_some_and(|p| p.0 != total) {
        let len = lens.last().copied().unwrap_or(0);
        let kept = pts.len();
        match pts.last_mut() {
            Some(last) if kept > 1 && last.1 == len => last.0 = total,
            _ => pts.push((total, len, d)),
        }
    }
    // Slopes as 16-bit logs; a point whose log does not fall below the
    // last kept one's replaces it.
    for i in 1..pts.len() {
        let s = log_slope(slope(pts[i - 1], pts[i]));
        if s <= floor {
            break;
        }
        while out.len() > start && out.last().is_some_and(|q: &Point| q.slope <= s) {
            out.pop();
        }
        out.push(Point {
            passes: pts[i].0,
            len: pts[i].1,
            slope: s,
        });
    }
}

#[cfg(test)]
mod tests;
