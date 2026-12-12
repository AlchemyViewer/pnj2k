//! A Part 1 code-block encoder written from T.800 Annexes C and D alone,
//! for tests: the decoders' reference.
//!
//! It takes nothing from the decoders: not their tables, nor their pass
//! schedule, nor their segment boundaries. Its zero coding contexts are
//! Table D.1's rows as the text gives them ([`zero_context`]), its sign
//! contexts Tables D.2 and D.3 ([`Coder::sign_context`]) and its
//! refinement contexts Table D.4. Its contexts start as Table D.7 has them
//! and its probability states are Table C.2's, both as [`spec`] transcribes
//! them, and its arithmetic coder is C.2's ([`MqEncoder`]), terminated by
//! C.2.9's FLUSH or by D.4.2's predictable termination. Its passes follow
//! D.1 to D.7: the stripes' scan, significance propagation, refinement,
//! cleanup with its run-length mode, the segmentation symbol, raw bits with
//! their stuffing and padding, context reset, termination on every pass,
//! vertically causal contexts, and the segments of Table D.9.
//!
//! [`encode`] codes a block's coefficients under any style and keeps, after
//! each pass, what a decoder holds of every coefficient once that pass is
//! decoded: twice the bottom of the interval its decoded bits leave it, with
//! the half bit of its lowest decoded plane set ([`Coded::held`]).
//! [`contributions`] cuts the codewords after any pass, as a decode of fewer
//! layers or a lower rate does, and splits segments between two
//! contributions, as layers do.

use super::mq::encoder::MqEncoder;
use super::mq::{Context, spec};
use super::{Decoder, Faults};
use crate::codestream::block_style;
use crate::tile::{Contribution, Orient};

/// A xorshift generator, for the blocks a sweep codes and how it cuts them.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `n`, or 0 where `n` is 0.
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }

    /// One of `items`.
    pub(crate) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

/// The four subbands' orientations.
pub(crate) const ORIENTS: [Orient; 4] = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh];

/// A code-block's quantised coefficients, row after row.
#[derive(Clone, Debug)]
pub(crate) struct Coefficients {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) orient: Orient,
    /// The bit-planes coded: every magnitude lies below 2^planes.
    pub(crate) planes: u32,
    pub(crate) magnitudes: Vec<u64>,
    pub(crate) negative: Vec<bool>,
}

impl Coefficients {
    /// A block of `width` by `height` samples in a subband of `orient`, of
    /// `planes` bit-planes (1 to 64): empty but for a few, sparse, half
    /// full, or full; of magnitudes of any width up to the planes, or all
    /// of them; usually with one at the top plane, as a block whose zero
    /// bit-planes an encoder counted has.
    pub(crate) fn random(
        rng: &mut Rng,
        width: usize,
        height: usize,
        orient: Orient,
        planes: u32,
    ) -> Self {
        let n = width * height;
        let density = rng.below(5);
        let top = u64::MAX >> (64 - planes);
        let mut magnitudes = vec![0; n];
        let mut negative = vec![false; n];
        for (m, neg) in magnitudes.iter_mut().zip(&mut negative) {
            let zero = match density {
                0 => rng.below(20) != 0,
                1 => rng.below(4) != 0,
                2 => rng.below(2) == 0,
                _ => false,
            };
            if zero {
                continue;
            }
            let bits = if density == 4 {
                planes
            } else {
                1 + rng.below(u64::from(planes)) as u32
            };
            *m = rng.next() & u64::MAX >> (64 - bits) & top;
            *neg = rng.below(2) == 1;
        }
        if rng.below(4) != 0 && n > 0 {
            magnitudes[rng.below(n as u64) as usize] |= 1 << (planes - 1);
        }
        Self {
            width,
            height,
            orient,
            planes,
            magnitudes,
            negative,
        }
    }
}

/// A codeword segment [`encode`] made.
#[derive(Clone, Debug)]
pub(crate) struct Segment {
    pub(crate) bytes: Vec<u8>,
    /// Its first pass, counted from 0.
    pub(crate) first: u32,
    pub(crate) passes: u32,
    /// Whether its passes are raw (D.6).
    pub(crate) raw: bool,
}

/// A code-block's codewords and what a decoder holds of it after each
/// pass.
#[derive(Clone, Debug)]
pub(crate) struct Coded {
    pub(crate) segments: Vec<Segment>,
    /// After pass `k`, `held[k]`: each sample's magnitude as a decoder
    /// holds it, twice the bottom of the interval its decoded bits leave
    /// with the half bit of its lowest decoded plane set, or 0 where it is
    /// not significant.
    pub(crate) held: Vec<Vec<u128>>,
    /// After pass `k`, where it is arithmetic coded, `taken[k]`: the bits
    /// of its segment's codeword a decoder has taken into its code
    /// register's upper half ([`MqEncoder::taken`]).
    pub(crate) taken: Vec<Option<u64>>,
}

impl Coded {
    /// What a decoder holds of each sample once the first `n` passes are
    /// decoded, of a block of `planes` bit-planes: of the [`MAX_PLANES`]
    /// most significant, where it has more.
    ///
    /// [`MAX_PLANES`]: super::MAX_PLANES
    pub(crate) fn after(&self, n: u32, planes: u32, samples: usize) -> Vec<u128> {
        let kept = planes.min(super::MAX_PLANES);
        let dropped = planes - kept;
        match n.min(3 * kept - 2) {
            0 => vec![0; samples],
            n => self.held[n as usize - 1]
                .iter()
                .map(|&m| m >> dropped)
                .collect(),
        }
    }
}

/// Bits coded without the arithmetic coder (D.6): packed from each byte's
/// most significant bit, with a 0 stuffed above the seven bits of a byte
/// after 0xFF.
struct RawEncoder {
    out: Vec<u8>,
    byte: u32,
    /// Bits in `byte`.
    n: u32,
    /// Bits the byte holds: 7 after 0xFF.
    room: u32,
}

impl RawEncoder {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            byte: 0,
            n: 0,
            room: 8,
        }
    }

    fn put(&mut self, bit: u32) {
        self.byte = self.byte << 1 | bit;
        self.n += 1;
        if self.n == self.room {
            self.out.push(self.byte as u8);
            self.room = if self.byte == 0xFF { 7 } else { 8 };
            self.byte = 0;
            self.n = 0;
        }
    }

    /// Pads the last byte to its boundary and gives the segment, whose last
    /// byte is not 0xFF. Under predictable termination the padding
    /// alternates from `first`, which D.6 says should be 0, and a last
    /// 0xFF is followed by the byte the stuffing would begin, the padding
    /// going on in it; otherwise the padding is 0s, and a last 0xFF is
    /// left off, as the 1 bits a decoder feeds past a segment's end (D.4.1)
    /// stand in for it.
    fn finish(mut self, predictable: bool, first: u32) -> Vec<u8> {
        let mut pad = first;
        if self.n > 0 {
            while self.n < self.room {
                self.byte = self.byte << 1 | if predictable { pad } else { 0 };
                pad ^= 1;
                self.n += 1;
            }
            self.out.push(self.byte as u8);
        }
        // Padded from 1, a byte of 1s but the last can end as 0xFF.
        if self.out.last() == Some(&0xFF) {
            if predictable {
                let byte = (0..7).fold(0, |b, _| {
                    let b = b << 1 | pad;
                    pad ^= 1;
                    b
                });
                self.out.push(byte as u8);
            } else {
                self.out.pop();
            }
        }
        self.out
    }
}

/// The coder of a segment's passes.
enum Engine {
    Mq(MqEncoder),
    Raw(RawEncoder),
}

impl Engine {
    fn finish(self, predictable: bool, pad: u32) -> Vec<u8> {
        match self {
            Engine::Mq(mq) if predictable => mq.finish_predictable(),
            Engine::Mq(mq) => mq.finish(),
            Engine::Raw(raw) => raw.finish(predictable, pad),
        }
    }
}

/// Table D.1: the context label of a sample with `h` significant
/// horizontal neighbours, `v` vertical and `d` diagonal, in a subband of
/// `orient`. HL's rows are LL's and LH's with `h` and `v` exchanged.
fn zero_context(h: u32, v: u32, d: u32, orient: Orient) -> usize {
    if orient == Orient::Hh {
        let hv = h + v;
        return match (d, hv) {
            (3.., _) => 8,
            (2, 1..) => 7,
            (2, 0) => 6,
            (1, 2..) => 5,
            (1, 1) => 4,
            (1, 0) => 3,
            (0, 2..) => 2,
            (0, 1) => 1,
            _ => 0,
        };
    }
    let (h, v) = if orient == Orient::Hl { (v, h) } else { (h, v) };
    match (h, v, d) {
        (2, _, _) => 8,
        (1, 1.., _) => 7,
        (1, 0, 1..) => 6,
        (1, 0, 0) => 5,
        (0, 2, _) => 4,
        (0, 1, _) => 3,
        (0, 0, 2..) => 2,
        (0, 0, 1) => 1,
        _ => 0,
    }
}

/// The context label of the run-length mode (Table D.7's "Run-length").
const RUN: usize = 17;
/// The label of the UNIFORM context.
const UNIFORM: usize = 18;

/// The Annex D modeller over one block, holding each sample's state as the
/// passes leave it.
struct Coder<'a> {
    c: &'a Coefficients,
    vcausal: bool,
    significant: Vec<bool>,
    /// Coded by this plane's significance propagation pass.
    visited: Vec<bool>,
    refined: Vec<bool>,
    /// The lowest plane decoded of each sample.
    lowest: Vec<u32>,
    contexts: [Context; 19],
}

impl Coder<'_> {
    /// Whether the neighbour `(dx, dy)` of `(x, y)` is significant: a sample
    /// outside the block never is, and under vertically causal contexts
    /// (D.7) nor is one in the stripe below.
    fn neighbour(&self, x: usize, y: usize, dx: isize, dy: isize) -> bool {
        let (Some(nx), Some(ny)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) else {
            return false;
        };
        if nx >= self.c.width || ny >= self.c.height || self.vcausal && dy == 1 && y % 4 == 3 {
            return false;
        }
        self.significant[ny * self.c.width + nx]
    }

    /// A neighbour's contribution to a sign context (Table D.2): 0 where it
    /// is insignificant, else 1, or -1 where it is negative.
    fn contribution(&self, x: usize, y: usize, dx: isize, dy: isize) -> i32 {
        if !self.neighbour(x, y, dx, dy) {
            return 0;
        }
        let i = (y as isize + dy) as usize * self.c.width + (x as isize + dx) as usize;
        if self.c.negative[i] { -1 } else { 1 }
    }

    /// The significant horizontal, vertical and diagonal neighbours of
    /// `(x, y)`.
    fn counts(&self, x: usize, y: usize) -> (u32, u32, u32) {
        let n = |dx, dy| u32::from(self.neighbour(x, y, dx, dy));
        (
            n(-1, 0) + n(1, 0),
            n(0, -1) + n(0, 1),
            n(-1, -1) + n(1, -1) + n(-1, 1) + n(1, 1),
        )
    }

    /// Tables D.2 and D.3: the sign context label and the XORbit.
    fn sign_context(&self, x: usize, y: usize) -> (usize, u32) {
        let h = (self.contribution(x, y, -1, 0) + self.contribution(x, y, 1, 0)).clamp(-1, 1);
        let v = (self.contribution(x, y, 0, -1) + self.contribution(x, y, 0, 1)).clamp(-1, 1);
        match (h, v) {
            (1, 1) => (13, 0),
            (1, 0) => (12, 0),
            (1, -1) => (11, 0),
            (0, 1) => (10, 0),
            (0, 0) => (9, 0),
            (0, -1) => (10, 1),
            (-1, 1) => (11, 1),
            (-1, 0) => (12, 1),
            _ => (13, 1),
        }
    }

    fn code(&mut self, engine: &mut Engine, label: usize, bit: u32) {
        match engine {
            Engine::Mq(mq) => mq.encode(&mut self.contexts[label], bit),
            Engine::Raw(raw) => raw.put(bit),
        }
    }

    /// Codes the sign of `(x, y)`, which becomes significant: in its context
    /// with the XORbit, or raw (D-2).
    fn sign(&mut self, engine: &mut Engine, x: usize, y: usize) {
        let i = y * self.c.width + x;
        let negative = u32::from(self.c.negative[i]);
        if let Engine::Raw(raw) = engine {
            raw.put(negative);
        } else {
            let (label, xor) = self.sign_context(x, y);
            self.code(engine, label, negative ^ xor);
        }
        self.significant[i] = true;
    }

    /// The samples in the order of a pass (D.1): stripes of four rows from
    /// the top, each column by column from the left, each column's rows
    /// from the top.
    fn scan(&self) -> Vec<(usize, usize)> {
        let (w, h) = (self.c.width, self.c.height);
        (0..h)
            .step_by(4)
            .flat_map(|y0| (0..w).flat_map(move |x| (y0..(y0 + 4).min(h)).map(move |y| (x, y))))
            .collect()
    }

    fn bit(&self, i: usize, plane: u32) -> u32 {
        (self.c.magnitudes[i] >> plane & 1) as u32
    }

    /// Significance propagation (D.3.1): the insignificant samples with a
    /// significant neighbour, as significance stands when each is reached.
    fn significance(&mut self, engine: &mut Engine, plane: u32) {
        for (x, y) in self.scan() {
            let i = y * self.c.width + x;
            let (h, v, d) = self.counts(x, y);
            if self.significant[i] || h + v + d == 0 {
                continue;
            }
            let bit = self.bit(i, plane);
            self.code(engine, zero_context(h, v, d, self.c.orient), bit);
            self.visited[i] = true;
            self.lowest[i] = plane;
            if bit == 1 {
                self.sign(engine, x, y);
            }
        }
    }

    /// Magnitude refinement (D.3.3): the samples significant before this
    /// plane's significance propagation pass, in the contexts of Table D.4.
    fn refinement(&mut self, engine: &mut Engine, plane: u32) {
        for (x, y) in self.scan() {
            let i = y * self.c.width + x;
            if !self.significant[i] || self.visited[i] {
                continue;
            }
            let (h, v, d) = self.counts(x, y);
            let label = match (self.refined[i], h + v + d) {
                (true, _) => 16,
                (false, 1..) => 15,
                (false, 0) => 14,
            };
            let bit = self.bit(i, plane);
            self.code(engine, label, bit);
            self.refined[i] = true;
            self.lowest[i] = plane;
        }
    }

    /// Cleanup (D.3.4): the samples neither pass before coded, a column of
    /// a stripe of four rows at a time in the run-length mode where all
    /// four are to be coded here with no significant neighbour; then the
    /// segmentation symbol (D.5) where `segmark`.
    fn cleanup(&mut self, engine: &mut Engine, plane: u32, segmark: bool) {
        let (w, h) = (self.c.width, self.c.height);
        for y0 in (0..h).step_by(4) {
            for x in 0..w {
                let mut from = y0;
                let run = y0 + 4 <= h
                    && (y0..y0 + 4).all(|y| {
                        let i = y * w + x;
                        let (hh, vv, dd) = self.counts(x, y);
                        !self.significant[i] && !self.visited[i] && hh + vv + dd == 0
                    });
                if run {
                    let first = (0..4).find(|&r| self.bit((y0 + r) * w + x, plane) == 1);
                    let Some(r) = first else {
                        self.code(engine, RUN, 0);
                        for y in y0..y0 + 4 {
                            self.lowest[y * w + x] = plane;
                        }
                        continue;
                    };
                    self.code(engine, RUN, 1);
                    self.code(engine, UNIFORM, (r >> 1) as u32);
                    self.code(engine, UNIFORM, (r & 1) as u32);
                    for y in y0..=y0 + r {
                        self.lowest[y * w + x] = plane;
                    }
                    self.sign(engine, x, y0 + r);
                    from = y0 + r + 1;
                }
                for y in from..(y0 + 4).min(h) {
                    let i = y * w + x;
                    if self.significant[i] || self.visited[i] {
                        continue;
                    }
                    let (hh, vv, dd) = self.counts(x, y);
                    let bit = self.bit(i, plane);
                    self.code(engine, zero_context(hh, vv, dd, self.c.orient), bit);
                    self.lowest[i] = plane;
                    if bit == 1 {
                        self.sign(engine, x, y);
                    }
                }
            }
        }
        if segmark {
            for bit in [1, 0, 1, 0] {
                self.code(engine, UNIFORM, bit);
            }
        }
        self.visited.fill(false);
    }

    /// Each sample's magnitude as a decoder holds it now.
    fn held(&self) -> Vec<u128> {
        (0..self.significant.len())
            .map(|i| {
                if !self.significant[i] {
                    return 0;
                }
                let p = self.lowest[i];
                (u128::from(self.c.magnitudes[i]) >> p << (p + 1)) | 1 << p
            })
            .collect()
    }
}

/// Codes the first `passes` passes (at most 3 planes - 2) of `c` under the
/// code-block `style`.
pub(crate) fn encode(c: &Coefficients, style: u8, passes: u32) -> Coded {
    encode_padded(c, style, passes, 0)
}

/// [`encode`], the padding of raw segments under predictable termination
/// alternating from `pad`, where D.6 says it should alternate from 0.
pub(crate) fn encode_padded(c: &Coefficients, style: u8, passes: u32, pad: u32) -> Coded {
    assert!(
        (1..=64).contains(&c.planes) && passes <= 3 * c.planes - 2,
        "{passes} passes of {} planes",
        c.planes
    );
    let n = c.width * c.height;
    let mut coder = Coder {
        c,
        vcausal: style & block_style::VCAUSAL != 0,
        significant: vec![false; n],
        visited: vec![false; n],
        refined: vec![false; n],
        lowest: vec![0; n],
        contexts: spec::initial(),
    };
    let bypass = style & block_style::BYPASS != 0;
    let predictable = style & block_style::ERTERM != 0;
    let mut segments = Vec::new();
    let mut held = Vec::new();
    let mut taken = Vec::new();
    let mut open: Option<(Engine, u32)> = None;
    for k in 0..passes {
        // The first pass is a cleanup; then each plane's significance
        // propagation, refinement and cleanup passes, in turn.
        let (cleanup, significance) = (k % 3 == 0, k % 3 == 1);
        let plane = c.planes - 1 - k.div_ceil(3);
        // D.6: raw from the fourth plane's significance propagation pass
        // after the first cleanup pass, but for every cleanup pass.
        let raw = bypass && k >= 10 && !cleanup;
        let (engine, _) = open.get_or_insert_with(|| {
            let engine = if raw {
                Engine::Raw(RawEncoder::new())
            } else {
                Engine::Mq(MqEncoder::new())
            };
            (engine, k)
        });
        assert_eq!(
            matches!(engine, Engine::Raw(_)),
            raw,
            "a segment of raw and arithmetic passes at pass {k}"
        );
        if cleanup {
            coder.cleanup(engine, plane, style & block_style::SEGMARK != 0);
        } else if significance {
            coder.significance(engine, plane);
        } else {
            coder.refinement(engine, plane);
        }
        if style & block_style::RESET != 0 {
            coder.contexts = spec::initial();
        }
        held.push(coder.held());
        taken.push(match engine {
            Engine::Mq(mq) => Some(mq.taken()),
            Engine::Raw(_) => None,
        });
        // Tables D.8 and D.9: a segment ends at the block's last pass, at
        // every pass under termination on each pass, and under bypass at
        // the tenth pass, at each raw refinement pass and at each cleanup
        // pass after the tenth.
        let ends = k + 1 == passes
            || style & block_style::TERMALL != 0
            || bypass && (k == 9 || k >= 10 && !significance);
        if ends && let Some((engine, first)) = open.take() {
            segments.push(Segment {
                raw: matches!(engine, Engine::Raw(_)),
                bytes: engine.finish(predictable, pad),
                first,
                passes: k + 1 - first,
            });
        }
    }
    Coded {
        segments,
        held,
        taken,
    }
}

/// The codeword bytes of the first `n` passes of `coded`, each segment cut
/// to those of its passes before `n`, and their contributions; where
/// `layers` is given, a segment of more than one pass is split at random
/// between two contributions as often as not, as layers split one.
pub(crate) fn contributions(
    coded: &Coded,
    n: u32,
    mut layers: Option<&mut Rng>,
) -> (Vec<u8>, Vec<Contribution>) {
    let mut data = Vec::new();
    let mut out = Vec::new();
    let piece = |start: usize, len: usize, passes: u32, new_segment: bool| Contribution {
        start,
        len: len as u32,
        passes: passes as u16,
        new_segment,
        ..Contribution::default()
    };
    for seg in coded.segments.iter().take_while(|s| s.first < n) {
        let passes = (seg.first + seg.passes).min(n) - seg.first;
        let start = data.len();
        data.extend_from_slice(&seg.bytes);
        let len = seg.bytes.len();
        let split = layers
            .as_deref_mut()
            .filter(|_| passes >= 2)
            .and_then(|rng| (rng.below(2) == 0).then_some(rng));
        if let Some(rng) = split {
            let p = 1 + rng.below(u64::from(passes - 1)) as u32;
            let b = rng.below(len as u64 + 1) as usize;
            out.push(piece(start, b, p, true));
            out.push(piece(start + b, len - b, passes - p, false));
        } else {
            out.push(piece(start, len, passes, true));
        }
    }
    (data, out)
}

/// Where the coefficients `decoder` holds of its last block differ from
/// `want` ([`Coded::after`]), or its `faults` from those wanted: the faults,
/// or the first sample that differs.
pub(crate) fn differs(
    decoder: &Decoder,
    (faults, wanted): (Faults, Faults),
    c: &Coefficients,
    want: &[u128],
) -> Option<String> {
    if faults != wanted {
        return Some(format!("faults {faults:?}, not {wanted:?}"));
    }
    let dropped = c.planes - c.planes.min(super::MAX_PLANES);
    if decoder.dropped_planes() != dropped {
        return Some(format!(
            "{} planes dropped, not {dropped}",
            decoder.dropped_planes()
        ));
    }
    for y in 0..c.height {
        for x in 0..c.width {
            let i = y * c.width + x;
            let (m, negative) = decoder.coefficient(x, y);
            let got = (u128::from(m), negative && m != 0);
            let wanted = (want[i], c.negative[i] && want[i] != 0);
            if got != wanted {
                return Some(format!("({x}, {y}): {got:x?}, not {wanted:x?}"));
            }
        }
    }
    None
}

/// The passes a sweep cuts a block of `passes` passes after: every one of
/// a block of up to 40, and otherwise a sample of them with the passes
/// around the first raw ones of bypass.
pub(crate) fn cuts(rng: &mut Rng, passes: u32) -> Vec<u32> {
    if passes <= 40 {
        return (0..=passes).collect();
    }
    let mut v: Vec<u32> = (0..8)
        .map(|_| rng.below(u64::from(passes) + 1) as u32)
        .collect();
    v.extend([10, 11, 12, passes]);
    v
}
