//! Reference JPEG 2000 implementations that pnj2k's tests compare against.
//!
//! Each reference implements [`Decoder`]: it decodes a codestream or JP2
//! file, with some resolution levels discarded, into interleaved 8-bit
//! [`Pixels`]. Features choose which are built:
//!
//! | Feature | Reference |
//! |---|---|
//! | `openjpeg` | OpenJPEG, linked from the installed tree that `PNJ2K_OPENJPEG_DIR` names |
//! | `hayro` | hayro-jpeg2000 |
//! | `j2k` | j2k |
//!
//! The `quality` feature adds SSIMULACRA 2 to [`quality`]'s scores,
//! `parallel` runs pnj2k's decodes over threads on a rayon pool, and `all`
//! turns on each of those. `mimalloc`, which `all` leaves off, gives the
//! `baseline` harness's Rust code that allocator in place of the system's.
//!
//! [`pnj2k_codec::Pnj2k`] puts pnj2k itself beside them.
//! [`command::Command`] runs another decoder's command-line tool from a
//! template in an environment variable, the resilience reference's in
//! `PNJ2K_REF_DECODE` among them, and [`facts`] reads what a codestream's
//! headers say without decoding it.
//!
//! Development only: nothing here ships, and no published crate depends on
//! it.

use std::fmt;
use std::ops::{Add, Sub};

pub mod command;
pub mod facts;
mod pgm;
pub mod pnj2k_codec;
pub mod quality;

// mimalloc's own calls into the C runtime import the functions the
// forwarders define, and the two do not link together.
#[cfg(all(feature = "openjpeg", target_env = "msvc", not(feature = "mimalloc")))]
mod crt_heap;
#[cfg(feature = "hayro")]
pub mod hayro;
#[cfg(feature = "j2k")]
pub mod j2k_codec;
#[cfg(feature = "openjpeg")]
pub mod openjpeg;

/// The first twelve bytes of a JP2 file: its signature box.
pub const JP2_SIGNATURE: &[u8] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";

/// Heap use over a stretch of time: allocation calls (a reallocation counts
/// as one), the bytes they asked for, and the bytes among those asked for
/// zeroed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapUse {
    /// Allocation and reallocation calls.
    pub calls: u64,
    /// Bytes asked for.
    pub bytes: u64,
    /// Bytes asked for zeroed.
    pub zeroed: u64,
}

impl Add for HeapUse {
    type Output = HeapUse;

    fn add(self, rhs: HeapUse) -> HeapUse {
        HeapUse {
            calls: self.calls + rhs.calls,
            bytes: self.bytes + rhs.bytes,
            zeroed: self.zeroed + rhs.zeroed,
        }
    }
}

impl Sub for HeapUse {
    type Output = HeapUse;

    /// The use between an earlier reading and this one.
    fn sub(self, rhs: HeapUse) -> HeapUse {
        let earlier = rhs;
        HeapUse {
            calls: self.calls.saturating_sub(earlier.calls),
            bytes: self.bytes.saturating_sub(earlier.bytes),
            zeroed: self.zeroed.saturating_sub(earlier.zeroed),
        }
    }
}

/// A decoded image: interleaved 8-bit samples, one per component, row after
/// row with no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// Width in samples.
    pub width: u32,
    /// Height in rows.
    pub height: u32,
    /// Samples per pixel: the number of components.
    pub channels: u32,
    /// `width * height * channels` samples.
    pub data: Vec<u8>,
}

/// How far apart two decodes of the same image are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Difference {
    /// The largest difference between two samples.
    pub max: u8,
    /// Peak signal-to-noise ratio in dB, infinite where the decodes match.
    pub psnr: f64,
}

impl Pixels {
    /// Compares two decodes sample by sample, or gives `None` where their
    /// shapes differ.
    #[must_use]
    pub fn difference(&self, other: &Pixels) -> Option<Difference> {
        let same_shape = (self.width, self.height, self.channels)
            == (other.width, other.height, other.channels)
            && self.data.len() == other.data.len();
        if !same_shape {
            return None;
        }
        let mut max = 0;
        let mut sum = 0u64;
        for (&a, &b) in self.data.iter().zip(&other.data) {
            let d = a.abs_diff(b);
            max = max.max(d);
            sum += u64::from(d) * u64::from(d);
        }
        let psnr = if sum == 0 {
            f64::INFINITY
        } else {
            let mse = sum as f64 / self.data.len() as f64;
            10.0 * (255.0 * 255.0 / mse).log10()
        };
        Some(Difference { max, psnr })
    }
}

/// A reference decoder.
pub trait Decoder {
    /// The reference's name, for reports.
    fn name(&self) -> &str;

    /// Decodes `data` with `reduce` resolution levels discarded.
    ///
    /// # Errors
    ///
    /// Whatever the reference refuses or fails on.
    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error>;

    /// Decodes as [`decode`](Self::decode) does, for timing: a decoder that
    /// keeps its output between decodes need not hand it out.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode).
    fn decode_quietly(&mut self, data: &[u8], reduce: u8) -> Result<(), Error> {
        self.decode(data, reduce).map(drop)
    }

    /// Spreads the decodes that follow over `threads` threads, and says
    /// whether it can.
    ///
    /// A reference decodes on one thread until it is asked for more, and
    /// any can be asked for one. Where this gives `false`, the decodes that
    /// follow run on one thread.
    fn set_threads(&mut self, threads: usize) -> bool {
        threads == 1
    }
}

/// Why a reference did not decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(data: Vec<u8>) -> Pixels {
        Pixels {
            width: 2,
            height: 1,
            channels: 1,
            data,
        }
    }

    #[test]
    fn identical_decodes_have_infinite_psnr() {
        let d = pixels(vec![3, 4]).difference(&pixels(vec![3, 4])).unwrap();
        assert_eq!(d.max, 0);
        assert!(d.psnr.is_infinite());
    }

    #[test]
    fn difference_reports_the_largest_error() {
        let d = pixels(vec![0, 10]).difference(&pixels(vec![1, 7])).unwrap();
        assert_eq!(d.max, 3);
        let mse = f64::midpoint(1.0, 9.0);
        assert!((d.psnr - 10.0 * (65025.0 / mse).log10()).abs() < 1e-9);
    }

    #[test]
    fn different_shapes_do_not_compare() {
        let tall = Pixels {
            width: 1,
            height: 2,
            channels: 1,
            data: vec![0, 0],
        };
        assert_eq!(pixels(vec![0, 0]).difference(&tall), None);
    }
}
