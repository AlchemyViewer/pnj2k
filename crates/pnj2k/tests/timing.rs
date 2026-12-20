//! The time a decode spends in each stage (`Decoder::timings`).
#![cfg(feature = "timing")]

use std::time::Duration;

use pnj2k::decode::{Executor, ImageMut, PixelFormat, ScopedThreads, Timings};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

/// An RGB texture with edges, gradients and noise, so that every stage has
/// work.
fn texture(width: u32, height: u32, channels: u8) -> Vec<u8> {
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
    Encoder::new(EncodeParams::second_life())
        .encode(&image)
        .unwrap()
}

fn stages(t: &Timings) -> Duration {
    t.parse + t.tier1 + t.wavelet + t.pack + t.other
}

/// On one thread the stages split the call's time between them: they add
/// up to it, give or take the reading of the clock.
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
        let sum = stages(&t);
        let slack = t.wall / 20 + Duration::from_micros(200);
        assert!(
            sum <= t.wall + slack && sum + slack >= t.wall,
            "{t:?}: the stages {sum:?}"
        );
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
        let req = DecodeRequest::new().executor(executor);
        decoder.decode(&cs, &data, &req).unwrap();
        let t = decoder.timings();
        assert!(t.tier1 > Duration::ZERO, "{t:?}");
        assert!(t.wavelet > Duration::ZERO, "{t:?}");
        assert!(t.pack > Duration::ZERO, "{t:?}");
        let slack = t.wall / 20 + Duration::from_micros(200);
        let sum = stages(&t);
        assert!(
            sum + slack >= t.wall && sum <= t.wall * threads + slack,
            "{t:?}: the stages {sum:?} on {threads} threads"
        );
    }
}
