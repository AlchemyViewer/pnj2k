#![doc = include_str!("lib.md")]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// The kernels reinterpret vectors of bytes as vectors of wider lanes, and
// back, in the order of a little-endian target's memory, and a big-endian
// one encodes and decodes other bytes and samples. No big-endian target is
// tested, so none is built for rather than one that gives wrong results.
#[cfg(target_endian = "big")]
compile_error!("pnj2k builds for little-endian targets only");

// The encoder's unit tests take the cases its integration tests draw, which
// name the crate as a program that depends on it does.
#[cfg(test)]
extern crate self as pnj2k;

mod codestream;
mod colour;
mod decoder;
mod encoder;
mod error;
mod executor;
mod few;
mod latin9;
mod limits;
mod output;
mod pipeline;
mod rows;
mod stream;
mod tier1;
mod tier2;
mod tile;
mod timing;
mod transcoder;
mod transform;

#[cfg(feature = "markers")]
#[doc(inline)]
pub use codestream::MarkerCount;
#[doc(inline)]
pub use codestream::{
    Codestream, Comment, Component, Info, ParseOptions, Progression, probe, probe_with_limits,
};
#[doc(inline)]
pub use decoder::{DecodeRequest, Decoder};
#[doc(inline)]
pub use encoder::{EncodeParams, Encoder, ImageRef};
#[doc(inline)]
pub use error::{Error, Mode, Warning, WarningKind};
#[doc(inline)]
pub use limits::Limits;
#[doc(inline)]
pub use stream::{Stream, StreamState};

/// The rayon crate, with the `parallel` feature: the version whose pools
/// pnj2k's executors take, so that a program builds its pools from the same
/// one. rayon is a public dependency: moving pnj2k to a new major version of
/// rayon is a breaking release of pnj2k.
#[cfg(feature = "parallel")]
#[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
#[doc(no_inline)]
pub use rayon;

pub mod decode {
    #![doc = include_str!("decode.md")]

    #[doc(inline)]
    pub use crate::executor::{Executor, ScopedThreads};
    #[doc(inline)]
    pub use crate::output::{
        Decoded, DecodedShape, Image, ImageMut, PixelFormat, Pixels, Plane, Planes, Reach, Samples,
    };
    #[cfg(feature = "rows")]
    #[cfg_attr(docsrs, doc(cfg(feature = "rows")))]
    #[doc(inline)]
    pub use crate::rows::{MipFilter, Mips, RowSink, Rows};
    #[cfg(feature = "timing")]
    #[cfg_attr(docsrs, doc(cfg(feature = "timing")))]
    #[doc(inline)]
    pub use crate::timing::Timings;
}

pub mod encode {
    #![doc = include_str!("encode.md")]

    #[cfg(feature = "unstable-measure")]
    #[doc(inline)]
    pub use crate::encoder::Report;
    #[doc(inline)]
    pub use crate::encoder::{
        BlockStyle, ComponentParams, ComponentSamples, Content, EncodeParamsBuilder, HtSets,
        ImageRef16, ImageSource, Layer, Markers, PlanarImage, PlaneRef, Profile, ProgressionChange,
        Quantisation, QuantisationStyle, Roi, Threaded, TileAllocation, TileParts, Tiles,
        Weighting, resize,
    };
    #[doc(inline)]
    pub use crate::executor::{Executor, ScopedThreads};
}

pub mod transcode {
    #![doc = include_str!("transcode.md")]

    #[doc(inline)]
    pub use crate::executor::{Executor, ScopedThreads};
    #[doc(inline)]
    pub use crate::transcoder::{
        Layers, Repairs, Threaded, TranscodeParams, TranscodeReport, Transcoded, Transcoder,
    };
}

pub mod jp2 {
    #![doc = include_str!("jp2.md")]

    #[doc(inline)]
    pub use crate::codestream::{
        ChannelDefinition, Colour, ComponentMapping, Jp2Header, Palette, Resolution,
    };
    #[doc(inline)]
    pub use crate::encoder::Jp2;
}

/// The README's examples, run as doctests: the README is written for
/// GitHub and crates.io, the crate's front page for rustdoc.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

/// Half the 1 MB of stack a Windows program's main thread has: what a
/// decode or an encode called from it may take in the tests, leaving the
/// rest to the program's own frames. An unoptimised build gives each copy
/// of a function inlined into a kernel stack of its own, so the tests that
/// hold to it overflow where such copies grow a kernel's frame too far.
#[cfg(test)]
pub(crate) const HALF_MAIN_STACK: usize = 1 << 19;
