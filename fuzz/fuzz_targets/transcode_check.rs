//! A lenient transcode never fails where a lenient decode succeeds, and
//! its output decodes as the input does.
//!
//! [`check`] holds a Part 1 codestream or JP2 file to what a transcode of
//! it owes a lenient decode of it (see `crates/pnj2k/src/transcode.md`):
//!
//! 1. Parsed leniently, it transcodes, in every form and on one thread and
//!    several, wherever a lenient decode of it succeeds. Only a limit and a
//!    cancellation may stop it; an input whose lenient parse or decode
//!    fails asks nothing, and nor does an HTJ2K codestream (one with a CAP
//!    marker segment, or HT code-blocks) or a JPH file, which are not
//!    Part 1.
//! 2. At every discard of levels the input decodes at, and every quality
//!    layer the transcode keeps, the output decodes to the samples a
//!    lenient decode of the input gives there, bit for bit in floating
//!    point; and its decode of every layer holds whole each layer the
//!    input's held whole there (its reach), where the output keeps it.
//! 3. Where nothing was carried, the output parses and decodes strictly
//!    with no warning.
//! 4. Where a colour transform over components of other bit depths was
//!    carried ([`Warning::ColourTransformDepth`], the one flaw with no
//!    repair that keeps the samples), the output decodes leniently with
//!    that warning alone, and a strict decode refuses it with that warning.
//! 5. The report's warnings are the lenient decode's, in its order, and it
//!    says a flaw was carried where the decode warns of one (behind
//!    [`said`], which reads what the report gives).
//! 6. Parsed strictly, the input transcodes where a strict decode succeeds
//!    and is refused where one fails, and transcodes to the bytes and the
//!    report it transcodes to parsed leniently.
//!
//! It gives what it found as a value, so that a test can list every input
//! that fails with its reason; the fuzz target panics on any failure.

use std::collections::HashMap;
use std::fmt;

use pnj2k::decode::{Planes, Samples, ScopedThreads};
use pnj2k::transcode::{Layers, TranscodeParams, TranscodeReport, Transcoder};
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
}

impl Default for How {
    fn default() -> Self {
        Self {
            forms: FORMS.to_vec(),
            threads: 3,
            bound: None,
            limits: Limits::default(),
            most_layers: usize::MAX,
        }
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
        /// Whether a flaw was carried.
        carried: bool,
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
    /// The output does not conform where nothing was carried, or a carried
    /// flaw is not as it should be (3, 4).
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

/// What a transcode's report says beyond its counts: the lenient decode's
/// warnings and whether a flaw was carried, where it gives them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) warnings: Option<Vec<Warning>>,
    pub(crate) carried: Option<bool>,
}

// The report's warnings and what it repaired or carried come with the
// never-fail transcoder (`TranscodeReport::warnings` and `repairs`). Until
// `TranscodeReport` has them, `said` gives nothing and the check infers
// what was carried from the decode's warnings; once it has them, turn
// `any()` into `all()` in both attributes below.
#[cfg(any())]
pub(crate) fn said(report: &TranscodeReport) -> Said {
    Said {
        warnings: Some(report.warnings.clone()),
        carried: Some(report.repairs.carried()),
    }
}

#[cfg(not(any()))]
pub(crate) fn said(report: &TranscodeReport) -> Said {
    let _ = report;
    Said::default()
}

/// Whether `error` is a limit's, the system's or a cancellation's, which a
/// transcode may meet where a decode does not.
fn limited(error: &Error) -> bool {
    matches!(
        error,
        Error::LimitExceeded { .. } | Error::OutOfMemory | Error::Cancelled
    )
}

/// Whether `error` refuses an input that is not Part 1.
fn not_part_1(error: &Error) -> bool {
    matches!(error, Error::Unsupported(m) if *m == "an HTJ2K codestream" || m.starts_with("a JPH file"))
}

/// Whether the codestream of `data`, or of its first codestream box, has a
/// CAP marker segment in its main header, as an HTJ2K codestream does
/// (T.814 A.2, A.3): capabilities of a part beyond Part 1, which a Part 1
/// transcoder does not take.
fn has_cap(data: &[u8]) -> bool {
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
    // The main header's marker segments, from SIZ to the first SOT.
    if be16(start) != Some(0xFF4F) {
        return false;
    }
    let mut at = start + 2;
    while let (Some(marker), Some(len)) = (be16(at), be16(at + 2)) {
        match marker {
            0xFF50 => return true,
            0xFF90 | 0xFFD9 => return false,
            m if m >> 8 != 0xFF || len < 2 => return false,
            _ => at += 2 + usize::from(len),
        }
    }
    false
}

/// Every component of `layers` layers (all of them where `None`) at
/// `reduce`, unrounded.
fn decode(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    reduce: u8,
    layers: Option<u16>,
) -> Result<Planes, Error> {
    let mut req = DecodeRequest::new().reduce(reduce).float_planes(true);
    if let Some(layers) = layers {
        req = req.layers(layers);
    }
    decoder.decode_planes(cs, data, &req)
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
            carried,
            ..
        } => Checked::Held {
            forms,
            limited,
            cells,
            carried,
            strict,
        },
        not_asked @ Checked::NotAsked(_) => not_asked,
    })
}

/// A lenient transcode's form, bytes and report.
type Transcoded = (Layers, Vec<u8>, TranscodeReport);

/// The lenient arm of [`check`]: what it found, and the first form's
/// transcode for the strict arm.
fn lenient(data: &[u8], how: &How) -> Result<(Checked, Option<Transcoded>), Failure> {
    let Ok(cs) = Codestream::parse_with_limits(data, Mode::Lenient, how.limits) else {
        return Ok((
            Checked::NotAsked("the lenient parse fails".to_owned()),
            None,
        ));
    };
    let mut decoder = Decoder::new();
    let full = match decode(&mut decoder, &cs, data, 0, None) {
        Ok(full) => full,
        Err(error) => {
            let why = format!("the lenient decode fails: {error}");
            return Ok((Checked::NotAsked(why), None));
        }
    };
    if has_cap(data) {
        let why = "not Part 1: a CAP marker segment".to_owned();
        return Ok((Checked::NotAsked(why), None));
    }
    let truncated = cs.warnings().contains(&Warning::Truncated);
    // The flaw a transcode carries rather than mends.
    let depth = |w: &Warning| matches!(w, Warning::ColourTransformDepth { .. });
    let carried = full.warnings().iter().any(depth);
    let levels = cs.min_levels();
    // The input's lenient decodes, by discard and layers.
    let mut inputs: HashMap<(u8, Option<u16>), Result<Planes, Error>> = HashMap::new();
    inputs.insert((0, None), Ok(full.clone()));
    let mut out_decoder = Decoder::new();
    let (mut forms, mut limited_forms, mut cells) = (0, 0, 0);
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
            Err(error) if not_part_1(&error) => {
                return Ok((Checked::NotAsked(format!("not Part 1: {error}")), None));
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

        // What the report says: the decode's warnings, in its order, those
        // of a decode of the layers transcoded among them, and what was
        // carried.
        let said = said(&report);
        if let Some(warnings) = &said.warnings {
            let held =
                (truncated || report.layers_held < cs.info().layers).then_some(report.layers_held);
            let of_held = match held {
                None => Some(full.warnings().to_vec()),
                Some(l) => decode(&mut decoder, &cs, data, 0, Some(l))
                    .ok()
                    .map(|p| p.warnings().to_vec()),
            };
            let short = of_held.is_some_and(|h| h.iter().any(|w| !warnings.contains(w)));
            if short || !subsequence(warnings, full.warnings()) {
                let detail = format!(
                    "the report's warnings {warnings:?}, the decode's {:?}",
                    full.warnings()
                );
                return Err(Failure::new(Kind::Report, f, detail));
            }
        }
        if let Some(said_carried) = said.carried
            && said_carried != carried
        {
            let detail = format!(
                "the report says carried {said_carried}, the decode warns {:?}",
                full.warnings()
            );
            return Err(Failure::new(Kind::Report, f, detail));
        }

        // The output conforms where nothing was carried: it parses and
        // decodes strictly with no warning. Where a flaw was carried, a
        // strict decode refuses it with that warning.
        let mode = if carried { Mode::Lenient } else { Mode::Strict };
        let ht = match Codestream::parse_with_limits(&out, mode, how.limits) {
            Ok(ht) => ht,
            Err(error) => {
                let detail = format!("the output does not parse in {mode:?} mode: {error}");
                return Err(Failure::new(Kind::Conforms, f, detail));
            }
        };
        if !ht.warnings().is_empty() {
            let detail = format!("the output parses with warnings {:?}", ht.warnings());
            return Err(Failure::new(Kind::Conforms, f, detail));
        }
        if carried {
            let strict = Codestream::parse_with_limits(&out, Mode::Strict, how.limits);
            let refusal = strict.and_then(|s| decode(&mut out_decoder, &s, &out, 0, None));
            let refused_depth = matches!(&refusal, Err(Error::Strict(w)) if depth(w));
            if !refused_depth && !matches!(&refusal, Err(e) if limited(e)) {
                let detail = format!(
                    "a carried colour transform, and a strict decode gives {:?}",
                    refusal.map(|p| p.warnings().to_vec())
                );
                return Err(Failure::new(Kind::Conforms, f, detail));
            }
        }

        // The cells compared: the output's layers, and the input's they
        // decode as. A whole input's every layer is all of them; a prefix's
        // the layers it held whole.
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
                    .entry((reduce, at_in))
                    .or_insert_with(|| decode(&mut decoder, &cs, data, reduce, at_in));
                let Ok(input) = input else {
                    continue;
                };
                let output = decode(&mut out_decoder, &ht, &out, reduce, at_out);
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
                let stray = output.warnings().iter().find(|w| !depth(w));
                if let Some(w) = stray {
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
        if first.is_none() {
            first = Some((form, out, report));
        }
    }
    let held = Checked::Held {
        forms,
        limited: limited_forms,
        cells,
        carried,
        strict: false,
    };
    Ok((held, first))
}

/// The strict arm of [`check`]: a codestream parsed strictly transcodes
/// where a strict decode succeeds, to what it transcodes to parsed
/// leniently (`first`), and is refused where one fails. Whether it parsed
/// strictly.
fn strict(data: &[u8], how: &How, first: Option<&Transcoded>) -> Result<bool, Failure> {
    let Ok(strict) = Codestream::parse_with_limits(data, Mode::Strict, how.limits) else {
        return Ok(false);
    };
    if has_cap(data) {
        return Ok(true);
    }
    let decoded = decode(&mut Decoder::new(), &strict, data, 0, None);
    for &form in &how.forms {
        let f = Some(form);
        let params = TranscodeParams::new()
            .layers(form)
            .magnitude_bound(how.bound);
        let mut out = Vec::new();
        let transcoded = Transcoder::new(params).transcode_into(&strict, data, &mut out);
        match (&decoded, transcoded) {
            (Err(e), _) if limited(e) => {}
            (_, Err(e)) if limited(&e) || not_part_1(&e) => {}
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
