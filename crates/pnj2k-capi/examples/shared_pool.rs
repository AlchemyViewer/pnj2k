//! Times decodes made at once through the C API, as a viewer's decode
//! threads make them, with and without a pool the decoders share.
//!
//! ```text
//! cargo run -p pnj2k-capi --release --features parallel --example shared_pool -- \
//!     <a directory of codestreams> [--callers 16] [--threads 16] [--pool 0] [--rounds 3]
//! ```
//!
//! Each of `--callers` threads keeps a decoder and decodes the directory's
//! files in turn, `--rounds` times over, while one more thread decodes the
//! largest file again and again. Three ways of spreading the decodes are
//! timed, on one caller and on all of them:
//!
//! - `alone`: each decode on its caller's thread;
//! - `own`: each decode over `--threads` threads of its decoder's own;
//! - `shared`: each decode over up to `--threads` threads of one pool of
//!   `--pool` threads, the machine's for 0.
//!
//! It prints the megapixels decoded a second and the largest file's median
//! and slowest decode.

use std::ffi::CStr;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pnj2k_capi::{
    PNJ2K_OK, pnj2k_decode, pnj2k_decode_params, pnj2k_decoder, pnj2k_decoder_free,
    pnj2k_decoder_last_error, pnj2k_decoder_new, pnj2k_image, pnj2k_image_free, pnj2k_pool,
    pnj2k_pool_free, pnj2k_pool_new, pnj2k_pool_threads,
};

/// How a run's decodes are spread over threads.
#[derive(Clone, Copy, Debug)]
enum Spread {
    /// On the caller's thread.
    Alone,
    /// Over this many threads of the decoder's own.
    Own(u32),
    /// Over up to this many threads of the pool.
    Shared(u32, *const pnj2k_pool),
}

// SAFETY: a pool is shared between threads, and the pointer to it is only
// handed to decodes.
unsafe impl Send for Spread {}
// SAFETY: as above.
unsafe impl Sync for Spread {}

impl Spread {
    fn params(self) -> pnj2k_decode_params {
        let (threads, pool) = match self {
            Self::Alone => (0, null()),
            Self::Own(n) => (n, null()),
            Self::Shared(n, pool) => (n, pool),
        };
        pnj2k_decode_params {
            struct_size: size_of::<pnj2k_decode_params>(),
            parse: null(),
            cancel: null(),
            reduce: 0,
            first_component: 0,
            component_count: 0,
            format: 0,
            flags: 0,
            layers: 0,
            region_x: 0,
            region_y: 0,
            region_width: 0,
            region_height: 0,
            threads,
            reserved: 0,
            pool,
        }
    }
}

/// A decoder, freed when dropped.
struct Decoder(*mut pnj2k_decoder);

impl Decoder {
    fn new() -> Self {
        // SAFETY: NULL asks for the system allocator.
        Self(unsafe { pnj2k_decoder_new(null()) })
    }

    /// Decodes `data` into pixels the decoder allocates, frees them, and
    /// gives how many pixels there were, or the decoder's message where
    /// the decode fails.
    fn try_decode(&self, data: &[u8], spread: Spread) -> Result<u64, String> {
        let params = spread.params();
        let mut image = pnj2k_image {
            struct_size: size_of::<pnj2k_image>(),
            pixels: null_mut(),
            size: 0,
            stride: 0,
            width: 0,
            height: 0,
            format: 0,
            reserved: 0,
            release: None,
            release_user: null_mut(),
            capacity: 0,
        };
        // SAFETY: this thread's decoder, readable data, and params and an
        // image whose sizes are set.
        let status = unsafe {
            pnj2k_decode(
                self.0,
                data.as_ptr(),
                data.len(),
                &raw const params,
                &raw mut image,
            )
        };
        if status != PNJ2K_OK {
            // SAFETY: a live decoder, whose message lasts until its next
            // call.
            let message = unsafe { CStr::from_ptr(pnj2k_decoder_last_error(self.0)) };
            return Err(message.to_string_lossy().into_owned());
        }
        let pixels = u64::from(image.width) * u64::from(image.height);
        // SAFETY: the image the decode filled, its pixels freed once.
        unsafe { pnj2k_image_free(&raw mut image) };
        Ok(pixels)
    }

    /// As `try_decode`, of data known to decode.
    fn decode(&self, data: &[u8], spread: Spread) -> u64 {
        self.try_decode(data, spread)
            .unwrap_or_else(|message| panic!("a decode failed: {message}"))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: a decoder from `pnj2k_decoder_new`, freed once.
        unsafe { pnj2k_decoder_free(self.0) };
    }
}

/// What a run measured.
struct Timing {
    /// Megapixels decoded a second, the largest file's own decodes left
    /// out.
    megapixels: f64,
    /// Files decoded a second.
    files: f64,
    /// The largest file's decodes beside the others, sorted.
    largest: Vec<Duration>,
}

/// Decodes every file `rounds` times over on `callers` threads at once,
/// with one more thread decoding `largest` until they are done.
fn run(files: &[Vec<u8>], largest: &[u8], callers: usize, rounds: usize, spread: Spread) -> Timing {
    let total = files.len() * rounds;
    let next = AtomicUsize::new(0);
    let pixels = AtomicUsize::new(0);
    let done = AtomicBool::new(false);
    let mut times = Vec::new();
    let start = Instant::now();
    let mut elapsed = Duration::ZERO;
    std::thread::scope(|scope| {
        let beside = scope.spawn(|| {
            let decoder = Decoder::new();
            let mut times = Vec::new();
            while !done.load(Ordering::Relaxed) {
                let from = Instant::now();
                decoder.decode(largest, spread);
                times.push(from.elapsed());
            }
            times
        });
        let workers: Vec<_> = (0..callers)
            .map(|_| {
                scope.spawn(|| {
                    let decoder = Decoder::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= total {
                            break;
                        }
                        let n = decoder.decode(&files[i % files.len()], spread);
                        pixels.fetch_add(n as usize, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("a caller panicked");
        }
        elapsed = start.elapsed();
        done.store(true, Ordering::Relaxed);
        times = beside.join().expect("the largest file's caller panicked");
    });
    times.sort_unstable();
    let seconds = elapsed.as_secs_f64();
    Timing {
        megapixels: pixels.load(Ordering::Relaxed) as f64 / 1e6 / seconds,
        files: total as f64 / seconds,
        largest: times,
    }
}

/// The value after `name` among the arguments, or `default`.
fn option(args: &[String], name: &str, default: usize) -> usize {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map_or(default, |v| v.parse().expect("an option's number"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.first().expect("a directory of codestreams");
    let callers = option(&args, "--callers", 16);
    let threads = option(&args, "--threads", 16) as u32;
    let rounds = option(&args, "--rounds", 3);

    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .expect("the directory")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| ["j2c", "j2k", "jp2", "jpc"].contains(&e))
        })
        .collect();
    paths.sort();
    // The files a decode with every default takes: one of more than four
    // components, say, needs a format, and is left out.
    let probe = Decoder::new();
    let (files, sizes): (Vec<Vec<u8>>, Vec<u64>) = paths
        .iter()
        .map(|path| std::fs::read(path).expect("a codestream"))
        .filter_map(|file| {
            let pixels = probe.try_decode(&file, Spread::Alone).ok()?;
            Some((file, pixels))
        })
        .unzip();
    let (largest, most) = files
        .iter()
        .zip(sizes)
        .max_by_key(|&(_, pixels)| pixels)
        .expect("a codestream in the directory");
    let pool = pnj2k_pool_new(option(&args, "--pool", 0) as u32);
    // SAFETY: a live pool.
    let pool_threads = unsafe { pnj2k_pool_threads(pool) };
    println!(
        "{} of {} files, the largest {:.1} megapixels; a pool of {pool_threads} threads",
        files.len(),
        paths.len(),
        most as f64 / 1e6
    );
    println!("callers  spread   MP/s   files/s  largest: median  slowest  decodes");
    for callers in [1, callers] {
        for (name, spread) in [
            ("alone", Spread::Alone),
            ("own", Spread::Own(threads)),
            ("shared", Spread::Shared(threads, pool)),
        ] {
            let t = run(&files, largest, callers, rounds, spread);
            let ms = |d: Option<&Duration>| d.map_or(f64::NAN, |d| d.as_secs_f64() * 1e3);
            println!(
                "{callers:7}  {name:6} {:6.0}  {:8.0}  {:13.1} ms {:6.1} ms  {:6}",
                t.megapixels,
                t.files,
                ms(t.largest.get(t.largest.len() / 2)),
                ms(t.largest.last()),
                t.largest.len(),
            );
        }
    }
    // SAFETY: a pool from `pnj2k_pool_new` that no decode is using.
    unsafe { pnj2k_pool_free(pool) };
}
