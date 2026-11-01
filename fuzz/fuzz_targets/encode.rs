//! Encoding any image never panics, and gives a codestream that parses and
//! decodes in strict mode at every discard, whose layers end where the
//! encoder says and hold what their prefixes reach; a lossless encode
//! decodes to the image exactly.
//!
//! The input's first five bytes choose the image and the encode: width and
//! height (1 to 128), channels (1 to 5), and flags for the wavelet, the
//! content, the weighting, packet lengths, filling under transparency,
//! flipped rows, the quality cap and a resize. The rest are the samples,
//! repeated to fill the image.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{
    Codestream, Content, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode,
    PixelFormat, Weighting,
};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [w, h, c, f, g, samples @ ..] = input else {
        return;
    };
    if samples.is_empty() {
        return;
    }
    let (w, h) = (u32::from(w & 127) + 1, u32::from(h & 127) + 1);
    let channels = c % 5 + 1;
    let n = (w * h) as usize * usize::from(channels);
    let px: Vec<u8> = samples.iter().copied().cycle().take(n).collect();
    let reversible = f & 1 != 0;
    let content = [Content::Colour, Content::Data, Content::Normal][usize::from(f >> 1 & 3) % 3];
    let weighting = match f >> 3 & 3 {
        0 => Weighting::Off,
        1 => Weighting::Chroma,
        _ => Weighting::Distance(f32::from(g >> 4) * 8.0 + 4.0),
    };
    let resize = (g & 3 == 3).then(|| (u32::from(g >> 2 & 15) + 1, u32::from(g >> 4) + 1));
    let mut params = EncodeParams::second_life()
        .reversible(reversible)
        .content(content)
        .weighting(weighting)
        .packet_lengths(f & 32 != 0)
        .fill_transparent(f & 64 != 0)
        .flip_rows(f & 128 != 0)
        .comment("fuzz");
    if g & 4 != 0 {
        params = params.quality_cap(None);
    }
    if let Some((rw, rh)) = resize {
        params = params.resize(rw, rh);
    }
    let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
    let mut encoder = Encoder::new(params);
    let bytes = encoder.encode(&image).expect("a valid image encodes");
    let report = encoder.report().clone();
    assert_eq!(*report.ends.last().unwrap() as usize, bytes.len());
    let cs = Codestream::parse(&bytes, Mode::Strict).expect("parses strictly");
    let info = cs.info();
    assert_eq!(info.levels, 5);
    assert_eq!(usize::from(info.layers), report.targets.len());
    let comps = cs.components().len().min(4) as u16;
    let format = PixelFormat::from_channels(usize::from(comps), 8).unwrap();
    let mut decoder = Decoder::new();
    for reduce in 0..=5 {
        let req = DecodeRequest::new()
            .reduce(reduce)
            .components(0..comps)
            .format(format);
        decoder.decode(&cs, &bytes, &req).expect("decodes strictly");
    }
    // Each layer's prefix holds that layer whole.
    for (l, &end) in report.ends.iter().enumerate() {
        let prefix = &bytes[..end as usize];
        let cut = Codestream::parse(prefix, Mode::Lenient).expect("a prefix parses");
        let reach = cut.reach(prefix).expect("a prefix reaches");
        assert!(usize::from(reach.layers(0).unwrap_or(0)) > l);
    }
    // A lossless encode of the image as given decodes to it exactly, an
    // opaque alpha aside, which is dropped.
    if reversible && resize.is_none() && f & 64 == 0 && channels <= 4 {
        let planes = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .expect("decodes to planes");
        let coded = planes.planes().len();
        for y in 0..h {
            let row = if f & 128 != 0 { h - 1 - y } else { y };
            for x in 0..w {
                for (k, plane) in planes.planes().iter().enumerate().take(coded) {
                    let want = px[((row * w + x) * u32::from(channels)) as usize + k];
                    assert_eq!(plane.get(x, y), i64::from(want));
                }
            }
        }
    }
});
