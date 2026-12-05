//! Decodes code-blocks on worker threads before the transform needs them.
//!
//! Each subband has a [`Feed`] with up to [`SLOTS`] rows of code-blocks,
//! in addition to the strip's own row. One list holds every subband's
//! rows, ordered by each row's position relative to its subband's
//! requested rows, which approximates the order the transform needs them.
//! Workers claim a row's code-blocks a few at a time and decode them into
//! the row's slot using their own Tier-1 decoders. A slot can be reused
//! after the transform takes or passes its previous row.
//!
//! When the transform needs a row, it takes the decoded blocks from the
//! slot, decodes any unclaimed blocks itself, and waits for claimed blocks
//! to finish, decoding blocks it claims of other rows meanwhile where
//! there are any. It reports block outcomes in order, so samples, warnings and
//! errors match a single-threaded decode. If a requested row has already
//! been passed, or a later row holds its slot, the strip decodes it itself,
//! as on one thread, and workers skip its unclaimed blocks.
//!
//! One lock guards the list and which row each slot holds. A thread takes
//! it once for each claim, and counts off the blocks it decoded before as
//! it does. A row's samples lie in [`Cells`], a few code-block columns
//! each, every cell with a lock of its own that a thread holds only to
//! store a block. A row's blocks are claimed from each cell in turn, so
//! that threads at work on one row seldom store into the same cell.
//!
//! No thread is woken for a block that leaves it nothing to do. The
//! transform is woken when the row it waits for is whole. A waiting worker
//! is woken by a worker whose claim leaves blocks to claim, so that as
//! many wake as there is work for, at the workers' cost. The transform
//! wakes one itself only where no worker is at work to do so, or where it
//! waits for the row. A wake-up is sent once the list's lock is let go, so
//! that the thread it wakes does not wake to wait for the lock, and each
//! is counted, so that no more are sent than there are workers waiting.
//!
//! A decode may run several transforms at once, a component's each
//! ([`relay`](super::relay)). Each takes the rows of its own subbands, and
//! those waiting for a row are woken together when one is whole.
//!
//! A tile may be decoded in two bands of its rows at once, each with
//! chains and an output thread of its own, on an executor whose threads
//! fall into groups that share a cache. Each band's strips have feeds of
//! their own, so each band has slots of its own and its rows are listed
//! by their place in its own sweep, and one list serves both. The two
//! feeds of a subband are tied ([`Ahead::twin`]): the rows of code-blocks
//! at the bands' edge, which both chains need, are listed once and
//! decoded once, into slots kept for them beside the others, and each
//! chain takes them from there ([`Ahead::take_edge`]). A job claims rows
//! of its own band first, and another band's only when its own has none
//! within reach, so that most rows are decoded in the cache they are
//! synthesised in.
//!
//! Workers wait for work only while a thread that writes output runs,
//! which [`Ahead::start`] marks. An executor may run jobs in sequence.
//! Workers scheduled before that thread decode what they can and return; a
//! transform handles the blocks left of the rows it needs.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use super::{
    Ctx, HELD_I16, Input, Lane, Needs, Ops, block_planes, decode_block, store_block, taken,
};
use crate::limits::{clear_for, grow_exact};
use crate::tier1::{self, Faults, Room};
use crate::tile::{Band, Contribution};
use crate::{Error, Mode};
use fearless_simd::Level as Isa;

/// The rows of code-blocks a feed holds beside its strip's own.
pub(crate) const SLOTS: usize = 2;

/// The threads up to which a feed of a tile decoded in bands uses one
/// slot of its [`SLOTS`]. Each band has feeds of its own, so two bands of
/// two slots hold seven rows of a subband's code-blocks where one band
/// holds three: each strip's, its feed's slots, and a row at the bands'
/// edge. With a slot to a feed they hold five, and up to sixteen threads a
/// decode is no slower for it. With more, the workers of a band outnumber
/// the code-blocks one row ahead of each strip leaves them to claim: on
/// thirty-two threads a 25.6 megapixel photograph at a bit a pixel decodes
/// in 17.0 ms with one slot and 14.7 ms with two.
const BAND_THREADS: usize = 16;

/// The slots each feed uses of a tile decoded in `bands` bands of its rows
/// over `threads` threads: [`SLOTS`], or one in a band of a decode over
/// [`BAND_THREADS`] threads or fewer.
pub(crate) fn slots_for(bands: u32, threads: usize) -> usize {
    if bands > 1 && threads <= BAND_THREADS {
        1
    } else {
        SLOTS
    }
}

/// The rows of code-blocks at the edge between two bands that a feed
/// keeps for both, at the most: each in a slot of its own after the first
/// [`SLOTS`]. A subband's lines both bands need are eight at the most, the
/// reach of the lifting steps on either side of the edge at each level,
/// so its code-blocks need be only four lines high for these to do.
pub(crate) const EDGE: usize = 3;

/// The rows the list tells of for a feed: its slots' and its edge's.
const HELD: usize = SLOTS + EDGE;

/// The rows of code-blocks `1 << ycb` lines high that two bands share in a
/// subband, at the most: those its eight lines both need lie in. A tile
/// is decoded in bands only where each of its subbands has no more than
/// [`EDGE`].
pub(crate) fn edge_rows(ycb: u8) -> u64 {
    (7 >> ycb.min(3)) + 2
}

/// A row no slot holds.
const NONE: u32 = u32::MAX;

/// The rows past the first with a code-block unclaimed that a worker looks
/// through for one it can claim from.
const LOOK_AHEAD: usize = 64;

/// The samples of code-blocks to decode a thread is started for, at the
/// least: the largest code-block's. Starting a thread, tens of
/// microseconds, then costs no more than decoding about one such block,
/// however small a tile's code-blocks are.
const SAMPLES_PER_THREAD: u64 = 1 << 12;

/// The samples of code-blocks a thread claims at once at the least, where
/// its row has them: the largest code-block's, so that the list's lock is
/// taken no more often for small code-blocks than for large ones.
const SAMPLES_PER_CLAIM: u64 = 1 << 12;

/// The coded bytes of code-blocks a thread claims at once, where its row
/// has them: tens of microseconds of decoding. A claim is a trip to the
/// list's lock, which on sixteen threads takes microseconds, so the blocks
/// of a row that codes few bytes are claimed several at once. A row whose
/// blocks each code as many is claimed a block at a time, since a row
/// waits for the blocks of a claim together.
const BYTES_PER_CLAIM: u64 = 768;

/// The most code-blocks a thread claims at once, which their row then
/// waits for together.
const MOST_CLAIMED: u64 = 8;

/// The samples across a cell, where its row has them, or a code-block's
/// where that is wider. The transform reads a line of a row cell by cell:
/// at this width that costs it nothing measurable, where a cell to each
/// code-block of 64 samples costs it a twentieth of its time.
const CELL_WIDTH: u32 = 512;

/// The times a thread tries a cell's lock before it waits for it. Storing
/// a block takes microseconds at the most, less than a thread takes to
/// sleep and wake, and every thread that sleeps on the lock sends those
/// behind it to sleep too.
const TRIES: u32 = 256;

/// The bytes a decode ahead's list takes for `rows` rows of code-blocks:
/// each row's place in the order, the claims made of it, and where its
/// feed finds it.
pub(crate) fn list_bytes(rows: u64) -> u64 {
    let row = (size_of::<Listed>() + 2 * size_of::<u32>()) as u64;
    rows.saturating_mul(row)
}

/// The cells a row of `across` code-block columns, each `1 << xcb` samples
/// wide, is cut into in a subband `width` samples wide, the columns in a
/// cell, and the samples across the widest.
pub(crate) fn cell_grid(across: u64, xcb: u8, width: u64) -> (u64, u64, u64) {
    let group = u64::from(group(xcb));
    (across.div_ceil(group), group, (group << xcb).min(width))
}

/// The bytes a feed's rows take beside their samples, for rows of `cells`
/// cells of `group` code-blocks: in each slot, every cell with its lock
/// and what went wrong in each of its blocks, and the strip's hold on each
/// cell of its own row.
pub(crate) fn row_bytes(cells: u64, group: u64) -> u64 {
    let cell = size_of::<Mutex<Cell<f32>>>() as u64 + LOCK_BYTES;
    let faults = group.saturating_mul(size_of::<Faults>() as u64);
    let strip = size_of::<Vec<f32>>() as u64;
    cells.saturating_mul(SLOTS as u64 * (cell.saturating_add(faults)) + strip)
}

/// The bytes the rows of a feed that keeps `edge` rows for two bands take
/// beside their samples, for rows of `cells` cells of `group` code-blocks:
/// as [`row_bytes`], with the cells of the rows kept.
pub(crate) fn kept_row_bytes(cells: u64, group: u64, edge: u64) -> u64 {
    let cell = size_of::<Mutex<Cell<f32>>>() as u64 + LOCK_BYTES;
    let faults = group.saturating_mul(size_of::<Faults>() as u64);
    let strip = size_of::<Vec<f32>>() as u64;
    let slots = SLOTS as u64 + edge;
    cells.saturating_mul(slots.saturating_mul(cell.saturating_add(faults)) + strip)
}

/// The locks a tile decoded in two bands shares among its jobs beside the
/// others: the second band's state and its result.
pub(crate) const BAND_LOCKS: u64 = 2;

/// The most a [`Mutex`] or [`Condvar`] takes beside itself: where the
/// standard library builds them on pthreads, as on Apple's systems, each
/// allocates its pthread lock when first used, 64 bytes on macOS. Counted
/// on every system, so that a limit holds on any.
pub(crate) const LOCK_BYTES: u64 = 64;

/// The locks a decode ahead shares among its jobs: the list's, the
/// condition the transform waits on and the one workers wait on, and the
/// transform's state and result the decoder hands its jobs.
const SHARED_LOCKS: u64 = 5;

/// The bytes `feeds` feeds take themselves, beside their rows, with what
/// the list keeps of each.
pub(crate) fn feed_bytes(feeds: u64) -> u64 {
    let own = size_of::<Feed<f32>>() + size_of::<Entry>() + size_of::<State>();
    feeds * own as u64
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

/// The code-block columns in a cell of a row whose code-blocks are
/// `1 << xcb` samples wide: as many as are [`CELL_WIDTH`] samples across.
fn group(xcb: u8) -> u32 {
    (CELL_WIDTH >> xcb.min(31)).max(1)
}

/// How a row of a subband's code-blocks is cut into cells: runs of
/// code-block columns, each with samples of its own.
///
/// Threads store the blocks they decode into different cells of a row
/// without waiting on each other, which they cannot do into one buffer,
/// and a row changes hands a cell at a time. A cell's samples lie line
/// after line, each line the cell's width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cells {
    count: u32,
    /// The code-block columns in each cell but the last, which has what
    /// is left of `blocks`.
    group: u32,
    blocks: u32,
    /// Where the first cell would start were the subband to hold all of
    /// it, from the subband's first column: before it, where the subband
    /// starts within a code-block.
    origin: i64,
    /// The samples across a cell the subband holds all of.
    pitch: u32,
    /// The column past the last the cells cover, from the subband's first.
    end: u32,
    /// The lines of a full row.
    lines: u32,
}

impl Cells {
    /// The cells of a row of `band`'s code-block columns `cols`.
    pub(crate) fn new(band: &Band, cols: (u32, u32)) -> Self {
        if cols.0 >= cols.1 {
            return Self::default();
        }
        let group = group(band.xcb);
        let blocks = cols.1 - cols.0;
        let x0 = i64::from(band.rect.x0);
        let column = |c: u32| ((u64::from(band.bx0) + u64::from(c)) << band.xcb) as i64 - x0;
        Self {
            count: blocks.div_ceil(group),
            group,
            blocks,
            origin: column(cols.0),
            pitch: group << band.xcb,
            end: column(cols.1).min(band.rect.width().into()) as u32,
            lines: (1u32 << band.ycb).min(band.rect.height()),
        }
    }

    pub(crate) fn count(&self) -> usize {
        self.count as usize
    }

    /// Cell `c`'s first column, from the subband's first, and its width.
    pub(crate) fn span(&self, c: usize) -> (usize, usize) {
        let from = self.origin + c as i64 * i64::from(self.pitch);
        let start = from.max(0);
        let stop = (from + i64::from(self.pitch)).min(self.end.into());
        (start as usize, (stop - start) as usize)
    }

    /// The columns the cells cover, from the subband's first.
    pub(crate) fn cols(&self) -> Range<usize> {
        self.origin.max(0) as usize..self.end as usize
    }

    /// The cell of the `i`th code-block column the cells cover.
    pub(crate) fn of_block(&self, i: u32) -> usize {
        (i / self.group) as usize
    }

    /// The code-block columns in cell `c`.
    fn blocks_in(&self, c: usize) -> usize {
        (self.blocks - c as u32 * self.group).min(self.group) as usize
    }

    /// The samples cell `c` holds of a full row.
    fn samples(&self, c: usize) -> usize {
        self.span(c).1 * self.lines as usize
    }

    /// Gives `cells` a cell's samples for each cell of a row, each with
    /// room for a full row's, taking only the room that needs: a cell kept
    /// from an earlier decode keeps what it has.
    pub(crate) fn lay<T: Clone + Default>(&self, cells: &mut Vec<Vec<T>>) -> Result<(), Error> {
        let count = self.count();
        if cells.len() < count {
            cells.try_reserve_exact(count - cells.len())?;
            cells.resize_with(count, Vec::new);
        }
        for (c, cell) in cells[..count].iter_mut().enumerate() {
            grow_exact(cell, self.samples(c), T::default())?;
        }
        Ok(())
    }

    /// Copies line `line` of the row `cells` hold, its columns `cols` from
    /// the subband's first, which the cells cover, to `out`.
    pub(crate) fn gather<T: Copy>(
        &self,
        cells: &[Vec<T>],
        line: usize,
        cols: Range<usize>,
        out: &mut [T],
    ) {
        self.gather_by(cells, line, cols, out, <[T]>::copy_from_slice);
    }

    /// Gives `copy` each run of line `line` of the row `cells` hold that
    /// lies in one cell, its columns `cols` from the subband's first, which
    /// the cells cover, with the samples of `out` it goes to.
    #[inline]
    pub(crate) fn gather_by<S, T>(
        &self,
        cells: &[Vec<S>],
        line: usize,
        cols: Range<usize>,
        out: &mut [T],
        copy: impl Fn(&mut [T], &[S]),
    ) {
        let mut x = cols.start;
        while x < cols.end {
            let c = ((x as i64 - self.origin) / i64::from(self.pitch)) as usize;
            let (at, width) = self.span(c);
            let n = (at + width).min(cols.end) - x;
            let from = line * width + (x - at);
            copy(&mut out[x - cols.start..][..n], &cells[c][from..from + n]);
            x += n;
        }
    }
}

/// A cell of a row of code-blocks a feed holds.
#[derive(Debug)]
struct Cell<T> {
    samples: Vec<T>,
    /// Its samples as Tier-1 gives them, where its feed holds them so
    /// ([`Feed::integers`]).
    ints: Vec<i16>,
    /// What went wrong in each of its blocks.
    faults: Vec<Faults>,
}

impl<T> Default for Cell<T> {
    fn default() -> Self {
        Self {
            samples: Vec::new(),
            ints: Vec::new(),
            faults: Vec::new(),
        }
    }
}

impl<T: Copy> Cell<T> {
    /// Swaps the cell's samples with a strip's cell `mine`, or where
    /// `integers` its samples as Tier-1 gives them with `ints`.
    fn swap(&mut self, mine: &mut Vec<T>, ints: &mut Vec<i16>, integers: bool) {
        if integers {
            std::mem::swap(&mut self.ints, ints);
        } else {
            std::mem::swap(&mut self.samples, mine);
        }
    }

    /// Copies the cell's first `n` samples to a strip's cell `mine`, or
    /// where `integers` its samples as Tier-1 gives them to `ints`.
    fn copy(&self, n: usize, mine: &mut [T], ints: &mut [i16], integers: bool) {
        if integers {
            ints[..n].copy_from_slice(&self.ints[..n]);
        } else {
            mine[..n].copy_from_slice(&self.samples[..n]);
        }
    }
}

/// What the list keeps of a slot: the row it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    /// The row, or [`NONE`].
    row: u32,
    /// The claims of its blocks not yet made and decoded.
    left: u32,
    /// Whether the transform has taken it; of a row at the edge between
    /// two bands, whether the band below has.
    taken: bool,
    /// Whether anything went wrong in a block of it.
    faulty: bool,
    /// Of a row at the edge between two bands, whether the band below is
    /// copying it, outside the list's lock: it is then not swapped away.
    read: bool,
}

impl Held {
    /// A slot never used.
    const FREE: Self = Self {
        row: NONE,
        left: 0,
        taken: false,
        faulty: false,
        read: false,
    };

    /// Row `row`, none of its `claims` claims decoded.
    fn of(row: u32, claims: u32) -> Self {
        Self {
            row,
            left: claims,
            taken: false,
            faulty: false,
            read: false,
        }
    }

    /// Whether another row may take the slot: never used, or holding a row
    /// decoded and taken, or below `passed`.
    fn free(self, passed: u32) -> bool {
        self.row == NONE || self.left == 0 && (self.taken || self.row < passed)
    }
}

/// What the list keeps of a feed.
#[derive(Clone, Copy, Debug)]
struct State {
    /// The row below which the transform has passed.
    passed: u32,
    /// Its slots, then the rows it keeps for two bands.
    slots: [Held; HELD],
    /// The transforms that wait for the row of each slot: two bands' may
    /// wait for one row at their edge.
    awaited: [u8; HELD],
}

impl State {
    /// A feed's state before a decode: no row passed, held or awaited.
    const UNUSED: Self = Self {
        passed: 0,
        slots: [Held::FREE; HELD],
        awaited: [0; HELD],
    };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Locks `m`, held by other threads only briefly, trying [`TRIES`] times
/// before waiting for it.
fn lock_soon<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    for _ in 0..TRIES {
        match m.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(e)) => return e.into_inner(),
            Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
    lock(m)
}

/// A subband's rows of code-blocks, decoded ahead.
pub(crate) struct Feed<T: 'static> {
    band: Band,
    roi: u32,
    style: u8,
    factor: f32,
    ops: Option<&'static Ops<T>>,
    /// Whether its cells hold samples as Tier-1 gives them, in 16 bits,
    /// its strip's ([`Strip::integers`](super::Strip::integers)).
    integers: bool,
    /// The code-block columns and rows the decode needs.
    cols: (u32, u32),
    rows: (u32, u32),
    /// How a row is cut into cells.
    cut: Cells,
    /// The code-blocks of a row a thread claims at once at the least.
    batch: u32,
    /// Its place among the feeds in use, every sample type's in turn.
    at: u32,
    /// The slots it uses of its [`SLOTS`] ([`slots_for`]).
    per: u32,
    /// The band of its tile's rows its strip is of.
    part: u8,
    /// The feed of the same subband in the other band's chain, among its
    /// sample type's, or [`NONE`].
    twin: u32,
    /// The rows of code-blocks both bands need: the last of the band
    /// above's and the first of the band below's.
    edge: (u32, u32),
    /// Whether it lists those rows and keeps them, as the band below's
    /// feed does.
    keeps: bool,
    /// Each row's place in the list.
    places: Vec<u32>,
    /// The cells of each slot's row, one slot's after another's. The row
    /// the transform takes swaps its cells' samples with the strip's, so
    /// that none is allocated again.
    held: Vec<Mutex<Cell<T>>>,
}

impl<T: Lane> Default for Feed<T> {
    fn default() -> Self {
        Self {
            band: Band::default(),
            roi: 0,
            style: 0,
            factor: 0.0,
            ops: None,
            integers: false,
            cols: (0, 0),
            rows: (0, 0),
            cut: Cells::default(),
            batch: 1,
            at: 0,
            per: SLOTS as u32,
            part: 0,
            twin: NONE,
            edge: (0, 0),
            keeps: false,
            places: Vec::new(),
            held: Vec::new(),
        }
    }
}

/// A row of code-blocks listed.
#[derive(Clone, Copy, Debug)]
struct Listed {
    /// Where it starts among its feed's rows the decode needs, as a part
    /// of them.
    start: f64,
    /// Its feed, among those in use.
    feed: u32,
    row: u32,
    /// The code-blocks of it a thread claims at once, by the bytes they
    /// code, and the claims it takes to be claimed whole.
    batch: u32,
    claims: u32,
    /// The slot of its feed it takes, and its feed's band: kept with the
    /// row, so that a look through the list for a row to claim, which is
    /// made under the list's lock, reads nothing else of a row's feed.
    slot: u8,
    part: u8,
}

/// A feed in use: its sample type, its place among that type's feeds, and
/// how a row of its code-blocks lies in cells.
#[derive(Clone, Copy, Debug)]
struct Entry {
    lane: u8,
    feed: u32,
    /// The code-blocks of a row, and those of each of its cells but the
    /// last.
    blocks: u32,
    group: u32,
    /// The slots its rows share, the rows it keeps in slots of their own
    /// for two bands, and its band.
    per: u32,
    edge: (u32, u32),
    part: u8,
}

impl Entry {
    /// A feed's entry, for rows of `blocks` code-blocks in cells of
    /// `group`: of a tile decoded in one band.
    fn new(lane: u8, feed: u32, blocks: u32, group: u32) -> Self {
        Self {
            lane,
            feed,
            blocks,
            group,
            per: SLOTS as u32,
            edge: (0, 0),
            part: 0,
        }
    }

    /// The slot row `row` takes: one of its own where the feed keeps the
    /// row for two bands, or one it shares with other rows.
    fn slot(self, row: u32) -> usize {
        if row >= self.edge.0 && row < self.edge.1 {
            SLOTS + (row - self.edge.0) as usize
        } else {
            // One slot or two: the rows' low bit, or none of them.
            (row & (self.per - 1)) as usize
        }
    }

    /// The claims a row takes to be claimed whole, `batch` code-blocks at
    /// a time.
    fn claims(self, batch: u32) -> u32 {
        let (cells, last) = Self::cells(self.blocks, self.group);
        match cells {
            0 => 0,
            _ => (cells - 1) * self.group.div_ceil(batch) + last.div_ceil(batch),
        }
    }

    /// The cells of a row of `blocks` code-blocks in cells of `group`, and
    /// the blocks of the last.
    fn cells(blocks: u32, group: u32) -> (u32, u32) {
        let cells = blocks.div_ceil(group);
        (cells, blocks - cells.saturating_sub(1) * group)
    }

    /// The blocks of the `n`th claim of a row claimed `batch` code-blocks
    /// at a time: the first of them, among those its feed needs, and their
    /// number. Claims go round the row's cells, each taking the next
    /// blocks of its cell, so that the threads at work on a row store into
    /// different cells where it has as many; the last cell, with fewer
    /// blocks, drops out of the round first.
    fn nth(self, n: u32, batch: u32) -> (u32, u32) {
        let (cells, last) = Self::cells(self.blocks, self.group);
        let short = last.div_ceil(batch);
        let (round, cell) = if n < short * cells {
            (n / cells, n % cells)
        } else {
            let n = n - short * cells;
            (short + n / (cells - 1), n % (cells - 1))
        };
        let len = if cell == cells - 1 { last } else { self.group };
        let first = round * batch;
        (cell * self.group + first, batch.min(len - first))
    }
}

/// Code-blocks of a row claimed: `count` from block `first` of those its
/// feed needs, all of one cell.
#[derive(Clone, Copy, Debug)]
struct Claim {
    /// The row's feed, among those in use.
    feed: u32,
    row: u32,
    first: u32,
    count: u32,
}

/// What the workers and the transform share of the list.
#[derive(Debug, Default)]
struct Sched {
    /// The claims made of each row listed.
    next: Vec<u32>,
    /// The first row with a claim to make.
    first: usize,
    /// Each feed in use.
    feeds: Vec<State>,
    /// The threads that write output, a band's each: those running, those
    /// that have ended, and how many the tile has.
    active: u32,
    ended: u32,
    outputs: u32,
    /// Whether the decode is over: every such thread ended, or one failed
    /// whose failure is the decode's.
    done: bool,
    /// Whether a thread panicked decoding a code-block it claimed, which
    /// its row then waits for in vain.
    failed: bool,
    /// The workers waiting for blocks to claim, and those decoding blocks
    /// they claimed, each of which claims again when it has.
    idle: u32,
    busy: u32,
    /// The wake-ups meant for waiting workers that none has yet woken to,
    /// and those of them still to send, once the lock is let go.
    roused: u32,
    owed: u32,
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
    /// Runs after a worker has decoded the blocks of one claim and made
    /// the next, before it decodes that next claim's, to coordinate
    /// cancellation tests.
    pub(crate) worker_block_done: Option<Box<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    /// Runs once the transform has marked its scheduler running.
    pub(crate) transform_started: Option<Box<dyn Fn() + Send + Sync>>,
    pub(crate) feeds16: Vec<Feed<i16>>,
    pub(crate) feeds32: Vec<Feed<i32>>,
    pub(crate) feeds_f: Vec<Feed<f32>>,
    /// The feeds of each sample type a tile lays out.
    used: [usize; 3],
    /// The feeds in use, every sample type's in turn.
    index: Vec<Entry>,
    /// Every row of the feeds in use, in the order the transform needs
    /// them.
    rows: Vec<Listed>,
    sched: Mutex<Sched>,
    /// Wakes the transform, waiting for a row to be whole.
    whole: Condvar,
    /// Wakes workers, waiting for blocks to claim.
    more: Condvar,
    /// Whether a thread has waited on each condition.
    primed: bool,
    workers: Vec<Mutex<Worker>>,
    /// The code-blocks listed.
    blocks: usize,
    /// The samples of the code-blocks listed that have passes to decode.
    samples: u64,
    /// The bands of rows the tile is decoded in, and the slots each of its
    /// feeds uses.
    bands: u32,
    per: u32,
}

impl Ahead {
    /// Storage retained between decodes, including workers no longer used:
    /// read with no lock taken, the caller holding them all.
    pub(crate) fn held_bytes(&mut self) -> u64 {
        use crate::limits::held;
        fn own<T>(m: &mut Mutex<T>) -> &mut T {
            m.get_mut().unwrap_or_else(PoisonError::into_inner)
        }
        fn feeds<T>(feeds: &mut Vec<Feed<T>>) -> u64 {
            held(feeds)
                + feeds
                    .iter_mut()
                    .map(|f| {
                        held(&f.places)
                            + held(&f.held)
                            + f.held
                                .iter_mut()
                                .map(|cell| {
                                    let cell = own(cell);
                                    held(&cell.samples)
                                        + held(&cell.ints)
                                        + held(&cell.faults)
                                        + LOCK_BYTES
                                })
                                .sum::<u64>()
                    })
                    .sum::<u64>()
        }
        let sched = own(&mut self.sched);
        let scheduled = held(&sched.next) + held(&sched.feeds);
        feeds(&mut self.feeds16)
            + feeds(&mut self.feeds32)
            + feeds(&mut self.feeds_f)
            + held(&self.index)
            + held(&self.rows)
            + scheduled
            + held(&self.workers)
            + self
                .workers
                .iter_mut()
                .map(|w| {
                    let w = own(w);
                    w.t1.held_bytes() + held(&w.gather) + LOCK_BYTES
                })
                .sum::<u64>()
            + SHARED_LOCKS * LOCK_BYTES
    }

    /// Starts laying out a tile's decode ahead of `feeds` feeds of each
    /// sample type, every feed idle until it is given a strip. The tile is
    /// decoded in `bands` bands of its rows, one or two, each with an
    /// output thread and feeds of its own, over `threads` threads.
    pub(crate) fn begin(
        &mut self,
        feeds: [usize; 3],
        bands: u32,
        threads: usize,
    ) -> Result<(), Error> {
        self.used = [0; 3];
        self.bands = bands.clamp(1, 2);
        self.per = slots_for(self.bands, threads) as u32;
        size(&mut self.feeds16, feeds[0])?;
        size(&mut self.feeds32, feeds[1])?;
        size(&mut self.feeds_f, feeds[2])?;
        idle(&mut self.feeds16);
        idle(&mut self.feeds32);
        idle(&mut self.feeds_f);
        Ok(())
    }

    /// Gives feed `index` of its sample type a strip of `band`, of
    /// code-block columns `cols` and subband rows `rows` needed, a row of
    /// them cut into the cells `cut`, giving the index. A strip keeps its
    /// feed whatever the levels discarded, so that the cells they swap
    /// stay their size and are not allocated again.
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
        (ops, integers): (&'static Ops<T>, bool),
        cols: (u32, u32),
        rows: (u32, u32),
        cut: Cells,
    ) -> Result<u32, Error> {
        let lane = usize::from(T::LANE);
        let i = index as usize;
        self.used[lane] = self.used[lane].max(i + 1);
        let per = self.per.max(1);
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
        let (cols, rows, cut) = if cols.0 < cols.1 && k.0 < k.1 {
            (cols, k, cut)
        } else {
            ((0, 0), (0, 0), Cells::default())
        };
        feed.rows = rows;
        feed.band = band;
        feed.roi = roi;
        feed.style = style;
        feed.factor = factor;
        feed.ops = Some(ops);
        feed.integers = integers;
        feed.cols = cols;
        feed.cut = cut;
        feed.batch = batch(&band);
        feed.per = per;
        feed.part = 0;
        feed.twin = NONE;
        feed.edge = (0, 0);
        feed.keeps = false;
        // Room in the cells of every slot it uses for any row of the
        // subband, made here rather than when a row is first decoded
        // ahead, which depends on how the threads run. Cells kept from an
        // earlier decode and not needed by this one keep what they have.
        feed.lay(0, per as usize)?;
        Ok(index)
    }

    /// Ties feeds `above` and `below` of sample type `T`, the strips of
    /// one subband in the chains of two bands of a tile's rows, once both
    /// are added and before the rows are listed. The rows of code-blocks
    /// both need, the last of the band above's and the first of the band
    /// below's, are listed once, by the feed below, whose band comes to
    /// them first, and decoded once, into slots that feed keeps for them
    /// beside its others ([`take_edge`](Self::take_edge)).
    ///
    /// Gives whether the feeds could be tied: not where they share more
    /// rows than a feed keeps ([`EDGE`]), or rows cut into different
    /// cells. The tile is then decoded in one band.
    pub(crate) fn twin<T: Lane>(&mut self, above: u32, below: u32) -> Result<bool, Error> {
        let feeds = T::feeds_mut(self);
        let (a, b) = (above as usize, below as usize);
        feeds[a].part = 0;
        feeds[b].part = 1;
        let (ra, rb) = (feeds[a].rows, feeds[b].rows);
        let edge = (ra.0.max(rb.0), ra.1.min(rb.1));
        if edge.0 >= edge.1 {
            return Ok(true);
        }
        let rows = (edge.1 - edge.0) as usize;
        // The last rows of the band above and the first of the band
        // below, of the same code-blocks, cut into the same cells.
        let fits = rows <= EDGE
            && feeds[a].integers == feeds[b].integers
            && edge.1 == ra.1
            && edge.0 == rb.0
            && feeds[a].cols == feeds[b].cols
            && feeds[a].cut == feeds[b].cut;
        if !fits {
            return Ok(false);
        }
        feeds[a].twin = below;
        feeds[a].edge = edge;
        let feed = &mut feeds[b];
        feed.twin = above;
        feed.edge = edge;
        feed.keeps = true;
        feed.lay(SLOTS, rows)?;
        Ok(true)
    }

    /// Lists every row of code-blocks of the feeds added, in the order
    /// they are needed; gives the room any of the blocks of `input` listed
    /// needs, which may fall to any thread, and the most contributions a
    /// block listed has.
    pub(crate) fn plan(&mut self, input: &Input<'_>) -> Result<(Room, usize), Error> {
        let used = self.used;
        clear_for(&mut self.index, used.iter().sum())?;
        let rows = enter(0, &mut self.feeds16[..used[0]], &mut self.index)?
            + enter(1, &mut self.feeds32[..used[1]], &mut self.index)?
            + enter(2, &mut self.feeds_f[..used[2]], &mut self.index)?;
        clear_for(&mut self.rows, rows)?;
        rows_of(&self.feeds16[..used[0]], &mut self.rows);
        rows_of(&self.feeds32[..used[1]], &mut self.rows);
        rows_of(&self.feeds_f[..used[2]], &mut self.rows);
        // No two rows compare equal, so an unstable sort orders them as a
        // stable one would, without the scratch a stable sort allocates.
        self.rows.sort_unstable_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then((a.feed, a.row).cmp(&(b.feed, b.row)))
        });
        // A feed's rows are listed in their own order, so each finds its
        // place as the list is walked.
        for (place, row) in self.rows.iter().enumerate() {
            let entry = self.index[row.feed as usize];
            let f = entry.feed as usize;
            let places = match entry.lane {
                0 => &mut self.feeds16[f].places,
                1 => &mut self.feeds32[f].places,
                _ => &mut self.feeds_f[f].places,
            };
            places.push(place as u32);
        }
        let sched = self.sched.get_mut().unwrap_or_else(PoisonError::into_inner);
        clear_for(&mut sched.next, rows)?;
        sched.next.resize(rows, 0);
        sched.first = 0;
        clear_for(&mut sched.feeds, self.index.len())?;
        sched.feeds.resize(self.index.len(), State::UNUSED);
        sched.active = 0;
        sched.ended = 0;
        sched.outputs = self.bands.max(1);
        sched.done = false;
        sched.failed = false;
        sched.idle = 0;
        sched.busy = 0;
        sched.roused = 0;
        sched.owed = 0;
        let mut room = Room::default();
        let mut contributions = 0;
        self.blocks = 0;
        self.samples = 0;
        for row in &mut self.rows {
            let entry = self.index[row.feed as usize];
            let f = entry.feed as usize;
            let (band, roi, style, cols) = match entry.lane {
                0 => self.feeds16[f].block_style(),
                1 => self.feeds32[f].block_style(),
                _ => self.feeds_f[f].block_style(),
            };
            self.blocks += (cols.1 - cols.0) as usize;
            // The bytes the row's blocks are decoded from.
            let mut bytes = 0u64;
            for col in cols.0..cols.1 {
                let cb = &input.tile.blocks[(band.blocks + row.row * band.bw + col) as usize];
                let mut needs = Needs::default();
                if cb.passes > 0 {
                    for c in taken(input, cb) {
                        needs.add(c);
                    }
                }
                contributions = contributions.max(needs.count);
                // Room for the decoder the block goes to, where it is
                // decoded: with passes and bit-planes, as decode_block
                // decodes it.
                let Some(planes) = block_planes(&band, cb, roi) else {
                    continue;
                };
                if needs.passes == 0 {
                    continue;
                }
                self.samples += u64::from(cb.rect.width()) * u64::from(cb.rect.height());
                bytes += needs.bytes as u64;
                needs.room(&mut room, cb, planes, style, input.strict);
            }
            // Its claims by those bytes, and no smaller than its feed's.
            row.batch = claim_size(row.batch, u64::from(cols.1 - cols.0), bytes);
            row.claims = entry.claims(row.batch);
            // A row kept for two bands holds its slot from the first.
            let s = entry.slot(row.row);
            row.slot = s as u8;
            row.part = entry.part;
            if s >= SLOTS {
                sched.feeds[row.feed as usize].slots[s] = Held::of(row.row, row.claims);
            }
        }
        Ok((room, contributions))
    }

    #[cfg(test)]
    /// The code-blocks claimed at once of each row listed that has any, for
    /// tests of how a tile's rows are claimed.
    pub(crate) fn claim_sizes(&self) -> impl Iterator<Item = u32> + '_ {
        let listed = self.rows.iter().filter(|row| row.claims > 0);
        listed.map(|row| row.batch)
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
        if !self.primed {
            // A wait on each condition, for no time: a system that makes a
            // condition's lock when a thread first waits on it makes both
            // here, in a decoder's first decode over threads, not in
            // whichever later decode a thread first comes to wait in.
            let sched = lock(&self.sched);
            let (sched, _) = self
                .whole
                .wait_timeout(sched, Duration::ZERO)
                .unwrap_or_else(PoisonError::into_inner);
            drop(
                self.more
                    .wait_timeout(sched, Duration::ZERO)
                    .unwrap_or_else(PoisonError::into_inner),
            );
            self.primed = true;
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
            .min(self.blocks.saturating_add(1))
            .min(workers.saturating_add(1))
    }

    /// Marks a thread that writes output running, a band's or the tile's
    /// only one, so that workers wait for the work the transforms free,
    /// until the guard given is dropped, that thread finished or unwound by
    /// a panic. The decode is over once every such thread has ended, which
    /// lets the workers return.
    pub(crate) fn start(&self) -> Running<'_> {
        lock(&self.sched).active += 1;
        let running = Running(self);
        #[cfg(test)]
        if let Some(started) = &self.transform_started {
            started();
        }
        running
    }

    /// Runs `f` with worker `i`'s Tier-1 decoder and contributions, which
    /// no other job uses; `None` where the decode readied no such worker.
    pub(crate) fn with_worker<R>(
        &self,
        i: usize,
        f: impl FnOnce(&mut tier1::Decoder, &mut Vec<Contribution>) -> R,
    ) -> Option<R> {
        let mut worker = lock(self.workers.get(i)?);
        let worker = &mut *worker;
        Some(f(&mut worker.t1, &mut worker.gather))
    }

    #[cfg(test)]
    /// Runs the tests' hook for a job past its first piece of work.
    pub(crate) fn progressed(&self) {
        if let Some(done) = &self.worker_block_done {
            done();
        }
    }

    /// Whether a thread that writes output is running, for tests of when a
    /// worker may wait for what its transforms free.
    #[cfg(test)]
    pub(crate) fn running(&self) -> bool {
        let sched = lock(&self.sched);
        sched.active > 0 && !sched.done
    }

    /// Ends the decode, where the output thread whose failure is the
    /// decode's has failed: the other band's transforms and the workers
    /// then return.
    pub(crate) fn end(&self) {
        lock(&self.sched).done = true;
        self.more.notify_all();
        self.whole.notify_all();
    }

    /// Makes one claim and decodes its blocks with `t1`, for a thread of
    /// band `band` with something else to wait for; gives whether there
    /// was one to make.
    pub(crate) fn assist(
        &self,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
        band: u8,
    ) -> bool {
        let mut sched = lock(&self.sched);
        if sched.done {
            return false;
        }
        let Some(claim) = self.claim(&mut sched, band) else {
            return false;
        };
        self.release(sched);
        let faulty = self.decode(claim, t1, gather, shared);
        let mut sched = lock(&self.sched);
        if self.finish(&mut sched, claim, faulty) {
            Self::rouse(&mut sched);
        }
        self.release(sched);
        true
    }

    /// Worker `i`'s loop: claims code-blocks and decodes them until the
    /// transform finishes, or, while it has not started, until there is
    /// none it can claim.
    #[cfg(test)]
    pub(crate) fn work(&self, i: usize, shared: &Shared<'_>) {
        self.with_worker(i, |t1, gather| self.work_with(t1, gather, shared, 0));
    }

    /// A worker's loop with its decoder `t1` ([`work`](Self::work)), for a
    /// job of band `band`, whose rows it claims first.
    pub(crate) fn work_with(
        &self,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
        band: u8,
    ) {
        // The claim whose blocks the worker last decoded, and whether
        // anything went wrong in one.
        let mut decoded: Option<(Claim, bool)> = None;
        loop {
            // Hold the list's lock only while claiming or waiting for work.
            // Decoding outside it lets other workers and the transform
            // advance.
            let claim = {
                let mut sched = lock(&self.sched);
                // The blocks decoded are counted off before anything lets
                // the worker return, so that their row never waits for
                // them in vain.
                let before = decoded.take();
                if let Some((claim, faulty)) = before {
                    sched.busy -= 1;
                    // Where that frees a slot, the claim below finds it.
                    self.finish(&mut sched, claim, faulty);
                }
                let claim = loop {
                    if sched.done || shared.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
                        return;
                    }
                    if let Some(claim) = self.claim(&mut sched, band) {
                        break claim;
                    }
                    // A worker scheduled before the transform, or between
                    // two bands', must return when blocked, so a sequential
                    // executor can eventually run the transform job.
                    if sched.active == 0 {
                        return;
                    }
                    // Until a wake-up is meant for it, the transform has
                    // finished, or no thread that writes output runs: one
                    // band's ended and the other's not started, which may
                    // be waiting on this job's thread for the job to
                    // return. Woken for no reason, it sleeps on.
                    sched.idle += 1;
                    loop {
                        sched = self
                            .more
                            .wait(sched)
                            .unwrap_or_else(PoisonError::into_inner);
                        if sched.roused > 0 {
                            sched.roused -= 1;
                            break;
                        }
                        if sched.done || sched.active == 0 {
                            break;
                        }
                    }
                    sched.idle -= 1;
                };
                sched.busy += 1;
                self.release(sched);
                #[cfg(test)]
                if before.is_some()
                    && let Some(done) = &self.worker_block_done
                {
                    done();
                }
                claim
            };
            let faulty = self.decode(claim, t1, gather, shared);
            decoded = Some((claim, faulty));
        }
    }

    /// Makes the next claim of the first row, within [`LOOK_AHEAD`] of the
    /// first with a claim to make, that holds a slot or can take one; rows
    /// the transform has passed are passed over. Wakes a waiting worker
    /// where the claim leaves it blocks to claim.
    ///
    /// Of a tile decoded in bands, the claim is for a job of band `band`:
    /// of a row of that band where one is within reach, and of the other's
    /// where none is, so that no job is idle while either band has
    /// code-blocks to decode.
    fn claim(&self, sched: &mut Sched, band: u8) -> Option<Claim> {
        if self.bands > 1
            && let Some(claim) = self.claim_within(sched, Some(band))
        {
            return Some(claim);
        }
        self.claim_within(sched, None)
    }

    /// [`claim`](Self::claim), of a row of band `only` where it names one.
    fn claim_within(&self, sched: &mut Sched, only: Option<u8>) -> Option<Claim> {
        let rows = self.rows.len();
        let was = sched.first;
        loop {
            while sched.first < rows && self.unclaimed(sched, sched.first) == 0 {
                sched.first += 1;
            }
            // Look past rows that cannot take a slot yet, for any row that
            // holds a slot or can take one: as far for each band's sweep.
            let end = (sched.first + LOOK_AHEAD * self.bands.max(1) as usize).min(rows);
            let mut passed_over = false;
            for place in sched.first..end {
                if self.unclaimed(sched, place) == 0 {
                    continue;
                }
                let Listed {
                    feed,
                    row,
                    claims,
                    slot,
                    part,
                    ..
                } = self.rows[place];
                if only.is_some_and(|band| part != band) {
                    continue;
                }
                // A row kept for two bands holds its slot already, and is
                // never passed over: the other band takes it yet.
                let s = usize::from(slot);
                if s < SLOTS {
                    let passed = sched.feeds[feed as usize].passed;
                    if row < passed {
                        self.pass_over(sched, place);
                        passed_over = true;
                        continue;
                    }
                    let slot = &mut sched.feeds[feed as usize].slots[s];
                    if slot.row != row {
                        if !slot.free(passed) {
                            continue;
                        }
                        *slot = Held::of(row, claims);
                        debug_assert_eq!(
                            sched.next[place], 0,
                            "a row lost its slot with blocks of it claimed"
                        );
                    }
                }
                let claim = self.claim_of(sched, place);
                // A waiting worker has blocks to claim where the row has
                // more, or where rows have come within reach since it
                // looked.
                if self.unclaimed(sched, place) > 0 || sched.first != was {
                    Self::wake(sched, 1);
                }
                return claim;
            }
            // Rows passed over at the list's head let it reach further.
            if !passed_over || end == rows {
                return None;
            }
        }
    }

    /// The claims left to make of the row at `place` in the list.
    fn unclaimed(&self, sched: &Sched, place: usize) -> u32 {
        self.rows[place].claims - sched.next[place]
    }

    /// Makes the next claim of the row at `place` in the list, which holds
    /// its slot, where it has one to make.
    fn claim_of(&self, sched: &mut Sched, place: usize) -> Option<Claim> {
        let Listed {
            feed,
            row,
            batch,
            claims,
            ..
        } = self.rows[place];
        let n = sched.next[place];
        if n >= claims {
            return None;
        }
        sched.next[place] = n + 1;
        let (first, count) = self.index[feed as usize].nth(n, batch);
        Some(Claim {
            feed,
            row,
            first,
            count,
        })
    }

    /// Makes every claim left of the row at `place` in the list, a row the
    /// transform decodes itself or has passed, never to be decoded ahead:
    /// counted off the row, were it in a slot, so that the slot frees once
    /// the row's claimed blocks are decoded.
    fn pass_over(&self, sched: &mut Sched, place: usize) {
        let rest = self.unclaimed(sched, place);
        let Listed { feed, row, .. } = self.rows[place];
        sched.next[place] += rest;
        let s = usize::from(self.rows[place].slot);
        let slot = &mut sched.feeds[feed as usize].slots[s];
        if slot.row == row {
            slot.left -= rest;
        }
    }

    /// Counts `claim`, its blocks decoded, off its row, `faulty` where
    /// anything went wrong in one, and wakes the transform where that
    /// leaves whole the row it waits for. Gives whether it leaves the slot
    /// free: its row whole, and passed.
    fn finish(&self, sched: &mut Sched, claim: Claim, faulty: bool) -> bool {
        let s = self.index[claim.feed as usize].slot(claim.row);
        let state = &mut sched.feeds[claim.feed as usize];
        let slot = &mut state.slots[s];
        debug_assert_eq!(
            slot.row, claim.row,
            "the slot of a claimed block was given to another row"
        );
        slot.faulty |= faulty;
        slot.left -= 1;
        if slot.left > 0 {
            return false;
        }
        // A row kept for two bands frees no slot another row waits for.
        let freed = s < SLOTS && slot.row < state.passed;
        // Every transform waiting for a row wakes, and all but the row's
        // sleep on: they are as many as components at the most, and few.
        if state.awaited[s] > 0 {
            self.whole.notify_all();
        }
        freed
    }

    /// Means a wake-up for each of `workers` waiting workers, fewer where
    /// fewer wait with none meant for them yet; sent once the lock is let
    /// go ([`release`](Self::release)).
    fn wake(sched: &mut Sched, workers: u32) {
        let woken = workers.min(sched.idle.saturating_sub(sched.roused));
        sched.roused += woken;
        sched.owed += woken;
    }

    /// Wakes a waiting worker for a slot the transform has left free,
    /// where no worker is at work: one that is finds the slot when it next
    /// claims, and wakes others for what it leaves, so that the transform
    /// need not.
    fn rouse(sched: &mut Sched) {
        if sched.busy == 0 {
            Self::wake(sched, 1);
        }
    }

    /// Lets the list's lock go, then sends the wake-ups meant while it was
    /// held: a worker woken with the lock still held would only wait for
    /// it, and keep the transform from it meanwhile.
    fn release(&self, mut sched: MutexGuard<'_, Sched>) {
        let owed = std::mem::take(&mut sched.owed);
        drop(sched);
        for _ in 0..owed {
            self.more.notify_one();
        }
    }

    /// Waits for the row slot `slot` of feed `feed`, among those in use,
    /// holds to be whole, for a thread decoding its blocks to fail, or for
    /// the decode to end.
    fn wait<'a>(
        &'a self,
        mut sched: MutexGuard<'a, Sched>,
        feed: usize,
        slot: usize,
    ) -> MutexGuard<'a, Sched> {
        // The wake-ups meant so far go first: waiting lets the lock go
        // without sending them.
        for _ in 0..std::mem::take(&mut sched.owed) {
            self.more.notify_one();
        }
        sched.feeds[feed].awaited[slot] += 1;
        let mut sched = self
            .whole
            .wait(sched)
            .unwrap_or_else(PoisonError::into_inner);
        sched.feeds[feed].awaited[slot] -= 1;
        sched
    }

    /// Decodes the blocks of `claim` with `t1` into their cell of their
    /// row's slot, giving whether anything went wrong in one.
    fn decode(
        &self,
        claim: Claim,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
    ) -> bool {
        let _unwinding = Failing(self);
        let entry = self.index[claim.feed as usize];
        let f = entry.feed as usize;
        match entry.lane {
            0 => self.feeds16[f].decode(claim, t1, gather, shared),
            1 => self.feeds32[f].decode(claim, t1, gather, shared),
            _ => self.feeds_f[f].decode(claim, t1, gather, shared),
        }
    }

    /// Swaps decoded row `k` of `feed` into the strip's `cells`. Decodes
    /// the row's unclaimed blocks with the transform's Tier-1 decoder and
    /// waits for claimed ones. Reports all block outcomes in single-threaded
    /// order. Returns false if the strip must decode the row itself.
    pub(crate) fn take<T: Lane>(
        &self,
        feed: u32,
        k: u32,
        (cells, ints): (&mut [Vec<T>], &mut [Vec<i16>]),
        ctx: &mut Ctx<'_>,
    ) -> Result<bool, Error> {
        let Some(fd) = T::feeds(self).get(feed as usize) else {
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
                strict: ctx.w.mode() == Mode::Strict,
            },
            cancel: ctx.cancel,
            level: ctx.level,
        };
        // A row both bands need is taken from the feed that keeps it.
        if k >= fd.edge.0 && k < fd.edge.1 {
            return self.take_edge(fd, k, (cells, ints), ctx, &shared);
        }
        let at = fd.at as usize;
        let place = fd.places[(k - fd.rows.0) as usize] as usize;
        let s = (k & (fd.per - 1)) as usize;
        let mut sched = lock(&self.sched);
        loop {
            ctx.cancelled()?;
            // The decode has ended, with a transform still at work on
            // another thread: its rows are of no more use.
            if sched.done {
                return Err(Error::Cancelled);
            }
            if sched.failed {
                // A block claimed will never be decoded: unwind as the
                // thread that claimed it did, rather than wait for it.
                drop(sched);
                panic!("a thread decoding code-blocks ahead panicked");
            }
            let passed = sched.feeds[at].passed;
            let slot = sched.feeds[at].slots[s];
            // Asked for again once passed, its slot then holding the strip's
            // last rows, or with its slot holding a later row: decoded by
            // the strip, as on one thread; its blocks no worker has claimed
            // are passed over.
            if k < passed || slot.row != NONE && slot.row > k {
                sched.feeds[at].passed = passed.max(k + 1);
                self.pass_over(&mut sched, place);
                // A row below the one passed, decoded, leaves its slot.
                Self::rouse(&mut sched);
                self.release(sched);
                return Ok(false);
            }
            if slot.row != k {
                if slot.left > 0 {
                    // An earlier row the transform went past, never to be
                    // taken: its blocks no thread has claimed are passed
                    // over, the rest waited for.
                    let earlier = fd.places[(slot.row - fd.rows.0) as usize] as usize;
                    self.pass_over(&mut sched, earlier);
                    if sched.feeds[at].slots[s].left > 0 {
                        sched = self.wait(sched, at, s);
                        continue;
                    }
                }
                // Free, or holding an earlier row the transform went past.
                sched.feeds[at].slots[s] = Held::of(k, self.rows[place].claims);
            }
            let slot = sched.feeds[at].slots[s];
            if slot.left == 0 {
                // Its blocks are all stored, so no thread holds a lock of
                // the slot's cells, or comes to before the slot is given
                // another row, which the list's lock keeps from it here.
                let count = fd.cut.count();
                let laid = if fd.integers { ints.len() } else { cells.len() };
                assert!(
                    laid >= count,
                    "a strip decoded ahead holds {laid} cells of its row's {count}"
                );
                for (c, held) in fd.held[s * count..][..count].iter().enumerate() {
                    let mut held = lock(held);
                    let (mine, int) = (cells.get_mut(c), ints.get_mut(c));
                    held.swap(
                        mine.unwrap_or(&mut Vec::new()),
                        int.unwrap_or(&mut Vec::new()),
                        fd.integers,
                    );
                    // What went wrong in each block, in order, as decoding
                    // it here would have reported it.
                    if slot.faulty {
                        for faults in &held.faults {
                            ctx.report(*faults)?;
                        }
                    }
                }
                sched.feeds[at].slots[s].taken = true;
                sched.feeds[at].passed = passed.max(k + 1);
                Self::rouse(&mut sched);
                self.release(sched);
                return Ok(true);
            }
            // Decode blocks of the row no worker has claimed, or wait for
            // those workers have.
            match self.claim_of(&mut sched, place) {
                Some(claim) => {
                    // Waiting workers have the rest of the row to claim,
                    // and the sooner the better.
                    let rest = self.unclaimed(&sched, place);
                    Self::wake(&mut sched, rest);
                    self.release(sched);
                    let faulty = fd.decode(claim, ctx.t1, ctx.gather, &shared);
                    sched = lock(&self.sched);
                    if self.finish(&mut sched, claim, faulty) {
                        Self::rouse(&mut sched);
                    }
                }
                // Other threads are decoding what is left of the row. A
                // claim of another row meanwhile, where there is one: a
                // transform runs as far ahead of the output as its pipe
                // is deep, and where it comes to rows the workers have
                // not finished, a wait for each would leave it idle.
                None => match self.claim(&mut sched, ctx.band) {
                    Some(other) => {
                        self.release(sched);
                        let faulty = self.decode(other, ctx.t1, ctx.gather, &shared);
                        sched = lock(&self.sched);
                        if self.finish(&mut sched, other, faulty) {
                            Self::rouse(&mut sched);
                        }
                    }
                    None => sched = self.wait(sched, at, s),
                },
            }
        }
    }

    /// Row `k` at the edge between two bands, which `fd` or its twin keeps
    /// for both, into the strip's `cells`, as [`take`](Self::take) gives a
    /// row: its unclaimed blocks decoded here, its claimed ones waited
    /// for, with a claim of another row meanwhile where there is one, and
    /// what went wrong in its blocks reported.
    ///
    /// The band below comes to the row first, as its sweep starts, and
    /// copies it, which leaves it for the band above and for itself,
    /// should its first line ask for the row again. The band above comes
    /// to it as its own sweep ends, and swaps it away as any row is taken;
    /// where it comes first, it copies too. So the row is decoded once,
    /// copied once where the bands run at once, and kept only until both
    /// have it. Asked for again once swapped away, it is decoded by the
    /// strip, as a row asked for again once passed is.
    fn take_edge<T: Lane>(
        &self,
        fd: &Feed<T>,
        k: u32,
        (cells, ints): (&mut [Vec<T>], &mut [Vec<i16>]),
        ctx: &mut Ctx<'_>,
        shared: &Shared<'_>,
    ) -> Result<bool, Error> {
        let own = fd.at as usize;
        let keeper = if fd.keeps {
            fd
        } else {
            &T::feeds(self)[fd.twin as usize]
        };
        let at = keeper.at as usize;
        let place = keeper.places[(k - keeper.rows.0) as usize] as usize;
        let s = SLOTS + (k - keeper.edge.0) as usize;
        let count = keeper.cut.count();
        let integers = keeper.integers;
        let laid = if integers { ints.len() } else { cells.len() };
        assert!(
            laid >= count,
            "a strip decoded ahead holds {laid} cells of its row's {count}"
        );
        let kept = &keeper.held[s * count..][..count];
        let mut sched = lock(&self.sched);
        loop {
            ctx.cancelled()?;
            if sched.done {
                return Err(Error::Cancelled);
            }
            if sched.failed {
                drop(sched);
                panic!("a thread decoding code-blocks ahead panicked");
            }
            let slot = sched.feeds[at].slots[s];
            if slot.row != k {
                // Swapped away: the strip decodes it, as on one thread.
                self.release(sched);
                return Ok(false);
            }
            if slot.left == 0 {
                // The taker's own sweep is past the row, as after a take.
                let passed = sched.feeds[own].passed;
                sched.feeds[own].passed = passed.max(k + 1);
                Self::rouse(&mut sched);
                if !fd.keeps && slot.taken && !slot.read {
                    // The band below has it, and is not reading it again:
                    // the row leaves its slot, as from any other.
                    for (c, held) in kept.iter().enumerate() {
                        let mut held = lock(held);
                        let (mine, int) = (cells.get_mut(c), ints.get_mut(c));
                        held.swap(
                            mine.unwrap_or(&mut Vec::new()),
                            int.unwrap_or(&mut Vec::new()),
                            integers,
                        );
                        if slot.faulty {
                            for faults in &held.faults {
                                ctx.report(*faults)?;
                            }
                        }
                    }
                    sched.feeds[at].slots[s].row = NONE;
                    self.release(sched);
                    return Ok(true);
                }
                // Whole, and not swapped away while the band below reads
                // it, so its cells are copied outside the list's lock.
                sched.feeds[at].slots[s].read |= fd.keeps;
                self.release(sched);
                let mut reported = Ok(());
                for (c, held) in kept.iter().enumerate() {
                    let held = lock(held);
                    let n = keeper.cut.samples(c);
                    let mine = cells.get_mut(c).map_or(&mut [][..], |m| &mut **m);
                    let int = ints.get_mut(c).map_or(&mut [][..], |m| &mut **m);
                    held.copy(n, mine, int, integers);
                    if slot.faulty && reported.is_ok() {
                        reported = held.faults.iter().try_for_each(|f| ctx.report(*f));
                    }
                }
                if fd.keeps {
                    let mut sched = lock(&self.sched);
                    let slot = &mut sched.feeds[at].slots[s];
                    slot.read = false;
                    slot.taken = true;
                }
                return reported.map(|()| true);
            }
            match self.claim_of(&mut sched, place) {
                Some(claim) => {
                    // Waiting workers have the rest of the row to claim.
                    let rest = self.unclaimed(&sched, place);
                    Self::wake(&mut sched, rest);
                    self.release(sched);
                    let faulty = keeper.decode(claim, ctx.t1, ctx.gather, shared);
                    sched = lock(&self.sched);
                    self.finish(&mut sched, claim, faulty);
                }
                None => match self.claim(&mut sched, ctx.band) {
                    Some(other) => {
                        self.release(sched);
                        let faulty = self.decode(other, ctx.t1, ctx.gather, shared);
                        sched = lock(&self.sched);
                        if self.finish(&mut sched, other, faulty) {
                            Self::rouse(&mut sched);
                        }
                    }
                    None => sched = self.wait(sched, at, s),
                },
            }
        }
    }
}

/// A thread that writes output running, from [`Ahead::start`]; dropped,
/// it marks that thread ended, and the decode over where it was the last
/// of them or unwinds by a panic, so that the workers return and no
/// transform waits for a row.
pub(crate) struct Running<'a>(&'a Ahead);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut sched = lock(&self.0.sched);
        sched.active -= 1;
        sched.ended += 1;
        if sched.ended >= sched.outputs || std::thread::panicking() {
            sched.done = true;
        }
        drop(sched);
        // The workers look again: those with no thread left to wait for
        // return.
        self.0.more.notify_all();
        self.0.whole.notify_all();
    }
}

/// A code-block being decoded ahead; dropped as a panic unwinds, it marks
/// the decode failed, so that the transform does not wait for the block.
struct Failing<'a>(&'a Ahead);

impl Drop for Failing<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(&self.0.sched).failed = true;
            self.0.whole.notify_all();
        }
    }
}

/// The code-blocks of a row of `band` a thread claims at once at the
/// least, whatever they code: as many as hold [`SAMPLES_PER_CLAIM`]
/// samples, [`MOST_CLAIMED`] at the most.
fn batch(band: &Band) -> u32 {
    let wide = (1u64 << band.xcb).min(band.rect.width().into());
    let high = (1u64 << band.ycb).min(band.rect.height().into());
    (SAMPLES_PER_CLAIM / (wide * high).max(1)).clamp(1, MOST_CLAIMED) as u32
}

/// The code-blocks a thread claims at once of a row of `blocks`
/// code-blocks decoded from `bytes` bytes between them: as many as code
/// [`BYTES_PER_CLAIM`] bytes, no fewer than `least` and [`MOST_CLAIMED`]
/// at the most. A row that codes nothing is claimed that many at a time.
fn claim_size(least: u32, blocks: u64, bytes: u64) -> u32 {
    let most = MOST_CLAIMED.max(least.into());
    let coded = BYTES_PER_CLAIM
        .saturating_mul(blocks)
        .checked_div(bytes)
        .unwrap_or(most);
    coded.clamp(least.into(), most) as u32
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

/// Leaves every feed with no code-block to decode.
fn idle<T>(feeds: &mut [Feed<T>]) {
    for feed in feeds {
        feed.cols = (0, 0);
        feed.rows = (0, 0);
        feed.cut = Cells::default();
    }
}

/// Enters `feeds`, of sample type `lane`, among the feeds in use, each
/// with room for its rows' places in the list; gives the rows they need.
fn enter<T>(lane: u8, feeds: &mut [Feed<T>], index: &mut Vec<Entry>) -> Result<usize, Error> {
    let mut rows = 0;
    for (f, feed) in feeds.iter_mut().enumerate() {
        let listed = feed.listed();
        let needed = (listed.1 - listed.0) as usize;
        clear_for(&mut feed.places, needed)?;
        feed.at = index.len() as u32;
        let blocks = feed.cols.1 - feed.cols.0;
        let group = feed.cut.group.max(1);
        index.push(Entry {
            per: feed.per.max(1),
            edge: if feed.keeps { feed.edge } else { (0, 0) },
            part: feed.part,
            ..Entry::new(lane, f as u32, blocks, group)
        });
        rows += needed;
    }
    Ok(rows)
}

/// Adds every row of `feeds` to `rows`, each by where its first line lies
/// among its feed's rows the decode needs, to be claimed as its feed's
/// rows are at the least: its claims are counted with the bytes it codes.
fn rows_of<T>(feeds: &[Feed<T>], rows: &mut Vec<Listed>) {
    for feed in feeds {
        let (k0, k1) = feed.rows;
        let lines = f64::from((k1 - k0).max(1));
        for k in k0..feed.listed().1 {
            rows.push(Listed {
                start: f64::from(k - k0) / lines,
                feed: feed.at,
                row: k,
                batch: feed.batch,
                claims: 0,
                slot: feed.slot(k) as u8,
                part: feed.part,
            });
        }
    }
}

impl<T> Feed<T> {
    /// Its subband, region-of-interest shift and code-block style, and the
    /// code-block columns the decode needs.
    fn block_style(&self) -> (Band, u32, u8, (u32, u32)) {
        (self.band, self.roi, self.style, self.cols)
    }

    /// The rows it lists: those it needs, but for the rows at its band's
    /// edge that its twin lists and keeps for both, which are its last.
    fn listed(&self) -> (u32, u32) {
        if self.keeps || self.edge.0 >= self.edge.1 {
            self.rows
        } else {
            (self.rows.0, self.edge.0)
        }
    }

    /// The slot row `row`, which it lists, is decoded into.
    fn slot(&self, row: u32) -> usize {
        if self.keeps && row >= self.edge.0 && row < self.edge.1 {
            SLOTS + (row - self.edge.0) as usize
        } else {
            // One slot or two: the rows' low bit, or none of them.
            (row & (self.per - 1)) as usize
        }
    }
}

impl<T: Lane> Feed<T> {
    /// Makes room in the cells of its slots `first..first + slots` for
    /// any row of its subband, taking only the room that needs.
    fn lay(&mut self, first: usize, slots: usize) -> Result<(), Error> {
        let cut = self.cut;
        let count = cut.count();
        let cells = (first + slots).max(SLOTS) * count;
        if self.held.len() < cells {
            self.held.try_reserve_exact(cells - self.held.len())?;
            self.held.resize_with(cells, Mutex::default);
        }
        let laid = &mut self.held[first * count..(first + slots) * count];
        for (i, cell) in laid.iter_mut().enumerate() {
            let cell = cell.get_mut().unwrap_or_else(PoisonError::into_inner);
            let c = i % count;
            if self.integers {
                grow_exact(&mut cell.ints, cut.samples(c), 0)?;
            } else {
                grow_exact(&mut cell.samples, cut.samples(c), T::default())?;
            }
            clear_for(&mut cell.faults, cut.blocks_in(c))?;
            cell.faults.resize(cut.blocks_in(c), Faults::default());
        }
        Ok(())
    }

    /// Decodes the code-blocks of `claim` with `t1` into their cell of
    /// their row's slot, giving whether anything went wrong in one.
    fn decode(
        &self,
        claim: Claim,
        t1: &mut tier1::Decoder,
        gather: &mut Vec<Contribution>,
        shared: &Shared<'_>,
    ) -> bool {
        let band = self.band;
        let ycb = u32::from(band.ycb);
        let y0 = ((band.by0 + claim.row) << ycb).max(band.rect.y0);
        let cell = self.cut.of_block(claim.first);
        let (at, width) = self.cut.span(cell);
        let held = &self.held[self.slot(claim.row) * self.cut.count() + cell];
        let in_cell = claim.first as usize - cell * self.cut.group as usize;
        let first = self.cols.0 + claim.first;
        let mut faulty = false;
        for (i, col) in (first..first + claim.count).enumerate() {
            let cb = &shared.input.tile.blocks[(band.blocks + claim.row * band.bw + col) as usize];
            let faults = decode_block(t1, gather, &shared.input, &band, cb, self.roi, self.style);
            let place = (
                (cb.rect.x0 - band.rect.x0) as usize - at,
                (cb.rect.y0 - y0) as usize,
                cb.rect.width() as usize,
                cb.rect.height() as usize,
            );
            // Other threads store the cell's other blocks, each briefly.
            let mut held = lock_soon(held);
            if self.integers {
                store_block(
                    &mut held.ints,
                    width,
                    place,
                    faults.is_some(),
                    t1,
                    self.roi,
                    self.factor,
                    &HELD_I16,
                    shared.level,
                );
            } else if let Some(ops) = self.ops {
                store_block(
                    &mut held.samples,
                    width,
                    place,
                    faults.is_some(),
                    t1,
                    self.roi,
                    self.factor,
                    ops,
                    shared.level,
                );
            }
            let faults = faults.unwrap_or_default();
            held.faults[in_cell + i] = faults;
            faulty |= faults != Faults::default();
        }
        faulty
    }
}

#[cfg(test)]
mod tests;
