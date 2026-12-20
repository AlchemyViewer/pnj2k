//! The Second Life preset's codestreams for real textures stay byte for
//! byte what they were.
//!
//! Every fifth texture of the sample is decoded and encoded again with the
//! preset and some of its levers; each encode's length and 64-bit FNV-1a
//! digest are held to those in `second-life-digests.tsv` beside the sample.
//! The textures are their creators' work, so the digests stay with the
//! sample, outside the repository: `PNJ2K_SECOND_LIFE_RECORD` set writes
//! them from the encoder at hand, which must be the preset as verified in
//! world. Each decode is digested too, so that a change in the decoder is
//! not taken for one in the encoder.

mod common;

use std::fmt::Write as _;
use std::fs;

use pnj2k::{
    Decoder, EncodeParams, Encoder, ImageRef,
    encode::{Content, Markers},
};

/// 64-bit FNV-1a.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The levers each texture is encoded with.
fn variants() -> Vec<(&'static str, EncodeParams)> {
    let sl = || EncodeParams::second_life().into_builder();
    [
        ("lossy", sl()),
        ("lossless", sl().reversible(true)),
        ("data", sl().content(Content::Data)),
        (
            "normal lossless",
            sl().content(Content::Normal).reversible(true),
        ),
        ("plt comment", sl().markers(Markers::PLT).comment("pnj2k")),
        ("no cap", sl().quality_cap(None)),
    ]
    .into_iter()
    .map(|(name, params)| (name, params.build().expect("parameters in range")))
    .collect()
}

#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn second_life_codestreams_of_the_sample_are_unchanged() {
    let corpus = common::corpus();
    let dir = std::path::PathBuf::from(std::env::var_os("PNJ2K_CORPUS").expect("PNJ2K_CORPUS"));
    let table = dir.join("second-life-digests.tsv");
    let samples: Vec<_> = corpus.into_iter().step_by(5).collect();
    let rows = common::parallel(&samples, |s| {
        let data = fs::read(&s.path).expect("a sample file");
        let mut decoder = Decoder::new();
        let Ok(px) = common::decode(&mut decoder, &data, 0) else {
            return Vec::new();
        };
        let img = ImageRef::new(
            &px.data,
            px.width,
            px.height,
            (px.width * px.channels) as usize,
            px.channels as u8,
        );
        let input = fnv1a(&px.data);
        variants()
            .into_iter()
            .map(|(name, params)| {
                let bytes = Encoder::new(params)
                    .encode(&img)
                    .unwrap_or_else(|e| panic!("{} {name}: {e}", s.name));
                format!(
                    "{}\t{name}\t{input:016x}\t{}\t{:016x}",
                    s.name,
                    bytes.len(),
                    fnv1a(&bytes)
                )
            })
            .collect()
    });
    let got: Vec<String> = rows.into_iter().flatten().collect();
    if std::env::var_os("PNJ2K_SECOND_LIFE_RECORD").is_some() {
        let mut out = String::new();
        for row in &got {
            writeln!(out, "{row}").unwrap();
        }
        fs::write(&table, out).expect("the digests written");
        return;
    }
    let want = fs::read_to_string(&table).unwrap_or_else(|_| {
        panic!(
            "no {}: record it with PNJ2K_SECOND_LIFE_RECORD set, from the preset as verified",
            table.display()
        )
    });
    let want: Vec<&str> = want.lines().collect();
    assert_eq!(
        got.len(),
        want.len(),
        "the sample and its variants as recorded"
    );
    let mut inputs = Vec::new();
    let mut wrong = Vec::new();
    for (g, w) in got.iter().zip(&want) {
        let (gf, wf): (Vec<&str>, Vec<&str>) = (g.split('\t').collect(), w.split('\t').collect());
        assert_eq!(gf[..2], wf[..2], "the rows in the recorded order");
        if gf[2] != wf[2] {
            inputs.push(format!("{} {}", gf[0], gf[1]));
        } else if gf[3..] != wf[3..] {
            wrong.push(format!(
                "{} {}: {} bytes {}, was {} bytes {}",
                gf[0], gf[1], gf[3], gf[4], wf[3], wf[4]
            ));
        }
    }
    assert!(
        inputs.is_empty(),
        "{} decodes changed, so their encodes say nothing:\n{}",
        inputs.len(),
        inputs.join("\n")
    );
    assert!(
        wrong.is_empty(),
        "{} of {} encodes changed:\n{}",
        wrong.len(),
        got.len(),
        wrong.join("\n")
    );
}
