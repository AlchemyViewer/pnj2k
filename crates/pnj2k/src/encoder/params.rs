//! What an encode is asked for: the image, and the parameters.

use crate::Error;

/// What a texture holds, which decides how its components are coded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Content {
    /// Colour: base colour, emissive, any ordinary image. The first three
    /// components are coded through the colour transform and weighted as
    /// colour.
    #[default]
    Colour,
    /// Data packed into channels: metallic and roughness, masks. No colour
    /// transform, and every component weighs the same.
    Data,
    /// A normal map: vectors, not colours. Resized with the vectors
    /// renormalised; coded as data; when reversible, with whichever of the
    /// RCT on or off gives the smaller file, told apart by an estimate of
    /// each one's bits, and coded both ways where the estimates are close.
    Normal,
}

/// How the squared error of each subband and component is weighted when
/// the encoder decides which passes each layer takes. The default is
/// [`NEAR`](Self::NEAR). Lossy colour content only: data, normal maps and
/// lossless encodes are unweighted; alpha is never weighted.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Weighting {
    /// Every subband and component by its plain squared error in the image.
    Off,
    /// Colour textures' chroma weighted down at every level, the finest
    /// most, so that luminance takes more of each layer; luminance as
    /// [`Off`](Self::Off).
    Chroma,
    /// Luminance and chroma both weighted by the contrast sensitivity
    /// weights T.800 recommends (Annex J.11.4) for texels seen at this many
    /// per degree of view. Its tables are for viewing distances of 1000,
    /// 1700 and 3000 samples in colour, about 17, 30 and 52 texels per
    /// degree (1000, 2000 and 4000 in grey); between them the weights are
    /// interpolated, and nearer or farther they are the nearest or farthest
    /// table's.
    Distance(f32),
}

impl Weighting {
    /// [`Distance`](Self::Distance) at T.800's nearest table, 1000 samples:
    /// texels seen close up. It costs a texture next to nothing at full
    /// size and helps its smaller mips, which is how a texture is mostly
    /// seen; the farther tables give up more of the full size.
    pub const NEAR: Self = Self::Distance(17.453_293);
}

impl Default for Weighting {
    fn default() -> Self {
        Self::NEAR
    }
}

/// An encode's parameters. [`second_life`](Self::second_life) gives the
/// profile every Second Life viewer streams: one tile, LRCP, 64x64
/// code-blocks, 5 decomposition levels at every size, the colour transform
/// for colour content (the irreversible one, or the reversible one when
/// lossless), and quality layers of 600 and 2000 bytes, then four times
/// larger up to an eighth of the raw image, with an unbounded last layer
/// when lossless. Where the eighth is under 2000 bytes the lossy layers are
/// 600 bytes and the eighth, and where it is under 600 the only lossy layer
/// is 600 bytes.
///
/// ```
/// let params = pnj2k::EncodeParams::second_life()
///     .content(pnj2k::Content::Data)
///     .comment("uploaded by pnj2k");
/// # let _ = params;
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct EncodeParams {
    pub(crate) reversible: bool,
    pub(crate) content: Content,
    pub(crate) weighting: Weighting,
    /// The comment's bytes, or the first character of its text that
    /// ISO/IEC 8859-15 does not have.
    pub(crate) comment: Option<Result<Vec<u8>, char>>,
    pub(crate) flip_rows: bool,
    pub(crate) plt: bool,
    pub(crate) fill_transparent: bool,
    pub(crate) size: Option<(u32, u32)>,
    pub(crate) rate: f64,
    pub(crate) quality_cap: Option<f64>,
    pub(crate) chroma_weights: Option<[f64; 5]>,
    pub(crate) skip_passes: bool,
    pub(crate) bypass: bool,
}

impl Default for EncodeParams {
    fn default() -> Self {
        Self::second_life()
    }
}

impl EncodeParams {
    /// Second Life's upload profile.
    pub fn second_life() -> Self {
        Self {
            reversible: false,
            content: Content::Colour,
            weighting: Weighting::default(),
            comment: None,
            flip_rows: false,
            plt: false,
            fill_transparent: false,
            size: None,
            rate: 1.0 / 8.0,
            quality_cap: Some(DEFAULT_QUALITY_CAP),
            chroma_weights: None,
            skip_passes: true,
            bypass: false,
        }
    }

    /// Lossless: the 5/3 wavelet and, for colour, the RCT (normal maps: the
    /// smaller of the RCT on and off), with an unbounded last layer that
    /// holds every pass; the quality cap does not apply.
    #[must_use]
    pub fn reversible(mut self, reversible: bool) -> Self {
        self.reversible = reversible;
        self
    }

    /// What the texture holds.
    #[must_use]
    pub fn content(mut self, content: Content) -> Self {
        self.content = content;
        self
    }

    /// How errors are weighted.
    #[must_use]
    pub fn weighting(mut self, weighting: Weighting) -> Self {
        self.weighting = weighting;
        self
    }

    /// A comment (COM) marker segment holding `text`, registered as and
    /// written in ISO/IEC 8859-15 (Latin-9). An encode refuses text with a
    /// character Latin-9 does not have, or of more than 65,531 bytes in it.
    #[must_use]
    pub fn comment(mut self, text: &str) -> Self {
        self.comment = Some(
            text.chars()
                .map(|c| crate::latin9::encode(c).ok_or(c))
                .collect(),
        );
        self
    }

    /// A comment (COM) marker segment holding `text`, registered as text
    /// (ISO/IEC 8859-15), in whatever bytes the caller has it. An encode
    /// refuses more than 65,531 bytes.
    #[must_use]
    pub fn comment_bytes(mut self, text: &[u8]) -> Self {
        self.comment = Some(Ok(text.to_vec()));
        self
    }

    /// Whether the image's rows run bottom to top, as OpenGL's do.
    #[must_use]
    pub fn flip_rows(mut self, flip: bool) -> Self {
        self.flip_rows = flip;
        self
    }

    /// Whether the tile-part header carries every packet's length (PLT),
    /// which decoders that read it use to find any layer's bytes exactly
    /// and others skip.
    #[must_use]
    pub fn packet_lengths(mut self, plt: bool) -> Self {
        self.plt = plt;
        self
    }

    /// Fill the colour of fully transparent pixels from their neighbours
    /// before coding, which saves bytes and stops halos where the texture
    /// is filtered: each takes the alpha-weighted average of the pixels
    /// around it, from a pyramid of averages, interpolated smoothly between
    /// the pyramid's pixels when lossy and held flat across each when
    /// lossless, which codes flat colour in fewer bytes. Off by default: it
    /// changes pixels an opaque or masked use of the texture shows, which
    /// only the uploader knows to be unused.
    #[must_use]
    pub fn fill_transparent(mut self, fill: bool) -> Self {
        self.fill_transparent = fill;
        self
    }

    /// Resize the image to `width` by `height` before coding: colour
    /// averaged in linear light, normal maps renormalised, data averaged as
    /// it is.
    #[must_use]
    pub fn resize(mut self, width: u32, height: u32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// The last lossy layer's size as a fraction of the raw image's bytes,
    /// at least 600 bytes: an eighth for Second Life. It must be finite and
    /// positive.
    #[must_use]
    pub fn rate(mut self, rate: f64) -> Self {
        self.rate = rate;
        self
    }

    /// The mean squared error per sample, in 8-bit code values, at which
    /// the encoder stops adding passes however large the last layer may
    /// be, estimated from each pass's rate-distortion slope (measured
    /// errors land within about a factor of two of it); or `None` to fill
    /// every layer to its size. The error is the image's own, whatever the
    /// [`Weighting`]. The default sits where differences stop being
    /// visible. It must be finite and not negative, and is ignored when
    /// lossless.
    #[must_use]
    pub fn quality_cap(mut self, mse: Option<f64>) -> Self {
        self.quality_cap = mse;
        self
    }
}

impl EncodeParams {
    /// Refuses parameters no encode can meet.
    pub(crate) fn check(&self) -> Result<(), Error> {
        if !(self.rate.is_finite() && self.rate > 0.0) {
            return Err(Error::InvalidRequest(
                "a rate that is not finite and positive",
            ));
        }
        if self
            .quality_cap
            .is_some_and(|mse| !(mse.is_finite() && mse >= 0.0))
        {
            return Err(Error::InvalidRequest(
                "a quality cap that is negative or not finite",
            ));
        }
        match &self.comment {
            Some(Err(_)) => Err(Error::InvalidRequest(
                "a comment with a character ISO/IEC 8859-15 does not have",
            )),
            Some(Ok(c)) if c.len() > MAX_COMMENT => {
                Err(Error::InvalidRequest("a comment longer than 65531 bytes"))
            }
            _ => Ok(()),
        }
    }

    /// The comment's bytes, once [`check`](Self::check) has passed.
    pub(crate) fn comment_text(&self) -> Option<&[u8]> {
        self.comment.as_ref().and_then(|c| c.as_deref().ok())
    }
}

/// The longest comment a COM marker segment holds.
const MAX_COMMENT: usize = 65535 - 4;

impl EncodeParams {
    /// Squared error weights for the chroma components' high-pass bands of
    /// decomposition levels 1 to 5, in place of [`Weighting`]'s, for
    /// measuring weightings. Outside semantic versioning, behind the
    /// `unstable-measure` feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn chroma_weights(mut self, weights: Option<[f64; 5]>) -> Self {
        self.chroma_weights = weights;
        self
    }

    /// Whether passes no layer can take go uncoded, as they do by default,
    /// for measuring what leaving them out changes. Outside semantic
    /// versioning, behind the `unstable-measure` feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn pass_skipping(mut self, on: bool) -> Self {
        self.skip_passes = on;
        self
    }

    /// Whether code-blocks are coded with selective arithmetic coding
    /// bypass, their significance propagation and refinement passes from
    /// the tenth on raw bits, for measuring what it costs and saves; off by
    /// default. Outside semantic versioning, behind the `unstable-measure`
    /// feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn bypass(mut self, on: bool) -> Self {
        self.bypass = on;
        self
    }
}

/// The default quality cap: a mean squared error of half a code value
/// squared, aiming at about 51 dB (49 to 52 dB measured).
pub(crate) const DEFAULT_QUALITY_CAP: f64 = 0.5;

/// An image to encode: rows of interleaved 8-bit samples, `stride` bytes
/// from one row to the next.
#[derive(Clone, Copy, Debug)]
pub struct ImageRef<'a> {
    pub(crate) samples: &'a [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) channels: u8,
}

impl<'a> ImageRef<'a> {
    /// An image of `channels` interleaved 8-bit channels, 1 to 16: grey,
    /// grey and alpha, RGB, RGBA, or more.
    pub fn new(samples: &'a [u8], width: u32, height: u32, stride: usize, channels: u8) -> Self {
        Self {
            samples,
            width,
            height,
            stride,
            channels,
        }
    }
}
