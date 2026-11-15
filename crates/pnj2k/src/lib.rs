#![doc = include_str!("lib.md")]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod codestream;
mod colour;
mod decoder;
mod encoder;
mod error;
mod executor;
mod latin9;
mod limits;
mod output;
mod pipeline;
mod tier1;
mod tier2;
mod tile;
mod transform;

#[doc(inline)]
pub use codestream::{Codestream, Comment, Component, Info, Progression, probe, probe_with_limits};
#[doc(inline)]
pub use decoder::{DecodeRequest, Decoder};
#[doc(inline)]
pub use encoder::{EncodeParams, Encoder, ImageRef};
#[doc(inline)]
pub use error::{Error, Mode, Warning};
#[doc(inline)]
pub use limits::Limits;

pub mod decode {
    #![doc = include_str!("decode.md")]

    #[doc(inline)]
    pub use crate::executor::{Executor, ScopedThreads};
    #[doc(inline)]
    pub use crate::output::{
        Decoded, DecodedShape, Image, ImageMut, PixelFormat, Pixels, Plane, Planes, Reach, Samples,
    };
}

pub mod encode {
    #![doc = include_str!("encode.md")]

    #[cfg(feature = "unstable-measure")]
    #[doc(inline)]
    pub use crate::encoder::Report;
    #[doc(inline)]
    pub use crate::encoder::{
        BlockStyle, ComponentParams, ComponentRef, ComponentSamples, Components, Content,
        EncodeParamsBuilder, HtSets, ImageRef16, Layer, Layers, Markers, Profile,
        ProgressionChange, Quantisation, QuantisationStyle, Roi, TileAllocation, TileParts, Tiles,
        Weighting, resize,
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
