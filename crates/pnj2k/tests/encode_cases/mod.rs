//! The encode cases the encoder's property tests draw: valid
//! combinations of parameters and generated images to encode with them.
//! `pnj2k`'s `tests/encode_params.rs` and the oracle's take them alike.

#![allow(dead_code)]

use pnj2k::{
    ComponentParams, Content, EncodeParams, Layer, Progression, ProgressionChange, Quantisation,
};
use proptest::prelude::*;

/// An image to encode and the parameters to encode it with.
#[derive(Clone, Debug)]
pub(crate) struct Case {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) channels: u8,
    pub(crate) seed: u32,
    pub(crate) params: EncodeParams,
    /// Whether every component is reversible and the last layer takes
    /// every pass, so the decode is exact.
    pub(crate) lossless: bool,
}

/// A generated image: gradients, edges and noise, each channel different.
pub(crate) fn image(w: u32, h: u32, channels: u8, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(3);
    let mut out = Vec::with_capacity((w * h * u32::from(channels)) as usize);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            for c in 0..i32::from(channels) {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let noise = (s >> 24) as i32 % 13 - 6;
                let v = 40
                    + (x * (3 + c) + y * (5 - c)).rem_euclid(150)
                    + if (x / 5 + y / 7 + c) % 3 == 0 { 50 } else { 0 }
                    + noise;
                out.push(v.clamp(0, 255) as u8);
            }
        }
    }
    out
}

const ORDERS: [Progression; 5] = [
    Progression::Lrcp,
    Progression::Rlcp,
    Progression::Rpcl,
    Progression::Pcrl,
    Progression::Cprl,
];

/// Code-block width and height exponents: 4 to 64 samples, as the
/// encoder takes them so far.
fn blocks() -> impl Strategy<Value = (u32, u32)> {
    (2u32..=6, 2u32..=6).prop_map(|(x, y)| (1 << x, 1 << y))
}

/// Precinct exponents from the lowest resolution: 0 allowed there alone.
fn precincts() -> impl Strategy<Value = Vec<(u8, u8)>> {
    prop_oneof![
        Just(Vec::new()),
        (
            (0u8..=8, 0u8..=8),
            proptest::collection::vec((1u8..=8, 1u8..=8), 0..4)
        )
            .prop_map(|(first, rest)| {
                let mut v = vec![first];
                v.extend(rest);
                // A lowest precinct of 0 repeated past it would be invalid.
                if v.len() == 1 {
                    v.push((first.0.max(1), first.1.max(1)));
                }
                v
            }),
    ]
}

pub(crate) fn case() -> impl Strategy<Value = Case> {
    (
        (1u32..=72, 1u32..=72, 1u8..=5, any::<u32>()),
        (0u8..=7, blocks(), precincts(), 0usize..5),
        (
            any::<bool>(),
            any::<bool>(),
            proptest::option::of((1u8..=6, 0usize..5, 0usize..5)),
        ),
        (
            proptest::collection::vec(100u64..30_000, 0..4),
            any::<bool>(),
            0u8..=3,
        ),
        (
            0usize..3,
            proptest::option::of((0u8..=7, blocks(), precincts(), any::<bool>())),
        ),
        (any::<bool>(), any::<bool>()),
    )
        .prop_map(
            |(
                (w, h, channels, seed),
                (levels, (bw, bh), pr, order),
                (reversible, data, poc),
                (mut bytes, all, guard),
                (step, comp),
                (plt, comment),
            )| {
                bytes.sort_unstable();
                let mut layers: Vec<Layer> = bytes.into_iter().map(Layer::Bytes).collect();
                if all || reversible || layers.is_empty() {
                    layers.push(Layer::All);
                }
                let mut p = EncodeParams::new()
                    .levels(levels)
                    .code_blocks(bw, bh)
                    .precincts(&pr)
                    .progression(ORDERS[order])
                    .reversible(reversible)
                    .content(if data { Content::Data } else { Content::Colour })
                    .layers(&layers)
                    .quantisation(
                        Quantisation::new()
                            .step([1.0 / 256.0, 1.0 / 64.0, 1.0 / 1024.0][step])
                            .guard_bits(guard),
                    )
                    .packet_lengths(plt);
                if comment {
                    p = p.comment("pnj2k").binary_comment(&[0, 1, 2]);
                }
                // Two volumes, split at a resolution, cover every packet.
                if let Some((split, a, b)) = poc {
                    let n = u16::from(channels);
                    p = p.progression_changes(&[
                        ProgressionChange::new(ORDERS[a], 0..split, 0..n, layers.len() as u16),
                        ProgressionChange::new(
                            ORDERS[b],
                            split.min(33)..33,
                            0..n,
                            layers.len() as u16,
                        ),
                    ]);
                }
                // The last component its own parameters, where the colour
                // transform leaves it alone.
                let mut lossless = reversible && matches!(layers.last(), Some(Layer::All));
                if let Some((cl, (cw, ch), cp, crev)) = comp
                    && (channels > 3 || data)
                {
                    let c = u16::from(channels - 1);
                    p = p.component(
                        c,
                        ComponentParams::new()
                            .levels(cl)
                            .code_blocks(cw, ch)
                            .precincts(&cp)
                            .reversible(crev),
                    );
                    lossless &= crev;
                    if channels <= 3 {
                        p = p.colour_transform(Some(false));
                    }
                }
                Case {
                    w,
                    h,
                    channels,
                    seed,
                    params: p,
                    lossless,
                }
            },
        )
}
