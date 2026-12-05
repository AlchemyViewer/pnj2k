//! Images in and out: the pixels `decode` writes and `encode` reads, and
//! the file format an output path names.

use std::path::Path;

use crate::failure::{Failure, write_file};
use crate::{pngfile, pnm};

/// Samples to write, 8 or 16 bits each.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Samples<'a> {
    /// 8-bit samples.
    U8(&'a [u8]),
    /// 16-bit samples.
    U16(&'a [u16]),
}

/// Interleaved pixels to write, row after row with no padding.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Raster<'a> {
    /// Width in pixels.
    pub(crate) width: u32,
    /// Height in pixels.
    pub(crate) height: u32,
    /// Channels per pixel.
    pub(crate) channels: usize,
    /// The samples, `width * height * channels` of them.
    pub(crate) samples: Samples<'a>,
}

impl Raster<'_> {
    /// Bits per sample: 8 or 16.
    pub(crate) fn bits(&self) -> u32 {
        match self.samples {
            Samples::U8(_) => 8,
            Samples::U16(_) => 16,
        }
    }
}

/// The most samples per side the encoder takes from an interleaved image,
/// as the library bounds it: the tool refuses a larger PNG before
/// inflating it, and a larger size to resize to.
pub(crate) const MAX_SIDE: u32 = 1 << 15;

/// An image read for encoding: samples interleaved, row after row with no
/// padding.
#[derive(Debug)]
pub(crate) struct Input {
    /// Width in pixels.
    pub(crate) width: u32,
    /// Height in pixels.
    pub(crate) height: u32,
    /// Channels per pixel.
    pub(crate) channels: u8,
    /// The samples.
    pub(crate) samples: InputSamples,
    /// The file format it was read from.
    pub(crate) format: &'static str,
    /// Why its colour may not be sRGB's, or for one or two channels
    /// greyscale with sRGB's tone curve, the colour spaces a JP2 file is
    /// labelled with by default: a PNG's ICC profile, which is not carried,
    /// or gamma or chromaticities that are not sRGB's. `None` where the
    /// file says nothing of its colour, or says sRGB.
    pub(crate) colour_doubt: Option<&'static str>,
}

/// An image's samples as read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputSamples {
    /// 8-bit samples.
    U8(Vec<u8>),
    /// Samples of 9 to 16 bits, each below `1 << bits`.
    U16 { samples: Vec<u16>, bits: u8 },
}

impl Input {
    /// The samples, where they are 8-bit.
    #[cfg(test)]
    pub(crate) fn as_u8(&self) -> Option<&[u8]> {
        match &self.samples {
            InputSamples::U8(v) => Some(v),
            InputSamples::U16 { .. } => None,
        }
    }

    /// Bits per sample.
    pub(crate) fn bits(&self) -> u8 {
        match &self.samples {
            InputSamples::U8(_) => 8,
            InputSamples::U16 { bits, .. } => *bits,
        }
    }
}

/// An empty vector with room for `count` samples.
///
/// A count the system has no memory for is an error, where
/// `Vec::with_capacity` would abort or panic: a reader takes the count
/// from a file's header.
pub(crate) fn room_for<T>(count: usize) -> Result<Vec<T>, String> {
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(count)
        .map_err(|_| format!("no memory for {count} samples"))?;
    Ok(samples)
}

/// The image formats `decode` writes, named by the output's extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    /// PNG: grey, grey and alpha, RGB or RGBA.
    Png,
    /// Binary PGM (P5): grey.
    Pgm,
    /// Binary PPM (P6): RGB.
    Ppm,
    /// PGM or PPM, whichever the channels need.
    Pnm,
    /// PAM (P7): any number of channels.
    Pam,
}

impl OutputFormat {
    /// The format `path`'s extension names.
    pub(crate) fn from_path(path: &Path) -> Result<Self, Failure> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        Ok(match ext.as_deref() {
            Some("png") => Self::Png,
            Some("pgm") => Self::Pgm,
            Some("ppm") => Self::Ppm,
            Some("pnm") => Self::Pnm,
            Some("pam") => Self::Pam,
            _ => {
                return Err(Failure::usage(format!(
                    "{}: the extension names no format pnj2k writes; use .png, .pgm, .ppm, .pnm or .pam",
                    path.display()
                )));
            }
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Pgm => "PGM",
            Self::Ppm => "PPM",
            Self::Pnm => "PNM",
            Self::Pam => "PAM",
        }
    }

    /// Whether the format holds pixels of `channels` channels.
    fn holds(self, channels: usize) -> bool {
        match self {
            Self::Png => (1..=4).contains(&channels),
            Self::Pgm => channels == 1,
            Self::Ppm => channels == 3,
            Self::Pnm => channels == 1 || channels == 3,
            Self::Pam => channels >= 1,
        }
    }

    /// Fails where the format cannot hold pixels of `channels` channels.
    pub(crate) fn check(self, path: &Path, channels: usize) -> Result<(), Failure> {
        if self.holds(channels) {
            return Ok(());
        }
        Err(Failure::usage(format!(
            "{}: a {} file cannot hold {channels} channels per pixel; use {}",
            path.display(),
            self.name(),
            match channels {
                1 => ".png, .pgm or .pam",
                2 | 4 => ".png or .pam",
                3 => ".png, .ppm or .pam",
                _ => ".pam",
            }
        )))
    }
}

/// Writes `raster` to `path` as `format`.
pub(crate) fn write(path: &Path, format: OutputFormat, raster: &Raster<'_>) -> Result<(), Failure> {
    let bytes = match format {
        OutputFormat::Png => {
            pngfile::encode(raster).map_err(|e| Failure::failed(path, "cannot write PNG", e))?
        }
        _ => pnm::encode(raster, format == OutputFormat::Pam),
    };
    write_file(path, &bytes)
}

/// Reads the PNG, PGM, PPM or PAM image in `data`, read from `path`.
pub(crate) fn read(path: &Path, data: &[u8]) -> Result<Input, Failure> {
    let image = if pngfile::is_png(data) {
        pngfile::decode(data)
    } else if pnm::is_pnm(data) {
        pnm::decode(data)
    } else {
        Err("not a PNG, binary PGM, binary PPM or PAM file".to_owned())
    };
    image.map_err(|e| Failure::failed(path, "cannot read the image", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A count whose bytes no vector holds is an error: on a 32-bit
    /// target, that of a PGX file past 256 MiB of 8-bit samples, each
    /// read as an `i64`.
    #[test]
    fn room_no_vector_holds_is_an_error() {
        let count = isize::MAX as usize / 8 + 1;
        assert_eq!(
            room_for::<i64>(count).unwrap_err(),
            format!("no memory for {count} samples")
        );
        room_for::<u16>(usize::MAX).unwrap_err();
        assert_eq!(room_for::<u16>(3).unwrap().capacity(), 3);
    }
}
