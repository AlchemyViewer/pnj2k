//! Regions of interest by the maxshift method (T.800 Annex H): which of a
//! tile-component's wavelet coefficients a region needs, and how far they
//! are shifted above the rest.
//!
//! The mask starts as the region's samples and is traced back through
//! each level of the inverse transform, columns then rows as the forward
//! transform runs them (H.3.1): a sample at place `2n` or `2n + 1` of a
//! line needs low-pass coefficients `n` and `n + 1` and high-pass ones
//! `n - 1` to `n + 1` under the 5/3, and `n - 1` to `n + 2` and `n - 2` to
//! `n + 2` under the 9/7. It is laid out as the transform leaves its
//! coefficients, each level's low-pass samples first on each axis.

use super::params::Roi;
use crate::codestream::Rect;
use crate::tile::rect_at_level;

impl Roi {
    /// Whether the reference grid point `(x, y)` lies in the region, whose
    /// mask covers the image's area from `(x0, y0)`.
    pub(crate) fn contains(&self, x: u32, y: u32, (x0, y0): (u32, u32)) -> bool {
        let rect = self.rects.iter().any(|&(rx, ry, w, h)| {
            x >= rx
                && y >= ry
                && u64::from(x) < u64::from(rx) + u64::from(w)
                && u64::from(y) < u64::from(ry) + u64::from(h)
        });
        rect || self.mask.as_ref().is_some_and(|(w, h, inside)| {
            x >= x0
                && y >= y0
                && x - x0 < *w
                && y - y0 < *h
                && inside[(y - y0) as usize * *w as usize + (x - x0) as usize]
        })
    }

    /// Whether the region applies to component `c`.
    pub(crate) fn takes(&self, c: u16) -> bool {
        self.components
            .as_ref()
            .is_none_or(|list| list.contains(&c))
    }
}

/// The mask of the tile-component `rect`, of a component sampled every
/// `dx` by `dy`, whose `levels` levels of the 5/3 (`reversible`) or the 9/7
/// a region `inside` reference grid points needs: true for every
/// coefficient it needs, laid out as the transform leaves them.
pub(crate) fn mask(
    rect: Rect,
    (dx, dy): (u32, u32),
    levels: u8,
    reversible: bool,
    inside: impl Fn(u32, u32) -> bool,
) -> Vec<bool> {
    let (w, h) = (rect.width() as usize, rect.height() as usize);
    let mut m = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = (rect.x0 + x as u32, rect.y0 + y as u32);
            m[y * w + x] = inside(cx.saturating_mul(dx), cy.saturating_mul(dy));
        }
    }
    let mut line = Vec::new();
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        for x in 0..rw {
            line.clear();
            line.extend((0..rh).map(|y| m[y * w + x]));
            for (y, v) in trace(&line, r.y0, reversible).into_iter().enumerate() {
                m[y * w + x] = v;
            }
        }
        for y in 0..rh {
            let row = trace(&m[y * w..y * w + rw], r.x0, reversible);
            m[y * w..y * w + rw].copy_from_slice(&row);
        }
    }
    m
}

/// The coefficients a line's `needed` samples, the first at place `i0`,
/// need: its low-pass ones, then its high-pass ones.
fn trace(needed: &[bool], i0: u32, reversible: bool) -> Vec<bool> {
    let n = needed.len();
    let odd = i0 % 2 == 1;
    let (nl, nh) = if odd {
        (n / 2, n.div_ceil(2))
    } else {
        (n.div_ceil(2), n / 2)
    };
    // The first low-pass and high-pass coefficients' places in their halves.
    let (lo0, hi0) = (i64::from(i0.div_ceil(2)), i64::from(i0 / 2));
    let (low, high): (&[i64], &[i64]) = if reversible {
        (&[0, 1], &[-1, 0, 1])
    } else {
        (&[-1, 0, 1, 2], &[-2, -1, 0, 1, 2])
    };
    let mut out = vec![false; n];
    for k in (0..n).filter(|&k| needed[k]) {
        let c = (i64::from(i0) + k as i64) >> 1;
        for &d in low {
            let i = c + d - lo0;
            if (0..nl as i64).contains(&i) {
                out[i as usize] = true;
            }
        }
        for &d in high {
            let i = c + d - hi0;
            if (0..nh as i64).contains(&i) {
                out[nl + i as usize] = true;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::forward::Forward;
    use fearless_simd::Level;
    use proptest::prelude::*;

    proptest! {
        /// Every coefficient outside the mask can be anything: the region's
        /// samples come back from the 5/3 exactly whatever they hold.
        #[test]
        fn the_region_needs_only_its_mask(
            (x0, y0, w, h) in (0u32..9, 0u32..9, 1u32..40, 1u32..40),
            (rx, ry, rw, rh) in (0u32..30, 0u32..30, 1u32..12, 1u32..12),
            levels in 0u8..5,
            seed: u64,
        ) {
            let rect = Rect { x0, y0, x1: x0 + w, y1: y0 + h };
            let inside = |x: u32, y: u32| x >= rx && y >= ry && x < rx + rw && y < ry + rh;
            let m = mask(rect, (1, 1), levels, true, inside);
            let mut s = seed | 1;
            let mut plane: Vec<i32> = (0..w * h)
                .map(|_| {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    (s % 255) as i32 - 128
                })
                .collect();
            let original = plane.clone();
            Forward::default().run(Level::new(), &mut plane, rect, levels);
            // Wipe every coefficient the mask leaves out, and invert.
            for (v, &keep) in plane.iter_mut().zip(&m) {
                if !keep {
                    *v = 0;
                }
            }
            let back = crate::encoder::roi::tests::inverse_53(plane, rect, levels);
            for y in 0..h {
                for x in 0..w {
                    if inside(x0 + x, y0 + y) {
                        let i = (y * w + x) as usize;
                        prop_assert_eq!(back[i], original[i], "({}, {})", x0 + x, y0 + y);
                    }
                }
            }
        }
    }

    /// The decoder's 5/3 synthesis of a plane the forward transform left.
    pub(super) fn inverse_53(mut plane: Vec<i32>, rect: Rect, levels: u8) -> Vec<i32> {
        use crate::transform::Coef;
        let w = rect.width() as usize;
        let mut ext = Vec::new();
        for j in (0..levels).rev() {
            let r = rect_at_level(rect, u32::from(j));
            let (rw, rh) = (r.width() as usize, r.height() as usize);
            if rw == 0 || rh == 0 {
                continue;
            }
            // Rows: low half then high half back to their places.
            for y in 0..rh {
                let row = &mut plane[y * w..y * w + rw];
                let mut line = interleave(row, r.x0);
                i32::synthesize(&mut line, r.x0, &mut ext);
                row.copy_from_slice(&line);
            }
            for x in 0..rw {
                let col: Vec<i32> = (0..rh).map(|y| plane[y * w + x]).collect();
                let mut line = interleave(&col, r.y0);
                i32::synthesize(&mut line, r.y0, &mut ext);
                for (y, v) in line.into_iter().enumerate() {
                    plane[y * w + x] = v;
                }
            }
        }
        plane
    }

    /// A line of low-pass samples then high-pass ones, its first at place
    /// `i0`, back in place order: place `i0 + k` holds half sample `k / 2`.
    fn interleave(line: &[i32], i0: u32) -> Vec<i32> {
        let n = line.len();
        let nl = if i0 % 2 == 1 { n / 2 } else { n.div_ceil(2) };
        let (lo, hi) = line.split_at(nl);
        (0..n)
            .map(|k| {
                if (i0 as usize + k).is_multiple_of(2) {
                    lo[k / 2]
                } else {
                    hi[k / 2]
                }
            })
            .collect()
    }
}
