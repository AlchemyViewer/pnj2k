//! Restricted ICC profiles (T.800 I.3.2 and J.8): the monochrome and
//! three-component matrix-based input and display profiles of ISO 15076-1,
//! read from a JP2 file's colour specification box.
//!
//! A profile is a 128-byte header, a tag table and the tags' data. Only
//! what such a profile's transform to the profile connection space needs
//! is read: the header's class, colour space and connection space, and the
//! grey or the red, green and blue tone reproduction curves and colorants.
//! Every offset and length is checked against the profile's bytes. A
//! profile that also holds a transform by lookup tables for rendering
//! intent 0, which colour management would use in their place, is refused
//! rather than converted otherwise than it would be.

use crate::Error;

/// The most entries a curve's table may hold. ISO 15076-1 bounds a table
/// only by its tag's size; this bounds what one profile can make a decode
/// hold.
const MAX_TABLE: usize = 1 << 16;

/// A tone reproduction curve: device values in [0, 1] to linear ones.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Curve {
    /// The identity: a `curv` tag of no entries.
    Identity,
    /// `x^gamma`.
    Gamma(f64),
    /// Entries spaced evenly over [0, 1], each in [0, 1], at least two,
    /// interpolated linearly (J.8.1.2).
    Table(Vec<f64>),
    /// A `para` tag: one of ISO 15076-1's five parametric functions, its
    /// type and its parameters g, a, b, c, d, e and f, those it lacks 0.
    Parametric(u16, [f64; 7]),
}

impl Curve {
    /// The linear value of device value `x`, clipped to [0, 1] on both
    /// sides, as T.800 I.5.3.3 has values outside a curve's range clipped.
    /// A value no function defines, a power of a negative base, is 0.
    pub(crate) fn eval(&self, x: f64) -> f64 {
        let x = clip(x);
        let y = match self {
            Curve::Identity => x,
            Curve::Gamma(g) => x.powf(*g),
            Curve::Table(t) => {
                let last = t.len() - 1;
                let at = x * last as f64;
                // `at` lies in [0, last]; the floor is an index of `t`.
                let i = (at as usize).min(last - 1);
                let frac = at - i as f64;
                t[i] + (t[i + 1] - t[i]) * frac
            }
            Curve::Parametric(kind, [g, a, b, c, d, e, f]) => {
                let power = |base: f64| base.max(0.0).powf(*g);
                match kind {
                    0 => x.powf(*g),
                    1 if *a != 0.0 && x >= -b / a => power(a * x + b),
                    1 => 0.0,
                    2 if *a != 0.0 && x >= -b / a => power(a * x + b) + c,
                    2 => *c,
                    3 if x >= *d => power(a * x + b),
                    3 => c * x,
                    _ if x >= *d => power(a * x + b) + e,
                    _ => c * x + f,
                }
            }
        };
        clip(y)
    }
}

/// `v` clipped to [0, 1], and 0 where it is not a number.
fn clip(v: f64) -> f64 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// A restricted profile's transform from device values to the profile
/// connection space, XYZ under D50.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Profile {
    /// A monochrome profile: the grey curve gives the luminance, Y.
    Grey(Curve),
    /// A three-component matrix-based profile: the curves give linear red,
    /// green and blue, and the colorants, the matrix's columns, their XYZ.
    Matrix {
        curves: [Curve; 3],
        colorants: [[f64; 3]; 3],
    },
}

/// What a profile that cannot be read fails with. The header keeps no
/// box's offset, so none is named.
fn invalid() -> Error {
    Error::Invalid {
        what: "ICC profile",
        offset: 0,
    }
}

/// What a profile outside T.800 I.3.2's restricted set fails with.
const UNRESTRICTED: Error = Error::Unsupported(
    "ICC profiles other than the monochrome and three-component matrix-based input and display profiles of T.800 I.3.2",
);

/// The tags of a transform by lookup tables for rendering intent 0, each
/// way: from the device to the connection space (AToB0, and DToB0 in
/// floating point) and back. ISO 15076-1 has colour management use them
/// in place of a profile's curves and matrix, which are all a restricted
/// profile's transform is (T.800 I.3.2, J.8).
const TABLES: [&[u8; 4]; 4] = [b"A2B0", b"B2A0", b"D2B0", b"B2D0"];

/// What a profile of a transform by lookup tables fails with: converted
/// by its curves and matrix alone, it would not give what colour
/// management gives.
const TABLED: Error = Error::Unsupported(
    "ICC profiles of a lookup-table transform (an A2B0, B2A0, D2B0 or B2D0 tag), which colour management uses in place of the curves and matrix",
);

fn u16_at(p: &[u8], at: usize) -> Option<u16> {
    let b = p.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(p: &[u8], at: usize) -> Option<u32> {
    let b = p.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// An s15Fixed16Number.
fn fixed_at(p: &[u8], at: usize) -> Option<f64> {
    u32_at(p, at).map(|v| f64::from(v as i32) / 65536.0)
}

/// Reads a restricted profile.
///
/// # Errors
///
/// [`Error::Invalid`] where the profile's header, tag table or tags do not
/// fit its bytes or hold what their types need; [`Error::Unsupported`]
/// for a profile of another class, colour space or connection space,
/// without the tags its class needs, or with a transform by lookup tables
/// beside them ([`TABLES`]); [`Error::LimitExceeded`] for a curve
/// table of more than 65,536 entries; [`Error::OutOfMemory`] if a curve
/// table cannot be allocated.
pub(crate) fn parse(bytes: &[u8]) -> Result<Profile, Error> {
    read(bytes, true)
}

/// Whether `bytes` is a profile of T.800 I.3.2's restricted set, as
/// Table I.9 has a JP2 file's method 2 give one: of a class, colour space
/// and connection space it allows, with the tags its class needs, each
/// readable. A transform by lookup tables beside them, which
/// [`parse`] refuses to convert by them, is no fault of the profile's
/// (ISO 15076-1 lets such a profile hold one), and nor is a curve table
/// past [`MAX_TABLE`].
pub(crate) fn restricted(bytes: &[u8]) -> bool {
    !matches!(
        read(bytes, false),
        Err(Error::Invalid { .. } | Error::Unsupported(_))
    )
}

/// Reads a restricted profile, refusing one of a transform by lookup
/// tables where `tables_refused`.
fn read(bytes: &[u8], tables_refused: bool) -> Result<Profile, Error> {
    let size = u32_at(bytes, 0).ok_or_else(invalid)? as usize;
    if size < 132 || size > bytes.len() {
        return Err(invalid());
    }
    let p = &bytes[..size];
    let class = &p[12..16];
    let space = &p[16..20];
    let pcs = &p[20..24];
    if !matches!(class, b"scnr" | b"mntr") || pcs != b"XYZ " {
        return Err(UNRESTRICTED);
    }
    let count = u32_at(p, 128).ok_or_else(invalid)? as usize;
    if count > (size - 132) / 12 {
        return Err(invalid());
    }
    let (table, _) = p[132..132 + 12 * count].as_chunks::<12>();
    if tables_refused
        && table
            .iter()
            .any(|t| TABLES.iter().any(|sig| t.starts_with(*sig)))
    {
        return Err(TABLED);
    }
    // The first tag of each signature, as its data.
    let tag = |sig: &[u8; 4]| -> Result<Option<&[u8]>, Error> {
        for i in 0..count {
            let at = 132 + 12 * i;
            if &p[at..at + 4] != sig {
                continue;
            }
            let offset = u32_at(p, at + 4).ok_or_else(invalid)? as usize;
            let len = u32_at(p, at + 8).ok_or_else(invalid)? as usize;
            let end = offset.checked_add(len).ok_or_else(invalid)?;
            return p.get(offset..end).map(Some).ok_or_else(invalid);
        }
        Ok(None)
    };
    match space {
        b"GRAY" => {
            let grey = tag(b"kTRC")?.ok_or(UNRESTRICTED)?;
            Ok(Profile::Grey(curve(grey)?))
        }
        b"RGB " => {
            let mut curves = [Curve::Identity, Curve::Identity, Curve::Identity];
            let mut colorants = [[0.0; 3]; 3];
            let sigs = [(b"rTRC", b"rXYZ"), (b"gTRC", b"gXYZ"), (b"bTRC", b"bXYZ")];
            for (i, (trc, xyz)) in sigs.into_iter().enumerate() {
                curves[i] = curve(tag(trc)?.ok_or(UNRESTRICTED)?)?;
                let column = colorant(tag(xyz)?.ok_or(UNRESTRICTED)?)?;
                // ICC colorant tags are matrix columns. This array stores rows
                // first.
                for (row, v) in column.into_iter().enumerate() {
                    colorants[row][i] = v;
                }
            }
            Ok(Profile::Matrix { curves, colorants })
        }
        _ => Err(UNRESTRICTED),
    }
}

/// An `XYZ ` tag's first XYZ number.
fn colorant(t: &[u8]) -> Result<[f64; 3], Error> {
    if t.get(..4) != Some(b"XYZ ") {
        return Err(invalid());
    }
    let x = fixed_at(t, 8).ok_or_else(invalid)?;
    let y = fixed_at(t, 12).ok_or_else(invalid)?;
    let z = fixed_at(t, 16).ok_or_else(invalid)?;
    Ok([x, y, z])
}

/// A `curv` or `para` tag.
fn curve(t: &[u8]) -> Result<Curve, Error> {
    match t.get(..4) {
        Some(b"curv") => {
            let n = u32_at(t, 8).ok_or_else(invalid)? as usize;
            let entries = t.get(12..).unwrap_or_default();
            if n > entries.len() / 2 {
                return Err(invalid());
            }
            match n {
                0 => Ok(Curve::Identity),
                // A u8Fixed8Number.
                1 => Ok(Curve::Gamma(f64::from(u16_at(t, 12).unwrap_or(0)) / 256.0)),
                _ if n > MAX_TABLE => Err(Error::LimitExceeded {
                    what: "ICC curve table entries",
                    value: n as u64,
                    limit: MAX_TABLE as u64,
                }),
                _ => {
                    let (pairs, _) = entries.as_chunks::<2>();
                    let mut table = Vec::new();
                    table.try_reserve_exact(n)?;
                    table.extend(
                        pairs[..n]
                            .iter()
                            .map(|&b| f64::from(u16::from_be_bytes(b)) / 65535.0),
                    );
                    Ok(Curve::Table(table))
                }
            }
        }
        Some(b"para") => {
            let kind = u16_at(t, 8).ok_or_else(invalid)?;
            let params = match kind {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => return Err(invalid()),
            };
            let mut v = [0.0; 7];
            for (i, slot) in v.iter_mut().take(params).enumerate() {
                *slot = fixed_at(t, 12 + 4 * i).ok_or_else(invalid)?;
            }
            Ok(Curve::Parametric(kind, v))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tag of `kind` holding `body` after its reserved bytes.
    pub(crate) fn tag_data(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut t = kind.to_vec();
        t.extend_from_slice(&[0; 4]);
        t.extend_from_slice(body);
        t
    }

    pub(crate) fn xyz(x: f64, y: f64, z: f64) -> Vec<u8> {
        let mut body = Vec::new();
        for v in [x, y, z] {
            body.extend_from_slice(&((v * 65536.0).round() as i32).to_be_bytes());
        }
        tag_data(b"XYZ ", &body)
    }

    pub(crate) fn gamma(g: f64) -> Vec<u8> {
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend_from_slice(&((g * 256.0).round() as u16).to_be_bytes());
        tag_data(b"curv", &body)
    }

    /// A profile of `class` and `space` holding `tags`.
    pub(crate) fn profile(
        class: &[u8; 4],
        space: &[u8; 4],
        tags: &[(&[u8; 4], Vec<u8>)],
    ) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p[12..16].copy_from_slice(class);
        p[16..20].copy_from_slice(space);
        p[20..24].copy_from_slice(b"XYZ ");
        p[36..40].copy_from_slice(b"acsp");
        p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut offset = 132 + 12 * tags.len();
        let mut data = Vec::new();
        for (sig, t) in tags {
            p.extend_from_slice(*sig);
            p.extend_from_slice(&(offset as u32).to_be_bytes());
            p.extend_from_slice(&(t.len() as u32).to_be_bytes());
            data.extend_from_slice(t);
            offset += t.len();
        }
        p.extend(data);
        let size = p.len() as u32;
        p[..4].copy_from_slice(&size.to_be_bytes());
        p
    }

    #[test]
    fn a_monochrome_profile_gives_its_grey_curve() {
        let p = profile(b"scnr", b"GRAY", &[(b"kTRC", gamma(1.8))]);
        assert_eq!(parse(&p), Ok(Profile::Grey(Curve::Gamma(461.0 / 256.0))));
        let p = profile(b"mntr", b"GRAY", &[(b"kTRC", tag_data(b"curv", &[0; 4]))]);
        assert_eq!(parse(&p), Ok(Profile::Grey(Curve::Identity)));
    }

    #[test]
    fn a_matrix_profile_gives_its_curves_and_colorants() {
        let p = profile(
            b"scnr",
            b"RGB ",
            &[
                (b"rXYZ", xyz(0.5, 0.25, 0.0)),
                (b"gXYZ", xyz(0.25, 0.75, 0.125)),
                (b"bXYZ", xyz(0.125, 0.0, 0.75)),
                (b"rTRC", gamma(2.0)),
                (b"gTRC", gamma(2.0)),
                (
                    b"bTRC",
                    tag_data(b"curv", &[0, 0, 0, 3, 0, 0, 0x80, 0, 0xFF, 0xFF]),
                ),
            ],
        );
        let Ok(Profile::Matrix { curves, colorants }) = parse(&p) else {
            panic!("{:?}", parse(&p));
        };
        assert_eq!(
            colorants,
            [[0.5, 0.25, 0.125], [0.25, 0.75, 0.0], [0.0, 0.125, 0.75]]
        );
        assert_eq!(curves[0], Curve::Gamma(2.0));
        assert_eq!(curves[2].eval(0.25), 0.5 * 32768.0 / 65535.0);
        assert_eq!(curves[2].eval(1.0), 1.0);
    }

    #[test]
    fn curves_clip_and_interpolate() {
        let t = Curve::Table(vec![0.0, 0.5, 1.0]);
        assert_eq!(t.eval(-1.0), 0.0);
        assert_eq!(t.eval(0.75), 0.75);
        assert_eq!(t.eval(2.0), 1.0);
        assert_eq!(Curve::Gamma(2.0).eval(0.5), 0.25);
        // sRGB's curve as a type 3 parametric function.
        let srgb = Curve::Parametric(
            3,
            [
                2.4,
                1.0 / 1.055,
                0.055 / 1.055,
                1.0 / 12.92,
                0.04045,
                0.0,
                0.0,
            ],
        );
        assert!((srgb.eval(0.5) - 0.214_041).abs() < 1e-6);
        assert_eq!(srgb.eval(0.02), 0.02 / 12.92);
        // A negative base gives 0, not a NaN.
        let odd = Curve::Parametric(1, [0.5, -1.0, 0.5, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(odd.eval(0.9), 0.0);
        assert_eq!(Curve::Parametric(0, [f64::NAN; 7]).eval(0.5), 0.0);
    }

    #[test]
    fn profiles_outside_the_restricted_set_are_refused() {
        let grey = [(b"kTRC", gamma(1.0))];
        for (class, space) in [(b"prtr", b"GRAY"), (b"scnr", b"CMYK"), (b"link", b"RGB ")] {
            let p = profile(class, space, &grey);
            assert_eq!(parse(&p), Err(UNRESTRICTED));
        }
        let mut lab = profile(b"scnr", b"GRAY", &grey);
        lab[20..24].copy_from_slice(b"Lab ");
        assert_eq!(parse(&lab), Err(UNRESTRICTED));
        // A matrix profile without its blue colorant.
        let p = profile(
            b"scnr",
            b"RGB ",
            &[
                (b"rXYZ", xyz(1.0, 0.0, 0.0)),
                (b"gXYZ", xyz(0.0, 1.0, 0.0)),
                (b"rTRC", gamma(1.0)),
                (b"gTRC", gamma(1.0)),
                (b"bTRC", gamma(1.0)),
            ],
        );
        assert_eq!(parse(&p), Err(UNRESTRICTED));
    }

    /// A profile of a transform by lookup tables for rendering intent 0,
    /// either way, beside its curves and matrix, is refused: colour
    /// management would convert by the tables. Tables of other intents
    /// leave intent 0 to the curves and matrix.
    #[test]
    fn profiles_of_lookup_tables_are_refused() {
        let lut = || tag_data(b"mAB ", &[3, 3, 0, 0, 0, 0, 0, 0]);
        let matrix = |extra: &[u8; 4]| {
            profile(
                b"mntr",
                b"RGB ",
                &[
                    (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
                    (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
                    (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
                    (b"rTRC", gamma(2.2)),
                    (b"gTRC", gamma(2.2)),
                    (b"bTRC", gamma(2.2)),
                    (extra, lut()),
                ],
            )
        };
        for sig in TABLES {
            assert_eq!(parse(&matrix(sig)), Err(TABLED), "{sig:?}");
            let grey = profile(b"scnr", b"GRAY", &[(sig, lut()), (b"kTRC", gamma(1.8))]);
            assert_eq!(parse(&grey), Err(TABLED), "{sig:?}");
        }
        for sig in [b"A2B1", b"B2A2", b"desc"] {
            assert!(matches!(parse(&matrix(sig)), Ok(Profile::Matrix { .. })));
        }
    }

    #[test]
    fn damaged_profiles_are_invalid() {
        let good = profile(b"scnr", b"GRAY", &[(b"kTRC", gamma(1.8))]);
        // Its size past its bytes, or below a header and tag count.
        assert_eq!(parse(&good[..good.len() - 1]), Err(invalid()));
        let mut small = good.clone();
        small[..4].copy_from_slice(&100u32.to_be_bytes());
        assert_eq!(parse(&small), Err(invalid()));
        assert_eq!(parse(&[]), Err(invalid()));
        // More tags than the profile has room for.
        let mut many = good.clone();
        many[128..132].copy_from_slice(&3u32.to_be_bytes());
        assert_eq!(parse(&many), Err(invalid()));
        // A tag past the profile's end.
        let mut past = good.clone();
        past[140..144].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(parse(&past), Err(invalid()));
        // A table longer than its tag.
        let p = profile(
            b"scnr",
            b"GRAY",
            &[(b"kTRC", tag_data(b"curv", &[0, 0, 0, 3, 0, 0, 0xFF]))],
        );
        assert_eq!(parse(&p), Err(invalid()));
        // A curve of another type, and a parametric curve short of its
        // parameters or of an unknown function.
        let p = profile(b"scnr", b"GRAY", &[(b"kTRC", xyz(1.0, 1.0, 1.0))]);
        assert_eq!(parse(&p), Err(invalid()));
        let p = profile(
            b"scnr",
            b"GRAY",
            &[(b"kTRC", tag_data(b"para", &[0, 3, 0, 0, 0, 1, 0, 0]))],
        );
        assert_eq!(parse(&p), Err(invalid()));
        let p = profile(
            b"scnr",
            b"GRAY",
            &[(b"kTRC", tag_data(b"para", &[0, 5, 0, 0, 0, 1, 0, 0]))],
        );
        assert_eq!(parse(&p), Err(invalid()));
    }
}
