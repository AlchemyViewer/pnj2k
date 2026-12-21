//! The encode cases the encoder's property tests draw: valid
//! combinations of parameters and generated images to encode with them.
//! `pnj2k`'s `tests/encode_params.rs` and the oracle's take them alike.

#![allow(
    dead_code,
    reason = "shared by test binaries that each use a part of it"
)]

use pnj2k::{
    EncodeParams, Encoder, ImageRef, Progression,
    encode::{
        BlockStyle, ComponentParams, ComponentSamples, Content, Executor, Layer, Markers,
        PlanarImage, PlaneRef, Profile, ProgressionChange, Quantisation, QuantisationStyle, Roi,
        TileAllocation, TileParts, Tiles,
    },
};
use proptest::prelude::*;

/// An image to encode and the parameters to encode it with.
#[derive(Clone, Debug)]
pub(crate) struct Case {
    pub(crate) input: Input,
    pub(crate) params: EncodeParams,
    /// Whether every component is reversible and the last layer takes
    /// every pass, so the decode is exact.
    pub(crate) lossless: bool,
    /// The tile grid's size and origin, where one is set.
    pub(crate) grid: Option<(u32, u32, u32, u32)>,
    /// Whether PPM holds the packet headers of tile-parts of several tiles
    /// that take turns in the codestream.
    pub(crate) ppm_interleaved: bool,
    /// Whether a region of interest shifts code-blocks coded with the
    /// arithmetic coder's bypass.
    pub(crate) bypass_roi: bool,
    /// Whether a region of interest shifts HT code-blocks.
    pub(crate) ht_roi: bool,
    /// Whether a region of interest is coded.
    pub(crate) roi: bool,
}

/// The image a case encodes.
#[derive(Clone, Debug)]
pub(crate) enum Input {
    /// Interleaved 8-bit pixels, generated from a seed.
    Interleaved {
        w: u32,
        h: u32,
        channels: u8,
        seed: u32,
    },
    /// Planar components on the reference grid.
    Planar(Planar),
}

/// A planar image: its area and components, and the seed they were
/// generated from.
#[derive(Clone, Debug)]
pub(crate) struct Planar {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) comps: Vec<Plane>,
    pub(crate) seed: u32,
}

/// One planar component and its samples, row after row.
#[derive(Clone, Debug)]
pub(crate) struct Plane {
    pub(crate) dx: u8,
    pub(crate) dy: u8,
    pub(crate) precision: u8,
    pub(crate) signed: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) samples: Vec<i64>,
}

impl Case {
    /// The number of components.
    pub(crate) fn components(&self) -> usize {
        match &self.input {
            Input::Interleaved { channels, .. } => usize::from(*channels),
            Input::Planar(p) => p.comps.len(),
        }
    }

    /// Encodes the case.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, pnj2k::Error> {
        self.encode_with(&mut Encoder::new(self.params.clone()), None)
    }

    /// Encodes the case with `enc`, an encoder of its parameters, spread
    /// over `executor`'s threads where one is given.
    pub(crate) fn encode_with(
        &self,
        enc: &mut Encoder,
        executor: Option<&dyn Executor>,
    ) -> Result<Vec<u8>, pnj2k::Error> {
        match &self.input {
            Input::Interleaved {
                w,
                h,
                channels,
                seed,
            } => {
                let px = image(*w, *h, *channels, *seed);
                let image =
                    ImageRef::new(&px, *w, *h, (*w * u32::from(*channels)) as usize, *channels);
                match executor {
                    Some(executor) => enc.parallel_in(executor).encode(&image),
                    None => enc.encode(&image),
                }
            }
            Input::Planar(p) => {
                // Each component in the narrowest type its samples fit.
                let narrow: Vec<Narrow> = p.comps.iter().map(Narrow::of).collect();
                let refs: Vec<PlaneRef<'_>> = p
                    .comps
                    .iter()
                    .zip(&narrow)
                    .map(|(c, n)| {
                        PlaneRef::new(n.samples(), c.width, c.height, c.width as usize)
                            .precision(c.precision, c.signed)
                            .subsampling(c.dx, c.dy)
                    })
                    .collect();
                let image = PlanarImage::new(p.width, p.height, &refs).offset(p.x0, p.y0);
                match executor {
                    Some(executor) => enc.parallel_in(executor).encode(&image),
                    None => enc.encode(&image),
                }
            }
        }
    }

    /// Encodes a test case. Rejects cases whose validity depends on the
    /// layout or transformed coefficients, and fails on other errors.
    /// Rejections include too many tile-parts, coefficients needing more
    /// bit-planes than Part 1 permits, or an ROI shift exceeding 62 planes,
    /// a profile limit, the 37 an HTJ2K codestream allows or the passes
    /// available in an all-pass layer.
    pub(crate) fn encode_valid(&self) -> Result<Vec<u8>, TestCaseError> {
        match self.encode() {
            Ok(bytes) => Ok(bytes),
            Err(pnj2k::Error::InvalidParameter(m))
                if m.contains("tile-parts in tile")
                    || m.contains("guard bits, past the 7")
                    || m.contains("Nplm counts 255")
                    || m.contains("coefficients pass 62 bit-planes")
                    || m.contains("takes every pass only with more layers")
                    || m.contains("T.814 A.5")
                    || m.starts_with("Profile") =>
            {
                Err(TestCaseError::reject(m))
            }
            Err(e) => Err(TestCaseError::fail(format!("encode: {e}"))),
        }
    }

    /// Whether some tile holds no sample of some component: valid in
    /// Part 1, but more than some decoders take.
    pub(crate) fn has_empty_tile_component(&self) -> bool {
        self.any_tile_component(0, |columns, rows| !columns || !rows)
    }

    /// Whether some tile's component keeps neither a column nor a row
    /// `reduce` resolution levels down (T.800 B.5), where every component
    /// has at least `reduce` levels.
    pub(crate) fn has_tile_component_gone_at(&self, reduce: u8) -> bool {
        self.any_tile_component(reduce, |columns, rows| !columns && !rows)
    }

    /// Whether `gone` holds of some tile's component, given whether it
    /// keeps a column and a row `reduce` resolution levels down.
    fn any_tile_component(&self, reduce: u8, gone: impl Fn(bool, bool) -> bool) -> bool {
        let Some((tw, th, tx0, ty0)) = self.grid else {
            return false;
        };
        // The image's area and its components' sample separations.
        let (x0, y0, x1, y1, separations) = match &self.input {
            Input::Planar(p) => (
                p.x0,
                p.y0,
                p.x0 + p.width,
                p.y0 + p.height,
                p.comps.iter().map(|c| (c.dx, c.dy)).collect(),
            ),
            Input::Interleaved { w, h, channels, .. } => {
                (0, 0, *w, *h, vec![(1, 1); usize::from(*channels)])
            }
        };
        let span = |lo: u32, hi: u32, d: u8| {
            let d = u64::from(d) << reduce;
            u64::from(hi).div_ceil(d) > u64::from(lo).div_ceil(d)
        };
        let mut ty = ty0;
        while ty < y1 {
            let mut tx = tx0;
            while tx < x1 {
                let (ax, bx) = (tx.max(x0), (tx + tw).min(x1));
                let (ay, by) = (ty.max(y0), (ty + th).min(y1));
                if separations
                    .iter()
                    .any(|&(dx, dy)| gone(span(ax, bx, dx), span(ay, by, dy)))
                {
                    return true;
                }
                tx += tw;
            }
            ty += th;
        }
        false
    }

    /// The most bits any component has.
    pub(crate) fn deepest(&self) -> u8 {
        match &self.input {
            Input::Planar(p) => p.comps.iter().map(|c| c.precision).max().unwrap_or(8),
            Input::Interleaved { .. } => 8,
        }
    }

    /// Each component's samples, row after row, as a lossless decode gives
    /// them back.
    pub(crate) fn samples(&self) -> Vec<Vec<i64>> {
        match &self.input {
            Input::Interleaved {
                w,
                h,
                channels,
                seed,
            } => {
                let px = image(*w, *h, *channels, *seed);
                (0..usize::from(*channels))
                    .map(|c| {
                        px.iter()
                            .skip(c)
                            .step_by(usize::from(*channels))
                            .map(|&v| i64::from(v))
                            .collect()
                    })
                    .collect()
            }
            Input::Planar(p) => p.comps.iter().map(|c| c.samples.clone()).collect(),
        }
    }
}

/// A component's samples in the narrowest type that holds them.
enum Narrow {
    U8(Vec<u8>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
}

impl Narrow {
    fn of(c: &Plane) -> Self {
        if !c.signed && c.precision <= 8 {
            Narrow::U8(c.samples.iter().map(|&v| v as u8).collect())
        } else if !c.signed && c.precision <= 16 {
            Narrow::U16(c.samples.iter().map(|&v| v as u16).collect())
        } else if c.precision < 32 || (c.signed && c.precision == 32) {
            Narrow::I32(c.samples.iter().map(|&v| v as i32).collect())
        } else {
            Narrow::I64(c.samples.clone())
        }
    }

    fn samples(&self) -> ComponentSamples<'_> {
        match self {
            Narrow::U8(v) => ComponentSamples::U8(v),
            Narrow::U16(v) => ComponentSamples::U16(v),
            Narrow::I32(v) => ComponentSamples::I32(v),
            Narrow::I64(v) => ComponentSamples::I64(v),
        }
    }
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

/// Generated samples of a component of `precision` bits: the 8-bit image's
/// pattern stretched over the component's range.
fn plane_samples(w: u32, h: u32, precision: u8, signed: bool, seed: u32) -> Vec<i64> {
    let lo = if signed {
        -(1i64 << (precision - 1))
    } else {
        0
    };
    let span = (1i64 << precision) - 1;
    image(w, h, 1, seed)
        .into_iter()
        .map(|v| lo + i64::from(v) * span / 255)
        .collect()
}

const ORDERS: [Progression; 5] = [
    Progression::Lrcp,
    Progression::Rlcp,
    Progression::Rpcl,
    Progression::Pcrl,
    Progression::Cprl,
];

const PARTS: [TileParts; 4] = [
    TileParts::One,
    TileParts::Resolutions,
    TileParts::Layers,
    TileParts::Components,
];

/// Code-block width and height: powers of two from 4 to 1024, at most
/// 4096 samples.
fn blocks() -> impl Strategy<Value = (u32, u32)> {
    (2u32..=10)
        .prop_flat_map(|x| (Just(x), 2u32..=(12 - x).min(10)))
        .prop_map(|(x, y)| (1 << x, 1 << y))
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

/// The image: interleaved 8-bit, or planar with an offset, subsampling and
/// any precision to 38 bits. Planar components share the first's
/// separation and precision where `alike`, so the colour transform may
/// join them.
fn input() -> impl Strategy<Value = Input> {
    prop_oneof![
        (1u32..=72, 1u32..=72, 1u8..=5, any::<u32>()).prop_map(|(w, h, channels, seed)| {
            Input::Interleaved {
                w,
                h,
                channels,
                seed,
            }
        }),
        (
            (1u32..=60, 1u32..=60, 0u32..=20, 0u32..=20),
            proptest::collection::vec(
                (
                    1u8..=3,
                    1u8..=3,
                    prop_oneof![3 => 1u8..=16, 1 => 17u8..=38],
                    any::<bool>(),
                ),
                1..=4,
            ),
            (any::<bool>(), any::<u32>()),
        )
            .prop_map(|((width, height, x0, y0), specs, (alike, seed))| {
                let first = specs[0];
                let comps = specs
                    .iter()
                    .enumerate()
                    .map(|(c, &spec)| {
                        let (dx, dy, precision, signed) = if alike { first } else { spec };
                        let (x1, y1) = (x0 + width, y0 + height);
                        let w = x1.div_ceil(u32::from(dx)) - x0.div_ceil(u32::from(dx));
                        let h = y1.div_ceil(u32::from(dy)) - y0.div_ceil(u32::from(dy));
                        Plane {
                            dx,
                            dy,
                            precision,
                            signed,
                            width: w,
                            height: h,
                            samples: plane_samples(
                                w,
                                h,
                                precision,
                                signed,
                                seed.wrapping_add(c as u32),
                            ),
                        }
                    })
                    .collect();
                Input::Planar(Planar {
                    width,
                    height,
                    x0,
                    y0,
                    comps,
                    seed,
                })
            })
            // A component the area holds no sample of is invalid.
            .prop_filter("every component has samples", |i| match i {
                Input::Planar(p) => p.comps.iter().all(|c| c.width > 0 && c.height > 0),
                Input::Interleaved { .. } => true,
            }),
    ]
}

pub(crate) fn case() -> impl Strategy<Value = Case> {
    (
        input(),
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
            (
                proptest::option::of(20.0f64..55.0),
                proptest::option::of(0.05f64..50.0),
            ),
        ),
        (
            (0usize..4, any::<bool>()),
            proptest::option::of((0u8..=7, blocks(), precincts(), any::<bool>())),
        ),
        (any::<bool>(), any::<bool>()),
        (
            proptest::option::of((4u32..=64, 4u32..=64, 0u32..64, 0u32..64)),
            0usize..4,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
        (
            0u8..96,
            proptest::option::weighted(
                0.25,
                ((0u32..70, 0u32..70, 1u32..40, 1u32..40), any::<bool>()),
            ),
        ),
    )
        .prop_filter_map(
            "a profile that allows no image the parameters",
            |(
                input,
                (levels, (bw, bh), pr, order),
                (reversible, data, poc),
                (mut bytes, all, guard, (psnr, slope)),
                ((step, derived), comp),
                (plt, comment),
                (tiles, parts, tlm, crg, per_tile),
                (style, roi),
            )| {
                let channels = match &input {
                    Input::Interleaved { channels, .. } => *channels,
                    Input::Planar(p) => p.comps.len() as u8,
                };
                bytes.sort_unstable();
                let mut layers: Vec<Layer> = bytes.into_iter().map(Layer::Bytes).collect();
                layers.extend(psnr.map(Layer::Psnr));
                layers.extend(slope.map(Layer::Slope));
                if all || reversible || layers.is_empty() {
                    layers.push(Layer::All);
                }
                let mut markers = Markers::NONE;
                if plt {
                    markers |= Markers::PLT;
                }
                if tlm {
                    markers |= Markers::TLM;
                }
                // SOP, EPH, PLM, and packet headers in the packets, PPT or
                // PPM, from the seed's bits. (A planar image's were once its
                // width and height, `width ^ height << 8`: with `<<` binding
                // the tighter and widths under 64, its profile bits were 0
                // or 1, and every planar image declared Profile 0 or 1.)
                let bits = match &input {
                    Input::Interleaved { seed, .. } => *seed,
                    Input::Planar(p) => p.seed,
                };
                for (bit, marker) in [(1, Markers::SOP), (2, Markers::EPH), (4, Markers::PLM)] {
                    if bits & bit != 0 {
                        markers |= marker;
                    }
                }
                markers |= [Markers::NONE, Markers::PPT, Markers::PPM, Markers::NONE]
                    [(bits >> 3 & 3) as usize];
                // Now and then a declared profile, which the parameters
                // drawn keep to or are refused for.
                let profile = [Profile::Zero, Profile::One]
                    .get((bits >> 5 & 7) as usize)
                    .copied()
                    .unwrap_or(Profile::Unrestricted);
                // Under one, code-blocks of the sides it takes (T.800 Table
                // A.45), so that the profile is more often kept to.
                let side = |n: u32| match profile {
                    Profile::Zero => n.clamp(32, 64),
                    Profile::One => n.min(64),
                    _ => n,
                };
                // RPCL and PCRL take sample separations that are powers of
                // two (T.800 B.12.1.3, B.12.1.4): over others, CPRL, the
                // order by position that takes any.
                let odd = match &input {
                    Input::Planar(p) => p
                        .comps
                        .iter()
                        .any(|c| !c.dx.is_power_of_two() || !c.dy.is_power_of_two()),
                    Input::Interleaved { .. } => false,
                };
                let order_of = |i: usize| match ORDERS[i] {
                    Progression::Rpcl | Progression::Pcrl if odd => Progression::Cprl,
                    o => o,
                };
                // One style in three is HT code-blocks (T.814), which take
                // the vertically causal flag alone.
                let ht = style >= 64;
                let style = if ht { 0x40 | style & 8 } else { style };
                let mut p = EncodeParams::builder()
                    .levels(levels)
                    .code_blocks(side(bw), side(bh))
                    .precincts(&pr)
                    .progression(order_of(order))
                    .reversible(reversible)
                    .content(if data { Content::Data } else { Content::Colour })
                    .layers(&layers)
                    .quantisation(
                        Quantisation::new()
                            .step([1.0 / 256.0, 1.0 / 64.0, 1.0 / 1024.0, 1.0 / 262_144.0][step])
                            .style(if derived {
                                QuantisationStyle::Derived
                            } else {
                                QuantisationStyle::Expounded
                            })
                            .guard_bits(guard),
                    )
                    .markers(markers)
                    .profile(profile)
                    .block_style(BlockStyle::from_bits(style).expect("a style"))
                    .tile_parts(PARTS[parts])
                    .tile_allocation(if per_tile {
                        TileAllocation::PerTile
                    } else {
                        TileAllocation::Global
                    });
                if comment {
                    p = p.comment("pnj2k").binary_comment(&[0, 1, 2]);
                }
                // A grid whose origin lies at or before the image's, its
                // first tile reaching into it.
                let mut grid = None;
                if let Some((tw, th, ox, oy)) = tiles {
                    let (x0, y0) = match &input {
                        Input::Planar(pl) => (pl.x0, pl.y0),
                        Input::Interleaved { .. } => (0, 0),
                    };
                    let (ox, oy) = (ox % tw.min(x0 + 1), oy % th.min(y0 + 1));
                    p = p.tiles(Tiles::new(tw, th).offset(x0 - ox, y0 - oy));
                    grid = Some((tw, th, x0 - ox, y0 - oy));
                }
                if crg {
                    let offsets: Vec<(u16, u16)> = (0..u16::from(channels))
                        .map(|c| (c.wrapping_mul(9_973), c.wrapping_mul(30_011)))
                        .collect();
                    p = p.registration(&offsets);
                }
                // Two volumes, split at a resolution, cover every packet.
                if let Some((split, a, b)) = poc {
                    let n = u16::from(channels);
                    p = p.progression_changes(&[
                        ProgressionChange::new(order_of(a), 0..split, 0..n, layers.len() as u16),
                        ProgressionChange::new(
                            order_of(b),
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
                            .code_blocks(side(cw), side(ch))
                            .precincts(&cp)
                            .reversible(crev),
                    );
                    // A lone component is lossless by its own wavelet.
                    lossless = if channels == 1 {
                        crev && matches!(layers.last(), Some(Layer::All))
                    } else {
                        lossless && crev
                    };
                    if channels <= 3 {
                        p = p.colour_transform(Some(false));
                    }
                }
                // Now and then a region of interest, on every component or
                // the first alone, off the image's origin as the image is.
                if let Some(((rx, ry, rw, rh), first)) = roi {
                    let (x0, y0) = match &input {
                        Input::Planar(pl) => (pl.x0, pl.y0),
                        Input::Interleaved { .. } => (0, 0),
                    };
                    let mut r = Roi::new().rect(x0 + rx, y0 + ry, rw, rh);
                    if first {
                        r = r.components(&[0]);
                    }
                    p = p.roi(r);
                }
                let bypass_roi = roi.is_some() && style & BlockStyle::BYPASS.bits() != 0;
                let ht_roi = ht && roi.is_some();
                let params = match p.build() {
                    Ok(params) => params,
                    // Code-blocks or markers the profile does not allow.
                    Err(pnj2k::Error::InvalidParameter(m)) if m.starts_with("Profile") => {
                        return None;
                    }
                    Err(e) => panic!("{e}"),
                };
                Some(Case {
                    input,
                    params,
                    lossless,
                    grid,
                    ppm_interleaved: markers.contains(Markers::PPM)
                        && grid.is_some()
                        && PARTS[parts] != TileParts::One,
                    bypass_roi,
                    ht_roi,
                    roi: roi.is_some(),
                })
            },
        )
}
