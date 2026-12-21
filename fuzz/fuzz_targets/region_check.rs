//! A region of any bytes, cut at any length and at any discard, decodes to
//! the pixels and samples a decode of the whole image has there, spread
//! over threads or not, and over threads of several groups, which split a
//! tile's rows into two bands, or not.
//!
//! The input's first two bytes choose the decode as `decode`'s do, the
//! next four the region: its left edge, top edge, width and height, each in
//! 255ths of the image's as decoded, and the seventh the threads the
//! region's decode spreads over: bits 0-1 one less than their number, bit
//! 2 threads of two groups, or of three where bit 3 says, bit 4 those
//! groups' jobs run in turn on the caller's thread. The rest is the
//! codestream.

use pnj2k::{
    Codestream, DecodeRequest, Decoder, Error, Limits, Mode,
    decode::{Executor, Pixels, Plane, Samples, ScopedThreads},
};

/// Threads in groups ([`Executor::groups`]), as an executor of a pool for
/// each of a processor's cache groups is: a decode into pixels on two
/// threads or more splits a tile's rows into two bands, each decoded by
/// the jobs of a group. Its jobs run as [`ScopedThreads`]' do, or in turn
/// on the caller's thread, which the trait allows too.
struct Grouped {
    threads: usize,
    groups: usize,
    in_turn: bool,
}

impl Executor for Grouped {
    fn threads(&self) -> usize {
        self.threads
    }

    fn groups(&self) -> usize {
        self.groups
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if self.in_turn {
            (0..count).for_each(job);
        } else {
            ScopedThreads::new(self.threads).run(count, job);
        }
    }
}

pub(crate) fn check(input: &[u8]) {
    let [a, b, rx, ry, rw, rh, t, data @ ..] = input else {
        return;
    };
    let scoped = ScopedThreads::new(usize::from(t & 3) + 1);
    let grouped = Grouped {
        threads: usize::from(t & 3) + 1,
        groups: 2 + usize::from(t >> 3 & 1),
        in_turn: t & 16 != 0,
    };
    let threads: &dyn Executor = if t & 4 != 0 { &grouped } else { &scoped };
    let reduce = a & 7;
    let mode = if a & 8 == 0 {
        Mode::Lenient
    } else {
        Mode::Strict
    };
    let planes = a & 16 != 0;
    let layers = (a >> 5).checked_sub(1).map(u16::from);
    let len = if *b == 255 {
        data.len()
    } else {
        data.len() * usize::from(*b) / 255
    };
    let data = &data[..len];
    let limits = Limits::default()
        .max_area(1 << 20)
        .max_components(8)
        .max_tiles(1024)
        .max_code_blocks(1 << 14)
        .max_decoded_bytes(64 << 20);
    let Ok(cs) = Codestream::parse(data, pnj2k::ParseOptions::new().mode(mode).limits(limits))
    else {
        return;
    };
    let n = if planes {
        cs.info().components
    } else {
        cs.info().components.min(4)
    };
    // Raw components keep the region's coordinates tied to component 0,
    // including JP2 files whose channel mapping reorders their components.
    let mut req = DecodeRequest::new().reduce(reduce).components(0..n);
    if let Some(l) = layers {
        req = req.layers(l);
    }
    // The region in 255ths of the image as the whole decode has it, or as
    // the image's size suggests where that fails.
    let rough = (
        (cs.info().width >> reduce).max(1),
        (cs.info().height >> reduce).max(1),
    );
    let region = |(w, h): (u32, u32)| {
        let part = |n: u32, f: u8| (u64::from(n) * u64::from(f) / 255) as u32;
        (part(w, *rx), part(h, *ry), part(w, *rw), part(h, *rh))
    };
    let mut decoder = Decoder::new();
    if planes {
        let req = req.float_planes(b & 1 == 1);
        let whole = decoder.decode_planes(&cs, data, &req);
        let first = whole.as_ref().ok().and_then(|w| w.planes().first());
        let frame = first.map_or(rough, |p| (p.width(), p.height()));
        let (x, y, w, h) = region(frame);
        let req = req.region(x, y, w, h);
        let part = decoder.decode_planes(&cs, data, &req);
        let spread = decoder.decode_planes(&cs, data, &req.clone().parallel_in(threads));
        check_threaded(
            &part.as_ref().map(|_| ()).map_err(Clone::clone),
            &spread.as_ref().map(|_| ()).map_err(Clone::clone),
        );
        if let (Ok(one), Ok(many)) = (&part, &spread) {
            assert_eq!(one.warnings(), many.warnings());
            assert_eq!(one.reach(), many.reach());
            assert_eq!(one.planes().len(), many.planes().len());
            for (a, b) in one.planes().iter().zip(many.planes()) {
                assert_eq!(
                    (a.origin(), a.width(), a.height(), a.precision(), a.signed()),
                    (b.origin(), b.width(), b.height(), b.precision(), b.signed()),
                );
                // Matching NaNs compare as they do in the crop check;
                // derived PartialEq would reject even identical planes.
                assert!(same_samples(a, b), "threaded samples differ");
            }
        }
        let Ok(whole) = whole else {
            // A smaller region can succeed where the whole image exceeds
            // the memory limit or includes a damaged tile it does not need.
            return;
        };
        if !nonempty_region(&cs, reduce, n, (x, y, w, h)) {
            assert!(matches!(part, Err(Error::InvalidRequest(_))));
            return;
        }
        let part = part.expect("a nonempty region of a decoded image must decode");
        assert_eq!(whole.planes().len(), part.planes().len());
        for (f, p) in whole.planes().iter().zip(part.planes()) {
            assert!(same_samples(f, p), "a region's samples differ");
        }
    } else {
        let req = req.fixed_point(b & 1 == 1);
        let whole = decoder.decode(&cs, data, &req);
        let frame = whole.as_ref().map_or(rough, |w| (w.width(), w.height()));
        let (x, y, w, h) = region(frame);
        let req = req.region(x, y, w, h);
        let part = decoder.decode(&cs, data, &req);
        let spread = decoder.decode(&cs, data, &req.clone().parallel_in(threads));
        check_threaded(&part, &spread);
        let Ok(whole) = whole else {
            return;
        };
        if !nonempty_region(&cs, reduce, n, (x, y, w, h)) {
            assert!(matches!(part, Err(Error::InvalidRequest(_))));
            return;
        }
        let part = part.expect("a nonempty region of a decoded image must decode");
        let (pw, ph) = (w.min(frame.0 - x), h.min(frame.1 - y));
        assert_eq!((part.width(), part.height()), (pw, ph));
        let at = (x, y, pw, ph);
        let channels = whole.format().channels();
        let same = match (whole.pixels(), part.pixels()) {
            (Pixels::U8(f), Pixels::U8(p)) => crop(f, frame.0, channels, at) == *p,
            (Pixels::U16(f), Pixels::U16(p)) => crop(f, frame.0, channels, at) == *p,
            _ => false,
        };
        assert!(same, "a region's pixels differ");
    }
}

/// Extra worker buffers count toward the decoded-byte limit. That is the
/// only permitted success-to-error difference for the identical request.
fn check_threaded<T: std::fmt::Debug + PartialEq>(
    one: &Result<T, Error>,
    spread: &Result<T, Error>,
) {
    if matches!(
        spread,
        Err(Error::LimitExceeded {
            what: "decoded bytes",
            ..
        })
    ) && (one.is_ok()
        || matches!(
            one,
            Err(Error::LimitExceeded {
                what: "decoded bytes",
                ..
            })
        ))
    {
        return;
    }
    assert_eq!(one, spread);
}

/// Whether the requested rectangle contains a sample of every selected
/// component, calculated from the public reference-grid metadata.
fn nonempty_region(
    cs: &Codestream,
    reduce: u8,
    components: u16,
    (x, y, w, h): (u32, u32, u32, u32),
) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let info = cs.info();
    let first = cs.components()[0];
    let axis = |offset: u32, size: u32, at: u32, len: u32, sub: u8| {
        let step = u64::from(sub) << reduce;
        let start = u64::from(offset).div_ceil(step) + u64::from(at);
        let image_end = u64::from(offset) + u64::from(size);
        (
            start * step,
            ((start + u64::from(len)) * step).min(image_end),
        )
    };
    let (x0, x1) = axis(info.x_offset, info.width, x, w, first.dx);
    let (y0, y1) = axis(info.y_offset, info.height, y, h, first.dy);
    cs.components()[..usize::from(components)].iter().all(|c| {
        let dx = u64::from(c.dx) << reduce;
        let dy = u64::from(c.dy) << reduce;
        x0.div_ceil(dx) < x1.div_ceil(dx) && y0.div_ceil(dy) < y1.div_ceil(dy)
    })
}

/// Whether a region's plane holds the samples the whole image's plane of
/// the component has where the region's lies.
fn same_samples(whole: &Plane, part: &Plane) -> bool {
    let (Some(x), Some(y)) = (
        part.origin().0.checked_sub(whole.origin().0),
        part.origin().1.checked_sub(whole.origin().1),
    ) else {
        return false;
    };
    if x + part.width() > whole.width() || y + part.height() > whole.height() {
        return false;
    }
    let at = (x, y, part.width(), part.height());
    let w = whole.width();
    match (whole.samples(), part.samples()) {
        (Samples::I32(f), Samples::I32(p)) => crop(f, w, 1, at) == *p,
        (Samples::I64(f), Samples::I64(p)) => crop(f, w, 1, at) == *p,
        (Samples::F32(f), Samples::F32(p)) => crop(f, w, 1, at)
            .iter()
            .zip(p)
            .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())),
        (Samples::F64(f), Samples::F64(p)) => crop(f, w, 1, at)
            .iter()
            .zip(p)
            .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())),
        _ => false,
    }
}

/// The `w` by `h` samples at `x`, `y` of rows `width` pixels of `n`
/// samples long.
fn crop<T: Copy>(v: &[T], width: u32, n: usize, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<T> {
    let mut out = Vec::with_capacity(w as usize * h as usize * n);
    for row in y..y + h {
        let start = (row as usize * width as usize + x as usize) * n;
        out.extend_from_slice(&v[start..start + w as usize * n]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "assertion `left == right` failed")]
    fn a_threaded_success_to_error_regression_fails() {
        check_threaded(&Ok(1u8), &Err(Error::InvalidRequest("regression")));
    }

    #[test]
    fn worker_memory_can_exceed_a_limit_the_serial_decode_meets() {
        let extra_buffers = Err(Error::LimitExceeded {
            what: "decoded bytes",
            value: 101,
            limit: 100,
        });
        check_threaded(&Ok(1u8), &extra_buffers);
    }

    #[test]
    #[should_panic(expected = "assertion `left == right` failed")]
    fn other_limits_cannot_hide_a_threaded_regression() {
        check_threaded(
            &Ok(1u8),
            &Err(Error::LimitExceeded {
                what: "layout bytes in a tile",
                value: 101,
                limit: 100,
            }),
        );
    }
}
