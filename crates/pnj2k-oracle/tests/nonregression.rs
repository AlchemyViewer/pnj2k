//! pnj2k against OpenJPEG on OpenJPEG's nonregression files, both in
//! their lenient modes, at full resolution, as the codestream's components
//! (a JP2 file's palette and channel definitions unapplied), pnj2k decoding
//! in floating point and as a decode does by default.
//!
//! Where both decode, the samples must match: bit for bit where the main
//! header names the reversible wavelet, and otherwise within 2 at 8 bits,
//! as the corpus differential allows, twice that for each bit of precision
//! past 8. Where one decodes and the other does not, or the samples differ
//! further, the file must be listed in [`DISAGREE`] with the reason, and a
//! listed file on which they come to agree must leave it.
//!
//! The list is OpenJPEG 2.5.4's. Other versions disagree on other files:
//! 2.5.0 refuses `huge-tile-size.jp2`, which 2.5.4 decodes as pnj2k does.
#![cfg(feature = "openjpeg")]

use std::fs;
use std::path::{Path, PathBuf};

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};
use pnj2k_oracle::openjpeg;

/// The files on which pnj2k and OpenJPEG 2.5.4 are known to disagree, in
/// groups: why, and the files.
const DISAGREE: &[(&str, &[&str])] = &[
    ("taller than pnj2k's default limits allow", &["broken.jpc"]),
    (
        "fewer quantisation step sizes than subbands, which T.800 A.6.4 does \
         not allow: pnj2k refuses the file, OpenJPEG takes the missing \
         exponents as 0",
        &[
            "4241ac039aba57e6a9c948d519d94216_asan_heap-oob_14650f2_7469_602.jp2",
            "dwt_interleave_h.gsr105.jp2",
            "v4dwt_interleave_h.gsr105.j2k",
        ],
    ),
    (
        "damage that pnj2k's lenient mode works around, each a warning that \
         strict mode refuses, and OpenJPEG refuses: tile-parts out of \
         order or naming no tile, wrong segment and tile-part lengths, \
         unknown markers, damaged packet headers, more passes than \
         bit-planes, a colour transform over components of different \
         sizes, more POC progressions than OpenJPEG takes, a JP2 header \
         box with no image header box, a JP2 image header box whose size \
         is not SIZ's",
        &[
            "1336.pdf.asan.47.376.jp2",
            "147af3f1083de4393666b7d99b01b58b_signal_sigsegv_130c531_6155_5136.jp2",
            "1802.pdf.SIGSEGV.36e.894.jp2",
            "2.pdf.SIGFPE.706.1112.jp2",
            "2236.pdf.SIGSEGV.398.1376.jp2",
            "451.pdf.SIGSEGV.ce9.3723.jp2",
            "broken2.jp2",
            "broken4.jp2",
            "edf_c2_1000691.jp2",
            "edf_c2_1013627.jp2",
            "edf_c2_1103421.jp2",
            "issue165.jp2",
            "issue226.j2k",
            "issue362-2863.jp2",
            "issue363-4740.jp2",
            "issue363-4792.jp2",
            "issue364-903.jp2",
            "issue390.jp2",
            "issue391.jp2",
            "issue393.jp2",
            "issue395.jp2",
            "issue725.jp2",
            "issue733.jp2",
            "issue774.jp2",
        ],
    ),
    (
        "damaged tile-parts, which the two recover differently",
        &["issue363-4723.jp2"],
    ),
    (
        "tiles with no tile-part: pnj2k decodes them as zero coefficients, \
         the components' mid-level, and OpenJPEG leaves their samples 0",
        &["issue726.j2k"],
    ),
    (
        "a packet header with a 1 bit where T.800 B.10.1 stuffs a 0, after \
         a code-block given more passes than its bit-planes: pnj2k ends the \
         tile's reading there, OpenJPEG reads on",
        &["issue135.j2k", "kodak_2layers_lrcp.j2c"],
    ),
];

/// Files OpenJPEG takes minutes on, compared no further than that pnj2k
/// refuses them.
const SLOW: &[&str] = &["issue1472-bigloop.j2k"];

/// Every JPEG 2000 file under `dir`, by its path below it.
fn files(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let entries = fs::read_dir(dir).unwrap_or_else(|e| {
            panic!(
                "{}: {e}: fetch it with `cargo xtask testdata`",
                dir.display()
            )
        });
        for entry in entries {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let path = entry.path();
            if path.is_dir() {
                walk(&path, &format!("{name}/"), out);
            } else if ["j2k", "j2c", "jpc", "jp2", "jph", "jhc"]
                .iter()
                .any(|ext| name.to_ascii_lowercase().ends_with(&format!(".{ext}")))
            {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

/// How pnj2k's decode of a file by `req` and OpenJPEG's compare, or `None`
/// where they agree.
fn compare(decoder: &mut Decoder, data: &[u8], req: &DecodeRequest<'_>) -> Option<String> {
    let ours = Codestream::parse(data, Mode::Lenient).and_then(|cs| {
        let planes = decoder.decode_planes(&cs, data, req)?;
        Ok((cs.info().reversible, planes))
    });
    let theirs = openjpeg::decode_components(data, 0, false);
    let (reversible, ours, theirs) = match (ours, theirs) {
        (Ok((reversible, ours)), Ok(theirs)) => (reversible, ours, theirs),
        (Err(_), Err(_)) => return None,
        (Ok(_), Err(e)) => return Some(format!("pnj2k decodes; {e}")),
        (Err(e), Ok(_)) => return Some(format!("pnj2k: {e}; OpenJPEG decodes")),
    };
    let ours = ours.planes();
    if ours.len() != theirs.len() {
        return Some(format!(
            "{} components, OpenJPEG {}",
            ours.len(),
            theirs.len()
        ));
    }
    let mut differences = Vec::new();
    for (c, (a, b)) in ours.iter().zip(&theirs).enumerate() {
        if (a.width(), a.height()) != (b.width, b.height) {
            differences.push(format!(
                "component {c}: {}x{}, OpenJPEG {}x{}",
                a.width(),
                a.height(),
                b.width,
                b.height
            ));
            continue;
        }
        let allowed = if reversible {
            0
        } else {
            2i64 << u32::from(a.precision()).saturating_sub(8).min(30)
        };
        let mut max = 0;
        let mut over = 0usize;
        for y in 0..a.height() {
            for x in 0..a.width() {
                let theirs = i64::from(b.samples[(y * b.width + x) as usize]);
                let d = (a.get(x, y) - theirs).abs();
                max = max.max(d);
                over += usize::from(d > allowed);
            }
        }
        if over > 0 {
            differences.push(format!(
                "component {c}: {over} samples differ by more than {allowed}, at most {max}"
            ));
        }
    }
    (!differences.is_empty()).then(|| differences.join("; "))
}

#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn pnj2k_matches_openjpeg_on_nonregression_files() {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask testdata` fetches into")
        .join("input")
        .join("nonregression");
    let names = files(&dir);
    assert!(names.len() > 100, "{} files", names.len());
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut disagreements = 0;
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        if SLOW.contains(&name.as_str()) {
            if Codestream::parse(&data, Mode::Lenient).is_ok() {
                failures.push(format!("{name}: pnj2k parses it now; compare it"));
            }
            continue;
        }
        let listed = DISAGREE
            .iter()
            .any(|(_, files)| files.contains(&name.as_str()));
        // Floating point, the arithmetic of the compliance claims, and the
        // default, fixed point where the data is not fine: a listed file
        // disagrees in either, and any other agrees in both.
        let mut disagreed = false;
        for (arithmetic, req) in [
            ("floating point", DecodeRequest::new().fixed_point(false)),
            ("the default", DecodeRequest::new()),
        ] {
            if let Some(how) = compare(&mut decoder, &data, &req) {
                disagreed = true;
                eprintln!("{name}, {arithmetic}: {how}");
                if !listed {
                    failures.push(format!("{name}, {arithmetic}: {how}"));
                }
            }
        }
        disagreements += usize::from(disagreed);
        if listed && !disagreed {
            failures.push(format!("{name}: agrees now; take it out of DISAGREE"));
        }
    }
    eprintln!("{} files, {disagreements} disagreements", names.len());
    for name in DISAGREE.iter().flat_map(|(_, files)| files.iter()) {
        if !names.iter().any(|n| n == name) {
            failures.push(format!("{name}: in DISAGREE, but not in the data"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
