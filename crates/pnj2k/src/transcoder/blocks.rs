//! A tile's code-blocks transcoded ([`block`]), on the caller's thread or
//! spread over an executor's.
//!
//! Every block is transcoded alone, from the data and the tile's layout,
//! into the lists of the worker that took it; what each block became is
//! then gathered in the blocks' order. Nothing a block gives depends on
//! which worker took it or when, so the packets written from the lists are
//! the same on any number of threads.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::Layers;
use super::block::{self, BlockIn, Lists, Out};
use crate::encoder::ht::Coder;
use crate::executor::Executor;
use crate::tier1;
use crate::tile::{Band, Contribution, Tile};
use crate::{Error, Warning, limits};

/// The samples of code-blocks a thread is given a job for, at the least:
/// a tile of fewer for each thread is transcoded on fewer threads, and one
/// of fewer than twice this on the caller's alone.
///
/// A transcode takes about as long over a sample as an encode codes one,
/// and the encoder's measure holds for it: a started thread costs some
/// twenty microseconds, and on images of 64 to 192 samples a side a job
/// for every 16,384 samples was never slower than the caller's thread
/// alone.
const SAMPLES_PER_JOB: u64 = 1 << 14;

/// The most blocks a job takes at once from those left.
const MOST_AT_ONCE: usize = 8;

/// The takings of blocks each thread has in a tile, at the least, where its
/// blocks allow: fewer, and the threads that finish first have nothing
/// left to take from the last.
const TAKES_PER_THREAD: usize = 8;

/// A subband of the tile being swept, with what its code-blocks share.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lane {
    pub(super) band: Band,
    /// Where its first block comes in the sweep.
    pub(super) first: usize,
    /// Its tile-component's Part 1 code-block style, wavelet and
    /// region-of-interest shift.
    pub(super) style: u8,
    pub(super) reversible: bool,
    pub(super) roi_shift: u8,
    /// How far the output lowers that shift ([`block::lowered`]).
    pub(super) shift_down: u8,
    /// Its decomposition level.
    pub(super) level: u32,
}

/// What every block of a sweep shares: the tile's code-blocks, by subband
/// in the order the tile lays its subbands out, and how they are
/// transcoded.
pub(super) struct Sweep<'a> {
    pub(super) tile: &'a Tile,
    /// The subbands that have code-blocks.
    pub(super) lanes: &'a [Lane],
    /// The blocks of every lane.
    pub(super) blocks: usize,
    pub(super) data: &'a [u8],
    pub(super) layers: Layers,
    /// The layers written.
    pub(super) out_layers: u16,
    /// The magnitude bound, as [`TranscodeParams::magnitude_bound`] gives
    /// it, taken down to one CAP can say.
    ///
    /// [`TranscodeParams::magnitude_bound`]: super::TranscodeParams::magnitude_bound
    pub(super) bound: Option<u8>,
    /// The tile, for what a fault is reported against.
    pub(super) t: u32,
    /// Whether the transcode is strict: its codestream was parsed in
    /// [`Mode::Strict`](crate::Mode::Strict).
    pub(super) strict: bool,
    /// What the transcode has written before the tile, and the most it may
    /// write with the tile's code-blocks' HT bytes
    /// ([`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes)).
    pub(super) written: u64,
    pub(super) limit: u64,
    /// What the tile's code-blocks' lists hold, as they are transcoded.
    pub(super) ht_bytes: AtomicU64,
}

/// What the transcode's limit counts of what it writes: the bytes of the
/// HT code-blocks and the packets made of them, and then the output.
pub(super) const WRITTEN: &str = "bytes of HT code-blocks and packets a transcode writes";

/// What the code-blocks transcoded came to, for the report and CAP.
#[derive(Clone, Debug, Default)]
pub(super) struct Tally {
    pub(super) code_blocks: u64,
    pub(super) passes_dropped: u64,
    pub(super) code_blocks_dropping: u64,
    pub(super) extra_ht_sets: u64,
    pub(super) code_blocks_inexact: u64,
    /// The code-blocks a lenient transcode found damaged and coded again
    /// ([`Out::faults`]).
    pub(super) faulty: u64,
    /// Whether any block takes two HT sets.
    pub(super) multi: bool,
    /// The widest cleanup pass of each kind of subband, by bit-planes
    /// below Mb and by bits of a magnitude ([`block::Stats`]), with the
    /// kind: whether it is reversible, and its decomposition level.
    pub(super) widest: Vec<(u32, u32, bool, u32)>,
}

impl Tally {
    fn add(&mut self, stats: &block::Stats, reversible: bool, level: u32) {
        self.code_blocks += 1;
        self.passes_dropped += u64::from(stats.passes_dropped);
        self.code_blocks_dropping += u64::from(stats.passes_dropped > 0);
        self.extra_ht_sets += u64::from(stats.sets.saturating_sub(1));
        self.code_blocks_inexact += u64::from(stats.inexact);
        self.multi |= stats.sets > 1;
        if stats.cleanup_planes > 0 {
            self.widen(stats.cleanup_planes, stats.cleanup_bits, reversible, level);
        }
    }

    fn widen(&mut self, planes: u32, bits: u32, reversible: bool, level: u32) {
        match self
            .widest
            .iter_mut()
            .find(|e| (e.2, e.3) == (reversible, level))
        {
            Some(e) => (e.0, e.1) = (e.0.max(planes), e.1.max(bits)),
            None => self.widest.push((planes, bits, reversible, level)),
        }
    }

    /// Takes in what `other` counted, leaving it empty.
    fn take(&mut self, other: &mut Self) {
        self.code_blocks += other.code_blocks;
        self.passes_dropped += other.passes_dropped;
        self.code_blocks_dropping += other.code_blocks_dropping;
        self.extra_ht_sets += other.extra_ht_sets;
        self.code_blocks_inexact += other.code_blocks_inexact;
        self.faulty += other.faulty;
        self.multi |= other.multi;
        for &(planes, bits, reversible, level) in &other.widest {
            self.widen(planes, bits, reversible, level);
        }
        other.clear();
    }

    fn clear(&mut self) {
        self.code_blocks = 0;
        self.passes_dropped = 0;
        self.code_blocks_dropping = 0;
        self.extra_ht_sets = 0;
        self.code_blocks_inexact = 0;
        self.faulty = 0;
        self.multi = false;
        self.widest.clear();
    }
}

/// What one thread transcodes code-blocks with, kept from transcode to
/// transcode.
#[derive(Debug)]
pub(super) struct Worker {
    t1: tier1::Decoder,
    coder: Coder,
    scratch: block::Scratch,
    /// The blocks it transcoded in the last sweep.
    pub(super) lists: Lists,
    /// Each block it transcoded in a sweep spread over threads, by its
    /// index in the tile, and what it became.
    done: Vec<(u32, Out)>,
    tally: Tally,
    /// The crew's [`Crew::fail_at`], for the tests.
    #[cfg(test)]
    fail_at: Vec<usize>,
}

impl Worker {
    fn new(level: fearless_simd::Level) -> Self {
        Self {
            t1: tier1::Decoder::new(level),
            // A transcode reads no error: it codes every pass a set has.
            coder: Coder::at(Some(level)).unmeasured(),
            scratch: block::Scratch::new(level),
            lists: Lists::default(),
            done: Vec::new(),
            tally: Tally::default(),
            #[cfg(test)]
            fail_at: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.lists.clear();
        self.done.clear();
        self.tally.clear();
    }
}

/// The workers of the threads a transcode is spread over, the first the
/// caller's, kept from transcode to transcode.
#[derive(Debug)]
pub(super) struct Crew {
    workers: Vec<Worker>,
    level: fearless_simd::Level,
    /// Whether, for the tests, a sweep is spread over every thread its
    /// executor has, however few its samples.
    #[cfg(test)]
    pub(super) every: bool,
    /// Blocks, by index in their tile, that are to fail, for the tests,
    /// each with a fault naming the block as its tile ([`failure`]).
    #[cfg(test)]
    pub(super) fail_at: Vec<usize>,
}

impl Crew {
    pub(super) fn new(level: fearless_simd::Level) -> Self {
        Self {
            workers: vec![Worker::new(level)],
            level,
            #[cfg(test)]
            every: false,
            #[cfg(test)]
            fail_at: Vec::new(),
        }
    }

    /// The workers, whose lists the blocks' [`Out::list`] names.
    pub(super) fn workers(&self) -> &[Worker] {
        &self.workers
    }

    /// The jobs a sweep of `blocks` blocks, of `samples` samples together,
    /// is spread over: one for each of the executor's threads that has
    /// [`SAMPLES_PER_JOB`] samples to transcode, and no more than it has
    /// blocks. One, the caller's thread with no job made, with no
    /// executor.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "the tests set, on it, a switch that changes the answer"
        )
    )]
    fn jobs(&self, blocks: usize, samples: u64, executor: Option<&dyn Executor>) -> usize {
        let Some(executor) = executor else {
            return 1;
        };
        let worth = usize::try_from(samples / SAMPLES_PER_JOB).unwrap_or(usize::MAX);
        #[cfg(test)]
        let worth = if self.every { usize::MAX } else { worth };
        executor.threads().min(worth).min(blocks).max(1)
    }

    /// Transcodes every block of `sweep` and puts what each became in
    /// `outs`, by its index in the tile, and what they came to in `tally`:
    /// on the caller's thread, or spread over `executor`'s where it has
    /// more and the tile's blocks are worth them. Each is the same either
    /// way.
    ///
    /// What the threads past the first reserve counts against `limit`
    /// ([`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes)):
    /// a code-block decoder's buffers and the magnitudes of the largest
    /// block, in 64 bits where the sweep's blocks may take them
    /// ([`work`](Sweep::work)).
    ///
    /// # Errors
    ///
    /// The error of the first block, in the sweep's order, that fails, as
    /// one thread gives it, or [`Error::LimitExceeded`] at the first that
    /// takes what the transcode writes past the sweep's limit, whichever
    /// comes first: threads that pass that limit stop, and the caller's
    /// thread finds which again from the start, so that the error is one
    /// thread's on any number. [`Error::LimitExceeded`] where what the
    /// threads reserve passes `limit`. [`Error::OutOfMemory`] where the
    /// system refuses a worker. [`Error::InvalidRequest`] for an executor
    /// that returns with a job not run to its end.
    pub(super) fn run(
        &mut self,
        sweep: &Sweep<'_>,
        outs: &mut [Out],
        tally: &mut Tally,
        executor: Option<&dyn Executor>,
        limit: u64,
    ) -> Result<(), Error> {
        let (samples, largest, wide) = sweep.work();
        let jobs = self.jobs(sweep.blocks, samples, executor);
        let reserved = (jobs as u64 - 1).saturating_mul(thread_bytes(largest, wide));
        if reserved > 0 {
            limits::check(
                "bytes of code-block working memory for a transcode's threads",
                reserved,
                limit,
            )?;
        }
        if self.workers.len() < jobs {
            self.workers.try_reserve_exact(jobs - self.workers.len())?;
            let level = self.level;
            self.workers.resize_with(jobs, || Worker::new(level));
        }
        let workers = &mut self.workers[..jobs];
        workers.iter_mut().for_each(Worker::clear);
        #[cfg(test)]
        for w in workers.iter_mut() {
            w.fail_at.clone_from(&self.fail_at);
        }
        if jobs < 2 {
            return sweep.one(&mut workers[0], outs, tally);
        }
        let executor = executor.expect("more jobs than one only on an executor");
        let shared = Shared {
            sweep,
            next: AtomicUsize::new(0),
            halt: AtomicUsize::new(usize::MAX),
            failed: Mutex::new(None),
            at_once: (sweep.blocks / (jobs * TAKES_PER_THREAD)).clamp(1, MOST_AT_ONCE),
            over: AtomicBool::new(false),
        };
        let cells: Vec<Mutex<&mut Worker>> = workers.iter_mut().map(Mutex::new).collect();
        executor.run(jobs, &|i| {
            // A job the executor runs twice, or one past those asked
            // for, finds its worker taken or none: the blocks are the
            // others'.
            if let Some(Ok(mut w)) = cells.get(i).map(Mutex::try_lock) {
                shared.work(&mut w);
            }
        });
        drop(cells);
        // Past the limit, the threads stop wherever they were; where one
        // thread would stop, and with what error, the caller's finds again
        // from the start, the threads' lists let go.
        if shared.over.into_inner() {
            for w in workers.iter_mut() {
                w.clear();
                w.lists = Lists::default();
            }
            sweep.ht_bytes.store(0, Ordering::Relaxed);
            return sweep.one(&mut workers[0], outs, tally);
        }
        let failed = shared
            .failed
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, e)) = failed {
            return Err(e);
        }
        if shared.next.into_inner() < sweep.blocks {
            return Err(Error::InvalidRequest(
                "the executor did not run the transcode's jobs to their end",
            ));
        }
        for (k, w) in workers.iter_mut().enumerate() {
            for (bi, o) in &w.done {
                outs[*bi as usize] = Out {
                    list: k as u32,
                    ..o.clone()
                };
            }
            tally.take(&mut w.tally);
        }
        Ok(())
    }
}

/// The failure of block `bi`, for the tests ([`Crew::fail_at`]).
#[cfg(test)]
pub(super) fn failure(bi: usize) -> Error {
    Error::Strict(Warning::TooManyPasses { tile: bi as u32 })
}

/// The bytes a thread reserves to transcode blocks of up to `largest`
/// samples, `(width, height)`: a code-block decoder's buffers
/// ([`tier1::Room::buffer_bytes`]), as a decode counts them for each of its
/// threads, and the magnitudes handed to the HT coder, 4 bytes a sample,
/// and 8 more where they may take 64 bits.
pub(super) fn thread_bytes((width, height): (u32, u32), wide: bool) -> u64 {
    let mut room = tier1::Room::default();
    room.add_shape(width, height);
    let each = size_of::<u32>() + if wide { size_of::<u64>() } else { 0 };
    let magnitudes = (u64::from(width) * u64::from(height)).saturating_mul(each as u64);
    room.buffer_bytes().saturating_add(magnitudes)
}

impl Sweep<'_> {
    /// Transcodes every block on the caller's thread, with `w`, each
    /// straight to its place in `outs`, counting what it came to in
    /// `tally`; and fails at the first block that fails, or that takes
    /// what the transcode writes past its limit.
    fn one(&self, w: &mut Worker, outs: &mut [Out], tally: &mut Tally) -> Result<(), Error> {
        for (_, lane, bi) in self.places(0, self.blocks) {
            let before = w.lists.bytes();
            if let Some(o) = self.stage(w, lane, bi)? {
                outs[bi] = o;
            }
            if let Some(total) = self.count(w.lists.bytes() - before) {
                return Err(Error::LimitExceeded {
                    what: WRITTEN,
                    value: total,
                    limit: self.limit,
                });
            }
        }
        tally.take(&mut w.tally);
        Ok(())
    }

    /// Counts `grown` more bytes in the tile's lists: what the transcode
    /// has then written, where that passes its limit.
    fn count(&self, grown: u64) -> Option<u64> {
        let ht_bytes = self.ht_bytes.fetch_add(grown, Ordering::Relaxed) + grown;
        let total = self.written.saturating_add(ht_bytes);
        (total > self.limit).then_some(total)
    }

    /// The samples of the sweep's blocks; the width and height of a block
    /// as large as any, each side the most any has; and whether any
    /// block's magnitudes may take 64 bits.
    fn work(&self) -> (u64, (u32, u32), bool) {
        let mut samples = 0u64;
        let (mut width, mut height) = (0, 0);
        let mut wide = false;
        for lane in self.lanes {
            let band = &lane.band;
            samples = samples.saturating_add(band.rect.area());
            width = width.max((1u32 << band.xcb).min(band.rect.width()));
            height = height.max((1u32 << band.ycb).min(band.rect.height()));
            wide |= band.mb + i32::from(lane.roi_shift) > 31;
        }
        (samples, (width, height), wide)
    }

    /// Each of the sweep's places from `from` to `to`, with its lane and
    /// its block's index in the tile.
    pub(super) fn places(
        &self,
        from: usize,
        to: usize,
    ) -> impl Iterator<Item = (usize, &Lane, usize)> {
        let mut l = self
            .lanes
            .partition_point(|lane| lane.first <= from)
            .saturating_sub(1);
        (from..to).map(move |p| {
            while l + 1 < self.lanes.len() && self.lanes[l + 1].first <= p {
                l += 1;
            }
            let lane = &self.lanes[l];
            (p, lane, lane.band.blocks as usize + (p - lane.first))
        })
    }

    /// Transcodes block `bi` of `lane` onto `w`'s lists, counting what it
    /// came to in `w`'s tally: what it became, where it holds a pass.
    fn stage(&self, w: &mut Worker, lane: &Lane, bi: usize) -> Result<Option<Out>, Error> {
        #[cfg(test)]
        if w.fail_at.contains(&bi) {
            return Err(failure(bi));
        }
        let cb = self.tile.blocks[bi];
        let s = &mut w.scratch;
        s.contributions.clear();
        s.contributions
            .extend(self.tile.block_contributions(&cb).copied());
        if s.contributions.is_empty() {
            return Ok(None);
        }
        let band = &lane.band;
        let planes = band.mb + i32::from(lane.roi_shift) - i32::from(cb.zero_planes);
        // Zero bit-planes that reach Mb and the shift leave the block none,
        // and its passes too many (T.800 B.10.5), of which a lenient decode
        // decodes none: the block is left out, as zeros.
        let Ok(planes @ 1..) = u32::try_from(planes) else {
            if self.strict {
                return Err(Error::Strict(Warning::TooManyPasses { tile: self.t }));
            }
            w.tally.faulty += 1;
            return Ok(Some(Out {
                faults: block::TOO_MANY_PASSES,
                ..Out::empty()
            }));
        };
        if s.contributions.last().is_some_and(|c| c.cut) {
            let blk = tier1::Block {
                width: cb.rect.width(),
                height: cb.rect.height(),
                orient: band.orient,
                style: lane.style,
                planes,
                top: planes + u32::from(cb.zero_planes),
                contributions: &s.contributions,
                strict: None,
            };
            settle_cut(&mut w.t1, self.data, &blk)?.apply(&mut s.contributions);
            if s.contributions.is_empty() {
                return Ok(None);
            }
        }
        s.passes.clear();
        s.passes.resize(usize::from(self.out_layers), 0);
        for ct in &s.contributions {
            let l = match self.layers {
                Layers::One => 0,
                _ => usize::from(ct.layer),
            };
            if let Some(n) = s.passes.get_mut(l) {
                *n += u32::from(ct.passes);
            }
        }
        for l in 1..s.passes.len() {
            s.passes[l] += s.passes[l - 1];
        }
        let blk = BlockIn {
            width: cb.rect.width(),
            height: cb.rect.height(),
            orient: band.orient,
            style: lane.style,
            planes,
            zero_planes: u32::from(cb.zero_planes),
            roi_shift: u32::from(lane.roi_shift),
            shift_down: u32::from(lane.shift_down),
            reversible: lane.reversible,
            tile: self.t,
            strict: self.strict,
            carry: false,
        };
        let zero_planes = block::lowered(&blk).zero_planes;
        // T.803's count of the bit-planes from Mb, and the bits 8.7.3
        // allows a magnitude, which lies within the planes below the zero
        // bit-planes.
        let bits = self.bound.map(|b| {
            let (b, rev, level) = (u32::from(b), lane.reversible, lane.level);
            block::bound_planes(b, rev, level).min(zero_planes + block::bound_bits(b, rev, level))
        });
        let (o, stats) = block::transcode(
            &blk,
            self.data,
            self.layers,
            bits,
            &mut w.t1,
            &mut w.coder,
            s,
            &mut w.lists,
        )?;
        w.tally.add(&stats, lane.reversible, lane.level);
        w.tally.faulty += u64::from(o.faults != 0);
        Ok(Some(o))
    }
}

/// What becomes of a code-block's last contribution, which the end of the
/// data or of its tile cut short ([`Contribution::cut`]): the passes of
/// its own a decode keeps ([`tier1::Decoder::decided_passes`]).
struct Settled(u32);

impl Settled {
    /// Makes the last of `contributions` one of the passes kept: a
    /// transcode codes again the passes a decode of its input gives, so
    /// that its output decodes as the input does. It keeps the bytes the
    /// data holds, which the passes before it in its segment read on into
    /// as a decode's do, even where it keeps no pass of its own, and stays
    /// cut, so that a strict decode holds it to no termination and its
    /// last byte to no rule, as one of the input does. One of no pass kept
    /// that begins a segment, which no pass reads, is left out.
    fn apply(self, contributions: &mut Vec<Contribution>) {
        if let Some(last) = contributions.last_mut() {
            if self.0 == 0 && last.new_segment {
                contributions.pop();
            } else {
                last.passes = self.0 as u16;
            }
        }
    }
}

/// The passes a decode keeps of `blk`'s last contribution, which the end
/// of the data cut short, decoding `blk` once by `t1`'s generic decoder.
fn settle_cut(
    t1: &mut tier1::Decoder,
    data: &[u8],
    blk: &tier1::Block<'_>,
) -> Result<Settled, Error> {
    let before: u32 = blk.contributions[..blk.contributions.len() - 1]
        .iter()
        .map(|c| u32::from(c.passes))
        .sum();
    let bytes: usize = blk.contributions.iter().map(|c| c.len as usize).sum();
    let segments = blk.contributions.iter().filter(|c| c.new_segment).count();
    let mut room = tier1::Room::default();
    room.add(blk.width, blk.height, bytes, segments.max(1), false, false);
    t1.reserve(&room)?;
    let kept = t1.decided_passes(data, blk);
    Ok(Settled(kept.saturating_sub(before)))
}

/// What the jobs of a sweep share.
struct Shared<'a> {
    sweep: &'a Sweep<'a>,
    /// The first place of the sweep that no job has taken.
    next: AtomicUsize,
    /// The first place that failed, past which no block is transcoded.
    halt: AtomicUsize,
    /// The first place that failed, and its error.
    failed: Mutex<Option<(usize, Error)>>,
    /// The blocks a job takes at once.
    at_once: usize,
    /// Whether what the transcode writes has passed its limit, which stops
    /// every job.
    over: AtomicBool,
}

impl Shared<'_> {
    /// One job: transcodes blocks until the sweep has none left to take.
    /// It waits for nothing, so the jobs may run at once, in turn or in any
    /// order, and any one of them alone transcodes the whole sweep.
    fn work(&self, w: &mut Worker) {
        let blocks = self.sweep.blocks;
        loop {
            let from = self.next.fetch_add(self.at_once, Ordering::Relaxed);
            if from >= blocks {
                break;
            }
            let to = (from + self.at_once).min(blocks);
            for (p, lane, bi) in self.sweep.places(from, to) {
                // The blocks before a failure are transcoded, so that the
                // first of the sweep to fail is found, as on one thread.
                if p >= self.halt.load(Ordering::Relaxed) || self.over.load(Ordering::Relaxed) {
                    return;
                }
                let before = w.lists.bytes();
                match self.sweep.stage(w, lane, bi) {
                    Ok(Some(o)) => w.done.push((bi as u32, o)),
                    Ok(None) => {}
                    Err(e) => {
                        self.fail(p, e);
                        return;
                    }
                }
                if self.sweep.count(w.lists.bytes() - before).is_some() {
                    self.over.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
    }

    /// Records that place `p` failed with `e`, unless one before it did.
    fn fail(&self, p: usize, e: Error) {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        if failed.as_ref().is_none_or(|(first, _)| p < *first) {
            *failed = Some((p, e));
        }
        self.halt.fetch_min(p, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(first: usize, blocks: u32) -> Lane {
        Lane {
            band: Band {
                blocks,
                ..Band::default()
            },
            first,
            style: 0,
            reversible: true,
            roi_shift: 0,
            shift_down: 0,
            level: 1,
        }
    }

    /// Each place of a sweep is its lane's block, from any place on.
    #[test]
    fn places_walk_the_lanes() {
        let tile = Tile::default();
        let lanes = [lane(0, 100), lane(3, 200), lane(10, 300)];
        let sweep = Sweep {
            tile: &tile,
            lanes: &lanes,
            blocks: 12,
            data: &[],
            layers: Layers::One,
            out_layers: 1,
            bound: None,
            t: 0,
            strict: false,
            written: 0,
            limit: u64::MAX,
            ht_bytes: AtomicU64::new(0),
        };
        let all: Vec<(usize, usize)> = sweep.places(0, 12).map(|(p, _, bi)| (p, bi)).collect();
        let want = [100, 101, 102, 200, 201, 202, 203, 204, 205, 206, 300, 301];
        assert_eq!(all, want.iter().copied().enumerate().collect::<Vec<_>>());
        for from in 0..12 {
            for to in from..=12 {
                let part: Vec<(usize, usize)> =
                    sweep.places(from, to).map(|(p, _, bi)| (p, bi)).collect();
                assert_eq!(part, all[from..to], "{from}..{to}");
            }
        }
    }

    /// The failure kept is the first in the sweep's order, whatever order
    /// the jobs met them in, and no block past it is taken.
    #[test]
    fn the_first_failure_is_kept() {
        let tile = Tile::default();
        let sweep = Sweep {
            tile: &tile,
            lanes: &[],
            blocks: 0,
            data: &[],
            layers: Layers::One,
            out_layers: 1,
            bound: None,
            t: 0,
            strict: false,
            written: 0,
            limit: u64::MAX,
            ht_bytes: AtomicU64::new(0),
        };
        let shared = Shared {
            sweep: &sweep,
            next: AtomicUsize::new(0),
            halt: AtomicUsize::new(usize::MAX),
            failed: Mutex::new(None),
            at_once: 1,
            over: AtomicBool::new(false),
        };
        for p in [40, 7, 20] {
            shared.fail(p, failure(p));
        }
        assert_eq!(shared.halt.load(Ordering::Relaxed), 7);
        let (p, e) = shared.failed.into_inner().unwrap().unwrap();
        assert_eq!((p, format!("{e:?}")), (7, format!("{:?}", failure(7))));
    }
}
