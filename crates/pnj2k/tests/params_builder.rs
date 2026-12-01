//! Encoding parameters, checked when they are built.

use pnj2k::{
    EncodeParams, Error, Progression,
    encode::{
        ComponentParams, EncodeParamsBuilder, Layer, Markers, ProgressionChange, Quantisation, Roi,
        Tiles,
    },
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
