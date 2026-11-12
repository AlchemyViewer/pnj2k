//! A tile's samples on their way to the code-block coder: read from the
//! image, level shifted (T.800 G.1.1), joined by the colour transform
//! (G.2, G.3), transformed by the wavelet and quantised, each component in
//! the sample type its precision and wavelet need.

use fearless_simd::Level;

use super::forward::Forward;
use super::plan::Plan;
use super::prepare::Prepared;
use super::source::Components;
use super::{kernels, vector};
use crate::Error;
use crate::codestream::Rect;
use crate::output::flip_row;

/// The forward irreversible colour transform's factors in `f64`, as
/// [`kernels::ICT`] has them.
const ICT_64: [[f64; 3]; 3] = [
    [0.299, 0.587, 0.114],
    [-0.168_736, -0.331_264, 0.5],
    [0.5, -0.418_688, -0.081_312],
];

/// The image an encode reads its samples from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source<'a> {
    /// Interleaved 8-bit pixels, made ready to code.
    Interleaved(&'a Prepared),
    /// Planar components; rows bottom to top where `flip`.
    Planar(&'a Components<'a>, bool),
}

/// The type a component's samples are transformed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The 9/7 in `f32`.
    F32,
    /// The 5/3 in 16-bit integers.
    I16,
    /// The 5/3 in 32-bit integers.
    I32,
    /// The 9/7 in `f64`, past 16 bits.
    F64,
    /// The 5/3 in 64-bit integers.
    I64,
}

impl Kind {
    /// The type for a component of `precision` bits, the colour transform
    /// joining it where `mct`. The 5/3's coefficients stay within 9 times
    /// the largest level-shifted sample, at any number of levels (the
    /// cascade's filters' absolute sums tend to 1.72 and 2.87 a dimension),
    /// and the sums its steps take within twice that; the reversible colour
    /// transform's differences double the sample range.
    pub(crate) fn of(precision: u8, reversible: bool, mct: bool) -> Self {
        if !reversible {
            return if precision <= 16 {
                Kind::F32
            } else {
                Kind::F64
            };
        }
        let largest = 1i64 << (precision - u8::from(!mct));
        let reach = 18 * largest + 1024;
        if reach <= i64::from(i16::MAX) {
            Kind::I16
        } else if reach <= i64::from(i32::MAX) {
            Kind::I32
        } else {
            Kind::I64
        }
    }

    /// Whether its magnitudes may pass the 32 bits [`Planes::quantise`]
    /// gives, so that its code-blocks are quantised wide.
    pub(crate) fn wide(self) -> bool {
        matches!(self, Kind::F64 | Kind::I64)
    }
}

/// One tile's planes: one per component, in the component's type.
#[derive(Debug, Default)]
pub(crate) struct Planes {
    pub(crate) f: Vec<Vec<f32>>,
    pub(crate) i: Vec<Vec<i16>>,
    pub(crate) w: Vec<Vec<i32>>,
    pub(crate) d: Vec<Vec<f64>>,
    pub(crate) l: Vec<Vec<i64>>,
}

/// Clears `planes[c]` to `len` zeros, making room for it, or fails where
/// the system, or a 32-bit address space, has none to give.
fn plane<T: Copy + Default>(
    planes: &mut Vec<Vec<T>>,
    n: usize,
    c: usize,
    len: usize,
) -> Result<(), Error> {
    if planes.len() < n {
        planes.resize_with(n, Vec::new);
    }
    planes[c].clear();
    planes[c].try_reserve_exact(len)?;
    planes[c].resize(len, T::default());
    Ok(())
}

impl Planes {
    /// Reads tile-component `rects[c]` of each component from `src` into its
    /// plane, level shifted, the first three through the colour transform
    /// where the plan has it.
    pub(crate) fn fill(
        &mut self,
        level: Level,
        src: Source<'_>,
        plan: &Plan,
        rects: &[Rect],
    ) -> Result<(), Error> {
        let n = plan.comps.len();
        for (c, comp) in plan.comps.iter().enumerate() {
            let len = rects[c].area() as usize;
            match comp.kind {
                Kind::F32 => plane(&mut self.f, n, c, len)?,
                Kind::I16 => plane(&mut self.i, n, c, len)?,
                Kind::I32 => plane(&mut self.w, n, c, len)?,
                Kind::F64 => plane(&mut self.d, n, c, len)?,
                Kind::I64 => plane(&mut self.l, n, c, len)?,
            }
        }
        match src {
            Source::Interleaved(img) => {
                self.fill_interleaved(level, img, plan, rects[0]);
                Ok(())
            }
            Source::Planar(image, flip) => self.fill_planar(image, flip, plan, rects),
        }
    }

    /// From interleaved 8-bit pixels, whose components all have the tile's
    /// area. The tile's rectangle is on the reference grid; the pixels
    /// start at the image's origin there.
    fn fill_interleaved(&mut self, level: Level, img: &Prepared, plan: &Plan, r: Rect) {
        let n = usize::from(img.channels);
        let w = img.width as usize;
        let (ox, oy) = (plan.siz.x0, plan.siz.y0);
        let (x0, x1) = ((r.x0 - ox) as usize, (r.x1 - ox) as usize);
        let tw = x1 - x0;
        let mct = plan.mct;
        let mct_kind = plan.comps[0].kind;
        for (y, ty) in ((r.y0 - oy) as usize..(r.y1 - oy) as usize).zip(0..) {
            let px = &img.samples[(y * w + x0) * n..(y * w + x1) * n];
            let row = ty * tw..(ty + 1) * tw;
            if mct && mct_kind == Kind::F32 {
                let p = &mut self.f;
                let (a, rest) = p.split_at_mut(1);
                let (b, c) = rest.split_at_mut(1);
                let (l, cb, cr) = (
                    &mut a[0][row.clone()],
                    &mut b[0][row.clone()],
                    &mut c[0][row.clone()],
                );
                vector::ict_from_u8(level, l, cb, cr, px, n);
            } else if mct {
                // Interleaved input is 8-bit, where `Kind::of` gives the
                // reversible transform's components `I16` planes.
                let p = &mut self.i;
                let (a, rest) = p.split_at_mut(1);
                let (b, c) = rest.split_at_mut(1);
                let (l, cb, cr) = (
                    &mut a[0][row.clone()],
                    &mut b[0][row.clone()],
                    &mut c[0][row.clone()],
                );
                kernels::rct_from_u8(l, cb, cr, px, n);
            }
            let first = if mct { 3 } else { 0 };
            for (c, comp) in plan.comps.iter().enumerate().skip(first) {
                match comp.kind {
                    Kind::F32 => kernels::f32_from_u8(&mut self.f[c][row.clone()], px, n, c),
                    Kind::I16 => kernels::int_from_u8(&mut self.i[c][row.clone()], px, n, c),
                    Kind::I32 => {
                        for (o, p) in self.w[c][row.clone()].iter_mut().zip(px.chunks_exact(n)) {
                            *o = i32::from(p[c]) - 128;
                        }
                    }
                    Kind::F64 | Kind::I64 => {
                        unreachable!("8-bit components take 32 bits at most")
                    }
                }
            }
        }
    }

    /// From planar components, checking each sample against its
    /// component's precision.
    fn fill_planar(
        &mut self,
        image: &Components<'_>,
        flip: bool,
        plan: &Plan,
        rects: &[Rect],
    ) -> Result<(), Error> {
        let mut shifted = Vec::new();
        for (c, comp) in image.comps.iter().enumerate() {
            let r = rects[c];
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            // Tile bounds use absolute component coordinates. Source rows
            // start at the image's first sample on that component grid.
            let (cx0, cy0) = (image.x0.div_ceil(dx), image.y0.div_ceil(dy));
            let (lo, hi) = if comp.signed {
                (
                    -(1i64 << (comp.precision - 1)),
                    (1i64 << (comp.precision - 1)) - 1,
                )
            } else {
                (0, (1i64 << comp.precision) - 1)
            };
            let shift = if comp.signed {
                0
            } else {
                1i64 << (comp.precision - 1)
            };
            shifted.clear();
            shifted.try_reserve(r.area() as usize)?;
            for y in r.y0..r.y1 {
                let row = flip_row((y - cy0) as usize, comp.height as usize, flip);
                let at = row * comp.stride + (r.x0 - cx0) as usize * comp.step;
                for i in (at..).step_by(comp.step).take(r.width() as usize) {
                    let v = comp.samples.get(i);
                    if v < lo || v > hi {
                        return Err(Error::InvalidRequest(
                            "a sample outside its component's precision",
                        ));
                    }
                    shifted.push(v - shift);
                }
            }
            match plan.comps[c].kind {
                Kind::F32 => {
                    for (o, &v) in self.f[c].iter_mut().zip(&shifted) {
                        *o = v as f32;
                    }
                }
                Kind::I16 => {
                    for (o, &v) in self.i[c].iter_mut().zip(&shifted) {
                        *o = v as i16;
                    }
                }
                Kind::I32 => {
                    for (o, &v) in self.w[c].iter_mut().zip(&shifted) {
                        *o = v as i32;
                    }
                }
                Kind::F64 => {
                    for (o, &v) in self.d[c].iter_mut().zip(&shifted) {
                        *o = v as f64;
                    }
                }
                Kind::I64 => self.l[c].copy_from_slice(&shifted),
            }
        }
        // The plan gives all three joined components the same storage type.
        // The 16- and 32-bit integer branches widen intermediates before
        // storage.
        if plan.mct {
            match plan.comps[0].kind {
                Kind::F32 => {
                    let [a, b, c, ..] = &mut *self.f else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let rgb = [*y, *u, *v];
                        let ict =
                            |row: &[f32; 3]| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                        (*y, *u, *v) = (
                            ict(&kernels::ICT[0]),
                            ict(&kernels::ICT[1]),
                            ict(&kernels::ICT[2]),
                        );
                    }
                }
                Kind::I16 => {
                    let [a, b, c, ..] = &mut *self.i else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (i32::from(*y), i32::from(*u), i32::from(*v));
                        (*y, *u, *v) = (
                            ((r + 2 * g + b) >> 2) as i16,
                            (b - g) as i16,
                            (r - g) as i16,
                        );
                    }
                }
                Kind::I32 => {
                    let [a, b, c, ..] = &mut *self.w else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (i64::from(*y), i64::from(*u), i64::from(*v));
                        (*y, *u, *v) = (
                            ((r + 2 * g + b) >> 2) as i32,
                            (b - g) as i32,
                            (r - g) as i32,
                        );
                    }
                }
                Kind::F64 => {
                    let [a, b, c, ..] = &mut *self.d else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let rgb = [*y, *u, *v];
                        let ict =
                            |row: &[f64; 3]| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                        (*y, *u, *v) = (ict(&ICT_64[0]), ict(&ICT_64[1]), ict(&ICT_64[2]));
                    }
                }
                Kind::I64 => {
                    let [a, b, c, ..] = &mut *self.l else {
                        unreachable!("the colour transform joins three components")
                    };
                    for ((y, u), v) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let (r, g, b) = (*y, *u, *v);
                        (*y, *u, *v) = ((r + 2 * g + b) >> 2, b - g, r - g);
                    }
                }
            }
        }
        Ok(())
    }

    /// Transforms each component's plane, tile-component `rects[c]`, by its
    /// levels of its wavelet; [`Error::OutOfMemory`] where the system
    /// refuses the transform's working memory.
    pub(crate) fn transform(
        &mut self,
        level: Level,
        forward: &mut Forward,
        plan: &Plan,
        rects: &[Rect],
    ) -> Result<(), Error> {
        for (c, comp) in plan.comps.iter().enumerate() {
            let levels = comp.style.levels;
            match comp.kind {
                Kind::F32 => forward.run(level, &mut self.f[c], rects[c], levels)?,
                Kind::I16 => forward.run(level, &mut self.i[c], rects[c], levels)?,
                Kind::I32 => forward.run(level, &mut self.w[c], rects[c], levels)?,
                Kind::F64 => forward.run(level, &mut self.d[c], rects[c], levels)?,
                Kind::I64 => forward.run(level, &mut self.l[c], rects[c], levels)?,
            }
        }
        Ok(())
    }

    /// Quantises row `src..src + out.len()` of component `c`'s plane into
    /// `out`, by `m` for the 9/7, giving the magnitudes' OR.
    pub(crate) fn quantise(
        &self,
        level: Level,
        kind: Kind,
        c: usize,
        src: usize,
        out: &mut [u32],
        m: f32,
    ) -> u32 {
        let n = out.len();
        match kind {
            Kind::F32 => vector::quantise_f32(level, out, &self.f[c][src..src + n], m),
            Kind::I16 => kernels::quantise_i16(out, &self.i[c][src..src + n]),
            Kind::I32 => kernels::quantise_i32(out, &self.w[c][src..src + n]),
            Kind::F64 | Kind::I64 => unreachable!("deep components are quantised wide"),
        }
    }

    /// As [`quantise`](Self::quantise), into 64-bit magnitudes with the sign
    /// in bit 63.
    pub(crate) fn quantise_wide(
        &self,
        kind: Kind,
        c: usize,
        src: usize,
        out: &mut [u64],
        m: f64,
    ) -> u64 {
        let n = out.len();
        let ints =
            |v: &mut dyn Iterator<Item = i64>, out: &mut [u64]| kernels::quantise_int_wide(out, v);
        match kind {
            Kind::F32 => kernels::quantise_wide(
                out,
                self.f[c][src..src + n].iter().map(|&v| f64::from(v)),
                m,
            ),
            Kind::F64 => kernels::quantise_wide(out, self.d[c][src..src + n].iter().copied(), m),
            Kind::I16 => ints(
                &mut self.i[c][src..src + n].iter().map(|&v| i64::from(v)),
                out,
            ),
            Kind::I32 => ints(
                &mut self.w[c][src..src + n].iter().map(|&v| i64::from(v)),
                out,
            ),
            Kind::I64 => ints(&mut self.l[c][src..src + n].iter().copied(), out),
        }
    }

    /// An estimate of the bits Tier-1 codes for the first three reversible
    /// components' planes, in tenths of a bit: the bits of each nonzero
    /// coefficient's magnitude and its sign, and a tenth of a bit for each
    /// zero.
    pub(crate) fn rct_estimate(&self, kind: Kind) -> u64 {
        fn bits(m: u32) -> u64 {
            match m {
                0 => 1,
                m => 10 * u64::from(33 - m.leading_zeros()),
            }
        }
        match kind {
            Kind::I16 => self.i[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| bits(u32::from(c.unsigned_abs())))
                .sum(),
            Kind::I32 => self.w[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| bits(c.unsigned_abs()))
                .sum(),
            Kind::I64 => self.l[..3]
                .iter()
                .flat_map(|p| p.iter())
                .map(|&c| match c.unsigned_abs() {
                    0 => 1,
                    m => 10 * u64::from(65 - m.leading_zeros()),
                })
                .sum(),
            Kind::F32 | Kind::F64 => 0,
        }
    }
}
