//! Whole-plane inverse wavelet transform. Implements the reversible 5/3
//! with integers and the irreversible 9/7 with floating point. See
//! T.800 Annex F.
//!
//! A tile-component too deep for the line-based [`crate::pipeline`] uses
//! this transform, as do the other two where the colour transform joins it
//! to them; the tile's other components stay line-based. It is also the
//! line-based transform's test reference.
//! The [`kernels`] module contains scalar kernels for line-based synthesis.
//!
//! Each level interleaves its four subbands with 2D_INTERLEAVE, then
//! synthesises rows with HOR_SR and columns with VER_SR. Lines use symmetric
//! extension at both ends, as F.3.7 specifies. Reduced-resolution decoding
//! stops early and returns the LL band at the requested resolution.

pub(crate) mod kernels;
pub(crate) mod vector;

/// A sample type the wavelet synthesis runs in: `i32` and `i64` for the
/// 5/3, `f32` and `f64` for the 9/7.
pub(crate) trait Coef: Copy + Default + std::fmt::Debug + Send + 'static {
    /// Synthesises one line in place (1D_SR). `line` holds the interleaved
    /// subband samples of positions `i0..i0 + line.len()`.
    fn synthesize(line: &mut [Self], i0: u32, ext: &mut Vec<Self>);
}

/// Samples beyond each end that symmetric extension provides: enough for
/// the 9/7's four lifting steps.
pub(crate) const MARGIN: usize = 4;

/// Index `i` reflected into `lo..hi` (PSE_O, F.3.7); `hi - lo` at least 2.
///
/// An index inside the range, or one fold away from it, is found with no
/// division: a line's extension asks for sixteen of these and a row's
/// lifting for one at every step, nearly all of them such.
#[inline]
pub(crate) fn reflect(i: i64, lo: i64, hi: i64) -> i64 {
    if i >= lo {
        if i < hi {
            return i;
        }
        // Folded about the last index.
        let m = 2 * (hi - 1) - i;
        if m >= lo {
            return m;
        }
    } else {
        // Folded about the first.
        let m = 2 * lo - i;
        if m < hi {
            return m;
        }
    }
    let n = hi - lo;
    let period = 2 * (n - 1);
    let m = (i - lo).rem_euclid(period);
    lo + if m >= n { period - m } else { m }
}

/// Copies `line` into `ext` with `MARGIN` reflected samples at each end.
fn extend<T: Copy + Default>(line: &[T], ext: &mut Vec<T>) {
    let n = line.len();
    ext.clear();
    ext.resize(n + 2 * MARGIN, T::default());
    for (j, e) in ext.iter_mut().enumerate() {
        *e = line[reflect(j as i64 - MARGIN as i64, 0, n as i64) as usize];
    }
}

/// Whether position `j` of an extended line starting at `i0` holds a
/// low-pass (even) sample.
fn is_even(i0: u32, j: usize) -> bool {
    (i0 as usize + j).is_multiple_of(2)
}

macro_rules! reversible {
    ($t:ty) => {
        impl Coef for $t {
            fn synthesize(line: &mut [Self], i0: u32, ext: &mut Vec<Self>) {
                let n = line.len();
                if n == 0 {
                    return;
                }
                if n == 1 {
                    if i0 % 2 == 1 {
                        line[0] /= 2;
                    }
                    return;
                }
                extend(line, ext);
                let len = ext.len();
                // X(2n) = Y(2n) - floor((Y(2n-1) + Y(2n+1) + 2) / 4), and
                // X(2n+1) = Y(2n+1) + floor((X(2n) + X(2n+2)) / 2), wrapping
                // as the line-based kernels do: hostile code-blocks can
                // give any samples.
                for j in 1..len - 1 {
                    if is_even(i0, j) {
                        let s = ext[j - 1].wrapping_add(ext[j + 1]).wrapping_add(2) >> 2;
                        ext[j] = ext[j].wrapping_sub(s);
                    }
                }
                for j in 2..len - 2 {
                    if !is_even(i0, j) {
                        let s = ext[j - 1].wrapping_add(ext[j + 1]) >> 1;
                        ext[j] = ext[j].wrapping_add(s);
                    }
                }
                line.copy_from_slice(&ext[MARGIN..MARGIN + n]);
            }
        }
    };
}

reversible!(i32);
reversible!(i64);

// The 9/7 lifting parameters (T.800 Table F.4); [`kernels`] holds them in
// `f32`.
const ALPHA: f64 = -1.586_134_342_059_924;
const BETA: f64 = -0.052_980_118_572_961;
const GAMMA: f64 = 0.882_911_075_530_934;
const DELTA: f64 = 0.443_506_852_043_971;
/// The 9/7's scaling factor (Table F.4).
pub(crate) const K: f64 = 1.230_174_104_914_001;

// The inverse irreversible colour transform's factors (T.800 Formulae G-12
// to G-14): red is luma and 1.402 times Cr, green luma less 0.344136
// times Cb and 0.714136 times Cr, blue luma and 1.772 times Cb. Every form
// of the transform takes them from here: `f64` for tiles decoded whole,
// [`kernels`]' and [`vector`]'s `f32`, and the 16-bit fixed point's Q15,
// which tests hold to them.
pub(crate) const ICT_CR_R: f64 = 1.402;
pub(crate) const ICT_CB_G: f64 = 0.344_136;
pub(crate) const ICT_CR_G: f64 = 0.714_136;
pub(crate) const ICT_CB_B: f64 = 1.772;

macro_rules! irreversible {
    // `$narrow` takes a constant, an f64, to `$t`.
    ($t:ty, $narrow:expr) => {
        impl Coef for $t {
            fn synthesize(line: &mut [Self], i0: u32, ext: &mut Vec<Self>) {
                let n = line.len();
                if n == 0 {
                    return;
                }
                if n == 1 {
                    if i0 % 2 == 1 {
                        line[0] *= 0.5;
                    }
                    return;
                }
                extend(line, ext);
                let len = ext.len();
                let narrow: fn(f64) -> $t = $narrow;
                let (k, inv_k) = (narrow(K), narrow(1.0 / K));
                for (j, e) in ext.iter_mut().enumerate() {
                    *e *= if is_even(i0, j) { k } else { inv_k };
                }
                let step = |ext: &mut Vec<$t>, even: bool, from: usize, c: f64| {
                    let c = narrow(c);
                    for j in from..len - from {
                        if is_even(i0, j) == even {
                            ext[j] -= c * (ext[j - 1] + ext[j + 1]);
                        }
                    }
                };
                step(ext, true, 1, DELTA);
                step(ext, false, 2, GAMMA);
                step(ext, true, 3, BETA);
                step(ext, false, 4, ALPHA);
                line.copy_from_slice(&ext[MARGIN..MARGIN + n]);
            }
        }
    };
}

irreversible!(f32, |c| c as f32);
irreversible!(f64, |c| c);

/// A subband's samples, row by row.
pub(crate) struct BandBuf<'a, T> {
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) data: &'a [T],
}

impl<T: Copy + Default> BandBuf<'_, T> {
    fn at(&self, u: u32, v: u32) -> T {
        if u < self.x0 || v < self.y0 {
            return T::default();
        }
        let (u, v) = (u - self.x0, v - self.y0);
        if u >= self.width || v >= self.height {
            return T::default();
        }
        // In `usize`: a band of a tile decoded whole may hold more samples
        // than a `u32` counts where the limits are raised.
        self.data[v as usize * self.width as usize + u as usize]
    }
}

/// One level of synthesis: the next resolution, `x0..x1` by `y0..y1`, from
/// the LL band below it and the level's HL, LH and HH bands.
#[expect(
    clippy::too_many_arguments,
    reason = "the four sub-bands of a level and the scratch lines the caller reuses"
)]
pub(crate) fn synthesize_level<T: Coef>(
    ll: &BandBuf<'_, T>,
    hl: &BandBuf<'_, T>,
    lh: &BandBuf<'_, T>,
    hh: &BandBuf<'_, T>,
    (x0, y0, x1, y1): (u32, u32, u32, u32),
    out: &mut Vec<T>,
    line: &mut Vec<T>,
    ext: &mut Vec<T>,
) {
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    out.clear();
    out.resize(w * h, T::default());
    for (j, row) in out.chunks_exact_mut(w.max(1)).take(h).enumerate() {
        let y = y0 + j as u32;
        for (i, s) in row.iter_mut().enumerate() {
            let x = x0 + i as u32;
            *s = match (x % 2, y % 2) {
                (0, 0) => ll.at(x / 2, y / 2),
                (1, 0) => hl.at(x / 2, y / 2),
                (0, _) => lh.at(x / 2, y / 2),
                _ => hh.at(x / 2, y / 2),
            };
        }
    }
    if w == 0 || h == 0 {
        return;
    }
    for row in out.chunks_exact_mut(w) {
        T::synthesize(row, x0, ext);
    }
    line.resize(h, T::default());
    for i in 0..w {
        for (j, s) in line.iter_mut().enumerate() {
            *s = out[j * w + i];
        }
        T::synthesize(line, y0, ext);
        for (j, s) in line.iter().enumerate() {
            out[j * w + i] = *s;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
