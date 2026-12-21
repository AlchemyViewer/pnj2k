//! Checks `Send` and `Sync` bounds at compile time. A parsed codestream
//! can be shared by decoding threads. A decoder or encoder can move to the
//! thread that uses it. Request and result types can be moved and shared.
//!
//! Also compares threaded corpus decodes with single-threaded decodes,
//! for complete files and the prefixes a viewer fetches, decodes on
//! executors that run their jobs in turn with those on one thread, and
//! encodes spread over threads with those on one.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode,
    decode::{Executor, ScopedThreads},
    encode::{BlockStyle, Layer, Tiles},
};

const fn send<T: Send>() {}

const fn send_sync<T: Send + Sync>() {}

const _: () = {
    send_sync::<pnj2k::Codestream>();
    send_sync::<pnj2k::Stream>();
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
            for reduce in 0..=cs.max_reduce().min(2) {
                let req = DecodeRequest::new().reduce(reduce);
                let want = decoder.decode(&cs, prefix, &req);
                for ex in &threads {
                    let got = decoder.decode(&cs, prefix, &req.clone().parallel_in(ex));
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

/// Runs a set's jobs one after another, as [`Executor::run`] allows: on
/// the caller's thread, or on a thread to each of its groups, job `i` on
/// that of group `i % groups`, each running its group's jobs in turn. In
/// either, from the first job up or from the last down. With `skip`, that
/// job is not run at all, which the trait allows of no executor.
struct InTurn {
    threads: usize,
    groups: usize,
    /// A thread to each group, or the caller's for every job.
    apart: bool,
    reverse: bool,
    skip: Option<usize>,
}

impl InTurn {
    /// Runs `jobs` in turn, in the order asked for, but the one skipped.
    fn each(&self, jobs: impl DoubleEndedIterator<Item = usize>, job: &(dyn Fn(usize) + Sync)) {
        let jobs = jobs.filter(|&i| Some(i) != self.skip);
        if self.reverse {
            jobs.rev().for_each(job);
        } else {
            jobs.for_each(job);
        }
    }
}

impl Executor for InTurn {
    fn threads(&self) -> usize {
        self.threads
    }

    fn groups(&self) -> usize {
        self.groups
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if !self.apart {
            self.each(0..count, job);
            return;
        }
        let groups = self.groups.max(1);
        let of = move |g: usize| (0..count).filter(move |i| i % groups == g);
        std::thread::scope(|s| {
            for g in 1..groups {
                s.spawn(move || self.each(of(g), job));
            }
            self.each(of(0), job);
        });
    }
}

/// How long a decode is given before it counts as one that never returns.
const PATIENCE: Duration = Duration::from_secs(60);

/// What `decode` gives, run on a thread of its own: a test fails where it
/// has not returned within [`PATIENCE`], its thread left behind as a hang
/// leaves it, rather than hang with it.
fn within<T: Send + 'static>(what: &str, decode: impl FnOnce() -> T + Send + 'static) -> T {
    let (give, given) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = give.send(decode());
    });
    match given.recv_timeout(PATIENCE) {
        Ok(got) => got,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("{what}: no result in {PATIENCE:?}"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("{what}: the decode panicked"),
    }
}

/// A codestream and its bytes, for decodes on threads of no scope to
/// share.
type Coded = (Arc<Codestream>, Arc<Vec<u8>>);

/// An image of `channels` channels, a gradient under noise, coded with
/// `w`x`h` code-blocks and `levels` levels, in tiles of `tiles` where it
/// names a size.
fn coded(
    (width, height, channels): (u32, u32, u8),
    (w, h): (u32, u32),
    levels: u8,
    tiles: Option<(u32, u32)>,
) -> Coded {
    let mut s = 12_345u32;
    let pixels: Vec<u8> = (0..width * height * u32::from(channels))
        .map(|i| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            ((i / u32::from(channels) % width) * 3 / 4 + (s & 15)) as u8
        })
        .collect();
    let mut params = EncodeParams::builder().code_blocks(w, h).levels(levels);
    if let Some((tw, th)) = tiles {
        params = params.tiles(Tiles::new(tw, th));
    }
    let stride = width as usize * usize::from(channels);
    let bytes = Encoder::new(params.build().unwrap())
        .encode(&ImageRef::new(&pixels, width, height, stride, channels))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    (Arc::new(cs), Arc::new(bytes))
}

/// The images decodes on executors of jobs in turn are tried on: one tile
/// of many code-blocks, with rows enough to be split into two bands on an
/// executor of groups, of three channels and of one; and tiles fewer than
/// the threads, each spread over a share of them.
fn in_turn_images() -> Vec<(&'static str, Coded)> {
    vec![
        ("320x288x3", coded((320, 288, 3), (16, 16), 4, None)),
        ("256x256x1", coded((256, 256, 1), (8, 8), 3, None)),
        ("96x96x3", coded((96, 96, 3), (4, 4), 2, None)),
        (
            "480x384x3 in 160x192 tiles",
            coded((480, 384, 3), (16, 16), 3, Some((160, 192))),
        ),
    ]
}

/// A decode on an executor that runs its jobs one after another gives what
/// one on one thread gives, pixels and planes, and returns: its jobs on the
/// caller's thread, or on a thread to each of one, two or three groups,
/// each group's from the first up or from the last down. A decode in two
/// bands of a tile's rows once never returned where the jobs of a group ran
/// from the last down on one thread: a band's job that synthesises a
/// component, and a worker, waited for the other band's output, while
/// their own band's output waited behind them on their thread.
#[test]
fn threaded_decodes_on_jobs_in_turn_match_one_thread_and_return() {
    let mut compared = 0;
    for (name, (cs, bytes)) in in_turn_images() {
        let req = DecodeRequest::new();
        let pixels = Decoder::new().decode(&cs, &bytes, &req);
        let planes = Decoder::new().decode_planes(&cs, &bytes, &req);
        assert!(pixels.is_ok() && planes.is_ok(), "{name}");
        for (threads, groups, apart) in [
            (3, 1, false),
            (3, 2, false),
            (8, 2, false),
            (2, 1, true),
            (3, 2, true),
            (4, 2, true),
            (8, 2, true),
            (5, 3, true),
            (8, 3, true),
        ] {
            for reverse in [false, true] {
                let at = format!(
                    "{name} on {threads} threads in {groups} groups, apart {apart}, \
                     from the last {reverse}"
                );
                let (cs, bytes) = (Arc::clone(&cs), Arc::clone(&bytes));
                let (got_pixels, got_planes) = within(&at, move || {
                    let ex = InTurn {
                        threads,
                        groups,
                        apart,
                        reverse,
                        skip: None,
                    };
                    let req = DecodeRequest::new().parallel_in(&ex);
                    let mut decoder = Decoder::new();
                    (
                        decoder.decode(&cs, &bytes, &req),
                        decoder.decode_planes(&cs, &bytes, &req),
                    )
                });
                assert!(got_pixels == pixels, "{at}: pixels");
                assert!(got_planes == planes, "{at}: planes");
                compared += 1;
            }
        }
    }
    assert!(compared >= 72, "{compared} executors compared");
}

/// A decode on an executor that returns with a job not run gives what one
/// on one thread gives, where the jobs it ran did all the decode's work,
/// and fails with `ExecutorStopped` where the job not run was one that
/// writes output, which no other does: never another image, and never a
/// decode that does not return. A job that decodes code-blocks ahead, or
/// synthesises a component ahead of the output, is one no other needs.
/// A decode in two bands of a tile's rows once never returned where one
/// band's output job was not run.
#[test]
fn threaded_decodes_with_a_job_not_run_fail_or_match_one_thread() {
    let (mut whole, mut failed) = (0, 0);
    for (name, (cs, bytes)) in in_turn_images() {
        let req = DecodeRequest::new();
        let pixels = Decoder::new().decode(&cs, &bytes, &req);
        let planes = Decoder::new().decode_planes(&cs, &bytes, &req);
        for (groups, apart) in [(1, false), (2, false), (2, true)] {
            for skip in 0..4 {
                let at = format!("{name} in {groups} groups, apart {apart}, job {skip} not run");
                let (cs, bytes) = (Arc::clone(&cs), Arc::clone(&bytes));
                let (got_pixels, got_planes) = within(&at, move || {
                    let ex = InTurn {
                        threads: 4,
                        groups,
                        apart,
                        reverse: false,
                        skip: Some(skip),
                    };
                    let req = DecodeRequest::new().parallel_in(&ex);
                    let mut decoder = Decoder::new();
                    (
                        decoder.decode(&cs, &bytes, &req),
                        decoder.decode_planes(&cs, &bytes, &req),
                    )
                });
                for (same, got, what) in [
                    (got_pixels == pixels, got_pixels.err(), "pixels"),
                    (got_planes == planes, got_planes.err(), "planes"),
                ] {
                    match got {
                        None => {
                            assert!(same, "{at}: {what}");
                            whole += 1;
                        }
                        Some(Error::ExecutorStopped) => failed += 1,
                        Some(e) => panic!("{at}: {what}: {e}"),
                    }
                }
            }
        }
    }
    assert!(whole > 0 && failed > 0, "{whole} whole, {failed} failed");
}

/// An encode gives the same bytes on any number of threads, started for
/// the encode or kept in a pool, as on the caller's alone: images large
/// enough that every step of it is spread, under the preset, lossless and
/// as HT code-blocks coded to sizes.
///
/// Each set encodes one of the images, on two numbers of threads and on a
/// pool, from outside it or from one of its threads: an encode of this
/// size takes seconds in a debug build on a runner of two cores, where
/// every set on both images on four numbers of threads took more than six
/// minutes.
#[test]
fn threaded_encodes_match_one_thread() {
    // More than a million samples each, past which the rows are read in
    // on more threads than one.
    let (rgb, rgba) = ((768u32, 512u32, 3u8), (640, 512, 4));
    let preset = EncodeParams::second_life();
    let lossless = EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    let ht = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .layers(&[Layer::Bytes(20_000), Layer::Bytes(150_000)])
        .build()
        .unwrap();
    // Each set's image, the numbers of threads it is spread over, and
    // whether its encode on a pool is made from one of the pool's threads.
    let sets = [
        ("the preset", preset, rgba, [2, 16], false),
        ("the preset, lossless", lossless, rgb, [3, 8], true),
        ("HT blocks to sizes", ht, rgb, [8, 16], false),
    ];
    #[cfg(feature = "parallel")]
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(5)
        .build()
        .unwrap();
    #[cfg_attr(
        not(feature = "parallel"),
        expect(unused_variables, reason = "only the `parallel` feature adds a pool")
    )]
    for (name, params, (w, h, channels), counts, inside) in sets {
        let pixels = gradients(w, h, channels);
        let stride = w as usize * usize::from(channels);
        let image = ImageRef::new(&pixels, w, h, stride, channels);
        let mut encoder = Encoder::new(params);
        let want = encoder.encode(&image).unwrap();
        for threads in counts {
            let executor = ScopedThreads::new(threads);
            let got = encoder.parallel_in(&executor).encode(&image).unwrap();
            assert!(got == want, "{name}, {w}x{h}, {threads} threads");
        }
        #[cfg(feature = "parallel")]
        on_a_pool(&pool, &mut encoder, &image, &want, name, inside);
        assert!(encoder.encode(&image).unwrap() == want, "{name}, after");
    }
}

/// A decode, an encode and a transcode spread over the rayon pool the
/// calling thread is in (`parallel`) give what one thread gives: called
/// inside `install`, from a `par_iter` over several images on the pool's
/// threads, and from no pool, on rayon's global pool.
#[cfg(feature = "parallel")]
#[test]
fn spread_over_the_current_pool_matches_one_thread() {
    use pnj2k::rayon::prelude::*;
    use pnj2k::transcode::{TranscodeParams, Transcoder};

    let (w, h, channels) = (384u32, 256u32, 3u8);
    let pixels = gradients(w, h, channels);
    let image = ImageRef::new(&pixels, w, h, w as usize * 3, channels);
    let mut encoder = Encoder::new(EncodeParams::second_life());
    let bytes = encoder.encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let one = DecodeRequest::new();
    let decoded = Decoder::new().decode(&cs, &bytes, &one).unwrap();
    let mut transcoder = Transcoder::new(TranscodeParams::new());
    let ht = transcoder.transcode(&cs, &bytes).unwrap();
    let req = DecodeRequest::new().parallel();

    let pool = pnj2k::rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let inside = pool.install(|| {
        let image_ = Decoder::new().decode(&cs, &bytes, &req).unwrap();
        let bytes_ = encoder.parallel().encode(&image).unwrap();
        let ht_ = transcoder.parallel().transcode(&cs, &bytes).unwrap();
        (image_, bytes_, ht_)
    });
    assert!(inside.0 == decoded, "a decode inside the pool");
    assert!(inside.1 == bytes, "an encode inside the pool");
    assert!(inside.2 == ht, "a transcode inside the pool");

    // Images decoded and encoded at once on the pool's threads, each
    // spread over the same pool.
    let many: Vec<_> = pool.install(|| {
        (0..3)
            .into_par_iter()
            .map(|_| {
                let image_ = Decoder::new().decode(&cs, &bytes, &req).unwrap();
                let bytes_ = Encoder::new(EncodeParams::second_life())
                    .parallel()
                    .encode(&image)
                    .unwrap();
                (image_, bytes_)
            })
            .collect()
    });
    for (n, (image_, bytes_)) in many.iter().enumerate() {
        assert!(*image_ == decoded, "decode {n} of a par_iter");
        assert!(*bytes_ == bytes, "encode {n} of a par_iter");
    }

    // From no pool: rayon's global pool.
    let image_ = Decoder::new().decode(&cs, &bytes, &req).unwrap();
    assert!(image_ == decoded, "a decode from no pool");
    let bytes_ = encoder.parallel().encode(&image).unwrap();
    assert!(bytes_ == bytes, "an encode from no pool");
    let ht_ = transcoder.parallel().transcode(&cs, &bytes).unwrap();
    assert!(ht_ == ht, "a transcode from no pool");
}

/// Gradients under noise, with edges, `w` by `h` pixels of `channels`
/// channels, each its own.
fn gradients(w: u32, h: u32, channels: u8) -> Vec<u8> {
    let mut s = 0x9E37_79B9u32;
    (0..w * h * u32::from(channels))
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
        .collect()
}

/// An encode on a rayon pool's threads, made from one of its own threads
/// where `inside`, else from outside the pool, gives `want`.
#[cfg(feature = "parallel")]
fn on_a_pool(
    pool: &rayon::ThreadPool,
    encoder: &mut Encoder,
    image: &ImageRef<'_>,
    want: &[u8],
    name: &str,
    inside: bool,
) {
    if inside {
        let got = pool.install(|| encoder.parallel_in(pool).encode(image).unwrap());
        assert!(got == want, "{name}, from inside the pool");
    } else {
        let got = encoder.parallel_in(pool).encode(image).unwrap();
        assert!(got == want, "{name}, a pool");
    }
}
