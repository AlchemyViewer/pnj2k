#![doc = include_str!("../README.md")]
#![deny(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[expect(dead_code, reason = "the decoder reads what the parse records")]
mod codestream;
#[expect(dead_code, reason = "the decoder takes a parse's warnings")]
mod error;
mod limits;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the decoder decodes each code-block")
)]
mod tier1;
#[expect(dead_code, reason = "the decoder reads the packets")]
mod tier2;
#[expect(dead_code, reason = "the decoder lays out each tile")]
mod tile;

pub use codestream::{
    ChannelDefinition, Codestream, Colour, Comment, Component, ComponentMapping, Info, Jp2Header,
    Palette, Progression, probe,
};
pub use error::{Error, Mode, Warning};
pub use limits::Limits;

/// A tiny codestream for the documentation's examples: an 8x8 greyscale
/// image whose packets are all empty, so that it decodes to mid-grey.
#[doc(hidden)]
pub fn doc_sample() -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    // SIZ: 8x8, one tile, one 8-bit unsigned component.
    b.extend_from_slice(&[0xFF, 0x51, 0, 41, 0, 0]);
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&[0, 1, 7, 1, 1]);
    // COD: LRCP, one layer, one level, 64x64 code-blocks, 5/3.
    b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    // QCD: no quantisation, one guard bit.
    b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3]);
    // One tile-part holding two empty packets.
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 16, 0, 1]);
    b.extend_from_slice(&[0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
    b
}
