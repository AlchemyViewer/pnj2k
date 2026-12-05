//! What the corpus tests share: the sample, a thread pool, and pnj2k's
//! decodes in the oracle's pixel form.

#![allow(
    dead_code,
    reason = "shared by test binaries that each use a part of it"
)]

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode, decode::Reach};
use pnj2k_oracle::Pixels;

/// A texture of the sample, as its `manifest.tsv` describes it.
#[derive(Clone, Debug)]
pub(crate) struct Sample {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) reversible: bool,
    pub(crate) levels: u8,
    pub(crate) oddities: String,
}

/// The sample that `PNJ2K_CORPUS` names.
pub(crate) fn corpus() -> Vec<Sample> {
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a corpus sample (see CONTRIBUTING.md)");
    let manifest =
        fs::read_to_string(dir.join("manifest.tsv")).expect("manifest.tsv in PNJ2K_CORPUS");
    let mut lines = manifest.lines();
    let header: Vec<&str> = lines
        .next()
        .expect("a manifest header")
        .split('\t')
        .collect();
    let col = |name: &str| {
        header
            .iter()
            .position(|h| *h == name)
            .unwrap_or_else(|| panic!("no {name} column"))
    };
    let (file, wavelet, levels, oddities) =
        (col("file"), col("wavelet"), col("levels"), col("oddities"));
    let samples: Vec<Sample> = lines
        .filter(|l| !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            // A levels column that does not parse would test discard 0
            // alone, quietly.
            let levels = f[levels]
                .parse()
                .unwrap_or_else(|_| panic!("{}: levels {:?} is not a number", f[file], f[levels]));
            Sample {
                name: f[file].to_owned(),
                path: dir.join(f[file]),
                reversible: f[wavelet] == "1",
                levels,
                oddities: f.get(oddities).copied().unwrap_or("").to_owned(),
            }
        })
        .collect();
    // An empty manifest would pass every test having compared nothing.
    assert!(!samples.is_empty(), "the manifest lists no textures");
    samples
}

/// Runs `f` on every item on all cores, giving the results in order.
pub(crate) fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else {
                        break;
                    };
                    let r = f(item);
                    results.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every item ran"))
        .collect()
}

/// pnj2k's decode with `reduce` levels discarded, as interleaved 8-bit
/// samples, every component.
pub(crate) fn decode(
    decoder: &mut Decoder,
    data: &[u8],
    reduce: u8,
) -> Result<Pixels, pnj2k::Error> {
    decode_with_reach(decoder, data, reduce).map(|(p, _)| p)
}

/// As [`decode`], with what the data held.
pub(crate) fn decode_with_reach(
    decoder: &mut Decoder,
    data: &[u8],
    reduce: u8,
) -> Result<(Pixels, Reach), pnj2k::Error> {
    let cs = Codestream::parse(data, Mode::Lenient)?;
    let decoded = decoder.decode_planes(
        &cs,
        data,
        &DecodeRequest::new().fixed_point(false).reduce(reduce),
    )?;
    let planes = decoded.planes();
    let (w, h) = (planes[0].width(), planes[0].height());
    let channels = planes.len();
    let mut out = vec![0u8; w as usize * h as usize * channels];
    for (c, p) in planes.iter().enumerate() {
        for y in 0..h {
            for x in 0..w {
                let v = p.get(x, y).clamp(0, 255) as u8;
                out[(y * w + x) as usize * channels + c] = v;
            }
        }
    }
    let pixels = Pixels {
        width: w,
        height: h,
        channels: channels as u32,
        data: out,
    };
    Ok((pixels, decoded.reach().clone()))
}

/// Mean squared error between two decodes of the same shape.
pub(crate) fn mse(a: &Pixels, b: &Pixels) -> f64 {
    let sum: u64 = a
        .data
        .iter()
        .zip(&b.data)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)).pow(2))
        .sum();
    sum as f64 / a.data.len().max(1) as f64
}

/// PSNR in dB for a mean squared error, infinite at zero.
pub(crate) fn psnr(mse: f64) -> f64 {
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}
