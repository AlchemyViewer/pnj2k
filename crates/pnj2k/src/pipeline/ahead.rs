//! Decodes code-blocks on worker threads before the transform needs them.
//!
//! Each subband has a [`Feed`] with up to [`SLOTS`] rows of code-blocks,
//! in addition to the strip's own row. One work list holds every subband's
//! blocks, ordered by each row's position relative to its subband's
//! requested rows, which approximates the order the transform needs them.
//! Workers claim blocks and decode them into row slots using their own
//! Tier-1 decoders. A slot can be reused after the transform takes or
//! passes its previous row.
//!
//! When the transform needs a row, it takes the decoded blocks from the
//! slot, decodes any unclaimed blocks itself, and waits for claimed blocks
//! to finish. It reports block outcomes in order, so samples, warnings and
//! errors match a single-threaded decode. If a requested row has already
//! been passed, or a later row holds its slot, the strip decodes it itself,
//! as on one thread, and workers skip its unclaimed blocks.
//!
//! Workers wait for work only while the transform runs. An executor may
//! run jobs in sequence. Workers scheduled before the transform decode
//! what they can and return; the transform handles the remaining blocks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::{Ctx, Input, Lane, Needs, Ops, block_planes, decode_block, store_block, taken};
use crate::Error;
use crate::limits::{clear_for, grow_exact};
use crate::tier1::{self, Faults, Room};
use crate::tile::{Band, Contribution};
use fearless_simd::Level as Isa;

/// The rows of code-blocks a feed holds beside its strip's own.
pub(crate) const SLOTS: usize = 2;

/// A row no slot holds.
const NONE: u32 = u32::MAX;

/// The jobs past the first unclaimed one a worker looks through for one it
/// can take.
const LOOK_AHEAD: usize = 256;

/// The samples of code-blocks to decode a thread is started for, at the
/// least: the largest code-block's. Starting a thread, tens of
/// microseconds, then costs no more than decoding about one such block,
/// however small a tile's code-blocks are.
const SAMPLES_PER_THREAD: u64 = 1 << 12;

/// The bytes a decode ahead's list takes for `blocks` code-blocks in `rows`
/// rows: each block's job and its claim, and each row's place in the order
/// and its first job.
pub(crate) fn list_bytes(blocks: u64, rows: u64) -> u64 {
    let job = (size_of::<Job>() + size_of::<bool>()) as u64;
    let row = (size_of::<(f64, u8, u32, u32)>() + size_of::<u32>()) as u64;
    blocks
        .saturating_mul(job)
        .saturating_add(rows.saturating_mul(row))
}

/// The bytes a feed's outcomes take for rows of `blocks` code-blocks: its
/// slots' and its spare's.
pub(crate) fn outcome_bytes(blocks: u64) -> u64 {
    (SLOTS as u64 + 1) * blocks * size_of::<Outcome>() as u64
}

/// The most a [`Mutex`] or [`Condvar`] takes beside itself: where the
/// standard library builds them on pthreads, as on Apple's systems, each
/// allocates its pthread lock when first used, 64 bytes on macOS. Counted
/// on every system, so that a limit holds on any.
const LOCK_BYTES: u64 = 64;

/// The locks a decode ahead shares among its jobs: the list's and the
/// condition workers wait on, and the transform's state and result the
/// decoder hands its jobs.
const SHARED_LOCKS: u64 = 4;

/// The bytes `feeds` feeds take themselves, beside their rows and outcomes,
/// with the row the transform has passed in each and the locks of their
/// slots and spare outcomes.
pub(crate) fn feed_bytes(feeds: u64) -> u64 {
    let locks = (SLOTS as u64 + 1) * LOCK_BYTES;
    feeds * ((size_of::<Feed<f32>>() + size_of::<u32>()) as u64 + locks)
}

/// The bytes the workers of a decode on `threads` threads take themselves,
/// with their locks, beside their Tier-1 decoders' buffers, and the locks
/// the jobs share.
pub(crate) fn worker_bytes(threads: usize) -> u64 {
    let worker = size_of::<Mutex<Worker>>() as u64 + LOCK_BYTES;
    (threads.saturating_sub(1) as u64)
        .saturating_mul(worker)
        .saturating_add(SHARED_LOCKS * LOCK_BYTES)
}

/// What decoding a code-block gave.
#[derive(Clone, Debug)]
enum Outcome {
    Pending,
    /// Left undecoded: no pass in the layers taken, or no bit-plane.
    Zero,
    Decoded(Faults),
}

/// A row of code-blocks a feed holds.
#[derive(Debug)]
struct Slot<T> {
    /// The row, or [`NONE`].
    row: u32,
    samples: Vec<T>,
    /// Its blocks not yet decoded.
    left: u32,
    /// Whether the transform has taken it.
    taken: bool,
    /// What decoding each block gave, from the first block column needed.
    outcomes: Vec<Outcome>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            row: NONE,
            samples: Vec::new(),
            left: 0,
            taken: false,
            outcomes: Vec::new(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A subband's rows of code-blocks, decoded ahead.
pub(crate) struct Feed<T: 'static> {
    band: Band,
    roi: u32,
    style: u8,
    factor: f32,
    ops: Option<&'static Ops<T>>,
    /// The code-block columns and rows the decode needs.
    cols: (u32, u32),
    rows: (u32, u32),
    /// Each row's first job in the list.
    first_job: Vec<u32>,
    slots: [Mutex<Slot<T>>; SLOTS],
    /// The outcomes of the row the transform last took, swapped with a
    /// slot's as it takes the next, so that neither is allocated again.
    spare: Mutex<Vec<Outcome>>,
}

impl<T: Lane> Default for Feed<T> {
    fn default() -> Self {
        Self {
            band: Band::default(),
            roi: 0,
            style: 0,
            factor: 0.0,
            ops: None,
            cols: (0, 0),
            rows: (0, 0),
            first_job: Vec::new(),
            slots: std::array::from_fn(|_| Mutex::new(Slot::default())),
            spare: Mutex::new(Vec::new()),
        }
    }
}

/// A job: one code-block of a feed of sample type `lane`.
#[derive(Clone, Copy, Debug)]
struct Job {
    lane: u8,
    feed: u32,
    row: u32,
    col: u32,
}

/// What the workers and the transform share of the list.
#[derive(Debug, Default)]
struct Sched {
    claimed: Vec<bool>,
    /// The first job not claimed.
    first: usize,
    /// For each feed of each sample type, the row below which the
    /// transform has passed.
    passed: [Vec<u32>; 3],
    /// Whether the transform is running, and whether it has finished.
    running: bool,
    done: bool,
    /// Whether a thread panicked decoding a code-block it claimed, which
    /// its row then waits for in vain.
    failed: bool,
}

/// A worker's Tier-1 decoder and contributions.
struct Worker {
    t1: tier1::Decoder,
    gather: Vec<Contribution>,
}

/// What workers decode code-blocks from.
#[derive(Clone, Copy)]
pub(crate) struct Shared<'a> {
    pub(crate) input: Input<'a>,
    pub(crate) cancel: Option<&'a AtomicBool>,
    pub(crate) level: Isa,
}

/// The decode ahead of a tile's line-based components, kept by a decoder
/// between decodes.
#[derive(Default)]
pub(crate) struct Ahead {
    #[cfg(test)]
    /// Runs after one worker block is decoded and the next is claimed,
    /// before that next block completes, to coordinate cancellation tests.
    pub(crate) worker_block_done: Option<Box<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    /// Runs once the transform has marked its scheduler running.
    pub(crate) transform_started: Option<Box<dyn Fn() + Send + Sync>>,
    pub(crate) feeds16: Vec<Feed<i16>>,
    pub(crate) feeds32: Vec<Feed<i32>>,
    pub(crate) feeds_f: Vec<Feed<f32>>,
    /// The feeds of each sample type a tile lays out.
    used: [usize; 3],
    jobs: Vec<Job>,
    /// Every row of the feeds in use: where it starts among its feed's
    /// rows, its sample type, feed and row.
    order: Vec<(f64, u8, u32, u32)>,
    sched: Mutex<Sched>,
    wake: Condvar,
    workers: Vec<Mutex<Worker>>,
    /// The samples of the code-blocks listed that have passes to decode.
    samples: u64,
}

impl Ahead {
    /// Storage retained between decodes, including workers no longer used.
    pub(crate) fn held_bytes(&self) -> u64 {
        use crate::limits::held;
        fn feeds<T>(feeds: &Vec<Feed<T>>) -> u64 {
            held(feeds)
                + feeds
                    .iter()
                    .map(|f| {
                        held(&f.first_job)
                            + held(&lock(&f.spare))
                            + f.slots
                                .iter()
                                .map(|s| {
                                    let s = lock(s);
                                    held(&s.samples) + held(&s.outcomes) + LOCK_BYTES
                                })
                                .sum::<u64>()
                            + LOCK_BYTES
                    })
                    .sum::<u64>()
        }
        let sched = lock(&self.sched);
        feeds(&self.feeds16)
            + feeds(&self.feeds32)
            + feeds(&self.feeds_f)
            + held(&self.jobs)
            + held(&self.order)
            + held(&sched.claimed)
            + sched.passed.iter().map(held).sum::<u64>()
            + held(&self.workers)
            + self
                .workers
                .iter()
                .map(|w| {
                    let w = lock(w);
                    w.t1.held_bytes() + held(&w.gather) + LOCK_BYTES
                })
                .sum::<u64>()
            + SHARED_LOCKS * LOCK_BYTES
    }

    /// Starts laying out a tile's decode ahead of `feeds` feeds of each
    /// sample type, every feed idle until it is given a strip.
    pub(crate) fn begin(&mut self, feeds: [usize; 3]) -> Result<(), Error> {
        self.used = [0; 3];
        size(&mut self.feeds16, feeds[0])?;
        size(&mut self.feeds32, feeds[1])?;
        size(&mut self.feeds_f, feeds[2])?;
        idle(&mut self.feeds16);
        idle(&mut self.feeds32);
        idle(&mut self.feeds_f);
        Ok(())
    }

    /// Gives feed `index` of its sample type a strip of `band`, of
    /// code-block columns `cols` and subband rows `rows` needed, giving the
    /// index. A strip keeps its feed whatever the levels discarded, so that
    /// the rows they swap stay their size and are not allocated again.
    #[expect(
        clippy::too_many_arguments,
        reason = "a sub-band's geometry and dequantisation, read once from the tile"
    )]
    pub(crate) fn add_feed<T: Lane>(
        &mut self,
        index: u32,
        band: Band,
        roi: u32,
        style: u8,
        factor: f32,
        ops: &'static Ops<T>,
        cols: (u32, u32),
        rows: (u32, u32),
    ) -> Result<u32, Error> {
        let lane = usize::from(T::LANE);
        let i = index as usize;
        self.used[lane] = self.used[lane].max(i + 1);
        let feed = &mut T::feeds_mut(self)[i];
        let ycb = u32::from(band.ycb);
        let k = if rows.0 >= rows.1 {
            (0, 0)
        } else {
            let k0 = (rows.0 >> ycb).saturating_sub(band.by0);
            let k1 = (((rows.1 - 1) >> ycb).saturating_sub(band.by0) + 1).min(band.bh);
            (k0, k1)
        };
        // A window holding no code-block, its first past its last where it
        // lies past the subband's, decodes nothing.
        let (cols, rows) = if cols.0 < cols.1 && k.0 < k.1 {
            (cols, k)
        } else {
            ((0, 0), (0, 0))
        };
        feed.rows = rows;
        feed.band = band;
        feed.roi = roi;
        feed.style = style;
        feed.factor = factor;
        feed.ops = Some(ops);
        feed.cols = cols;
        // Room in every slot, and in the spare outcomes, for any row of the
        // subband, made here rather than when a row is first decoded ahead,
        // which depends on how the threads run.
        let blocks = (cols.1 - cols.0) as usize;
        let len = full_row(&band);
        for slot in &mut feed.slots {
            let s = slot.get_mut().unwrap_or_else(PoisonError::into_inner);
            s.row = NONE;
            s.left = 0;
            s.taken = false;
            grow_exact(&mut s.samples, len, T::default())?;
            clear_for(&mut s.outcomes, blocks)?;
        }
        let spare = feed.spare.get_mut().unwrap_or_else(PoisonError::into_inner);
        clear_for(spare, blocks)?;
        Ok(index)
    }

    /// Lists every code-block of the feeds added, in the order their rows
    /// are needed; gives the room any of the blocks of `input` listed
    /// needs, which may fall to any thread, and the most contributions a
    /// block listed has.
    pub(crate) fn plan(&mut self, input: &Input<'_>) -> Result<(Room, usize), Error> {
        let used = self.used;
        let tallies = [
            tally(&self.feeds16[..used[0]]),
            tally(&self.feeds32[..used[1]]),
            tally(&self.feeds_f[..used[2]]),
        ];
        let rows = tallies.iter().map(|t| t.0).sum();
        let blocks = tallies.iter().map(|t| t.1).sum();
        clear_for(&mut self.order, rows)?;
        rows_of(0, &mut self.feeds16[..used[0]], &mut self.order)?;
        rows_of(1, &mut self.feeds32[..used[1]], &mut self.order)?;
        rows_of(2, &mut self.feeds_f[..used[2]], &mut self.order)?;
        // No two rows compare equal, so an unstable sort orders them as a
        // stable one would, without the scratch a stable sort allocates.
        self.order.sort_unstable_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then((a.1, a.2, a.3).cmp(&(b.1, b.2, b.3)))
        });
        clear_for(&mut self.jobs, blocks)?;
        for &(_, lane, feed, row) in &self.order {
            let f = feed as usize;
            let (cols, first) = match lane {
                0 => (self.feeds16[f].cols, &mut self.feeds16[f].first_job),
                1 => (self.feeds32[f].cols, &mut self.feeds32[f].first_job),
                _ => (self.feeds_f[f].cols, &mut self.feeds_f[f].first_job),
            };
            first.push(self.jobs.len() as u32);
            for col in cols.0..cols.1 {
                self.jobs.push(Job {
                    lane,
                    feed,
                    row,
                    col,
                });
            }
        }
        let sched = self.sched.get_mut().unwrap_or_else(PoisonError::into_inner);
        clear_for(&mut sched.claimed, self.jobs.len())?;
        sched.claimed.resize(self.jobs.len(), false);
        sched.first = 0;
        for (lane, passed) in sched.passed.iter_mut().enumerate() {
            clear_for(passed, used[lane])?;
            passed.resize(used[lane], 0);
        }
        sched.running = false;
        sched.done = false;
        sched.failed = false;
        let mut room = Room::default();
        let mut contributions = 0;
        self.samples = 0;
        for job in &self.jobs {
            let (band, roi, style) = match job.lane {
                0 => self.feeds16[job.feed as usize].block_style(),
                1 => self.feeds32[job.feed as usize].block_style(),
                _ => self.feeds_f[job.feed as usize].block_style(),
            };
            let cb = &input.tile.blocks[(band.blocks + job.row * band.bw + job.col) as usize];
            let mut needs = Needs::default();
            if cb.passes > 0 {
                for c in taken(input, cb) {
                    needs.add(c);
                }
            }
            contributions = contributions.max(needs.count);
            // Room for the decoder the block goes to, where it is decoded:
            // with passes and bit-planes, as decode_block decodes it.
            let Some(planes) = block_planes(&band, cb, roi) else {
                continue;
            };
            if needs.passes == 0 {
                continue;
            }
            self.samples += u64::from(cb.rect.width()) * u64::from(cb.rect.height());
            needs.room(&mut room, cb, planes, style);
        }
        Ok((room, contributions))
    }

    /// Readies workers for `threads` threads in all, each with `room` and
    /// room for `contributions` contributions.
    pub(crate) fn ready(
        &mut self,
        threads: usize,
        level: Isa,
        room: &Room,
        contributions: usize,
    ) -> Result<(), Error> {
        let workers = threads.saturating_sub(1);
        self.workers
            .try_reserve_exact(workers.saturating_sub(self.workers.len()))?;
        while self.workers.len() < workers {
            self.workers.push(Mutex::new(Worker {
                t1: tier1::Decoder::new(level),
                gather: Vec::new(),
            }));
        }
        for worker in &mut self.workers[..workers] {
            let worker = worker.get_mut().unwrap_or_else(PoisonError::into_inner);
            worker.t1.reserve(room)?;
            clear_for(&mut worker.gather, contributions)?;
        }
        Ok(())
    }

    /// The threads, of the `threads` a decode may spread over, that the
    /// tile planned starts: the transform's, and a worker for each
    /// [`SAMPLES_PER_THREAD`] samples of code-blocks it decodes, no more
    /// than it has code-blocks. A decode is the same on any number.
    pub(crate) fn threads_for(&self, threads: usize) -> usize {
        let workers = usize::try_from(self.samples / SAMPLES_PER_THREAD).unwrap_or(usize::MAX);
        threads
            .min(self.jobs.len().saturating_add(1))
            .min(workers.saturating_add(1))
    }

    /// Marks the transform running, so that workers wait for the work it
    /// frees, until the guard given is dropped, the transform finished or
    /// unwound by a panic, which lets them return.
    pub(crate) fn start(&self) -> Running<'_> {
        lock(&self.sched).running = true;
        self.wake.notify_all();
        #[cfg(test)]
        if let Some(started) = &self.transform_started {
            started();
        }
        Running(self)
    }

    /// Worker `i`'s loop: claims code-blocks and decodes them until the
    /// transform finishes, or, while it has not started, until there is
    /// none it can claim.
    pub(crate) fn work(&self, i: usize, shared: &Shared<'_>) {
        let Some(worker) = self.workers.get(i) else {
            return;
        };
        let mut worker = lock(worker);
        let worker = &mut *worker;
        #[cfg(test)]
        let mut decoded = false;
        loop {
            // Hold the scheduler lock only while claiming or waiting for work.
            // Decoding outside it lets other workers and the transform advance.
            let job = {
                let mut sched = lock(&self.sched);
                loop {
                    if sched.done || shared.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
                        return;
                    }
                    if let Some(job) = self.claim(&mut sched) {
                        break job;
                    }
                    // A worker scheduled before the transform must return
                    // when blocked, so a sequential executor can eventually
                    // run the transform job.
                    if !sched.running {
                        return;
                    }
                    sched = self
                        .wake
                        .wait(sched)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            #[cfg(test)]
            if decoded && let Some(done) = &self.worker_block_done {
                done();
            }
            self.decode(job, &mut worker.t1, &mut worker.gather, shared);
            #[cfg(test)]
            {
                decoded = true;
            }
        }
    }

    /// The first job, within [`LOOK_AHEAD`] of the first unclaimed one,
    /// whose row holds a slot or can take one, claimed; jobs of rows the
    /// transform has passed are passed over.
    fn claim(&self, sched: &mut Sched) -> Option<Job> {
        while sched.first < self.jobs.len() && sched.claimed[sched.first] {
            sched.first += 1;
        }
        // Look past jobs whose rows cannot take a slot yet, for any row
        // that holds a slot or can take one.
        let end = (sched.first + LOOK_AHEAD).min(self.jobs.len());
        for j in sched.first..end {
            if sched.claimed[j] {
                continue;
            }
            let job = self.jobs[j];
            let passed = sched.passed[usize::from(job.lane)][job.feed as usize];
            if job.row < passed {
                self.pass_over(sched, j);
                continue;
            }
            let held = match job.lane {
                0 => self.feeds16[job.feed as usize].hold(job.row, passed),
                1 => self.feeds32[job.feed as usize].hold(job.row, passed),
                _ => self.feeds_f[job.feed as usize].hold(job.row, passed),
            };
            if held {
                sched.claimed[j] = true;
                return Some(job);
            }
        }
        None
    }

    /// Claims job `j`, of a row the transform decodes itself or has passed,
    /// never to be decoded ahead: counted off its row, were it in a slot,
    /// so that the slot frees once the row's claimed blocks are decoded.
    fn pass_over(&self, sched: &mut Sched, j: usize) {
        sched.claimed[j] = true;
        let job = self.jobs[j];
        match job.lane {
            0 => self.feeds16[job.feed as usize].forget(job.row),
            1 => self.feeds32[job.feed as usize].forget(job.row),
            _ => self.feeds_f[job.feed as usize].forget(job.row),
        }
    }

    /// Decodes `job` with `t1` into its row's slot.
    fn decode(
        &self,
        job: Job,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
    ) {
        let _unwinding = Failing(self);
        let f = job.feed as usize;
        match job.lane {
            0 => self.feeds16[f].decode(job, t1, gather, shared),
            1 => self.feeds32[f].decode(job, t1, gather, shared),
            _ => self.feeds_f[f].decode(job, t1, gather, shared),
        }
        // Through the list's lock, so that the transform, waiting for the
        // row under it, cannot miss the block.
        drop(lock(&self.sched));
        self.wake.notify_all();
    }

    /// Swaps decoded row `k` of `feed` into the strip's `samples`. Decodes
    /// the row's unclaimed blocks with the transform's Tier-1 decoder and
    /// waits for claimed ones. Reports all block outcomes in single-threaded
    /// order. Returns false if the strip must decode the row itself.
    pub(crate) fn take<T: Lane>(
        &self,
        feed: u32,
        k: u32,
        samples: &mut Vec<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<bool, Error> {
        let (lane, f) = (usize::from(T::LANE), feed as usize);
        let Some(fd) = T::feeds(self).get(f) else {
            return Ok(false);
        };
        if k < fd.rows.0 || k >= fd.rows.1 {
            return Ok(false);
        }
        let shared = Shared {
            input: Input {
                data: ctx.data,
                tile: ctx.tile,
                layers: ctx.layers,
            },
            cancel: ctx.cancel,
            level: ctx.level,
        };
        let first = fd.first_job[(k - fd.rows.0) as usize] as usize;
        let blocks = (fd.cols.1 - fd.cols.0) as usize;
        let outcomes = loop {
            ctx.cancelled()?;
            let mut sched = lock(&self.sched);
            if sched.failed {
                // A block claimed will never be decoded: unwind as the
                // thread that claimed it did, rather than wait for it.
                drop(sched);
                panic!("a thread decoding code-blocks ahead panicked");
            }
            let passed = sched.passed[lane][f];
            let mut slot = lock(&fd.slots[k as usize % SLOTS]);
            // Asked for again once passed, its slot then holding the strip's
            // last rows, or with its slot holding a later row: decoded by
            // the strip, as on one thread; its blocks no worker has claimed
            // are passed over.
            if k < passed || slot.row != NONE && slot.row > k {
                drop(slot);
                sched.passed[lane][f] = passed.max(k + 1);
                for j in first..first + blocks {
                    if !sched.claimed[j] {
                        self.pass_over(&mut sched, j);
                    }
                }
                drop(sched);
                self.wake.notify_all();
                return Ok(false);
            }
            if slot.row != k {
                if slot.left > 0 {
                    // An earlier row's blocks still to decode: those no
                    // worker has claimed decoded here, the rest waited for.
                    let j = slot.row;
                    drop(slot);
                    let at = fd.first_job[(j - fd.rows.0) as usize] as usize;
                    match (at..at + blocks).find(|&i| !sched.claimed[i]) {
                        Some(i) => {
                            sched.claimed[i] = true;
                            drop(sched);
                            fd.decode(self.jobs[i], ctx.t1, ctx.gather, &shared);
                        }
                        None => drop(
                            self.wake
                                .wait(sched)
                                .unwrap_or_else(PoisonError::into_inner),
                        ),
                    }
                    continue;
                }
                drop(slot);
                // Free, or holding an earlier row the transform passed over.
                fd.hold(k, k);
                continue;
            }
            if slot.left == 0 {
                let mut outcomes = lock(&fd.spare);
                std::mem::swap(&mut slot.samples, samples);
                std::mem::swap(&mut slot.outcomes, &mut outcomes);
                slot.taken = true;
                drop(slot);
                sched.passed[lane][f] = passed.max(k + 1);
                drop(sched);
                self.wake.notify_all();
                break outcomes;
            }
            drop(slot);
            // Decode a block of the row no worker has claimed, or wait for
            // those workers have.
            match (first..first + blocks).find(|&j| !sched.claimed[j]) {
                Some(j) => {
                    sched.claimed[j] = true;
                    drop(sched);
                    fd.decode(self.jobs[j], ctx.t1, ctx.gather, &shared);
                }
                None => drop(
                    self.wake
                        .wait(sched)
                        .unwrap_or_else(PoisonError::into_inner),
                ),
            }
        };
        // What each block gave, in order, as decoding it here would have.
        for outcome in outcomes.iter() {
            ctx.cancelled()?;
            match outcome {
                Outcome::Decoded(faults) => ctx.report(*faults)?,
                Outcome::Zero | Outcome::Pending => {}
            }
        }
        Ok(true)
    }
}

/// The transform running, from [`Ahead::start`]; dropped, it marks the
/// transform finished, so that the workers return.
pub(crate) struct Running<'a>(&'a Ahead);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        lock(&self.0.sched).done = true;
        self.0.wake.notify_all();
    }
}

/// A code-block being decoded ahead; dropped as a panic unwinds, it marks
/// the decode failed, so that the transform does not wait for the block.
struct Failing<'a>(&'a Ahead);

impl Drop for Failing<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(&self.0.sched).failed = true;
            self.0.wake.notify_all();
        }
    }
}

/// The samples of a full row of `band`'s code-blocks: room for any of its
/// rows, so that the rows a strip and its feed swap never grow.
pub(crate) fn full_row(band: &Band) -> usize {
    let rows = (1u32 << band.ycb).min(band.rect.height());
    rows as usize * band.rect.width() as usize
}

/// Lengthens `feeds` to `n` where it is shorter, taking only the room that
/// needs.
fn size<T: Lane>(feeds: &mut Vec<Feed<T>>, n: usize) -> Result<(), Error> {
    if feeds.len() < n {
        feeds.try_reserve_exact(n - feeds.len())?;
        feeds.resize_with(n, Feed::default);
    }
    Ok(())
}

/// The rows and code-blocks `feeds` need.
fn tally<T>(feeds: &[Feed<T>]) -> (usize, usize) {
    feeds.iter().fold((0, 0), |(rows, blocks), f| {
        let k = (f.rows.1 - f.rows.0) as usize;
        (rows + k, blocks + k * (f.cols.1 - f.cols.0) as usize)
    })
}

/// Leaves every feed with no code-block to decode.
fn idle<T>(feeds: &mut [Feed<T>]) {
    for feed in feeds {
        feed.cols = (0, 0);
        feed.rows = (0, 0);
    }
}

/// Adds every row of `feeds`, of sample type `lane`, to `order`, each by
/// where its first line lies among its feed's rows the decode needs.
fn rows_of<T>(
    lane: u8,
    feeds: &mut [Feed<T>],
    order: &mut Vec<(f64, u8, u32, u32)>,
) -> Result<(), Error> {
    for (f, feed) in feeds.iter_mut().enumerate() {
        let (k0, k1) = feed.rows;
        clear_for(&mut feed.first_job, (k1 - k0) as usize)?;
        let lines = f64::from((k1 - k0).max(1));
        for k in k0..k1 {
            order.push((f64::from(k - k0) / lines, lane, f as u32, k));
        }
    }
    Ok(())
}

impl<T> Feed<T> {
    /// Its subband, region-of-interest shift and code-block style.
    fn block_style(&self) -> (Band, u32, u8) {
        (self.band, self.roi, self.style)
    }
}

impl<T: Lane> Feed<T> {
    /// Whether row `row`'s slot holds it, giving it the slot where the slot
    /// is free: never used, or holding a row decoded and taken, or below
    /// `passed`.
    fn hold(&self, row: u32, passed: u32) -> bool {
        let mut slot = lock(&self.slots[row as usize % SLOTS]);
        if slot.row == row {
            return true;
        }
        let free = slot.row == NONE || slot.left == 0 && (slot.taken || slot.row < passed);
        if !free {
            return false;
        }
        // Never allocates: add_feed gave every slot a full row's room, and
        // the strip's rows swapped into the slots have it too.
        let len = full_row(&self.band);
        slot.samples.resize(len, T::default());
        let blocks = (self.cols.1 - self.cols.0) as usize;
        slot.row = row;
        slot.left = blocks as u32;
        slot.taken = false;
        slot.outcomes.clear();
        slot.outcomes.resize(blocks, Outcome::Pending);
        true
    }

    /// Counts a block of row `row` off it, never to be decoded, where its
    /// slot holds the row.
    fn forget(&self, row: u32) {
        let mut slot = lock(&self.slots[row as usize % SLOTS]);
        if slot.row == row {
            slot.left -= 1;
        }
    }

    /// Decodes the code-block of `job` with `t1` into its row's slot.
    fn decode(
        &self,
        job: Job,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
    ) {
        let band = self.band;
        let cb = &shared.input.tile.blocks[(band.blocks + job.row * band.bw + job.col) as usize];
        let outcome = match decode_block(t1, gather, &shared.input, &band, cb, self.roi, self.style)
        {
            Some(faults) => Outcome::Decoded(faults),
            None => Outcome::Zero,
        };
        let ycb = u32::from(band.ycb);
        let y0 = ((band.by0 + job.row) << ycb).max(band.rect.y0);
        let place = (
            (cb.rect.x0 - band.rect.x0) as usize,
            (cb.rect.y0 - y0) as usize,
            cb.rect.width() as usize,
            cb.rect.height() as usize,
        );
        let mut slot = lock(&self.slots[job.row as usize % SLOTS]);
        debug_assert_eq!(
            slot.row, job.row,
            "the slot of a claimed block was given to another row"
        );
        if let Some(ops) = self.ops {
            store_block(
                &mut slot.samples,
                band.rect.width() as usize,
                place,
                matches!(outcome, Outcome::Decoded(_)),
                t1,
                self.roi,
                self.factor,
                ops,
                shared.level,
            );
        }
        slot.outcomes[(job.col - self.cols.0) as usize] = outcome;
        slot.left -= 1;
    }
}

#[cfg(test)]
mod tests;
