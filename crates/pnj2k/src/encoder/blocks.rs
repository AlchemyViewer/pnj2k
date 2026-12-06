//! A tile's code-blocks, quantised and coded: on the caller's thread, or
//! spread over an executor's, to the same bytes either way.
//!
//! One thread takes the blocks in the order of [`Sweep::lanes`], and what
//! it has coded so far decides how the next is coded: the bound on the
//! last layer's threshold rises with the hulls of the blocks before
//! ([`Sink::Code`]), and every block's codeword, hull and lengths follow
//! the last block's in the tile's lists. So the work is in two halves. To
//! *stage* a block is to quantise and code it into a worker's own buffers
//! ([`Run`]), which needs nothing of the blocks before it but the bound.
//! To *commit* it is to append what was staged to the tile's lists and
//! count its hull towards the bound, which is done for every block in
//! that one order, whoever staged it and when.
//!
//! A worker stages a block with the bound as it stands, which may be
//! below the one the block is due: the blocks before it may not be
//! committed yet. The coders say how high the bound could have been for
//! the block to come out the same ([`Record::least`]), so a block is
//! staged again only where the bound it was due would have stopped its
//! coding sooner; one staged with the bound it was due is never staged
//! again. The bound moves once in sixteen blocks, and seldom by enough to
//! matter to a block: of the blocks of 45 images under Second Life's
//! preset, one in a thousand or fewer was staged again, and a quarter of
//! them in the image with most, on sixteen threads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use fearless_simd::Level;

use super::block::{self, Coder, Job, PassOut};
use super::plan::Plan;
use super::samples::Planes;
use super::{
    Band, Block, FORECAST_BUCKETS, Point, TileCoded, ht, hull_points, kernels, lower_bound,
    slope_of, window,
};
use crate::codestream::{Rect, block_style};
use crate::executor::Executor;
use crate::tile::Orient;
use crate::{Error, tier1};

/// The blocks between two raisings of the bound on the last layer's
/// threshold.
const BOUND_EVERY: u32 = 16;

/// The most blocks a worker stages before it hands them over: each
/// handing over takes the tile's lock, and a worker that staged many
/// blocks ahead of the bound has more to stage again where the bound
/// rises.
const MOST_AT_ONCE: usize = 8;

/// The runs of blocks each thread has to hand over in a tile, at the
/// least, where its blocks allow: fewer, and the threads that finish
/// first have nothing left to take from the last.
const RUNS_PER_THREAD: usize = 8;

/// The samples of code-blocks a thread is given a job for, at the least:
/// a tile of fewer for each thread is coded on fewer threads, and one of
/// fewer than twice this on the caller's alone, which is a colour image of
/// about a hundred samples a side.
///
/// Starting a thread costs some twenty microseconds, the coding of 3,000
/// samples or so, and a job's first blocks find its buffers cold. On
/// images of 64 to 192 samples a side, a job for every 16,384 samples was
/// never slower than the caller's thread alone, on threads started for
/// the encode or kept in a pool; a job for every 4,096 was slower for the
/// images with least to code, and for every 32,768 left a third of the
/// time of a 128 by 128 image on the table.
pub(super) const SAMPLES_PER_JOB: u64 = 1 << 14;

/// What a sweep over a tile's blocks does with each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// Quantises it and counts its bit-planes.
    Count,
    /// Estimates its HT sets from its magnitudes ([`ht::sketch`]).
    Sketch,
    /// Codes it.
    Code,
}

/// A band of the tile being swept, with what its code-blocks share.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lane {
    pub(super) band: Band,
    /// Where its first block comes in the sweep.
    pub(super) first: usize,
    pub(super) irreversible: bool,
    /// The fraction bits its magnitudes carry.
    pub(super) frac: u32,
    /// The least slope a point of its blocks' hulls has, under a quality
    /// cap; 0 for none.
    pub(super) floor: u16,
    /// What takes its samples to magnitudes ([`super::band_multiplier`]).
    pub(super) m64: f64,
}

/// One sweep over a tile's code-blocks: what every block of it is staged
/// from, none of which changes while it runs.
#[derive(Debug)]
pub(super) struct Sweep<'a> {
    pub(super) level: Level,
    pub(super) mode: Mode,
    pub(super) plan: &'a Plan,
    pub(super) planes: &'a Planes,
    /// The tile-components' areas.
    pub(super) rects: &'a [Rect],
    pub(super) tile: &'a TileCoded,
    /// The tile's bands that have blocks, in the order they are coded.
    pub(super) lanes: &'a [Lane],
    /// The blocks of all of them.
    pub(super) blocks: usize,
    /// Each component's region of interest shift, and the tile's masks.
    pub(super) roi: &'a [u8],
    pub(super) roi_masks: &'a [Vec<bool>],
    /// Whether some component's magnitudes are quantised wide: a deep one's,
    /// or one's under a region of interest's shift.
    pub(super) wide: bool,
    /// Whether a layer has a PSNR target, so that each block's error
    /// before any pass is wanted.
    pub(super) psnr: bool,
    pub(super) keeps_all: bool,
    pub(super) keeps_last: bool,
    pub(super) layers: u16,
    /// What the encode's `Skip` says of the tile, but for the bound.
    pub(super) near: u16,
    pub(super) sets: bool,
    pub(super) fits: bool,
    pub(super) trust: bool,
    /// Whether a sweep before this one estimated every block's HT sets,
    /// into `sketches`, block `p`'s from `sketch_at[p]` to
    /// `sketch_at[p + 1]`.
    pub(super) estimated: bool,
    pub(super) sketches: &'a [(u8, u16)],
    pub(super) sketch_at: &'a [u32],
}

/// Where a sweep's blocks go once staged, in the sweep's order.
#[derive(Debug)]
pub(super) enum Sink<'a> {
    /// Each block's bit-planes, into the encode's blocks.
    Count(&'a mut [Block]),
    /// Each block's estimated hull: its bytes by slope, and its points'
    /// passes and slopes after the last block's.
    Sketch {
        estimate: &'a mut [u64],
        sketches: &'a mut Vec<(u8, u16)>,
        sketch_at: &'a mut Vec<u32>,
    },
    /// Each block's codeword, hull and lengths after the last block's,
    /// and, where the last layer's `budget` bounds its threshold, the
    /// hull's bytes by slope into `forecast`, from which `bound` is raised
    /// every [`BOUND_EVERY`] blocks; `since` counts those since.
    Code {
        blocks: &'a mut [Block],
        data: &'a mut Vec<u8>,
        hull: &'a mut Vec<Point>,
        lens: &'a mut Vec<u32>,
        forecast: &'a mut [u64],
        budget: Option<u64>,
        bound: u16,
        since: u32,
    },
}

impl Sink<'_> {
    /// The bound on the last layer's threshold as the blocks committed so
    /// far leave it, and the blocks since it was last raised; neither
    /// where the sweep codes nothing.
    pub(super) fn bound(&self) -> (u16, u32) {
        match self {
            Sink::Code { bound, since, .. } => (*bound, *since),
            _ => (0, 0),
        }
    }

    /// How many blocks more are committed before the bound may rise: the
    /// blocks staged with the bound as it stands that are staged with the
    /// one they are due. Every block, where no bound rises.
    fn settled(&self) -> usize {
        match self {
            Sink::Code {
                budget: Some(_),
                since,
                ..
            } => BOUND_EVERY.saturating_sub(*since) as usize,
            _ => usize::MAX,
        }
    }

    /// Commits record `i` of `run`: the next block of the sweep. Says
    /// whether the bound was raised after it, or would have been had the
    /// hulls so far asked for more.
    fn commit(&mut self, run: &Run, i: usize) -> bool {
        let r = &run.records[i];
        let points = &run.hull[r.hull..r.hull + usize::from(r.points)];
        match self {
            Sink::Count(blocks) => {
                let b = &mut blocks[r.index as usize];
                b.planes = r.planes;
                b.depth = r.depth;
                false
            }
            Sink::Sketch {
                estimate,
                sketches,
                sketch_at,
            } => {
                tally(estimate, points);
                sketch_at.push(sketches.len() as u32);
                sketches.extend(points.iter().map(|p| (p.passes, p.slope)));
                false
            }
            Sink::Code {
                blocks,
                data,
                hull,
                lens,
                forecast,
                budget,
                bound,
                since,
            } => {
                blocks[r.index as usize] = Block {
                    planes: r.planes,
                    depth: r.depth,
                    data: data.len(),
                    hull: hull.len() as u32,
                    points: r.points,
                    all: r.all,
                    initial: r.initial,
                    lens: lens.len() as u32,
                };
                data.extend_from_slice(&run.data[r.data..r.data + r.len]);
                hull.extend_from_slice(points);
                lens.extend_from_slice(&run.lens[r.lens..r.lens + r.lens_len]);
                let Some(budget) = *budget else {
                    return false;
                };
                tally(forecast, points);
                *since += 1;
                if *since < BOUND_EVERY {
                    return false;
                }
                *since = 0;
                *bound = (*bound).max(lower_bound(forecast, budget));
                true
            }
        }
    }
}

/// Adds the bytes of each segment of a hull, `points`, to the bucket of
/// its slope.
fn tally(buckets: &mut [u64], points: &[Point]) {
    let mut last = 0;
    for p in points {
        let bucket = (usize::from(p.slope) * FORECAST_BUCKETS) >> 16;
        buckets[bucket] += u64::from(p.len - last);
        last = p.len;
    }
}

/// Where a block's coding may stop ([`Job::stop`]), for one of the LL band
/// where `ll`, under the bound on the last layer's threshold `bound` and
/// the threshold expected, `near`, 0 for either where there is none: an
/// octave below the bound, or two below where the threshold is only
/// expected. No higher for a lower bound.
fn stop(ll: bool, bound: u16, near: u16) -> f64 {
    match (ll, bound, near) {
        (true, ..) | (_, 0, 0) => 0.0,
        (_, bound, 0) => slope_of(bound) / 2.0,
        (_, 0, near) => slope_of(near) / 4.0,
        (_, bound, near) => (slope_of(bound) / 2.0).max(slope_of(near) / 4.0),
    }
}

/// A block as a worker staged it: where what it made lies in the worker's
/// [`Run`].
#[derive(Clone, Copy, Debug)]
struct Record {
    /// Its place in the sweep, and its index among the encode's blocks.
    position: u32,
    index: u32,
    planes: u8,
    depth: u8,
    /// Whether its band is the LL band, whose blocks code every pass.
    ll: bool,
    /// The points of its hull, or of its estimated hull, from `hull`.
    points: u8,
    hull: usize,
    /// The passes a layer of every pass sends ([`Block::all`]).
    all: u8,
    /// Its codeword.
    data: usize,
    len: usize,
    /// The lengths of its passes or the values of its HT sets.
    lens: usize,
    lens_len: usize,
    initial: f32,
    /// The highest [`Job::stop`] that codes it as it was coded
    /// ([`Coder::code`]).
    least: f64,
}

/// Blocks staged, one after another: a worker's until it hands them over.
#[derive(Debug, Default)]
struct Run {
    records: Vec<Record>,
    data: Vec<u8>,
    hull: Vec<Point>,
    lens: Vec<u32>,
    /// Its records that wait to be committed.
    waiting: u32,
}

impl Run {
    fn clear(&mut self) {
        self.records.clear();
        self.data.clear();
        self.hull.clear();
        self.lens.clear();
        self.waiting = 0;
    }
}

/// What one thread stages blocks with, kept between tiles and images.
#[derive(Debug, Default)]
pub(super) struct Worker {
    coder: Coder,
    ht: ht::Coder,
    quantised: Vec<u32>,
    /// A deep code-block's magnitudes, the sign in bit 63.
    pub(super) wide: Vec<u64>,
    passes: Vec<PassOut>,
    lens: Vec<u32>,
    /// The hull of a block's estimated HT sets.
    sketched: Vec<Point>,
    run: Run,
}

impl Worker {
    /// Makes room for the magnitudes of a block of `samples` samples, the
    /// largest of a tile, in 32 bits and, where `wide`, in 64 as well
    /// ([`magnitudes`] is the bytes): [`Error::OutOfMemory`] where the
    /// system refuses it.
    fn ready(&mut self, samples: usize, wide: bool) -> Result<(), Error> {
        let more = samples.saturating_sub(self.quantised.len());
        self.quantised.try_reserve_exact(more)?;
        if wide {
            let more = samples.saturating_sub(self.wide.len());
            self.wide.try_reserve_exact(more)?;
        }
        Ok(())
    }

    /// The bytes of magnitudes it has room for, for the tests.
    #[cfg(test)]
    fn held(&self) -> u64 {
        (self.quantised.capacity() * size_of::<u32>() + self.wide.capacity() * size_of::<u64>())
            as u64
    }
}

/// The bytes of magnitudes a thread reserves to stage blocks of up to
/// `largest` samples ([`Worker::ready`]): what an encode counts for each
/// thread past the first that codes blocks.
pub(super) fn magnitudes(largest: usize, wide: bool) -> u64 {
    let each = size_of::<u32>() + if wide { size_of::<u64>() } else { 0 };
    (largest as u64).saturating_mul(each as u64)
}

/// The code-blocks of `tile`: how many, their samples together, and the
/// samples of the largest.
pub(super) fn work(tile: &TileCoded) -> (usize, u64, usize) {
    let blocks = &tile.layout.blocks;
    let (samples, largest) = blocks
        .iter()
        .map(|b| b.rect.area())
        .fold((0, 0), |(all, most), area| {
            (all + area, most.max(area as usize))
        });
    (blocks.len(), samples, largest)
}

impl Sweep<'_> {
    /// The lane the sweep's block `p` is in, and the block's index among
    /// the encode's.
    fn place(&self, p: usize) -> (&Lane, usize) {
        let l = self.lanes.partition_point(|l| l.first <= p) - 1;
        let lane = &self.lanes[l];
        (lane, lane.band.blocks as usize + (p - lane.first))
    }

    /// Stages block `p` onto `w`'s run: quantises it, and as the sweep's
    /// mode says counts its bit-planes, estimates its HT sets or codes it,
    /// under the bound on the last layer's threshold `bound`.
    fn stage(&self, w: &mut Worker, p: usize, bound: u16) -> Result<(), Error> {
        let (lane, index) = self.place(p);
        let band = &lane.band;
        let c = usize::from(band.comp);
        let comp = &self.plan.comps[c];
        let (irreversible, frac) = (lane.irreversible, lane.frac);
        let width = self.rects[c].width() as usize;
        let rect = self.tile.layout.blocks[index - self.tile.blocks].rect;
        let x0 = band.px + (rect.x0 - band.rect.x0) as usize;
        let y0 = band.py + (rect.y0 - band.rect.y0) as usize;
        let (cw, ch) = (rect.width() as usize, rect.height() as usize);
        // Magnitudes in 32 bits where they fit, the sign in bit 31; where a
        // deep component's may not, or one reached the sign bit, in 64.
        let shift = u32::from(self.roi[c]);
        let mut wide = comp.kind.wide() || shift > 0;
        let mut planes = 0;
        let mut depth = 0;
        if !wide {
            w.quantised.resize(cw * ch, 0);
            let m = lane.m64 as f32;
            let src = y0 * width + x0;
            let out = &mut w.quantised[..cw * ch];
            let or = self
                .planes
                .quantise(self.level, comp.kind, c, src, width, cw, out, m);
            wide = or & block::NEG != 0;
            planes = (32 - or.leading_zeros()).saturating_sub(frac);
            depth = planes;
        }
        if wide {
            w.wide.resize(cw * ch, 0);
            let mut or = 0;
            for y in 0..ch {
                let src = (y0 + y) * width + x0;
                let out = &mut w.wide[y * cw..(y + 1) * cw];
                or |= self.planes.quantise_wide(comp.kind, c, src, out, lane.m64);
            }
            if or & kernels::NEG_64 != 0 {
                return Err(Error::InvalidParameter(format!(
                    "component {c}'s coefficients past 63 bits at its quantisation step"
                )));
            }
            planes = (64 - or.leading_zeros()).saturating_sub(frac);
            depth = planes;
            if shift > 0 {
                // The region's coefficients' bit-planes shifted above every
                // other's, their fraction bits left below plane 0, so that
                // one less than a step stays insignificant rather than
                // passing for background.
                let mask = &self.roi_masks[c];
                let fraction = (1u64 << frac) - 1;
                let mut or = 0;
                for y in 0..ch {
                    let at = (y0 + y) * width + x0;
                    for (v, &inside) in w.wide[y * cw..(y + 1) * cw]
                        .iter_mut()
                        .zip(&mask[at..at + cw])
                    {
                        let mag = *v & !kernels::NEG_64;
                        if inside && mag >> frac != 0 {
                            // Shifted, they fit 63 bits with their fraction,
                            // and the bit-planes coded the 62 a decoder
                            // holds (MAX_PLANES).
                            let bits = 64 - mag.leading_zeros() + shift;
                            if bits > 63 || bits - frac > tier1::MAX_PLANES {
                                return Err(Error::InvalidParameter(format!(
                                    "component {c}'s region of interest shift of {shift}: its \
                                     coefficients pass 62 bit-planes"
                                )));
                            }
                            let shifted = (mag >> frac) << shift << frac | mag & fraction;
                            *v = *v & kernels::NEG_64 | shifted;
                        }
                        or |= *v & !kernels::NEG_64;
                    }
                }
                planes = (64 - or.leading_zeros()).saturating_sub(frac);
            }
        }
        let ll = band.orient == Orient::Ll;
        let Worker {
            coder,
            ht: ht_coder,
            quantised,
            wide: magnitudes,
            passes,
            lens,
            sketched,
            run,
        } = w;
        let mut record = Record {
            position: p as u32,
            index: index as u32,
            planes: planes as u8,
            depth: depth as u8,
            ll,
            points: 0,
            hull: run.hull.len(),
            all: 0,
            data: run.data.len(),
            len: 0,
            lens: run.lens.len(),
            lens_len: 0,
            initial: 0.0,
            least: f64::INFINITY,
        };
        run.records.try_reserve(1)?;
        if self.mode == Mode::Count {
            run.records.push(record);
            return Ok(());
        }
        passes.clear();
        // Each pass's length is kept where passes end codeword segments of
        // their own.
        let segments = band.style & (block_style::BYPASS | block_style::TERMALL) != 0;
        let ht = band.style & block_style::HT != 0;
        let stop = stop(ll, bound, self.near);
        // The job over 32-bit or 64-bit magnitudes alike.
        macro_rules! job {
            ($data:expr) => {
                Job {
                    data: $data,
                    width: cw,
                    height: ch,
                    orient: band.orient,
                    planes,
                    passes: if planes == 0 { 0 } else { 3 * planes - 2 },
                    reversible: !irreversible,
                    frac,
                    stop,
                    weight: band.weight,
                    style: band.style,
                }
            };
        }
        let floor = lane.floor;
        // Under a quality cap, a size expected to take every pass takes
        // each block's to where the cap ends them: the last set of its
        // estimate, whose points end there.
        let capped = ht && !ll && self.fits && floor > 0;
        // The block's HT sets as its magnitudes alone tell them.
        let near = ht && !ll && self.near > 0 && self.sets || capped;
        let sketch = ht && (self.mode == Mode::Sketch || near && !self.estimated);
        if sketch {
            if wide {
                ht::sketch(self.level, &job!(&**magnitudes), passes);
            } else {
                ht::sketch(self.level, &job!(&**quantised), passes);
            }
            lens.clear();
            lens.extend(passes.iter().map(|p| p.len));
            sketched.clear();
            hull_points(
                passes,
                lens,
                (band.weight, band.plain),
                !irreversible,
                floor,
                sketched,
            );
            passes.clear();
        }
        if self.mode == Mode::Sketch {
            run.hull.extend_from_slice(sketched);
            record.points = sketched.len() as u8;
            sketched.clear();
            run.records.push(record);
            return Ok(());
        }
        // The sets to code: the one the block's estimate chooses at the
        // threshold expected, or those it puts near it.
        let trust = self.trust || capped;
        // No point of a block lies below the cap's floor, and one that an
        // estimate puts just above may.
        let threshold = if trust {
            self.near.max(floor)
        } else {
            self.near
        };
        let sets = match near {
            false => Some(ht::Sets::EVERY),
            true if self.estimated => {
                let at = self.sketch_at[p] as usize;
                let end = self.sketch_at[p + 1] as usize;
                let points = self.sketches[at..end].iter().copied();
                window(points, threshold, trust)
            }
            true => {
                let points = sketched.iter().map(|p| (p.passes, p.slope));
                window(points, threshold, trust)
            }
        };
        let out = &mut run.data;
        record.least = if let Some(within) = sets
            && ht
        {
            // Where every pass is kept, the block is coded as the one HT set
            // that is written: a reversible block's last, an irreversible
            // one's where its error is least (`ht::Coder::code`). An HT
            // block keeps each set's place and lengths where another keeps
            // its passes' lengths.
            let whole = (self.keeps_all || self.keeps_last || self.fits) && floor == 0;
            let layered = self.layers > 1;
            let sets = &mut run.lens;
            if wide {
                let job = job!(&**magnitudes);
                ht_coder.code(&job, whole, within, layered, out, passes, sets)
            } else {
                let job = job!(&**quantised);
                ht_coder.code(&job, whole, within, layered, out, passes, sets)
            }
        } else if ht {
            // No set of it is near the threshold: no layer is expected to
            // take the block.
            f64::INFINITY
        } else if wide {
            coder.code(self.level, &job!(&**magnitudes), out, passes)
        } else {
            coder.code(self.level, &job!(&**quantised), out, passes)
        };
        lens.clear();
        lens.extend(passes.iter().map(|p| p.len));
        if segments && !ht {
            run.lens.extend_from_slice(lens);
        }
        hull_points(
            passes,
            lens,
            (band.weight, band.plain),
            !irreversible,
            floor,
            &mut run.hull,
        );
        // A layer of every pass sends a reversible block's every pass, and
        // an irreversible one's to the last that removes error, or that
        // the quality cap leaves: its hull's last point.
        record.all = if irreversible {
            run.hull[record.hull..].last().map_or(0, |p| p.passes)
        } else {
            passes.len() as u8
        };
        if self.psnr {
            // Each coefficient at the middle of what its fraction bits
            // leave, in steps.
            let half = if irreversible { 0.5 } else { 0.0 };
            let unit = f64::from(frac).exp2();
            let sq = |m: f64| {
                if m == 0.0 {
                    0.0
                } else {
                    ((m + half) / unit).powi(2)
                }
            };
            let sum: f64 = if wide {
                magnitudes
                    .iter()
                    .map(|&v| sq((v & !kernels::NEG_64) as f64))
                    .sum()
            } else {
                quantised
                    .iter()
                    .map(|&v| sq(f64::from(v & !block::NEG)))
                    .sum()
            };
            record.initial = (sum * band.plain) as f32;
        }
        record.points = (run.hull.len() - record.hull) as u8;
        record.len = run.data.len() - record.data;
        record.lens_len = run.lens.len() - record.lens;
        run.records.push(record);
        Ok(())
    }
}

/// The threads' workers, and what a tile spread over them is committed
/// through, kept between tiles and images.
#[derive(Debug)]
pub(super) struct Crew {
    /// The first is the caller's.
    workers: Vec<Mutex<Worker>>,
    /// A [`Line`]'s lists, empty between sweeps.
    held: Vec<Run>,
    free: Vec<u32>,
    window: VecDeque<Option<(u32, u32)>>,
    again: Vec<u32>,
    /// A block whose staging is to fail, for the tests: its place in a
    /// sweep.
    #[cfg(test)]
    pub(super) fail_at: Option<usize>,
    /// Whether, for the tests, a sweep is spread over every thread its
    /// executor has, however few its samples.
    #[cfg(test)]
    pub(super) every: bool,
    /// Whether, for the tests, a job stages every block it is the first to
    /// take under the bound the sweep began with, as though no block
    /// before it were yet committed: each that the bound it is due would
    /// have stopped sooner is then staged again.
    #[cfg(test)]
    pub(super) stale: bool,
    /// Whether, for the tests, the first run a job hands over that does
    /// not begin the sweep is refused the room for it, as the system may
    /// refuse it, and the job that took the sweep's first block hands its
    /// own over only after that.
    #[cfg(test)]
    pub(super) refuse: bool,
    /// How many blocks the sweeps staged again, for the tests.
    #[cfg(test)]
    pub(super) staged_again: usize,
}

impl Default for Crew {
    fn default() -> Self {
        Self {
            workers: vec![Mutex::default()],
            held: Vec::new(),
            free: Vec::new(),
            window: VecDeque::new(),
            again: Vec::new(),
            #[cfg(test)]
            fail_at: None,
            #[cfg(test)]
            every: false,
            #[cfg(test)]
            stale: false,
            #[cfg(test)]
            refuse: false,
            #[cfg(test)]
            staged_again: 0,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Crew {
    /// Counts the blocks a sweep staged again, for the tests.
    #[cfg(test)]
    fn count_again(&mut self, blocks: usize) {
        self.staged_again += blocks;
    }

    /// The caller's worker.
    pub(super) fn first(&mut self) -> &mut Worker {
        self.workers[0]
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `sweep`, committing its blocks to `sink` in their order: on
    /// the caller's thread, or spread over `executor`'s where it has more
    /// and the tile's blocks are worth them. The sink is left the same
    /// either way.
    ///
    /// # Errors
    ///
    /// The error of the first block, in the sweep's order, that fails:
    /// [`Error::InvalidParameter`] for coefficients too deep to code.
    /// [`Error::OutOfMemory`] where the system refuses a worker its
    /// buffers. [`Error::InvalidRequest`] for an executor that returns
    /// with a job not run to its end.
    pub(super) fn run(
        &mut self,
        sweep: &Sweep<'_>,
        sink: &mut Sink<'_>,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        // The tile's blocks are the sweep's: every band's, in the sweep's
        // order.
        let (blocks, samples, largest) = work(sweep.tile);
        debug_assert_eq!(blocks, sweep.blocks, "a sweep of every block of its tile");
        let jobs = self.jobs(blocks, samples, executor);
        if jobs < 2 {
            #[cfg(test)]
            let fail_at = self.fail_at;
            let w = self.first();
            w.ready(largest, sweep.wide)?;
            for p in 0..sweep.blocks {
                #[cfg(test)]
                if fail_at == Some(p) {
                    return Err(Error::OutOfMemory);
                }
                let (bound, _) = sink.bound();
                w.run.clear();
                sweep.stage(w, p, bound)?;
                sink.commit(&w.run, 0);
            }
            w.run.clear();
            return Ok(());
        }
        let executor = executor.expect("more jobs than one only on an executor");
        if self.workers.len() < jobs {
            self.workers.try_reserve_exact(jobs - self.workers.len())?;
            self.workers.resize_with(jobs, Mutex::default);
        }
        let per_job = sweep.blocks / (jobs * RUNS_PER_THREAD);
        let (bound, _) = sink.bound();
        let line = Mutex::new(Line {
            sink,
            done: 0,
            window: std::mem::take(&mut self.window),
            held: std::mem::take(&mut self.held),
            free: std::mem::take(&mut self.free),
            again: std::mem::take(&mut self.again),
            failed: None,
        });
        let shared = Shared {
            sweep,
            line,
            next: AtomicUsize::new(0),
            halt: AtomicUsize::new(usize::MAX),
            again: AtomicUsize::new(0),
            bound: AtomicU16::new(bound),
            at_once: per_job.clamp(1, MOST_AT_ONCE),
            largest,
            wide: sweep.wide,
            #[cfg(test)]
            fail_at: self.fail_at,
            #[cfg(test)]
            stale: self.stale.then_some(bound),
            #[cfg(test)]
            refuse: self.refuse,
            #[cfg(test)]
            refused: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            staged_again: AtomicUsize::new(0),
        };
        let workers = &self.workers;
        executor.run(jobs, &|i| {
            // A job the executor runs twice, or one past those asked for,
            // finds its worker taken or none: the blocks are the others'.
            if let Some(Ok(mut w)) = workers.get(i).map(Mutex::try_lock) {
                shared.work(&mut w);
            }
        });
        let Line {
            done,
            mut window,
            mut held,
            mut free,
            mut again,
            failed,
            ..
        } = shared
            .line
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        let staged_again = shared.staged_again.into_inner();
        // The lists go back empty, and with no more runs than the workers
        // hand over at once: a tile whose first blocks were long in coding
        // may have held most of the rest.
        window.clear();
        again.clear();
        held.truncate(2 * jobs);
        held.iter_mut().for_each(Run::clear);
        free.clear();
        free.extend(0..held.len() as u32);
        (self.window, self.held, self.free, self.again) = (window, held, free, again);
        for w in &mut self.workers {
            w.get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .run
                .clear();
        }
        #[cfg(test)]
        self.count_again(staged_again);
        if let Some((_, e)) = failed {
            return Err(e);
        }
        if done != sweep.blocks {
            return Err(Error::InvalidRequest(
                "the executor did not run the encode's jobs to their end",
            ));
        }
        Ok(())
    }

    /// The jobs a sweep of `blocks` blocks, of `samples` samples together,
    /// is spread over: one for each of the executor's threads that has
    /// [`SAMPLES_PER_JOB`] samples to stage, and no more than it has
    /// blocks. One, the caller's thread with no job made, with no
    /// executor. Each has a worker of its own.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "the tests set, on it, a switch that changes the answer"
        )
    )]
    pub(super) fn jobs(
        &self,
        blocks: usize,
        samples: u64,
        executor: Option<&dyn Executor>,
    ) -> usize {
        let Some(executor) = executor else {
            return 1;
        };
        let worth = usize::try_from(samples / SAMPLES_PER_JOB).unwrap_or(usize::MAX);
        #[cfg(test)]
        let worth = if self.every { usize::MAX } else { worth };
        executor.threads().min(worth).min(blocks).max(1)
    }

    /// The bytes of magnitudes each worker has room for, for the tests.
    #[cfg(test)]
    pub(super) fn held(&mut self) -> Vec<u64> {
        self.workers
            .iter_mut()
            .map(|w| w.get_mut().unwrap_or_else(PoisonError::into_inner).held())
            .collect()
    }
}

/// What the jobs of a sweep share.
struct Shared<'a, 'b> {
    sweep: &'a Sweep<'a>,
    line: Mutex<Line<'a, 'b>>,
    /// The first block of the sweep that no job has taken.
    next: AtomicUsize,
    /// The first block that failed, past which none is staged.
    halt: AtomicUsize,
    /// How many blocks wait in the line to be staged again.
    again: AtomicUsize,
    /// The bound on the last layer's threshold as the blocks committed
    /// leave it.
    bound: AtomicU16,
    /// The blocks a job takes at once.
    at_once: usize,
    /// The samples of the sweep's largest block, and whether some are
    /// quantised wide.
    largest: usize,
    wide: bool,
    #[cfg(test)]
    fail_at: Option<usize>,
    /// The bound the sweep began with, where the blocks are staged under
    /// it ([`Crew::stale`]).
    #[cfg(test)]
    stale: Option<u16>,
    /// Whether a run is to be refused the room to be handed over
    /// ([`Crew::refuse`]), and whether one was.
    #[cfg(test)]
    refuse: bool,
    #[cfg(test)]
    refused: std::sync::atomic::AtomicBool,
    /// How many blocks were staged again.
    #[cfg(test)]
    staged_again: AtomicUsize,
}

/// The blocks of a sweep on their way from the jobs that stage them to the
/// sink, which takes them in the sweep's order.
struct Line<'a, 'b> {
    sink: &'a mut Sink<'b>,
    /// The blocks committed: the place of the next.
    done: usize,
    /// For each block from `done` on, the run in `held` and the record of
    /// it that hold the block, where it is staged and waits for those
    /// before it.
    window: VecDeque<Option<(u32, u32)>>,
    /// Runs handed over, and those of them with no record waiting, which
    /// take the next.
    held: Vec<Run>,
    free: Vec<u32>,
    /// Blocks to stage again: each was staged before the bound it was due
    /// was known, and the bound would have stopped its coding sooner.
    again: Vec<u32>,
    /// The first block that failed, and its error.
    failed: Option<(usize, Error)>,
}

impl Shared<'_, '_> {
    /// One job: stages blocks and hands them over until the sweep has
    /// none left to take. It waits for nothing, so the jobs may run at
    /// once, in turn or in any order, and any one of them alone commits
    /// the whole sweep.
    fn work(&self, w: &mut Worker) {
        if let Err(e) = w.ready(self.largest, self.wide) {
            self.fail(0, e);
            return;
        }
        let blocks = self.sweep.blocks;
        loop {
            // A block to stage again comes first: the blocks after it wait
            // for it.
            let again = self.take_again();
            let (from, to) = if let Some(p) = again {
                (p, p + 1)
            } else {
                let from = self.next.fetch_add(self.at_once, Ordering::Relaxed);
                if from >= blocks {
                    break;
                }
                (from, (from + self.at_once).min(blocks))
            };
            w.run.clear();
            for p in from..to {
                if p >= self.halt.load(Ordering::Relaxed) {
                    return;
                }
                #[cfg(test)]
                if self.fail_at == Some(p) {
                    self.fail(p, Error::OutOfMemory);
                    return;
                }
                let bound = self.bound.load(Ordering::Relaxed);
                #[cfg(test)]
                let bound = match self.stale {
                    Some(first) if again.is_none() => first,
                    _ => bound,
                };
                if let Err(e) = self.sweep.stage(w, p, bound) {
                    self.fail(p, e);
                    return;
                }
            }
            #[cfg(test)]
            self.hold(from);
            if let Err(e) = self.hand_over(w) {
                self.fail(from, e);
                return;
            }
        }
    }

    /// Records that block `p` failed with `e`, unless one before it did.
    fn fail(&self, p: usize, e: Error) {
        let mut line = lock(&self.line);
        if line.failed.as_ref().is_none_or(|(first, _)| p < *first) {
            line.failed = Some((p, e));
        }
        self.halt.fetch_min(p, Ordering::Relaxed);
    }

    /// A block to stage again, where one waits.
    fn take_again(&self) -> Option<usize> {
        if self.again.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let p = lock(&self.line).again.pop()?;
        self.again.fetch_sub(1, Ordering::Relaxed);
        Some(p as usize)
    }

    /// Holds, for the tests, the run that begins the sweep until another
    /// job's run has been refused the room to be handed over, or no block
    /// is left to take ([`Crew::refuse`]).
    #[cfg(test)]
    fn hold(&self, from: usize) {
        if self.refuse && from == 0 {
            while !self.refused.load(Ordering::Relaxed)
                && self.next.load(Ordering::Relaxed) < self.sweep.blocks
            {
                std::thread::yield_now();
            }
        }
    }

    /// Refuses, for the tests, the room to hand over the first run that
    /// does not begin the sweep ([`Crew::refuse`]).
    #[cfg(test)]
    fn refuse(&self, records: &[Record]) -> Result<(), Error> {
        let first = records.first().is_some_and(|r| r.position == 0);
        if self.refuse && !first && !self.refused.swap(true, Ordering::Relaxed) {
            return Err(Error::OutOfMemory);
        }
        Ok(())
    }

    /// Hands `w`'s run to the line and commits every block that the
    /// blocks before it no longer keep waiting.
    fn hand_over(&self, w: &mut Worker) -> Result<(), Error> {
        let near = self.sweep.near;
        let mut guard = lock(&self.line);
        let line = &mut *guard;
        // Room for each of the run's records, in the window or among the
        // blocks to stage again, before the line changes: a run refused it
        // part of the way would leave blocks in the window that the run's
        // count of those waiting does not hold, which a job committing
        // them after would take below none.
        let records = &w.run.records;
        #[cfg(test)]
        self.refuse(records)?;
        line.again.try_reserve(records.len())?;
        if let Some(last) = records.iter().map(|r| r.position as usize).max() {
            let ahead = last + 1 - line.done;
            line.window
                .try_reserve(ahead.saturating_sub(line.window.len()))?;
        }
        // The run goes into a place of the line's, and the worker takes
        // the empty run that was there.
        let at = if let Some(at) = line.free.pop() {
            at
        } else {
            line.held.try_reserve(1)?;
            // Room to free every run held, so that freeing one never asks
            // for memory.
            let room = (line.held.len() + 1).saturating_sub(line.free.len());
            line.free.try_reserve(room)?;
            line.held.push(Run::default());
            line.held.len() as u32 - 1
        };
        std::mem::swap(&mut line.held[at as usize], &mut w.run);
        let settled = line.done.saturating_add(line.sink.settled());
        let (bound, _) = line.sink.bound();
        let mut waiting = 0;
        for (i, r) in line.held[at as usize].records.iter().enumerate() {
            let p = r.position as usize;
            // Staged with a bound below the one it is due, which would
            // have stopped it sooner: staged again, with that one. There
            // is room for it and for the window's entries, made above.
            if p < settled && stop(r.ll, bound, near) > r.least {
                line.again.push(r.position);
                self.again.fetch_add(1, Ordering::Relaxed);
                #[cfg(test)]
                self.staged_again.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let ahead = p - line.done;
            if line.window.len() <= ahead {
                line.window.resize(ahead + 1, None);
            }
            line.window[ahead] = Some((at, i as u32));
            waiting += 1;
        }
        line.held[at as usize].waiting = waiting;
        if waiting == 0 {
            line.release(at);
        }
        while let Some(&Some((at, i))) = line.window.front() {
            line.window.pop_front();
            let raised = line.sink.commit(&line.held[at as usize], i as usize);
            line.done += 1;
            line.taken(at);
            if !raised {
                continue;
            }
            // The blocks up to the next raising are now due this bound:
            // those staged under a lower one that it would have stopped
            // sooner are staged again.
            let (bound, _) = line.sink.bound();
            self.bound.store(bound, Ordering::Relaxed);
            for ahead in 0..line.sink.settled().min(line.window.len()) {
                let Some((at, i)) = line.window[ahead] else {
                    continue;
                };
                let r = &line.held[at as usize].records[i as usize];
                if stop(r.ll, bound, near) > r.least {
                    line.again.try_reserve(1)?;
                    line.again.push(r.position);
                    self.again.fetch_add(1, Ordering::Relaxed);
                    #[cfg(test)]
                    self.staged_again.fetch_add(1, Ordering::Relaxed);
                    line.window[ahead] = None;
                    line.taken(at);
                }
            }
        }
        Ok(())
    }
}

impl Line<'_, '_> {
    /// One record fewer of run `at` waits: the run takes the next handed
    /// over once none does.
    fn taken(&mut self, at: u32) {
        let run = &mut self.held[at as usize];
        run.waiting -= 1;
        if run.waiting == 0 {
            self.release(at);
        }
    }

    /// Empties run `at` for the next handed over.
    fn release(&mut self, at: u32) {
        self.held[at as usize].clear();
        // There is room for it: for every run held, since it was made.
        self.free.push(at);
    }
}
