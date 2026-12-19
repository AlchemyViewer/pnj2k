//! Rows a decode hands out as it makes them, and the mip levels below
//! them ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
//!
//! The rows of the resolution decoded are written a band of four at a
//! time into a buffer of four rows, and handed out as each band is done.
//! Every level below it is the rounded mean of each two by two pixels of
//! the level above, made from that level's rows as they come.
//!
//! Without the `rows` feature a [`RowTap`] holds nothing and its calls do
//! nothing, so the decoder's code is what it was.

#[cfg(not(feature = "rows"))]
use std::marker::PhantomData;

#[cfg(feature = "rows")]
pub(crate) use on::{BAND, Outlet, Taps, mip_size};
#[cfg(feature = "rows")]
pub use on::{RowSink, Rows};

/// Where a decode's rows go as it writes them: none in a decode that hands
/// out no rows, and always without the `rows` feature.
#[derive(Clone, Copy, Default)]
pub(crate) struct RowTap<'a> {
    #[cfg(feature = "rows")]
    to: Option<&'a (dyn Taps + 'a)>,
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
        clippy::unused_self,
        reason = "the forms the `rows` feature's take"
    )
)]
impl<'a> RowTap<'a> {
    /// No tap.
    pub(crate) const NONE: RowTap<'static> = RowTap {
        #[cfg(feature = "rows")]
        to: None,
        #[cfg(not(feature = "rows"))]
        none: PhantomData,
    };

    /// A tap to `to`.
    #[cfg(feature = "rows")]
    pub(crate) fn to(to: &'a (dyn Taps + 'a)) -> Self {
        Self { to: Some(to) }
    }

    /// Whether the decode hands out rows.
    #[inline(always)]
    pub(crate) fn on(&self) -> bool {
        #[cfg(feature = "rows")]
        return self.to.is_some();
        #[cfg(not(feature = "rows"))]
        false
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
    use std::sync::Mutex;

    use fearless_simd::Level as Isa;

    use crate::Error;
    use crate::output::PixelFormat;
    use crate::transform::vector;

    /// The rows of a band: four, but at the end of a level.
    pub(crate) const BAND: u32 = 4;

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

    /// The size of mip level `level` of an image of `width` by `height`:
    /// each halved `level` times, rounded down and at least 1.
    pub(crate) fn mip_size(width: u32, height: u32, level: u8) -> (u32, u32) {
        let half = |n: u32| n.checked_shr(u32::from(level)).unwrap_or(0).max(1);
        (half(width), half(height))
    }

    /// What a decode's taps lead to ([`super::RowTap`]).
    pub(crate) trait Taps: Sync {
        /// The band of the resolution decoded from row `top`, `count` rows,
        /// the first at the start of `band` and each `stride` bytes on.
        fn base(&self, top: u32, count: u32, band: &[u8], stride: usize) -> Result<(), Error>;
    }

    /// One level of the mip chain as it is handed out.
    #[derive(Debug)]
    struct Level {
        /// The size handed out.
        width: u32,
        height: u32,
        /// The band being made, of a level below the first: [`BAND`] rows.
        band: Vec<u8>,
        /// The band's first row.
        top: u32,
        /// The rows made so far.
        made: u32,
    }

    /// The rows of a decode on their way to its [`RowSink`]: the mip
    /// levels below the resolution decoded made from the levels above, each
    /// band handed out as it is done.
    pub(crate) struct Outlet<'s> {
        sink: &'s mut dyn RowSink,
        /// The rows of each level handed out already, by an earlier
        /// attempt at the same decode too: such rows are the same, and are
        /// not handed out again.
        sent: &'s mut [u32],
        format: PixelFormat,
        channels: usize,
        isa: Isa,
        levels: Vec<Level>,
        /// The first error a sink gave.
        error: Option<Error>,
    }

    impl std::fmt::Debug for Outlet<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Outlet")
                .field("format", &self.format)
                .field("levels", &self.levels)
                .finish_non_exhaustive()
        }
    }

    impl<'s> Outlet<'s> {
        /// An outlet to `sink` for an image of `width` by `height` pixels in
        /// `format` with `levels` mip levels, the first the image, made with
        /// the kernels of `isa`.
        pub(crate) fn new(
            sink: &'s mut dyn RowSink,
            sent: &'s mut [u32],
            format: PixelFormat,
            (width, height): (u32, u32),
            levels: u8,
            isa: Isa,
        ) -> Result<Self, Error> {
            let channels = format.channels();
            let mut made = Vec::new();
            made.try_reserve_exact(usize::from(levels))?;
            for m in 0..levels {
                let (width, height) = mip_size(width, height, m);
                let mut band = Vec::new();
                if m > 0 {
                    let len = BAND as usize * width as usize * channels;
                    band.try_reserve_exact(len)?;
                    band.resize(len, 0);
                }
                made.push(Level {
                    width,
                    height,
                    band,
                    top: 0,
                    made: 0,
                });
            }
            Ok(Self {
                sink,
                sent,
                format,
                channels,
                isa,
                levels: made,
                error: None,
            })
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
            self.send(0, top, count, band, stride);
            match &self.error {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }

        /// Checks that every level was made whole, giving the first error
        /// met.
        pub(crate) fn finish(self) -> Result<(), Error> {
            if let Some(e) = self.error {
                return Err(e);
            }
            for (m, level) in self.levels.iter().enumerate().skip(1) {
                if level.made < level.height {
                    debug_assert!(false, "mip level {m} made to row {}", level.made);
                    return Err(Error::InvalidRequest(
                        "a mip level's rows were not all made",
                    ));
                }
            }
            Ok(())
        }

        /// Hands out the band of level `m` from row `top`, `count` rows, the
        /// first at the start of `pixels` and each `stride` bytes on, and
        /// makes the rows of the level below it from them.
        fn send(&mut self, m: usize, top: u32, count: u32, pixels: &[u8], stride: usize) {
            let (w, h) = (self.levels[m].width, self.levels[m].height);
            self.emit(m, top, count, pixels, stride);
            if m + 1 < self.levels.len() {
                self.halve(m + 1, (w, h), top, count, pixels, stride);
            }
        }

        /// Hands level `m`'s rows from `top`, `count` of them, to the sink,
        /// where an earlier attempt did not.
        fn emit(&mut self, m: usize, top: u32, count: u32, pixels: &[u8], stride: usize) {
            if self.error.is_some() || top < self.sent[m] {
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
                Ok(()) => self.sent[m] = top + count,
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
            let span = level.width as usize * ch;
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
                let out = &mut level.band[at..at + span];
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
            let (top, span) = (level.top, level.width as usize * self.channels);
            let band = std::mem::take(&mut level.band);
            self.send(m, top, made - top, &band, span);
            let level = &mut self.levels[m];
            level.band = band;
            level.top = made;
        }
    }

    impl Taps for Mutex<Outlet<'_>> {
        fn base(&self, top: u32, count: u32, band: &[u8], stride: usize) -> Result<(), Error> {
            let mut outlet = self
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            outlet.base_band(top, count, band, stride)
        }
    }
}
