//! pnj2k on truncated and damaged copies of a sample of real-world
//! textures (`PNJ2K_CORPUS`): every prefix past the main header decodes,
//! what the data reaches never falls as bytes are added, every prefix
//! recovers at least what the resilience reference does, a codestream
//! extended prefix by prefix decodes as each prefix parsed afresh does, and
//! damage the lenient mode takes never fails a decode.

mod common;

use std::fs;

use common::{Sample, corpus, decode, decode_with_reach, mse, parallel};
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};
use pnj2k_oracle::Pixels;

/// Prefix lengths a texture is cut at, from the end of its main header to
/// its whole length.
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
    let start = main_header_end(data);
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
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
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

/// One codestream, extended by each prefix in turn, decodes each prefix as
/// a codestream parsed from it afresh does, every plane bit for bit, with
/// the same reach and warnings, and its reach without a decode is the
/// decodes' reach.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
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
                let req = DecodeRequest::new().reduce(reduce);
                let a = decoder.decode_planes(&extended, prefix, &req).unwrap();
                let b = decoder.decode_planes(&fresh, prefix, &req).unwrap();
                if a != b {
                    failures.push(format!(
                        "{} at {len} bytes, discard {reduce}: extended and fresh decodes differ",
                        s.name
                    ));
                }
            }
            let without = extended.reach(prefix).unwrap();
            let with = decoder
                .decode_planes(&fresh, prefix, &DecodeRequest::new())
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
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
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
