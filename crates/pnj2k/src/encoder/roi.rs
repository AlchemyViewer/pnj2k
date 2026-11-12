//! Builds ROI coefficient masks and maxshift values for T.800 Annex H.
//!
//! The mask starts with the region's samples. Dependencies are traced
//! back through each inverse-transform level, columns then rows to match
//! this implementation's forward transform. T.800 H.3.1.1 and H.3.1.2 give
//! these inclusive ranges covering both samples at `2n` and `2n + 1`:
//!
//! - 5/3 low-pass `n..=n + 1`, high-pass `n - 1..=n + 1`.
//! - 9/7 low-pass `n - 1..=n + 2`, high-pass `n - 2..=n + 2`.
//!
//! The mask uses the forward transform's layout, with low-pass samples
//! first on each axis at every level.

use super::params::Roi;
use crate::Error;
use crate::codestream::Rect;
use crate::limits::clear_for;
use crate::tile::rect_at_level;

impl Roi {
    /// Whether the reference grid point `(x, y)` lies in the region, whose
    /// mask covers the image's area from `(x0, y0)`: what
    /// [`mark`](Self::mark) marks, a point at a time.
    #[cfg(test)]
    pub(crate) fn contains(&self, x: u32, y: u32, (x0, y0): (u32, u32)) -> bool {
        let rect = self.rects.iter().any(|&(rx, ry, w, h)| {
            x >= rx
                && y >= ry
                && u64::from(x) < u64::from(rx) + u64::from(w)
                && u64::from(y) < u64::from(ry) + u64::from(h)
        });
        rect || self.in_mask(x.into(), y.into(), (x0, y0))
    }

    /// Whether the mask holds the reference grid point `(x, y)`, its
    /// values covering the image's area from `(x0, y0)`.
    fn in_mask(&self, x: u64, y: u64, (x0, y0): (u32, u32)) -> bool {
        self.mask.as_ref().is_some_and(|(w, h, inside)| {
            let (Some(mx), Some(my)) = (x.checked_sub(x0.into()), y.checked_sub(y0.into())) else {
                return false;
            };
            mx < u64::from(*w)
                && my < u64::from(*h)
                && inside[my as usize * *w as usize + mx as usize]
        })
    }

    /// Fills `m` with tile-component `rect`'s samples that lie in the
    /// region, row after row: a sample every `dx` by `dy` reference grid
    /// points, the mask's values covering the image's area from `origin`.
    ///
    /// Each rectangle adds to the four corners of what it covers of the
    /// tile-component, in `counts`, and one pass over the samples sums
    /// them, so the work is the samples and the rectangles, not their
    /// product. [`Error::OutOfMemory`] where the system refuses the mask
    /// or the counts.
    pub(crate) fn mark(
        &self,
        rect: Rect,
        (dx, dy): (u32, u32),
        origin: (u32, u32),
        m: &mut Vec<bool>,
        counts: &mut Vec<u32>,
    ) -> Result<(), Error> {
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        clear_for(m, w * h)?;
        m.resize(w * h, false);
        if w == 0 || h == 0 {
            return Ok(());
        }
        // The samples of the tile-component whose grid points lie in
        // `lo..lo + len`, `d` points apart: sample `c` lies at `c * d`.
        let span = |lo: u32, len: u32, d: u32, first: u32, end: u32| {
            let a = u64::from(lo).div_ceil(d.into());
            let b = (u64::from(lo) + u64::from(len)).div_ceil(d.into());
            let clip = |v: u64| (v.clamp(first.into(), end.into()) - u64::from(first)) as usize;
            (clip(a), clip(b))
        };
        if !self.rects.is_empty() {
            // One more column and row than the samples, for the corners
            // past a rectangle's last.
            let across = w + 1;
            clear_for(counts, across * (h + 1))?;
            counts.resize(across * (h + 1), 0);
            for &(rx, ry, rw, rh) in &self.rects {
                let (xa, xb) = span(rx, rw, dx, rect.x0, rect.x1);
                let (ya, yb) = span(ry, rh, dy, rect.y0, rect.y1);
                if xa == xb || ya == yb {
                    continue;
                }
                // Counts wrap as a whole: fewer rectangles than 2^32 cover
                // a sample, so its sum is their number.
                let mut add = |x: usize, y: usize, v: u32| {
                    let c = &mut counts[y * across + x];
                    *c = c.wrapping_add(v);
                };
                add(xa, ya, 1);
                add(xb, ya, u32::MAX);
                add(xa, yb, u32::MAX);
                add(xb, yb, 1);
            }
            for y in 0..h {
                let mut run = 0u32;
                for x in 0..w {
                    run = run.wrapping_add(counts[y * across + x]);
                    let above = if y == 0 {
                        0
                    } else {
                        counts[(y - 1) * across + x]
                    };
                    let covered = run.wrapping_add(above);
                    counts[y * across + x] = covered;
                    m[y * w + x] = covered != 0;
                }
            }
        }
        if self.mask.is_some() {
            for y in 0..h {
                let gy = (u64::from(rect.y0) + y as u64) * u64::from(dy);
                for x in 0..w {
                    let gx = (u64::from(rect.x0) + x as u64) * u64::from(dx);
                    m[y * w + x] |= self.in_mask(gx, gy, origin);
                }
            }
        }
        Ok(())
    }

    /// Whether the region applies to component `c`.
    pub(crate) fn takes(&self, c: u16) -> bool {
        self.components
            .as_ref()
            .is_none_or(|list| list.contains(&c))
    }
}

/// Turns `m`, the samples of tile-component `rect` a region holds, into
/// the mask of the coefficients they need: traces their dependencies
/// through `levels` of the 5/3 (`reversible`) or 9/7 transform and marks
/// the needed coefficients in the forward transform's layout.
pub(crate) fn spread(m: &mut [bool], rect: Rect, levels: u8, reversible: bool) {
    let (w, h) = (rect.width() as usize, rect.height() as usize);
    debug_assert_eq!(
        m.len(),
        w * h,
        "a mask of other than its tile-component's samples"
    );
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
            let roi = Roi::new().rect(rx, ry, rw, rh);
            let (mut m, mut counts) = (Vec::new(), Vec::new());
            roi.mark(rect, (1, 1), (x0, y0), &mut m, &mut counts).unwrap();
            spread(&mut m, rect, levels, true);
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
            Forward::default().run(Level::new(), &mut plane, rect, levels).unwrap();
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

    proptest! {
        /// Rectangles and a mask mark, in one pass over a tile-component's
        /// samples, the samples whose reference grid points the region
        /// contains, whatever the rectangles' number, overlap and reach
        /// past the image.
        #[test]
        fn a_region_marks_the_samples_it_contains(
            (ix0, iy0, iw, ih) in (0u32..7, 0u32..7, 1u32..40, 1u32..40),
            (dx, dy) in (1u32..4, 1u32..4),
            (tx, ty, tw, th) in (0u32..20, 0u32..20, 1u32..30, 1u32..30),
            rects in proptest::collection::vec(
                (
                    prop_oneof![0u32..60, Just(u32::MAX - 3)],
                    0u32..60,
                    prop_oneof![0u32..25, Just(u32::MAX)],
                    0u32..25,
                ),
                0..12,
            ),
            masked: bool,
            seed: u64,
        ) {
            let mut roi = Roi::new();
            for &(x, y, w, h) in &rects {
                roi = roi.rect(x, y, w, h);
            }
            if masked {
                let mut s = seed | 1;
                let inside = (0..iw * ih)
                    .map(|_| {
                        s ^= s << 13;
                        s ^= s >> 7;
                        s ^= s << 17;
                        s % 3 == 0
                    })
                    .collect();
                roi = roi.mask(iw, ih, inside);
            }
            // A tile of the image, on a component's grid.
            let tile = Rect {
                x0: ix0 + tx.min(iw - 1),
                y0: iy0 + ty.min(ih - 1),
                x1: (ix0 + tx.min(iw - 1) + tw).min(ix0 + iw),
                y1: (iy0 + ty.min(ih - 1) + th).min(iy0 + ih),
            };
            let rect = crate::tile::component_rect(tile, dx, dy);
            // Counts a decode before left, and a mask of another size.
            let (mut m, mut counts) = (vec![true; 5], vec![7; 9]);
            roi.mark(rect, (dx, dy), (ix0, iy0), &mut m, &mut counts).unwrap();
            prop_assert_eq!(m.len() as u64, rect.area());
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    let i = ((y - rect.y0) * rect.width() + (x - rect.x0)) as usize;
                    prop_assert_eq!(
                        m[i],
                        roi.contains(x * dx, y * dy, (ix0, iy0)),
                        "sample ({}, {})", x, y
                    );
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
