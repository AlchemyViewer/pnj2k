//! Sample allocation failures return an error and leave the decoder reusable.
//! Each injected failure runs in a child process, so an infallible allocation
//! that aborts becomes a test failure rather than terminating the test suite.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode,
    encode::{ComponentParams, ComponentRef, Components, Layer},
    jp2::{Colour, ComponentMapping, Jp2, Palette},
};

struct Failing;

static FAIL_SIZE: AtomicUsize = AtomicUsize::new(0);
static MATCHES_LEFT: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

fn refuse(size: usize) -> bool {
    if size != FAIL_SIZE.load(Ordering::Relaxed) {
        return false;
    }
    if MATCHES_LEFT.fetch_sub(1, Ordering::Relaxed) != 1 {
        return false;
    }
    // Only one failure: error reporting and the subsequent retry can allocate.
    FAIL_SIZE.store(0, Ordering::Relaxed);
    FAILED.store(true, Ordering::Relaxed);
    true
}

// SAFETY: successful requests and every deallocation go unchanged to System.
// An injected allocation failure returns null and leaves an old realloc
// allocation untouched, as GlobalAlloc requires.
unsafe impl GlobalAlloc for Failing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if refuse(layout.size()) {
            std::ptr::null_mut()
        } else {
            // SAFETY: the caller supplies System's required layout.
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if refuse(layout.size()) {
            std::ptr::null_mut()
        } else {
            // SAFETY: the caller supplies System's required layout.
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if refuse(new_size) {
            std::ptr::null_mut()
        } else {
            // SAFETY: ptr came from System and the caller supplies its layout.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: every non-null allocation returned here came from System.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Failing = Failing;

const CASE_ENV: &str = "PNJ2K_TEST_SAMPLE_OOM_CASE";
// Odd dimensions distinguish a complete sample plane and a final output
// line from the transform's smaller bands and the tile's metadata arrays.
const WIDTH: u32 = 173;
const HEIGHT: u32 = 89;
const SAMPLES: usize = WIDTH as usize * HEIGHT as usize;

fn input(case: &str) -> (Vec<u8>, usize, usize) {
    let pixels: Vec<u8> = (0..SAMPLES).map(|i| (i % 256) as u8).collect();
    if matches!(case, "plane32" | "line32" | "pixels16") {
        let samples: Vec<u16> = pixels.iter().map(|&v| u16::from(v) * 257).collect();
        let component = ComponentRef::new(&*samples, WIDTH, HEIGHT, WIDTH as usize);
        let bytes = Encoder::new(EncodeParams::builder().reversible(true).build().unwrap())
            .encode_components(&Components::new(WIDTH, HEIGHT, &[component]))
            .unwrap();
        let size = match case {
            "plane32" => SAMPLES * size_of::<i32>(),
            "pixels16" => SAMPLES * size_of::<u16>(),
            _ => WIDTH as usize * size_of::<i32>(),
        };
        return (bytes, size, 1);
    }
    let lossy = matches!(case, "line_fixed" | "line_float");
    let mut params = EncodeParams::builder().reversible(!lossy);
    let (size, occurrence, channels) = match case {
        "icc" => {
            const ENTRIES: usize = 65536;
            let mut profile = vec![0u8; 156 + ENTRIES * 2];
            let size = profile.len() as u32;
            profile[..4].copy_from_slice(&size.to_be_bytes());
            profile[12..16].copy_from_slice(b"mntr");
            profile[16..20].copy_from_slice(b"GRAY");
            profile[20..24].copy_from_slice(b"XYZ ");
            profile[36..40].copy_from_slice(b"acsp");
            profile[128..132].copy_from_slice(&1u32.to_be_bytes());
            profile[132..136].copy_from_slice(b"kTRC");
            profile[136..140].copy_from_slice(&144u32.to_be_bytes());
            profile[140..144].copy_from_slice(&(12 + ENTRIES as u32 * 2).to_be_bytes());
            profile[144..148].copy_from_slice(b"curv");
            profile[152..156].copy_from_slice(&(ENTRIES as u32).to_be_bytes());
            for (i, entry) in profile[156..].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                entry.copy_from_slice(&(i as u16).to_be_bytes());
            }
            params = params.jp2(Jp2::new().colour(Colour::Icc(profile)));
            (ENTRIES * size_of::<f64>(), 1, 1)
        }
        "output8" => (SAMPLES, 1, 1),
        // Three channels the colour transform joins, of which the decode
        // asks for one: see `lone_channel`.
        "line16" | "line_fixed" | "line_float" => {
            params = params.colour_transform(Some(true));
            if case == "line_fixed" {
                // Two layers, of which the decode takes the first: data
                // with packets still to come keeps fixed point, where the
                // whole file's fine data would go to floating point.
                params = params.layers(&[Layer::Psnr(30.0), Layer::All]);
            }
            let sample = if case == "line_float" {
                size_of::<f32>()
            } else {
                size_of::<i16>()
            };
            (WIDTH as usize * sample, 1, 3)
        }
        "mixed_pixels" => {
            params = params
                .colour_transform(Some(false))
                .component(1, ComponentParams::new().reversible(false));
            (WIDTH as usize, 1, 2)
        }
        "palette32" | "palette64" | "palette_direct" => {
            let precision = if case == "palette64" { 32 } else { 8 };
            let palette = Palette::new(&[(precision, false)], vec![0, 255]);
            let mapping = if case == "palette_direct" {
                ComponentMapping::direct(0)
            } else {
                ComponentMapping::palette(0, 0)
            };
            params = params.jp2(Jp2::new().palette(palette, &[mapping]));
            if case == "palette64" {
                (SAMPLES * size_of::<i64>(), 1, 1)
            } else {
                // The first allocation holds the decoded component; the
                // second holds its mapped channel or direct copy.
                (SAMPLES * size_of::<i32>(), 2, 1)
            }
        }
        _ => panic!("unknown sample allocation case {case}"),
    };
    let pixels: Vec<u8> = pixels
        .into_iter()
        .flat_map(|v| std::iter::repeat_n(v, channels))
        .collect();
    let image = ImageRef::new(
        &pixels,
        WIDTH,
        HEIGHT,
        WIDTH as usize * channels,
        channels as u8,
    );
    (
        Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap(),
        size,
        occurrence,
    )
}

/// Whether the case decodes the first channel alone of three that the
/// colour transform joins.
///
/// A decode of every channel packs each line into the pixels from where
/// the wavelet holds it, and allocates no line. The transform of a channel
/// decoded without the others runs in place on a line of each, which the
/// decoder copies out of the wavelet: those lines are the allocation the
/// case fails.
fn lone_channel(case: &str) -> bool {
    matches!(case, "line16" | "line_fixed" | "line_float")
}

#[test]
fn sample_allocation_failures_are_recoverable() {
    let executable = std::env::current_exe().unwrap();
    for case in [
        "icc",
        "output8",
        "plane32",
        "pixels16",
        "line16",
        "line32",
        "line_fixed",
        "line_float",
        "mixed_pixels",
        "palette32",
        "palette64",
        "palette_direct",
    ] {
        let output = Command::new(&executable)
            .args([
                "--exact",
                "sample_allocation_failure_child",
                "--ignored",
                "--nocapture",
            ])
            .env(CASE_ENV, case)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore = "run in a subprocess by sample_allocation_failures_are_recoverable"]
fn sample_allocation_failure_child() {
    let Ok(case) = std::env::var(CASE_ENV) else {
        return;
    };
    let (data, size, occurrence) = input(&case);
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    // The 9/7 in 16-bit fixed point, a decode's default, but for the
    // case that fails a line of floating point.
    let mut req = DecodeRequest::new()
        .srgb(case == "icc")
        .fixed_point(case != "line_float");
    if lone_channel(&case) {
        req = req.components(0..1);
    }
    if case == "line_fixed" {
        req = req.layers(1);
    }
    // A 16-bit component's lines go straight into 16-bit pixels: its
    // plane is made where planes are asked for.
    if case == "plane32" {
        fail_once(&case, size, occurrence, |d| {
            d.decode_planes(&cs, &data, &req)
        });
    } else {
        fail_once(&case, size, occurrence, |d| d.decode(&cs, &data, &req));
    }
}

/// Runs `decode` with the `occurrence`th allocation of `size` bytes
/// failing: it must fail for want of memory, and the decoder decode as one
/// that never failed then.
fn fail_once<T: PartialEq + std::fmt::Debug>(
    case: &str,
    size: usize,
    occurrence: usize,
    decode: impl Fn(&mut Decoder) -> Result<T, Error>,
) {
    let expected = decode(&mut Decoder::new()).unwrap();
    let mut decoder = Decoder::new();
    MATCHES_LEFT.store(occurrence, Ordering::Relaxed);
    FAILED.store(false, Ordering::Relaxed);
    FAIL_SIZE.store(size, Ordering::Relaxed);
    let result = decode(&mut decoder);
    FAIL_SIZE.store(0, Ordering::Relaxed);
    assert!(
        FAILED.load(Ordering::Relaxed),
        "{case}: allocation not reached"
    );
    assert!(
        matches!(result, Err(Error::OutOfMemory)),
        "{case}: {result:?}"
    );
    assert_eq!(decode(&mut decoder).unwrap(), expected);
}
