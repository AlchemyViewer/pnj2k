//! The time a decode spends in each stage (`Decoder::timings`).
#![cfg(feature = "timing")]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pnj2k::decode::{Executor, ImageMut, PixelFormat, ScopedThreads, Timings};
use pnj2k::encode::{PlanarImage, PlaneRef, Quantisation};
use pnj2k::transcode::{TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

/// An RGB texture with edges, gradients and noise, so that every stage has
/// work.
fn texture(width: u32, height: u32, channels: u8) -> Vec<u8> {
    encoded(width, height, channels, EncodeParams::second_life())
}

/// [`texture`]'s pixels as `params` codes them.
fn encoded(width: u32, height: u32, channels: u8, params: EncodeParams) -> Vec<u8> {
    let mut v = Vec::new();
    let mut seed = 0x7f4a_7c15u32;
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let edge = if (x / 11 + y / 7 + c) % 3 == 0 { 90 } else { 0 };
                v.push((edge + (x + 2 * y + 30 * c) % 150 + (seed >> 28)) as u8);
            }
        }
    }
    let stride = width as usize * usize::from(channels);
    let image = ImageRef::new(&v, width, height, stride, channels);
    Encoder::new(params).encode(&image).unwrap()
}

fn stages(t: &Timings) -> Duration {
    t.parse + t.tier1 + t.wavelet + t.pack + t.other
}

/// On one thread the stages split the call's time between them: they add
/// up to it.
#[test]
fn one_threads_stages_add_up_to_the_call() {
    let data = texture(512, 512, 3);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    for req in [
        DecodeRequest::new(),
        DecodeRequest::new().fixed_point(false),
        DecodeRequest::new().reduce(2),
        DecodeRequest::new().format(PixelFormat::Rgba8),
    ] {
        decoder.decode(&cs, &data, &req).unwrap();
        let t = decoder.timings();
        assert_eq!(stages(&t), t.wall, "{t:?}");
        assert!(t.parse > Duration::ZERO, "{t:?}");
        assert!(t.tier1 > Duration::ZERO, "{t:?}");
        assert!(t.wavelet > Duration::ZERO, "{t:?}");
        assert!(t.pack > Duration::ZERO, "{t:?}");
    }
}

/// Decodes into a caller's buffer and into planes are timed, each its own.
#[test]
fn every_decode_is_timed_afresh() {
    let data = texture(256, 256, 3);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let mut px = vec![0u8; 256 * 256 * 3];
    let out = ImageMut::new(&mut px, 256, 256, 256 * 3);
    decoder
        .decode_into(&cs, &data, &DecodeRequest::new(), out)
        .unwrap();
    let into = decoder.timings();
    assert!(into.tier1 > Duration::ZERO && into.pack > Duration::ZERO);
    decoder
        .decode_planes(&cs, &data, &DecodeRequest::new())
        .unwrap();
    let planes = decoder.timings();
    assert_ne!(planes, into);
    assert!(planes.tier1 > Duration::ZERO && planes.pack > Duration::ZERO);
    // A decode that fails is timed too, up to its failure: refused for its
    // request, with nothing read or decoded.
    let refused = |r: Option<Error>, t: Timings| {
        assert!(matches!(r, Some(Error::InvalidRequest(_))), "{r:?}");
        assert_eq!((t.parse, t.tier1), (Duration::ZERO, Duration::ZERO));
    };
    let req = DecodeRequest::new().format(PixelFormat::Rgba16);
    refused(decoder.decode(&cs, &data, &req).err(), decoder.timings());
    decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
    assert!(decoder.timings().tier1 > Duration::ZERO);
    let req = DecodeRequest::new().srgb(true);
    let planes = decoder.decode_planes(&cs, &data, &req);
    refused(planes.err(), decoder.timings());
}

/// Components too deep for line-based decoding are decoded whole, and
/// split between the stages as lines are.
#[test]
fn components_decoded_whole_are_split_too() {
    let (w, h) = (64u32, 64);
    let samples: Vec<i32> = (0..w * h)
        .map(|i| ((i * 7919) % (1 << 20)) as i32)
        .collect();
    let component = PlaneRef::new(&*samples, w, h, w as usize).precision(20, false);
    let params = EncodeParams::builder().reversible(false).levels(3);
    let data = Encoder::new(params.build().unwrap())
        .encode(&PlanarImage::new(w, h, &[component; 3]))
        .unwrap();
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    decoder
        .decode_planes(&cs, &data, &DecodeRequest::new())
        .unwrap();
    let t = decoder.timings();
    assert!(t.tier1 > Duration::ZERO, "{t:?}");
    assert!(t.wavelet > Duration::ZERO, "{t:?}");
    assert!(t.pack > Duration::ZERO, "{t:?}");
}

/// HT code-blocks are Tier-1's, also where they are decoded straight into
/// the samples the 9/7 takes in floating point. Every one is here: at a
/// step so coarse that no subband has more bit-planes than such samples
/// hold, and of one level, too large to be held whole.
#[test]
fn ht_code_blocks_are_tier1s() {
    let params = EncodeParams::second_life()
        .into_builder()
        .levels(1)
        .quantisation(Quantisation::new().step(1.0 / 32.0));
    let data = encoded(512, 512, 3, params.build().unwrap());
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let data = Transcoder::new(TranscodeParams::new())
        .transcode(&cs, &data)
        .unwrap()
        .bytes;
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    for fixed in [false, true] {
        let req = DecodeRequest::new().fixed_point(fixed);
        decoder.decode(&cs, &data, &req).unwrap();
        let t = decoder.timings();
        assert!(t.tier1 > Duration::ZERO, "fixed {fixed}: {t:?}");
    }
}

/// Runs each job on a thread of its own, while the caller's only waits.
struct Elsewhere;

impl Executor for Elsewhere {
    fn threads(&self) -> usize {
        4
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        std::thread::scope(|s| {
            for i in 0..count {
                s.spawn(move || job(i));
            }
        });
    }
}

/// Over threads each thread's time in a stage is charged to it, also where
/// no job runs on the caller's thread and the stages are all the others'.
/// No time is charged twice, so the stages take at most the call's time on
/// each thread.
///
/// They are not held to what they take on one thread: a clock runs on while
/// its thread waits for a core, and on a busy machine Tier-1 over four
/// threads has taken 2.7 times as long.
#[test]
fn threads_add_their_stages() {
    let data = texture(1024, 1024, 3);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let scoped = ScopedThreads::new(4);
    for (executor, threads) in [(&scoped as &dyn Executor, 4), (&Elsewhere, 5)] {
        let req = DecodeRequest::new().parallel_in(executor);
        decoder.decode(&cs, &data, &req).unwrap();
        let t = decoder.timings();
        assert!(t.tier1 > Duration::ZERO, "{t:?}");
        assert!(t.wavelet > Duration::ZERO, "{t:?}");
        assert!(t.pack > Duration::ZERO, "{t:?}");
        let sum = stages(&t);
        assert!(
            sum >= t.wall && sum <= t.wall * threads,
            "{t:?}: the stages {sum:?} on {threads} threads"
        );
    }
}

/// Runs jobs on the caller's thread, and work of its own before each, as a
/// thread pool runs other work on a thread that waits for a decode's jobs.
struct Busy<'a>(&'a (dyn Fn() + Sync));

impl Executor for Busy<'_> {
    fn threads(&self) -> usize {
        2
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        for i in 0..count {
            (self.0)();
            job(i);
        }
    }
}

/// A codestream whose packets have been read, as `data` came, so that a
/// decode of it reads none.
fn read(data: &[u8]) -> Codestream {
    let mut cs = Codestream::parse(&data[..data.len() / 2], Mode::Lenient).unwrap();
    cs.extend(data).unwrap();
    cs
}

/// What an executor does on a decode's thread beside its jobs is the
/// decode's rest, whatever it does: no stage of it is the decode's.
#[test]
fn an_executors_own_work_is_the_rest() {
    let (data, small) = (texture(512, 512, 3), texture(64, 64, 3));
    let cs = read(&data);
    let took = Mutex::new(Duration::ZERO);
    let work = || {
        let start = Instant::now();
        // Reads the small texture's packets, and waits.
        read(&small);
        std::thread::sleep(Duration::from_millis(2));
        *took.lock().unwrap() += start.elapsed();
    };
    let busy = Busy(&work);
    let mut decoder = Decoder::new();
    let req = DecodeRequest::new().parallel_in(&busy);
    decoder.decode(&cs, &data, &req).unwrap();
    let t = decoder.timings();
    assert_eq!(t.parse, Duration::ZERO, "{t:?}");
    assert!(t.tier1 > Duration::ZERO, "{t:?}");
    let took = *took.lock().unwrap();
    assert!(took > Duration::ZERO && t.other >= took, "{t:?}: {took:?}");
    assert_eq!(stages(&t), t.wall, "{t:?}");
}

/// Decodes another texture before a decode's jobs, and runs them while
/// that decode waits for its own, as a thread pool with several textures
/// to decode does.
struct Stealing<'a>(&'a Codestream, &'a [u8]);

impl Executor for Stealing<'_> {
    fn threads(&self) -> usize {
        2
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        let done = AtomicBool::new(false);
        let jobs = || {
            if !done.swap(true, Ordering::Relaxed) {
                (0..count).for_each(job);
            }
        };
        let busy = Busy(&jobs);
        let req = DecodeRequest::new().parallel_in(&busy);
        let mut decoder = Decoder::new();
        decoder.decode(self.0, self.1, &req).unwrap();
        assert!(
            done.into_inner(),
            "the other decode gave its executor no job"
        );
        let t = decoder.timings();
        assert_eq!(stages(&t), t.wall, "{t:?}");
        assert!(t.tier1 > Duration::ZERO, "{t:?}");
    }
}

/// A decode's job that runs on its own thread inside another decode's wait
/// is in its stages once: not also in the rest, with the time the other
/// decode took.
#[test]
fn a_job_inside_another_decodes_wait_counts_once() {
    let (data, other) = (texture(512, 512, 3), texture(512, 256, 3));
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let another = Codestream::parse(&other, Mode::Lenient).unwrap();
    let stealing = Stealing(&another, &other);
    let mut decoder = Decoder::new();
    let req = DecodeRequest::new().parallel_in(&stealing);
    decoder.decode(&cs, &data, &req).unwrap();
    let t = decoder.timings();
    assert_eq!(stages(&t), t.wall, "{t:?}");
    assert!(t.tier1 > Duration::ZERO, "{t:?}");
}

#[cfg(feature = "rows")]
mod rows {
    use pnj2k::decode::{MipFilter, Mips, RowSink, Rows};
    use pnj2k::encode::Tiles;

    use super::*;

    /// A sink that waits, reads another texture's packets and decodes it
    /// at each band.
    struct Slow<'a> {
        other: (&'a Codestream, &'a [u8]),
        decoder: Decoder,
        /// What the sink's calls took.
        took: Duration,
    }

    impl RowSink for Slow<'_> {
        fn rows(&mut self, _: Rows<'_>) -> Result<(), Error> {
            let start = Instant::now();
            std::thread::sleep(Duration::from_micros(500));
            let (cs, data) = self.other;
            read(data);
            self.decoder.decode(cs, data, &DecodeRequest::new())?;
            let inner = self.decoder.timings();
            assert!(inner.parse > Duration::ZERO && inner.tier1 > Duration::ZERO);
            self.took += start.elapsed();
            Ok(())
        }
    }

    /// A sink's time is the decode's rest, whatever the sink does, a decode
    /// of its own too: the stages add up to the call, and none is the
    /// sink's. So where the decode holds a band of rows, with each way of
    /// making mip levels, and where it makes the image first.
    #[test]
    fn a_sinks_time_is_the_rest() {
        let (across, small) = (texture(128, 128, 3), texture(32, 32, 3));
        let tiles = EncodeParams::second_life()
            .into_builder()
            .tiles(Tiles::new(64, 64));
        let tiled = encoded(128, 128, 3, tiles.build().unwrap());
        let inner = Codestream::parse(&small, Mode::Lenient).unwrap();
        let box_mips = Mips::new();
        let wavelet = Mips::new().filter(MipFilter::Wavelet);
        for (data, mips) in [
            (&across, &box_mips),
            (&across, &wavelet),
            (&tiled, &box_mips),
        ] {
            let cs = read(data);
            let mut sink = Slow {
                other: (&inner, &small),
                decoder: Decoder::new(),
                took: Duration::ZERO,
            };
            let mut decoder = Decoder::new();
            decoder
                .decode_rows(&cs, data, &DecodeRequest::new(), 3, mips, &mut sink)
                .unwrap();
            let t = decoder.timings();
            assert_eq!(t.parse, Duration::ZERO, "{t:?}");
            assert!(t.tier1 > Duration::ZERO, "{t:?}");
            assert!(t.pack > Duration::ZERO, "{t:?}");
            assert!(t.other >= sink.took, "{t:?}: the sink {:?}", sink.took);
            assert_eq!(stages(&t), t.wall, "{t:?}");
        }
    }
}
