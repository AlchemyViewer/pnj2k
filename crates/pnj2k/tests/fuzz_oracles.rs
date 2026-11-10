//! Runs the region and extension fuzz oracles on reproducible inputs in CI.

#[path = "../../../fuzz/fuzz_targets/extend_check.rs"]
mod extend_check;
#[expect(
    clippy::float_cmp,
    reason = "a region gives the very samples the whole image does, so they are compared exactly"
)]
#[path = "../../../fuzz/fuzz_targets/region_check.rs"]
mod region_check;

use pnj2k::{ComponentRef, Components, EncodeParams, Encoder, ImageRef, Layer};

fn check(bytes: &[u8]) {
    for [a, b] in [[0, 255], [127, 255], [254, 255], [255, 255]] {
        for mode in [0, 4, 8, 16, 24, 48] {
            let mut input = vec![a, b, mode];
            input.extend_from_slice(bytes);
            extend_check::check(&input);
        }
    }
    for mode in [0, 1, 8, 16, 17, 24] {
        for cut in [127, 254, 255] {
            for region in [
                [0, 0, 255, 255],
                [0, 0, 1, 1],
                [127, 127, 100, 100],
                [255, 255, 255, 255],
                [0, 0, 0, 255],
            ] {
                let mut input = vec![mode, cut];
                input.extend_from_slice(&region);
                input.push(2);
                input.extend_from_slice(bytes);
                region_check::check(&input);
            }
        }
    }
}

#[test]
fn fuzz_oracles_cover_full_truncated_and_damaged_codestreams() {
    let pixels: Vec<u8> = (0..32 * 24).map(|n| (n * 37) as u8).collect();
    let mut bytes = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .levels(2)
            .code_blocks(8, 8)
            .layers(&[Layer::Bytes(250), Layer::All])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 32, 24, 32, 1))
    .unwrap();
    check(&bytes);
    let end = bytes.len();
    bytes[end - 5..end - 2].fill(255);
    check(&bytes);
}

#[test]
fn region_oracle_checks_empty_subsampled_regions() {
    let first = [30u8; 4 * 4];
    let second = [90u8; 2 * 2];
    let components = [
        ComponentRef::new(&first[..], 4, 4, 4).subsampling(2, 2),
        ComponentRef::new(&second[..], 2, 2, 2).subsampling(3, 3),
    ];
    let bytes = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .levels(1)
            .build()
            .unwrap(),
    )
    .encode_components(&Components::new(8, 8, &components).offset(1, 1))
    .unwrap();
    check(&bytes);
}
