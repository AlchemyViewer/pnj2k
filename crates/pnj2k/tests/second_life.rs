//! The Second Life preset's codestreams stay byte for byte what they were.
//!
//! Every Second Life viewer and the upload service see these bytes, and
//! the preset was verified in world as it is, so a change anywhere in the
//! encoder must leave them alone. Each case encodes a generated image with
//! `EncodeParams::second_life()` and some of its levers, and its length and
//! 64-bit FNV-1a digest are held to those the preset gave when it was
//! verified.
//!
//! With `PNJ2K_SECOND_LIFE_RECORD` set, the test prints the table instead
//! of checking it.
//!
//! An encode spread over threads is held to the same table: the bytes do
//! not turn on where an encode runs.

use pnj2k::{
    EncodeParams, Encoder, ImageRef,
    encode::{Content, EncodeParamsBuilder, Executor, Markers, ScopedThreads, Weighting},
};

/// What a generated image's last channel holds, when it has 2 or 4.
#[derive(Clone, Copy)]
enum Alpha {
    /// 255 everywhere, which the preset drops.
    Opaque,
    /// A soft gradient.
    Varied,
    /// Fully transparent and opaque areas with an edge between.
    Cutout,
}

/// A generated image: gradients, edges and noise, each channel different.
fn image(w: u32, h: u32, channels: u8, alpha: Alpha, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(7);
    let mut out = Vec::with_capacity((w * h * u32::from(channels)) as usize);
    let has_alpha = channels == 2 || channels == 4;
    for y in 0..h {
        for x in 0..w {
            for c in 0..u32::from(channels) {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let noise = (s >> 24) as i32 % 11 - 5;
                let (xi, yi, ci) = (x as i32, y as i32, c as i32);
                let v = if has_alpha && c + 1 == u32::from(channels) {
                    match alpha {
                        Alpha::Opaque => 255,
                        Alpha::Varied => (xi * 255 / w.max(2) as i32 + yi) % 256,
                        Alpha::Cutout => {
                            if (xi - w as i32 / 2).pow(2) + (yi - h as i32 / 2).pow(2)
                                < (w.min(h) as i32 / 3).pow(2)
                            {
                                255
                            } else {
                                0
                            }
                        }
                    }
                } else {
                    let span = (w.max(h) / 3 + 1) as i32;
                    let grad = (xi * (50 + 25 * ci) + yi * (80 - 15 * ci)).abs() / span;
                    let edge = if (xi / 9 + yi / 13 + ci) % 4 == 0 {
                        70
                    } else {
                        0
                    };
                    let ring = ((xi * xi + yi * yi) / (span + 3)) % 40;
                    30 + grad % 140 + edge + ring + noise
                };
                out.push(v.clamp(0, 255) as u8);
            }
        }
    }
    out
}

/// One encode: a name, an image and the preset's parameters for it.
struct Case {
    name: String,
    w: u32,
    h: u32,
    channels: u8,
    alpha: Alpha,
    params: EncodeParams,
}

fn case(
    name: impl Into<String>,
    (w, h): (u32, u32),
    channels: u8,
    alpha: Alpha,
    params: EncodeParamsBuilder,
) -> Case {
    Case {
        name: name.into(),
        w,
        h,
        channels,
        alpha,
        params: params.build().unwrap(),
    }
}

fn content_name(c: Content) -> &'static str {
    match c {
        Content::Colour => "colour",
        Content::Data => "data",
        Content::Normal => "normal",
        _ => "other",
    }
}

fn cases() -> Vec<Case> {
    let sl = || EncodeParams::second_life().into_builder();
    let mut out = Vec::new();
    let contents = [Content::Colour, Content::Data, Content::Normal];
    // Small images, where the layers are mostly headers: every channel
    // count, content and wavelet.
    for size in [
        (1, 1),
        (2, 3),
        (4, 4),
        (7, 5),
        (16, 16),
        (31, 17),
        (64, 64),
        (65, 33),
    ] {
        for channels in 1..=5 {
            for content in contents {
                for reversible in [false, true] {
                    out.push(case(
                        format!(
                            "{}x{} c{channels} {} {}",
                            size.0,
                            size.1,
                            content_name(content),
                            if reversible { "lossless" } else { "lossy" }
                        ),
                        size,
                        channels,
                        Alpha::Varied,
                        sl().content(content).reversible(reversible),
                    ));
                }
            }
        }
    }
    // Middling images: a lossless normal map past 64x64 is told apart by
    // its estimate.
    for size in [(128, 96), (200, 137)] {
        for channels in [1, 3, 4] {
            for content in contents {
                for reversible in [false, true] {
                    out.push(case(
                        format!(
                            "{}x{} c{channels} {} {}",
                            size.0,
                            size.1,
                            content_name(content),
                            if reversible { "lossless" } else { "lossy" }
                        ),
                        size,
                        channels,
                        Alpha::Varied,
                        sl().content(content).reversible(reversible),
                    ));
                }
            }
        }
    }
    // Large enough that the last layer's budget bounds the passes coded.
    for channels in [3, 4] {
        for reversible in [false, true] {
            out.push(case(
                format!(
                    "512x512 c{channels} {}",
                    if reversible { "lossless" } else { "lossy" }
                ),
                (512, 512),
                channels,
                Alpha::Varied,
                sl().reversible(reversible),
            ));
        }
    }
    out.push(case(
        "1024x512 c4 lossy",
        (1024, 512),
        4,
        Alpha::Cutout,
        sl(),
    ));
    // Alpha: an opaque one is dropped; under transparency, filled on
    // request.
    for (size, channels) in [((64, 64), 4), ((200, 137), 4), ((65, 33), 2)] {
        for reversible in [false, true] {
            let tag = if reversible { "lossless" } else { "lossy" };
            let n = format!("{}x{} c{channels}", size.0, size.1);
            out.push(case(
                format!("{n} opaque {tag}"),
                size,
                channels,
                Alpha::Opaque,
                sl().reversible(reversible),
            ));
            out.push(case(
                format!("{n} cutout {tag}"),
                size,
                channels,
                Alpha::Cutout,
                sl().reversible(reversible),
            ));
            out.push(case(
                format!("{n} cutout filled {tag}"),
                size,
                channels,
                Alpha::Cutout,
                sl().reversible(reversible).fill_transparent(true),
            ));
        }
    }
    // The other levers, each alone and some together.
    let levers: Vec<(&str, EncodeParamsBuilder)> = vec![
        ("plt", sl().markers(Markers::PLT)),
        ("plt lossless", sl().markers(Markers::PLT).reversible(true)),
        ("comment", sl().comment("Second Life upload, été")),
        ("comment bytes", sl().comment_bytes(b"\x00\x01binary\xff")),
        ("flipped", sl().flip_rows(true)),
        ("no cap", sl().quality_cap(None)),
        ("cap 2", sl().quality_cap(Some(2.0))),
        ("cap 0", sl().quality_cap(Some(0.0))),
        ("weighting off", sl().weighting(Weighting::Off)),
        ("weighting chroma", sl().weighting(Weighting::Chroma)),
        ("weighting far", sl().weighting(Weighting::Distance(52.0))),
        ("weighting 5", sl().weighting(Weighting::Distance(5.0))),
        ("rate 0.02", sl().rate(0.02)),
        ("rate 0.5", sl().rate(0.5)),
        ("rate 1", sl().rate(1.0).quality_cap(None)),
        ("resize down", sl().resize(64, 32)),
        ("resize up", sl().resize(256, 256)),
        (
            "resize down normal",
            sl().resize(128, 64).content(Content::Normal),
        ),
        (
            "resize down data lossless",
            sl().resize(128, 128)
                .content(Content::Data)
                .reversible(true),
        ),
        (
            "everything",
            sl().markers(Markers::PLT)
                .comment("all")
                .flip_rows(true)
                .weighting(Weighting::Chroma)
                .rate(0.25)
                .quality_cap(Some(1.0))
                .resize(128, 128)
                .fill_transparent(true),
        ),
    ];
    for (name, params) in levers {
        out.push(case(
            format!("200x137 c4 {name}"),
            (200, 137),
            4,
            Alpha::Cutout,
            params,
        ));
    }
    out
}

/// 64-bit FNV-1a.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[test]
fn second_life_codestreams_are_unchanged() {
    unchanged(None);
}

/// Spread over threads, the preset's codestreams are the same bytes: on
/// threads started for each encode, three and then as many as sixteen, the
/// larger images coded on them and the small ones on the caller's.
#[test]
fn second_life_codestreams_are_unchanged_on_threads() {
    if std::env::var_os("PNJ2K_SECOND_LIFE_RECORD").is_some() {
        return;
    }
    unchanged(Some(&ScopedThreads::new(3)));
    unchanged(Some(&ScopedThreads::new(16)));
}

/// Encodes every case, on `executor`'s threads where one is given, and
/// holds each to its digest, or prints the table where it is being
/// recorded.
fn unchanged(executor: Option<&dyn Executor>) {
    let record = std::env::var_os("PNJ2K_SECOND_LIFE_RECORD").is_some();
    let mut wrong = Vec::new();
    let cases = cases();
    if !record {
        assert_eq!(cases.len(), DIGESTS.len(), "a case for each digest");
    }
    for (i, c) in cases.iter().enumerate() {
        let px = image(c.w, c.h, c.channels, c.alpha, i as u32);
        let img = ImageRef::new(
            &px,
            c.w,
            c.h,
            (c.w * u32::from(c.channels)) as usize,
            c.channels,
        );
        let mut encoder = Encoder::new(c.params.clone());
        let bytes = match executor {
            Some(executor) => encoder.parallel_in(executor).encode(&img),
            None => encoder.encode(&img),
        }
        .unwrap_or_else(|e| panic!("{}: {e}", c.name));
        let got = (bytes.len(), fnv1a(&bytes));
        if record {
            println!("    ({:?}, {}, {:#018x}),", c.name, got.0, got.1);
            continue;
        }
        let (name, len, digest) = DIGESTS[i];
        assert_eq!(name, c.name, "the cases in the digests' order");
        if got != (len, digest) {
            wrong.push(format!(
                "{}: {} bytes {:#018x}, was {len} bytes {digest:#018x}",
                c.name, got.0, got.1
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} changed:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// Each case's name, codestream length and digest, from pnj2k 18385e6: but
/// for 114 lossy cases recorded again since. The preset lost its quality
/// cap, and a cap a caller sets left alpha out; then its weighting went to
/// half strength, with alpha's error counted one and a half times
/// colour's. Then the layers' search came to try the thresholds an
/// estimate from the hulls gives, and for one of those cases, 200x137 with
/// a size, it stops at another threshold within its tolerance.
#[expect(
    clippy::unreadable_literal,
    reason = "a digest is compared whole, never read by its digits"
)]
const DIGESTS: &[(&str, usize, u64)] = &[
    ("1x1 c1 colour lossy", 122, 0x4c28bb335f20b83d),
    ("1x1 c1 colour lossless", 112, 0x1e9cd074b46fb5a3),
    ("1x1 c1 data lossy", 122, 0x97ac5e913bce6d0b),
    ("1x1 c1 data lossless", 112, 0x74b0221e1980e465),
    ("1x1 c1 normal lossy", 122, 0x24d4844729dcaff1),
    ("1x1 c1 normal lossless", 112, 0x8b5c0f1ba40604b5),
    ("1x1 c2 colour lossy", 136, 0x01f8895696c65374),
    ("1x1 c2 colour lossless", 130, 0xe33a86e3e6c1869f),
    ("1x1 c2 data lossy", 136, 0xe1c33a3a6013e2e4),
    ("1x1 c2 data lossless", 129, 0x007996cc9518e9de),
    ("1x1 c2 normal lossy", 136, 0xb86bd80d1b0e6898),
    ("1x1 c2 normal lossless", 130, 0x27768c893e96f422),
    ("1x1 c3 colour lossy", 149, 0x7bc0fb94e7fd4263),
    ("1x1 c3 colour lossless", 149, 0x99df39498de9e221),
    ("1x1 c3 data lossy", 149, 0xde7b49cfd6c16028),
    ("1x1 c3 data lossless", 150, 0x0909ac0d98ea4fe3),
    ("1x1 c3 normal lossy", 149, 0x65b66d18d2e43c9e),
    ("1x1 c3 normal lossless", 149, 0xd39090109f0f9648),
    ("1x1 c4 colour lossy", 165, 0xecd19106c85f1048),
    ("1x1 c4 colour lossless", 167, 0x2e0dcc93f73f7174),
    ("1x1 c4 data lossy", 163, 0x30308a11a6c5a35c),
    ("1x1 c4 data lossless", 166, 0x69d8ab06fa0f355a),
    ("1x1 c4 normal lossy", 163, 0x55e40589b03324f0),
    ("1x1 c4 normal lossless", 167, 0x1fe22f8c022ed6df),
    ("1x1 c5 colour lossy", 175, 0x214663d601782089),
    ("1x1 c5 colour lossless", 187, 0x0e9e5e57fd0fd10d),
    ("1x1 c5 data lossy", 177, 0x25cfc014f4b38b8a),
    ("1x1 c5 data lossless", 187, 0x0b6de4d46520f884),
    ("1x1 c5 normal lossy", 175, 0x1cc17508d904115a),
    ("1x1 c5 normal lossless", 187, 0x4a4f11969beabc6f),
    ("2x3 c1 colour lossy", 133, 0x4d26129014d14a77),
    ("2x3 c1 colour lossless", 124, 0x3302c4b6b549c398),
    ("2x3 c1 data lossy", 135, 0xb39a497b0aff8c00),
    ("2x3 c1 data lossless", 126, 0x47b4abd47bf64788),
    ("2x3 c1 normal lossy", 137, 0xb23af554d534cabf),
    ("2x3 c1 normal lossless", 122, 0x375f8928d0b9bfa7),
    ("2x3 c2 colour lossy", 156, 0x46df8108798534ae),
    ("2x3 c2 colour lossless", 151, 0xb677c1b31c2e28a2),
    ("2x3 c2 data lossy", 154, 0x54933c005faddc74),
    ("2x3 c2 data lossless", 150, 0xe89cafc2449082f0),
    ("2x3 c2 normal lossy", 157, 0x9d1d9a2f156a2d38),
    ("2x3 c2 normal lossless", 150, 0x09e2d742cf34dcbe),
    ("2x3 c3 colour lossy", 184, 0xa206a2aecafe3d5d),
    ("2x3 c3 colour lossless", 181, 0x11a66d46ed553211),
    ("2x3 c3 data lossy", 191, 0x2719d0a5e82dfcae),
    ("2x3 c3 data lossless", 189, 0x87843799ea87eb2a),
    ("2x3 c3 normal lossy", 192, 0xc3618e4f3f5c5c65),
    ("2x3 c3 normal lossless", 184, 0x1d6479c8e0161cb2),
    ("2x3 c4 colour lossy", 209, 0xb3a2a43a265e0fb2),
    ("2x3 c4 colour lossless", 213, 0x6fa69c8606f47079),
    ("2x3 c4 data lossy", 203, 0x6f4ed09317390f94),
    ("2x3 c4 data lossless", 214, 0x8f6e47be6093651b),
    ("2x3 c4 normal lossy", 208, 0xedffcae2132565cc),
    ("2x3 c4 normal lossless", 214, 0xce46bc0f050c6eb2),
    ("2x3 c5 colour lossy", 235, 0xe7f20534e1c7ad35),
    ("2x3 c5 colour lossless", 257, 0x3c9278a2d4fa3d5a),
    ("2x3 c5 data lossy", 237, 0xc7f0dfe1d6bb9d54),
    ("2x3 c5 data lossless", 256, 0x5eae2c2bb41d1ba9),
    ("2x3 c5 normal lossy", 241, 0x6235cd551259e9f5),
    ("2x3 c5 normal lossless", 252, 0x93e375f32a47ff1a),
    ("4x4 c1 colour lossy", 158, 0xf33dc6e22eff9e20),
    ("4x4 c1 colour lossless", 145, 0x3fa69ffe0c103194),
    ("4x4 c1 data lossy", 158, 0xc1f7806af5a86d59),
    ("4x4 c1 data lossless", 146, 0x9606b78dd33b50cd),
    ("4x4 c1 normal lossy", 159, 0xea38e6663398932d),
    ("4x4 c1 normal lossless", 146, 0xb4bb9cb379230cb6),
    ("4x4 c2 colour lossy", 187, 0x99ed4cb64ef442b8),
    ("4x4 c2 colour lossless", 180, 0x7fc4d98196cd20fa),
    ("4x4 c2 data lossy", 186, 0x1d5caefefbe9219d),
    ("4x4 c2 data lossless", 180, 0xd5b35fbd9a69412c),
    ("4x4 c2 normal lossy", 187, 0xcbf82fd913667d84),
    ("4x4 c2 normal lossless", 180, 0xca0b37449da710a1),
    ("4x4 c3 colour lossy", 245, 0x01644c42b906eb14),
    ("4x4 c3 colour lossless", 248, 0x504257d0a9633e9d),
    ("4x4 c3 data lossy", 257, 0x5685fd9669b7d6d8),
    ("4x4 c3 data lossless", 250, 0x8249fa66b4b51220),
    ("4x4 c3 normal lossy", 255, 0x8ec1c6c5ad7b6ecc),
    ("4x4 c3 normal lossless", 245, 0xf2d4326412c706b9),
    ("4x4 c4 colour lossy", 268, 0xeabb98786c8fed63),
    ("4x4 c4 colour lossless", 281, 0xef2387a049c022df),
    ("4x4 c4 data lossy", 283, 0x6db1a3c4be000a32),
    ("4x4 c4 data lossless", 288, 0x11007d595f52cfc4),
    ("4x4 c4 normal lossy", 282, 0xcf50f3e5fdb8d0e0),
    ("4x4 c4 normal lossless", 278, 0xa8d0ad99ebffd859),
    ("4x4 c5 colour lossy", 334, 0x012ef1407fc0fc6b),
    ("4x4 c5 colour lossless", 345, 0x119b4814ba45e566),
    ("4x4 c5 data lossy", 341, 0x466d5c8888b4916e),
    ("4x4 c5 data lossless", 349, 0x8ca15ca34ae4c476),
    ("4x4 c5 normal lossy", 349, 0xb36b05a77ebe3e56),
    ("4x4 c5 normal lossless", 350, 0x455acc4b619166b5),
    ("7x5 c1 colour lossy", 188, 0x7a562971d9e89920),
    ("7x5 c1 colour lossless", 174, 0xdc7f2bd64618468d),
    ("7x5 c1 data lossy", 184, 0xdae4dacd2c966630),
    ("7x5 c1 data lossless", 173, 0xa0c73e38145b3dc5),
    ("7x5 c1 normal lossy", 187, 0x697b651a62e25213),
    ("7x5 c1 normal lossless", 172, 0xba878bf6e8924306),
    ("7x5 c2 colour lossy", 223, 0x967dd0356b63f9de),
    ("7x5 c2 colour lossless", 211, 0x21f04d86e3ce9b2e),
    ("7x5 c2 data lossy", 220, 0x83874f83a6ec351f),
    ("7x5 c2 data lossless", 209, 0xd08c1a905ec2ce54),
    ("7x5 c2 normal lossy", 219, 0x41645c90bfccca02),
    ("7x5 c2 normal lossless", 207, 0x8268b22b0dae2a79),
    ("7x5 c3 colour lossy", 336, 0x1682ff93076ca844),
    ("7x5 c3 colour lossless", 332, 0xe7661a01072af7ff),
    ("7x5 c3 data lossy", 339, 0xb9ff59245a5f6f86),
    ("7x5 c3 data lossless", 326, 0xb34a02420f57970d),
    ("7x5 c3 normal lossy", 343, 0xca93e0b4f2b063fa),
    ("7x5 c3 normal lossless", 328, 0xc9de803a0f4e6f32),
    ("7x5 c4 colour lossy", 364, 0x6856f0b340d5a810),
    ("7x5 c4 colour lossless", 365, 0x48c6fdd806a08344),
    ("7x5 c4 data lossy", 376, 0x0fd2252ea4b3b815),
    ("7x5 c4 data lossless", 367, 0x6f88c8353d723ac1),
    ("7x5 c4 normal lossy", 381, 0xb6fd643e2a1ba91d),
    ("7x5 c4 normal lossless", 366, 0xdec838f3f86f2908),
    ("7x5 c5 colour lossy", 470, 0x86668b8b32ca0b4b),
    ("7x5 c5 colour lossless", 476, 0x0487fc93c8520ad8),
    ("7x5 c5 data lossy", 475, 0x3b18c2619eeec1bb),
    ("7x5 c5 data lossless", 477, 0x487566c29fac5e2b),
    ("7x5 c5 normal lossy", 486, 0x350c952186e860c3),
    ("7x5 c5 normal lossless", 480, 0xf46bb5c2bbdc5192),
    ("16x16 c1 colour lossy", 393, 0x12f9a3ac0e9c9127),
    ("16x16 c1 colour lossless", 374, 0xca85a303fe2776a9),
    ("16x16 c1 data lossy", 401, 0x59572858d487fe74),
    ("16x16 c1 data lossless", 375, 0xe2c1e005792c54ca),
    ("16x16 c1 normal lossy", 388, 0x54433c9ecbb8817d),
    ("16x16 c1 normal lossless", 378, 0xf10bf14a4679ca69),
    ("16x16 c2 colour lossy", 466, 0x5a856c24b03359b2),
    ("16x16 c2 colour lossless", 441, 0x3ecc5b48933580ba),
    ("16x16 c2 data lossy", 464, 0x04c2584d482d1cb2),
    ("16x16 c2 data lossless", 437, 0x873db5ef89f647d0),
    ("16x16 c2 normal lossy", 460, 0xdfd9712c38cea64b),
    ("16x16 c2 normal lossless", 441, 0x2d7fdac079285f35),
    ("16x16 c3 colour lossy", 600, 0x9e4c71462f0c2bd5),
    ("16x16 c3 colour lossless", 1029, 0xb7883d850a342b22),
    ("16x16 c3 data lossy", 600, 0xe10febecf1195e49),
    ("16x16 c3 data lossless", 1008, 0x51f63fe4a7d265b3),
    ("16x16 c3 normal lossy", 599, 0x398544e29d1bfef7),
    ("16x16 c3 normal lossless", 993, 0x6658d5d449812471),
    ("16x16 c4 colour lossy", 599, 0x9180ebf1db314efb),
    ("16x16 c4 colour lossless", 1097, 0x847342fcc657f9d1),
    ("16x16 c4 data lossy", 599, 0xee76c67cc5e4274c),
    ("16x16 c4 data lossless", 1063, 0x818bb4334d16ccd9),
    ("16x16 c4 normal lossy", 600, 0xc308cdbddbc387b4),
    ("16x16 c4 normal lossless", 1055, 0x1b24f34e256e3a4e),
    ("16x16 c5 colour lossy", 599, 0xe5fb5321a6f645c7),
    ("16x16 c5 colour lossless", 1607, 0xcf0f9fba63c568b7),
    ("16x16 c5 data lossy", 599, 0xe58b7ec358fcc31b),
    ("16x16 c5 data lossless", 1582, 0x30bdcb2450ee4431),
    ("16x16 c5 normal lossy", 600, 0x5bfa3b3eb13ee5a0),
    ("16x16 c5 normal lossless", 1573, 0x6d18ac6550a168a4),
    ("31x17 c1 colour lossy", 594, 0xb8324ed6e3369457),
    ("31x17 c1 colour lossless", 580, 0x7c07592291f9b9fe),
    ("31x17 c1 data lossy", 591, 0x84d444f523d608b4),
    ("31x17 c1 data lossless", 574, 0x758e4f0ff98a9b16),
    ("31x17 c1 normal lossy", 595, 0x113e628ee6aaa0da),
    ("31x17 c1 normal lossless", 575, 0xd3070c3e565c2d41),
    ("31x17 c2 colour lossy", 599, 0xff9de7d32f498985),
    ("31x17 c2 colour lossless", 707, 0xa34519aa3b4da509),
    ("31x17 c2 data lossy", 600, 0x503a060d172a6d53),
    ("31x17 c2 data lossless", 707, 0x7d0ba674c4de13b1),
    ("31x17 c2 normal lossy", 600, 0x3c870486bf8fc3d4),
    ("31x17 c2 normal lossless", 711, 0x9957ad1307eb676a),
    ("31x17 c3 colour lossy", 599, 0xc09d31a5edb9b93b),
    ("31x17 c3 colour lossless", 1664, 0x81741b45ac9f6ba2),
    ("31x17 c3 data lossy", 600, 0x4ce18bc314829c69),
    ("31x17 c3 data lossless", 1612, 0xdf596a6a0cb6c92f),
    ("31x17 c3 normal lossy", 600, 0x128036a5a448d078),
    ("31x17 c3 normal lossless", 1616, 0x0cf4f0eba5df313e),
    ("31x17 c4 colour lossy", 600, 0xb7a01434932ce785),
    ("31x17 c4 colour lossless", 1796, 0xd2e31972c4e7e7a4),
    ("31x17 c4 data lossy", 600, 0x95917bbae1ad872e),
    ("31x17 c4 data lossless", 1751, 0x6cbed180665b286a),
    ("31x17 c4 normal lossy", 600, 0x1d69417cf8d78956),
    ("31x17 c4 normal lossless", 1747, 0xc3c9d07c1de8a06f),
    ("31x17 c5 colour lossy", 599, 0x4c819150cf330e02),
    ("31x17 c5 colour lossless", 2633, 0xad0653ac66fc943e),
    ("31x17 c5 data lossy", 599, 0xf0eb90d4fff326a5),
    ("31x17 c5 data lossless", 2563, 0x7372bca6e4fa72d1),
    ("31x17 c5 normal lossy", 600, 0x3dd6d83abef73c11),
    ("31x17 c5 normal lossless", 2552, 0xb93b6c0413f8d82f),
    ("64x64 c1 colour lossy", 600, 0xa57c7ae3fa53f7ed),
    ("64x64 c1 colour lossless", 3210, 0xa83aa705c2c2f9d1),
    ("64x64 c1 data lossy", 599, 0x4a71c20a2a04af37),
    ("64x64 c1 data lossless", 3197, 0x1c5037f49256bda9),
    ("64x64 c1 normal lossy", 600, 0xf6ea8003405a817b),
    ("64x64 c1 normal lossless", 3208, 0xc26d8f24b690fb53),
    ("64x64 c2 colour lossy", 1023, 0xcf706c7a25d1ac4f),
    ("64x64 c2 colour lossless", 3694, 0x513ab690ab942b60),
    ("64x64 c2 data lossy", 1024, 0x51fb27ff79e5cd88),
    ("64x64 c2 data lossless", 3702, 0xedf647d909c33bee),
    ("64x64 c2 normal lossy", 1024, 0x09f4abad8ef42e6a),
    ("64x64 c2 normal lossless", 3697, 0x44d5c4a4550ccb41),
    ("64x64 c3 colour lossy", 1536, 0x536b8c7a255af34b),
    ("64x64 c3 colour lossless", 9739, 0xbd9f6f8de69dc74a),
    ("64x64 c3 data lossy", 1535, 0x0abc9130a80af8b8),
    ("64x64 c3 data lossless", 9467, 0x39a4112ca3892a19),
    ("64x64 c3 normal lossy", 1535, 0x100856c7edc5caf2),
    ("64x64 c3 normal lossless", 9450, 0xe0d3a69721101de8),
    ("64x64 c4 colour lossy", 2048, 0x6d85faf75733af96),
    ("64x64 c4 colour lossless", 10197, 0x40bf405baf8c474f),
    ("64x64 c4 data lossy", 2048, 0x40eb48471837352e),
    ("64x64 c4 data lossless", 9990, 0x9852d7dc111cbfed),
    ("64x64 c4 normal lossy", 2048, 0xedc28b68de39766f),
    ("64x64 c4 normal lossless", 9974, 0x40a8c6c23aa5eda5),
    ("64x64 c5 colour lossy", 2559, 0x8e39d1da21e125d7),
    ("64x64 c5 colour lossless", 15964, 0x696ea6fa1719af96),
    ("64x64 c5 data lossy", 2559, 0x02814c2a8f7a2f71),
    ("64x64 c5 data lossless", 15733, 0x0ab61d5881c3f652),
    ("64x64 c5 normal lossy", 2559, 0xc2355195fcbcf2c2),
    ("64x64 c5 normal lossless", 15727, 0x03c3445096016ba1),
    ("65x33 c1 colour lossy", 600, 0x4d57a5070407ed4a),
    ("65x33 c1 colour lossless", 1727, 0x0d2c751d2e5c0377),
    ("65x33 c1 data lossy", 599, 0xc18327b6559c20d2),
    ("65x33 c1 data lossless", 1720, 0x423c54ab770c9322),
    ("65x33 c1 normal lossy", 600, 0xe4238baff09eeae8),
    ("65x33 c1 normal lossless", 1726, 0xfd3a26aff9fba9b9),
    ("65x33 c2 colour lossy", 600, 0x5901c64c9669d2a9),
    ("65x33 c2 colour lossless", 2001, 0x58f3ae7f5607c14b),
    ("65x33 c2 data lossy", 600, 0xf93ab6053cbf8d96),
    ("65x33 c2 data lossless", 2011, 0xc1b0855224d93e87),
    ("65x33 c2 normal lossy", 600, 0x4b3028b59a82b500),
    ("65x33 c2 normal lossless", 2015, 0xfecd5f4f80a22b05),
    ("65x33 c3 colour lossy", 803, 0xd3148a4002b4deee),
    ("65x33 c3 colour lossless", 5235, 0xfcfc6feeb9476953),
    ("65x33 c3 data lossy", 803, 0xa13fd843724935a7),
    ("65x33 c3 data lossless", 5014, 0xb4e818a96b6c9da4),
    ("65x33 c3 normal lossy", 804, 0x4e037e63e2f9e3e2),
    ("65x33 c3 normal lossless", 5021, 0xa658b55f0d180ea8),
    ("65x33 c4 colour lossy", 1072, 0x0672453d69371442),
    ("65x33 c4 colour lossless", 5549, 0x7f3c05178d150551),
    ("65x33 c4 data lossy", 1071, 0x9782741f88a5ac72),
    ("65x33 c4 data lossless", 5311, 0x7e18433dc8babf91),
    ("65x33 c4 normal lossy", 1072, 0xef12ad756463660e),
    ("65x33 c4 normal lossless", 5312, 0x9560967dff8ac5f0),
    ("65x33 c5 colour lossy", 1339, 0x3bb431ad09df6e3a),
    ("65x33 c5 colour lossless", 8515, 0xfbe642cc1fee9430),
    ("65x33 c5 data lossy", 1339, 0x35896becdfc1ce15),
    ("65x33 c5 data lossless", 8284, 0x0307529f2690905e),
    ("65x33 c5 normal lossy", 1339, 0xae6a9bdc98b3b564),
    ("65x33 c5 normal lossless", 8275, 0x07108651a9eae752),
    ("128x96 c1 colour lossy", 1534, 0x42550c6f4137360f),
    ("128x96 c1 colour lossless", 8872, 0x600bb705b7ecd2a0),
    ("128x96 c1 data lossy", 1536, 0x56e1a6886a4fc622),
    ("128x96 c1 data lossless", 8859, 0xd9b8e851ad7bfa8b),
    ("128x96 c1 normal lossy", 1535, 0x1e1d25584dc15b41),
    ("128x96 c1 normal lossless", 8892, 0xf869680b34c9fc56),
    ("128x96 c3 colour lossy", 4607, 0xf58561382f08a305),
    ("128x96 c3 colour lossless", 26798, 0x6698c8a74b450605),
    ("128x96 c3 data lossy", 4608, 0x2fa2ac82235582d1),
    ("128x96 c3 data lossless", 26489, 0x453d02160dbeb43c),
    ("128x96 c3 normal lossy", 4608, 0x6cdefdf2b8879fa7),
    ("128x96 c3 normal lossless", 26481, 0x64dadf83b0ac35a5),
    ("128x96 c4 colour lossy", 6144, 0x69907c47bdbcc319),
    ("128x96 c4 colour lossless", 27664, 0xb5015a10d1f8e65b),
    ("128x96 c4 data lossy", 6144, 0xb9cd59ff58c179b7),
    ("128x96 c4 data lossless", 27286, 0x4cc46541b43dda1a),
    ("128x96 c4 normal lossy", 6144, 0xe9f49af70905cad4),
    ("128x96 c4 normal lossless", 27306, 0xea3018fc15735e12),
    ("200x137 c1 colour lossy", 3425, 0xa04b6dc723e572c7),
    ("200x137 c1 colour lossless", 19197, 0x884a4fc3a96d2ae7),
    ("200x137 c1 data lossy", 3425, 0x17709be0c0b18022),
    ("200x137 c1 data lossless", 19219, 0x56b46b168631a1d0),
    ("200x137 c1 normal lossy", 3425, 0x22d6403141438674),
    ("200x137 c1 normal lossless", 19184, 0x8a75b6ce06e53e17),
    ("200x137 c3 colour lossy", 10275, 0xffe5cc3c0e634672),
    ("200x137 c3 colour lossless", 57613, 0x184bd719ab5a255b),
    ("200x137 c3 data lossy", 10274, 0x417b8cc1b61a76c1),
    ("200x137 c3 data lossless", 57375, 0x60984b0dd57418bf),
    ("200x137 c3 normal lossy", 10274, 0xceac0b504039ef54),
    ("200x137 c3 normal lossless", 57346, 0xa3f286303df12fa0),
    ("200x137 c4 colour lossy", 13700, 0xfbbfecfc2a997603),
    ("200x137 c4 colour lossless", 59249, 0x85d514985e031a5b),
    ("200x137 c4 data lossy", 13700, 0x627577bc64b20ab4),
    ("200x137 c4 data lossless", 59068, 0xeb731bf92c5b79b0),
    ("200x137 c4 normal lossy", 13700, 0x97cfa9a265d8a1c3),
    ("200x137 c4 normal lossless", 59018, 0xf09b162b6a7fe6a9),
    ("512x512 c3 lossy", 98304, 0xcfda24b35a4dccef),
    ("512x512 c3 lossless", 524467, 0x700fb959731bad05),
    ("512x512 c4 lossy", 131071, 0x97ec5e18e8a557a8),
    ("512x512 c4 lossless", 531952, 0x685486e5b8b28304),
    ("1024x512 c4 lossy", 262144, 0x89cb0382f97fc5e3),
    ("64x64 c4 opaque lossy", 2048, 0x987d8813c3126337),
    ("64x64 c4 cutout lossy", 2048, 0xcb93863c4d409a10),
    ("64x64 c4 cutout filled lossy", 2048, 0xb0b8644c445181cc),
    ("64x64 c4 opaque lossless", 9739, 0x8c90a2efa742ee95),
    ("64x64 c4 cutout lossless", 10660, 0xfdd2e3d20ec4dd62),
    ("64x64 c4 cutout filled lossless", 7097, 0x193512cb59965329),
    ("200x137 c4 opaque lossy", 13700, 0x076213045ce00a7f),
    ("200x137 c4 cutout lossy", 13699, 0x36db6dbf60b72fe1),
    ("200x137 c4 cutout filled lossy", 13699, 0x9125c8aa5195d129),
    ("200x137 c4 opaque lossless", 57553, 0x619dc35c51e954bd),
    ("200x137 c4 cutout lossless", 59712, 0xe068599bd34b1465),
    (
        "200x137 c4 cutout filled lossless",
        23109,
        0xb138ad9a2f6cc7fb,
    ),
    ("65x33 c2 opaque lossy", 599, 0x76fbdea945f223d7),
    ("65x33 c2 cutout lossy", 599, 0x59f45e750668cba4),
    ("65x33 c2 cutout filled lossy", 600, 0xf5af601d23493a97),
    ("65x33 c2 opaque lossless", 1742, 0x470241724f2382bd),
    ("65x33 c2 cutout lossless", 2243, 0xbd7036edbd32ee14),
    ("65x33 c2 cutout filled lossless", 1517, 0x04481c7d9317d5e3),
    ("200x137 c4 plt", 13699, 0x2dfc893d71bc7d49),
    ("200x137 c4 plt lossless", 59910, 0x4324fca5778b263c),
    ("200x137 c4 comment", 13699, 0x0bf63f70fe914a4c),
    ("200x137 c4 comment bytes", 13699, 0xc10190d578ec6cc7),
    ("200x137 c4 flipped", 13699, 0xb6a22dbfcb7826db),
    ("200x137 c4 no cap", 13699, 0xd116b28a65c734a4),
    ("200x137 c4 cap 2", 13700, 0x88047a01eb852f66),
    ("200x137 c4 cap 0", 13700, 0xed236d2bec8218d7),
    ("200x137 c4 weighting off", 13700, 0x4148588823cf859e),
    ("200x137 c4 weighting chroma", 13700, 0x1679d008946c79e0),
    ("200x137 c4 weighting far", 13700, 0x79cd367396011315),
    ("200x137 c4 weighting 5", 13699, 0x4b8eebcbb5d53be4),
    ("200x137 c4 rate 0.02", 2192, 0x06975346ad54e7af),
    ("200x137 c4 rate 0.5", 52477, 0xd7eaf2ee59ade33c),
    ("200x137 c4 rate 1", 52469, 0x6486924a72f935d2),
    ("200x137 c4 resize down", 1024, 0xe946ff267f711e18),
    ("200x137 c4 resize up", 32767, 0xa8d4c0f2229f9380),
    ("200x137 c4 resize down normal", 4096, 0x7dff9fff7f7ccae5),
    (
        "200x137 c4 resize down data lossless",
        33578,
        0x765fcaa56c8c14dd,
    ),
    ("200x137 c4 everything", 9693, 0xaf9d82600456136b),
];
