//! A tile's samples on their way to the code-block coder: read from the
//! image, level shifted (T.800 G.1.1), joined by the colour transform
//! (G.2, G.3), transformed by the wavelet and quantised, each component in
//! the sample type its precision and wavelet need.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use fearless_simd::{Level, Simd};

use super::forward::{self, Feed, Forward};
use super::plan::Plan;
use super::prepare::Pixels;
use super::source::Components;
use super::{kernels, vector};
use crate::Error;
use crate::codestream::Rect;
use crate::executor::Executor;
use crate::output::flip_row;

/// The forward irreversible colour transform's factors in `f64`, for
/// components past 16 bits: the exact inverse of the decoder's `f64` ones
/// ([`kernels::ICT`] has them to six decimals in `f32`).
const ICT_64: [[f64; 3]; 3] = crate::transform::ICT_FORWARD;

/// The image an encode reads its samples from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source<'a> {
    /// Interleaved 8-bit pixels, made ready to code.
    Interleaved(Pixels<'a>),
    /// Planar components; rows bottom to top where `flip`.
    Planar(&'a Components<'a>, bool),
}

/// The type a component's samples are transformed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The 9/7 in `f32`.
    F32,
    /// The 5/3 in 16-bit integers.
    I16,
    /// The 5/3 in 32-bit integers.
    I32,
    /// The 9/7 in `f64`, past 16 bits.
    F64,
    /// The 5/3 in 64-bit integers.
    I64,
}

impl Kind {
    /// The type for a component of `precision` bits, the colour transform
    /// joining it where `mct`. The 5/3's coefficients stay within 9 times
    /// the largest level-shifted sample, at any number of levels (the
    /// cascade's filters' absolute sums tend to 1.72 and 2.87 a dimension),
    /// and the sums its steps take within twice that; the reversible colour
    /// transform's differences double the sample range.
    pub(crate) fn of(precision: u8, reversible: bool, mct: bool) -> Self {
        if !reversible {
            return if precision <= 16 {
                Kind::F32
            } else {
                Kind::F64
            };
        }
        let largest = 1i64 << (precision - u8::from(!mct));
        let reach = 18 * largest + 1024;
        if reach <= i64::from(i16::MAX) {
            Kind::I16
        } else if reach <= i64::from(i32::MAX) {
            Kind::I32
        } else {
            Kind::I64
        }
    }

    /// Whether its magnitudes may pass the 32 bits [`Planes::quantise`]
    /// gives, so that its code-blocks are quantised wide.
    pub(crate) fn wide(self) -> bool {
        matches!(self, Kind::F64 | Kind::I64)
    }

    /// The bytes of a sample, and the type's place among the five.
    fn sample(self) -> (u64, usize) {
        match self {
            Kind::F32 => (4, 0),
            Kind::I16 => (2, 1),
            Kind::I32 => (4, 2),
            Kind::F64 => (8, 3),
            Kind::I64 => (8, 4),
        }
    }
}

/// Raises `most`, the bytes of the transform's working memory in each
/// sample type, to what the tile-components `rects` take of it: what a
/// thread that transforms them may come to hold, since it keeps the most
/// any component it was given took in each type.
pub(crate) fn working_bytes(plan: &Plan, rects: &[Rect], most: &mut [u64; 5]) {
    for (comp, &rect) in plan.comps.iter().zip(rects) {
        let (bytes, kind) = comp.kind.sample();
        let samples = super::forward::working_samples(rect, comp.style.levels);
        most[kind] = most[kind].max(samples.saturating_mul(bytes));
    }
}

/// One tile's planes: one per component, in the component's type.
#[derive(Debug, Default)]
pub(crate) struct Planes {
    pub(crate) f: Vec<Vec<f32>>,
    pub(crate) i: Vec<Vec<i16>>,
    pub(crate) w: Vec<Vec<i32>>,
    pub(crate) d: Vec<Vec<f64>>,
    pub(crate) l: Vec<Vec<i64>>,
    /// The working memory of the transforms [`fill`](Self::fill) streams
    /// from interleaved pixels, one for each of its jobs.
    pub(crate) streams: Vec<Mutex<Forward>>,
    /// The working memory of the components [`fill`](Self::fill) streams
    /// together on the caller's thread, one for each. Apart from the
    /// jobs', whose working memory each job's thread makes as it first
    /// needs it: taken over from these, the threads' transforms of 1
    /// megapixel textures ran 3-6% slower.
    together: Vec<Forward>,
    /// Whether each component's plane was transformed as it was read in,
    /// so that [`transform`](Self::transform) leaves it.
    streamed: Vec<bool>,
    /// Whether, for the tests, a tile is read in and transformed on every
    /// thread an executor has, however few its samples.
    #[cfg(test)]
    pub(crate) every: bool,
    /// The samples from which, for the tests, an interleaved tile is
    /// streamed, in place of [`SAMPLES_PER_STREAM`].
    #[cfg(test)]
    pub(crate) stream_from: Option<u64>,
}

/// Makes `planes[c]` a plane of `len` samples for a tile-component to be
/// read into, making room for it, or fails where the system, or a 32-bit
/// address space, has none to give. One that is already of that length is
/// left as it is, with the last tile's samples: reading a tile-component
/// in writes every sample of its plane, so zeros there would be written
/// only to be written over, a pass over the plane on the caller's thread.
fn plane<T: Copy + Default>(
    planes: &mut Vec<Vec<T>>,
    n: usize,
    c: usize,
    len: usize,
) -> Result<(), Error> {
    if planes.len() < n {
        planes.resize_with(n, Vec::new);
    }
    if planes[c].len() != len {
        planes[c].clear();
        planes[c].try_reserve_exact(len)?;
        planes[c].resize(len, T::default());
    }
    Ok(())
}

/// The samples of one component's plane, or of some rows of it, in the
/// component's type.
enum Rows<'a> {
    F(&'a mut [f32]),
    I(&'a mut [i16]),
    W(&'a mut [i32]),
    D(&'a mut [f64]),
    L(&'a mut [i64]),
}

/// The samples of a tile-component that a thread transforms, and reads in
/// where it is streamed from interleaved pixels, at the least. Starting a
/// thread costs tens of microseconds, the transform of about a tenth of
/// these.
///
/// The transform of a plane read in before it passes over the plane and
/// its working memory at every level, so past what a processor's cache
/// holds it is bound by memory and not by the processor: three components
/// of 1 megapixel took under half the time on three threads, and three of
/// 9 megapixels a third longer than on the one thread that had read their
/// rows in. Those are transformed a thread each all the same: on the
/// caller's thread alone, after other threads had read their rows in, they
/// took half as long again.
const SAMPLES_PER_TRANSFORM: u64 = 1 << 17;

/// The samples of an interleaved tile at the least for its components to
/// be transformed as they are read in ([`forward::stream`]): below them
/// the stream's work for each tile and for each turn of each level
/// outweighs the passes it saves. Paired against reading a tile in and
/// transforming it a level at a time, tiles of 32 to 128 samples a side
/// took up to 5% longer streamed, of 256 and 512 up to 1.5%, while those
/// of 1024 and 2048 took up to 2.5% less and photographs 3-6% less.
const SAMPLES_PER_STREAM: u64 = 1 << 19;

/// Runs `unit(u, job)` once for each `u` under `units`, on `jobs` jobs of
/// `executor`, each taking the next unit none has taken: the jobs may run
/// at once, in turn or in any order, and any one of them alone runs every
/// unit. [`Error::InvalidRequest`] where the executor returns with a unit
/// not run to its end.
fn spread(
    executor: &dyn Executor,
    jobs: usize,
    units: usize,
    unit: &(dyn Fn(usize, usize) + Sync),
) -> Result<(), Error> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    executor.run(jobs, &|job| {
        loop {
            let u = next.fetch_add(1, Ordering::Relaxed);
            if u >= units {
                break;
            }
            unit(u, job);
            done.fetch_add(1, Ordering::Relaxed);
        }
    });
    if done.into_inner() == units {
        Ok(())
    } else {
        Err(Error::InvalidRequest(
            "the executor did not run the encode's jobs to their end",
        ))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Planes {
    /// Reads tile-component `rects[c]` of each component from `src` into its
    /// plane, level shifted, the first three through the colour transform
    /// where the plan has it. From interleaved pixels, where the tile has
    /// [`SAMPLES_PER_STREAM`] samples, each component is transformed by its
    /// wavelet as it is read in, its rows streamed through every level
    /// ([`forward::stream`]), so that its plane is written once, with its
    /// coefficients, which [`transform`](Self::transform) then leaves as
    /// they are: a component to each of `executor`'s threads where one is
    /// given and the components have samples enough for them, as
    /// `transform` spreads them, and otherwise all of them together, so
    /// that each pixel is read once. A smaller tile's components are read
    /// in together, each pixel once, and `transform` transforms them.
    pub(crate) fn fill(
        &mut self,
        level: Level,
        src: Source<'_>,
        plan: &Plan,
        rects: &[Rect],
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let n = plan.comps.len();
        for (c, comp) in plan.comps.iter().enumerate() {
            let len = rects[c].area() as usize;
            match comp.kind {
                Kind::F32 => plane(&mut self.f, n, c, len)?,
                Kind::I16 => plane(&mut self.i, n, c, len)?,
                Kind::I32 => plane(&mut self.w, n, c, len)?,
                Kind::F64 => plane(&mut self.d, n, c, len)?,
                Kind::I64 => plane(&mut self.l, n, c, len)?,
            }
        }
        match src {
            Source::Interleaved(img) => self.fill_interleaved(level, img, plan, rects, executor),
            Source::Planar(image, flip) => {
                self.streamed.clear();
                self.fill_planar(image, flip, plan, rects)
            }
        }
    }

    /// From interleaved 8-bit pixels, whose components all have the tile's
    /// area, each component transformed as it is read in. The tile's
    /// rectangle is on the reference grid; the pixels start at the image's
    /// origin there.
    fn fill_interleaved(
        &mut self,
        level: Level,
        img: Pixels<'_>,
        plan: &Plan,
        rects: &[Rect],
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let r = rects[0];
        let (ox, oy) = (plan.siz.x0, plan.siz.y0);
        let (x0, x1) = ((r.x0 - ox) as usize, (r.x1 - ox) as usize);
        let y0 = (r.y0 - oy) as usize;
        // A tile of fewer samples is only read in, its components together
        // on the caller's thread, and transformed a level at a time.
        #[cfg(test)]
        let stream_from = self.stream_from.unwrap_or(SAMPLES_PER_STREAM);
        #[cfg(not(test))]
        let stream_from = SAMPLES_PER_STREAM;
        let stream = r.area() >= stream_from;
        let jobs = if stream {
            self.transform_jobs(plan, rects, executor)
        } else {
            1
        };
        let Planes {
            f,
            i,
            w,
            d,
            l,
            streams,
            together: own,
            streamed,
            ..
        } = self;
        streamed.clear();
        streamed.resize(plan.comps.len(), stream);
        let levels_of = |c: usize| {
            if stream {
                plan.comps[c].style.levels
            } else {
                0
            }
        };
        let feed = |first, count| Pixel {
            img,
            first,
            count,
            mct: plan.mct,
            y0,
            x0,
            x1,
        };
        // On one thread the components go down their rows together, all of
        // one type and one number of levels.
        let first = &plan.comps[0];
        let together = jobs < 2
            && plan.comps.len() <= forward::JOINT
            && (0..plan.comps.len())
                .all(|c| plan.comps[c].kind == first.kind && levels_of(c) == levels_of(0));
        if together {
            let n = plan.comps.len();
            if own.len() < n {
                own.try_reserve_exact(n - own.len())?;
                own.resize_with(n, Forward::default);
            }
            let mut forwards: forward::Each<&mut Forward> = [None, None, None, None];
            for (f, s) in forwards.iter_mut().zip(own.iter_mut().take(n)) {
                *f = Some(s);
            }
            let (rect, levels) = (rects[0], levels_of(0));
            let feed = feed(0, n);
            macro_rules! together {
                ($planes:expr) => {{
                    let mut planes = [None, None, None, None];
                    for (p, plane) in planes.iter_mut().zip($planes.iter_mut().take(n)) {
                        *p = Some(&mut plane[..]);
                    }
                    forward::stream(level, forwards, &feed, planes, rect, levels)
                }};
            }
            return match first.kind {
                Kind::F32 => together!(f),
                Kind::I16 => together!(i),
                Kind::I32 => together!(w),
                Kind::F64 | Kind::I64 => unreachable!("8-bit components take 32 bits at most"),
            };
        }
        let planes = each((f, i, w, d, l), plan);
        let executor = executor.filter(|_| stream);
        per_component(planes, streams, jobs, executor, &|forward, c, rows| {
            let (rect, levels) = (rects[c], levels_of(c));
            let feed = feed(c, 1);
            match rows {
                Rows::F(p) => forward::stream(
                    level,
                    forward::one(forward),
                    &feed,
                    forward::one(p),
                    rect,
                    levels,
                ),
                Rows::I(p) => forward::stream(
                    level,
                    forward::one(forward),
                    &feed,
                    forward::one(p),
                    rect,
                    levels,
                ),
                Rows::W(p) => forward::stream(
                    level,
                    forward::one(forward),
                    &feed,
                    forward::one(p),
                    rect,
                    levels,
                ),
                Rows::D(_) | Rows::L(_) => {
                    unreachable!("8-bit components take 32 bits at most")
                }
            }
        })
    }

    /// From planar components, checking each sample against its
    /// component's precision.
    fn fill_planar(
        &mut self,
        image: &Components<'_>,
        flip: bool,
        plan: &Plan,
        rects: &[Rect],
    ) -> Result<(), Error> {
        let mut shifted = Vec::new();
        for (c, comp) in image.comps.iter().enumerate() {
            let r = rects[c];
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            // Tile bounds use absolute component coordinates. Source rows
            // start at the image's first sample on that component grid.
            let (cx0, cy0) = (image.x0.div_ceil(dx), image.y0.div_ceil(dy));
            let (lo, hi) = if comp.signed {
                (
                    -(1i64 << (comp.precision - 1)),
                    (1i64 << (comp.precision - 1)) - 1,
                )
            } else {
                (0, (1i64 << comp.precision) - 1)
            };
            let shift = if comp.signed {
                0
            } else {
                1i64 << (comp.precision - 1)
            };
            shifted.clear();
            shifted.try_reserve(r.area() as usize)?;
            for y in r.y0..r.y1 {
                let row = flip_row((y - cy0) as usize, comp.height as usize, flip);
                let at = row * comp.stride + (r.x0 - cx0) as usize * comp.step;
                for i in (at..).step_by(comp.step).take(r.width() as usize) {
                    let v = comp.samples.get(i);
                    if v < lo || v > hi {
                        return Err(Error::InvalidRequest(
                            "a sample outside its component's precision",
                        ));
                    }
                    shifted.push(v - shift);
                }
            }
            match plan.comps[c].kind {
                Kind::F32 => {
                    for (o, &v) in self.f[c].iter_mut().zip(&shifted) {
                        *o = v as f32;
                    }
                }
                Kind::I16 => {
                    for (o, &v) in self.i[c].iter_mut().zip(&shifted) {
                        *o = v as i16;
                    }
                }
                Kind::I32 => {
                    for (o, &v) in self.w[c].iter_mut().zip(&shifted) {
                        *o = v as i32;
                    }
                }
                Kind::F64 => {
                    for (o, &v) in self.d[c].iter_mut().zip(&shifted) {
                        *o = v as f64;
                    }
                }
                Kind::I64 => self.l[c].copy_from_slice(&shifted),
            }
        }
        // The plan gives all three joined components the same storage type.
        // The 16- and 32-bit integer branches widen intermediates before
        // storage.
        if plan.mct {
            match plan.comps[0].kind {
                Kind::F32 => {
                    let [a, b, c, ..] = &mut *self.f else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let rgb = [*y, *u, *v];
                        let ict =
                            |row: &[f32; 3]| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                        (*y, *u, *v) = (
                            ict(&kernels::ICT[0]),
                            ict(&kernels::ICT[1]),
                            ict(&kernels::ICT[2]),
                        );
                    }
                }
                Kind::I16 => {
                    let [a, b, c, ..] = &mut *self.i else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (i32::from(*y), i32::from(*u), i32::from(*v));
                        (*y, *u, *v) = (
                            ((r + 2 * g + b) >> 2) as i16,
                            (b - g) as i16,
                            (r - g) as i16,
                        );
                    }
                }
                Kind::I32 => {
                    let [a, b, c, ..] = &mut *self.w else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (i64::from(*y), i64::from(*u), i64::from(*v));
                        (*y, *u, *v) = (
                            ((r + 2 * g + b) >> 2) as i32,
                            (b - g) as i32,
                            (r - g) as i32,
                        );
                    }
                }
                Kind::F64 => {
                    let [a, b, c, ..] = &mut *self.d else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let rgb = [*y, *u, *v];
                        let ict =
                            |row: &[f64; 3]| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                        (*y, *u, *v) = (ict(&ICT_64[0]), ict(&ICT_64[1]), ict(&ICT_64[2]));
                    }
                }
                Kind::I64 => {
                    let [a, b, c, ..] = &mut *self.l else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (*y, *u, *v);
                        (*y, *u, *v) = ((r + 2 * g + b) >> 2, b - g, r - g);
                    }
                }
            }
        }
        Ok(())
    }

    /// Transforms each component's plane, tile-component `rects[c]`, by its
    /// levels of its wavelet, a component to each of `executor`'s threads
    /// where one is given and the components have samples enough for
    /// them; [`Error::OutOfMemory`] where the system refuses the
    /// transform's working memory, which each thread has its own of.
    pub(crate) fn transform(
        &mut self,
        level: Level,
        forwards: &mut Vec<Mutex<Forward>>,
        plan: &Plan,
        rects: &[Rect],
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let jobs = self.transform_jobs(plan, rects, executor);
        let Planes {
            f,
            i,
            w,
            d,
            l,
            streamed,
            ..
        } = self;
        let streamed = &*streamed;
        if streamed.len() == plan.comps.len() && streamed.iter().all(|&s| s) {
            return Ok(());
        }
        let planes = each((f, i, w, d, l), plan);
        per_component(planes, forwards, jobs, executor, &|forward, c, rows| {
            if streamed.get(c) == Some(&true) {
                return Ok(());
            }
            let levels = plan.comps[c].style.levels;
            match rows {
                Rows::F(p) => forward.run(level, p, rects[c], levels),
                Rows::I(p) => forward.run(level, p, rects[c], levels),
                Rows::W(p) => forward.run(level, p, rects[c], levels),
                Rows::D(p) => forward.run(level, p, rects[c], levels),
                Rows::L(p) => forward.run(level, p, rects[c], levels),
            }
        })
    }

    /// The jobs the tile-components `rects` are transformed on: one for
    /// each of `executor`'s threads that has a component of
    /// [`SAMPLES_PER_TRANSFORM`] samples to transform, and one, the
    /// caller's thread with no job made, with no executor. Each has
    /// working memory of its own.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "the tests set, on it, a switch that changes the answer"
        )
    )]
    pub(crate) fn transform_jobs(
        &self,
        plan: &Plan,
        rects: &[Rect],
        executor: Option<&dyn Executor>,
    ) -> usize {
        let worth = plan
            .comps
            .iter()
            .zip(rects)
            .filter(|(c, r)| c.style.levels > 0 && r.area() >= SAMPLES_PER_TRANSFORM)
            .count();
        #[cfg(test)]
        let worth = if self.every { plan.comps.len() } else { worth };
        executor.map_or(1, |e| e.threads().min(worth)).max(1)
    }

    /// Quantises a code-block of component `c`'s plane into `out`, rows of
    /// `width` samples, by `m` for the 9/7, giving the magnitudes' OR: its
    /// first row from sample `src` on, the next `stride` after it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a code-block's place in its plane and its quantisation, grouped by no other call"
    )]
    pub(crate) fn quantise(
        &self,
        level: Level,
        kind: Kind,
        c: usize,
        src: usize,
        stride: usize,
        width: usize,
        out: &mut [u32],
        m: f32,
    ) -> u32 {
        let end = match out.len().checked_div(width) {
            None | Some(0) => src,
            Some(rows) => src + (rows - 1) * stride + width,
        };
        match kind {
            Kind::F32 => vector::quantise_f32(level, out, width, &self.f[c][src..end], stride, m),
            Kind::I16 => vector::quantise_i16(level, out, width, &self.i[c][src..end], stride),
            Kind::I32 => {
                let mut or = 0;
                for (y, out) in out.chunks_exact_mut(width.max(1)).enumerate() {
                    let at = src + y * stride;
                    or |= kernels::quantise_i32(out, &self.w[c][at..at + width]);
                }
                or
            }
            Kind::F64 | Kind::I64 => unreachable!("deep components are quantised wide"),
        }
    }

    /// As [`quantise`](Self::quantise), into 64-bit magnitudes with the sign
    /// in bit 63.
    pub(crate) fn quantise_wide(
        &self,
        kind: Kind,
        c: usize,
        src: usize,
        out: &mut [u64],
        m: f64,
    ) -> u64 {
        let n = out.len();
        let ints =
            |v: &mut dyn Iterator<Item = i64>, out: &mut [u64]| kernels::quantise_int_wide(out, v);
        match kind {
            Kind::F32 => kernels::quantise_wide(
                out,
                self.f[c][src..src + n].iter().map(|&v| f64::from(v)),
                m,
            ),
            Kind::F64 => kernels::quantise_wide(out, self.d[c][src..src + n].iter().copied(), m),
            Kind::I16 => ints(
                &mut self.i[c][src..src + n].iter().map(|&v| i64::from(v)),
                out,
            ),
            Kind::I32 => ints(
                &mut self.w[c][src..src + n].iter().map(|&v| i64::from(v)),
                out,
            ),
            Kind::I64 => ints(&mut self.l[c][src..src + n].iter().copied(), out),
        }
    }

    /// An estimate of the bits Tier-1 codes for the first three reversible
    /// components' planes, in tenths of a bit: the bits of each nonzero
    /// coefficient's magnitude and its sign, and a tenth of a bit for each
    /// zero.
    pub(crate) fn rct_estimate(&self, kind: Kind) -> u64 {
        fn bits(m: u32) -> u64 {
            match m {
                0 => 1,
                m => 10 * u64::from(33 - m.leading_zeros()),
            }
        }
        match kind {
            Kind::I16 => self.i[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| bits(u32::from(c.unsigned_abs())))
                .sum(),
            Kind::I32 => self.w[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| bits(c.unsigned_abs()))
                .sum(),
            Kind::I64 => self.l[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| match c.unsigned_abs() {
                    0 => 1,
                    m => 10 * u64::from(65 - m.leading_zeros()),
                })
                .sum(),
            Kind::F32 | Kind::F64 => 0,
        }
    }
}

/// Each component's plane, in the plan's order, from the planes of each
/// type ([`Planes`]'s `f`, `i`, `w`, `d` and `l`).
#[expect(
    clippy::type_complexity,
    reason = "the five lists of planes, one for each sample type"
)]
fn each<'a>(
    (f, i, w, d, l): (
        &'a mut [Vec<f32>],
        &'a mut [Vec<i16>],
        &'a mut [Vec<i32>],
        &'a mut [Vec<f64>],
        &'a mut [Vec<i64>],
    ),
    plan: &Plan,
) -> Vec<Rows<'a>> {
    let (mut f, mut i, mut w) = (f.iter_mut(), i.iter_mut(), w.iter_mut());
    let (mut d, mut l) = (d.iter_mut(), l.iter_mut());
    let held = "a plane for every component, made by `fill`";
    plan.comps
        .iter()
        .map(|comp| {
            // The planes of each type are a list by component, so each list
            // moves on with the components.
            let (f, i, w, d, l) = (f.next(), i.next(), w.next(), d.next(), l.next());
            match comp.kind {
                Kind::F32 => Rows::F(f.expect(held)),
                Kind::I16 => Rows::I(i.expect(held)),
                Kind::I32 => Rows::W(w.expect(held)),
                Kind::F64 => Rows::D(d.expect(held)),
                Kind::I64 => Rows::L(l.expect(held)),
            }
        })
        .collect()
}

/// Runs `one` on each component's plane `planes[c]`, with a [`Forward`]
/// of `forwards` as its working memory: on the caller's thread, with the
/// first, where `jobs` is under two, and otherwise a component at a time
/// on `jobs` jobs of `executor`, each with its own, which `forwards` is
/// lengthened to. The error of the first component, in their order, whose
/// `one` failed.
fn per_component<'p>(
    planes: Vec<Rows<'p>>,
    forwards: &mut Vec<Mutex<Forward>>,
    jobs: usize,
    executor: Option<&dyn Executor>,
    one: &(dyn Fn(&mut Forward, usize, Rows<'p>) -> Result<(), Error> + Sync),
) -> Result<(), Error> {
    if forwards.is_empty() {
        forwards.push(Mutex::default());
    }
    let Some(executor) = executor.filter(|_| jobs >= 2) else {
        let forward = forwards[0]
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for (c, rows) in planes.into_iter().enumerate() {
            one(forward, c, rows)?;
        }
        return Ok(());
    };
    if forwards.len() < jobs {
        forwards.try_reserve_exact(jobs - forwards.len())?;
        forwards.resize_with(jobs, Mutex::default);
    }
    let forwards = &*forwards;
    let count = planes.len();
    let planes: Vec<Mutex<Option<Rows<'p>>>> =
        planes.into_iter().map(|p| Mutex::new(Some(p))).collect();
    // The first component, in their order, whose transform failed.
    let failed = Mutex::new(None);
    spread(executor, jobs, count, &|c, job| {
        let Some(rows) = lock(&planes[c]).take() else {
            return;
        };
        // A job's own working memory; another's where an executor gives
        // two jobs one number.
        let mut forward = lock(&forwards[job % forwards.len()]);
        if let Err(e) = one(&mut forward, c, rows) {
            let mut failed = lock(&failed);
            if failed.as_ref().is_none_or(|(first, _)| c < *first) {
                *failed = Some((c, e));
            }
        }
    })?;
    match failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        Some((_, e)) => Err(e),
        None => Ok(()),
    }
}

/// Components `first` to `first + count` of a tile of interleaved 8-bit
/// pixels, as a transform is streamed from them ([`forward::stream`]):
/// their rows from `y0` on, pixels `x0` to `x1` of each, level shifted,
/// the first three through the colour transform where `mct`, from one
/// reading of the pixels where all three are fed together.
#[derive(Clone, Copy, Debug)]
struct Pixel<'a> {
    img: Pixels<'a>,
    first: usize,
    count: usize,
    mct: bool,
    y0: usize,
    x0: usize,
    x1: usize,
}

impl Pixel<'_> {
    /// The pixels of row `y`, and the samples of each.
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn pixels(&self, y: usize) -> (&[u8], usize) {
        (
            self.img.row(self.y0 + y, self.x0, self.x1),
            usize::from(self.img.step),
        )
    }

    /// Whether the colour transform's three components are fed together.
    fn joined(&self) -> bool {
        self.mct && self.first == 0 && self.count >= 3
    }
}

impl Feed<f32> for Pixel<'_> {
    #[inline(always)]
    fn rows<S: Simd>(&self, simd: S, y: usize, rows: forward::Each<&mut [f32]>) {
        let (px, n) = self.pixels(y);
        let mut rest = rows;
        let mut first = self.first;
        if self.joined()
            && let [Some(y), Some(cb), Some(cr), d] = rest
        {
            vector::pixels3_f32(simd, [y, cb, cr], px, n);
            rest = [d, None, None, None];
            first = 3;
        }
        for (k, row) in rest.into_iter().enumerate() {
            if let Some(row) = row {
                let c = first + k;
                vector::pixels_f32(simd, row, px, n, c, self.mct && c < 3);
            }
        }
    }
}

impl Feed<i16> for Pixel<'_> {
    #[inline(always)]
    fn rows<S: Simd>(&self, simd: S, y: usize, rows: forward::Each<&mut [i16]>) {
        let (px, n) = self.pixels(y);
        let mut rest = rows;
        let mut first = self.first;
        if self.joined()
            && let [Some(y), Some(cb), Some(cr), d] = rest
        {
            vector::pixels3_i16(simd, [y, cb, cr], px, n);
            rest = [d, None, None, None];
            first = 3;
        }
        for (k, row) in rest.into_iter().enumerate() {
            if let Some(row) = row {
                let c = first + k;
                vector::pixels_i16(simd, row, px, n, c, self.mct && c < 3);
            }
        }
    }
}

/// Interleaved 8-bit components are transformed in 16 bits
/// ([`Kind::of`]); this serves them in 32 all the same, a sample at a
/// time.
impl Feed<i32> for Pixel<'_> {
    #[inline(always)]
    fn rows<S: Simd>(&self, _: S, y: usize, rows: forward::Each<&mut [i32]>) {
        let (px, n) = self.pixels(y);
        for (k, row) in rows.into_iter().enumerate() {
            let Some(row) = row else {
                continue;
            };
            let c = self.first + k;
            for (o, q) in row.iter_mut().zip(px.chunks_exact(n)) {
                let s = |c: usize| i32::from(q[c]) - 128;
                *o = match (self.mct, c) {
                    (true, 0) => (s(0) + 2 * s(1) + s(2)) >> 2,
                    (true, 1) => s(2) - s(1),
                    (true, 2) => s(0) - s(1),
                    _ => s(c),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::encode::Tiles;
    use crate::{EncodeParams, Encoder, ImageRef};

    /// Interleaved pixels, `channels` to a pixel, from `seed`: a gradient
    /// and noise.
    fn pixels(w: u32, h: u32, channels: u8, seed: u32) -> Vec<u8> {
        let mut s = seed.wrapping_mul(2_654_435_761) | 1;
        let n = u32::from(channels);
        (0..w * h * n)
            .map(|i| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let grad = i / n % w * 3 + i / (w * n);
                ((grad + (s >> 26)) % 256) as u8
            })
            .collect()
    }

    /// A tile streamed from its pixels and one read in and transformed a
    /// level at a time give the same coefficients and the same codestream,
    /// whichever side of the size that chooses between them it is on:
    /// tiles of one to four channels, lossy and lossless, whole and cut
    /// into tiles that start on odd places.
    #[test]
    fn tiles_streamed_and_read_in_have_the_same_coefficients() {
        let lossless = EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .build()
            .unwrap();
        let tiled = EncodeParams::second_life()
            .into_builder()
            .tiles(Tiles::new(47, 39))
            .build()
            .unwrap();
        for (w, h, n) in [
            (37, 29, 3),
            (64, 64, 4),
            (130, 70, 1),
            (90, 61, 2),
            (101, 83, 3),
        ] {
            let px = pixels(w, h, n, w * h);
            let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
            for params in [EncodeParams::second_life(), lossless.clone(), tiled.clone()] {
                let mut planes = Vec::new();
                let mut bytes = Vec::new();
                for from in [0, u64::MAX] {
                    let mut encoder = Encoder::new(params.clone());
                    encoder.working.planes.stream_from = Some(from);
                    bytes.push(encoder.encode(&image).unwrap());
                    let p = &encoder.working.planes;
                    let f: Vec<Vec<u32>> =
                        p.f.iter()
                            .map(|v| v.iter().map(|x| x.to_bits()).collect())
                            .collect();
                    planes.push((f, p.i.clone()));
                }
                assert!(planes[0] == planes[1], "{w}x{h}x{n}: the coefficients");
                assert!(bytes[0] == bytes[1], "{w}x{h}x{n}: the codestreams");
            }
        }
    }
}
