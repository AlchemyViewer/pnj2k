//! Encodes spread over an executor's threads: the bytes one thread gives,
//! on any executor, however its jobs run and whenever the bound on the
//! last layer's threshold reaches a block.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::encode::ScopedThreads;

/// Runs every job on the caller's thread in turn, in the order given or
/// backwards.
struct InTurn {
    threads: usize,
    reverse: bool,
}

impl Executor for InTurn {
    fn threads(&self) -> usize {
        self.threads
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if self.reverse {
            (0..count).rev().for_each(job);
        } else {
            (0..count).for_each(job);
        }
    }
}

/// Runs each job on a thread of its own, which the thread of the job
/// before it starts and waits for: the jobs nested one in another.
struct Nested(usize);

impl Nested {
    fn from(i: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if i < count {
            std::thread::scope(|scope| {
                scope.spawn(|| Self::from(i + 1, count, job));
                job(i);
            });
        }
    }
}

impl Executor for Nested {
    fn threads(&self) -> usize {
        self.0
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        Self::from(0, count, job);
    }
}

/// Runs every job twice at once, and two that were not asked for.
struct Twice(usize);

impl Executor for Twice {
    fn threads(&self) -> usize {
        self.0
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        std::thread::scope(|scope| {
            for i in 0..count + 2 {
                scope.spawn(move || job(i));
                scope.spawn(move || job(i));
            }
        });
    }
}

/// Runs no job, and counts the times it was asked to.
struct Idle(AtomicUsize);

impl Executor for Idle {
    fn threads(&self) -> usize {
        4
    }

    fn run(&self, _: usize, _: &(dyn Fn(usize) + Sync)) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// The executors encodes spread over threads are tried on.
fn executors() -> Vec<(&'static str, Box<dyn Executor>)> {
    #[cfg_attr(
        not(feature = "parallel"),
        expect(unused_mut, reason = "only the `parallel` feature adds an executor")
    )]
    let mut all: Vec<(&'static str, Box<dyn Executor>)> = vec![
        ("two threads", Box::new(ScopedThreads::new(2))),
        ("three threads", Box::new(ScopedThreads::new(3))),
        ("eight threads", Box::new(ScopedThreads::new(8))),
        (
            "in turn",
            Box::new(InTurn {
                threads: 3,
                reverse: false,
            }),
        ),
        (
            "in turn, backwards",
            Box::new(InTurn {
                threads: 5,
                reverse: true,
            }),
        ),
        ("nested", Box::new(Nested(4))),
        ("twice", Box::new(Twice(3))),
    ];
    #[cfg(feature = "parallel")]
    all.push((
        "a rayon pool",
        Box::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .build()
                .unwrap(),
        ),
    ));
    all
}

/// Noise over a faint picture: nothing a wavelet takes out, so that its
/// passes come to far more than a layer of an eighth of it holds.
fn noise(w: u32, h: u32, channels: u8, seed: u64) -> Vec<u8> {
    let mut s = seed | 1;
    (0..w * h * u32::from(channels))
        .map(|i| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 24) as u8) / 2 + (i % 97) as u8
        })
        .collect()
}

/// An encoder of `params` that reads in, transforms and codes every tile
/// on every thread it is given, however small; and, where `stale`, stages
/// each block under the bound its sweep began with.
fn spreading(params: &EncodeParams, stale: bool) -> Encoder {
    let mut encoder = Encoder::new(params.clone());
    encoder.working.crew.every = true;
    encoder.working.crew.stale = stale;
    encoder.working.planes.every = true;
    encoder
}

/// The parameters the threaded encodes are tried with, each with the
/// channels of the image it is for.
fn sets() -> Vec<(&'static str, u8, EncodeParams)> {
    let sl = || EncodeParams::second_life().into_builder();
    let new = EncodeParams::builder;
    let ht = BlockStyle::HT;
    let sizes = [Layer::Bytes(900), Layer::Bytes(4000), Layer::Bytes(20_000)];
    let all: Vec<(&'static str, u8, EncodeParamsBuilder)> = vec![
        ("the preset", 3, sl()),
        ("the preset with alpha", 4, sl()),
        ("the preset lossless", 3, sl().reversible(true)),
        ("the preset as HT", 3, sl().block_style(ht)),
        (
            "the preset as HT, lossless",
            4,
            sl().reversible(true).block_style(ht),
        ),
        ("the defaults", 3, new()),
        ("the defaults lossless", 1, new().reversible(true)),
        // An estimate of every block's sets, then one set of each coded.
        ("HT to sizes", 3, new().block_style(ht).layers(&sizes)),
        (
            "HT to sizes, each layer its own sets",
            3,
            new()
                .block_style(ht)
                .ht_sets(HtSets::Multiple)
                .layers(&sizes),
        ),
        (
            "HT to a slope",
            3,
            new().block_style(ht).layers(&[Layer::Slope(0.05)]),
        ),
        (
            "HT under a cap",
            3,
            sl().block_style(ht).quality_cap(Some(2.0)),
        ),
        // Passes that end codeword segments of their own keep their
        // lengths.
        (
            "bypass, terminated",
            3,
            sl().block_style(
                BlockStyle::BYPASS | BlockStyle::TERMINATE_ALL | BlockStyle::SEGMENTATION,
            ),
        ),
        (
            "every style",
            4,
            sl().block_style(BlockStyle::from_bits(0x3F).unwrap())
                .code_blocks(16, 32),
        ),
        // Tiles, allocated together and one by one, which sweeps each
        // tile's blocks once to count their bit-planes.
        ("tiles", 3, sl().tiles(Tiles::new(96, 80))),
        (
            "tiles one by one",
            3,
            sl().tiles(Tiles::new(96, 80))
                .tile_allocation(TileAllocation::PerTile),
        ),
        (
            "HT tiles one by one",
            3,
            new()
                .block_style(ht)
                .layers(&sizes)
                .tiles(Tiles::new(128, 64))
                .tile_allocation(TileAllocation::PerTile),
        ),
        // Wide magnitudes under a region's shift, and its masks.
        (
            "a region of interest",
            3,
            sl().roi(Roi::new().rect(20, 30, 70, 50)),
        ),
        (
            "a region of interest, lossless",
            4,
            sl().reversible(true)
                .roi(Roi::new().rect(5, 5, 40, 90).components(&[1])),
        ),
        // Each block's error before any pass.
        (
            "a PSNR and a slope",
            3,
            new().layers(&[Layer::Psnr(30.0), Layer::Slope(0.01), Layer::Psnr(42.0)]),
        ),
        ("small blocks", 3, sl().code_blocks(4, 4).levels(2)),
        (
            "a normal map, lossless",
            3,
            sl().reversible(true).content(Content::Normal),
        ),
    ];
    all.into_iter()
        .map(|(name, channels, params)| (name, channels, params.build().unwrap()))
        .collect()
}

/// An encode spread over threads gives the bytes one thread gives: under
/// the preset and the defaults, lossy and lossless, as HT blocks with and
/// without the sweep that estimates them, in every style, over tiles and
/// under a region of interest; on each executor however its jobs run; and
/// with every block staged before the bound it is due is known.
///
/// Each image goes to the executors in turn, a set to each, staged one way
/// the first time round them and the other way the second: so every
/// executor encodes both images staged both ways, under sets that differ.
/// Nine encodes on threads of every set and image took more than five
/// minutes in a debug build on a runner of two cores.
#[test]
fn threaded_encodes_match_one_thread() {
    let executors = executors();
    let sets = sets();
    assert!(sets.len() >= 2 * executors.len(), "too few sets");
    // The encodes each executor has made of each image staged each way.
    let mut made = vec![[0u32; 4]; executors.len()];
    for (turn, (name, channels, params)) in sets.into_iter().enumerate() {
        let images = [(200u32, 137u32, false), (160, 192, true)];
        for (i, (w, h, dense)) in images.into_iter().enumerate() {
            let px = if dense {
                noise(w, h, channels, 77)
            } else {
                texture(w, h, channels, w ^ h)
            };
            let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
            let want = Encoder::new(params.clone()).encode(&image);
            let at = (turn + i) % executors.len();
            let stale = (turn / executors.len() + i) % 2 == 1;
            let (executor, ex) = &executors[at];
            let mut encoder = spreading(&params, stale);
            let got = encoder.parallel_in(ex.as_ref()).encode(&image);
            assert!(
                got == want,
                "{name}, {w}x{h}, {executor}, stale {stale}: {} bytes against {}",
                got.as_ref().map_or(0, Vec::len),
                want.as_ref().map_or(0, Vec::len)
            );
            made[at][2 * i + usize::from(stale)] += 1;
            // And on its own thread again, with the workers it keeps.
            assert!(encoder.encode(&image) == want, "{name}, {w}x{h}, after");
            want.unwrap_or_else(|e| panic!("{name}, {w}x{h}: {e}"));
        }
    }
    for ((executor, _), made) in executors.iter().zip(&made) {
        assert!(made.iter().all(|&n| n > 0), "{executor}: {made:?}");
    }
}

/// Deep planar components, whose magnitudes are coded wide, and 16-bit
/// rows: as one thread codes them.
#[test]
fn threaded_encodes_of_deep_components_match_one_thread() {
    let (w, h) = (96u32, 80u32);
    let deep: Vec<i32> = (0..w * h)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 9) as i32 - (1 << 22))
        .collect();
    let small: Vec<u8> = texture(w / 2, h / 2, 1, 9);
    let comps = [
        PlaneRef::new(&*deep, w, h, w as usize).precision(24, true),
        PlaneRef::new(&*small, w / 2, h / 2, (w / 2) as usize).subsampling(2, 2),
    ];
    let planar = PlanarImage::new(w, h, &comps);
    let rows: Vec<u16> = (0..w * h * 3).map(|i| (i * 40_503 % 4096) as u16).collect();
    let sixteen = ImageRef16::new(&rows, w, h, (w * 3) as usize, 3).precision(12);
    for reversible in [false, true] {
        let params = EncodeParams::builder()
            .reversible(reversible)
            .code_blocks(16, 16)
            .build()
            .unwrap();
        let mut one = Encoder::new(params.clone());
        let want = (one.encode(&planar).unwrap(), one.encode(&sixteen).unwrap());
        let mut encoder = spreading(&params, true);
        for (executor, ex) in &executors() {
            let mut on = encoder.parallel_in(ex.as_ref());
            let got = (on.encode(&planar).unwrap(), on.encode(&sixteen).unwrap());
            assert!(got == want, "reversible {reversible}, {executor}");
            let mut out = vec![1, 2, 3];
            on.encode_into(&planar, &mut out).unwrap();
            assert!(out == want.0, "reversible {reversible}, {executor}, into");
            on.encode_into(&sixteen, &mut out).unwrap();
            assert!(out == want.1, "reversible {reversible}, {executor}, into");
        }
    }
}

/// Where the last layer's size bounds what is coded, the bound rises as
/// blocks are committed, and a block staged before it rose may have been
/// coded past where the bound stops it. Such a block is staged again, and
/// the encode is the one thread's: here every block is staged under the
/// bound the tile began with, on jobs that run in turn, so that those
/// staged again are the same on every run.
#[test]
fn a_block_the_bound_would_have_stopped_sooner_is_staged_again() {
    // An eighth of it is past the least size that bounds anything.
    let (w, h) = (512u32, 384u32);
    let px = noise(w, h, 3, 5);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for (name, params) in [
        ("the preset", EncodeParams::second_life()),
        (
            "HT blocks",
            EncodeParams::second_life()
                .into_builder()
                .block_style(BlockStyle::HT)
                .ht_sets(HtSets::Multiple)
                .build()
                .unwrap(),
        ),
    ] {
        let want = Encoder::new(params.clone()).encode(&image).unwrap();
        for threads in [1, 2, 7] {
            let mut encoder = spreading(&params, true);
            let ex = InTurn {
                threads,
                reverse: threads == 7,
            };
            assert!(
                encoder.parallel_in(&ex).encode(&image).unwrap() == want,
                "{name}"
            );
            let again = encoder.working.crew.staged_again;
            assert_eq!(again > 0, threads > 1, "{name}, {threads} threads: {again}");
        }
        // Staged under the bound as it stands, on threads that run at
        // once, few or none are; the bytes are the same.
        for (executor, ex) in executors().iter().skip(2).step_by(3) {
            let mut encoder = spreading(&params, false);
            let got = encoder.parallel_in(ex.as_ref()).encode(&image).unwrap();
            assert!(got == want, "{name}, {executor}");
        }
    }
}

/// A job that cannot have the memory it asks for fails the encode with
/// that error, whichever block it was at and whichever job it was, and the
/// encoder then encodes as before.
#[test]
fn a_job_that_fails_fails_the_encode_and_leaves_the_encoder_to_encode() {
    let (w, h) = (160u32, 96u32);
    let px = texture(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for (name, params) in [
        ("the preset", EncodeParams::second_life()),
        (
            "HT to a size",
            EncodeParams::builder()
                .block_style(BlockStyle::HT)
                .layers(&[Layer::Bytes(9000)])
                .build()
                .unwrap(),
        ),
    ] {
        let want = Encoder::new(params.clone()).encode(&image).unwrap();
        for (executor, ex) in &executors() {
            let mut encoder = spreading(&params, false);
            for at in [0, 1, 17, 40] {
                encoder.working.crew.fail_at = Some(at);
                let mut out = vec![7; 9];
                let failed = encoder
                    .parallel_in(ex.as_ref())
                    .encode_into(&image, &mut out);
                assert_eq!(failed, Err(Error::OutOfMemory), "{name}, {executor}, {at}");
                assert!(out.is_empty(), "{name}, {executor}, {at}");
                encoder.working.crew.fail_at = None;
                let got = encoder.parallel_in(ex.as_ref()).encode(&image).unwrap();
                assert!(got == want, "{name}, {executor}, after {at}");
            }
            // On the caller's thread alone the same.
            encoder.working.crew.fail_at = Some(17);
            assert_eq!(encoder.encode(&image), Err(Error::OutOfMemory));
            encoder.working.crew.fail_at = None;
            assert!(
                encoder.encode(&image).unwrap() == want,
                "{name}, {executor}"
            );
        }
    }
}

/// A job refused the room to hand its blocks over fails the encode with
/// that error, though the job that took the blocks before them hands its
/// own over after: it commits its blocks and none of the refused run's,
/// and the encoder then encodes as before.
#[test]
fn a_run_refused_room_fails_the_encode_with_the_runs_before_it_handed_over() {
    let (w, h) = (160u32, 96u32);
    let px = texture(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::second_life();
    let want = Encoder::new(params.clone()).encode(&image).unwrap();
    for threads in [2, 3, 8] {
        let ex = ScopedThreads::new(threads);
        let mut encoder = spreading(&params, false);
        encoder.working.crew.refuse = true;
        let failed = encoder.parallel_in(&ex).encode(&image);
        assert_eq!(failed, Err(Error::OutOfMemory), "{threads} threads");
        encoder.working.crew.refuse = false;
        let got = encoder.parallel_in(&ex).encode(&image).unwrap();
        assert!(got == want, "{threads} threads");
    }
}

/// Coefficients too deep to code are refused with the error of the first
/// block, in the order one thread codes them, that holds them: the same
/// component named, whichever job came to one first.
#[test]
fn the_first_block_that_fails_names_the_error() {
    let (w, h) = (64u32, 64u32);
    // Thirty-two bits in every component, and a region whose shift takes
    // them past the bit-planes a codestream carries.
    let deep: Vec<i32> = (0..w * h)
        .map(|i| (i.wrapping_mul(2_654_435_761)) as i32)
        .collect();
    let comps: Vec<PlaneRef<'_>> = (0..3)
        .map(|_| PlaneRef::new(&*deep, w, h, w as usize).precision(32, true))
        .collect();
    let image = PlanarImage::new(w, h, &comps);
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .code_blocks(8, 8)
        .roi(Roi::new().rect(8, 8, 40, 40))
        .build()
        .unwrap();
    let want = Encoder::new(params.clone()).encode(&image);
    let Err(Error::InvalidParameter(message)) = &want else {
        panic!("an encode of {:?}", want.map(|b| b.len()));
    };
    assert!(message.contains("region of interest shift"), "{message}");
    for (executor, ex) in &executors() {
        for stale in [false, true] {
            let mut encoder = spreading(&params, stale);
            for _ in 0..4 {
                let got = encoder.parallel_in(ex.as_ref()).encode(&image);
                assert_eq!(got, want, "{executor}");
            }
        }
    }
}

/// An executor that returns with the jobs not run has coded nothing: the
/// encode is refused, as a decode on it is, and the encoder then encodes.
#[test]
fn an_executor_that_runs_no_job_is_refused() {
    let (w, h) = (128u32, 128u32);
    let px = texture(w, h, 3, 3);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::second_life();
    let want = Encoder::new(params.clone()).encode(&image).unwrap();
    let idle = Idle(AtomicUsize::new(0));
    let mut encoder = spreading(&params, false);
    let refused = encoder.parallel_in(&idle).encode(&image);
    assert!(
        matches!(refused, Err(Error::ExecutorStopped)),
        "{refused:?}"
    );
    assert_eq!(idle.0.load(Ordering::Relaxed), 1);
    assert!(encoder.encode(&image).unwrap() == want, "on one thread");
}

/// What the threads past the first reserve counts against what the image
/// allows its tiles' layouts, and is what they come to hold: the
/// magnitudes of the largest code-block for each that codes blocks, the
/// transform's working memory for each that transforms a component. An
/// encode that the allowance takes on one thread is refused on eight for
/// the threads' share, and taken on two, which reserve less; at the two
/// together it is taken on eight as well. One thread counts its layouts
/// alone, as it did.
#[test]
fn what_the_threads_reserve_counts_against_what_the_image_allows() {
    // Three components of 2^17 samples and more, each transformed on a
    // thread of its own.
    let (w, h) = (416u32, 320u32);
    let px = texture(w, h, 3, 11);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let mut encoder = Encoder::new(EncodeParams::second_life());
    let want = encoder.encode(&image).unwrap();
    // The layouts' bytes, the copy of the bands kept for the next encode
    // counted with them while it is held, and only where it fits.
    let copy = |e: &Encoder| e.working.laid.held();
    let (counted, alone) = encoder.working.counted;
    let laid = counted - copy(&encoder);
    assert!(laid > 0 && copy(&encoder) > 0);
    assert_eq!(alone, 0, "one thread counts its layouts alone");

    let eight = ScopedThreads::new(8);
    assert!(
        encoder.parallel_in(&eight).encode(&image).unwrap() == want,
        "on eight threads"
    );
    // The magnitudes of a block of 64 by 64, in 32 bits; and of the
    // transform's working memory, the 82 high-pass rows that may wait for
    // their places (a quarter of the component's 320 and two more), a ring
    // of eight rows of 432 samples each (416 and a vector more), and the
    // halves of its longest row with a reflected sample at each end, in
    // floats.
    let magnitudes = 64 * 64 * 4;
    let working = (82 * u64::from(w) + 8 * 432 + 2 * (u64::from(w) / 2 + 2)) * 4;
    let reserved = 7 * magnitudes + 2 * working;
    assert_eq!(encoder.working.counted, (laid + copy(&encoder), reserved));
    // Each thread holds what was counted for it, and the first as much.
    assert_eq!(encoder.working.crew.held(), vec![magnitudes; 8]);
    let held: Vec<u64> = encoder
        .working
        .forwards
        .iter_mut()
        .map(|f| f.get_mut().unwrap().held())
        .collect();
    assert_eq!(held.len(), 3);
    assert!(held.iter().all(|&bytes| bytes <= working), "{held:?}");
    assert!(held.contains(&working), "{held:?}");

    // A byte short of the layouts and the threads' share together.
    encoder.working.most_laid = Some(laid + reserved - 1);
    let refused = encoder.parallel_in(&eight).encode(&image);
    let Err(Error::LimitExceeded { what, value, limit }) = refused else {
        panic!("eight threads within an allowance a byte short of them");
    };
    assert!(what.contains("the threads' working memory"), "{what}");
    assert_eq!((value, limit), (laid + reserved, laid + reserved - 1));
    assert!(
        encoder.encode(&image).unwrap() == want,
        "on one thread, after eight were refused"
    );
    let two = ScopedThreads::new(2);
    assert!(
        encoder.parallel_in(&two).encode(&image).unwrap() == want,
        "on two threads"
    );
    assert_eq!(
        encoder.working.counted,
        (laid + copy(&encoder), magnitudes + working)
    );
    // The two together.
    encoder.working.most_laid = Some(laid + reserved);
    assert!(
        encoder.parallel_in(&eight).encode(&image).unwrap() == want,
        "on eight threads, within the allowance"
    );
    assert!(encoder.encode(&image).unwrap() == want, "on one thread");
    // Layouts past the allowance by themselves are refused as they were,
    // on any number of threads.
    encoder.working.most_laid = Some(laid - 1);
    let on_one = encoder.encode(&image);
    let Err(Error::LimitExceeded { what, .. }) = &on_one else {
        panic!("layouts past the allowance");
    };
    assert!(
        what.contains("layouts") && !what.contains("threads"),
        "{what}"
    );
    assert_eq!(encoder.parallel_in(&eight).encode(&image), on_one);
}

/// Under a region of interest a component's magnitudes are quantised in
/// 64 bits, and each thread counts and reserves those beside the 32-bit
/// ones: twelve bytes a sample of the largest code-block.
#[test]
fn threads_count_the_wide_magnitudes_of_a_region_of_interest() {
    let (w, h) = (416u32, 320u32);
    let px = texture(w, h, 3, 12);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::second_life()
        .into_builder()
        .roi(Roi::new().rect(100, 80, 150, 120))
        .build()
        .unwrap();
    let mut encoder = Encoder::new(params);
    let want = encoder.encode(&image).unwrap();
    assert_eq!(encoder.working.counted.1, 0);
    let five = ScopedThreads::new(5);
    assert!(
        encoder.parallel_in(&five).encode(&image).unwrap() == want,
        "on five threads"
    );
    let magnitudes = 64 * 64 * (4 + 8);
    let working = (82 * u64::from(w) + 8 * 432 + 2 * (u64::from(w) / 2 + 2)) * 4;
    assert_eq!(encoder.working.counted.1, 4 * magnitudes + 2 * working);
    // The caller's thread measured the region's shift with its own, which
    // grew as they were needed; the others reserved theirs.
    let held = encoder.working.crew.held();
    assert!(held[0] >= magnitudes, "{held:?}");
    assert_eq!(held[1..], [magnitudes; 4]);
}

/// A tile with little to code is coded on the caller's thread, and no job
/// is made for it; one with code-blocks enough is spread, over no more
/// threads than have [`blocks::SAMPLES_PER_JOB`] samples each.
#[test]
fn a_small_tile_stays_on_the_callers_thread() {
    /// Counts the jobs it is asked to run, and runs them in turn.
    struct Counting {
        runs: AtomicUsize,
        jobs: AtomicUsize,
    }

    impl Executor for Counting {
        fn threads(&self) -> usize {
            16
        }

        fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
            self.runs.fetch_add(1, Ordering::Relaxed);
            self.jobs.fetch_add(count, Ordering::Relaxed);
            (0..count).for_each(job);
        }
    }

    let per_job = blocks::SAMPLES_PER_JOB;
    for (w, h, channels) in [
        (64u32, 64u32, 3u8),
        (100, 80, 4),
        (128, 128, 3),
        (512, 512, 3),
    ] {
        let px = texture(w, h, channels, 1);
        let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
        let params = EncodeParams::second_life();
        let want = Encoder::new(params.clone()).encode(&image).unwrap();
        let counting = Counting {
            runs: AtomicUsize::new(0),
            jobs: AtomicUsize::new(0),
        };
        let mut encoder = Encoder::new(params);
        assert!(
            encoder.parallel_in(&counting).encode(&image).unwrap() == want,
            "{w}x{h}, {channels} channels"
        );
        let samples = u64::from(w) * u64::from(h) * u64::from(channels);
        let (runs, jobs) = (
            counting.runs.load(Ordering::Relaxed),
            counting.jobs.load(Ordering::Relaxed),
        );
        let most = usize::try_from(samples / per_job).unwrap().min(16);
        if most < 2 {
            assert_eq!((runs, jobs), (0, 0), "{w}x{h}x{channels}");
        } else {
            assert!(runs > 0, "{w}x{h}x{channels}");
            assert!(jobs <= runs * most, "{w}x{h}x{channels}: {jobs} jobs");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 192,
        max_global_rejects: 1 << 16,
        ..ProptestConfig::default()
    })]

    /// Any valid combination of parameters encodes on threads to what it
    /// encodes to on one, or fails with the same error: every tile spread
    /// however small, on jobs that run at once and on jobs that run in
    /// turn with every block staged before its bound is known. A case that
    /// fails on one thread is compared, then put aside and another drawn,
    /// so that every case counted encodes: the cases' parameters are
    /// refused often, and an error compared with itself shows nothing of
    /// the threads.
    #[test]
    fn any_parameters_encode_on_threads_as_on_one(c in encode_cases::case()) {
        let want = c.encode();
        let threads = ScopedThreads::new(3);
        let mut at_once = spreading(&c.params, false);
        let got = c.encode_with(&mut at_once, Some(&threads));
        prop_assert!(got == want, "three threads: {:?}", got.map(|b| b.len()));
        let turns = InTurn { threads: 4, reverse: true };
        let mut in_turn = spreading(&c.params, true);
        let got = c.encode_with(&mut in_turn, Some(&turns));
        prop_assert!(got == want, "in turn: {:?}", got.map(|b| b.len()));
        prop_assume!(want.is_ok(), "fails on one thread");
    }
}
