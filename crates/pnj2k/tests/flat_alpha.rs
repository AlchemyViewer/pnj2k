//! An alpha's transparent and opaque areas come back 0 and 255 from a
//! decode at its defaults, as floating point gives them.
//!
//! Fixed point's error is under a code value, but over a flat area it is
//! alike from sample to sample, and a mask's cutoff and a check for opacity
//! decide on just 0 and 255. Before the alpha ran in floating point, the
//! default decode turned 62 of the transparent image's 1,024 alpha samples
//! into 1, and 15 of the half-transparent one's.

use pnj2k::decode::ScopedThreads;
use pnj2k::encode::Quantisation;
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

const SIZE: u32 = 32;

/// White, `channels` to a pixel, the last of them alpha: 255 in the columns
/// `opaque` takes, 0 elsewhere.
fn image(channels: u8, opaque: impl Fn(u32) -> bool) -> Vec<u8> {
    let mut px = Vec::new();
    for _ in 0..SIZE {
        for x in 0..SIZE {
            px.extend(std::iter::repeat_n(255, usize::from(channels) - 1));
            px.push(if opaque(x) { 255 } else { 0 });
        }
    }
    px
}

/// The image in Second Life's preset, irreversible, at `step` where one is
/// given.
fn encode(px: &[u8], channels: u8, step: Option<f64>) -> Vec<u8> {
    let mut params = EncodeParams::second_life().into_builder();
    if let Some(step) = step {
        params = params.quantisation(Quantisation::new().step(step));
    }
    let image = ImageRef::new(
        px,
        SIZE,
        SIZE,
        (SIZE * u32::from(channels)) as usize,
        channels,
    );
    Encoder::new(params.build().unwrap())
        .encode(&image)
        .unwrap()
}

/// Every `n`th sample from the `k`th.
fn channel(samples: &[u8], n: usize, k: usize) -> Vec<u8> {
    samples.iter().skip(k).step_by(n).copied().collect()
}

/// The codestream's alpha is the image's in every decode of it that gives
/// one: of every channel at the defaults, in floating point and on four
/// threads; of a region; of components that leave out the colour
/// transform's first, or are the alpha and the one before it, or the alpha
/// alone; and as an integer plane.
fn check(bytes: &[u8], px: &[u8], channels: u8, what: &str) {
    let n = usize::from(channels);
    let alpha = channel(px, n, n - 1);
    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
    assert_eq!(
        usize::from(cs.info().components),
        n,
        "{what}: the alpha is coded"
    );
    let mut d = Decoder::new();
    let decode = |d: &mut Decoder, req: &DecodeRequest<'_>| -> Vec<u8> {
        d.decode(&cs, bytes, req).unwrap().as_u8().unwrap().to_vec()
    };
    let plain = decode(&mut d, &DecodeRequest::new());
    assert_eq!(channel(&plain, n, n - 1), alpha, "{what}: at the defaults");
    let float = decode(&mut d, &DecodeRequest::new().fixed_point(false));
    assert_eq!(
        channel(&float, n, n - 1),
        alpha,
        "{what}: in floating point"
    );
    let threads = ScopedThreads::new(4);
    let threaded = decode(&mut d, &DecodeRequest::new().parallel_in(&threads));
    assert_eq!(threaded, plain, "{what}: on four threads");

    let region = decode(&mut d, &DecodeRequest::new().region(8, 4, 16, 20));
    let want: Vec<u8> = (4..24)
        .flat_map(|y| (8..24).map(move |x| (y * SIZE + x) as usize))
        .map(|i| alpha[i])
        .collect();
    assert_eq!(channel(&region, n, n - 1), want, "{what}: a region");

    let last = cs.info().components - 1;
    let mut parts = vec![(last, last + 1)];
    if n == 4 {
        parts.extend([(1, 4), (2, 4)]);
    }
    for (start, end) in parts {
        let got = decode(&mut d, &DecodeRequest::new().components(start..end));
        let k = usize::from(end - start);
        assert_eq!(
            channel(&got, k, k - 1),
            alpha,
            "{what}: components {start}..{end}"
        );
    }

    let planes = d.decode_planes(&cs, bytes, &DecodeRequest::new()).unwrap();
    let plane = planes.planes()[n - 1].as_i32().unwrap();
    let plane: Vec<u8> = plane.iter().map(|&v| v as u8).collect();
    assert_eq!(plane, alpha, "{what}: an integer plane");
}

/// A transparent image at a coarse step, as the Second Life texture that
/// showed this was coded: white, and its alpha 0 everywhere.
#[test]
fn a_transparent_area_stays_transparent() {
    for channels in [2, 4] {
        let px = image(channels, |_| false);
        let bytes = encode(&px, channels, Some(1.0 / 8.0));
        check(&bytes, &px, channels, &format!("{channels} channels"));
    }
}

/// Transparent on the left and opaque on the right, at the preset's step.
#[test]
fn an_edge_keeps_its_transparent_and_opaque_sides() {
    for channels in [2, 4] {
        let px = image(channels, |x| x >= SIZE / 2);
        let bytes = encode(&px, channels, None);
        check(&bytes, &px, channels, &format!("{channels} channels"));
    }
}
