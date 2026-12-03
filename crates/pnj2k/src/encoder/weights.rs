//! What a unit of error in each subband and component costs in the image:
//! the synthesis energy gains of the wavelet's bands, the inverse colour
//! transform's column energies, and the visual weights.

use std::borrow::Cow;
use std::sync::OnceLock;

use crate::tile::Orient;
use crate::transform::Coef;

/// The levels whose basis functions are synthesised whole. Deeper ones
/// follow from the last of them through the low-pass filter's
/// autocorrelation, since synthesising each takes a line twice as long as
/// the level above's.
const WHOLE_LEVELS: u8 = 12;

/// Synthesises the interleaved `line`, low-pass samples even and high-pass
/// odd, by the 9/7 (`irreversible`) or the 5/3.
fn synthesize(line: &mut [f64], irreversible: bool, ext: &mut Vec<f64>) {
    if irreversible {
        f64::synthesize(line, 0, ext);
    } else {
        synthesize_53(line);
    }
}

/// The squared norms of the 1D synthesis basis functions of levels 1 to
/// `levels`: a unit impulse in the low-pass (or high-pass) band of each,
/// synthesised to full resolution, far from the line's ends. Exact for the
/// 9/7; the 5/3's rounding is left out.
fn energies(levels: u8, high: bool, irreversible: bool) -> Vec<f64> {
    let n = 64usize;
    let mut ext = Vec::new();
    let mut line = vec![0.0f64; 2 * n];
    line[n + usize::from(high)] = 1.0;
    synthesize(&mut line, irreversible, &mut ext);
    let energy = |line: &[f64]| line.iter().map(|v| v * v).sum::<f64>();
    let mut out = vec![energy(&line)];
    for _ in 1..levels.min(WHOLE_LEVELS) {
        let mut next = vec![0.0; 2 * line.len()];
        for (i, &v) in line.iter().enumerate() {
            next[2 * i] = v;
        }
        line = next;
        synthesize(&mut line, irreversible, &mut ext);
        out.push(energy(&line));
    }
    if levels <= WHOLE_LEVELS {
        return out;
    }
    // A deeper basis function applies the low-pass synthesis filter to
    // an upsampled copy of the previous one. Its autocorrelation is
    // R'(d) = sum over e of R(e) A(d - 2e), where A is the filter's
    // autocorrelation. Only the lags covered by A are needed. The energy
    // is R'(0).
    let mut filter = vec![0.0f64; 2 * n];
    filter[n] = 1.0;
    synthesize(&mut filter, irreversible, &mut ext);
    let lag = |v: &[f64], d: usize| v.iter().zip(&v[d..]).map(|(a, b)| a * b).sum::<f64>();
    let first = filter.iter().position(|&v| v != 0.0).unwrap_or(0);
    let last = filter.iter().rposition(|&v| v != 0.0).unwrap_or(0);
    let span = last - first;
    let a: Vec<f64> = (0..=span).map(|d| lag(&filter, d)).collect();
    let at = |v: &[f64], d: isize| v[d.unsigned_abs()];
    let mut r: Vec<f64> = (0..=span).map(|d| lag(&line, d)).collect();
    let reach = span as isize;
    for _ in WHOLE_LEVELS..levels {
        r = (0..=reach)
            .map(|d| {
                (-reach..=reach)
                    .filter(|e| (d - 2 * e).abs() <= reach)
                    .map(|e| at(&r, e) * at(&a, d - 2 * e))
                    .sum()
            })
            .collect();
        out.push(r[0]);
    }
    out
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
        line[j] += f64::midpoint(l, r);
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

/// The most decomposition levels Part 1 allows (COD's SPcod, Table A.15).
const MOST_LEVELS: usize = 32;

impl Gains {
    pub(crate) fn new(levels: u8, irreversible: bool) -> Self {
        let low = energies(levels.max(1), false, irreversible);
        let high = energies(levels.max(1), true, irreversible);
        Self { low, high }
    }

    /// The gains of `levels` levels of the 9/7 (`irreversible`) or the 5/3,
    /// as [`new`](Self::new) works them out, bit for bit: the first time
    /// any encode asks for them, and kept for the rest. They depend on
    /// nothing else, and synthesising their impulses took a sixth of a
    /// small texture's encode. Kept up to Part 1's 32 levels, so at most
    /// 66 sets of 32 values each way; more, which the parameters refuse,
    /// are worked out each time.
    pub(crate) fn of(levels: u8, irreversible: bool) -> Cow<'static, Self> {
        static MADE: [[OnceLock<Gains>; MOST_LEVELS + 1]; 2] =
            [const { [const { OnceLock::new() }; MOST_LEVELS + 1] }; 2];
        let levels = levels.max(1);
        match MADE[usize::from(irreversible)].get(usize::from(levels)) {
            Some(cell) => Cow::Borrowed(cell.get_or_init(|| Self::new(levels, irreversible))),
            None => Cow::Owned(Self::new(levels, irreversible)),
        }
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

/// One of T.800 Annex J's recommended frequency weighting tables (J.11.4),
/// for five decomposition levels: contrast sensitivity weights, amplitudes,
/// at three viewing distances.
pub(crate) struct Table {
    /// The viewing distances, in samples.
    distances: [f64; 3],
    /// By level from the coarsest to the finest (as the tables number them,
    /// 1 to 5), at each distance, the HL and LH bands' weight (the tables
    /// give them one) and the HH band's.
    levels: [[[f64; 2]; 3]; 5],
}

/// T.800 Table J.24: one component's weights.
pub(crate) const ONE_COMPONENT: Table = Table {
    distances: [1000.0, 2000.0, 4000.0],
    levels: [
        [[1.0, 1.0], [1.0, 1.0], [1.0, 1.0]],
        [[1.0, 1.0], [1.0, 1.0], [1.0, 0.731_668]],
        [[1.0, 1.0], [1.0, 0.727_203], [0.564_344, 0.285_968]],
        [
            [1.0, 0.727_172],
            [0.560_841, 0.284_193],
            [0.179_609, 0.043_903],
        ],
        [
            [0.560_805, 0.284_173],
            [0.178_494, 0.043_631],
            [0.014_774, 0.000_573],
        ],
    ],
};

/// T.800 Table J.25: a colour image's weights, for its luminance (Y),
/// blue difference (Cb) and red difference (Cr).
pub(crate) const COLOUR: [Table; 3] = [
    Table {
        distances: [1000.0, 1700.0, 3000.0],
        levels: [
            [[1.0, 1.0], [1.0, 1.0], [1.0, 1.0]],
            [[1.0, 1.0], [1.0, 1.0], [1.0, 1.0]],
            [[1.0, 1.0], [1.0, 1.0], [0.921_045, 0.848_324]],
            [
                [0.998_276, 0.996_555],
                [0.861_593, 0.742_342],
                [0.410_628, 0.182_760],
            ],
            [
                [0.756_353, 0.573_057],
                [0.307_191, 0.108_920],
                [0.038_487, 0.003_075],
            ],
        ],
    },
    Table {
        distances: [1000.0, 1700.0, 3000.0],
        levels: [
            [
                [0.883_196, 0.833_582],
                [0.818_766, 0.745_875],
                [0.717_086, 0.613_777],
            ],
            [
                [0.793_487, 0.712_295],
                [0.689_404, 0.579_220],
                [0.539_437, 0.403_353],
            ],
            [
                [0.650_482, 0.531_700],
                [0.501_652, 0.362_279],
                [0.319_773, 0.185_609],
            ],
            [
                [0.450_739, 0.309_177],
                [0.280_068, 0.152_290],
                [0.124_021, 0.044_711],
            ],
            [
                [0.230_503, 0.113_786],
                [0.097_816, 0.031_179],
                [0.023_308, 0.003_413],
            ],
        ],
    },
    Table {
        distances: [1000.0, 1700.0, 3000.0],
        levels: [
            [
                [0.910_877, 0.872_378],
                [0.860_885, 0.803_172],
                [0.780_091, 0.695_128],
            ],
            [
                [0.841_032, 0.776_180],
                [0.757_626, 0.665_951],
                [0.631_632, 0.509_729],
            ],
            [
                [0.725_657, 0.625_103],
                [0.598_537, 0.470_893],
                [0.428_659, 0.287_593],
            ],
            [
                [0.552_901, 0.418_938],
                [0.388_492, 0.248_566],
                [0.211_871, 0.100_658],
            ],
            [
                [0.336_166, 0.200_507],
                [0.177_435, 0.077_130],
                [0.060_277, 0.014_977],
            ],
        ],
    },
];

impl Table {
    /// The weight of the band `orient` at decomposition level `level` (1
    /// the finest) for texels seen at `ppd` per degree, a viewing distance
    /// of `ppd` × 180 / π samples: interpolated between the table's
    /// distances in log distance, and held at its nearest and farthest. LL,
    /// and a level past the table's five, weigh 1.
    pub(crate) fn weight(&self, level: u8, orient: Orient, ppd: f64) -> f64 {
        if orient == Orient::Ll || !(1..=5).contains(&level) {
            return 1.0;
        }
        let row = &self.levels[usize::from(5 - level)];
        let at = |i: usize| row[i][usize::from(orient == Orient::Hh)];
        let d = (ppd * 180.0 / std::f64::consts::PI).ln();
        let ln = self.distances.map(f64::ln);
        if d.is_nan() || d <= ln[0] {
            return at(0);
        }
        if d >= ln[2] {
            return at(2);
        }
        let i = usize::from(d >= ln[1]);
        let t = (d - ln[i]) / (ln[i + 1] - ln[i]);
        at(i) + (at(i + 1) - at(i)) * t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The energy of level `level`'s basis function, synthesised whole.
    fn whole(level: u8, high: bool, irreversible: bool) -> f64 {
        let n = 64usize;
        let mut ext = Vec::new();
        let mut line = vec![0.0f64; 2 * n];
        line[n + usize::from(high)] = 1.0;
        synthesize(&mut line, irreversible, &mut ext);
        for _ in 1..level {
            let mut next = vec![0.0; 2 * line.len()];
            for (i, &v) in line.iter().enumerate() {
                next[2 * i] = v;
            }
            line = next;
            synthesize(&mut line, irreversible, &mut ext);
        }
        line.iter().map(|v| v * v).sum()
    }

    /// The energies past the levels synthesised whole, worked out from
    /// the autocorrelation, are those synthesising them gives; those up to
    /// them are synthesised as before, bit for bit.
    #[test]
    fn deep_energies_follow_from_the_autocorrelation() {
        let deepest = WHOLE_LEVELS + 3;
        for irreversible in [false, true] {
            for high in [false, true] {
                let got = energies(deepest, high, irreversible);
                assert_eq!(got.len(), usize::from(deepest));
                for level in 1..=deepest {
                    let want = whole(level, high, irreversible);
                    let have = got[usize::from(level) - 1];
                    if level <= WHOLE_LEVELS {
                        assert_eq!(have.to_bits(), want.to_bits(), "level {level}");
                    } else {
                        let err = (have / want - 1.0).abs();
                        assert!(err < 1e-12, "level {level}: {have} against {want}");
                    }
                }
            }
        }
    }

    /// The gains kept are those worked out anew, bit for bit, for every
    /// number of levels and either wavelet; they are worked out once, and
    /// past Part 1's levels each time.
    #[test]
    fn kept_gains_are_those_worked_out() {
        let bits =
            |g: &Gains| -> Vec<u64> { g.low.iter().chain(&g.high).map(|v| v.to_bits()).collect() };
        for irreversible in [false, true] {
            for levels in 0..=33u8 {
                let kept = Gains::of(levels, irreversible);
                assert_eq!(
                    bits(&kept),
                    bits(&Gains::new(levels, irreversible)),
                    "{levels}"
                );
                let again = Gains::of(levels, irreversible);
                match (&kept, &again) {
                    (Cow::Borrowed(a), Cow::Borrowed(b)) => {
                        assert!(std::ptr::eq(*a, *b), "{levels} levels kept once");
                    }
                    (Cow::Owned(_), Cow::Owned(_)) => assert!(levels > 32),
                    _ => panic!("{levels} levels kept by one call and not the other"),
                }
            }
        }
    }

    /// 32 levels, Part 1's most, take no time.
    #[test]
    fn the_deepest_energies_are_quick() {
        let start = std::time::Instant::now();
        let g = Gains::new(32, true);
        assert!(g.band(32, Orient::Ll).is_finite());
        assert!(start.elapsed().as_secs() < 2);
    }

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

    /// The 5-3 synthesis filters' taps follow from Formulae F-5 and F-6
    /// without their rounding: 1/2, 1, 1/2 low-pass and -1/8, -1/4, 3/4,
    /// -1/4, -1/8 high-pass, of squared norms 3/2 and 23/32. A level deeper,
    /// each is spread by the low-pass filter: 1/4, 1/2, 3/4, 1, ... of
    /// squared norm 11/4, and -1/16, -1/8, -3/16, -1/4, 1/4, 3/4, ... of
    /// squared norm 59/64.
    #[test]
    fn the_53_gains_are_its_filters_squared_norms() {
        let g = Gains::new(2, false);
        let (l1, h1) = (1.5, 0.718_75);
        assert_eq!(g.band(1, Orient::Ll), l1 * l1);
        assert_eq!(g.band(1, Orient::Hl), l1 * h1);
        assert_eq!(g.band(1, Orient::Lh), l1 * h1);
        assert_eq!(g.band(1, Orient::Hh), h1 * h1);
        let (l2, h2) = (2.75, 0.921_875);
        assert_eq!(g.band(2, Orient::Ll), l2 * l2);
        assert_eq!(g.band(2, Orient::Hl), l2 * h2);
        assert_eq!(g.band(2, Orient::Lh), l2 * h2);
        assert_eq!(g.band(2, Orient::Hh), h2 * h2);
        assert_eq!(g.band(0, Orient::Ll), 1.0);
    }

    /// The 9-7's first-level gains are the squared norms of its synthesis
    /// filters' impulse responses (Table J.2).
    #[test]
    fn the_97_gains_are_its_filters_squared_norms() {
        use crate::transform::tests::{SYNTHESIS_HIGH, SYNTHESIS_LOW};
        let norm =
            |taps: &[f64]| taps[0] * taps[0] + 2.0 * taps[1..].iter().map(|t| t * t).sum::<f64>();
        let (l, h) = (norm(&SYNTHESIS_LOW), norm(&SYNTHESIS_HIGH));
        let g = Gains::new(1, true);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(close(g.band(1, Orient::Ll), l * l));
        assert!(close(g.band(1, Orient::Hl), l * h));
        assert!(close(g.band(1, Orient::Lh), l * h));
        assert!(close(g.band(1, Orient::Hh), h * h));
    }

    /// The colour transforms' energies are the squared columns of their
    /// inverses (Formulae G-6 to G-8 without the rounding, and G-12 to
    /// G-14 at the precision they print).
    #[test]
    fn the_colour_energies_are_the_inverses_squared_columns() {
        assert_eq!(RCT_ENERGY, [3.0, 0.6875, 0.6875]);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-4;
        assert_eq!(ICT_ENERGY[0], 3.0);
        assert!(close(ICT_ENERGY[1], 0.344_13 * 0.344_13 + 1.772 * 1.772));
        assert!(close(ICT_ENERGY[2], 1.402 * 1.402 + 0.714_14 * 0.714_14));
    }

    /// Texels per degree at a viewing distance of `samples`.
    fn ppd(samples: f64) -> f64 {
        samples * std::f64::consts::PI / 180.0
    }

    #[test]
    fn annex_j_weights_meet_their_tables_at_their_distances() {
        let y = &COLOUR[0];
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(y.weight(1, Orient::Hl, ppd(1000.0)), 0.756_353));
        assert!(close(y.weight(1, Orient::Hh, ppd(1700.0)), 0.108_920));
        assert!(close(
            COLOUR[1].weight(5, Orient::Lh, ppd(3000.0)),
            0.717_086
        ));
        assert!(close(
            ONE_COMPONENT.weight(2, Orient::Hh, ppd(4000.0)),
            0.043_903
        ));
        // Held at the nearest and farthest; LL and levels past five weigh 1.
        assert_eq!(
            y.weight(1, Orient::Hl, 1.0),
            y.weight(1, Orient::Hl, ppd(1000.0))
        );
        assert_eq!(
            y.weight(1, Orient::Hl, 1e6),
            y.weight(1, Orient::Hl, ppd(3000.0))
        );
        assert_eq!(y.weight(3, Orient::Ll, ppd(3000.0)), 1.0);
        assert_eq!(COLOUR[2].weight(6, Orient::Hh, ppd(3000.0)), 1.0);
    }

    #[test]
    fn annex_j_weights_fall_with_frequency_and_distance() {
        let distances = [
            800.0, 1000.0, 1400.0, 1700.0, 2400.0, 3000.0, 4000.0, 5000.0,
        ];
        for table in COLOUR.iter().chain([&ONE_COMPONENT]) {
            for orient in [Orient::Hl, Orient::Hh] {
                for level in 1..=5u8 {
                    let mut last = 1.0f64;
                    for samples in distances {
                        let w = table.weight(level, orient, ppd(samples));
                        assert!(w > 0.0 && w <= last + 1e-12);
                        assert!(w <= table.weight(level + 1, orient, ppd(samples)) + 1e-12);
                        last = w;
                    }
                }
            }
        }
    }
}
