//! Decodes one tile at a time. Tier-2 reads packets. The line-based
//! transform in [`pipeline`] requests rows of code-blocks from Tier-1 as it
//! needs them. Coefficients leave Tier-1 dequantised and shifted down for
//! any region of interest. See T.800 E.1 and Annex H.
//!
//! The inverse colour transform combines the first three components one
//! line at a time. Output lines receive the DC level shift, then integer
//! outputs are rounded and clamped into pixels or component planes.
//! Floating-point planes receive only the level shift. See Annex G and
//! G.1.2.
//!
//! Components up to 8 bits use 16-bit samples for the 5/3 when they have at
//! most 14 bit-planes, and for the 9/7 in fixed point, a decode's default
//! for integer output. The 9/7 runs in `f32` instead for an image's alpha,
//! a component with no level synthesised and an image of 32 by 32 pixels or
//! fewer, all judged from the headers ([`path_of`]), and for a component
//! whose packets, once read, hold data fine enough for fixed point's own
//! rounding to count ([`Decoder::float_where_fine`]). Fixed point maps the
//! component's range to 13 bits. Other line-based paths use `i32` and
//! `f32`.
//!
//! A tile-component that exceeds those types' precision or bit-plane range,
//! including any ROI shift, is decoded whole, in `i32` or `f32` where
//! sufficient and `i64` or `f64` otherwise; so are the other two where the
//! colour transform joins it to them. The tile's other components are
//! decoded line by line, as they are where a decode asks for them alone.
//!
//! [`pipeline`]: crate::pipeline

use std::ops::{Bound, Range, RangeBounds};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

use crate::codestream::{Codestream, CodingStyle, Component, Rect, Siz};
use crate::colour::Conversion;
use crate::error::Warnings;
use crate::executor::Executor;
use crate::few::Few;
use crate::limits::clear_for;
use crate::output::{
    self, Decoded, DecodedShape, Image, ImageMut, Lattice, PixelFormat, Pixels, Plane, Planes,
    Reach, Samples, SamplesMut, Scale16,
};
use crate::pipeline::ahead::{self, Ahead, Shared};
use crate::pipeline::relay::{self, Crew, Pipe, Tap};
use crate::pipeline::{self, Chain, Ctx, HeldRows, Input, Lane, Lines, Ops, Setup};
use crate::rows::RowTap;
use crate::tier1;
use crate::tier2::{self, Keep, Packets, TilePackets};
use crate::tile::{
    CompParams, Contribution, Orient, Tile, TileParams, band_rect, component_rect, rect_at_level,
    subbands,
};
use crate::timing::{self, Stage};
use crate::transform::kernels::{self, FIX};
use crate::transform::vector;
use crate::transform::{
    BandBuf, Coef, ICT_CB_B, ICT_CB_G, ICT_CR_G, ICT_CR_R, MARGIN, synthesize_level,
};
use crate::{Error, Limits, Mode, Warning, limits};
use fearless_simd::Level;

/// What to decode, and into what.
///
/// A decode refuses an option that asks for something other than what it
/// gives: [`Decoder::decode_planes`] a pixel format or flipped rows, and a
/// decode into pixels floating-point planes. An option that says only how
/// to decode, [`fixed_point`](Self::fixed_point) or
/// [`interpolate`](Self::interpolate), does nothing where nothing is
/// decoded that way.
///
/// # Examples
///
/// ```
/// let req = pnj2k::DecodeRequest::new()
///     .reduce(2)
///     .components(0..1)
///     .format(pnj2k::decode::PixelFormat::Gray8)
///     .flip_rows(true);
/// # let _ = req;
/// ```
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct DecodeRequest<'a> {
    reduce: u8,
    components: Option<(Bound<u16>, Bound<u16>)>,
    format: Option<PixelFormat>,
    flip_rows: bool,
    layers: Option<u16>,
    float_planes: bool,
    /// Whether the 9/7 wavelet runs in floating point where fixed point
    /// would do.
    floating: bool,
    cancel: Option<&'a AtomicBool>,
    region: Option<(u32, u32, u32, u32)>,
    executor: Option<Exec<'a>>,
    srgb: bool,
    upsample: bool,
    interpolate: bool,
}

/// An executor a request holds.
#[derive(Clone, Copy)]
struct Exec<'a>(&'a dyn Executor);

impl std::fmt::Debug for Exec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("threads", &self.0.threads())
            .finish()
    }
}

impl<'a> DecodeRequest<'a> {
    /// A request for the whole image, every component, at full resolution.
    ///
    /// The pixel format is the one the components suggest, the decode runs on
    /// the caller's thread, and the 9/7 wavelet runs in
    /// [fixed point](Self::fixed_point) for components of up to 8 bits but
    /// those that method lists, which run in floating point.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Discards `levels` resolution levels: the image's corners are divided
    /// by 2^`levels`, rounding up.
    ///
    /// A decode fails with [`Error::InvalidRequest`] where `levels` passes 32
    /// or the levels of a tile-component it decodes
    /// ([`Codestream::max_reduce`] gives the fewest any has).
    #[must_use]
    pub fn reduce(mut self, levels: u8) -> Self {
        self.reduce = levels;
        self
    }

    /// Decodes only the components in `range`.
    ///
    /// A range is `0..3`, `1..=1`, or `2..` for the third to the last.
    /// Components a colour transform joins to them are decoded as well, but
    /// not output. An empty range, or one past the image's components, fails
    /// with [`Error::InvalidRequest`]. Naming components, even every one as
    /// `..` does, turns off a JP2 file's palette and channel mapping.
    #[must_use]
    pub fn components(mut self, range: impl RangeBounds<u16>) -> Self {
        self.components = Some((range.start_bound().cloned(), range.end_bound().cloned()));
        self
    }

    /// Sets the pixel format for [`Decoder::decode`] and
    /// [`Decoder::decode_into`]. [`Decoder::decode_planes`] refuses one.
    ///
    /// Its channel count must match the selected components or JP2 channels,
    /// but for [`PixelFormat::Rgba8`], which takes one to three as well: one
    /// is grey, put into red, green and blue; two are grey and alpha; three
    /// are red, green and blue; and alpha is 255 where there is none. The
    /// channels are widened as they are packed into the pixels, with no copy
    /// between, as a texture uploaded to a GPU as RGBA wants them.
    /// Samples are scaled to the format's depth with rounding. Signed samples
    /// are first offset to unsigned values. A sample that is not a whole
    /// number, of a lossy component deeper than the format or one that an
    /// [interpolating](Self::interpolate) upsampling blends, is rounded
    /// once, to the format's depth, not to its component's first.
    ///
    /// Without a format, one to four channels select grey, grey and alpha, RGB
    /// or RGBA. Output uses 16 bits per channel if any channel is deeper than 8.
    #[must_use]
    pub fn format(mut self, format: PixelFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// Writes the last row first, as images bottom-up in memory want.
    /// [`Decoder::decode_planes`] refuses it.
    #[must_use]
    pub fn flip_rows(mut self, flip: bool) -> Self {
        self.flip_rows = flip;
        self
    }

    /// Decodes at most `layers` quality layers.
    ///
    /// 0 decodes none: every coefficient is zero, as where a codestream
    /// holds no packet data, and each sample is its component's middle
    /// value. Leave it unset for every layer.
    #[must_use]
    pub fn layers(mut self, layers: u16) -> Self {
        self.layers = Some(layers);
        self
    }

    /// Gives [`Decoder::decode_planes`] floating-point samples, unrounded and
    /// unclamped, rather than integers. A decode into pixels refuses it.
    ///
    /// The irreversible wavelet then runs in 32-bit floating point whatever
    /// [`fixed_point`](Self::fixed_point) says; components of more than 16
    /// bits give `f64` samples, their irreversible wavelet in `f64`.
    #[must_use]
    pub fn float_planes(mut self, float: bool) -> Self {
        self.float_planes = float;
        self
    }

    /// Runs the irreversible (9/7) wavelet in 16-bit fixed point, or in
    /// floating point.
    ///
    /// Fixed point is a decode's default for components of up to 8 bits,
    /// but for those listed below, which run in floating point whatever
    /// `fixed` says. Where `fixed` is false, all of them run in 32-bit
    /// floating point. Deeper components always use floating point, as do
    /// [floating-point planes](Self::float_planes).
    ///
    /// Fixed point has twice the samples per vector instruction and is
    /// the faster. Where a codestream's image lies within its components'
    /// range, as an image does, fixed point's samples lie within about a
    /// code value of the floating point's, about 0.1 code values RMS with
    /// no shift in the mean, and within the limits ITU-T T.803 sets its
    /// class 1 test codestreams, as floating point's are.
    ///
    /// A codestream may decode to samples far outside a component's range:
    /// a truncated one often does, and so may a damaged one, or one whose
    /// coefficients were made for another image's geometry, though it
    /// parses without a warning. Fixed point holds a flat area out to
    /// about 1.3 times the range from its middle and saturates past that:
    /// the area keeps its end of the range, as it does in floating point,
    /// and samples beside such an area may lie tens of code values from
    /// the floating point's.
    ///
    /// These run in floating point whatever `fixed` says:
    ///
    /// - A component whose packets, once read, hold data fine enough for
    ///   fixed point's own rounding to count: where the quantisation error
    ///   its code-blocks leave, as estimated from the bit-planes their
    ///   passes reach and their bytes, comes to under about two code values
    ///   RMS. Fixed point rounds at every lifting step, and under data that
    ///   fine its error is a measurable part of the decode's. It is judged
    ///   from the data a decode holds, so most finely quantised whole files
    ///   decode in floating point, as does a prefix, or a decode of fewer
    ///   [layers](Self::layers), whose data is that fine; a texture's first
    ///   bytes, whose data is coarser, keep fixed point. The three
    ///   components the colour transform joins are judged together.
    /// - An image's alpha, the second component of two or the fourth of
    ///   four. Over a flat area fixed point's error is alike from sample to
    ///   sample, and it turned much of a transparent area's 0 into 1 and of
    ///   an opaque area's 255 into 254: the values a mask's cutoff and a
    ///   check for opacity decide on. That costs a decode of RGBA pixels
    ///   about 2%.
    /// - A component a decode synthesises no level of, its lowest
    ///   resolution alone, where [`reduce`](Self::reduce) discards all its
    ///   levels, and every component of an image of 32 by 32 pixels or
    ///   fewer at the resolution decoded (a region of a larger image keeps
    ///   fixed point). The one goes from dequantisation to the output
    ///   with nothing between and the other has little to synthesise,
    ///   which is no faster in fixed point, and fixed point holds each
    ///   sample to a 32nd of a code value: up to three in a hundred came
    ///   out a code value from floating point's.
    ///
    /// # Examples
    ///
    /// ```
    /// // The 9/7 wavelet in floating point.
    /// let req = pnj2k::DecodeRequest::new().fixed_point(false);
    /// # let _ = req;
    /// ```
    #[must_use]
    pub fn fixed_point(mut self, fixed: bool) -> Self {
        self.floating = !fixed;
        self
    }

    /// A flag that, once raised, ends the decode with [`Error::Cancelled`].
    ///
    /// It is checked before each tile and each code-block; a decode it ends
    /// leaves the caller's buffer partly written.
    #[must_use]
    pub fn cancel(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    /// Decodes only a rectangle of `width` by `height` pixels at `x`, `y`.
    ///
    /// The rectangle is of the image as decoded, after
    /// [`reduce`](Self::reduce), and is clipped to the image. The output is
    /// that rectangle, the same pixels a decode of the whole image has there.
    /// Tiles the rectangle misses are not read, and of the others only the
    /// code-blocks and transform samples its pixels depend on are decoded.
    /// [`Reach`], and the warnings of packets, then cover the tiles the
    /// rectangle touches.
    ///
    /// The rectangle is in the samples of the first component asked for,
    /// which are the pixels wherever the components asked for are of one
    /// size, or in the image's pixels where the request
    /// [upsamples](Self::upsample). With [`Decoder::decode_planes`] and
    /// components subsampled otherwise, each plane holds its component's
    /// samples that lie where the rectangle does on the image.
    ///
    /// # Examples
    ///
    /// ```
    /// # let grey = vec![128u8; 8 * 8];
    /// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    /// #     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let req = pnj2k::DecodeRequest::new().region(1, 0, 2, 1);
    /// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
    /// assert_eq!((image.width(), image.height()), (2, 1));
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn region(mut self, x: u32, y: u32, width: u32, height: u32) -> Self {
        self.region = Some((x, y, width, height));
        self
    }

    /// Spreads the decode over the threads of `executor`, the caller's
    /// thread among them: [`ScopedThreads`](crate::decode::ScopedThreads),
    /// which starts threads for each decode, a rayon pool with the
    /// `parallel` feature, several pools as a group each, or any
    /// [`Executor`]. A rayon pool named here takes the decode from any
    /// thread, the caller's working too; `parallel`, with the `parallel`
    /// feature, is the pool the caller's thread is in. Of the two, the one
    /// called last counts.
    ///
    /// The first thread writes the output. The others decode code-blocks
    /// ahead of the inverse transform, and as many of them as there are
    /// components each run a component's transform ahead of the output.
    /// Output, warnings and errors match a single-threaded decode. A
    /// tile-component too deep for the line-based paths, which is decoded
    /// whole, is decoded on the caller's thread, and the tile's other
    /// components then over the threads.
    ///
    /// An image of many tiles is decoded with its tiles at once: a tile
    /// to each thread, or, of fewer tiles, a few tiles at a time, each
    /// spread over a share of the threads. Each thread, or share, decodes
    /// its tile into samples of its own and copies them into the output.
    ///
    /// Memory charged to [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes)
    /// grows with the thread count. It includes rows decoded ahead, a few
    /// lines of each component synthesised ahead and one code-block decoder
    /// per thread, and each thread's copy of the codewords for the tile's
    /// largest code-block. Tiles decoded at once count a decode's working
    /// memory and a tile's samples for each of them, and lay their tiles
    /// out in equal shares of
    /// [`Limits::max_layout_bytes`](crate::Limits::max_layout_bytes); where
    /// either limit does not hold that, the tiles are decoded in turn. A
    /// decode the limit on decoded bytes refuses on the executor's threads
    /// is made again on half as many, and so on down to the caller's thread
    /// alone, so that the limit refuses no decode over threads that it lets
    /// through on one.
    #[must_use]
    pub fn parallel_in(mut self, executor: &'a dyn Executor) -> Self {
        self.executor = Some(Exec(executor));
        self
    }

    /// Spreads the decode over the threads of the rayon pool the calling
    /// thread is in, or of rayon's global pool where it is in none.
    ///
    /// It is [`parallel_in`](Self::parallel_in) with that pool, and decodes
    /// as that says. Called inside
    /// [`ThreadPool::install`](rayon::ThreadPool::install), or from a
    /// thread of a pool, as a `par_iter` over many textures runs, it decodes
    /// on that pool; called from no pool, it starts rayon's global pool the
    /// first time, with a thread for each CPU unless the program set it up.
    /// To decode on a pool of your own from a thread outside it, with that
    /// thread working too, name the pool with
    /// [`parallel_in`](Self::parallel_in). Of the two, the one called last
    /// counts.
    ///
    /// # Examples
    ///
    /// ```
    /// # let grey = vec![128u8; 64 * 64];
    /// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    /// #     .encode(&pnj2k::ImageRef::new(&grey, 64, 64, 64, 1))?;
    /// use pnj2k::rayon::prelude::*;
    ///
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// // Textures decoded at once on rayon's global pool, each spread over
    /// // the same pool.
    /// let req = pnj2k::DecodeRequest::new().parallel();
    /// let widths: Vec<u32> = [&bytes, &bytes]
    ///     .par_iter()
    ///     .map(|bytes| {
    ///         let image = pnj2k::Decoder::new().decode(&cs, bytes, &req)?;
    ///         Ok(image.width())
    ///     })
    ///     .collect::<Result<_, pnj2k::Error>>()?;
    /// assert_eq!(widths, [64, 64]);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[cfg(feature = "parallel")]
    #[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
    #[must_use]
    pub fn parallel(mut self) -> Self {
        self.executor = Some(Exec(&crate::executor::Current));
        self
    }

    /// Converts the image's colours to sRGB, and grey to sRGB's greyscale.
    ///
    /// The greyscale is that of T.800 Table I.10, and the colours are read as
    /// T.800 Annex I has a JP2 reader interpret them and ITU-T T.803 Annex G
    /// tests. It is for [`Decoder::decode`] and [`Decoder::decode_into`]:
    /// [`decode_planes`](Decoder::decode_planes) refuses it, since its planes
    /// are the components.
    ///
    /// It upsamples, as [`upsample`](Self::upsample) does, to T.800
    /// I.5.3.1.1's default image size, at which an image is rendered
    /// "lacking other rendering or expansion directives": the reference
    /// grid divided by M, the greatest common divisor of every component's
    /// subsampling either way (Formulas I-1 and I-2). That is the grid
    /// itself wherever a component is not subsampled, and otherwise the
    /// size a decode gives of components subsampled alike; a
    /// [`region`](Self::region) is in its pixels. Asked to upsample too,
    /// an expansion directive, it upsamples to the grid.
    ///
    /// The colour space is the first colour specification box's (T.800
    /// I.3.3), applied to the channels the palette and the channel
    /// definitions make, the colours in their order and opacity left as it
    /// is:
    ///
    /// - sYCC (enumerated space 18) is converted by the inverse of IEC
    ///   61966-2-1 Amd 1's matrix.
    /// - A restricted ICC profile, a monochrome or three-component
    ///   matrix-based input or display profile (I.3.2), takes the channels
    ///   through its curves, and matrix, to XYZ under D50, whence the
    ///   linear Bradford adaptation to D65 and IEC 61966-2-1's matrix and
    ///   curve give sRGB (J.8.3).
    /// - A JPH file's parameterised colour space (method 5, T.814 D.4.3)
    ///   converts as Rec. ITU-T H.273's code points say, over the whole
    ///   range or video's narrow one: ColourPrimaries 1, 4 to 9, 11, 12 and
    ///   22, their white adapted to D65 by Bradford's method;
    ///   TransferCharacteristics 1, 4 to 8, 11 and 13 to 15, undone to
    ///   linear light, whence sRGB's curve; MatrixCoefficients 0, 1, 4 to
    ///   7, 9 and 12. One channel, the one colour the channel definitions
    ///   name or the image's one channel, is luma alone. sRGB by its code
    ///   points (primaries 1 and transfer 13 over the whole range, of
    ///   matrix 0 or one channel) is left as it is.
    /// - sRGB (16) and greyscale (17) are left as they are, as are the
    ///   channels of a raw codestream or of a JP2 file with no colour
    ///   specification.
    ///
    /// A JPH file may give a colour several channels (T.814 D.6.2), as a
    /// Bayer pattern's two greens. The conversion takes the first of them
    /// by channel number and leaves the others out of the image, so that
    /// none is read as another colour or given as opacity; a decode that
    /// does not convert gives them all, the colours in their order.
    ///
    /// Samples are mapped to the colour space as T.800 I.5.3.3 maps them:
    /// unsigned ones over their range, signed ones (which T.800 discourages)
    /// from the space's zero over their positive half, the rest clipped.
    /// The arithmetic is in `f64` and each pixel is rounded once, to the
    /// depth of the request's format or, without one, to 16 bits where a
    /// channel is deeper than 8 and to 8 otherwise. The decode fails with
    /// [`Error::Unsupported`] for another enumerated space, other H.273
    /// code points (high dynamic range and logarithmic transfers, constant
    /// luminance, and those H.273 leaves unspecified or reserved), an ICC
    /// profile outside the restricted set, or one that also holds a transform by
    /// lookup tables for rendering intent 0 (an A2B0, B2A0, D2B0 or B2D0
    /// tag), which colour management would take in place of its curves and
    /// matrix, a JPH file's of any class among them; [`Error::Invalid`]
    /// for a profile that cannot be read or fewer channels than the space
    /// has colours, and [`Error::InvalidRequest`] where the request names
    /// [`components`](Self::components), which turns the channels off.
    ///
    /// # Examples
    ///
    /// ```
    /// # let grey = vec![128u8; 8 * 8];
    /// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    /// #     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let req = pnj2k::DecodeRequest::new().srgb(true);
    /// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
    /// assert_eq!(image.format(), pnj2k::decode::PixelFormat::Gray8);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn srgb(mut self, srgb: bool) -> Self {
        self.srgb = srgb;
        self
    }

    /// Upsamples components to the image's size at the decoded resolution.
    ///
    /// Each pixel takes the component sample at or before its reference-grid
    /// position, clamped to the component's bounds, or, where the request
    /// [interpolates](Self::interpolate), a blend of the samples about it.
    /// Repeated samples take no account of CRG registration offsets.
    ///
    /// [`region`](Self::region) then uses image-pixel coordinates, and
    /// [`Decoder::decode_planes`] returns every plane at the image's size.
    /// The image's size is its reference grid's, where an
    /// [sRGB](Self::srgb) decode not asked to upsample renders at T.800
    /// I.5.3.1.1's default size, smaller where every component is
    /// subsampled.
    #[must_use]
    pub fn upsample(mut self, upsample: bool) -> Self {
        self.upsample = upsample;
        self
    }

    /// Interpolates between a subsampled component's samples, rather than
    /// repeating them.
    ///
    /// It applies where a decode [upsamples](Self::upsample) or converts to
    /// [sRGB](Self::srgb).
    ///
    /// A component's samples lie on the reference grid at their index
    /// times the subsampling (T.800 B.2). A pixel on a sample takes it,
    /// and a pixel between samples is interpolated linearly from the two
    /// about it along each axis, four in all: integer samples exactly,
    /// rounded once to the nearest and a half upwards. Past a component's
    /// first or last sample, that sample stands.
    ///
    /// A registration offset ([`Codestream::registration`], from CRG)
    /// moves a component's samples by a fraction of their separation. Each
    /// component is placed by its offset against that of the first
    /// component asked for, whose own samples are the pixels and are never
    /// moved; a pixel's place among offset samples is taken to the nearest
    /// 256th of their separation. Centred chroma, a quarter of its
    /// separation on from luma in a 4:2:0 image, then gives each pixel
    /// three parts of its nearer sample and one of its farther.
    ///
    /// A component a JP2 file's palette looks up (T.800 I.5.3.5) holds
    /// indices, not samples to blend: two indices blended name a third
    /// entry, the colour of neither. It is repeated, unless the request
    /// names components, which turns the palette off.
    ///
    /// The picture is the smoother, and its colour lies where the samples
    /// do: repeated, a sample is drawn as a block that reaches right of and
    /// below it. It takes no longer than repeating. A
    /// [`region`](Self::region) then decodes, of each subsampled
    /// component, the samples after its last pixel that its pixels blend.
    /// The reference image ITU-T T.803 Annex G compares a subsampled file
    /// with repeats samples, so a decode held to its limits does not
    /// interpolate.
    ///
    /// # Examples
    ///
    /// ```
    /// // Grey at every pixel, and a second component at every other one.
    /// let (grey, sparse) = ([0u8; 16], [0u8, 100, 0, 100]);
    /// let planes = [
    ///     pnj2k::encode::PlaneRef::new(&grey[..], 4, 4, 4),
    ///     pnj2k::encode::PlaneRef::new(&sparse[..], 2, 2, 2).subsampling(2, 2),
    /// ];
    /// let params = pnj2k::EncodeParams::builder().reversible(true).build()?;
    /// let bytes = pnj2k::Encoder::new(params)
    ///     .encode(&pnj2k::encode::PlanarImage::new(4, 4, &planes))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
    /// let second = |req: &pnj2k::DecodeRequest<'_>| {
    ///     let image = pnj2k::Decoder::new().decode(&cs, &bytes, req)?;
    ///     let row = &image.as_u8().unwrap()[..8];
    ///     Ok::<_, pnj2k::Error>([row[1], row[3], row[5], row[7]])
    /// };
    /// // The first row's second channel: its samples at 0 and 2, repeated.
    /// let req = pnj2k::DecodeRequest::new().upsample(true);
    /// assert_eq!(second(&req)?, [0, 0, 100, 100]);
    /// // Interpolated, the pixel between them lies half way, and the last
    /// // sample stands past itself.
    /// assert_eq!(second(&req.interpolate(true))?, [0, 50, 100, 100]);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn interpolate(mut self, interpolate: bool) -> Self {
        self.interpolate = interpolate;
        self
    }

    /// Whether the decode upsamples its components to the image's size.
    fn upsamples(&self) -> bool {
        self.upsample || self.srgb
    }

    /// The threads the decode spreads over.
    fn threads(&self) -> usize {
        self.executor.map_or(1, |e| e.0.threads().max(1))
    }

    /// The groups that share a cache which those threads fall into.
    fn groups(&self) -> usize {
        self.executor.map_or(1, |e| e.0.groups().max(1))
    }

    fn cancelled(&self) -> Result<(), Error> {
        if self.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Decodes codestreams one at a time and reuses working buffers between
/// calls.
///
/// Buffers are released if retaining them would exceed the next decode's
/// limits.
///
/// Repeated successful decodes into a caller's buffer allocate nothing if
/// the parsed codestream, data and request are unchanged, lines go directly
/// into pixels, no tile-component is too deep for the line-based paths
/// (one that is, is decoded whole), and there are no more than two
/// warnings: from the second decode on, or for an image of more than five
/// tiles from the sixth at the latest. A decoder keeps the layouts of five
/// tiles, its tile's and four beside it, and the tiles of a larger image
/// take turns in their storage, which grows to the largest tile's over
/// those decodes. See [`decode_into`](Self::decode_into). A decode that
/// reports more warnings allocates a list of them, and one over threads
/// that takes an image's tiles at once a list of the output's rows.
///
/// # Examples
///
/// ```
/// // An 8x8 mid-grey texture, encoded as Second Life uploads it.
/// let grey = vec![128u8; 8 * 8];
/// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
///
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
/// let mut decoder = pnj2k::Decoder::new();
/// let image = decoder.decode(&cs, &bytes, &pnj2k::DecodeRequest::new())?;
/// assert_eq!(image.format(), pnj2k::decode::PixelFormat::Gray8);
/// assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub struct Decoder {
    /// The instruction set the kernels use, found once.
    level: Level,
    t1: tier1::Decoder,
    tile: Tile,
    /// Layouts of other tiles kept beside `tile`, the latest first
    /// ([`Decoder::lay_kept`]).
    layouts: Vec<Tile>,
    t2: tier2::Scratch,
    keep: Vec<Option<u8>>,
    styles: Vec<u8>,
    /// Whether the decode needs each component of the tile ([`needs`]).
    needed: Vec<bool>,
    /// How each component of the tile is synthesised: [`Path::Deep`] for
    /// one the line-based paths take nothing of, decoded whole or not
    /// needed at all. Each that goes line by line is needed and of another.
    paths: Vec<Path>,
    /// Each component's samples of the tile that a decode gives.
    windows: Vec<Rect>,
    gather: Vec<Contribution>,
    /// What a tile decoded line by line is decoded with: the first band of
    /// its rows, or all of them.
    first: BandState,
    /// The bytes the decode under way has counted against the limit
    /// before any tile is decoded whole.
    counted: u64,
    /// Code-blocks decoded ahead of the transform, where a decode spreads
    /// over threads.
    ahead: Ahead,
    /// A decoder for each job of a decode that takes whole tiles at once,
    /// the tiles such a decode takes, and the samples this decoder decodes
    /// a tile into where it is one of those: pixels, or planes.
    beside: Vec<Mutex<Decoder>>,
    claims: Vec<u32>,
    staged: Vec<u8>,
    staged_planes: Vec<Plane>,
    /// Set where the decoder decodes whole tiles beside others: the most
    /// bytes its tile's layout may take, its share of the limit, and how
    /// many decoders there are.
    share: Option<(u64, u64)>,
    /// What the second band of a tile's rows has of its own, where a
    /// tile is decoded in two.
    lower: Lower,
    cache: Option<CachedDecode>,
    estimate: Estimate,
    /// Whether the last budget refused its decode on the decode's own
    /// working memory, which no buffer let go would bring under the
    /// limit: such a decode is not tried again without them
    /// ([`retry_without_cache`](Self::retry_without_cache)).
    over_alone: bool,
    /// What the decode under way has spent in each stage, summed over its
    /// threads, and what the last one spent ([`Decoder::timings`]).
    #[cfg(feature = "timing")]
    timing: std::sync::Arc<timing::Sums>,
    #[cfg(feature = "timing")]
    timings: timing::Timings,
}

/// What a band of a tile's rows is decoded line by line with, the decoder's
/// first for a tile decoded in one band and the second's too for one
/// decoded in two ([`Lower`]).
#[derive(Default)]
struct BandState {
    /// A chain for each component and sample type, each behind a lock: a
    /// decode over threads has a job of its own synthesise a component,
    /// and the output thread take the chain up where that job is not
    /// there.
    chains16: Vec<Mutex<Chain<i16>>>,
    chains32: Vec<Mutex<Chain<i32>>>,
    chains_f: Vec<Mutex<Chain<f32>>>,
    /// The pipe each component's lines come through, or [`NO_PIPE`], and
    /// each pipe's component.
    slots: Vec<u32>,
    piped: Vec<u32>,
    /// The pipes of a decode over threads, for each sample type, and the
    /// output thread's end of each.
    pipes16: Vec<Pipe<i16>>,
    pipes32: Vec<Pipe<i32>>,
    pipes_f: Vec<Pipe<f32>>,
    taps16: Vec<Tap<i16>>,
    taps32: Vec<Tap<i32>>,
    taps_f: Vec<Tap<f32>>,
    /// Each component's line handed out, of each sample type, and the
    /// bytes of each channel of a line of pixels.
    lines16: Vec<Vec<i16>>,
    lines32: Vec<Vec<i32>>,
    lines_f: Vec<Vec<f32>>,
    bytes: Vec<Vec<u8>>,
}

impl BandState {
    /// Storage kept from earlier decodes. Each chain's lock counts as
    /// `state_bytes` counts it, whether or not a decode has taken it yet.
    fn held_bytes(&mut self) -> u64 {
        use limits::held;
        fn lines<T>(v: &Vec<Vec<T>>) -> u64 {
            held(v) + v.iter().map(held).sum::<u64>()
        }
        // The band's owner holds the chains, and reads each without taking
        // its lock.
        fn chains<T: Lane>(v: &mut Vec<Mutex<Chain<T>>>) -> u64 {
            held(v)
                + v.iter_mut()
                    .map(|c| own(c).held_bytes() + ahead::LOCK_BYTES)
                    .sum::<u64>()
        }
        fn pipes<T: Lane>(pipes: &Vec<Pipe<T>>, taps: &Vec<Tap<T>>) -> u64 {
            let each = pipes.iter().zip(taps).map(|(p, t)| p.held_bytes(t));
            held(pipes) + held(taps) + each.sum::<u64>()
        }
        chains(&mut self.chains16)
            + chains(&mut self.chains32)
            + chains(&mut self.chains_f)
            + held(&self.slots)
            + held(&self.piped)
            + pipes(&self.pipes16, &self.taps16)
            + pipes(&self.pipes32, &self.taps32)
            + pipes(&self.pipes_f, &self.taps_f)
            + lines(&self.lines16)
            + lines(&self.lines32)
            + lines(&self.lines_f)
            + lines(&self.bytes)
    }

    /// Makes ready for a tile of `n` components: a chain and a line of
    /// each sample type for each, no component's lines coming through a
    /// pipe until one is laid for it, and a line of bytes for each channel.
    fn ready(&mut self, n: usize) -> Result<(), Error> {
        grow(&mut self.chains16, n, Mutex::default)?;
        grow(&mut self.chains32, n, Mutex::default)?;
        grow(&mut self.chains_f, n, Mutex::default)?;
        clear_for(&mut self.slots, n)?;
        self.slots.resize(n, NO_PIPE);
        self.piped.clear();
        grow(&mut self.lines16, n, Vec::new)?;
        grow(&mut self.lines32, n, Vec::new)?;
        grow(&mut self.lines_f, n, Vec::new)?;
        grow(&mut self.bytes, MAX_CHANNELS, Vec::new)
    }

    /// Lays component `c`'s chain of `path` out for `s`, giving the samples
    /// it hands out.
    fn lay(&mut self, c: usize, path: Path, s: &Setup<'_>) -> Result<Rect, Error> {
        match path {
            Path::Rev16 => lay_chain(&mut self.chains16[c], s, &pipeline::REV_I16, false),
            Path::Irr16 => lay_chain(&mut self.chains16[c], s, &pipeline::IRR_I16, true),
            Path::Rev32 => lay_chain(&mut self.chains32[c], s, &pipeline::REV_I32, false),
            Path::Irr32 => lay_chain(&mut self.chains_f[c], s, &pipeline::IRR_F32, false),
            Path::Deep => unreachable!("deep tile-components are decoded whole"),
        }
    }

    /// Gives the strips of component `c`'s chain of `path` feeds in
    /// `ahead`, from feed `first` of its sample type on ([`Chain::feed`]).
    fn feed(&mut self, c: usize, path: Path, ahead: &mut Ahead, first: u32) -> Result<(), Error> {
        match path {
            Path::Rev16 => own(&mut self.chains16[c]).feed(ahead, &pipeline::REV_I16, first),
            Path::Irr16 => own(&mut self.chains16[c]).feed(ahead, &pipeline::IRR_I16, first),
            Path::Rev32 => own(&mut self.chains32[c]).feed(ahead, &pipeline::REV_I32, first),
            Path::Irr32 => own(&mut self.chains_f[c]).feed(ahead, &pipeline::IRR_F32, first),
            Path::Deep => unreachable!("deep tile-components are decoded whole"),
        }
    }

    /// Lays `count` pipes for the jobs that synthesise a component each:
    /// for the first of `comps`, in order, with lines to give, each of
    /// `paths` handing out `windows`.
    fn lay_pipes(
        &mut self,
        count: usize,
        comps: impl Iterator<Item = usize>,
        paths: &[Path],
        windows: &[Rect],
    ) -> Result<(), Error> {
        clear_for(&mut self.piped, count)?;
        grow(&mut self.pipes16, count, Pipe::default)?;
        grow(&mut self.pipes32, count, Pipe::default)?;
        grow(&mut self.pipes_f, count, Pipe::default)?;
        grow(&mut self.taps16, count, Tap::default)?;
        grow(&mut self.taps32, count, Tap::default)?;
        grow(&mut self.taps_f, count, Tap::default)?;
        for c in comps {
            let h = self.piped.len();
            if h == count {
                break;
            }
            let window = windows[c];
            if window.is_empty() {
                continue;
            }
            let lines = window.y0..window.y1;
            let width = window.width() as usize;
            match paths[c] {
                Path::Rev16 | Path::Irr16 => self.pipes16[h].lay(&mut self.taps16[h], lines, width),
                Path::Rev32 => self.pipes32[h].lay(&mut self.taps32[h], lines, width),
                Path::Irr32 => self.pipes_f[h].lay(&mut self.taps_f[h], lines, width),
                Path::Deep => unreachable!("deep tile-components are decoded whole"),
            }?;
            self.slots[c] = h as u32;
            self.piped.push(c as u32);
        }
        Ok(())
    }

    /// The band as the jobs of a tile's decode take it: what the output's
    /// job pulls the band's lines through, each component of `paths`
    /// handing out `windows`, and what each job that synthesises a
    /// component reads.
    fn split<'d>(
        &'d mut self,
        level: Level,
        paths: &'d [Path],
        windows: &'d [Rect],
    ) -> (Parts<'d>, Helpers<'d>) {
        let helpers = Helpers {
            chains16: &self.chains16,
            chains32: &self.chains32,
            chains_f: &self.chains_f,
            pipes16: &self.pipes16,
            pipes32: &self.pipes32,
            pipes_f: &self.pipes_f,
            piped: &self.piped,
        };
        let parts = Parts {
            level,
            chains16: helpers.chains16,
            chains32: helpers.chains32,
            chains_f: helpers.chains_f,
            slots: &self.slots,
            pipes16: helpers.pipes16,
            pipes32: helpers.pipes32,
            pipes_f: helpers.pipes_f,
            taps16: &mut self.taps16,
            taps32: &mut self.taps32,
            taps_f: &mut self.taps_f,
            lines16: &mut self.lines16,
            lines32: &mut self.lines32,
            lines_f: &mut self.lines_f,
            bytes: &mut self.bytes,
            paths,
            windows,
        };
        (parts, helpers)
    }
}

/// What the jobs that synthesise a band's components read: its chains,
/// its pipes and each pipe's component.
#[derive(Clone, Copy)]
struct Helpers<'d> {
    chains16: &'d [Mutex<Chain<i16>>],
    chains32: &'d [Mutex<Chain<i32>>],
    chains_f: &'d [Mutex<Chain<f32>>],
    pipes16: &'d [Pipe<i16>],
    pipes32: &'d [Pipe<i32>],
    pipes_f: &'d [Pipe<f32>],
    piped: &'d [u32],
}

impl Helpers<'_> {
    /// Synthesises into pipe `h` the component of `paths` it was laid for,
    /// where it was laid for one.
    fn help(&self, h: usize, paths: &[Path], crew: &mut Crew<'_>) {
        let Some(&c) = self.piped.get(h) else {
            return;
        };
        let c = c as usize;
        match paths[c] {
            Path::Rev16 => self.pipes16[h].help(&self.chains16[c], &pipeline::REV_I16, crew),
            Path::Irr16 => self.pipes16[h].help(&self.chains16[c], &pipeline::IRR_I16, crew),
            Path::Rev32 => self.pipes32[h].help(&self.chains32[c], &pipeline::REV_I32, crew),
            Path::Irr32 => self.pipes_f[h].help(&self.chains_f[c], &pipeline::IRR_F32, crew),
            Path::Deep => {}
        }
    }

    /// The pipes laid, opened as the band's output thread starts and ended
    /// when it is dropped ([`Closing`]): their helpers wait for room only
    /// in between.
    fn closing(&self) -> Closing<'_> {
        let laid = self.piped.len();
        let closing = Closing {
            pipes16: &self.pipes16[..laid],
            pipes32: &self.pipes32[..laid],
            pipes_f: &self.pipes_f[..laid],
        };
        closing.pipes16.iter().for_each(Pipe::open);
        closing.pipes32.iter().for_each(Pipe::open);
        closing.pipes_f.iter().for_each(Pipe::open);
        closing
    }
}

/// What the second band of a tile's rows has of its own where the tile is
/// decoded in two, as the decoder has for the first, and the samples each
/// band's chains hand out.
#[derive(Default)]
struct Lower {
    band: BandState,
    /// The samples each component's chain hands out: the second band's,
    /// and the first band's above them.
    windows: Vec<Rect>,
    above: Vec<Rect>,
}

/// Sizing inputs for a decode that can reuse the previous memory budget:
/// all that decides the buffers it allocates, beside the codestream.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CachedRequest {
    reduce: u8,
    components: Option<(Bound<u16>, Bound<u16>)>,
    format: Option<PixelFormat>,
    layers: Option<u16>,
    float_planes: bool,
    fixed_point: bool,
    region: Option<(u32, u32, u32, u32)>,
    threads: usize,
    /// The groups the executor's threads fall into, which decide beside
    /// them whether a decode may split a tile's rows into two bands
    /// ([`may_band`]), and how many of its jobs work for each.
    groups: usize,
    /// The rows of code-blocks a tile needs to be split into two bands
    /// ([`band_rows`]), which a test may change.
    rows: u32,
    srgb: bool,
    upsample: bool,
    interpolate: bool,
    pixels: bool,
}

impl CachedRequest {
    fn new(req: &DecodeRequest<'_>, pixels: bool) -> Self {
        Self {
            reduce: req.reduce,
            components: req.components,
            format: req.format,
            layers: req.layers,
            float_planes: req.float_planes,
            fixed_point: !req.floating,
            region: req.region,
            threads: req.threads(),
            groups: req.groups(),
            rows: band_rows(),
            srgb: req.srgb,
            upsample: req.upsample,
            interpolate: req.interpolate,
            pixels,
        }
    }
}

struct CachedDecode {
    stream: Option<u64>,
    request: CachedRequest,
    /// Older buffers charged beside this request's working-memory estimate.
    extra: u64,
}

/// The working memory a decode counted beside its output ([`line_bytes`]),
/// kept for the next decode of the same headers with the same request: of
/// the same data, of a longer prefix of it, or of other data whose main
/// header is the same to the byte. The headers are told the same by their
/// bytes, never by a digest of them: data is untrusted, and data made to
/// match a digest would have a decode count another's working memory
/// against the limit.
///
/// Beside it, the estimates of the last few [`EstimateShape`]s of codestream: a
/// viewer streams textures whose main headers differ in their
/// quantisation, which the estimate reads only as it chooses each
/// component's samples, or whose tile-part headers give the tile
/// parameters of its own, and a shape is all that the estimate reads, each
/// value compared as it is.
struct Estimate {
    /// The data's first bytes, as many as [`Codestream::estimate_end`]
    /// gives, that the estimate was made for. It keeps its storage across
    /// decodes, so that taking another's bytes allocates nothing once it
    /// has grown, and counts as storage kept from earlier decodes.
    header: Vec<u8>,
    /// What else the estimate was made for, and the estimate; `None` where
    /// there is none to take, as after a decode that failed.
    made: Option<(EstimateKey, u64)>,
    /// The estimates of the last shapes, each in a slot of its own.
    shapes: [Option<(EstimateShape, u64)>; SHAPES],
    /// The slots of `shapes`, the latest kept or taken first: an estimate
    /// is kept in the least recent's, and none is moved.
    recent: [u8; SHAPES],
}

/// The shapes of codestream whose estimates a decoder keeps.
const SHAPES: usize = 8;

impl Default for Estimate {
    fn default() -> Self {
        Self {
            header: Vec::new(),
            made: None,
            shapes: Default::default(),
            recent: std::array::from_fn(|i| i as u8),
        }
    }
}

impl Estimate {
    /// The slot of the estimate kept for `shape`, and the estimate.
    fn shaped(&self, shape: &EstimateShape) -> Option<(usize, u64)> {
        self.shapes.iter().enumerate().find_map(|(i, e)| match e {
            Some((s, bytes)) if s == shape => Some((i, *bytes)),
            _ => None,
        })
    }

    /// Keeps `bytes` as `shape`'s estimate, the latest: in slot `at`, where
    /// it was taken from that slot and is there still, else in the least
    /// recent's. Between a decode taking it and keeping it nothing changes
    /// the slots but letting the decoder's storage go, which empties them
    /// all: a slot that holds a shape still holds that one.
    fn keep_shape(&mut self, shape: &EstimateShape, bytes: u64, at: Option<usize>) {
        let slot = match at {
            Some(i) if self.shapes[i].is_some() => {
                debug_assert!(
                    self.shapes[i].as_ref().is_some_and(|(s, _)| s == shape),
                    "the slot an estimate was taken from holds another shape"
                );
                i
            }
            _ => {
                let i = usize::from(self.recent[SHAPES - 1]);
                self.shapes[i] = Some((*shape, bytes));
                i
            }
        };
        let k = self
            .recent
            .iter()
            .position(|&r| usize::from(r) == slot)
            .unwrap_or(SHAPES - 1);
        self.recent[..=k].rotate_right(1);
        self.recent[0] = slot as u8;
    }
}

/// All that [`line_bytes`] reads of a codestream of one tile, which has a
/// tile-part, of at most [`MAX_CHANNELS`] components, beside the request's
/// [`EstimateKey`]: each component, its coding style, its
/// region-of-interest shift and the samples it is synthesised in, which
/// are all its quantisation is read for ([`path_of`]), under the tile's
/// parameters, the main header's or its own; whether the colour transform
/// is on; and the image and its tile. Compared field by field in the order
/// they are declared: how many components there are and the image and its
/// tile first, in which the kinds of texture a viewer streams differ, and
/// which take a few words, and each component's coding style last, which
/// they share and which takes some tens of bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EstimateShape {
    count: usize,
    grid: [u32; 10],
    mct: bool,
    key: EstimateKey,
    comps: [Option<(Component, CodingStyle, u8, Path)>; MAX_CHANNELS],
}

impl EstimateShape {
    /// `cs`'s shape for a decode of `req` whose key is `key`, where it has
    /// one: a tile alone, with a tile-part.
    fn of(cs: &Codestream, req: &DecodeRequest<'_>, key: EstimateKey) -> Option<Self> {
        let siz = &cs.siz;
        let n = siz.components.len();
        let p = cs.tile_params(0);
        if siz.tiles() != 1 || !has_parts(cs, 0) || n > MAX_CHANNELS || p.comps.len() != n {
            return None;
        }
        let mut comps = [None; MAX_CHANNELS];
        let small = small_image(siz, req.reduce);
        for (c, slot) in comps.iter_mut().enumerate().take(n) {
            let (cp, comp) = (&p.comps[c], siz.components[c]);
            let path = path_of(cp, comp.precision, alpha_at(n, c), req, small);
            *slot = Some((comp, cp.style, cp.roi_shift, path));
        }
        let grid = [
            siz.x0,
            siz.y0,
            siz.x1,
            siz.y1,
            siz.tx0,
            siz.ty0,
            siz.tw,
            siz.th,
            siz.tiles_x,
            siz.tiles_y,
        ];
        Some(Self {
            count: n,
            grid,
            mct: p.mct,
            key,
            comps,
        })
    }
}

/// An estimate a decode worked out or took, and what a decoder keeps it
/// for once the decode has passed its budget: how many of the data's first
/// bytes, and the rest of its key.
struct Made {
    key: EstimateKey,
    /// The data's first bytes that give the estimate, where they do.
    end: Option<usize>,
    bytes: u64,
    /// Whether the decode took it from those the decoder kept, which then
    /// keeps it still unless the budget let the decoder's storage go.
    taken: bool,
    /// The codestream's shape, where it has one, and the slot the decode
    /// took its estimate from ([`Estimate::shaped`]), where it took one.
    shape: Option<EstimateShape>,
    slot: Option<usize>,
}

/// The longest main header, a JP2 file's boxes before it included, whose
/// estimate a decoder keeps. A texture's is a few hundred bytes. One of
/// many more holds packet headers or an ICC profile, which a decoder would
/// copy, keep and compare at every decode to save a few microseconds of a
/// decode that takes far longer.
const ESTIMATE_HEADER_BYTES: usize = 4096;

/// What a decode's working-memory estimate reads beside the data's first
/// bytes: the mode and limits the codestream was parsed with, and all that
/// [`line_bytes`] reads of the request.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EstimateKey {
    mode: Mode,
    limits: Limits,
    /// The request's sizing inputs and whether the decode writes pixels.
    request: CachedRequest,
}

impl EstimateKey {
    fn new(cs: &Codestream, req: &DecodeRequest<'_>, pixels: bool) -> Self {
        Self {
            mode: cs.mode,
            limits: cs.limits,
            request: CachedRequest::new(req, pixels),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The working-memory estimates the decoders on this thread have
    /// worked out rather than kept, for tests of when they keep one.
    pub(crate) static ESTIMATES_MADE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The layouts a decoder keeps beside its tile's ([`Decoder::lay_kept`]).
const KEPT_LAYOUTS: usize = 4;

/// The most bytes a layout kept beside a decoder's tile's takes
/// ([`Tile::layout_bytes`]): those of textures up to 512 by 512.
const KEPT_LAYOUT_BYTES: u64 = 64 << 10;

impl Default for Decoder {
    fn default() -> Self {
        let level = Level::new();
        Self {
            level,
            t1: tier1::Decoder::new(level),
            tile: Tile::default(),
            t2: tier2::Scratch::default(),
            keep: Vec::new(),
            styles: Vec::new(),
            needed: Vec::new(),
            paths: Vec::new(),
            windows: Vec::new(),
            gather: Vec::new(),
            first: BandState::default(),
            counted: 0,
            ahead: Ahead::default(),
            beside: Vec::new(),
            claims: Vec::new(),
            staged: Vec::new(),
            staged_planes: Vec::new(),
            share: None,
            lower: Lower::default(),
            cache: None,
            estimate: Estimate::default(),
            layouts: Vec::new(),
            over_alone: false,
            #[cfg(feature = "timing")]
            timing: std::sync::Arc::default(),
            #[cfg(feature = "timing")]
            timings: timing::Timings::default(),
        }
    }
}

/// The instruction set alone: the working memory is megabytes of samples.
impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder")
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

/// How a tile-component is synthesised.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Path {
    /// The 5/3 in 16-bit integers.
    Rev16,
    /// The 9/7 in 16-bit fixed point.
    Irr16,
    /// The 5/3 in `i32`.
    Rev32,
    /// The 9/7 in `f32`.
    Irr32,
    /// The whole tile-component at once, in `i32`, `i64`, `f32` or `f64`:
    /// one too deep for the line-based paths, or one the colour transform
    /// joins to such a component. In [`Decoder::paths`] it also marks a
    /// component a decode does not need, which takes no line-based path.
    Deep,
}

impl Path {
    /// The sample type a line-based path synthesises in, as a decode
    /// ahead counts them ([`Lane::LANE`]): 0 for `i16`, 1 for `i32` and 2
    /// for `f32`; `None` for a tile-component decoded whole.
    fn lane(self) -> Option<usize> {
        match self {
            Path::Rev16 | Path::Irr16 => Some(0),
            Path::Rev32 => Some(1),
            Path::Irr32 => Some(2),
            Path::Deep => None,
        }
    }

    /// The sample types, as [`lane`](Self::lane) numbers them, that a
    /// decode's budget counts a tile-component in whose headers give it
    /// this path: its own, and for 16-bit fixed point floating point's
    /// too, which its packets may send it to once they are read
    /// ([`Decoder::float_where_fine`]). None for one decoded whole, which
    /// counts its samples as they come.
    fn counted_lanes(self) -> &'static [usize] {
        match self {
            Path::Rev16 => &[0],
            Path::Irr16 => &[0, 2],
            Path::Rev32 => &[1],
            Path::Irr32 => &[2],
            Path::Deep => &[],
        }
    }
}

/// Where a decode's lines go.
enum Target<'t> {
    /// Into one plane per component asked for.
    Planes(&'t mut [Plane]),
    /// Into interleaved 8-bit pixels, one channel per component asked for:
    /// every one unsigned, of 8 bits and the image's size.
    Pixels {
        out: &'t mut [u8],
        stride: usize,
        height: u32,
        /// The image's origin at the resolution decoded.
        x0: u32,
        y0: u32,
        flip: bool,
        /// The rows of the whole image before `out`: none, but for a band
        /// of rows, which has the bytes of its own rows. Their bytes may be
        /// more than a `usize` counts, where `out` is all that is held of
        /// the image.
        skip: usize,
        /// Where the rows go as they are written, in a decode that hands
        /// them out a band at a time ([`crate::rows`]): `out` then holds a
        /// band of rows, from the row `skip` says.
        rows: RowTap<'t>,
        /// Whether the pixels are RGBA of one to three channels: grey put
        /// into red, green and blue, and alpha 255 where the channels
        /// have none ([`widens`]).
        rgba: bool,
    },
    /// Into interleaved 16-bit pixels, one channel per component asked
    /// for: every one of up to 16 bits and the image's size ([`Wide`]).
    Wide(Wide<'t>),
}

impl<'t> Target<'t> {
    /// Where the rows go as they are written, in a decode that hands them
    /// out ([`crate::rows`]).
    fn tap(&self) -> RowTap<'t> {
        match self {
            Target::Pixels { rows, .. } => *rows,
            _ => RowTap::NONE,
        }
    }

    /// Whether the target's pixels are RGBA of fewer channels.
    fn rgba(&self) -> bool {
        matches!(self, Target::Pixels { rgba: true, .. })
    }
}

/// Whether a decode of the components `comps` asks for RGBA pixels of
/// one to three of them, which [`Target::Pixels`] then widens.
pub(super) fn widens(req: &DecodeRequest<'_>, comps: &Range<u16>) -> bool {
    req.format == Some(PixelFormat::Rgba8) && comps.len() < 4
}

/// Puts sample `v` of channel `k` of `n` into the pixel `px`: as it is, or
/// where `rgba`, into the places of an RGBA pixel it fills
/// ([`kernels::rgba_of`]), with alpha 255 beside the first channel where
/// there is no alpha.
#[inline]
fn put_channel(px: &mut [u8], k: usize, n: usize, v: u8, rgba: bool) {
    if !rgba {
        px[k] = v;
        return;
    }
    match (n, k) {
        (1, _) => px[..4].copy_from_slice(&[v, v, v, 255]),
        (2, 0) => px[..3].fill(v),
        (2, _) => px[3] = v,
        (_, 0) => {
            px[0] = v;
            px[3] = 255;
        }
        (_, k) => px[k] = v,
    }
}

/// Packs rows of 16-bit samples along `path` into `dst`, as
/// [`vector::pack_fix`] packs those of the 9/7 in fixed point and
/// [`vector::pack_i16`] those of the 5/3, through the colour transform
/// where `mct`, and into RGBA pixels where `rgba`.
#[inline(always)]
fn pack_lines16(
    level: Level,
    path: Path,
    (mct, rgba): (bool, bool),
    dst: &mut [u8],
    rows: &[&[i16]],
    width: usize,
) {
    let _pack = timing::scope(Stage::Pack);
    match (path, mct, rgba) {
        (Path::Irr16, true, false) => vector::ict_pack_fix(level, dst, rows, width),
        (Path::Irr16, false, false) => vector::pack_fix(level, dst, rows, width),
        (_, true, false) => vector::rct_pack_i16(level, dst, rows, width),
        (_, false, false) => vector::pack_i16(level, dst, rows, width),
        (Path::Irr16, mct, true) => vector::pack_fix_rgba(level, mct, dst, rows, width),
        (_, mct, true) => vector::pack_i16_rgba(level, mct, dst, rows, width),
    }
}

/// Packs rows of floating-point samples into `dst`, as
/// [`vector::pack_f32`] does, through the colour transform where `mct`,
/// and into RGBA pixels where `rgba`.
#[inline(always)]
fn pack_lines_f32(
    level: Level,
    (mct, rgba): (bool, bool),
    dst: &mut [u8],
    rows: &[&[f32]],
    width: usize,
) {
    let _pack = timing::scope(Stage::Pack);
    match (mct, rgba) {
        (true, false) => vector::ict_pack_f32(level, dst, rows, width),
        (false, false) => vector::pack_f32(level, dst, rows, width),
        (mct, true) => vector::pack_f32_rgba(level, mct, dst, rows, width),
    }
}

/// Interleaved 16-bit pixels that a decode's lines go into, each channel's
/// samples as its plane would hold them ([`Parts::plane_ints`]) and then
/// as [`output::interleave`] makes them of the plane ([`Scale16`]).
struct Wide<'t> {
    out: &'t mut [u16],
    stride: usize,
    height: u32,
    /// The image's origin at the resolution decoded.
    x0: u32,
    y0: u32,
    flip: bool,
    /// Each channel's component: its precision and whether it is signed,
    /// and how its samples become the pixels'.
    kinds: [(u8, bool, Scale16); MAX_CHANNELS],
    channels: usize,
    /// A line of a channel's samples as its plane would hold them, and as
    /// the pixels' samples.
    line: Vec<i32>,
    words: Vec<u16>,
}

impl Wide<'_> {
    /// Row `y`'s samples, of `rect` within the image.
    fn row(&mut self, rect: Rect, y: u32) -> &mut [u16] {
        let row = output::flip_row((y - self.y0) as usize, self.height as usize, self.flip);
        let start = row * self.stride + (rect.x0 - self.x0) as usize * self.channels;
        &mut self.out[start..start + rect.width() as usize * self.channels]
    }

    /// The DC level shift and the range of channel `k`'s component, as
    /// [`level`] gives them of its plane.
    fn level(&self, k: usize) -> (i64, i64, i64) {
        let (precision, signed, _) = self.kinds[k];
        let p = u32::from(precision);
        if signed {
            (0, -(1i64 << (p - 1)), (1i64 << (p - 1)) - 1)
        } else {
            (1i64 << (p - 1), 0, (1i64 << p) - 1)
        }
    }
}

/// A tile-component's samples while it is decoded whole.
enum Work {
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
}

/// Converts a Tier-1 coefficient (magnitude at twice its value, and sign)
/// to a sample of the transform's type.
trait FromCoefficient: Coef {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self;
}

impl FromCoefficient for i32 {
    fn from_coefficient(mag: u64, neg: bool, _: f64) -> Self {
        let v = (mag >> 1).min(i32::MAX as u64) as i32;
        if neg { -v } else { v }
    }
}

impl FromCoefficient for i64 {
    fn from_coefficient(mag: u64, neg: bool, _: f64) -> Self {
        let v = (mag >> 1) as i64;
        if neg { -v } else { v }
    }
}

impl FromCoefficient for f32 {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self {
        kernels::dequantise_f32(mag, neg, half_step as f32)
    }
}

impl FromCoefficient for f64 {
    fn from_coefficient(mag: u64, neg: bool, half_step: f64) -> Self {
        let v = mag as f64 * half_step;
        if neg { -v } else { v }
    }
}

/// How many reference grid points at full resolution apart the pixels of a
/// decode that upsamples lie.
///
/// A decode that converts to sRGB renders the image at its default size
/// ([`default_pitch`]). One also asked to
/// [upsample](DecodeRequest::upsample), an expansion directive, takes the
/// grid itself, as an upsampling alone does.
fn pitch(siz: &Siz, req: &DecodeRequest<'_>) -> u8 {
    if !req.srgb || req.upsample {
        return 1;
    }
    default_pitch(siz)
}

/// How many reference grid points apart the pixels of an image at its
/// default size lie, at which T.800 I.5.3.1.1 renders it "lacking other
/// rendering or expansion directives": the grid divided by M, the greatest
/// common divisor of every component's subsampling either way (Formulas
/// I-1 and I-2), which is 1 wherever a component is not subsampled. That is
/// the size a decode that neither converts nor upsamples gives of
/// components subsampled alike.
pub(crate) fn default_pitch(siz: &Siz) -> u8 {
    fn gcd(a: u8, b: u8) -> u8 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let m = siz
        .components
        .iter()
        .fold(0, |m, c| gcd(gcd(m, c.dx), c.dy));
    m.max(1)
}

fn ceil_div(v: u32, d: u64) -> u32 {
    // Most components are not subsampled, so that `d` is 2 to the levels
    // discarded: a shift, where a division takes tens of cycles.
    if d.is_power_of_two() {
        ((u64::from(v) + d - 1) >> d.trailing_zeros()) as u32
    } else {
        u64::from(v).div_ceil(d) as u32
    }
}

/// The area a request decodes on the reference grid: the image's, or
/// that of its region's samples of component `first` at the resolution
/// decoded. `reduce` is at most 32.
fn decode_area(siz: &Siz, req: &DecodeRequest<'_>, first: usize) -> Result<Rect, Error> {
    let image = Rect {
        x0: siz.x0,
        y0: siz.y0,
        x1: siz.x1,
        y1: siz.y1,
    };
    let Some((x, y, width, height)) = req.region else {
        return Ok(image);
    };
    if width == 0 || height == 0 {
        return Err(Error::InvalidRequest("the region is empty"));
    }
    // The component's sample at position u, decoded at the reduction,
    // stands for the grid's positions from u * e.
    let axis = |lo: u32, hi: u32, at: u32, len: u32, sub: u8| -> Option<(u32, u32)> {
        let e = u64::from(sub) << req.reduce;
        let first = u64::from(lo).div_ceil(e) + u64::from(at);
        let end = u64::from(hi).div_ceil(e);
        if first >= end {
            return None;
        }
        let last = (first + u64::from(len)).min(end);
        Some(((first * e) as u32, (last * e).min(u64::from(hi)) as u32))
    };
    let comp = siz.components[first];
    // Upsampled, the region is in the image's pixels, `pitch` grid points
    // apart.
    let (dx, dy) = if req.upsamples() {
        let m = pitch(siz, req);
        (m, m)
    } else {
        (comp.dx, comp.dy)
    };
    match (
        axis(image.x0, image.x1, x, width, dx),
        axis(image.y0, image.y1, y, height, dy),
    ) {
        (Some((x0, x1)), Some((y0, y1))) => Ok(Rect { x0, y0, x1, y1 }),
        _ => Err(Error::InvalidRequest("the region lies outside the image")),
    }
}

/// The pixels a decode upsampled to the image's size gives, `pitch` grid
/// points apart at full resolution, at the resolution decoded: those of
/// `area`, the area of the image or of its region on the reference grid.
fn pixel_rect(reduce: u8, pitch: u8, area: Rect) -> Rect {
    let e = u64::from(pitch) << reduce;
    Rect {
        x0: ceil_div(area.x0, e),
        y0: ceil_div(area.y0, e),
        x1: ceil_div(area.x1, e),
        y1: ceil_div(area.y1, e),
    }
}

/// Widens reference-grid `area` left and up to include the sample at or
/// before each pixel, for every component in `comps`, and, where pixels
/// are interpolated (`after`), right and down to include the sample after
/// each. At the decoded resolution, a pixel at `u` may need a sample as far
/// back as `u - d + 1` and one as far on as `u + d - 1`, where `d` is the
/// largest subsampling factor, and each `d` further where registration
/// offsets place the samples (`placed`): an offset moves a component's
/// samples by less than its own separation one way, and by less than the
/// first component's the other. A pixel before a component's first sample
/// takes that one, which lies less than `d` pixels past the image's first:
/// the area reaches it. The widened area stops at the image edge. Pixels
/// further apart than the grid's points ([`pitch`]) need samples no
/// further from them on the grid, which the area so reaches too.
fn widen_for_upsampling(
    siz: &Siz,
    comps: &Range<u16>,
    reduce: u8,
    area: Rect,
    after: bool,
    placed: bool,
) -> Rect {
    let (dx, dy) = comps.clone().fold((1u8, 1u8), |(x, y), c| {
        let k = siz.components[usize::from(c)];
        (x.max(k.dx), y.max(k.dy))
    });
    let reach = |d: u8| u32::from(d) * (1 + u32::from(placed));
    let back = |edge: u32, at: u32, d: u8| -> u32 {
        let pixel = ceil_div(at, 1u64 << reduce);
        let from = u64::from(pixel.saturating_sub(reach(d) - 1)) << reduce;
        from.max(u64::from(edge)).min(u64::from(at)) as u32
    };
    // The area ends past its last pixel, and a component's sample at `i`
    // is held where the area passes `i * d` on the grid at the resolution.
    let on = |low: u32, edge: u32, at: u32, d: u8| -> u32 {
        if d == 1 && !placed {
            return at;
        }
        let first = u64::from(low) + (u64::from(d) << reduce);
        let last = u64::from(ceil_div(at, 1u64 << reduce)).saturating_sub(1);
        let past = if after {
            ((last + u64::from(reach(d))) << reduce) + 1
        } else {
            0
        };
        past.max(first).min(u64::from(edge)).max(u64::from(at)) as u32
    };
    Rect {
        x0: back(siz.x0, area.x0, dx),
        y0: back(siz.y0, area.y0, dy),
        x1: on(siz.x0, siz.x1, area.x1, dx),
        y1: on(siz.y0, siz.y1, area.y1, dy),
    }
}

/// How component `c`'s samples lie among the pixels an upsampled decode
/// gives, across and down: as far apart as it is subsampled, in pixels of
/// the decode's [`pitch`], which divides every subsampling, and, where
/// the decode interpolates, offset as its registration (CRG, T.800 A.9.1)
/// is against that of `first`, the first component asked for. The pixels
/// lie where that component's samples do, so its own are never moved.
///
/// A registration offset is a fraction of the component's separation at
/// full resolution; decoded at a reduction, a sample stands for the same
/// place and the pixels are 2^`reduce` grid points apart.
fn lattices(cs: &Codestream, req: &DecodeRequest<'_>, first: u16, c: u16) -> (Lattice, Lattice) {
    let m = pitch(&cs.siz, req);
    let k = cs.siz.components[usize::from(c)];
    let (kx, ky) = (k.dx / m, k.dy / m);
    let (mut x, mut y) = (Lattice::new(kx.into()), Lattice::new(ky.into()));
    let offsets = cs.registration();
    if let (true, Some(&own), Some(&its)) = (
        req.interpolate,
        offsets.get(usize::from(c)),
        offsets.get(usize::from(first)),
    ) {
        let f = cs.siz.components[usize::from(first)];
        let against = |own: u16, d: u8, its: u16, fd: u8| {
            i64::from(own) * i64::from(d) - i64::from(its) * i64::from(fd)
        };
        let scale = 16 + u32::from(req.reduce);
        x = Lattice {
            offset: against(own.0, kx, its.0, f.dx / m),
            scale,
            ..x
        };
        y = Lattice {
            offset: against(own.1, ky, its.1, f.dy / m),
            scale,
            ..y
        };
    }
    (x, y)
}

/// Component `c`'s samples within `area` at the resolution decoded.
fn comp_area(siz: &Siz, c: usize, reduce: u8, area: Rect) -> Rect {
    let comp = siz.components[c];
    let dx = u64::from(comp.dx) << reduce;
    let dy = u64::from(comp.dy) << reduce;
    Rect {
        x0: ceil_div(area.x0, dx),
        y0: ceil_div(area.y0, dy),
        x1: ceil_div(area.x1, dx),
        y1: ceil_div(area.y1, dy),
    }
}

/// Component `c`'s samples of the tile at `rect` on the reference grid that
/// a decode discarding `reduce` levels over `area` gives: the
/// tile-component (T.800 B.2) at the resolution decoded (B.5), within the
/// component's samples of the area. Of a row of tiles' `rect` too, the
/// rows that row gives.
fn tile_window(siz: &Siz, rect: Rect, c: usize, reduce: u8, area: Rect) -> Rect {
    let comp = siz.components[c];
    let tc = component_rect(rect, comp.dx.into(), comp.dy.into());
    rect_at_level(tc, reduce.into()).intersect(comp_area(siz, c, reduce, area))
}

/// Integer planes hold components up to this many bits as `i32`.
const I32_PRECISION: u8 = 31;

/// Components up to this many bits can take the 16-bit line-based paths:
/// the 5/3 where they have at most [`REV16_PLANES`] bit-planes, the 9/7
/// where fixed point is asked for.
const NARROW_PRECISION: u8 = 8;

/// The most bit-planes, any region-of-interest shift included, of a
/// component the 5/3 synthesises in 16-bit samples.
const REV16_PLANES: i32 = 14;

/// The line-based 5/3 works in `i32` for components up to this many bits
/// and the bit-planes [`rev32_planes`] allows. One past either is decoded
/// whole, in 64-bit samples, with the other two where the colour
/// transform joins it to them: [`path_of`] and [`wide_work`]
/// draw the same line, so that a component sent the deep way is given
/// samples wide enough for it.
const REV32_PRECISION: u8 = 26;

/// The most bit-planes, any region-of-interest shift included, of a
/// component the 5/3 synthesises in `i32` through `levels` levels: the
/// most whose samples cannot pass 32 bits at any step of the synthesis,
/// nor of the reversible colour transform after it ([`rev_reach`]),
/// whatever coefficients of that many planes a codestream gives. 29 with
/// no level, 25 at 4 to 8 levels, and 23 from 17 to 32.
///
/// The steps wrap, and one past 32 bits came back from the other end of
/// the range: coefficients of 30 bit-planes, which the limit was, can take
/// a step to 2.5 times 2^30. Saturating each step instead, as the 16-bit
/// 5/3 does, made a lossless decode up to a fifth slower: a whole Part 1
/// file up to 2%, a whole HTJ2K file up to 12% and a codestream's first
/// bytes up to a fifth, the 32-bit 5/3 then having no vector form. Under
/// this limit a component of up to 16 bits
/// with up to six guard bits and no region of interest keeps the path at
/// any number of levels (its HH band has `16 + guard + 1` bit-planes); one
/// with more planes, of a deeper image or of a codestream made to pass
/// it, goes to the 64-bit path, which takes it exactly.
///
/// No code-block gives a magnitude past its sub-band's bit-planes: Part
/// 1's passes code none, and an HT set whose cleanup pass codes one, which
/// T.814 7.6 gives no place, is damaged ([`crate::tier1::ht`]).
fn rev32_planes(levels: u8) -> i32 {
    i32::from(REV32_PLANES[usize::from(levels).min(REV32_PLANES.len() - 1)])
}

/// [`rev32_planes`] by levels, of the 32 a codestream may have.
const REV32_PLANES: [u8; 33] = {
    let mut most = [0; 33];
    let mut levels = 0;
    while levels < most.len() {
        let mut planes = 31;
        while rev_reach(planes, levels as u32) > i32::MAX as u64 {
            planes -= 1;
        }
        most[levels] = planes as u8;
        levels += 1;
    }
    most
};

/// The most any sample of the 5/3's synthesis through `levels` levels, or
/// of the reversible colour transform after it, can reach from
/// coefficients of `planes` bit-planes, which are at most `2^planes - 1`:
/// the outputs of each step and the sums it takes, bounded step by step.
///
/// Of a line whose low-pass samples are at most `l` and high-pass `h`, the
/// update (T.800 Formula F-5) sums at most `2h + 2` and makes an even
/// sample at most `l + h / 2 + 1`; the prediction (F-6) sums two of those
/// and makes an odd sample at most `l + h + 2`, its own high-pass sample
/// being one of the two the even samples beside it took (it is `(l1 + l2)
/// / 2 + 3h1 / 4 - (h0 + h2) / 8` but for three floors). A level takes the
/// rows of the low-pass and HL bands to `a + b + 2`, those of LH and HH to
/// `2b + 2`, and the columns of those to `a + 3b + 6`, for low-pass samples
/// at most `a` and the level's bands' `b`. The colour transform's green
/// sums two chroma and is at most one and a half times a sample, and red
/// and blue at most two and a half.
const fn rev_reach(planes: u32, levels: u32) -> u64 {
    const fn max(a: u64, b: u64) -> u64 {
        if a > b { a } else { b }
    }
    let band = (1u64 << planes) - 1;
    let (mut low, mut most) = (band, band);
    let mut level = 0;
    while level < levels {
        let rows_low = low + band + 2;
        let rows_high = 2 * band + 2;
        // The predictions' sums across the rows, and down the columns
        // theirs and the updates'.
        most = max(most, 2 * low + band + 2);
        most = max(most, 3 * band + 2);
        most = max(most, 2 * rows_low + rows_high + 2);
        most = max(most, 2 * rows_high + 2);
        low = rows_low + rows_high + 2;
        most = max(most, low);
        level += 1;
    }
    max(most, 2 * low + low / 2 + 2)
}

/// The 9/7 works in `f32` for components up to this many bits, and float
/// planes hold them as `f32`; deeper ones take `f64`.
const IRR32_PRECISION: u8 = 16;

/// What [`Error::LimitExceeded`] calls
/// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes). A decode
/// that fails on that limit is tried again without the buffers it kept, so
/// every check of the limit names it by this.
pub(crate) const DECODED_BYTES: &str = "decoded bytes";

/// The most components a decode interleaves.
const MAX_CHANNELS: usize = 4;

/// Whether `result` is a decode's refusal on
/// [`max_decoded_bytes`](crate::Limits::max_decoded_bytes).
fn refused<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::LimitExceeded { what, .. }) if *what == DECODED_BYTES)
}

#[cfg(test)]
thread_local! {
    /// Whether a decode on this thread that the limit refuses over threads
    /// is made again on fewer ([`Decoder::cached`]): not, for tests of what
    /// a decode over threads counts.
    pub(crate) static FEWER_ON_REFUSAL: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether a decode the limit refuses over threads is made again on fewer
/// ([`FEWER_ON_REFUSAL`]): always outside tests.
fn fewer_on_refusal() -> bool {
    #[cfg(test)]
    return FEWER_ON_REFUSAL.get();
    #[cfg(not(test))]
    true
}

/// An executor's threads, fewer of them: those a decode is made on again
/// where the limit refuses it on all of them ([`Decoder::cached`]). Its
/// jobs run as the executor runs them, in its groups.
struct Fewer<'e> {
    executor: &'e dyn Executor,
    threads: usize,
}

impl Executor for Fewer<'_> {
    fn threads(&self) -> usize {
        self.threads
    }

    fn groups(&self) -> usize {
        self.executor.groups()
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.executor.run(count, job);
    }

    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.executor.run_in(group, count, job);
    }
}

/// An executor whose jobs each run with their thread's clock on, charging
/// a decode's stages ([`timing::session`]).
#[cfg(feature = "timing")]
struct Timed<'e> {
    executor: &'e dyn Executor,
    sums: std::sync::Arc<timing::Sums>,
}

#[cfg(feature = "timing")]
impl Executor for Timed<'_> {
    fn threads(&self) -> usize {
        self.executor.threads()
    }

    fn groups(&self) -> usize {
        self.executor.groups()
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        let _outside = timing::outside();
        self.executor.run(count, &|i| {
            let _clock = timing::session(&self.sums, Stage::Other);
            job(i);
        });
    }

    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        let _outside = timing::outside();
        self.executor.run_in(group, count, &|i| {
            let _clock = timing::session(&self.sums, Stage::Other);
            job(i);
        });
    }
}

/// What a decode's tiles reached and warned of.
struct Run {
    reach: Reach,
    warnings: Few<Warning>,
}

impl Decoder {
    /// A decoder with no working memory yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Storage kept from earlier decodes, including inactive sample types,
    /// beside the tile layout, which
    /// [`max_layout_bytes`](crate::Limits::max_layout_bytes) bounds instead.
    fn held_bytes(&mut self) -> u64 {
        use limits::held;
        self.t1.held_bytes()
            + self.t2.held_bytes()
            + held(&self.keep)
            + held(&self.styles)
            + held(&self.needed)
            + held(&self.paths)
            + held(&self.windows)
            + held(&self.gather)
            + self.first.held_bytes()
            + self.ahead.held_bytes()
            + self.at_once_bytes()
            + self.lower.band.held_bytes()
            + held(&self.lower.windows)
            + held(&self.lower.above)
            + held(&self.estimate.header)
            + held(&self.layouts)
            + self.layouts.iter().map(Tile::layout_bytes).sum::<u64>()
    }

    fn release_cache(&mut self) {
        #[cfg(test)]
        let hook = self.ahead.worker_block_done.take();
        #[cfg(test)]
        let started = self.ahead.transform_started.take();
        // A decode made again without old buffers is the same decode, and
        // its stages go on adding up where they were.
        *self = Self {
            #[cfg(feature = "timing")]
            timing: std::sync::Arc::clone(&self.timing),
            ..Self::default()
        };
        #[cfg(test)]
        {
            self.ahead.worker_block_done = hook;
            self.ahead.transform_started = started;
        }
    }

    /// What the last decode spent in each stage: of any of
    /// [`decode`](Self::decode), [`decode_into`](Self::decode_into),
    /// [`decode_planes`](Self::decode_planes) and, with its feature,
    /// `decode_rows`, whether it succeeded or failed.
    ///
    /// # Examples
    ///
    /// ```
    /// # let grey = vec![128u8; 64 * 64];
    /// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    /// #     .encode(&pnj2k::ImageRef::new(&grey, 64, 64, 64, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let mut decoder = pnj2k::Decoder::new();
    /// decoder.decode(&cs, &bytes, &pnj2k::DecodeRequest::new())?;
    /// let t = decoder.timings();
    /// println!("Tier-1 {:?} of {:?}", t.tier1, t.wall);
    /// assert!(t.tier1 <= t.wall);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[cfg(feature = "timing")]
    #[cfg_attr(docsrs, doc(cfg(feature = "timing")))]
    #[must_use]
    pub fn timings(&self) -> timing::Timings {
        self.timings
    }

    /// Runs a decode for one of the public calls, timing its stages with
    /// the `timing` feature: unless it runs within another call's, which
    /// times it with its own.
    pub(crate) fn timed<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        #[cfg(feature = "timing")]
        {
            let sums = std::sync::Arc::clone(&self.timing);
            let session = timing::session(&sums, Stage::Other);
            if session.nested() {
                return run(self);
            }
            sums.clear();
            let out = run(self);
            self.timings = sums.timings(session.end());
            out
        }
        #[cfg(not(feature = "timing"))]
        run(self)
    }

    /// Deep samples and parallel codeword copies finish their accounting
    /// after the header-only budget. Retry once without
    /// old buffers when their retained capacities make a later check fail,
    /// but not where the value is past the limit even without them.
    fn retry_without_cache<T>(&mut self, result: &Result<T, Error>) -> bool {
        if self.over_alone {
            return false;
        }
        let (Err(Error::LimitExceeded { what, value, limit }), Some(cache)) = (result, &self.cache)
        else {
            return false;
        };
        if *what != DECODED_BYTES || cache.extra == 0 || value.saturating_sub(cache.extra) > *limit
        {
            return false;
        }
        self.release_cache();
        true
    }

    /// Runs a decode of `req`, again without old buffers where
    /// [`retry_without_cache`](Self::retry_without_cache) says, and
    /// forgets the budget and the estimate of one that fails: the estimate
    /// of a decode whose data is not the data parsed was kept for bytes it
    /// was not made from.
    ///
    /// A decode spread over threads that
    /// [`max_decoded_bytes`](crate::Limits::max_decoded_bytes) refuses is
    /// made again on half the threads, and so on down to the caller's
    /// thread alone: its threads' working memory counts against the limit,
    /// and the limit refuses no decode over threads that it lets through on
    /// one thread. It gives what it gives on one thread, and fails as that
    /// fails.
    fn cached<T>(
        &mut self,
        req: &DecodeRequest<'_>,
        mut run: impl FnMut(&mut Self, &DecodeRequest<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Each job of the decode runs with its thread's clock on it.
        #[cfg(feature = "timing")]
        let timed;
        #[cfg(feature = "timing")]
        let req = &match req.executor {
            Some(Exec(executor)) => {
                timed = Timed {
                    executor,
                    sums: std::sync::Arc::clone(&self.timing),
                };
                DecodeRequest {
                    executor: Some(Exec(&timed)),
                    ..req.clone()
                }
            }
            None => req.clone(),
        };
        let mut result = self.once(req, &mut run);
        if let (Some(Exec(executor)), true) = (req.executor, fewer_on_refusal()) {
            let mut threads = req.threads();
            while threads > 1 && refused(&result) {
                threads /= 2;
                let fewer = Fewer { executor, threads };
                let req = DecodeRequest {
                    executor: (threads > 1).then_some(Exec(&fewer)),
                    ..req.clone()
                };
                result = self.once(&req, &mut run);
            }
        }
        if result.is_err() {
            self.cache = None;
            self.estimate.made = None;
            self.estimate.shapes = Default::default();
        }
        result
    }

    /// Runs a decode of `req`, again without old buffers where
    /// [`retry_without_cache`](Self::retry_without_cache) says.
    fn once<T>(
        &mut self,
        req: &DecodeRequest<'_>,
        run: &mut impl FnMut(&mut Self, &DecodeRequest<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.over_alone = false;
        let result = run(self, req);
        if self.retry_without_cache(&result) {
            return run(self, req);
        }
        result
    }

    /// The working memory a decode of `req` counts beside its output
    /// ([`line_bytes`]), where it writes `pixels`: the estimate kept from
    /// an earlier decode of the same first bytes of the data
    /// ([`Codestream::estimate_end`]), mode, limits and request, or of the
    /// same shape of codestream ([`EstimateShape`]), or else one worked out;
    /// with what [`keep_estimate`](Self::keep_estimate) keeps it for where
    /// it may be kept.
    fn estimated_line_bytes(
        &self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        pixels: bool,
    ) -> (u64, Option<Made>) {
        let end = cs
            .estimate_end()
            .filter(|&end| end <= ESTIMATE_HEADER_BYTES);
        let header = end.and_then(|end| data.get(..end));
        let end = header.map(<[u8]>::len);
        let key = EstimateKey::new(cs, req, pixels);
        let kept = &self.estimate;
        if let Some(header) = header
            && let Some((made, bytes)) = &kept.made
            && *made == key
            && kept.header == header
        {
            debug_assert_eq!(
                *bytes,
                line_bytes(cs, req, pixels),
                "the estimate kept for these headers is not theirs"
            );
            let bytes = *bytes;
            let taken = true;
            return (
                bytes,
                Some(Made {
                    key,
                    end,
                    bytes,
                    taken,
                    shape: None,
                    slot: None,
                }),
            );
        }
        let shape = EstimateShape::of(cs, req, key);
        if shape.is_none() && end.is_none() {
            return (line_bytes(cs, req, pixels), None);
        }
        let taken = false;
        if let Some((slot, bytes)) = shape.as_ref().and_then(|s| kept.shaped(s)) {
            debug_assert_eq!(
                bytes,
                line_bytes(cs, req, pixels),
                "the estimate kept for this shape is not this codestream's"
            );
            return (
                bytes,
                Some(Made {
                    key,
                    end,
                    bytes,
                    taken,
                    shape,
                    slot: Some(slot),
                }),
            );
        }
        #[cfg(test)]
        ESTIMATES_MADE.set(ESTIMATES_MADE.get() + 1);
        let bytes = line_bytes(cs, req, pixels);
        (
            bytes,
            Some(Made {
                key,
                end,
                bytes,
                taken,
                shape,
                slot: None,
            }),
        )
    }

    /// Keeps the estimate a decode of `data` worked out or took, `made`,
    /// in place of any kept before, once the decode has passed its budget:
    /// the copy of the data's first bytes is then storage the decodes after
    /// it count ([`held_bytes`](Self::held_bytes)), not working memory of
    /// the decode that makes it, whose budget did not count it. One taken
    /// is kept still, unless the budget let the decoder's storage go, the
    /// estimate with it: it is then kept again, so that the next decode of
    /// the same headers takes it, as it takes the buffers that grow again.
    fn keep_estimate(&mut self, data: &[u8], made: Option<&Made>) {
        let Some(&Made {
            key,
            end,
            bytes,
            taken,
            ref shape,
            slot,
        }) = made
        else {
            return;
        };
        let kept = &mut self.estimate;
        if let Some(shape) = shape {
            kept.keep_shape(shape, bytes, slot);
        }
        // Of a codestream whose first bytes give no estimate, the estimate
        // kept for another's stays.
        let Some(end) = end else {
            return;
        };
        if taken && kept.made.is_some() {
            return;
        }
        kept.made = None;
        kept.header.clear();
        if kept.header.try_reserve(end).is_ok() {
            kept.header.extend_from_slice(&data[..end]);
            kept.made = Some((key, bytes));
        }
    }

    /// A changed request may need every old buffer beside its new ones.
    /// Charge that storage conservatively, evicting it before allocating
    /// when the combined budget would exceed the current limits. An
    /// identical decode keeps its previous charge and needs no new cache.
    fn budget(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        pixels: bool,
        fresh: u64,
    ) -> Result<u64, Error> {
        let stream = cs.cache_identity(data.len());
        let request = CachedRequest::new(req, pixels);
        // A decode past the limit on its own is refused with the decoder's
        // buffers kept, for the decode that may follow on fewer threads
        // ([`cached`](Self::cached)).
        self.over_alone = fresh > cs.limits.max_decoded_bytes;
        limits::check(DECODED_BYTES, fresh, cs.limits.max_decoded_bytes)?;
        let mut extra = match (&self.cache, &stream) {
            (Some(old), Some(stream)) if old.stream == Some(*stream) && old.request == request => {
                old.extra
            }
            _ => self.held_bytes(),
        };
        if fresh.saturating_add(extra) > cs.limits.max_decoded_bytes {
            self.release_cache();
            extra = 0;
        }
        // A layout past this codestream's limit goes alone: laying a tile
        // out trims what it keeps to the limit, and the rest stays warm.
        let kept = self.tile.layout_bytes();
        // So do those of the decoders that decode tiles beside this one,
        // kept from a decode at once under other limits, where they and
        // this one's are together past it.
        let beside = self.beside.iter_mut().map(|d| own(d).tile.layout_bytes());
        let beside = beside.fold(0u64, u64::saturating_add);
        if kept.saturating_add(beside) > cs.limits.max_layout_bytes {
            for d in &mut self.beside {
                own(d).tile = Tile::default();
            }
        }
        if kept > cs.limits.max_layout_bytes {
            self.tile = Tile::default();
        }
        let counted = fresh.saturating_add(extra);
        limits::check(DECODED_BYTES, counted, cs.limits.max_decoded_bytes)?;
        self.cache = Some(CachedDecode {
            stream,
            request,
            extra,
        });
        Ok(counted)
    }

    /// Decodes into an image of interleaved pixels.
    ///
    /// For a JP2 file whose header has a palette or channel definitions,
    /// and a request that names no components, the pixels are the file's
    /// channels: palette indices are looked up and colour channels put in
    /// the order the channel definitions give, opacity after them. A
    /// channel defined as several colours gives each, so one grey channel
    /// defined as red, green and blue decodes as RGB. A request for
    /// [sRGB](DecodeRequest::srgb) then converts the colours.
    ///
    /// Each decode allocates its image's pixels, which the caller frees. A
    /// program that decodes texture after texture, as a viewer streams
    /// them, decodes into a buffer it keeps with
    /// [`decode_into`](Self::decode_into) instead: an allocator may hand a
    /// freed image's pages back to the system and take new ones for the
    /// next, which the Windows heap did once enough of it lay free. A
    /// 512 by 512 texture's 600-byte prefix then took 169 page faults a
    /// decode and a third more time, and into one buffer none.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] where the request does not fit the
    /// codestream: components not in the image, more levels discarded than
    /// 32 or than a tile-component decoded has, a format whose channels are
    /// not as many as the image's (but for RGBA8 of one to three), more
    /// than four channels with no format,
    /// channels of different sizes, or a region, or a decode that
    /// upsamples, where a component asked for holds no sample; and where it
    /// asks for [floating-point planes](DecodeRequest::float_planes).
    /// [`Error::ExecutorStopped`] where the request's
    /// [executor](DecodeRequest::parallel_in) returns without having run every
    /// job to its end.
    /// [`Error::OutOfMemory`] where the system refuses memory for the
    /// samples or the working planes.
    /// [`Error::DataMismatch`] where `data` is not the data parsed or a
    /// longer prefix of it; [`Error::LimitExceeded`] where the output and
    /// the working memory together pass
    /// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes);
    /// [`Error::Invalid`] for a JP2 component mapping that names a component
    /// or palette column the file does not have; [`Error::Cancelled`]; in
    /// strict mode [`Error::Strict`]; and for a request that asks for
    /// [sRGB](DecodeRequest::srgb), the errors it lists, checked before
    /// anything is decoded.
    pub fn decode(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Image, Error> {
        self.timed(|d| d.cached(req, |d, req| d.decode_image(cs, data, req)))
    }

    fn decode_image(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Image, Error> {
        let shape = shape(cs, req)?;
        let len = shape.samples()?;
        if shape.fused {
            // The data is checked before the estimate is taken: one kept
            // for the headers it begins with is theirs only where it is
            // the data parsed.
            let started = start(cs, data, req)?;
            let (lines, made) = self.estimated_line_bytes(cs, data, req, true);
            let counted = shape.bytes().saturating_add(lines);
            let counted = self.budget(cs, data, req, true, counted)?;
            self.keep_estimate(data, made.as_ref());
            let mut pixels = output::filled(len, 0)?;
            let stride = shape.width as usize * shape.format.channels();
            let run = self.run_pixels(
                cs,
                data,
                req,
                started,
                (&mut pixels, stride, shape.height),
                counted,
                RowTap::NONE,
            )?;
            return Ok(Image {
                width: shape.width,
                height: shape.height,
                format: shape.format,
                pixels: Pixels::U8(pixels),
                reach: run.reach,
                warnings: run.warnings.into_vec(),
            });
        }
        let extra = shape.bytes().saturating_add(shape.mapped);
        if shape.wide {
            let (w, h) = (shape.width, shape.height);
            let mut pixels: Vec<u16> = Vec::new();
            let stride = w as usize * shape.format.channels();
            let run = self.run_wide(cs, data, req, extra, || {
                pixels = output::filled(len, 0)?;
                Ok((&mut *pixels, stride, h))
            })?;
            return Ok(Image {
                width: w,
                height: h,
                format: shape.format,
                pixels: Pixels::U16(pixels),
                reach: run.reach,
                warnings: run.warnings.into_vec(),
            });
        }
        let bits = Some(shape.format.bits());
        let mut out = self.run_planes(cs, data, req, extra, shape.rows, bits)?;
        let _pack = timing::scope(Stage::Pack);
        if shape.rows {
            let (w, h, format) = (shape.width, shape.height, shape.format);
            let mut pixels = if format.bits() == 8 {
                Pixels::U8(output::filled(len, 0)?)
            } else {
                Pixels::U16(output::filled(len, 0)?)
            };
            let stride = w as usize * format.channels();
            let mut target = match &mut pixels {
                Pixels::U8(v) => ImageMut::new(v, w, h, stride),
                Pixels::U16(v) => ImageMut::new_u16(v, w, h, stride),
            };
            pack_upsampled(cs, req, out.planes, format, &mut target)?;
            return Ok(Image {
                width: w,
                height: h,
                format,
                pixels,
                reach: out.reach,
                warnings: out.warnings,
            });
        }
        out.planes = image_channels(cs, req, std::mem::take(&mut out.planes))?;
        let format = choose_format(&out.planes, req)?;
        let (w, h) = same_size(out.planes.iter().map(|p| (p.width, p.height)))?;
        if let Some(c) = &shape.conversion {
            c.convert(&mut out.planes, format.bits())?;
        }
        if (format, w, h) != (shape.format, shape.width, shape.height) {
            return Err(Error::Internal(
                "the planes differ from the shape the headers give",
            ));
        }
        let mut pixels = if format.bits() == 8 {
            Pixels::U8(output::filled(len, 0)?)
        } else {
            Pixels::U16(output::filled(len, 0)?)
        };
        let stride = w as usize * format.channels();
        let mut target = match &mut pixels {
            Pixels::U8(v) => ImageMut::new(v, w, h, stride),
            Pixels::U16(v) => ImageMut::new_u16(v, w, h, stride),
        };
        output::interleave(&out.planes, format, req.flip_rows, &mut target)?;
        Ok(Image {
            width: w,
            height: h,
            format,
            pixels,
            reach: out.reach,
            warnings: out.warnings,
        })
    }

    /// Decodes into a caller's buffer, whose width and height are the image's
    /// ([`Codestream::decoded_shape`]).
    ///
    /// The buffer counts toward
    /// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes) as the
    /// output [`decode`](Self::decode) would allocate.
    ///
    /// Where the format is 8-bit and the pixels are the components, or RGBA
    /// made of one to three, each of 8 bits, unsigned and not subsampled,
    /// with no JP2 palette or channel definitions to apply, the lines go
    /// straight into the buffer; decoding the same parsed codestream and its
    /// parsed data again with the same request then allocates nothing unless
    /// a tile-component is decoded whole, the decode warns, or it is spread
    /// over threads and takes the image's tiles at once; an image of more
    /// than five tiles may allocate in the four decodes after the first too,
    /// as its tiles' layouts take turns in the five the decoder keeps
    /// ([`Decoder`]).
    /// Where the format is 16-bit and the pixels are the components, each
    /// of up to 16 bits and not subsampled, with no JP2 palette or channel
    /// definitions to apply, and the decode does not take tiles at once
    /// over threads, the lines go straight into the buffer too, through two
    /// lines of the image's width that each decode allocates. Other decodes
    /// make planes first, and allocate them on every decode.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode), and [`Error::InvalidRequest`] where the
    /// buffer's size, stride, length or sample width does not fit, checked
    /// before anything is decoded. On error the buffer may be partly
    /// written.
    pub fn decode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        mut out: ImageMut<'_>,
    ) -> Result<Decoded, Error> {
        self.timed(|d| d.cached(req, |d, req| d.decode_buffer(cs, data, req, &mut out)))
    }

    fn decode_buffer(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        out: &mut ImageMut<'_>,
    ) -> Result<Decoded, Error> {
        let shape = shape(cs, req)?;
        if (shape.width, shape.height) != (out.width, out.height) {
            return Err(Error::InvalidRequest(
                "the buffer's size differs from the image's",
            ));
        }
        out.check(shape.format)?;
        // The caller's buffer counts as the output decode would allocate.
        if shape.fused {
            // As in decode_image, the data is checked first.
            let started = start(cs, data, req)?;
            let (lines, made) = self.estimated_line_bytes(cs, data, req, true);
            let counted = shape.bytes().saturating_add(lines);
            let counted = self.budget(cs, data, req, true, counted)?;
            self.keep_estimate(data, made.as_ref());
            let SamplesMut::U8(buf) = &mut out.samples else {
                unreachable!("an 8-bit format's buffer was checked to hold bytes");
            };
            let run = self.run_pixels(
                cs,
                data,
                req,
                started,
                (buf, out.stride, shape.height),
                counted,
                RowTap::NONE,
            )?;
            return Ok(Decoded {
                format: shape.format,
                reach: run.reach,
                warnings: run.warnings,
            });
        }
        let extra = shape.bytes().saturating_add(shape.mapped);
        if shape.wide {
            let SamplesMut::U16(buf) = &mut out.samples else {
                unreachable!("a 16-bit format's buffer was checked to hold 16-bit samples");
            };
            let (stride, height) = (out.stride, shape.height);
            let run = self.run_wide(cs, data, req, extra, || Ok((&mut **buf, stride, height)))?;
            return Ok(Decoded {
                format: shape.format,
                reach: run.reach,
                warnings: run.warnings,
            });
        }
        let bits = Some(shape.format.bits());
        let mut run = self.run_planes(cs, data, req, extra, shape.rows, bits)?;
        let _pack = timing::scope(Stage::Pack);
        if shape.rows {
            pack_upsampled(cs, req, run.planes, shape.format, out)?;
            return Ok(Decoded {
                format: shape.format,
                reach: run.reach,
                warnings: run.warnings.into(),
            });
        }
        run.planes = image_channels(cs, req, std::mem::take(&mut run.planes))?;
        let format = choose_format(&run.planes, req)?;
        let (w, h) = same_size(run.planes.iter().map(|p| (p.width, p.height)))?;
        if let Some(c) = &shape.conversion {
            c.convert(&mut run.planes, format.bits())?;
        }
        if (format, w, h) != (shape.format, shape.width, shape.height) {
            return Err(Error::Internal(
                "the planes differ from the shape the headers give",
            ));
        }
        output::interleave(&run.planes, format, req.flip_rows, out)?;
        Ok(Decoded {
            format,
            reach: run.reach,
            warnings: run.warnings.into(),
        })
    }

    /// Decodes into one plane per component, at its own size, precision and
    /// signedness.
    ///
    /// Samples are not scaled to a pixel format. Complete reversible inputs
    /// reconstruct exactly within the supported code-block precision. For
    /// code-blocks deeper than 62 bit-planes, lower passes are discarded in
    /// either mode without a warning. Irreversible decoding is approximate,
    /// and by default uses an integer approximation of the irreversible
    /// wavelet for components of up to 8 bits, but for fine data, an
    /// image's alpha and the other cases
    /// [fixed point](DecodeRequest::fixed_point) lists.
    ///
    /// Where the request [upsamples](DecodeRequest::upsample), every plane
    /// is at the image's size. A component subsampled so far that it holds
    /// no sample of the image at the resolution decoded, which T.800 B.2
    /// allows, gives an empty plane.
    ///
    /// # Errors
    ///
    /// As [`decode`](Self::decode), less the errors about pixel formats and
    /// floating-point planes, and [`Error::InvalidRequest`] where the
    /// request asks for what only pixels have: a
    /// [format](DecodeRequest::format), [flipped
    /// rows](DecodeRequest::flip_rows), or [sRGB](DecodeRequest::srgb),
    /// which converts channels, not components.
    pub fn decode_planes(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
    ) -> Result<Planes, Error> {
        self.timed(|d| {
            if req.srgb {
                return Err(Error::InvalidRequest(
                    "decode_planes gives components, which no colour conversion applies to",
                ));
            }
            if req.format.is_some() {
                return Err(Error::InvalidRequest(
                    "decode_planes gives components' samples, which no pixel format applies to",
                ));
            }
            if req.flip_rows {
                return Err(Error::InvalidRequest("planes are not flipped"));
            }
            d.cached(req, |d, req| d.run_planes(cs, data, req, 0, false, None))
        })
    }

    /// Decodes into 8-bit pixels from what [`start`] gave, `counted` bytes
    /// having been counted against the limit for the output and the lines.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn run_pixels(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        (comps, area, mut w): (Range<u16>, Rect, Warnings),
        (out, stride, height): (&mut [u8], usize, u32),
        counted: u64,
        rows: RowTap<'_>,
    ) -> Result<Run, Error> {
        let siz = &cs.siz;
        self.counted = counted;
        let origin = comp_area(siz, usize::from(comps.start), req.reduce, area);
        let mut target = Target::Pixels {
            out,
            stride,
            height,
            x0: origin.x0,
            y0: origin.y0,
            flip: req.flip_rows,
            skip: 0,
            rows,
            rgba: widens(req, &comps),
        };
        let mut reach = ReachAcc::new(cs.max_reduce(), req.reduce);
        let mut walked = Walked::new(cs, req, &comps, area, &mut target);
        self.tiles(
            cs,
            data,
            req,
            &comps,
            area,
            &mut target,
            &mut reach,
            &mut w,
            &mut walked,
        )?;
        Ok(Run {
            reach: reach.finish(),
            warnings: w.into_few(),
        })
    }

    /// Decodes into planes, counting `extra` bytes beside the planes and the
    /// lines against the limit: what the caller makes of the planes, into
    /// pixels of `bits` bits where it gives them.
    fn run_planes(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        extra: u64,
        rows: bool,
        bits: Option<u32>,
    ) -> Result<Planes, Error> {
        let (comps, area, mut w, planes, pixels) =
            self.planned(cs, data, req, extra, rows, bits)?;
        let mut planes: Vec<Plane> = planes
            .into_iter()
            .map(|(rect, comp, float, wide)| {
                let len = usize::try_from(rect.area()).map_err(|_| Error::OutOfMemory)?;
                let samples = match (float, wide) {
                    (false, false) => Samples::I32(output::filled(len, 0)?),
                    (false, true) => Samples::I64(output::filled(len, 0)?),
                    (true, false) => Samples::F32(output::filled(len, 0.0)?),
                    (true, true) => Samples::F64(output::filled(len, 0.0)?),
                };
                Ok(Plane {
                    width: rect.width(),
                    height: rect.height(),
                    x0: rect.x0,
                    y0: rect.y0,
                    precision: comp.precision,
                    signed: comp.signed,
                    samples,
                })
            })
            .collect::<Result<_, Error>>()?;
        let mut reach = ReachAcc::new(cs.max_reduce(), req.reduce);
        let mut target = Target::Planes(&mut planes);
        let mut walked = Walked::new(cs, req, &comps, area, &mut target);
        self.tiles(
            cs,
            data,
            req,
            &comps,
            area,
            &mut target,
            &mut reach,
            &mut w,
            &mut walked,
        )?;
        if let (Some(out), false) = (pixels, rows) {
            let _pack = timing::scope(Stage::Pack);
            // A JP2 file's palette looks up its components' samples as
            // indices (T.800 I.3.4): two blended give a third, whose entry
            // is the colour of neither, so they are repeated, whatever
            // the request says.
            let indexed = match cs.jp2_header() {
                Some(h) if req.interpolate && req.components.is_none() => {
                    h.indexed(cs.siz.components.len())
                }
                _ => Vec::new(),
            };
            planes = planes
                .into_iter()
                .zip(comps.clone())
                .map(|(p, c)| {
                    let (x, y) = lattices(cs, req, comps.start, c);
                    let index = indexed.get(usize::from(c)).copied().unwrap_or(false);
                    p.upsample(x, y, out, req.interpolate && !index)
                })
                .collect::<Result<_, _>>()?;
        }
        Ok(Planes {
            planes,
            reach: reach.finish(),
            warnings: w.into_vec(),
        })
    }

    /// Decodes into 16-bit pixels from the lines, where the shape says so
    /// ([`Shape::wide`]): `out` once the budget allows the decode, `stride`
    /// samples from one row to the next. What it counts against the limit,
    /// `extra` bytes beside, is what a decode into planes counts
    /// ([`run_planes`](Self::run_planes)), and what it writes is what the
    /// planes would give through [`output::interleave`].
    fn run_wide<'o>(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        extra: u64,
        out: impl FnOnce() -> Result<(&'o mut [u16], usize, u32), Error>,
    ) -> Result<Run, Error> {
        let (comps, area, mut w, planes, _) = self.planned(cs, data, req, extra, false, None)?;
        let (out, stride, height) = out()?;
        let mut kinds = [(0, false, Scale16::Exact(0)); MAX_CHANNELS];
        let mut widest = 0;
        for (kind, &(rect, comp, _, _)) in kinds.iter_mut().zip(&planes) {
            let scale = Scale16::of(comp.precision, comp.signed).ok_or(Error::Internal(
                "a component past 16 bits in 16-bit pixels from lines",
            ))?;
            *kind = (comp.precision, comp.signed, scale);
            widest = widest.max(rect.width() as usize);
        }
        let (mut line, mut words) = (Vec::new(), Vec::new());
        // Three lines of the colour transform's components at once
        // ([`Parts::wide_rgb`]).
        line.try_reserve_exact(if comps.len() == 3 { 3 * widest } else { widest })?;
        words.try_reserve_exact(widest)?;
        let origin = comp_area(&cs.siz, usize::from(comps.start), req.reduce, area);
        let mut target = Target::Wide(Wide {
            out,
            stride,
            height,
            x0: origin.x0,
            y0: origin.y0,
            flip: req.flip_rows,
            kinds,
            channels: comps.len(),
            line,
            words,
        });
        let mut reach = ReachAcc::new(cs.max_reduce(), req.reduce);
        let mut walked = Walked::new(cs, req, &comps, area, &mut target);
        self.tiles(
            cs,
            data,
            req,
            &comps,
            area,
            &mut target,
            &mut reach,
            &mut w,
            &mut walked,
        )?;
        Ok(Run {
            reach: reach.finish(),
            warnings: w.into_few(),
        })
    }

    /// What a decode into planes starts from, `extra` bytes counted beside
    /// the planes and the lines against the limit: the components and the
    /// area, the warnings so far, each plane's rect, component, whether its
    /// samples are floating point and whether they are of 64 bits, and the
    /// pixels an upsampling makes. Planes for pixels of `bits` bits are of
    /// floating point where the pixels round them once ([`rounds_once`]).
    #[expect(
        clippy::type_complexity,
        reason = "the parts of a decode's start, each taken apart at once"
    )]
    fn planned(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        extra: u64,
        rows: bool,
        bits: Option<u32>,
    ) -> Result<
        (
            Range<u16>,
            Rect,
            Warnings,
            Vec<(Rect, Component, bool, bool)>,
            Option<Rect>,
        ),
        Error,
    > {
        let (comps, area, w) = start(cs, data, req)?;
        let siz = &cs.siz;
        let mut planes = Vec::with_capacity(comps.len());
        // The planes, and the list of them.
        let mut bytes = extra.saturating_add((comps.len() * size_of::<Plane>()) as u64);
        let pixels = if req.upsamples() {
            Some(upsampled_rect(cs, req, comps.start)?)
        } else {
            None
        };
        for c in comps.clone() {
            let comp = siz.components[usize::from(c)];
            let rect = comp_area(siz, usize::from(c), req.reduce, area);
            let float = req.float_planes
                || bits.is_some_and(|bits| rounds_once(cs, req, c, bits, pixels.is_some()));
            let narrowest = if float {
                IRR32_PRECISION
            } else {
                I32_PRECISION
            };
            let wide = comp.precision > narrowest;
            let size = if wide { 8 } else { 4 };
            bytes = bytes.saturating_add(rect.area().saturating_mul(size));
            // An upsampled plane is made beside the component's, unless
            // the pixels take its rows as they are made.
            if let (Some(p), false) = (pixels, rows) {
                bytes = bytes.saturating_add(p.area().saturating_mul(size));
            }
            planes.push((rect, comp, float, wide));
        }
        // The row of pixels an upsampling makes at a time, and the line
        // of samples an interpolation blends it from, each of the widest
        // samples: of one plane at a time, or, where the pixels take the
        // rows, of every plane at once, with what each keeps of its place.
        if let Some(p) = pixels {
            let each = if req.interpolate { 8 + 16 } else { 8 };
            let row = (u64::from(p.width()) + 2) * each;
            let held = if rows {
                (row + output::ROW_STATE as u64) * comps.len() as u64
            } else {
                row
            };
            bytes = bytes.saturating_add(held);
        }
        let (lines, made) = self.estimated_line_bytes(cs, data, req, false);
        let bytes = self.budget(cs, data, req, false, bytes.saturating_add(lines))?;
        self.keep_estimate(data, made.as_ref());
        self.counted = bytes;
        Ok((comps, area, w, planes, pixels))
    }

    /// Decodes every tile: at once where the decode spreads over threads
    /// and the image has tiles enough for them, and otherwise, or where
    /// that ends in anything but success, in turn.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn tiles(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        area: Rect,
        target: &mut Target<'_>,
        reach: &mut ReachAcc,
        w: &mut Warnings,
        walked: &mut Walked,
    ) -> Result<(), Error> {
        if !target.tap().on() && self.tiles_at_once(cs, data, req, comps, area, target, reach, w) {
            return Ok(());
        }
        for t in 0..cs.siz.tiles() {
            req.cancelled()?;
            self.tile(cs, data, t, req, comps, area, target, reach, w, walked)?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn tile(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        area: Rect,
        target: &mut Target<'_>,
        reach: &mut ReachAcc,
        w: &mut Warnings,
        walked: &mut Walked,
    ) -> Result<(), Error> {
        let p = cs.tile_params(t);
        let rect = cs.siz.tile_rect(t);
        let n = p.comps.len();
        // Each component's samples of the tile that the decode gives.
        let window = |c: usize| tile_window(&cs.siz, rect, c, req.reduce, area);
        if misses(&cs.siz, rect, comps, req, area) {
            return Ok(());
        }
        // Tiles with no coding parameters of their own share the main
        // header's, which are checked once.
        if !std::ptr::eq(p, walked.checked) {
            check_levels(p, comps, req)?;
            walked.checked = p;
        }
        if !has_parts(cs, t) {
            reach.missing();
            if !walked.filled {
                for c in comps.clone() {
                    let c = usize::from(c);
                    fill(target, c - usize::from(comps.start), window(c), comps.len());
                }
            }
            return Ok(());
        }
        let wanted = |c: usize| (usize::from(comps.start)..usize::from(comps.end)).contains(&c);
        let joins = p.mct && n >= 3 && (0..3).any(wanted);
        // The colour transform joins three components (T.800 G.2, G.3).
        if p.mct && n < 3 {
            w.push(Warning::ColourTransformSkipped { tile: t })?;
        }
        clear_for(&mut self.needed, n)?;
        self.needed
            .extend((0..n).map(|c| needs(&cs.siz, rect, joins, wanted(c), c)));
        // The packets an extended codestream kept, or this decode's own.
        let kept = cs
            .packets_for(data)
            .and_then(|p| p.tiles.get(t as usize))
            .and_then(|t| t.as_deref());
        let mut stopped = false;
        let own = if let Some(k) = kept {
            // Read for every resolution: a decode that discards levels
            // reads no further than the last packet of those it keeps
            // (`Keep::stop`), and warns and reaches as such a read would.
            let stop = k.stop(req.reduce);
            stopped = stop.is_some();
            let warned = stop.map_or(k.warnings.len(), |before| before.min(k.warnings.len()));
            w.extend_from(&k.warnings[..warned]);
            None
        } else {
            let mut tile = std::mem::take(&mut self.tile);
            let read = self.read_tile(cs, data, t, rect, p, req, &mut tile, w);
            if let Err(e) = read {
                self.tile = tile;
                return Err(e);
            }
            Some(tile)
        };
        let tile = match (&own, kept) {
            (Some(own), _) => own,
            (None, Some(k)) => &k.tile,
            (None, None) => unreachable!("a tile is kept or read"),
        };
        reach.add(tile, p.layers);
        if stopped {
            // Packets came after the last such a read gives.
            reach.cut_short();
        }
        let result = if self.needed.contains(&true) {
            self.tile_body(cs, data, t, p, req, comps, area, joins, tile, target, w)
        } else {
            Ok(())
        };
        if let Some(own) = own {
            self.tile = own;
        }
        result
    }

    /// Puts in `tile` a layout kept of the shape tile `rect` and its
    /// parameters `p` lay out ([`Tile::lays_out_as`]), where `tile` holds
    /// another and one of the [`KEPT_LAYOUTS`] kept beside it is that: a
    /// viewer streaming textures of a few kinds, such as small textures of
    /// three and four components, then makes each kind's code-blocks,
    /// precincts and tag trees once. Where none is, `tile`'s layout is
    /// kept, if it is small ([`KEPT_LAYOUT_BYTES`]), and the least recent
    /// kept one's storage laid into.
    fn lay_kept(&mut self, cs: &Codestream, rect: Rect, p: &TileParams, tile: &mut Tile) {
        let again = |t: &Tile| t.lays_out_as(&cs.siz, &cs.limits, rect, p);
        if again(tile) {
            return;
        }
        if let Some(i) = self.layouts.iter().position(again) {
            std::mem::swap(tile, &mut self.layouts[i]);
            self.layouts[..=i].rotate_right(1);
            return;
        }
        if !tile.can_lay_again()
            || tile.layout_bytes() > KEPT_LAYOUT_BYTES
            || self.layouts.try_reserve_exact(KEPT_LAYOUTS).is_err()
        {
            return;
        }
        let spare = if self.layouts.len() == KEPT_LAYOUTS {
            self.layouts.pop().unwrap_or_default()
        } else {
            Tile::default()
        };
        let kept = std::mem::replace(tile, spare);
        self.layouts.insert(0, kept);
    }

    /// Lays a tile out and reads the packets a decode keeps into it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn read_tile(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        rect: Rect,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        tile: &mut Tile,
        w: &mut Warnings,
    ) -> Result<(), Error> {
        let n = p.comps.len();
        if let Some((share, _)) = self.share {
            tile.layout_within(cs, rect, p, share)
        } else {
            self.lay_kept(cs, rect, p, tile);
            tile.layout(cs, rect, p)
        }?;
        self.t2.layout_share = self.share.map(|(share, _)| share);
        clear_for(&mut self.keep, n)?;
        self.keep
            .extend((0..n).map(|c| self.needed[c].then(|| p.comps[c].style.levels - req.reduce)));
        clear_for(&mut self.styles, n)?;
        self.styles
            .extend(p.comps.iter().map(|c| c.style.block_style));
        let keep = Keep {
            resolutions: &self.keep,
            layers: req.layers.unwrap_or(u16::MAX),
            stop: (req.reduce > 0).then_some(req.reduce),
        };
        tier2::read(
            cs,
            data,
            t,
            rect,
            p,
            tile,
            &keep,
            &self.styles,
            w,
            &mut self.t2,
            None,
        )
    }

    /// Decodes a tile whose packets have been read.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn tile_body(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        area: Rect,
        joins: bool,
        tile: &Tile,
        target: &mut Target<'_>,
        w: &mut Warnings,
    ) -> Result<(), Error> {
        let n = p.comps.len();
        let rect = cs.siz.tile_rect(t);

        // How each component is synthesised, and its samples the decode
        // gives.
        clear_for(&mut self.paths, n)?;
        clear_for(&mut self.windows, n)?;
        for c in 0..n {
            let (path, window) = if self.needed[c] {
                let precision = cs.siz.components[c].precision;
                let small = small_image(&cs.siz, req.reduce);
                (
                    path_of(&p.comps[c], precision, alpha_at(n, c), req, small),
                    tile_window(&cs.siz, rect, c, req.reduce, area),
                )
            } else {
                (Path::Deep, Rect::default())
            };
            self.paths.push(path);
            self.windows.push(window);
        }
        let mct_ok = match transform_in(&cs.siz, p, joins, &self.needed) {
            Transform::Applies => {
                // Of one bit depth too, which the transform needs not.
                let depth = |c: usize| cs.siz.components[c].precision;
                if (1..3).any(|c| depth(c) != depth(0)) {
                    w.push(Warning::ColourTransformDepth { tile: t })?;
                }
                widen_paths(&cs.siz, &mut self.paths);
                true
            }
            Transform::Skipped => {
                w.push(Warning::ColourTransformSkipped { tile: t })?;
                false
            }
            Transform::Absent => false,
        };
        target.tap().tile(mct_ok, self.counted)?;
        // The budget works out the paths from the headers ([`tile_path`]),
        // and must come to these.
        debug_assert!(
            {
                let wanted = |c: usize| comps.contains(&(c as u16));
                let mut joined = Joined::default();
                (0..n).all(|c| {
                    let path = self.needed[c].then_some(self.paths[c]);
                    tile_path(cs, t, p, req, &wanted, c, &mut joined) == path
                })
            },
            "the budget resolves another path for a component of tile {t}"
        );
        // Only then from the packets: the budget counts a component in
        // fixed point at its floating point's size too.
        self.float_where_fine(tile, p, req, mct_ok);
        let deep = (0..n).any(|c| self.needed[c] && self.paths[c] == Path::Deep);
        if deep {
            // A tile-component decoded whole counts its samples against the
            // limit as it comes, which tiles decoded at once cannot each do:
            // such a decode ends here, and its tiles are decoded in turn. No
            // caller of the crate sees the error.
            if self.share.is_some() {
                return Err(Error::Internal(
                    "a tile decoded whole is not decoded beside others",
                ));
            }
            // The components too deep for the line-based paths whole, the
            // colour transform's three together where it joins them, and
            // the rest line by line, as each is decoded where it is asked
            // for alone.
            let whole = mct_ok && self.paths[0] == Path::Deep;
            self.deep_tile(cs, data, t, p, req, comps, whole, tile, target, w)?;
            if (0..n).all(|c| !self.needed[c] || self.paths[c] == Path::Deep) {
                return Ok(());
            }
            let mct = mct_ok && !whole;
            let jobs = self.tile_jobs(tile, req);
            return self.lines_tile(cs, data, t, p, req, comps, mct, tile, target, w, jobs);
        }
        // On the caller's thread alone where the tile has too little to
        // decode for more. Else two bands of its rows at once, where its
        // executor's threads fall into groups; else, or where its rows
        // cannot be split, one.
        let jobs = self.tile_jobs(tile, req);
        let pixels = matches!(target, Target::Pixels { .. });
        if jobs > 1
            && !target.tap().on()
            && let Some(mid) = band_line(cs, t, p, req, comps, area, pixels)
            && self.lines_tile_bands(
                cs, data, t, p, req, comps, mct_ok, tile, target, w, mid, jobs,
            )?
        {
            return Ok(());
        }
        self.lines_tile(cs, data, t, p, req, comps, mct_ok, tile, target, w, jobs)
    }

    /// The jobs a decode of `req` spreads `tile` over, of the components it
    /// decodes line by line, each handing out its window: as
    /// [`tile_jobs`] gives.
    fn tile_jobs(&self, tile: &Tile, req: &DecodeRequest<'_>) -> usize {
        let lined =
            (0..self.paths.len()).filter(|&c| self.needed[c] && self.paths[c] != Path::Deep);
        tile_jobs(tile, req, lined, &self.windows)
    }

    /// Sends to floating point each component of tile `tile`, its packets
    /// read, that its headers gave 16-bit fixed point ([`Path::Irr16`])
    /// and whose decoded data, of the layers and resolutions `req` keeps,
    /// is fine enough for fixed point's own error to count: where
    /// [`coded_error`] estimates the quantisation leaves under
    /// [`FINE_ERROR`]. The colour transform's three go together, judged by
    /// the error the transform's red, green and blue take from theirs
    /// (T.800 G-12 to G-14), each its own share of the mean. Data that is
    /// none, no code-block holding any, as a prefix's that ends before them
    /// is, synthesises to zeros in either arithmetic, and keeps fixed point.
    fn float_where_fine(
        &mut self,
        tile: &Tile,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        mct: bool,
    ) {
        let layers = req.layers.unwrap_or(u16::MAX);
        let error = |c: usize, cap: f64| {
            coded_error(tile, c, req.reduce, layers, p.comps[c].roi_shift, cap)
        };
        let mut first = 0;
        if mct && self.paths[0] == Path::Irr16 {
            // Over red, green and blue: luma once each, Cb and Cr by the
            // squares of their factors, each estimate taken only as far as
            // it can keep the sum under the limit.
            let cb = (ICT_CB_G * ICT_CB_G + ICT_CB_B * ICT_CB_B) / 3.0;
            let cr = (ICT_CR_R * ICT_CR_R + ICT_CR_G * ICT_CR_G) / 3.0;
            let limit = FINE_ERROR * (1.0 + cb + cr);
            let (mut sum, mut held) = error(0, limit);
            if sum < limit {
                let (e, h) = error(1, (limit - sum) / cb);
                (sum, held) = (sum + cb * e, held || h);
            }
            if sum < limit {
                let (e, h) = error(2, (limit - sum) / cr);
                (sum, held) = (sum + cr * e, held || h);
            }
            if held && sum < limit {
                self.paths[..3].fill(Path::Irr32);
            }
            first = 3;
        }
        for c in first..p.comps.len() {
            if self.needed[c] && self.paths[c] == Path::Irr16 {
                let (e, held) = error(c, FINE_ERROR);
                if held && e < FINE_ERROR {
                    self.paths[c] = Path::Irr32;
                }
            }
        }
    }

    /// Decodes a tile line by line: the components it needs that are not
    /// decoded whole, over `jobs` jobs ([`tile_jobs`]). One is the
    /// caller's thread alone, as with no executor: nothing is decoded
    /// ahead, and no job goes to the executor.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn lines_tile(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        mct: bool,
        tile: &Tile,
        target: &mut Target<'_>,
        w: &mut Warnings,
        jobs: usize,
    ) -> Result<(), Error> {
        let n = p.comps.len();
        let lined = |c: usize| self.needed[c] && self.paths[c] != Path::Deep;
        self.first.ready(n)?;
        for c in (0..n).filter(|&c| lined(c)) {
            let s = setup(cs, p, tile, req.reduce, c, self.windows[c]);
            // The part of the resolution the chain hands out, as it lays
            // itself out for.
            self.windows[c] = self.first.lay(c, self.paths[c], &s)?;
        }
        // Spread over threads, every strip's code-blocks are listed to be
        // decoded ahead.
        let threads = req.threads();
        if jobs > 1 {
            let mut feeds = [0; 3];
            for c in (0..n).filter(|&c| lined(c)) {
                let Some(l) = self.paths[c].lane() else {
                    continue;
                };
                feeds[l] += 1 + 3 * usize::from(tile.comps[c].levels);
            }
            self.ahead.begin(feeds, 1, threads)?;
            // Each component's strips take feeds from where those of every
            // strip of the components before it on its sample type end.
            let mut first = [0u32; 3];
            for c in (0..n).filter(|&c| lined(c)) {
                let path = self.paths[c];
                let Some(l) = path.lane() else {
                    continue;
                };
                self.first.feed(c, path, &mut self.ahead, first[l])?;
                first[l] += 1 + 3 * u32::from(tile.comps[c].levels);
            }
            let input = Input {
                data,
                tile,
                layers: req.layers.unwrap_or(u16::MAX),
                strict: cs.mode == Mode::Strict,
            };
            let (room, contributions) = self.ahead.plan(&input)?;
            // Workers only for the threads the tile's decode starts.
            let started = self.ahead.threads_for(jobs);
            let counted = self.check_copies(cs, &room, contributions, started)?;
            target.tap().count(counted)?;
            self.ahead
                .ready(started, self.level, &room, contributions)?;
            self.t1.reserve(&room)?;
            if self.gather.capacity() < contributions {
                clear_for(&mut self.gather, contributions)?;
            }
            // A pipe for each component a job of its own synthesises: as
            // many as the jobs beside the output's, the first components
            // with lines to give.
            let helpers = started.saturating_sub(1);
            let piped = (0..n).filter(|&c| lined(c));
            self.first
                .lay_pipes(helpers, piped, &self.paths, &self.windows)?;
        }
        let ahead = (jobs > 1).then_some(&self.ahead);
        let layers = req.layers.unwrap_or(u16::MAX);
        let rows = target.tap();
        let mut ctx = Ctx {
            data,
            tile,
            tile_index: t,
            t1: &mut self.t1,
            gather: &mut self.gather,
            w,
            layers,
            cancel: req.cancel,
            level: self.level,
            ahead,
            band: 0,
            rows,
        };
        let paths = &*self.paths;
        let (mut parts, helpers) = self.first.split(self.level, paths, &self.windows);
        let (Some(ahead), Some(executor)) = (ahead, req.executor) else {
            return pull_lines(&mut parts, &mut ctx, target, comps, mct);
        };
        // The output on the first job, which takes what it needs of its
        // state from the lock once. Each pipe's component is synthesised
        // into it by a job of its own, the jobs that share the output's
        // cache before any other ([`pipe_of`]), and every job decodes
        // code-blocks when it has nothing else to do.
        let shared = Shared {
            input: Input {
                data,
                tile,
                layers,
                strict: cs.mode == Mode::Strict,
            },
            cancel: req.cancel,
            level: self.level,
            rows,
        };
        let main = Slot::new(Some((&mut parts, &mut ctx, target)));
        let result = Slot::new(None);
        let count = ahead.threads_for(jobs);
        let groups = executor.0.groups().max(1);
        let job = |i: usize| {
            if i > 0 {
                ahead.with_worker(i - 1, |t1, gather| {
                    let mut crew = Crew {
                        ahead,
                        shared: &shared,
                        tile_index: t,
                        t1: &mut *t1,
                        gather: &mut *gather,
                        band: 0,
                    };
                    helpers.help(pipe_of(i, count, groups), paths, &mut crew);
                    ahead.work_with(t1, gather, &shared, 0);
                });
                return;
            }
            if let Some((parts, ctx, target)) = main.take() {
                // Finished when dropped, however the output ends, so that
                // no worker and no helper waits on after it.
                let _running = ahead.start();
                let _closing = helpers.closing();
                let r = pull_lines(parts, ctx, target, comps, mct);
                result.put(r);
            }
        };
        // A tile of code-blocks fewer than its jobs may come to one, which
        // the caller's thread runs.
        if count > 1 {
            executor.0.run(count, &job);
        } else {
            job(0);
        }
        // An executor that returns with the transform's job not run, or
        // caught unwinding, leaves the tile undecoded.
        result.into_inner().unwrap_or(Err(Error::ExecutorStopped))
    }

    /// Checks against the limit the room each of the `threads` a tile
    /// starts makes
    /// for a copy of any of its code-blocks' codewords and contributions,
    /// `room` and `contributions` as [`Ahead::plan`] gives them, which on
    /// one thread grows with the input: as many times over as there are
    /// decoders beside this one, each making as much for its own tile.
    /// Gives what the decode counts with them.
    fn check_copies(
        &self,
        cs: &Codestream,
        room: &tier1::Room,
        contributions: usize,
        threads: usize,
    ) -> Result<u64, Error> {
        let copy = room.copy_bytes() + (contributions * size_of::<Contribution>()) as u64;
        let beside = self.share.map_or(1, |(_, decoders)| decoders);
        let copies = copy.saturating_mul(threads as u64).saturating_mul(beside);
        let counted = self.counted.saturating_add(copies);
        limits::check(DECODED_BYTES, counted, cs.limits.max_decoded_bytes)?;
        Ok(counted)
    }

    /// Decodes a tile line by line as two bands of its rows at once, above
    /// and below line `mid` of its components ([`band_line`]), on an
    /// executor whose threads fall into groups that share a cache. Each
    /// band has chains of its own, laid for its rows as a region's are,
    /// pipes and taps of its own, and a job that writes its rows of the
    /// pixels; one decode ahead serves both ([`ahead`]).
    ///
    /// Job `i` runs in group `i % groups` ([`Executor::run`]) and works
    /// for the band of that group's parity, so that a band's jobs share a
    /// cache. The first job writes the first band's rows and the second
    /// the second's; of the rest, each band's first synthesise a component
    /// of it into a pipe, as far as they go, and every job decodes
    /// code-blocks when it has nothing else to do, its own band's first. A
    /// job that has written its band's rows goes on decoding code-blocks
    /// for the other.
    ///
    /// Warnings and errors are those of a decode on one thread. The bands
    /// warn of what that decode warns of: the first band's warnings, then
    /// the second's, a code-block the second band's first line reaches
    /// that the first band has reached too warning of nothing the first
    /// band has not warned of already. They need not meet code-blocks in
    /// the order one thread does, which holds a small level whole and
    /// decodes all its code-blocks at the level's first line, where each
    /// band holds the rows of its own half. So where the bands warn of
    /// more than one thing, or a strict decode fails at a code-block, the
    /// tile is decoded again in one band, which meets them as one thread
    /// does: a damaged tile's cost, which a whole one never pays.
    ///
    /// Gives whether the tile was decoded: not where a subband's rows at
    /// the bands' edge cannot be kept for both, which is found before
    /// anything is decoded, nor where it is to be decoded again; the tile
    /// is then decoded in one band. `jobs`, two or more, is what the tile
    /// is worth ([`tile_jobs`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn lines_tile_bands(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        mct: bool,
        tile: &Tile,
        target: &mut Target<'_>,
        w: &mut Warnings,
        mid: u32,
        jobs: usize,
    ) -> Result<bool, Error> {
        let Some(executor) = req.executor else {
            return Ok(false);
        };
        // The warnings before the tile's code-blocks.
        let before = w.mark();
        let warned = w.len();
        let n = p.comps.len();
        let lined = |c: usize| self.needed[c] && self.paths[c] != Path::Deep;
        self.first.ready(n)?;
        self.lower.band.ready(n)?;
        for windows in [&mut self.lower.above, &mut self.lower.windows] {
            clear_for(windows, n)?;
            windows.resize(n, Rect::default());
        }
        // Each band's chains, laid for its rows of the samples the tile's
        // decode gives.
        for c in (0..n).filter(|&c| lined(c)) {
            let whole = self.windows[c];
            let path = self.paths[c];
            let above = setup(cs, p, tile, req.reduce, c, Rect { y1: mid, ..whole });
            self.lower.above[c] = self.first.lay(c, path, &above)?;
            let below = setup(cs, p, tile, req.reduce, c, Rect { y0: mid, ..whole });
            self.lower.windows[c] = self.lower.band.lay(c, path, &below)?;
        }
        // One decode ahead: every strip of both bands' chains has a feed,
        // the first band's then the second's, and the two feeds of a
        // subband are tied, so that the rows of code-blocks at the bands'
        // edge are decoded once.
        let threads = req.threads();
        let mut feeds = [0; 3];
        for c in (0..n).filter(|&c| lined(c)) {
            let Some(l) = self.paths[c].lane() else {
                continue;
            };
            feeds[l] += 2 * (1 + 3 * usize::from(tile.comps[c].levels));
        }
        self.ahead.begin(feeds, 2, threads)?;
        // Where the second band's feeds start, in each sample type.
        let half = feeds.map(|f| (f / 2) as u32);
        for band in 0..2 {
            let mut first = if band == 0 { [0u32; 3] } else { half };
            let state = if band == 0 {
                &mut self.first
            } else {
                &mut self.lower.band
            };
            for c in (0..n).filter(|&c| lined(c)) {
                let path = self.paths[c];
                let Some(l) = path.lane() else {
                    continue;
                };
                state.feed(c, path, &mut self.ahead, first[l])?;
                first[l] += 1 + 3 * u32::from(tile.comps[c].levels);
            }
        }
        let mut first = [0u32; 3];
        for c in (0..n).filter(|&c| lined(c)) {
            let path = self.paths[c];
            let Some(l) = path.lane() else {
                continue;
            };
            // The strips in use: the lowest resolution's, and three for
            // each level the decode keeps.
            let used = 1 + 3 * u32::from(tile.comps[c].levels - req.reduce);
            for strip in first[l]..first[l] + used {
                let tied = match path {
                    Path::Rev16 | Path::Irr16 => self.ahead.twin::<i16>(strip, half[l] + strip),
                    Path::Rev32 => self.ahead.twin::<i32>(strip, half[l] + strip),
                    _ => self.ahead.twin::<f32>(strip, half[l] + strip),
                }?;
                if !tied {
                    return Ok(false);
                }
            }
            first[l] += 1 + 3 * u32::from(tile.comps[c].levels);
        }
        let layers = req.layers.unwrap_or(u16::MAX);
        let input = Input {
            data,
            tile,
            layers,
            strict: cs.mode == Mode::Strict,
        };
        let (room, contributions) = self.ahead.plan(&input)?;
        // Workers for the threads the tile's decode starts: a job for
        // each band's rows at the least, however little there is to
        // decode ahead.
        let started = self.ahead.threads_for(jobs).max(2);
        self.check_copies(cs, &room, contributions, started)?;
        self.ahead
            .ready(started, self.level, &room, contributions)?;
        self.t1.reserve(&room)?;
        if self.gather.capacity() < contributions {
            clear_for(&mut self.gather, contributions)?;
        }
        // The band each job works for: that of its group's parity. Beside
        // the two that write the bands' rows, a band's jobs synthesise a
        // component each, the first components with lines to give, as far
        // as the jobs go.
        let groups = executor.0.groups().max(2);
        let band_of = move |i: usize| (i % groups) % 2;
        let helpers = |band: usize| (2..started).filter(|&i| band_of(i) == band).count();
        let piped = (0..n).filter(|&c| lined(c));
        self.first
            .lay_pipes(helpers(0), piped.clone(), &self.paths, &self.lower.above)?;
        let lower = &mut self.lower;
        lower
            .band
            .lay_pipes(helpers(1), piped, &self.paths, &lower.windows)?;
        let ahead = &self.ahead;
        let level = self.level;
        let cancel = req.cancel;
        let mut ctx = Ctx {
            data,
            tile,
            tile_index: t,
            t1: &mut self.t1,
            gather: &mut self.gather,
            w,
            layers,
            cancel,
            level,
            ahead: Some(ahead),
            band: 0,
            rows: RowTap::NONE,
        };
        let paths = &*self.paths;
        let (mut above, help0) = self.first.split(level, paths, &lower.above);
        let (mut below, help1) = lower.band.split(level, paths, &lower.windows);
        // The pixels, each band's rows of them: flipped, the first band's
        // are the last.
        let Target::Pixels {
            out,
            stride,
            height,
            x0,
            y0,
            flip,
            skip,
            rows: tap,
            rgba,
        } = target
        else {
            unreachable!("bands are decoded into pixels");
        };
        let (stride, height, x0, y0, flip, skip) = (*stride, *height, *x0, *y0, *flip, *skip);
        let rgba = *rgba;
        let tap = *tap;
        let rows = (mid - y0) as usize;
        let cut = if flip { height as usize - rows } else { rows };
        let (head, tail) = out.split_at_mut(cut.saturating_sub(skip) * stride);
        let (head, tail) = (
            Target::Pixels {
                out: head,
                stride,
                height,
                x0,
                y0,
                flip,
                skip,
                rows: tap,
                rgba,
            },
            Target::Pixels {
                out: tail,
                stride,
                height,
                x0,
                y0,
                flip,
                skip: skip.max(cut),
                rows: tap,
                rgba,
            },
        );
        let (mut target0, mut target1) = if flip { (tail, head) } else { (head, tail) };
        let shared = Shared {
            input: Input {
                data,
                tile,
                layers,
                strict: cs.mode == Mode::Strict,
            },
            cancel,
            level,
            rows: RowTap::NONE,
        };
        let mode = cs.mode;
        let mut w1 = Warnings::new(mode);
        let main0 = Slot::new(Some((&mut above, &mut ctx, &mut target0)));
        let main1 = Slot::new(Some((&mut below, &mut w1, &mut target1)));
        let result0 = Slot::new(None);
        let result1 = Slot::new(None);
        executor.0.run(started, &|i| {
            if i == 0 {
                let Some((parts, ctx, target)) = main0.take() else {
                    return;
                };
                let r = {
                    // Ended when dropped, however the output ends, so that
                    // no worker and no helper of the band waits on after
                    // it.
                    let _running = ahead.start();
                    let _closing = help0.closing();
                    let r = pull_lines(parts, ctx, target, comps, mct);
                    if r.is_err() {
                        // The first band's error is the decode's: the
                        // second band's lines are of no more use.
                        ahead.end();
                    }
                    r
                };
                result0.put(r);
                // Its band written, the thread decodes for the other.
                ahead.work_with(ctx.t1, ctx.gather, &shared, 0);
                return;
            }
            ahead.with_worker(i - 1, |t1, gather| {
                if i == 1 {
                    let Some((parts, w1, target)) = main1.take() else {
                        return;
                    };
                    let r = {
                        let mut ctx = Ctx {
                            data,
                            tile,
                            tile_index: t,
                            t1: &mut *t1,
                            gather: &mut *gather,
                            w: w1,
                            layers,
                            cancel,
                            level,
                            ahead: Some(ahead),
                            band: 1,
                            rows: RowTap::NONE,
                        };
                        // The second band's error is the decode's only
                        // where the first band has none, so the first goes
                        // on to its end.
                        let _running = ahead.start();
                        let _closing = help1.closing();
                        pull_lines(parts, &mut ctx, target, comps, mct)
                    };
                    result1.put(r);
                    ahead.work_with(t1, gather, &shared, 1);
                    return;
                }
                // Which of its band's jobs beside the output's it is: the
                // first synthesise a component each.
                let band = band_of(i);
                let h = (2..i).filter(|&j| band_of(j) == band).count();
                let mut crew = Crew {
                    ahead,
                    shared: &shared,
                    tile_index: t,
                    t1: &mut *t1,
                    gather: &mut *gather,
                    band: band as u8,
                };
                let helpers = if band == 0 { help0 } else { help1 };
                helpers.help(h, paths, &mut crew);
                ahead.work_with(t1, gather, &shared, band as u8);
            });
        });
        // An executor that returns with a band's output job not run, or
        // caught unwinding, leaves the tile undecoded.
        let unrun = || Err(Error::ExecutorStopped);
        let first = result0.into_inner().unwrap_or_else(unrun);
        let second = result1.into_inner().unwrap_or_else(unrun);
        #[cfg(test)]
        TILES_IN_BANDS.set(TILES_IN_BANDS.get() + 1);
        // A strict decode's first fault, which one thread may meet another
        // before, is the one band's.
        let faulted = |r: &Result<(), Error>| matches!(r, Err(Error::Strict(_)));
        if faulted(&first) || first.is_ok() && faulted(&second) {
            return Ok(false);
        }
        first?;
        // The first band's warnings, then the second's: in the order one
        // thread meets them where they are of one thing at the most, and
        // else the one band's.
        ctx.w.extend_from(w1.since(0));
        if ctx.w.len() > warned + 1 {
            ctx.w.truncate(before);
            return Ok(false);
        }
        second?;
        Ok(true)
    }

    /// Decodes whole the components of a tile that the line-based paths
    /// cannot hold: those it needs whose path is [`Path::Deep`], through
    /// the colour transform where `mct`.
    #[expect(
        clippy::too_many_arguments,
        reason = "a decode's inputs and running state, grouped by no other call"
    )]
    fn deep_tile(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        t: u32,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        mct: bool,
        tile: &Tile,
        target: &mut Target<'_>,
        w: &mut Warnings,
    ) -> Result<(), Error> {
        let n = p.comps.len();
        // Into 16-bit pixels, counted as into planes, which such a decode
        // counts.
        let pixels = matches!(target, Target::Pixels { .. });
        let bytes = self.deep_bytes(cs, p, tile, req.reduce, mct, pixels);
        // Checked, not added to `self.counted`: what the tile holds is
        // freed on return, before the next tile is decoded.
        let counted = self.counted.saturating_add(bytes);
        limits::check(DECODED_BYTES, counted, cs.limits.max_decoded_bytes)?;
        let mut work: Vec<Option<(Work, Rect)>> = (0..n).map(|_| None).collect();
        let mut ctx = Ctx {
            data,
            tile,
            tile_index: t,
            t1: &mut self.t1,
            gather: &mut self.gather,
            w,
            layers: req.layers.unwrap_or(u16::MAX),
            cancel: req.cancel,
            level: self.level,
            ahead: None,
            band: 0,
            rows: target.tap(),
        };
        for (c, slot) in work.iter_mut().enumerate() {
            if self.needed[c] && self.paths[c] == Path::Deep {
                *slot = Some(component(&mut ctx, cs, p, c, req.reduce)?);
            }
        }
        if mct {
            colour_transform(&mut work[..3])?;
        }
        for c in comps.clone() {
            let c = usize::from(c);
            let Some((wk, decoded)) = work[c].take() else {
                continue;
            };
            let window = self.windows[c];
            let index = c - usize::from(comps.start);
            match target {
                Target::Planes(planes) => store(&mut planes[index], window, decoded, &wk),
                Target::Pixels { .. } | Target::Wide(_) => {
                    // A plane of the window, then its samples as pixels.
                    // Only components of up to 16 bits go straight into
                    // pixels, and `store` clamps to their range, so `i32`
                    // holds any work, as it does in their planes.
                    let comp = cs.siz.components[c];
                    let mut plane = Plane {
                        width: window.width(),
                        height: window.height(),
                        x0: window.x0,
                        y0: window.y0,
                        precision: comp.precision,
                        signed: comp.signed,
                        samples: Samples::I32(output::filled(area_len(window)?, 0)?),
                    };
                    store(&mut plane, window, decoded, &wk);
                    put_plane(target, index, comps.len(), &plane);
                }
            }
        }
        Ok(())
    }

    /// The most memory decoding a tile's components whole takes beside
    /// what the decode has counted: the samples of every needed component
    /// decoded whole, at the width the colour transform widens them to, and
    /// the most that decoding one, widening one or making one a plane of
    /// pixels holds beside them. Decoding a component holds its subbands,
    /// which together are as many samples as it has, the resolution below
    /// and the one being made, and a line of its longer side twice: a
    /// column, and a line with the samples the transform reflects past its
    /// ends.
    fn deep_bytes(
        &self,
        cs: &Codestream,
        p: &TileParams,
        tile: &Tile,
        reduce: u8,
        mct: bool,
        pixels: bool,
    ) -> u64 {
        let needed = |c: usize| self.needed[c] && self.paths[c] == Path::Deep;
        let wide = |c: usize| wide_work(cs, p, tile, c, tile.comps[c].levels - reduce);
        let widened = mct && (0..3).any(wide);
        let mut works = 0u64;
        let mut beside = 0u64;
        for c in (0..p.comps.len()).filter(|&c| needed(c)) {
            let top = usize::from(tile.comps[c].levels - reduce);
            let area = tile.comp_resolutions(c)[top].rect.area();
            let size = if wide(c) || (widened && c < 3) { 8 } else { 4 };
            let held = area.saturating_mul(size);
            works = works.saturating_add(held);
            let lines = 2 * (deep_line(tile.comp_resolutions(c)[top].rect) as u64) * size;
            beside = beside.max(held.saturating_add(held / 2).saturating_add(lines));
            if pixels || widened {
                beside = beside.max(area.saturating_mul(4));
            }
        }
        works.saturating_add(beside)
    }
}

/// The samples of the longest line the transform of a tile-component
/// decoded whole up to the resolution of `rect` holds: its longer side,
/// which no lower resolution's passes, and what is reflected past its ends.
fn deep_line(rect: Rect) -> usize {
    rect.width().max(rect.height()) as usize + 2 * MARGIN
}

/// Decodes component `c` of the tile `ctx` holds whole, discarding `reduce`
/// levels, giving its samples and the region they cover.
fn component(
    ctx: &mut Ctx<'_>,
    cs: &Codestream,
    p: &TileParams,
    c: usize,
    reduce: u8,
) -> Result<(Work, Rect), Error> {
    let tile = ctx.tile;
    let top = tile.comps[c].levels - reduce;
    let region = tile.comp_resolutions(c)[usize::from(top)].rect;
    let work = match (p.comps[c].style.reversible, wide_work(cs, p, tile, c, top)) {
        (true, true) => Work::I64(decode_component(ctx, p, c, top)?),
        (true, false) => Work::I32(decode_component(ctx, p, c, top)?),
        (false, true) => Work::F64(decode_component(ctx, p, c, top)?),
        (false, false) => Work::F32(decode_component(ctx, p, c, top)?),
    };
    Ok((work, region))
}

/// Decodes component `c` of the tile `ctx` holds whole up to resolution
/// `top`: every subband's code-blocks, then the levels of synthesis.
fn decode_component<T: FromCoefficient>(
    ctx: &mut Ctx<'_>,
    p: &TileParams,
    c: usize,
    top: u8,
) -> Result<Vec<T>, Error> {
    // But for the code-blocks' decoding, a stage of its own.
    let _wavelet = timing::scope(Stage::Wavelet);
    let tile = ctx.tile;
    let cp = &p.comps[c];
    let roi = u32::from(cp.roi_shift);
    let resolutions = tile.comp_resolutions(c);
    let mut bands: Vec<Vec<Vec<T>>> = Vec::with_capacity(usize::from(top) + 1);
    for res in &resolutions[..=usize::from(top)] {
        let mut list = Vec::with_capacity(usize::from(res.band_count));
        for band in tile.res_bands(res) {
            let bw = band.rect.width() as usize;
            let mut buf = output::filled(area_len(band.rect)?, T::default())?;
            // Tier-1 returns doubled magnitudes. Halve the step for
            // irreversible dequantisation.
            let half_step = band.step / 2.0;
            for blk in tile.band_blocks(band) {
                if !ctx.decode_block(band, blk, roi, cp.style.block_style)? {
                    continue;
                }
                let ox = (blk.rect.x0 - band.rect.x0) as usize;
                let oy = (blk.rect.y0 - band.rect.y0) as usize;
                for y in 0..blk.rect.height() as usize {
                    let row = (oy + y) * bw + ox;
                    for x in 0..blk.rect.width() as usize {
                        let (m, neg) = ctx.coefficient(x, y, roi);
                        buf[row + x] = T::from_coefficient(m, neg, half_step);
                    }
                }
            }
            list.push(buf);
        }
        bands.push(list);
    }

    // Start with the coarsest LL band. Each reconstructed resolution then
    // becomes the LL input for the next synthesis level.
    let mut cur = std::mem::take(&mut bands[0][0]);
    let mut cur_rect = resolutions[0].rect;
    let (mut out, mut line, mut ext) = (Vec::new(), Vec::new(), Vec::new());
    // The transform's lines, reserved at the longest it makes them.
    let longest = deep_line(resolutions[usize::from(top)].rect);
    line.try_reserve_exact(longest)?;
    ext.try_reserve_exact(longest)?;
    let levels = resolutions[1..=usize::from(top)].iter().zip(&bands[1..]);
    for (res, coefficients) in levels {
        ctx.cancelled()?;
        let rb = tile.res_bands(res);
        let view = |i: usize| {
            let b = &rb[i];
            BandBuf {
                x0: b.rect.x0,
                y0: b.rect.y0,
                width: b.rect.width(),
                height: b.rect.height(),
                data: &coefficients[i],
            }
        };
        let ll = BandBuf {
            x0: cur_rect.x0,
            y0: cur_rect.y0,
            width: cur_rect.width(),
            height: cur_rect.height(),
            data: &cur,
        };
        let rr = res.rect;
        out.clear();
        out.try_reserve_exact(area_len(rr)?)?;
        synthesize_level(
            &ll,
            &view(0),
            &view(1),
            &view(2),
            (rr.x0, rr.y0, rr.x1, rr.y1),
            &mut out,
            &mut line,
            &mut ext,
        );
        std::mem::swap(&mut cur, &mut out);
        cur_rect = rr;
    }
    Ok(cur)
}

/// Reads every tile's packets from `data` into `packets`, every layer and
/// resolution of every component, carrying on where the read of `old`'s
/// shorter prefix stopped wherever `old` held the same tile-parts, with the
/// same packed headers (PPM), image and coding parameters. Checked because
/// a longer prefix can resolve a damaged segment's length otherwise,
/// changing the coding parameters even where the main header's bytes are
/// the same; and can count the SOT markers before a tile-part otherwise,
/// where damage puts one inside a tile-part's length, which gives the
/// tile-part another tile-part's packed headers (`Parser::tile_part_end`).
pub(crate) fn read_packets(
    cs: &Codestream,
    data: &[u8],
    old: &Codestream,
    packets: &mut Packets,
) -> Result<(), Error> {
    let tiles = cs.siz.tiles() as usize;
    packets.tiles.resize_with(tiles, || None);
    packets.len = data.len();
    #[cfg(test)]
    assert!(
        !crate::codestream::PANIC_IN_READ.replace(false),
        "the test's panic inside a packet read"
    );
    // The working memory of the read of the shorter prefix.
    let mut spare = std::mem::take(&mut packets.spare);
    let scratch = &mut spare.scratch;
    // The limit bounds every tile's layout together: those kept from the
    // read of a shorter prefix count from the start, each until it is read
    // or laid out again.
    let kept = |k: &Option<Box<TilePackets>>| k.as_deref().map_or(0, |k| k.tile.layout_bytes());
    scratch.hold(packets.tiles.iter().map(kept));
    let limit = cs.limits.max_layout_bytes;
    for t in 0..tiles {
        let Some(ct) = cs.tiles[t].as_deref().filter(|ct| !ct.parts.is_empty()) else {
            packets.tiles[t] = None;
            scratch.release(t);
            continue;
        };
        let parts = &mut spare.parts;
        parts.clear();
        parts.extend(ct.parts.iter().map(|&i| {
            let tp = &cs.tile_parts[i as usize];
            (tp.data_start, tp.claimed_end)
        }));
        let p = cs.tile_params(t as u32);
        let same = |k: &TilePackets| {
            let read = k.parts.len();
            old.tiles.get(t).is_some_and(Option::is_some)
                && old.siz == cs.siz
                && old.tile_params(t as u32) == p
                && read <= parts.len()
                && k.parts[..] == parts[..read]
                && packed_headers(old, t)
                    .take(read)
                    .eq(packed_headers(cs, t).take(read))
                && !k.parts.is_empty()
        };
        let rect = cs.siz.tile_rect(t as u32);
        let slot = &mut packets.tiles[t];
        if !slot.as_deref().is_some_and(same) {
            // Laid out anew, in what the other tiles' layouts leave of the
            // limit, once the layout it had is given up.
            *slot = None;
            let others = scratch.release(t);
            let mut fresh = Box::<TilePackets>::default();
            fresh
                .tile
                .layout_within(cs, rect, p, limit.saturating_sub(others))
                .map_err(|e| tier2::across_tiles(e, others, limit))?;
            *slot = Some(fresh);
        }
        let state = slot
            .as_deref_mut()
            .expect("a tile's packets were just ensured");
        state.parts.clone_from(parts);
        let all = &mut spare.resolutions;
        all.clear();
        all.extend(p.comps.iter().map(|c| Some(c.style.levels)));
        let styles = &mut spare.styles;
        styles.clear();
        styles.extend(p.comps.iter().map(|c| c.style.block_style));
        let keep = Keep {
            resolutions: all,
            layers: u16::MAX,
            stop: None,
        };
        // A resumed read goes on with what the reads before it warned of,
        // as `tier2::read` requires of its warnings.
        let mut w = Warnings::new(cs.mode);
        w.extend_from(&state.warnings);
        tier2::read(
            cs,
            data,
            t as u32,
            rect,
            p,
            &mut state.tile,
            &keep,
            styles,
            &mut w,
            scratch,
            Some(&mut state.resume),
        )?;
        state.warnings = w.into_vec();
    }
    packets.spare = spare;
    Ok(())
}

/// The packed headers (PPM) of each of tile `t`'s tile-parts in `cs`, in
/// the order its packets are read from them: none where the codestream has
/// no PPM marker segment.
fn packed_headers(cs: &Codestream, t: usize) -> impl Iterator<Item = &[Range<usize>]> {
    let ct = cs.tiles.get(t).and_then(|ct| ct.as_deref());
    ct.into_iter()
        .flat_map(|ct| ct.parts.iter())
        .map(|&i| &*cs.tile_parts[i as usize].ppm)
}

/// What `data` holds of every tile's packets, without decoding.
pub(crate) fn reach(cs: &Codestream, data: &[u8]) -> Result<Reach, Error> {
    let mut acc = ReachAcc::new(cs.max_reduce(), 0);
    each_tile(cs, data, |tile, layers| match tile {
        Some(tile) => acc.add(tile, layers),
        None => acc.missing(),
    })?;
    Ok(acc.finish())
}

/// The quality layers `data` holds whole at full size, as a transcode of a
/// prefix keeps them: the fewest whole of the tiles that lack any of their
/// own, and [`u16::MAX`] where no tile does.
///
/// [`reach`] counts the fewest layers a tile has whole, so that a tile with
/// fewer of its own than the others bounds it though it has them all; here
/// such a tile bounds nothing. The two are one where each tile has as many
/// layers, but for a prefix that holds every one.
pub(crate) fn layers_held(cs: &Codestream, data: &[u8]) -> Result<u16, Error> {
    let levels = cs.max_reduce();
    let mut held = u16::MAX;
    each_tile(cs, data, |tile, layers| {
        let mut acc = ReachAcc::new(levels, 0);
        match tile {
            Some(tile) => acc.add(tile, layers),
            None => acc.missing(),
        }
        let whole = acc.finish().layers(0).unwrap_or(0);
        if whole < layers {
            held = held.min(whole);
        }
    })?;
    Ok(held)
}

/// Gives `f` each tile of `cs` in turn with its packets' headers read from
/// `data`, or kept from the last read of them, and the layers it has; no
/// tile where the codestream holds no tile-part of it.
fn each_tile(
    cs: &Codestream,
    data: &[u8],
    mut f: impl FnMut(Option<&Tile>, u16),
) -> Result<(), Error> {
    cs.check_data(data)?;
    let kept = cs.packets_for(data);
    let mut tile = Tile::default();
    let mut scratch = tier2::Scratch::default();
    let mut w = Warnings::new(cs.mode);
    for t in 0..cs.siz.tiles() {
        let layers = cs.tile_params(t).layers;
        if !has_parts(cs, t) {
            f(None, layers);
            continue;
        }
        if let Some(k) = kept
            .and_then(|k| k.tiles.get(t as usize))
            .and_then(|k| k.as_deref())
        {
            f(Some(&k.tile), layers);
            continue;
        }
        read_headers(cs, data, t, &mut tile, &mut scratch, &mut w)?;
        f(Some(&tile), layers);
    }
    Ok(())
}

/// Lays tile `t` out in `tile` and reads its packets' headers from `data`,
/// and none of its code-blocks' data: all that [`each_tile`] and
/// [`layer_ends`] take of a tile, how many layers each precinct has whole
/// and where each packet ends.
fn read_headers(
    cs: &Codestream,
    data: &[u8],
    t: u32,
    tile: &mut Tile,
    scratch: &mut tier2::Scratch,
    w: &mut Warnings,
) -> Result<(), Error> {
    let p = cs.tile_params(t);
    let rect = cs.siz.tile_rect(t);
    tile.layout(cs, rect, p)?;
    let none: Vec<Option<u8>> = vec![None; p.comps.len()];
    let styles: Vec<u8> = p.comps.iter().map(|c| c.style.block_style).collect();
    let keep = Keep {
        resolutions: &none,
        layers: u16::MAX,
        stop: None,
    };
    tier2::read(cs, data, t, rect, p, tile, &keep, &styles, w, scratch, None)
}

/// For each layer `data` holds whole at full size, the length of the
/// shortest prefix holding it: where the last of its packets, and of those
/// of the layers before it, ends.
pub(crate) fn layer_ends(cs: &Codestream, data: &[u8]) -> Result<Vec<u64>, Error> {
    cs.check_data(data)?;
    let mut acc = ReachAcc::new(cs.max_reduce(), 0);
    let mut tile = Tile::default();
    let mut scratch = tier2::Scratch::default();
    scratch.ends = Some(Vec::new());
    let mut w = Warnings::new(cs.mode);
    for t in 0..cs.siz.tiles() {
        if !has_parts(cs, t) {
            return Ok(Vec::new());
        }
        read_headers(cs, data, t, &mut tile, &mut scratch, &mut w)?;
        acc.add(&tile, cs.tile_params(t).layers);
    }
    let whole = usize::from(acc.finish().layers(0).unwrap_or(0));
    let ends = scratch.ends.unwrap_or_default();
    let mut furthest = 0;
    Ok((0..whole)
        .map(|l| {
            furthest = furthest.max(ends.get(l).copied().unwrap_or(0));
            // Data that ends on 0xFF may end inside a marker, so a reader
            // takes the byte after it too.
            let after = usize::from(furthest > 0 && data.get(furthest - 1) == Some(&0xFF));
            (furthest + after).min(data.len()) as u64
        })
        .collect())
}

/// The most bit-planes a code-block of component `c` up to resolution
/// `top` can have.
fn max_planes(tile: &Tile, c: usize, top: u8, roi: i32) -> i32 {
    tile.comp_resolutions(c)[..=usize::from(top)]
        .iter()
        .flat_map(|r| tile.res_bands(r))
        .map(|b| b.mb + roi)
        .max()
        .unwrap_or(0)
}

/// Whether component `c` of a tile decoded whole up to resolution `top`
/// takes 64-bit samples.
fn wide_work(cs: &Codestream, p: &TileParams, tile: &Tile, c: usize, top: u8) -> bool {
    let cp = &p.comps[c];
    let precision = cs.siz.components[c].precision;
    if cp.style.reversible {
        precision > REV32_PRECISION
            || max_planes(tile, c, top, i32::from(cp.roi_shift)) > rev32_planes(top)
    } else {
        precision > IRR32_PRECISION
    }
}

/// The pipe that job `i` of the `count` a tile decoded in one band runs
/// synthesises into, on an executor of `groups` groups; a job whose pipe
/// the decode has not laid synthesises nothing. Job 0 writes the output
/// and has none.
///
/// A job runs in group `i % groups` ([`Executor::run`]), so the jobs of the
/// output's group come first, in their order, and the lines they pipe stay
/// in the cache the output reads them from; the other jobs follow in
/// theirs, so that a decode on few threads has no fewer pipes for it. With
/// one group that is job `i` into pipe `i - 1`.
fn pipe_of(i: usize, count: usize, groups: usize) -> usize {
    debug_assert!(0 < i && i < count && groups > 0, "a job after the first");
    if i.is_multiple_of(groups) {
        i / groups - 1
    } else {
        // After the output's group's, and the others before it.
        (count - 1) / groups + (i - 1) - (i - 1) / groups
    }
}

/// The coded bytes, or their worth in samples handed out, under which a
/// tile is decoded on its caller's thread alone whatever its executor: a
/// hundred and fifty microseconds or so of decoding on one thread, which
/// readying the decode ahead and handing jobs to other threads would cost
/// more than they save.
const PARALLEL_BYTES: u64 = 3 << 10;

/// The samples a tile's components hand out that take about as long to
/// synthesise and write as a coded byte takes to decode.
const SAMPLES_PER_BYTE: u64 = 128;

/// The coded bytes of a tile's code-blocks worth a thread that decodes
/// them ahead: tens of microseconds of decoding, more than waking a pool's
/// thread for it costs.
const BYTES_PER_WORKER: u64 = 768;

/// The jobs a decode of `req` spreads `tile` over, of the components
/// `lined` it decodes line by line, each handing out its window of
/// `windows`.
///
/// One, the caller's thread alone, on an executor of one thread, and where
/// the bytes the tile's code-blocks take from the layers kept, with the
/// samples the components hand out at [`SAMPLES_PER_BYTE`], come to fewer
/// than [`PARALLEL_BYTES`]: a texture's small decodes then run on the
/// thread that asks for them, and its large ones on the executor.
/// Otherwise the job that writes the output and a worker for each
/// [`BYTES_PER_WORKER`] coded bytes, one at the least, no more than the
/// code-blocks that code any or than the executor's other threads.
///
/// The code-blocks counted are all of the resolutions kept, a region's
/// decode counting those outside it too. The count changes the threads a
/// tile is decoded on, never what it decodes to.
fn tile_jobs(
    tile: &Tile,
    req: &DecodeRequest<'_>,
    lined: impl Iterator<Item = usize> + Clone,
    windows: &[Rect],
) -> usize {
    let threads = req.threads();
    if threads < 2 {
        return 1;
    }
    let others = threads as u64 - 1;
    let layers = req.layers.unwrap_or(u16::MAX);
    let samples: u64 = lined.clone().map(|c| windows[c].area()).sum();
    // Past these the count is at its most, and the rest need not be read.
    let enough = others.saturating_mul(BYTES_PER_WORKER).max(PARALLEL_BYTES);
    let (mut bytes, mut blocks) = (0u64, 0u64);
    'comps: for c in lined {
        let comp = &tile.comps[c];
        let kept = u32::from(comp.levels.saturating_sub(req.reduce));
        for r in comp.res..=comp.res + kept {
            let res = &tile.resolutions[r as usize];
            for b in res.bands..res.bands + u32::from(res.band_count) {
                let band = &tile.bands[b as usize];
                let first = band.blocks as usize;
                let count = band.bw as usize * band.bh as usize;
                for cb in &tile.blocks[first..first + count] {
                    if cb.passes == 0 {
                        continue;
                    }
                    let coded: u64 = tile
                        .block_contributions(cb)
                        .take_while(|k| k.layer < layers)
                        .map(|k| u64::from(k.len))
                        .sum();
                    bytes += coded;
                    blocks += u64::from(coded > 0);
                }
                if bytes >= enough && blocks >= others {
                    break 'comps;
                }
            }
        }
    }
    if bytes.saturating_add(samples / SAMPLES_PER_BYTE) < parallel_bytes() {
        return 1;
    }
    let workers = (bytes / BYTES_PER_WORKER).min(others).min(blocks).max(1);
    1 + workers as usize
}

#[cfg(test)]
thread_local! {
    /// [`PARALLEL_BYTES`] for the decodes a test makes on its thread: none,
    /// so that tiles too small to repay threads are still spread over them,
    /// for tests of what a decode over threads does with them.
    pub(crate) static LEAST_PARALLEL_BYTES: std::cell::Cell<u64> =
        const { std::cell::Cell::new(PARALLEL_BYTES) };
}

/// [`PARALLEL_BYTES`], or what a test asks for in its place.
fn parallel_bytes() -> u64 {
    #[cfg(test)]
    let bytes = LEAST_PARALLEL_BYTES.get();
    #[cfg(not(test))]
    let bytes = PARALLEL_BYTES;
    bytes
}

/// The rows of the top level's code-blocks a tile has at the least where
/// its rows are split into two bands: each band then has rows of its own
/// beside the one the two share.
const BAND_ROWS: u32 = 4;

#[cfg(test)]
thread_local! {
    /// [`BAND_ROWS`] for the decodes a test makes on its thread: fewer, so
    /// that tiles of a few lines are split.
    pub(crate) static LEAST_BAND_ROWS: std::cell::Cell<u32> =
        const { std::cell::Cell::new(BAND_ROWS) };
    /// The tiles the decodes made on this thread have decoded in two
    /// bands, for tests of which are.
    pub(crate) static TILES_IN_BANDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// [`BAND_ROWS`], or what a test asks for in its place.
fn band_rows() -> u32 {
    #[cfg(test)]
    let rows = LEAST_BAND_ROWS.get();
    #[cfg(not(test))]
    let rows = BAND_ROWS;
    rows
}

/// Whether a decode of `req` may split a tile's rows into two bands: where
/// it writes `pixels`, a line of every channel at a time, on an executor
/// whose threads fall into groups that share a cache
/// ([`Executor::groups`]).
fn may_band(req: &DecodeRequest<'_>, pixels: bool) -> bool {
    pixels && req.threads() >= 2 && req.groups() >= 2
}

/// The line of tile `t`'s components at which a decode of `req` over `area`
/// splits the tile's rows into two bands, decoded at once by the jobs of
/// two of its executor's groups, or `None` where it decodes the tile in
/// one band. From the headers alone, so that a decode's budget counts what
/// the second band holds for the tiles that have one.
///
/// A tile is split where the decode may split any ([`may_band`]), every
/// component it decodes hands out the same samples along a line-based
/// path, each subband's code-blocks are high enough that the rows the two
/// bands share are few ([`ahead::edge_rows`]), and the tile has rows
/// enough of them ([`BAND_ROWS`]).
///
/// The line falls halfway down a row of the top level's code-blocks, so
/// that the bands share one such row of each subband there, and not two.
fn band_line(
    cs: &Codestream,
    t: u32,
    p: &TileParams,
    req: &DecodeRequest<'_>,
    comps: &Range<u16>,
    area: Rect,
    pixels: bool,
) -> Option<u32> {
    if !may_band(req, pixels) {
        return None;
    }
    let siz = &cs.siz;
    let n = p.comps.len();
    let rect = siz.tile_rect(t);
    let wanted = |c: usize| (usize::from(comps.start)..usize::from(comps.end)).contains(&c);
    let joins = p.mct && n >= 3 && (0..3).any(wanted);
    // The samples every component hands out, and the lines of them a row
    // of the first component's top code-blocks spans.
    let mut shared = None;
    // The colour transform's path, kept from one of its components to the
    // next.
    let mut joined = Joined::default();
    for c in (0..n).filter(|&c| needs(siz, rect, joins, wanted(c), c)) {
        if tile_path(cs, t, p, req, &wanted, c, &mut joined)? == Path::Deep {
            return None;
        }
        let window = tile_window(siz, rect, c, req.reduce, area);
        let style = &p.comps[c].style;
        let top = style.levels.checked_sub(req.reduce)?;
        let high = |r: u8| ahead::edge_rows(style.block_size(r).1) <= ahead::EDGE as u64;
        if !(0..=top).all(high) {
            return None;
        }
        let ycb = u32::from(style.block_size(top).1);
        let step = if top == 0 { 1u32 } else { 2 }.checked_shl(ycb)?;
        let (first, _) = *shared.get_or_insert((window, step));
        if window != first {
            return None;
        }
    }
    let (window, step) = shared?;
    if u64::from(window.height()) < u64::from(band_rows()) * u64::from(step) {
        return None;
    }
    let half = window.y0 + window.height() / 2;
    let aligned = half / step * step + step / 2;
    let mid = if aligned > window.y0 && aligned < window.y1 {
        aligned
    } else {
        half
    };
    (mid > window.y0 && mid < window.y1).then_some(mid)
}

/// What a decode starts from: the components and the area `req` asks for,
/// and the warnings of the parse, which `data` is checked to be the data of.
fn start(
    cs: &Codestream,
    data: &[u8],
    req: &DecodeRequest<'_>,
) -> Result<(Range<u16>, Rect, Warnings), Error> {
    cs.check_data(data)?;
    let (comps, area) = requested(cs, req)?;
    let mut w = Warnings::new(cs.mode);
    w.extend_from(cs.warnings());
    Ok((comps, area, w))
}

#[cfg(test)]
thread_local! {
    /// Whether decodes on this thread copy each line of pixels out of its
    /// chains and pack it through [`Parts::pixels`], for tests that hold
    /// the packers that read the lines where the chains hold them to that.
    pub(crate) static COPIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether decodes copy each line of pixels out of its chains ([`COPIED`]):
/// never outside tests.
fn copied() -> bool {
    #[cfg(test)]
    return COPIED.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

#[cfg(test)]
thread_local! {
    /// Whether decodes on this thread into 16-bit pixels make planes first,
    /// for tests that hold the pixels made from the lines
    /// ([`Decoder::run_wide`]) to those made of the planes.
    pub(crate) static PLANES_FIRST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether decodes into 16-bit pixels make planes first ([`PLANES_FIRST`]):
/// never outside tests.
fn planes_first() -> bool {
    #[cfg(test)]
    return PLANES_FIRST.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

#[cfg(test)]
thread_local! {
    /// Tiles whose pixels decodes on this thread have written a row of
    /// code-blocks at a time from chains of no level
    /// ([`Parts::pixels_run`]), for tests that compare that with each
    /// line written alone ([`pipeline::LINES_ALONE`]) to show it was
    /// taken.
    pub(crate) static RUNS_WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Tiles whose pixels decodes on this thread have written at once from
    /// levels held whole ([`Parts::pixels_held`]), for the same tests.
    pub(crate) static HELD_WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Pulls a tile's lines through the chains of `parts` into `target`.
fn pull_lines(
    parts: &mut Parts<'_>,
    ctx: &mut Ctx<'_>,
    target: &mut Target<'_>,
    comps: &Range<u16>,
    mct: bool,
) -> Result<(), Error> {
    // What the lines' pulling does beside decoding code-blocks and
    // packing pixels, which enter stages of their own, is the wavelet's.
    let _wavelet = timing::scope(Stage::Wavelet);
    let mut held = Held::new();
    let held = &mut held;
    let rect_of = |parts: &Parts<'_>, c: usize| parts.rect(c);
    match target {
        Target::Pixels { .. } => {
            // Every channel and the colour transform's components, a
            // line of each at a time.
            let first = if mct { 0 } else { usize::from(comps.start) };
            let last = if mct {
                usize::from(comps.end).max(3)
            } else {
                usize::from(comps.end)
            };
            let rect = rect_of(parts, usize::from(comps.start));
            let straight = parts.straight(comps, mct).filter(|_| !copied());
            // Rows handed out a band at a time go into a band of four, a
            // line at a time.
            let banded = ctx.rows.on();
            if let Some(path) = straight
                && !banded
                && parts.runs(path, comps, ctx, held)
            {
                #[cfg(test)]
                RUNS_WRITTEN.set(RUNS_WRITTEN.get() + 1);
                let mut y = rect.y0;
                while y < rect.y1 {
                    y += parts.pixels_run(path, target, comps, mct, y, rect.y1, ctx, held)?;
                }
                return Ok(());
            }
            for y in rect.y0..rect.y1 {
                if let Some(path) = straight {
                    // The first line synthesises each channel; where every
                    // channel's level holds its lines whole, those after it
                    // go out from where they lie, with nothing to work out.
                    if y == rect.y0 + 1
                        && !banded
                        && parts.pixels_held(path, target, comps, mct, y, rect.y1, held)
                    {
                        #[cfg(test)]
                        HELD_WRITTEN.set(HELD_WRITTEN.get() + 1);
                        break;
                    }
                    parts.pixels_straight(path, target, comps, mct, y, ctx, held)?;
                    row_written(target, y)?;
                    continue;
                }
                for c in first..last {
                    parts.pull(c, y, ctx, held)?;
                }
                if mct {
                    parts.colour();
                }
                parts.pixels(target, comps, rect, y)?;
                row_written(target, y)?;
            }
        }
        // Into 16-bit pixels, a channel's line at a time as into its plane.
        Target::Planes(_) | Target::Wide(_) => {
            let groups = if mct { 3 } else { 0 };
            if mct {
                let rect = rect_of(parts, 0);
                for y in rect.y0..rect.y1 {
                    for c in 0..3 {
                        parts.pull(c, y, ctx, held)?;
                    }
                    parts.colour();
                    if let Target::Wide(wide) = target
                        && parts.wide_rgb(wide, comps, rect, y)
                    {
                        continue;
                    }
                    for c in 0..3 {
                        if comps.contains(&(c as u16)) {
                            parts.plane_line(target, c - usize::from(comps.start), c, rect, y);
                        }
                    }
                }
            }
            for c in usize::from(comps.start).max(groups)..usize::from(comps.end) {
                // Not decoded line by line: decoded whole, or not needed.
                if parts.paths[c] == Path::Deep {
                    continue;
                }
                let rect = rect_of(parts, c);
                for y in rect.y0..rect.y1 {
                    parts.pull(c, y, ctx, held)?;
                    parts.plane_line(target, c - usize::from(comps.start), c, rect, y);
                }
            }
        }
    }
    Ok(())
}

/// Lengthens `v` to `k` elements, each made by `f`, where it is shorter.
fn grow<T>(v: &mut Vec<T>, k: usize, f: impl FnMut() -> T) -> Result<(), Error> {
    if v.len() < k {
        v.try_reserve_exact(k - v.len())?;
        v.resize_with(k, f);
    }
    Ok(())
}

/// The samples of `rect`, where they can be held in memory.
fn area_len(rect: Rect) -> Result<usize, Error> {
    usize::try_from(rect.area()).map_err(|_| Error::OutOfMemory)
}

/// Whether component `c` of an image of `n` is its alpha: the second of
/// two and the fourth of four, as pixels of two and four channels have it.
fn alpha_at(n: usize, c: usize) -> bool {
    matches!((n, c), (2, 1) | (4, 3))
}

/// The most pixels the image at the resolution decoded has where the 9/7
/// runs in floating point whatever the request says ([`path_of`]): 32 by
/// 32. With small levels synthesised and packed at once in floating point
/// as in fixed point, decodes to that measured as fast in either, a
/// texture of 32 by 32 among them, and decodes to 64 by 64 2 to 6% slower
/// in floating point.
const SMALL_IMAGE: u64 = 1024;

/// Whether the image at the resolution a decode discarding `reduce` levels
/// gives has at most [`SMALL_IMAGE`] pixels. From the headers alone, as
/// [`path_of`] is, and of the whole image: a small region of a large
/// image, or a small tile of one, keeps fixed point.
fn small_image(siz: &Siz, reduce: u8) -> bool {
    let image = Rect {
        x0: siz.x0,
        y0: siz.y0,
        x1: siz.x1,
        y1: siz.y1,
    };
    rect_at_level(image, reduce.into()).area() <= SMALL_IMAGE
}

/// How a tile-component of parameters `cp` and `precision` bits is
/// synthesised, from the headers alone: its bit-planes are the most any
/// subband it decodes has, the guard bits and its step's exponent less one
/// (E.1), and the region-of-interest shift.
///
/// An `alpha` ([`alpha_at`]) runs the 9/7 in floating point whatever the
/// request says. Fixed point's error, under a code value but alike over a
/// flat area, turns much of a transparent area's 0 into 1 and of an opaque
/// area's 255 into 254, and a mask's cutoff and a check for opacity decide
/// on just those values.
///
/// So does a component a decode synthesises no level of, its lowest
/// resolution alone, and every component of an image that is `small` at
/// the resolution decoded ([`small_image`]). The first goes from
/// dequantisation to the output with nothing between and the second has
/// little to synthesise, and floating point measured no slower for
/// either. Fixed point holds each sample to a 32nd of a code value, and
/// one that lands on a half has lost which side of it floating point's
/// lies: it rounds to the other side about half the time. That put up to
/// three samples in a hundred a code value from floating point's, most of
/// them such halves, and a decode of a texture's first bytes up to 1.8 dB
/// further than floating point's and OpenJPEG's from the whole file's.
///
/// A component this gives fixed point goes to floating point too where its
/// packets, once read, hold data fine enough for fixed point's own error to
/// count ([`Decoder::float_where_fine`]). That is decided from the packets,
/// so a decode's budget counts such a component in both
/// ([`Path::counted_lanes`]).
fn path_of(
    cp: &CompParams,
    precision: u8,
    alpha: bool,
    req: &DecodeRequest<'_>,
    small: bool,
) -> Path {
    if cp.style.reversible {
        // The bit-planes, which decide the 5/3's samples alone.
        let levels = cp.style.levels;
        let top = levels.saturating_sub(req.reduce);
        let planes = (0..=top)
            .flat_map(|r| subbands(levels, r))
            .filter_map(|s| cp.quant.step(s.index, s.level, levels))
            .map(|(eps, _)| cp.quant.mb(eps) + i32::from(cp.roi_shift))
            .max()
            .unwrap_or(0);
        if precision <= NARROW_PRECISION && planes <= REV16_PLANES {
            Path::Rev16
        } else if precision <= REV32_PRECISION && planes <= rev32_planes(top) {
            Path::Rev32
        } else {
            Path::Deep
        }
    } else if precision <= NARROW_PRECISION
        && !req.floating
        && !req.float_planes
        && !alpha
        && cp.style.levels > req.reduce
        && !small
    {
        Path::Irr16
    } else if precision <= IRR32_PRECISION {
        Path::Irr32
    } else {
        Path::Deep
    }
}

/// The quantisation error, in squared code values a sample, under which a
/// component that [`path_of`] gives 16-bit fixed point is synthesised in
/// floating point once its packets are read ([`Decoder::float_where_fine`]),
/// as [`coded_error`] estimates the error its decoded data leaves.
///
/// Fixed point holds a sample to a 32nd of a code value and rounds at every
/// lifting step, which leaves about 0.08 code values RMS in each of a
/// texture's components and up to 0.4 over a flat area. Under data fine
/// enough, that much is a measurable part of a decode's error: whole files
/// of near-lossless textures came out up to 7.7 dB below floating point
/// and OpenJPEG, and a flat colour in six a code value off. Of estimates
/// of 1 and 4, 4 left fewer such decodes in fixed point (of 119 textures
/// coded with the Second Life preset, 2 more than 0.05 dB below OpenJPEG
/// against 8, of 600 hard synthetic images 3 more than 0.1 dB below
/// against 7, and of 2,197 flat colours none off against one), and sent
/// only a few more of the cache's whole textures to floating point (335
/// of 344 against 307).
const FINE_ERROR: f64 = 4.0;

/// The L2 norms of the 9/7's synthesis in one dimension (T.800 F.3.8.2,
/// with K): of a low-pass coefficient through `l` levels, and of a
/// high-pass one of level `l` through it and the `l - 1` levels above, `l`
/// from 0 and from 1 to 10. Each level past those takes the square root of
/// two more of either. A subband's in two dimensions is the product of its
/// two directions'.
const LOW_NORMS: [f64; 11] = [
    1.0, 1.4021, 2.0304, 2.9012, 4.1153, 5.8245, 8.2388, 11.652, 16.4786, 23.3043, 32.9573,
];
const HIGH_NORMS: [f64; 11] = [
    0.0, 0.7213, 0.9835, 1.442, 2.0738, 2.9473, 4.1736, 5.9043, 8.3506, 11.8098, 16.7017,
];

/// The most coefficients a byte of a code-block's data can make
/// significant: each takes a sign, which the arithmetic coder can hardly
/// compress, and so about a bit.
const SIGNIFICANT_PER_BYTE: u64 = 8;

/// The norm in [`LOW_NORMS`] or [`HIGH_NORMS`] of level `l`, past the
/// table's by the square root of two a level.
fn synthesis_norm(norms: &[f64; 11], l: usize) -> f64 {
    let last = norms.len() - 1;
    norms[l.min(last)] * std::f64::consts::SQRT_2.powi(l.saturating_sub(last) as i32)
}

/// An estimate of the error, in squared code values a sample, that the
/// quantisation of what component `c`'s code-blocks of `tile` hold in
/// their first `layers` layers leaves in its samples at the resolution a
/// decode discarding `reduce` levels gives, the component having the
/// region-of-interest shift `roi`; or, as soon as it is known to be, some
/// value at least `cap`. With it, whether any code-block holds data there.
///
/// A code-block whose passes reach bit-plane `p` from the bottom leaves
/// each of its significant coefficients within an interval of its
/// subband's step times `2^p`, and the error of one spread evenly over its
/// interval is that squared over twelve; the synthesis carries it to the
/// samples times its subband's norm squared ([`LOW_NORMS`]). A block's
/// significant coefficients are taken to be as many as its bytes can have
/// given signs to ([`SIGNIFICANT_PER_BYTE`]) where that is fewer than all
/// of them: the encoder found the rest under the step it stopped at, and a
/// block of an image's smooth part, which holds little more than the zeros
/// its bytes describe, takes them to be zero with little error. The
/// blocks' errors are summed and spread over the samples. A block no
/// packet included holds nothing and adds none: the coefficients the
/// encoder sent none of are those it took to be zero.
///
/// It is the error of the data a decode holds, so of a prefix too, and of
/// a decode of fewer layers than the codestream has: what packets are
/// still to come add only to the error of the decode as an estimate of
/// the whole file's, and a prefix whose data is fine, as a texture's later
/// prefixes are, decodes in floating point as the whole file would. Of
/// the 119 textures coded with the Second Life preset, prefixes kept in
/// fixed point whatever their data had stayed more than 0.05 dB below
/// OpenJPEG 2.5.4 against the original in 5 of 116 at 600 bytes (by up to
/// 1.4 dB), 8 of 100 at 2000, 7 of 81 at 8000 and 20 of 118 at half the
/// file. With the shift, a block's planes are its subband's and the
/// shift's, and the background's lowest is the bound.
///
/// Only the layers and resolutions a decode keeps count, which are all a
/// tile read for it holds: a tile an extended codestream kept
/// ([`Codestream::extend`]) holds every layer's passes and every
/// resolution's, and a decode of it gives what a decode of a parse of the
/// same data does. Its later layers once counted, and a decode of its
/// first layer ran in floating point where the parse's kept fixed point.
fn coded_error(tile: &Tile, c: usize, reduce: u8, layers: u16, roi: u8, cap: f64) -> (f64, bool) {
    let res = tile.comp_resolutions(c);
    let Some(top) = tile.comps[c].levels.checked_sub(reduce) else {
        return (f64::INFINITY, false);
    };
    let top = usize::from(top);
    let samples = res[top].rect.area() as f64;
    if samples == 0.0 {
        return (f64::INFINITY, false);
    }
    let cap = cap * samples;
    let mut error = 0.0;
    let mut held = false;
    for (r, rr) in res[..=top].iter().enumerate().rev() {
        // The levels a subband of this resolution is synthesised through.
        let levels = if r == 0 { top } else { top + 1 - r };
        for band in tile.res_bands(rr) {
            let norm = match band.orient {
                Orient::Ll => synthesis_norm(&LOW_NORMS, levels).powi(2),
                Orient::Hl | Orient::Lh => {
                    synthesis_norm(&LOW_NORMS, levels) * synthesis_norm(&HIGH_NORMS, levels)
                }
                Orient::Hh => synthesis_norm(&HIGH_NORMS, levels).powi(2),
            };
            // A coefficient's error, interval by interval, at its step.
            let unit = (band.step * norm).powi(2) / 12.0;
            let planes = band.mb + i32::from(roi);
            for block in tile.band_blocks(band) {
                if block.passes == 0 {
                    continue;
                }
                // The passes and bytes of the layers kept, as the block's
                // decode takes them ([`pipeline::taken`]), but for one the
                // data's end cut short, whose header counts passes its
                // bytes may not decide: a prefix is judged by its whole
                // contributions.
                let (mut passes, mut bytes) = (0u32, 0u64);
                for k in tile
                    .block_contributions(block)
                    .take_while(|k| k.layer < layers)
                    .filter(|k| !k.cut)
                {
                    passes = passes.saturating_add(u32::from(k.passes));
                    bytes += u64::from(k.len);
                }
                if passes == 0 {
                    continue;
                }
                // The cleanup pass of the block's top plane, then three
                // passes a plane.
                let top = planes - 1 - i32::from(block.zero_planes);
                let lowest = (top - (passes - 1).div_ceil(3) as i32).max(0);
                let significant = block.rect.area().min(SIGNIFICANT_PER_BYTE * bytes);
                error += unit * 4f64.powi(lowest) * significant as f64;
                held = true;
                if error >= cap {
                    return (error / samples, held);
                }
            }
        }
    }
    (error / samples, held)
}

/// What the colour transform does in a tile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Transform {
    /// It joins none of the components a decode needs.
    Absent,
    /// It joins the first three.
    Applies,
    /// It would join them, but they differ in their wavelets or their
    /// separation on the reference grid.
    Skipped,
}

/// What the colour transform of a tile of parameters `p` does in a decode,
/// where `joins` says the tile transforms a component the decode asks for
/// and `needed` which components it decodes. The three must share their
/// wavelet and, as T.800 G.2 and G.3 require, their separation on the
/// reference grid (XRsiz and YRsiz). Components of one separation have the
/// same samples in every tile, region and resolution, so that one rectangle
/// lays out all three. Components of others may happen to have them too,
/// where a tile or the image is a sample or so across, and the transform is
/// not applied there either. From the headers alone, so that the budget of
/// a decode resolves the paths its tiles take as they do.
fn transform_in(siz: &Siz, p: &TileParams, joins: bool, needed: &[bool]) -> Transform {
    if !(joins && needed.len() >= 3 && needed[..3].iter().all(|&b| b)) {
        return Transform::Absent;
    }
    // The components' wavelets, not their paths: the deep path runs both.
    let reversible = p.comps[0].style.reversible;
    let same_wavelet = (1..3).all(|c| p.comps[c].style.reversible == reversible);
    let separation = |c: usize| (siz.components[c].dx, siz.components[c].dy);
    let same_separation = (1..3).all(|c| separation(c) == separation(0));
    if same_wavelet && same_separation {
        Transform::Applies
    } else {
        Transform::Skipped
    }
}

/// The path the colour transform runs its three components in, of the
/// paths each would take alone: the widest of them, and floating point
/// rather than fixed point where the components differ in bit depth. Fixed
/// point holds each at its own depth's scale, and the transform joins the
/// samples as they are.
fn joined_path(siz: &Siz, paths: impl Iterator<Item = Path>) -> Path {
    let widest = paths.max().unwrap_or(Path::Deep);
    let depth = |c: usize| siz.components[c].precision;
    if widest == Path::Irr16 && (1..3).any(|c| depth(c) != depth(0)) {
        Path::Irr32
    } else {
        widest
    }
}

/// Gives the colour transform's three components the path the transform
/// runs them all in.
fn widen_paths(siz: &Siz, paths: &mut [Path]) {
    let joined = joined_path(siz, paths[..3].iter().copied());
    paths[..3].fill(joined);
}

/// Whether the decode needs component `c` of tile `rect`. `wanted`
/// says whether the decode outputs it; `joins` says whether the tile's
/// colour transform joins a wanted component, so components 0-2 are all
/// needed. An empty tile-component is needed only in that case.
fn needs(siz: &Siz, rect: Rect, joins: bool, wanted: bool, c: usize) -> bool {
    let comp = siz.components[c];
    let samples_none = component_rect(rect, comp.dx.into(), comp.dy.into()).is_empty();
    (joins && c < 3) || wanted && !samples_none
}

/// A component whose lines come through no pipe.
const NO_PIPE: u32 = u32::MAX;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a decode hands one of its jobs, or that job hands back, through
/// the closure every job shares: an output's state and its result.
///
/// It is made for each decode, so it is an [`RwLock`], which the standard
/// library builds without allocating on every system. A [`Mutex`] is built
/// on pthreads on Apple's systems, where each allocates its pthread lock
/// when first taken ([`ahead::LOCK_BYTES`]), and one made for each decode
/// would allocate in every decode over threads.
struct Slot<T>(RwLock<Option<T>>);

impl<T> Slot<T> {
    fn new(value: Option<T>) -> Self {
        Self(RwLock::new(value))
    }

    /// The value, leaving none.
    fn take(&self) -> Option<T> {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn put(&self, value: T) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(value);
    }

    fn into_inner(self) -> Option<T> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What `m` holds, of which the caller has the only hold.
fn own<T>(m: &mut Mutex<T>) -> &mut T {
    m.get_mut().unwrap_or_else(PoisonError::into_inner)
}

/// What a chain of component `c` of `tile`, of parameters `p`, is laid out
/// for in a decode discarding `reduce` levels: to hand out `window` of the
/// resolution decoded.
fn setup<'t>(
    cs: &Codestream,
    p: &TileParams,
    tile: &'t Tile,
    reduce: u8,
    c: usize,
    window: Rect,
) -> Setup<'t> {
    let cp = &p.comps[c];
    Setup {
        tile,
        comp: c,
        top: tile.comps[c].levels - reduce,
        window,
        precision: cs.siz.components[c].precision,
        roi: cp.roi_shift,
        style: cp.style.block_style,
    }
}

/// Lays `chain` out for the tile-component of `s`, giving the samples it
/// hands out.
fn lay_chain<T: Lane>(
    chain: &mut Mutex<Chain<T>>,
    s: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
) -> Result<Rect, Error> {
    let chain = own(chain);
    chain.setup(s, ops, fixed)?;
    Ok(chain.window())
}

/// The pipes of a tile being decoded over threads; dropped, it ends them,
/// so that no helper waits at one after the output thread has gone.
struct Closing<'a> {
    pipes16: &'a [Pipe<i16>],
    pipes32: &'a [Pipe<i32>],
    pipes_f: &'a [Pipe<f32>],
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.pipes16.iter().for_each(Pipe::close);
        self.pipes32.iter().for_each(Pipe::close);
        self.pipes_f.iter().for_each(Pipe::close);
    }
}

/// The chains and line buffers of a tile being decoded line by line, as
/// the thread that writes its lines out sees them.
struct Parts<'d> {
    level: Level,
    chains16: &'d [Mutex<Chain<i16>>],
    chains32: &'d [Mutex<Chain<i32>>],
    chains_f: &'d [Mutex<Chain<f32>>],
    /// The pipe each component's lines come through, or [`NO_PIPE`].
    slots: &'d [u32],
    pipes16: &'d [Pipe<i16>],
    pipes32: &'d [Pipe<i32>],
    pipes_f: &'d [Pipe<f32>],
    taps16: &'d mut [Tap<i16>],
    taps32: &'d mut [Tap<i32>],
    taps_f: &'d mut [Tap<f32>],
    lines16: &'d mut [Vec<i16>],
    lines32: &'d mut [Vec<i32>],
    lines_f: &'d mut [Vec<f32>],
    bytes: &'d mut [Vec<u8>],
    /// Each component's path: [`Path::Deep`] for one whose lines it does
    /// not pull, decoded whole or not needed ([`Decoder::paths`]).
    paths: &'d [Path],
    /// The samples each component's chain hands out.
    windows: &'d [Rect],
}

/// The chains of the components whose lines no pipe gives, each locked once
/// for every line of a tile the output takes rather than once a line: while
/// a tile is decoded only the output's job reads such a chain. Those of the
/// first [`MAX_CHANNELS`] components, or channels; any past them are locked
/// a line at a time.
struct Held<'d> {
    i16: [Option<MutexGuard<'d, Chain<i16>>>; MAX_CHANNELS],
    i32: [Option<MutexGuard<'d, Chain<i32>>>; MAX_CHANNELS],
    f32: [Option<MutexGuard<'d, Chain<f32>>>; MAX_CHANNELS],
}

impl Held<'_> {
    fn new() -> Self {
        Self {
            i16: [const { None }; MAX_CHANNELS],
            i32: [const { None }; MAX_CHANNELS],
            f32: [const { None }; MAX_CHANNELS],
        }
    }
}

fn copy_line<T: Lane>(dst: &mut Vec<T>, src: &[T]) -> Result<(), Error> {
    clear_for(dst, src.len())?;
    dst.extend_from_slice(src);
    Ok(())
}

/// Copies line `y` of a component into `out`: from its pipe's tap, where
/// a job of its own synthesises it, or from its chain, through the lock
/// `held` keeps on it ([`Held`]) where there is one.
fn pull_line<'d, T: Lane>(
    chain: &'d Mutex<Chain<T>>,
    held: Option<&mut Option<MutexGuard<'d, Chain<T>>>>,
    piped: Option<(&Pipe<T>, &mut Tap<T>)>,
    ops: &Ops<T>,
    y: u32,
    ctx: &mut Ctx<'_>,
    out: &mut Vec<T>,
) -> Result<(), Error> {
    match (piped, held) {
        (Some((pipe, tap)), _) => copy_line(out, tap.line(pipe, chain, ops, y, ctx)?),
        (None, Some(held)) => copy_line(
            out,
            held.get_or_insert_with(|| lock(chain)).line(y, ops, ctx)?,
        ),
        (None, None) => copy_line(out, lock(chain).line(y, ops, ctx)?),
    }
}

/// Line `y` of each of `chains`, a channel's each, where the channel's
/// chain holds it or its pipe's tap does: `slots` gives each channel's
/// pipe, which rise with the channels. `held` keeps the chains read in
/// place for as long as the lines are, and from one line to the next
/// ([`Held`]). The channels of `skip`, bit `k` for channel `k`, are left
/// as they are: those whose lines are of the other type.
#[expect(
    clippy::too_many_arguments,
    reason = "a line's sources for each channel, grouped by no other call"
)]
fn straight_rows<'h, 'g: 'h, T: Lane>(
    rows: &mut [&'h [T]],
    held: &'h mut [Option<MutexGuard<'g, Chain<T>>>],
    chains: &'g [Mutex<Chain<T>>],
    slots: &[u32],
    pipes: &[Pipe<T>],
    taps: &'h mut [Tap<T>],
    ops: &Ops<T>,
    y: u32,
    ctx: &mut Ctx<'_>,
    skip: u32,
) -> Result<(), Error> {
    let mut taps = taps.iter_mut().enumerate();
    let channels = rows.iter_mut().zip(held).zip(chains.iter().zip(slots));
    for (k, ((row, held), (chain, &slot))) in channels.enumerate() {
        if skip >> k & 1 != 0 {
            continue;
        }
        *row = if slot == NO_PIPE {
            let chain = held.get_or_insert_with(|| lock(chain));
            // A line of a level held whole, once synthesised, is read where
            // it lies.
            if chain.holds_line(y) {
                chain.held_line(y).unwrap_or_default()
            } else {
                chain.line(y, ops, ctx)?
            }
        } else {
            let h = slot as usize;
            let (_, tap) = taps
                .find(|(i, _)| *i == h)
                .expect("the channels' pipes rise with the channels");
            tap.line(&pipes[h], chain, ops, y, ctx)?
        };
    }
    Ok(())
}

/// The lines from line `y` on of each of `chains`, chains of no level whose
/// lines no pipe gives, a channel's each, as [`Chain::lines`] gives them:
/// `held` keeps the chains read in place for as long as the lines are, and
/// from one line to the next ([`Held`]). Gives how many lines every channel
/// has from `y` on. The channels of `skip` are left as they are, as
/// [`straight_rows`] leaves them.
fn run_lines<'h, 'g: 'h, T: Lane>(
    lines: &mut [Lines<'h, T>],
    held: &'h mut [Option<MutexGuard<'g, Chain<T>>>],
    chains: &'g [Mutex<Chain<T>>],
    ops: &Ops<T>,
    y: u32,
    ctx: &mut Ctx<'_>,
    skip: u32,
) -> Result<u32, Error> {
    let mut count = u32::MAX;
    for (k, ((lines, held), chain)) in lines.iter_mut().zip(held).zip(chains).enumerate() {
        if skip >> k & 1 != 0 {
            continue;
        }
        *lines = held.get_or_insert_with(|| lock(chain)).lines(y, ops, ctx)?;
        count = count.min(lines.count());
    }
    Ok(count)
}

/// Hands out the band of rows that row `y` of a target of pixels ends,
/// where the decode hands its rows out a band at a time ([`crate::rows`]):
/// its rows, the last `y`, from the band's first, and the target goes on
/// to the next band. Nothing otherwise.
#[inline(always)]
#[cfg_attr(
    not(feature = "rows"),
    expect(
        clippy::unnecessary_wraps,
        reason = "the form the `rows` feature's takes"
    )
)]
fn row_written(target: &mut Target<'_>, y: u32) -> Result<(), Error> {
    #[cfg(feature = "rows")]
    if let Target::Pixels {
        out,
        stride,
        height,
        y0,
        skip,
        rows,
        ..
    } = target
        && rows.on()
    {
        let next = y - *y0 + 1;
        if next.is_multiple_of(crate::rows::BAND) || next == *height {
            let top = (next - 1) / crate::rows::BAND * crate::rows::BAND;
            rows.base(top, next - top, out, *stride)?;
            *skip = next as usize;
        }
    }
    #[cfg(not(feature = "rows"))]
    let _ = (target, y);
    Ok(())
}

/// Where lines of pixels lie in a target's bytes: `count` lines of `width`
/// pixels of `channels`, the first line's first byte at `first` and each
/// line's `step` bytes on from the one before's, back where the lines are
/// written last first.
#[derive(Clone, Copy, Debug)]
struct PixelLines {
    first: usize,
    step: isize,
    count: usize,
    width: usize,
    channels: usize,
}

impl PixelLines {
    /// Whether the lines follow one another with nothing between: several
    /// of them, written first first.
    fn joins(&self) -> bool {
        self.count > 1 && self.step == (self.width * self.channels) as isize
    }

    /// The lines as one, where they [join](Self::joins).
    fn joined(self) -> Self {
        Self {
            step: 0,
            count: 1,
            width: self.width * self.count,
            ..self
        }
    }

    /// The bytes of line `k` in `out`.
    fn of<'o>(&self, out: &'o mut [u8], k: usize) -> &'o mut [u8] {
        let start = self.first.wrapping_add_signed(self.step * k as isize);
        &mut out[start..start + self.width * self.channels]
    }
}

/// Whether the first `count` lines of each of `lines` but those of `skip`,
/// of `width` samples, follow one another with nothing between
/// ([`Lines::joined`]), so that [`join`] makes them one line.
fn joinable<T>(lines: &[Lines<'_, T>], count: u32, width: usize, skip: u32) -> bool {
    let mut each = lines
        .iter()
        .enumerate()
        .filter(|&(k, _)| skip >> k & 1 == 0);
    each.all(|(_, l)| l.joined(count, width).is_some())
}

/// Makes the first `count` lines of each of `lines` but those of `skip`,
/// of `width` samples, one line of them all, where they are
/// [`joinable`]. Packed as one, the lines of a texture's lowest subband
/// take a vector's work where each took a vector's and a line's.
fn join<T>(lines: &mut [Lines<'_, T>], count: u32, width: usize, skip: u32) {
    for (k, l) in lines.iter_mut().enumerate() {
        if skip >> k & 1 == 0
            && let Some(joined) = l.joined(count, width)
        {
            *l = Lines::one(joined);
        }
    }
}

/// Lines `y` to `y + count` of `rect` in a target of pixels of `channels`,
/// or of RGBA where it widens them: the target's bytes and where the lines
/// lie in them, as [`pixel_row`] finds each; `None` for a target of
/// planes.
fn pixel_lines<'t>(
    target: &'t mut Target<'_>,
    channels: usize,
    rect: Rect,
    y: u32,
    count: u32,
) -> Option<(&'t mut [u8], PixelLines)> {
    let Target::Pixels {
        out,
        stride,
        height,
        x0,
        y0,
        flip,
        skip,
        rgba,
        ..
    } = target
    else {
        return None;
    };
    let channels = if *rgba { 4 } else { channels };
    let row = output::flip_row((y - *y0) as usize, *height as usize, *flip);
    let first = (row - *skip) * *stride + (rect.x0 - *x0) as usize * channels;
    // A row's bytes, which no buffer holds more of than `isize::MAX`.
    let step = *stride as isize;
    let at = PixelLines {
        first,
        step: if *flip { -step } else { step },
        count: count as usize,
        width: rect.width() as usize,
        channels,
    };
    Some((&mut **out, at))
}

/// Whether a channel's lines held whole, `rows`, are the lines of `rect`,
/// laid out as [`vector::Level16`] reads them, and as every channel's
/// before it: rows of their own samples, of which as many are even as
/// `evens` holds, which takes the first channel's.
fn laid_alike<T>(rows: &HeldRows<'_, T>, rect: Rect, evens: &mut Option<usize>) -> bool {
    let width = rect.width() as usize;
    let own = rows.lines == (rect.y0..rect.y1) && rows.width == width && rows.stride == width;
    own && *evens.get_or_insert(rows.evens) == rows.evens
}

/// Each of `chains`' lines held whole ([`Chain::held_rows`]), where every
/// one holds the lines of `rect`, however it lays them out.
fn held_lines<'h, T: Lane>(
    chains: &'h [Option<MutexGuard<'_, Chain<T>>>],
    rect: Rect,
) -> Option<[Option<HeldRows<'h, T>>; MAX_CHANNELS]> {
    let mut held = [const { None }; MAX_CHANNELS];
    for (h, chain) in held.iter_mut().zip(chains) {
        let rows = chain.as_ref()?.held_rows()?;
        if rows.lines != (rect.y0..rect.y1) || rows.width != rect.width() as usize {
            return None;
        }
        *h = Some(rows);
    }
    Some(held)
}

/// The bytes of line `y` of `rect` in a target of pixels of `channels`,
/// or of RGBA where it widens them, or `None` for a target of planes.
fn pixel_row<'t>(
    target: &'t mut Target<'_>,
    channels: usize,
    rect: Rect,
    y: u32,
) -> Option<&'t mut [u8]> {
    let Target::Pixels {
        out,
        stride,
        height,
        x0,
        y0,
        flip,
        skip,
        rgba,
        ..
    } = target
    else {
        return None;
    };
    let channels = if *rgba { 4 } else { channels };
    let row = output::flip_row((y - *y0) as usize, *height as usize, *flip);
    let start = (row - *skip) * *stride + (rect.x0 - *x0) as usize * channels;
    Some(&mut out[start..start + rect.width() as usize * channels])
}

impl<'d> Parts<'d> {
    fn rect(&self, c: usize) -> Rect {
        self.windows[c]
    }

    fn ops16(&self, c: usize) -> &'static Ops<i16> {
        if self.paths[c] == Path::Rev16 {
            &pipeline::REV_I16
        } else {
            &pipeline::IRR_I16
        }
    }

    /// Pulls line `y` of component `c` into its line buffer.
    fn pull(
        &mut self,
        c: usize,
        y: u32,
        ctx: &mut Ctx<'_>,
        held: &mut Held<'d>,
    ) -> Result<(), Error> {
        let h = self.slots[c] as usize;
        let piped = self.slots[c] != NO_PIPE;
        let (chains16, chains32, chains_f) = (self.chains16, self.chains32, self.chains_f);
        match self.paths[c] {
            Path::Rev16 | Path::Irr16 => {
                let ops = self.ops16(c);
                let piped = piped.then(|| (&self.pipes16[h], &mut self.taps16[h]));
                let held = held.i16.get_mut(c);
                pull_line(&chains16[c], held, piped, ops, y, ctx, &mut self.lines16[c])?;
            }
            Path::Rev32 => {
                let ops = &pipeline::REV_I32;
                let piped = piped.then(|| (&self.pipes32[h], &mut self.taps32[h]));
                let held = held.i32.get_mut(c);
                pull_line(&chains32[c], held, piped, ops, y, ctx, &mut self.lines32[c])?;
            }
            Path::Irr32 => {
                let ops = &pipeline::IRR_F32;
                let piped = piped.then(|| (&self.pipes_f[h], &mut self.taps_f[h]));
                let held = held.f32.get_mut(c);
                pull_line(&chains_f[c], held, piped, ops, y, ctx, &mut self.lines_f[c])?;
            }
            Path::Deep => {}
        }
        Ok(())
    }

    /// The inverse colour transform on the first three components' lines.
    fn colour(&mut self) {
        let _pack = timing::scope(Stage::Pack);
        match self.paths[0] {
            Path::Rev16 | Path::Irr16 => {
                let [a, b, c, ..] = &mut *self.lines16 else {
                    return;
                };
                if self.paths[0] == Path::Rev16 {
                    vector::rct_i16(self.level, a, b, c);
                } else {
                    vector::ict_i16(self.level, a, b, c);
                }
            }
            Path::Rev32 => {
                if let [a, b, c, ..] = &mut *self.lines32 {
                    vector::rev32::rct_i32(self.level, a, b, c);
                }
            }
            Path::Irr32 => {
                if let [a, b, c, ..] = &mut *self.lines_f {
                    vector::ict_f32(self.level, a, b, c);
                }
            }
            Path::Deep => {}
        }
    }

    /// The path the channels of `comps` share, where a line of each can go
    /// from its chain into the pixels with no copy between.
    ///
    /// That is where one vector packer takes every channel, and the colour
    /// transform, where there is one, joins the first three of them and no
    /// component besides. Channels in floating point beside channels in
    /// fixed point ([`path_of`]) go with them in fixed point, as
    /// [`Self::floats`] says: an alpha after the three the colour transform
    /// joins, and where none joins them, any of them, which is how a
    /// component judged alone ([`Decoder::float_where_fine`]) mixes them.
    fn straight(&self, comps: &Range<u16>, mct: bool) -> Option<Path> {
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        let channels = self.paths.get(first..last)?;
        if channels.len() > MAX_CHANNELS {
            return None;
        }
        let irr = channels
            .iter()
            .all(|p| matches!(p, Path::Irr16 | Path::Irr32));
        let path = if !mct && irr && channels.contains(&Path::Irr16) {
            Path::Irr16
        } else {
            *channels.first()?
        };
        let packed = matches!(path, Path::Irr32 | Path::Irr16 | Path::Rev16);
        let floats = self.floats(path, first, last);
        let shared = (0..channels.len()).all(|k| channels[k] == path || floats >> k & 1 != 0);
        // Through the colour transform, the last channel alone.
        let alone = !mct || floats >> (channels.len() - 1) << (channels.len() - 1) == floats;
        let joined = !mct || (first == 0 && channels.len() >= 3);
        (packed && shared && alone && joined).then_some(path)
    }

    /// The channels `first` to `last`, of a run packed along `path`, that
    /// are in floating point among channels in fixed point, bit `k` for
    /// channel `first + k`: their lines are made the fixed point's
    /// ([`vector::f32_as_fix`]) to be packed with theirs, which gives the
    /// bytes each gives on its own.
    fn floats(&self, path: Path, first: usize, last: usize) -> u32 {
        if path != Path::Irr16 || last - first > MAX_CHANNELS {
            return 0;
        }
        let channels = self.paths[first..last].iter().enumerate();
        channels
            .filter(|&(_, &p)| p == Path::Irr32)
            .fold(0, |m, (k, _)| m | 1 << k)
    }

    /// Pulls line `y` of each channel and writes the lines into the pixels
    /// from where their chains hold them, through the colour transform
    /// where `mct`, along the `path` that [`straight`](Self::straight) gave.
    #[expect(
        clippy::too_many_arguments,
        reason = "a line's request and the locks kept for the tile's lines"
    )]
    fn pixels_straight(
        &mut self,
        path: Path,
        target: &mut Target<'_>,
        comps: &Range<u16>,
        mct: bool,
        y: u32,
        ctx: &mut Ctx<'_>,
        held: &mut Held<'d>,
    ) -> Result<(), Error> {
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        let channels = last - first;
        let rect = self.rect(first);
        let width = rect.width() as usize;
        let level = self.level;
        let slots = &self.slots[first..last];
        // The locks kept by channel: a tile's lines all take the same.
        let (chains16, chains_f) = (self.chains16, self.chains_f);
        if path == Path::Irr32 {
            let mut rows: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            straight_rows(
                &mut rows[..channels],
                &mut held.f32[..channels],
                &chains_f[first..last],
                slots,
                self.pipes_f,
                self.taps_f,
                &pipeline::IRR_F32,
                y,
                ctx,
                0,
            )?;
            let rgba = target.rgba();
            let Some(dst) = pixel_row(target, channels, rect, y) else {
                return Ok(());
            };
            pack_lines_f32(level, (mct, rgba), dst, &rows[..channels], width);
            return Ok(());
        }
        let ops = self.ops16(first);
        let floats = self.floats(path, first, last);
        let mut rows: [&[i16]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
        straight_rows(
            &mut rows[..channels],
            &mut held.i16[..channels],
            &chains16[first..last],
            slots,
            self.pipes16,
            self.taps16,
            ops,
            y,
            ctx,
            floats,
        )?;
        if floats != 0 {
            let mut float: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            straight_rows(
                &mut float[..channels],
                &mut held.f32[..channels],
                &chains_f[first..last],
                slots,
                self.pipes_f,
                self.taps_f,
                &pipeline::IRR_F32,
                y,
                ctx,
                !floats,
            )?;
            // A conversion, as `pixels_run`'s packer makes in itself.
            let _pack = timing::scope(Stage::Pack);
            for (k, line) in self.lines16[first..last].iter_mut().enumerate() {
                if floats >> k & 1 != 0 {
                    clear_for(line, width)?;
                    line.resize(width, 0);
                    vector::f32_as_fix(level, line, &float[k][..width]);
                    rows[k] = line;
                }
            }
        }
        let rgba = target.rgba();
        let Some(dst) = pixel_row(target, channels, rect, y) else {
            return Ok(());
        };
        pack_lines16(level, path, (mct, rgba), dst, &rows[..channels], width);
        Ok(())
    }

    /// Writes lines `y` to `end`, the last, of each channel into the
    /// pixels, as [`pixels_straight`](Self::pixels_straight) writes each,
    /// where every channel's chain holds them in a level held whole and
    /// synthesised and no pipe gives them ([`Chain::held_rows`]), of whole
    /// vectors ([`vector::pack_level`], and [`vector::pack_level_f32`] in
    /// floating point); gives whether it wrote them. The
    /// lines are read where they lie through the locks `held` keeps, which a
    /// line before them took: they need no code-block decoded, and no check
    /// of where a chain stands, which for each line of each channel, with
    /// the packer's own costs for each line, cost more than packing the line.
    #[expect(
        clippy::too_many_arguments,
        reason = "a run of lines' request and the locks kept for the tile's lines"
    )]
    fn pixels_held(
        &mut self,
        path: Path,
        target: &mut Target<'_>,
        comps: &Range<u16>,
        mct: bool,
        y: u32,
        end: u32,
        held: &Held<'d>,
    ) -> bool {
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        let channels = last - first;
        let piped = self.slots[first..last].iter().any(|&s| s != NO_PIPE);
        let rect = self.rect(first);
        let width = rect.width() as usize;
        let packed = width.is_multiple_of(16) && width <= vector::LEVEL_WIDTH;
        let lines = y < end && end == rect.y1 && !pipeline::lines_alone();
        // The level packers write pixels of the channels as they are: RGBA
        // of fewer channels is written a line at a time.
        if piped || !lines || target.rgba() {
            return false;
        }
        if !packed {
            return self.pixels_held_lines(path, target, (first, last), mct, (rect, y, end), held);
        }
        if path == Path::Irr32 {
            return self.pixels_held_f32(target, channels, mct, (rect, y, end), held);
        }
        let floats = self.floats(path, first, last);
        // Each channel's lines as its level lays them out, every channel's
        // alike: rows of whole vectors, one after another.
        let mut evens = None;
        let mut lines = vector::Level16 {
            rows: [&[]; MAX_CHANNELS],
            floats: [&[]; MAX_CHANNELS],
            float: floats,
            channels,
            width,
            y0: rect.y0,
            lines: rect.height() as usize,
            evens: 0,
        };
        for k in 0..channels {
            if floats >> k & 1 == 0 {
                match held.i16[k].as_ref().and_then(|c| c.held_rows()) {
                    Some(rows) if laid_alike(&rows, rect, &mut evens) => {
                        lines.rows[k] = rows.samples;
                    }
                    _ => return false,
                }
            } else {
                match held.f32[k].as_ref().and_then(|c| c.held_rows()) {
                    Some(rows) if laid_alike(&rows, rect, &mut evens) => {
                        lines.floats[k] = rows.samples;
                    }
                    _ => return false,
                }
            }
        }
        lines.evens = evens.unwrap_or(0);
        let Some((out, at)) = pixel_lines(target, channels, rect, y, end - y) else {
            return false;
        };
        let packer = match path {
            Path::Irr16 if floats != 0 => vector::Packer::FixFloat,
            Path::Irr16 => vector::Packer::Fix,
            _ => vector::Packer::Int,
        };
        let place = (at.first, at.step);
        let _pack = timing::scope(Stage::Pack);
        vector::pack_level(self.level, (packer, mct), out, place, &lines, y);
        true
    }

    /// [`pixels_held`](Self::pixels_held) for `channels` in floating point:
    /// lines `y` to `end`, the last, of `rect`, each channel's as its level
    /// holds them whole, packed as [`vector::pack_f32`] packs each
    /// ([`vector::pack_level_f32`]); gives whether it wrote them.
    fn pixels_held_f32(
        &self,
        target: &mut Target<'_>,
        channels: usize,
        mct: bool,
        (rect, y, end): (Rect, u32, u32),
        held: &Held<'d>,
    ) -> bool {
        let mut evens = None;
        let mut rows: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
        for (r, chain) in rows.iter_mut().zip(&held.f32[..channels]) {
            match chain.as_ref().and_then(|c| c.held_rows()) {
                Some(rows) if laid_alike(&rows, rect, &mut evens) => *r = rows.samples,
                _ => return false,
            }
        }
        let lines = vector::LevelF32 {
            rows,
            channels,
            width: rect.width() as usize,
            y0: rect.y0,
            lines: rect.height() as usize,
            evens: evens.unwrap_or(0),
        };
        let Some((out, at)) = pixel_lines(target, channels, rect, y, end - y) else {
            return false;
        };
        let _pack = timing::scope(Stage::Pack);
        vector::pack_level_f32(self.level, mct, out, (at.first, at.step), &lines, y);
        true
    }

    /// [`pixels_held`](Self::pixels_held) of lines the level packers do not
    /// take, of a width no whole number of vectors, as of a texture a few
    /// samples wide: lines `y` to `end`, the last, of `rect` in the channels
    /// `first` to `last`, each line packed as
    /// [`pixels_straight`](Self::pixels_straight) packs it, by the same
    /// kernel, from where each channel's level holds it
    /// ([`HeldRows::line`]), with no call on a chain a line. Not where
    /// channels in floating point go with channels in fixed point. Gives
    /// whether it wrote them. Out of line, so that `pixels_held`'s code for
    /// the level packers is as it was.
    #[inline(never)]
    fn pixels_held_lines(
        &self,
        path: Path,
        target: &mut Target<'_>,
        (first, last): (usize, usize),
        mct: bool,
        (rect, y, end): (Rect, u32, u32),
        held: &Held<'d>,
    ) -> bool {
        let channels = last - first;
        let width = rect.width() as usize;
        let level = self.level;
        if self.floats(path, first, last) != 0 || pixel_row(target, channels, rect, y).is_none() {
            return false;
        }
        let _pack = timing::scope(Stage::Pack);
        if path == Path::Irr32 {
            let Some(chans) = held_lines(&held.f32[..channels], rect) else {
                return false;
            };
            for y in y..end {
                let mut rows: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
                for (r, c) in rows.iter_mut().zip(&chans[..channels]) {
                    *r = c.as_ref().map_or(&[], |c| c.line(y));
                }
                let (Some(dst), rows) = (pixel_row(target, channels, rect, y), &rows[..channels])
                else {
                    break;
                };
                if mct {
                    vector::ict_pack_f32(level, dst, rows, width);
                } else {
                    vector::pack_f32(level, dst, rows, width);
                }
            }
            return true;
        }
        let Some(chans) = held_lines(&held.i16[..channels], rect) else {
            return false;
        };
        for y in y..end {
            let mut rows: [&[i16]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            for (r, c) in rows.iter_mut().zip(&chans[..channels]) {
                *r = c.as_ref().map_or(&[], |c| c.line(y));
            }
            let (Some(dst), rows) = (pixel_row(target, channels, rect, y), &rows[..channels])
            else {
                break;
            };
            match (path, mct) {
                (Path::Irr16, true) => vector::ict_pack_fix(level, dst, rows, width),
                (Path::Irr16, false) => vector::pack_fix(level, dst, rows, width),
                (_, true) => vector::rct_pack_i16(level, dst, rows, width),
                (_, false) => vector::pack_i16(level, dst, rows, width),
            }
        }
        true
    }

    /// Whether every channel of `comps` comes from a chain of no level
    /// whose lines no pipe gives, its code-blocks decoded here, not ahead:
    /// its lines then come a row of code-blocks at a time
    /// ([`pixels_run`](Self::pixels_run)). So it is where a decode keeps a
    /// texture's lowest subband alone, as a viewer's first look at a
    /// texture does.
    fn runs(&self, path: Path, comps: &Range<u16>, ctx: &Ctx<'_>, held: &mut Held<'d>) -> bool {
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        let piped = self.slots[first..last].iter().any(|&s| s != NO_PIPE);
        if ctx.ahead.is_some() || piped || pipeline::lines_alone() {
            return false;
        }
        // The chains as the lines take them, by channel ([`Held`]).
        let (chains16, chains_f) = (self.chains16, self.chains_f);
        let none16 = |k: usize, held: &mut Held<'d>| {
            held.i16[k]
                .get_or_insert_with(|| lock(&chains16[first + k]))
                .levels()
                == 0
        };
        let none_f = |k: usize, c: usize, held: &mut Held<'d>| {
            held.f32[k]
                .get_or_insert_with(|| lock(&chains_f[c]))
                .levels()
                == 0
        };
        let channels = last - first;
        if path == Path::Irr32 {
            return (0..channels).all(|k| none_f(k, first + k, held));
        }
        let floats = self.floats(path, first, last);
        (0..channels).all(|k| {
            if floats >> k & 1 == 0 {
                none16(k, held)
            } else {
                none_f(k, first + k, held)
            }
        })
    }

    /// Pulls line `y` of each channel and writes the lines into the pixels,
    /// as [`pixels_straight`](Self::pixels_straight) does, of channels that
    /// [run](Self::runs); and with it the lines after it, before line
    /// `end`, that every channel's chain holds where they lie
    /// ([`Chain::lines`]). Gives how many lines it wrote.
    ///
    /// Those later lines are what pulling each in turn would give: no
    /// code-block is decoded for them, and no line of a chain changes until
    /// it is next asked for one. Where every channel's lines follow one
    /// another with nothing between, and the pixels' lines too, they are
    /// packed as one line ([`join`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "a line's request and the locks kept for the tile's lines"
    )]
    fn pixels_run(
        &mut self,
        path: Path,
        target: &mut Target<'_>,
        comps: &Range<u16>,
        mct: bool,
        y: u32,
        end: u32,
        ctx: &mut Ctx<'_>,
        held: &mut Held<'d>,
    ) -> Result<u32, Error> {
        let (first, last) = (usize::from(comps.start), usize::from(comps.end));
        let channels = last - first;
        let rect = self.rect(first);
        let width = rect.width() as usize;
        let level = self.level;
        let (chains16, chains_f) = (self.chains16, self.chains_f);
        if path == Path::Irr32 {
            let mut lines = [Lines::one(&[]); MAX_CHANNELS];
            let held = &mut held.f32[..channels];
            let ops = &pipeline::IRR_F32;
            let count = run_lines(
                &mut lines[..channels],
                held,
                &chains_f[first..last],
                ops,
                y,
                ctx,
                0,
            )?
            .min(end - y);
            let rgba = target.rgba();
            let Some((out, mut at)) = pixel_lines(target, channels, rect, y, count) else {
                return Ok(count);
            };
            if at.joins() && joinable(&lines[..channels], count, width, 0) {
                join(&mut lines[..channels], count, width, 0);
                at = at.joined();
            }
            for k in 0..at.count {
                let mut rows: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
                for (r, channel) in rows.iter_mut().zip(&lines[..channels]) {
                    *r = channel.line(k);
                }
                let (dst, rows) = (at.of(out, k), &rows[..channels]);
                pack_lines_f32(level, (mct, rgba), dst, rows, at.width);
            }
            return Ok(count);
        }
        let ops = self.ops16(first);
        let floats = self.floats(path, first, last);
        let mut lines = [Lines::one(&[]); MAX_CHANNELS];
        let held16 = &mut held.i16[..channels];
        let chains = &chains16[first..last];
        let mut count = run_lines(&mut lines[..channels], held16, chains, ops, y, ctx, floats)?;
        let mut float = [Lines::one(&[]); MAX_CHANNELS];
        if floats != 0 {
            let held = &mut held.f32[..channels];
            let chains = &chains_f[first..last];
            let ops = &pipeline::IRR_F32;
            let floated = run_lines(&mut float[..channels], held, chains, ops, y, ctx, !floats)?;
            count = count.min(floated);
            // The lines the channels in floating point are made the fixed
            // point's in a line at a time
            // ([`pixels_straight`](Self::pixels_straight)), which the
            // packer of runs makes them in itself: kept at the line's width
            // as there, so that what the decoder keeps, and its later
            // decodes count, is the same either way.
            for (k, kept) in self.lines16[first..last].iter_mut().enumerate() {
                if floats >> k & 1 != 0 {
                    clear_for(kept, width)?;
                    kept.resize(width, 0);
                }
            }
        }
        let count = count.min(end - y);
        let rgba = target.rgba();
        let Some((out, mut at)) = pixel_lines(target, channels, rect, y, count) else {
            return Ok(count);
        };
        if at.joins()
            && joinable(&lines[..channels], count, width, floats)
            && joinable(&float[..channels], count, width, !floats)
        {
            join(&mut lines[..channels], count, width, floats);
            join(&mut float[..channels], count, width, !floats);
            at = at.joined();
        }
        for k in 0..at.count {
            let dst = at.of(out, k);
            if floats != 0 {
                let mut mixed = [vector::Line::Fix(&[]); MAX_CHANNELS];
                for (c, m) in mixed[..channels].iter_mut().enumerate() {
                    *m = if floats >> c & 1 == 0 {
                        vector::Line::Fix(lines[c].line(k))
                    } else {
                        vector::Line::Float(&float[c].line(k)[..at.width])
                    };
                }
                let _pack = timing::scope(Stage::Pack);
                if rgba {
                    vector::pack_fix_floats_rgba(level, mct, dst, &mixed[..channels], at.width);
                } else {
                    vector::pack_fix_floats(level, mct, dst, &mixed[..channels], at.width);
                }
                continue;
            }
            let mut rows: [&[i16]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            for (r, channel) in rows.iter_mut().zip(&lines[..channels]) {
                *r = channel.line(k);
            }
            pack_lines16(level, path, (mct, rgba), dst, &rows[..channels], at.width);
        }
        Ok(count)
    }

    /// Writes line `y` of the channels into the pixels.
    fn pixels(
        &mut self,
        target: &mut Target<'_>,
        comps: &Range<u16>,
        rect: Rect,
        y: u32,
    ) -> Result<(), Error> {
        let _pack = timing::scope(Stage::Pack);
        let channels = comps.len();
        let width = rect.width() as usize;
        let rgba = target.rgba();
        let Some(dst) = pixel_row(target, channels, rect, y) else {
            return Ok(());
        };
        let first = usize::from(comps.start);
        let all = |p: Path| (first..first + channels).all(|c| self.paths[c] == p);
        if all(Path::Irr32) {
            let mut rows: [&[f32]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            for (k, r) in rows.iter_mut().take(channels).enumerate() {
                *r = &self.lines_f[first + k];
            }
            pack_lines_f32(self.level, (false, rgba), dst, &rows[..channels], width);
            return Ok(());
        }
        let mut rows: [&[i16]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
        if all(Path::Irr16) || all(Path::Rev16) {
            for (k, r) in rows.iter_mut().take(channels).enumerate() {
                *r = &self.lines16[first + k];
            }
            let path = if all(Path::Irr16) {
                Path::Irr16
            } else {
                Path::Rev16
            };
            pack_lines16(
                self.level,
                path,
                (false, rgba),
                dst,
                &rows[..channels],
                width,
            );
            return Ok(());
        }
        // Mixed paths: each channel to bytes, then interleaved. Only 8-bit
        // unsigned components go straight into pixels, so the inverse DC
        // level shift is 128 (T.800 G.1.2). A channel decoded whole is
        // written into the pixels on its own, and left as it is here.
        for k in 0..channels {
            let c = first + k;
            let bytes = &mut self.bytes[k];
            clear_for(bytes, width)?;
            match self.paths[c] {
                Path::Irr16 => bytes.extend(
                    self.lines16[c][..width]
                        .iter()
                        .map(|&v| kernels::fix_to_u8(v)),
                ),
                Path::Rev16 => bytes.extend(
                    self.lines16[c][..width]
                        .iter()
                        .map(|&v| (i32::from(v) + 128).clamp(0, 255) as u8),
                ),
                Path::Rev32 => bytes.extend(
                    self.lines32[c][..width]
                        .iter()
                        .map(|&v| v.saturating_add(128).clamp(0, 255) as u8),
                ),
                Path::Irr32 => bytes.extend(
                    self.lines_f[c][..width]
                        .iter()
                        .map(|&v| kernels::f32_to_u8(v)),
                ),
                Path::Deep => {}
            }
        }
        let size = if rgba { 4 } else { channels };
        if (first..first + channels).any(|c| self.paths[c] == Path::Deep) {
            for (k, bytes) in self.bytes[..channels].iter().enumerate() {
                if self.paths[first + k] == Path::Deep {
                    continue;
                }
                for (px, &v) in dst.chunks_exact_mut(size).zip(bytes) {
                    put_channel(px, k, channels, v, rgba);
                }
            }
            return Ok(());
        }
        if rgba {
            for (x, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let mut p = [0u8; 4];
                for (b, bytes) in p.iter_mut().zip(&self.bytes[..channels]) {
                    *b = bytes[x];
                }
                *px = kernels::rgba_of(p, channels);
            }
            return Ok(());
        }
        for (x, px) in dst.chunks_exact_mut(channels).enumerate() {
            for (k, v) in px.iter_mut().enumerate() {
                *v = self.bytes[k][x];
            }
        }
        Ok(())
    }

    /// Writes line `y` of component `c` into plane `index`, or into
    /// channel `index` of 16-bit pixels as its plane would hold it.
    fn plane_line(&self, target: &mut Target<'_>, index: usize, c: usize, rect: Rect, y: u32) {
        let _pack = timing::scope(Stage::Pack);
        if let Target::Wide(wide) = target {
            self.wide_line(wide, index, c, rect, y);
            return;
        }
        let Target::Planes(planes) = target else {
            return;
        };
        let plane = &mut planes[index];
        let (dc, lo, hi) = level(plane);
        let pw = plane.width as usize;
        let width = rect.width() as usize;
        let base = (y - plane.y0) as usize * pw + (rect.x0 - plane.x0) as usize;
        let precision = u32::from(plane.precision);
        if !a_sample_at_a_time()
            && self.plane_line_at_once(plane, c, base..base + width, (dc, lo, hi))
        {
            return;
        }
        let put_int = |plane: &mut Plane, x: usize, v: i64| {
            let v = v.saturating_add(dc).clamp(lo, hi);
            match &mut plane.samples {
                Samples::I32(s) => s[base + x] = v as i32,
                Samples::I64(s) => s[base + x] = v,
                Samples::F32(s) => s[base + x] = v as f32,
                Samples::F64(s) => s[base + x] = v as f64,
            }
        };
        // Float planes retain reconstructed values outside the nominal range.
        // Only integer output is rounded and clamped.
        let put_float = |plane: &mut Plane, x: usize, v: f64| {
            let v = v + dc as f64;
            match &mut plane.samples {
                Samples::F32(s) => s[base + x] = v as f32,
                Samples::F64(s) => s[base + x] = v,
                Samples::I32(s) => s[base + x] = v as i32,
                Samples::I64(s) => s[base + x] = v as i64,
            }
        };
        let float = matches!(plane.samples, Samples::F32(_) | Samples::F64(_));
        match self.paths[c] {
            Path::Rev16 => {
                for (x, &v) in self.lines16[c][..width].iter().enumerate() {
                    if float {
                        put_float(plane, x, f64::from(v));
                    } else {
                        put_int(plane, x, i64::from(v));
                    }
                }
            }
            Path::Irr16 => {
                // Fixed-point samples carry `FIX - precision` fraction bits.
                let shift = FIX - precision.min(FIX);
                for (x, &v) in self.lines16[c][..width].iter().enumerate() {
                    if float {
                        put_float(plane, x, f64::from(v) / f64::from(1u32 << shift));
                    } else {
                        put_int(plane, x, i64::from(round_shift(i32::from(v), shift)));
                    }
                }
            }
            Path::Rev32 => {
                for (x, &v) in self.lines32[c][..width].iter().enumerate() {
                    if float {
                        put_float(plane, x, f64::from(v));
                    } else {
                        put_int(plane, x, i64::from(v));
                    }
                }
            }
            Path::Irr32 => {
                for (x, &v) in self.lines_f[c][..width].iter().enumerate() {
                    if float {
                        put_float(plane, x, f64::from(v));
                    } else {
                        let r = v.round_ties_even();
                        put_int(plane, x, if r.is_finite() { r as i64 } else { 0 });
                    }
                }
            }
            Path::Deep => {}
        }
    }

    /// Writes component `c`'s line into samples `at` of `plane`, of level
    /// shift and range `(dc, lo, hi)`, as [`plane_line`](Self::plane_line)
    /// writes it a sample at a time, where the plane and the line's samples
    /// are of the usual kinds: an integer plane of up to 24 bits from the
    /// 9/7 in floating point or 16-bit fixed point or the 5/3 in 16 or 32
    /// bits, or a floating-point plane from the 9/7 in floating point. The
    /// kind of each is taken once a line, rather than once a sample, and the
    /// line goes in a loop of its own, or in floating point to integers,
    /// which rounds, through a vector kernel. Gives whether it wrote the
    /// line.
    fn plane_line_at_once(
        &self,
        plane: &mut Plane,
        c: usize,
        at: Range<usize>,
        (dc, lo, hi): (i64, i64, i64),
    ) -> bool {
        match (self.paths[c], &mut plane.samples) {
            (_, Samples::I32(s)) => self.plane_ints(&mut s[at], c, plane.precision, (dc, lo, hi)),
            (Path::Irr32, Samples::F32(s)) if plane.precision <= 24 => {
                // The sum in `f32` is the `f32` of the sum in `f64`: the
                // shift, of at most 23 bits, is an `f32` too, and rounding
                // a sum of two to 53 bits before 24 changes nothing, 53
                // being at least twice 24 and 2 (S. A. Figueroa, "When is
                // double rounding innocuous?", 1995).
                let shift = dc as f32;
                for (o, &v) in s[at.clone()].iter_mut().zip(&self.lines_f[c][..at.len()]) {
                    *o = v + shift;
                }
                true
            }
            _ => false,
        }
    }

    /// Writes line `y` of component `c` into channel `index` of 16-bit
    /// pixels, each sample as its plane would hold it
    /// ([`plane_ints`](Self::plane_ints)) made the pixels' as
    /// [`output::interleave`] makes it ([`Scale16`]): the 5/3's in 32 bits
    /// straight from its line, which the clamp and the shift make the
    /// plane's, and others through the plane's line.
    fn wide_line(&self, wide: &mut Wide<'_>, index: usize, c: usize, rect: Rect, y: u32) {
        let width = rect.width() as usize;
        let (dc, lo, hi) = wide.level(index);
        let (precision, _, scale) = wide.kinds[index];
        let (dc32, lo32, hi32) = (dc as i32, lo as i32, hi as i32);
        let mut line = std::mem::take(&mut wide.line);
        let (from, clamp) = if self.paths[c] == Path::Rev32 {
            (&self.lines32[c][..width], (lo32 - dc32, hi32 - dc32, dc32))
        } else {
            line.clear();
            line.resize(width, 0);
            let made = self.plane_ints(&mut line, c, precision, (dc, lo, hi));
            debug_assert!(made, "a component of up to 16 bits takes a line at once");
            (&*line, (lo32, hi32, 0))
        };
        let channels = wide.channels;
        let mut words = std::mem::take(&mut wide.words);
        let row = wide.row(rect, y);
        if channels == 1 {
            vector::rev32::scale16_line(self.level, row, from, clamp, scale);
        } else {
            words.clear();
            words.resize(width, 0);
            vector::rev32::scale16_line(self.level, &mut words, from, clamp, scale);
            for (px, &v) in row.chunks_exact_mut(channels).zip(&words) {
                px[index] = v;
            }
        }
        wide.line = line;
        wide.words = words;
    }

    /// Writes line `y` of the colour transform's three components into
    /// 16-bit pixels of those three channels alone, the three at once
    /// ([`vector::packs::scale16_rgb`]), as [`wide_line`](Self::wide_line)
    /// writes each, where the three are components of one precision and
    /// signedness on one path; gives whether it wrote them.
    fn wide_rgb(&self, wide: &mut Wide<'_>, comps: &Range<u16>, rect: Rect, y: u32) -> bool {
        let _pack = timing::scope(Stage::Pack);
        let path = self.paths[0];
        let width = rect.width() as usize;
        let kind = |k: usize| (wide.kinds[k].0, wide.kinds[k].1);
        let alike = *comps == (0..3)
            && wide.channels == 3
            && (kind(1), kind(2)) == (kind(0), kind(0))
            && self.paths[..3].iter().all(|&p| p == path)
            && path != Path::Deep
            && width > 0;
        if !alike {
            return false;
        }
        let (dc, lo, hi) = wide.level(0);
        let (precision, _, scale) = wide.kinds[0];
        let (dc32, lo32, hi32) = (dc as i32, lo as i32, hi as i32);
        let mut line = std::mem::take(&mut wide.line);
        let (lines, clamp) = if path == Path::Rev32 {
            let lines = [
                &self.lines32[0][..width],
                &self.lines32[1][..width],
                &self.lines32[2][..width],
            ];
            (lines, (lo32 - dc32, hi32 - dc32, dc32))
        } else {
            line.clear();
            line.resize(3 * width, 0);
            for (c, out) in line.chunks_exact_mut(width).enumerate() {
                let made = self.plane_ints(out, c, precision, (dc, lo, hi));
                debug_assert!(made, "a component of up to 16 bits takes a line at once");
            }
            let (r, rest) = line.split_at(width);
            let (g, b) = rest.split_at(width);
            ([r, g, b], (lo32, hi32, 0))
        };
        vector::packs::scale16_rgb(self.level, wide.row(rect, y), lines, clamp, scale);
        wide.line = line;
        true
    }

    /// Writes component `c`'s line into `out`, the samples of an integer
    /// plane of `precision` bits and level shift and range `(dc, lo, hi)`,
    /// as [`plane_line_at_once`](Self::plane_line_at_once) does, where the
    /// line's samples are of the usual kinds; gives whether it wrote them.
    fn plane_ints(
        &self,
        out: &mut [i32],
        c: usize,
        precision: u8,
        (dc, lo, hi): (i64, i64, i64),
    ) -> bool {
        // Up to 24 bits, the shift and the range lie well within an i32,
        // and within the f32's whole numbers ([`vector::plane_f32`]).
        if precision > 24 {
            return false;
        }
        let width = out.len();
        let (dc32, lo32, hi32) = (dc as i32, lo as i32, hi as i32);
        match self.paths[c] {
            Path::Irr32 => {
                vector::plane_f32(self.level, out, &self.lines_f[c][..width], dc, lo, hi);
            }
            Path::Irr16 => {
                // Fixed-point samples carry `FIX - precision` fraction bits.
                let shift = FIX - u32::from(precision).min(FIX);
                for (o, &v) in out.iter_mut().zip(&self.lines16[c][..width]) {
                    *o = (round_shift(i32::from(v), shift) + dc32).clamp(lo32, hi32);
                }
            }
            Path::Rev16 => {
                for (o, &v) in out.iter_mut().zip(&self.lines16[c][..width]) {
                    *o = (i32::from(v) + dc32).clamp(lo32, hi32);
                }
            }
            Path::Rev32 => {
                // Clamped to the range less the shift and then shifted,
                // which is the shift added and the sum clamped, in 32
                // bits for any sample: no sum passes the range's ends.
                let (least, most) = (lo32 - dc32, hi32 - dc32);
                for (o, &v) in out.iter_mut().zip(&self.lines32[c][..width]) {
                    *o = v.clamp(least, most) + dc32;
                }
            }
            Path::Deep => return false,
        }
        true
    }
}

#[cfg(test)]
thread_local! {
    /// Whether decodes on this thread write each line of a plane a sample
    /// at a time, for tests that hold
    /// [`plane_line_at_once`](Parts::plane_line_at_once) to that.
    pub(crate) static A_SAMPLE_AT_A_TIME: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether decodes write planes a sample at a time
/// ([`A_SAMPLE_AT_A_TIME`]): never outside tests.
fn a_sample_at_a_time() -> bool {
    #[cfg(test)]
    return A_SAMPLE_AT_A_TIME.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// `v` shifted down by `shift`, rounding half to even.
fn round_shift(v: i32, shift: u32) -> i32 {
    if shift == 0 {
        return v;
    }
    let half = 1 << (shift - 1);
    (v + half - 1 + ((v >> shift) & 1)) >> shift
}

/// The image's channels: the planes as decoded, or for a JP2 file with a
/// palette or channel definitions (T.800 I.5.3), its channels, one of each
/// colour where the request converts them to sRGB.
fn image_channels(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    planes: Vec<Plane>,
) -> Result<Vec<Plane>, Error> {
    match cs.jp2_header() {
        Some(h) if req.components.is_none() => output::jp2_channels(h, planes, req.srgb),
        _ => Ok(planes),
    }
}

/// The components `bounds` names in an image of `n`, an open end its last:
/// none where a bound lies past every component number.
fn named((start, end): (Bound<u16>, Bound<u16>), n: usize) -> Option<Range<u16>> {
    let start = match start {
        Bound::Included(s) => s,
        Bound::Excluded(s) => s.checked_add(1)?,
        Bound::Unbounded => 0,
    };
    let end = match end {
        Bound::Included(e) => e.checked_add(1)?,
        Bound::Excluded(e) => e,
        // An image has at most 16,384 components.
        Bound::Unbounded => u16::try_from(n).ok()?,
    };
    Some(start..end)
}

/// Validates the requested components, reduction and region, then returns
/// the components and reference-grid area to decode.
///
/// A region or upsampled decode must include a sample from every selected
/// component. A whole-image decode without upsampling can return an empty
/// plane for a component with no samples, as T.800 B.2 allows.
fn requested(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<(Range<u16>, Rect), Error> {
    let n = cs.siz.components.len();
    let comps = match req.components {
        Some(bounds) => named(bounds, n),
        None => Some(0..n as u16),
    };
    let Some(comps) = comps.filter(|c| !c.is_empty() && usize::from(c.end) <= n) else {
        return Err(Error::InvalidRequest(
            "the components asked for are not in the image",
        ));
    };
    if req.reduce > 32 {
        return Err(Error::InvalidRequest(
            "more levels discarded than a codestream can have",
        ));
    }
    let mut area = decode_area(&cs.siz, req, usize::from(comps.start))?;
    if req.upsamples() && req.region.is_some() {
        let placed = comps.clone().any(|c| {
            let (x, y) = lattices(cs, req, comps.start, c);
            x.offset != 0 || y.offset != 0
        });
        area = widen_for_upsampling(&cs.siz, &comps, req.reduce, area, req.interpolate, placed);
    }
    let empty = || {
        comps
            .clone()
            .any(|c| comp_area(&cs.siz, usize::from(c), req.reduce, area).is_empty())
    };
    if req.region.is_some() && empty() {
        return Err(Error::InvalidRequest(
            "the region holds no sample of a component asked for",
        ));
    }
    if req.upsamples() && empty() {
        return Err(Error::InvalidRequest(
            "a component asked for holds no sample to upsample",
        ));
    }
    Ok((comps, area))
}

/// The pixels a decode that upsamples gives, on the image's grid at the
/// resolution decoded.
fn upsampled_rect(cs: &Codestream, req: &DecodeRequest<'_>, first: u16) -> Result<Rect, Error> {
    let pitch = pitch(&cs.siz, req);
    decode_area(&cs.siz, req, usize::from(first)).map(|area| pixel_rect(req.reduce, pitch, area))
}

/// What a decode into pixels gives, worked out from the headers before
/// anything is decoded.
struct Shape {
    format: PixelFormat,
    width: u32,
    height: u32,
    /// Whether the lines go straight into 8-bit pixels, with no planes.
    fused: bool,
    /// Whether the lines go straight into 16-bit pixels, with no planes,
    /// as their planes would give them ([`Decoder::run_wide`]): where every
    /// channel is a component of up to 16 bits, not subsampled, as it
    /// stands, and the decode is not of tiles at once over threads.
    wide: bool,
    /// The bytes of the planes a JP2 palette makes of the components'
    /// planes, held beside them, and of those a colour conversion makes.
    mapped: u64,
    /// The colour conversion the request asks for.
    conversion: Option<Conversion>,
    /// Whether the components' planes are upsampled a row at a time as
    /// they are interleaved, so that no plane of the pixels' size is made:
    /// where the channels are the components as they stand, in 32-bit
    /// integers of the format's own depth.
    rows: bool,
    /// Whether the pixels are RGBA of one to three channels, widened as
    /// they are packed.
    #[cfg_attr(
        not(feature = "rows"),
        expect(dead_code, reason = "rows handed out are not widened")
    )]
    rgba: bool,
}

impl Shape {
    /// The samples of the pixels, where they can be held in memory.
    fn samples(&self) -> Result<usize, Error> {
        (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|v| v.checked_mul(self.format.channels()))
            .ok_or(Error::OutOfMemory)
    }

    /// The bytes of the pixels.
    fn bytes(&self) -> u64 {
        let per_pixel = self.format.channels() as u64 * u64::from(self.format.bits() / 8);
        u64::from(self.width)
            .saturating_mul(u64::from(self.height))
            .saturating_mul(per_pixel)
    }
}

/// The working memory a decode counts beside its output, where it writes
/// 8-bit `pixels` or else planes: its chains ([`chain_bytes`]), its
/// code-block decoders ([`tier1_bytes`]), one per thread, and what it keeps
/// for each component ([`state_bytes`]).
fn line_bytes(cs: &Codestream, req: &DecodeRequest<'_>, pixels: bool) -> u64 {
    let decoders = tier1_bytes(cs, req).saturating_mul(req.threads() as u64);
    // What a second band of rows keeps for each component, where the
    // decode may split a tile into two.
    let second = if may_band(req, pixels) {
        state_bytes(cs)
    } else {
        0
    };
    chain_bytes(cs, req, pixels)
        .saturating_add(decoders)
        .saturating_add(state_bytes(cs))
        .saturating_add(second)
}

/// The bytes a decoder keeps for each component of a tile, whichever it
/// decodes: a chain with its lock and a line for each sample type, its
/// path and the samples it gives, whether it is needed, the pipe its lines
/// come through, and what its packets keep and its code-blocks' style;
/// and the bytes of each channel of a line of pixels. A second band of a
/// tile's rows keeps no more for each, with the samples each band gives.
fn state_bytes(cs: &Codestream) -> u64 {
    let chains = size_of::<Mutex<Chain<i16>>>()
        + size_of::<Mutex<Chain<i32>>>()
        + size_of::<Mutex<Chain<f32>>>()
        + 3 * ahead::LOCK_BYTES as usize;
    let lines = size_of::<Vec<i16>>() + size_of::<Vec<i32>>() + size_of::<Vec<f32>>();
    let rest = size_of::<Path>()
        + 2 * size_of::<Rect>()
        + size_of::<bool>()
        + size_of::<Option<u8>>()
        + size_of::<u8>()
        + size_of::<u32>();
    let n = cs.siz.components.len();
    (n * (chains + lines + rest) + MAX_CHANNELS * size_of::<Vec<u8>>()) as u64
}

/// What a decode's walk over its tiles carries from tile to tile.
struct Walked {
    /// Whether every component's output was filled ahead, as a tile with
    /// no tile-part is, so that such tiles take no step for each component.
    filled: bool,
    /// The coding parameters the request was last checked against.
    checked: *const TileParams,
}

impl Walked {
    /// Fills the output of every component of `comps` over `area` where
    /// some tile has no tile-part: once, rather than once a tile for each
    /// component, the tiles decoded then writing over their own samples.
    fn new(
        cs: &Codestream,
        req: &DecodeRequest<'_>,
        comps: &Range<u16>,
        area: Rect,
        target: &mut Target<'_>,
    ) -> Self {
        let filled = (0..cs.siz.tiles()).any(|t| !has_parts(cs, t));
        if filled {
            for c in comps.clone() {
                let window = comp_area(&cs.siz, usize::from(c), req.reduce, area);
                fill(target, usize::from(c - comps.start), window, comps.len());
            }
        }
        Self {
            filled,
            checked: std::ptr::null(),
        }
    }
}

/// Fails where the request discards more levels than a tile of
/// parameters `p` has in a component it decodes or the colour transform
/// joins to them.
fn check_levels(p: &TileParams, comps: &Range<u16>, req: &DecodeRequest<'_>) -> Result<(), Error> {
    let n = p.comps.len();
    let range = usize::from(comps.start)..usize::from(comps.end);
    let joins = p.mct && n >= 3 && range.start < 3;
    let partners = if joins { 0..3 } else { 0..0 };
    for c in range.chain(partners).filter(|&c| c < n) {
        if p.comps[c].style.levels < req.reduce {
            return Err(Error::InvalidRequest(
                "more levels discarded than a tile-component has",
            ));
        }
    }
    Ok(())
}

/// Whether the region `req` asks for, over `area`, holds no sample of any
/// component of `comps` in the tile at `rect`, which a decode passes over.
fn misses(siz: &Siz, rect: Rect, comps: &Range<u16>, req: &DecodeRequest<'_>, area: Rect) -> bool {
    req.region.is_some()
        && comps
            .clone()
            .all(|c| tile_window(siz, rect, usize::from(c), req.reduce, area).is_empty())
}

/// Fails as a decode of `req` does on the first tile it comes to of fewer
/// levels than it discards ([`check_levels`]).
fn check_tiles_levels(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<(), Error> {
    if req.reduce == 0 {
        return Ok(());
    }
    let (comps, area) = requested(cs, req)?;
    let mut checked = std::ptr::null();
    for t in 0..cs.siz.tiles() {
        let p = cs.tile_params(t);
        if std::ptr::eq(p, checked) || misses(&cs.siz, cs.siz.tile_rect(t), &comps, req, area) {
            continue;
        }
        check_levels(p, &comps, req)?;
        checked = p;
    }
    Ok(())
}

/// Whether tile `t` has a tile-part: one with none is filled, never
/// decoded, so it takes none of the working memory decoding does.
fn has_parts(cs: &Codestream, t: u32) -> bool {
    cs.tiles[t as usize]
        .as_deref()
        .is_some_and(|ct| !ct.parts.is_empty())
}

/// The bytes the line-based chains of a decode hold, from the headers. A
/// decoder keeps one chain per component and sample type, and each strip
/// and level of a chain at the most any tile has needed of it, so each
/// counts at the largest it takes in any tile of its component that uses
/// that sample type, at the tile's own size and levels: a strip a row of
/// its subband's code-blocks, a level its ring and the two halves it lifts
/// a line in. Beside them, each component's line handed out, for each
/// sample type, and the pixels made of it. Spread over threads, each strip
/// holds its row in cells, counted at the most cells and the largest cell
/// any tile gives it, and counts its slots as more of the same; a chain of
/// no level counts the line it gathers from them; each feed counts what
/// its rows take beside their samples, each sample type its feeds
/// themselves, the list the rows of code-blocks the most any tile lists,
/// and the workers every lock of theirs; and each job that synthesises a
/// component counts the pipe its lines go through. Tiles decoded whole
/// count their own as they come, and tiles with no tile-part count
/// nothing, so that what this takes follows the tile-parts the codestream
/// has.
///
/// A decode into `pixels` may split a tile's rows into two bands
/// ([`band_line`]). The second band has chains of its own, counted as the
/// first's are over the tiles that are split, with rings deep enough for
/// its first line; its strips' feeds, each with the slots a band's feed
/// uses and the rows it keeps for both bands at their edge; and the pipes
/// of its jobs. The first band's feeds then use no more slots than the
/// second's, unless some tile of theirs is decoded in one band.
fn chain_bytes(cs: &Codestream, req: &DecodeRequest<'_>, pixels: bool) -> u64 {
    let Ok((comps, area)) = requested(cs, req) else {
        return 0;
    };
    let siz = &cs.siz;
    let n = siz.components.len();
    let deep = req.region.is_some();
    let wanted = |c: usize| (usize::from(comps.start)..usize::from(comps.end)).contains(&c);
    // The components asked for, and those the colour transform joins.
    let partners = (0..3.min(n)).filter(|&c| !wanted(c));
    let ahead = req.threads() > 1;
    // The tiles whose rows are split into two bands.
    let split = |t: u32| band_line(cs, t, cs.tile_params(t), req, &comps, area, pixels).is_some();
    let banded = may_band(req, pixels) && (0..siz.tiles()).any(|t| has_parts(cs, t) && split(t));
    // The slots each feed of a tile split in two uses.
    let band_slots = ahead::slots_for(2, req.threads());
    // The colour transform's path, kept from one of its components to the
    // next in a tile.
    let mut joined = Joined::default();
    let mut total = 0u64;
    // The widest line any component hands out in each sample type.
    let mut handed = [0u64; 3];
    // Per sample type: each strip's samples, and each level's ring and
    // half-line. A component's tiles fill them as far as their levels
    // reach, and its count takes them back to zero for the next, so that
    // a decode zeroes them once and reads no more than its levels fill:
    // sixteen strips of the 97 for a texture of five levels.
    let mut strips = [[0u64; 1 + 3 * 32]; 3];
    let mut rings = [[0u64; 32]; 3];
    let mut halves = [[0u64; 32]; 3];
    // Decoded ahead: the cells each strip's row is cut into, the
    // code-blocks in one and the samples of the largest. Only a decode
    // over threads decodes ahead.
    #[expect(
        clippy::unnecessary_lazy_evaluations,
        reason = "`then_some` would zero them where nothing reads them"
    )]
    let mut cells = ahead.then(|| [[(0u64, 0u64, 0u64); 1 + 3 * 32]; 3]);
    // The second band's, over the tiles split in two: its strips' cells
    // with the rows each feed keeps for both bands, and its levels' rings
    // and half-lines. Only a decode over threads splits a tile so.
    #[expect(
        clippy::unnecessary_lazy_evaluations,
        reason = "`then_some` would zero them where nothing reads them"
    )]
    let mut band2 = banded.then(|| {
        (
            [[(0u64, 0u64, 0u64, 0u64); 1 + 3 * 32]; 3],
            [[0u64; 32]; 3],
            [[0u64; 32]; 3],
        )
    });
    for c in (usize::from(comps.start)..usize::from(comps.end)).chain(partners.clone()) {
        let comp = siz.components[c];
        // Per sample type: the widest line handed out and the levels
        // synthesised; decoded ahead, the line a chain of no level
        // gathers and the most levels any tile gives the component.
        let mut lines = [0u64; 3];
        let mut tops = [None::<u8>; 3];
        let mut gathered = [0u64; 3];
        let mut most_levels = [None::<u8>; 3];
        // The second band's, over the tiles split in two; and whether
        // some tile of the sample type is decoded in one band.
        let mut lines2 = [0u64; 3];
        let mut gathered2 = [0u64; 3];
        let mut tops2 = [None::<u8>; 3];
        let mut most_levels2 = [None::<u8>; 3];
        let mut whole = [false; 3];
        for t in (0..siz.tiles()).filter(|&t| has_parts(cs, t)) {
            let p = cs.tile_params(t);
            let Some(path) = tile_path(cs, t, p, req, &wanted, c, &mut joined) else {
                continue;
            };
            let two = banded && split(t);
            let cp = &p.comps[c];
            let tc = component_rect(siz.tile_rect(t), comp.dx.into(), comp.dy.into());
            let levels = cp.style.levels;
            let Some(top) = levels.checked_sub(req.reduce) else {
                continue;
            };
            let rows = 1u64 << cp.style.ycb;
            for &lane in path.counted_lanes() {
                whole[lane] |= !two;
                for r in 0..=top {
                    if r > 0 {
                        let size = if lane == 0 { 2 } else { 4 };
                        let rect = rect_at_level(tc, (levels - r).into());
                        let (ring, half) = pipeline::level_samples(rect, deep, size);
                        let j = usize::from(r) - 1;
                        rings[lane][j] = rings[lane][j].max(ring);
                        halves[lane][j] = halves[lane][j].max(half);
                        if let (true, Some((_, rings2, halves2))) = (two, &mut band2) {
                            let (ring, half) = pipeline::level_samples(rect, true, size);
                            rings2[lane][j] = rings2[lane][j].max(ring);
                            halves2[lane][j] = halves2[lane][j].max(half);
                        }
                    }
                    // One strip a subband, in the order of T.800 F.3.1.
                    let (xcb, ycb) = cp.style.block_size(r);
                    for s in subbands(levels, r) {
                        let band = band_rect(tc, s.level.into(), s.orient);
                        let high = rows.min(band.height().into());
                        let samples = high * u64::from(band.width());
                        strips[lane][s.index] = strips[lane][s.index].max(samples);
                        let Some(cells) = &mut cells else {
                            continue;
                        };
                        let (across, _) = block_grid(cp, r, band);
                        let (count, group, wide) =
                            ahead::cell_grid(across, xcb, band.width().into());
                        let most = &mut cells[lane][s.index];
                        *most = (
                            most.0.max(count),
                            most.1.max(group),
                            most.2.max(wide * high),
                        );
                        if let (true, Some((cells2, _, _))) = (two, &mut band2) {
                            let most = &mut cells2[lane][s.index];
                            *most = (
                                most.0.max(count),
                                most.1.max(group),
                                most.2.max(wide * high),
                                most.3.max(ahead::edge_rows(ycb)),
                            );
                        }
                    }
                }
                let width = rect_at_level(tc, (levels - top).into()).width();
                lines[lane] = lines[lane].max(width.into());
                if top == 0 {
                    gathered[lane] = gathered[lane].max(width.into());
                }
                tops[lane] = tops[lane].max(Some(top));
                most_levels[lane] = most_levels[lane].max(Some(levels));
                if two {
                    lines2[lane] = lines2[lane].max(width.into());
                    if top == 0 {
                        gathered2[lane] = gathered2[lane].max(width.into());
                    }
                    tops2[lane] = tops2[lane].max(Some(top));
                    most_levels2[lane] = most_levels2[lane].max(Some(levels));
                }
            }
        }
        let mut widest = 0;
        for lane in 0..3 {
            // A sample type none of the component's tiles take counts
            // nothing. Of one they take, the strips and levels they reach
            // are taken, each left zero for the next component.
            let Some(top) = tops[lane] else {
                continue;
            };
            let reach = 1 + 3 * usize::from(top);
            let strip_samples = taken(&mut strips[lane][..reach]).sum::<u64>();
            // Decoded ahead, a strip's row lies in cells, as each of its
            // feed's slots' does: the slots of a tile decoded in one band,
            // or where every tile is split in two, those of a band. Beside
            // the samples of its cells, what its feed's rows take.
            let slots = if whole[lane] {
                ahead::SLOTS
            } else {
                band_slots
            };
            let in_cells = cells.as_mut().map(|cells| {
                taken(&mut cells[lane][..reach]).fold(
                    (0u64, 0u64),
                    |(held, bytes), (count, group, most)| {
                        (
                            held.saturating_add(count.saturating_mul(most)),
                            bytes.saturating_add(ahead::row_bytes(count, group)),
                        )
                    },
                )
            });
            let rows = match in_cells {
                Some((held, _)) => held
                    .saturating_mul(1 + slots as u64)
                    .saturating_add(gathered[lane]),
                None => strip_samples,
            };
            let samples = rows
                + taken(&mut rings[lane][..usize::from(top)]).sum::<u64>()
                + 2 * taken(&mut halves[lane][..usize::from(top)]).sum::<u64>()
                + lines[lane];
            let size = if lane == 0 { 2 } else { 4 };
            total = total
                .saturating_add(samples.saturating_mul(size))
                .saturating_add(pipeline::chain_struct_bytes(top));
            if let (Some((_, bytes)), Some(levels)) = (in_cells, most_levels[lane]) {
                // Its feeds, one per strip at every level, and what each
                // feed's rows take beside their samples.
                total = total
                    .saturating_add(ahead::feed_bytes(1 + 3 * u64::from(levels)))
                    .saturating_add(bytes);
            }
            widest = widest.max(lines[lane]);
            handed[lane] = handed[lane].max(lines[lane]);
            // The second band's chain of the sample type: each strip's row
            // in cells, its feed's slots and the rows the feed keeps for
            // both bands; its rings, half-lines and line; its levels and
            // strips; and its feeds with what their rows take. Its strips
            // and levels too are taken as far as its tiles reach.
            let (Some(top), Some(levels), Some((cells2, rings2, halves2))) =
                (tops2[lane], most_levels2[lane], &mut band2)
            else {
                continue;
            };
            let reach = 1 + 3 * usize::from(top);
            let row = |count: u64, most: u64, edge: u64| {
                count
                    .saturating_mul(most)
                    .saturating_mul(1 + band_slots as u64 + edge)
            };
            let (held, kept) = taken(&mut cells2[lane][..reach]).fold(
                (gathered2[lane], 0u64),
                |(held, kept), (count, group, most, edge)| {
                    (
                        held.saturating_add(row(count, most, edge)),
                        kept.saturating_add(ahead::kept_row_bytes(count, group, edge)),
                    )
                },
            );
            let samples = held
                + taken(&mut rings2[lane][..usize::from(top)]).sum::<u64>()
                + 2 * taken(&mut halves2[lane][..usize::from(top)]).sum::<u64>()
                + lines2[lane];
            total = total
                .saturating_add(samples.saturating_mul(size))
                .saturating_add(pipeline::chain_struct_bytes(top))
                .saturating_add(ahead::feed_bytes(1 + 3 * u64::from(levels)))
                .saturating_add(kept);
        }
        // The pixels a line of the component makes, in each band.
        total = total.saturating_add(widest);
        if most_levels2.iter().any(Option::is_some) {
            total = total.saturating_add(widest);
        }
    }
    if ahead {
        // The pipes of the jobs that synthesise a component each: as many
        // as the jobs beside the output's, and no more than the components
        // decoded, a band laying one for each at the most
        // ([`BandState::lay_pipes`]); each counted in every sample type at
        // the widest line a component hands out in it, with the component
        // each is for. Split in two, the second band's jobs have pipes of
        // their own: half the jobs' at the most, the first band's being
        // counted among those of a tile decoded in one band.
        let lined = (comps.len() + partners.clone().count()) as u64;
        let second = if banded {
            (req.threads() as u64 / 2).min(lined)
        } else {
            0
        };
        let helpers = (req.threads() as u64)
            .saturating_sub(1)
            .min(lined)
            .saturating_add(second);
        let pipes = relay::pipe_bytes(handed[0], 2)
            .saturating_add(relay::pipe_bytes(handed[1], 4))
            .saturating_add(relay::pipe_bytes(handed[2], 4))
            .saturating_add(size_of::<u32>() as u64);
        total = total.saturating_add(helpers.saturating_mul(pipes));
        // The list of rows of code-blocks: the most any tile lists.
        let mut most = 0u64;
        for t in (0..siz.tiles()).filter(|&t| has_parts(cs, t)) {
            let p = cs.tile_params(t);
            let mut rows = 0u64;
            let range = usize::from(comps.start)..usize::from(comps.end);
            for c in range.chain(partners.clone()) {
                match tile_path(cs, t, p, req, &wanted, c, &mut joined) {
                    None | Some(Path::Deep) => continue,
                    Some(_) => {}
                }
                let cp = &p.comps[c];
                let comp = siz.components[c];
                let Some(top) = cp.style.levels.checked_sub(req.reduce) else {
                    continue;
                };
                let tc = component_rect(siz.tile_rect(t), comp.dx.into(), comp.dy.into());
                for r in 0..=top {
                    for s in subbands(cp.style.levels, r) {
                        let band = band_rect(tc, s.level.into(), s.orient);
                        let (_, down) = block_grid(cp, r, band);
                        rows += down;
                    }
                }
            }
            most = most.max(rows);
        }
        // Split in two, a tile lists each band's rows, which are the
        // tile's and no more: a row both bands need is listed once.
        total = total
            .saturating_add(ahead::list_bytes(most))
            .saturating_add(ahead::worker_bytes(req.threads()));
    }
    total
}

/// Each of `values`, leaving it zero.
fn taken<T: Default>(values: &mut [T]) -> impl Iterator<Item = T> + '_ {
    values.iter_mut().map(std::mem::take)
}

/// The path component `c` of tile `t`, of parameters `p`, takes in a
/// decode of `req`, where `wanted` says which components it asks for, as
/// [`Decoder::tile_body`] resolves it: its own, or the widest of the three
/// the colour transform joins; `None` where the decode does not need it.
/// The three each take that path, so `joined` keeps it for the next of them
/// asked for in the same tile: it is worked out once a tile, where each of
/// the three would otherwise work out all three's own paths and whether the
/// transform applies.
fn tile_path(
    cs: &Codestream,
    t: u32,
    p: &TileParams,
    req: &DecodeRequest<'_>,
    wanted: &dyn Fn(usize) -> bool,
    c: usize,
    joined: &mut Joined,
) -> Option<Path> {
    let siz = &cs.siz;
    let n = siz.components.len();
    let rect = siz.tile_rect(t);
    let joins = p.mct && n >= 3 && (0..3).any(wanted);
    if c >= p.comps.len() || !needs(siz, rect, joins, wanted(c), c) {
        return None;
    }
    let own = |c: usize| {
        path_of(
            &p.comps[c],
            siz.components[c].precision,
            alpha_at(n, c),
            req,
            small_image(siz, req.reduce),
        )
    };
    if c < 3 {
        let path = joined.of(t, || {
            let needed =
                [0, 1, 2].map(|c| c < p.comps.len() && needs(siz, rect, joins, wanted(c), c));
            let transform = transform_in(siz, p, joins, &needed);
            (transform == Transform::Applies).then(|| joined_path(siz, (0..3).map(own)))
        });
        if path.is_some() {
            return path;
        }
    }
    Some(own(c))
}

/// The path the colour transform runs its three components in, in the
/// tile [`tile_path`] last resolved it for, or `None` where it does not
/// apply there. It depends on the request, so it is kept for one request
/// alone.
#[derive(Default)]
struct Joined(Option<(u32, Option<Path>)>);

impl Joined {
    /// Tile `t`'s, from `resolve` where another tile's is kept.
    fn of(&mut self, t: u32, resolve: impl FnOnce() -> Option<Path>) -> Option<Path> {
        if let Some((kept, path)) = self.0
            && kept == t
        {
            return path;
        }
        let path = resolve();
        self.0 = Some((t, path));
        path
    }
}

/// The code-blocks across and down the subband `band` of resolution `r`
/// of a tile-component of parameters `cp`, each at most its coding style's
/// size and its precincts'.
fn block_grid(cp: &CompParams, r: u8, band: Rect) -> (u64, u64) {
    if band.is_empty() {
        return (0, 0);
    }
    let (xcb, ycb) = cp.style.block_size(r);
    let span = |lo: u32, hi: u32, e: u8| u64::from(hi).div_ceil(1 << e) - u64::from(lo >> e);
    (span(band.x0, band.x1, xcb), span(band.y0, band.y1, ycb))
}

/// The bytes a decode's code-block decoder holds: its buffers
/// ([`tier1::Room::buffer_bytes`]), each at the most any code-block the
/// coding styles of the components it may decode allow in a tile with a
/// tile-part needs of it, clipped to the tile-component. The decoder keeps
/// each buffer at the most any block has needed of it, so that blocks of
/// different shapes, square and long and thin, each grow some.
fn tier1_bytes(cs: &Codestream, req: &DecodeRequest<'_>) -> u64 {
    let Ok((comps, _)) = requested(cs, req) else {
        return 0;
    };
    let siz = &cs.siz;
    let n = siz.components.len();
    let mut room = tier1::Room::default();
    for t in (0..siz.tiles()).filter(|&t| has_parts(cs, t)) {
        let p = cs.tile_params(t);
        let rect = siz.tile_rect(t);
        // The components asked for, and the first three, which the colour
        // transform may join to them.
        let range = usize::from(comps.start)..usize::from(comps.end);
        for c in range.chain(0..3.min(n)).filter(|&c| c < p.comps.len()) {
            let comp = siz.components[c];
            let tc = component_rect(rect, comp.dx.into(), comp.dy.into());
            let style = &p.comps[c].style;
            let w = (1u32 << style.xcb).min(tc.width());
            let h = (1u32 << style.ycb).min(tc.height());
            room.add_shape(w, h);
        }
    }
    room.buffer_bytes()
}

/// The format and size of a decode whose lines can go straight into
/// 8-bit pixels, or `None` where it needs planes first; `comps` are the
/// components the request decodes, `area` the area it decodes and
/// `conversion` the colour conversion it asks for.
fn fused_shape(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    comps: &Range<u16>,
    area: Rect,
    conversion: Option<&Conversion>,
) -> Option<(PixelFormat, u32, u32)> {
    // Naming components turns the JP2 component mapping off, as
    // `image_channels` does; a palette's mapping or channel definitions
    // make the channels of the components' planes.
    if let Some(h) = cs.jp2_header()
        && req.components.is_none()
        && h.remaps()
    {
        return None;
    }
    // Only unsigned components are fused (below), which a conversion that
    // keeps unsigned channels leaves as they are: the fused shape needs no
    // conversion.
    if conversion.is_some_and(|c| !c.keeps_unsigned()) {
        return None;
    }
    let siz = &cs.siz;
    let n = siz.components.len();
    let count = comps.len();
    if count > MAX_CHANNELS {
        return None;
    }
    let format = match req.format {
        Some(f) if f.bits() == 8 && f.channels() == count => f,
        // One to three channels widened to RGBA as they are packed.
        Some(PixelFormat::Rgba8) if count < 4 => PixelFormat::Rgba8,
        Some(_) => return None,
        None => PixelFormat::from_channels(count, 8)?,
    };
    // The colour transform's components are decoded too.
    let mct = cs.main_params.mct
        || cs
            .tiles
            .iter()
            .flatten()
            .any(|t| t.own.as_ref().is_some_and(|p| p.mct));
    let (first, last) = if mct && n >= 3 && comps.start < 3 {
        (0, usize::from(comps.end).max(3))
    } else {
        (usize::from(comps.start), usize::from(comps.end))
    };
    let plain = |c: usize| {
        let k = siz.components[c];
        k.precision == 8 && !k.signed && k.dx == 1 && k.dy == 1
    };
    if !(first..last).all(plain) {
        return None;
    }
    // A component its registration places between the first's samples is
    // interpolated from its plane, which is of the area that reaches the
    // samples about each pixel.
    let placed = |c: u16| {
        let (x, y) = lattices(cs, req, comps.start, c);
        x.offset != 0 || y.offset != 0
    };
    if req.upsamples() && comps.clone().any(placed) {
        return None;
    }
    let out = comp_area(siz, usize::from(comps.start), req.reduce, area);
    Some((format, out.width(), out.height()))
}

/// The bytes of a plane of `w` by `h` samples at the widest samples, or
/// the most 64 bits say where limits raised past the defaults allow more.
fn plane_bytes(w: u32, h: u32) -> u64 {
    8u64.saturating_mul(u64::from(w))
        .saturating_mul(u64::from(h))
}

/// The pixel format, width and height of a decode of `req` into pixels,
/// worked out from the headers: what [`Decoder::decode`] gives and what
/// [`Decoder::decode_into`] needs, where the decode succeeds. It fails
/// where a tile has fewer levels than `req` discards, which a decode finds
/// as it comes to the tile.
pub(crate) fn decoded_shape(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
) -> Result<DecodedShape, Error> {
    let s = shape(cs, req)?;
    check_tiles_levels(cs, req)?;
    Ok(DecodedShape {
        format: s.format,
        width: s.width,
        height: s.height,
    })
}

/// What a decode of `req` into pixels gives, failing where the request
/// cannot give pixels.
fn shape(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<Shape, Error> {
    if req.float_planes {
        return Err(Error::InvalidRequest(
            "pixels are integers: floating-point samples need decode_planes",
        ));
    }
    let (comps, area) = requested(cs, req)?;
    let conversion = if req.srgb {
        if req.components.is_some() {
            return Err(Error::InvalidRequest(
                "sRGB converts the image's channels, which naming components turns off",
            ));
        }
        Some(Conversion::of(cs.jp2_header(), cs.siz.components.len())?)
    } else {
        None
    };
    if let Some((format, width, height)) = fused_shape(cs, req, &comps, area, conversion.as_ref()) {
        // Plain components, every one a channel: as many as the colour
        // space's colours, as on every other path.
        if let Some(c) = &conversion {
            c.check_channels(comps.len())?;
        }
        return Ok(Shape {
            format,
            width,
            height,
            fused: true,
            wide: false,
            mapped: 0,
            conversion: None,
            rows: false,
            rgba: format.channels() != comps.len(),
        });
    }
    let siz = &cs.siz;
    let pixels = if req.upsamples() {
        Some(upsampled_rect(cs, req, comps.start)?)
    } else {
        None
    };
    // The planes a decode makes, as width, height and precision, then the
    // channels a JP2 file's component mapping makes of them.
    let mut mapped = 0u64;
    let mut planes: Vec<(u32, u32, u8)> = comps
        .map(|c| {
            let rect = pixels.unwrap_or_else(|| comp_area(siz, usize::from(c), req.reduce, area));
            (
                rect.width(),
                rect.height(),
                siz.components[usize::from(c)].precision,
            )
        })
        .collect();
    if let Some(h) = cs.jp2_header()
        && req.components.is_none()
        && let Some(channels) = h.mapped(planes.len())
    {
        planes = channels
            .map(|m| {
                let m = m?;
                let (w, h, precision) = planes[m.component];
                Ok((w, h, m.column.map_or(precision, |(_, p, _)| p)))
            })
            .collect::<Result<_, Error>>()?;
        // Each mapped plane is counted at the widest samples.
        mapped = planes.iter().fold(0u64, |sum, &(w, h, _)| {
            sum.saturating_add(plane_bytes(w, h))
        });
    }
    // Then the channel definitions' order, a channel defined as several
    // colours taken for each, each copy counted at the widest samples, and
    // for sRGB one channel of each colour.
    if let Some(header) = cs.jp2_header()
        && req.components.is_none()
        && !header.channels.is_empty()
    {
        let order = output::channel_order(&header.channels, planes.len(), req.srgb)?;
        let mut taken = vec![false; planes.len()];
        for &i in &order {
            if std::mem::replace(&mut taken[i], true) {
                let (w, h, _) = planes[i];
                mapped = mapped.saturating_add(plane_bytes(w, h));
            }
        }
        planes = order.iter().map(|&i| planes[i]).collect();
    }
    let format = format_for(planes.len(), planes.iter().any(|p| p.2 > 8), req)?;
    let (width, height) = same_size(planes.iter().map(|p| (p.0, p.1)))?;
    if let Some(c) = &conversion {
        c.check_channels(planes.len())?;
        let samples = u64::from(width).saturating_mul(u64::from(height));
        mapped = mapped.saturating_add(c.bytes(samples));
    }
    // A palette's mapping or channel definitions make other planes of the
    // components' (Jp2Header::remaps), and a conversion reads whole
    // planes.
    let remade = cs
        .jp2_header()
        .is_some_and(|h| req.components.is_none() && h.remaps());
    let rows = pixels.is_some()
        && conversion.is_none()
        && !remade
        && planes.iter().all(|p| u32::from(p.2) == format.bits());
    // The channels are the components as they stand, each of up to 16
    // bits at the image's own samples; tiles decoded at once over threads
    // ([`Decoder::tiles_at_once`]) take planes.
    let plain = |c: u16| {
        let k = siz.components[usize::from(c)];
        k.precision <= 16 && k.dx == 1 && k.dy == 1
    };
    let wide = format.bits() == 16
        && pixels.is_none()
        && conversion.is_none()
        && !remade
        && mapped == 0
        && !(req.threads() >= 2 && siz.tiles() >= 2)
        && !planes_first()
        && requested(cs, req)?.0.all(plain);
    Ok(Shape {
        format,
        width,
        height,
        fused: false,
        wide,
        mapped,
        conversion,
        rows,
        rgba: format.channels() != planes.len(),
    })
}

/// Interleaves into `out` the components' planes of a decode that
/// upsamples, each brought to the pixels a row at a time.
fn pack_upsampled(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    planes: Vec<Plane>,
    format: PixelFormat,
    out: &mut ImageMut<'_>,
) -> Result<(), Error> {
    let (comps, _) = requested(cs, req)?;
    let rect = upsampled_rect(cs, req, comps.start)?;
    let mut places = Vec::new();
    places.try_reserve_exact(comps.len())?;
    places.extend(comps.clone().map(|c| lattices(cs, req, comps.start, c)));
    output::interleave_upsampled(
        planes,
        &places,
        rect,
        req.interpolate,
        format,
        req.flip_rows,
        out,
    )
}

fn choose_format(planes: &[Plane], req: &DecodeRequest<'_>) -> Result<PixelFormat, Error> {
    format_for(planes.len(), planes.iter().any(|p| p.precision > 8), req)
}

/// The pixel format for `count` channels, 16 bits deep where `deep`, unless
/// the request names one: of as many channels, or RGBA of one to three.
fn format_for(count: usize, deep: bool, req: &DecodeRequest<'_>) -> Result<PixelFormat, Error> {
    if let Some(f) = req.format {
        let widened = f == PixelFormat::Rgba8 && count < 4;
        if f.channels() != count && !widened {
            return Err(Error::InvalidRequest(
                "the format's channels differ from the components asked for",
            ));
        }
        return Ok(f);
    }
    let bits = if deep { 16 } else { 8 };
    PixelFormat::from_channels(count, bits).ok_or(Error::InvalidRequest(
        "more than four components need a format or decode_planes",
    ))
}

/// The size every channel shares, given each one's.
fn same_size(mut sizes: impl Iterator<Item = (u32, u32)>) -> Result<(u32, u32), Error> {
    let first = sizes.next().unwrap_or_default();
    if sizes.any(|s| s != first) {
        return Err(Error::InvalidRequest(
            "components of different sizes need decode_planes",
        ));
    }
    Ok(first)
}

/// Whether a decode into pixels of `bits` bits takes component `c` as a
/// plane of floating point, for the pixels to round its samples once, to
/// their own depth ([`output::Narrow`]), rather than to the component's
/// first: where the component is the deeper, its samples are not whole
/// numbers, being of the 9/7 in some tile or blended by an upsampling that
/// interpolates (`upsamples`), and they are not a JP2 palette's indices.
///
/// The 9/7's samples are rounded to the component first where the pixels'
/// most divides the component's, as 255 does 65,535: every half of the
/// pixels' step then lies halfway between two of the component's values,
/// which that rounding never crosses, so the plane of integers gives the
/// nearest. A plane of `f32` holds a 16-bit sample to 1/256 and puts some
/// exactly on such a half, where rounding to the even can take the far
/// side.
///
/// The 9/7 is looked for in the main header's parameters and each tile's
/// own: a component the main header gives the 9/7 and every tile the 5/3
/// takes floating point needlessly, and gives the same pixels.
fn rounds_once(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    c: u16,
    bits: u32,
    upsamples: bool,
) -> bool {
    let c = usize::from(c);
    let precision = u32::from(cs.siz.components[c].precision);
    if precision <= bits {
        return false;
    }
    // Naming components turns the JP2 component mapping off.
    let indexed = match cs.jp2_header() {
        Some(h) if req.components.is_none() => h
            .indexed(cs.siz.components.len())
            .get(c)
            .copied()
            .unwrap_or(false),
        _ => false,
    };
    if indexed {
        return false;
    }
    if upsamples && req.interpolate {
        return true;
    }
    // Of at most 38 bits.
    if ((1u64 << precision) - 1).is_multiple_of((1u64 << bits) - 1) {
        return false;
    }
    let lossy = |p: &TileParams| c < p.comps.len() && !p.comps[c].style.reversible;
    lossy(&cs.main_params)
        || cs
            .tiles
            .iter()
            .flatten()
            .any(|t| t.own.as_ref().is_some_and(lossy))
}

/// The DC level shift (T.800 G.1.2) and the range of a component's samples.
fn level(plane: &Plane) -> (i64, i64, i64) {
    let p = u32::from(plane.precision);
    if plane.signed {
        (0, -(1i64 << (p - 1)), (1i64 << (p - 1)) - 1)
    } else {
        (1i64 << (p - 1), 0, (1i64 << p) - 1)
    }
}

/// Writes a tile-component's region with the DC level: what coefficients
/// that are all zero give.
fn fill(target: &mut Target<'_>, index: usize, region: Rect, channels: usize) {
    let _pack = timing::scope(Stage::Pack);
    match target {
        Target::Planes(planes) => {
            let plane = &mut planes[index];
            let (dc, _, _) = level(plane);
            let pw = plane.width as usize;
            for y in region.y0..region.y1 {
                let row = (y - plane.y0) as usize * pw;
                for x in region.x0..region.x1 {
                    let i = row + (x - plane.x0) as usize;
                    match &mut plane.samples {
                        Samples::I32(v) => v[i] = dc as i32,
                        Samples::I64(v) => v[i] = dc,
                        Samples::F32(v) => v[i] = dc as f32,
                        Samples::F64(v) => v[i] = dc as f64,
                    }
                }
            }
        }
        Target::Pixels {
            out,
            stride,
            height,
            x0,
            y0,
            flip,
            skip,
            rgba,
            ..
        } => {
            let size = if *rgba { 4 } else { channels };
            for y in region.y0..region.y1 {
                let row = output::flip_row((y - *y0) as usize, *height as usize, *flip);
                let start = (row - *skip) * *stride + (region.x0 - *x0) as usize * size;
                let pixels =
                    out[start..start + region.width() as usize * size].chunks_exact_mut(size);
                for px in pixels {
                    put_channel(px, index, channels, 128, *rgba);
                }
            }
        }
        Target::Wide(wide) => {
            let (dc, _, _) = wide.level(index);
            let v = wide.kinds[index].2.apply(dc as i32);
            for y in region.y0..region.y1 {
                let row = wide.row(region, y);
                for px in row.chunks_exact_mut(channels) {
                    px[index] = v;
                }
            }
        }
    }
}

/// Writes an 8-bit plane's samples into channel `index` of the pixels, or
/// a plane of up to 16 bits' into 16-bit pixels.
fn put_plane(target: &mut Target<'_>, index: usize, channels: usize, plane: &Plane) {
    let _pack = timing::scope(Stage::Pack);
    if let Target::Wide(wide) = target {
        let scale = wide.kinds[index].2;
        let rect = Rect {
            x0: plane.x0,
            y0: plane.y0,
            x1: plane.x0 + plane.width,
            y1: plane.y0 + plane.height,
        };
        for y in 0..plane.height {
            let row = wide.row(rect, plane.y0 + y);
            for (x, px) in row.chunks_exact_mut(channels).enumerate() {
                px[index] = scale.apply(plane.get(x as u32, y) as i32);
            }
        }
        return;
    }
    let Target::Pixels {
        out,
        stride,
        height,
        x0,
        y0,
        flip,
        skip,
        rgba,
        ..
    } = target
    else {
        return;
    };
    let size = if *rgba { 4 } else { channels };
    for y in 0..plane.height {
        let row = output::flip_row((plane.y0 + y - *y0) as usize, *height as usize, *flip);
        let start = (row - *skip) * *stride + (plane.x0 - *x0) as usize * size;
        let pixels = out[start..start + plane.width as usize * size].chunks_exact_mut(size);
        for (x, px) in pixels.enumerate() {
            let v = plane.get(x as u32, y).clamp(0, 255) as u8;
            put_channel(px, index, channels, v, *rgba);
        }
    }
}

/// Writes the samples within `window` of a tile-component decoded over
/// `decoded` into its plane: level shift, then rounding and clamping for
/// integer planes.
fn store(plane: &mut Plane, window: Rect, decoded: Rect, work: &Work) {
    let _pack = timing::scope(Stage::Pack);
    let (dc, lo, hi) = level(plane);
    let pw = plane.width as usize;
    let dw = decoded.width() as usize;
    let get_int = |i: usize| -> i64 {
        match work {
            Work::I32(v) => i64::from(v[i]),
            Work::I64(v) => v[i],
            Work::F32(v) => {
                let r = v[i].round_ties_even();
                if r.is_finite() { r as i64 } else { 0 }
            }
            Work::F64(v) => {
                let r = v[i].round_ties_even();
                if r.is_finite() { r as i64 } else { 0 }
            }
        }
    };
    let get_float = |i: usize| -> f64 {
        match work {
            Work::I32(v) => f64::from(v[i]),
            Work::I64(v) => v[i] as f64,
            Work::F32(v) => f64::from(v[i]),
            Work::F64(v) => v[i],
        }
    };
    for y in 0..window.height() as usize {
        let row = (window.y0 - plane.y0) as usize + y;
        let base = row * pw + (window.x0 - plane.x0) as usize;
        let from = ((window.y0 - decoded.y0) as usize + y) * dw + (window.x0 - decoded.x0) as usize;
        for x in 0..window.width() as usize {
            let src = from + x;
            let i = base + x;
            match &mut plane.samples {
                Samples::I32(v) => v[i] = (get_int(src).saturating_add(dc)).clamp(lo, hi) as i32,
                Samples::I64(v) => v[i] = (get_int(src).saturating_add(dc)).clamp(lo, hi),
                Samples::F32(v) => v[i] = (get_float(src) + dc as f64) as f32,
                Samples::F64(v) => v[i] = get_float(src) + dc as f64,
            }
        }
    }
}

/// The inverse colour transform (T.800 G.2 and G.3) on the first three
/// components: the RCT for reversible components, the ICT otherwise.
fn colour_transform(work: &mut [Option<(Work, Rect)>]) -> Result<(), Error> {
    let _pack = timing::scope(Stage::Pack);
    let [a, b, c] = work else {
        return Ok(());
    };
    let (Some((a, _)), Some((b, _)), Some((c, _))) = (a, b, c) else {
        return Ok(());
    };
    // Bring the three to one sample type.
    let wide_int = [&*a, &*b, &*c].iter().any(|w| matches!(w, Work::I64(_)));
    let wide_float = [&*a, &*b, &*c].iter().any(|w| matches!(w, Work::F64(_)));
    for w in [&mut *a, &mut *b, &mut *c] {
        widen(w, wide_int, wide_float)?;
    }
    match (a, b, c) {
        (Work::I32(y), Work::I32(u), Work::I32(v)) => kernels::rct_i32(y, u, v),
        (Work::I64(y), Work::I64(u), Work::I64(v)) => kernels::rct_i64(y, u, v),
        (Work::F32(y), Work::F32(u), Work::F32(v)) => {
            for ((y, u), v) in y.iter_mut().zip(u.iter_mut()).zip(v.iter_mut()) {
                let [r, g, b] = kernels::ict_pixel_f64(f64::from(*y), f64::from(*u), f64::from(*v));
                (*y, *u, *v) = (r as f32, g as f32, b as f32);
            }
        }
        (Work::F64(y), Work::F64(u), Work::F64(v)) => {
            for ((y, u), v) in y.iter_mut().zip(u.iter_mut()).zip(v.iter_mut()) {
                [*y, *u, *v] = kernels::ict_pixel_f64(*y, *u, *v);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Widens 32-bit samples to 64 bits: integers where `int`, floating point
/// where `float`.
fn widen(w: &mut Work, int: bool, float: bool) -> Result<(), Error> {
    fn wider<A: Copy, B: From<A>>(v: &[A]) -> Result<Vec<B>, Error> {
        let mut out = Vec::new();
        out.try_reserve_exact(v.len())?;
        out.extend(v.iter().map(|&s| B::from(s)));
        Ok(out)
    }
    match w {
        Work::I32(v) if int => *w = Work::I64(wider(v)?),
        Work::F32(v) if float => *w = Work::F64(wider(v)?),
        _ => {}
    }
    Ok(())
}

/// Reach over a decode's tiles.
pub(crate) struct ReachAcc {
    layers: [u16; output::REACH_LEVELS],
    /// The fewest discards counted: those of a decode that discards levels,
    /// which reads no packet past the resolutions it keeps (`Keep::stop`).
    first: u8,
    count: usize,
    complete: bool,
    /// Whether a tile has been counted. Until one is, `layers` holds no
    /// count: its `u16::MAX` is also what a codestream of 65 535 layers,
    /// all of them whole, comes to.
    counted: bool,
}

impl ReachAcc {
    /// The reach of a codestream whose tile-components have at least
    /// `levels` levels, counted for `first` discards and more.
    pub(crate) fn new(levels: u8, first: u8) -> Self {
        Self {
            layers: [u16::MAX; output::REACH_LEVELS],
            first,
            count: (usize::from(levels) + 1).min(output::REACH_LEVELS),
            complete: true,
            counted: false,
        }
    }

    pub(crate) fn missing(&mut self) {
        self.layers.fill(0);
        self.complete = false;
        self.counted = true;
    }

    pub(crate) fn add(&mut self, tile: &Tile, layers: u16) {
        // For each discard, the least layers the precincts of the
        // resolutions it keeps have whole: each tile-component's least up
        // to each resolution, from its lowest.
        let mut least = [layers; output::REACH_LEVELS];
        for c in 0..tile.comps.len() {
            let res = tile.comp_resolutions(c);
            let levels = usize::from(tile.comps[c].levels);
            // One that samples none of the tile has no precinct at all.
            if res[levels].pw == 0 || res[levels].ph == 0 {
                continue;
            }
            let mut upto = [u16::MAX; output::REACH_LEVELS];
            let mut so_far = u16::MAX;
            for (r, rr) in res.iter().enumerate() {
                for p in tile.res_precincts(rr) {
                    so_far = so_far.min(p.complete);
                }
                upto[r] = so_far;
            }
            for (d, l) in least[..self.count].iter_mut().enumerate() {
                if let Some(top) = levels.checked_sub(d) {
                    *l = (*l).min(upto[top]);
                }
            }
        }
        for (slot, l) in self.layers[..self.count].iter_mut().zip(least) {
            *slot = (*slot).min(l);
        }
        let whole = tile.precincts.iter().all(|p| p.complete >= layers);
        self.complete &= whole;
        self.counted = true;
    }

    /// Counts the tile last added as not read whole, whatever its packets
    /// hold: a decode that discards levels stopped reading it before
    /// packets that came after the last of the resolutions it keeps.
    pub(crate) fn cut_short(&mut self) {
        self.complete = false;
    }

    /// Counts the tiles `other` has counted as well.
    fn merge(&mut self, other: &Self) {
        for (mine, theirs) in self.layers.iter_mut().zip(other.layers) {
            *mine = (*mine).min(theirs);
        }
        self.complete &= other.complete;
        self.counted |= other.counted;
    }

    pub(crate) fn finish(self) -> Reach {
        let mut layers = self.layers;
        // Only the first `count` discards have a count, and those only once
        // a tile has been counted.
        let counted = if self.counted { self.count } else { 0 };
        layers[counted..].fill(0);
        // Fewer discards than the first were read in part, if at all.
        layers[..usize::from(self.first).min(counted)].fill(0);
        Reach {
            layers,
            first: self.first,
            count: self.count as u8,
            complete: self.complete,
        }
    }
}

mod at_once;
#[cfg(feature = "rows")]
mod rows;
#[cfg(feature = "rows")]
pub(crate) use rows::mip_size_of;

#[cfg(test)]
mod tests;
