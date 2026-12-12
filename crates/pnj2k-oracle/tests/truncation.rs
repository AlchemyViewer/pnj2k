//! Tests truncated and damaged textures from `PNJ2K_CORPUS`.
//! Every prefix after the main header must decode. Reported reach must
//! not fall as data grows, and recovery must match or exceed the resilience
//! reference. Extending a codestream must decode each prefix like a fresh
//! parse, in floating point and in the arithmetic the data decides.
//! Damage accepted in lenient mode must not fail decoding.
//!
//! These decode in floating point, which a reference is nearest to. One
//! test holds 16-bit fixed point, a decode's default, to floating point on
//! every prefix, and on the first bytes of a texture at many more lengths.

mod common;

use std::fs;

use common::{Sample, corpus, decode, decode_with_reach, mse, parallel};
use pnj2k::decode::Samples;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};
use pnj2k_oracle::Pixels;

/// Prefix lengths a texture is cut at, from the end of its main header,
/// the SOT marker that ends it included, to its whole length.
const PREFIXES: usize = 20;

/// Where the first SOT marker starts: the end of the main header.
fn main_header_end(data: &[u8]) -> usize {
    let mut pos = 2;
    while pos + 4 <= data.len() {
        let code = u16::from_be_bytes([data[pos], data[pos + 1]]);
        if code == 0xFF90 {
            return pos;
        }
        if (0xFF30..=0xFF3F).contains(&code) {
            pos += 2;
            continue;
        }
        pos += 2 + usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
    }
    data.len()
}

fn prefix_lengths(data: &[u8]) -> Vec<usize> {
    let start = (main_header_end(data) + 2).min(data.len());
    let span = data.len() - start;
    (0..=PREFIXES)
        .map(|k| start + span * k / PREFIXES)
        .collect()
}

/// The texture's whole decodes, one a discard.
fn whole(decoder: &mut Decoder, s: &Sample, data: &[u8]) -> Vec<Pixels> {
    (0..=s.levels.min(5))
        .map(|reduce| decode(decoder, data, reduce).unwrap_or_else(|e| panic!("{}: {e}", s.name)))
        .collect()
}

#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn every_prefix_decodes_and_reach_never_falls() {
    let samples = corpus();
    let results = parallel(&samples, |s| {
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let full = whole(&mut decoder, s, &data);
        let mut failures = Vec::new();
        for (reduce, reference) in full.iter().enumerate() {
            let mut last: Option<(usize, u16)> = None;
            for len in prefix_lengths(&data) {
                let (cut, reach) = match decode_with_reach(&mut decoder, &data[..len], reduce as u8)
                {
                    Ok(p) => p,
                    Err(e) => {
                        failures.push(format!("{} cut at {len}, discard {reduce}: {e}", s.name));
                        continue;
                    }
                };
                let layers = reach.layers(reduce as u8).unwrap_or(0);
                if let Some((prev_len, prev)) = last
                    && layers < prev
                {
                    failures.push(format!(
                        "{} at discard {reduce}: {prev} layers at {prev_len} bytes, {layers} at {len}",
                        s.name
                    ));
                }
                last = Some((len, layers));
                if len == data.len() && cut != *reference {
                    failures.push(format!(
                        "{} at discard {reduce}: the whole file differs from itself",
                        s.name
                    ));
                }
            }
        }
        failures
    });
    let failures: Vec<String> = results.into_iter().flatten().collect();
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The bytes after a texture's main header that [`first_lengths`] cuts at
/// every [`STEP`] of: a viewer's first fetches end among them.
const FIRST: usize = 4096;
const STEP: usize = 32;

/// The lengths of [`prefix_lengths`] and one every [`STEP`] bytes over the
/// [`FIRST`] after the main header.
fn first_lengths(data: &[u8]) -> Vec<usize> {
    let start = (main_header_end(data) + 2).min(data.len());
    let mut lengths = prefix_lengths(data);
    lengths.extend((start..data.len().min(start + FIRST)).step_by(STEP));
    lengths.sort_unstable();
    lengths.dedup();
    lengths
}

/// How far apart two decodes' samples lie.
#[derive(Default)]
struct Apart {
    /// The greatest difference between two samples.
    most: u64,
    /// The samples further apart than is allowed.
    over: usize,
}

impl Apart {
    fn add(&mut self, a: i64, b: i64, allowed: u64) {
        let d = a.abs_diff(b);
        self.most = self.most.max(d);
        self.over += usize::from(d > allowed);
    }
}

/// How far apart `data` decodes in 16-bit fixed point, which a request
/// leaves it in, and in floating point: as pixels, the form a viewer
/// takes, or as planes where there are more components than a pixel has.
fn fixed_and_floating(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    reduce: u8,
    allowed: u64,
) -> Result<Apart, pnj2k::Error> {
    let fixed = DecodeRequest::new().reduce(reduce);
    let floating = DecodeRequest::new().reduce(reduce).fixed_point(false);
    let mut apart = Apart::default();
    match decoder.decode(cs, data, &fixed) {
        Ok(a) => {
            let b = decoder.decode(cs, data, &floating)?;
            // Pixels of another width, or of other lengths, would compare
            // nothing, or less than they hold, and report the two alike.
            if let (Some(a), Some(b)) = (a.as_u8(), b.as_u8()) {
                assert_eq!(a.len(), b.len(), "fixed and floating point pixels");
                for (&a, &b) in a.iter().zip(b) {
                    apart.add(i64::from(a), i64::from(b), allowed);
                }
            } else if let (Some(a), Some(b)) = (a.as_u16(), b.as_u16()) {
                assert_eq!(a.len(), b.len(), "fixed and floating point pixels");
                for (&a, &b) in a.iter().zip(b) {
                    apart.add(i64::from(a), i64::from(b), allowed);
                }
            } else {
                panic!("fixed and floating point pixels of 8 and 16 bits, or of neither");
            }
        }
        Err(pnj2k::Error::InvalidRequest(_)) => {
            let a = decoder.decode_planes(cs, data, &fixed)?;
            let b = decoder.decode_planes(cs, data, &floating)?;
            assert_eq!(a.planes().len(), b.planes().len(), "planes decoded");
            for (a, b) in a.planes().iter().zip(b.planes()) {
                assert_eq!(
                    (a.width(), a.height()),
                    (b.width(), b.height()),
                    "a plane's size"
                );
                for y in 0..a.height() {
                    for x in 0..a.width() {
                        apart.add(a.get(x, y), b.get(x, y), allowed);
                    }
                }
            }
        }
        Err(e) => return Err(e),
    }
    Ok(apart)
}

/// How far past either end of a component's range of 8 bits, the corpus's,
/// 16-bit fixed point holds a flat area, in code values. A decode in
/// floating point that reaches further may saturate in fixed point
/// (docs/behaviour.md).
const REACH: f64 = 210.0;

/// How far past its component's range the furthest sample of a decode in
/// floating point lies, in code values.
fn past_the_range(decoder: &mut Decoder, cs: &Codestream, data: &[u8], reduce: u8) -> f64 {
    let req = DecodeRequest::new().reduce(reduce).float_planes(true);
    let Ok(planes) = decoder.decode_planes(cs, data, &req) else {
        return f64::NAN;
    };
    let furthest = planes.planes().iter().map(|p| {
        let span = f64::from(p.precision()).exp2();
        let low = if p.signed() { -span / 2.0 } else { 0.0 };
        let past = |s: f64| (low - s).max(s - (low + span - 1.0));
        match p.samples() {
            Samples::F32(v) => v.iter().map(|&s| past(f64::from(s))).fold(0.0, f64::max),
            Samples::F64(v) => v.iter().map(|&s| past(s)).fold(0.0, f64::max),
            _ => 0.0,
        }
    });
    furthest.fold(0.0, f64::max)
}

/// Each prefix decoded in 16-bit fixed point, a decode's default for
/// components of up to 8 bits, and in floating point, which the other
/// tests of this file decode in. They must agree as decodes of whole files
/// do: within 2 code values for irreversible textures, bit for bit for
/// reversible ones, which no request decodes in either.
///
/// What a prefix decodes to may lie far outside a component's range, as no
/// whole file's does, and fixed point holds less of that than floating
/// point. A flat area further than 338 code values from the middle of 8
/// bits, 210 past either end, once came back from the other end of the
/// range: in one texture of 532, cut within its first kilobyte. So besides
/// the lengths of [`prefix_lengths`], which reach that kilobyte once, a
/// texture is cut every [`STEP`] bytes of its first [`FIRST`].
///
/// Fixed point saturates there now, and what saturated is not what
/// floating point computes: the samples beside a wide area that far out
/// may lie further than 2 from floating point's (docs/behaviour.md). So a
/// decode whose floating point samples reach further than [`REACH`] past
/// the range may differ by more: the test lists those apart and passes
/// them. A decode that differs and stays within that reach fails, and says
/// how far past the range its floating point samples reach.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn every_prefix_decodes_alike_in_fixed_and_floating_point() {
    let samples = corpus();
    let results = parallel(&samples, |s| {
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let allowed = if s.reversible { 0 } else { 2 };
        let mut failures = Vec::new();
        let mut saturated = Vec::new();
        let mut decodes = 0usize;
        for len in first_lengths(&data) {
            let prefix = &data[..len];
            let cs = match Codestream::parse(prefix, Mode::Lenient) {
                Ok(cs) => cs,
                Err(e) => {
                    failures.push(format!("{} cut at {len}: {e}", s.name));
                    continue;
                }
            };
            for reduce in 0..=s.levels.min(5) {
                decodes += 1;
                match fixed_and_floating(&mut decoder, &cs, prefix, reduce, allowed) {
                    Ok(apart) if apart.over == 0 => {}
                    Ok(apart) => {
                        let past = past_the_range(&mut decoder, &cs, prefix, reduce);
                        let line = format!(
                            "{} at {len} bytes, discard {reduce}: fixed and floating point are {} \
                             apart, {} samples over {allowed}; floating point reaches {past:.0} \
                             past the range",
                            s.name, apart.most, apart.over,
                        );
                        if past > REACH {
                            saturated.push(line);
                        } else {
                            failures.push(line);
                        }
                    }
                    Err(e) => {
                        failures.push(format!("{} cut at {len}, discard {reduce}: {e}", s.name));
                    }
                }
            }
        }
        (failures, saturated, decodes)
    });
    let decodes: usize = results.iter().map(|r| r.2).sum();
    eprintln!("{decodes} prefixes decoded in fixed and in floating point");
    let saturated: Vec<&String> = results.iter().flat_map(|r| &r.1).collect();
    if !saturated.is_empty() {
        eprintln!(
            "{} beyond fixed point's reach, which may differ:",
            saturated.len()
        );
        for line in saturated {
            eprintln!("  {line}");
        }
    }
    let failures: Vec<String> = results.into_iter().flat_map(|r| r.0).collect();
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Each prefix decoded by pnj2k and by the resilience reference. They must
/// agree as their decodes of whole files do: bit for bit for reversible
/// textures, within 2 code values for irreversible ones. A decoder that
/// recovered more of a prefix than the other would differ by more.
///
/// The test also counts where adding bytes lowers the quality (against
/// each decoder's decode of the whole file). That happens to any decoder
/// that uses every whole packet: a component's packet can land before the
/// others its colour transform joins it with, and a subband's coefficients
/// before the rest of their level's, and neither inverse transform is a
/// least-squares fit to part of its input.
#[test]
#[ignore = "needs a corpus sample and the resilience reference: set PNJ2K_CORPUS and PNJ2K_REF_DECODE"]
fn every_prefix_decodes_as_the_reference_decodes_it() {
    use pnj2k_oracle::Decoder as _;
    use pnj2k_oracle::command::Command;

    assert!(
        std::env::var_os("PNJ2K_REF_DECODE").is_some(),
        "set PNJ2K_REF_DECODE to the resilience reference's command line"
    );
    let samples = corpus();
    let results = parallel(&samples, |s| {
        let mut reference = Command::from_env("PNJ2K_REF_DECODE").unwrap().unwrap();
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let full = whole(&mut decoder, s, &data);
        let allowed = if s.reversible { 0 } else { 2 };
        let mut failures = Vec::new();
        let mut counts = [0usize; 4];
        for (reduce, ours_full) in full.iter().enumerate() {
            let theirs_full = reference.decode(&data, reduce as u8).unwrap();
            let mut last: Option<(f64, f64)> = None;
            for len in prefix_lengths(&data) {
                let ours = decode(&mut decoder, &data[..len], reduce as u8).unwrap();
                let Ok(theirs) = reference.decode(&data[..len], reduce as u8) else {
                    counts[1] += 1;
                    last = None;
                    continue;
                };
                counts[0] += 1;
                match ours.difference(&theirs) {
                    Some(d) if d.max <= allowed => {}
                    Some(d) => failures.push(format!(
                        "{} at {len} bytes, discard {reduce}: differs from the reference by {}",
                        s.name, d.max
                    )),
                    None => failures.push(format!(
                        "{} at {len} bytes, discard {reduce}: shapes differ",
                        s.name
                    )),
                }
                let (ours, theirs) = (mse(&ours, ours_full), mse(&theirs, &theirs_full));
                if let Some((prev_ours, prev_theirs)) = last {
                    counts[2] += usize::from(ours > prev_ours);
                    counts[3] += usize::from(theirs > prev_theirs);
                }
                last = Some((ours, theirs));
            }
        }
        (failures, counts)
    });
    let mut totals = [0usize; 4];
    for r in &results {
        for (t, v) in totals.iter_mut().zip(r.1) {
            *t += v;
        }
    }
    eprintln!(
        "{} prefixes compared, {} the reference refused; quality fell {} times, the reference's {}",
        totals[0], totals[1], totals[2], totals[3]
    );
    let failures: Vec<String> = results.into_iter().flat_map(|r| r.0).collect();
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Extending one codestream through successive prefixes must match a
/// fresh parse of each prefix. Compare planes bit for bit, reach and
/// warnings: in floating point at every discard, and in the arithmetic
/// the data decides of every layer and of the first alone. Calling
/// `reach` without decoding must report the same reach.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn extended_prefixes_decode_as_fresh_ones() {
    let samples = corpus();
    let results = parallel(&samples, |s| {
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let mut failures = Vec::new();
        let lengths = prefix_lengths(&data);
        let mut extended = match Codestream::parse(&data[..lengths[0]], Mode::Lenient) {
            Ok(cs) => cs,
            Err(e) => return vec![format!("{}: {e}", s.name)],
        };
        for len in lengths {
            let prefix = &data[..len];
            if let Err(e) = extended.extend(prefix) {
                failures.push(format!("{} extended to {len}: {e}", s.name));
                break;
            }
            let fresh = Codestream::parse(prefix, Mode::Lenient).unwrap();
            for reduce in 0..=s.levels.min(5) {
                let req = DecodeRequest::new().fixed_point(false).reduce(reduce);
                let a = decoder.decode_planes(&extended, prefix, &req).unwrap();
                let b = decoder.decode_planes(&fresh, prefix, &req).unwrap();
                if a != b {
                    failures.push(format!(
                        "{} at {len} bytes, discard {reduce}: extended and fresh decodes differ",
                        s.name
                    ));
                }
            }
            // In the arithmetic the data decides, which an extended
            // codestream's tiles, holding every layer, must judge by the
            // layers a decode takes.
            for (what, req) in [
                ("every layer", DecodeRequest::new()),
                ("the first layer", DecodeRequest::new().layers(1)),
            ] {
                let a = decoder.decode_planes(&extended, prefix, &req).unwrap();
                let b = decoder.decode_planes(&fresh, prefix, &req).unwrap();
                if a != b {
                    failures.push(format!(
                        "{} at {len} bytes, {what}: extended and fresh decodes differ",
                        s.name
                    ));
                }
            }
            let without = extended.reach(prefix).unwrap();
            let with = decoder
                .decode_planes(&fresh, prefix, &DecodeRequest::new().fixed_point(false))
                .unwrap();
            if &without != with.reach() || fresh.reach(prefix).unwrap() != without {
                failures.push(format!(
                    "{} at {len} bytes: reach without a decode differs",
                    s.name
                ));
            }
        }
        failures
    });
    let failures: Vec<String> = results.into_iter().flatten().collect();
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Copies of a texture with the damage lenient mode works around.
fn damaged(data: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let sot = main_header_end(data);
    let mut out = Vec::new();
    if sot + 12 > data.len() {
        return out;
    }
    let psot = |v: u32| {
        let mut d = data.to_vec();
        d[sot + 6..sot + 10].copy_from_slice(&v.to_be_bytes());
        d
    };
    out.push(("Psot zero", psot(0)));
    out.push(("Psot short", psot(40)));
    out.push(("Psot long", psot(data.len() as u32 * 2)));
    out.push(("Psot off by 3", psot((data.len() - sot) as u32 - 3)));
    let mut lsot = data.to_vec();
    lsot[sot + 3] = 0x0B;
    out.push(("SOT length", lsot));
    // The packet data begins after the tile-part header's SOD.
    let sod = (sot..data.len() - 1)
        .find(|&i| data[i] == 0xFF && data[i + 1] == 0x93)
        .map_or(data.len(), |i| i + 2);
    for (what, at) in [
        ("first packet header", sod),
        ("early packet byte", sod + (data.len() - sod) / 50),
        ("middle packet byte", sod + (data.len() - sod) / 2),
    ] {
        if at < data.len() {
            let mut d = data.to_vec();
            d[at] ^= 0x5A;
            out.push((what, d));
        }
    }
    let mut marker = data.to_vec();
    if sod + 64 < data.len() {
        let at = sod + (data.len() - sod) / 3;
        marker[at] = 0xFF;
        marker[at + 1] = 0x99;
        out.push(("marker in packet data", marker));
    }
    let (a, b) = (sod + (data.len() - sod) / 4, sod + (data.len() - sod) / 3);
    if a < b {
        let mut cut = data[..a].to_vec();
        cut.extend_from_slice(&data[b..]);
        out.push(("tile-part cut", cut));
    }
    // A comment's length, where the main header holds one.
    if let Some(com) = (2..sot - 1).find(|&i| data[i] == 0xFF && data[i + 1] == 0x64) {
        let mut d = data.to_vec();
        d[com + 2] ^= 0x01;
        out.push(("comment length", d));
    }
    out
}

#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn damage_lenient_mode_takes_never_fails() {
    let samples = corpus();
    let results = parallel(&samples, |s| {
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let mut failures = Vec::new();
        for (what, d) in damaged(&data) {
            for reduce in [0, s.levels.min(5)] {
                if let Err(e) = decode(&mut decoder, &d, reduce) {
                    failures.push(format!("{} with {what}, discard {reduce}: {e}", s.name));
                }
            }
        }
        failures
    });
    let failures: Vec<String> = results.into_iter().flatten().collect();
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
