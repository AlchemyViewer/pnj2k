//! What a unit of error in each subband and component costs in the image:
//! the synthesis energy gains of the wavelet's bands, the inverse colour
//! transform's column energies, and the visual weights.

use crate::tile::Orient;
use crate::transform::Coef;

/// The squared norm of a 1D synthesis basis function: a unit impulse in the
/// low-pass (or high-pass) band of level `level`, synthesised to full
/// resolution, far from the line's ends. Exact for the 9/7; the 5/3's
/// rounding is left out.
fn basis_energy(level: u8, high: bool, irreversible: bool) -> f64 {
    let n = 64usize;
    let mut line = vec![0.0f64; 2 * n];
    // Interleaved: low-pass samples even, high-pass odd.
    line[n + usize::from(high)] = 1.0;
    let mut ext = Vec::new();
    let mut synth = |line: &mut Vec<f64>| {
        if irreversible {
            f64::synthesize(line, 0, &mut ext);
        } else {
            synthesize_53(line);
        }
    };
    synth(&mut line);
    for _ in 1..level {
        let mut next = vec![0.0; 2 * line.len()];
        for (i, &v) in line.iter().enumerate() {
            next[2 * i] = v;
        }
        line = next;
        synth(&mut line);
    }
    line.iter().map(|v| v * v).sum()
}

/// The 5/3 synthesis without its rounding, on an interleaved line far
/// longer than its support.
fn synthesize_53(line: &mut [f64]) {
    let n = line.len();
    for j in (0..n).step_by(2) {
        let l = if j > 0 { line[j - 1] } else { line[1] };
        let r = if j + 1 < n { line[j + 1] } else { line[j - 1] };
        line[j] -= (l + r) / 4.0;
    }
    for j in (1..n).step_by(2) {
        let l = line[j - 1];
        let r = if j + 1 < n { line[j + 1] } else { line[j - 1] };
        line[j] += (l + r) / 2.0;
    }
}

/// The energy gain of each subband: the squared error in the image that a
/// unit squared error in one of its coefficients makes.
#[derive(Clone, Debug)]
pub(crate) struct Gains {
    /// Per level from 1, the low-pass and high-pass 1D energies.
    low: Vec<f64>,
    high: Vec<f64>,
}

impl Gains {
    pub(crate) fn new(levels: u8, irreversible: bool) -> Self {
        let low = (1..=levels.max(1))
            .map(|l| basis_energy(l, false, irreversible))
            .collect();
        let high = (1..=levels.max(1))
            .map(|l| basis_energy(l, true, irreversible))
            .collect();
        Self { low, high }
    }

    /// The gain of the band `orient` at decomposition level `level` (from
    /// 1); level 0 is the image itself.
    pub(crate) fn band(&self, level: u8, orient: Orient) -> f64 {
        if level == 0 {
            return 1.0;
        }
        let i = usize::from(level) - 1;
        let (l, h) = (self.low[i], self.high[i]);
        match orient {
            Orient::Ll => l * l,
            Orient::Hl | Orient::Lh => l * h,
            Orient::Hh => h * h,
        }
    }
}

/// The squared error in red, green and blue that a unit squared error in
/// each of the irreversible transform's components makes: the squares of
/// its inverse's columns (T.800 G.3), summed.
pub(crate) const ICT_ENERGY: [f64; 3] = [
    3.0,
    0.344_136 * 0.344_136 + 1.772 * 1.772,
    1.402 * 1.402 + 0.714_136 * 0.714_136,
];

/// The same for the reversible transform's inverse (G.2), its rounding
/// left out: G = Y - (Cb + Cr) / 4, R = Cr + G, B = Cb + G.
pub(crate) const RCT_ENERGY: [f64; 3] = [3.0, 11.0 / 16.0, 11.0 / 16.0];

/// The contrast sensitivity of luminance at `f` cycles a degree, after
/// Mannos and Sakrison (IEEE Trans. Inf. Theory, 1974), relative to its
/// peak near 8 cycles a degree and held at 1 below it, so that a weight
/// never favours a band over the image's coarse structure.
pub(crate) fn luma_csf(f: f64) -> f64 {
    let a = |f: f64| 2.6 * (0.0192 + 0.114 * f) * (-(0.114 * f).powf(1.1)).exp();
    const PEAK: f64 = 8.0;
    if f <= PEAK { 1.0 } else { a(f) / a(PEAK) }
}

/// The contrast sensitivity of the colour-difference signals: about a third
/// of luminance's resolution, taken as luminance's at three times the
/// frequency.
pub(crate) fn chroma_csf(f: f64) -> f64 {
    luma_csf(3.0 * f)
}

/// The middle of the frequencies a band of level `level` holds, in cycles a
/// degree at `ppd` samples a degree: a level-1 high-pass band spans a
/// quarter to a half of the sampling rate, each level down half that, and
/// the diagonal band reaches √2 farther.
pub(crate) fn band_frequency(level: u8, orient: Orient, ppd: f64) -> f64 {
    let f = 0.375 * ppd / f64::from(1u32 << (level.max(1) - 1));
    match orient {
        Orient::Hh => f * std::f64::consts::SQRT_2,
        Orient::Ll => 0.0,
        _ => f,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_97_gains_follow_its_normalisation() {
        let g = Gains::new(5, true);
        // The low-pass synthesis has DC gain 2 and so energy near 2 a
        // level; the high-pass, of Nyquist gain 1, energy near a half.
        for level in 1..=5u8 {
            let ll = g.band(level, Orient::Ll);
            let expected = 2.0f64.powi(2 * i32::from(level));
            assert!((ll / expected - 1.0).abs() < 0.25, "LL{level}: {ll}");
        }
        let hh = g.band(1, Orient::Hh);
        assert!(hh > 0.2 && hh < 0.4, "HH1: {hh}");
    }

    #[test]
    fn the_53_gains_are_finite_and_grow() {
        let g = Gains::new(5, false);
        let mut last = 0.0;
        for level in 1..=5u8 {
            let ll = g.band(level, Orient::Ll);
            assert!(ll > last);
            last = ll;
        }
    }

    #[test]
    fn sensitivity_falls_past_its_peak() {
        assert_eq!(luma_csf(2.0), 1.0);
        assert!(luma_csf(20.0) < 0.9 && luma_csf(20.0) > 0.2);
        assert!(chroma_csf(10.0) < luma_csf(10.0));
    }
}
