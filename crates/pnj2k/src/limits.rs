//! The largest image a parse or decode accepts.

use crate::Error;

/// The bytes reserved by a vector, including its unused capacity.
pub(crate) fn held<T>(v: &Vec<T>) -> u64 {
    (v.capacity() as u64).saturating_mul(size_of::<T>() as u64)
}

/// Size and memory limits for parsing and decoding.
///
/// Parsing checks SIZ dimensions, area, components and tiles before
/// allocating from those values. Other parsed storage grows with input
/// length. Coding-parameter tables exceeding the input-based bound fail
/// with [`Error::LimitExceeded`] before allocation. Decoding checks
/// code-block counts, precinct counts, layout bytes and sample memory.
///
/// Defaults allow dimensions up to 65535 samples and decode memory up to
/// 1 GiB. Smaller limits reduce allocations from hostile headers.
///
/// The dimension defaults exceed T.803's highest compliance class, 16384.
/// T.803 A.1.2 requires decoding larger images at the highest resolution
/// that fits the class. This implementation instead rejects dimensions
/// above [`max_width`](Self::max_width), [`max_height`](Self::max_height)
/// or [`max_area`](Self::max_area) while reading SIZ.
///
/// To accept larger images, raise those limits. Use reduced resolution or
/// regions to limit sample memory through
/// [`DecodeRequest::reduce`](crate::DecodeRequest::reduce)
/// or [`DecodeRequest::region`](crate::DecodeRequest::region).
///
/// Such a decode holds samples for its output and the transform's few
/// lines across it, not for the whole image, within
/// [`max_decoded_bytes`](Self::max_decoded_bytes). Each touched tile
/// still needs its complete layout, within [`max_code_blocks`](Self::max_code_blocks)
/// and [`max_layout_bytes`](Self::max_layout_bytes). A tile-component too
/// deep for line-based synthesis is decoded whole, with the other two
/// where the colour transform joins it to them, and holds all its
/// samples.
///
/// # Examples
///
/// ```
/// let limits = pnj2k::Limits::new()
///     .max_width(4096)
///     .max_height(4096)
///     .max_components(5);
/// # let _ = limits;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Limits {
    /// The widest image, in samples on the reference grid: SIZ's Xsiz less
    /// XOsiz.
    ///
    /// A wider image is refused as SIZ is read.
    pub max_width: u32,
    /// The tallest image, in samples on the reference grid: Ysiz less YOsiz.
    ///
    /// A taller image is refused as SIZ is read.
    pub max_height: u32,
    /// The most samples on the reference grid, width times height.
    ///
    /// An image of more is refused as SIZ is read.
    pub max_area: u64,
    /// The most components (Csiz).
    pub max_components: u16,
    /// The most tiles in the image's tile grid.
    ///
    /// The default, 65,535, is the most Part 1 can number (Isot, T.800
    /// Table A.5), and a grid of more is invalid whatever this is: the
    /// limit can be lowered, and raising it admits nothing.
    pub max_tiles: u32,
    /// The most code-blocks, and the most precincts, in one tile.
    ///
    /// Each is checked as a decode lays the tile out.
    pub max_code_blocks: u64,
    /// The most memory a decode may take for samples, in bytes.
    ///
    /// It counts the output, the working planes, the strips and lines of the
    /// inverse transform, the code-block decoder's buffers and what the
    /// decoder keeps for each component, together. A decode spread over
    /// threads counts their working memory too, and where that passes the
    /// limit is made on fewer, down to one: what it refuses is what a decode
    /// on one thread refuses.
    pub max_decoded_bytes: u64,
    /// The most memory the layout of code-blocks and precincts may take, in
    /// bytes.
    ///
    /// The layout holds the code-blocks, the precincts and their tag trees,
    /// with the contributions its packets add. The limit is on one tile's,
    /// for a decode or [`reach`](crate::Codestream::reach), and on every
    /// tile's together for a codestream that
    /// [`extend`](crate::Codestream::extend) has read, and for the tiles a
    /// decode over threads lays out at once.
    ///
    /// A tile is laid out whole, every component and resolution, whatever
    /// a decode discards, and one whose layout passes the limit is refused,
    /// not decoded in part. The default, 256 MiB, holds about four million
    /// code-blocks at one precinct to a resolution, fewer than
    /// [`max_code_blocks`](Self::max_code_blocks)' default, so it is the
    /// limit a tile of many code-blocks meets first.
    pub max_layout_bytes: u64,
    /// The most progression volumes a tile's packet walk takes from its POC
    /// marker segments.
    ///
    /// T.800 bounds the progressions of one POC segment, 9,361 (7,281 for
    /// an image of more than 256 components), not those of a tile, whose
    /// tile-part headers may each add a segment. The default, 2,387,055,
    /// is 255 times 9,361: a full segment in each of the 255 tile-part
    /// headers a tile can have, the most a conforming codestream gives a
    /// tile. So every tile T.800 allows is walked whole, as T.803 A.1.11
    /// asks of a decoder of its classes above 0: it sets no limit on the
    /// progression order changes a codestream holds, and lets such a
    /// decoder skip packets only for its other limits, such as Ncb and
    /// Lbody. Only a damaged codestream gives a tile more.
    ///
    /// Each volume costs the walk a step for every component and resolution
    /// it covers, even once its packets have all been read. A volume takes
    /// seven bytes of a POC segment, so this cost grows with the
    /// codestream's length whatever the limit, as one tile's segments or
    /// many tiles' add up; a lower limit bounds the walk of one tile.
    /// Unlike the other limits, this one refuses nothing: a tile whose POC
    /// segments give more volumes is walked through the first this many,
    /// its packets that only later volumes give are not read, and the
    /// decode warns of it with
    /// [`Warning::TooManyVolumes`](crate::Warning::TooManyVolumes), which
    /// strict mode fails on.
    pub max_progression_volumes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_width: 65535,
            max_height: 65535,
            max_area: 65535 * 65535,
            max_components: 16384,
            // The most tiles Isot numbers (T.800 Table A.5).
            max_tiles: 65535,
            max_code_blocks: 1 << 24,
            // 1 GiB: one 16384 x 16384 component, the largest of T.803's
            // highest compliance class, as a plane of 32-bit samples; a
            // decode of it into such a plane needs a little more, for its
            // working lines.
            max_decoded_bytes: 1 << 30,
            max_layout_bytes: 1 << 28,
            // A full POC segment, 9,361 volumes, in each of the 255
            // tile-part headers TPsot numbers (T.800 Table A.5).
            max_progression_volumes: 255 * 9361,
        }
    }
}

impl Limits {
    /// The default limits, as [`Limits::default`] gives them.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`max_width`](Self::max_width).
    #[must_use]
    pub fn max_width(mut self, value: u32) -> Self {
        self.max_width = value;
        self
    }

    /// Sets [`max_height`](Self::max_height).
    #[must_use]
    pub fn max_height(mut self, value: u32) -> Self {
        self.max_height = value;
        self
    }

    /// Sets [`max_area`](Self::max_area).
    #[must_use]
    pub fn max_area(mut self, value: u64) -> Self {
        self.max_area = value;
        self
    }

    /// Sets [`max_components`](Self::max_components).
    #[must_use]
    pub fn max_components(mut self, value: u16) -> Self {
        self.max_components = value;
        self
    }

    /// Sets [`max_tiles`](Self::max_tiles).
    #[must_use]
    pub fn max_tiles(mut self, value: u32) -> Self {
        self.max_tiles = value;
        self
    }

    /// Sets [`max_code_blocks`](Self::max_code_blocks).
    #[must_use]
    pub fn max_code_blocks(mut self, value: u64) -> Self {
        self.max_code_blocks = value;
        self
    }

    /// Sets [`max_decoded_bytes`](Self::max_decoded_bytes).
    #[must_use]
    pub fn max_decoded_bytes(mut self, value: u64) -> Self {
        self.max_decoded_bytes = value;
        self
    }

    /// Sets [`max_layout_bytes`](Self::max_layout_bytes).
    #[must_use]
    pub fn max_layout_bytes(mut self, value: u64) -> Self {
        self.max_layout_bytes = value;
        self
    }

    /// Sets [`max_progression_volumes`](Self::max_progression_volumes).
    #[must_use]
    pub fn max_progression_volumes(mut self, value: u32) -> Self {
        self.max_progression_volumes = value;
        self
    }
}

/// Fails with [`Error::LimitExceeded`] when `value` is over `limit`.
pub(crate) fn check(what: &'static str, value: u64, limit: u64) -> Result<(), Error> {
    if value > limit {
        Err(Error::LimitExceeded { what, value, limit })
    } else {
        Ok(())
    }
}

/// Empties `v` with room for `n`, taking exactly that room where it has
/// less and letting its storage go first; [`Error::OutOfMemory`] where the
/// system refuses it.
pub(crate) fn clear_for<T>(v: &mut Vec<T>, n: usize) -> Result<(), Error> {
    v.clear();
    if v.capacity() < n {
        *v = Vec::new();
        v.try_reserve_exact(n)?;
    }
    Ok(())
}

/// Extends `v` to `len` with `value` if it is shorter. If capacity is
/// sufficient, existing contents are kept. Otherwise the old buffer is
/// released before reserving exactly the required capacity, so both buffers
/// are never held at once and old contents are discarded. Returns
/// [`Error::OutOfMemory`] if the allocation fails.
pub(crate) fn grow_exact<T: Clone>(v: &mut Vec<T>, len: usize, value: T) -> Result<(), Error> {
    if v.len() < len {
        if v.capacity() < len {
            *v = Vec::new();
        }
        v.try_reserve_exact(len - v.len())?;
        v.resize(len, value);
    }
    Ok(())
}
