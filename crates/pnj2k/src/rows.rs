//! Rows a decode hands out as it makes them
//! ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
//!
//! Where the decode writes lines straight into 8-bit pixels and the image
//! is one tile across, the rows of the resolution decoded are written a
//! band of four at a time into a buffer of four rows, and handed out as
//! each band is done. Other decodes make the image first, and hand out its
//! rows from there.
//!
//! Without the `rows` feature a [`RowTap`] holds nothing and its calls do
//! nothing, so the decoder's code is what it was.

#[cfg(not(feature = "rows"))]
use std::marker::PhantomData;

#[cfg(feature = "rows")]
pub(crate) use on::{BAND, Outlet, Taps};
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

    use crate::Error;
    use crate::output::PixelFormat;

    /// The rows of a band: four, but at the end of an image.
    pub(crate) const BAND: u32 = 4;

    /// Up to four rows of a decode, in the decode's pixel format: what a
    /// decode hands a [`RowSink`].
    ///
    /// An image's rows come top to bottom, four at a time from a row that is
    /// a multiple of four, and its last band has the 1 to 4 rows left.
    #[derive(Clone, Copy, Debug)]
    pub struct Rows<'a> {
        top: u32,
        width: u32,
        height: u32,
        format: PixelFormat,
        stride: usize,
        pixels: &'a [u8],
    }

    impl<'a> Rows<'a> {
        /// The first row's place in the image, from 0 at the top.
        #[must_use]
        pub fn top(&self) -> u32 {
            self.top
        }

        /// The width of the image, and of each row, in pixels.
        #[must_use]
        pub fn width(&self) -> u32 {
            self.width
        }

        /// The rows given: four, or the 1 to 4 left at the image's bottom.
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

    /// What a decode's taps lead to ([`super::RowTap`]).
    pub(crate) trait Taps: Sync {
        /// The band of the resolution decoded from row `top`, `count` rows,
        /// the first at the start of `band` and each `stride` bytes on.
        fn base(&self, top: u32, count: u32, band: &[u8], stride: usize) -> Result<(), Error>;
    }

    /// The rows of a decode on their way to its [`RowSink`].
    pub(crate) struct Outlet<'s> {
        sink: &'s mut dyn RowSink,
        /// The rows handed out already, by an earlier attempt at the same
        /// decode too: such rows are the same, and are not handed out again.
        sent: &'s mut u32,
        format: PixelFormat,
        width: u32,
    }

    impl std::fmt::Debug for Outlet<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Outlet")
                .field("format", &self.format)
                .field("width", &self.width)
                .finish_non_exhaustive()
        }
    }

    impl<'s> Outlet<'s> {
        /// An outlet to `sink` for an image `width` pixels wide in `format`,
        /// of which `sent` rows are handed out already.
        pub(crate) fn new(
            sink: &'s mut dyn RowSink,
            sent: &'s mut u32,
            format: PixelFormat,
            width: u32,
        ) -> Self {
            Self {
                sink,
                sent,
                format,
                width,
            }
        }

        /// Hands out the band of rows from row `top`, `count` rows, the
        /// first at the start of `band` and each `stride` bytes on.
        pub(crate) fn base_band(
            &mut self,
            top: u32,
            count: u32,
            band: &[u8],
            stride: usize,
        ) -> Result<(), Error> {
            if top < *self.sent {
                return Ok(());
            }
            let len = (count as usize - 1) * stride + self.width as usize * self.format.channels();
            self.sink.rows(Rows {
                top,
                width: self.width,
                height: count,
                format: self.format,
                stride,
                pixels: &band[..len],
            })?;
            *self.sent = top + count;
            Ok(())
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
