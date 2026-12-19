//! Textures generated in the mix of a Second Life viewer's cache, for
//! pnj2k's golden-output tests and benchmarks.
//!
//! Real Second Life textures are their owners' work and are not shared,
//! so this crate makes textures of the same kinds from a seed: colour
//! photographs, normal maps, alpha cut-outs and blends, flat graphics with
//! glyphs, grey masks, near-flat colours and strips. Their pixels are made
//! in integer arithmetic alone, so every platform makes the same bytes,
//! and they are encoded with pnj2k's Second Life preset (some with other
//! parameters, to cover more of the decoder).
//!
//! [`Scale::Full`] follows the mix read from the main headers of the
//! 18,701 codestreams of one viewer's cache on 2026-12-12: the share of
//! each size class, component count and wavelet, each entry weighted by
//! the share of the cache it stands for. [`Scale::Small`] is a few dozen
//! small textures of every kind and channel count, for tests that run on
//! every push.
//!
//! The `pnj2k-corpus` program writes a corpus as files with a manifest:
//! `cargo xtask corpus`.

#![forbid(unsafe_code)]

use std::fmt;

use pnj2k::encode::{BlockStyle, Content, Markers, TileParts, Tiles};
use pnj2k::{EncodeParams, Encoder, Error, ImageRef, Progression};

mod generate;
mod mix;
pub mod sha256;

pub use generate::pixels;
pub use mix::{Scale, entries};

/// What a texture is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Colour: two colours mixed by noise and shaded, some with bricks;
    /// with alpha, a soft falloff from the middle.
    Photo,
    /// A normal map of a noise height field, its height as alpha.
    Normal,
    /// A photograph with alpha of 0 or 255, as foliage is cut out.
    Cutout,
    /// A photograph with soft alpha, as clouds and smoke are.
    Blend,
    /// Flat shapes and rows of glyphs on a background: signs, user
    /// interfaces.
    Graphic,
    /// Grey noise: specular and other masks.
    Mask,
    /// A colour with a little noise.
    Flat,
    /// A ramp along the longer side: gradients, strips.
    Strip,
}

impl Kind {
    /// The kind's name in a corpus's file names and manifest.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Photo => "photo",
            Self::Normal => "normal",
            Self::Cutout => "cutout",
            Self::Blend => "blend",
            Self::Graphic => "graphic",
            Self::Mask => "mask",
            Self::Flat => "flat",
            Self::Strip => "strip",
        }
    }
}

/// How a texture is encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coding {
    /// Second Life's upload preset: what every texture of a viewer's
    /// cache is like.
    SecondLife,
    /// Part 1's defaults.
    Part1,
    /// HT code-blocks, at the preset's layers.
    Ht,
    /// Tiles of 64 by 48 with precincts of 32 by 32, in RPCL, at the
    /// preset's layers.
    Tiled,
    /// The preset's layers in RLCP, a tile-part for each resolution, and
    /// SOP, EPH, TLM and PLT markers.
    Markers,
    /// Tiles of 64 by 64 in CPRL, a tile-part for each layer, and every
    /// tile-part's packet headers in its header (PPT).
    Packed,
}

impl Coding {
    /// The coding's name in a corpus's file names and manifest.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SecondLife => "sl",
            Self::Part1 => "part1",
            Self::Ht => "ht",
            Self::Tiled => "tiled",
            Self::Markers => "markers",
            Self::Packed => "packed",
        }
    }
}

/// A texture of a corpus.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Its name, which says the rest: `1024x1024-photo-3c-irr-07`.
    pub name: String,
    /// What it is of.
    pub kind: Kind,
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// 1 to 5: grey, grey and alpha, RGB, RGBA, RGBA and a channel of
    /// data.
    pub channels: u8,
    /// Lossless, through the 5/3 wavelet.
    pub reversible: bool,
    /// How it is encoded.
    pub coding: Coding,
    /// What its pixels are drawn from.
    pub seed: u32,
    /// The share of the cache's textures this one stands for: the full
    /// corpus's sum to 1, the small one's to 0.
    pub weight: f64,
}

impl Entry {
    /// The encoder's parameters for the texture.
    ///
    /// # Panics
    ///
    /// Never: the parameters are each in range.
    #[must_use]
    pub fn params(&self) -> EncodeParams {
        let preset = EncodeParams::second_life().into_builder();
        let builder = match self.coding {
            Coding::SecondLife => preset,
            Coding::Part1 => EncodeParams::builder(),
            Coding::Ht => preset.block_style(BlockStyle::HT),
            Coding::Tiled => preset
                .tiles(Tiles::new(64, 48))
                .precincts(&[(5, 5)])
                .progression(Progression::Rpcl),
            Coding::Markers => preset
                .progression(Progression::Rlcp)
                .tile_parts(TileParts::Resolutions)
                .markers(Markers::SOP | Markers::EPH | Markers::TLM | Markers::PLT),
            Coding::Packed => preset
                .tiles(Tiles::new(64, 64))
                .progression(Progression::Cprl)
                .tile_parts(TileParts::Layers)
                .markers(Markers::PPT),
        };
        let content = if self.kind == Kind::Normal {
            Content::Normal
        } else {
            Content::Colour
        };
        builder
            .reversible(self.reversible)
            .content(content)
            .build()
            .expect("the corpus's parameters are in range")
    }

    /// The texture's codestream.
    ///
    /// # Errors
    ///
    /// What [`Encoder::encode`] gives, which for these textures is nothing.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.encode_pixels(&pixels(self))
    }

    /// The codestream of `pixels`, the texture's [`pixels`].
    ///
    /// # Errors
    ///
    /// What [`Encoder::encode`] gives.
    pub fn encode_pixels(&self, pixels: &[u8]) -> Result<Vec<u8>, Error> {
        let stride = self.width as usize * usize::from(self.channels);
        let image = ImageRef::new(pixels, self.width, self.height, stride, self.channels);
        Encoder::new(self.params()).encode(&image)
    }

    /// The largest side's size class: the least power of two from 32 at
    /// or above it.
    #[must_use]
    pub fn class(&self) -> u32 {
        self.width.max(self.height).next_power_of_two().max(32)
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}
