//! Encoding parameters, checked when they are built.

use pnj2k::{
    Codestream, EncodeParams, Encoder, Error, ImageRef, Mode, Progression,
    encode::{
        BlockStyle, ComponentParams, EncodeParamsBuilder, Layer, Markers, Profile,
        ProgressionChange, Quantisation, Roi, Tiles,
    },
    jp2::{Colour, ComponentMapping, Jp2, Palette},
};

#[test]
fn a_builder_starts_from_the_parameters_it_is_made_of() {
    let part1 = EncodeParams::new();
    let second_life = EncodeParams::second_life();
    assert_ne!(part1, second_life);
    assert_eq!(EncodeParams::builder().build().unwrap(), part1);
    assert_eq!(part1.clone().into_builder().build().unwrap(), part1);
    assert_eq!(
        second_life.clone().into_builder().build().unwrap(),
        second_life
    );
    // What is set stays set through another builder, and the rest is the
    // preset's.
    let lossless = second_life
        .clone()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    assert_ne!(lossless, second_life);
    assert_eq!(
        lossless.into_builder().reversible(false).build().unwrap(),
        second_life
    );
}

/// Each with what its refusal names.
#[test]
fn a_parameter_out_of_its_range_is_refused_by_the_build() {
    let b = EncodeParams::builder;
    let empty = ProgressionChange::new(Progression::Lrcp, 0..0, 0..1, 1);
    let cases: Vec<(&str, EncodeParamsBuilder)> = vec![
        ("tiles of 0x8", b().tiles(Tiles::new(0, 8))),
        ("33 decomposition levels", b().levels(33)),
        ("code-blocks of 64x128", b().code_blocks(64, 128)),
        ("code-blocks of 3x4", b().code_blocks(3, 4)),
        ("precinct exponents (16, 1)", b().precincts(&[(16, 1)])),
        ("at resolution 1", b().precincts(&[(1, 1), (0, 1)])),
        (
            "quantisation step 0",
            b().quantisation(Quantisation::new().step(0.0)),
        ),
        (
            "8 guard bits",
            b().quantisation(Quantisation::new().guard_bits(8)),
        ),
        (
            "component 2's 40 decomposition levels",
            b().component(2, ComponentParams::new().levels(40)),
        ),
        ("0 quality layers", b().layers(&[])),
        (
            "layer 1's target",
            b().layers(&[Layer::All, Layer::Slope(f64::NAN)]),
        ),
        ("a rate of 0", b().rate(0.0)),
        ("progression change 0", b().progression_changes(&[empty])),
        (
            "packed packet headers in both",
            b().markers(Markers::PPM | Markers::PPT),
        ),
        ("a quality cap of -1", b().quality_cap(Some(-1.0))),
        ("a weighting strength of 2", b().weighting_strength(2.0)),
        ("an alpha weight of 0", b().alpha_weight(0.0)),
        ("comment 1", b().comment("fine").comment("\u{65e5}\u{672c}")),
        (
            "mask of 3 values for 2x2",
            b().roi(Roi::new().mask(2, 2, vec![true; 3])),
        ),
    ];
    for (what, params) in cases {
        match params.build() {
            Err(Error::InvalidParameter(message)) => {
                assert!(message.contains(what), "{what}: {message}");
            }
            other => panic!("{what}: {other:?}"),
        }
    }
}

/// What no image could be encoded with, though each value is in its range,
/// is refused by the build too, naming what it is.
#[test]
fn parameters_no_image_can_take_are_refused_by_the_build() {
    let b = EncodeParams::builder;
    let zero = || b().profile(Profile::Zero);
    let palette = |columns: &[(u8, bool)], values: &[i64], mapping: &[ComponentMapping]| {
        b().jp2(Jp2::new().palette(Palette::new(columns, values.to_vec()), mapping))
    };
    let one = [ComponentMapping::palette(0, 0)];
    let luma = Colour::Parameterised {
        primaries: 1,
        transfer: 13,
        matrix: 0,
        full_range: true,
    };
    let late = ProgressionChange::new(Progression::Lrcp, 1..33, 0..1, 1);
    let cases: Vec<(&str, EncodeParamsBuilder)> = vec![
        ("a resize to 0x8", b().resize(0, 8)),
        ("a resize to 8x32769", b().resize(8, 32_769)),
        // The last pair given repeats.
        (
            "component 0's precinct exponents (0, 0) at resolution 1",
            b().precincts(&[(0, 0)]),
        ),
        (
            "component 0's precinct exponents (0, 3)",
            b().precincts(&[(0, 3)]),
        ),
        (
            "component 2's precinct exponents (0, 0)",
            b().component(2, ComponentParams::new().precincts(&[(0, 0)])),
        ),
        // Of the image's, which the component before it takes.
        (
            "component 0's precinct exponents (0, 0)",
            b().precincts(&[(0, 0)])
                .component(1, ComponentParams::new().levels(0)),
        ),
        (
            "Profile 0: component 0's code-blocks of 16x16",
            zero().code_blocks(16, 16),
        ),
        (
            "Profile 1: component 3's code-blocks of 128x8",
            b().profile(Profile::One)
                .component(3, ComponentParams::new().code_blocks(128, 8)),
        ),
        (
            "Profile 0: component 0's bypass",
            zero().block_style(BlockStyle::BYPASS),
        ),
        (
            "Profile 0: packed packet headers",
            zero().markers(Markers::PPT),
        ),
        (
            "Profile 0: a first progression change",
            zero().progression_changes(&[late]),
        ),
        ("a palette of 0 values", palette(&[], &[], &one)),
        (
            "palette column 0 holding 300",
            palette(&[(8, false)], &[0, 300], &one),
        ),
        (
            "palette column 0 of 39 bits",
            palette(&[(39, false)], &[0], &one),
        ),
        (
            "a palette without a component mapping",
            palette(&[(8, false)], &[0], &[]),
        ),
        (
            "through palette column 1 of 1",
            palette(&[(8, false)], &[0], &[ComponentMapping::palette(0, 1)]),
        ),
        (
            "a parameterised colour specification",
            b().jp2(Jp2::new().colour(luma.clone())),
        ),
    ];
    for (what, params) in cases {
        match params.build() {
            Err(Error::InvalidParameter(message)) => {
                assert!(message.contains(what), "{what}: {message}");
            }
            other => panic!("{what}: {other:?}"),
        }
    }

    // Beside each, what an image can take still builds, and encodes.
    let grey = [9u8; 64 * 64];
    let none = ComponentParams::new().levels(0);
    for (what, params) in [
        ("a resize", b().resize(32, 8)),
        (
            "precincts of a sample at the one resolution",
            b().precincts(&[(0, 0)]).levels(0),
        ),
        (
            "the image's precincts, which its one component does not take",
            b().precincts(&[(0, 0)]).component(0, none),
        ),
        ("a profile's code-blocks", zero().code_blocks(32, 32)),
        (
            "bypass under Profile 1",
            b().profile(Profile::One).block_style(BlockStyle::BYPASS),
        ),
        ("a palette", palette(&[(8, false)], &[0; 10], &one)),
        (
            "a parameterised colour in a JPH file",
            b().block_style(BlockStyle::HT).jp2(Jp2::new().colour(luma)),
        ),
    ] {
        let params = params.build().unwrap_or_else(|e| panic!("{what}: {e}"));
        let image = ImageRef::new(&grey, 64, 64, 64, 1);
        if let Err(e) = Encoder::new(params).encode(&image) {
            panic!("{what}: {e}");
        }
    }
}

/// What an image has of components decides whether some parameters can be
/// met: an image that takes none of a fault is encoded, and one that does is
/// refused when it is encoded, naming it. Such parameters build.
#[test]
fn what_some_image_can_take_is_built_and_checked_with_each_image() {
    let b = EncodeParams::builder;
    let zero = || b().profile(Profile::Zero);
    let drop = |b: EncodeParamsBuilder| b.drop_opaque_alpha(true);
    let own = ComponentParams::new;
    let alone = ProgressionChange::new(Progression::Lrcp, 0..6, 3..4, 1);
    let srgb = Colour::Parameterised {
        primaries: 1,
        transfer: 13,
        matrix: 0,
        full_range: true,
    };
    // An image of so many channels, and whether the last is opaque.
    let image = |channels: u8, opaque: bool| {
        let n = usize::from(channels);
        let mut px: Vec<u8> = (0..64 * 64 * n).map(|i| (i * 31 % 251) as u8).collect();
        if opaque {
            px.iter_mut().skip(n - 1).step_by(n).for_each(|a| *a = 255);
        }
        px
    };
    let opaque_rgba = (4, true);
    for (what, takes, refuses, params) in [
        // Past the last component with parameters of its own, each takes
        // the image's.
        (
            "component 1's precinct exponents (0, 0) at resolution 1",
            (1, false),
            (2, false),
            b().precincts(&[(0, 0)]).component(0, own().levels(0)),
        ),
        (
            "Profile 1: component 1's code-blocks of 128x32",
            (1, false),
            (3, false),
            b().profile(Profile::One)
                .code_blocks(128, 32)
                .component(0, own().code_blocks(64, 64)),
        ),
        (
            "Profile 0: component 1's code-blocks of 16x16",
            (1, false),
            (3, false),
            zero()
                .code_blocks(16, 16)
                .component(0, own().code_blocks(32, 32)),
        ),
        (
            "Profile 0: component 1's bypass",
            (1, false),
            (2, false),
            zero()
                .block_style(BlockStyle::BYPASS)
                .component(0, own().block_style(BlockStyle::NONE)),
        ),
        // One of them may be what makes the file a JPH file.
        (
            "a parameterised colour specification",
            (3, false),
            (1, false),
            b().block_style(BlockStyle::HT)
                .component(0, own().block_style(BlockStyle::NONE))
                .jp2(Jp2::new().colour(srgb)),
        ),
        // What is said of an alpha goes with it where it is dropped.
        (
            "Profile 0: component 3's code-blocks of 16x16",
            opaque_rgba,
            (4, false),
            drop(zero()).component(3, own().code_blocks(16, 16)),
        ),
        (
            "component 1's precinct exponents (0, 0) at resolution 1",
            (2, true),
            (2, false),
            drop(b()).component(1, own().precincts(&[(0, 0)])),
        ),
        (
            "Profile 0: a first progression change",
            opaque_rgba,
            (4, false),
            drop(zero()).progression_changes(&[alone]),
        ),
    ] {
        let params = params.build().unwrap_or_else(|e| panic!("{what}: {e}"));
        let mut encoder = Encoder::new(params);
        let mut encode = |(n, opaque): (u8, bool)| {
            let px = image(n, opaque);
            encoder.encode(&ImageRef::new(&px, 64, 64, 64 * usize::from(n), n))
        };
        let bytes = encode(takes).unwrap_or_else(|e| panic!("{what}: {e}"));
        Codestream::parse(&bytes, Mode::Strict).unwrap_or_else(|e| panic!("{what}: {e}"));
        match encode(refuses) {
            Err(Error::InvalidParameter(message)) => {
                assert!(message.contains(what), "{what}: {message}");
            }
            other => panic!("{what}: {:?}", other.map(|b| b.len())),
        }
    }
}

/// The build allows for an alpha dropped only where one can be: not of
/// another component, nor where nothing is dropped, nor where a JP2 file's
/// palette takes it for indices.
#[test]
fn what_is_said_of_an_alpha_never_dropped_is_refused_by_the_build() {
    let b = || EncodeParams::builder().profile(Profile::Zero);
    let small = ComponentParams::new().code_blocks(16, 16);
    // A palette looks component 3 up, whose samples are then indices.
    let palette = Palette::new(&[(8, false)], vec![0; 256]);
    let looked_up = Jp2::new().palette(palette, &[ComponentMapping::palette(3, 0)]);
    for (what, params) in [
        (
            "component 3",
            b().drop_opaque_alpha(false).component(3, small.clone()),
        ),
        (
            "component 2",
            b().drop_opaque_alpha(true).component(2, small.clone()),
        ),
        (
            "component 4",
            b().drop_opaque_alpha(true).component(4, small.clone()),
        ),
        (
            "component 3",
            b().drop_opaque_alpha(true)
                .component(3, small)
                .jp2(looked_up),
        ),
    ] {
        match params.build() {
            Err(Error::InvalidParameter(message)) => {
                assert!(message.contains(what), "{what}: {message}");
            }
            other => panic!("{what}: {other:?}"),
        }
    }
}
