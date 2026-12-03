//! Checks `Send` and `Sync` bounds at compile time. A parsed codestream
//! can be shared by decoding threads. A decoder or encoder can move to the
//! thread that uses it. Request and result types can be moved and shared.
//!
//! Also compares threaded corpus decodes with single-threaded decodes,
//! for complete files and the prefixes a viewer fetches, and encodes
//! spread over threads with those on one.

use std::path::PathBuf;

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode,
    decode::ScopedThreads,
    encode::{BlockStyle, Layer},
};

const fn send<T: Send>() {}

const fn send_sync<T: Send + Sync>() {}

const _: () = {
    send_sync::<pnj2k::Codestream>();
    send::<pnj2k::Decoder>();
    send::<pnj2k::Encoder>();

    // What a call takes.
    send_sync::<pnj2k::DecodeRequest<'static>>();
    send_sync::<pnj2k::EncodeParams>();
    send_sync::<pnj2k::ImageRef<'static>>();
    send_sync::<pnj2k::decode::ImageMut<'static>>();
    send_sync::<pnj2k::Limits>();
    send_sync::<pnj2k::decode::ScopedThreads>();
    // An encoder spread over an executor goes with the encoder.
    send::<pnj2k::encode::Threaded<'static>>();
    send::<pnj2k::transcode::Transcoder>();
    send::<pnj2k::transcode::Threaded<'static>>();

    // What a call gives.
    send_sync::<pnj2k::Info>();
    send_sync::<pnj2k::Component>();
    send_sync::<pnj2k::Comment>();
    send_sync::<pnj2k::jp2::Jp2Header>();
    send_sync::<pnj2k::decode::DecodedShape>();
    send_sync::<pnj2k::decode::Image>();
    send_sync::<pnj2k::decode::Decoded>();
    send_sync::<pnj2k::decode::Planes>();
    send_sync::<pnj2k::decode::Plane>();
    send_sync::<pnj2k::decode::Reach>();
    send_sync::<pnj2k::Error>();
    send_sync::<pnj2k::Warning>();
    #[cfg(feature = "unstable-measure")]
    send_sync::<pnj2k::encode::Report>();
};

/// Every texture of a corpus sample, whole and cut at 600 and 2000 bytes,
/// decoded at discards 0 to 2 on three and on eight threads: the same
/// pixels, warnings and reach as on one, or the same error.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn corpus_threaded_decodes_match_one_thread() {
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a corpus sample (see CONTRIBUTING.md)");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "j2c"))
        .collect();
    files.sort();
    let threads = [ScopedThreads::new(3), ScopedThreads::new(8)];
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for path in &files {
        let data = std::fs::read(path).unwrap();
        for cut in [600, 2000, data.len()] {
            let prefix = &data[..cut.min(data.len())];
            let Ok(cs) = Codestream::parse(prefix, Mode::Lenient) else {
                continue;
            };
            for reduce in 0..=cs.min_levels().min(2) {
                let req = DecodeRequest::new().reduce(reduce);
                let want = decoder.decode(&cs, prefix, &req);
                for ex in &threads {
                    let got = decoder.decode(&cs, prefix, &req.clone().executor(ex));
                    if got != want {
                        failures.push(format!(
                            "{} at {cut} bytes, reduce {reduce}, {} threads",
                            path.display(),
                            pnj2k::decode::Executor::threads(ex)
                        ));
                    }
                    compared += 1;
                }
            }
        }
    }
    eprintln!("{compared} decodes compared");
    assert!(compared > 0);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// An encode gives the same bytes on any number of threads, started for
/// the encode or kept in a pool, as on the caller's alone: images large
/// enough that every step of it is spread, under the preset, lossless and
/// as HT code-blocks coded to sizes.
#[test]
fn threaded_encodes_match_one_thread() {
    let sets = [
        ("the preset", EncodeParams::second_life()),
        (
            "the preset, lossless",
            EncodeParams::second_life()
                .into_builder()
                .reversible(true)
                .build()
                .unwrap(),
        ),
        (
            "HT blocks to sizes",
            EncodeParams::builder()
                .block_style(BlockStyle::HT)
                .layers(&[Layer::Bytes(20_000), Layer::Bytes(150_000)])
                .build()
                .unwrap(),
        ),
    ];
    #[cfg(feature = "parallel")]
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(5)
        .build()
        .unwrap();
    // More than a million samples each, past which the rows are read in
    // on more threads than one.
    for (w, h, channels) in [(768u32, 512u32, 3u8), (640, 512, 4)] {
        // Gradients under noise, with edges, each channel its own.
        let mut s = 0x9E37_79B9u32;
        let pixels: Vec<u8> = (0..w * h * u32::from(channels))
            .map(|i| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let (x, y, c) = (
                    i / u32::from(channels) % w,
                    i / u32::from(channels) / w,
                    i % 4,
                );
                let edge = if (x / 37 + y / 23 + c) % 3 == 0 {
                    60
                } else {
                    0
                };
                ((x * (2 + c) + y * 3) % 150 + edge + (s >> 27)) as u8
            })
            .collect();
        let stride = w as usize * usize::from(channels);
        let image = ImageRef::new(&pixels, w, h, stride, channels);
        for (name, params) in &sets {
            let mut encoder = Encoder::new(params.clone());
            let want = encoder.encode(&image).unwrap();
            for threads in [2, 3, 8, 16] {
                let executor = ScopedThreads::new(threads);
                let got = encoder.on(&executor).encode(&image).unwrap();
                assert!(got == want, "{name}, {w}x{h}, {threads} threads");
            }
            #[cfg(feature = "parallel")]
            on_a_pool(&pool, &mut encoder, &image, &want, name);
            assert!(encoder.encode(&image).unwrap() == want, "{name}, after");
        }
    }
}

/// An encode on a rayon pool's threads, made from outside the pool and
/// from one of its own threads, gives `want`.
#[cfg(feature = "parallel")]
fn on_a_pool(
    pool: &rayon::ThreadPool,
    encoder: &mut Encoder,
    image: &ImageRef<'_>,
    want: &[u8],
    name: &str,
) {
    let got = encoder.on(pool).encode(image).unwrap();
    assert!(got == want, "{name}, a pool");
    let got = pool.install(|| encoder.on(pool).encode(image).unwrap());
    assert!(got == want, "{name}, from inside the pool");
}
