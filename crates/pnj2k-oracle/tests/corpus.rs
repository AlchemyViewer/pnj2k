//! pnj2k against the reference decoders on a sample of real-world
//! textures (`PNJ2K_CORPUS`), at every discard the textures allow up to 5:
//! reversible (5/3) textures must match bit for bit, irreversible (9/7)
//! ones within 2 code values, the spread the references themselves show
//! between each other.

mod common;

use std::fs;

use common::{Sample, corpus, decode, parallel};
use pnj2k::Decoder;

/// The largest difference allowed between two decodes of an irreversible
/// texture.
const IRREVERSIBLE_SPREAD: u8 = 2;

fn allowed(s: &Sample) -> u8 {
    if s.reversible { 0 } else { IRREVERSIBLE_SPREAD }
}

/// OpenJPEG refuses textures whose tile-part claims more bytes than the
/// file holds; pnj2k decodes them as truncated.
#[cfg(feature = "openjpeg")]
fn openjpeg_refuses(s: &Sample) -> bool {
    s.oddities.contains("psot")
}

#[cfg(feature = "openjpeg")]
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn pnj2k_matches_openjpeg_at_every_discard() {
    use pnj2k::{Codestream, DecodeRequest, Mode};
    use pnj2k_oracle::openjpeg;

    let samples = corpus();
    let results = parallel(&samples, |s| {
        let data = fs::read(&s.path).unwrap();
        let mut decoder = Decoder::new();
        let mut failures = Vec::new();
        let mut worst = 0i64;
        let cs = match Codestream::parse(&data, Mode::Lenient) {
            Ok(cs) => cs,
            Err(e) => return (vec![format!("{}: {e}", s.name)], 0),
        };
        for reduce in 0..=s.levels.min(5) {
            let ours = match decoder.decode_planes(
                &cs,
                &data,
                &DecodeRequest::new().fixed_point(false).reduce(reduce),
            ) {
                Ok(p) => p,
                Err(e) => {
                    failures.push(format!("{} at {reduce}: pnj2k: {e}", s.name));
                    continue;
                }
            };
            let theirs = match openjpeg::decode_planes(&data, reduce.into(), 0) {
                Ok(p) => p,
                Err(_) if openjpeg_refuses(s) => continue,
                Err(e) => {
                    failures.push(format!("{} at {reduce}: OpenJPEG: {e}", s.name));
                    continue;
                }
            };
            if openjpeg_refuses(s) {
                failures.push(format!(
                    "{} at {reduce}: OpenJPEG decoded a texture it should refuse",
                    s.name
                ));
            }
            // A component missing on either side is a difference, which the
            // zip below would pass over.
            if ours.planes().len() != theirs.len() {
                failures.push(format!(
                    "{} at {reduce}: {} components against OpenJPEG's {}",
                    s.name,
                    ours.planes().len(),
                    theirs.len()
                ));
                continue;
            }
            for (c, (a, b)) in ours.planes().iter().zip(&theirs).enumerate() {
                if (a.width(), a.height()) != (b.width, b.height) {
                    failures.push(format!(
                        "{} at {reduce}, component {c}: size differs",
                        s.name
                    ));
                    continue;
                }
                let mut max = 0i64;
                for y in 0..a.height() {
                    for x in 0..a.width() {
                        let d =
                            (a.get(x, y) - i64::from(b.samples[(y * b.width + x) as usize])).abs();
                        max = max.max(d);
                    }
                }
                worst = worst.max(max);
                if max > i64::from(allowed(s)) {
                    failures.push(format!(
                        "{} at {reduce}, component {c}: differs by {max}",
                        s.name
                    ));
                }
            }
        }
        (failures, worst)
    });
    let worst_irreversible = samples
        .iter()
        .zip(&results)
        .filter(|(s, _)| !s.reversible)
        .map(|(_, r)| r.1)
        .max()
        .unwrap_or(0);
    let failures: Vec<String> = results.into_iter().flat_map(|r| r.0).collect();
    eprintln!(
        "{} textures; the largest irreversible difference is {worst_irreversible}",
        samples.len()
    );
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
#[ignore = "needs a corpus sample and the resilience reference: set PNJ2K_CORPUS and PNJ2K_REF_DECODE"]
fn pnj2k_matches_the_resilience_reference_at_every_discard() {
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
        let mut failures = Vec::new();
        for reduce in 0..=s.levels.min(5) {
            let ours = match decode(&mut decoder, &data, reduce) {
                Ok(p) => p,
                Err(e) => {
                    failures.push(format!("{} at {reduce}: pnj2k: {e}", s.name));
                    continue;
                }
            };
            let theirs = match reference.decode(&data, reduce) {
                Ok(p) => p,
                Err(e) => {
                    failures.push(format!("{} at {reduce}: the reference: {e}", s.name));
                    continue;
                }
            };
            match ours.difference(&theirs) {
                Some(d) if d.max <= allowed(s) => {}
                Some(d) => failures.push(format!(
                    "{} at {reduce}: differs by {} ({:.1} dB)",
                    s.name, d.max, d.psnr
                )),
                None => failures.push(format!("{} at {reduce}: shapes differ", s.name)),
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
