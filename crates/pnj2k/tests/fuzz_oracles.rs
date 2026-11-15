//! Runs the region and extension fuzz oracles on reproducible inputs in CI.

#[path = "../../../fuzz/fuzz_targets/extend_check.rs"]
mod extend_check;
#[expect(
    clippy::float_cmp,
    reason = "a region gives the very samples the whole image does, so they are compared exactly"
)]
#[path = "../../../fuzz/fuzz_targets/region_check.rs"]
mod region_check;

use pnj2k::{
    Codestream, ComponentRef, Components, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef,
    Layer, Markers, Mode,
};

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

/// A prefix that ends where a packet begins does not say whether an SOP
/// marker segment begins the packet. Where the packet's header is packed
/// elsewhere and says the packet is empty, the packet is read from the
/// prefix as it stands; a longer prefix may hold its marker segment, and
/// reads it again. Found by the extension fuzz target with headers packed
/// in the main header: the packets after such a one were read from where
/// the shorter prefix ended, the marker segments between taken for their
/// data.
#[test]
fn a_prefix_that_ends_before_an_sop_marker_segment_is_read_again() {
    let (w, h) = (96u32, 64u32);
    let pixels: Vec<u8> = (0..w * h * 3)
        .map(|n| ((n * 31) ^ ((n >> 5) * 7)) as u8)
        .collect();
    for packed in [Markers::PPM, Markers::PPT, Markers::NONE] {
        // First layers so small that most of their packets are empty.
        let bytes = Encoder::new(
            EncodeParams::builder()
                .levels(3)
                .code_blocks(16, 16)
                .markers(packed | Markers::SOP)
                .layers(&[Layer::Bytes(900), Layer::Bytes(2500), Layer::Bytes(9000)])
                .build()
                .unwrap(),
        )
        .encode(&ImageRef::new(&pixels, w, h, (w * 3) as usize, 3))
        .unwrap();
        let fresh = Codestream::parse(&bytes, Mode::Lenient).unwrap();
        let request = DecodeRequest::new();
        let whole = Decoder::new().decode(&fresh, &bytes, &request).unwrap();
        let markers: Vec<usize> = (0..bytes.len() - 5)
            .filter(|&i| bytes[i..i + 4] == [0xFF, 0x91, 0, 4])
            .collect();
        assert!(markers.len() > 30, "{packed:?}: {}", markers.len());
        let mut cuts = 0;
        for &at in &markers {
            // Before the marker segment, inside it and after it.
            for cut in [at, at + 1, at + 5, at + 6] {
                let at = format!("{packed:?}, cut at {cut}, a marker segment at {at}");
                let prefix = &bytes[..cut];
                let Ok(mut extended) = Codestream::parse(prefix, Mode::Lenient) else {
                    continue;
                };
                // The prefix's packets, read as far as it holds them.
                extended.extend(prefix).unwrap();
                let held = extended.reach(prefix).unwrap();
                let again = Codestream::parse(prefix, Mode::Lenient).unwrap();
                assert_eq!(held, again.reach(prefix).unwrap(), "{at}");
                extended.extend(&bytes).unwrap();
                let image = Decoder::new().decode(&extended, &bytes, &request).unwrap();
                assert_eq!(image, whole, "{at}");
                assert_eq!(
                    extended.reach(&bytes).unwrap(),
                    fresh.reach(&bytes).unwrap(),
                    "{at}"
                );
                cuts += 1;
            }
        }
        assert!(cuts > 100, "{packed:?}: {cuts}");
    }
}
