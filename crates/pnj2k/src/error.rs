//! What a parse or decode can fail with, and what it can work around.

use std::fmt;

/// Why a parse or decode failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The data is neither a JPEG 2000 codestream nor a JP2 file.
    #[error("not a JPEG 2000 codestream or JP2 file")]
    NotJpeg2000,
    /// The data ends before the main header does, so there is nothing to
    /// decode.
    #[error("the data ends inside the main header")]
    Truncated,
    /// A header holds a value the standard does not allow.
    #[error("invalid {what} at byte {offset}")]
    Invalid {
        /// What is wrong.
        what: &'static str,
        /// Where in the data the offending marker segment or box starts.
        offset: usize,
    },
    /// The codestream needs something outside Part 1, or outside what this
    /// crate decodes.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The image is larger than the [`Limits`](crate::Limits) allow.
    #[error("{what} is {value}, over the limit of {limit}")]
    LimitExceeded {
        /// Which limit.
        what: &'static str,
        /// The value the codestream asks for.
        value: u64,
        /// The limit.
        limit: u64,
    },
    /// The request cannot be met for this codestream.
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    /// The data passed to a decode is not the data the codestream was
    /// parsed from, or a shorter prefix of it.
    #[error("the data is not the data the codestream was parsed from")]
    DataMismatch,
    /// Strict mode met something lenient mode would have worked around.
    #[error("strict mode: {0}")]
    Strict(Warning),
    /// The request's cancellation flag was raised.
    #[error("cancelled")]
    Cancelled,
}

/// Something lenient mode worked around, and strict mode refuses.
///
/// Offsets count bytes from the start of the data passed in, a JP2 file's
/// boxes included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// The data ends before the codestream does: some tile-part, or the
    /// EOC marker, is missing or cut short. A prefix of a file decodes to
    /// what its whole packets give.
    Truncated,
    /// Bytes follow the EOC marker. They are ignored.
    TrailingData {
        /// Where the EOC marker ends.
        offset: usize,
    },
    /// A tile-part's length (Psot) runs past the end of the data. It is read
    /// to the end, as a truncated tile-part.
    LengthPastEnd {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part's length (Psot) does not end on an SOT or EOC marker, or
    /// is zero on a tile-part other than the last. The tile-part runs to the
    /// next SOT or EOC marker found by searching forward.
    LengthMismatch {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A marker segment the decoder does not know. It was skipped by its
    /// length where that ended on a marker valid there, and otherwise by
    /// searching forward for one.
    UnknownMarker {
        /// The marker code, 0xFF00 to 0xFFFF.
        code: u16,
        /// Where the marker starts.
        offset: usize,
        /// The part of ISO/IEC 15444 that defines the code, where one does.
        defined_by: Option<&'static str>,
    },
    /// A marker segment runs past the end of its header or of the data. The
    /// header, and with it the tile-part, ends there.
    SegmentOverrun {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A main header marker segment's length ends neither on a marker nor
    /// at the end of the data. The segment was taken to run to the next
    /// marker found by searching forward.
    BadSegmentLength {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker segment appears where the standard does not allow it, and
    /// is ignored.
    MisplacedMarker {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A tile-part names a tile the image does not have, and is skipped.
    BadTileIndex {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A packet header holds values that cannot be right. The rest of its
    /// tile-part is not read.
    BadPacketHeader {
        /// The tile.
        tile: u32,
    },
    /// An EPH marker the coding style promises is missing after a packet
    /// header.
    MissingEph {
        /// The tile.
        tile: u32,
    },
    /// A code-block's data holds a marker (0xFF followed by a byte above
    /// 0x8F). Its data ends there.
    MarkerInCodeBlock {
        /// The tile.
        tile: u32,
    },
    /// A code-block's packet headers give it more coding passes than its
    /// bit-planes allow. The passes past the last are not decoded.
    TooManyPasses {
        /// The tile.
        tile: u32,
    },
    /// A segmentation symbol decoded wrong, so a code-block's data is
    /// damaged. Its passes after that point are not decoded.
    BadSegmentationSymbol {
        /// The tile.
        tile: u32,
    },
    /// The three components a colour transform joins differ in their
    /// samples' number or place, or in wavelet, so the transform was not
    /// applied to a tile.
    ColourTransformSkipped {
        /// The tile.
        tile: u32,
    },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::Truncated => f.write_str("the data ends before the codestream does"),
            Warning::TrailingData { offset } => write!(f, "bytes after EOC at byte {offset}"),
            Warning::LengthPastEnd { offset } => write!(
                f,
                "the tile-part at byte {offset} claims more bytes than the data holds"
            ),
            Warning::LengthMismatch { offset } => write!(
                f,
                "the tile-part at byte {offset} has a length that does not end on a marker"
            ),
            Warning::UnknownMarker {
                code,
                offset,
                defined_by,
            } => {
                write!(f, "unknown marker 0x{code:04X} at byte {offset}")?;
                match defined_by {
                    Some(part) => write!(f, " ({part})"),
                    None => Ok(()),
                }
            }
            Warning::SegmentOverrun { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} runs past its end"
            ),
            Warning::BadSegmentLength { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} has a length that does not end on a marker"
            ),
            Warning::MisplacedMarker { code, offset } => write!(
                f,
                "the marker 0x{code:04X} at byte {offset} is not allowed there"
            ),
            Warning::BadTileIndex { offset } => {
                write!(
                    f,
                    "the tile-part at byte {offset} names a tile that does not exist"
                )
            }
            Warning::BadPacketHeader { tile } => {
                write!(f, "a damaged packet header in tile {tile}")
            }
            Warning::MissingEph { tile } => write!(f, "a missing EPH marker in tile {tile}"),
            Warning::MarkerInCodeBlock { tile } => {
                write!(f, "a marker inside code-block data in tile {tile}")
            }
            Warning::TooManyPasses { tile } => {
                write!(
                    f,
                    "a code-block with more passes than bit-planes in tile {tile}"
                )
            }
            Warning::BadSegmentationSymbol { tile } => {
                write!(f, "a wrong segmentation symbol in tile {tile}")
            }
            Warning::ColourTransformSkipped { tile } => write!(
                f,
                "the colour transform could not be applied to tile {tile}"
            ),
        }
    }
}

/// How a parse or decode treats input that departs from the standard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Mode {
    /// Decode every conforming codestream, and also work around damage and
    /// truncation where the data allows, reporting each as a [`Warning`].
    #[default]
    Lenient,
    /// Fail with [`Error::Strict`] where lenient mode would report a
    /// warning.
    Strict,
}

/// Collects warnings, failing at the first in strict mode.
#[derive(Debug)]
pub(crate) struct Warnings {
    mode: Mode,
    list: Vec<Warning>,
}

impl Warnings {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode,
            list: Vec::new(),
        }
    }

    /// Records `warning`, or fails with it in strict mode. A warning already
    /// recorded is not recorded again.
    pub(crate) fn push(&mut self, warning: Warning) -> Result<(), Error> {
        if self.mode == Mode::Strict {
            return Err(Error::Strict(warning));
        }
        if !self.list.contains(&warning) {
            self.list.push(warning);
        }
        Ok(())
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// Warnings recorded so far.
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// Drops the warnings recorded after the first `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.list.truncate(len);
    }

    pub(crate) fn into_vec(self) -> Vec<Warning> {
        self.list
    }

    pub(crate) fn extend_from(&mut self, warnings: &[Warning]) {
        for w in warnings {
            if !self.list.contains(w) {
                self.list.push(*w);
            }
        }
    }
}
