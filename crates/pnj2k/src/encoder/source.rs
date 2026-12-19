//! Planar images to encode: components of any precision, signedness and
//! sample separation, placed on the reference grid.

use crate::{Error, ImageRef};

/// A component's samples, row after row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ComponentSamples<'a> {
    /// Up to 8 bits, unsigned.
    U8(&'a [u8]),
    /// Up to 16 bits, unsigned.
    U16(&'a [u16]),
    /// Up to 32 bits, signed or unsigned below 32.
    I32(&'a [i32]),
    /// Up to 38 bits, signed or not.
    I64(&'a [i64]),
}

impl ComponentSamples<'_> {
    fn len(&self) -> usize {
        match self {
            Self::U8(s) => s.len(),
            Self::U16(s) => s.len(),
            Self::I32(s) => s.len(),
            Self::I64(s) => s.len(),
        }
    }

    /// Sample `i`.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> i64 {
        match self {
            Self::U8(s) => i64::from(s[i]),
            Self::U16(s) => i64::from(s[i]),
            Self::I32(s) => i64::from(s[i]),
            Self::I64(s) => s[i],
        }
    }

    /// The most bits a component of these samples may have, signed or
    /// not: none where the type holds no signed samples.
    fn most_bits(&self, signed: bool) -> Option<u8> {
        match (self, signed) {
            (Self::U8(_), false) => Some(8),
            (Self::U16(_), false) => Some(16),
            (Self::I32(_), true) => Some(32),
            (Self::I32(_), false) => Some(31),
            (Self::I64(_), _) => Some(38),
            _ => None,
        }
    }
}

impl<'a> From<&'a [u8]> for ComponentSamples<'a> {
    fn from(s: &'a [u8]) -> Self {
        Self::U8(s)
    }
}

impl<'a> From<&'a [u16]> for ComponentSamples<'a> {
    fn from(s: &'a [u16]) -> Self {
        Self::U16(s)
    }
}

impl<'a> From<&'a [i32]> for ComponentSamples<'a> {
    fn from(s: &'a [i32]) -> Self {
        Self::I32(s)
    }
}

impl<'a> From<&'a [i64]> for ComponentSamples<'a> {
    fn from(s: &'a [i64]) -> Self {
        Self::I64(s)
    }
}

/// One component of an image to encode, on its own grid.
///
/// It is `width` by `height` samples, `stride` samples from one row to the
/// next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ComponentRef<'a> {
    pub(crate) samples: ComponentSamples<'a>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    /// Samples from one of the component's to the next along a row: 1, or
    /// the channels of the interleaved rows it is a channel of.
    pub(crate) step: usize,
    pub(crate) precision: u8,
    pub(crate) signed: bool,
    pub(crate) dx: u8,
    pub(crate) dy: u8,
}

impl<'a> ComponentRef<'a> {
    /// A component of `samples`, unsigned, one sample per reference grid
    /// point.
    ///
    /// It is of 8 bits for `u8` samples and 16 for the others, until
    /// [`precision`](Self::precision) says otherwise.
    pub fn new(
        samples: impl Into<ComponentSamples<'a>>,
        width: u32,
        height: u32,
        stride: usize,
    ) -> Self {
        let samples = samples.into();
        let precision = if matches!(samples, ComponentSamples::U8(_)) {
            8
        } else {
            16
        };
        Self {
            samples,
            width,
            height,
            stride,
            step: 1,
            precision,
            signed: false,
            dx: 1,
            dy: 1,
        }
    }

    /// Bits per sample, 1 to 38, and whether samples are signed.
    ///
    /// The bits are no more than the sample type holds. A sample lies in
    /// `0..2^bits`, or in `-2^(bits-1)..2^(bits-1)` where signed.
    #[must_use]
    pub fn precision(mut self, bits: u8, signed: bool) -> Self {
        self.precision = bits;
        self.signed = signed;
        self
    }

    /// The separation of the component's samples on the reference grid, 1
    /// to 255.
    ///
    /// These are XRsiz and YRsiz.
    #[must_use]
    pub fn subsampling(mut self, dx: u8, dy: u8) -> Self {
        self.dx = dx;
        self.dy = dy;
        self
    }
}

/// The most channels interleaved rows hold.
pub(crate) const MAX_CHANNELS: usize = 16;

/// An image to encode of samples deeper than 8 bits: rows of interleaved
/// `u16` samples.
///
/// A row is `stride` samples from the next, and the image lies at the
/// reference grid's origin unless [`offset`](Self::offset) places it. An
/// encode codes each channel as one component of
/// [`precision`](Self::precision) bits, as it does a
/// [planar image](Components)'s.
///
/// # Examples
///
/// ```
/// use pnj2k::encode::ImageRef16;
/// use pnj2k::{EncodeParams, Encoder};
///
/// // Two pixels of 12-bit RGB.
/// let pixels = [0u16, 2048, 4095, 4095, 2048, 0];
/// let image = ImageRef16::new(&pixels, 2, 1, 6, 3).precision(12);
/// let bytes = Encoder::new(EncodeParams::new()).encode(&image)?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
/// assert_eq!(cs.components().len(), 3);
/// assert_eq!(cs.components()[0].precision, 12);
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageRef16<'a> {
    samples: &'a [u16],
    width: u32,
    height: u32,
    stride: usize,
    channels: u8,
    precision: u8,
    x0: u32,
    y0: u32,
}

impl<'a> ImageRef16<'a> {
    /// An image of `channels` interleaved channels, 1 to 16.
    ///
    /// Its samples are of 16 bits until [`precision`](Self::precision) says
    /// otherwise.
    #[must_use]
    pub fn new(samples: &'a [u16], width: u32, height: u32, stride: usize, channels: u8) -> Self {
        Self {
            samples,
            width,
            height,
            stride,
            channels,
            precision: 16,
            x0: 0,
            y0: 0,
        }
    }

    /// Bits per sample, 1 to 16: every sample lies in `0..2^bits`.
    #[must_use]
    pub fn precision(mut self, bits: u8) -> Self {
        self.precision = bits;
        self
    }

    /// The image area's origin on the reference grid: XOsiz and YOsiz
    /// (T.800 B.2).
    #[must_use]
    pub fn offset(mut self, x0: u32, y0: u32) -> Self {
        self.x0 = x0;
        self.y0 = y0;
        self
    }

    /// The area on the reference grid: its size and its origin.
    pub(crate) fn area(&self) -> (u32, u32, u32, u32) {
        (self.width, self.height, self.x0, self.y0)
    }

    /// The channels as components, each a view of every `channels`th
    /// sample, and how many they are. Refuses a count of channels the rows
    /// cannot have and a stride shorter than a row; what a component's own
    /// check covers is left to it.
    pub(crate) fn components(&self) -> Result<([ComponentRef<'a>; MAX_CHANNELS], usize), Error> {
        let n = usize::from(self.channels);
        if n == 0 || n > MAX_CHANNELS {
            return Err(Error::InvalidRequest(
                "an image of no or more than 16 channels",
            ));
        }
        if (self.width as usize)
            .checked_mul(n)
            .is_none_or(|row| self.stride < row)
        {
            return Err(Error::InvalidRequest("a stride shorter than a row"));
        }
        let channel = |c: usize| ComponentRef {
            // A buffer of fewer samples than channels is too short for any
            // image, which the component's check says of its empty view.
            samples: ComponentSamples::U16(self.samples.get(c..).unwrap_or_default()),
            width: self.width,
            height: self.height,
            stride: self.stride,
            step: n,
            precision: self.precision,
            signed: false,
            dx: 1,
            dy: 1,
        };
        Ok((std::array::from_fn(|c| channel(c.min(n - 1))), n))
    }
}

/// The far corner (Xsiz, Ysiz) of an image `width` by `height` from
/// `(x0, y0)`, refusing one either coordinate of which is past 2^32 - 1,
/// the most T.800 Table A.9 lets Xsiz and Ysiz be, and naming where the
/// image reaches.
pub(crate) fn far(x0: u32, y0: u32, width: u32, height: u32) -> Result<(u32, u32), Error> {
    let (x1, y1) = (
        u64::from(x0) + u64::from(width),
        u64::from(y0) + u64::from(height),
    );
    match (u32::try_from(x1), u32::try_from(y1)) {
        (Ok(x1), Ok(y1)) => Ok((x1, y1)),
        _ => Err(Error::InvalidParameter(format!(
            "an image of {width}x{height} from ({x0}, {y0}), reaching {x1}x{y1} on the reference \
             grid: at most 2^32 - 1 each (T.800 Table A.9)"
        ))),
    }
}

/// A planar image to encode: an area of the reference grid and its components.
///
/// The area is `width` by `height` points from `(x0, y0)`. Each component's
/// size is the number of its samples the area holds (T.800 B.2): for a
/// separation of `dx`, `ceil((x0 + width) / dx) - ceil(x0 / dx)` across.
///
/// # Examples
///
/// ```
/// use pnj2k::encode::{ComponentRef, Components};
/// use pnj2k::{EncodeParams, Encoder};
///
/// // A 12-bit image with a chroma-like second component at half the
/// // first's resolution across and down.
/// let full: Vec<u16> = (0..16 * 16).map(|i| (i * 13 % 4096) as u16).collect();
/// let half: Vec<u16> = (0..8 * 8).map(|i| (i * 51 % 4096) as u16).collect();
/// let comps = [
///     ComponentRef::new(&full[..], 16, 16, 16).precision(12, false),
///     ComponentRef::new(&half[..], 8, 8, 8)
///         .precision(12, false)
///         .subsampling(2, 2),
/// ];
/// let image = Components::new(16, 16, &comps);
/// let params = EncodeParams::builder().reversible(true).build()?;
/// let bytes = Encoder::new(params).encode(&image)?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
/// assert_eq!(cs.components()[1].dx, 2);
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Components<'a> {
    pub(crate) comps: &'a [ComponentRef<'a>],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
}

impl<'a> Components<'a> {
    /// An image `width` by `height` reference grid points from the
    /// origin, of `components`.
    #[must_use]
    pub fn new(width: u32, height: u32, components: &'a [ComponentRef<'a>]) -> Self {
        Self {
            comps: components,
            width,
            height,
            x0: 0,
            y0: 0,
        }
    }

    /// The image area's origin on the reference grid: XOsiz and YOsiz.
    #[must_use]
    pub fn offset(mut self, x0: u32, y0: u32) -> Self {
        self.x0 = x0;
        self.y0 = y0;
        self
    }

    /// The area's far corner, refusing one past 2^32 - 1 ([`far`]).
    pub(crate) fn far(&self) -> Result<(u32, u32), Error> {
        far(self.x0, self.y0, self.width, self.height)
    }

    /// Refuses components that do not fit the image or their buffers.
    pub(crate) fn check(&self) -> Result<(), Error> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidRequest("an image of no samples"));
        }
        let (x1, y1) = self.far()?;
        if self.comps.is_empty() || self.comps.len() > 16_384 {
            return Err(Error::InvalidParameter(format!(
                "{} components: 1 to 16384",
                self.comps.len()
            )));
        }
        for (c, comp) in self.comps.iter().enumerate() {
            let most = comp.samples.most_bits(comp.signed).unwrap_or(0);
            if comp.precision == 0 || comp.precision > most {
                return Err(Error::InvalidParameter(format!(
                    "component {c} of {} bits{}: 1 to 38, as many as its samples hold",
                    comp.precision,
                    if comp.signed { ", signed" } else { "" }
                )));
            }
            if comp.dx == 0 || comp.dy == 0 {
                return Err(Error::InvalidParameter(format!(
                    "component {c} sampled every {}x{}: 1 to 255",
                    comp.dx, comp.dy
                )));
            }
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            // Round both absolute edges to keep subsampling aligned when the
            // image origin falls between component samples.
            let w = x1.div_ceil(dx) - self.x0.div_ceil(dx);
            let h = y1.div_ceil(dy) - self.y0.div_ceil(dy);
            if (comp.width, comp.height) != (w, h) {
                return Err(Error::InvalidParameter(format!(
                    "component {c} of {}x{} samples: the image's area holds {w}x{h} of them",
                    comp.width, comp.height
                )));
            }
            if w == 0 || h == 0 {
                return Err(Error::InvalidParameter(format!(
                    "component {c} has no samples in the image's area"
                )));
            }
            // A row's samples in the buffer, from its first to its last.
            let row = (w as usize - 1)
                .checked_mul(comp.step)
                .and_then(|n| n.checked_add(1))
                .ok_or(Error::InvalidRequest("a stride past any buffer"))?;
            if comp.stride < row {
                return Err(Error::InvalidRequest("a stride shorter than a row"));
            }
            let need = comp
                .stride
                .checked_mul(h as usize - 1)
                .and_then(|n| n.checked_add(row))
                .ok_or(Error::InvalidRequest("a stride past any buffer"))?;
            if comp.samples.len() < need {
                return Err(Error::InvalidRequest("a buffer too short for the image"));
            }
        }
        Ok(())
    }
}

/// An image to encode, of any kind [`Encoder::encode`] takes.
///
/// It is made from a reference to an [`ImageRef`], an [`ImageRef16`] or
/// [`Components`], so an encode is handed any of them alike. A program
/// names it to write a function that takes them all, as below, or to choose
/// between them as it runs.
///
/// # Examples
///
/// ```
/// use pnj2k::encode::{ImageRef16, ImageSource};
/// use pnj2k::{EncodeParams, Encoder, ImageRef};
///
/// fn encode<'a>(image: impl Into<ImageSource<'a>>) -> Result<Vec<u8>, pnj2k::Error> {
///     Encoder::new(EncodeParams::new()).encode(image)
/// }
///
/// let (shallow, deep) = ([7u8; 16], [700u16; 16]);
/// encode(&ImageRef::new(&shallow, 4, 4, 4, 1))?;
/// encode(&ImageRef16::new(&deep, 4, 4, 4, 1).precision(12))?;
/// # Ok::<(), pnj2k::Error>(())
/// ```
///
/// [`Encoder::encode`]: crate::Encoder::encode
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageSource<'a>(pub(crate) Given<'a>);

/// What an [`ImageSource`] was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Given<'a> {
    Interleaved(ImageRef<'a>),
    Interleaved16(ImageRef16<'a>),
    Planar(Components<'a>),
}

impl<'a> From<&ImageRef<'a>> for ImageSource<'a> {
    fn from(image: &ImageRef<'a>) -> Self {
        Self(Given::Interleaved(*image))
    }
}

impl<'a> From<&ImageRef16<'a>> for ImageSource<'a> {
    fn from(image: &ImageRef16<'a>) -> Self {
        Self(Given::Interleaved16(*image))
    }
}

impl<'a> From<&Components<'a>> for ImageSource<'a> {
    fn from(image: &Components<'a>) -> Self {
        Self(Given::Planar(*image))
    }
}
