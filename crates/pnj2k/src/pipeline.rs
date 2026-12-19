//! Line-based inverse transform for one tile-component. Implements
//! T.800 Annex F using Chrysafis and Ortega's line-based organisation.
//!
//! A [`Strip`] holds one row of code-blocks from a subband. Tier-1 decodes
//! that row when the transform first requests one of its lines. A [`Level`]
//! synthesises a resolution from the level below and its three subbands.
//! It keeps the lines needed by vertical lifting in a ring buffer.
//!
//! A [`Chain`] returns lines in order at the requested resolution. Its
//! working memory holds a row of code-blocks per subband and a few lines
//! per level. It does not build full planes or higher resolutions.
//!
//! Horizontal synthesis lifts separate low-pass and high-pass halves,
//! then interleaves them. Each step reads the other half at two offsets.
//! Symmetric extension fills both margins before lifting. Vertical
//! extension reflects row indices. See F.3.7.
//!
//! The 9/7 scaling factor K is folded into subband dequantisation and
//! applied to lines entering from the level below. Every level therefore
//! has unit gain, including at reduced resolutions.
//!
//! A window requests only its own lines. Each level computes the columns
//! needed by the level above, with four neighbouring positions on either
//! side for lifting. Strips decode only the code-blocks covering those
//! columns and requested rows. Kernels work sample by sample, so window
//! samples match a crop of the full decode.
//!
//! With multiple threads, [`ahead`] decodes code-block rows before the
//! transform requests them. The transform consumes those rows at the same
//! point it would decode them on one thread, with the same samples. Such a
//! row lies in cells, a few code-block columns each, so that threads store
//! blocks into it without waiting on each other; a strip reads its lines
//! from them cell by cell.

use std::fmt::Debug;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::codestream::{Rect, block_style};
use crate::error::Warnings;
use crate::limits::grow_exact;
use crate::rows::{ChainTap, RowTap};
use crate::tier1::{self, Block, Faults};
use crate::tile::{Band, CodeBlock, Contribution, Kind, Orient, Tile, magnitude_bits, part1_style};
use crate::transform::kernels::{self, Across, FIX, Groups, K};
use crate::transform::{reflect, vector};
use crate::{Error, Mode, Warning};
use ahead::{Ahead, Cells, Feed};
use fearless_simd::Level as Isa;

pub(crate) mod ahead;
mod held;
pub(crate) mod relay;

/// A sample type the synthesis runs in.
pub(crate) trait Lane: Copy + Default + Debug + Send + Sync + 'static {
    /// The sample type's index among a decode ahead's feeds.
    const LANE: u8;
    /// The feeds of this sample type's strips in a decode ahead.
    fn feeds(ahead: &Ahead) -> &[Feed<Self>];
    fn feeds_mut(ahead: &mut Ahead) -> &mut Vec<Feed<Self>>;
    /// A line of samples of this type as a tap gives it, of the 5/3 where
    /// `reversible`.
    #[cfg(feature = "rows")]
    fn tapped(line: &[Self], reversible: bool) -> crate::rows::Tapped<'_>;
}

impl Lane for i16 {
    const LANE: u8 = 0;
    fn feeds(ahead: &Ahead) -> &[Feed<Self>] {
        &ahead.feeds16
    }
    fn feeds_mut(ahead: &mut Ahead) -> &mut Vec<Feed<Self>> {
        &mut ahead.feeds16
    }
    #[cfg(feature = "rows")]
    fn tapped(line: &[Self], reversible: bool) -> crate::rows::Tapped<'_> {
        if reversible {
            crate::rows::Tapped::Rev16(line)
        } else {
            crate::rows::Tapped::Fix(line)
        }
    }
}

impl Lane for i32 {
    const LANE: u8 = 1;
    fn feeds(ahead: &Ahead) -> &[Feed<Self>] {
        &ahead.feeds32
    }
    fn feeds_mut(ahead: &mut Ahead) -> &mut Vec<Feed<Self>> {
        &mut ahead.feeds32
    }
    #[cfg(feature = "rows")]
    fn tapped(line: &[Self], _: bool) -> crate::rows::Tapped<'_> {
        crate::rows::Tapped::Rev32(line)
    }
}

impl Lane for f32 {
    const LANE: u8 = 2;
    fn feeds(ahead: &Ahead) -> &[Feed<Self>] {
        &ahead.feeds_f
    }
    fn feeds_mut(ahead: &mut Ahead) -> &mut Vec<Feed<Self>> {
        &mut ahead.feeds_f
    }
    #[cfg(feature = "rows")]
    fn tapped(line: &[Self], _: bool) -> crate::rows::Tapped<'_> {
        crate::rows::Tapped::Float(line)
    }
}

/// A sample type and wavelet's kernels.
pub(crate) struct Ops<T: 'static> {
    /// The lifting steps down the columns, in order: even rows are
    /// updated by the first and third, odd ones by the second and fourth.
    /// Every row is at its own value through them.
    pub(crate) steps: &'static [Step<T>],
    /// Multiplies a line by a factor between 1 and 2.
    pub(crate) scale: fn(Isa, &mut [T], f32),
    /// Dequantises a code-block of the specialised Tier-1 decoder's
    /// samples: its rows, of a width each, into samples whose rows are a
    /// stride apart ([`kernels::block`]).
    pub(crate) transfer: fn(Isa, &mut [T], usize, &[u32], usize, f32),
    /// Synthesises a line horizontally from its two halves, extended
    /// already, into the line: the steps, the odd samples restored, and
    /// the halves interleaved ([`kernels::across`]).
    pub(crate) across: fn(Isa, &mut [T], &mut [T], &mut [T], &Across),
    /// The steps of [`steps`](Self::steps) down the columns of a level's
    /// lines held whole, its even lines and its odd, under one dispatch
    /// ([`kernels::lift_lines`]): the lines' width, and whether the level's
    /// first line is even.
    pub(crate) lift: LiftLines<T>,
    /// Synthesises lines horizontally as `across` does each, in one call:
    /// line `i`'s halves at samples `i * stride..(i + 1) * stride` of the
    /// two buffers, the lines end to end in the output ([`Level`] held
    /// whole), each step over every line at once
    /// ([`kernels::across_tight`]).
    pub(crate) across_tight: AcrossTight<T>,
    /// Synthesises a short level's lines held whole horizontally as
    /// `across_tight` does, from halves that lie in groups with no margin
    /// ([`kernels::Groups`]), where the sample type has such a kernel.
    pub(crate) across_groups: Option<AcrossGroups<T>>,
    /// Dequantises a sample of the generic decoder: its magnitude at twice
    /// its value, its sign, and the factor, as `transfer` does.
    pub(crate) sample: fn(u64, bool, f32) -> T,
    /// Synthesis of a line of one odd-indexed sample (1D_SR, F.3.6).
    pub(crate) lone: fn(T) -> T,
    /// Whether a line's odd samples are held at half their value through
    /// the steps across it.
    pub(crate) odd_half: bool,
    /// Whether this is the reversible wavelet.
    pub(crate) reversible: bool,
    /// The second of [`steps`](Self::steps) on odd lines of zeros, which it
    /// writes rather than reads, giving what the step gives them, where the
    /// sample type has such a kernel: a level held whole whose odd lines are
    /// zeros and whose first step is skipped ([`lift_whole`]) then never
    /// writes those zeros.
    pub(crate) second_from_zeros: Option<Step<T>>,
    /// Where strips may hold Tier-1's samples as they come, in 16 bits
    /// ([`HELD_I16`]), rather than dequantised: what dequantises a line of
    /// them as it is copied out of the strip, by the strip's factor.
    pub(crate) unhold: Option<Unhold<T>>,
}

/// Samples a strip holds as they come from Tier-1 ([`HELD_I16`]),
/// dequantised by a factor into a line ([`Ops::unhold`]).
pub(crate) type Unhold<T> = fn(Isa, &[i16], &mut [T], f32);

/// A lifting step: a line updated from the sum of two others.
pub(crate) type Step<T> = fn(Isa, &mut [T], &[T], &[T]);

/// A level's lines lifted down the columns at once ([`Ops::lift`]): its
/// even lines, its odd lines, their width, and whether the first is even.
pub(crate) type LiftLines<T> = fn(Isa, &mut [T], &mut [T], usize, bool);

/// Lines synthesised horizontally at once ([`Ops::across_tight`]): their
/// halves, the samples from one line's to the next, and the lines, with the
/// samples from one to the next.
pub(crate) type AcrossTight<T> = fn(Isa, &mut [T], &mut [T], usize, &mut [T], usize, &Across);

/// Lines synthesised horizontally at once from halves that lie in groups
/// ([`Ops::across_groups`]): the halves, the lines' rows one after another,
/// and how the halves lie.
pub(crate) type AcrossGroups<T> = fn(Isa, &[T], &[T], &mut [T], &Groups);

fn sample_rev_i16(m: u64, neg: bool, _: f32) -> i16 {
    let v = (m >> 1).min(i16::MAX as u64) as i16;
    if neg { -v } else { v }
}

fn sample_rev_i32(m: u64, neg: bool, _: f32) -> i32 {
    let v = (m >> 1).min(i32::MAX as u64) as i32;
    if neg { -v } else { v }
}

fn halve_i16(v: i16) -> i16 {
    v / 2
}

fn halve_i32(v: i32) -> i32 {
    v / 2
}

fn same<T>(v: T) -> T {
    v
}

pub(crate) static REV_I16: Ops<i16> = Ops {
    steps: &[vector::rev_update_i16, vector::rev_predict_i16],
    lift: vector::lift_rev_i16,
    scale: |_, _, _| {},
    transfer: vector::transfer_rev_i16,
    across: vector::across_rev_i16,
    across_tight: vector::across_rev_i16_tight,
    across_groups: Some(vector::across_rev_i16_groups),
    sample: sample_rev_i16,
    lone: halve_i16,
    odd_half: false,
    reversible: true,
    second_from_zeros: None,
    unhold: None,
};

pub(crate) static REV_I32: Ops<i32> = Ops {
    steps: &[
        vector::rev32::rev_update_i32,
        vector::rev32::rev_predict_i32,
    ],
    lift: vector::rev32::lift_rev_i32,
    scale: |_, _, _| {},
    transfer: vector::rev32::transfer_rev_i32,
    across: vector::rev32::across_rev_i32,
    across_tight: vector::rev32::across_rev_i32_tight,
    across_groups: None,
    sample: sample_rev_i32,
    lone: halve_i32,
    odd_half: false,
    reversible: true,
    second_from_zeros: None,
    unhold: None,
};

pub(crate) static IRR_I16: Ops<i16> = Ops {
    steps: &[
        vector::delta_whole_i16,
        vector::gamma_whole_i16,
        vector::beta_whole_i16,
        vector::alpha_whole_i16,
    ],
    lift: vector::lift_fix,
    scale: vector::scale_i16,
    transfer: vector::transfer_i16,
    across: vector::across_fix,
    across_tight: vector::across_fix_tight,
    across_groups: Some(vector::across_fix_groups),
    sample: kernels::dequantise_i16,
    lone: same,
    odd_half: true,
    reversible: false,
    second_from_zeros: Some(vector::strips::gamma_whole_zeros_i16),
    unhold: None,
};

pub(crate) static IRR_F32: Ops<f32> = Ops {
    steps: &[
        vector::delta_f32,
        vector::gamma_f32,
        vector::beta_f32,
        vector::alpha_f32,
    ],
    lift: vector::lift_f32,
    scale: vector::scale_f32,
    transfer: vector::transfer_f32,
    across: vector::across_f32,
    across_tight: vector::across_f32_tight,
    across_groups: Some(vector::across_f32_groups),
    sample: kernels::dequantise_f32,
    lone: same,
    odd_half: false,
    reversible: false,
    second_from_zeros: Some(vector::strips::gamma_zeros_f32),
    unhold: Some(vector::strips::unhold_f32),
};

/// How a strip of the `f32` 9/7 stores Tier-1's samples where it holds
/// them as they come ([`Strip::integers`]): in 16 bits, the sign in the top bit
/// and the magnitude at twice its value in the 15 below, dequantised as a
/// line is copied out ([`Ops::unhold`]). Only [`transfer`](Ops::transfer)
/// and [`sample`](Ops::sample) are its own; the rest are the 5/3's, which
/// no strip so held runs.
pub(crate) static HELD_I16: Ops<i16> = Ops {
    steps: &[vector::rev_update_i16, vector::rev_predict_i16],
    lift: vector::lift_rev_i16,
    scale: |_, _, _| {},
    transfer: vector::strips::transfer_held,
    across: vector::across_rev_i16,
    across_tight: vector::across_rev_i16_tight,
    across_groups: None,
    sample: kernels::held_sample,
    lone: halve_i16,
    odd_half: false,
    reversible: true,
    second_from_zeros: None,
    unhold: None,
};

/// Whether a strip of `band`, of `ops`, under a region-of-interest shift
/// of `roi`, holds its rows as Tier-1 gives them ([`Strip::integers`]): where
/// `ops` dequantises such rows as they are copied out, and every magnitude
/// a code-block of the band can give fits ([`kernels::HELD_PLANES`]). No
/// coefficient passes the bit-planes its band declares, Mb with the shift
/// (each Tier-1 decoder bounds them so), so with no shift every one, at
/// twice its value with the half bit, has at most 15 bits. A strip whose
/// rows are handed out where they lie, of a chain of no level, holds them
/// dequantised: `alone`.
fn holds_as_they_come<T>(ops: &Ops<T>, band: &Band, roi: u32, alone: bool) -> bool {
    ops.unhold.is_some() && roi == 0 && band.mb <= kernels::HELD_PLANES && !alone
}

#[cfg(test)]
thread_local! {
    /// Code-blocks Tier-1 has decoded on this thread, for tests of what a
    /// decode skips.
    pub(crate) static BLOCKS_DECODED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Whether chains laid out on this thread keep a ring at every level,
    /// for tests that compare levels held whole with rings.
    pub(crate) static RING_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether chains laid out on this thread take their levels' halves
    /// from strips, for tests that compare that with code-blocks decoded
    /// straight into them ([`Level::direct`]).
    pub(crate) static STRIPS_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Chains set up anew on this thread rather than taken again, for
    /// tests of which are taken again.
    pub(crate) static CHAINS_SET_UP: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Whether decodes on this thread write each line of pixels alone, for
    /// tests that compare that with the lines of chains of no level written
    /// a row of code-blocks at a time ([`Chain::lines`]), and those of
    /// levels held whole written at once ([`Chain::held_rows`]).
    pub(crate) static LINES_ALONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether chains laid out on this thread bring every ring's lines
    /// through the lifting steps by [`ensure`], for tests that compare that
    /// with [`sweep`].
    pub(crate) static ENSURED_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether decodes on this thread load and gather every line of a
    /// level held whole through its strips' calls ([`load`], [`gather`]),
    /// for tests that compare that with the lines taken from the rows the
    /// strips hold ([`load_held`], [`gather_held`]).
    pub(crate) static LOADED_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Levels held whole that decodes on this thread have decoded
    /// code-blocks straight into ([`fill_direct`]), for tests that compare
    /// that with strips ([`STRIPS_ONLY`]) to show it was taken.
    pub(crate) static FILLED_DIRECT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Lines of levels held whole that decodes on this thread have taken
    /// from the rows their strips hold ([`load_held`], [`gather_held`]),
    /// for tests that compare that with the strips' calls
    /// ([`LOADED_ONLY`]) to show it was taken.
    pub(crate) static TAKEN_HELD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether levels held whole load and gather every line through their
/// strips' calls ([`LOADED_ONLY`]): never outside tests.
fn loaded_only() -> bool {
    #[cfg(test)]
    return LOADED_ONLY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Whether decodes write each line of pixels alone ([`LINES_ALONE`]): never
/// outside tests.
pub(crate) fn lines_alone() -> bool {
    #[cfg(test)]
    return LINES_ALONE.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Whether chains keep a ring at every level ([`RING_ONLY`]): never outside
/// tests.
fn ring_only() -> bool {
    #[cfg(test)]
    return RING_ONLY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Whether chains take their levels' halves from strips ([`STRIPS_ONLY`]):
/// never outside tests.
fn strips_only() -> bool {
    #[cfg(test)]
    return STRIPS_ONLY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Whether chains bring every ring's lines through [`ensure`]
/// ([`ENSURED_ONLY`]): never outside tests.
fn ensured_only() -> bool {
    #[cfg(test)]
    return ENSURED_ONLY.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Samples reserved before each half-line: at least [`MARGIN`], and what
/// a sweep of the line reads before its first pair
/// ([`Across::sweep`](kernels::Across::sweep)).
const PAD: usize = kernels::SWEEP;
/// The extension's margin on either side of a half-line, in samples.
const MARGIN: isize = 4;
/// Samples reserved after each half-line: at least [`MARGIN`], and what a
/// sweep reads past the line's last pair, which is the rest of the pairs it
/// takes at a time and two more.
const TRAIL: usize = kernels::SWEEP + 4;
/// Samples a half of a level's lines held whole keeps after its own: the
/// extension's [`MARGIN`], and one that a step reads past the last sample
/// it updates.
const TIGHT: usize = MARGIN as usize + 1;
/// The lines each level keeps in its ring.
const RING: usize = 8;
/// Lines a level keeps for a window that starts below the resolution's
/// first line. Its first line asks each level below for the lines it
/// needs from the last down, about 18 at most, where the image's first
/// line reflects into a few. Each line's steps wait on its neighbours'
/// earlier ones, so a ring that holds them all lifts each line once, in
/// whatever order lines are asked for; a line lifted again would take
/// neighbours already past the step it needs.
const DEEP_RING: usize = 32;
/// Where a ring's slots' lines ([`Level::held`]) keep a sweep's state, past
/// the [`RING`] slots a ring [`sweep`] brings holds
/// ([`Level::sweep_in_order`]).
const SWEEP_AT: usize = DEEP_RING - 5;
/// The mark in the last of a ring's slots' stages ([`Level::stage`]) of a
/// ring [`sweep`] brings: no stage a line can have.
const SWEPT: u8 = u8::MAX;

/// The samples from one line of a level held whole to the next, for lines
/// of `width` samples of `size` bytes, synthesised by lines: of 16-bit
/// samples, whole vectors ([`kernels::WHOLE_RUN`]), so that a step down
/// the columns takes no sample alone, the samples between the lines' never
/// read as a line's; of wider samples, the lines' own, since those between,
/// stepped decode after decode with nothing to bound them, could come to
/// values slow to compute on.
fn whole_stride(width: usize, size: usize) -> usize {
    if size == 2 {
        width.next_multiple_of(kernels::WHOLE_RUN)
    } else {
        width
    }
}

/// The most samples of a level synthesised whole: every line held at once,
/// rather than a ring of [`RING`] lines brought through the lifting steps one
/// at a time, which costs several hundred instructions of calls and
/// bookkeeping a line whatever its width: on lines of 256 samples about as
/// many as the arithmetic, and on shorter ones more.
const WHOLE: u64 = 256 * 256;

/// The most samples of a level held whole where code-blocks are decoded
/// ahead on other threads ([`Chain::feed`]). Such a level is synthesised
/// whole at the first line asked of it, which then takes every row of
/// code-blocks of its subbands and those below at once, where a ring takes
/// them a few at a time in the order the threads decode them: on eight
/// threads levels of 256 by 256 held whole made decodes of 1024 by 1024
/// textures 5% slower than rings.
const WHOLE_AHEAD: u64 = 128 * 128;

/// Whether a level synthesising `rect` may hold every line ([`WHOLE`]); not
/// for a window that starts below the resolution's first line, which asks
/// for lines from the last down ([`DEEP_RING`]).
fn may_hold_whole(rect: Rect, deep: bool) -> bool {
    !deep && rect.area() <= WHOLE
}

/// Returns the ring size for a level of `height` lines. Uses [`RING`], or
/// [`DEEP_RING`] when a window starts below the first line. The size is
/// capped at `height` rounded up to a power of two, enough to hold every
/// line of a short level.
fn ring_slots(height: u32, deep: bool) -> usize {
    let slots = if deep { DEEP_RING } else { RING };
    height
        .checked_next_power_of_two()
        .map_or(slots, |lines| slots.min(lines as usize))
}

/// The bytes of a cache line, which each line of a level's ring starts
/// on: the widest vector a kernel loads is as long, and one that starts
/// anywhere else lies across two lines every time. Lifting a row from its
/// neighbours, three such loads and a store for every 32 samples, takes
/// about half as long again where they do.
const CACHE_LINE: usize = 64;

/// The samples from one line of a ring to the next, for lines of `width`
/// samples of `size` bytes each: whole cache lines.
fn ring_stride(width: u64, size: usize) -> u64 {
    width.next_multiple_of((CACHE_LINE / size) as u64)
}

/// The samples a ring holds ahead of its first line, at most, to start it
/// on a cache line.
fn ring_lead(size: usize) -> u64 {
    (CACHE_LINE / size) as u64 - 1
}

/// The bytes a chain of `levels` levels takes in its levels and strips
/// themselves, beside their samples.
pub(crate) fn chain_struct_bytes(levels: u8) -> u64 {
    let levels = u64::from(levels);
    levels * size_of::<Level<f32>>() as u64 + (1 + 3 * levels) * size_of::<Strip<f32>>() as u64
}

/// The samples a level synthesising the resolution `rect` holds in its
/// ring, `deep` where the decode asks for a window, and in each of the two
/// halves it lifts a line in; its samples are of `size` bytes. A level small
/// enough to hold every line ([`WHOLE`]) is counted at the most of the ring
/// and every line, and with each line's halves beside its own, whatever
/// `deep` says: a decode's budget knows its region, not where each level's
/// window starts ([`may_hold_whole`]).
pub(crate) fn level_samples(rect: Rect, deep: bool, size: usize) -> (u64, u64) {
    let (w, h) = (u64::from(rect.width()), u64::from(rect.height()));
    let mut ring = ring_slots(rect.height(), deep) as u64 * ring_stride(w, size);
    let mut half = PAD as u64 + w.div_ceil(2) + TRAIL as u64;
    if may_hold_whole(rect, false) {
        ring = ring.max(h * whole_stride(w as usize, size) as u64);
        half *= 1 + h;
    }
    (ring + ring_lead(size), half)
}

/// What decoding a tile-component's code-blocks needs, a strip at a time
/// or a tile decoded whole.
pub(crate) struct Ctx<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) tile: &'a Tile,
    pub(crate) tile_index: u32,
    pub(crate) t1: &'a mut tier1::Decoder,
    pub(crate) gather: &'a mut Vec<Contribution>,
    pub(crate) w: &'a mut Warnings,
    /// Layers a decode takes.
    pub(crate) layers: u16,
    pub(crate) cancel: Option<&'a AtomicBool>,
    /// The instruction set the kernels use.
    pub(crate) level: Isa,
    /// Where other threads decode code-blocks ahead of the transform.
    pub(crate) ahead: Option<&'a Ahead>,
    /// The band of the tile's rows the thread works for, whose rows it
    /// claims first where it decodes code-blocks ahead while it waits: the
    /// first, for a tile decoded in one band.
    pub(crate) band: u8,
    /// Where the lines of the resolutions below the one handed out go as
    /// each is made final, in a decode that hands out rows
    /// ([`crate::rows`]).
    pub(crate) rows: RowTap<'a>,
}

impl Ctx<'_> {
    pub(crate) fn cancelled(&self) -> Result<(), Error> {
        if self.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Decodes code-block `cb` of `band` with Tier-1, under a
    /// region-of-interest shift of `roi` and code-block style `style`,
    /// giving whether it did: a block with no pass in the layers the
    /// decode takes, or no bit-plane, is left undecoded, its coefficients
    /// all zero. Its coefficients are then read with
    /// [`coefficient`](Self::coefficient).
    ///
    /// Most of a small texture's code-blocks have no pass, and are left
    /// undecoded here, in the caller: only a block with passes goes on to
    /// [`decode_passes`](Self::decode_passes).
    #[inline]
    pub(crate) fn decode_block(
        &mut self,
        band: &Band,
        cb: &CodeBlock,
        roi: u32,
        style: u8,
    ) -> Result<bool, Error> {
        self.cancelled()?;
        let Some(planes) = block_planes(band, cb, roi) else {
            return Ok(false);
        };
        if cb.passes == 0 {
            return Ok(false);
        }
        self.decode_passes(band, cb, planes, style)
    }

    /// Decodes code-block `cb` of `band`, of `planes` bit-planes and with
    /// passes, as [`decode_block`](Self::decode_block) does.
    fn decode_passes(
        &mut self,
        band: &Band,
        cb: &CodeBlock,
        planes: u32,
        style: u8,
    ) -> Result<bool, Error> {
        let input = Input {
            data: self.data,
            tile: self.tile,
            layers: self.layers,
            strict: self.w.mode() == Mode::Strict,
        };
        // Workers reserve their largest block before starting. This path
        // gathers and reserves each block as it comes, so Tier-1's
        // infallible inner loops only write into storage whose allocation
        // already succeeded; where workers made room for every block, the
        // reservation finds it already there.
        self.gather.clear();
        let mut needs = Needs::default();
        for c in taken(&input, cb) {
            self.gather.try_reserve(1)?;
            self.gather.push(*c);
            needs.add(c);
        }
        if needs.passes == 0 {
            return Ok(false);
        }
        let mut room = tier1::Room::default();
        needs.room(&mut room, cb, planes, style, input.strict);
        self.t1.reserve(&room)?;
        let faults = decode_gathered(self.t1, self.gather, &input, band, cb, planes, style);
        self.report(faults)?;
        Ok(true)
    }

    /// Warns of what went wrong in a code-block decoded.
    pub(crate) fn report(&mut self, faults: Faults) -> Result<(), Error> {
        let tile = self.tile_index;
        if faults.marker {
            self.w.push(Warning::MarkerInCodeBlock { tile })?;
        }
        if faults.too_many_passes {
            self.w.push(Warning::TooManyPasses { tile })?;
        }
        if faults.segmentation {
            self.w.push(Warning::BadSegmentationSymbol { tile })?;
        }
        if faults.termination {
            self.w.push(Warning::BadTermination { tile })?;
        }
        if faults.damaged || faults.irregular {
            self.w.push(Warning::BadHtCodeBlock { tile })?;
        }
        if faults.background {
            self.w.push(Warning::BackgroundPastMb { tile })?;
        }
        Ok(())
    }

    /// Coefficient `(x, y)` of the block last decoded under a
    /// region-of-interest shift of `roi` ([`coefficient`]).
    #[inline]
    pub(crate) fn coefficient(&self, x: usize, y: usize, roi: u32) -> (u64, bool) {
        coefficient(self.t1, x, y, roi)
    }
}

/// The data a tile's code-blocks are decoded from.
#[derive(Clone, Copy)]
pub(crate) struct Input<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) tile: &'a Tile,
    /// Layers a decode takes.
    pub(crate) layers: u16,
    /// Whether the decode is strict, and holds code-blocks to what a
    /// strict decode alone looks for ([`tier1::Strict`]).
    pub(crate) strict: bool,
}

/// Decodes `cb` from `band` with Tier-1 decoder `t1`, ROI shift `roi`
/// and code-block style `style`. Returns the block's decoding issues, or
/// `None` for a zero block with no retained passes or bit-planes. Blocks
/// beyond [`MAX_PLANES`](tier1::MAX_PLANES) decode only that many of their
/// most significant bit-planes.
pub(crate) fn decode_block(
    t1: &mut tier1::Decoder,
    gather: &mut Vec<Contribution>,
    input: &Input<'_>,
    band: &Band,
    cb: &CodeBlock,
    roi: u32,
    style: u8,
) -> Option<Faults> {
    gather.clear();
    let planes = block_planes(band, cb, roi)?;
    if cb.passes == 0 {
        return None;
    }
    let mut passes = 0u32;
    for c in taken(input, cb) {
        passes += u32::from(c.passes);
        gather.push(*c);
    }
    (passes > 0).then(|| decode_gathered(t1, gather, input, band, cb, planes, style))
}

/// Decodes code-block `cb` of `band`, of `planes` bit-planes, from the
/// contributions `gather` holds of it.
///
/// One that may be of [either](Kind::Either) kind is decoded as an HT
/// code-block, held in a decode of either mode to the rules a strict one
/// holds HT code-blocks to ([`rules`]), and where its bytes are not one's
/// as T.800's passes in one codeword segment: what T.814 A.4's NOTE tells
/// the two apart by. They are not where they are damaged, or break a
/// "shall" of T.814 that leaves them decodable, as no HT code-block of a
/// conforming codestream does: such as 0xFF at byte Pcup-1 or a stuffed
/// bit set (7.1.1, 7.1.2, 7.1.5), a quad's exponent bound above every
/// exponent of its samples (7.3.2), or a magnitude past the MAGBP bound
/// Ccap15 declares (A.3.7). Bytes that break none are taken for an HT
/// code-block's, whatever else they read as. Its headers read the same
/// either way, so the second decode is of the same passes and bytes.
///
/// Under a region-of-interest shift past Mb, a background coefficient's
/// bits from 2^Mb are cut ([`tier1::Decoder::keep_background`]).
fn decode_gathered(
    t1: &mut tier1::Decoder,
    gather: &mut [Contribution],
    input: &Input<'_>,
    band: &Band,
    cb: &CodeBlock,
    planes: u32,
    style: u8,
) -> Faults {
    let _tier1 = crate::timing::scope(crate::timing::Stage::Tier1);
    // The zero bit-planes and those coded: Mb and the shift.
    let top = planes + u32::from(cb.zero_planes);
    let either = cb.kind == Kind::Either;
    let blk = Block {
        width: cb.rect.width(),
        height: cb.rect.height(),
        orient: band.orient,
        style: cb.style(style),
        planes,
        top,
        contributions: gather,
        strict: if either {
            Some(rules(input, band))
        } else {
            strict(input, band)
        },
    };
    let mut faults = t1.decode(input.data, &blk);
    #[cfg(test)]
    BLOCKS_DECODED.with(|n| n.set(n.get() + 1));
    if either && (faults.damaged || faults.irregular) {
        faults = decode_as_part1(t1, gather, input, band, cb, planes, style);
    }
    // A shift that passes Mb leaves a background coefficient room for bits
    // from 2^Mb, which T.800 H.1 discards. Without a shift `top` is Mb,
    // above zero in a block with planes to decode, and the compare, once a
    // block, is all a decode does.
    let (mb, shift) = (i64::from(band.mb), i64::from(top) - i64::from(band.mb));
    if shift > mb {
        faults.background = t1.keep_background(shift as u32, mb.max(0) as u32);
    }
    if input.strict {
        faults.termination |= ends_with_ff(input.data, gather);
    }
    faults
}

/// Whether a packet gives code-block of contributions `gather` bytes that
/// end with 0xFF, which T.800 B.10.7 says they must not: a strict decode
/// alone looks, the bytes decoding as they would without that 0xFF, which
/// the 0xFF bytes a decoder supplies past a segment's end stand in for
/// (D.4.1). A contribution the end of the data or of its tile cut short
/// ([`Contribution::cut`]) does not end where the data does.
#[cold]
#[inline(never)]
fn ends_with_ff(data: &[u8], gather: &[Contribution]) -> bool {
    gather
        .iter()
        .any(|c| !c.cut && data[c.range()].last() == Some(&0xFF))
}

/// Decodes again, as T.800's passes, a code-block of [either](Kind::Either)
/// kind whose bytes are not an HT code-block's ([`decode_gathered`]).
///
/// T.800's passes of such a tile-component are never terminated between
/// (T.814 A.4): one codeword segment, whatever the HT reading began. Such
/// code-blocks are few, and this is kept out of every other's way: the
/// generic decoder takes it, which decodes every style and size, so that
/// [`decode_gathered`] calls the decoder it calls for every block once.
#[cold]
#[inline(never)]
fn decode_as_part1(
    t1: &mut tier1::Decoder,
    gather: &mut [Contribution],
    input: &Input<'_>,
    band: &Band,
    cb: &CodeBlock,
    planes: u32,
    style: u8,
) -> Faults {
    for c in gather.iter_mut().skip(1) {
        c.new_segment = false;
    }
    let blk = Block {
        width: cb.rect.width(),
        height: cb.rect.height(),
        orient: band.orient,
        style: part1_style(style),
        planes,
        // The zero bit-planes and those coded: Mb and the shift.
        top: planes + u32::from(cb.zero_planes),
        contributions: gather,
        strict: strict(input, band),
    };
    t1.decode_generic(input.data, &blk)
}

/// What a decode of `input` holds a code-block of `band` to beyond
/// decoding it, where the decode is strict.
#[inline]
fn strict(input: &Input<'_>, band: &Band) -> Option<tier1::Strict> {
    input.strict.then(|| rules(input, band))
}

/// What a strict decode of `input` holds a code-block of `band` to beyond
/// decoding it ([`strict`]), which a decode of either mode holds the HT
/// reading of one of [either](Kind::Either) kind to: a rule it breaks
/// tells it for T.800's passes ([`decode_gathered`]).
#[inline]
fn rules(input: &Input<'_>, band: &Band) -> tier1::Strict {
    tier1::Strict {
        magb: input
            .tile
            .magnitude_bound
            .map_or(u32::MAX, |b| magnitude_bits(b, band)),
    }
}

/// The bit-planes code-block `cb` of `band` codes under a region-of-interest
/// shift of `roi`, or `None` where it codes none and is left undecoded.
pub(crate) fn block_planes(band: &Band, cb: &CodeBlock, roi: u32) -> Option<u32> {
    let planes = band.mb + roi as i32 - i32::from(cb.zero_planes);
    u32::try_from(planes).ok().filter(|&p| p > 0)
}

/// Code-block `cb`'s contributions in the layers a decode of `input` takes.
pub(crate) fn taken<'t>(
    input: &Input<'t>,
    cb: &CodeBlock,
) -> impl Iterator<Item = &'t Contribution> + 't {
    let layers = input.layers;
    input
        .tile
        .block_contributions(cb)
        .take_while(move |c| c.layer < layers)
}

/// What a code-block's contributions ask of Tier-1, summed as they are
/// taken.
pub(crate) struct Needs {
    /// The contributions.
    pub(crate) count: usize,
    /// The coding passes they hold.
    pub(crate) passes: u32,
    /// The bytes they hold.
    pub(crate) bytes: usize,
    segments: usize,
    /// Whether they are all of one codeword segment.
    one_segment: bool,
    /// Whether the end of the data cut one short ([`Contribution::cut`]).
    cut: bool,
}

impl Default for Needs {
    fn default() -> Self {
        Self {
            count: 0,
            passes: 0,
            bytes: 0,
            segments: 0,
            one_segment: true,
            cut: false,
        }
    }
}

impl Needs {
    pub(crate) fn add(&mut self, c: &Contribution) {
        self.bytes += c.len as usize;
        self.segments += usize::from(c.new_segment);
        self.one_segment &= self.count == 0 || !c.new_segment;
        self.passes += u32::from(c.passes);
        self.count += 1;
        self.cut |= c.cut;
    }

    /// Adds to `room` what decoding code-block `cb`, of `planes` bit-planes
    /// and code-block style `style`, takes: the decoder it goes to, as
    /// [`decode_block`] decodes it in a decode that is `strict` or not.
    pub(crate) fn room(
        &self,
        room: &mut tier1::Room,
        cb: &CodeBlock,
        planes: u32,
        style: u8,
        strict: bool,
    ) {
        let (w, h) = (cb.rect.width(), cb.rect.height());
        let style = cb.style(style);
        if style & block_style::HT != 0 {
            // An HT code-block goes to the generic decoder where the
            // specialised one does not decode it, so it takes room in both.
            let bytes = tier1::ht::copy_room(self.bytes);
            let fast = tier1::ht::goes_fast(w, h, planes);
            room.add_ht(w, h, bytes, self.segments, fast);
            // One that may be of either kind is decoded again as T.800's
            // passes, in one segment and by the generic decoder, where its
            // bytes are no HT code-block's.
            if cb.kind == Kind::Either {
                room.add(w, h, self.bytes, 1, false, false);
            }
            return;
        }
        let fast = tier1::goes_fast(w, h, style, planes, self.one_segment, strict);
        room.add(w, h, self.bytes, self.segments, fast, self.cut);
    }
}

/// Coefficient `(x, y)` of the block `t1` last decoded under a
/// region-of-interest shift of `roi`: its magnitude at twice its value, and
/// whether it is negative.
#[inline]
pub(crate) fn coefficient(t1: &tier1::Decoder, x: usize, y: usize, roi: u32) -> (u64, bool) {
    let (mut m, neg) = t1.coefficient(x, y);
    let dropped = t1.dropped_planes();
    if dropped > 0 {
        return (undrop(m, dropped, roi), neg);
    }
    // A coefficient of the region, at least 2^roi, comes back down by the
    // shift (H.1). Its half bit marks the last plane decoded.
    if roi > 0 && roi < 63 && m >> (roi + 1) != 0 {
        m = region_down(m, roi);
    }
    (m, neg)
}

/// The magnitude `m` of a coefficient of a region of interest, at twice its
/// value, brought down by the shift `down` (T.800 H.1), `m >> down` not
/// zero. Its half bit marks the last plane decoded. Where decoding went
/// below the shift, every plane of the coefficient's own is decoded (H.1
/// takes Nb as Mb), and the half bit, below the shift, becomes bit 0: such
/// a coefficient is reconstructed at the middle of its interval, as every
/// other is (E.1.1.2, r = 1/2), not at its bottom. A reversible one drops
/// bit 0 and is exact.
#[inline]
fn region_down(m: u64, down: u32) -> u64 {
    m >> down | u64::from(m.trailing_zeros() < down)
}

/// The magnitude `m` of a coefficient of a block that held it `dropped`
/// bits smaller than it is, its planes below `dropped` not decoded, under
/// a region-of-interest shift of `roi`, as [`coefficient`] gives it. Its
/// half bit is that of plane `dropped`, so that brought up it lies at the
/// middle of the interval the planes decoded leave. A coefficient of the
/// region comes back down by the shift. One of the background is brought
/// up by the planes dropped, saturating where a `u64` cannot hold it.
#[cold]
fn undrop(m: u64, dropped: u32, roi: u32) -> u64 {
    // Whether `m << dropped` is at least 2^(roi + 1).
    let region = roi > 0
        && match (roi + 1).checked_sub(dropped) {
            Some(s) => m.checked_shr(s).unwrap_or(0) != 0,
            None => m != 0,
        };
    let (m, up) = match (region, roi.checked_sub(dropped)) {
        // At least 2^(down + 1), so `down` is under 63.
        (true, Some(down)) => return region_down(m, down),
        (true, None) => (m, dropped - roi),
        (false, _) => (m, dropped),
    };
    if m == 0 {
        0
    } else if up >= 64 || m.leading_zeros() < up {
        u64::MAX
    } else {
        m << up
    }
}

/// A code-block's samples, `bw` by `bh` at column `ox` and row `oy` of
/// `samples`, rows `stride` apart: the coefficients `t1` decoded,
/// dequantised by `factor` and shifted back down by `roi`, or zeros where
/// it was left undecoded, as most of a small texture's blocks are, here
/// in the caller.
#[expect(
    clippy::too_many_arguments,
    reason = "a code-block's destination and dequantisation, read once from the tile"
)]
#[inline]
fn store_block<T: Lane>(
    samples: &mut [T],
    stride: usize,
    (ox, oy, bw, bh): (usize, usize, usize, usize),
    decoded: bool,
    t1: &tier1::Decoder,
    roi: u32,
    factor: f32,
    ops: &Ops<T>,
    level: Isa,
) {
    let _dequantise = crate::timing::scope(crate::timing::Stage::Wavelet);
    if decoded {
        store_decoded(
            samples,
            stride,
            (ox, oy, bw, bh),
            t1,
            roi,
            factor,
            ops,
            level,
        );
    } else {
        zero_block(samples, stride, (ox, oy, bw, bh));
    }
}

/// Zeros the samples of a code-block left undecoded, `bw` by `bh` at column
/// `ox` and row `oy` of `samples`, rows `stride` apart.
#[inline]
fn zero_block<T: Copy + Default>(
    samples: &mut [T],
    stride: usize,
    (ox, oy, bw, bh): (usize, usize, usize, usize),
) {
    if bw == stride {
        // The rows lie one after another.
        zero_whole(samples, stride, (ox, oy, bw, bh));
    } else {
        for y in oy..oy + bh {
            let row = y * stride + ox;
            samples[row..row + bw].fill(T::default());
        }
    }
}

/// Zeros the samples of a code-block left undecoded, `bw` by `bh` at column
/// `ox` and row `oy` of `samples`, rows `stride` apart, together with what
/// lies between its rows: the caller's word that none of that is another
/// block's, nor read before it is written again. Most of a small
/// texture's code-blocks are left undecoded, and a fill for each of their
/// rows took as long as the rest of such a block.
#[inline]
fn zero_whole<T: Copy + Default>(
    samples: &mut [T],
    stride: usize,
    (ox, oy, bw, bh): (usize, usize, usize, usize),
) {
    if bh > 0 {
        let first = oy * stride + ox;
        samples[first..first + (bh - 1) * stride + bw].fill(T::default());
    }
}

/// [`store_block`] of a block decoded.
#[expect(
    clippy::too_many_arguments,
    reason = "a code-block's destination and dequantisation, read once from the tile"
)]
fn store_decoded<T: Lane>(
    samples: &mut [T],
    stride: usize,
    (ox, oy, bw, bh): (usize, usize, usize, usize),
    t1: &tier1::Decoder,
    roi: u32,
    factor: f32,
    ops: &Ops<T>,
    level: Isa,
) {
    if roi == 0 && t1.fast_used() {
        let first = oy * stride + ox;
        // Rows with nothing between them, as a block as wide as its band
        // lies in a level's halves in groups, go as one: on a block of 8
        // or 16 samples a row, a row at a time costs most of the transfer.
        let (stride, width) = if stride == bw {
            (bw * bh, bw * bh)
        } else {
            (stride, bw)
        };
        (ops.transfer)(
            level,
            &mut samples[first..],
            stride,
            t1.fast_rows(),
            width,
            factor,
        );
    } else {
        for y in 0..bh {
            let row = (oy + y) * stride + ox;
            for x in 0..bw {
                let (m, neg) = coefficient(t1, x, y, roi);
                samples[row + x] = (ops.sample)(m, neg, factor);
            }
        }
    }
}

/// A subband, one row of code-blocks at a time.
#[derive(Debug, Default)]
struct Strip<T> {
    band: Band,
    /// Bit-planes added by the region of interest shift.
    roi: u32,
    style: u8,
    /// The dequantisation factor a magnitude at twice its value takes,
    /// in the `f32` both Tier-1 decoders' samples are dequantised in.
    factor: f32,
    width: usize,
    stride: usize,
    /// The row held, decoded here; decoded ahead, only the line a chain of
    /// no level hands out.
    samples: Vec<T>,
    /// Whether the row held lies in `ints` as Tier-1 gave it, dequantised
    /// as its lines are copied out ([`holds_as_they_come`]): half the bytes
    /// of `f32` samples, written once and read once, and on threads moved
    /// between cores.
    pub(crate) integers: bool,
    /// The row held where the strip holds it as Tier-1 gave it
    /// ([`HELD_I16`]): decoded here, in the first; decoded ahead, a cell's
    /// samples each, as `cells`.
    ints: Vec<Vec<i16>>,
    /// The row held, decoded ahead: a cell's samples each, swapped with
    /// those of its feed's rows.
    cells: Vec<Vec<T>>,
    /// How a row decoded ahead is cut into cells.
    cut: Cells,
    /// Whether the row held lies in `cells`.
    celled: bool,
    /// Whether the row held is all zeros: decoded here, no code-block of
    /// it the decode needs was decoded, as of a short prefix's finer
    /// subbands none is, and its samples are yet to be written; decoded
    /// ahead, none has a pass to decode. Its rows are copied out as zeros,
    /// and the samples of one decoded here zeroed only where a row is read
    /// where it lies ([`row_at`](Self::row_at)).
    zero: bool,
    /// The subband rows the strip holds.
    y0: u32,
    y1: u32,
    /// The row of code-blocks the strip holds, or `u32::MAX`.
    held: u32,
    /// The subband columns a decode needs; only the code-blocks over them
    /// are decoded.
    cols: (u32, u32),
    /// The subband rows a decode needs, which a decode ahead decodes.
    rows: (u32, u32),
    /// Its feed in a decode ahead, or `u32::MAX`.
    feed: u32,
}

impl<T: Lane> Strip<T> {
    fn setup(
        &mut self,
        band: Band,
        (roi, style, integers): (u32, u8, bool),
        factor: f64,
        span: [(u32, u32); 2],
    ) {
        let [cols, rows] = span;
        self.band = band;
        self.roi = roi;
        self.style = style;
        self.integers = integers;
        self.factor = factor as f32;
        self.width = band.rect.width() as usize;
        self.stride = self.width;
        self.cols = (cols.0.max(band.rect.x0), cols.1.min(band.rect.x1));
        self.rows = (rows.0.max(band.rect.y0), rows.1.min(band.rect.y1));
        self.unheld();
    }

    /// Takes `band`, of the subband [`setup`](Self::setup) took, its
    /// quantisation alone differing, the factor its step gives, and whether
    /// its rows are held as Tier-1 gives them, which its bit-planes decide.
    fn restep(&mut self, band: Band, factor: f64, integers: bool) {
        self.band = band;
        self.factor = factor as f32;
        self.integers = integers;
    }

    /// Holds no row of code-blocks, and has no feed: as a decode starts.
    fn unheld(&mut self) {
        self.y0 = self.band.rect.y0;
        self.y1 = self.band.rect.y0;
        self.celled = false;
        self.zero = false;
        self.held = u32::MAX;
        self.feed = u32::MAX;
    }

    /// The code-block columns over the columns the decode needs.
    fn block_cols(&self) -> (u32, u32) {
        let band = self.band;
        if self.cols.0 >= self.cols.1 {
            return (0, 0);
        }
        let xcb = u32::from(band.xcb);
        let c0 = (self.cols.0 >> xcb).saturating_sub(band.bx0);
        let c1 = (((self.cols.1 - 1) >> xcb).saturating_sub(band.bx0) + 1).min(band.bw);
        (c0, c1)
    }

    /// Where subband row `v` lies among the lines of the row of code-blocks
    /// held, that row decoded where the strip holds another. A decode asks
    /// for rows in order but for a few before the first it needs, so rows
    /// of code-blocks it never needs are never decoded, and one is decoded
    /// twice at most.
    fn reach(&mut self, v: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<usize, Error> {
        let band = self.band;
        let k = (v >> band.ycb)
            .saturating_sub(band.by0)
            .min(band.bh.saturating_sub(1));
        if (v < self.y0 || v >= self.y1) && self.held != k {
            self.decode_row(k, ops, ctx)?;
        }
        Ok((v.saturating_sub(self.y0) as usize).min((self.y1 - self.y0) as usize - 1))
    }

    /// Subband row `v`, whole. Of a row decoded ahead, the columns the
    /// decode needs are gathered from its cells.
    fn row(&mut self, v: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        if self.width == 0 {
            return Ok(&[]);
        }
        let i = self.reach(v, ops, ctx)?;
        Ok(self.row_at(i))
    }

    /// Subband row `v` whole, as [`row`](Self::row) gives it, and the rows
    /// after it the strip holds decoded here, which lie `stride` samples
    /// apart: the rows from `v`'s first sample to the last's last, the
    /// stride and how many rows there are. A row decoded ahead, gathered
    /// into a line of its own, comes alone.
    fn rows_from(
        &mut self,
        v: u32,
        ops: &Ops<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<(&[T], usize, u32), Error> {
        if self.width == 0 {
            return Ok((&[], 0, 1));
        }
        let i = self.reach(v, ops, ctx)?;
        if self.celled || !(self.y0..self.y1).contains(&v) {
            return Ok((self.row_at(i), 0, 1));
        }
        let count = self.y1 - v;
        let start = i * self.stride;
        let end = start + (count as usize - 1) * self.stride + self.width;
        self.written();
        Ok((&self.samples[start..end], self.stride, count))
    }

    /// Writes the zeros of a row held all zeros ([`zero`](Self::zero))
    /// into its samples, where it is read where it lies.
    fn written(&mut self) {
        if self.zero {
            let len = (self.y1 - self.y0) as usize * self.stride;
            self.samples[..len].fill(T::default());
            self.zero = false;
        }
    }

    /// Whether subband row `v`, its row of code-blocks decoded where the
    /// strip holds another, is all zeros, no code-block of it decoded
    /// ([`zero`](Self::zero)); or for a subband of no column, which gives a
    /// line's half no sample.
    fn zero_at(&mut self, v: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<bool, Error> {
        if self.width == 0 {
            return Ok(true);
        }
        self.reach(v, ops, ctx)?;
        Ok(self.zero)
    }

    /// Row `i` of the row of code-blocks held, whole.
    fn row_at(&mut self, i: usize) -> &[T] {
        debug_assert!(!self.integers, "a row held as Tier-1 gave it read whole");
        if !self.celled {
            self.written();
            return &self.samples[i * self.stride..i * self.stride + self.width];
        }
        let cols = self.cut.cols();
        let line = &mut self.samples[..self.width];
        self.cut
            .gather(&self.cells, i, cols.clone(), &mut line[cols]);
        line
    }

    /// Copies columns `cols` of subband row `v`, counted from the subband's
    /// first and among those the decode needs, to `out`.
    fn copy(
        &mut self,
        v: u32,
        cols: Range<usize>,
        out: &mut [T],
        ops: &Ops<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<(), Error> {
        if self.width == 0 {
            return Ok(());
        }
        let i = self.reach(v, ops, ctx)?;
        self.copy_held(i, cols, out, ops, ctx.level);
        Ok(())
    }

    /// Where subband row `v` lies among the lines of the row of code-blocks
    /// held, where the strip holds it, so that [`reach`](Self::reach) would
    /// decode nothing and give it; 0 of a strip of no column, which
    /// [`copy`](Self::copy) and [`zero_at`](Self::zero_at) never reach.
    #[inline]
    fn held_index(&self, v: u32) -> Option<usize> {
        if self.width == 0 {
            Some(0)
        } else if self.holds(v) {
            Some((v - self.y0) as usize)
        } else {
            None
        }
    }

    /// [`zero_at`](Self::zero_at) of a row the strip holds
    /// ([`held_index`](Self::held_index)).
    #[inline]
    fn zero_held(&self) -> bool {
        self.width == 0 || self.zero
    }

    /// Copies columns `cols` of row `i` of the row of code-blocks held to
    /// `out`, as [`copy`](Self::copy) copies the row it reaches.
    #[inline]
    fn copy_held(&self, i: usize, cols: Range<usize>, out: &mut [T], ops: &Ops<T>, level: Isa) {
        if self.width == 0 {
            return;
        }
        if self.zero {
            out.fill(T::default());
        } else if let (true, Some(unhold)) = (self.integers, ops.unhold) {
            let factor = self.factor;
            if self.celled {
                self.cut.gather_by(&self.ints, i, cols, out, |out, held| {
                    unhold(level, held, out, factor);
                });
            } else {
                unhold(level, &self.ints[0][i * self.stride..][cols], out, factor);
            }
        } else if self.celled {
            self.cut.gather(&self.cells, i, cols, out);
        } else {
            out.copy_from_slice(&self.samples[i * self.stride..][cols]);
        }
    }

    /// Decodes the row of code-blocks that holds subband row `v` straight
    /// into `into`, where the strip has not already: each code-block at its
    /// place in the subband, the subband's first sample at `pad` and its
    /// rows `stride` apart, as the halves of a level's lines lie
    /// ([`Level::direct`]). The strip holds none of its samples. Gives
    /// whether it decoded a code-block: where it did not, the row's samples
    /// are all zeros.
    ///
    /// Where `DEFER`, the zeros of a code-block left undecoded are not
    /// written. The halves of a level's odd lines, read only where a
    /// code-block of LH or HH is decoded ([`Level::odd_zeros`]), are left
    /// as they are until one is: then `into` and `other`, the halves of the
    /// other of the two subbands, are filled with zeros whole, and `other`
    /// is taken; `None`, that was done already.
    fn fill<const DEFER: bool>(
        &mut self,
        v: u32,
        into: &mut [T],
        (stride, pad): (usize, usize),
        other: &mut Option<&mut [T]>,
        ops: &Ops<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<bool, Error> {
        let band = self.band;
        let k = (v >> band.ycb)
            .saturating_sub(band.by0)
            .min(band.bh.saturating_sub(1));
        let mut any = false;
        if (v < self.y0 || v >= self.y1) && self.held != k {
            self.held_row(k);
            self.zero = false;
            let first = (band.blocks + k * band.bw) as usize;
            let tile = ctx.tile;
            for cb in &tile.blocks[first..first + band.bw as usize] {
                let ox = pad + (cb.rect.x0 - band.rect.x0) as usize;
                let oy = (cb.rect.y0 - band.rect.y0) as usize;
                let (bw, bh) = (cb.rect.width() as usize, cb.rect.height() as usize);
                let decoded = ctx.decode_block(&band, cb, self.roi, self.style)?;
                any |= decoded;
                if DEFER {
                    if !decoded {
                        continue;
                    }
                    // The first code-block decoded of the two subbands:
                    // the zeros of every one left undecoded, before it and
                    // after it, are written at once.
                    if let Some(other) = other.take() {
                        into.fill(T::default());
                        other.fill(T::default());
                    }
                }
                if !decoded && bw == self.width {
                    // Between the rows of a block as wide as the subband lie
                    // only the margins and spare samples of the lines'
                    // halves.
                    zero_whole(into, stride, (ox, oy, bw, bh));
                    continue;
                }
                store_block(
                    into,
                    stride,
                    (ox, oy, bw, bh),
                    decoded,
                    ctx.t1,
                    self.roi,
                    self.factor,
                    ops,
                    ctx.level,
                );
            }
        }
        Ok(any)
    }

    /// Whether the strip holds subband row `v`.
    #[inline]
    fn holds(&self, v: u32) -> bool {
        (self.y0..self.y1).contains(&v)
    }

    /// The first subband row from `v` on that the strip does not hold.
    #[inline]
    fn unheld_from(&self, v: u32) -> u32 {
        if self.holds(v) { self.y1 } else { v }
    }

    /// Notes that the strip holds row `k` of code-blocks: its subband rows.
    fn held_row(&mut self, k: u32) {
        let band = self.band;
        self.held = k;
        let ycb = u32::from(band.ycb);
        self.y0 = ((band.by0 + k) << ycb).max(band.rect.y0);
        self.y1 = ((u64::from(band.by0 + k) + 1) << ycb).min(u64::from(band.rect.y1)) as u32;
    }

    /// Decodes row `k` of code-blocks into the strip, or where code-blocks
    /// are decoded ahead takes it from there.
    fn decode_row(&mut self, k: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<(), Error> {
        let band = self.band;
        self.held_row(k);
        let (y0, y1) = (self.y0, self.y1);
        // Decoded ahead, the row lies in the cells laid out for it, which
        // the strip swaps with its feed's.
        self.celled = ctx.ahead.is_some();
        self.zero = false;
        // Held as Tier-1 gives them, the samples lie in `ints`: decoded
        // here, in the first.
        let integers = self.integers;
        if !self.celled {
            let len = (y1 - y0) as usize * self.stride;
            if integers {
                if self.ints.is_empty() {
                    self.ints.try_reserve_exact(1)?;
                    self.ints.push(Vec::new());
                }
                grow_exact(&mut self.ints[0], len, 0)?;
            } else {
                grow_exact(&mut self.samples, len, T::default())?;
            }
        }
        let (c0, c1) = self.block_cols();
        if c0 >= c1 {
            return Ok(());
        }
        let first = (band.blocks + k * band.bw) as usize;
        let tile = ctx.tile;
        let blocks = &tile.blocks[first + c0 as usize..first + c1 as usize];
        // Decoded ahead, a row none of whose code-blocks has a pass to
        // decode is zeros whoever decodes it, as its cells then hold, and
        // is copied out as zeros rather than gathered from them.
        let empty = self.celled
            && blocks
                .iter()
                .all(|cb| cb.passes == 0 || block_planes(&band, cb, self.roi).is_none());
        if let Some(ahead) = ctx.ahead
            && ahead.take::<T>(self.feed, k, (&mut self.cells, &mut self.ints), ctx)?
        {
            self.zero = empty;
            return Ok(());
        }
        // Decoded here, the undecoded blocks before the first decoded are
        // zeroed only when one is: a row with none stays unwritten, as
        // all zeros ([`zero`](Self::zero)).
        let mut none = !self.celled;
        // Held as Tier-1 gives them and decoded here, most HT blocks'
        // samples Tier-1 writes into the row itself ([`held`]).
        let direct = integers && !self.celled && self.style & block_style::HT != 0;
        for (i, cb) in blocks.iter().enumerate() {
            let ox = (cb.rect.x0 - band.rect.x0) as usize;
            let oy = (cb.rect.y0 - y0) as usize;
            let (bw, bh) = (cb.rect.width() as usize, cb.rect.height() as usize);
            let (decoded, wrote) = if direct {
                let held = (&mut self.ints[0][oy * self.stride + ox..], self.stride);
                ctx.decode_block_held(&band, cb, (self.roi, self.style), held)?
            } else {
                (ctx.decode_block(&band, cb, self.roi, self.style)?, false)
            };
            if none {
                if !decoded {
                    continue;
                }
                none = false;
                for cb in &blocks[..i] {
                    let ox = (cb.rect.x0 - band.rect.x0) as usize;
                    let oy = (cb.rect.y0 - y0) as usize;
                    let (bw, bh) = (cb.rect.width() as usize, cb.rect.height() as usize);
                    if integers {
                        zero_block(&mut self.ints[0], self.stride, (ox, oy, bw, bh));
                    } else {
                        zero_block(&mut self.samples, self.stride, (ox, oy, bw, bh));
                    }
                }
            }
            if wrote {
                continue;
            }
            if integers {
                // Into the row whole, or into the block's cell of it.
                let (ints, stride, ox) = if self.celled {
                    let cell = self.cut.of_block(i as u32);
                    let (at, width) = self.cut.span(cell);
                    (&mut self.ints[cell], width, ox - at)
                } else {
                    (&mut self.ints[0], self.stride, ox)
                };
                store_block(
                    ints,
                    stride,
                    (ox, oy, bw, bh),
                    decoded,
                    ctx.t1,
                    self.roi,
                    self.factor,
                    &HELD_I16,
                    ctx.level,
                );
                continue;
            }
            // Into the row whole, or into the block's cell of it.
            let (samples, stride, ox) = if self.celled {
                let cell = self.cut.of_block(i as u32);
                let (at, width) = self.cut.span(cell);
                (&mut self.cells[cell], width, ox - at)
            } else {
                (&mut self.samples, self.stride, ox)
            };
            store_block(
                samples,
                stride,
                (ox, oy, bw, bh),
                decoded,
                ctx.t1,
                self.roi,
                self.factor,
                ops,
                ctx.level,
            );
        }
        self.zero = none || empty;
        Ok(())
    }
}

/// One level of synthesis: the resolution `rect`, from the level below and
/// three subbands.
#[derive(Debug, Default)]
struct Level<T> {
    rect: Rect,
    width: usize,
    /// The samples from one line of the ring to the next
    /// ([`ring_stride`]).
    stride: usize,
    ring: Vec<T>,
    /// Where the ring's first line starts in it: on a cache line.
    base: usize,
    /// The lines the ring holds ([`ring_slots`]).
    slots: usize,
    /// The line each ring slot holds, or `u32::MAX`.
    held: [u32; DEEP_RING],
    /// The lifting steps each slot's line has had.
    stage: [u8; DEEP_RING],
    lo: Vec<T>,
    hi: Vec<T>,
    /// Held whole, every line's halves, [`line_half`](Self::line_half)
    /// samples each, in the order of the lines' slots.
    lo_lines: Vec<T>,
    hi_lines: Vec<T>,
    /// The samples of each line's halves in `lo_lines` and `hi_lines`: its
    /// margins and its own, a few to spare ([`TIGHT`]); in groups, its own
    /// and those to the group's end ([`grouped`](Self::grouped)).
    line_half: usize,
    /// Where a half's first sample lies in its buffer: [`MARGIN`] in a
    /// level's lines held whole, none in groups, else [`PAD`].
    pad: usize,
    /// The factor lines from the level below take as they enter.
    below_factor: f32,
    /// The columns a decode needs of this level's lines; only they are
    /// synthesised.
    cols: (u32, u32),
    /// The extension of each half, low-pass then high-pass: each of its
    /// margin's places and the place of the sample it takes, the first
    /// [`kept`](Self::kept) of each in use.
    margins: [[(usize, usize); 2 * MARGIN as usize]; 2],
    /// The margin places of each half filled: every one, but in a level's
    /// lines held whole only those the steps update or read.
    kept: [usize; 2],
    /// The resolution, columns and place of a half's first sample the plan
    /// was worked out for ([`plan`](Self::plan)).
    planned: Option<(Rect, (u32, u32), usize)>,
    /// Where a line's steps run in the halves.
    across: Across,
    /// Whether the level holds every line, each a line's width after the
    /// last, the even lines first and then the odd ([`WHOLE`]), and is
    /// synthesised whole the first time a line of it is asked for.
    whole: bool,
    /// The even lines of a level held whole.
    evens: usize,
    /// Whether a level held whole has been synthesised.
    done: bool,
    /// Whether the odd lines of a level held whole and decoded straight
    /// into ([`fill_direct`]) are all zeros, no code-block of the two
    /// subbands they come from decoded, as of a short prefix's finer
    /// levels: synthesised horizontally they are zeros, every step keeping
    /// zeros as they are, and they are written so, the even lines alone
    /// synthesised ([`horizontal_lines`](Self::horizontal_lines)).
    odd_zeros: bool,
    /// Whether the code-blocks of the level's subbands, and of the lowest
    /// resolution's below the first level, are decoded straight into the
    /// halves of its lines, no strip between ([`fill_direct`]): where every
    /// level of the chain is held whole and synthesised by lines, and no
    /// code-block is decoded ahead.
    direct: bool,
    /// Whether a level synthesised whole by lines holds each line's halves
    /// in a group of [`line_half`](Self::line_half) samples with no margin,
    /// half its row's stride, and is synthesised across by
    /// [`Ops::across_groups`]: lines of at most [`GROUPED`] samples of a
    /// sample type with such a kernel, and of samples wider than 16 bits,
    /// lines of 2, 4, 8, 16 or 32, whose halves fill their groups.
    grouped: bool,
}

/// The most samples of a line of a level synthesised whole whose halves lie
/// in groups ([`Level::grouped`]): two groups of 16, a vector of 16 lanes
/// each, so that a vector of the widest instruction set's 16-bit lanes
/// holds two lines.
const GROUPED: usize = 32;

impl<T: Lane> Level<T> {
    /// Lays the level out for the resolution `rect`, whose lines from the
    /// level below take `below_factor`, of which a decode needs the columns
    /// `cols`: a ring of `slots` lines, or where `whole` every line; in
    /// groups ([`grouped`](Self::grouped)) where `groups`, which says the
    /// sample type's kernels synthesise lines so.
    fn setup(
        &mut self,
        rect: Rect,
        below_factor: f32,
        cols: (u32, u32),
        slots: usize,
        (whole, groups): (bool, bool),
    ) -> Result<(), Error> {
        self.rect = rect;
        self.cols = cols;
        self.width = rect.width() as usize;
        self.whole = whole;
        self.done = false;
        let size = size_of::<T>();
        // Of wider samples, whose lines lie a line's own apart with nothing
        // between ([`whole_stride`]), only lines that fill both groups:
        // halves of a power of two, which a kernel's lanes take whole.
        let fills = size == 2 || self.width.is_power_of_two();
        self.grouped = groups && self.by_lines() && self.width <= GROUPED && fills;
        // Held whole, the lines lie end to end, so that a lifting step runs
        // over all it updates at once.
        if whole {
            self.slots = rect.height() as usize;
            self.stride = if self.by_lines() {
                whole_stride(self.width, size)
            } else {
                self.width
            };
            self.evens = (rect.y1.div_ceil(2) - rect.y0.div_ceil(2)) as usize;
        } else {
            self.slots = slots;
            self.stride = ring_stride(self.width as u64, size) as usize;
        }
        let slots = self.slots;
        let lead = ring_lead(size) as usize;
        grow_exact(&mut self.ring, slots * self.stride + lead, T::default())?;
        // The samples to the next cache line from where the ring's memory
        // starts, which is on a sample.
        self.base = self.ring.as_ptr().addr().wrapping_neg() % CACHE_LINE / size;
        // Synthesised whole by lines, the level's halves lie a line's own
        // apart, every step run over them all at once; otherwise each line's
        // in a buffer of its own, with room for a sweep.
        if self.by_lines() {
            // In groups, each line's halves fill half its row's stride, 8 or
            // 16 samples, from the group's first.
            let (pad, half) = if self.grouped {
                (0, self.stride / 2)
            } else {
                (
                    MARGIN as usize,
                    MARGIN as usize + self.width.div_ceil(2) + TIGHT,
                )
            };
            self.pad = pad;
            self.line_half = half;
            // Room for the steps to run on to whole vectors past the last
            // line's samples ([`kernels::across_tight`]), and in groups for a
            // vector of lines past the last line's group.
            let room = slots * half + 2 * kernels::WHOLE_RUN;
            grow_exact(&mut self.lo_lines, room, T::default())?;
            grow_exact(&mut self.hi_lines, room, T::default())?;
        } else {
            self.pad = PAD;
            let half = PAD + self.width.div_ceil(2) + TRAIL;
            self.line_half = half;
            grow_exact(&mut self.lo, half, T::default())?;
            grow_exact(&mut self.hi, half, T::default())?;
        }
        // A ring's lines are tracked one by one; a level held whole is
        // synthesised at once.
        if !whole {
            self.held = [u32::MAX; DEEP_RING];
            self.stage = [0; DEEP_RING];
        }
        self.below_factor = below_factor;
        // Laid out as the decode before laid it, the level keeps its plan.
        let planned = Some((rect, cols, self.pad));
        if self.planned != planned {
            self.plan();
            self.planned = planned;
        }
        Ok(())
    }

    /// Works out where the level's lines are synthesised horizontally: the
    /// extension's margins and each step's samples, which are the same for
    /// every line of the level.
    fn plan(&mut self) {
        let pad = self.pad;
        self.margins = [[(pad, pad); 2 * MARGIN as usize]; 2];
        if self.grouped {
            // Synthesised in groups, the lines have no margin, and their
            // kernel works out its samples from the resolution alone.
            self.kept = [0; 2];
            self.across = Across::default();
            return;
        }
        self.across = Across::new((self.rect.x0, self.rect.x1), self.cols, pad);
        let n = self.width;
        if n < 2 {
            return;
        }
        let x0 = i64::from(self.rect.x0);
        let x1 = i64::from(self.rect.x1);
        let even_first = x0 % 2 == 0;
        let nl = (x1 + 1) / 2 - (x0 + 1) / 2;
        let nh = n as i64 - nl;
        // The halves' first positions, and the extension's margins.
        let xl = x0 + i64::from(!even_first);
        let xh = x0 + i64::from(even_first);
        for (margins, (first, count)) in self.margins.iter_mut().zip([(xl, nl), (xh, nh)]) {
            let places = (-MARGIN..0).chain(count as isize..count as isize + MARGIN);
            for (m, i) in margins.iter_mut().zip(places) {
                let p = reflect(first + 2 * i as i64, x0, x1);
                *m = (
                    (pad as isize + i) as usize,
                    pad + ((p - first) / 2) as usize,
                );
            }
        }
        self.kept = [2 * MARGIN as usize; 2];
        if self.by_lines() {
            // Each step's samples, and those it reads, lie within a line's.
            let fits = self.across.steps.iter().all(|&(xs, os, len)| {
                len == 0 || (xs + len <= self.line_half && os + len < self.line_half)
            });
            debug_assert!(fits, "halves of {} for {:?}", self.line_half, self.across);
            // Every line's margins are filled, a few samples each: only the
            // places a step updates, from the sample there, or reads. A
            // sweep, which reads further, takes no level's lines held whole.
            let mut reach = [(usize::MAX, 0usize); 2];
            for (s, &(xs, os, len)) in self.across.steps.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let (x, other) = if s % 2 == 0 { (0, 1) } else { (1, 0) };
                reach[x] = (reach[x].0.min(xs), reach[x].1.max(xs + len));
                reach[other] = (reach[other].0.min(os), reach[other].1.max(os + len + 1));
            }
            for (h, &(lo, hi)) in reach.iter().enumerate() {
                let margins = &mut self.margins[h];
                let mut kept = 0;
                for i in 0..margins.len() {
                    if (lo..hi).contains(&margins[i].0) {
                        margins[kept] = margins[i];
                        kept += 1;
                    }
                }
                self.kept[h] = kept;
            }
        } else {
            debug_assert!(
                self.across
                    .sweep(
                        kernels::SWEEP,
                        self.lo.len(),
                        self.hi.len(),
                        self.span().len()
                    )
                    .is_some(),
                "halves of {} samples for a sweep of {:?}",
                self.lo.len(),
                self.across
            );
        }
    }

    fn line(&self, slot: usize) -> &[T] {
        let at = self.at(slot);
        &self.ring[at..at + self.width]
    }

    /// Moves the lines a deep ring still needs into the slots of the usual
    /// ring, which the level goes on with: once the first line of a window
    /// that starts below the resolution's first has been handed out.
    ///
    /// That first line asks for the lines about it from the last down,
    /// more than the usual ring holds. Once it is handed out, the lines
    /// before it are needed no more, and the lines after it stand as a
    /// sweep from the resolution's first line would have left them: each
    /// has had the steps the first line's own needed of it, and none
    /// besides. So the level goes on as that sweep would, in a ring a
    /// quarter the size, which stays in a core's cache.
    fn settle(&mut self) {
        let usual = ring_slots(self.rect.height(), false);
        if usual >= self.slots {
            return;
        }
        let was = self.slots;
        self.slots = usual;
        let held = std::mem::replace(&mut self.held, [u32::MAX; DEEP_RING]);
        let stage = std::mem::replace(&mut self.stage, [0; DEEP_RING]);
        let Some(last) = held[..was].iter().copied().filter(|&y| y != u32::MAX).max() else {
            return;
        };
        // The last lines loaded, as many as the usual ring holds: no two
        // of them take one slot of it, so none is moved onto another.
        for y in last.saturating_sub(usual as u32 - 1)..=last {
            let from = y as usize & (was - 1);
            if held[from] != y {
                continue;
            }
            let to = self.slot(y);
            if from != to {
                let (at, moved) = (self.at(from), self.at(to));
                self.ring.copy_within(at..at + self.width, moved);
            }
            self.held[to] = y;
            self.stage[to] = stage[from];
        }
    }

    /// Where the line in ring slot `slot` starts in the ring.
    fn at(&self, slot: usize) -> usize {
        self.base + slot * self.stride
    }

    /// Whether the ring's lines are brought through the lifting steps by
    /// [`sweep`], loaded one at a time in order, rather than by [`ensure`]
    /// ([`sweep_in_order`](Self::sweep_in_order)).
    #[inline]
    fn swept(&self) -> bool {
        !self.whole && self.stage[DEEP_RING - 1] == SWEPT
    }

    /// Has [`sweep`] bring the ring's lines through the lifting steps, from
    /// its first: every ring but one for a window that starts below the
    /// resolution's first line, whose first line asks for lines from the
    /// last down, and which holds [`DEEP_RING`] lines. The sweep's state
    /// lies past the [`RING`] slots such a ring holds, in its slots' line
    /// and stage arrays, so that a level is no larger: the next line it
    /// loads, at [`SWEEP_AT`] of `held`, and the next each lifting step
    /// takes, after it; the mark [`SWEPT`] in the last of `stage`.
    fn sweep_in_order(&mut self) {
        debug_assert!(
            !self.whole && self.slots <= SWEEP_AT,
            "{} slots swept",
            self.slots
        );
        let y0 = self.rect.y0;
        let (even, odd) = (y0.next_multiple_of(2), y0 | 1);
        self.held[SWEEP_AT..SWEEP_AT + 5].copy_from_slice(&[y0, even, odd, even, odd]);
        self.stage[DEEP_RING - 1] = SWEPT;
    }

    /// The next line [`sweep`] loads.
    #[inline]
    fn loaded(&self) -> u32 {
        self.held[SWEEP_AT]
    }

    /// Notes that [`sweep`] has loaded the lines before `y`.
    #[inline]
    fn loaded_to(&mut self, y: u32) {
        self.held[SWEEP_AT] = y;
    }

    /// The next line lifting step `s` takes, in a ring [`sweep`] brings.
    #[inline]
    fn stepped(&mut self, s: usize) -> &mut u32 {
        &mut self.held[SWEEP_AT + 1 + s]
    }

    /// Whether [`lift_whole`] skips the level's first lifting step: held
    /// whole and synthesised by lines, its odd lines zeros
    /// ([`odd_zeros`](Self::odd_zeros)), and its even lines of
    /// [`FIRST_STEP_SKIPPED`] samples at least.
    fn first_step_skipped(&self) -> bool {
        self.by_lines() && self.odd_zeros && self.evens * self.stride >= FIRST_STEP_SKIPPED
    }

    /// Whether a level held whole is synthesised horizontally all its lines
    /// at once: those of two samples and more, two lines and more.
    fn by_lines(&self) -> bool {
        self.whole && self.width >= 2 && self.rect.height() >= 2
    }

    /// The ring slot line `y` takes; the ring's lines are a power of two.
    /// Held whole, the slot of each line: the even lines first, then the odd.
    fn slot(&self, y: u32) -> usize {
        if self.whole {
            let half = (y / 2) as usize;
            return if y.is_multiple_of(2) {
                half - self.rect.y0.div_ceil(2) as usize
            } else {
                self.evens + half - (self.rect.y0 / 2) as usize
            };
        }
        y as usize & (self.slots - 1)
    }

    /// The samples of the halves the columns need, as ranges of the
    /// low-pass and high-pass halves.
    fn halves(&self) -> (Range<usize>, Range<usize>) {
        let n = needed((self.rect.x0, self.rect.x1), self.cols);
        let (l, h) = (low(n), high(n));
        let (l0, h0) = (self.rect.x0.div_ceil(2), self.rect.x0 / 2);
        (
            (l.0 - l0) as usize..(l.1 - l0) as usize,
            (h.0 - h0) as usize..(h.1 - h0) as usize,
        )
    }

    /// The columns as a range of a line.
    fn span(&self) -> Range<usize> {
        (self.cols.0 - self.rect.x0) as usize..(self.cols.1 - self.rect.x0) as usize
    }

    /// The stage at which line `y` is final.
    fn last_stage(&self, y: u32, ops: &Ops<T>) -> u8 {
        if self.rect.height() < 2 {
            0
        } else {
            ops.steps.len() as u8 - u8::from(y.is_multiple_of(2))
        }
    }

    /// Synthesises every line of a level held whole horizontally from the
    /// halves gathered for it, as [`horizontal`](Self::horizontal) does one:
    /// the even lines' low-pass halves scaled where they came from the level
    /// below (`from_below`), each line's margins, then every line at once.
    fn horizontal_lines(&mut self, from_below: bool, ops: &Ops<T>, level: Isa) {
        let half = self.line_half;
        let lines = self.rect.height() as usize;
        #[expect(
            clippy::float_cmp,
            reason = "a level with nothing to scale by is given exactly 1.0"
        )]
        if from_below && self.below_factor != 1.0 && self.evens > 0 {
            // Each even line's whole half: the samples [`load`] scales, and
            // spare samples past the margins, which no result depends on.
            (ops.scale)(
                level,
                &mut self.lo_lines[..self.evens * half],
                self.below_factor,
            );
        }
        if let Some(across) = ops.across_groups.filter(|_| self.grouped) {
            let (x0, x1) = (self.rect.x0, self.rect.x1);
            let lo = (x1.div_ceil(2) - x0.div_ceil(2)) as usize;
            let plan = Groups {
                group: half,
                lines,
                lo,
                hi: self.width - lo,
                lo_first: x0.is_multiple_of(2),
            };
            let out = &mut self.ring[self.base..self.base + lines * self.stride];
            across(level, &self.lo_lines, &self.hi_lines, out, &plan);
            return;
        }
        // Odd lines of zeros are written so, and the even lines, which lie
        // first, synthesised alone. Where the first lifting step is skipped
        // and the second writes such lines ([`Ops::second_from_zeros`]),
        // they are left as they are, for it.
        let lines = if self.odd_zeros && self.evens > 0 {
            if ops.second_from_zeros.is_none() || !self.first_step_skipped() {
                self.ring[self.base + self.evens * self.stride..self.base + lines * self.stride]
                    .fill(T::default());
            }
            self.evens
        } else {
            lines
        };
        // Each margin sample down every line at once: the lines are alike,
        // and each takes the same moves in the same order as one at a time.
        let halves = [
            &mut self.lo_lines[..lines * half],
            &mut self.hi_lines[..lines * half],
        ];
        for (lines, (margins, &kept)) in halves.into_iter().zip(self.margins.iter().zip(&self.kept))
        {
            for &(to, from) in &margins[..kept] {
                debug_assert!(to.max(from) < half, "a margin past its half");
                if to.max(from) < half {
                    for line in lines.chunks_exact_mut(half) {
                        line[to] = line[from];
                    }
                }
            }
        }
        let out = &mut self.ring[self.base..self.base + lines * self.stride];
        // The halves whole, with the room past the last line's that the
        // steps run on into.
        (ops.across_tight)(
            level,
            &mut self.lo_lines,
            &mut self.hi_lines,
            half,
            out,
            self.stride,
            &self.across,
        );
    }

    /// Synthesises a line horizontally from its low-pass half `lo` and
    /// high-pass half `hi`, already in the halves' buffers, into `slot`.
    fn horizontal(&mut self, slot: usize, ops: &Ops<T>, level: Isa) {
        let n = self.width;
        let out = self.at(slot);
        if n == 0 {
            return;
        }
        if n == 1 {
            self.ring[out] = if self.rect.x0.is_multiple_of(2) {
                self.lo[self.pad]
            } else {
                (ops.lone)(self.hi[self.pad])
            };
            return;
        }
        // The extension: a margin's samples are the line's own, reflected.
        for &(to, from) in &self.margins[0][..self.kept[0]] {
            self.lo[to] = self.lo[from];
        }
        for &(to, from) in &self.margins[1][..self.kept[1]] {
            self.hi[to] = self.hi[from];
        }
        let span = self.span();
        (ops.across)(
            level,
            &mut self.lo,
            &mut self.hi,
            &mut self.ring[out + span.start..out + span.end],
            &self.across,
        );
    }

    /// Halves line `y` in `slot` where the level is a column of one line
    /// and the line odd (1D_SR, F.3.6), as it is loaded.
    #[inline]
    fn halve_lone(&mut self, slot: usize, y: u32, ops: &Ops<T>) {
        if self.rect.height() == 1 && y % 2 == 1 {
            let s = self.at(slot);
            let (c0, c1) = (self.cols.0 - self.rect.x0, self.cols.1 - self.rect.x0);
            for v in &mut self.ring[s + c0 as usize..s + c1 as usize] {
                *v = (ops.lone)(*v);
            }
        }
    }
}

/// The subbands and levels of one tile-component, rooted at the resolution
/// a decode asks for.
#[derive(Debug, Default)]
pub(crate) struct Chain<T: 'static> {
    /// The levels in use come first; the rest are kept for later decodes.
    levels: Vec<Level<T>>,
    level_count: usize,
    /// The lowest resolution's subband, then each level's three.
    strips: Vec<Strip<T>>,
    /// The resolution handed out.
    rect: Rect,
    /// The part of it a decode asks for.
    window: Rect,
    /// Whether the levels' rings are deep for a first line yet to be
    /// handed out ([`Level::settle`]).
    deep: bool,
    /// What the chain was last laid out for ([`SetFor`]).
    set_for: Option<SetFor>,
    /// The laying out of the layout's subbands whose steps the strips took
    /// ([`Tile::bands_laid`]).
    stepped: u64,
    /// What a tap says of the chain's lines ([`crate::rows`]).
    tap: ChainTap,
}

/// What a chain is laid out for: the tile's layout ([`Tile::generation`]),
/// the tile-component, the resolution and window handed out, the sample
/// type and wavelet and whether in fixed point, the precision, shift and
/// style, and whether rings or strips are forced (tests alone). A chain
/// laid out again for the same, every level held whole, comes to all it
/// came to, and keeps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SetFor {
    generation: u64,
    comp: usize,
    top: u8,
    window: Rect,
    ops: usize,
    fixed: bool,
    precision: u8,
    roi: u8,
    style: u8,
    forced: (bool, bool),
}

/// A level's factors for its even and odd lines in each direction: the
/// 9/7's K and 1 / K, or for a line of one sample, 1 and the halving 1D_SR
/// (F.3.6) gives it; horizontal even and odd, then vertical.
fn level_factors<T>(ops: &Ops<T>, r: &Rect) -> (f64, f64, f64, f64) {
    if ops.reversible {
        return (1.0, 1.0, 1.0, 1.0);
    }
    // A line's odd samples enter at half where the steps across it hold
    // them so; the columns' at their own value. Each quotient is of
    // constants, worked out as the code is compiled.
    let odd = if ops.odd_half { 0.5 / K } else { 1.0 / K };
    let dim = |n: u32, odd: f64| if n >= 2 { (K, odd) } else { (1.0, 0.5) };
    let (he, ho) = dim(r.width(), odd);
    let (ve, vo) = dim(r.height(), 1.0 / K);
    (he, ho, ve, vo)
}

/// The unit of a chain set up for `s`, which every subband's factor takes
/// beside its step and its level's factors: magnitudes are at twice their
/// value, and 16-bit samples carry the fixed point's fraction bits for the
/// component's range.
fn unit(s: &Setup<'_>, fixed: bool) -> f64 {
    if fixed {
        crate::tile::pow2(FIX as i32 - i32::from(s.precision)) / 2.0
    } else {
        0.5
    }
}

/// The factor the lowest resolution's subband takes its magnitudes into
/// the samples of a chain by, its step aside: the first level's factors
/// for even lines, or 1 in a chain of no level. `first` is the first
/// level's resolution, where the chain has one.
fn lowest_factor<T>(ops: &Ops<T>, first: Option<&Rect>) -> f64 {
    match first {
        Some(r) => {
            let (he, _, ve, _) = level_factors(ops, r);
            he * ve
        }
        None => 1.0,
    }
}

/// The factor a subband of orientation `orient` above the lowest
/// resolution takes its magnitudes into the samples of a chain by, its
/// step aside, of its level's factors `f` ([`level_factors`]).
fn oriented_factor((he, ho, ve, vo): (f64, f64, f64, f64), orient: Orient) -> f64 {
    match orient {
        Orient::Hl => ho * ve,
        Orient::Lh => he * vo,
        Orient::Hh => ho * vo,
        Orient::Ll => 1.0,
    }
}

/// How a tile-component is decoded.
pub(crate) struct Setup<'a> {
    pub(crate) tile: &'a Tile,
    pub(crate) comp: usize,
    /// The resolution to hand out.
    pub(crate) top: u8,
    /// The part of that resolution to hand out.
    pub(crate) window: Rect,
    pub(crate) precision: u8,
    pub(crate) roi: u8,
    pub(crate) style: u8,
}

/// The most resolutions a tile-component has: 32 levels and the lowest.
const MAX_RESOLUTIONS: usize = 33;

/// The positions of a level's halves along one direction that its
/// positions `span` need: their own and four on either side, which the four
/// lifting steps reach, within the level's extent `extent`.
fn needed(extent: (u32, u32), span: (u32, u32)) -> (u32, u32) {
    let n0 = span.0.saturating_sub(4).max(extent.0);
    let n1 = span.1.saturating_add(4).min(extent.1).max(n0);
    (n0, n1)
}

/// The low-pass samples of positions `n0..n1`: those of even positions.
fn low((n0, n1): (u32, u32)) -> (u32, u32) {
    (n0.div_ceil(2), n1.div_ceil(2))
}

/// The high-pass samples of positions `n0..n1`: those of odd positions.
fn high((n0, n1): (u32, u32)) -> (u32, u32) {
    (n0 / 2, n1 / 2)
}

impl<T: Lane> Chain<T> {
    /// Reserved storage, including levels and strips kept from earlier decodes.
    pub(crate) fn held_bytes(&self) -> u64 {
        use crate::limits::held;
        held(&self.levels)
            + held(&self.strips)
            + self
                .levels
                .iter()
                .map(|l| {
                    held(&l.ring)
                        + held(&l.lo)
                        + held(&l.hi)
                        + held(&l.lo_lines)
                        + held(&l.hi_lines)
                })
                .sum::<u64>()
            + self
                .strips
                .iter()
                .map(|s| {
                    held(&s.samples)
                        + held(&s.cells)
                        + s.cells.iter().map(held).sum::<u64>()
                        + held(&s.ints)
                        + s.ints.iter().map(held).sum::<u64>()
                })
                .sum::<u64>()
    }

    /// Notes for the taps the chain's component and resolution, and the
    /// factor its lowest resolution's samples carry ([`ChainTap`]).
    #[cfg(feature = "rows")]
    fn set_tap(&mut self, s: &Setup<'_>, ops: &Ops<T>) {
        let res = s.tile.comp_resolutions(s.comp);
        let first = (s.top >= 1).then(|| &res[1].rect);
        self.tap = ChainTap::new(s.comp, s.top, lowest_factor(ops, first));
    }

    /// Nothing, without the `rows` feature.
    #[cfg(not(feature = "rows"))]
    #[expect(clippy::unused_self, reason = "the form the `rows` feature's takes")]
    fn set_tap(&mut self, _: &Setup<'_>, _: &Ops<T>) {}

    /// Lays the chain out for a tile-component.
    pub(crate) fn setup(&mut self, s: &Setup<'_>, ops: &Ops<T>, fixed: bool) -> Result<(), Error> {
        self.set_tap(s, ops);
        let set_for = SetFor {
            generation: s.tile.generation(),
            comp: s.comp,
            top: s.top,
            window: s.window,
            ops: std::ptr::from_ref(ops).addr(),
            fixed,
            precision: s.precision,
            roi: s.roi,
            style: s.style,
            forced: (ring_only(), strips_only()),
        };
        if let Some(was) = self.set_for
            && self.levels[..self.level_count].iter().all(|l| l.whole)
        {
            if was == set_for {
                self.again();
                if self.stepped != s.tile.bands_laid() {
                    self.restep(s, ops, fixed);
                }
                return Ok(());
            }
            // Another layout's tile-component, whose subbands and levels lie
            // as those it was set up for, comes to all the chain came to
            // but the subbands' steps and code-blocks: the next texture of
            // a viewer's stream, of a kind whose layout the decoder keeps
            // beside another's ([`Tile::generation`]). So does one of the
            // other wavelet in the same samples, but for the factors the
            // wavelet gives the subbands and levels: the next texture of
            // the other of the 5/3 and the 9/7, both in 16 bits.
            let alike = SetFor {
                generation: was.generation,
                ops: was.ops,
                fixed: was.fixed,
                ..set_for
            } == was;
            if alike && (was.generation == set_for.generation || self.lies_as(s)) {
                self.again();
                self.restep(s, ops, fixed);
                self.set_for = Some(set_for);
                return Ok(());
            }
        }
        #[cfg(test)]
        CHAINS_SET_UP.set(CHAINS_SET_UP.get() + 1);
        self.set_for = None;
        let res = s.tile.comp_resolutions(s.comp);
        let top = usize::from(s.top);
        self.level_count = top;
        if self.levels.len() < top {
            self.levels.try_reserve_exact(top - self.levels.len())?;
            self.levels.resize_with(top, Level::default);
        }
        let strips = 1 + 3 * top;
        if self.strips.len() < strips {
            self.strips.try_reserve_exact(strips - self.strips.len())?;
            self.strips.resize_with(strips, Strip::default);
        }
        let rect = res[top].rect;
        self.rect = rect;
        self.window = Rect {
            x0: s.window.x0.clamp(rect.x0, rect.x1),
            y0: s.window.y0.clamp(rect.y0, rect.y1),
            x1: s.window.x1.clamp(rect.x0, rect.x1),
            y1: s.window.y1.clamp(rect.y0, rect.y1),
        };
        // Each resolution's columns and rows the decode needs, from the top
        // down: the window's, then below each level the low-pass samples of
        // the positions its own need.
        let mut cols = [(0u32, 0u32); MAX_RESOLUTIONS];
        let mut rows = [(0u32, 0u32); MAX_RESOLUTIONS];
        cols[top] = (self.window.x0, self.window.x1.max(self.window.x0));
        rows[top] = (self.window.y0, self.window.y1.max(self.window.y0));
        for r in (1..=top).rev() {
            let rect = res[r].rect;
            cols[r - 1] = low(needed((rect.x0, rect.x1), cols[r]));
            rows[r - 1] = low(needed((rect.y0, rect.y1), rows[r]));
        }
        let deep = self.window.y0 > rect.y0;
        self.deep = deep;
        let roi = u32::from(s.roi);
        let unit = unit(s, fixed);
        let bands = s.tile.res_bands(&res[0]);
        let first = (top >= 1).then(|| &res[1].rect);
        let ll = bands[0].step * unit * lowest_factor(ops, first);
        let integers = holds_as_they_come(ops, &bands[0], roi, top == 0);
        self.strips[0].setup(bands[0], (roi, s.style, integers), ll, [cols[0], rows[0]]);
        for (r, level) in res.iter().enumerate().take(top + 1).skip(1) {
            let factors = level_factors(ops, &level.rect);
            let (he, _, ve, _) = factors;
            let bands = s.tile.res_bands(level);
            let rect = level.rect;
            let n = needed((rect.x0, rect.x1), cols[r]);
            let v = needed((rect.y0, rect.y1), rows[r]);
            for (b, band) in bands.iter().enumerate() {
                let span = match band.orient {
                    Orient::Hl => [high(n), low(v)],
                    Orient::Lh => [low(n), high(v)],
                    Orient::Hh => [high(n), high(v)],
                    Orient::Ll => [low(n), low(v)],
                };
                let factor = band.step * unit * oriented_factor(factors, band.orient);
                let integers = holds_as_they_come(ops, band, roi, false);
                self.strips[1 + 3 * (r - 1) + b].setup(
                    *band,
                    (roi, s.style, integers),
                    factor,
                    span,
                );
            }
            let below = if r == 1 { 1.0 } else { he * ve };
            let slots = ring_slots(level.rect.height(), deep);
            // Small and needed whole, the level holds every line.
            let whole = may_hold_whole(rect, deep)
                && !ring_only()
                && rows[r] == (rect.y0, rect.y1)
                && cols[r] == (rect.x0, rect.x1);
            let groups = ops.across_groups.is_some();
            self.levels[r - 1].setup(level.rect, below as f32, cols[r], slots, (whole, groups))?;
            // Asked for from its first line, a ring's lines are asked for in
            // order.
            if !whole && !deep && !ensured_only() {
                self.levels[r - 1].sweep_in_order();
            }
        }
        let levels = &mut self.levels[..top];
        let direct = !strips_only() && levels.iter().all(Level::by_lines);
        for lv in levels {
            lv.direct = direct;
        }
        self.set_for = Some(set_for);
        self.stepped = s.tile.bands_laid();
        Ok(())
    }

    /// Takes the subbands of a layout whose subbands and levels lie as
    /// those the chain was set up for ([`lies_as`](Self::lies_as)) into its
    /// strips, with the factors their steps give, and gives its levels the
    /// factors of `ops` and `fixed`, as [`setup`](Self::setup) takes them:
    /// the layout's quantisation and the place of its code-blocks, and the
    /// wavelet, alone may differ.
    fn restep(&mut self, s: &Setup<'_>, ops: &Ops<T>, fixed: bool) {
        let res = s.tile.comp_resolutions(s.comp);
        let top = usize::from(s.top);
        let unit = unit(s, fixed);
        let bands = s.tile.res_bands(&res[0]);
        let first = (top >= 1).then(|| &res[1].rect);
        let ll = bands[0].step * unit * lowest_factor(ops, first);
        let roi = u32::from(s.roi);
        let integers = holds_as_they_come(ops, &bands[0], roi, top == 0);
        self.strips[0].restep(bands[0], ll, integers);
        for (r, level) in res.iter().enumerate().take(top + 1).skip(1) {
            let factors = level_factors(ops, &level.rect);
            let (he, _, ve, _) = factors;
            let below = if r == 1 { 1.0 } else { he * ve };
            self.levels[r - 1].below_factor = below as f32;
            let strips = &mut self.strips[1 + 3 * (r - 1)..];
            for (strip, band) in strips.iter_mut().zip(s.tile.res_bands(level)) {
                strip.restep(
                    *band,
                    band.step * unit * oriented_factor(factors, band.orient),
                    holds_as_they_come(ops, band, roi, false),
                );
            }
        }
        self.stepped = s.tile.bands_laid();
    }

    /// Whether the subbands and levels of the tile-component of `s` lie as
    /// those the chain was set up for, of the same resolution handed out:
    /// each level's resolution, and each subband's orientation, area and
    /// code-block grid, are all that the set-up reads of them beside the
    /// steps and the code-blocks' place, which [`restep`](Self::restep)
    /// takes.
    fn lies_as(&self, s: &Setup<'_>) -> bool {
        let lies = |a: &Band, b: &Band| {
            (a.orient, a.rect, a.xcb, a.ycb, a.bx0, a.by0, a.bw, a.bh)
                == (b.orient, b.rect, b.xcb, b.ycb, b.bx0, b.by0, b.bw, b.bh)
        };
        let res = s.tile.comp_resolutions(s.comp);
        let top = usize::from(s.top);
        if top != self.level_count || res.get(top).is_none_or(|r| r.rect != self.rect) {
            return false;
        }
        let lowest = s.tile.res_bands(&res[0]);
        if lowest.len() != 1 || !lies(&lowest[0], &self.strips[0].band) {
            return false;
        }
        for (l, (level, lv)) in res[1..=top].iter().zip(&self.levels).enumerate() {
            let bands = s.tile.res_bands(level);
            let strips = &self.strips[1 + 3 * l..];
            let alike = bands.iter().zip(strips).all(|(b, t)| lies(b, &t.band));
            if level.rect != lv.rect || bands.len() != 3 || !alike {
                return false;
            }
        }
        true
    }

    /// Lays the chain out again as it was last laid out, every level held
    /// whole ([`SetFor`]): only what a decode changes is reset, as
    /// [`setup`](Self::setup) resets it.
    fn again(&mut self) {
        let levels = &mut self.levels[..self.level_count];
        let direct = !strips_only() && levels.iter().all(Level::by_lines);
        for lv in levels {
            lv.done = false;
            lv.direct = direct;
        }
        for strip in &mut self.strips[..=3 * self.level_count] {
            strip.unheld();
        }
        self.deep = false;
    }

    /// The part of the resolution handed out that a decode asks for.
    pub(crate) fn window(&self) -> Rect {
        self.window
    }

    /// Whether line `y` of the part of the resolution handed out lies in a
    /// level that holds every line and has synthesised them
    /// ([`held_line`](Self::held_line)).
    #[inline]
    pub(crate) fn holds_line(&self, y: u32) -> bool {
        self.levels[..self.level_count]
            .last()
            .is_some_and(|lv| lv.whole && lv.done && (self.window.y0..self.window.y1).contains(&y))
    }

    /// Line `y` of the part of the resolution handed out, where the level
    /// that hands it out holds every line and has synthesised them
    /// ([`Level::whole`]): read where it lies, with nothing to work out.
    /// `None` otherwise, where [`line`](Self::line) gives it.
    #[inline]
    pub(crate) fn held_line(&self, y: u32) -> Option<&[T]> {
        if !self.holds_line(y) {
            return None;
        }
        let lv = &self.levels[self.level_count - 1];
        let at = (self.window.x0 - self.rect.x0) as usize;
        let len = self.window.width() as usize;
        Some(&lv.line(lv.slot(y))[at..at + len])
    }

    /// The lines handed out, where the level that hands them out holds
    /// every line, has synthesised them and hands out all of each, as
    /// [`held_line`](Self::held_line) reads each, laid out as the level
    /// lays them out ([`HeldRows`]): ready, with nothing left to work out.
    pub(crate) fn held_rows(&self) -> Option<HeldRows<'_, T>> {
        let lv = self.levels[..self.level_count]
            .last()
            .filter(|lv| lv.whole && lv.done && self.window == lv.rect)?;
        let lines = lv.slots;
        Some(HeldRows {
            samples: &lv.ring[lv.base..lv.base + lines * lv.stride],
            stride: lv.stride,
            width: lv.width,
            lines: lv.rect.y0..lv.rect.y1,
            evens: lv.evens,
        })
    }

    /// Gives each strip in use a feed in `ahead`, strip `k` feed
    /// `first + k`, its code-blocks to be decoded ahead of the transform
    /// with `ops`, and the cells its rows then lie in; a level held whole
    /// of more than [`WHOLE_AHEAD`] samples it lays out again as a ring.
    pub(crate) fn feed(
        &mut self,
        ahead: &mut Ahead,
        ops: &'static Ops<T>,
        first: u32,
    ) -> Result<(), Error> {
        // Decoded ahead, a row of code-blocks lies in cells its strip reads,
        // and a level larger than [`WHOLE_AHEAD`] keeps a ring.
        let groups = ops.across_groups.is_some();
        for lv in &mut self.levels[..self.level_count] {
            lv.direct = false;
            if lv.whole && lv.rect.area() > WHOLE_AHEAD {
                let slots = ring_slots(lv.rect.height(), false);
                lv.setup(lv.rect, lv.below_factor, lv.cols, slots, (false, groups))?;
                if !ensured_only() {
                    lv.sweep_in_order();
                }
            }
        }
        // A chain of no level hands its strip's lines out whole, each
        // gathered from the cells into a line of its own.
        let whole = self.level_count == 0;
        for (k, strip) in self.strips[..=(3 * self.level_count)]
            .iter_mut()
            .enumerate()
        {
            let (c0, c1) = strip.block_cols();
            strip.cut = Cells::new(&strip.band, (c0, c1));
            if strip.integers {
                strip.cut.lay(&mut strip.ints)?;
            } else {
                strip.cut.lay(&mut strip.cells)?;
            }
            if whole {
                grow_exact(&mut strip.samples, strip.width, T::default())?;
            }
            strip.feed = ahead.add_feed(
                first + k as u32,
                strip.band,
                strip.roi,
                strip.style,
                strip.factor,
                (ops, strip.integers),
                (c0, c1),
                strip.rows,
                strip.cut,
            )?;
        }
        Ok(())
    }

    /// Line `y` of the part of the resolution handed out. Lines must be
    /// asked for in order.
    pub(crate) fn line(&mut self, y: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        ctx.rows.at = self.tap;
        let n = self.level_count;
        let at = (self.window.x0 - self.rect.x0) as usize;
        let len = self.window.width() as usize;
        if n == 0 {
            let row = self.strips[0].row(y, ops, ctx)?;
            return Ok(&row[at.min(row.len())..(at + len).min(row.len())]);
        }
        let mut slot = pull(&mut self.levels[..n], &mut self.strips, n - 1, y, ops, ctx)?;
        if self.deep {
            // The first line of a window that starts below the first: the
            // rings settle into the usual ones for the lines after it.
            self.deep = false;
            self.levels[..n].iter_mut().for_each(Level::settle);
            slot = self.levels[n - 1].slot(y);
        }
        Ok(&self.levels[n - 1].line(slot)[at..at + len])
    }

    /// The levels of synthesis in use.
    pub(crate) fn levels(&self) -> usize {
        self.level_count
    }

    /// Line `y` of the part of the resolution handed out, as
    /// [`line`](Self::line) gives it, and of a chain of no level the lines
    /// after it of the row of code-blocks its strip holds, which lie where
    /// they are read, ready. Lines must be asked for in order, as of
    /// [`line`](Self::line), and the lines given stay as they are until the
    /// chain is next asked for one.
    pub(crate) fn lines(
        &mut self,
        y: u32,
        ops: &Ops<T>,
        ctx: &mut Ctx<'_>,
    ) -> Result<Lines<'_, T>, Error> {
        if self.level_count > 0 {
            return Ok(Lines::one(self.line(y, ops, ctx)?));
        }
        // As `line` cuts a strip's row.
        let at = (self.window.x0 - self.rect.x0) as usize;
        let len = self.window.width() as usize;
        let strip = &mut self.strips[0];
        let width = strip.width;
        let (rows, stride, count) = strip.rows_from(y, ops, ctx)?;
        Ok(Lines {
            rows,
            stride,
            at: at.min(width),
            end: (at + len).min(width),
            count,
        })
    }
}

/// The lines a chain hands out from a level that holds every line and has
/// synthesised them ([`Chain::held_rows`]), as the level lays them out: the
/// even lines of `lines` one after another, `stride` samples apart, and
/// then the odd lines, the first `evens` even; `width` samples of each are
/// the line's.
#[derive(Debug)]
pub(crate) struct HeldRows<'a, T> {
    pub(crate) samples: &'a [T],
    pub(crate) stride: usize,
    pub(crate) width: usize,
    pub(crate) lines: Range<u32>,
    pub(crate) evens: usize,
}

impl<'a, T> HeldRows<'a, T> {
    /// Line `y` of [`lines`](Self::lines), its `width` samples, where the
    /// level lays it out, as [`Chain::held_line`] reads it.
    #[inline]
    pub(crate) fn line(&self, y: u32) -> &'a [T] {
        let y0 = self.lines.start;
        let slot = if y.is_multiple_of(2) {
            (y / 2 - y0.div_ceil(2)) as usize
        } else {
            self.evens + (y / 2 - y0 / 2) as usize
        };
        let at = slot * self.stride;
        &self.samples[at..at + self.width]
    }
}

/// Lines a chain hands out where they lie ([`Chain::lines`]), from a line
/// on: `count` of them, columns `at` to `end` of rows `stride` samples
/// apart, the first row at the start of `rows`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lines<'a, T> {
    rows: &'a [T],
    stride: usize,
    at: usize,
    end: usize,
    count: u32,
}

impl<'a, T> Lines<'a, T> {
    /// `line` alone.
    pub(crate) fn one(line: &'a [T]) -> Self {
        Self {
            rows: line,
            stride: 0,
            at: 0,
            end: line.len(),
            count: 1,
        }
    }

    /// How many lines there are.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// The first `count` lines as one, where each of `width` samples
    /// follows the one before with nothing between: a chain of no level's
    /// rows of a whole subband.
    pub(crate) fn joined(&self, count: u32, width: usize) -> Option<&'a [T]> {
        let whole = self.at == 0 && self.end == width;
        let next = self.stride == width || count == 1;
        (whole && next && count <= self.count)
            .then(|| self.rows.get(..count as usize * width))
            .flatten()
    }

    /// Line `k` after the first, of the [`count`](Self::count).
    #[inline]
    pub(crate) fn line(&self, k: usize) -> &'a [T] {
        let start = k * self.stride;
        &self.rows[start + self.at..start + self.end]
    }
}

/// Makes line `y` of level `j` final, giving its ring slot.
fn pull<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<usize, Error> {
    if levels[j].whole {
        if !levels[j].done {
            synthesise_whole(levels, strips, j, ops, ctx)?;
        }
        return Ok(levels[j].slot(y));
    }
    if levels[j].swept() {
        return sweep(levels, strips, j, y, ops, ctx);
    }
    let stage = levels[j].last_stage(y, ops);
    ensure(levels, strips, j, i64::from(y), stage, ops, ctx)
}

/// Makes line `y` of level `j`, a ring whose lines are asked for in order
/// ([`Level::swept`]), final, giving its ring slot, as [`ensure`] does: it
/// loads the lines after those loaded one at a time, each followed by the
/// lifting steps it lets run ([`advance`]), until line `y` has had its
/// last. A line's steps wait on lines up to four after it, which [`ensure`]
/// loads as a step first needs each, in order too: the lines loaded, and
/// so the code-blocks decoded and the lines asked of the level below, are
/// the same and come in the same order.
fn sweep<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<usize, Error> {
    let lv = &levels[j];
    let stage = lv.last_stage(y, ops);
    // A level of one line hands it out for every line asked of it.
    let y = if lv.rect.height() < 2 { lv.rect.y0 } else { y };
    let slot = lv.slot(y);
    loop {
        let lv = &levels[j];
        if lv.held[slot] == y && lv.stage[slot] == stage {
            return Ok(slot);
        }
        let next = lv.loaded();
        if next >= lv.rect.y1 {
            debug_assert!(false, "line {y} of {:?} short of its last step", lv.rect);
            return ensure(levels, strips, j, i64::from(y), stage, ops, ctx);
        }
        load(levels, strips, j, next, ops, ctx)?;
        let lv = &mut levels[j];
        lv.loaded_to(next + 1);
        advance(lv, ops, ctx.level);
    }
}

/// Runs every lifting step of ring level `lv` that the lines loaded let
/// run, a step at a time from the first: a line takes a step once it has
/// had those before it and its neighbours, reflected into the level, the
/// one before, as [`ensure`] takes each line through them. Each step reads
/// only lines that no step between changes, so steps of different lines
/// taken in another order than [`ensure`]'s give the same samples.
fn advance<T: Lane>(lv: &mut Level<T>, ops: &Ops<T>, level: Isa) {
    let (y0, y1) = (i64::from(lv.rect.y0), i64::from(lv.rect.y1));
    if y1 - y0 < 2 {
        return;
    }
    for (s, step) in ops.steps.iter().enumerate() {
        // The stage a line has before step `s`, and its neighbours': the
        // first two steps take lines as they are loaded.
        let own = if s < 2 { 0 } else { s as u8 - 1 };
        let near = s as u8;
        loop {
            let y = *lv.stepped(s);
            if i64::from(y) >= y1 {
                break;
            }
            let a = reflect(i64::from(y) - 1, y0, y1) as u32;
            let b = reflect(i64::from(y) + 1, y0, y1) as u32;
            let (x, sa, sb) = (lv.slot(y), lv.slot(a), lv.slot(b));
            let at = |slot: usize, line: u32, stage: u8| {
                lv.held[slot] == line && lv.stage[slot] == stage
            };
            if !(at(x, y, own) && at(sa, a, near) && at(sb, b, near)) {
                break;
            }
            let (stride, span) = (lv.stride, lv.span());
            let (xs, as_, bs) = three(&mut lv.ring[lv.base..], stride, x, sa, sb);
            step(level, &mut xs[span.clone()], &as_[span.clone()], &bs[span]);
            lv.stage[x] = near + 1;
            // Saturating: a level's last line can be 2^32 - 2, at the far
            // corner of the grid T.800 Table A.9 allows, and a line at or
            // past its end, at most 2^32 - 1, ends the step all the same.
            *lv.stepped(s) = y.saturating_add(2);
        }
    }
}

/// Synthesises level `j`, which holds every line, whole: each line loaded
/// and synthesised horizontally, then each lifting step over every line it
/// updates. This is what [`ensure`] gives each line, the steps taken in
/// another order: a step reads only lines no step between changes.
fn synthesise_whole<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<(), Error> {
    let rect = levels[j].rect;
    if levels[j].direct && ctx.ahead.is_none() {
        #[cfg(test)]
        FILLED_DIRECT.set(FILLED_DIRECT.get() + 1);
        fill_direct(levels, strips, j, ops, ctx)?;
        levels[j].horizontal_lines(j > 0, ops, ctx.level);
    } else if levels[j].by_lines() {
        // A line whose strips hold its rows is gathered from them with no
        // call a strip, as are most of a small level's.
        let (halves, held) = (levels[j].halves(), !loaded_only());
        for y in rect.y0..rect.y1 {
            let taken =
                held && gather_held(levels, strips, j, y, &halves, ops, ctx.level, &ctx.rows);
            #[cfg(test)]
            TAKEN_HELD.set(TAKEN_HELD.get() + u64::from(taken));
            if !taken {
                gather(levels, strips, j, y, ops, ctx)?;
            }
        }
        levels[j].odd_zeros = false;
        levels[j].horizontal_lines(j > 0, ops, ctx.level);
    } else {
        let (halves, held) = (levels[j].halves(), !loaded_only());
        for y in rect.y0..rect.y1 {
            let taken = held && load_held(levels, strips, j, y, &halves, ops, ctx.level, &ctx.rows);
            #[cfg(test)]
            TAKEN_HELD.set(TAKEN_HELD.get() + u64::from(taken));
            if !taken {
                load(levels, strips, j, y, ops, ctx)?;
            }
        }
    }
    let lv = &mut levels[j];
    lift_whole(lv, ops, ctx.level);
    lv.done = true;
    Ok(())
}

/// Gathers the halves of line `y` of level `j`, held whole, from the level
/// below or the subbands into its slot's halves, as [`load`] gathers them
/// into the level's.
fn gather<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<(), Error> {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let at = lv.slot(y) * lv.line_half + lv.pad;
    let v = y / 2;
    let (lw, hw) = lv.halves();
    let lo = at + lw.start..at + lw.end;
    let hi = at + hw.start..at + hw.end;
    let (strips_low, own) = strips.split_at_mut(1 + 3 * j);
    if y.is_multiple_of(2) {
        if j == 0 {
            strips_low[0].copy(v, lw, &mut lv.lo_lines[lo.clone()], ops, ctx)?;
            ctx.rows.line(0, v, &lv.lo_lines[lo], ops.reversible);
        } else {
            let s = pull(below, strips_low, j - 1, v, ops, ctx)?;
            ctx.rows
                .line(j, v, &below[j - 1].line(s)[lw.clone()], ops.reversible);
            lv.lo_lines[lo].copy_from_slice(&below[j - 1].line(s)[lw]);
        }
        own[0].copy(v, hw, &mut lv.hi_lines[hi], ops, ctx)?;
    } else {
        own[1].copy(v, lw, &mut lv.lo_lines[lo], ops, ctx)?;
        own[2].copy(v, hw, &mut lv.hi_lines[hi], ops, ctx)?;
    }
    Ok(())
}

/// The level below level `j`, where it holds every line and has
/// synthesised them, so that [`pull`] of any of its lines does no more
/// than give its slot.
#[inline]
fn below_done<T>(below: &[Level<T>], j: usize) -> Option<&Level<T>> {
    let lv = below.get(j.checked_sub(1)?)?;
    (lv.whole && lv.done).then_some(lv)
}

/// [`gather`] of line `y` of level `j`, whose halves' samples the columns
/// need are `halves` ([`Level::halves`]), where it would call on nothing
/// that decodes or synthesises: each strip the line takes holds the row
/// it takes ([`Strip::held_index`]), and the level below, where the line
/// takes from it, has synthesised its lines. Then it gathers the line as
/// `gather` does and gives true; otherwise it does nothing and gives false,
/// for `gather` to. A small level's strips each hold all their rows once
/// a line has reached each, so that the lines after take no call a strip
/// at a time: in a level of lines a sample or two wide such calls took
/// several times as long as the line.
#[expect(
    clippy::too_many_arguments,
    reason = "a line's place, its level's halves, and where its taps lead"
)]
fn gather_held<T: Lane>(
    levels: &mut [Level<T>],
    strips: &[Strip<T>],
    j: usize,
    y: u32,
    (lw, hw): &(Range<usize>, Range<usize>),
    ops: &Ops<T>,
    level: Isa,
    rows: &RowTap<'_>,
) -> bool {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let at = lv.slot(y) * lv.line_half + lv.pad;
    let v = y / 2;
    let lo = at + lw.start..at + lw.end;
    let hi = at + hw.start..at + hw.end;
    let (strips_low, own) = strips.split_at(1 + 3 * j);
    if y.is_multiple_of(2) {
        let Some(h) = own[0].held_index(v) else {
            return false;
        };
        if j == 0 {
            let Some(l) = strips_low[0].held_index(v) else {
                return false;
            };
            strips_low[0].copy_held(l, lw.clone(), &mut lv.lo_lines[lo.clone()], ops, level);
            rows.line(0, v, &lv.lo_lines[lo], ops.reversible);
        } else {
            let Some(b) = below_done(below, j) else {
                return false;
            };
            let line = &b.line(b.slot(v))[lw.clone()];
            rows.line(j, v, line, ops.reversible);
            lv.lo_lines[lo].copy_from_slice(line);
        }
        own[0].copy_held(h, hw.clone(), &mut lv.hi_lines[hi], ops, level);
    } else {
        let (Some(a), Some(b)) = (own[1].held_index(v), own[2].held_index(v)) else {
            return false;
        };
        own[1].copy_held(a, lw.clone(), &mut lv.lo_lines[lo], ops, level);
        own[2].copy_held(b, hw.clone(), &mut lv.hi_lines[hi], ops, level);
    }
    true
}

/// Fills the halves of level `j`'s lines, held whole and decoded straight
/// into ([`Level::direct`]), as [`gather`] fills them line by line: its
/// subbands' code-blocks, and below the first level the lowest
/// resolution's, decoded where their samples lie in them, and the lines
/// of the level below copied into the even lines' low-pass halves. The
/// code-blocks are decoded as the lines come to them, in the order
/// [`gather`] decodes them, and the level below synthesised at the first
/// even line, so that a decode warns and fails as one through the strips
/// does.
fn fill_direct<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<(), Error> {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let half = lv.line_half;
    let place = (half, lv.pad);
    let (y0, y1) = (lv.rect.y0, lv.rect.y1);
    // The even lines' halves come first, then the odd lines'.
    let split = lv.evens * half;
    let (lo_even, lo_odd) = lv.lo_lines.split_at_mut(split);
    let (hi_even, hi_odd) = lv.hi_lines.split_at_mut(split);
    let (strips_low, own) = strips.split_at_mut(1 + 3 * j);
    let mut below_done = j == 0;
    let mut odd_data = false;
    // The odd lines' halves are left unwritten until a code-block of LH or
    // HH is decoded, and where none is never written: synthesised
    // horizontally such lines are zeros, written so, their halves never
    // read ([`Level::horizontal_lines`]). Synthesised in groups, every
    // line's halves are read.
    let defer = !lv.grouped;
    let mut y = y0;
    while y < y1 {
        let v = y / 2;
        // A strip is called on only where the line comes to a row of
        // code-blocks it does not hold.
        if y.is_multiple_of(2) {
            if j == 0 {
                if !strips_low[0].holds(v) {
                    strips_low[0].fill::<false>(v, lo_even, place, &mut None, ops, ctx)?;
                }
            } else if !below_done {
                pull(below, strips_low, j - 1, v, ops, ctx)?;
                below_done = true;
            }
            if !own[0].holds(v) {
                own[0].fill::<false>(v, hi_even, place, &mut None, ops, ctx)?;
            }
        } else if defer {
            // Each takes the halves of the other subband, to fill with
            // zeros with its own at the first code-block decoded of the two.
            if !own[1].holds(v) {
                let mut other = (!odd_data).then_some(&mut *hi_odd);
                odd_data |= own[1].fill::<true>(v, lo_odd, place, &mut other, ops, ctx)?;
            }
            if !own[2].holds(v) {
                let mut other = (!odd_data).then_some(&mut *lo_odd);
                odd_data |= own[2].fill::<true>(v, hi_odd, place, &mut other, ops, ctx)?;
            }
        } else {
            if !own[1].holds(v) {
                odd_data |= own[1].fill::<false>(v, lo_odd, place, &mut None, ops, ctx)?;
            }
            if !own[2].holds(v) {
                odd_data |= own[2].fill::<false>(v, hi_odd, place, &mut None, ops, ctx)?;
            }
        }
        // The lines up to the next that comes to a row a strip does not
        // hold, or to the level below, call on nothing and are passed by:
        // a small level's strips each hold all their rows from the first.
        let (even, odd) = (v + 1, y.div_ceil(2));
        let mut next_even = own[0].unheld_from(even);
        if j == 0 {
            next_even = next_even.min(strips_low[0].unheld_from(even));
        } else if !below_done {
            next_even = even;
        }
        let next_odd = own[1].unheld_from(odd).min(own[2].unheld_from(odd));
        let next = (2 * u64::from(next_even)).min(2 * u64::from(next_odd) + 1);
        y = next.min(u64::from(y1)) as u32;
    }
    lv.odd_zeros = !odd_data;
    if j > 0 {
        let below = &below[j - 1];
        let (lw, _) = lv.halves();
        // Line `v` of the level below is even line `2v`, whose halves come
        // `v` less the first's after the first's.
        let first = y0.div_ceil(2);
        for v in first..y1.div_ceil(2) {
            let at = (v - first) as usize * half + lv.pad;
            let line = below.line(below.slot(v));
            ctx.rows.line(j, v, &line[lw.clone()], ops.reversible);
            copy_short(
                &mut lv.lo_lines[at + lw.start..at + lw.end],
                &line[lw.clone()],
            );
        }
    } else if ctx.rows.on() {
        // The lowest resolution's lines, decoded where they lie.
        let (lw, _) = lv.halves();
        let first = y0.div_ceil(2);
        for v in first..y1.div_ceil(2) {
            let at = (v - first) as usize * half + lv.pad;
            ctx.rows.line(
                0,
                v,
                &lv.lo_lines[at + lw.start..at + lw.end],
                ops.reversible,
            );
        }
    }
    Ok(())
}

/// Copies `src` into `dst`, of its length: a fixed number of samples at a
/// time where the lines are as short as a small level's, 8, 16 or 32 of
/// them, whose copy a call to copy any length costs more than.
#[inline]
fn copy_short<T: Copy>(dst: &mut [T], src: &[T]) {
    fn fixed<T: Copy, const N: usize>(dst: &mut [T], src: &[T]) -> bool {
        match (<&mut [T; N]>::try_from(dst), <&[T; N]>::try_from(src)) {
            (Ok(dst), Ok(src)) => {
                *dst = *src;
                true
            }
            _ => false,
        }
    }
    let done = match dst.len() {
        8 => fixed::<T, 8>(dst, src),
        16 => fixed::<T, 16>(dst, src),
        32 => fixed::<T, 32>(dst, src),
        _ => false,
    };
    if !done {
        dst.copy_from_slice(src);
    }
}

/// The fewest samples of the even lines of a level held whole whose odd
/// lines are zeros for which [`lift_whole`] skips the first lifting step,
/// which leaves them as they are: the steps after it then take a call
/// each, and on fewer samples those calls cost more than the step.
const FIRST_STEP_SKIPPED: usize = 4096;

/// The lifting steps of a level held whole, each over the lines it
/// updates at once ([`ensure`]'s steps for every line). A line of one
/// parity is updated from the lines either side of it, of the other
/// parity, reflected into the level at its first and last lines.
fn lift_whole<T: Lane>(lv: &mut Level<T>, ops: &Ops<T>, level: Isa) {
    let (y0, y1) = (lv.rect.y0, lv.rect.y1);
    if y1 - y0 < 2 || lv.width == 0 {
        return;
    }
    let evens = lv.evens;
    let odds = (y1 - y0) as usize - evens;
    // Every sample of the lines' stride: those between the lines' are
    // stepped as theirs are, and never read as theirs.
    let s = lv.stride;
    let zeros = lv.first_step_skipped();
    let lines = &mut lv.ring[lv.base..lv.base + (evens + odds) * s];
    let (even, odd) = lines.split_at_mut(evens * s);
    let even_first = y0.is_multiple_of(2);
    if zeros {
        // The odd lines are zeros ([`Level::odd_zeros`]), and the first
        // step leaves every even line as it is: it takes from each sample
        // a multiple of the sum of two zeros, which in floating point is
        // `x - DELTA * (0.0 + 0.0)`, `x - 0.0`, the bits of `x` whatever
        // they are, -0.0 included, for DELTA is positive; in 16 bits a
        // rounded product of zero, and of the 5/3's `(0 + 0 + 2) >> 2`,
        // zero. The steps after it go a call each, the second, where it can,
        // writing the odd lines rather than reading the zeros
        // [`Level::horizontal_lines`] then leaves unwritten.
        kernels::lift_lines(
            even,
            odd,
            s,
            even_first,
            ops.steps.len(),
            |k, x, a, b| match (k, ops.second_from_zeros) {
                (0, _) => {}
                (1, Some(write)) => write(level, x, a, b),
                _ => (ops.steps[k])(level, x, a, b),
            },
        );
        return;
    }
    (ops.lift)(level, even, odd, s, even_first);
}

/// Brings line `y` of level `j`, reflected into the level, to `stage`
/// lifting steps, giving its ring slot: in a ring whose first line a window
/// that starts below the resolution's first asks for from the last line
/// down; [`sweep`] brings the others' lines.
fn ensure<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: i64,
    stage: u8,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<usize, Error> {
    let rect = levels[j].rect;
    let (y0, y1) = (i64::from(rect.y0), i64::from(rect.y1));
    let y = if y1 - y0 >= 2 { reflect(y, y0, y1) } else { y0 } as u32;
    let slot = levels[j].slot(y);
    if levels[j].held[slot] != y {
        load(levels, strips, j, y, ops, ctx)?;
    }
    while levels[j].stage[slot] < stage {
        let have = levels[j].stage[slot];
        // Lifting alternates even and odd rows. This row advances every other
        // step, using neighbours at the intervening stage.
        let next = if have == 0 {
            2 - u8::from(y.is_multiple_of(2))
        } else {
            have + 2
        };
        let a = ensure(levels, strips, j, i64::from(y) - 1, next - 1, ops, ctx)?;
        let b = ensure(levels, strips, j, i64::from(y) + 1, next - 1, ops, ctx)?;
        let lv = &mut levels[j];
        let (s, span) = (lv.stride, lv.span());
        let (x, a, b) = three(&mut lv.ring[lv.base..], s, slot, a, b);
        let (x, a, b) = (&mut x[span.clone()], &a[span.clone()], &b[span]);
        ops.steps[usize::from(next) - 1](ctx.level, x, a, b);
        lv.stage[slot] = next;
    }
    Ok(slot)
}

/// The ring's slot `x` mutably and slots `a` and `b` shared, `x` distinct
/// from both.
fn three<T>(ring: &mut [T], stride: usize, x: usize, a: usize, b: usize) -> (&mut [T], &[T], &[T]) {
    debug_assert!(
        x != a && x != b,
        "ring slot {x} lifted from itself: its neighbours are {a} and {b}"
    );
    let (before, rest) = ring.split_at_mut(x * stride);
    let (xs, after) = rest.split_at_mut(stride);
    let (before, after) = (&*before, &*after);
    let slot = |i: usize| -> std::ops::Range<usize> {
        if i < x {
            i * stride..(i + 1) * stride
        } else {
            (i - x - 1) * stride..(i - x) * stride
        }
    };
    let a = if a < x {
        &before[slot(a)]
    } else {
        &after[slot(a)]
    };
    let b = if b < x {
        &before[slot(b)]
    } else {
        &after[slot(b)]
    };
    (xs, a, b)
}

/// Loads line `y` of level `j`: its two halves from the level below or the
/// subbands, synthesised horizontally.
fn load<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<(), Error> {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let slot = lv.slot(y);
    if !lv.whole {
        lv.held[slot] = y;
        lv.stage[slot] = 0;
    }
    let v = y / 2;
    // The samples of each half the level's columns need.
    let (lw, hw) = lv.halves();
    let lo = PAD + lw.start..PAD + lw.end;
    let hi = PAD + hw.start..PAD + hw.end;
    // This level's subbands, HL, LH and HH, follow those below it.
    let (strips_low, own) = strips.split_at_mut(1 + 3 * j);
    if y.is_multiple_of(2) {
        if j == 0 {
            strips_low[0].copy(v, lw, &mut lv.lo[lo.clone()], ops, ctx)?;
            ctx.rows.line(0, v, &lv.lo[lo.clone()], ops.reversible);
        } else {
            let s = pull(below, strips_low, j - 1, v, ops, ctx)?;
            ctx.rows
                .line(j, v, &below[j - 1].line(s)[lw.clone()], ops.reversible);
            lv.lo[lo.clone()].copy_from_slice(&below[j - 1].line(s)[lw]);
            #[expect(
                clippy::float_cmp,
                reason = "a level with nothing to scale by is given exactly 1.0"
            )]
            if lv.below_factor != 1.0 {
                (ops.scale)(ctx.level, &mut lv.lo[lo], lv.below_factor);
            }
        }
        own[0].copy(v, hw, &mut lv.hi[hi], ops, ctx)?;
    } else {
        // An odd line of two subbands of zeros, as a short prefix's finer
        // levels have, is zeros, which every step keeps as they are: it is
        // written so, its halves neither gathered nor synthesised. The
        // strips are reached in the order the copies reach them.
        if own[1].zero_at(v, ops, ctx)? && own[2].zero_at(v, ops, ctx)? {
            let (at, span) = (lv.at(slot), lv.span());
            lv.ring[at + span.start..at + span.end].fill(T::default());
            return Ok(());
        }
        own[1].copy(v, lw, &mut lv.lo[lo], ops, ctx)?;
        own[2].copy(v, hw, &mut lv.hi[hi], ops, ctx)?;
    }
    lv.horizontal(slot, ops, ctx.level);
    lv.halve_lone(slot, y, ops);
    Ok(())
}

/// [`load`] of line `y` of level `j`, held whole, whose halves' samples the
/// columns need are `halves` ([`Level::halves`]), where it would call on
/// nothing that decodes or synthesises, as [`gather_held`] gathers a line:
/// then it loads the line as `load` does and gives true; otherwise it does
/// nothing and gives false, for `load` to. So are a level's lines of one
/// sample loaded, which no level synthesises by lines
/// ([`Level::by_lines`]), as of a texture a few samples wide.
#[expect(
    clippy::too_many_arguments,
    reason = "a line's place, its level's halves, and where its taps lead"
)]
fn load_held<T: Lane>(
    levels: &mut [Level<T>],
    strips: &[Strip<T>],
    j: usize,
    y: u32,
    (lw, hw): &(Range<usize>, Range<usize>),
    ops: &Ops<T>,
    level: Isa,
    rows: &RowTap<'_>,
) -> bool {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let slot = lv.slot(y);
    let v = y / 2;
    let lo = PAD + lw.start..PAD + lw.end;
    let hi = PAD + hw.start..PAD + hw.end;
    let (strips_low, own) = strips.split_at(1 + 3 * j);
    if y.is_multiple_of(2) {
        let Some(h) = own[0].held_index(v) else {
            return false;
        };
        if j == 0 {
            let Some(l) = strips_low[0].held_index(v) else {
                return false;
            };
            strips_low[0].copy_held(l, lw.clone(), &mut lv.lo[lo.clone()], ops, level);
            rows.line(0, v, &lv.lo[lo], ops.reversible);
        } else {
            let Some(b) = below_done(below, j) else {
                return false;
            };
            let line = &b.line(b.slot(v))[lw.clone()];
            rows.line(j, v, line, ops.reversible);
            lv.lo[lo.clone()].copy_from_slice(line);
            #[expect(
                clippy::float_cmp,
                reason = "a level with nothing to scale by is given exactly 1.0"
            )]
            if lv.below_factor != 1.0 {
                (ops.scale)(level, &mut lv.lo[lo], lv.below_factor);
            }
        }
        own[0].copy_held(h, hw.clone(), &mut lv.hi[hi], ops, level);
    } else {
        let (Some(a), Some(b)) = (own[1].held_index(v), own[2].held_index(v)) else {
            return false;
        };
        // As `load` writes an odd line of two subbands of zeros.
        if own[1].zero_held() && own[2].zero_held() {
            let (at, span) = (lv.at(slot), lv.span());
            lv.ring[at + span.start..at + span.end].fill(T::default());
            return true;
        }
        own[1].copy_held(a, lw.clone(), &mut lv.lo[lo], ops, level);
        own[2].copy_held(b, hw.clone(), &mut lv.hi[hi], ops, level);
    }
    lv.horizontal(slot, ops, level);
    lv.halve_lone(slot, y, ops);
    true
}

#[cfg(test)]
mod tests;
