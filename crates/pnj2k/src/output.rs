//! What a decode gives: interleaved pixels, or one plane per component.

use crate::codestream::ChannelDefinition;
use crate::codestream::Rect;
use crate::{Error, Jp2Header, Warning};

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

/// The pixel format and size a decode into pixels gives, worked out from
/// the headers by [`Codestream::decoded_shape`](crate::Codestream::decoded_shape).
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
    pub(crate) warnings: Vec<Warning>,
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
    /// Unrounded, unclamped samples of components up to 16 bits, where the
    /// request asked for floating point.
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

    /// Takes the sample buffer without copying it. Read the plane's size,
    /// origin, precision and signedness before consuming it where needed.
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

    /// Upsamples a plane subsampled by `dx` and `dy` into `out` at the
    /// decoded resolution. Each output pixel takes the sample at or before
    /// its reference-grid position, clamped to the plane's bounds.
    /// T.803 G.3 b leaves the upsampling method open.
    pub(crate) fn upsample(self, dx: u32, dy: u32, out: Rect) -> Result<Plane, Error> {
        if (self.x0, self.y0, self.width, self.height)
            == (out.x0, out.y0, out.width(), out.height())
        {
            return Ok(self);
        }
        let samples = match &self.samples {
            Samples::I32(v) => Samples::I32(self.replicate(v, dx, dy, out)?),
            Samples::I64(v) => Samples::I64(self.replicate(v, dx, dy, out)?),
            Samples::F32(v) => Samples::F32(self.replicate(v, dx, dy, out)?),
            Samples::F64(v) => Samples::F64(self.replicate(v, dx, dy, out)?),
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

    fn replicate<T: Copy>(&self, src: &[T], dx: u32, dy: u32, out: Rect) -> Result<Vec<T>, Error> {
        let len = (out.width() as usize)
            .checked_mul(out.height() as usize)
            .ok_or(Error::OutOfMemory)?;
        let mut v = Vec::new();
        v.try_reserve_exact(len)?;
        if self.width == 0 || self.height == 0 {
            return Ok(v);
        }
        let w = self.width as usize;
        for y in out.y0..out.y1 {
            let sy = (y / dy).saturating_sub(self.y0).min(self.height - 1) as usize;
            let row = &src[sy * w..][..w];
            for x in out.x0..out.x1 {
                let sx = (x / dx).saturating_sub(self.x0).min(self.width - 1) as usize;
                v.push(row[sx]);
            }
        }
        Ok(v)
    }
}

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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub(crate) layers: [u16; REACH_LEVELS],
    /// How many entries of `layers` mean anything.
    pub(crate) count: u8,
    pub(crate) complete: bool,
}

impl Default for Reach {
    fn default() -> Self {
        Self {
            layers: [0; REACH_LEVELS],
            count: 0,
            complete: false,
        }
    }
}

impl Reach {
    /// Complete layers for a decode that discards `reduce` levels, or `None`
    /// where some tile-component has fewer levels than that.
    #[must_use]
    pub fn layers(&self, reduce: u8) -> Option<u16> {
        (reduce < self.count).then(|| self.layers[usize::from(reduce)])
    }

    /// Whether every packet of every tile was wholly present: of every
    /// tile a region touches, for the decode of a region
    /// ([`DecodeRequest::region`](crate::DecodeRequest::region)).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.complete
    }
}

/// A JP2 file's channels from its codestream's planes (T.800 I.5.3): the
/// component mapping, looking palette columns up where it says to, then
/// the channel definitions' order, colour channels by their association
/// and the rest after them.
pub(crate) fn jp2_channels(h: &Jp2Header, planes: Vec<Plane>) -> Result<Vec<Plane>, Error> {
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
    let order = channel_order(&h.channels, mapped.len())?;
    // How many more times each channel is taken: it is cloned until its
    // last, which takes the plane itself.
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
pub(crate) fn channel_order(defs: &[ChannelDefinition], n: usize) -> Result<Vec<usize>, Error> {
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
    // By association, ties in file order; a definition given twice counts
    // once.
    colours.sort_unstable();
    colours.dedup();
    let mut coloured = vec![false; n];
    for &(_, i) in &colours {
        coloured[i] = true;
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
    let max_out = (1u64 << bits) - 1;
    let wide = u128::from(u) * u128::from(max_out) + u128::from(max_in / 2);
    (wide / u128::from(max_in)) as u32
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
    let channels = format.channels();
    let (w, h) = (out.width as usize, out.height as usize);
    if planes.len() != channels {
        return Err(Error::InvalidRequest(
            "the format's channels differ from the components asked for",
        ));
    }
    out.check(format)?;
    let bits = format.bits();
    match &mut out.samples {
        SamplesMut::U8(buf) => {
            write_rows(
                planes,
                flip,
                w,
                h,
                out.stride,
                |i, v| buf[i] = v as u8,
                bits,
            );
        }
        SamplesMut::U16(buf) => {
            write_rows(
                planes,
                flip,
                w,
                h,
                out.stride,
                |i, v| buf[i] = v as u16,
                bits,
            );
        }
    }
    Ok(())
}

/// Where row `row` of an image `height` rows high lies in its buffer: the
/// same row, or that row counted from the bottom where the rows are
/// flipped.
pub(crate) fn flip_row(row: usize, height: usize, flip: bool) -> usize {
    if flip { height - 1 - row } else { row }
}

fn write_rows(
    planes: &[Plane],
    flip: bool,
    w: usize,
    h: usize,
    stride: usize,
    mut put: impl FnMut(usize, u32),
    bits: u32,
) {
    let channels = planes.len();
    for y in 0..h {
        let row = flip_row(y, h, flip) * stride;
        for (c, p) in planes.iter().enumerate() {
            for x in 0..w {
                let v = p.samples.int(y * p.width as usize + x);
                put(
                    row + x * channels + c,
                    scale(v, p.precision, p.signed, bits),
                );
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
        let out = jp2_channels(&h, vec![plane(&[1, 0, 7])]).unwrap();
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
        let out = jp2_channels(&h, vec![plane(&[7]), plane(&[255])]).unwrap();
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
        let out = jp2_channels(&h, vec![plane(&[255]), plane(&[9])]).unwrap();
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

    #[test]
    fn upsampling_takes_the_sample_at_or_before_each_pixel() {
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
        let up = p.upsample(2, 2, out).unwrap();
        assert_eq!((up.width, up.height, up.origin()), (7, 2, (1, 1)));
        let row = [10.0, 10.0, 10.0, 20.0, 20.0, 30.0, 30.0];
        assert_eq!(up.samples, Samples::F32([row, row].concat()));
        // A plane already of the pixels' size is kept.
        let same = plane(&[1, 2])
            .upsample(
                1,
                1,
                Rect {
                    x0: 0,
                    y0: 0,
                    x1: 2,
                    y1: 1,
                },
            )
            .unwrap();
        assert_eq!(same, plane(&[1, 2]));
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
