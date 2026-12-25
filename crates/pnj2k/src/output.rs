//! What a decode gives: interleaved pixels, or one plane per component.

use crate::codestream::ChannelDefinition;
use crate::codestream::Rect;
use crate::few::Few;
use crate::{Error, Warning, jp2::Jp2Header};

/// An interleaved pixel format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    /// One 8-bit channel.
    Gray8,
    /// Two 8-bit channels.
    GrayAlpha8,
    /// Three 8-bit channels.
    Rgb8,
    /// Four 8-bit channels.
    Rgba8,
    /// One 16-bit channel.
    Gray16,
    /// Two 16-bit channels.
    GrayAlpha16,
    /// Three 16-bit channels.
    Rgb16,
    /// Four 16-bit channels.
    Rgba16,
}

impl PixelFormat {
    /// The number of channels per pixel.
    #[must_use]
    pub fn channels(self) -> usize {
        match self {
            Self::Gray8 | Self::Gray16 => 1,
            Self::GrayAlpha8 | Self::GrayAlpha16 => 2,
            Self::Rgb8 | Self::Rgb16 => 3,
            Self::Rgba8 | Self::Rgba16 => 4,
        }
    }

    /// The number of bits per channel: 8 or 16.
    #[must_use]
    pub fn bits(self) -> u32 {
        match self {
            Self::Gray8 | Self::GrayAlpha8 | Self::Rgb8 | Self::Rgba8 => 8,
            _ => 16,
        }
    }

    /// The format with `channels` channels of `bits` bits, if there is one.
    #[must_use]
    pub fn from_channels(channels: usize, bits: u32) -> Option<Self> {
        Some(match (channels, bits) {
            (1, 8) => Self::Gray8,
            (2, 8) => Self::GrayAlpha8,
            (3, 8) => Self::Rgb8,
            (4, 8) => Self::Rgba8,
            (1, 16) => Self::Gray16,
            (2, 16) => Self::GrayAlpha16,
            (3, 16) => Self::Rgb16,
            (4, 16) => Self::Rgba16,
            _ => return None,
        })
    }
}

/// The pixel format and size a decode into pixels gives.
///
/// [`Codestream::decoded_shape`](crate::Codestream::decoded_shape) works it
/// out from the headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct DecodedShape {
    /// The pixel format.
    pub format: PixelFormat,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Interleaved samples: bytes for the 8-bit formats, `u16` for the 16-bit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Pixels {
    /// 8-bit samples.
    U8(Vec<u8>),
    /// 16-bit samples.
    U16(Vec<u16>),
}

/// A decoded image of interleaved pixels, row after row with no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: PixelFormat,
    pub(crate) pixels: Pixels,
    pub(crate) reach: Reach,
    pub(crate) warnings: Vec<Warning>,
}

impl Image {
    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixel format.
    #[must_use]
    pub fn format(&self) -> PixelFormat {
        self.format
    }

    /// The samples, of either width.
    #[must_use]
    pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    /// The samples of an 8-bit format, or `None` for a 16-bit one.
    #[must_use]
    pub fn as_u8(&self) -> Option<&[u8]> {
        match &self.pixels {
            Pixels::U8(v) => Some(v),
            Pixels::U16(_) => None,
        }
    }

    /// The samples of a 16-bit format, or `None` for an 8-bit one.
    #[must_use]
    pub fn as_u16(&self) -> Option<&[u16]> {
        match &self.pixels {
            Pixels::U16(v) => Some(v),
            Pixels::U8(_) => None,
        }
    }

    /// Takes the samples.
    #[must_use]
    pub fn into_pixels(self) -> Pixels {
        self.pixels
    }

    /// What the data held for each resolution.
    #[must_use]
    pub fn reach(&self) -> &Reach {
        &self.reach
    }

    /// What the parse and the decode worked around.
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }
}

/// A caller's buffer to decode into: rows of interleaved samples `stride`
/// samples apart.
///
/// Its width and height must be the decode's
/// ([`Codestream::decoded_shape`](crate::Codestream::decoded_shape)), its
/// stride at least `width * channels`, and its length at least
/// `(height - 1) * stride + width * channels`: every row but the last at
/// its stride, the last only as long as its pixels.
#[derive(Debug)]
pub struct ImageMut<'a> {
    pub(crate) samples: SamplesMut<'a>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
}

#[derive(Debug)]
pub(crate) enum SamplesMut<'a> {
    U8(&'a mut [u8]),
    U16(&'a mut [u16]),
}

impl<'a> ImageMut<'a> {
    /// A buffer for an 8-bit format, `stride` bytes from one row to the
    /// next.
    pub fn new(buf: &'a mut [u8], width: u32, height: u32, stride: usize) -> Self {
        Self {
            samples: SamplesMut::U8(buf),
            width,
            height,
            stride,
        }
    }

    /// A buffer for a 16-bit format, `stride` samples from one row to the
    /// next.
    pub fn new_u16(buf: &'a mut [u16], width: u32, height: u32, stride: usize) -> Self {
        Self {
            samples: SamplesMut::U16(buf),
            width,
            height,
            stride,
        }
    }
}

/// What a decode into a caller's buffer did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub(crate) format: PixelFormat,
    pub(crate) reach: Reach,
    /// Held in place while there are no more than two, as a prefix's
    /// truncation and its tile-part's claimed length are: a decode into a
    /// caller's buffer then allocates nothing to report them.
    pub(crate) warnings: Few<Warning>,
}

impl Decoded {
    /// The pixel format written.
    #[must_use]
    pub fn format(&self) -> PixelFormat {
        self.format
    }

    /// What the data held for each resolution.
    #[must_use]
    pub fn reach(&self) -> &Reach {
        &self.reach
    }

    /// What the parse and the decode worked around.
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }
}

/// One component's samples, at its own size, precision and signedness.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) precision: u8,
    pub(crate) signed: bool,
    pub(crate) samples: Samples,
}

/// A plane's samples, row after row with no padding.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Samples {
    /// Integer samples of components up to 31 bits.
    I32(Vec<i32>),
    /// Integer samples of deeper components.
    I64(Vec<i64>),
    /// Unrounded, unclamped samples of components up to 16 bits.
    ///
    /// Given where the request asked for floating point.
    F32(Vec<f32>),
    /// Unrounded, unclamped samples of deeper components, where the request
    /// asked for floating point.
    F64(Vec<f64>),
}

impl Samples {
    fn try_clone(&self) -> Result<Self, Error> {
        fn copy<T: Copy>(samples: &[T]) -> Result<Vec<T>, Error> {
            let mut out = Vec::new();
            out.try_reserve_exact(samples.len())?;
            out.extend_from_slice(samples);
            Ok(out)
        }

        Ok(match self {
            Self::I32(v) => Self::I32(copy(v)?),
            Self::I64(v) => Self::I64(copy(v)?),
            Self::F32(v) => Self::F32(copy(v)?),
            Self::F64(v) => Self::F64(copy(v)?),
        })
    }

    /// Sample `i` as an integer, rounding floating-point samples.
    pub(crate) fn int(&self, i: usize) -> i64 {
        match self {
            Samples::I32(v) => i64::from(v[i]),
            Samples::I64(v) => v[i],
            Samples::F32(v) => v[i].round_ties_even() as i64,
            Samples::F64(v) => v[i].round_ties_even() as i64,
        }
    }
}

impl Plane {
    /// Width in samples.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in samples.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Where the plane starts on the component's own grid, at the
    /// resolution decoded.
    #[must_use]
    pub fn origin(&self) -> (u32, u32) {
        (self.x0, self.y0)
    }

    /// The number of bits per sample.
    #[must_use]
    pub fn precision(&self) -> u8 {
        self.precision
    }

    /// Whether samples are signed.
    #[must_use]
    pub fn signed(&self) -> bool {
        self.signed
    }

    /// The samples.
    #[must_use]
    pub fn samples(&self) -> &Samples {
        &self.samples
    }

    /// Takes the sample buffer without copying it.
    ///
    /// Read the plane's size, origin, precision and signedness before
    /// consuming it where needed.
    #[must_use]
    pub fn into_samples(self) -> Samples {
        self.samples
    }

    /// The samples, where they are `i32`.
    #[must_use]
    pub fn as_i32(&self) -> Option<&[i32]> {
        match &self.samples {
            Samples::I32(v) => Some(v),
            _ => None,
        }
    }

    /// Sample `(x, y)` as an integer, floating-point samples rounded half
    /// to even.
    ///
    /// # Panics
    ///
    /// Where `(x, y)` lies outside the plane.
    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> i64 {
        assert!(
            x < self.width && y < self.height,
            "({x}, {y}) is outside the plane"
        );
        self.samples.int(self.index(x, y))
    }

    /// The index of sample `(x, y)` in the samples.
    fn index(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }

    /// How many samples the plane has.
    pub(crate) fn len(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// A plane of the same size and place holding `samples`, unsigned
    /// samples of `bits` bits.
    pub(crate) fn with_samples(&self, samples: Vec<i32>, bits: u32) -> Plane {
        Plane {
            width: self.width,
            height: self.height,
            x0: self.x0,
            y0: self.y0,
            precision: bits as u8,
            signed: false,
            samples: Samples::I32(samples),
        }
    }

    /// Upsamples a plane whose samples lie as `x` and `y` say into `out`
    /// at the decoded resolution. A pixel takes the sample at or before it
    /// on the reference grid (T.800 B.2) or, where `interpolate`, a linear
    /// blend of the four about it, each placed as its lattice says; past
    /// the plane's edge its nearest sample stands. T.803 G.3 b leaves the
    /// upsampling method open.
    pub(crate) fn upsample(
        self,
        x: Lattice,
        y: Lattice,
        out: Rect,
        interpolate: bool,
    ) -> Result<Plane, Error> {
        let placed = interpolate && (x.offset != 0 || y.offset != 0);
        if !placed
            && (self.x0, self.y0, self.width, self.height)
                == (out.x0, out.y0, out.width(), out.height())
        {
            return Ok(self);
        }
        let frame = self.frame();
        // The most parts a blend is the sum of.
        let parts = Phases::new(x).parts * Phases::new(y).parts;
        if self.len() == 0 && out.area() != 0 {
            // Pixels to make and no sample to make them of, which a decode
            // refuses before it decodes anything.
            return Err(Error::InvalidRequest(
                "a component asked for holds no sample to upsample",
            ));
        }
        let samples = if out.area() == 0 {
            // No pixel to make.
            match &self.samples {
                Samples::I32(_) => Samples::I32(Vec::new()),
                Samples::I64(_) => Samples::I64(Vec::new()),
                Samples::F32(_) => Samples::F32(Vec::new()),
                Samples::F64(_) => Samples::F64(Vec::new()),
            }
        } else {
            match &self.samples {
                Samples::I32(v) => {
                    let rows = Channel::new(frame, v, x, y, out, interpolate)?;
                    Samples::I32(gather(rows, out)?)
                }
                Samples::I64(v) if interpolate && fits_i64(v, parts) => {
                    Samples::I64(gather(Blended::<_, i64>::new(frame, v, x, y, out)?, out)?)
                }
                Samples::I64(v) if interpolate => {
                    Samples::I64(gather(Blended::<_, i128>::new(frame, v, x, y, out)?, out)?)
                }
                Samples::F32(v) if interpolate => {
                    Samples::F32(gather(Blended::<_, f32>::new(frame, v, x, y, out)?, out)?)
                }
                Samples::F64(v) if interpolate => {
                    Samples::F64(gather(Blended::<_, f64>::new(frame, v, x, y, out)?, out)?)
                }
                Samples::I64(v) => Samples::I64(gather(Repeated::new(frame, v, x, y, out)?, out)?),
                Samples::F32(v) => Samples::F32(gather(Repeated::new(frame, v, x, y, out)?, out)?),
                Samples::F64(v) => Samples::F64(gather(Repeated::new(frame, v, x, y, out)?, out)?),
            }
        };
        Ok(Plane {
            width: out.width(),
            height: out.height(),
            x0: out.x0,
            y0: out.y0,
            samples,
            ..self
        })
    }

    /// Where the plane's samples lie.
    fn frame(&self) -> Frame {
        Frame {
            x0: self.x0,
            y0: self.y0,
            width: self.width,
            height: self.height,
        }
    }
}

/// Where a plane's samples lie on its component's own grid, at the
/// resolution decoded. It holds a sample: `width` and `height` are not 0.
#[derive(Clone, Copy, Debug)]
struct Frame {
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
}

impl Frame {
    /// How a line of `n` samples from the one numbered `first` lies over
    /// the plane's columns: how many come before its first column, for
    /// which that one stands; where those it holds end, which start at
    /// its column `from`; its last column stands for the rest.
    fn span(&self, first: i64, n: usize) -> (usize, usize, usize) {
        let (x0, w) = (i64::from(self.x0), i64::from(self.width));
        let before = (x0 - first).clamp(0, n as i64);
        let held = (x0 + w - first).clamp(before, n as i64);
        let from = (first + before - x0).clamp(0, w);
        (before as usize, held as usize, from as usize)
    }

    /// The plane's line of the samples numbered `i` down, the nearest
    /// where it holds none.
    fn line_of<'a, T>(&self, src: &'a [T], i: i64) -> &'a [T] {
        let w = self.width as usize;
        let r = (i - i64::from(self.y0)).clamp(0, i64::from(self.height) - 1) as usize;
        &src[r * w..][..w]
    }

    /// Whether the plane holds a sample for every pixel of `out`, where
    /// its samples are the pixels.
    fn holds(&self, out: Rect) -> bool {
        let (x1, y1) = (
            u64::from(self.x0) + u64::from(self.width),
            u64::from(self.y0) + u64::from(self.height),
        );
        self.x0 <= out.x0 && self.y0 <= out.y0 && u64::from(out.x1) <= x1 && u64::from(out.y1) <= y1
    }
}

/// A plane upsampled a row of pixels at a time: whoever takes the rows
/// writes the pixels' memory once and in order, and need hold no plane of
/// the pixels' size.
trait Upsampled<T> {
    /// Row `u` of the pixels, by its place on the grid at the resolution
    /// decoded.
    fn row(&mut self, u: u32) -> &[T];
}

/// The rows of the pixels `out`, gathered as a plane's samples.
fn gather<T: Copy>(mut rows: impl Upsampled<T>, out: Rect) -> Result<Vec<T>, Error> {
    let len = (out.width() as usize)
        .checked_mul(out.height() as usize)
        .ok_or(Error::OutOfMemory)?;
    let mut v = Vec::new();
    v.try_reserve_exact(len)?;
    for u in out.y0..out.y1 {
        v.extend_from_slice(rows.row(u));
    }
    Ok(v)
}

/// Rows that repeat samples: each pixel takes the sample at or before it.
/// A row is made once for each line of samples and given again for each
/// row that repeats it.
struct Repeated<'a, T> {
    frame: Frame,
    src: &'a [T],
    dx: u32,
    dy: u32,
    /// The pixels' columns.
    x: (u32, u32),
    row: Vec<T>,
    /// The line of samples `row` holds.
    held: Option<usize>,
}

impl<'a, T: Copy> Repeated<'a, T> {
    fn new(frame: Frame, src: &'a [T], x: Lattice, y: Lattice, out: Rect) -> Result<Self, Error> {
        let mut row = Vec::new();
        row.try_reserve_exact(out.width() as usize)?;
        Ok(Self {
            frame,
            src,
            dx: x.d,
            dy: y.d,
            x: (out.x0, out.x1),
            row,
            held: None,
        })
    }
}

impl<T: Copy> Upsampled<T> for Repeated<'_, T> {
    fn row(&mut self, u: u32) -> &[T] {
        let f = self.frame;
        let w = f.width as usize;
        let sy = (u / self.dy).saturating_sub(f.y0).min(f.height - 1) as usize;
        if self.held != Some(sy) {
            self.held = Some(sy);
            let line = &self.src[sy * w..][..w];
            self.row.clear();
            // The sample at or before each pixel, counted along.
            let (mut i, mut k) = (self.x.0 / self.dx, self.x.0 % self.dx);
            for _ in self.x.0..self.x.1 {
                self.row
                    .push(line[i.saturating_sub(f.x0).min(f.width - 1) as usize]);
                k += 1;
                if k == self.dx {
                    (i, k) = (i + 1, 0);
                }
            }
        }
        &self.row
    }
}

/// Rows interpolated between the samples about each pixel, in the
/// arithmetic `M`: each row from one line of samples, the blend down the
/// columns of the two lines it lies between, and then along that line. A
/// pixel on a sample is that sample, and every other lies within the range
/// of its four.
struct Blended<'a, T, M> {
    frame: Frame,
    src: &'a [T],
    px: Phases,
    py: Phases,
    /// The pixels' first column.
    x0: u32,
    /// The sample at or before the first pixel, which the line starts at.
    first: i64,
    /// How the line lies over the plane's columns ([`Frame::span`]).
    span: (usize, usize, usize),
    /// The samples a row's pixels lie among: from the one at or before the
    /// first pixel to the one after the last.
    line: Vec<M>,
    row: Vec<T>,
}

impl<'a, T: Copy + Default, M: Arith<T>> Blended<'a, T, M> {
    fn new(frame: Frame, src: &'a [T], x: Lattice, y: Lattice, out: Rect) -> Result<Self, Error> {
        let (px, py) = (Phases::new(x), Phases::new(y));
        let first = px.at(out.x0).0;
        let n = (px.at(out.x1 - 1).0 - first) as usize + 2;
        Ok(Self {
            frame,
            src,
            x0: out.x0,
            first,
            span: frame.span(first, n),
            line: filled(n, M::default())?,
            row: filled(out.width() as usize, T::default())?,
            px,
            py,
        })
    }
}

impl<T: Copy + Default, M: Arith<T>> Upsampled<T> for Blended<'_, T, M> {
    fn row(&mut self, u: u32) -> &[T] {
        let (frame, line) = (self.frame, &mut self.line);
        let (before, held, from) = self.span;
        let w = frame.width as usize;
        let (i, wy) = self.py.at(u);
        let (a, b) = (frame.line_of(self.src, i), frame.line_of(self.src, i + 1));
        // A row of pixels on a line of samples is that line alone.
        let parts = if wy == 0 {
            line[..before].fill(M::of(a[0]));
            line[held..].fill(M::of(a[w - 1]));
            for (m, &s) in line[before..held].iter_mut().zip(&a[from..]) {
                *m = M::of(s);
            }
            self.px.parts
        } else {
            let parts = self.py.parts;
            let down = |s: T, t: T| M::blend(M::of(s), M::of(t), wy, parts);
            line[..before].fill(down(a[0], b[0]));
            line[held..].fill(down(a[w - 1], b[w - 1]));
            let below = &b[from..];
            for ((m, &s), &t) in line[before..held].iter_mut().zip(&a[from..]).zip(below) {
                *m = down(s, t);
            }
            self.px.parts * parts
        };
        self.px
            .across(&mut self.row, line, self.x0, self.first, parts);
        &self.row
    }
}

/// [`Blended`] rows for the usual case: samples 1 or 2 pixels apart each
/// way, lying where the grid numbers them, whose sums of four fit 32 bits.
/// Every weight is then a whole or a half, and a pixel a sum and a shift,
/// which a compiler makes vector instructions of for any processor; of
/// 32-bit multiplications by weights it knows only as it runs, it does
/// not.
struct Halved<'a> {
    frame: Frame,
    src: &'a [i32],
    dx: u32,
    dy: u32,
    /// Whether the first pixel lies between two samples.
    odd: usize,
    span: (usize, usize, usize),
    line: Vec<i32>,
    row: Vec<i32>,
}

impl<'a> Halved<'a> {
    fn new(frame: Frame, src: &'a [i32], dx: u32, dy: u32, out: Rect) -> Result<Self, Error> {
        let first = i64::from(out.x0 / dx);
        let n = (i64::from((out.x1 - 1) / dx) - first) as usize + 2;
        Ok(Self {
            frame,
            src,
            dx,
            dy,
            odd: (out.x0 % dx) as usize,
            span: frame.span(first, n),
            line: filled(n, 0)?,
            row: filled(out.width() as usize, 0)?,
        })
    }
}

impl Upsampled<i32> for Halved<'_> {
    fn row(&mut self, u: u32) -> &[i32] {
        let (frame, line, row) = (self.frame, &mut self.line, &mut self.row);
        let (before, held, from) = self.span;
        let w = frame.width as usize;
        let i = i64::from(u / self.dy);
        let (a, b) = (frame.line_of(self.src, i), frame.line_of(self.src, i + 1));
        // The line is the samples' own, or the sums of two lines' where
        // the row lies between them: `1 << down` parts.
        let down = u32::from(!u.is_multiple_of(self.dy));
        if down == 0 {
            line[..before].fill(a[0]);
            line[held..].fill(a[w - 1]);
            line[before..held].copy_from_slice(&a[from..][..held - before]);
        } else {
            line[..before].fill(a[0] + b[0]);
            line[held..].fill(a[w - 1] + b[w - 1]);
            let below = &b[from..];
            for ((m, &s), &t) in line[before..held].iter_mut().zip(&a[from..]).zip(below) {
                *m = s + t;
            }
        }
        // A pixel on a sample of the line, and one between two.
        let on = |m: i32| (m + down as i32) >> down;
        let between = |l: i32, r: i32| (l + r + (1 << down)) >> (down + 1);
        if self.dx == 1 {
            for (o, &m) in row.iter_mut().zip(&*line) {
                *o = on(m);
            }
        } else {
            // The first pixel may lie between the first two samples; pairs
            // follow, on a sample and then between it and the next; the
            // last pixel may lie on a sample alone.
            let odd = self.odd;
            let (head, pairs) = row.split_at_mut(odd);
            if let Some(o) = head.first_mut() {
                *o = between(line[0], line[1]);
            }
            let (pairs, rest) = pairs.as_chunks_mut::<2>();
            for (o, m) in pairs.iter_mut().zip(line[odd..].windows(2)) {
                *o = [on(m[0]), between(m[0], m[1])];
            }
            if let Some(o) = rest.first_mut() {
                *o = on(line[odd + pairs.len()]);
            }
        }
        row
    }
}

/// What an upsampling a row at a time keeps for each plane beside its
/// rows: the plane's place, and each pixel's place among its samples.
pub(crate) const ROW_STATE: usize = size_of::<Channel<'static>>();

/// The rows of one plane of 32-bit integers, upsampled as its lattices and
/// the request say, in whichever form takes it.
enum Channel<'a> {
    /// A plane whose samples are the pixels: its own rows, each from the
    /// sample at `at` in its line of `width`, the pixels' first row `y0`
    /// and their width `w`.
    Own {
        src: &'a [i32],
        width: usize,
        at: usize,
        y0: u32,
        w: usize,
    },
    Repeated(Repeated<'a, i32>),
    Halved(Halved<'a>),
    /// Blends whose sums fit 32 bits, and those that take 64.
    Narrow(Blended<'a, i32, i32>),
    Wide(Blended<'a, i32, i64>),
}

impl<'a> Channel<'a> {
    fn new(
        frame: Frame,
        src: &'a [i32],
        x: Lattice,
        y: Lattice,
        out: Rect,
        interpolate: bool,
    ) -> Result<Self, Error> {
        let placed = interpolate && (x.offset != 0 || y.offset != 0);
        if !placed && x.d == 1 && y.d == 1 && frame.holds(out) {
            return Ok(Self::Own {
                src,
                width: frame.width as usize,
                at: (out.y0 - frame.y0) as usize * frame.width as usize
                    + (out.x0 - frame.x0) as usize,
                y0: out.y0,
                w: out.width() as usize,
            });
        }
        if !interpolate {
            return Ok(Self::Repeated(Repeated::new(frame, src, x, y, out)?));
        }
        // The most parts a blend is the sum of.
        let parts = Phases::new(x).parts * Phases::new(y).parts;
        let fits = fits_i32(src, parts);
        Ok(if fits && !placed && x.d <= 2 && y.d <= 2 {
            Self::Halved(Halved::new(frame, src, x.d, y.d, out)?)
        } else if fits {
            Self::Narrow(Blended::new(frame, src, x, y, out)?)
        } else {
            Self::Wide(Blended::new(frame, src, x, y, out)?)
        })
    }
}

impl Upsampled<i32> for Channel<'_> {
    fn row(&mut self, u: u32) -> &[i32] {
        match self {
            Self::Own {
                src,
                width,
                at,
                y0,
                w,
            } => &src[*at + (u - *y0) as usize * *width..][..*w],
            Self::Repeated(rows) => rows.row(u),
            Self::Halved(rows) => rows.row(u),
            Self::Narrow(rows) => rows.row(u),
            Self::Wide(rows) => rows.row(u),
        }
    }
}

/// How a component's samples lie along one axis of the pixels an upsampled
/// decode gives: sample `i` at pixel `i * d + offset / 2^scale`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lattice {
    /// A sample every `d` pixels, 1 to 255: the component's subsampling
    /// over the pixels' pitch on the reference grid.
    pub(crate) d: u32,
    /// How far the samples lie past the pixels the reference grid numbers
    /// them for, in pixels over 2^`scale`: what the component's
    /// registration (CRG) comes to against the pixels', less than 255
    /// pixels either way. Replication ignores it.
    pub(crate) offset: i64,
    /// The offset's binary point, at most 48.
    pub(crate) scale: u32,
}

impl Lattice {
    /// Samples where the reference grid numbers them, `d` pixels apart.
    pub(crate) fn new(d: u32) -> Self {
        Self {
            d,
            offset: 0,
            scale: 0,
        }
    }
}

/// One axis of an interpolation. Pixel `u` lies between the sample
/// `u / d + shift[u % d]` and the next, the next weighing `weight[u % d]`
/// parts of `parts`: a lattice repeats every `d` pixels.
struct Phases {
    d: u32,
    /// `d` where the samples lie as the grid numbers them, the weights
    /// then exact, and 256 where they are offset.
    parts: u32,
    shift: [i16; 255],
    weight: [u16; 255],
}

impl Phases {
    fn new(l: Lattice) -> Self {
        let mut p = Self {
            d: l.d,
            parts: l.d,
            shift: [0; 255],
            weight: [0; 255],
        };
        if l.offset == 0 {
            for k in 0..l.d {
                p.weight[k as usize] = k as u16;
            }
            return p;
        }
        // Offset samples: each pixel's place among them to the nearest
        // 256th of their separation, far finer than a sample's depth
        // shows.
        p.parts = 256;
        let step = i128::from(l.d) << l.scale;
        for k in 0..l.d {
            let at = (i128::from(k) << l.scale) - i128::from(l.offset);
            let (mut i, mut w) = (
                at.div_euclid(step),
                (at.rem_euclid(step) * 512 + step) / (2 * step),
            );
            if w == 256 {
                (i, w) = (i + 1, 0);
            }
            p.shift[k as usize] = i as i16;
            p.weight[k as usize] = w as u16;
        }
        p
    }

    /// The sample at or before pixel `u`, by its index in the component,
    /// which the component may not reach, and the parts the next weighs.
    fn at(&self, u: u32) -> (i64, u32) {
        let k = (u % self.d) as usize;
        (
            i64::from(u / self.d) + i64::from(self.shift[k]),
            u32::from(self.weight[k]),
        )
    }

    /// Fills `row`, the pixels from `x0`, from `line`, the samples from
    /// the one numbered `first`, each already `parts / self.parts` parts.
    fn across<T, M: Arith<T>>(&self, row: &mut [T], line: &[M], x0: u32, first: i64, parts: u32) {
        let one = |x: u32| {
            let (i, w) = self.at(x);
            let t = (i - first) as usize;
            M::blend(line[t], line[t + 1], w, self.parts).finish(parts)
        };
        match self.d {
            // Every pixel lies alike between two samples.
            1 => {
                let w = u32::from(self.weight[0]);
                for (o, m) in row.iter_mut().zip(line.windows(2)) {
                    *o = M::blend(m[0], m[1], w, self.parts).finish(parts);
                }
            }
            // Pixels in pairs, the second a sample on from the first or
            // between the same two.
            2 => {
                let odd = (x0 % 2) as usize;
                let last = x0 + row.len() as u32 - 1;
                let (head, pairs) = row.split_at_mut(odd.min(row.len()));
                if let Some(o) = head.first_mut() {
                    *o = one(x0);
                }
                let even = x0 + odd as u32;
                let (w0, w1) = (u32::from(self.weight[0]), u32::from(self.weight[1]));
                let on = usize::from(self.shift[1] != self.shift[0]);
                let t = (self.at(even).0 - first) as usize;
                let (pairs, rest) = pairs.as_chunks_mut::<2>();
                let about = line[t.min(line.len())..].windows(2 + on);
                for (o, m) in pairs.iter_mut().zip(about) {
                    o[0] = M::blend(m[0], m[1], w0, self.parts).finish(parts);
                    o[1] = M::blend(m[on], m[on + 1], w1, self.parts).finish(parts);
                }
                if let Some(o) = rest.first_mut() {
                    *o = one(last);
                }
            }
            _ => {
                for (o, x) in row.iter_mut().zip(x0..) {
                    *o = one(x);
                }
            }
        }
    }
}

/// The arithmetic samples of type `T` are interpolated in.
trait Arith<T>: Copy + Default {
    /// A sample as it is blended.
    fn of(s: T) -> Self;

    /// `a` and `b` blended, `b` weighing `w` parts of `parts` and `a` the
    /// rest.
    fn blend(a: Self, b: Self, w: u32, parts: u32) -> Self;

    /// The sample that a blend of `parts` parts in all comes to.
    fn finish(self, parts: u32) -> T;
}

/// Integers are blended exactly, as the sum of each sample times its
/// parts, and rounded once to the nearest, a half upwards whatever the
/// sign: a component and the same one offset interpolate alike. `$parts`
/// takes a count of parts, at most 65,536, into the arithmetic, and
/// `$narrow` a blend, which lies between its samples, back to a sample.
macro_rules! integer_arithmetic {
    ($($t:ty, $m:ty, $parts:expr, $narrow:expr;)*) => {$(
        impl Arith<$t> for $m {
            #[inline]
            fn of(s: $t) -> Self {
                Self::from(s)
            }

            #[inline]
            fn blend(a: Self, b: Self, w: u32, parts: u32) -> Self {
                let wide = $parts;
                a * wide(parts - w) + b * wide(w)
            }

            #[inline]
            fn finish(self, parts: u32) -> $t {
                let (wide, narrow) = ($parts, $narrow);
                let v = self + wide(parts / 2);
                if parts.is_power_of_two() {
                    narrow(v >> parts.trailing_zeros())
                } else {
                    narrow(v.div_euclid(wide(parts)))
                }
            }
        }
    )*};
}

integer_arithmetic! {
    i32, i32, |n: u32| n as i32, |v: i32| v;
    i32, i64, i64::from, |v: i64| v as i32;
    i64, i64, i64::from, |v: i64| v;
    i64, i128, i128::from, |v: i128| v as i64;
}

/// Whether blends of `parts` parts of the samples fit 32 bits, a rounding
/// half and all: the common case, and twice the samples to an instruction.
fn fits_i32(samples: &[i32], parts: u32) -> bool {
    let most = samples.iter().fold(0, |m, s| m.max(s.unsigned_abs()));
    i32::try_from(u64::from(most) * u64::from(parts) + u64::from(parts / 2)).is_ok()
}

/// Whether blends of `parts` parts of the samples fit 64 bits.
fn fits_i64(samples: &[i64], parts: u32) -> bool {
    let most = samples.iter().fold(0, |m, s| m.max(s.unsigned_abs()));
    i64::try_from(u128::from(most) * u128::from(parts) + u128::from(parts / 2)).is_ok()
}

/// Floating-point samples are blended as they are. A pixel on a sample is
/// that sample, whatever its neighbour holds.
macro_rules! float_arithmetic {
    ($($t:ty),*) => {$(
        impl Arith<$t> for $t {
            #[inline]
            fn of(s: $t) -> Self {
                s
            }

            #[inline]
            fn blend(a: Self, b: Self, w: u32, parts: u32) -> Self {
                if w == 0 {
                    a
                } else {
                    a + (b - a) * (w as $t / parts as $t)
                }
            }

            #[inline]
            fn finish(self, _: u32) -> $t {
                self
            }
        }
    )*};
}

float_arithmetic!(f32, f64);

/// The requested components' planes, from
/// [`Decoder::decode_planes`](crate::Decoder::decode_planes).
#[derive(Clone, Debug, PartialEq)]
pub struct Planes {
    #[expect(
        clippy::struct_field_names,
        reason = "the planes are what the type holds, beside what the decode reports of them"
    )]
    pub(crate) planes: Vec<Plane>,
    pub(crate) reach: Reach,
    pub(crate) warnings: Vec<Warning>,
}

impl Planes {
    /// The planes of the components the request asked for, in order.
    #[must_use]
    pub fn planes(&self) -> &[Plane] {
        &self.planes
    }

    /// Takes the planes.
    #[must_use]
    pub fn into_planes(self) -> Vec<Plane> {
        self.planes
    }

    /// What the data held for each resolution.
    #[must_use]
    pub fn reach(&self) -> &Reach {
        &self.reach
    }

    /// What the parse and the decode worked around.
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }
}

/// Discard levels a [`Reach`] can describe: none to 32.
pub(crate) const REACH_LEVELS: usize = 33;

/// How much of the codestream the data held.
///
/// For each number of discarded resolution levels, it gives the quality
/// layers whose packets were all wholly present for the resolutions such a
/// decode needs, in the tiles a decode reads.
///
/// A decode that discards levels reads a tile's packets only as far as the
/// last of the resolutions it keeps, and its reach counts for its own
/// number of discards and more alone. [`Codestream::reach`] reads every
/// packet.
///
/// [`Codestream::reach`]: crate::Codestream::reach
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub(crate) layers: [u16; REACH_LEVELS],
    /// The first entry of `layers` that means anything.
    pub(crate) first: u8,
    /// One past the last entry of `layers` that means anything.
    pub(crate) count: u8,
    pub(crate) complete: bool,
}

impl Default for Reach {
    fn default() -> Self {
        Self {
            layers: [0; REACH_LEVELS],
            first: 0,
            count: 0,
            complete: false,
        }
    }
}

impl Reach {
    /// Complete layers for a decode that discards `reduce` levels.
    ///
    /// `None` where some tile-component has fewer levels than that, and
    /// for fewer discards than the decode that gave the reach took, whose
    /// resolutions it did not read.
    #[must_use]
    pub fn layers(&self, reduce: u8) -> Option<u16> {
        (self.first <= reduce && reduce < self.count).then(|| self.layers[usize::from(reduce)])
    }

    /// Every number of discarded levels the reach counts for, from the
    /// fewest, each with its complete layers: the calls of
    /// [`layers`](Self::layers) that give a number.
    ///
    /// They follow one another, and begin at the levels discarded by the
    /// decode that gave the reach.
    pub fn layers_by_reduce(&self) -> impl Iterator<Item = (u8, u16)> + '_ {
        (self.first..self.count).filter_map(|reduce| Some((reduce, self.layers(reduce)?)))
    }

    /// Whether every packet of every tile was read and wholly present.
    ///
    /// For the decode of a region
    /// ([`DecodeRequest::region`](crate::DecodeRequest::region)), that is
    /// every tile the region touches. A decode that discards levels reads
    /// no packet after the last of the resolutions it keeps, and where any
    /// comes after, its reach is not complete, whatever the data holds.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.complete
    }
}

/// A JP2 file's channels from its codestream's planes (T.800 I.5.3): the
/// component mapping, looking palette columns up where it says to, then
/// the channel definitions' order, colour channels by their association
/// and the rest after them; one channel of each colour where
/// `one_per_colour`, as [`channel_order`] says.
pub(crate) fn jp2_channels(
    h: &Jp2Header,
    planes: Vec<Plane>,
    one_per_colour: bool,
) -> Result<Vec<Plane>, Error> {
    let mapped = match (&h.palette, h.mapped(planes.len())) {
        (Some(palette), Some(mapped)) => {
            let columns = palette.columns.len();
            let mut out = Vec::new();
            out.try_reserve_exact(h.mapping.len())?;
            for m in mapped {
                let m = m?;
                let src = &planes[m.component];
                // Mappings can reuse a component for several output
                // channels, so a direct-use channel clones samples instead
                // of consuming the source plane.
                let Some((column, precision, signed)) = m.column else {
                    out.push(Plane {
                        samples: src.samples.try_clone()?,
                        ..*src
                    });
                    continue;
                };
                // An index past the palette's last entry takes the last,
                // and one below 0 the first: T.800 does not say what a
                // reader does, and either mode reads them so, unwarned.
                let last = i64::from(palette.entries) - 1;
                let n = src.len();
                let look = |i: usize| {
                    palette.values[src.samples.int(i).clamp(0, last) as usize * columns + column]
                };
                let samples = if precision > 31 {
                    let mut values = Vec::new();
                    values.try_reserve_exact(n)?;
                    values.extend((0..n).map(look));
                    Samples::I64(values)
                } else {
                    let mut values = Vec::new();
                    values.try_reserve_exact(n)?;
                    values.extend((0..n).map(|i| look(i) as i32));
                    Samples::I32(values)
                };
                out.push(Plane {
                    precision,
                    signed,
                    samples,
                    ..*src
                });
            }
            out
        }
        _ => planes,
    };
    if h.channels.is_empty() {
        return Ok(mapped);
    }
    let order = channel_order(&h.channels, mapped.len(), one_per_colour)?;
    // How many more times each channel is taken: it is cloned until its
    // last, which takes the plane itself. A channel the order leaves out
    // is dropped.
    let mut left = vec![0usize; mapped.len()];
    for &i in &order {
        left[i] += 1;
    }
    let mut planes: Vec<Option<Plane>> = mapped.into_iter().map(Some).collect();
    let mut out = Vec::new();
    out.try_reserve_exact(order.len())?;
    for i in order {
        left[i] -= 1;
        let plane = if left[i] == 0 {
            planes[i]
                .take()
                .expect("a channel is taken whole once, last")
        } else {
            let src = planes[i]
                .as_ref()
                .expect("a channel is cloned before it is taken");
            Plane {
                samples: src.samples.try_clone()?,
                ..*src
            }
        };
        out.push(plane);
    }
    Ok(out)
}

/// The order of a JP2 file's `n` channels by their definitions `defs`
/// (T.800 I.5.3.6), as the index of the channel each output takes: colour
/// channels by their association, then the rest in file order. A channel
/// defined as several colours (I.5.3.6 lets a channel have several
/// descriptions) is taken once for each, so that a grey channel
/// associated with red, green and blue gives all three.
///
/// A JPH file may give a colour several channels (T.814 D.6.2), as a
/// Bayer pattern's two greens. Where `one_per_colour`, for a conversion to
/// sRGB, which reads a channel of each colour, each colour takes the first
/// of its channels by channel number and its others are left out: kept,
/// they would be read as the next colour, or given as opacity.
pub(crate) fn channel_order(
    defs: &[ChannelDefinition],
    n: usize,
    one_per_colour: bool,
) -> Result<Vec<usize>, Error> {
    let mut colours: Vec<(u16, usize)> = Vec::new();
    colours.try_reserve_exact(defs.len())?;
    colours.extend(
        defs.iter()
            .filter(|d| {
                d.kind == ChannelDefinition::COLOUR
                    && d.association != ChannelDefinition::WHOLE_IMAGE
                    && d.association != ChannelDefinition::NO_ASSOCIATION
                    && usize::from(d.channel) < n
            })
            .map(|d| (d.association, usize::from(d.channel))),
    );
    // By association, ties by channel number; a definition given twice
    // counts once.
    colours.sort_unstable();
    colours.dedup();
    let mut coloured = vec![false; n];
    for &(_, i) in &colours {
        coloured[i] = true;
    }
    if one_per_colour {
        colours.dedup_by_key(|&mut (association, _)| association);
    }
    let mut order = Vec::new();
    order.try_reserve_exact(colours.len() + n)?;
    order.extend(colours.iter().map(|&(_, i)| i));
    order.extend((0..n).filter(|&i| !coloured[i]));
    Ok(order)
}

/// Converts integer sample `v` of a component of `precision` bits to an
/// unsigned output of `bits` bits, scaling with rounding.
pub(crate) fn scale(v: i64, precision: u8, signed: bool, bits: u32) -> u32 {
    let p = u32::from(precision);
    // Saturating: a float plane's sample past the range comes saturated
    // to i64's, and clamps to the most either way.
    let u = if signed {
        v.saturating_add(1i64 << (p - 1))
    } else {
        v
    };
    let max_in = (1u64 << p) - 1;
    let u = (u.max(0) as u64).min(max_in);
    if p == bits {
        return u as u32;
    }
    // A sample of at most 38 bits times an output's most, of 16 bits, and
    // half the divisor: 55 bits.
    let max_out = (1u64 << bits) - 1;
    ((u * max_out + max_in / 2) / max_in) as u32
}

/// [`scale`] for the integer samples of one plane, its division by the
/// component's most a multiply and a shift: for a component and an output
/// of at most 31 bits between them, as one of 9 to 15 bits and pixels of
/// 16 are.
///
/// What `scale` divides, `n`, is under `2^k`, `k` the bits of the
/// component and the output together, and the divisor `d`, the
/// component's most, takes `l` bits. With `m = 2^(k + l) / d + 1`, rounded
/// down before the 1 is added, `n / d` is `n * m >> (k + l)` for every
/// such `n`, since `2^(k + l) < m * d <= 2^(k + l) + 2^l` (T. Granlund and
/// P. L. Montgomery, "Division by invariant integers using
/// multiplication", 1994, theorem 4.2). `m` is under `2^32`, as `n` is, so
/// the product is one of two 32-bit numbers to 64 bits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rescale {
    /// What makes the samples unsigned, as `scale` has it.
    offset: i32,
    /// The component's most, and the output's.
    most: i32,
    most_out: u32,
    m: u32,
    shift: u32,
}

impl Rescale {
    /// The rescaling of `plane`'s samples to `bits`, where they are 32-bit
    /// integers of another depth and the multiply takes them.
    fn of(plane: &Plane, bits: u32) -> Option<Self> {
        if !matches!(plane.samples, Samples::I32(_)) {
            return None;
        }
        Self::new(plane.precision, plane.signed, bits)
    }

    /// The rescaling of a component's samples, of `precision` bits and
    /// signed where `signed`, to `bits`, where the multiply takes them.
    fn new(precision: u8, signed: bool, bits: u32) -> Option<Self> {
        let p = u32::from(precision);
        let k = p + bits;
        if p == 0 || p == bits || k > 31 {
            return None;
        }
        let d = (1u64 << p) - 1;
        let l = u64::BITS - (d - 1).leading_zeros();
        let m = u32::try_from((1u64 << (k + l)) / d + 1).ok()?;
        Some(Self {
            offset: if signed { 1 << (p - 1) } else { 0 },
            most: d as i32,
            most_out: (1 << bits) - 1,
            m,
            shift: k + l,
        })
    }

    /// Sample `v` rescaled, as [`scale`] rescales it.
    #[inline]
    fn apply(self, v: i32) -> u32 {
        // Saturating, as `scale`'s sum in 64 bits clamps.
        let u = v.saturating_add(self.offset).clamp(0, self.most) as u32;
        let n = u * self.most_out + self.most as u32 / 2;
        ((u64::from(n) * u64::from(self.m)) >> self.shift) as u32
    }
}

/// How a floating-point sample of a component deeper than the output
/// becomes the output's: made unsigned and clamped to the component's
/// range as [`scale`] has it, then rounded once, to the nearest of the
/// output's values.
///
/// Rounding to the component's own depth first can land a step off: a
/// 12-bit sample of 152.52 is 9.498 in 8 bits, which rounds to 9, where
/// 153, its nearest in 12, is 9.527, which rounds to 10. Decodes into
/// pixels shallower than a lossy component take it as floating point for
/// this ([`Decoder`](crate::Decoder)), but where the output's most divides
/// the component's, and rounding first never crosses a half of the
/// output's.
///
/// The scaling is one multiply in `f64`, within a few units in the last
/// place of the exact quotient. A sample of an `f32` or a whole number of
/// up to 31 bits lies farther than that from any half of the output's
/// unless it is exactly on one, so the nearest is taken; one exactly on a
/// half goes to either side. A whole number gives what [`scale`] gives
/// it, since it is never on a half: `2^p - 1` and `2^bits - 1` are odd.
/// Past 31 bits one can lie nearer a half than the multiply resolves, and
/// [`apply_f64`](Self::apply_f64) scales it as [`scale`] does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Narrow {
    /// What makes the samples unsigned, and the component's most.
    offset: f64,
    most: f64,
    /// The output's most over the component's.
    ratio: f64,
    /// Past 31 bits, the component's depth and sign and the output's, for
    /// [`scale`] to take a whole number.
    whole: Option<(u8, bool, u32)>,
}

impl Narrow {
    /// The narrowing of `plane`'s samples to `bits`, where they are
    /// floating point and the component is of more than `bits` bits.
    pub(crate) fn of(plane: &Plane, bits: u32) -> Option<Self> {
        let p = u32::from(plane.precision);
        if !matches!(plane.samples, Samples::F32(_) | Samples::F64(_)) || p <= bits {
            return None;
        }
        // Of at most 38 bits, so exact in an `f64`.
        let most = ((1u64 << p) - 1) as f64;
        Some(Self {
            offset: if plane.signed {
                (1u64 << (p - 1)) as f64
            } else {
                0.0
            },
            most,
            ratio: ((1u64 << bits) - 1) as f64 / most,
            whole: (p > 31).then_some((plane.precision, plane.signed, bits)),
        })
    }

    /// Sample `v` of a plane of `f64`s as the output's: as
    /// [`apply`](Self::apply) has it, but a whole number past 31 bits as
    /// [`scale`] has it. Of 37 bits, 70,936,200,224 is just over 33,824.5
    /// in 16 bits, and the multiply makes it exactly that.
    #[inline]
    pub(crate) fn apply_f64(self, v: f64) -> u32 {
        if let Some((precision, signed, bits)) = self.whole {
            // A cast truncates within `i64`'s range and saturates past it,
            // where `scale` clamps as `apply` would; a NaN is 0, and not
            // whole.
            let n = v as i64;
            #[expect(clippy::float_cmp, reason = "a whole number is exactly its truncation")]
            if n as f64 == v {
                return scale(n, precision, signed, bits);
            }
        }
        self.apply(v)
    }

    /// Sample `v` as the output's.
    #[inline]
    pub(crate) fn apply(self, v: f64) -> u32 {
        // 1.5 * 2^52, to which a number under 2^51 added is rounded to a
        // whole one, a half to the even, as `round_ties_even` rounds it
        // without the call that is on processors before SSE4.1: the sum
        // lies between 2^52 and 2^53, where the last place is a unit, and
        // its low bits are the number rounded.
        const ROUND: f64 = 6_755_399_441_055_744.0;
        // A NaN is 0, as `Samples::int` has it, before the offset.
        let v = if v.is_nan() { 0.0 } else { v };
        // Clamped by comparisons, which `f64::clamp` makes too but checks
        // its bounds first, on every sample.
        let mut u = v + self.offset;
        if u < 0.0 {
            u = 0.0;
        }
        if u > self.most {
            u = self.most;
        }
        (u * self.ratio + ROUND).to_bits() as u32
    }
}

/// How an integer sample of a component of up to 16 bits becomes a sample
/// of 16-bit pixels, as [`interleave`] makes it of the component's plane:
/// offset and clamped where the component is of 16 bits ([`Rows::pack`]),
/// rescaled where it is of fewer ([`Rescale`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Scale16 {
    /// What makes the samples unsigned.
    Exact(i32),
    Rescale(Rescale),
}

impl Scale16 {
    /// The scaling of a component's samples of `precision` bits, signed
    /// where `signed`, or `None` past 16 bits.
    pub(crate) fn of(precision: u8, signed: bool) -> Option<Self> {
        match precision {
            16 => Some(Self::Exact(if signed { 1 << 15 } else { 0 })),
            _ => Rescale::new(precision, signed, 16).map(Self::Rescale),
        }
    }

    /// Sample `v` as a 16-bit pixel's.
    #[inline]
    pub(crate) fn apply(self, v: i32) -> u16 {
        match self {
            Self::Exact(offset) => v.saturating_add(offset).clamp(0, 0xFFFF) as u16,
            Self::Rescale(r) => r.apply(v) as u16,
        }
    }

    /// What [`apply`](Self::apply) does to a sample within the
    /// component's range, as numbers: what makes it unsigned, `u`; and for
    /// a rescaling `[most_out, half, m, shift]`, the pixel's sample being
    /// `(u * most_out + half) * m >> shift`, the product in 64 bits.
    pub(crate) fn terms(self) -> (i32, Option<[u32; 4]>) {
        match self {
            Self::Exact(offset) => (offset, None),
            Self::Rescale(r) => (
                r.offset,
                Some([r.most_out, r.most as u32 / 2, r.m, r.shift]),
            ),
        }
    }
}

/// The samples a buffer of `height` rows `stride` apart, each of `width`
/// pixels of `channels` channels, must hold: every row but the last at its
/// stride, and the last only as long as its pixels.
pub(crate) fn buffer_len(
    width: u32,
    height: u32,
    channels: usize,
    stride: usize,
) -> Result<usize, Error> {
    let row_len = (width as usize)
        .checked_mul(channels)
        .ok_or(Error::InvalidRequest("a row is longer than memory"))?;
    if stride < row_len {
        return Err(Error::InvalidRequest("the stride is shorter than a row"));
    }
    if height == 0 {
        return Ok(0);
    }
    (height as usize - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(row_len))
        .ok_or(Error::InvalidRequest("the buffer is longer than memory"))
}

/// `len` copies of `v`, or [`Error::OutOfMemory`] where the system refuses
/// them.
pub(crate) fn filled<T: Clone>(len: usize, v: T) -> Result<Vec<T>, Error> {
    let mut out = Vec::new();
    out.try_reserve_exact(len)?;
    out.resize(len, v);
    Ok(out)
}

impl ImageMut<'_> {
    /// Fails unless the buffer holds rows of its width and height in
    /// `format`, at its stride and in samples of the format's width.
    pub(crate) fn check(&self, format: PixelFormat) -> Result<(), Error> {
        let needed = buffer_len(self.width, self.height, format.channels(), self.stride)?;
        let len = match (&self.samples, format.bits()) {
            (SamplesMut::U8(buf), 8) => buf.len(),
            (SamplesMut::U16(buf), 16) => buf.len(),
            _ => {
                return Err(Error::InvalidRequest(
                    "the buffer's sample width differs from the format's",
                ));
            }
        };
        if len < needed {
            return Err(Error::InvalidRequest("the buffer is too small"));
        }
        Ok(())
    }
}

/// Interleaves `planes` into `out`, scaled to `format`'s depth.
pub(crate) fn interleave(
    planes: &[Plane],
    format: PixelFormat,
    flip: bool,
    out: &mut ImageMut<'_>,
) -> Result<(), Error> {
    let rows = Rows::of(planes.len(), format, flip, out)?;
    match &mut out.samples {
        SamplesMut::U8(buf) => rows.write(planes, buf, |v| v as u8),
        SamplesMut::U16(buf) => rows.write(planes, buf, |v| v as u16),
    }
    Ok(())
}

/// Interleaves components' planes into `out`, the pixels `rect` of the
/// grid at the resolution decoded, each plane upsampled to them as
/// [`Plane::upsample`] has it: `lattices` says how each one's samples lie,
/// across and down.
///
/// Planes of 32-bit integers of the output's own depth are upsampled a row
/// at a time, straight into the pixels: no plane of the pixels' size is
/// made. Others are upsampled whole first.
pub(crate) fn interleave_upsampled(
    planes: Vec<Plane>,
    lattices: &[(Lattice, Lattice)],
    rect: Rect,
    interpolate: bool,
    format: PixelFormat,
    flip: bool,
    out: &mut ImageMut<'_>,
) -> Result<(), Error> {
    let rows = Rows::of(planes.len(), format, flip, out)?;
    if (rect.width(), rect.height()) != (out.width, out.height) || lattices.len() != planes.len() {
        return Err(Error::Internal(
            "the planes differ from the shape the headers give",
        ));
    }
    // What makes each plane's samples unsigned, where every plane can be
    // taken a row at a time.
    let mut offsets = [0; 4];
    let mut exact = rect.area() != 0;
    for (offset, p) in offsets.iter_mut().zip(&planes) {
        match rows.offset(p).filter(|_| p.len() != 0) {
            Some(o) => *offset = o,
            None => exact = false,
        }
    }
    if !exact {
        let whole = planes
            .into_iter()
            .zip(lattices)
            .map(|(p, &(x, y))| p.upsample(x, y, rect, interpolate))
            .collect::<Result<Vec<_>, _>>()?;
        return interleave(&whole, format, flip, out);
    }
    let mut channels = Vec::new();
    channels.try_reserve_exact(planes.len())?;
    for (p, &(x, y)) in planes.iter().zip(lattices) {
        let Samples::I32(samples) = &p.samples else {
            unreachable!("a plane with an offset holds 32-bit integers");
        };
        channels.push(Channel::new(p.frame(), samples, x, y, rect, interpolate)?);
    }
    let (channels, y0) = (channels.as_mut_slice(), rect.y0);
    macro_rules! pack {
        ($buf:expr, $narrow:expr) => {
            match (planes.len(), offsets) {
                (1, [a, ..]) => rows.pack_rows(channels, [a], y0, $buf, $narrow),
                (2, [a, b, ..]) => rows.pack_rows(channels, [a, b], y0, $buf, $narrow),
                (3, [a, b, c, _]) => rows.pack_rows(channels, [a, b, c], y0, $buf, $narrow),
                (_, all) => rows.pack_rows(channels, all, y0, $buf, $narrow),
            }
        };
    }
    match &mut out.samples {
        SamplesMut::U8(buf) => pack!(buf, |v| v as u8),
        SamplesMut::U16(buf) => pack!(buf, |v| v as u16),
    }
    Ok(())
}

/// Where row `row` of an image `height` rows high lies in its buffer: the
/// same row, or that row counted from the bottom where the rows are
/// flipped.
pub(crate) fn flip_row(row: usize, height: usize, flip: bool) -> usize {
    if flip { height - 1 - row } else { row }
}

/// The rows planes are interleaved into: `h` of `w` pixels, `stride`
/// samples apart, of `bits` bits, the last first where `flip`.
struct Rows {
    flip: bool,
    w: usize,
    h: usize,
    stride: usize,
    bits: u32,
    /// The channels of a pixel: as many as the planes, or four where one
    /// to three are widened to RGBA ([`place`]).
    size: usize,
}

/// Puts sample `v` of channel `c` of `n` into the pixel `px`: as it is, or
/// where `widen`, into the places of an RGBA pixel it fills: one channel
/// is grey, put into red, green and blue; two are grey and alpha; three
/// are red, green and blue; and `opaque` is the alpha, put beside the
/// first channel, of a pixel with none.
#[inline]
fn place<O: Copy>(px: &mut [O], c: usize, n: usize, v: O, opaque: O, widen: bool) {
    if !widen {
        px[c] = v;
        return;
    }
    match (n, c) {
        (1, _) => px[..4].copy_from_slice(&[v, v, v, opaque]),
        (2, 0) => px[..3].fill(v),
        (2, _) => px[3] = v,
        (_, 0) => {
            px[0] = v;
            px[3] = opaque;
        }
        (_, c) => px[c] = v,
    }
}

/// A plane whose samples are 32-bit integers of the output's own depth:
/// the samples, the plane's width, and what makes them unsigned.
type Exact<'a> = (&'a [i32], usize, i32);

impl Rows {
    /// The rows of `out`, which must hold `channels` channels of `format`,
    /// or one to three of them widened to RGBA.
    fn of(
        channels: usize,
        format: PixelFormat,
        flip: bool,
        out: &ImageMut<'_>,
    ) -> Result<Self, Error> {
        let widened = format == PixelFormat::Rgba8 && channels < 4;
        if channels != format.channels() && !widened {
            return Err(Error::InvalidRequest(
                "the format's channels differ from the components asked for",
            ));
        }
        out.check(format)?;
        Ok(Self {
            flip,
            w: out.width as usize,
            h: out.height as usize,
            stride: out.stride,
            bits: format.bits(),
            size: format.channels(),
        })
    }

    /// Writes `planes`, one a channel, into `buf`, each sample made a
    /// sample of the output by `narrow`.
    fn write<O: Copy>(&self, planes: &[Plane], buf: &mut [O], narrow: impl Fn(u32) -> O + Copy) {
        // Planes of the output's own depth are only offset and clamped,
        // a pixel at a time and without a branch: most are such.
        let packed = match planes.len() {
            1 => self.exact::<1>(planes).map(|p| self.pack(p, buf, narrow)),
            2 => self.exact::<2>(planes).map(|p| self.pack(p, buf, narrow)),
            3 => self.exact::<3>(planes).map(|p| self.pack(p, buf, narrow)),
            4 => self.exact::<4>(planes).map(|p| self.pack(p, buf, narrow)),
            _ => None,
        };
        if packed.is_some() {
            return;
        }
        // Planes of 32-bit integers of other depths, the rest of most
        // decodes, rescaled without a division ([`Rescale`]); and planes
        // of floating point deeper than the output, rounded once to it
        // ([`Narrow`]).
        let rescales: [Option<Rescale>; 4] =
            std::array::from_fn(|c| planes.get(c).and_then(|p| Rescale::of(p, self.bits)));
        let narrows: [Option<Narrow>; 4] =
            std::array::from_fn(|c| planes.get(c).and_then(|p| Narrow::of(p, self.bits)));
        let (channels, size) = (planes.len(), self.size);
        let (widen, opaque) = (size != channels, narrow((1 << self.bits) - 1));
        for y in 0..self.h {
            let row = flip_row(y, self.h, self.flip) * self.stride;
            let pixels = &mut buf[row..row + self.w * size];
            for (c, p) in planes.iter().enumerate() {
                let at = y * p.width as usize;
                let pixels = pixels.chunks_exact_mut(size);
                let (r, n) = (
                    rescales.get(c).copied().flatten(),
                    narrows.get(c).copied().flatten(),
                );
                match (&p.samples, r, n) {
                    (Samples::I32(samples), Some(r), _) => {
                        for (px, &v) in pixels.zip(&samples[at..][..self.w]) {
                            place(px, c, channels, narrow(r.apply(v)), opaque, widen);
                        }
                    }
                    (Samples::F32(samples), _, Some(n)) => {
                        for (px, &v) in pixels.zip(&samples[at..][..self.w]) {
                            let v = narrow(n.apply(f64::from(v)));
                            place(px, c, channels, v, opaque, widen);
                        }
                    }
                    (Samples::F64(samples), _, Some(n)) => {
                        for (px, &v) in pixels.zip(&samples[at..][..self.w]) {
                            place(px, c, channels, narrow(n.apply_f64(v)), opaque, widen);
                        }
                    }
                    _ => {
                        for (x, px) in pixels.enumerate() {
                            let v = p.samples.int(at + x);
                            let v = narrow(scale(v, p.precision, p.signed, self.bits));
                            place(px, c, channels, v, opaque, widen);
                        }
                    }
                }
            }
        }
    }

    /// What makes a plane's samples unsigned, where they are 32-bit
    /// integers of the output's own depth: signed ones are offset as
    /// [`scale`] has it.
    fn offset(&self, plane: &Plane) -> Option<i32> {
        let exact =
            matches!(plane.samples, Samples::I32(_)) && u32::from(plane.precision) == self.bits;
        exact.then(|| {
            if plane.signed {
                1 << (plane.precision - 1)
            } else {
                0
            }
        })
    }

    /// The `N` planes as [`Exact`] ones, where every one is.
    fn exact<'a, const N: usize>(&self, planes: &'a [Plane]) -> Option<[Exact<'a>; N]> {
        let mut exact: [Exact<'a>; N] = [(&[], 0, 0); N];
        for (slot, p) in exact.iter_mut().zip(planes) {
            let (Samples::I32(samples), Some(offset)) = (&p.samples, self.offset(p)) else {
                return None;
            };
            *slot = (samples, p.width as usize, offset);
        }
        Some(exact)
    }

    /// Interleaves planes of the output's depth: each sample offset,
    /// clamped to the depth and narrowed, as [`scale`] leaves it.
    fn pack<O: Copy, const N: usize>(
        &self,
        planes: [Exact<'_>; N],
        buf: &mut [O],
        narrow: impl Fn(u32) -> O,
    ) {
        let offsets = planes.map(|(_, _, offset)| offset);
        for y in 0..self.h {
            let lines = planes.map(|(samples, width, _)| &samples[y * width..][..self.w]);
            self.pack_row(y, lines, offsets, buf, &narrow);
        }
    }

    /// As [`pack`](Self::pack), each channel's rows upsampled as they are
    /// taken, the first of them the grid's row `y0`.
    fn pack_rows<O: Copy, const N: usize>(
        &self,
        channels: &mut [Channel<'_>],
        offsets: [i32; N],
        y0: u32,
        buf: &mut [O],
        narrow: impl Fn(u32) -> O,
    ) {
        for y in 0..self.h {
            let mut lines: [&[i32]; N] = [&[]; N];
            for (line, channel) in lines.iter_mut().zip(channels.iter_mut()) {
                *line = channel.row(y0 + y as u32);
            }
            self.pack_row(y, lines, offsets, buf, &narrow);
        }
    }

    /// Writes row `y` of the pixels from a line of each channel.
    #[inline]
    fn pack_row<O: Copy, const N: usize>(
        &self,
        y: usize,
        lines: [&[i32]; N],
        offsets: [i32; N],
        buf: &mut [O],
        narrow: &impl Fn(u32) -> O,
    ) {
        let most = ((1u32 << self.bits) - 1) as i32;
        let row = flip_row(y, self.h, self.flip) * self.stride;
        if self.size != N {
            // One to three channels widened to RGBA ([`place`]).
            let opaque = narrow(most as u32);
            let (pixels, _) = buf[row..row + self.w * 4].as_chunks_mut::<4>();
            for (x, px) in pixels.iter_mut().enumerate() {
                for c in 0..N {
                    let v = lines[c][x].saturating_add(offsets[c]).clamp(0, most);
                    place(px, c, N, narrow(v as u32), opaque, true);
                }
            }
            return;
        }
        let (pixels, _) = buf[row..row + self.w * N].as_chunks_mut::<N>();
        for (x, px) in pixels.iter_mut().enumerate() {
            for c in 0..N {
                let v = lines[c][x].saturating_add(offsets[c]).clamp(0, most);
                px[c] = narrow(v as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_the_system_refuses_is_out_of_memory() {
        assert_eq!(filled(usize::MAX, 0u8), Err(Error::OutOfMemory));
    }

    #[test]
    fn scaling_rounds_to_the_nearest_output_value() {
        assert_eq!(scale(255, 8, false, 8), 255);
        assert_eq!(scale(4095, 12, false, 8), 255);
        assert_eq!(scale(2048, 12, false, 8), 128);
        assert_eq!(scale(1, 1, false, 8), 255);
        assert_eq!(scale(-128, 8, true, 8), 0);
        assert_eq!(scale(127, 8, true, 8), 255);
        assert_eq!(scale(255, 8, false, 16), 65535);
        assert_eq!(scale(300, 8, false, 8), 255);
        assert_eq!(scale(-3, 8, false, 8), 0);
        assert_eq!(scale((1 << 38) - 1, 38, false, 16), 65535);
        assert_eq!(scale(1 << 37, 38, false, 16), 32768);
    }

    /// The multiply and shift give what `scale`'s division gives, for
    /// every sample of every depth it takes up to 16 bits and samples past
    /// the range, signed and not, into 8 and 16 bits; deeper components a
    /// sample in 97 and the ends.
    #[test]
    fn rescaling_without_a_division_scales_as_scale() {
        for bits in [8u32, 16] {
            for precision in 1u8..=31 {
                for signed in [false, true] {
                    let plane = Plane {
                        width: 0,
                        height: 0,
                        x0: 0,
                        y0: 0,
                        precision,
                        signed,
                        samples: Samples::I32(Vec::new()),
                    };
                    let p = i64::from(precision);
                    let Some(r) = Rescale::of(&plane, bits) else {
                        assert!(p + i64::from(bits) > 31 || p == i64::from(bits));
                        continue;
                    };
                    let (lo, hi) = if signed {
                        (-(1i64 << (p - 1)), (1i64 << (p - 1)) - 1)
                    } else {
                        (0, (1i64 << p) - 1)
                    };
                    let step = if precision <= 16 { 1 } else { 97 };
                    let past = [lo - 1, lo - 1000, hi + 1, hi + 1000];
                    let ends = [i64::from(i32::MIN), i64::from(i32::MAX), lo, hi];
                    let samples = (lo..=hi).step_by(step).chain(past).chain(ends);
                    for v in samples.filter_map(|v| i32::try_from(v).ok()) {
                        assert_eq!(
                            r.apply(v),
                            scale(i64::from(v), precision, signed, bits),
                            "{v} of {precision} bits, signed {signed}, into {bits}"
                        );
                    }
                }
            }
        }
    }

    /// A component's samples go into 16-bit pixels as `scale` takes them,
    /// for every sample of every depth up to 16 bits, signed and not, and
    /// samples past the range; deeper components are not taken.
    #[test]
    fn samples_scaled_to_16_bits_scale_as_scale() {
        for precision in 1u8..=31 {
            for signed in [false, true] {
                let Some(s) = Scale16::of(precision, signed) else {
                    assert!(precision > 16, "{precision} bits not taken");
                    continue;
                };
                let p = i64::from(precision);
                let (lo, hi) = if signed {
                    (-(1i64 << (p - 1)), (1i64 << (p - 1)) - 1)
                } else {
                    (0, (1i64 << p) - 1)
                };
                let past = [lo - 1, lo - 1000, hi + 1, hi + 1000];
                let ends = [i64::from(i32::MIN), i64::from(i32::MAX)];
                for v in (lo..=hi).chain(past).chain(ends) {
                    let v = i32::try_from(v).unwrap();
                    assert_eq!(
                        u32::from(s.apply(v)),
                        scale(i64::from(v), precision, signed, 16),
                        "{v} of {precision} bits, signed {signed}"
                    );
                }
            }
        }
    }

    /// The output value nearest `num / 2^s`, a sample of a component whose
    /// most is `max_in`, clamped to its range, in an output whose most is
    /// `max_out`, from exact arithmetic; and whether it is exactly a half
    /// from two, when it is the even one.
    fn nearest(num: i128, s: u32, max_in: u128, max_out: u128) -> (u32, bool) {
        let d = max_in << s;
        let n = num.clamp(0, d as i128) as u128 * max_out;
        let (q, r) = (n / d, n % d);
        match (2 * r).cmp(&d) {
            std::cmp::Ordering::Less => (q as u32, false),
            std::cmp::Ordering::Greater => (q as u32 + 1, false),
            std::cmp::Ordering::Equal => ((q + (q & 1)) as u32, true),
        }
    }

    /// `v` as `m / 2^s`, a whole `m`, where `v` is 0 or at least 2^-30
    /// from it.
    fn fraction(v: f32) -> (i128, u32) {
        let bits = v.to_bits();
        let exponent = ((bits >> 23) & 0xFF) as i32;
        let mantissa = i128::from(bits & 0x7F_FFFF);
        let (m, e) = match exponent {
            0 => (mantissa, -149),
            _ => (mantissa | 1 << 23, exponent - 150),
        };
        let m = if v.is_sign_negative() { -m } else { m };
        if e >= 0 {
            (m << e, 0)
        } else {
            assert!(-e <= 53, "{v} is too near 0");
            (m, (-e) as u32)
        }
    }

    /// A floating-point sample narrowed to a shallower output is the
    /// nearest output value to its exact quotient, or either of two exactly
    /// a half from it: about every half of the output's range and at random
    /// over and past the range, from `f32`s of every depth they take,
    /// signed and not. Rounded to the component's depth first instead, as
    /// decodes did, gives other values for some, but where the output's
    /// most divides the component's, as 255 does 65,535.
    #[test]
    fn narrowing_rounds_floating_point_once() {
        let mut seed = 0x0F1E_2D3C_4B5A_6978u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for precision in 9..=16u8 {
            let (max_in, max_out) = ((1u128 << precision) - 1, 255u128);
            let mut twice = 0;
            for signed in [false, true] {
                let plane = Plane {
                    precision,
                    signed,
                    samples: Samples::F32(Vec::new()),
                    ..plane(&[])
                };
                let narrow = Narrow::of(&plane, 8).unwrap();
                let offset = if signed { 1i128 << (precision - 1) } else { 0 };
                let mut values = Vec::new();
                // Each half of the output's, as near as an f32 comes, and
                // the f32s either side.
                for k in 0..max_out {
                    let half = (k as f64 + 0.5) * max_in as f64 / max_out as f64;
                    let v = (half - offset as f64) as f32;
                    values.extend([v.next_down(), v, v.next_up()]);
                }
                // At random, a little past the range either way.
                let span = 1.2 * max_in as f64;
                for _ in 0..20_000 {
                    let u =
                        (next() >> 11) as f64 / (1u64 << 53) as f64 * span - 0.1 * max_in as f64;
                    values.push((u - offset as f64) as f32);
                }
                for v in values
                    .into_iter()
                    .filter(|v| *v == 0.0 || v.abs() >= 2f32.powi(-30))
                {
                    let (m, s) = fraction(v);
                    let (want, tie) = nearest(m + (offset << s), s, max_in, max_out);
                    let got = narrow.apply(f64::from(v));
                    let at = format!("{precision} bits, signed {signed}, {v}");
                    if tie {
                        assert!(got.abs_diff(want) <= 1, "{at}: {got}, {want}");
                    } else {
                        assert_eq!(got, want, "{at}");
                    }
                    let first = v.round_ties_even() as i64;
                    twice += usize::from(scale(first, precision, signed, 8) != want);
                }
            }
            // Where the output's most divides the component's, every half
            // of the output's lies on a half of the component's, which
            // rounding to the component first never crosses.
            if max_in % max_out != 0 {
                assert!(twice > 0, "{precision} bits: rounding twice never differs");
            }
        }
    }

    /// A whole number in floating point narrows as [`scale`] scales it,
    /// for every depth past the output's, of planes of `f32` to 24 bits and
    /// of `f64` past, as each is narrowed, to both depths of output: about
    /// the range, and either side of each half of the output's.
    #[test]
    fn narrowing_whole_numbers_scales_as_scale() {
        // Whole numbers the multiply alone narrows to another value.
        let mut misses = 0;
        for precision in 9..=38u8 {
            for bits in [8u32, 16] {
                if u32::from(precision) <= bits {
                    continue;
                }
                for signed in [false, true] {
                    let wide = precision > 24;
                    let samples = if wide {
                        Samples::F64(Vec::new())
                    } else {
                        Samples::F32(Vec::new())
                    };
                    let p = Plane {
                        precision,
                        signed,
                        samples,
                        ..plane(&[])
                    };
                    let narrow = Narrow::of(&p, bits).unwrap();
                    let max_in = (1i64 << precision) - 1;
                    let max_out = (1i64 << bits) - 1;
                    let offset = if signed { 1i64 << (precision - 1) } else { 0 };
                    let step = (max_in / 70_001).max(1);
                    let ends = [
                        -1,
                        0,
                        1,
                        max_in / 2,
                        max_in / 2 + 1,
                        max_in - 1,
                        max_in,
                        max_in + 1,
                    ];
                    // The whole numbers either side of each half of the
                    // output's, (2k + 1) max_in / (2 max_out): of at most
                    // 17 + 38 bits before the division.
                    let halves = (0..max_out).flat_map(|k| {
                        let below = (2 * k + 1) * max_in / (2 * max_out);
                        [below, below + 1]
                    });
                    for u in (0..=max_in)
                        .step_by(step as usize)
                        .chain(ends)
                        .chain(halves)
                    {
                        let v = u - offset;
                        let want = scale(v, precision, signed, bits);
                        let got = if wide {
                            narrow.apply_f64(v as f64)
                        } else {
                            narrow.apply(v as f64)
                        };
                        assert_eq!(
                            got, want,
                            "{precision} to {bits} bits, signed {signed}, {v}"
                        );
                        misses += usize::from(narrow.apply(v as f64) != want);
                    }
                }
            }
        }
        // Past 31 bits a whole number can lie nearer a half than the
        // multiply resolves: 70,936,200,224 of 37 bits in 16, for one.
        assert!(misses > 0, "the multiply alone never misses");
    }

    /// Past the range a floating-point sample clamps, infinities too, and
    /// a NaN is 0, as [`Samples::int`] makes it; planes of the output's
    /// depth or shallower, of integers or of floating point, are not
    /// narrowed.
    #[test]
    fn narrowing_clamps_and_takes_a_nan_for_0() {
        let of = |precision: u8, signed: bool| {
            let p = Plane {
                precision,
                signed,
                samples: Samples::F32(Vec::new()),
                ..plane(&[])
            };
            Narrow::of(&p, 8).unwrap()
        };
        for (precision, signed, v, want) in [
            (12, false, -0.4, 0),
            (12, false, 1e9, 255),
            (12, false, f64::INFINITY, 255),
            (12, false, f64::NEG_INFINITY, 0),
            (12, false, f64::NAN, 0),
            (12, true, f64::NAN, 128),
            (12, true, -2048.0, 0),
            (12, true, 2047.0, 255),
            (12, true, 1e9, 255),
        ] {
            assert_eq!(
                of(precision, signed).apply(v),
                want,
                "{precision} {signed} {v}"
            );
        }
        for (precision, samples, bits) in [
            (8, Samples::F32(Vec::new()), 8),
            (12, Samples::F32(Vec::new()), 16),
            (12, Samples::I32(Vec::new()), 8),
            (40, Samples::I64(Vec::new()), 16),
        ] {
            let p = Plane {
                precision,
                samples,
                ..plane(&[])
            };
            assert!(Narrow::of(&p, bits).is_none(), "{precision} {bits}");
        }
    }

    /// Interleaving narrows floating-point planes deeper than the output,
    /// sample by sample as [`Narrow`] does, beside planes of integers;
    /// and rounds those of its depth or shallower first, then scales them.
    #[test]
    fn interleaving_narrows_floating_point_planes() {
        let (w, h) = (7usize, 3usize);
        let values = |k: usize| -> Vec<f64> {
            (0..w * h)
                .map(|i| (i * 977 + k * 331) as f64 * 1.37 - 20.0)
                .collect()
        };
        for bits in [8u32, 16] {
            let planes = [
                (
                    12u8,
                    false,
                    Samples::F32(values(0).iter().map(|&v| v as f32).collect()),
                ),
                (
                    20,
                    true,
                    Samples::F64(values(1).iter().map(|&v| v * 37.0).collect()),
                ),
                (
                    8,
                    false,
                    Samples::F32(values(2).iter().map(|&v| (v / 8.0) as f32).collect()),
                ),
            ]
            .map(|(precision, signed, samples)| Plane {
                width: w as u32,
                height: h as u32,
                precision,
                signed,
                samples,
                ..plane(&[])
            });
            let format = PixelFormat::from_channels(3, bits).unwrap();
            let want: Vec<u32> = (0..w * h)
                .flat_map(|i| {
                    planes
                        .iter()
                        .map(move |p| match (Narrow::of(p, bits), &p.samples) {
                            (Some(n), Samples::F32(s)) => n.apply(f64::from(s[i])),
                            (Some(n), Samples::F64(s)) => n.apply_f64(s[i]),
                            _ => scale(p.samples.int(i), p.precision, p.signed, bits),
                        })
                })
                .collect();
            let got: Vec<u32> = if bits == 8 {
                let mut buf = vec![0u8; w * h * 3];
                interleave(
                    &planes,
                    format,
                    false,
                    &mut ImageMut::new(&mut buf, w as u32, h as u32, w * 3),
                )
                .unwrap();
                buf.into_iter().map(u32::from).collect()
            } else {
                let mut buf = vec![0u16; w * h * 3];
                interleave(
                    &planes,
                    format,
                    false,
                    &mut ImageMut::new_u16(&mut buf, w as u32, h as u32, w * 3),
                )
                .unwrap();
                buf.into_iter().map(u32::from).collect()
            };
            assert_eq!(got, want, "{bits} bits");
            // The 12-bit plane is narrowed at 8 bits, not at 16.
            assert_eq!(Narrow::of(&planes[0], bits).is_some(), bits == 8);
        }
    }

    /// A float plane's sample far past its range, which comes to `scale`
    /// saturated to i64's, clamps as any sample past the range does.
    #[test]
    fn samples_saturated_to_i64_clamp() {
        assert_eq!(scale(i64::MAX, 8, true, 8), 255);
        assert_eq!(scale(i64::MAX, 38, true, 16), 65535);
        assert_eq!(scale(i64::MIN, 8, true, 8), 0);
        assert_eq!(scale(i64::MIN, 8, false, 8), 0);
    }

    fn plane(values: &[i32]) -> Plane {
        Plane {
            width: values.len() as u32,
            height: 1,
            x0: 0,
            y0: 0,
            precision: 8,
            signed: false,
            samples: Samples::I32(values.to_vec()),
        }
    }

    #[test]
    fn taking_plane_samples_keeps_each_sample_buffer() {
        fn address(samples: &Samples) -> usize {
            match samples {
                Samples::I32(v) => v.as_ptr() as usize,
                Samples::I64(v) => v.as_ptr() as usize,
                Samples::F32(v) => v.as_ptr() as usize,
                Samples::F64(v) => v.as_ptr() as usize,
            }
        }

        for samples in [
            Samples::I32(vec![-3, 7]),
            Samples::I64(vec![1 << 35, 7]),
            Samples::F32(vec![1.25, 7.5]),
            Samples::F64(vec![1.25, 7.5]),
        ] {
            let expected = samples.clone();
            let at = address(&samples);
            let p = Plane {
                samples,
                ..plane(&[0, 0])
            };
            let taken = p.into_samples();
            assert_eq!(taken, expected);
            assert_eq!(address(&taken), at);
        }
    }

    #[test]
    fn jp2_palettes_are_looked_up_and_channels_reordered() {
        use crate::codestream::{ChannelDefinition, ComponentMapping, Palette};
        // The palette's columns are blue, green and red.
        let h = Jp2Header {
            palette: Some(Palette {
                entries: 2,
                columns: vec![(8, false), (8, false), (4, false)],
                values: vec![10, 20, 3, 30, 40, 4],
            }),
            mapping: (0..3)
                .map(|column| ComponentMapping {
                    component: 0,
                    palette_column: Some(column),
                })
                .collect(),
            channels: [3, 2, 1]
                .iter()
                .enumerate()
                .map(|(channel, &association)| ChannelDefinition {
                    channel: channel as u16,
                    kind: 0,
                    association,
                })
                .collect(),
            ..Jp2Header::default()
        };
        let out = jp2_channels(&h, vec![plane(&[1, 0, 7])], false).unwrap();
        let rows: Vec<Vec<i64>> = out
            .iter()
            .map(|p| (0..3).map(|x| p.get(x, 0)).collect())
            .collect();
        assert_eq!(rows, [vec![4, 3, 4], vec![40, 20, 40], vec![30, 10, 30]]);
        assert_eq!(out[0].precision, 4);
    }

    /// A channel defined as several colours is taken for each (T.800
    /// I.5.3.6 lets one channel have several descriptions).
    #[test]
    fn a_channel_defined_as_several_colours_is_taken_for_each() {
        use crate::codestream::ChannelDefinition;
        let colour = |channel, association| ChannelDefinition {
            channel,
            kind: 0,
            association,
        };
        let h = Jp2Header {
            channels: vec![
                colour(0, 3),
                colour(0, 1),
                colour(0, 2),
                colour(0, 2),
                ChannelDefinition {
                    channel: 1,
                    kind: 1,
                    association: 0,
                },
            ],
            ..Jp2Header::default()
        };
        let out = jp2_channels(&h, vec![plane(&[7]), plane(&[255])], false).unwrap();
        let got: Vec<i64> = out.iter().map(|p| p.get(0, 0)).collect();
        assert_eq!(got, [7, 7, 7, 255]);
    }

    #[test]
    fn jp2_opacity_goes_after_the_colours() {
        use crate::codestream::ChannelDefinition;
        let h = Jp2Header {
            channels: vec![
                ChannelDefinition {
                    channel: 0,
                    kind: 1,
                    association: 0,
                },
                ChannelDefinition {
                    channel: 1,
                    kind: 0,
                    association: 1,
                },
            ],
            ..Jp2Header::default()
        };
        let out = jp2_channels(&h, vec![plane(&[255]), plane(&[9])], false).unwrap();
        assert_eq!((out[0].get(0, 0), out[1].get(0, 0)), (9, 255));
    }

    /// A plane's indices and size are worked out in `usize`, so that limits
    /// raised past 2^32 samples do not overflow them.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn plane_indices_reach_past_u32() {
        let p = Plane {
            width: 1 << 17,
            height: 1 << 17,
            samples: Samples::I32(Vec::new()),
            ..plane(&[])
        };
        assert_eq!(p.index(5, 1 << 16), (1 << 33) + 5);
        assert_eq!(p.len(), 1 << 34);
    }

    /// A plane with no sample upsamples to no pixel, and is refused pixels
    /// to make: it once gave a plane of their size with no samples, which
    /// a read of any of them would index past.
    #[test]
    fn a_plane_with_no_sample_upsamples_to_no_pixel() {
        let empty = Plane {
            width: 0,
            height: 2,
            x0: 3,
            y0: 1,
            precision: 8,
            signed: false,
            samples: Samples::I32(Vec::new()),
        };
        let by = Lattice::new;
        let none = Rect {
            x0: 4,
            y0: 1,
            x1: 4,
            y1: 3,
        };
        let some = Rect { x1: 6, ..none };
        for interpolate in [false, true] {
            let up = empty.clone().upsample(by(2), by(1), none, interpolate);
            let up = up.unwrap();
            assert_eq!((up.width, up.height, up.len()), (0, 2, 0));
            let up = empty.clone().upsample(by(2), by(1), some, interpolate);
            assert!(
                matches!(up, Err(Error::InvalidRequest(_))),
                "{:?}",
                up.map(|p| (p.width, p.height, p.len()))
            );
        }
    }

    /// Replicated, a pixel takes the sample at or before it.
    #[test]
    fn upsampling_repeats_samples_or_interpolates_between_them() {
        // A component subsampled by 2 over 1..8 by 1..3 of the grid: its
        // samples 1, 2 and 3 across lie at 2, 4 and 6, and its one row at
        // 2 down.
        let p = Plane {
            width: 3,
            height: 1,
            x0: 1,
            y0: 1,
            precision: 8,
            signed: false,
            samples: Samples::F32(vec![10.0, 20.0, 30.0]),
        };
        let out = Rect {
            x0: 1,
            y0: 1,
            x1: 8,
            y1: 3,
        };
        let by = Lattice::new;
        let up = p.clone().upsample(by(2), by(2), out, false).unwrap();
        assert_eq!((up.width, up.height, up.origin()), (7, 2, (1, 1)));
        let row = [10.0, 10.0, 10.0, 20.0, 20.0, 30.0, 30.0];
        assert_eq!(up.samples, Samples::F32([row, row].concat()));
        // Interpolated, a pixel between two samples lies half way, and
        // one before the first or past the last takes it.
        let up = p.upsample(by(2), by(2), out, true).unwrap();
        assert_eq!((up.width, up.height, up.origin()), (7, 2, (1, 1)));
        let row = [10.0, 10.0, 15.0, 20.0, 25.0, 30.0, 30.0];
        assert_eq!(up.samples, Samples::F32([row, row].concat()));
        // A plane already of the pixels' size is kept.
        for interpolate in [false, true] {
            let same = plane(&[1, 2])
                .upsample(
                    by(1),
                    by(1),
                    Rect {
                        x0: 0,
                        y0: 0,
                        x1: 2,
                        y1: 1,
                    },
                    interpolate,
                )
                .unwrap();
            assert_eq!(same, plane(&[1, 2]));
        }
    }

    /// A plane's samples as rows of integers.
    fn rows(p: &Plane) -> Vec<Vec<i64>> {
        (0..p.height)
            .map(|y| (0..p.width).map(|x| p.get(x, y)).collect())
            .collect()
    }

    /// `values` in rows of `width`, from the grid's origin.
    fn grid(values: &[i32], width: u32) -> Plane {
        Plane {
            width,
            height: values.len() as u32 / width,
            ..plane(values)
        }
    }

    /// The pixels from the origin to `(x1, y1)`.
    fn to(x1: u32, y1: u32) -> Rect {
        Rect {
            x0: 0,
            y0: 0,
            x1,
            y1,
        }
    }

    /// Integers are interpolated exactly and rounded once, a half upwards
    /// whatever the sign, along both axes at once and by any subsampling.
    #[test]
    fn interpolation_rounds_integers_once_and_upwards() {
        let by = Lattice::new;
        // Four samples at the corners of a 3 by 3 block of pixels: the
        // middle one is their mean, 2.5, and those between two the mean of
        // the two.
        let up = grid(&[0, 1, 4, 5], 2)
            .upsample(by(2), by(2), to(3, 3), true)
            .unwrap();
        assert_eq!(rows(&up), [[0, 1, 1], [2, 3, 3], [4, 5, 5]]);
        // The same less 5: every pixel is 5 less, the halves still upwards.
        let up = grid(&[-5, -4, -1, 0], 2)
            .upsample(by(2), by(2), to(3, 3), true)
            .unwrap();
        assert_eq!(rows(&up), [[-5, -4, -4], [-3, -2, -2], [-1, 0, 0]]);
        // By 3 across and 1 down: thirds, to the nearest.
        let up = grid(&[0, 10, 0, 100], 2)
            .upsample(by(3), by(1), to(4, 2), true)
            .unwrap();
        assert_eq!(rows(&up), [[0, 3, 7, 10], [0, 33, 67, 100]]);
        // Samples whose sums pass 32 bits, and deeper ones whose sums pass
        // 64, are as exact.
        let up = grid(&[i32::MAX - 1, i32::MAX, i32::MIN, i32::MIN + 1], 2)
            .upsample(by(2), by(1), to(3, 2), true)
            .unwrap();
        let (top, low) = (i64::from(i32::MAX), i64::from(i32::MIN));
        assert_eq!(rows(&up), [[top - 1, top, top], [low, low + 1, low + 1]]);
        let deep = Plane {
            width: 2,
            height: 1,
            samples: Samples::I64(vec![i64::MAX - 1, i64::MAX]),
            ..plane(&[])
        };
        let up = deep.upsample(by(255), by(255), to(256, 1), true).unwrap();
        assert_eq!(up.get(0, 0), i64::MAX - 1);
        assert_eq!(up.get(127, 0), i64::MAX - 1);
        assert_eq!(up.get(128, 0), i64::MAX);
        assert_eq!(up.get(255, 0), i64::MAX);
    }

    /// A registration offset places the samples: chroma centred among the
    /// pixels of a 4:2:0 image lies half a pixel on, and each pixel is
    /// then three parts its nearer sample and one its farther.
    #[test]
    fn interpolation_places_samples_by_their_offset() {
        // Half a pixel, in pixels over 2^16.
        let centred = Lattice {
            d: 2,
            offset: 1 << 15,
            scale: 16,
        };
        let up = grid(&[0, 100, 200], 3)
            .upsample(centred, Lattice::new(1), to(6, 1), true)
            .unwrap();
        assert_eq!(rows(&up), [[0, 25, 75, 125, 175, 200]]);
        // Down as across.
        let up = grid(&[0, 100, 200], 1)
            .upsample(Lattice::new(1), centred, to(1, 6), true)
            .unwrap();
        assert_eq!(rows(&up), [[0], [25], [75], [125], [175], [200]]);
        // A component as large as the pixels, a quarter of a pixel on:
        // each pixel a quarter of the way back to the sample before.
        let quarter = Lattice {
            d: 1,
            offset: 1 << 14,
            scale: 16,
        };
        let up = grid(&[0, 100, 200], 3)
            .upsample(quarter, Lattice::new(1), to(3, 1), true)
            .unwrap();
        assert_eq!(rows(&up), [[0, 75, 175]]);
        // The offset is of the grid's points, and so half as far in the
        // pixels of a decode at half the resolution.
        let halved = Lattice {
            scale: 17,
            ..centred
        };
        let up = grid(&[0, 100, 200], 3)
            .upsample(halved, Lattice::new(1), to(6, 1), true)
            .unwrap();
        assert_eq!(rows(&up), [[0, 38, 88, 138, 188, 200]]);
        // Replication takes no account of it.
        let up = grid(&[0, 100, 200], 3)
            .upsample(centred, Lattice::new(1), to(6, 1), false)
            .unwrap();
        assert_eq!(rows(&up), [[0, 0, 100, 100, 200, 200]]);
    }

    /// Where pixel `u` lies among a lattice's samples: the sample at or
    /// before it and the weight of the next, in 256ths where the samples
    /// are offset, worked out for the one pixel alone.
    fn place(l: Lattice, u: u32) -> (i64, u32, u32) {
        if l.offset == 0 {
            return (i64::from(u / l.d), u % l.d, l.d);
        }
        let step = i128::from(l.d) << l.scale;
        let at = (i128::from(u) << l.scale) - i128::from(l.offset);
        // To the nearest 256th of the samples' separation.
        let q = (at * 512 + step).div_euclid(2 * step);
        (q.div_euclid(256) as i64, q.rem_euclid(256) as u32, 256)
    }

    /// Whatever the plane holds, however its samples lie and wherever the
    /// pixels do, every pixel is the blend of the four samples about it,
    /// rounded once: in each arithmetic, over the whole and over any
    /// rectangle of it from a plane of the samples about that alone.
    #[test]
    fn interpolation_blends_the_four_samples_about_each_pixel() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let offset = |d: u32, sixteenths: i64, reduce: u32| Lattice {
            d,
            offset: sixteenths << 12,
            scale: 16 + reduce,
        };
        let cases = [
            (Lattice::new(2), Lattice::new(2)),
            (Lattice::new(2), Lattice::new(1)),
            (Lattice::new(1), Lattice::new(2)),
            (Lattice::new(3), Lattice::new(2)),
            (Lattice::new(4), Lattice::new(4)),
            (Lattice::new(5), Lattice::new(3)),
            // Centred chroma, and offsets either way of each subsampling.
            (offset(2, 8, 0), offset(2, 8, 0)),
            (offset(2, 5, 0), offset(1, -7, 0)),
            (offset(1, 3, 0), offset(2, -27, 1)),
            (offset(3, -50, 0), offset(4, 61, 2)),
            (offset(2, 31, 1), offset(3, 47, 0)),
        ];
        // Each with samples of 9 bits, whose blends fit 32, and of 31,
        // whose blends do not.
        let spreads = |case| [(case, 511u64), (case, 1 << 31)];
        for ((lx, ly), spread) in cases.into_iter().flat_map(spreads) {
            let (dx, dy) = (lx.d, ly.d);
            // The image's pixels from (5, 3), and the samples they hold.
            let image = Rect {
                x0: 5,
                y0: 3,
                x1: 5 + 6 * dx + 1,
                y1: 3 + 5 * dy + 2,
            };
            let all = Rect {
                x0: image.x0.div_ceil(dx),
                y0: image.y0.div_ceil(dy),
                x1: image.x1.div_ceil(dx),
                y1: image.y1.div_ceil(dy),
            };
            let values: Vec<i32> = (0..all.area())
                .map(|_| ((next() % spread) as i64 - (spread / 2) as i64) as i32)
                .collect();
            let whole = Plane {
                width: all.width(),
                height: all.height(),
                x0: all.x0,
                y0: all.y0,
                ..plane(&values)
            };
            // The sample numbered (i, j), the nearest where there is none.
            let sample = |i: i64, j: i64| {
                let x = i.clamp(i64::from(all.x0), i64::from(all.x1) - 1) as u32 - all.x0;
                let y = j.clamp(i64::from(all.y0), i64::from(all.y1) - 1) as u32 - all.y0;
                i128::from(whole.get(x, y))
            };
            let blend = |x: u32, y: u32| {
                let ((i, wx, px), (j, wy, py)) = (place(lx, x), place(ly, y));
                let (wx, px, wy, py) = (
                    i128::from(wx),
                    i128::from(px),
                    i128::from(wy),
                    i128::from(py),
                );
                let sum = (sample(i, j) * (px - wx) + sample(i + 1, j) * wx) * (py - wy)
                    + (sample(i, j + 1) * (px - wx) + sample(i + 1, j + 1) * wx) * wy;
                (2 * sum + px * py).div_euclid(2 * px * py) as i64
            };
            let full = whole.clone().upsample(lx, ly, image, true).unwrap();
            for y in image.y0..image.y1 {
                for x in image.x0..image.x1 {
                    let got = full.get(x - image.x0, y - image.y0);
                    assert_eq!(got, blend(x, y), "{lx:?} {ly:?} {x} {y}");
                }
            }
            // The same samples in each of the other types.
            let deep = Plane {
                samples: Samples::I64(values.iter().map(|&s| i64::from(s) << 20).collect()),
                ..whole.clone()
            };
            let up = deep.upsample(lx, ly, image, true).unwrap();
            // Shifted up, the rounding falls 20 bits lower: within one of
            // the blend above, shifted.
            for (a, b) in integers(&up.samples).iter().zip(integers(&full.samples)) {
                assert!((a - (b << 20)).abs() <= 1 << 20, "{lx:?} {ly:?} {a} {b}");
            }
            for float in [
                Samples::F32(values.iter().map(|&s| s as f32).collect()),
                Samples::F64(values.iter().map(|&s| f64::from(s)).collect()),
            ] {
                let single = matches!(float, Samples::F32(_));
                let plane = Plane {
                    samples: float,
                    ..whole.clone()
                };
                let up = plane.upsample(lx, ly, image, true).unwrap();
                let got: Vec<f64> = match &up.samples {
                    Samples::F32(v) => v.iter().map(|&s| f64::from(s)).collect(),
                    Samples::F64(v) => v.clone(),
                    _ => unreachable!(),
                };
                // Single precision holds 24 bits of a 31-bit sample.
                let slack = 0.5001 + if single { spread as f64 / 1e6 } else { 0.0 };
                for (a, b) in got.iter().zip(integers(&full.samples)) {
                    assert!((a - b as f64).abs() <= slack, "{lx:?} {ly:?} {a} {b}");
                }
            }
            // Rectangles of the pixels, each from a plane of the samples
            // about its own pixels alone.
            for _ in 0..40 {
                let x0 = image.x0 + next() as u32 % image.width();
                let y0 = image.y0 + next() as u32 % image.height();
                let part = Rect {
                    x0,
                    y0,
                    x1: x0 + 1 + next() as u32 % (image.x1 - x0),
                    y1: y0 + 1 + next() as u32 % (image.y1 - y0),
                };
                // From the sample at or before the first pixel to the one
                // after the last, of those the image holds.
                let span = |l: Lattice, from: u32, to: u32, lo: u32, hi: u32| {
                    let first = place(l, from).0.clamp(i64::from(lo), i64::from(hi) - 1);
                    let last = (place(l, to - 1).0 + 1).clamp(first, i64::from(hi) - 1);
                    (first as u32, last as u32 + 1)
                };
                let (nx0, nx1) = span(lx, part.x0, part.x1, all.x0, all.x1);
                let (ny0, ny1) = span(ly, part.y0, part.y1, all.y0, all.y1);
                let mut samples = Vec::new();
                for y in ny0..ny1 {
                    for x in nx0..nx1 {
                        samples.push(whole.get(x - all.x0, y - all.y0) as i32);
                    }
                }
                let cut = Plane {
                    width: nx1 - nx0,
                    height: ny1 - ny0,
                    x0: nx0,
                    y0: ny0,
                    ..plane(&samples)
                };
                let up = cut.upsample(lx, ly, part, true).unwrap();
                for y in part.y0..part.y1 {
                    for x in part.x0..part.x1 {
                        let got = up.get(x - part.x0, y - part.y0);
                        assert_eq!(got, blend(x, y), "{lx:?} {ly:?} {part:?} {x} {y}");
                    }
                }
            }
        }
    }

    /// Samples as integers, floating-point ones rounded.
    fn integers(samples: &Samples) -> Vec<i64> {
        (0..match samples {
            Samples::I32(v) => v.len(),
            Samples::I64(v) => v.len(),
            Samples::F32(v) => v.len(),
            Samples::F64(v) => v.len(),
        })
            .map(|i| samples.int(i))
            .collect()
    }

    /// Planes are interleaved as `scale` has each sample, whatever path
    /// takes them: of the output's depth or another, signed or not, with
    /// samples past their range, in one to four channels, to rows flipped
    /// or not and spaced past their width.
    #[test]
    fn interleaving_scales_every_sample_into_its_place() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (w, h) = (5usize, 3usize);
        for round in 0..200 {
            let channels = 1 + round % 4;
            let bits = [8u32, 16][round / 4 % 2];
            let flip = round / 8 % 2 == 1;
            let format = PixelFormat::from_channels(channels, bits).unwrap();
            let planes: Vec<Plane> = (0..channels)
                .map(|_| {
                    // Mostly the output's depth, which has a path of its
                    // own; a plane of another sends every plane the long
                    // way.
                    let precision = match next() % 8 {
                        0 => 1 + (next() % 16) as u8,
                        _ => bits as u8,
                    };
                    let signed = next() % 3 == 0;
                    // Within the range and a little past it either way.
                    let span = 3i64 << precision;
                    let draw = |v: u64| (v % span as u64) as i64 - span / 2;
                    let samples = match next() % 4 {
                        0 => Samples::I64((0..w * h).map(|_| draw(next())).collect()),
                        _ => Samples::I32((0..w * h).map(|_| draw(next()) as i32).collect()),
                    };
                    Plane {
                        width: w as u32,
                        height: h as u32,
                        x0: 0,
                        y0: 0,
                        precision,
                        signed,
                        samples,
                    }
                })
                .collect();
            let stride = w * channels + round % 3;
            let len = stride * (h - 1) + w * channels;
            let want = |x: usize, y: usize, c: usize| {
                let p = &planes[c];
                scale(p.samples.int(y * w + x), p.precision, p.signed, bits)
            };
            let check = |got: &[u32]| {
                for y in 0..h {
                    let row = flip_row(y, h, flip) * stride;
                    for x in 0..w {
                        for c in 0..channels {
                            let at = row + x * channels + c;
                            assert_eq!(got[at], want(x, y, c), "{round} {x} {y} {c}");
                        }
                    }
                }
            };
            if bits == 8 {
                let mut buf = vec![0u8; len];
                let mut out = ImageMut::new(&mut buf, w as u32, h as u32, stride);
                interleave(&planes, format, flip, &mut out).unwrap();
                check(&buf.iter().map(|&v| u32::from(v)).collect::<Vec<_>>());
            } else {
                let mut buf = vec![0u16; len];
                let mut out = ImageMut::new_u16(&mut buf, w as u32, h as u32, stride);
                interleave(&planes, format, flip, &mut out).unwrap();
                check(&buf.iter().map(|&v| u32::from(v)).collect::<Vec<_>>());
            }
        }
    }

    /// Scaling in 64 bits gives what the wider arithmetic does, for every
    /// depth a component has and both an output has.
    #[test]
    fn scaling_is_exact_at_every_depth() {
        for precision in 1..=38u8 {
            for bits in [8u32, 16] {
                let max_in = (1u128 << precision) - 1;
                let max_out = (1u128 << bits) - 1;
                let exact = |u: u128| ((u * max_out + max_in / 2) / max_in) as u32;
                // Every sample of the shallower depths; of the deeper, the
                // ends and a spread between them.
                let step = (max_in / 4099).max(1);
                let mut u = 0;
                while u <= max_in {
                    assert_eq!(scale(u as i64, precision, false, bits), exact(u));
                    u += step;
                }
                for u in [max_in, max_in - 1, max_in / 2, max_in / 2 + 1] {
                    assert_eq!(scale(u as i64, precision, false, bits), exact(u));
                }
            }
        }
    }

    /// The reach's numbers one after another are those `layers` gives one
    /// at a time: from the first it counts, past none before it.
    #[test]
    fn a_reach_lists_what_it_gives_for_each_discard() {
        let mut reach = Reach::default();
        assert_eq!(reach.layers_by_reduce().count(), 0);
        reach.layers[..5].copy_from_slice(&[9, 9, 2, 0, 7]);
        (reach.first, reach.count) = (2, 5);
        let listed: Vec<_> = reach.layers_by_reduce().collect();
        assert_eq!(listed, [(2, 2), (3, 0), (4, 7)]);
        let asked: Vec<_> = (0..=u8::MAX)
            .filter_map(|r| Some((r, reach.layers(r)?)))
            .collect();
        assert_eq!(listed, asked);
    }

    /// Each shape of one to four channels of 8 or 16 bits has one format,
    /// which gives the shape back; no other shape has any.
    #[test]
    fn a_format_and_its_shape_name_each_other() {
        let mut found = std::collections::HashSet::new();
        for channels in 0..=5 {
            for bits in [0, 1, 8, 12, 16, 32] {
                let format = PixelFormat::from_channels(channels, bits);
                let shaped = (1..=4).contains(&channels) && matches!(bits, 8 | 16);
                assert_eq!(format.is_some(), shaped, "{channels} of {bits} bits");
                if let Some(f) = format {
                    assert_eq!((f.channels(), f.bits()), (channels, bits));
                    assert!(found.insert(f), "{f:?} has two shapes");
                }
            }
        }
        assert_eq!(found.len(), 8);
    }
}
