//! The command-line tool's readers of the images it encodes, PNG, PGM, PPM,
//! PAM and PGX, never panic, and give what their headers say: an image of
//! width by height pixels of its channels, each sample within its bits,
//! and of a PNG no more bytes of samples than 1100 times the file's and
//! 64 MiB more, as `SECURITY.md` says.
//!
//! The input is the file. The tool keeps its readers to its own binary, so
//! the target compiles the modules that hold them, as they are, in place
//! of calling them through a library.

#![no_main]

#[allow(
    dead_code,
    reason = "the tool's module, of which images are read alone"
)]
#[path = "../../crates/pnj2k-cli/src/failure.rs"]
mod failure;
mod held;
#[allow(
    dead_code,
    reason = "the tool's module, of which images are read alone"
)]
#[path = "../../crates/pnj2k-cli/src/pgx.rs"]
mod pgx;
#[allow(
    dead_code,
    reason = "the tool's module, of which images are read alone"
)]
#[path = "../../crates/pnj2k-cli/src/pngfile.rs"]
mod pngfile;
#[allow(
    dead_code,
    reason = "the tool's module, of which images are read alone"
)]
#[path = "../../crates/pnj2k-cli/src/pnm.rs"]
mod pnm;
#[allow(
    dead_code,
    reason = "the tool's module, of which images are read alone"
)]
#[path = "../../crates/pnj2k-cli/src/raster.rs"]
mod raster;

use std::path::Path;

use libfuzzer_sys::fuzz_target;
use raster::{InputSamples, MAX_SIDE};

fuzz_target!(|data: &[u8]| {
    held::hold(data);
    if let Ok(image) = raster::read(Path::new("input"), data) {
        let pixels = image.width as usize * image.height as usize;
        assert!(pixels > 0, "an image of no pixels");
        let channels = usize::from(image.channels);
        let bytes = match &image.samples {
            InputSamples::U8(samples) => {
                assert_eq!(samples.len(), pixels * channels, "8-bit samples");
                samples.len()
            }
            InputSamples::U16 { samples, bits } => {
                assert!((9..=16).contains(bits), "{bits} bits");
                assert_eq!(samples.len(), pixels * channels, "16-bit samples");
                assert!(
                    samples.iter().all(|&s| u32::from(s) >> bits == 0),
                    "a sample past its {bits} bits"
                );
                samples.len() * 2
            }
        };
        if image.format == "PNG" {
            assert!((1..=4).contains(&channels), "a PNG of {channels} channels");
            assert!(image.width <= MAX_SIDE && image.height <= MAX_SIDE);
            assert!(
                bytes <= data.len().saturating_mul(1100).saturating_add(64 << 20),
                "a PNG of {} bytes gives {bytes} bytes of samples",
                data.len()
            );
        } else {
            assert!((1..=16).contains(&channels), "{channels} channels");
        }
    }
    if let Ok(component) = pgx::decode(data) {
        let count = component.width as usize * component.height as usize;
        assert!(count > 0, "a PGX image of no samples");
        assert_eq!(component.samples.len(), count, "PGX samples");
        let depth = u32::from(component.precision);
        assert!((1..=32).contains(&depth), "a PGX depth of {depth}");
        let (lo, hi) = if component.signed {
            (-(1i64 << (depth - 1)), (1i64 << (depth - 1)) - 1)
        } else {
            (0, (1i64 << depth) - 1)
        };
        assert!(
            component.samples.iter().all(|s| (lo..=hi).contains(s)),
            "a PGX sample outside its {depth} bits"
        );
    }
});
