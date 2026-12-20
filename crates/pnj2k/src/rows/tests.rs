//! Lines given to an [`Outlet`] by hand, in the order a decode gives them
//! and out of it, and past what the limit leaves them.

use std::sync::{Mutex, PoisonError};

use super::{BAND, ChainTap, Outlet, Plan, RowSink, Rows, Source, Tapped, Taps};
use crate::Error;
use crate::output::PixelFormat;

const WIDTH: u32 = 5;
const HEIGHT: u32 = 11;

/// Level 1's rows, each with its place, in the order they come.
#[derive(Default)]
struct Keep(Vec<(u32, Vec<u8>)>);

impl RowSink for Keep {
    fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
        for k in 0..rows.height() {
            self.0.push((rows.top() + k, rows.row(k).to_vec()));
        }
        Ok(())
    }
}

/// Level 1's rows where the lines of `order`, each a channel and a row of
/// the resolution it is taken from, are given in that order and held to
/// `room` bytes as they wait.
fn given(order: &[(u32, u32)], room: u64) -> Result<Vec<(u32, Vec<u8>)>, Error> {
    let level = |width, height, source| Plan {
        width,
        height,
        span: width,
        source,
    };
    let plans = [
        level(2 * WIDTH, 2 * HEIGHT, Source::Decoded),
        level(WIDTH, HEIGHT, Source::Passed { y0: 0 }),
    ];
    let mut sink = Keep::default();
    let mut sent = [0; 2];
    let outlet = Outlet::new(
        &mut sink,
        &mut sent,
        PixelFormat::Rgb8,
        (0, false),
        fearless_simd::Level::new(),
        &plans,
        (false, None),
    )?;
    let outlet = Mutex::new(outlet.within(room, 0));
    for &(c, v) in order {
        let line: Vec<i16> = (0..WIDTH)
            .map(|x| (c * 40 + v * 3 + x) as i16 - 64)
            .collect();
        let at = ChainTap::new(c as usize, 1, 1.0);
        outlet.line(at, 0, v, Tapped::Rev16(&line));
    }
    let outlet = outlet.into_inner().unwrap_or_else(PoisonError::into_inner);
    outlet.finish()?;
    Ok(sink.0)
}

/// Every channel's line of a row, then the next row's.
fn by_row() -> Vec<(u32, u32)> {
    (0..HEIGHT)
        .flat_map(|v| (0..3).map(move |c| (c, v)))
        .collect()
}

/// Every line of a channel, then the next channel's.
fn by_channel() -> Vec<(u32, u32)> {
    (0..3)
        .flat_map(|c| (0..HEIGHT).map(move |v| (c, v)))
        .collect()
}

/// A channel's lines may come all before the next's, or out of order, and
/// make the same rows, top to bottom.
#[test]
fn lines_make_the_same_rows_in_any_order() {
    let want = given(&by_row(), u64::MAX).unwrap();
    assert!(want.iter().map(|(y, _)| *y).eq(0..HEIGHT));
    assert_ne!(want[0].1, want[1].1);
    let backwards = by_channel().into_iter().rev().collect();
    // Every row of a channel once, in steps of seven.
    let scattered = (0..3)
        .flat_map(|c| (0..HEIGHT).map(move |k| (c, k * 7 % HEIGHT)))
        .collect();
    for order in [by_channel(), backwards, scattered] {
        assert!(given(&order, u64::MAX).unwrap() == want, "{order:?}");
    }
}

/// Lines count against the limit while they wait, and their buffers are
/// used again: given a row at a time they fit in what a channel's at once
/// do not.
#[test]
fn lines_that_wait_count_against_the_limit() {
    let least = |order: &[(u32, u32)]| {
        (0..1 << 16)
            .find(|&room| given(order, room).is_ok())
            .expect("room for every line")
    };
    let line = u64::from(WIDTH) * 2;
    let (rows, channels) = (least(&by_row()), least(&by_channel()));
    assert!(rows < channels, "{rows} and {channels}");
    // A buffer of each channel, and every line of the first two.
    assert!(rows >= 3 * line);
    assert!(channels >= 2 * u64::from(HEIGHT) * line);
    const { assert!(HEIGHT > 2 * BAND, "the lists of lines grow twice") };
    let r = given(&by_channel(), channels - 1);
    let Err(Error::LimitExceeded { what, limit, .. }) = r else {
        panic!("{r:?}");
    };
    assert_eq!((what, limit), (crate::decoder::DECODED_BYTES, channels - 1));
}
