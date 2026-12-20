//! A lenient transcode never fails where a lenient decode succeeds, and
//! its output decodes as the input does.
//!
//! [`check`] holds a Part 1 codestream or JP2 file to what a transcode of
//! it owes a lenient decode of it (see `crates/pnj2k/src/transcode.md`):
//!
//! 1. Parsed leniently, it transcodes, in every form and on one thread and
//!    several, wherever a lenient decode of it succeeds. Only a limit and a
//!    cancellation may stop it; an input whose lenient parse or decode
//!    fails asks nothing, and nor do the two the transcoder refuses by
//!    design: a prefix that holds no quality layer whole, and a code-block
//!    of more bit-planes than the decoder holds. An HTJ2K codestream or a
//!    JPH file passes through: the output is the input.
//! 2. At every discard of levels the input decodes at, and every quality
//!    layer the transcode keeps, the output decodes to the samples a
//!    lenient decode of the input gives there, bit for bit in floating
//!    point (the codestream's components where JP2 boxes were left out);
//!    its decode of every layer holds whole each layer the input's held
//!    whole there (its reach), where the output keeps it; and where asked,
//!    its decode of every layer into pixels gives the input's pixels.
//! 3. Where nothing was carried, the output parses and decodes strictly
//!    with no warning; so does it where only JP2 boxes a JPH file cannot
//!    hold were left out.
//! 4. Where a flaw was carried, a colour transform over components of
//!    other bit depths ([`Warning::ColourTransformDepth`]) or background
//!    bits from 2^Mb that cut would leave coefficients no HT set codes
//!    ([`Warning::BackgroundPastMb`]), the output decodes leniently with
//!    the carried flaws' warnings alone, and a strict decode refuses it
//!    with one of them.
//! 5. The report's warnings are a lenient decode's at full resolution of
//!    the layers transcoded, in its order: of every layer, or of the
//!    layers a prefix holds whole where it holds fewer, whose decode of
//!    every layer reads the next one's partial packets too. An input
//!    passed through is written as it is, so its warnings are every
//!    layer's, and the report counts those a prefix of it holds whole,
//!    none included: what the decode's reach gives, or more where a tile
//!    has layers of its own, as the reach is the fewest a tile has and the
//!    report's count leaves out the tiles that have all of theirs. A
//!    decode's order hangs on what it is asked (a discard of levels can change it),
//!    so it is held at full resolution alone. A tile's code-block warnings,
//!    each kind given the first time a code-block has it, may come in
//!    another order: the transcode looks at the code-blocks in the order
//!    the tile lays them out, and a decode in the order its wavelet takes
//!    their rows (see [`TranscodeReport::warnings`]); and where the
//!    warnings fill the list, the last tile's may be others of its kinds.
//!    And the report says the colour transform was carried exactly where
//!    the decode warns of it, background bits carried only where it warns
//!    of them, and the input passed through exactly where it is HTJ2K: a
//!    tile-component of it codes HT code-blocks, whatever the main
//!    header's COD says.
//! 6. Parsed strictly, the input transcodes where a strict decode succeeds
//!    and is refused where one fails, and transcodes to the bytes and the
//!    report it transcodes to parsed leniently. The one refusal a strict
//!    decode does not share is by design: a strict transcode drops no
//!    data, so a JP2 file whose header a JPH file cannot hold is refused
//!    (`Unsupported`, naming what it cannot hold), where the lenient
//!    transcode leaves those boxes out and says so.
//!
//! It gives what it found as a value, so that a test can list every input
//! that fails with its reason; the fuzz target panics on any failure.

use std::collections::HashMap;
use std::fmt;

use pnj2k::decode::{Image, Planes, Samples, ScopedThreads};
use pnj2k::transcode::{Layers, Repairs, TranscodeParams, TranscodeReport, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Limits, Mode, Warning};

/// Every form a transcode writes.
pub(crate) const FORMS: [Layers; 3] = [Layers::One, Layers::Kept, Layers::Exact];

/// What [`check`] transcodes and compares.
#[derive(Clone, Debug)]
pub(crate) struct How {
    /// The forms transcoded.
    pub(crate) forms: Vec<Layers>,
    /// The threads each form is transcoded on besides one; 1 for none.
    pub(crate) threads: usize,
    /// The magnitude bound; the samples of a transcode that drops passes to
    /// it are not compared.
    pub(crate) bound: Option<u8>,
    /// The limits the input and the output are parsed under.
    pub(crate) limits: Limits,
    /// The most layer counts of [`Layers::Exact`] compared at each discard,
    /// the first half and the last half of them where there are more.
    pub(crate) most_layers: usize,
    /// Whether a decode into pixels of every layer at full resolution is
    /// compared too, which goes through the decoder's choice of fixed point
    /// or floating point, judged from the data a decode holds: a damaged
    /// input and its whole output may be judged otherwise.
    pub(crate) pixels: bool,
}

impl Default for How {
    fn default() -> Self {
        Self {
            forms: FORMS.to_vec(),
            threads: 3,
            bound: None,
            limits: Limits::default(),
            most_layers: usize::MAX,
            pixels: true,
        }
    }
}

impl How {
    /// What the transcode fuzz target checks of `input`, and the data it
    /// checks: `None` where the input is shorter than its two bytes of
    /// choices.
    ///
    /// The first byte chooses the forms written (bits 0-1: one layer, the
    /// input's layers kept, its layers exact, or all three), a magnitude
    /// bound (bit 2, from 8 to 36 in fours by bits 3-5) and the threads
    /// (bits 6-7, one less than their number), and the second where the
    /// data is cut: 254 keeps it whole, as 255 does. The rest is the
    /// codestream or JP2 file, checked under limits that keep a run fast.
    pub(crate) fn of_fuzz_input(input: &[u8]) -> Option<(Self, &[u8])> {
        let [a, b, data @ ..] = input else {
            return None;
        };
        let forms = match a & 3 {
            0 => vec![Layers::One],
            1 => vec![Layers::Kept],
            2 => vec![Layers::Exact],
            _ => FORMS.to_vec(),
        };
        // A bound from 8 to 36 in fours, or none.
        let bound = (a & 4 != 0).then_some(8 + ((a >> 3) & 7) * 4);
        let threads = usize::from(a >> 6) + 1;
        // Cut the data at a fraction of its length, or not at all.
        let len = if *b >= 254 {
            data.len()
        } else {
            data.len() * usize::from(*b) / 255
        };
        let how = Self {
            forms,
            threads,
            bound,
            limits: Limits::default()
                .max_area(1 << 18)
                .max_components(4)
                .max_tiles(256)
                .max_code_blocks(1 << 12)
                .max_decoded_bytes(16 << 20),
            most_layers: 4,
            pixels: false,
        };
        Some((how, &data[..len]))
    }
}

/// What [`check`] found where nothing failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// The input asks nothing, for the reason given.
    NotAsked(String),
    /// The transcodes held.
    Held {
        /// The forms transcoded and compared.
        forms: usize,
        /// The forms a limit stopped.
        limited: usize,
        /// The decodes of the output compared with the input's.
        cells: usize,
        /// What the transcodes repaired and carried, together.
        repairs: Repairs,
        /// Whether the input parsed strictly, so that the strict arm ran.
        strict: bool,
    },
}

/// Which promise a [`Failure`] breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A lenient transcode refused what a lenient decode decodes (1).
    Refused(Error),
    /// The output decodes otherwise than the input, or not at all (2).
    Decodes,
    /// The output decodes into other pixels than the input (2), where the
    /// samples are the same.
    Pixels,
    /// The output does not conform where nothing was carried, or a carried
    /// flaw is not as it should be, or an input passed through is not the
    /// output (3, 4).
    Conforms,
    /// The report says otherwise than the decode (5).
    Report,
    /// Threads wrote other bytes or another report than one thread.
    Threads,
    /// A strict transcode refused what a strict decode decodes (6).
    StrictRefused(Error),
    /// A strict transcode wrote what a strict decode refuses, or other
    /// bytes than a lenient one (6).
    Strict,
}

/// A promise broken, with where and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) kind: Kind,
    pub(crate) form: Option<Layers>,
    pub(crate) detail: String,
}

impl Failure {
    fn new(kind: Kind, form: Option<Layers>, detail: impl Into<String>) -> Self {
        Self {
            kind,
            form,
            detail: detail.into(),
        }
    }

    /// Where it failed, for grouping inputs by it: a refusal's error, its
    /// warning's kind for [`Error::Strict`], or the promise broken.
    pub(crate) fn site(&self) -> String {
        match &self.kind {
            Kind::Refused(error) => format!("refused: {}", error_site(error)),
            Kind::StrictRefused(error) => format!("refused strictly: {}", error_site(error)),
            Kind::Decodes => "decodes otherwise".to_owned(),
            Kind::Pixels => "other pixels".to_owned(),
            Kind::Conforms => "does not conform".to_owned(),
            Kind::Report => "report".to_owned(),
            Kind::Threads => "threads".to_owned(),
            Kind::Strict => "strict arm".to_owned(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.form {
            Some(form) => write!(f, "{} ({form:?}): {}", self.site(), self.detail),
            None => write!(f, "{}: {}", self.site(), self.detail),
        }
    }
}

/// An error's kind, and for [`Error::Strict`] its warning's, without the
/// offsets and tiles that tell one input's from another's.
pub(crate) fn error_site(error: &Error) -> String {
    match error {
        Error::Strict(w) => format!("Strict({})", warning_kind(w)),
        Error::Unsupported(m) => format!("Unsupported({m})"),
        Error::InvalidRequest(m) => format!("InvalidRequest({m})"),
        Error::InvalidParameter(_) => "InvalidParameter".to_owned(),
        Error::Invalid { .. } => "Invalid".to_owned(),
        other => kind_of(&format!("{other:?}")),
    }
}

/// A warning's kind, and for a marker segment's its marker.
pub(crate) fn warning_kind(w: &Warning) -> String {
    match w {
        Warning::UnknownMarker { code, .. }
        | Warning::SegmentOverrun { code, .. }
        | Warning::BadSegmentLength { code, .. }
        | Warning::InvalidSegment { code, .. }
        | Warning::PackedHeaderSplit { code, .. }
        | Warning::MisplacedMarker { code, .. }
        | Warning::DuplicateSegment { code, .. } => {
            format!("{} {code:04X}", kind_of(&format!("{w:?}")))
        }
        Warning::ProfileRestriction { restriction, .. }
        | Warning::HtRestriction { restriction } => {
            format!("{} {restriction}", kind_of(&format!("{w:?}")))
        }
        Warning::MissingBox { kind }
        | Warning::MisplacedBox { kind, .. }
        | Warning::InvalidBox { kind, .. } => format!(
            "{} {}",
            kind_of(&format!("{w:?}")),
            String::from_utf8_lossy(kind)
        ),
        _ => kind_of(&format!("{w:?}")),
    }
}

/// The name a value's `Debug` begins with.
fn kind_of(debug: &str) -> String {
    debug
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or(debug)
        .to_owned()
}

/// Whether `error` is a limit's, the system's or a cancellation's, which a
/// transcode may meet where a decode does not.
fn limited(error: &Error) -> bool {
    matches!(
        error,
        Error::LimitExceeded { .. } | Error::OutOfMemory | Error::Cancelled
    )
}

/// Whether `error` refuses what the transcoder refuses by design, though a
/// lenient decode decodes it: a prefix that holds no quality layer whole,
/// which gives no layer to write, and a code-block of more bit-planes than
/// the decoder holds, which no HT block pnj2k reads can give again.
fn by_design(error: &Error) -> bool {
    matches!(
        error,
        Error::InvalidRequest("a transcode of a prefix that holds no quality layer whole")
            | Error::Unsupported("a code-block of more bit-planes than the decoder holds")
    )
}

/// Whether the codestream of `data`, or of its first codestream box, sets
/// bit 14 of Rsiz, which says it is HTJ2K (T.814 A.2). SIZ follows SOC
/// (T.800 A.5.1) and Rsiz is its first field, read where it lies whatever
/// SIZ's length says: a parse warns of a wrong length and reads on, where
/// a walk of the main header by its segments' lengths would lose its way.
fn rsiz_says_ht(data: &[u8]) -> bool {
    let be32 = |at: usize| -> Option<usize> {
        let b = data.get(at..at + 4)?;
        Some(u32::from_be_bytes(b.try_into().ok()?) as usize)
    };
    let be16 = |at: usize| -> Option<u16> {
        let b = data.get(at..at + 2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    };
    // A JP2 file's boxes, to its codestream box.
    let mut start = 0;
    if data.get(4..8) == Some(b"jP  ") {
        let mut at = 0;
        loop {
            let (Some(len), Some(kind)) = (be32(at), data.get(at + 4..at + 8)) else {
                return false;
            };
            let (header, len) = match len {
                0 => (8, data.len() - at),
                1 => match (be32(at + 8), be32(at + 12)) {
                    (Some(high), Some(low)) => (16, (high << 32 | low).max(16)),
                    _ => return false,
                },
                len => (8, len.max(8)),
            };
            if kind == b"jp2c" {
                start = at + header;
                break;
            }
            at = at.saturating_add(len);
        }
    }
    // SOC, SIZ's marker and length, then Rsiz.
    be16(start) == Some(0xFF4F)
        && be16(start + 2) == Some(0xFF51)
        && be16(start + 6).is_some_and(|rsiz| rsiz & 0x4000 != 0)
}

/// Whether `cs`, parsed from `data`, is HTJ2K already, which a transcode
/// passes through: a JPH file, or a codestream of which a tile-component
/// codes HT code-blocks and that declares itself HTJ2K by Rsiz's bit 14,
/// or of which the parse warns that it does not declare itself so, by
/// that bit and a CAP marker segment both. A tile-part header or a COC may
/// give a tile-component HT code-blocks where the main header's COD gives
/// Part 1 ones, and Part 1 ones where it gives HT.
fn is_htj2k(cs: &Codestream, data: &[u8]) -> bool {
    let declared = rsiz_says_ht(data) || may_hold(cs.warnings(), &Warning::HtNotDeclared);
    let info = cs.info();
    let ht = (0..info.tiles).any(|t| {
        (0..info.components).any(|c| cs.code_block_style(t, c).is_some_and(|s| s & 0x40 != 0))
    });
    cs.jp2_header().is_some_and(|h| h.jph) || declared && ht
}

/// What a cell decodes: the planes a decode gives, JP2 channels where the
/// input is a JP2 file, or the codestream's components alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Of {
    Planes,
    Components,
}

/// Every plane of `layers` layers (all of them where `None`) at `reduce`,
/// unrounded.
fn decode(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    reduce: u8,
    layers: Option<u16>,
    of: Of,
) -> Result<Planes, Error> {
    let mut req = DecodeRequest::new().reduce(reduce).float_planes(true);
    if let Some(layers) = layers {
        req = req.layers(layers);
    }
    if of == Of::Components {
        req = req.components(..);
    }
    decoder.decode_planes(cs, data, &req)
}

/// The pixels of `layers` layers (all of them where `None`) at full
/// resolution, in the format the decode chooses, the 9/7 wavelet in
/// floating point.
///
/// Not in fixed point, the default for components of up to 8 bits: the
/// decoder judges where fixed point holds from the data a decode holds,
/// the bit-planes code-blocks reach and their bytes
/// ([`DecodeRequest::fixed_point`]), which a transcode changes by coding
/// every block again and a damaged input's incomplete reach changes too,
/// so that an output whose planes are the input's, bit for bit, may be
/// judged otherwise and decode into pixels a code value apart. That is
/// the decoder's policy, not the transcode's; in floating point the
/// pixels follow from the samples alone.
fn pixels(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    layers: Option<u16>,
) -> Result<Image, Error> {
    let mut req = DecodeRequest::new().fixed_point(false);
    if let Some(layers) = layers {
        req = req.layers(layers);
    }
    decoder.decode(cs, data, &req)
}

/// Where two decodes first differ, or `None` where they give the same
/// planes and samples, bit for bit.
fn differ(a: &Planes, b: &Planes) -> Option<String> {
    if a.planes().len() != b.planes().len() {
        return Some(format!(
            "{} planes against {}",
            a.planes().len(),
            b.planes().len()
        ));
    }
    for (c, (x, y)) in a.planes().iter().zip(b.planes()).enumerate() {
        let shape = |p: &pnj2k::decode::Plane| (p.width(), p.height(), p.precision(), p.signed());
        if shape(x) != shape(y) {
            return Some(format!(
                "plane {c} of {:?} against {:?}",
                shape(x),
                shape(y)
            ));
        }
        let same = match (x.samples(), y.samples()) {
            (Samples::F32(a), Samples::F32(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Samples::F64(a), Samples::F64(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Samples::I32(a), Samples::I32(b)) => a == b,
            (Samples::I64(a), Samples::I64(b)) => a == b,
            _ => false,
        };
        if !same {
            return Some(format!("plane {c}'s samples"));
        }
    }
    None
}

/// The layer counts of [`Layers::Exact`] compared below its last, `count`
/// of them at most: the first half and the last half where there are more.
fn exact_counts(layers: u16, most: usize) -> Vec<u16> {
    let below: Vec<u16> = (1..layers).collect();
    if below.len() <= most {
        return below;
    }
    let half = most / 2;
    let mut counts = below[..half].to_vec();
    counts.extend_from_slice(&below[below.len() - (most - half)..]);
    counts
}

/// Whether `inner` is `outer` with some of its items left out, in order.
fn subsequence(inner: &[Warning], outer: &[Warning]) -> bool {
    let mut rest = outer.iter();
    inner.iter().all(|w| rest.any(|o| o == w))
}

/// The most warnings a parse and a decode record, the first they meet
/// ([`Warning`]'s documentation).
pub(crate) const MOST_WARNINGS: usize = 256;

/// Whether `warnings` holds `w`, or may have dropped it: a list that is
/// full says nothing of what came after.
fn may_hold(warnings: &[Warning], w: &Warning) -> bool {
    warnings.contains(w) || warnings.len() == MOST_WARNINGS
}

/// A code-block's warning: its tile, and its place in the order a decode
/// gives one code-block's. `None` for any other warning.
fn block_warning(w: &Warning) -> Option<(u32, u8)> {
    Some(match *w {
        Warning::MarkerInCodeBlock { tile } => (tile, 0),
        Warning::TooManyPasses { tile } => (tile, 1),
        Warning::BadSegmentationSymbol { tile } => (tile, 2),
        Warning::BadTermination { tile } => (tile, 3),
        Warning::BadHtCodeBlock { tile } => (tile, 4),
        Warning::BackgroundPastMb { tile } => (tile, 5),
        _ => return None,
    })
}

/// `warnings` with each run of one tile's code-block warnings put in the
/// order a decode gives one code-block's, and where the run that ends the
/// list begins: the list's length where no such run ends it.
fn blocks_in_order(warnings: &[Warning]) -> (Vec<Warning>, usize) {
    let mut out = warnings.to_vec();
    let mut start = 0;
    let mut last = out.len();
    while start < out.len() {
        let Some((tile, _)) = block_warning(&out[start]) else {
            start += 1;
            continue;
        };
        let end = start
            + out[start..]
                .iter()
                .take_while(|w| block_warning(w).is_some_and(|(t, _)| t == tile))
                .count();
        out[start..end].sort_by_key(|w| block_warning(w).map(|(_, k)| k));
        if end == out.len() {
            last = start;
        }
        start = end;
    }
    (out, last)
}

/// Whether the report's warnings are a decode's (property 5): alike, but
/// that each tile's code-block warnings may come in another order, and
/// that where both lists are full, the run of one tile's code-block
/// warnings that ends them may hold others of that tile's.
pub(crate) fn warned_alike(report: &[Warning], decode: &[Warning]) -> bool {
    let (a, a_last) = blocks_in_order(report);
    let (b, b_last) = blocks_in_order(decode);
    if a == b {
        return true;
    }
    let full = a.len() == MOST_WARNINGS && b.len() == MOST_WARNINGS;
    let tile = |w: &[Warning], at: usize| w.get(at).and_then(block_warning).map(|(t, _)| t);
    full && a_last == b_last
        && a[..a_last] == b[..b_last]
        && tile(&a, a_last).is_some()
        && tile(&a, a_last) == tile(&b, b_last)
}

/// Holds `data` to what a lenient transcode of it owes a lenient decode
/// of it, and a strict transcode a strict decode (see the module's
/// documentation).
///
/// # Errors
///
/// The first promise broken.
pub(crate) fn check(data: &[u8], how: &How) -> Result<Checked, Failure> {
    let (checked, first) = lenient(data, how)?;
    let strict = strict(data, how, first.as_ref())?;
    Ok(match checked {
        Checked::Held {
            forms,
            limited,
            cells,
            repairs,
            ..
        } => Checked::Held {
            forms,
            limited,
            cells,
            repairs,
            strict,
        },
        not_asked @ Checked::NotAsked(_) => not_asked,
    })
}

/// A lenient transcode's form, bytes and report.
type Transcoded = (Layers, Vec<u8>, TranscodeReport);

/// The lenient arm of [`check`]: what it found, and the first form's
/// transcode for the strict arm.
#[expect(
    clippy::too_many_lines,
    reason = "one input's promises, in the order the module's documentation gives them"
)]
fn lenient(data: &[u8], how: &How) -> Result<(Checked, Option<Transcoded>), Failure> {
    let Ok(cs) = Codestream::parse(data, how.limits) else {
        return Ok((
            Checked::NotAsked("the lenient parse fails".to_owned()),
            None,
        ));
    };
    let mut decoder = Decoder::new();
    let full = match decode(&mut decoder, &cs, data, 0, None, Of::Planes) {
        Ok(full) => full,
        Err(error) => {
            let why = format!("the lenient decode fails: {error}");
            return Ok((Checked::NotAsked(why), None));
        }
    };
    // Where the list is full, an input may be a prefix, and is decoded at
    // the layers held, which are every layer where it is none.
    let truncated = may_hold(cs.warnings(), &Warning::Truncated);
    let crowded = full.warnings().len() == MOST_WARNINGS;
    let htj2k = is_htj2k(&cs, data);
    // The input's colour transform over other bit depths, which a
    // transcode carries rather than mends.
    let depth = |w: &Warning| matches!(w, Warning::ColourTransformDepth { .. });
    let depth_warned = full.warnings().iter().any(depth);
    // Background bits from 2^Mb a decode cuts, which a transcode carries
    // where cut they leave coefficients no HT set codes.
    let background = |w: &Warning| matches!(w, Warning::BackgroundPastMb { .. });
    let background_warned = full.warnings().iter().any(background);
    let levels = cs.max_reduce();
    // The input's lenient decodes, by discard, layers and what they give.
    let mut inputs: HashMap<(u8, Option<u16>, Of), Result<Planes, Error>> = HashMap::new();
    inputs.insert((0, None, Of::Planes), Ok(full.clone()));
    let mut input_pixels: Option<Result<Image, Error>> = None;
    let mut out_decoder = Decoder::new();
    let (mut forms, mut limited_forms, mut cells) = (0, 0, 0);
    let mut all_repairs = Repairs::NONE;
    // The first form's bytes and report, for the strict arm.
    let mut first: Option<Transcoded> = None;

    for &form in &how.forms {
        let f = Some(form);
        let params = TranscodeParams::new()
            .layers(form)
            .magnitude_bound(how.bound);
        let mut out = Vec::new();
        let report = match Transcoder::new(params).transcode_into(&cs, data, &mut out) {
            Ok(report) => report,
            Err(error) if by_design(&error) => {
                return Ok((
                    Checked::NotAsked(format!("refused by design: {error}")),
                    None,
                ));
            }
            Err(error) if limited(&error) => {
                limited_forms += 1;
                continue;
            }
            Err(error) => {
                let detail = format!("{error}");
                return Err(Failure::new(Kind::Refused(error), f, detail));
            }
        };
        if how.threads > 1 {
            let executor = ScopedThreads::new(how.threads);
            let mut spread = Vec::new();
            let again =
                Transcoder::new(params)
                    .on(&executor)
                    .transcode_into(&cs, data, &mut spread);
            match again {
                Ok(again) if again == report && spread == out => {}
                Err(error) if limited(&error) => {}
                again => {
                    let detail = format!(
                        "{} threads: {again:?} against {report:?}, the bytes {}",
                        how.threads,
                        if spread == out { "alike" } else { "other" }
                    );
                    return Err(Failure::new(Kind::Threads, f, detail));
                }
            }
        }
        forms += 1;
        let repairs = report.repairs;
        all_repairs |= repairs;

        // What the report says: the warnings of a decode at full
        // resolution of the layers transcoded, in its order but for each
        // tile's code-block warnings, which are every layer's where the
        // input holds them all and the layers held's where it is a prefix
        // that holds fewer, but every layer's of an input passed through;
        // the colour transform carried where the decode warns of it; and
        // the input passed through where it is HTJ2K.
        let passed = repairs.contains(Repairs::PASSED_THROUGH);
        let fewer = truncated || report.layers_held < cs.info().layers;
        let held = (fewer && !passed).then_some(report.layers_held);
        let of_held = match held {
            None => Some(full.warnings().to_vec()),
            Some(l) => decode(&mut decoder, &cs, data, 0, Some(l), Of::Planes)
                .ok()
                .map(|p| p.warnings().to_vec()),
        };
        let warnings = &report.warnings;
        let wrong = match &of_held {
            Some(decoded) => !warned_alike(warnings, decoded),
            // Where a decode of the layers held fails, among every
            // layer's, in their order but for each tile's code-block
            // warnings.
            None => !subsequence(
                &blocks_in_order(warnings).0,
                &blocks_in_order(full.warnings()).0,
            ),
        };
        if wrong {
            let detail = format!(
                "the report's warnings {warnings:?}, the decode's of {} {:?}",
                held.map_or("every layer".to_owned(), |l| format!("{l} layers")),
                of_held.as_deref().unwrap_or(full.warnings())
            );
            return Err(Failure::new(Kind::Report, f, detail));
        }
        let depth_carried = repairs.contains(Repairs::COLOUR_TRANSFORM_DEPTH);
        let background_carried = repairs.contains(Repairs::BACKGROUND_BITS);
        if passed != htj2k
            || !passed && !crowded && depth_carried != depth_warned
            || background_carried && !background_warned && !crowded
        {
            let detail = format!(
                "the report's repairs {repairs:?}, of an input {}HTJ2K whose decode warns {:?}",
                if htj2k { "" } else { "not " },
                full.warnings()
            );
            return Err(Failure::new(Kind::Report, f, detail));
        }

        // An input passed through is the output, which decodes as it does.
        if passed {
            if out != data {
                let detail = "an input passed through, and the output is other bytes";
                return Err(Failure::new(Kind::Conforms, f, detail));
            }
            let whole = full.reach().layers(0).unwrap_or(0);
            // A second COD marker, or bytes like one, may give a tile its
            // own layers.
            let own = data.windows(2).filter(|w| *w == [0xFF, 0x52]).count() > 1;
            let wrong = report.layers_held < whole || !own && report.layers_held > whole;
            if cs.warnings().contains(&Warning::Truncated) && wrong {
                let detail = format!(
                    "a prefix passed through that holds {whole} layers whole, and the \
                     report's {}",
                    report.layers_held
                );
                return Err(Failure::new(Kind::Report, f, detail));
            }
            if first.is_none() {
                first = Some((form, out, report));
            }
            continue;
        }

        // The output conforms where nothing was carried, or JP2 boxes alone
        // were left out: it parses and decodes strictly with no warning.
        // Where a flaw was carried, it decodes leniently with that flaw's
        // warnings alone, and a strict decode refuses it with one of them.
        let flaw = depth_carried || background_carried;
        let allowed =
            |w: &Warning| depth_carried && depth(w) || background_carried && background(w);
        let mode = if flaw { Mode::Lenient } else { Mode::Strict };
        let ht = match Codestream::parse(
            &out,
            pnj2k::ParseOptions::new().mode(mode).limits(how.limits),
        ) {
            Ok(ht) => ht,
            Err(error) => {
                let detail = format!("the output does not parse in {mode:?} mode: {error}");
                return Err(Failure::new(Kind::Conforms, f, detail));
            }
        };
        if let Some(w) = ht.warnings().iter().find(|w| !allowed(w)) {
            let detail = format!("the output parses with the warning {w:?}");
            return Err(Failure::new(Kind::Conforms, f, detail));
        }
        if flaw {
            let strict = Codestream::parse(
                &out,
                pnj2k::ParseOptions::new()
                    .mode(Mode::Strict)
                    .limits(how.limits),
            );
            let refusal =
                strict.and_then(|s| decode(&mut out_decoder, &s, &out, 0, None, Of::Planes));
            let refused = matches!(&refusal, Err(Error::Strict(w)) if allowed(w));
            if !refused && !matches!(&refusal, Err(e) if limited(e)) {
                let detail = format!(
                    "a carried flaw ({repairs:?}), and a strict decode gives {:?}",
                    refusal.map(|p| p.warnings().to_vec())
                );
                return Err(Failure::new(Kind::Conforms, f, detail));
            }
        }

        // The cells compared: the output's layers, and the input's they
        // decode as. A whole input's every layer is all of them; a prefix's
        // the layers it held whole. Where JP2 boxes were left out, the
        // codestream's components, which they do not touch.
        let boxes_left_out = repairs.contains(Repairs::BOXES_LEFT_OUT);
        let of = if boxes_left_out {
            Of::Components
        } else {
            Of::Planes
        };
        let input_all = truncated.then_some(report.layers_held);
        let mut pairs: Vec<(Option<u16>, Option<u16>)> = vec![(None, input_all)];
        if form == Layers::Exact && report.code_blocks_inexact == 0 {
            for l in exact_counts(report.layers, how.most_layers) {
                pairs.push((Some(l), Some(l)));
            }
        }
        if report.passes_dropped != 0 {
            pairs.clear();
        }
        for reduce in 0..=levels {
            for &(at_out, at_in) in &pairs {
                let input = inputs
                    .entry((reduce, at_in, of))
                    .or_insert_with(|| decode(&mut decoder, &cs, data, reduce, at_in, of));
                let Ok(input) = input else {
                    continue;
                };
                let output = decode(&mut out_decoder, &ht, &out, reduce, at_out, of);
                let where_ = format!("reduce {reduce}, layers {at_out:?} against {at_in:?}");
                let output = match output {
                    Ok(output) => output,
                    // The output takes what the input takes to decode, but
                    // for the working memory of its code-blocks.
                    Err(error) if limited(&error) => continue,
                    Err(error) => {
                        let kind = if matches!(error, Error::Strict(_)) {
                            Kind::Conforms
                        } else {
                            Kind::Decodes
                        };
                        let detail = format!("{where_}: the output does not decode: {error}");
                        return Err(Failure::new(kind, f, detail));
                    }
                };
                cells += 1;
                if let Some(how_) = differ(&output, input) {
                    let detail = format!("{where_}: {how_}");
                    return Err(Failure::new(Kind::Decodes, f, detail));
                }
                if let Some(w) = output.warnings().iter().find(|w| !allowed(w)) {
                    let detail = format!("{where_}: the output's decode warns {w:?}");
                    return Err(Failure::new(Kind::Conforms, f, detail));
                }
                // The output holds whole, at this discard, every layer the
                // input's decode held whole there that it keeps: its one
                // layer, of [`Layers::One`], where the input held every
                // layer transcoded.
                if at_out.is_none() {
                    let held = input.reach().layers(reduce).unwrap_or(0);
                    let want = if form == Layers::One {
                        u16::from(held >= report.layers_held)
                    } else {
                        held.min(report.layers)
                    };
                    let reach = output.reach();
                    if reach.layers(reduce).unwrap_or(0) < want {
                        let detail = format!(
                            "{where_}: the output's decode holds {:?} layers whole, the \
                             input's {held}",
                            reach.layers(reduce)
                        );
                        return Err(Failure::new(Kind::Decodes, f, detail));
                    }
                }
            }
        }

        // Every layer into pixels at full resolution, where the boxes that
        // say how are the input's.
        if how.pixels && !boxes_left_out && report.passes_dropped == 0 {
            let input =
                input_pixels.get_or_insert_with(|| pixels(&mut decoder, &cs, data, input_all));
            if let Ok(input) = input {
                match pixels(&mut out_decoder, &ht, &out, None) {
                    Ok(output) if output.pixels() == input.pixels() => cells += 1,
                    Err(error) if limited(&error) => {}
                    output => {
                        let detail = match output {
                            Ok(output) => format!(
                                "{} by {} {:?} against {} by {} {:?}",
                                output.width(),
                                output.height(),
                                output.format(),
                                input.width(),
                                input.height(),
                                input.format()
                            ),
                            Err(error) => format!("the output does not decode: {error}"),
                        };
                        return Err(Failure::new(Kind::Pixels, f, detail));
                    }
                }
            }
        }
        if first.is_none() {
            first = Some((form, out, report));
        }
    }
    let held = Checked::Held {
        forms,
        limited: limited_forms,
        cells,
        repairs: all_repairs,
        strict: false,
    };
    Ok((held, first))
}

/// The strict arm of [`check`]: a codestream parsed strictly transcodes
/// where a strict decode succeeds, to what it transcodes to parsed
/// leniently (`first`), and is refused where one fails. Whether it parsed
/// strictly.
fn strict(data: &[u8], how: &How, first: Option<&Transcoded>) -> Result<bool, Failure> {
    let Ok(strict) = Codestream::parse(
        data,
        pnj2k::ParseOptions::new()
            .mode(Mode::Strict)
            .limits(how.limits),
    ) else {
        return Ok(false);
    };
    let decoded = decode(&mut Decoder::new(), &strict, data, 0, None, Of::Planes);
    for &form in &how.forms {
        let f = Some(form);
        let params = TranscodeParams::new()
            .layers(form)
            .magnitude_bound(how.bound);
        let mut out = Vec::new();
        let transcoded = Transcoder::new(params).transcode_into(&strict, data, &mut out);
        match (&decoded, transcoded) {
            (Err(e), _) if limited(e) => {}
            (_, Err(e)) if limited(&e) || by_design(&e) => {}
            (Ok(_), Ok(report)) => {
                if let Some((first, bytes, lenient)) = first
                    && *first == form
                    && (*bytes != out || *lenient != report)
                {
                    let detail =
                        "a strict transcode wrote other bytes or another report than a lenient one";
                    return Err(Failure::new(Kind::Strict, f, detail));
                }
            }
            // A JP2 header a JPH file cannot hold, which the lenient
            // transcode left out: a strict transcode drops no data.
            (Ok(_), Err(Error::Unsupported(m)))
                if m.contains("a JPH file cannot hold")
                    && first.is_some_and(|(_, _, lenient)| {
                        lenient.repairs.contains(Repairs::BOXES_LEFT_OUT)
                    }) => {}
            (Ok(_), Err(error)) => {
                let detail = format!("{error}");
                return Err(Failure::new(Kind::StrictRefused(error), f, detail));
            }
            (Err(e), Ok(_)) => {
                let detail = format!("a strict transcode wrote what a strict decode refuses: {e}");
                return Err(Failure::new(Kind::Strict, f, detail));
            }
            (Err(_), Err(_)) => {}
        }
    }
    Ok(true)
}
