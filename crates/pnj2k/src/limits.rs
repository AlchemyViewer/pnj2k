//! The largest image a parse or decode accepts.

use crate::Error;

/// The bytes reserved by a vector, including its unused capacity.
pub(crate) fn held<T>(v: &Vec<T>) -> u64 {
    (v.capacity() as u64).saturating_mul(size_of::<T>() as u64)
}

/// The largest image a parse or decode accepts.
///
/// A parse checks the image's width, height, area, components and tiles
/// against these when it reads SIZ, before it allocates anything they
/// size; a decode checks each tile's code-blocks and precincts when it lays
/// the tile out, and the bytes of samples it holds. Whatever else a parse
/// holds grows with the length of the data, not with what its headers
/// claim: a parse whose tile-part headers would have it hold coding
/// parameters for more tile-components than the data has bytes fails with
/// [`Error::LimitExceeded`] before holding them.
///
/// The defaults take any image up to 65535 samples a side and a decode of
/// up to 1 GiB; a caller that knows its images are small sets smaller
/// limits, so that a hostile header cannot make it allocate much.
///
/// The default sides pass the 16384 of T.803's highest compliance class.
/// T.803 A.1.2 has a decoder decode an image larger than its class at the
/// largest resolution the class holds; here an image wider or taller than
/// [`max_width`](Self::max_width) or [`max_height`](Self::max_height), or
/// of more than [`max_area`](Self::max_area) samples, is refused with
/// [`Error::LimitExceeded`] as SIZ is read. A caller that takes larger
/// images raises those three, and [`max_tiles`](Self::max_tiles) where
/// they have more tiles, and decodes them at a reduced resolution
/// ([`DecodeRequest::reduce`](crate::DecodeRequest::reduce)) or a region at
/// a time ([`DecodeRequest::region`](crate::DecodeRequest::region)). Such a
/// decode holds samples for what it gives, and the transform's few lines
/// across it, within [`max_decoded_bytes`](Self::max_decoded_bytes), not
/// for the whole image, though each tile it reads is laid out whole,
/// within [`max_code_blocks`](Self::max_code_blocks) and
/// [`max_layout_bytes`](Self::max_layout_bytes), and a tile too deep for
/// the line-based transform is decoded whole.
///
/// ```
/// let limits = pnj2k::Limits::default()
///     .max_width(4096)
///     .max_height(4096)
///     .max_components(5);
/// # let _ = limits;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Limits {
    /// The widest image, in samples on the reference grid: SIZ's Xsiz less
    /// XOsiz. A wider image is refused as SIZ is read.
    pub max_width: u32,
    /// The tallest image, in samples on the reference grid: Ysiz less
    /// YOsiz. A taller image is refused as SIZ is read.
    pub max_height: u32,
    /// The most samples on the reference grid, width times height. An
    /// image of more is refused as SIZ is read.
    pub max_area: u64,
    /// The most components (Csiz).
    pub max_components: u16,
    /// The most tiles in the image's tile grid.
    pub max_tiles: u32,
    /// The most code-blocks, and the most precincts, in one tile, checked as
    /// a decode lays the tile out.
    pub max_code_blocks: u64,
    /// The most memory a decode may take for samples, in bytes: the output,
    /// the working planes, the strips and lines of the inverse transform,
    /// the code-block decoder's buffers and what the decoder keeps for each
    /// component together.
    pub max_decoded_bytes: u64,
    /// The most memory the layout of code-blocks, precincts and their tag
    /// trees, with the contributions its packets add, may take, in bytes:
    /// one tile's, for a decode or [`reach`](crate::Codestream::reach), and
    /// every tile's together for a codestream that
    /// [`extend`](crate::Codestream::extend) has read.
    pub max_layout_bytes: u64,
    /// The most progression volumes a tile's walk through its packets
    /// takes from its POC marker segments.
    ///
    /// T.800 bounds the progressions of one POC segment, not of a tile,
    /// whose tile-part headers may each add a segment. The default, 9,361,
    /// is the most one segment holds, so that a tile one segment orders is
    /// walked whole. Each volume costs the walk a step for every component
    /// and resolution it covers, even once its packets have all been read.
    /// Unlike the other limits, this one refuses nothing: a tile whose POC
    /// segments give more volumes is walked through the first this many,
    /// its packets that only later volumes give are not read, and the
    /// decode warns of it with
    /// [`Warning::TooManyVolumes`](crate::Warning::TooManyVolumes), which
    /// strict mode fails on. T.803 A.1.3 to A.1.5 likewise let a decoder
    /// stop parsing at its resource limits and decode what came before.
    pub max_progression_volumes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_width: 65535,
            max_height: 65535,
            max_area: 65535 * 65535,
            max_components: 16384,
            max_tiles: 65535,
            max_code_blocks: 1 << 24,
            max_decoded_bytes: 1 << 30,
            max_layout_bytes: 1 << 28,
            max_progression_volumes: 9361,
        }
    }
}

impl Limits {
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
        v.try_reserve_exact(n).map_err(|_| Error::OutOfMemory)?;
    }
    Ok(())
}

/// Lengthens `v` to `len` with `value` where it is shorter, reserving only
/// the room that takes, so that a buffer kept between blocks or tiles holds
/// what the largest of them needs and no more. Where it needs more room it
/// lets its buffer go before taking the larger one, so that it never holds
/// both, and keeps its contents only where it had room;
/// [`Error::OutOfMemory`] where the system refuses it.
pub(crate) fn grow_exact<T: Clone>(v: &mut Vec<T>, len: usize, value: T) -> Result<(), Error> {
    if v.len() < len {
        if v.capacity() < len {
            *v = Vec::new();
        }
        v.try_reserve_exact(len - v.len())
            .map_err(|_| Error::OutOfMemory)?;
        v.resize(len, value);
    }
    Ok(())
}
