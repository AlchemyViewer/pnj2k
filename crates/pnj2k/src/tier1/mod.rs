//! Tier-1 (T.800 Annex D): a code-block's coding passes, decoded into
//! sign-magnitude coefficients.
//!
//! Each bit-plane is decoded by up to three passes in stripes of four
//! rows: significance propagation, magnitude refinement and cleanup, the
//! first plane by cleanup alone. Every code-block style is handled:
//! selective arithmetic coding bypass, context reset, termination on every
//! pass, vertically causal contexts, predictable termination and
//! segmentation symbols. A raw segment of bypass that ends with 0xFF,
//! which T.800 D.6 forbids, is decoded all the same and reported
//! ([`Faults::termination`]), and so in a strict decode is a segment of a
//! block under predictable termination that ends otherwise than D.4.2 or
//! D.6 has it end ([`Decoder::decode_generic`]), which a lenient decode
//! does not look for.
//!
//! Blocks of at most 64x64 samples and 29 bit-planes use the specialised
//! decoder ([`fast`]) if their only possible style flags are predictable
//! termination and selective arithmetic coding bypass, but in a strict
//! decode, which checks predictable termination, bypass alone. Without
//! bypass, they must also have a single codeword segment. Other blocks use
//! the generic decoder here, which is the specialised decoder's test
//! reference.
//!
//! A coefficient's magnitude is held at twice its value, with the half bit
//! of the last plane decoded set: one that becomes significant at plane `p`
//! takes the value 1.5 x 2^p, held as 3 << p, and each refinement moves it
//! by a quarter of the interval it narrows. Whichever pass decoding stops
//! at, every non-zero coefficient lies at the middle of the interval its
//! decoded bits leave, with no pass to fix it up afterwards. A block of
//! more bit-planes than such a magnitude holds ([`MAX_PLANES`]) decodes the
//! most significant planes it holds and drops the passes of the rest.

pub(crate) mod fast;
pub(crate) mod ht;
pub(crate) mod mq;
#[cfg(test)]
pub(crate) mod reference;

use crate::Error;
use crate::codestream::block_style;
use crate::tier2::segment_end;
use crate::tile::{Contribution, Orient};
use mq::{Context, Mq, Raw};

const SIG_N: u32 = 1 << 0;
const SIG_S: u32 = 1 << 1;
const SIG_W: u32 = 1 << 2;
const SIG_E: u32 = 1 << 3;
const SIG_NW: u32 = 1 << 4;
const SIG_NE: u32 = 1 << 5;
const SIG_SW: u32 = 1 << 6;
const SIG_SE: u32 = 1 << 7;
const NEIGHBOURS: u32 = 0xFF;
/// The neighbours in the stripe below, which vertically causal contexts
/// leave out for a stripe's last row.
const BELOW: u32 = SIG_S | SIG_SW | SIG_SE;
const NEG_N: u32 = 1 << 8;
const NEG_S: u32 = 1 << 9;
const NEG_W: u32 = 1 << 10;
const NEG_E: u32 = 1 << 11;
const SIG: u32 = 1 << 12;
const VISITED: u32 = 1 << 13;
const REFINED: u32 = 1 << 14;
const NEG: u32 = 1 << 15;

pub(crate) const CTX_SIGN: usize = 9;
pub(crate) const CTX_MAG: usize = 14;
pub(crate) const CTX_RUN: usize = 17;
pub(crate) const CTX_UNIFORM: usize = 18;

/// The zero coding contexts (T.800 Table D.1), indexed by the eight
/// neighbours' significance, for LL and LH, HL, and HH subbands.
static ZERO_CODING: [[u8; 256]; 3] = zero_coding_tables();

const fn zero_coding_tables() -> [[u8; 256]; 3] {
    let mut t = [[0u8; 256]; 3];
    let mut i = 0;
    while i < 256 {
        let n = i as u32;
        let h = ((n & SIG_W != 0) as u32) + ((n & SIG_E != 0) as u32);
        let v = ((n & SIG_N != 0) as u32) + ((n & SIG_S != 0) as u32);
        let d = ((n & SIG_NW != 0) as u32)
            + ((n & SIG_NE != 0) as u32)
            + ((n & SIG_SW != 0) as u32)
            + ((n & SIG_SE != 0) as u32);
        t[0][i] = zc_low(h, v, d);
        t[1][i] = zc_low(v, h, d);
        let hv = h + v;
        t[2][i] = match d {
            0 => match hv {
                0 => 0,
                1 => 1,
                _ => 2,
            },
            1 => match hv {
                0 => 3,
                1 => 4,
                _ => 5,
            },
            2 => {
                if hv == 0 {
                    6
                } else {
                    7
                }
            }
            _ => 8,
        };
        i += 1;
    }
    t
}

/// Table D.1's column for LL and LH subbands, where `h` is the count of
/// significant neighbours along the subband's low-pass direction.
const fn zc_low(h: u32, v: u32, d: u32) -> u8 {
    match h {
        0 => match v {
            0 => match d {
                0 => 0,
                1 => 1,
                _ => 2,
            },
            1 => 3,
            _ => 4,
        },
        1 => {
            if v > 0 {
                7
            } else if d > 0 {
                6
            } else {
                5
            }
        }
        _ => 8,
    }
}

/// The initial contexts (T.800 Table D.7): all at state 0 but the uniform
/// context, the run-length context and zero coding's first.
const INITIAL: [Context; 19] = {
    let mut c = [Context::new(0); 19];
    c[0] = Context::new(4);
    c[CTX_RUN] = Context::new(3);
    c[CTX_UNIFORM] = Context::new(46);
    c
};

/// What went wrong in a code-block, short of a failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Faults {
    /// The data held a marker.
    pub(crate) marker: bool,
    /// The headers gave more passes than the bit-planes allow.
    pub(crate) too_many_passes: bool,
    /// A segmentation symbol was wrong.
    pub(crate) segmentation: bool,
    /// A raw segment ended with 0xFF where it holds its last pass, which
    /// T.800 D.6 forbids, or in a strict decode a segment of a block under
    /// predictable termination ended otherwise than D.4.2 or D.6 has it
    /// end, or a packet gave the block bytes that end with 0xFF, which
    /// B.10.7 says they must not (the pipeline looks); and was decoded all
    /// the same.
    pub(crate) termination: bool,
    /// An HT code-block's segments were not as T.814 has them, or a
    /// cleanup pass's magnitudes reached above [`Block::top`], and its
    /// coefficients are all zero.
    pub(crate) damaged: bool,
    /// An HT code-block's segments broke a rule of T.814 that leaves them
    /// decodable (7.1.1, 7.1.2, 7.1.5, B.3), or in a strict decode one of
    /// those [`Strict`] holds them to, and were decoded all the same.
    pub(crate) irregular: bool,
    /// A background coefficient under a region-of-interest shift past Mb
    /// had a bit from 2^Mb, which T.800 H.1 discards, and was cut to Mb's
    /// bit-planes ([`Decoder::keep_background`]; the pipeline looks).
    pub(crate) background: bool,
}

/// A code-block to decode.
#[derive(Clone, Copy)]
pub(crate) struct Block<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orient: Orient,
    pub(crate) style: u8,
    /// Coded bit-planes: Mb plus the region-of-interest shift, less the zero
    /// bit-planes the packet header gave.
    pub(crate) planes: u32,
    /// The bit-planes of the block's sub-band, Mb, and its
    /// region-of-interest shift together: the coded bit-planes and the zero
    /// ones. An HT cleanup pass's magnitudes have no bit above them, which
    /// T.814 7.6 gives no place, and a set whose magnitudes do is damaged,
    /// so that no coefficient of the block passes them. A Part 1 block's
    /// passes code no bit above its bit-planes.
    pub(crate) top: u32,
    /// Its contributions, in order: each that begins a codeword segment
    /// says so. A segment holds no more passes than T.800 Tables D.8 and
    /// D.9 give it ([`segment_end`]), as Tier-2
    /// begins them, so that none holds both raw and arithmetic passes: a
    /// decoder stops at the first pass of such a segment that its first
    /// pass's coder does not code, which a debug build refuses.
    pub(crate) contributions: &'a [Contribution],
    /// What a strict decode holds the block to beyond what decoding it
    /// takes, or `None` in a lenient one, which does not look.
    pub(crate) strict: Option<Strict>,
}

/// The rules a strict decode holds a code-block to whose breach changes
/// nothing a decoder gives it: a lenient decode decodes such a block as
/// any, and does not look for them. A block that has one is held to all
/// of them: an HT block's magnitudes to `magb` bits and its quads to their
/// exponent bounds U_q, a breach a fault of the block
/// ([`Faults::irregular`]), and a block under predictable termination to
/// the ends D.4.2 and D.6 give its segments ([`Faults::termination`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Strict {
    /// The most bits an HT cleanup magnitude has in the MAGBP set the
    /// codestream's CAP marker segment says it belongs to (T.814 A.3.7,
    /// 8.7.3).
    pub(crate) magb: u32,
}

/// What a debug build says of pass `k`, where a block's segment holds it
/// and passes of the other coder before it, against [`Block`]'s contract.
#[cold]
fn mixed(k: u32) -> String {
    format!(
        "pass {k} is in a codeword segment of raw and arithmetic passes, which T.800 Table D.9 ends before it"
    )
}

/// A block's codeword segments: runs of contributions, each beginning
/// where one says it begins a segment.
fn segments(contributions: &[Contribution]) -> impl Iterator<Item = &[Contribution]> {
    let mut rest = contributions;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let n = rest[1..]
            .iter()
            .position(|c| c.new_segment)
            .map_or(rest.len(), |i| i + 1);
        let (seg, tail) = rest.split_at(n);
        rest = tail;
        Some(seg)
    })
}

/// The passes before the last of `contributions`, counted from the
/// block's first, where the end of the data cut that one short
/// ([`Contribution::cut`]): its first pass, from which a decoder keeps
/// only the passes its bytes decide alone ([`Decoder::decode`]). `None`
/// where none was cut.
fn watch_from(contributions: &[Contribution]) -> Option<u32> {
    let (last, before) = contributions.split_last()?;
    last.cut.then(|| {
        before
            .iter()
            .fold(0u32, |n, c| n.saturating_add(u32::from(c.passes)))
    })
}

/// `blk` without its last contribution, where the end of the data cut that
/// one short and its first pass is raw, under selective arithmetic coding
/// bypass: whether a raw pass read past the bytes the data holds is not
/// watched, and the contribution is left out whole, as one cut short was
/// before a decoder watched any.
fn without_raw_cut<'a>(blk: &Block<'a>) -> Option<Block<'a>> {
    let first = watch_from(blk.contributions)?;
    raw_pass(blk.style & block_style::BYPASS != 0, first).then(|| Block {
        contributions: &blk.contributions[..blk.contributions.len() - 1],
        ..*blk
    })
}

/// Whether a raw segment of `blk`'s, of selective arithmetic coding bypass,
/// ends with 0xFF where it holds its last pass as T.800 Table D.9 ends it,
/// which D.6 forbids. A segment cut short of that pass, as a decode of
/// fewer layers cuts one, may end anywhere. Both decoders look, outside
/// their passes: the byte changes no decision, the decoder supplying 0xFF
/// past a segment's end all the same (D.4.1). A block without bypass is
/// passed over before the call.
#[inline]
fn raw_ends_with_ff(data: &[u8], blk: &Block<'_>) -> bool {
    blk.style & block_style::BYPASS != 0 && raw_segment_ends_with_ff(data, blk)
}

/// [`raw_ends_with_ff`] of a block coded with bypass: a walk over its
/// segments.
#[inline(never)]
fn raw_segment_ends_with_ff(data: &[u8], blk: &Block<'_>) -> bool {
    let mut k = 0u32;
    for seg in segments(blk.contributions) {
        let passes = seg
            .iter()
            .fold(0u32, |n, c| n.saturating_add(u32::from(c.passes)));
        let whole = k.saturating_add(passes) >= segment_end(blk.style, k);
        if raw_pass(true, k) && whole {
            let last = seg.iter().rev().find_map(|c| data[c.range()].last());
            if last == Some(&0xFF) {
                return true;
            }
        }
        k = k.saturating_add(passes);
    }
    false
}

/// Whether the specialised decoder supports this block's size, depth and
/// style. Only BYPASS and ERTERM may be set; ERTERM does not change symbol
/// decoding, and the specialised decoder does not check the termination
/// pattern it promises (T.800 D.4.2, D.6), which a `strict` decode leaves
/// to the generic one. Without BYPASS, `one_segment` must also be true.
pub(crate) fn goes_fast(
    width: u32,
    height: u32,
    style: u8,
    planes: u32,
    one_segment: bool,
    strict: bool,
) -> bool {
    let style = if strict {
        style
    } else {
        style & !block_style::ERTERM
    };
    (style == block_style::BYPASS || style == 0 && one_segment)
        && width <= fast::MAX_SIDE
        && height <= fast::MAX_SIDE
        && planes <= fast::MAX_PLANES
}

/// The most a decoder's buffers need for any of a set of code-blocks: the
/// largest of each over the blocks [`add`](Self::add) is given.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Room {
    flags: usize,
    mags: usize,
    fast_mags: usize,
    fast_words: usize,
    fast_list: usize,
    fast_back: usize,
    bytes: usize,
    segments: usize,
}

impl Room {
    /// Takes in a block of `width` by `height` samples whose contributions
    /// hold `bytes` bytes in `segments` codeword segments, which goes to the
    /// specialised decoder where `fast` says so and to the generic one
    /// otherwise. Where the end of the data `cut` its last contribution
    /// short ([`Contribution::cut`]), the specialised decoder copies its
    /// magnitudes before each pass it watches; the generic one decodes the
    /// block again instead, needing nothing more.
    pub(crate) fn add(
        &mut self,
        width: u32,
        height: u32,
        bytes: usize,
        segments: usize,
        fast: bool,
        cut: bool,
    ) {
        let (w, h) = (width as usize, height as usize);
        if fast {
            self.fast_mags = self.fast_mags.max(w * h);
            self.fast_words = self.fast_words.max(fast::words(w, h));
            self.fast_list = self.fast_list.max(fast::entries(w, h));
            if cut {
                self.fast_back = self.fast_back.max(w * h);
            }
        } else {
            self.flags = self.flags.max((w + 2) * (h + 2));
            self.mags = self.mags.max(w * h);
        }
        // Each segment's bytes and the 0xFF 0xFF after them.
        self.bytes = self.bytes.max(bytes + 2 * segments);
        self.segments = self.segments.max(segments);
    }

    /// Takes in an HT code-block of `width` by `height` samples whose
    /// codewords a decoder copies into `bytes` bytes, of `segments`
    /// codeword segments. The generic decoder decodes it where the
    /// specialised one does not, so it takes room in both where `fast`
    /// says the specialised one takes it ([`ht::goes_fast`]): there its
    /// rows and a word for each quad, and no list, which the HT passes do
    /// not keep.
    pub(crate) fn add_ht(
        &mut self,
        width: u32,
        height: u32,
        bytes: usize,
        segments: usize,
        fast: bool,
    ) {
        self.add(width, height, bytes, segments, false, false);
        if fast {
            let (w, h) = (width as usize, height as usize);
            self.fast_mags = self.fast_mags.max(w * h);
            self.fast_words = self.fast_words.max(fast::quads(w, h));
        }
    }

    /// Takes in a block of `width` by `height` samples whose style and
    /// codewords are not known, which may go to either decoder: room in the
    /// generic one's buffers and, where its sides allow, the specialised
    /// one's, with the copy of its magnitudes a cut contribution takes
    /// ([`Contribution::cut`]).
    pub(crate) fn add_shape(&mut self, width: u32, height: u32) {
        self.add(width, height, 0, 0, false, false);
        if width <= fast::MAX_SIDE && height <= fast::MAX_SIDE {
            self.add(width, height, 0, 0, true, true);
        }
    }

    /// The bytes a decoder's buffers take for every block it was given,
    /// each buffer at the most any block needs of it, as
    /// [`Decoder::buffers_held`] counts them: the generic decoder keeps its
    /// flags and magnitudes, and the specialised one its own and the list
    /// of a refinement pass's samples, whichever block needed each.
    pub(crate) fn buffer_bytes(&self) -> u64 {
        (self.flags * 4
            + self.mags * 8
            + (self.fast_mags + self.fast_words + self.fast_back) * 4
            + self.fast_list * 2) as u64
    }

    /// The bytes a decoder's copy of a block's codewords takes, for any of
    /// the blocks: the bytes and their segments.
    pub(crate) fn copy_bytes(&self) -> u64 {
        (self.bytes + self.segments * size_of::<fast::Segment>()) as u64
    }
}

/// Grows `v`'s capacity to `n` where it is less, letting its storage go
/// before taking the larger, its contents with it.
fn room<T>(v: &mut Vec<T>, n: usize) -> Result<(), Error> {
    if v.capacity() < n {
        *v = Vec::new();
        v.try_reserve_exact(n)?;
    }
    Ok(())
}

/// Lengthens a code-block's buffer `v` to `len` with zeros, as
/// [`grow_exact`](crate::limits::grow_exact) does, where the decoder was
/// not given the room ahead. A buffer holds at most one code-block's
/// samples or words, 4096 samples, so memory the system refuses for it is
/// not reported but aborts.
pub(crate) fn grow<T: Clone + Default>(v: &mut Vec<T>, len: usize) {
    if v.len() < len {
        if v.capacity() < len {
            *v = Vec::new();
        }
        v.reserve_exact(len - v.len());
        v.resize(len, T::default());
    }
}

/// The most bit-planes a code-block decodes: a coefficient's magnitude,
/// held at twice its value with its half bit, stays below 2^63. A block of
/// more, which only a large region-of-interest shift gives, decodes its 62
/// most significant planes and drops the passes of the rest, as T.803
/// A.1.6 allows: it asks a decoder for at most 30.
pub(crate) const MAX_PLANES: u32 = 62;

/// A code-block decoder, holding its buffers between blocks.
#[derive(Debug)]
pub(crate) struct Decoder {
    flags: Vec<u32>,
    mags: Vec<u64>,
    buf: Vec<u8>,
    /// The codeword segments of a block for the specialised decoder.
    segments: Vec<fast::Segment>,
    stride: usize,
    width: usize,
    height: usize,
    fast: fast::Fast,
    /// Whether the last block went to the specialised decoder.
    fast_used: bool,
    /// The bit-planes of the last block below those it decoded.
    dropped: u32,
    /// The passes of the last block that a wrong segmentation symbol ended
    /// its decode after, where one did ([`Faults::segmentation`]).
    segmented: u32,
    /// The machine's best instruction set level, which the specialised
    /// decoder's passes run at or below ([`passes_level`]).
    level: fearless_simd::Level,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(fearless_simd::Level::new())
    }
}

/// Whether `bytes` hold a marker: 0xFF followed by a byte above 0x8F.
pub(crate) fn holds_marker(bytes: &[u8]) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let is_marker = |p: &[u8]| p[0] == 0xFF && p[1] > 0x8F;
    let (chunks, _) = bytes.as_chunks::<8>();
    let mut base = 0;
    // Eight bytes at a time, looking closer only where one is 0xFF.
    for chunk in chunks {
        let v = !u64::from_le_bytes(*chunk);
        if v.wrapping_sub(ONES) & !v & (ONES << 7) != 0 {
            let end = (base + 9).min(bytes.len());
            if bytes[base..end].windows(2).any(is_marker) {
                return true;
            }
        }
        base += 8;
    }
    bytes[base..].windows(2).any(is_marker)
}

/// One pass's place in the plane order: the first is a cleanup, then each
/// plane has a significance propagation, a refinement and a cleanup.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Significance,
    Refinement,
    Cleanup,
}

/// Pass `k`'s kind and plane, for a block of `planes` bit-planes.
///
/// This and [`raw_pass`] are the schedule both decoders take a block's
/// passes by, as [`segment_end`] is the one
/// Tier-2 and the encoder end its codeword segments by. The tests hold
/// each to a reference written from T.800 alone.
#[inline(always)]
pub(crate) fn pass(k: u32, planes: u32) -> (Kind, u32) {
    let kind = match k % 3 {
        1 => Kind::Significance,
        2 => Kind::Refinement,
        _ => Kind::Cleanup,
    };
    (kind, planes - 1 - k.div_ceil(3))
}

/// Whether pass `k` is raw, under selective arithmetic coding bypass where
/// `bypass`: from the eleventh pass, the fourth plane's significance
/// propagation after the first cleanup, every pass but a cleanup (T.800
/// D.6, Table D.9).
#[inline(always)]
pub(crate) const fn raw_pass(bypass: bool, k: u32) -> bool {
    bypass && k >= 10 && !k.is_multiple_of(3)
}

/// The coder of a segment's passes: arithmetic, watched for its end under
/// predictable termination where `CHECK` ([`Mq`]), or raw.
enum Coder<'a, const CHECK: bool> {
    Mq(Mq<'a, CHECK>),
    Raw(Raw<'a>),
}

/// The level the specialised decoder's passes run at, of a machine whose
/// best is `level`: AVX2 where it has more.
///
/// The passes are scalar code that wants the bit instructions AVX2 brings
/// and nothing of AVX-512 but wider vectors to find a stripe's empty
/// columns with, and they measure the same compiled for either.
pub(crate) fn passes_level(level: fearless_simd::Level) -> fearless_simd::Level {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = level.as_avx2() {
        return fearless_simd::Level::Avx2(avx2);
    }
    level
}

impl Decoder {
    /// A decoder for a machine whose best level is `level`.
    pub(crate) fn new(level: fearless_simd::Level) -> Self {
        Self {
            flags: Vec::new(),
            mags: Vec::new(),
            buf: Vec::new(),
            segments: Vec::new(),
            stride: 0,
            width: 0,
            height: 0,
            fast: fast::Fast::default(),
            fast_used: false,
            dropped: 0,
            segmented: 0,
            level,
        }
    }

    /// The bytes [`Room::buffer_bytes`] counts, as the decoder holds them.
    pub(crate) fn buffers_held(&self) -> u64 {
        (self.flags.capacity() * 4 + self.mags.capacity() * 8) as u64 + self.fast.buffers_held()
    }

    /// All reserved storage, including copies of codewords and their segments.
    pub(crate) fn held_bytes(&self) -> u64 {
        self.buffers_held() + crate::limits::held(&self.buf) + crate::limits::held(&self.segments)
    }

    /// Makes room for every block `room` was given, so that decoding one
    /// allocates nothing.
    pub(crate) fn reserve(&mut self, room: &Room) -> Result<(), Error> {
        self::room(&mut self.flags, room.flags)?;
        self::room(&mut self.mags, room.mags)?;
        self::room(&mut self.buf, room.bytes)?;
        self::room(&mut self.segments, room.segments)?;
        self.fast.reserve(
            room.fast_mags,
            room.fast_words,
            room.fast_list,
            room.fast_back,
        )
    }

    /// Decodes a code-block's passes. Its coefficients are then read with
    /// [`coefficient`](Self::coefficient).
    ///
    /// Of a last contribution that the end of the data cut short
    /// ([`Contribution::cut`]), it keeps the passes its bytes decide alone:
    /// each up to the first that may have read past them, where the bytes
    /// the whole codestream holds there could decide otherwise than the 1
    /// bits the decoder feeds ([`Mq::exact`]). Those it keeps are the
    /// passes a decode of the whole codestream gives, bit for bit. A cut
    /// contribution of raw passes, under selective arithmetic coding
    /// bypass, is left out whole.
    pub(crate) fn decode(&mut self, data: &[u8], blk: &Block<'_>) -> Faults {
        if blk.style & block_style::HT != 0 {
            return self.decode_ht(data, blk);
        }
        if let Some(kept) = without_raw_cut(blk) {
            return self.decode(data, &kept);
        }
        if Self::fits_fast(blk) {
            self.fast_used = true;
            self.dropped = 0;
            return self.decode_fast(data, blk);
        }
        self.decode_generic(data, blk)
    }

    /// Whether the last block went to the specialised decoder, whose rows
    /// [`fast_rows`](Self::fast_rows) gives.
    pub(crate) fn fast_used(&self) -> bool {
        self.fast_used
    }

    /// The bit-planes of the last block below the [`MAX_PLANES`] it
    /// decoded, whose passes were dropped: its coefficients' magnitudes
    /// are held that many bits smaller than they are.
    pub(crate) fn dropped_planes(&self) -> u32 {
        self.dropped
    }

    /// The passes the last block was decoded to, where a wrong segmentation
    /// symbol ended its decode ([`Faults::segmentation`]): those up to the
    /// cleanup pass the symbol follows. A transcode, which codes a damaged
    /// block's coefficients again, ends the block there.
    pub(crate) fn segmented_passes(&self) -> u32 {
        self.segmented
    }

    /// Cuts each background coefficient of the last block, decoded under a
    /// region-of-interest shift of `shift` past its sub-band's `mb`
    /// bit-planes, to its `mb` lowest, giving whether one had a bit above
    /// them.
    ///
    /// T.800 H.1 takes a coefficient with no bit from 2^shift up for one of
    /// the background, and discards the first `shift` of its `mb + shift`
    /// bit-planes (step 4, Formula H-1): past `mb`, those take in the bits
    /// from 2^mb, which no conforming encoder's coefficient has (E-2), and
    /// a coefficient that has no bit decoded below them is zero (H-2). A
    /// coefficient of the region is left as it is.
    #[cold]
    #[inline(never)]
    pub(crate) fn keep_background(&mut self, shift: u32, mb: u32) -> bool {
        // The bits of a magnitude, held at twice its value with its half
        // bit and `dropped` bits smaller than it is, that lie below 2^p.
        let dropped = self.dropped;
        let under = |p: u32| match (p + 1).checked_sub(dropped) {
            Some(bits) if bits < u64::BITS => (1 << bits) - 1,
            Some(_) => u64::MAX,
            None => 0,
        };
        let (background, kept) = (under(shift), under(mb));
        // A coefficient left only its half bit has no bit decoded.
        let cut = |m: u64| {
            let m = m & kept;
            if m & m.wrapping_sub(1) == 0 { 0 } else { m }
        };
        let past = |m: u64| m & !background == 0 && m & !kept != 0;
        let mut found = false;
        if self.fast_used {
            for m in self.fast.rows_mut() {
                let magnitude = u64::from(*m & !fast::NEG);
                if past(magnitude) {
                    found = true;
                    let kept = cut(magnitude) as u32;
                    *m = if kept == 0 { 0 } else { kept | *m & fast::NEG };
                }
            }
        } else {
            for y in 0..self.height {
                for x in 0..self.width {
                    let m = &mut self.mags[y * self.width + x];
                    if past(*m) {
                        found = true;
                        *m = cut(*m);
                        if *m == 0 {
                            self.flags[(y + 1) * self.stride + x + 1] &= !NEG;
                        }
                    }
                }
            }
        }
        found
    }

    /// The rows of the last block, one after another, where it went to
    /// the specialised decoder.
    pub(crate) fn fast_rows(&self) -> &[u32] {
        self.fast.rows()
    }

    /// Whether a block goes to the specialised decoder ([`goes_fast`]).
    pub(crate) fn fits_fast(blk: &Block<'_>) -> bool {
        let one_segment = blk.contributions.iter().skip(1).all(|c| !c.new_segment);
        let strict = blk.strict.is_some();
        goes_fast(
            blk.width,
            blk.height,
            blk.style,
            blk.planes,
            one_segment,
            strict,
        )
    }

    fn decode_fast(&mut self, data: &[u8], blk: &Block<'_>) -> Faults {
        let mut buf = std::mem::take(&mut self.buf);
        let mut segments = std::mem::take(&mut self.segments);
        buf.clear();
        segments.clear();
        // A cut contribution is the last, so that only its segment's
        // passes reach the first pass watched.
        let watch = watch_from(blk.contributions).unwrap_or(u32::MAX);
        // Each segment's bytes, then 0xFF 0xFF, which ends its codeword.
        for seg in self::segments(blk.contributions) {
            let start = buf.len();
            let mut passes = 0u32;
            for c in seg {
                buf.extend_from_slice(&data[c.range()]);
                passes = passes.saturating_add(u32::from(c.passes));
            }
            buf.extend_from_slice(&[0xFF, 0xFF]);
            segments.push(fast::Segment {
                start,
                end: buf.len(),
                passes,
                watch,
            });
        }
        let job = fast::Job {
            data: &buf,
            segments: &segments,
            width: blk.width,
            height: blk.height,
            orient: blk.orient,
            planes: blk.planes,
            bypass: blk.style & block_style::BYPASS != 0,
        };
        let mut faults = self.fast.decode(self.level, &job);
        faults.termination = raw_ends_with_ff(data, blk);
        self.buf = buf;
        self.segments = segments;
        faults
    }

    /// The generic decoder: every style and size, and any depth, of which
    /// it decodes the [`MAX_PLANES`] most significant planes.
    ///
    /// In a strict decode of a block under predictable termination, each
    /// segment whose passes it decodes to the end is held to the end D.4.2
    /// gives an arithmetic one and D.6 a raw one ([`Mq::ends_predictably`],
    /// [`Raw::ends_predictably`]), where that end is a termination: the
    /// segment holds its last pass as Tables D.8 and D.9 end it, or the
    /// block's last, past which there is none. A segment that a decode's
    /// layers cut short, or the block's last of fewer passes, which an
    /// encoder may have cut short as well, is not held to it.
    ///
    /// It watches a cut contribution's passes as [`decode`](Self::decode)
    /// says, and where one may have read past the bytes the data holds,
    /// decodes the block again up to that pass, holding no copy of a
    /// block's coefficients to undo it with.
    pub(crate) fn decode_generic(&mut self, data: &[u8], blk: &Block<'_>) -> Faults {
        if let Some(kept) = without_raw_cut(blk) {
            return self.decode_generic(data, &kept);
        }
        let watch = watch_from(blk.contributions).unwrap_or(u32::MAX);
        match self.decode_generic_upto(data, blk, watch, u32::MAX) {
            (_, Some(exact)) => self.decode_generic_upto(data, blk, u32::MAX, exact).0,
            (faults, None) => faults,
        }
    }

    /// [`decode_generic`](Self::decode_generic) of the block's first `upto`
    /// passes at most, watching those from pass `watch` on, giving with
    /// the faults the passes before the first watched one that may have
    /// read past the segment's bytes, which ends the decode.
    fn decode_generic_upto(
        &mut self,
        data: &[u8],
        blk: &Block<'_>,
        watch: u32,
        upto: u32,
    ) -> (Faults, Option<u32>) {
        // The arithmetic decoder that watches for the end is a compiled
        // decoder of its own, so that no other decode pays for the watch.
        if blk.strict.is_some() && blk.style & block_style::ERTERM != 0 {
            self.decode_generic_as::<true>(data, blk, watch, upto)
        } else {
            self.decode_generic_as::<false>(data, blk, watch, upto)
        }
    }

    /// [`decode_generic_upto`](Self::decode_generic_upto), holding each
    /// segment to its predictable end where `PREDICTABLE`.
    fn decode_generic_as<const PREDICTABLE: bool>(
        &mut self,
        data: &[u8],
        blk: &Block<'_>,
        watch: u32,
        upto: u32,
    ) -> (Faults, Option<u32>) {
        self.fast_used = false;
        let planes = blk.planes.min(MAX_PLANES);
        self.dropped = blk.planes - planes;
        let (w, h) = (blk.width as usize, blk.height as usize);
        self.width = w;
        self.height = h;
        self.stride = w + 2;
        self.flags.clear();
        grow(&mut self.flags, self.stride * (h + 2));
        self.mags.clear();
        grow(&mut self.mags, w * h);
        let mut faults = Faults {
            termination: raw_ends_with_ff(data, blk),
            ..Faults::default()
        };
        let total: u32 = blk.contributions.iter().map(|c| u32::from(c.passes)).sum();
        if blk.planes == 0 || total == 0 || w == 0 || h == 0 {
            return (faults, None);
        }
        if total > 3 * blk.planes - 2 {
            faults.too_many_passes = true;
        }
        // The passes of the planes decoded; those of the planes past them
        // are dropped.
        let max_passes = 3 * planes - 2;
        let orient = match blk.orient {
            Orient::Ll | Orient::Lh => 0,
            Orient::Hl => 1,
            Orient::Hh => 2,
        };
        let vcausal = blk.style & block_style::VCAUSAL != 0;
        let mut cx = INITIAL;
        let mut k = 0u32;
        // The passes before the first watched one that may have read past
        // the segment's bytes.
        let mut exact = None;
        let mut buf = std::mem::take(&mut self.buf);
        'segments: for seg in segments(blk.contributions) {
            buf.clear();
            let mut passes = 0u32;
            for c in seg {
                buf.extend_from_slice(&data[c.range()]);
                passes = passes.saturating_add(u32::from(c.passes));
            }
            if holds_marker(&buf) {
                faults.marker = true;
            }
            buf.extend_from_slice(&[0xFF, 0xFF]);
            let bypass = blk.style & block_style::BYPASS != 0;
            let raw = |k: u32| raw_pass(bypass, k);
            let mut coder: Coder<'_, PREDICTABLE> = if raw(k) {
                Coder::Raw(Raw::new(&buf))
            } else {
                Coder::Mq(Mq::start(&buf))
            };
            let (first, end) = (k, k.saturating_add(passes));
            while k < end {
                if k >= max_passes || k >= upto {
                    break 'segments;
                }
                let (kind, plane) = pass(k, planes);
                match (kind, &mut coder, raw(k)) {
                    (Kind::Significance, Coder::Mq(mq), false) => {
                        self.significance(plane, orient, vcausal, mq, &mut cx);
                    }
                    (Kind::Significance, Coder::Raw(raw), true) => {
                        self.significance_raw(plane, vcausal, raw);
                    }
                    (Kind::Refinement, Coder::Mq(mq), false) => {
                        self.refinement(plane, vcausal, mq, &mut cx);
                    }
                    (Kind::Refinement, Coder::Raw(raw), true) => self.refinement_raw(plane, raw),
                    (Kind::Cleanup, Coder::Mq(mq), false) => {
                        self.cleanup(plane, orient, vcausal, mq, &mut cx);
                        if blk.style & block_style::SEGMARK != 0 {
                            let u = &mut cx[CTX_UNIFORM];
                            let symbol = (0..4).fold(0, |v, _| v << 1 | mq.decode(u));
                            // A watched pass that may have read past the
                            // bytes the data holds is undone below, and its
                            // symbol is no fault of the block's.
                            if symbol != 0xA && (k < watch || mq.exact()) {
                                faults.segmentation = true;
                                self.segmented = k + 1;
                                break 'segments;
                            }
                        }
                    }
                    // A segment whose passes would need both coders cannot
                    // be decoded past the first that needs the other. No
                    // block's contributions make one (see `Block`).
                    _ => {
                        debug_assert!(false, "{}", mixed(k));
                        break 'segments;
                    }
                }
                if blk.style & block_style::RESET != 0 {
                    cx = INITIAL;
                }
                if k >= watch && !matches!(&coder, Coder::Mq(mq) if mq.exact()) {
                    exact = Some(k);
                    break 'segments;
                }
                k += 1;
            }
            let terminated = end >= segment_end(blk.style, first) || end == 3 * blk.planes - 2;
            // A segment the end of the data or of its tile cut short (B.11)
            // holds no termination to hold it to.
            let cut = seg.last().is_some_and(|c| c.cut);
            if PREDICTABLE && terminated && !cut {
                faults.termination |= !match &coder {
                    Coder::Mq(mq) => mq.ends_predictably(),
                    Coder::Raw(raw) => raw.ends_predictably(),
                };
            }
        }
        self.buf = buf;
        (faults, exact)
    }

    /// The passes of `blk`, counted from its first, that a decode keeps
    /// ([`decode`](Self::decode)): where the end of the data cut its last
    /// contribution short, those before it and, of its own, those its
    /// bytes decide alone; every pass otherwise; and where a wrong
    /// segmentation symbol ends the decode first, those up to it
    /// ([`segmented_passes`](Self::segmented_passes)). Found by the generic
    /// decoder, whose coefficients are then the block's as far as the first
    /// pass it undoes.
    pub(crate) fn decided_passes(&mut self, data: &[u8], blk: &Block<'_>) -> u32 {
        let all = |c: &[Contribution]| {
            c.iter()
                .fold(0u32, |n, c| n.saturating_add(u32::from(c.passes)))
        };
        if let Some(kept) = without_raw_cut(blk) {
            return self.decided_passes(data, &kept);
        }
        let watch = watch_from(blk.contributions).unwrap_or(u32::MAX);
        let (faults, exact) = self.decode_generic_upto(data, blk, watch, u32::MAX);
        if faults.segmentation {
            return self.segmented;
        }
        exact.unwrap_or_else(|| all(blk.contributions))
    }

    /// Coefficient `(x, y)` of the last block decoded: its magnitude at
    /// twice its value, and whether it is negative.
    #[inline]
    pub(crate) fn coefficient(&self, x: usize, y: usize) -> (u64, bool) {
        if self.fast_used {
            let m = self.fast.row(y)[x];
            return (u64::from(m & !fast::NEG), m & fast::NEG != 0);
        }
        let m = self.mags[y * self.width + x];
        let f = self.flags[(y + 1) * self.stride + x + 1];
        (m, f & NEG != 0)
    }

    #[inline]
    fn index(&self, x: usize, y: usize) -> usize {
        (y + 1) * self.stride + x + 1
    }

    /// The neighbourhood flags that count for row `y`.
    #[inline]
    fn neighbourhood(&self, i: usize, y: usize, vcausal: bool) -> u32 {
        let f = self.flags[i];
        if vcausal && y % 4 == 3 {
            f & !(BELOW | NEG_S)
        } else {
            f
        }
    }

    /// Marks `(x, y)` significant with the sign `neg`, telling its
    /// neighbours.
    fn set_significant(&mut self, x: usize, y: usize, neg: bool) {
        let s = self.stride;
        let i = self.index(x, y);
        self.flags[i] |= SIG | if neg { NEG } else { 0 };
        self.flags[i - s] |= SIG_S | if neg { NEG_S } else { 0 };
        self.flags[i + s] |= SIG_N | if neg { NEG_N } else { 0 };
        self.flags[i - 1] |= SIG_E | if neg { NEG_E } else { 0 };
        self.flags[i + 1] |= SIG_W | if neg { NEG_W } else { 0 };
        self.flags[i - s - 1] |= SIG_SE;
        self.flags[i - s + 1] |= SIG_SW;
        self.flags[i + s - 1] |= SIG_NE;
        self.flags[i + s + 1] |= SIG_NW;
    }

    /// The sign context and the bit that predicts the sign (Table D.3).
    #[inline]
    fn sign_context(f: u32) -> (usize, u32) {
        let contribution = |sig: u32, neg: u32| -> i32 {
            if f & sig == 0 {
                0
            } else if f & neg != 0 {
                -1
            } else {
                1
            }
        };
        let h = (contribution(SIG_W, NEG_W) + contribution(SIG_E, NEG_E)).clamp(-1, 1);
        let v = (contribution(SIG_N, NEG_N) + contribution(SIG_S, NEG_S)).clamp(-1, 1);
        let (h, v, flip) = if h < 0 || (h == 0 && v < 0) {
            (-h, -v, 1)
        } else {
            (h, v, 0)
        };
        let ctx = match (h, v) {
            (1, 1) => 4,
            (1, 0) => 3,
            (1, -1) => 2,
            (0, 1) => 1,
            _ => 0,
        };
        (CTX_SIGN + ctx, flip)
    }

    fn rows(&self, y0: usize) -> std::ops::Range<usize> {
        y0..(y0 + 4).min(self.height)
    }

    fn significance<const CHECK: bool>(
        &mut self,
        plane: u32,
        orient: usize,
        vcausal: bool,
        mq: &mut Mq<'_, CHECK>,
        cx: &mut [Context; 19],
    ) {
        let mag = 3u64 << plane;
        for y0 in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in self.rows(y0) {
                    let i = self.index(x, y);
                    let f = self.neighbourhood(i, y, vcausal);
                    if f & SIG != 0 || f & NEIGHBOURS == 0 {
                        continue;
                    }
                    let ctx = usize::from(ZERO_CODING[orient][(f & NEIGHBOURS) as usize]);
                    if mq.decode(&mut cx[ctx]) == 1 {
                        let (sc, flip) = Self::sign_context(f);
                        let neg = mq.decode(&mut cx[sc]) ^ flip == 1;
                        self.mags[y * self.width + x] = mag;
                        self.set_significant(x, y, neg);
                    }
                    self.flags[i] |= VISITED;
                }
            }
        }
    }

    fn significance_raw(&mut self, plane: u32, vcausal: bool, raw: &mut Raw<'_>) {
        let mag = 3u64 << plane;
        for y0 in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in self.rows(y0) {
                    let i = self.index(x, y);
                    let f = self.neighbourhood(i, y, vcausal);
                    if f & SIG != 0 || f & NEIGHBOURS == 0 {
                        continue;
                    }
                    if raw.bit() == 1 {
                        let neg = raw.bit() == 1;
                        self.mags[y * self.width + x] = mag;
                        self.set_significant(x, y, neg);
                    }
                    self.flags[i] |= VISITED;
                }
            }
        }
    }

    fn refinement<const CHECK: bool>(
        &mut self,
        plane: u32,
        vcausal: bool,
        mq: &mut Mq<'_, CHECK>,
        cx: &mut [Context; 19],
    ) {
        let step = 1u64 << plane;
        for y0 in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in self.rows(y0) {
                    let i = self.index(x, y);
                    let f = self.neighbourhood(i, y, vcausal);
                    if f & (SIG | VISITED) != SIG {
                        continue;
                    }
                    let ctx = if f & REFINED != 0 {
                        CTX_MAG + 2
                    } else if f & NEIGHBOURS != 0 {
                        CTX_MAG + 1
                    } else {
                        CTX_MAG
                    };
                    let m = &mut self.mags[y * self.width + x];
                    if mq.decode(&mut cx[ctx]) == 1 {
                        *m += step;
                    } else {
                        *m -= step;
                    }
                    self.flags[i] |= REFINED;
                }
            }
        }
    }

    fn refinement_raw(&mut self, plane: u32, raw: &mut Raw<'_>) {
        let step = 1u64 << plane;
        for y0 in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in self.rows(y0) {
                    let i = self.index(x, y);
                    let f = self.flags[i];
                    if f & (SIG | VISITED) != SIG {
                        continue;
                    }
                    let m = &mut self.mags[y * self.width + x];
                    if raw.bit() == 1 {
                        *m += step;
                    } else {
                        *m -= step;
                    }
                    self.flags[i] |= REFINED;
                }
            }
        }
    }

    fn cleanup<const CHECK: bool>(
        &mut self,
        plane: u32,
        orient: usize,
        vcausal: bool,
        mq: &mut Mq<'_, CHECK>,
        cx: &mut [Context; 19],
    ) {
        let mag = 3u64 << plane;
        for y0 in (0..self.height).step_by(4) {
            for x in 0..self.width {
                let mut y = y0;
                // Run-length coding needs four rows left in the block, each
                // to be decoded in this pass with the zero context (T.800
                // D.3.4).
                if y0 + 4 <= self.height {
                    let run = (y0..y0 + 4).all(|yy| {
                        let i = self.index(x, yy);
                        self.neighbourhood(i, yy, vcausal) & (SIG | VISITED | NEIGHBOURS) == 0
                    });
                    if run {
                        if mq.decode(&mut cx[CTX_RUN]) == 0 {
                            continue;
                        }
                        // Two UNIFORM bits, MSB first, give the first
                        // significant row, whose sign alone is left to
                        // decode.
                        let u = &mut cx[CTX_UNIFORM];
                        let r = mq.decode(u) << 1 | mq.decode(u);
                        y = y0 + r as usize;
                        let i = self.index(x, y);
                        let f = self.neighbourhood(i, y, vcausal);
                        let (sc, flip) = Self::sign_context(f);
                        let neg = mq.decode(&mut cx[sc]) ^ flip == 1;
                        self.mags[y * self.width + x] = mag;
                        self.set_significant(x, y, neg);
                        y += 1;
                    }
                }
                for yy in y..(y0 + 4).min(self.height) {
                    let i = self.index(x, yy);
                    let f = self.neighbourhood(i, yy, vcausal);
                    if f & (SIG | VISITED) != 0 {
                        continue;
                    }
                    let ctx = usize::from(ZERO_CODING[orient][(f & NEIGHBOURS) as usize]);
                    if mq.decode(&mut cx[ctx]) == 1 {
                        let (sc, flip) = Self::sign_context(f);
                        let neg = mq.decode(&mut cx[sc]) ^ flip == 1;
                        self.mags[yy * self.width + x] = mag;
                        self.set_significant(x, yy, neg);
                    }
                }
            }
        }
        for f in &mut self.flags {
            *f &= !VISITED;
        }
    }
}

#[cfg(test)]
mod tests;
