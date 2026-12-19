//! Whole tiles decoded at once, a thread to each, for an image of many
//! tiles.
//!
//! A decode over threads spreads one tile at a time: its code-blocks over
//! the workers, its components' transforms over jobs of their own. A tile
//! of a few hundred samples a side has little to spread, and an image cut
//! into many of them gains nothing from more threads. Such an image is
//! decoded here instead: each job has a decoder of its own and takes whole
//! tiles in turn, decoding each on its thread alone as a decode on one
//! thread does.
//!
//! The jobs cannot each hold the output, so a job decodes a tile into
//! samples of its own and copies them into the output's rows, which are
//! split between the rows of tiles and locked a row of tiles at a time.
//!
//! A decode here that ends in anything but success is put aside and the
//! tiles decoded in turn, as on one thread, so that every warning and error
//! is that decode's: a tile decoded whole, a limit a job's share of the
//! memory does not fit, a tile that fails, a decode cancelled.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::{
    DECODED_BYTES, DecodeRequest, Decoder, Exec, ReachAcc, Target, Walked, check_levels, grow,
    has_parts, line_bytes, lock, own, pixel_row, tile_window, widens,
};
use crate::codestream::{Codestream, Rect};
use crate::error::Warnings;
use crate::executor::Executor;
use crate::limits::{self, grow_exact, held};
use crate::output::{Plane, Samples};
use crate::rows::RowTap;
use crate::tile::{Tile, items};
use crate::timing::{self, Stage};
use crate::{Error, Warning};

/// The samples of the tiles a job is worth starting for: a few times what
/// a thread is worth waking for within a tile, a job here being a thread
/// started, and a decoder made, for the decode.
const SAMPLES_PER_JOB: u64 = 1 << 14;

#[cfg(test)]
thread_local! {
    /// The decodes this thread has made with their tiles at once.
    pub(crate) static AT_ONCE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tiles each job is to have in turn, where the jobs are fewer than the
/// threads: tiles differ in what they take, and a job with one tile leaves
/// its threads idle while the longest tile ends.
const TILES_PER_JOB: usize = 3;

/// A share of an executor's threads: what one job's tile spreads over,
/// where the tiles are too few to keep every thread at a tile of its own.
///
/// The tile's jobs run in `group`, the group of threads its own job is in
/// ([`Executor::run_in`]), so that on an executor whose threads fall into
/// groups that share a cache a tile stays in one. A tile is one group's,
/// then, and is decoded as on an executor of one group.
struct Part<'a> {
    all: &'a dyn Executor,
    threads: usize,
    group: usize,
}

impl Executor for Part<'_> {
    fn threads(&self) -> usize {
        self.threads
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.all.run_in(self.group, count, job);
    }
}

/// The samples of tile `t`'s component `c` that the decode gives.
fn window(cs: &Codestream, req: &DecodeRequest<'_>, area: Rect, t: u32, c: usize) -> Rect {
    tile_window(&cs.siz, cs.siz.tile_rect(t), c, req.reduce, area)
}

/// The bytes of a pixel of `comps` as a tile's decode stages it: one for
/// each channel, or RGBA's four where they are widened.
fn staged_pixel(req: &DecodeRequest<'_>, comps: &Range<u16>) -> usize {
    if widens(req, comps) { 4 } else { comps.len() }
}

/// The samples of component `c` that the decode gives in row `q` of the
/// tiles, across the whole image: the rows are those of each tile of the
/// row, whichever of them the decode gives samples of.
fn row_window(cs: &Codestream, req: &DecodeRequest<'_>, area: Rect, q: u32, c: usize) -> Rect {
    let siz = &cs.siz;
    let tile = siz.tile_rect(q * siz.tiles_x);
    let across = Rect {
        x0: siz.x0,
        x1: siz.x1,
        ..tile
    };
    tile_window(siz, across, c, req.reduce, area)
}

/// The `n` elements of `all` after its first `skip`, or as many as it has,
/// and those after them.
fn split<T>(all: &mut [T], skip: usize, n: usize) -> (&mut [T], &mut [T]) {
    let (_, all) = all.split_at_mut(skip.min(all.len()));
    all.split_at_mut(n.min(all.len()))
}

/// Rows of a plane's samples.
enum Rows<'a> {
    I32(&'a mut [i32]),
    I64(&'a mut [i64]),
    F32(&'a mut [f32]),
    F64(&'a mut [f64]),
}

impl<'a> Rows<'a> {
    fn of(samples: &'a mut Samples) -> Self {
        match samples {
            Samples::I32(v) => Self::I32(v),
            Samples::I64(v) => Self::I64(v),
            Samples::F32(v) => Self::F32(v),
            Samples::F64(v) => Self::F64(v),
        }
    }

    /// Takes `n` samples from the front, after `skip` more.
    fn take(&mut self, skip: usize, n: usize) -> Self {
        macro_rules! take {
            ($kind:ident, $rest:ident) => {{
                let (head, tail) = split(std::mem::take($rest), skip, n);
                *$rest = tail;
                Self::$kind(head)
            }};
        }
        match self {
            Self::I32(v) => take!(I32, v),
            Self::I64(v) => take!(I64, v),
            Self::F32(v) => take!(F32, v),
            Self::F64(v) => take!(F64, v),
        }
    }
}

/// The rows of a plane that one row of tiles writes: `width` samples from
/// column `x0` each, the first row `y0`.
struct Strip<'a> {
    rows: Rows<'a>,
    x0: u32,
    y0: u32,
    width: u32,
}

/// The rows of the output that one row of tiles writes.
enum Band<'a> {
    /// Rows of interleaved pixels, a target of their own.
    Pixels(Target<'a>),
    /// Each plane's rows.
    Planes(Vec<Strip<'a>>),
}

/// What a plane holds, which the samples a job decodes for it hold too.
#[derive(Clone, Copy)]
struct Kind {
    precision: u8,
    signed: bool,
    /// The bytes of a sample, and whether it is floating point.
    size: u8,
    float: bool,
}

impl Kind {
    fn of(plane: &Plane) -> Self {
        let (size, float) = match plane.samples {
            Samples::I32(_) => (4, false),
            Samples::I64(_) => (8, false),
            Samples::F32(_) => (4, true),
            Samples::F64(_) => (8, true),
        };
        Self {
            precision: plane.precision,
            signed: plane.signed,
            size,
            float,
        }
    }
}

/// `v` at exactly `len` elements, keeping its memory where that holds them.
fn fit<T: Clone + Default>(v: &mut Vec<T>, len: usize) -> Result<(), Error> {
    v.truncate(len);
    grow_exact(v, len, T::default())
}

/// Makes `plane` a plane of `kind` over `window`, keeping its samples'
/// memory where that holds them.
fn stage(plane: &mut Plane, kind: Kind, window: Rect) -> Result<(), Error> {
    let len = usize::try_from(window.area()).map_err(|_| Error::OutOfMemory)?;
    plane.width = window.width();
    plane.height = window.height();
    plane.x0 = window.x0;
    plane.y0 = window.y0;
    plane.precision = kind.precision;
    plane.signed = kind.signed;
    match (&mut plane.samples, kind.size, kind.float) {
        (Samples::I32(v), 4, false) => fit(v, len),
        (Samples::I64(v), 8, false) => fit(v, len),
        (Samples::F32(v), 4, true) => fit(v, len),
        (Samples::F64(v), 8, true) => fit(v, len),
        (samples, size, float) => {
            *samples = match (size, float) {
                (4, false) => Samples::I32(Vec::new()),
                (_, false) => Samples::I64(Vec::new()),
                (4, true) => Samples::F32(Vec::new()),
                (_, true) => Samples::F64(Vec::new()),
            };
            stage(plane, kind, window)
        }
    }
}

/// Copies the rows of `window`, which `src` holds whole, into `dst`.
fn copy_rows<T: Copy>(dst: &mut [T], strip: (u32, u32, u32), src: &[T], window: Rect) {
    let (x0, y0, width) = strip;
    let w = window.width() as usize;
    for (row, line) in src.chunks_exact(w.max(1)).enumerate() {
        let at = ((window.y0 - y0) as usize + row) * width as usize + (window.x0 - x0) as usize;
        dst[at..at + w].copy_from_slice(line);
    }
}

/// A plane a decode has not yet given a shape.
fn blank() -> Plane {
    Plane {
        width: 0,
        height: 0,
        x0: 0,
        y0: 0,
        precision: 0,
        signed: false,
        samples: Samples::I32(Vec::new()),
    }
}

/// What the jobs give between them.
struct Given {
    reach: ReachAcc,
    /// The warnings of each tile that warned.
    warnings: Vec<(u32, Vec<Warning>)>,
}

/// The decode's tiles, as every job sees them.
#[derive(Clone, Copy)]
struct Tiles<'a, 'b> {
    cs: &'a Codestream,
    data: &'a [u8],
    req: &'a DecodeRequest<'a>,
    comps: &'a Range<u16>,
    area: Rect,
    /// The rows of the output, a row of tiles' each, and what each plane
    /// holds where the output is planes.
    bands: &'a [Mutex<Band<'b>>],
    kinds: &'a [Kind],
}

impl Decoder {
    /// The bytes held for decoding tiles at once: the decoders of the jobs
    /// and the samples each decodes a tile into.
    pub(super) fn at_once_bytes(&mut self) -> u64 {
        let staged = |planes: &Vec<Plane>| {
            held(planes)
                + planes
                    .iter()
                    .map(|p| match &p.samples {
                        Samples::I32(v) => held(v),
                        Samples::I64(v) => held(v),
                        Samples::F32(v) => held(v),
                        Samples::F64(v) => held(v),
                    })
                    .sum::<u64>()
        };
        held(&self.beside)
            + self
                .beside
                .iter_mut()
                .map(|d| own(d).held_bytes() + super::ahead::LOCK_BYTES)
                .sum::<u64>()
            + held(&self.claims)
            + held(&self.staged)
            + staged(&self.staged_planes)
    }

    /// Decodes the image's tiles at once, a job of the request's executor
    /// to each of as many as it has threads, where there are tiles enough
    /// to keep them at it; gives whether it did. Where it gives `false`
    /// nothing is added to `reach` or `w`, and the tiles are still to
    /// decode, in turn.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    pub(super) fn tiles_at_once(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        area: Rect,
        target: &mut Target<'_>,
        reach: &mut ReachAcc,
        w: &mut Warnings,
    ) -> bool {
        let (Some(executor), threads) = (req.executor, req.threads()) else {
            return false;
        };
        // 16-bit pixels from lines are made of tiles in turn (`shape`).
        if matches!(target, Target::Wide(_)) {
            return false;
        }
        let siz = &cs.siz;
        if threads < 2 || siz.tiles() < 2 {
            return false;
        }
        // The tiles to decode, and whether any has no tile-part: what a
        // decode in turn finds of each before it reads it.
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        self.claims.clear();
        if self.claims.try_reserve(siz.tiles() as usize).is_err() {
            return false;
        }
        let mut missing = false;
        let mut checked = std::ptr::null();
        for t in 0..siz.tiles() {
            let empty = |c| window(cs, req, area, t, c).is_empty();
            if req.region.is_some() && (first..last).all(empty) {
                continue;
            }
            let p = cs.tile_params(t);
            if !std::ptr::eq(p, checked) {
                if check_levels(p, comps, req).is_err() {
                    return false;
                }
                checked = p;
            }
            if has_parts(cs, t) {
                self.claims.push(t);
            } else {
                missing = true;
            }
        }
        // A job to each thread where there are tiles enough to keep them
        // all at it. Fewer tiles go to fewer jobs, a few tiles each, and
        // each tile is spread over its job's share of the threads, where
        // that is three threads or more: a tile gains little from two, and
        // few tiles on a thread each wait for the longest of them. Fewer
        // tiles still are decoded in turn, each over every thread.
        let tiles = self.claims.len();
        let groups = (tiles / TILES_PER_JOB).clamp(1, threads);
        let (jobs, within) = match threads / groups {
            1 => (threads.min(tiles), 1),
            2 => return false,
            within => (groups, within),
        };
        // A tile spread over threads stays in the group of threads its job
        // is in, on an executor whose threads fall into groups that share
        // a cache, and the jobs go to those groups in turn. A number of
        // jobs the groups divide gives each group as many tiles at a time,
        // and so as many jobs as it has threads: the next such number up,
        // where that leaves a tile three threads, and the next down where
        // it does not.
        let caches = executor.0.groups().max(1);
        let (jobs, within) = if within > 1 && jobs > caches && jobs % caches != 0 {
            let up = jobs.next_multiple_of(caches);
            let jobs = if threads / up >= 3 {
                up
            } else {
                jobs - jobs % caches
            };
            (jobs, threads / jobs)
        } else {
            (jobs, within)
        };
        // And no more jobs than the tiles' samples repay.
        let samples = self
            .claims
            .iter()
            .flat_map(|&t| (first..last).map(move |c| window(cs, req, area, t, c).area()))
            .fold(0u64, u64::saturating_add);
        let repaid = usize::try_from(samples / SAMPLES_PER_JOB).unwrap_or(usize::MAX);
        let jobs = jobs.min(repaid);
        if jobs < 2 {
            return false;
        }

        // What each plane holds, and the most bytes a tile's samples take.
        let kinds: Vec<Kind> = match target {
            Target::Planes(planes) => planes.iter().map(Kind::of).collect(),
            Target::Pixels { .. } | Target::Wide(_) => Vec::new(),
        };
        let staged = self
            .claims
            .iter()
            .map(|&t| match target {
                Target::Pixels { .. } | Target::Wide(_) => window(cs, req, area, t, first)
                    .area()
                    .saturating_mul(staged_pixel(req, comps) as u64),
                Target::Planes(_) => kinds
                    .iter()
                    .enumerate()
                    .map(|(k, kind)| {
                        window(cs, req, area, t, first + k)
                            .area()
                            .saturating_mul(u64::from(kind.size))
                    })
                    .fold(0u64, u64::saturating_add),
            })
            .max()
            .unwrap_or(0);
        // Each job decodes on its thread alone, or over its share of the
        // threads, with the working memory of such a decode and a tile's
        // samples beside it.
        let part = Part {
            all: executor.0,
            threads: within,
            group: 0,
        };
        let mut alone = req.clone();
        alone.executor = (within > 1).then_some(Exec(&part));
        let pixels = matches!(target, Target::Pixels { .. });
        let each = line_bytes(cs, &alone, pixels).saturating_add(staged);
        // And the output's rows are split between the rows of tiles, each
        // behind a lock, with a strip of every plane where it is planes.
        let rows = siz.tiles_y as usize;
        let strips = match target {
            Target::Planes(planes) => items::<Strip<'_>>(planes.len() as u64),
            Target::Pixels { .. } | Target::Wide(_) => 0,
        };
        let locked = items::<Mutex<Band<'_>>>(1) + super::ahead::LOCK_BYTES;
        let shared = (rows as u64).saturating_mul(locked.saturating_add(strips));
        let counted = self
            .counted
            .saturating_add(each.saturating_mul(jobs as u64))
            .saturating_add(shared);
        if limits::check(DECODED_BYTES, counted, cs.limits.max_decoded_bytes).is_err() {
            return false;
        }
        if grow(&mut self.beside, jobs, || Mutex::new(Decoder::default())).is_err() {
            return false;
        }
        // The layouts of the jobs' tiles, and the one this decoder keeps,
        // together within the limit on one tile's.
        let share = cs.limits.max_layout_bytes / (jobs as u64 + 1);
        // A layout kept from an earlier decode that is past the share is
        // given up before any job lays out a tile, and so is that of a
        // decoder no job takes.
        let trim = |tile: &mut Tile, share: u64| {
            if tile.layout_bytes() > share {
                *tile = Tile::default();
            }
        };
        trim(&mut self.tile, share);
        for (i, d) in self.beside.iter_mut().enumerate() {
            let d = own(d);
            if i < jobs {
                trim(&mut d.tile, share);
                d.share = Some((share, jobs as u64));
                d.counted = counted;
            } else {
                trim(&mut d.tile, 0);
            }
        }

        let band = |q: usize, c: usize| row_window(cs, req, area, q as u32, c);
        let mut bands: Vec<Mutex<Band<'_>>> = Vec::new();
        if bands.try_reserve_exact(rows).is_err() {
            return false;
        }
        match target {
            Target::Pixels {
                out,
                stride,
                height,
                x0,
                y0,
                flip,
                rgba,
                ..
            } => {
                let mut rest: &mut [u8] = out;
                let mut at = 0;
                // In the order the rows of tiles lie in the buffer.
                for i in 0..rows {
                    let q = if *flip { rows - 1 - i } else { i };
                    let rect = band(q, first);
                    let (from, to) = if rect.is_empty() {
                        (at, at)
                    } else if *flip {
                        let h = *height as usize;
                        (h - (rect.y1 - *y0) as usize, h - (rect.y0 - *y0) as usize)
                    } else {
                        ((rect.y0 - *y0) as usize, (rect.y1 - *y0) as usize)
                    };
                    let (bytes, tail) = split(
                        std::mem::take(&mut rest),
                        (from - at) * *stride,
                        (to - from) * *stride,
                    );
                    rest = tail;
                    at = to;
                    bands.push(Mutex::new(Band::Pixels(Target::Pixels {
                        out: bytes,
                        stride: *stride,
                        height: (to - from) as u32,
                        x0: *x0,
                        y0: if rect.is_empty() { 0 } else { rect.y0 },
                        flip: *flip,
                        skip: 0,
                        rows: RowTap::NONE,
                        rgba: *rgba,
                    })));
                }
                // By row of tiles, the first first.
                if *flip {
                    bands.reverse();
                }
            }
            Target::Planes(planes) => {
                let mut strips: Vec<Vec<Strip<'_>>> = Vec::new();
                if strips.try_reserve_exact(rows).is_err() {
                    return false;
                }
                strips.resize_with(rows, Vec::new);
                for strips in &mut strips {
                    if strips.try_reserve_exact(planes.len()).is_err() {
                        return false;
                    }
                }
                for (k, plane) in planes.iter_mut().enumerate() {
                    let (x0, width, top) = (plane.x0, plane.width, plane.y0);
                    let mut rest = Rows::of(&mut plane.samples);
                    let mut at = top;
                    for (q, strips) in strips.iter_mut().enumerate() {
                        let rect = band(q, first + k);
                        let (from, to) = if rect.is_empty() {
                            (at, at)
                        } else {
                            (rect.y0, rect.y1)
                        };
                        let pw = width as usize;
                        let taken = rest.take((from - at) as usize * pw, (to - from) as usize * pw);
                        at = to;
                        strips.push(Strip {
                            rows: taken,
                            x0,
                            y0: from,
                            width,
                        });
                    }
                }
                bands.extend(strips.into_iter().map(|s| Mutex::new(Band::Planes(s))));
            }
            Target::Wide(_) => return false,
        }

        let tiles = Tiles {
            cs,
            data,
            req: &alone,
            comps,
            area,
            bands: &bands,
            kinds: &kinds,
        };
        let (claims, beside) = (&*self.claims, &self.beside[..jobs]);
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let given = Mutex::new(Given {
            reach: ReachAcc::new(cs.max_reduce(), req.reduce),
            warnings: Vec::new(),
        });
        // Job `i` runs in group `i % groups` of the executor's, and so do
        // the jobs each of its tiles is spread over.
        executor.0.run(jobs, &|i| {
            let part = Part {
                group: i % caches,
                ..part
            };
            let mut mine = alone.clone();
            mine.executor = (within > 1).then_some(Exec(&part));
            let tiles = Tiles {
                req: &mine,
                ..tiles
            };
            let mut decoder = lock(&beside[i]);
            let mut reach = ReachAcc::new(cs.max_reduce(), req.reduce);
            // Tiles with no tile-part are not decoded here, and each tile's
            // parameters were checked above.
            let mut walked = Walked {
                filled: true,
                checked: std::ptr::null(),
            };
            while !failed.load(Ordering::Relaxed) {
                let Some(&t) = claims.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                match decoder.staged_tile(&tiles, t, &mut reach, &mut walked) {
                    Ok(warnings) if warnings.is_empty() => {}
                    Ok(warnings) => lock(&given).warnings.push((t, warnings)),
                    Err(_) => failed.store(true, Ordering::Relaxed),
                }
            }
            lock(&given).reach.merge(&reach);
        });
        // An executor that returned with tiles unclaimed ran no job to its
        // end, which the decode in turn reports.
        if failed.into_inner() || next.into_inner() < claims.len() {
            return false;
        }
        let mut given = given.into_inner().unwrap_or_else(PoisonError::into_inner);
        if missing {
            reach.missing();
        }
        reach.merge(&given.reach);
        given.warnings.sort_unstable_by_key(|(t, _)| *t);
        for (_, warnings) in &given.warnings {
            w.extend_from(warnings);
        }
        #[cfg(test)]
        AT_ONCE.set(AT_ONCE.get() + 1);
        true
    }

    /// Decodes tile `t` on this thread alone into samples of the decoder's
    /// own, and copies them into the output's rows; gives the tile's
    /// warnings.
    fn staged_tile(
        &mut self,
        tiles: &Tiles<'_, '_>,
        t: u32,
        reach: &mut ReachAcc,
        walked: &mut Walked,
    ) -> Result<Vec<Warning>, Error> {
        let Tiles {
            cs,
            data,
            req,
            comps,
            area,
            bands,
            kinds,
        } = *tiles;
        req.cancelled()?;
        let mut w = Warnings::new(cs.mode);
        let first = usize::from(comps.start);
        let band = &bands[(t / cs.siz.tiles_x) as usize];
        // What the tile's decode wrote must be all of what is copied: a
        // tile that writes less would leave another tile's samples there.
        let wrote = |d: &Self, c: usize, window: Rect| {
            if !d.needed.contains(&true) || window.is_empty() || d.windows[c] == window {
                Ok(())
            } else {
                Err(Error::InvalidRequest(
                    "a tile's decode gave other samples than its window",
                ))
            }
        };
        if kinds.is_empty() {
            let channels = comps.len();
            let window = window(cs, req, area, t, first);
            // The pixels as the band's: RGBA where they are widened.
            let rgba = widens(req, comps);
            let row = window.width() as usize * staged_pixel(req, comps);
            let len = row * window.height() as usize;
            let mut staged = std::mem::take(&mut self.staged);
            let decoded = grow_exact(&mut staged, len, 0).and_then(|()| {
                let mut target = Target::Pixels {
                    out: &mut staged[..len],
                    stride: row,
                    height: window.height(),
                    x0: window.x0,
                    y0: window.y0,
                    flip: false,
                    skip: 0,
                    rows: RowTap::NONE,
                    rgba,
                };
                self.tile(
                    cs,
                    data,
                    t,
                    req,
                    comps,
                    area,
                    &mut target,
                    reach,
                    &mut w,
                    walked,
                )?;
                wrote(self, first, window)
            });
            if decoded.is_ok() && self.needed.contains(&true) && len > 0 {
                let mut band = lock(band);
                let _pack = timing::scope(Stage::Pack);
                if let Band::Pixels(target) = &mut *band {
                    for (y, line) in (window.y0..window.y1).zip(staged[..len].chunks_exact(row)) {
                        if let Some(dst) = pixel_row(target, channels, window, y) {
                            dst.copy_from_slice(line);
                        }
                    }
                }
            }
            self.staged = staged;
            decoded?;
            return Ok(w.into_vec());
        }
        let mut planes = std::mem::take(&mut self.staged_planes);
        let decoded = grow(&mut planes, kinds.len(), blank).and_then(|()| {
            for (k, (plane, kind)) in planes.iter_mut().zip(kinds).enumerate() {
                stage(plane, *kind, window(cs, req, area, t, first + k))?;
            }
            let mut target = Target::Planes(&mut planes[..kinds.len()]);
            self.tile(
                cs,
                data,
                t,
                req,
                comps,
                area,
                &mut target,
                reach,
                &mut w,
                walked,
            )?;
            (0..kinds.len()).try_for_each(|k| {
                let c = first + k;
                if self.needed[c] {
                    wrote(self, c, window(cs, req, area, t, c))
                } else {
                    Ok(())
                }
            })
        });
        if decoded.is_ok() && self.needed.contains(&true) {
            let mut band = lock(band);
            let _pack = timing::scope(Stage::Pack);
            if let Band::Planes(strips) = &mut *band {
                for (k, (plane, strip)) in planes.iter().zip(strips).enumerate() {
                    let window = window(cs, req, area, t, first + k);
                    if !self.needed[first + k] || window.is_empty() {
                        continue;
                    }
                    let to = (strip.x0, strip.y0, strip.width);
                    match (&mut strip.rows, &plane.samples) {
                        (Rows::I32(dst), Samples::I32(src)) => copy_rows(dst, to, src, window),
                        (Rows::I64(dst), Samples::I64(src)) => copy_rows(dst, to, src, window),
                        (Rows::F32(dst), Samples::F32(src)) => copy_rows(dst, to, src, window),
                        (Rows::F64(dst), Samples::F64(src)) => copy_rows(dst, to, src, window),
                        _ => unreachable!("a tile's samples are staged as their plane's kind"),
                    }
                }
            }
        }
        self.staged_planes = planes;
        decoded?;
        Ok(w.into_vec())
    }
}
