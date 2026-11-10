//! The components a decode request names by a range of any kind.

use std::ops::Bound;

use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

/// A lossless codestream of four components, component `c`'s samples all
/// `10 * (c + 1)`.
fn four_components() -> Vec<u8> {
    let pixels: Vec<u8> = (0..8 * 8).flat_map(|_| [10, 20, 30, 40]).collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .build()
        .unwrap();
    Encoder::new(params)
        .encode(&ImageRef::new(&pixels, 8, 8, 8 * 4, 4))
        .unwrap()
}

/// The first sample of each plane a decode of `req` gives.
fn decoded(bytes: &[u8], req: &DecodeRequest<'_>) -> Result<Vec<i64>, Error> {
    let cs = Codestream::parse(bytes, Mode::Strict)?;
    let planes = Decoder::new().decode_planes(&cs, bytes, req)?;
    Ok(planes.planes().iter().map(|p| p.get(0, 0)).collect())
}

#[test]
fn open_and_inclusive_ranges_name_the_components_between_their_bounds() {
    let bytes = four_components();
    let req = DecodeRequest::new;
    for (range, want) in [
        (req().components(1..3), &[20, 30][..]),
        (req().components(1..=2), &[20, 30]),
        (req().components(2..), &[30, 40]),
        (req().components(..2), &[10, 20]),
        (req().components(..=0), &[10]),
        (req().components(..), &[10, 20, 30, 40]),
        (
            req().components((Bound::Excluded(0), Bound::Included(3))),
            &[20, 30, 40],
        ),
    ] {
        assert_eq!(decoded(&bytes, &range).unwrap(), want, "{range:?}");
    }
}

#[test]
fn ranges_that_are_empty_or_past_the_image_are_refused() {
    let bytes = four_components();
    let req = DecodeRequest::new;
    #[expect(
        clippy::reversed_empty_ranges,
        reason = "an empty range is what the request must refuse"
    )]
    let backwards = req().components(3..=1);
    for range in [
        req().components(4..),
        req().components(2..2),
        backwards,
        req().components(..=4),
        req().components(0..5),
        req().components(..=u16::MAX),
        req().components((Bound::Excluded(u16::MAX), Bound::Unbounded)),
        req().components((Bound::Excluded(3), Bound::Unbounded)),
    ] {
        assert!(
            matches!(decoded(&bytes, &range), Err(Error::InvalidRequest(_))),
            "{range:?}"
        );
    }
}
