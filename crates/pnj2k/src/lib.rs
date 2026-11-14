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
pub use codestream::{
    ChannelDefinition, Codestream, Colour, Comment, Component, ComponentMapping, Info, Jp2Header,
    Palette, Progression, Resolution, probe, probe_with_limits,
};
#[doc(inline)]
pub use decoder::{DecodeRequest, Decoder};
#[cfg(feature = "unstable-measure")]
#[doc(inline)]
pub use encoder::Report;
#[doc(inline)]
pub use encoder::{
    BlockStyle, ComponentParams, ComponentRef, ComponentSamples, Components, Content, EncodeParams,
    EncodeParamsBuilder, Encoder, HtSets, ImageRef, ImageRef16, Jp2, Layer, Layers, Markers,
    Profile, ProgressionChange, Quantisation, QuantisationStyle, Roi, TileAllocation, TileParts,
    Tiles, Weighting, resize,
};
#[doc(inline)]
pub use error::{Error, Mode, Warning};
#[doc(inline)]
pub use executor::{Executor, ScopedThreads};
#[doc(inline)]
pub use limits::Limits;
#[doc(inline)]
pub use output::{
    Decoded, DecodedShape, Image, ImageMut, PixelFormat, Pixels, Plane, Planes, Reach, Samples,
};

/// The README's examples, run as doctests: the README is written for
/// GitHub and crates.io, the crate's front page for rustdoc.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
