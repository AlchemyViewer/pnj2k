//! A JPH file's parameterised colour space (T.814 D.4.3): the code points
//! of Rec. ITU-T H.273 for colour primaries, transfer characteristics,
//! matrix coefficients and range, converted to sRGB.
//!
//! A sample's code value comes to a signal between 0 and 1, or about 0
//! for a colour difference, by its range (H.273 8.3): over the whole of
//! the code values, or the narrow range of video, 16 to 235 of 256 for
//! luma and red, green and blue, and 16 to 240 about 128 for colour
//! differences. The matrix coefficients give red, green and blue from
//! luma and colour differences; the transfer characteristics, inverted,
//! give linear light; and the primaries, with their white adapted to
//! sRGB's D65 by Bradford's method where it is another, give linear sRGB,
//! which IEC 61966-2-1's curve encodes.
//!
//! The spaces converted are those that say what a standard dynamic range
//! display shows. High dynamic range transfers (SMPTE ST 2084, ARIB
//! STD-B67), which need a rendering to it that no standard gives, the
//! logarithmic ones, constant luminance and the other matrices that are
//! not a luma and two differences from it, and code points H.273 leaves
//! unspecified or reserved are unsupported.

use super::{BRADFORD, D65, Matrix, XYZ_TO_SRGB, apply, invert, mul};
use crate::Error;

/// A transfer characteristic: how a signal comes from linear light.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Transfer {
    /// A power law below a linear toe: `scale * l^power - (scale - 1)`
    /// from `knee` up, `slope * l` below it.
    Curve {
        scale: f64,
        power: f64,
        knee: f64,
        slope: f64,
    },
    /// The signal is linear light to the power of one over this.
    Gamma(f64),
    Linear,
    /// IEC 61966-2-1's, which the output takes too: nothing to undo where
    /// the primaries are sRGB's as well.
    Srgb,
}

impl Transfer {
    /// Linear light of signal `v`.
    fn linear(self, v: f64) -> f64 {
        // An odd extension below zero, where a matrix or a narrow range
        // puts a signal: clipped once it is sRGB's.
        let (sign, v) = (v.signum(), v.abs());
        sign * match self {
            Self::Curve {
                scale,
                power,
                knee,
                slope,
            } => {
                if v < slope * knee {
                    v / slope
                } else {
                    ((v + scale - 1.0) / scale).powf(1.0 / power)
                }
            }
            Self::Gamma(g) => v.powf(g),
            Self::Linear => v,
            Self::Srgb => {
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
        }
    }
}

/// A parameterised colour space, as its conversion to sRGB uses it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cicp {
    /// The colours it reads: red, green and blue or luma and two colour
    /// differences, or one channel of luma alone.
    pub(crate) colours: usize,
    /// The luma weights of red and blue, where the channels are luma and
    /// colour differences.
    luma: Option<(f64, f64)>,
    full_range: bool,
    transfer: Transfer,
    /// From the primaries' linear light to linear sRGB, where they are
    /// not sRGB's own.
    to_srgb: Option<Matrix>,
}

/// The chromaticities of red, green, blue and white of ColourPrimaries
/// `code` (H.273 Table 2).
fn chromaticities(code: u16) -> Option<[(f64, f64); 4]> {
    const D65_XY: (f64, f64) = (0.3127, 0.3290);
    const C: (f64, f64) = (0.310, 0.316);
    Some(match code {
        1 => [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060), D65_XY],
        4 => [(0.67, 0.33), (0.21, 0.71), (0.14, 0.08), C],
        5 => [(0.64, 0.33), (0.29, 0.60), (0.15, 0.06), D65_XY],
        6 | 7 => [(0.630, 0.340), (0.310, 0.595), (0.155, 0.070), D65_XY],
        8 => [(0.681, 0.319), (0.243, 0.692), (0.145, 0.049), C],
        9 => [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046), D65_XY],
        11 => [
            (0.680, 0.320),
            (0.265, 0.690),
            (0.150, 0.060),
            (0.314, 0.351),
        ],
        12 => [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060), D65_XY],
        22 => [(0.630, 0.340), (0.295, 0.605), (0.155, 0.077), D65_XY],
        _ => return None,
    })
}

/// XYZ of chromaticity `(x, y)` at a luminance of 1.
fn xyz((x, y): (f64, f64)) -> [f64; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// The matrix from linear light of primaries `c` to XYZ under their own
/// white: each primary's XYZ scaled so that the three together are the
/// white.
fn primaries_to_xyz(c: &[(f64, f64); 4]) -> Matrix {
    let [r, g, b] = [xyz(c[0]), xyz(c[1]), xyz(c[2])];
    let columns = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let scale = apply(&invert(&columns), xyz(c[3]));
    columns.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]])
}

impl Cicp {
    /// The conversion of H.273's code points, for an image of one colour
    /// channel where `grey` says so and of three otherwise.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for code points outside those the module
    /// converts.
    pub(crate) fn new(
        primaries: u16,
        transfer: u16,
        matrix: u16,
        full_range: bool,
        grey: bool,
    ) -> Result<Self, Error> {
        let unsupported = |what| Err(Error::Unsupported(what));
        let Some(chromaticities) = chromaticities(primaries) else {
            return unsupported("parameterised colour primaries (T.814 D.4.3)");
        };
        let transfer = match transfer {
            // Rec. ITU-R BT.709's, which BT.601, BT.2020 and IEC
            // 61966-2-4 share.
            1 | 6 | 11 | 14 | 15 => Transfer::Curve {
                scale: 1.099,
                power: 0.45,
                knee: 0.018,
                slope: 4.5,
            },
            4 => Transfer::Gamma(2.2),
            5 => Transfer::Gamma(2.8),
            7 => Transfer::Curve {
                scale: 1.1115,
                power: 0.45,
                knee: 0.0228,
                slope: 4.0,
            },
            8 => Transfer::Linear,
            13 => Transfer::Srgb,
            _ => return unsupported("parameterised transfer characteristics (T.814 D.4.3)"),
        };
        let to_xyz = primaries_to_xyz(&chromaticities);
        let luma = match matrix {
            0 => None,
            1 => Some((0.2126, 0.0722)),
            4 => Some((0.30, 0.11)),
            5 | 6 => Some((0.299, 0.114)),
            7 => Some((0.212, 0.087)),
            9 => Some((0.2627, 0.0593)),
            // Derived from the primaries: the luminance of red and blue.
            12 => Some((to_xyz[1][0], to_xyz[1][2])),
            _ => return unsupported("parameterised matrix coefficients (T.814 D.4.3)"),
        };
        // sRGB's primaries and white are BT.709's.
        let to_srgb = (primaries != 1).then(|| {
            let white = xyz(chromaticities[3]);
            let (src, dst) = (apply(&BRADFORD, white), apply(&BRADFORD, D65));
            let scale = [
                [dst[0] / src[0], 0.0, 0.0],
                [0.0, dst[1] / src[1], 0.0],
                [0.0, 0.0, dst[2] / src[2]],
            ];
            let adapt = mul(&invert(&BRADFORD), &mul(&scale, &BRADFORD));
            mul(&XYZ_TO_SRGB, &mul(&adapt, &to_xyz))
        });
        Ok(Self {
            colours: if grey { 1 } else { 3 },
            luma: if grey { None } else { luma },
            full_range,
            transfer,
            to_srgb,
        })
    }

    /// Whether the samples are sRGB's already, or its greyscale's: its
    /// transfer, its primaries, no matrix and the whole range.
    pub(crate) fn is_srgb(&self) -> bool {
        self.transfer == Transfer::Srgb
            && self.to_srgb.is_none()
            && self.luma.is_none()
            && self.full_range
    }

    /// What takes a code value of channel `c`, of `precision` bits, to
    /// its signal: the code value of a signal of zero, and the code
    /// values a signal of one lies above it (H.273 8.3).
    pub(crate) fn range(&self, c: usize, precision: u8) -> (f64, f64) {
        let depth = f64::from(precision);
        let difference = self.luma.is_some() && c > 0;
        let (zero, one) = match (self.full_range, difference) {
            (true, false) => (0.0, depth.exp2() - 1.0),
            (true, true) => ((depth - 1.0).exp2(), depth.exp2() - 1.0),
            (false, false) => (16.0 * (depth - 8.0).exp2(), 219.0 * (depth - 8.0).exp2()),
            (false, true) => (128.0 * (depth - 8.0).exp2(), 224.0 * (depth - 8.0).exp2()),
        };
        (zero, one)
    }

    /// sRGB's values, not yet clipped to it, of the three channels'
    /// signals at one sample: red, green and blue, or luma and the two
    /// colour differences.
    pub(crate) fn srgb(&self, signal: [f64; 3]) -> [f64; 3] {
        let rgb = match self.luma {
            None => signal,
            Some((kr, kb)) => {
                let [y, cb, cr] = signal;
                let r = y + 2.0 * (1.0 - kr) * cr;
                let b = y + 2.0 * (1.0 - kb) * cb;
                [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
            }
        };
        // sRGB's transfer over sRGB's primaries is the output's own.
        if self.transfer == Transfer::Srgb && self.to_srgb.is_none() {
            return rgb;
        }
        let linear = rgb.map(|v| self.transfer.linear(v));
        let linear = self.to_srgb.map_or(linear, |m| apply(&m, linear));
        linear.map(super::encode_srgb)
    }

    /// sRGB's greyscale value of a luma signal.
    pub(crate) fn grey(&self, signal: f64) -> f64 {
        if self.transfer == Transfer::Srgb {
            signal
        } else {
            super::encode_srgb(self.transfer.linear(signal))
        }
    }
}
