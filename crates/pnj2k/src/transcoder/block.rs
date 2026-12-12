//! One code-block of a transcode: its Part 1 passes decoded to quantised
//! magnitudes, and the HT sets the output's layers take of them coded.
//!
//! Part 1's pass `i`, counted from the first after the zero bit-planes, is
//! a cleanup pass where `i % 3 == 0`, a significance propagation pass
//! where `i % 3 == 1` and a refinement pass where `i % 3 == 2`. HT set `k`
//! is the cleanup pass at `3k` and the SigProp and MagRef passes of the
//! plane below at `3k + 1` and `3k + 2` (T.814 Annex B), numbered as
//! Part 1's are. A cleanup pass at a plane codes every bit down to it,
//! which Part 1's passes up to its cleanup pass there had decoded; SigProp
//! visits the samples Part 1's significance pass visits (T.814 7.4) and
//! MagRef those its refinement pass refines. So a decode of the passes up
//! to a set gives the block what Part 1's passes up to the same place gave.
//!
//! The block's magnitudes decoded to its last pass give every set up to
//! it as the whole codestream decodes it. A decoder of fewer layers reads
//! the same passes from fewer bytes: where those end inside a codeword
//! segment that later layers bring more of, it reads the last symbols
//! before them from the 1 bits fed past the segment's end (T.800 D.4.1),
//! and an encoder that cut the segment short there (D.4.3 leaves the
//! length to it) has them decode otherwise. So [`Layers::Exact`] codes each
//! set from a decode of the layers up to the last that takes it. An earlier
//! layer that takes the same set, ending within its bit-plane's passes,
//! reads it as that decode gives it: where its own decode gives the passes
//! it takes otherwise, the block is counted, as one of which a layer is not
//! the input's. Those last symbols may hold a segmentation symbol that the
//! decoder reads wrong, which ends its decode short of the passes the
//! layers take (T.800 D.5): Exact then ends each layer where its decode
//! ends, at no more passes than a later layer holds, and counts the block
//! where a layer holds fewer passes than its own decode does.

use std::ops::Range;

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, u32x16};

use super::Layers;
use crate::encoder::block::{Job, PassOut};
use crate::encoder::ht::{Coder, SET_VALUES, Sets};
use crate::encoder::packets::UNKNOWN;
use crate::tier1::{self, Faults};
use crate::tile::{Contribution, Orient};
use crate::{Error, Warning};

/// A code-block to transcode.
#[derive(Clone)]
pub(super) struct BlockIn {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) orient: Orient,
    /// Its tile-component's Part 1 code-block style.
    pub(super) style: u8,
    /// Mb plus the region-of-interest shift, less its zero bit-planes.
    pub(super) planes: u32,
    pub(super) zero_planes: u32,
    /// Its tile-component's region-of-interest shift.
    pub(super) roi_shift: u32,
    /// How far the output lowers that shift, to the least that still sets
    /// the region apart from the background ([`lowered`]), or 0.
    pub(super) shift_down: u32,
    pub(super) reversible: bool,
    /// Its tile, for what a fault is reported against.
    pub(super) tile: u32,
    /// Whether the transcode is strict, and holds the block to what a
    /// strict decode alone looks for.
    pub(super) strict: bool,
    /// Whether its background bits from 2^Mb are kept rather than cut
    /// ([`CARRIED`]), for a decode of the output to cut.
    pub(super) carry: bool,
}

/// The bytes of a codeword segment in a tile's arena.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Piece {
    pub(super) passes: u32,
    pub(super) start: u32,
    pub(super) len: u32,
}

/// A code-block's contribution to one layer's packet: its passes and its
/// codeword segments.
#[derive(Clone, Debug, Default)]
pub(super) struct Contrib {
    pub(super) layer: u16,
    pub(super) passes: u32,
    pub(super) pieces: Range<u32>,
}

/// What a code-block becomes.
#[derive(Clone, Debug, Default)]
pub(super) struct Out {
    /// Its zero bit-planes as written.
    pub(super) zero_planes: u32,
    /// The first layer it contributes to, or [`UNKNOWN`].
    pub(super) first: u32,
    /// Its contributions in the [`Lists`] of worker `list`, the one that
    /// transcoded it.
    pub(super) list: u32,
    pub(super) contribs: Range<u32>,
    /// While its packets are written: its next contribution and its Lblock.
    pub(super) next: u32,
    pub(super) lblock: u32,
    /// What a lenient transcode found wrong in its decode and coded it again
    /// past: a set of the fault bits ([`MARKER`] and the rest).
    pub(super) faults: u8,
}

impl Out {
    pub(super) fn empty() -> Self {
        Self {
            first: UNKNOWN,
            lblock: 3,
            ..Self::default()
        }
    }
}

/// Code-blocks of a tile as one worker transcoded them: their HT bytes,
/// codeword segments and contributions, which each block's [`Out`] points
/// into.
#[derive(Debug, Default)]
pub(super) struct Lists {
    pub(super) arena: Vec<u8>,
    pub(super) pieces: Vec<Piece>,
    pub(super) contribs: Vec<Contrib>,
}

impl Lists {
    pub(super) fn clear(&mut self) {
        self.arena.clear();
        self.pieces.clear();
        self.contribs.clear();
    }

    /// The bytes the lists hold: what a transcode counts against its limit
    /// for the code-blocks transcoded.
    pub(super) fn bytes(&self) -> u64 {
        (self.arena.len()
            + self.pieces.len() * size_of::<Piece>()
            + self.contribs.len() * size_of::<Contrib>()) as u64
    }
}

/// The most bytes the HT block coder writes for one set of a block of
/// `samples` samples and `planes` bit-planes, with room to spare: an HT
/// set codes each sample's magnitude bits and sign in MagSgn, a share of
/// its quad's VLC and MEL codes of under seven bits, and a bit each of
/// SigProp and MagRef, every byte of them stuffed to seven bits at the
/// least (T.814 7.3, 7.4, 7.5): (planes + 11) / 7 bytes a sample, which
/// this doubles, and a few for each segment's end.
fn set_bytes(samples: usize, planes: u32) -> usize {
    samples * (planes as usize + 16) / 4 + 64
}

/// A code-block's working memory, kept from block to block.
#[derive(Debug)]
pub(super) struct Scratch {
    /// The instruction set the magnitudes are taken from the decoder in
    /// ([`halved`]).
    level: Level,
    pub(super) contributions: Vec<Contribution>,
    /// Part 1's passes after each output layer, cumulative.
    pub(super) passes: Vec<u32>,
    m: Vec<u32>,
    targets: Vec<Option<(u32, u32)>>,
    sets: Vec<Set>,
    coded_sets: Vec<(u32, SetBytes)>,
    checks: Vec<Check>,
    /// Where a [`Check`] codes the set its earlier layer would have taken.
    check_arena: Vec<u8>,
    data32: Vec<u32>,
    data64: Vec<u64>,
    passes_out: Vec<PassOut>,
    set_values: Vec<u32>,
}

impl Scratch {
    /// Working memory, empty, for blocks taken from the decoder in the
    /// instruction set `level`.
    pub(super) fn new(level: Level) -> Self {
        Self {
            level,
            contributions: Vec::new(),
            passes: Vec::new(),
            m: Vec::new(),
            targets: Vec::new(),
            sets: Vec::new(),
            coded_sets: Vec::new(),
            checks: Vec::new(),
            check_arena: Vec::new(),
            data32: Vec::new(),
            data64: Vec::new(),
            passes_out: Vec::new(),
            set_values: Vec::new(),
        }
    }
}

/// What a code-block's transcode came to, for the report and the bound.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stats {
    pub(super) passes_dropped: u32,
    pub(super) sets: u32,
    /// Whether a layer takes an HT set as a later layer decodes it, and
    /// decodes otherwise than the input's layer: see [`Check`].
    pub(super) inexact: bool,
    /// The bit-planes from its subband's Mb, with the region-of-interest
    /// shift, down to its last HT cleanup pass (S_blk + 1, T.814 B.3), or
    /// 0 where it has none.
    pub(super) cleanup_planes: u32,
    /// Of those, the ones below its zero bit-planes, which its cleanup
    /// magnitudes lie within: the most bits one has.
    pub(super) cleanup_bits: u32,
}

/// The bit-planes from a subband's Mb an HT cleanup pass may reach under
/// MAGB parameter `b` (T.814 8.7.3) as T.803's transcodings count them:
/// `b` for a reversible subband, and `b` and its decomposition level `level`
/// for an irreversible one, 31 at most below a `b` of 32.
pub(super) fn bound_planes(b: u32, reversible: bool, level: u32) -> u32 {
    if b > 31 || reversible {
        b
    } else {
        (b + level).min(31)
    }
}

/// The most bits an HT cleanup magnitude of a subband may have under MAGB
/// parameter `b` as T.814 8.7.3 prints the bound, one fewer than
/// [`bound_planes`] for an irreversible subband: `b` for a reversible
/// subband, and `b` and its decomposition level `level` less one for an
/// irreversible one, 31 at most below a `b` of 32 (as a decoder reads it:
/// `tile::magnitude_bits`). The two differ only for a magnitude that
/// reaches its subband's top bit-plane.
pub(super) fn bound_bits(b: u32, reversible: bool, level: u32) -> u32 {
    if b > 31 || reversible {
        b
    } else {
        (b + level).saturating_sub(1).min(31)
    }
}

/// An HT set of a block to code: set `k`, with as many refinement passes
/// as a layer takes of it (`refined`), its MagRef pass's bytes apart where
/// one layer takes its SigProp pass and a later its MagRef pass (`split`),
/// coded from a decode of the block's first `upto` contributions.
#[derive(Clone, Copy, Debug)]
struct Set {
    k: u32,
    refined: u32,
    split: bool,
    upto: usize,
}

/// A layer of [`Layers::Exact`] that takes set `set` of the block's
/// [`Set`]s with `refined` of its refinement passes, ending inside a
/// codeword segment that the layers after it bring more bytes of, where a
/// later layer takes the same set: the set is coded from a decode of the
/// later layer's first `Set::upto` contributions, and this layer's own
/// decode, of the first `upto`, may read the passes it takes otherwise
/// (T.814 8.8 keeps each pass in its packet, so the two share them). The
/// set this layer's decode would code is compared with the one coded: the
/// cleanup segment, and the SigProp pass's where the layer takes it. The HT
/// coder codes those from the bits of the passes they hold alone, so the
/// two are alike just where the layer decodes as the input's.
#[derive(Clone, Copy, Debug)]
struct Check {
    set: usize,
    refined: u32,
    upto: usize,
}

/// The bytes of one HT set of a block in the arena: each (start, length).
#[derive(Clone, Copy, Debug, Default)]
struct SetBytes {
    cleanup: (u32, u32),
    sigprop: (u32, u32),
    both: (u32, u32),
    magref: (u32, u32),
}

/// A code-block's data held a marker ([`Warning::MarkerInCodeBlock`]):
/// its passes were decoded from the 0xFF bytes a decoder supplies past it.
pub(super) const MARKER: u8 = 1;
/// Its headers gave it more passes than its bit-planes allow
/// ([`Warning::TooManyPasses`]): those past the last are not decoded, or
/// none where it has no bit-plane.
pub(super) const TOO_MANY_PASSES: u8 = 1 << 1;
/// A wrong segmentation symbol ended its decode
/// ([`Warning::BadSegmentationSymbol`]).
pub(super) const SEGMENTATION: u8 = 1 << 2;
/// A raw segment ended with 0xFF ([`Warning::BadTermination`]), decoded as
/// without it.
pub(super) const TERMINATION: u8 = 1 << 3;
/// A background coefficient had bits from 2^Mb under a region-of-interest
/// shift past Mb ([`Warning::BackgroundPastMb`]), which were cut.
pub(super) const BACKGROUND: u8 = 1 << 4;
/// With [`BACKGROUND`]: those bits were carried rather than cut. Cut, they
/// left a coefficient its HT set cannot code: one a SigProp pass made
/// significant, whose significant neighbours were all cut, where an HT
/// set's SigProp pass reaches no sample without one. Coded as they were,
/// a decode of the output cuts them as one of the input does.
pub(super) const CARRIED: u8 = 1 << 5;

/// The fault bits of what a decode of a Part 1 code-block found, as
/// [`fault`] orders them.
fn fault_bits(faults: Faults) -> u8 {
    let bit = |b: bool, bit: u8| if b { bit } else { 0 };
    bit(faults.marker, MARKER)
        | bit(faults.too_many_passes, TOO_MANY_PASSES)
        | bit(faults.segmentation, SEGMENTATION)
        | bit(faults.termination, TERMINATION)
        | bit(faults.background, BACKGROUND)
}

/// The warnings of a block's fault bits `faults`, in tile `tile`, in the
/// order a decode gives them for one code-block.
pub(super) fn warnings(faults: u8, tile: u32) -> impl Iterator<Item = Warning> {
    [
        (MARKER, Warning::MarkerInCodeBlock { tile }),
        (TOO_MANY_PASSES, Warning::TooManyPasses { tile }),
        (SEGMENTATION, Warning::BadSegmentationSymbol { tile }),
        (TERMINATION, Warning::BadTermination { tile }),
        (BACKGROUND, Warning::BackgroundPastMb { tile }),
    ]
    .into_iter()
    .filter(move |(bit, _)| faults & bit != 0)
    .map(|(_, w)| w)
}

fn fault(faults: Faults, tile: u32) -> Option<Warning> {
    if faults.marker {
        Some(Warning::MarkerInCodeBlock { tile })
    } else if faults.too_many_passes {
        Some(Warning::TooManyPasses { tile })
    } else if faults.segmentation {
        Some(Warning::BadSegmentationSymbol { tile })
    } else if faults.termination {
        Some(Warning::BadTermination { tile })
    } else if faults.damaged {
        Some(Warning::BadHtCodeBlock { tile })
    } else if faults.background {
        Some(Warning::BackgroundPastMb { tile })
    } else {
        None
    }
}

/// Transcodes a code-block whose contributions `scratch.contributions`
/// holds and whose Part 1 passes after each output layer
/// `scratch.passes` holds, onto `coded`: what the block becomes and what
/// that came to. `bound` is the bit-planes its last cleanup pass may lie
/// below its subband's Mb, where a magnitude bound is asked for.
#[expect(
    clippy::too_many_arguments,
    reason = "a block, the data, the form, and the coders and lists it works with"
)]
pub(super) fn transcode(
    blk: &BlockIn,
    data: &[u8],
    layers: Layers,
    bound: Option<u32>,
    t1: &mut tier1::Decoder,
    coder: &mut Coder,
    s: &mut Scratch,
    coded: &mut Lists,
) -> Result<(Out, Stats), Error> {
    let mut total = s.passes.last().copied().unwrap_or(0);
    if total == 0 {
        return Ok((Out::empty(), Stats::default()));
    }
    let mut stats = Stats::default();
    // A lenient transcode codes a damaged block again from what a lenient
    // decode recovers of it, which is what that decode gives: passes past
    // those its bit-planes allow are not decoded, and those after a wrong
    // segmentation symbol neither, so that the block ends before them.
    let max = 3 * blk.planes - 2;
    let mut faults = 0;
    if total > max {
        if blk.strict {
            return Err(Error::Strict(Warning::TooManyPasses { tile: blk.tile }));
        }
        faults |= TOO_MANY_PASSES;
        total = end_at(&mut s.passes, max);
    }
    let all = s.contributions.len();
    // The block the output codes: of a region-of-interest shift lowered,
    // with fewer bit-planes, and its passes after each layer counted again.
    let ob = lowered(blk);
    let wide = ob.planes > 31;
    faults |= decode(blk, data, t1, s, all, true, wide)?;
    if faults & SEGMENTATION != 0 {
        total = end_at(&mut s.passes, t1.segmented_passes());
    }
    // A background coefficient's bits cut from 2^Mb may have been all that
    // made it significant, and a later SigProp pass reached its neighbours
    // through it; an HT set's SigProp pass reaches no sample with no
    // significant neighbour, so the block coded as its passes say decodes
    // without them. Where every coefficient the cut leaves was decoded to
    // one bit-plane, a cleanup pass there codes them all as they are.
    if faults & BACKGROUND != 0
        && let Some(plane) = decoded_to(t1, blk)
        && let Some(k) = (blk.planes - 1).checked_sub(plane)
        && 3 * k + 1 > total
    {
        for n in &mut s.passes {
            if *n == total {
                *n = 3 * k + 1;
            }
        }
        total = 3 * k + 1;
    }
    if blk.shift_down > 0 {
        for n in &mut s.passes {
            *n = lowered_passes(*n, blk, &ob);
        }
        total = s.passes.last().copied().unwrap_or(0);
    }
    // Where the cut leaves a coefficient the block's HT set does not code,
    // as where SigProp passes' coefficients were decoded to one bit-plane
    // and those earlier to another, the block is coded as it was, its bits
    // from 2^Mb carried, which gives T.800's passes in HT sets, for a decode
    // of the output to cut as one of the input does ([`CARRIED`]). An output
    // that lowers the shift holds a background coefficient below the lower
    // one, which carried bits may pass: the block is then coded cut.
    let carried;
    let blk = if faults & BACKGROUND != 0
        && total > 0
        && !decodes_as_coded(&ob, coder, s, total, wide)?
    {
        carried = BlockIn {
            carry: true,
            ..blk.clone()
        };
        decode(&carried, data, t1, s, all, false, wide)?;
        if fits_lowered(t1, &carried) {
            faults |= CARRIED;
            &carried
        } else {
            decode(blk, data, t1, s, all, false, wide)?;
            blk
        }
    } else {
        blk
    };
    let empty = Out {
        faults,
        ..Out::empty()
    };
    if total == 0 {
        return Ok((empty, stats));
    }

    // The passes kept: as few dropped as the bound takes. A cleanup pass
    // at set k lies zero_planes + k + 1 bit-planes below Mb.
    let mut keep = total;
    if let Some(bits) = bound {
        let last = (total - 1) / 3;
        if ob.zero_planes + last + 1 > bits {
            keep = match bits.checked_sub(ob.zero_planes + 1) {
                Some(k) => total.min(3 * k + 3),
                None => 0,
            };
            stats.passes_dropped = total - keep;
        }
    }
    if keep == 0 {
        return Ok((empty, stats));
    }
    let last_set = (keep - 1) / 3;
    stats.cleanup_planes = ob.zero_planes + last_set + 1;
    stats.cleanup_bits = last_set + 1;

    // What the lists take for the block, reserved where the system may
    // refuse it: each set's bytes before it is coded, below; a
    // contribution to each layer; and its segments, three to a set taken
    // and two to a set skipped between, a placeholder or the rest of a
    // refinement segment more to each contribution.
    coded.contribs.try_reserve(s.passes.len())?;
    coded
        .pieces
        .try_reserve(3 * s.passes.len() + 3 * (last_set as usize + 1))?;
    // The sets are planned and coded from the passes after each layer, and
    // planned again, once, where Exact finds that a decode of a layer's
    // bytes stops short of the passes the layer takes ([`stops`]).
    let samples = (blk.width * blk.height) as usize;
    let arena_start = coded.arena.len();
    let mut decoded = all;
    let mut planned_again = false;
    loop {
        // What a decode of the layers up to each holds of the block: its
        // HT set and how many of that set's refinement passes, or nothing
        // yet.
        s.m.clear();
        s.m.extend(s.passes.iter().map(|&n| n.min(keep)));
        s.targets.clear();
        for &m in &s.m {
            s.targets.push(match layers {
                Layers::Exact => (m > 0).then(|| ((m - 1) / 3, (m - 1) % 3)),
                _ => (m > 3 * last_set).then(|| (last_set, m - 3 * last_set - 1)),
            });
        }
        // The sets to code, each with the most refinement passes a layer
        // takes of it, whether one layer takes its SigProp pass and a later
        // its MagRef pass, and the contributions of the last layer that
        // takes it: Exact codes each layer's set from what a decode of the
        // layers up to it gives.
        s.sets.clear();
        s.checks.clear();
        let mut prev: Option<(u32, u32)> = None;
        for (l, &t) in s.targets.iter().enumerate() {
            let Some(t) = t else {
                continue;
            };
            let upto = match layers {
                Layers::Exact => cut(&s.contributions, l),
                _ => all,
            };
            let index = s.sets.len().wrapping_sub(1);
            match s.sets.last_mut() {
                Some(set) if set.k == t.0 => {
                    if prev == Some((t.0, 1)) && t.1 == 2 {
                        set.split = true;
                    }
                    // The layers before took the set from a decode of fewer
                    // bytes of a segment they end inside than this one does.
                    if set.upto != upto && set.upto != all {
                        s.checks.push(Check {
                            set: index,
                            refined: set.refined,
                            upto: set.upto,
                        });
                    }
                    set.refined = set.refined.max(t.1);
                    set.upto = upto;
                }
                _ => s.sets.push(Set {
                    k: t.0,
                    refined: t.1,
                    split: false,
                    upto,
                }),
            }
            prev = Some(t);
        }
        // The sets the decode of every contribution gives, then each of
        // the rest from a decode of its layers', the fewest contributions
        // first, whose faults are a later layer's to give, but for a wrong
        // segmentation symbol that stops it short of the passes the layers
        // take.
        s.coded_sets.clear();
        let mut short = false;
        'sets: for whole in [true, false] {
            for i in 0..s.sets.len() {
                let set = s.sets[i];
                if (set.upto == all) != whole {
                    continue;
                }
                if set.upto != decoded {
                    let found = decode(blk, data, t1, s, set.upto, false, wide)?;
                    decoded = set.upto;
                    let passes = 3 * set.k + set.refined + 1;
                    if !planned_again && stops_short(found, t1, blk, &ob, passes) {
                        short = true;
                        break 'sets;
                    }
                }
                let refined = set.refined > 0;
                coded.arena.try_reserve(set_bytes(samples, ob.planes))?;
                let bytes = code_set(&ob, coder, s, &mut coded.arena, set.k, refined, set.split)?;
                s.coded_sets.push((set.k, bytes));
            }
        }
        // Whether each layer that takes a set as a later layer decodes it
        // decodes otherwise than the input's: the first that does is
        // enough.
        for i in 0..s.checks.len() {
            if short {
                break;
            }
            let check = s.checks[i];
            let set = s.sets[check.set];
            if check.upto != decoded {
                let found = decode(blk, data, t1, s, check.upto, false, wide)?;
                decoded = check.upto;
                let passes = 3 * set.k + check.refined + 1;
                if !planned_again && stops_short(found, t1, blk, &ob, passes) {
                    short = true;
                    break;
                }
            }
            let refined = check.refined > 0;
            let mut arena = std::mem::take(&mut s.check_arena);
            arena.clear();
            arena.try_reserve(set_bytes(samples, ob.planes))?;
            let own = code_set(&ob, coder, s, &mut arena, set.k, refined, set.split);
            s.check_arena = arena;
            let own = own?;
            let taken = s
                .coded_sets
                .iter()
                .find(|c| c.0 == set.k)
                .map(|c| c.1)
                .unwrap_or_default();
            let same = |(at, len): (u32, u32), (taken_at, taken_len): (u32, u32)| {
                s.check_arena[at as usize..][..len as usize]
                    == coded.arena[taken_at as usize..][..taken_len as usize]
            };
            if !same(own.cleanup, taken.cleanup) || refined && !same(own.sigprop, taken.sigprop) {
                stats.inexact = true;
                break;
            }
        }
        if !short {
            break;
        }
        coded.arena.truncate(arena_start);
        (decoded, stats.inexact) = stops(blk, data, t1, s, &ob, wide)?;
        planned_again = true;
    }
    stats.sets = s.sets.len() as u32;
    // The sets before the first are bit-planes skipped: counted with the
    // zero bit-planes but for the placeholder passes that keep the block in
    // the packet that first held it, as T.803's HTJ2K codestreams have it.
    let first = s.m.iter().copied().find(|&m| m > 0).unwrap_or(1);
    let base = s.sets[0].k.min((first - 1) / 3);

    // Each layer's contribution, as codeword segments (T.814 B.3): a
    // segment ends at a cleanup pass, at a MagRef pass, or with the
    // contribution.
    let bytes_of = |k: u32| {
        s.coded_sets
            .iter()
            .find(|c| c.0 == k)
            .map(|c| c.1)
            .unwrap_or_default()
    };
    let piece = |passes: u32, (start, len): (u32, u32)| Piece { passes, start, len };
    let contribs_start = coded.contribs.len() as u32;
    let mut out_first = UNKNOWN;
    let (mut prev_t, mut prev_m) = (None, 0u32);
    for (l, (&m, &t)) in s.m.iter().zip(&s.targets).enumerate() {
        let cur_m = m.saturating_sub(3 * base);
        if cur_m == prev_m {
            continue;
        }
        let start = coded.pieces.len() as u32;
        let pieces = &mut coded.pieces;
        let whole_set = |pieces: &mut Vec<Piece>, k: u32, r: u32, before: u32| {
            let b = bytes_of(k);
            pieces.push(piece(before + 1, b.cleanup));
            match r {
                0 => {}
                1 => pieces.push(piece(1, b.sigprop)),
                _ => pieces.push(piece(2, b.both)),
            }
        };
        match (prev_t, t) {
            // Placeholder passes alone (T.814 B.3 NOTE 4).
            (None, None) => pieces.push(piece(cur_m - prev_m, (0, 0))),
            // The block's first set, after the placeholder passes left.
            (None, Some((k, r))) => whole_set(pieces, k, r, 3 * (k - base) - prev_m),
            // More refinement passes of the set it has.
            (Some((k0, r0)), Some((k, r))) if k == k0 => {
                let b = bytes_of(k);
                pieces.push(match (r0, r) {
                    (0, 1) => piece(1, b.sigprop),
                    (0, _) => piece(2, b.both),
                    _ => piece(1, b.magref),
                });
            }
            // Another set, whole: what is left of the last set's
            // refinement segment and the sets between, all of no bytes
            // (T.814 B.3 NOTE 2), then the set.
            (Some((k0, r0)), Some((k, r))) => {
                if r0 < 2 {
                    pieces.push(piece(2 - r0, (0, 0)));
                }
                for _ in k0 + 1..k {
                    pieces.push(piece(1, (0, 0)));
                    pieces.push(piece(2, (0, 0)));
                }
                whole_set(pieces, k, r, 0);
            }
            (Some(_), None) => unreachable!("a layer holds what the layers before it hold"),
        }
        let end = coded.pieces.len() as u32;
        let passes = coded.pieces[start as usize..]
            .iter()
            .map(|p| p.passes)
            .sum();
        debug_assert_eq!(passes, cur_m - prev_m);
        if out_first == UNKNOWN {
            out_first = l as u32;
        }
        coded.contribs.push(Contrib {
            layer: l as u16,
            passes,
            pieces: start..end,
        });
        (prev_t, prev_m) = (t, cur_m);
    }
    Ok((
        Out {
            zero_planes: ob.zero_planes + base,
            first: out_first,
            list: 0,
            contribs: contribs_start..coded.contribs.len() as u32,
            next: contribs_start,
            lblock: 3,
            faults,
        },
        stats,
    ))
}

/// The block the output codes of `blk`: `blk` itself, but under a
/// region-of-interest shift the output lowers by `blk.shift_down`, from s
/// to the least that still sets the region apart from the background, m
/// (T.800 H.2: at least every subband's Mb). A coefficient of the region
/// holds bits from 2^s up alone, and one of the background below 2^m
/// (bits from 2^Mb a decode cuts), so the bit-planes from m to s hold
/// none: the output takes the region's down by s - m and leaves the
/// background's as they are, a lossless map of the coefficients that a
/// decode under m gives back as one under s does ([`decode`] maps them).
/// The block's highest bit-plane goes with them, its zero bit-planes then
/// counted from Mb + m.
pub(super) fn lowered(blk: &BlockIn) -> BlockIn {
    let d = blk.shift_down;
    if d == 0 {
        return blk.clone();
    }
    let (s, m) = (blk.roi_shift, blk.roi_shift - d);
    let top = blk.planes - 1;
    let top = if top >= s {
        top - d
    } else if top >= m {
        m.saturating_sub(1)
    } else {
        top
    };
    let mb = blk.planes + blk.zero_planes - s;
    let planes = top + 1;
    BlockIn {
        planes,
        zero_planes: mb + m - planes,
        roi_shift: m,
        shift_down: 0,
        ..blk.clone()
    }
}

/// The output's passes of block `ob`, lowered from `blk` ([`lowered`]), that
/// decode what the first `n` of `blk`'s Part 1 passes decode: a pass at a
/// bit-plane of the region keeps its place, counted from the block's
/// highest; one of the background, below the new shift, keeps its plane;
/// one between, of no bit, is gone, the output's then ending with the
/// region's planes.
fn lowered_passes(n: u32, blk: &BlockIn, ob: &BlockIn) -> u32 {
    if n == 0 {
        return 0;
    }
    let (s, m) = (blk.roi_shift, ob.roi_shift);
    let top = ob.planes - 1;
    let i = n - 1;
    let plane = (blk.planes - 1).saturating_sub(i.div_ceil(3));
    let plane = if plane >= s {
        plane - blk.shift_down
    } else if plane >= m {
        // Of the planes between: the output's passes down to the region's
        // last plane, m's cleanup pass.
        return if top >= m { 3 * (top - m) + 1 } else { 0 };
    } else {
        plane
    };
    let before = match i % 3 {
        1 => 2,
        2 => 1,
        _ => 0,
    };
    3 * (top - plane) - before + 1
}

/// Ends a block whose Part 1 passes after each output layer `passes`
/// holds after its first `most`: the passes it then has.
fn end_at(passes: &mut [u32], most: u32) -> u32 {
    for n in passes.iter_mut() {
        *n = (*n).min(most);
    }
    passes.last().copied().unwrap_or(0)
}

/// Whether the HT set the block's `total` passes end in, of output block
/// `ob`, coded from the coder's input in `s`, decodes to that input: a
/// SigProp pass reaches no sample without a significant neighbour, which
/// the cut of a block's background bits from 2^Mb may leave it.
fn decodes_as_coded(
    ob: &BlockIn,
    coder: &mut Coder,
    s: &mut Scratch,
    total: u32,
    wide: bool,
) -> Result<bool, Error> {
    let (k, refined) = ((total - 1) / 3, (total - 1) % 3);
    let mut arena = Vec::new();
    arena.try_reserve(set_bytes((ob.width * ob.height) as usize, ob.planes))?;
    let set = code_set(ob, coder, s, &mut arena, k, refined > 0, false)?;
    let segment = |(start, len): (u32, u32), passes: u16| Contribution {
        start: start as usize,
        len,
        passes,
        layer: 0,
        new_segment: true,
        next: crate::tile::NONE,
        cut: false,
    };
    let mut contributions = vec![segment(set.cleanup, 1)];
    match refined {
        1 => contributions.push(segment(set.sigprop, 1)),
        2 => contributions.push(segment(set.both, 2)),
        _ => {}
    }
    // The output's HT block: its zero bit-planes up to the set's, and the
    // input's vertically causal flag (as the output's COD has them).
    let block = tier1::Block {
        width: ob.width,
        height: ob.height,
        orient: ob.orient,
        style: 0x40 | ob.style & 0x08,
        planes: ob.planes - k,
        top: ob.planes + ob.zero_planes,
        contributions: &contributions,
        strict: None,
    };
    let mut t1 = tier1::Decoder::new(s.level);
    let mut room = tier1::Room::default();
    room.add(
        ob.width,
        ob.height,
        arena.len(),
        contributions.len(),
        tier1::Decoder::fits_fast(&block),
        false,
    );
    t1.reserve(&room)?;
    let faults = t1.decode(&arena, &block);
    if faults.damaged || faults.irregular || t1.dropped_planes() > 0 {
        return Ok(false);
    }
    let w = ob.width as usize;
    for y in 0..ob.height as usize {
        for x in 0..w {
            let (m, neg) = t1.coefficient(x, y);
            let q = (m & m.wrapping_sub(1)) >> 1;
            let neg = neg && q != 0;
            let i = y * w + x;
            let same = if wide {
                s.data64[i] == q | u64::from(neg) << 63
            } else {
                u64::from(s.data32[i]) == q | u64::from(neg) << 31
            };
            if !same {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Whether the block `t1` last decoded, `blk` with its background bits
/// carried, holds each background coefficient below the shift an output
/// that lowers it takes ([`lowered`]), as it must to stay one there.
fn fits_lowered(t1: &tier1::Decoder, blk: &BlockIn) -> bool {
    if blk.shift_down == 0 {
        return true;
    }
    let (s, lower) = (blk.roi_shift, blk.roi_shift - blk.shift_down);
    (0..blk.height as usize).all(|y| {
        (0..blk.width as usize).all(|x| {
            let (m, _) = t1.coefficient(x, y);
            // Held doubled: of the region from 2^(s + 1), and below the
            // lower shift under 2^(lower + 1).
            m.checked_shr(s + 1).unwrap_or(0) != 0 || m.checked_shr(lower + 1).unwrap_or(0) == 0
        })
    })
}

/// The bit-plane every non-zero coefficient of the block `t1` last decoded
/// was decoded down to, where they all were to one: each one's half bit,
/// its lowest, marks it. `None` where they were not, where none is
/// non-zero, or where the block was held smaller than it is.
fn decoded_to(t1: &tier1::Decoder, blk: &BlockIn) -> Option<u32> {
    if t1.dropped_planes() > 0 {
        return None;
    }
    let mut plane = None;
    for y in 0..blk.height as usize {
        for x in 0..blk.width as usize {
            let (m, _) = t1.coefficient(x, y);
            if m == 0 {
                continue;
            }
            match plane {
                None => plane = Some(m.trailing_zeros()),
                Some(p) if p == m.trailing_zeros() => {}
                Some(_) => return None,
            }
        }
    }
    plane
}

/// The output's passes of block `ob`, of `blk`, that decode what `blk`'s
/// first `n` Part 1 passes decode ([`lowered_passes`] where the output
/// lowers a region-of-interest shift).
fn output_passes(n: u32, blk: &BlockIn, ob: &BlockIn) -> u32 {
    if blk.shift_down > 0 {
        lowered_passes(n, blk, ob)
    } else {
        n
    }
}

/// Whether a decode of some of the block's layers, which found the fault
/// bits `found`, stopped short of the first `passes` of the output's: a
/// wrong segmentation symbol ended it before them, which a decode of more
/// bytes may have read right.
fn stops_short(found: u8, t1: &tier1::Decoder, blk: &BlockIn, ob: &BlockIn, passes: u32) -> bool {
    found & SEGMENTATION != 0 && output_passes(t1.segmented_passes(), blk, ob) < passes
}

/// Ends the block, of the passes after each layer `s.passes`, where a
/// decode of the layers up to one stops: [`Layers::Exact`] codes each
/// layer's set from a decode of the layers up to it, which reads the last
/// symbols before the layers' end from the 1 bits fed past it ([`cut`]),
/// and may read a wrong segmentation symbol there that ends it, as a
/// decoder of those layers does. Each layer then takes the passes its
/// decode stops at, and no more than a later layer takes: where its decode
/// holds more passes than a later one's, it takes the later one's, which
/// decode otherwise than its own. Gives the contributions of the decode the
/// decoder then holds and whether a layer took a later layer's passes.
fn stops(
    blk: &BlockIn,
    data: &[u8],
    t1: &mut tier1::Decoder,
    s: &mut Scratch,
    ob: &BlockIn,
    wide: bool,
) -> Result<(usize, bool), Error> {
    let all = s.contributions.len();
    let (mut decoded, mut taken) = (all, false);
    let mut lowest = u32::MAX;
    for l in (0..s.passes.len()).rev() {
        let mut n = s.passes[l];
        let upto = cut(&s.contributions, l);
        if n > 0 && upto != all {
            let found = decode(blk, data, t1, s, upto, false, wide)?;
            decoded = upto;
            if found & SEGMENTATION != 0 {
                n = n.min(output_passes(t1.segmented_passes(), blk, ob));
            }
        }
        if n > lowest {
            n = lowest;
            taken = true;
        }
        lowest = n;
        s.passes[l] = n;
    }
    Ok((decoded, taken))
}

/// The block's contributions that a decode of its layers up to `l` reads,
/// where that decode may give otherwise than one of them all: the layers
/// end inside a codeword segment that later layers bring more bytes of,
/// whose last symbols before the cut the decoder may read from the 1 bits
/// it feeds past a segment's end in one and from those bytes in the other
/// (T.800 C.3.4, D.4.1, D.4.3). Where they end a segment, or what follows
/// in it holds no bytes, every contribution, which decodes their passes
/// alike.
fn cut(contributions: &[Contribution], l: usize) -> usize {
    let n = contributions.partition_point(|c| usize::from(c.layer) <= l);
    // The rest of the segment the layers end in.
    let rest = &contributions[n..];
    let same = rest
        .iter()
        .position(|c| c.new_segment)
        .unwrap_or(rest.len());
    if rest[..same].iter().all(|c| c.len == 0) {
        contributions.len()
    } else {
        n
    }
}

/// Decodes the block's first `upto` contributions and keeps each
/// coefficient's magnitude bits, as far as they were decoded, in the HT
/// coder's input: the decoder holds a magnitude doubled with the half bit of
/// its last plane decoded set, which `m & (m - 1)` clears, and the sign goes
/// in the top bit. Every fault is decoded through as a lenient decode does
/// and given as fault bits ([`MARKER`] and the rest); those of the decode
/// that `check` says are refused in a strict transcode.
///
/// A strict transcode holds the decode that `check` says, of every
/// contribution, to what a strict decode does: a block under predictable
/// termination to the ends T.800 D.4.2 and D.6 give its segments
/// ([`tier1::Strict`]; the magnitude bound is an HT block's alone), and
/// its contributions to bytes that do not end with 0xFF (B.10.7), as the
/// decoder's pipeline looks.
///
/// Under a region-of-interest shift past Mb, every decode cuts a background
/// coefficient's bits from 2^Mb ([`tier1::Decoder::keep_background`]), which
/// T.800 H.1 discards, as a decode of the input does and warns of
/// ([`Warning::BackgroundPastMb`]): coded again as they were, an HT block
/// would carry them into the output, and coded cut, it gives H.1's
/// coefficients and conforms, which a block does but where `blk.carry`
/// says to keep them ([`CARRIED`]). A strict transcode refuses a block
/// that has such bits, as a strict decode does.
fn decode(
    blk: &BlockIn,
    data: &[u8],
    t1: &mut tier1::Decoder,
    s: &mut Scratch,
    upto: usize,
    check: bool,
    wide: bool,
) -> Result<u8, Error> {
    let (w, h) = (blk.width as usize, blk.height as usize);
    let contributions = &s.contributions[..upto];
    let strict = check && blk.strict;
    let tb = tier1::Block {
        width: blk.width,
        height: blk.height,
        orient: blk.orient,
        style: blk.style,
        planes: blk.planes,
        top: blk.planes + blk.zero_planes,
        contributions,
        strict: strict.then_some(tier1::Strict { magb: u32::MAX }),
    };
    let bytes: usize = contributions.iter().map(|c| c.len as usize).sum();
    let segments = contributions.iter().filter(|c| c.new_segment).count();
    // A contribution the end of the data cut short keeps the passes a
    // decode of the input keeps (`Settled`), and a decode watches them as
    // it watched the input's.
    let cut = contributions.last().is_some_and(|c| c.cut);
    let mut room = tier1::Room::default();
    room.add(
        blk.width,
        blk.height,
        bytes,
        segments.max(1),
        tier1::Decoder::fits_fast(&tb),
        cut,
    );
    t1.reserve(&room)?;
    let mut faults = t1.decode(data, &tb);
    if strict {
        faults.termination |= contributions
            .iter()
            .any(|c| !c.cut && data[c.range()].last() == Some(&0xFF));
    }
    // A shift that passes Mb leaves a background coefficient room for bits
    // from 2^Mb. Without one, the compare, once a block, is all it costs.
    let mb = i64::from(tb.top) - i64::from(blk.roi_shift);
    if !blk.carry && i64::from(blk.roi_shift) > mb {
        faults.background = t1.keep_background(blk.roi_shift, mb.max(0) as u32);
    }
    if strict && let Some(w) = fault(faults, blk.tile) {
        return Err(Error::Strict(w));
    }
    let found = fault_bits(faults);
    if t1.dropped_planes() > 0 {
        return Err(Error::Unsupported(
            "a code-block of more bit-planes than the decoder holds",
        ));
    }
    if wide {
        s.data64.clear();
        for y in 0..h {
            for x in 0..w {
                let (m, neg) = t1.coefficient(x, y);
                let q = (m & m.wrapping_sub(1)) >> 1;
                s.data64.push(q | u64::from(neg && q != 0) << 63);
            }
        }
    } else if t1.fast_used() {
        halved(s.level, t1.fast_rows(), &mut s.data32);
    } else {
        s.data32.clear();
        for y in 0..h {
            for x in 0..w {
                let (m, neg) = t1.coefficient(x, y);
                let q = (m & m.wrapping_sub(1)) >> 1;
                s.data32.push(q as u32 | u32::from(neg && q != 0) << 31);
            }
        }
    }
    // A region-of-interest shift the output lowers takes the region's
    // coefficients, those of bits from 2^s up, down ([`lowered`]).
    if blk.shift_down > 0 && blk.roi_shift < 63 {
        let mut i = 0;
        for y in 0..h {
            for x in 0..w {
                let (m, neg) = t1.coefficient(x, y);
                if m >> (blk.roi_shift + 1) != 0 {
                    let q = region_lowered(m, blk.roi_shift, blk.shift_down);
                    if wide {
                        s.data64[i] = q | u64::from(neg) << 63;
                    } else {
                        s.data32[i] = q as u32 | u32::from(neg) << 31;
                    }
                }
                i += 1;
            }
        }
    }
    Ok(found)
}

/// The HT coder's input of the magnitudes the specialised decoder holds,
/// `rows` (`tier1::Decoder::fast_rows`), into `data`, made as long: each
/// sample's magnitude, held doubled with the half bit of its last plane
/// decoded set, which `m & (m - 1)` clears, halved, and its sign in the top
/// bit as the decoder holds it.
fn halved(level: Level, rows: &[u32], data: &mut Vec<u32>) {
    // Blocks are mostly of one size, so the data is mostly as long
    // already, and written over as it is.
    data.resize(rows.len(), 0);
    dispatch!(level, simd => halved_at(simd, rows, data));
}

/// The sign bit of a magnitude the specialised decoder holds.
const NEG: u32 = 1 << 31;

/// A sample of [`halved`].
#[inline(always)]
fn halve(v: u32) -> u32 {
    let m = v & !NEG;
    (m & m.wrapping_sub(1)) >> 1 | v & NEG
}

/// [`halved`], sixteen samples at a time in `simd`'s vectors, onto `data`
/// as long as `rows`.
#[inline(always)]
fn halved_at<S: Simd>(simd: S, rows: &[u32], data: &mut [u32]) {
    let (neg, low, one) = (
        u32x16::splat(simd, NEG),
        u32x16::splat(simd, !NEG),
        u32x16::splat(simd, 1),
    );
    let (whole, rest) = rows.as_chunks::<16>();
    let (out, out_rest) = data.as_chunks_mut::<16>();
    for (o, r) in out.iter_mut().zip(whole) {
        let v = u32x16::from_slice(simd, r);
        let m = v & low;
        (((m & (m - one)) >> 1) | (v & neg)).store_slice(o);
    }
    for (o, &v) in out_rest.iter_mut().zip(rest) {
        *o = halve(v);
    }
}

/// The magnitude a coefficient of the region decoded under a shift of `s`
/// takes under one lowered by `d` ([`lowered`]), `m` its magnitude doubled
/// with the half bit of the last plane decoded set, at least 2^(s + 1): as a
/// decode brings it down (T.800 H.1; `pipeline::coefficient`), the decode of
/// the output brings this down to the same. Decoded to a plane at or above
/// s, it holds no bit below it, and comes down whole. Decoded below s, a
/// decode gives it the bits from 2^s up and the middle of the interval the
/// rest leave, bit 0 (`region_down`), whatever bits it has below s, which
/// a conforming encoder leaves none: so the bits from 2^s up of `m` with
/// bit 0 set, which brought down by the lower shift give the same.
fn region_lowered(m: u64, s: u32, d: u32) -> u64 {
    if m.trailing_zeros() >= s {
        let q = (m & m.wrapping_sub(1)) >> 1;
        q >> d
    } else {
        ((m >> s | 1) >> 1) << (s - d)
    }
}

/// Codes HT set `k` of the block onto `arena`, with its refinement passes
/// where `refined` says, the MagRef pass's bytes apart as well where
/// `split` says.
fn code_set(
    blk: &BlockIn,
    coder: &mut Coder,
    s: &mut Scratch,
    arena: &mut Vec<u8>,
    k: u32,
    refined: bool,
    split: bool,
) -> Result<SetBytes, Error> {
    let start = u32::try_from(arena.len())
        .map_err(|_| Error::Unsupported("a tile of more than 4 GiB of code-block bytes"))?;
    s.passes_out.clear();
    s.set_values.clear();
    let within = Sets {
        first: k,
        last: k,
        refined,
    };
    let (width, height) = (blk.width as usize, blk.height as usize);
    // Errors and stopping slopes are the encoder's allocation's: a
    // transcode codes every pass the set has.
    if blk.planes <= 31 {
        let job = Job {
            data: &s.data32,
            width,
            height,
            orient: blk.orient,
            planes: blk.planes,
            passes: 3 * blk.planes - 2,
            reversible: blk.reversible,
            frac: 0,
            stop: 0.0,
            weight: 1.0,
            style: blk.style,
        };
        coder.code(
            &job,
            false,
            within,
            split,
            arena,
            &mut s.passes_out,
            &mut s.set_values,
        );
    } else {
        let job = Job {
            data: &s.data64,
            width,
            height,
            orient: blk.orient,
            planes: blk.planes,
            passes: 3 * blk.planes - 2,
            reversible: blk.reversible,
            frac: 0,
            stop: 0.0,
            weight: 1.0,
            style: blk.style,
        };
        coder.code(
            &job,
            false,
            within,
            split,
            arena,
            &mut s.passes_out,
            &mut s.set_values,
        );
    }
    let v = &s.set_values[SET_VALUES * k as usize..][..SET_VALUES];
    let at = start + v[0];
    Ok(SetBytes {
        cleanup: (at, v[1]),
        sigprop: (at + v[1], v[2]),
        both: (at + v[1] + v[2], v[3]),
        magref: (at + v[1] + v[2] + v[3], v[4]),
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// Every instruction set level this machine has, the best first.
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

    /// A magnitude as the specialised decoder holds one, doubled with the
    /// half bit of its last plane decoded set, or 0, with a sign, which a
    /// sample of no magnitude may have too; or any word.
    fn held() -> impl Strategy<Value = u32> {
        prop_oneof![
            Just(0u32),
            Just(NEG),
            (0u32..31, 0u32..31, any::<u32>(), any::<bool>()).prop_map(|(top, half, bits, neg)| {
                let (top, half) = (top.max(half), top.min(half));
                let m = (1 << top | bits & ((1 << top) - 1)) & !((1 << half) - 1) | 1 << half;
                m | if neg { NEG } else { 0 }
            }),
            any::<u32>(),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// The magnitudes are halved alike at every level, of any number of
        /// samples, into data that held a longer block or a shorter.
        #[test]
        fn halved_at_every_level_as_one_at_a_time(
            rows in prop::collection::vec(held(), 0..300),
            before in 0usize..400,
        ) {
            let want: Vec<u32> = rows.iter().map(|&v| halve(v)).collect();
            for level in levels() {
                let mut data = vec![0x5A5A_5A5A; before];
                halved(level, &rows, &mut data);
                prop_assert_eq!(&data, &want, "{:?}", level);
            }
        }
    }

    /// A sample as the transcoder took one before the vectors: the bits
    /// above the half bit, halved, and the sign as it is held.
    #[test]
    fn halve_keeps_the_bits_above_the_half_bit() {
        assert_eq!(halve(0), 0);
        assert_eq!(halve(NEG), NEG);
        // 3 decoded to plane 0, held as 7: 6 and its half bit.
        assert_eq!(halve(0b111), 0b11);
        assert_eq!(halve(NEG | 0b111), NEG | 0b11);
        // 2 decoded to plane 1, held as 6: 4 and its half bit 2.
        assert_eq!(halve(0b110), 0b10);
        assert_eq!(halve(0x7FFF_FFFF), 0x3FFF_FFFF);
    }
}
