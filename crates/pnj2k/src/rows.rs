//! Rows a decode hands out a band of four at a time
//! ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).

#[cfg(feature = "rows")]
pub(crate) use on::{BAND, Outlet};
#[cfg(feature = "rows")]
pub use on::{RowSink, Rows};

#[cfg(feature = "rows")]
mod on {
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

    /// What takes the rows of a decode
    /// ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
    ///
    /// A decode hands its sink one band at a time, and every band once.
    pub trait RowSink {
        /// Takes a band of rows. An error ends the decode, which gives it.
        ///
        /// # Errors
        ///
        /// Whatever the sink finds wrong; the decode stops and returns it.
        fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error>;
    }

    /// The rows of a decode on their way to its [`RowSink`].
    pub(crate) struct Outlet<'s> {
        sink: &'s mut dyn RowSink,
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
        /// An outlet to `sink` for an image `width` pixels wide in `format`.
        pub(crate) fn new(sink: &'s mut dyn RowSink, format: PixelFormat, width: u32) -> Self {
            Self {
                sink,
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
            let len = (count as usize - 1) * stride + self.width as usize * self.format.channels();
            self.sink.rows(Rows {
                top,
                width: self.width,
                height: count,
                format: self.format,
                stride,
                pixels: &band[..len],
            })
        }
    }
}
