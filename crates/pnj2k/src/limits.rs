//! The largest image a parse or decode accepts.

use crate::Error;

/// The bytes reserved by a vector, including its unused capacity.
pub(crate) fn held<T>(v: &Vec<T>) -> u64 {
    (v.capacity() as u64).saturating_mul(size_of::<T>() as u64)
}

/// Caps on the size and memory that a file can ask for.
///
/// A small file can claim to be an enormous image. Each limit is checked
/// before the memory it covers is allocated, and a file that passes one fails
/// with [`Error::LimitExceeded`]. The defaults allow images of up to 65,535
/// samples a side, and 1 GiB of samples. If you know that your images are
/// smaller, set smaller limits, and give them to
/// [`Codestream::parse_with_limits`](crate::Codestream::parse_with_limits).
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
///
/// # When each is checked
///
/// - **While parsing:** the image's width, height and area, its components and
///   its tiles. Anything else a parse stores grows only with the length of the
///   input. Tables of coding parameters have a bound of their own, which
///   follows the input's length.
/// - **While decoding:** the code-blocks and precincts of each tile, the
///   memory its layout takes, and the memory for samples.
///
/// # Accepting larger images
///
/// Raise [`max_width`](Self::max_width), [`max_height`](Self::max_height) and
/// [`max_area`](Self::max_area). An image over any of them is refused while
/// its header is read. (T.803 A.1.2 asks a decoder to decode such an image at
/// a lower resolution instead. The defaults are already past the 16,384 of its
/// highest compliance class.)
///
/// You can then decode it without holding all of it in memory, with
/// [`DecodeRequest::reduce`](crate::DecodeRequest::reduce) or
/// [`DecodeRequest::region`](crate::DecodeRequest::region). Such a decode
/// holds samples for its output and a few lines across it, within
/// [`max_decoded_bytes`](Self::max_decoded_bytes). Two things still take room:
///
/// - Each tile it touches needs its whole layout, within
///   [`max_code_blocks`](Self::max_code_blocks) and
///   [`max_layout_bytes`](Self::max_layout_bytes).
/// - A tile-component too deep to decode line by line is decoded whole, along
///   with any that a colour transform joins to it.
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
    /// It covers everything together: the output, the working planes, the lines
    /// of the inverse transform, the code-block decoder's buffers, and what the
    /// decoder keeps for each component.
    ///
    /// A decode over several threads counts their memory too. If that would pass
    /// the limit, the decode uses fewer threads, down to one. So a limit refuses
    /// only what it would refuse on one thread.
    pub max_decoded_bytes: u64,
    /// The most memory the layout of a tile may take, in bytes: its code-blocks,
    /// its precincts and their tag trees, and what its packets add to them.
    ///
    /// It applies to one tile at a time for a decode or a
    /// [`reach`](crate::Codestream::reach). It applies to all tiles together for a
    /// codestream that [`extend`](crate::Codestream::extend) has read, and to the
    /// tiles that a decode over threads lays out at once.
    ///
    /// A tile is always laid out whole, whatever the decode discards. One whose
    /// layout passes the limit is refused, not decoded in part. The default, 256
    /// MiB, holds about four million code-blocks at one precinct to a resolution.
    /// That is fewer than [`max_code_blocks`](Self::max_code_blocks) allows, so a
    /// tile of many code-blocks meets this limit first.
    pub max_layout_bytes: u64,
    /// The most progression volumes a tile may take from its POC marker segments.
    ///
    /// You should not need to change this. The default allows every tile that
    /// T.800 does, so only a damaged file can pass it.
    ///
    /// Unlike the other limits, this one refuses nothing. A tile with more volumes
    /// is read through the first this many, and the decode warns with
    /// [`Warning::TooManyVolumes`](crate::Warning::TooManyVolumes), which strict
    /// mode fails on. Packets that only later volumes give are not read.
    ///
    /// # Why it exists
    ///
    /// Each volume costs a step for every component and resolution it covers, even
    /// once its packets have all been read, and takes only seven bytes of a file.
    /// So the cost grows with the file's length whatever the limit, and a lower
    /// limit bounds it for each tile.
    ///
    /// # The default
    ///
    /// The default is 2,387,055, or 255 times 9,361. T.800 allows 9,361 volumes in
    /// one POC segment (7,281 for an image of more than 256 components), and a
    /// tile can have 255 tile-part headers, each with a segment. So every
    /// conforming tile is read whole, as T.803 A.1.11 asks of a decoder of its
    /// classes above 0.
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
