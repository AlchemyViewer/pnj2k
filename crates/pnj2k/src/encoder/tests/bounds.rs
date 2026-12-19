//! What an encode refuses of its parameters before it takes memory or work
//! for them: tile layouts, the layers' allocation and a region's
//! rectangles, each held to what the image allows.

use super::*;
use crate::Progression;

/// A grey image of `w` by `h`, every sample 0.
fn blank(w: u32, h: u32) -> Vec<u8> {
    vec![0; (w * h) as usize]
}

/// What `params` are refused with for a grey image of `w` by `h`, by the
/// checks an encode makes before it reads a sample.
fn admitted(w: u32, h: u32, params: &EncodeParams) -> Result<(), Error> {
    let shape = Shape {
        x0: 0,
        y0: 0,
        x1: w,
        y1: h,
        comps: vec![Component {
            precision: 8,
            signed: false,
            dx: 1,
            dy: 1,
        }],
    };
    let plan = Plan::new(params, &shape, None)?;
    let raw = u64::from(w) * u64::from(h);
    Encoder::new(params.clone())
        .working
        .admit(raw, params, &plan, None)
        .map(|_| ())
}

/// What an encode of an image of `w` by `h` and `n` 8-bit components
/// counts before it reads a sample, spread over `threads` threads: the
/// bytes of its tiles' layouts, and those its threads past the first
/// reserve.
fn counted(w: u32, h: u32, n: usize, params: &EncodeParams, threads: usize) -> (u64, u64) {
    let shape = Shape {
        x0: 0,
        y0: 0,
        x1: w,
        y1: h,
        comps: vec![
            Component {
                precision: 8,
                signed: false,
                dx: 1,
                dy: 1,
            };
            n
        ],
    };
    let plan = Plan::new(params, &shape, None).unwrap();
    let raw = u64::from(w) * u64::from(h) * n as u64;
    let executor = crate::encode::ScopedThreads::new(threads);
    let mut encoder = Encoder::new(params.clone());
    encoder
        .working
        .admit(raw, params, &plan, Some(&executor))
        .unwrap();
    encoder.working.counted
}

/// What sixteen threads add to the count of a megapixel texture and of a
/// photograph of 25.6 megapixels, under Second Life's preset: fifteen
/// threads' magnitudes of a code-block, a quarter of a megabyte, and two
/// or three threads' working memory of the transform, about a quarter of
/// a component's samples again each. On one thread, and for an image too
/// small to spread, nothing.
#[test]
fn threads_count_what_they_reserve_of_a_texture_and_a_photograph() {
    let lossy = EncodeParams::second_life();
    let lossless = lossy
        .clone()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    let magnitudes = 15 * 64 * 64 * 4;
    // The high-pass rows that may wait for their places, a quarter of a
    // component's rows and two more, a ring of eight rows a vector longer
    // than its own, and the halves of its longest row, each with a
    // reflected sample at either end.
    let working = |w: u32, h: u32, bytes: u64| {
        let (w, h) = (u64::from(w), u64::from(h));
        (w * (h / 4 + 2) + 8 * (w + 16) + w + 4) * bytes
    };
    for (w, h, n) in [(1024, 1024, 3), (1024, 1024, 4), (6400, 4000, 3)] {
        let transformers = n as u64 - 1;
        let (laid, threads) = counted(w, h, n, &lossy, 16);
        let floats = magnitudes + transformers * working(w, h, 4);
        assert_eq!(threads, floats, "{w}x{h}x{n}");
        // The same layouts on any number of threads, a small part of what
        // the image allows.
        assert_eq!(counted(w, h, n, &lossy, 1), (laid, 0));
        let allowed = 16 * u64::from(w) * u64::from(h) * n as u64 + (1 << 26);
        assert!(laid + threads < allowed);
        eprintln!(
            "{w}x{h}x{n}: {laid} bytes of layouts, {threads} of sixteen threads, {allowed} allowed"
        );
        // In 16-bit integers, lossless.
        let (_, threads) = counted(w, h, n, &lossless, 16);
        let integers = magnitudes + transformers * working(w, h, 2);
        assert_eq!(threads, integers, "{w}x{h}x{n}, lossless");
    }
    assert_eq!(counted(64, 64, 3, &lossy, 16).1, 0);
}

/// The message of the allowance `result` was refused for.
fn refusal<T: std::fmt::Debug>(result: Result<T, Error>) -> String {
    match result {
        Err(e @ Error::LimitExceeded { .. }) => e.to_string(),
        other => panic!("not refused for what the image allows: {other:?}"),
    }
}

/// Precincts of one sample, or of two by two above the lowest resolution,
/// give every sample a code-block, a precinct and tag trees of its own:
/// over a hundred bytes of layout a sample. Past the image's allowance of
/// layout they are refused before a code-block or a precinct is made;
/// within it, and with code-blocks of 4 by 4 in precincts of 8 by 8 at any
/// size, they are laid out.
#[test]
fn tile_layouts_take_no_more_than_the_image_allows() {
    let precincts = |levels: u8, exponents: &[(u8, u8)]| {
        EncodeParams::builder()
            .reversible(true)
            .levels(levels)
            .code_blocks(4, 4)
            .precincts(exponents)
            .build()
            .unwrap()
    };
    let (w, h) = (1024u32, 1024u32);
    let px = blank(w, h);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    for params in [precincts(0, &[(0, 0)]), precincts(5, &[(1, 1)])] {
        let message = refusal(Encoder::new(params).encode(&image));
        assert!(
            message.contains("bytes of the tiles' layouts")
                && message.ends_with("over the limit of 83886080"),
            "{message}"
        );
    }
    // Twice the side, and the smallest code-blocks whose precincts hold
    // more than one sample each.
    admitted(2048, 2048, &precincts(5, &[(3, 3)])).unwrap();

    // A small image takes the smallest precincts, and decodes back.
    let (w, h) = (48u32, 40u32);
    let px = texture(w, h, 1, 9);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    for params in [precincts(0, &[(0, 0)]), precincts(3, &[(1, 1)])] {
        let bytes = Encoder::new(params).encode(&image).unwrap();
        assert_eq!(decode_all(&bytes, 0), (px.clone(), w, h));
    }
}

/// Packets past the image's allowance are refused from the tiles'
/// geometry, before a tile whose layout the image does not allow either
/// is laid out.
#[test]
fn packets_are_counted_before_any_tile_is_laid_out() {
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(0)
        .precincts(&[(0, 0)])
        .layers(&[Layer::All; 6])
        .build()
        .unwrap();
    let message = refusal(admitted(1024, 1024, &params));
    assert!(
        message.starts_with("the number of packets is 6291456, over the limit of "),
        "{message}"
    );
}

/// Layers with sizes to meet are each sized at least three times, every
/// sizing a step for each code-block and packet. So many of them over so
/// many code-blocks that even that passes the image's allowance are
/// refused before a sample is read.
#[test]
fn layers_no_search_could_meet_are_refused_before_coding() {
    let layers = |n: u64| {
        let sizes: Vec<Layer> = (1..=n).map(|i| Layer::Bytes(1000 + 40 * i)).collect();
        EncodeParams::builder()
            .reversible(true)
            .code_blocks(4, 4)
            .layers(&sizes)
            .build()
            .unwrap()
    };
    // 16,384 code-blocks and 6 packets a layer: 450 layers sized three
    // times each are 22 million steps, of the 21 million allowed.
    let (w, h) = (512u32, 512u32);
    let px = blank(w, h);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let message = refusal(Encoder::new(layers(450)).encode(&image));
    assert!(
        message.starts_with(
            "the number of code-blocks and packets sized for the layers is 22126500, over "
        ),
        "{message}"
    );
    admitted(w, h, &layers(300)).unwrap();
    // Layers that take every pass, or the passes above a slope, are sized
    // once each, and counted too.
    let slopes = EncodeParams::builder()
        .code_blocks(4, 4)
        .layers(&vec![Layer::Slope(1.0); 4000])
        .build()
        .unwrap();
    let message = refusal(admitted(w, h, &slopes));
    assert!(message.contains("sized for the layers"), "{message}");
}

/// A search for a layer's size sizes the layer some tens of times, and
/// the fill after it up to 64 times more. The allocator counts every
/// sizing, so layers whose searches together pass the image's allowance
/// end the encode there, where they once ran on for many times as long.
#[test]
fn the_layers_searches_stop_at_the_images_allowance() {
    let (w, h) = (128u32, 128u32);
    let mut s = 1u32;
    let px: Vec<u8> = (0..w * h)
        .map(|_| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (s >> 24) as u8
        })
        .collect();
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let layers = |n: u64, apart: u64| {
        let sizes: Vec<Layer> = (1..=n).map(|i| Layer::Bytes(400 + apart * i)).collect();
        EncodeParams::builder()
            .reversible(true)
            .code_blocks(4, 4)
            .layers(&sizes)
            .build()
            .unwrap()
    };
    let message = refusal(Encoder::new(layers(1500, 24)).encode(&image));
    assert!(
        message.contains("code-blocks and packets sized to allocate the layers"),
        "{message}"
    );
    // A few layers over the same code-blocks are within it.
    let mut enc = Encoder::new(layers(6, 4000));
    let bytes = enc.encode(&image).unwrap();
    check_layer_ends(&enc.working.report).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.info().layers, 6);
}

/// A lossless normal map estimates its bits with the colour transform on
/// and off, reading and transforming every tile twice. Parameters the
/// image does not allow are refused before either estimate: here before a
/// sample outside its component's precision, which reading the image
/// would refuse, is ever read.
#[test]
fn a_normal_map_is_refused_before_its_estimates() {
    let (w, h) = (128u32, 128u32);
    let mut samples = vec![100u16; (w * h) as usize];
    samples[0] = 300;
    let comps: Vec<ComponentRef<'_>> = (0..3)
        .map(|_| ComponentRef::new(&*samples, w, h, w as usize).precision(8, false))
        .collect();
    let image = Components::new(w, h, &comps);
    let normal = EncodeParams::builder()
        .reversible(true)
        .content(Content::Normal);
    // A tile a sample, of 33 resolutions each: more than the image's
    // samples allow laid out together.
    let params = normal
        .clone()
        .levels(32)
        .tiles(Tiles::new(1, 1))
        .build()
        .unwrap();
    let message = refusal(Encoder::new(params).encode(&image));
    assert!(
        message.contains("resolutions and subbands laid out"),
        "{message}"
    );
    // Parameters it allows reach the sample.
    let read = Encoder::new(normal.build().unwrap()).encode(&image);
    assert_eq!(
        read,
        Err(Error::InvalidImage(
            "a sample outside its component's precision".to_owned()
        ))
    );
}

/// A region's rectangles are clipped to each tile-component the region
/// applies to. More of them than the image allows are refused before any
/// is: here 100,000 over the 192 tile-components of an image of 192
/// samples.
#[test]
fn a_regions_rectangles_are_held_to_the_image() {
    let (w, h) = (8u32, 8u32);
    let px = texture(w, h, 3, 2);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let region = |rects: u32| {
        let roi = (0..rects).fold(Roi::new(), |r, i| r.rect(i % 8, i % 5, 2, 3));
        EncodeParams::builder()
            .reversible(true)
            .levels(1)
            .tiles(Tiles::new(1, 1))
            .roi(roi)
            .build()
            .unwrap()
    };
    let message = refusal(Encoder::new(region(100_000)).encode(&image));
    assert!(
        message.starts_with(
            "the number of region of interest rectangles over tile-components is 19200000, over "
        ),
        "{message}"
    );
    let bytes = Encoder::new(region(40)).encode(&image).unwrap();
    assert_eq!(decode_all(&bytes, 0), (px, w, h));
}

/// Ordering a tile's packets takes a step for each progression change and
/// each of the tile's resolutions. More of them than the image allows are
/// refused before any tile is laid out: here 9,361 changes over the 2,304
/// resolutions of 256 tiles of an image of 4,096 samples.
#[test]
fn progression_changes_are_held_to_the_image() {
    let (w, h) = (64u32, 64u32);
    let changes = |n: usize| {
        let all = ProgressionChange::new(Progression::Rlcp, 0..9, 0..1, 1);
        EncodeParams::builder()
            .reversible(true)
            .levels(8)
            .tiles(Tiles::new(4, 4))
            .progression_changes(&vec![all; n])
            .build()
            .unwrap()
    };
    let message = refusal(admitted(w, h, &changes(9361)));
    assert!(
        message.starts_with(
            "the number of steps of the progression changes through the tiles' resolutions is \
             21567744, over "
        ),
        "{message}"
    );
    admitted(w, h, &changes(4)).unwrap();
}

/// Many rectangles, overlapping and repeated, are the region their union
/// is: they encode to the codestream a mask of that union gives, in the
/// time of one pass over the image's samples and one over the rectangles.
#[test]
fn many_rectangles_are_their_union() {
    let (w, h) = (96u32, 64u32);
    let px = texture(w, h, 3, 6);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let mut inside = vec![false; (w * h) as usize];
    let mut roi = Roi::new();
    for i in 0..30_000u32 {
        // Over a part of the image that two tiles share, some of no
        // samples, and every hundredth past the image's far corner.
        let (x, y) = if i % 100 == 99 {
            (90 + i % 20, 60 + i % 9)
        } else {
            (30 + i * 7 % 24, 20 + i * 13 % 16)
        };
        let (rw, rh) = (i % 9, i % 4);
        roi = roi.rect(x, y, rw, rh);
        for (yy, xx) in (y..y + rh).flat_map(|yy| (x..x + rw).map(move |xx| (yy, xx))) {
            if xx < w && yy < h {
                inside[(yy * w + xx) as usize] = true;
            }
        }
    }
    let encode = |roi: Option<Roi>| {
        let params = EncodeParams::builder()
            .reversible(true)
            .tiles(Tiles::new(40, 40));
        let params = match roi {
            Some(roi) => params.roi(roi),
            None => params,
        };
        Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap()
    };
    let by_rects = encode(Some(roi));
    assert_eq!(by_rects, encode(Some(Roi::new().mask(w, h, inside))));
    assert_ne!(by_rects, encode(None), "the region changes nothing");
    assert_eq!(decode_all(&by_rects, 0), (px, w, h));
}
