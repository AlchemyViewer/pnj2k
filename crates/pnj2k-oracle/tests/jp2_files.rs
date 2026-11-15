//! JP2 files pnj2k writes, read by OpenJPEG: their channels, through
//! the palette and the channel definitions, those pnj2k's reader gives.

#![cfg(feature = "openjpeg")]

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode,
    decode::PixelFormat,
    encode::{ComponentRef, Components},
    jp2::{ChannelDefinition, ComponentMapping, Jp2, Palette},
};
use pnj2k_oracle::openjpeg;

/// pnj2k's 8-bit decode of `bytes` into `n` interleaved channels, and
/// OpenJPEG's planes interleaved the same way.
fn both(bytes: &[u8], n: usize) -> (Vec<u8>, Vec<u8>) {
    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
    let format = PixelFormat::from_channels(n, 8).unwrap();
    let ours = Decoder::new()
        .decode(
            &cs,
            bytes,
            &DecodeRequest::new().fixed_point(false).format(format),
        )
        .unwrap();
    let theirs = openjpeg::decode_planes(bytes, 0, 0).unwrap();
    assert_eq!(theirs.len(), n);
    let len = theirs[0].samples.len();
    let mut out = Vec::with_capacity(len * n);
    for i in 0..len {
        for p in &theirs {
            out.push(p.samples[i] as u8);
        }
    }
    (ours.as_u8().unwrap().to_vec(), out)
}

#[test]
fn openjpeg_reads_a_palette_image() {
    let (w, h) = (20u32, 14u32);
    let idx: Vec<u8> = (0..w * h).map(|i| (i * 7 % 16) as u8).collect();
    let comps = [ComponentRef::new(idx.as_slice(), w, h, w as usize).precision(4, false)];
    let values: Vec<i64> = (0..16).flat_map(|e| [e * 16, 255 - e * 9, e * 3]).collect();
    let palette = Palette::new(&[(8, false); 3], values.clone());
    let mapping = [0, 1, 2].map(|c| ComponentMapping::palette(0, c));
    let params = EncodeParams::builder()
        .reversible(true)
        .jp2(Jp2::new().palette(palette, &mapping))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode_components(&Components::new(w, h, &comps))
        .unwrap();
    let (ours, theirs) = both(&bytes, 3);
    let want: Vec<u8> = idx
        .iter()
        .flat_map(|&e| values[3 * usize::from(e)..][..3].iter().map(|&v| v as u8))
        .collect();
    assert_eq!(ours, want);
    assert_eq!(theirs, want);
}

#[test]
fn openjpeg_reads_channel_definitions() {
    // Opacity first and the colours after it, in reverse.
    let (w, h) = (16u32, 16u32);
    let px: Vec<u8> = (0..w * h * 4).map(|i| (i * 29 % 251) as u8).collect();
    let image = ImageRef::new(&px, w, h, (w * 4) as usize, 4);
    let defs = [
        ChannelDefinition::new(
            0,
            ChannelDefinition::OPACITY,
            ChannelDefinition::WHOLE_IMAGE,
        ),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 3),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 2),
        ChannelDefinition::new(3, ChannelDefinition::COLOUR, 1),
    ];
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .jp2(Jp2::new().channels(&defs))
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (ours, theirs) = both(&bytes, 4);
    // Both put the colours in order, opacity after them.
    let want: Vec<u8> = px
        .chunks(4)
        .flat_map(|p| [p[3], p[2], p[1], p[0]])
        .collect();
    assert_eq!(ours, want);
    assert_eq!(theirs, want);
}
