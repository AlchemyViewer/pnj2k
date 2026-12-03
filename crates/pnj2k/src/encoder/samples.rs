//! A tile's samples on their way to the code-block coder: read from the
//! image, level shifted (T.800 G.1.1), joined by the colour transform
//! (G.2, G.3), transformed by the wavelet and quantised, each component in
//! the sample type its precision and wavelet need.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use fearless_simd::Level;

use super::forward::Forward;
use super::plan::Plan;
use super::prepare::Prepared;
use super::source::Components;
use super::{kernels, vector};
use crate::Error;
use crate::codestream::Rect;
use crate::executor::Executor;
use crate::output::flip_row;

/// The forward irreversible colour transform's factors in `f64`, as
/// [`kernels::ICT`] has them.
const ICT_64: [[f64; 3]; 3] = [
    [0.299, 0.587, 0.114],
    [-0.168_736, -0.331_264, 0.5],
    [0.5, -0.418_688, -0.081_312],
];

/// The image an encode reads its samples from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source<'a> {
    /// Interleaved 8-bit pixels, made ready to code.
    Interleaved(&'a Prepared),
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
    /// Whether, for the tests, a tile is read in and transformed on every
    /// thread an executor has, however few its samples.
    #[cfg(test)]
    pub(crate) every: bool,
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

impl Rows<'_> {
    fn len(&self) -> usize {
        match self {
            Rows::F(p) => p.len(),
            Rows::I(p) => p.len(),
            Rows::W(p) => p.len(),
            Rows::D(p) => p.len(),
            Rows::L(p) => p.len(),
        }
    }
}

/// The samples of a tile that a thread reads in from interleaved pixels,
/// at the least, and of a tile-component that a thread transforms.
/// Starting a thread costs tens of microseconds, which is the reading in
/// of about a tenth of the first, and the transform of as much of the
/// second.
///
/// The transform passes over a whole plane and its working memory at
/// every level, so past what a processor's cache holds it is bound by
/// memory and not by the processor: three components of 1 megapixel took
/// under half the time on three threads, and three of 9 megapixels a
/// third longer than on the one thread that had read their rows in.
/// Those are transformed a thread each all the same: on the caller's
/// thread alone, after other threads had read their rows in, they took
/// half as long again.
const SAMPLES_PER_FILL: u64 = 1 << 19;
const SAMPLES_PER_TRANSFORM: u64 = 1 << 17;

/// The bands of rows each thread reads in, where the rows allow: fewer,
/// and the threads that finish first wait for the last.
const BANDS_PER_THREAD: usize = 4;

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
    /// where the plan has it: the rows of interleaved pixels in bands over
    /// `executor`'s threads, where one is given and the tile has samples
    /// enough for them. Each row is read in as one thread reads it in.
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
            Source::Interleaved(img) => self.fill_interleaved(level, img, plan, rects[0], executor),
            Source::Planar(image, flip) => self.fill_planar(image, flip, plan, rects),
        }
    }

    /// Each component's plane, in the plan's order.
    fn each(&mut self, plan: &Plan) -> Vec<Rows<'_>> {
        let (mut f, mut i, mut w) = (self.f.iter_mut(), self.i.iter_mut(), self.w.iter_mut());
        let (mut d, mut l) = (self.d.iter_mut(), self.l.iter_mut());
        let held = "a plane for every component, made by `fill`";
        plan.comps
            .iter()
            .map(|comp| {
                // The planes of each type are a list by component, so
                // each list moves on with the components.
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

    /// From interleaved 8-bit pixels, whose components all have the tile's
    /// area. The tile's rectangle is on the reference grid; the pixels
    /// start at the image's origin there.
    fn fill_interleaved(
        &mut self,
        level: Level,
        img: &Prepared,
        plan: &Plan,
        r: Rect,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let (tw, th) = (r.width() as usize, r.height() as usize);
        let samples = r.area().saturating_mul(plan.comps.len() as u64);
        let worth = usize::try_from(samples / SAMPLES_PER_FILL).unwrap_or(usize::MAX);
        #[cfg(test)]
        let worth = if self.every { usize::MAX } else { worth };
        let jobs = executor.map_or(1, |e| e.threads().min(worth).min(th));
        let mut planes = self.each(plan);
        let Some(executor) = executor.filter(|_| jobs >= 2) else {
            fill_rows(level, img, plan, r, 0, &mut planes);
            return Ok(());
        };
        // Bands of whole rows, each a slice of every plane.
        let rows = th.div_ceil(jobs * BANDS_PER_THREAD);
        let count = th.div_ceil(rows);
        let mut bands = Vec::new();
        bands.try_reserve_exact(count)?;
        bands.resize_with(count, || Mutex::new(Vec::new()));
        for whole in planes {
            // Each band's slice of the plane onto the band's list.
            fn deal<'a, T>(
                bands: &mut [Mutex<Vec<Rows<'a>>>],
                plane: &'a mut [T],
                len: usize,
                rows: fn(&'a mut [T]) -> Rows<'a>,
            ) {
                for (band, chunk) in bands.iter_mut().zip(plane.chunks_mut(len)) {
                    band.get_mut()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(rows(chunk));
                }
            }
            let len = rows * tw;
            match whole {
                Rows::F(p) => deal(&mut bands, p, len, Rows::F),
                Rows::I(p) => deal(&mut bands, p, len, Rows::I),
                Rows::W(p) => deal(&mut bands, p, len, Rows::W),
                Rows::D(p) => deal(&mut bands, p, len, Rows::D),
                Rows::L(p) => deal(&mut bands, p, len, Rows::L),
            }
        }
        spread(executor, jobs, count, &|band, _| {
            let mut planes = std::mem::take(&mut *lock(&bands[band]));
            fill_rows(level, img, plan, r, band * rows, &mut planes);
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
        let one = |forward: &mut Forward, c: usize, rows: Rows<'_>| {
            let levels = plan.comps[c].style.levels;
            match rows {
                Rows::F(p) => forward.run(level, p, rects[c], levels),
                Rows::I(p) => forward.run(level, p, rects[c], levels),
                Rows::W(p) => forward.run(level, p, rects[c], levels),
                Rows::D(p) => forward.run(level, p, rects[c], levels),
                Rows::L(p) => forward.run(level, p, rects[c], levels),
            }
        };
        let jobs = self.transform_jobs(plan, rects, executor);
        if forwards.is_empty() {
            forwards.push(Mutex::default());
        }
        let planes = self.each(plan);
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
        let planes: Vec<Mutex<Option<Rows<'_>>>> =
            planes.into_iter().map(|p| Mutex::new(Some(p))).collect();
        // The first component, in their order, whose transform failed.
        let failed = Mutex::new(None);
        spread(executor, jobs, count, &|c, job| {
            let Some(rows) = lock(&planes[c]).take() else {
                return;
            };
            // A job's own working memory; another's where an executor
            // gives two jobs one number.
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

/// Reads rows of interleaved 8-bit pixels into `planes`, a slice of each
/// component's plane that holds the tile's rows from `first` on, as many
/// as the slices hold: level shifted, the first three through the colour
/// transform where the plan has it. The tile's rectangle `r` is on the
/// reference grid; the pixels start at the image's origin there.
fn fill_rows(
    level: Level,
    img: &Prepared,
    plan: &Plan,
    r: Rect,
    first: usize,
    planes: &mut [Rows<'_>],
) {
    let n = usize::from(img.channels);
    let w = img.width as usize;
    let (ox, oy) = (plan.siz.x0, plan.siz.y0);
    let (x0, x1) = ((r.x0 - ox) as usize, (r.x1 - ox) as usize);
    let tw = x1 - x0;
    let rows = planes.first().map_or(0, Rows::len) / tw.max(1);
    let mct = plan.mct;
    for ty in 0..rows {
        let y = (r.y0 - oy) as usize + first + ty;
        let px = &img.samples[(y * w + x0) * n..(y * w + x1) * n];
        let row = ty * tw..(ty + 1) * tw;
        if mct {
            // Interleaved input is 8-bit, where `Kind::of` gives the
            // irreversible transform's components `F32` planes and the
            // reversible one's `I16`.
            match planes {
                [Rows::F(l), Rows::F(cb), Rows::F(cr), ..] => vector::ict_from_u8(
                    level,
                    &mut l[row.clone()],
                    &mut cb[row.clone()],
                    &mut cr[row.clone()],
                    px,
                    n,
                ),
                [Rows::I(l), Rows::I(cb), Rows::I(cr), ..] => vector::rct_from_u8(
                    level,
                    &mut l[row.clone()],
                    &mut cb[row.clone()],
                    &mut cr[row.clone()],
                    px,
                    n,
                ),
                _ => unreachable!("the colour transform joins three 8-bit components of one type"),
            }
        }
        let plain = if mct { 3 } else { 0 };
        for (c, plane) in planes.iter_mut().enumerate().skip(plain) {
            match plane {
                Rows::F(p) => vector::f32_from_u8(level, &mut p[row.clone()], px, n, c),
                Rows::I(p) => vector::int_from_u8(level, &mut p[row.clone()], px, n, c),
                Rows::W(p) => {
                    for (o, q) in p[row.clone()].iter_mut().zip(px.chunks_exact(n)) {
                        *o = i32::from(q[c]) - 128;
                    }
                }
                Rows::D(_) | Rows::L(_) => {
                    unreachable!("8-bit components take 32 bits at most")
                }
            }
        }
    }
}
