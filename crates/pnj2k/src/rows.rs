//! Rows a decode hands out as it makes them, and the mip levels below
//! them ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
//!
//! Under the conditions that method lists, the rows of the resolution
//! decoded are written a band of four at a time into a buffer of four rows,
//! and handed out as each band is done. Other decodes make the image first,
//! and hand out its rows from there.
//!
//! A full decode makes every lower resolution's lines on its way up, each
//! once and in order, as the level above takes it: the pipeline's taps
//! ([`RowTap`]) copy each such line out as it is made final, and the lines of
//! every channel at a row are put through the colour transform and into
//! pixels as the resolution decoded is. So the mip chain comes with no
//! second decode and no image of the decode's size. A level the
//! codestream has no resolution for is the rounded mean of each two by two
//! pixels of the level above, made from that level's rows as they come,
//! and so is every level below the first under box mips, the default
//! ([`MipFilter`]), whose taps take nothing.
//!
//! Without the `rows` feature a [`RowTap`] holds nothing and its calls do
//! nothing, so the pipeline's code is what it was.

#[cfg(not(feature = "rows"))]
use std::marker::PhantomData;

#[cfg(feature = "rows")]
pub(crate) use on::{BAND, Outlet, Plan, Source, Tapped, Taps, mip_size};
#[cfg(feature = "rows")]
pub use on::{MipFilter, Mips, RowSink, Rows};

/// The chain a line comes from, which a chain sets as it hands a line out:
/// the component, the resolution it hands out, and the factor its lowest
/// resolution's samples carry. Nothing without the `rows` feature.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ChainTap {
    #[cfg(feature = "rows")]
    comp: u16,
    #[cfg(feature = "rows")]
    top: u8,
    #[cfg(feature = "rows")]
    lowest: f32,
}

impl ChainTap {
    /// The chain of component `comp` handing out resolution `top`, whose
    /// lowest resolution's samples carry the factor `lowest`.
    #[cfg(feature = "rows")]
    pub(crate) fn new(comp: usize, top: u8, lowest: f64) -> Self {
        Self {
            comp: comp as u16,
            top,
            lowest: lowest as f32,
        }
    }
}

/// Where a decode's taps lead: the rows of pixels it hands out, and the
/// lines of the resolutions below the one decoded as each is made final.
/// None in a decode that hands out no rows, and always without the `rows`
/// feature.
#[derive(Clone, Copy, Default)]
pub(crate) struct RowTap<'a> {
    #[cfg(feature = "rows")]
    to: Option<&'a (dyn Taps + 'a)>,
    /// The chain whose lines pass ([`ChainTap`]).
    pub(crate) at: ChainTap,
    #[cfg(not(feature = "rows"))]
    none: PhantomData<&'a ()>,
}

impl std::fmt::Debug for RowTap<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowTap").field("on", &self.on()).finish()
    }
}

#[cfg_attr(
    not(feature = "rows"),
    expect(
        clippy::elidable_lifetime_names,
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the forms the `rows` feature's take"
    )
)]
impl<'a> RowTap<'a> {
    /// No tap.
    pub(crate) const NONE: RowTap<'static> = RowTap {
        #[cfg(feature = "rows")]
        to: None,
        at: ChainTap {
            #[cfg(feature = "rows")]
            comp: 0,
            #[cfg(feature = "rows")]
            top: 0,
            #[cfg(feature = "rows")]
            lowest: 1.0,
        },
        #[cfg(not(feature = "rows"))]
        none: PhantomData,
    };

    /// A tap to `to`.
    #[cfg(feature = "rows")]
    pub(crate) fn to(to: &'a (dyn Taps + 'a)) -> Self {
        Self {
            to: Some(to),
            at: ChainTap::default(),
        }
    }

    /// Whether the decode hands out rows.
    #[inline(always)]
    pub(crate) fn on(&self) -> bool {
        #[cfg(feature = "rows")]
        return self.to.is_some();
        #[cfg(not(feature = "rows"))]
        false
    }

    /// Line `v` of resolution `res` of the chain at [`at`](Self::at),
    /// final: its samples of `line`, of the 5/3 where `reversible`.
    #[inline(always)]
    pub(crate) fn line<T: crate::pipeline::Lane>(
        &self,
        res: usize,
        v: u32,
        line: &[T],
        reversible: bool,
    ) {
        #[cfg(feature = "rows")]
        if let Some(to) = self.to {
            to.line(self.at, res as u8, v, T::tapped(line, reversible));
        }
        #[cfg(not(feature = "rows"))]
        let _ = (res, v, line, reversible);
    }

    /// Starts a tile, whose colour transform joins the first three
    /// channels where `mct`, of a decode that counts `counted` bytes
    /// against its limit.
    #[inline(always)]
    pub(crate) fn tile(&self, mct: bool, counted: u64) -> Result<(), crate::Error> {
        #[cfg(feature = "rows")]
        if let Some(to) = self.to {
            return to.tile(mct, counted);
        }
        let _ = (mct, counted);
        Ok(())
    }

    /// Notes that the decode counts `counted` bytes against its limit.
    #[inline(always)]
    pub(crate) fn count(&self, counted: u64) -> Result<(), crate::Error> {
        #[cfg(feature = "rows")]
        if let Some(to) = self.to {
            return to.count(counted);
        }
        let _ = counted;
        Ok(())
    }

    /// Hands out the band of rows of the resolution decoded from `top`,
    /// `count` of them, the first at the start of `band` and each `stride`
    /// bytes on from the one before.
    #[cfg(feature = "rows")]
    pub(crate) fn base(
        &self,
        top: u32,
        count: u32,
        band: &[u8],
        stride: usize,
    ) -> Result<(), crate::Error> {
        match self.to {
            Some(to) => to.base(top, count, band, stride),
            None => Ok(()),
        }
    }
}

#[cfg(feature = "rows")]
mod on {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use fearless_simd::Level as Isa;

    use crate::decoder::DECODED_BYTES;
    use crate::output::PixelFormat;
    use crate::timing::{self, Stage};
    use crate::transform::{kernels, vector};
    use crate::{Error, limits};

    use super::ChainTap;

    /// The rows of a band: four, but at the end of a level.
    pub(crate) const BAND: u32 = 4;

    /// The most channels a decode hands out rows of.
    const CHANNELS: usize = 4;

    /// Up to four rows of one level of a decode's mip chain, in the
    /// decode's pixel format: what a decode hands a [`RowSink`].
    ///
    /// Level 0 is the resolution decoded; level `m` is half the one above
    /// it each way, rounded down and at least 1, as a GPU's mip chain is
    /// ([`Codestream::mip_size`](crate::Codestream::mip_size)). A level's
    /// rows come top to bottom, four at a time from a row that is a
    /// multiple of four, and its last band has the 1 to 4 rows left.
    #[derive(Clone, Copy, Debug)]
    pub struct Rows<'a> {
        level: u8,
        top: u32,
        width: u32,
        height: u32,
        format: PixelFormat,
        stride: usize,
        pixels: &'a [u8],
    }

    impl<'a> Rows<'a> {
        /// The mip level, 0 for the resolution decoded.
        #[must_use]
        pub fn level(&self) -> u8 {
            self.level
        }

        /// The first row's place in its level, from 0 at the top.
        #[must_use]
        pub fn top(&self) -> u32 {
            self.top
        }

        /// The width of the level, and of each row, in pixels.
        #[must_use]
        pub fn width(&self) -> u32 {
            self.width
        }

        /// The rows given: four, or the 1 to 4 left at a level's bottom.
        #[must_use]
        pub fn height(&self) -> u32 {
            self.height
        }

        /// The pixel format: [`PixelFormat::Gray8`],
        /// [`PixelFormat::GrayAlpha8`], [`PixelFormat::Rgb8`] or
        /// [`PixelFormat::Rgba8`].
        #[must_use]
        pub fn format(&self) -> PixelFormat {
            self.format
        }

        /// The bytes from the start of one row to the next.
        #[must_use]
        pub fn stride(&self) -> usize {
            self.stride
        }

        /// The rows' bytes: from the first row's first pixel to the last
        /// row's last, the rows `stride` bytes apart.
        #[must_use]
        pub fn pixels(&self) -> &'a [u8] {
            self.pixels
        }

        /// The pixels of row `k` of the band, from 0.
        ///
        /// # Panics
        ///
        /// Where `k` is not below [`height`](Self::height).
        #[must_use]
        pub fn row(&self, k: u32) -> &'a [u8] {
            assert!(k < self.height, "row {k} of a band of {}", self.height);
            let start = k as usize * self.stride;
            &self.pixels[start..start + self.width as usize * self.format.channels()]
        }
    }

    /// What takes the rows of a decode as it makes them
    /// ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
    ///
    /// A decode hands its sink one band at a time, and every band once.
    /// Where the decode runs on an executor the calls may come from one of
    /// its threads, though never two at once, and so a sink is `Send`.
    pub trait RowSink: Send {
        /// Takes a band of rows. An error ends the decode, which gives it.
        ///
        /// # Errors
        ///
        /// Whatever the sink finds wrong; the decode stops and returns it.
        fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error>;
    }

    /// How the levels of a mip chain below the first are made.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum MipFilter {
        /// From the codestream's resolutions below the one decoded, where
        /// it has them, made from the lines a decode passes through with no
        /// second decode; below the codestream's lowest resolution, and
        /// where the image is decoded first, the rounded mean of each two by
        /// two pixels of the level above.
        ///
        /// A resolution's samples are the wavelet's low band: a sharper
        /// filter than a box, each sample on a pixel of the level above
        /// rather than between two. Level `m` therefore sits `(2^m - 1) / 2`
        /// pixels of the first level up and to the left of a GPU's box mip,
        /// about half a pixel of its own, which a renderer sampling between
        /// levels shows as detail moving a little as the level changes.
        /// It costs what [`MipFilter::Box`] does, within a percent.
        Wavelet,
        /// Every level below the first the rounded mean of each two by two
        /// pixels of the level above, made from its rows as they come: a
        /// GPU's box mips. The default.
        #[default]
        Box,
    }

    /// How a decode, or an encode of pixels, makes the mip levels below
    /// the first ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub struct Mips {
        /// How each level below the first is made.
        pub filter: MipFilter,
        /// An alpha-test cutoff: where set, each level below the first has
        /// its alpha scaled so that the share of its pixels with alpha at
        /// or above the cutoff is as near level 0's as one scale brings it:
        /// a level of one pixel has none or all. An image without alpha, and
        /// a cutoff of 0, which every pixel passes, are left as made.
        pub coverage: Option<u8>,
    }

    impl Mips {
        /// Box mips, alpha as made.
        #[must_use]
        pub const fn new() -> Self {
            Self {
                filter: MipFilter::Box,
                coverage: None,
            }
        }

        /// These options with the levels made by `filter`.
        #[must_use]
        pub const fn filter(mut self, filter: MipFilter) -> Self {
            self.filter = filter;
            self
        }

        /// These options with the levels' alpha scaled to bring their
        /// coverage at `cutoff` as near level 0's as one scale can.
        #[must_use]
        pub const fn coverage(mut self, cutoff: u8) -> Self {
            self.coverage = Some(cutoff);
            self
        }
    }

    /// The size of mip level `level` of an image of `width` by `height`:
    /// each halved `level` times, rounded down and at least 1.
    pub(crate) fn mip_size(width: u32, height: u32, level: u8) -> (u32, u32) {
        let half = |n: u32| n.checked_shr(u32::from(level)).unwrap_or(0).max(1);
        (half(width), half(height))
    }

    /// A line a tap gives, by the arithmetic its chain runs in.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Tapped<'a> {
        /// The 9/7 in 16-bit fixed point.
        Fix(&'a [i16]),
        /// The 5/3 in 16-bit integers.
        Rev16(&'a [i16]),
        /// The 5/3 in 32-bit integers.
        Rev32(&'a [i32]),
        /// The 9/7 in floating point.
        Float(&'a [f32]),
    }

    impl Tapped<'_> {
        /// The bytes of its samples.
        fn bytes(&self) -> u64 {
            let bytes = match self {
                Self::Fix(s) | Self::Rev16(s) => size_of_val(*s),
                Self::Rev32(s) => size_of_val(*s),
                Self::Float(s) => size_of_val(*s),
            };
            bytes as u64
        }
    }

    /// What a decode's taps lead to ([`super::RowTap`]).
    pub(crate) trait Taps: Sync {
        /// Line `v` of resolution `res` of the chain `at`, final.
        fn line(&self, at: ChainTap, res: u8, v: u32, line: Tapped<'_>);

        /// The band of the resolution decoded from row `top`, `count` rows,
        /// the first at the start of `band` and each `stride` bytes on.
        fn base(&self, top: u32, count: u32, band: &[u8], stride: usize) -> Result<(), Error>;

        /// A tile starts, whose colour transform joins the first three
        /// channels where `mct`, of a decode that counts `counted` bytes.
        fn tile(&self, mct: bool, counted: u64) -> Result<(), Error>;

        /// The decode counts `counted` bytes against its limit from here.
        fn count(&self, counted: u64) -> Result<(), Error>;
    }

    /// A line copied out of its chain, waiting for the other channels' at
    /// its row.
    #[derive(Debug)]
    enum Line {
        Fix(Vec<i16>),
        Rev16(Vec<i16>),
        Rev32(Vec<i32>),
        Float(Vec<f32>),
    }

    impl Line {
        /// Whether `tapped` could be copied into this line's buffer as it
        /// is: of its kind, and no longer than it.
        fn holds(&self, tapped: &Tapped<'_>) -> bool {
            let alike = matches!(
                (self, tapped),
                (Self::Fix(_), Tapped::Fix(_))
                    | (Self::Rev16(_), Tapped::Rev16(_))
                    | (Self::Rev32(_), Tapped::Rev32(_))
                    | (Self::Float(_), Tapped::Float(_))
            );
            alike && tapped.bytes() <= self.bytes()
        }

        /// The bytes of its buffer.
        fn bytes(&self) -> u64 {
            match self {
                Self::Fix(v) | Self::Rev16(v) => limits::held(v),
                Self::Rev32(v) => limits::held(v),
                Self::Float(v) => limits::held(v),
            }
        }

        /// A line of `tapped`, its samples divided by `factor` where that
        /// is not 1, in the buffer of `spare`, which [`holds`](Self::holds)
        /// it, or in one of its own.
        fn of(tapped: Tapped<'_>, factor: f32, spare: Option<Self>) -> Result<Self, Error> {
            #[expect(clippy::float_cmp, reason = "1.0 is given exactly")]
            let scaled = factor != 1.0;
            Ok(match tapped {
                Tapped::Fix(s) => {
                    let mut v = match spare {
                        Some(Self::Fix(v)) => v,
                        _ => Vec::new(),
                    };
                    fill(&mut v, s)?;
                    if scaled {
                        for x in &mut v {
                            *x = (f32::from(*x) / factor)
                                .round()
                                .clamp(f32::from(i16::MIN), f32::from(i16::MAX))
                                as i16;
                        }
                    }
                    Self::Fix(v)
                }
                Tapped::Rev16(s) => {
                    let mut v = match spare {
                        Some(Self::Rev16(v)) => v,
                        _ => Vec::new(),
                    };
                    fill(&mut v, s)?;
                    Self::Rev16(v)
                }
                Tapped::Rev32(s) => {
                    let mut v = match spare {
                        Some(Self::Rev32(v)) => v,
                        _ => Vec::new(),
                    };
                    fill(&mut v, s)?;
                    Self::Rev32(v)
                }
                Tapped::Float(s) => {
                    let mut v = match spare {
                        Some(Self::Float(v)) => v,
                        _ => Vec::new(),
                    };
                    fill(&mut v, s)?;
                    if scaled {
                        for x in &mut v {
                            *x /= factor;
                        }
                    }
                    Self::Float(v)
                }
            })
        }

        fn len(&self) -> usize {
            match self {
                Self::Fix(v) | Self::Rev16(v) => v.len(),
                Self::Rev32(v) => v.len(),
                Self::Float(v) => v.len(),
            }
        }
    }

    /// Makes `v` a copy of `from`.
    fn fill<T: Copy>(v: &mut Vec<T>, from: &[T]) -> Result<(), Error> {
        v.clear();
        v.try_reserve_exact(from.len())?;
        v.extend_from_slice(from);
        Ok(())
    }

    /// Where a level's rows come from.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Source {
        /// The resolution decoded, written by the decode into a band of
        /// its own.
        Decoded,
        /// A lower resolution the decode passes through, whose first row is
        /// row `y0` of the resolution's grid.
        Passed { y0: u32 },
        /// The rounded mean of each two by two pixels of the level above.
        Halved,
    }

    /// One level of the mip chain as it is handed out.
    #[derive(Debug)]
    struct Level {
        /// The size handed out.
        width: u32,
        height: u32,
        /// The pixels a row of the band holds: of a resolution passed, its
        /// own width, which may be one more than the width handed out.
        span: usize,
        source: Source,
        /// The band being made: [`BAND`] rows of `span` pixels.
        band: Vec<u8>,
        /// The band's first row.
        top: u32,
        /// The rows made so far.
        made: u32,
        /// Of a resolution passed, each channel's lines waiting for the
        /// others' at their row, by row, and the buffers of lines done.
        waiting: [VecDeque<(u32, Line)>; CHANNELS],
        spare: [Vec<Line>; CHANNELS],
        /// Where the level goes out flipped: its last eight rows fed, by
        /// row mod 8, a band of them reversed, the rows fed, and the
        /// flipped band to hand out next, by its first row.
        ring: Vec<u8>,
        reversed: Vec<u8>,
        fed: u32,
        next: Option<u32>,
        /// Where the level's alpha is scaled to keep level 0's coverage:
        /// every row, until level 0 is done.
        whole: Vec<u8>,
    }

    /// The rows of a decode on their way to its [`RowSink`]: the mip
    /// levels below the resolution decoded made from the lines its taps
    /// give and from the levels above, each band handed out as it is done.
    pub(crate) struct Outlet<'s> {
        sink: &'s mut dyn RowSink,
        /// The rows of each level handed out already, by an earlier
        /// attempt at the same decode too: such rows are the same, and are
        /// not handed out again.
        sent: &'s mut [u32],
        format: PixelFormat,
        channels: usize,
        /// The first component whose samples are the first channel.
        first: u16,
        /// Whether the colour transform joins the first three channels.
        mct: bool,
        isa: Isa,
        levels: Vec<Level>,
        /// The first error a sink gave, or a level met.
        error: Option<Error>,
        /// The rows of each level an earlier attempt handed out: a band of
        /// rows from the image's first to its last below this is not handed
        /// out again.
        before: Vec<u32>,
        /// Whether each level goes out flipped, its last row first.
        flip: bool,
        /// The alpha-test cutoff whose coverage at level 0 the levels below
        /// keep, where the image has alpha, and its alpha channel.
        coverage: Option<(u8, usize)>,
        /// Level 0's pixels passing an alpha test at the cutoff, and all.
        passed: (u64, u64),
        room: Room,
    }

    impl std::fmt::Debug for Outlet<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Outlet")
                .field("format", &self.format)
                .field("levels", &self.levels)
                .finish_non_exhaustive()
        }
    }

    /// How a level of an [`Outlet`] is made: its size handed out, the
    /// width of its rows as made, and where they come from.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Plan {
        pub(crate) width: u32,
        pub(crate) height: u32,
        pub(crate) span: u32,
        pub(crate) source: Source,
    }

    /// The bytes an [`Outlet`] holds of one level.
    struct Held {
        /// The band being made, but of the resolution decoded, which the
        /// decode holds.
        band: u64,
        /// The rows fed last and a band of them reversed, where the level
        /// goes out flipped.
        ring: u64,
        reversed: u64,
        /// Every row, where the level's alpha is scaled.
        whole: u64,
    }

    impl Plan {
        /// What is held of the level, of pixels of `channels`, flipped where
        /// `flip` and its alpha scaled where `scaled`.
        fn held(&self, channels: usize, flip: bool, scaled: bool) -> Held {
            let of = |on: bool, rows: u32, width: u32| {
                let row = u64::from(width) * channels as u64;
                if on {
                    row.saturating_mul(u64::from(rows))
                } else {
                    0
                }
            };
            Held {
                band: of(self.source != Source::Decoded, BAND, self.span),
                ring: of(flip, 2 * BAND, self.width),
                reversed: of(flip, BAND, self.width),
                whole: of(scaled, self.height, self.width),
            }
        }
    }

    /// What a decode counts against
    /// [`max_decoded_bytes`](crate::Limits::max_decoded_bytes) while it hands
    /// out its rows.
    #[derive(Clone, Copy, Debug)]
    struct Room {
        limit: u64,
        /// The decode's count, what is held of the levels in it.
        counted: u64,
        /// The lines waiting for other channels', which no count has before
        /// they come: as many as one channel's come ahead of another's.
        lines: u64,
    }

    impl Room {
        /// Checks that `more` bytes are within the limit.
        fn check(&self, more: u64) -> Result<(), Error> {
            let value = self.counted.saturating_add(self.lines).saturating_add(more);
            limits::check(DECODED_BYTES, value, self.limit)
        }
    }

    /// A buffer of `len` bytes.
    fn zeroed(len: u64) -> Result<Vec<u8>, Error> {
        let len = usize::try_from(len).map_err(|_| Error::OutOfMemory)?;
        let mut v = Vec::new();
        v.try_reserve_exact(len)?;
        v.resize(len, 0);
        Ok(v)
    }

    /// The cutoff whose coverage the levels below the first keep, and the
    /// alpha channel, where `coverage` asks for one that pixels of `format`
    /// can fail.
    fn scaled_to(format: PixelFormat, coverage: Option<u8>) -> Option<(u8, usize)> {
        let channels = format.channels();
        let alpha = matches!(channels, 2 | 4).then_some(channels - 1);
        coverage.filter(|&c| c > 0).zip(alpha)
    }

    impl<'s> Outlet<'s> {
        /// The bytes an outlet for levels as `plans` say holds, as
        /// [`new`](Self::new) takes them, but for the lines waiting for
        /// other channels', which it counts as they come
        /// ([`within`](Self::within)).
        pub(crate) fn bytes(
            format: PixelFormat,
            plans: &[Plan],
            (flip, coverage): (bool, Option<u8>),
        ) -> u64 {
            let scaled = scaled_to(format, coverage).is_some();
            let lists = plans.len() * (size_of::<Level>() + size_of::<u32>());
            plans
                .iter()
                .enumerate()
                .map(|(m, p)| p.held(format.channels(), flip, scaled && m > 0))
                .flat_map(|h| [h.band, h.ring, h.reversed, h.whole])
                .fold(lists as u64, u64::saturating_add)
        }

        /// An outlet to `sink` for levels as `plans` say, the first the
        /// resolution decoded, of pixels in `format` whose first channel is
        /// component `first`, through the colour transform where `mct`,
        /// with the kernels of `isa`; each level flipped where `flip`, and
        /// the levels below the first keeping its alpha coverage at
        /// `coverage`'s cutoff where it is set.
        pub(crate) fn new(
            sink: &'s mut dyn RowSink,
            sent: &'s mut [u32],
            format: PixelFormat,
            (first, mct): (u16, bool),
            isa: Isa,
            plans: &[Plan],
            (flip, coverage): (bool, Option<u8>),
        ) -> Result<Self, Error> {
            let channels = format.channels();
            let coverage = scaled_to(format, coverage);
            let mut levels = Vec::new();
            levels.try_reserve_exact(plans.len())?;
            for (m, p) in plans.iter().enumerate() {
                let held = p.held(channels, flip, coverage.is_some() && m > 0);
                levels.push(Level {
                    width: p.width,
                    height: p.height,
                    span: p.span as usize,
                    source: p.source,
                    band: zeroed(held.band)?,
                    top: 0,
                    made: 0,
                    waiting: Default::default(),
                    spare: Default::default(),
                    ring: zeroed(held.ring)?,
                    reversed: zeroed(held.reversed)?,
                    fed: 0,
                    next: Some((p.height - 1) / BAND * BAND),
                    whole: zeroed(held.whole)?,
                });
            }
            let mut before = Vec::new();
            before.try_reserve_exact(sent.len())?;
            before.extend_from_slice(sent);
            Ok(Self {
                sink,
                sent,
                format,
                channels,
                first,
                mct,
                isa,
                levels,
                error: None,
                before,
                flip,
                coverage,
                passed: (0, 0),
                room: Room {
                    limit: u64::MAX,
                    counted: 0,
                    lines: 0,
                },
            })
        }

        /// The outlet holding the lines that wait for other channels' to
        /// `limit` bytes, with the `counted` bytes the decode counts.
        pub(crate) fn within(mut self, limit: u64, counted: u64) -> Self {
            self.room = Room {
                limit,
                counted,
                lines: 0,
            };
            self
        }

        /// Takes `counted` for the bytes the decode counts, and lets the
        /// buffers of lines done go where they are then past the limit.
        fn count(&mut self, counted: u64) -> Result<(), Error> {
            self.room.counted = counted;
            if self.room.check(0).is_err() {
                for line in self
                    .levels
                    .iter_mut()
                    .flat_map(|l| &mut l.spare)
                    .flat_map(|s| s.drain(..))
                {
                    self.room.lines -= line.bytes();
                }
            }
            self.room.check(0)
        }

        /// Hands out the band of the resolution decoded from row `top`,
        /// `count` rows, the first at the start of `band` and each `stride`
        /// bytes on, and the rows of the levels made from it.
        pub(crate) fn base_band(
            &mut self,
            top: u32,
            count: u32,
            band: &[u8],
            stride: usize,
        ) -> Result<(), Error> {
            // The levels made; the sink's own time is the rest.
            let _pack = timing::scope(Stage::Pack);
            self.send(0, top, count, band, stride);
            match &self.error {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }

        /// Checks that every level was made whole, hands out the levels
        /// held for the alpha coverage, and gives the first error met.
        pub(crate) fn finish(mut self) -> Result<(), Error> {
            let _pack = timing::scope(Stage::Pack);
            if let Some(e) = self.error {
                return Err(e);
            }
            for (m, level) in self.levels.iter().enumerate() {
                if level.source != Source::Decoded && level.made < level.height {
                    debug_assert!(false, "mip level {m} made to row {}", level.made);
                    return Err(Error::InvalidRequest(
                        "a mip level's rows were not all made",
                    ));
                }
            }
            if let Some((cutoff, alpha)) = self.coverage {
                let ch = self.channels;
                for m in 1..self.levels.len() {
                    let mut whole = std::mem::take(&mut self.levels[m].whole);
                    let scale = coverage_scale(&histogram(&whole, ch), cutoff, self.passed);
                    let mut to = [0u8; 256];
                    for (a, t) in to.iter_mut().enumerate() {
                        *t = scaled(a as u8, scale);
                    }
                    if to.iter().enumerate().any(|(a, &t)| usize::from(t) != a) {
                        for px in whole.chunks_exact_mut(ch) {
                            px[alpha] = to[usize::from(px[alpha])];
                        }
                    }
                    let (row, height) = (self.levels[m].width as usize * ch, self.levels[m].height);
                    for top in (0..height).step_by(BAND as usize) {
                        let count = BAND.min(height - top);
                        self.hand_out(m, top, count, &whole[top as usize * row..], row);
                        if let Some(e) = self.error {
                            return Err(e);
                        }
                    }
                }
            }
            match self.error {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }

        /// Hands out the band of level `m` from row `top`, `count` rows, the
        /// first at the start of `pixels` and each `stride` bytes on, and
        /// makes the rows of the level below it from them where they are
        /// made so.
        fn send(&mut self, m: usize, top: u32, count: u32, pixels: &[u8], stride: usize) {
            let (w, h) = (self.levels[m].width, self.levels[m].height);
            let row = w as usize * self.channels;
            match self.coverage {
                // Level 0's alpha counted, the others' held for the scale.
                Some((cutoff, _)) if m == 0 => {
                    for k in 0..count as usize {
                        let line = &pixels[k * stride..k * stride + row];
                        self.passed.0 += passing(line, self.channels, cutoff);
                    }
                    self.passed.1 += u64::from(w) * u64::from(count);
                    self.hand_out(m, top, count, pixels, stride);
                }
                Some(_) => {
                    let whole = &mut self.levels[m].whole;
                    for k in 0..count as usize {
                        let at = (top as usize + k) * row;
                        whole[at..at + row].copy_from_slice(&pixels[k * stride..k * stride + row]);
                    }
                }
                None => self.hand_out(m, top, count, pixels, stride),
            }
            if self
                .levels
                .get(m + 1)
                .is_some_and(|l| l.source == Source::Halved)
            {
                self.halve(m + 1, (w, h), top, count, pixels, stride);
            }
        }

        /// Hands out level `m`'s rows from `top`, `count` of them, the
        /// first at the start of `pixels` and each `stride` bytes on: as
        /// they are, or where the level goes out flipped, into its ring,
        /// each flipped band handed out once its rows are in.
        fn hand_out(&mut self, m: usize, top: u32, count: u32, pixels: &[u8], stride: usize) {
            if !self.flip {
                self.emit(m, top, count, pixels, stride, top + count);
                return;
            }
            let row = self.levels[m].width as usize * self.channels;
            let level = &mut self.levels[m];
            for k in 0..count {
                let at = ((top + k) % (2 * BAND)) as usize * row;
                let from = k as usize * stride;
                level.ring[at..at + row].copy_from_slice(&pixels[from..from + row]);
            }
            level.fed = top + count;
            let height = level.height;
            // A flipped band from row `f` of the flipped level is the
            // image's rows below `height - f`, reversed.
            while let Some(f) = self.levels[m].next {
                let level = &mut self.levels[m];
                let n = BAND.min(height - f);
                let hi = height - f;
                if hi > level.fed {
                    break;
                }
                for t in 0..n {
                    let y = height - 1 - f - t;
                    let from = (y % (2 * BAND)) as usize * row;
                    let to = t as usize * row;
                    level.reversed[to..to + row].copy_from_slice(&level.ring[from..from + row]);
                }
                level.next = f.checked_sub(BAND);
                let reversed = std::mem::take(&mut level.reversed);
                self.emit(m, f, n, &reversed, row, hi);
                self.levels[m].reversed = reversed;
            }
        }

        /// Hands level `m`'s rows from `top`, `count` of them, to the sink,
        /// where they hold rows of the image below `hi` not handed out by an
        /// earlier attempt.
        fn emit(&mut self, m: usize, top: u32, count: u32, pixels: &[u8], stride: usize, hi: u32) {
            if self.error.is_some() || hi <= self.before[m] {
                return;
            }
            let level = &self.levels[m];
            let len = (count as usize - 1) * stride + level.width as usize * self.channels;
            let rows = Rows {
                level: m as u8,
                top,
                width: level.width,
                height: count,
                format: self.format,
                stride,
                pixels: &pixels[..len],
            };
            match self.sink.rows(rows) {
                Ok(()) => self.sent[m] = hi,
                Err(e) => self.error = Some(e),
            }
        }

        /// Makes the rows of level `m` from the band of the level above,
        /// of `size`, from row `top`, `count` rows: each pixel the rounded
        /// mean of the two by two above it, or of those the level above
        /// has where it is one pixel wide or high.
        fn halve(
            &mut self,
            m: usize,
            (above_w, above_h): (u32, u32),
            top: u32,
            count: u32,
            above: &[u8],
            stride: usize,
        ) {
            let (ch, isa) = (self.channels, self.isa);
            let level = &mut self.levels[m];
            let span = level.span * ch;
            let first = top.div_ceil(2);
            let end = (top + count).div_ceil(2).min(level.height);
            let mut done = None;
            for y in first..end {
                let a = 2 * y;
                let b = if a + 1 < above_h { a + 1 } else { a };
                if b >= top + count {
                    break;
                }
                let (ra, rb) = (
                    &above[(a - top) as usize * stride..],
                    &above[(b - top) as usize * stride..],
                );
                let at = (y - level.top) as usize * span;
                let out = &mut level.band[at..at + level.width as usize * ch];
                vector::halve::row(isa, out, ra, rb, above_w as usize, ch);
                level.made = y + 1;
                if level.made.is_multiple_of(BAND) || level.made == level.height {
                    done = Some(level.made);
                    break;
                }
            }
            if let Some(made) = done {
                self.band_done(m, made);
                // The rest of the band above, into the next band.
                let (y, n) = (2 * made, top + count);
                if y < n {
                    let from = (y - top) as usize * stride;
                    self.halve(m, (above_w, above_h), y, n - y, &above[from..], stride);
                }
            }
        }

        /// Hands out level `m`'s band, done to row `made`, and starts the
        /// next.
        fn band_done(&mut self, m: usize, made: u32) {
            let level = &mut self.levels[m];
            let (top, span) = (level.top, level.span * self.channels);
            let band = std::mem::take(&mut level.band);
            self.send(m, top, made - top, &band, span);
            let level = &mut self.levels[m];
            level.band = band;
            level.top = made;
        }

        /// Takes line `v` of resolution `res` of the chain `at`.
        fn take(&mut self, at: ChainTap, res: u8, v: u32, tapped: Tapped<'_>) -> Result<(), Error> {
            let Some(m) = usize::from(at.top).checked_sub(usize::from(res)) else {
                return Ok(());
            };
            let Some(k) = (at.comp as usize).checked_sub(usize::from(self.first)) else {
                return Ok(());
            };
            let channels = self.channels;
            let Some(level) = self.levels.get_mut(m) else {
                return Ok(());
            };
            let Source::Passed { y0 } = level.source else {
                return Ok(());
            };
            if k >= channels || v < y0 {
                return Ok(());
            }
            let row = v - y0;
            if row >= level.height || row < level.made {
                return Ok(());
            }
            let _pack = timing::scope(Stage::Pack);
            let factor = if res == 0 { at.lowest } else { 1.0 };
            // Into a line done's buffer, or one more, counted.
            let spare = match level.spare[k].pop() {
                Some(line) if line.holds(&tapped) => Some(line),
                other => {
                    self.room.lines -= other.map_or(0, |line| line.bytes());
                    self.room.check(tapped.bytes())?;
                    None
                }
            };
            let fresh = spare.is_none();
            let line = Line::of(tapped, factor, spare)?;
            if fresh {
                self.room.lines += line.bytes();
            }
            if line.len() < level.span {
                return Err(Error::InvalidRequest(
                    "a resolution's line is narrower than its level",
                ));
            }
            let waiting = &mut level.waiting[k];
            if waiting.len() == waiting.capacity() {
                // Room for as many lines again, and for as many done: a
                // channel has no more buffers than lines have waited.
                let (now, more) = (waiting.capacity(), waiting.len().max(BAND as usize));
                let entry = (size_of::<(u32, Line)>() + size_of::<Line>()) as u64;
                self.room.check((now + more) as u64 * entry)?;
                self.room.lines += more as u64 * entry;
                waiting.try_reserve_exact(more)?;
                let spare = &mut level.spare[k];
                spare.try_reserve_exact(now + more - spare.len())?;
            }
            // A chain gives its lines in order, mostly: one channel's may
            // all wait for the next's, so none is looked for among them.
            if waiting.back().is_none_or(|&(r, _)| r < row) {
                waiting.push_back((row, line));
            } else {
                let i = waiting.partition_point(|&(r, _)| r < row);
                if waiting[i].0 == row {
                    let old = std::mem::replace(&mut waiting[i].1, line);
                    self.room.lines -= old.bytes();
                } else {
                    waiting.insert(i, (row, line));
                }
            }
            // Each row every channel has, in order.
            loop {
                let level = &mut self.levels[m];
                let next = level.made;
                let ready = level.waiting[..channels]
                    .iter()
                    .all(|w| w.front().is_some_and(|&(r, _)| r == next));
                if !ready {
                    return Ok(());
                }
                let mut lines: [Option<Line>; CHANNELS] = Default::default();
                for (l, w) in lines.iter_mut().zip(&mut level.waiting[..channels]) {
                    *l = w.pop_front().map(|(_, line)| line);
                }
                let span = level.span;
                let at = (next - level.top) as usize * span * channels;
                let out = &mut level.band[at..at + span * channels];
                pack(self.isa, self.mct, &mut lines[..channels], span, out);
                for (k, l) in lines.into_iter().take(channels).enumerate() {
                    if let Some(l) = l {
                        level.spare[k].push(l);
                    }
                }
                level.made = next + 1;
                if level.made.is_multiple_of(BAND) || level.made == level.height {
                    let made = level.made;
                    self.band_done(m, made);
                }
            }
        }
    }

    /// The pixels of `line`, of `channels` channels the last alpha, that an
    /// alpha test at `cutoff` passes: those with alpha at or above it.
    fn passing(line: &[u8], channels: usize, cutoff: u8) -> u64 {
        fn of<const N: usize>(line: &[u8], cutoff: u8) -> u64 {
            let (px, _) = line.as_chunks::<N>();
            px.iter().map(|p| u64::from(p[N - 1] >= cutoff)).sum()
        }
        if channels == 4 {
            of::<4>(line, cutoff)
        } else {
            of::<2>(line, cutoff)
        }
    }

    /// The pixels of `pixels`, of `channels` channels the last alpha, by
    /// alpha: counted in four tallies, so that a run of one alpha does not
    /// wait on its own count.
    fn histogram(pixels: &[u8], channels: usize) -> [u64; 256] {
        let mut tallies = [[0u32; 256]; 4];
        let mut out = [0u64; 256];
        // Tallies of u32 emptied before they could overflow.
        for part in pixels.chunks(channels << 28) {
            let (quads, rest) = part.as_chunks::<16>();
            if channels == 4 {
                for q in quads {
                    for (t, k) in tallies.iter_mut().zip([3, 7, 11, 15]) {
                        t[usize::from(q[k])] += 1;
                    }
                }
            }
            let rest = if channels == 4 { rest } else { part };
            for (k, px) in rest.chunks_exact(channels).enumerate() {
                tallies[k & 3][usize::from(px[channels - 1])] += 1;
            }
            for t in &mut tallies {
                for (o, n) in out.iter_mut().zip(t.iter_mut()) {
                    *o += u64::from(std::mem::take(n));
                }
            }
        }
        out
    }

    /// `alpha` scaled by `scale`, rounded half up, at most 255.
    fn scaled(alpha: u8, scale: f64) -> u8 {
        (f64::from(alpha) * scale + 0.5).floor().min(255.0) as u8
    }

    /// The scale that brings the share of the pixels of `alphas` passing an
    /// alpha test at `cutoff` nearest `wanted`'s (pixels passing of all).
    ///
    /// A scale passes the pixels at or above some alpha `t`: those whose
    /// scaled alpha rounds to `cutoff` or more, so that `t * scale` is at
    /// least `cutoff - 0.5` and `(t - 1) * scale` under it. Each `t` from 1
    /// to 256 (none passing) is a range of scales; the `t` whose share is
    /// nearest `wanted` is taken, the one nearest the cutoff of those, and
    /// 1 where its range holds it, else a scale well inside the range.
    fn coverage_scale(alphas: &[u64; 256], cutoff: u8, (want, of): (u64, u64)) -> f64 {
        let all: u64 = alphas.iter().sum();
        if all == 0 || of == 0 {
            return 1.0;
        }
        let edge = f64::from(cutoff) - 0.5;
        // Shares compared over a common denominator, exactly.
        let mut best: Option<(u128, u32, u32)> = None;
        let mut pass = 0u64;
        for t in (1..=256u32).rev() {
            if t < 256 {
                pass += alphas[t as usize];
            }
            let off =
                (u128::from(pass) * u128::from(of)).abs_diff(u128::from(want) * u128::from(all));
            let near = t.abs_diff(u32::from(cutoff));
            if best.is_none_or(|(o, n, _)| off < o || (off == o && near < n)) {
                best = Some((off, near, t));
            }
        }
        let Some((_, _, t)) = best else {
            return 1.0;
        };
        // Scales from `edge / t` up to, not at, `edge / (t - 1)`: 1 where
        // it lies there, else the middle, clear of the ends' rounding.
        let lo = if t == 256 { 0.0 } else { edge / f64::from(t) };
        if t <= 1 {
            return if lo <= 1.0 { 1.0 } else { 2.0 * lo };
        }
        let hi = edge / f64::from(t - 1);
        if lo < 1.0 && 1.0 < hi {
            1.0
        } else {
            f64::midpoint(lo, hi)
        }
    }

    impl Taps for Mutex<Outlet<'_>> {
        fn line(&self, at: ChainTap, res: u8, v: u32, line: Tapped<'_>) {
            let mut outlet = self
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if outlet.error.is_some() {
                return;
            }
            if let Err(e) = outlet.take(at, res, v, line) {
                outlet.error = Some(e);
            }
        }

        fn base(&self, top: u32, count: u32, band: &[u8], stride: usize) -> Result<(), Error> {
            let mut outlet = self
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            outlet.base_band(top, count, band, stride)
        }

        fn tile(&self, mct: bool, counted: u64) -> Result<(), Error> {
            let mut outlet = self
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            outlet.mct = mct;
            outlet.count(counted)
        }

        fn count(&self, counted: u64) -> Result<(), Error> {
            let mut outlet = self
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            outlet.count(counted)
        }
    }

    /// Packs one row of each channel's lines into `out`, `width` pixels,
    /// through the colour transform where `mct`, as the decode packs the
    /// resolution decoded: the same kernels, where the channels allow them.
    /// Every one of `lines` is a line.
    fn pack(isa: Isa, mct: bool, lines: &mut [Option<Line>], width: usize, out: &mut [u8]) {
        let ch = lines.len();
        let is = |k: usize, f: fn(&Line) -> bool| lines[k].as_ref().is_some_and(f);
        let fix = (0..ch).all(|k| is(k, |l| matches!(l, Line::Fix(_) | Line::Float(_))))
            && (0..ch).any(|k| is(k, |l| matches!(l, Line::Fix(_))));
        let joined_fix = !mct || (0..3).all(|k| is(k, |l| matches!(l, Line::Fix(_))));
        if fix && joined_fix {
            let mut rows = [vector::Line::Fix(&[]); CHANNELS];
            for (r, l) in rows.iter_mut().zip(lines.iter()) {
                *r = match l {
                    Some(Line::Fix(v)) => vector::Line::Fix(v),
                    Some(Line::Float(v)) => vector::Line::Float(v),
                    _ => unreachable!("lines in fixed or floating point"),
                };
            }
            vector::pack_fix_floats(isa, mct, out, &rows[..ch], width);
            return;
        }
        if (0..ch).all(|k| is(k, |l| matches!(l, Line::Float(_)))) {
            let mut rows: [&[f32]; CHANNELS] = [&[]; CHANNELS];
            for (r, l) in rows.iter_mut().zip(lines.iter()) {
                if let Some(Line::Float(v)) = l {
                    *r = v;
                }
            }
            if mct {
                vector::ict_pack_f32(isa, out, &rows[..ch], width);
            } else {
                vector::pack_f32(isa, out, &rows[..ch], width);
            }
            return;
        }
        if (0..ch).all(|k| is(k, |l| matches!(l, Line::Rev16(_)))) {
            let mut rows: [&[i16]; CHANNELS] = [&[]; CHANNELS];
            for (r, l) in rows.iter_mut().zip(lines.iter()) {
                if let Some(Line::Rev16(v)) = l {
                    *r = v;
                }
            }
            if mct {
                vector::rct_pack_i16(isa, out, &rows[..ch], width);
            } else {
                vector::pack_i16(isa, out, &rows[..ch], width);
            }
            return;
        }
        // Mixed: the colour transform on the first three, which share a
        // kind, then each channel to bytes.
        if mct && let [Some(a), Some(b), Some(c), ..] = lines {
            match (a, b, c) {
                (Line::Fix(a), Line::Fix(b), Line::Fix(c)) => vector::ict_i16(isa, a, b, c),
                (Line::Rev16(a), Line::Rev16(b), Line::Rev16(c)) => vector::rct_i16(isa, a, b, c),
                (Line::Rev32(a), Line::Rev32(b), Line::Rev32(c)) => {
                    vector::rev32::rct_i32(isa, a, b, c);
                }
                (Line::Float(a), Line::Float(b), Line::Float(c)) => vector::ict_f32(isa, a, b, c),
                _ => debug_assert!(false, "the colour transform's three of one kind"),
            }
        }
        for (k, l) in lines.iter().enumerate() {
            let px = out.chunks_exact_mut(ch).take(width).map(|p| &mut p[k]);
            match l {
                Some(Line::Fix(v)) => px.zip(v).for_each(|(p, &s)| *p = kernels::fix_to_u8(s)),
                Some(Line::Rev16(v)) => px
                    .zip(v)
                    .for_each(|(p, &s)| *p = (i32::from(s) + 128).clamp(0, 255) as u8),
                Some(Line::Rev32(v)) => px
                    .zip(v)
                    .for_each(|(p, &s)| *p = s.saturating_add(128).clamp(0, 255) as u8),
                Some(Line::Float(v)) => px.zip(v).for_each(|(p, &s)| *p = kernels::f32_to_u8(s)),
                None => {}
            }
        }
    }
}

#[cfg(all(test, feature = "rows"))]
mod tests;
