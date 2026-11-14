//! Converts JP2 channels to sRGB after palette lookup and channel mapping.
//! Uses the first colour specification box, as T.800 I.3.3 requires. See
//! also T.800 I.3 and the reader tests in ITU-T T.803 Annex G.
//!
//! Sample values map to the colour space using I.5.3.3. Unsigned p-bit
//! samples span [0, 2^p - 1]. Signed samples span [0, 2^(p-1) - 1] from the
//! colour space's zero. The inverse IEC 61966-2-1 Amd 1 matrix converts sYCC
//! to sRGB.
//!
//! A three-component restricted ICC profile applies its curves and matrix
//! to produce XYZ under D50. Bradford adaptation converts to D65, then the
//! IEC 61966-2-1 matrix and curve produce sRGB. A monochrome profile's grey
//! curve gives luminance, which the sRGB curve encodes. See J.8.3.
//! Arithmetic uses `f64`, with one final rounding to the output depth.

mod icc;

use crate::output::{self, Plane, Samples};
use crate::{Colour, Error, Jp2Header};

pub(crate) use icc::Curve;

/// How an image's colour channels convert to sRGB.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Conversion {
    /// Nothing says what the channels are: a raw codestream, or a JP2 file
    /// with no colour specification box. They are left as they are.
    Unspecified,
    /// sRGB (three colours) or the greyscale of T.800 Table I.10 (one),
    /// which need no conversion.
    Srgb(usize),
    /// sYCC: Y, Cb and Cr.
    Sycc,
    /// A restricted ICC profile.
    Icc(Box<icc::Profile>),
}

/// The value of sYCC's chroma channels where they carry no colour, on its
/// scale of 0 to 255 (T.800 Table I.10, IEC 61966-2-1 Amd 1).
const CHROMA_ZERO: f64 = 128.0 / 255.0;

/// The luma weights of red and blue in IEC 61966-2-1 Amd 1's sYCC; green
/// takes the rest.
const KR: f64 = 0.299;
const KB: f64 = 0.114;

/// The ICC profile connection space's white, D50 as ISO 15076-1 gives it.
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// sRGB's white, D65 as IEC 61966-2-1 gives it.
const D65: [f64; 3] = [0.9505, 1.0, 1.0890];

/// IEC 61966-2-1's matrix from XYZ under D65 to linear sRGB.
const XYZ_TO_SRGB: [[f64; 3]; 3] = [
    [3.2406, -1.5372, -0.4986],
    [-0.9689, 1.8758, 0.0415],
    [0.0557, -0.2040, 1.0570],
];

/// The Bradford cone response matrix.
const BRADFORD: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

type Matrix = [[f64; 3]; 3];

fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn apply(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn invert(m: &Matrix) -> Matrix {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let co = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    let det = a * co[0][0] + b * co[1][0] + c * co[2][0];
    co.map(|row| row.map(|v| v / det))
}

/// The matrix from XYZ under D50, the profile connection space, to linear
/// sRGB: the Bradford adaptation to D65 without its nonlinear part, then
/// IEC 61966-2-1's matrix (T.800 J.8.3).
pub(crate) fn pcs_to_srgb() -> Matrix {
    let src = apply(&BRADFORD, D50);
    let dst = apply(&BRADFORD, D65);
    let scale = [
        [dst[0] / src[0], 0.0, 0.0],
        [0.0, dst[1] / src[1], 0.0],
        [0.0, 0.0, dst[2] / src[2]],
    ];
    let adapt = mul(&invert(&BRADFORD), &mul(&scale, &BRADFORD));
    mul(&XYZ_TO_SRGB, &adapt)
}

/// IEC 61966-2-1's curve from linear values to sRGB's, of `v` clipped to
/// [0, 1].
pub(crate) fn encode_srgb(v: f64) -> f64 {
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// A sample of `plane` as a number, unrounded where it is floating point.
fn value(plane: &Plane, i: usize) -> f64 {
    match &plane.samples {
        Samples::I32(v) => f64::from(v[i]),
        Samples::I64(v) => v[i] as f64,
        Samples::F32(v) => f64::from(v[i]),
        Samples::F64(v) => v[i],
    }
}

/// Maps sample `v` of a channel of `precision` bits to [0, 1] of its
/// colour space as T.800 I.5.3.3 does: unsigned over the channel's range,
/// signed from `zero`, the colour space's value for no light or no colour,
/// over its positive half.
fn normalise(v: f64, precision: u8, signed: bool, zero: f64) -> f64 {
    let p = i32::from(precision);
    if signed {
        zero + (1.0 - zero) * v / (2f64.powi(p - 1) - 1.0)
    } else {
        v / (2f64.powi(p) - 1.0)
    }
}

/// `v` in [0, 1], clipped, as an output sample of `bits` bits.
fn quantise(v: f64, bits: u32) -> i32 {
    let max = f64::from((1u32 << bits) - 1);
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    (v * max).round() as i32
}

/// A channel's samples as [0, 1] of its colour space, through `curve`
/// where there is one. Unsigned integer samples of up to 16 bits are
/// looked up in a table of every value the channel can take.
struct Channel<'a> {
    plane: &'a Plane,
    zero: f64,
    curve: Option<&'a Curve>,
    table: Vec<f64>,
}

impl<'a> Channel<'a> {
    fn new(plane: &'a Plane, zero: f64, curve: Option<&'a Curve>) -> Result<Self, Error> {
        let mut c = Channel {
            plane,
            zero,
            curve,
            table: Vec::new(),
        };
        if !plane.signed && plane.precision <= TABLE_PRECISION && plane.as_i32().is_some() {
            let n = 1usize << plane.precision;
            let mut table = output::filled(n, 0.0)?;
            for (v, slot) in table.iter_mut().enumerate() {
                *slot = c.compute(v as f64);
            }
            c.table = table;
        }
        Ok(c)
    }

    fn compute(&self, v: f64) -> f64 {
        let d = normalise(v, self.plane.precision, self.plane.signed, self.zero);
        match self.curve {
            Some(curve) => curve.eval(d),
            None => d,
        }
    }

    fn get(&self, i: usize) -> f64 {
        if let (false, Some(v)) = (self.table.is_empty(), self.plane.as_i32()) {
            // A sample outside the channel's range is clipped to it.
            let last = self.table.len() - 1;
            return self.table[(v[i].max(0) as usize).min(last)];
        }
        self.compute(value(self.plane, i))
    }
}

/// The deepest unsigned channels a conversion looks up in a table.
const TABLE_PRECISION: u8 = 16;

impl Conversion {
    /// The conversion a decode of the image `header` describes, or of a
    /// raw codestream where there is none, applies.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an enumerated colour space T.800 Table
    /// I.10 does not define, or an ICC profile outside I.3.2's restricted
    /// set; [`Error::Invalid`] for a profile that cannot be read.
    pub(crate) fn of(header: Option<&Jp2Header>) -> Result<Self, Error> {
        let Some(colour) = header.and_then(|h| h.colour.first()) else {
            return Ok(Self::Unspecified);
        };
        match colour {
            // sRGB by name, or by its code points: BT.709's primaries,
            // sRGB's transfer and no matrix, over the samples' whole range.
            Colour::Enumerated(16)
            | Colour::Parameterised {
                primaries: 1,
                transfer: 13,
                matrix: 0,
                full_range: true,
            } => Ok(Self::Srgb(3)),
            Colour::Enumerated(17) => Ok(Self::Srgb(1)),
            Colour::Enumerated(18) => Ok(Self::Sycc),
            Colour::Enumerated(_) => Err(Error::Unsupported(
                "enumerated colour spaces other than sRGB, greyscale and sYCC (T.800 Table I.10)",
            )),
            Colour::Icc(bytes) => icc::parse(bytes).map(|p| Self::Icc(Box::new(p))),
            Colour::Parameterised { .. } => Err(Error::Unsupported(
                "parameterised colour spaces other than sRGB (T.814 D.4.3)",
            )),
        }
    }

    /// The colour channels it reads: the first this many of the image's.
    pub(crate) fn colours(&self) -> usize {
        match self {
            Self::Unspecified => 0,
            Self::Srgb(n) => *n,
            Self::Sycc => 3,
            Self::Icc(p) => match **p {
                icc::Profile::Grey(_) => 1,
                icc::Profile::Matrix { .. } => 3,
            },
        }
    }

    /// Whether it leaves unsigned channels as they are.
    pub(crate) fn keeps_unsigned(&self) -> bool {
        matches!(self, Self::Unspecified | Self::Srgb(_))
    }

    /// The bytes [`convert`](Self::convert) holds beside the channels it
    /// is given: its output planes of `samples` samples each, and the
    /// tables of a channel's values, at the largest.
    pub(crate) fn bytes(&self, samples: u64) -> u64 {
        if self.keeps_unsigned() {
            // Only signed channels are made again.
            return (self.colours() as u64).saturating_mul(samples.saturating_mul(4));
        }
        let tables = 3 * (8 << TABLE_PRECISION);
        (self.colours() as u64)
            .saturating_mul(samples.saturating_mul(4))
            .saturating_add(tables)
    }

    /// Fails with [`Error::Invalid`] where an image of `channels` channels
    /// has fewer than the colour space has colours.
    pub(crate) fn check_channels(&self, channels: usize) -> Result<(), Error> {
        if channels < self.colours() {
            return Err(Error::Invalid {
                what: "JP2 colour channels",
                offset: 0,
            });
        }
        Ok(())
    }

    /// Converts the first [`colours`](Self::colours) of `planes`, the
    /// image's channels, each of the same size, to unsigned sRGB samples
    /// of `bits` bits, or of the greyscale of T.800 Table I.10 for a
    /// greyscale image. The channels after them are left as they are, and
    /// so are unsigned channels that are sRGB or greyscale already.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] where the image has fewer channels than the
    /// colour space has colours; [`Error::OutOfMemory`].
    pub(crate) fn convert(&self, planes: &mut [Plane], bits: u32) -> Result<(), Error> {
        self.check_channels(planes.len())?;
        let n = self.colours();
        let len = planes.first().map_or(0, Plane::len);
        let three = || -> Result<[Vec<i32>; 3], Error> {
            Ok([
                output::filled(len, 0)?,
                output::filled(len, 0)?,
                output::filled(len, 0)?,
            ])
        };
        let out: Vec<Vec<i32>> = match self {
            Self::Unspecified => return Ok(()),
            Self::Srgb(_) => {
                for p in &mut planes[..n] {
                    if p.signed {
                        let ch = Channel::new(p, 0.0, None)?;
                        let mut v = output::filled(len, 0)?;
                        for (i, s) in v.iter_mut().enumerate() {
                            *s = quantise(ch.get(i), bits);
                        }
                        *p = p.with_samples(v, bits);
                    }
                }
                return Ok(());
            }
            Self::Sycc => {
                let y = Channel::new(&planes[0], 0.0, None)?;
                let cb = Channel::new(&planes[1], CHROMA_ZERO, None)?;
                let cr = Channel::new(&planes[2], CHROMA_ZERO, None)?;
                // The inverse of Y = KR R + (1 - KR - KB) G + KB B, Cb = (B -
                // Y) / (2 (1 - KB)) and Cr = (R - Y) / (2 (1 - KR)).
                let kg = 1.0 - KR - KB;
                let (rv, bu) = (2.0 * (1.0 - KR), 2.0 * (1.0 - KB));
                let (gu, gv) = (KB * bu / kg, KR * rv / kg);
                let [mut r, mut g, mut b] = three()?;
                let out = r.iter_mut().zip(g.iter_mut()).zip(b.iter_mut());
                for (i, ((r, g), b)) in out.enumerate() {
                    let y = y.get(i);
                    let u = cb.get(i) - CHROMA_ZERO;
                    let v = cr.get(i) - CHROMA_ZERO;
                    *r = quantise(y + rv * v, bits);
                    *g = quantise(y - gu * u - gv * v, bits);
                    *b = quantise(y + bu * u, bits);
                }
                vec![r, g, b]
            }
            Self::Icc(p) => match &**p {
                icc::Profile::Grey(curve) => {
                    let k = Channel::new(&planes[0], 0.0, Some(curve))?;
                    let mut v = output::filled(len, 0)?;
                    for (i, s) in v.iter_mut().enumerate() {
                        *s = quantise(encode_srgb(k.get(i)), bits);
                    }
                    vec![v]
                }
                icc::Profile::Matrix { curves, colorants } => {
                    let m = mul(&pcs_to_srgb(), colorants);
                    let ch = [
                        Channel::new(&planes[0], 0.0, Some(&curves[0]))?,
                        Channel::new(&planes[1], 0.0, Some(&curves[1]))?,
                        Channel::new(&planes[2], 0.0, Some(&curves[2]))?,
                    ];
                    let [mut r, mut g, mut b] = three()?;
                    let out = r.iter_mut().zip(g.iter_mut()).zip(b.iter_mut());
                    for (i, ((r, g), b)) in out.enumerate() {
                        let [lr, lg, lb] = apply(&m, [ch[0].get(i), ch[1].get(i), ch[2].get(i)]);
                        *r = quantise(encode_srgb(lr), bits);
                        *g = quantise(encode_srgb(lg), bits);
                        *b = quantise(encode_srgb(lb), bits);
                    }
                    vec![r, g, b]
                }
            },
        };
        for (p, v) in planes.iter_mut().zip(out) {
            *p = p.with_samples(v, bits);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::icc::tests::{gamma, profile, tag_data, xyz};
    use super::*;

    fn plane(values: &[i32], precision: u8, signed: bool) -> Plane {
        Plane {
            width: values.len() as u32,
            height: 1,
            x0: 0,
            y0: 0,
            precision,
            signed,
            samples: Samples::I32(values.to_vec()),
        }
    }

    fn samples(p: &Plane) -> Vec<i64> {
        (0..p.width).map(|x| p.get(x, 0)).collect()
    }

    #[test]
    fn the_connection_space_matrix_is_t800_j7() {
        // T.800 J.8.3 (J-7) gives the matrix to four places.
        let j7 = [
            [3.1337, -1.6173, -0.4907],
            [-0.9785, 1.9162, 0.0334],
            [0.0720, -0.2290, 1.4056],
        ];
        let m = pcs_to_srgb();
        for (row, want) in m.iter().zip(j7) {
            for (v, w) in row.iter().zip(want) {
                assert!((v - w).abs() < 1e-3, "{m:?}");
            }
        }
        // D50 goes to sRGB's white.
        let white = apply(&m, D50);
        assert!(white.iter().all(|v| (v - 1.0).abs() < 1e-3), "{white:?}");
    }

    #[test]
    fn samples_round_once_to_the_output_depth() {
        assert_eq!(quantise(0.25, 8), 64);
        assert_eq!(quantise(0.25, 16), 16384);
        assert_eq!(quantise(1.0, 16), 65535);
        assert_eq!(quantise(1.5, 8), 255);
        assert_eq!(quantise(-0.1, 8), 0);
        assert_eq!(quantise(f64::NAN, 8), 0);
        assert_eq!(encode_srgb(0.002), 0.002 * 12.92);
        assert!((encode_srgb(0.5) - 0.735_357).abs() < 1e-6);
    }

    #[test]
    fn sycc_converts_by_the_inverse_matrix() {
        let mut planes = vec![
            plane(&[100, 255], 8, false),
            plane(&[150, 0], 8, false),
            plane(&[90, 255], 8, false),
            plane(&[7, 9], 8, false),
        ];
        let mut deep = planes.clone();
        Conversion::Sycc.convert(&mut planes, 8).unwrap();
        let out: Vec<_> = planes.iter().map(samples).collect();
        assert_eq!(
            out,
            [vec![47, 255], vec![120, 208], vec![139, 28], vec![7, 9]]
        );
        assert!(planes[..3].iter().all(|p| p.precision == 8 && !p.signed));
        // The same at 16 bits, rounded once.
        Conversion::Sycc.convert(&mut deep, 16).unwrap();
        assert_eq!(samples(&deep[0])[0], 12008);
        assert_eq!(samples(&deep[1])[0], 30729);
        assert_eq!(samples(&deep[2])[0], 35719);
        // Deeper channels are scaled to sYCC's 0 to 255, where the chroma
        // channels carry no colour at 128 (T.800 I.5.3.3).
        let mut wide = vec![
            plane(&[1606], 12, false),
            plane(&[2409], 12, false),
            plane(&[1445], 12, false),
        ];
        Conversion::Sycc.convert(&mut wide, 8).unwrap();
        let out: Vec<_> = wide.iter().map(samples).collect();
        assert_eq!(out, [vec![47], vec![120], vec![139]]);
    }

    #[test]
    fn signed_channels_map_from_the_zero_of_their_space() {
        // Greyscale's zero is black: negative samples are clipped to it,
        // and the positive half spans the range.
        let mut planes = vec![plane(&[-5, 0, 64, 127], 8, true), plane(&[3; 4], 8, true)];
        Conversion::Srgb(1).convert(&mut planes, 8).unwrap();
        assert_eq!(samples(&planes[0]), [0, 0, 129, 255]);
        assert!(!planes[0].signed);
        // Channels past the colours are left as they are.
        assert!(planes[1].signed);
        // Unsigned sRGB is left exactly as it is.
        let mut planes = vec![plane(&[1, 2, 3], 12, false); 3];
        let before = planes.clone();
        Conversion::Srgb(3).convert(&mut planes, 8).unwrap();
        assert_eq!(planes, before);
    }

    #[test]
    fn a_monochrome_profile_converts_through_its_curve() {
        let p = profile(b"scnr", b"GRAY", &[(b"kTRC", gamma(1.0))]);
        let conv = Conversion::Icc(Box::new(icc::parse(&p).unwrap()));
        assert_eq!(conv.colours(), 1);
        let mut planes = vec![plane(&[0, 1, 128, 255, 300], 8, false)];
        conv.convert(&mut planes, 8).unwrap();
        let want: Vec<i64> = [0.0, 1.0, 128.0, 255.0, 255.0]
            .iter()
            .map(|v: &f64| i64::from(quantise(encode_srgb(v / 255.0), 8)))
            .collect();
        assert_eq!(samples(&planes[0]), want);
        assert_eq!(samples(&planes[0])[2], 188);
    }

    /// sRGB's primaries adapted to D50, as an sRGB profile gives them, and
    /// its curve as a parametric function.
    fn srgb_profile() -> Vec<u8> {
        let curve = || {
            let mut body = vec![0, 3, 0, 0];
            for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
                body.extend_from_slice(&((v * 65536.0f64).round() as i32).to_be_bytes());
            }
            tag_data(b"para", &body)
        };
        profile(
            b"mntr",
            b"RGB ",
            &[
                (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
                (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
                (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
                (b"rTRC", curve()),
                (b"gTRC", curve()),
                (b"bTRC", curve()),
            ],
        )
    }

    #[test]
    fn an_srgb_matrix_profile_gives_back_its_input() {
        let conv = Conversion::Icc(Box::new(icc::parse(&srgb_profile()).unwrap()));
        assert_eq!(conv.colours(), 3);
        let values = [0, 1, 17, 64, 128, 200, 254, 255];
        let mut input = [Vec::new(), Vec::new(), Vec::new()];
        for &x in &values {
            for &y in &values {
                for &z in &values {
                    input[0].push(x);
                    input[1].push(y);
                    input[2].push(z);
                }
            }
        }
        let mut planes: Vec<Plane> = input.iter().map(|v| plane(v, 8, false)).collect();
        conv.convert(&mut planes, 8).unwrap();
        for (p, want) in planes.iter().zip(&input) {
            for (got, &w) in samples(p).iter().zip(want) {
                assert!((got - i64::from(w)).abs() <= 1, "{got} for {w}");
            }
        }
    }

    proptest::proptest! {
        /// A profile of any bytes, or one changed in a few, is read or
        /// refused, and converts what it reads, without a panic; every
        /// output sample lies in its depth.
        #[test]
        fn hostile_profiles_never_panic(
            flips in proptest::collection::vec((0usize..400, proptest::num::u8::ANY), 0..8),
            cut in 0usize..400,
            junk in proptest::collection::vec(proptest::num::u8::ANY, 0..200),
            grey in proptest::bool::ANY,
        ) {
            let mut p = if grey {
                profile(b"scnr", b"GRAY", &[(b"kTRC", gamma(1.8))])
            } else {
                srgb_profile()
            };
            for (i, v) in flips {
                if let Some(b) = p.get_mut(i) {
                    *b = v;
                }
            }
            p.truncate(cut.max(4));
            for bytes in [&*p, &*junk] {
                let Ok(profile) = icc::parse(bytes) else {
                    continue;
                };
                let conv = Conversion::Icc(Box::new(profile));
                let values: Vec<i32> = (-2..300).collect();
                let mut planes = vec![
                    plane(&values, 8, false),
                    plane(&values, 9, true),
                    plane(&values, 17, false),
                ];
                conv.convert(&mut planes, 16).unwrap();
                for p in &planes[..conv.colours()] {
                    proptest::prop_assert!(samples(p).iter().all(|v| (0..=65535).contains(v)));
                }
            }
        }
    }

    #[test]
    fn too_few_channels_are_invalid() {
        let mut planes = vec![plane(&[1], 8, false)];
        assert_eq!(
            Conversion::Sycc.convert(&mut planes, 8),
            Err(Error::Invalid {
                what: "JP2 colour channels",
                offset: 0
            })
        );
    }

    #[test]
    fn the_first_colour_specification_chooses_the_conversion() {
        let header = |colour: Vec<Colour>| Jp2Header {
            colour,
            ..Jp2Header::default()
        };
        assert_eq!(Conversion::of(None), Ok(Conversion::Unspecified));
        assert_eq!(
            Conversion::of(Some(&header(vec![]))),
            Ok(Conversion::Unspecified)
        );
        let sycc = header(vec![Colour::Enumerated(18), Colour::Enumerated(16)]);
        assert_eq!(Conversion::of(Some(&sycc)), Ok(Conversion::Sycc));
        let grey = header(vec![Colour::Enumerated(17), Colour::Icc(vec![1, 2])]);
        assert_eq!(Conversion::of(Some(&grey)), Ok(Conversion::Srgb(1)));
        let romm = header(vec![Colour::Enumerated(21)]);
        assert!(matches!(
            Conversion::of(Some(&romm)),
            Err(Error::Unsupported(_))
        ));
        let broken = header(vec![Colour::Icc(vec![0; 8]), Colour::Enumerated(16)]);
        assert!(matches!(
            Conversion::of(Some(&broken)),
            Err(Error::Invalid { .. })
        ));
    }
}
