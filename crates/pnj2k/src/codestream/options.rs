//! How a codestream is parsed.

use crate::{Limits, Mode};

/// How [`Codestream::parse`](crate::Codestream::parse) reads a file: its
/// [`Mode`], and the [`Limits`] it holds the image to.
///
/// A [`Mode`] alone, or [`Limits`] alone, is taken for the options that set
/// it and leave the other as [`new`](Self::new) has it, so a parse is given
/// whichever it needs.
///
/// # Examples
///
/// ```
/// use pnj2k::{Codestream, Limits, Mode, ParseOptions};
///
/// # let grey = [128u8; 8 * 8];
/// # let data = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
/// #     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
/// let small = Limits::new().max_width(4096).max_height(4096);
///
/// let by_mode = Codestream::parse(&data, Mode::Strict)?;
/// let by_limits = Codestream::parse(&data, small)?;
/// assert_eq!(by_limits.mode(), Mode::Lenient);
/// let by_both = Codestream::parse(&data, ParseOptions::new().mode(Mode::Strict).limits(small))?;
/// assert_eq!((by_both.mode(), by_both.limits()), (Mode::Strict, &small));
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ParseOptions {
    pub(super) mode: Mode,
    pub(super) limits: Limits,
}

impl ParseOptions {
    /// [`Mode::Lenient`], with the default [`Limits`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How input that departs from the standard is treated.
    #[must_use]
    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// The largest image accepted.
    #[must_use]
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

impl From<Mode> for ParseOptions {
    fn from(mode: Mode) -> Self {
        Self::new().mode(mode)
    }
}

impl From<Limits> for ParseOptions {
    fn from(limits: Limits) -> Self {
        Self::new().limits(limits)
    }
}
