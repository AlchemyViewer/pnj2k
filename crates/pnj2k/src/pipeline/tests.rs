use super::*;
use crate::Codestream;
use crate::tier1::fast::NEG;
use crate::transform::tests::analyse_97;
use crate::transform::{BandBuf, Coef, synthesize_level};
use proptest::prelude::*;

/// A main header for one 8-bit component over `x0..x1` by `y0..y1`, one
/// tile, `levels` levels of the 5/3 or the 9/7.
fn header(x0: u32, y0: u32, x1: u32, y1: u32, levels: u8, reversible: bool) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut segment = |code: u16, body: &[u8]| {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    };
    let mut siz = vec![0, 0];
    for v in [x1, y1, x0, y0, x1, y1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(0xFF51, &siz);
    segment(
        0xFF52,
        &[0, 0, 0, 1, 0, levels, 4, 4, 0, u8::from(reversible)],
    );
    let bands = 3 * usize::from(levels) + 1;
    let qcd: Vec<u8> = if reversible {
        std::iter::once(2 << 5)
            .chain(std::iter::repeat_n(10 << 3, bands))
            .collect()
    } else {
        let v: u16 = 8 << 11;
        std::iter::once(2 << 5 | 2)
            .chain((0..bands).flat_map(|_| v.to_be_bytes()))
            .collect()
    };
    segment(0xFF5C, &qcd);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

#[derive(Clone, Debug)]
struct Case {
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    levels: u8,
    reduce: u8,
    seed: u64,
}

fn cases() -> impl Strategy<Value = Case> {
    (0u32..20, 0u32..20, 1u32..48, 1u32..48, 0u8..5, any::<u64>()).prop_flat_map(
        |(x0, y0, w, h, levels, seed)| {
            (0..=levels).prop_map(move |reduce| Case {
                x0,
                y0,
                w,
                h,
                levels,
                reduce,
                seed,
            })
        },
    )
}

/// A little generator for band values.
struct Rng(u64);

impl Rng {
    fn next(&mut self, range: i32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % (2 * range as u64 + 1)) as i32 - range
    }
}

/// The subbands' values in the whole-plane transform's units, band by band
/// in the chain's order, and that transform's output.
fn reference<T: Coef + Default>(
    tile: &Tile,
    top: usize,
    seed: u64,
    range: i32,
    from: impl Fn(i32) -> T,
) -> (Vec<Vec<T>>, Vec<T>) {
    let mut rng = Rng(seed | 1);
    let res = tile.comp_resolutions(0);
    let mut bands = Vec::new();
    for r in &res[..=top] {
        for b in tile.res_bands(r) {
            bands.push(
                (0..b.rect.area())
                    .map(|_| from(rng.next(range)))
                    .collect::<Vec<T>>(),
            );
        }
    }
    let mut cur = bands[0].clone();
    let mut cur_rect = res[0].rect;
    let (mut out, mut line, mut ext) = (Vec::new(), Vec::new(), Vec::new());
    for (r, level) in res[1..=top].iter().enumerate() {
        let rb = tile.res_bands(level);
        let view = |i: usize| BandBuf {
            x0: rb[i].rect.x0,
            y0: rb[i].rect.y0,
            width: rb[i].rect.width(),
            height: rb[i].rect.height(),
            data: &bands[1 + 3 * r + i],
        };
        let ll = BandBuf {
            x0: cur_rect.x0,
            y0: cur_rect.y0,
            width: cur_rect.width(),
            height: cur_rect.height(),
            data: &cur,
        };
        let rr = level.rect;
        synthesize_level(
            &ll,
            &view(0),
            &view(1),
            &view(2),
            (rr.x0, rr.y0, rr.x1, rr.y1),
            &mut out,
            &mut line,
            &mut ext,
        );
        std::mem::swap(&mut cur, &mut out);
        cur_rect = rr;
    }
    (bands, cur)
}

/// Lays a case's tile out.
fn layout(case: &Case, reversible: bool) -> Tile {
    let bytes = header(
        case.x0,
        case.y0,
        case.x0 + case.w,
        case.y0 + case.h,
        case.levels,
        reversible,
    );
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    let mut tile = Tile::default();
    tile.layout(&cs, cs.siz.tile_rect(0), cs.tile_params(0))
        .unwrap();
    tile
}

fn run<T: Lane>(tile: &Tile, c: &mut Chain<T>, ops: &Ops<T>, mut each: impl FnMut(u32, &[T])) {
    let mut t1 = tier1::Decoder::default();
    let mut gather = Vec::new();
    let mut w = Warnings::new(Mode::Lenient);
    let mut ctx = Ctx {
        data: &[],
        tile,
        tile_index: 0,
        t1: &mut t1,
        gather: &mut gather,
        w: &mut w,
        layers: u16::MAX,
        cancel: None,
        level: fearless_simd::Level::new(),
        ahead: None,
        band: 0,
        rows: crate::rows::RowTap::NONE,
    };
    let rect = c.window();
    for y in rect.y0..rect.y1 {
        let line = c.line(y, ops, &mut ctx).unwrap();
        assert_eq!(line.len(), rect.width() as usize);
        each(y, line);
    }
}

/// Fills a chain's strips with whole subbands: `value(band, i, fold)` gives
/// sample `i` of band `band`, `fold` the factor the chain folded in.
fn fill<T: Lane>(c: &mut Chain<T>, unit: f64, value: impl Fn(usize, usize, f64) -> T) {
    // The levels take their halves from the strips filled here.
    for lv in &mut c.levels[..c.level_count] {
        lv.direct = false;
    }
    let count = 1 + 3 * c.level_count;
    for (k, s) in c.strips[..count].iter_mut().enumerate() {
        let fold = if s.band.step == 0.0 {
            1.0
        } else {
            f64::from(s.factor) / (s.band.step * unit)
        };
        // Its samples dequantised already.
        s.integers = false;
        s.samples.clear();
        let w = s.width;
        for y in 0..s.band.rect.height() as usize {
            for x in 0..s.stride {
                s.samples.push(if x < w {
                    value(k, y * w + x, fold)
                } else {
                    T::default()
                });
            }
        }
        s.y0 = s.band.rect.y0;
        s.y1 = s.band.rect.y1;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// The 5/3 line by line, in either width, is the whole-plane 5/3 exactly.
    #[test]
    fn reversible_lines_match_the_whole_plane_transform(case in cases()) {
        for wide in [false, true] {
            let tile = layout(&case, true);
            let top = usize::from(case.levels - case.reduce);
            let (bands, want) = reference::<i32>(&tile, top, case.seed, 300, |v| v);
            let rect = tile.comp_resolutions(0)[top].rect;
            let width = rect.width() as usize;
            let check = |y: u32, line: &[i64]| {
                let row = &want[(y - rect.y0) as usize * width..][..width];
                let row: Vec<i64> = row.iter().map(|&v| i64::from(v)).collect();
                assert_eq!(line, &*row, "row {y} of {case:?}");
            };
            if wide {
                let mut c = Chain::default();
                c.setup(&Setup { tile: &tile, comp: 0, top: top as u8, window: tile.comp_resolutions(0)[top].rect, precision: 8, roi: 0, style: 0 }, &REV_I32, false).unwrap();
                fill(&mut c, 0.5, |k, i, _| bands[k][i]);
                run(&tile, &mut c, &REV_I32, |y, line| {
                    check(y, &line.iter().map(|&v| i64::from(v)).collect::<Vec<_>>());
                });
            } else {
                let mut c = Chain::default();
                c.setup(&Setup { tile: &tile, comp: 0, top: top as u8, window: tile.comp_resolutions(0)[top].rect, precision: 8, roi: 0, style: 0 }, &REV_I16, false).unwrap();
                fill(&mut c, 0.5, |k, i, _| bands[k][i] as i16);
                run(&tile, &mut c, &REV_I16, |y, line| {
                    check(y, &line.iter().map(|&v| i64::from(v)).collect::<Vec<_>>());
                });
            }
        }
    }

    /// The 9/7 line by line in `f32`, K folded in, follows the whole-plane
    /// 9/7 on any subbands.
    #[test]
    fn irreversible_lines_follow_the_whole_plane_transform(case in cases()) {
        let tile = layout(&case, false);
        let top = usize::from(case.levels - case.reduce);
        let (bands, want) = reference::<f32>(&tile, top, case.seed, 60, |v| v as f32);
        let rect = tile.comp_resolutions(0)[top].rect;
        let width = rect.width() as usize;
        let setup = Setup { tile: &tile, comp: 0, top: top as u8, window: tile.comp_resolutions(0)[top].rect, precision: 8, roi: 0, style: 0 };
        let mut c = Chain::default();
        c.setup(&setup, &IRR_F32, false).unwrap();
        fill(&mut c, 0.5, |k, i, fold| (f64::from(bands[k][i]) * fold) as f32);
        run(&tile, &mut c, &IRR_F32, |y, line| {
            let row = &want[(y - rect.y0) as usize * width..][..width];
            for (g, w) in line.iter().zip(row) {
                assert!((g - w).abs() <= 1e-3 * w.abs().max(1.0), "row {y}: {g} vs {w} in {case:?}");
            }
        });
    }

    /// In 16-bit fixed point the 9/7 gives back any 8-bit image, noise
    /// included, within a code value, at every resolution.
    #[test]
    fn fixed_point_lines_give_back_an_image(case in cases(), noise in any::<bool>()) {
        let tile = layout(&case, false);
        let image = picture(&case, noise);
        fixed_point_matches(&case, &tile, &image);
    }
}

/// The lines a chain laid out for `setup` with `ops` gives from `value`'s
/// subbands, its levels holding a ring each where `ring`, else as their
/// size allows.
fn lines_of<T: Lane>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    ring: bool,
    value: &impl Fn(usize, usize) -> T,
) -> Vec<Vec<T>> {
    RING_ONLY.with(|r| r.set(ring));
    let mut c = Chain::default();
    let laid = c.setup(setup, ops, fixed);
    RING_ONLY.with(|r| r.set(false));
    laid.unwrap();
    // Each way is the one asked for: no level whole in a ring, and over
    // the whole resolution every level whole, none past 48 a side.
    let levels = &c.levels[..c.level_count];
    if ring {
        assert!(
            levels.iter().all(|l| !l.whole),
            "a level held whole in a ring"
        );
    } else if c.window == c.rect {
        assert!(
            levels.iter().all(|l| l.whole),
            "a small level not held whole"
        );
    }
    fill(&mut c, 0.5, |k, i, _| value(k, i));
    let mut lines = Vec::new();
    run(tile, &mut c, ops, |_, line| lines.push(line.to_vec()));
    lines
}

/// Whether levels held whole and rings give the same lines from the same
/// subbands, in a window of the case's resolution.
fn whole_matches_ring<T: Lane + PartialEq>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    value: impl Fn(usize, usize) -> T,
) -> bool {
    lines_of(tile, setup, ops, fixed, true, &value)
        == lines_of(tile, setup, ops, fixed, false, &value)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// A level held whole gives the samples a ring of lines gives, in every
    /// sample type, over the whole resolution and over a window that cuts
    /// its right and bottom off, where levels held whole and rings meet.
    #[test]
    fn levels_held_whole_give_the_rings_lines(case in cases(), cut in 0u32..4) {
        for reversible in [true, false] {
            let tile = layout(&case, reversible);
            let top = case.levels - case.reduce;
            let full = tile.comp_resolutions(0)[usize::from(top)].rect;
            let window = Rect {
                x1: full.x1.saturating_sub(cut).max(full.x0 + 1).min(full.x1),
                y1: full.y1.saturating_sub(cut / 2).max(full.y0 + 1).min(full.y1),
                ..full
            };
            let setup = Setup { tile: &tile, comp: 0, top, window, precision: 8, roi: 0, style: 0 };
            let (bands, _) = reference::<i32>(&tile, usize::from(top), case.seed, 300, |v| v);
            let v = |k: usize, i: usize| bands[k][i];
            if reversible {
                prop_assert!(whole_matches_ring(&tile, &setup, &REV_I16, false, |k, i| v(k, i) as i16), "{case:?}");
                prop_assert!(whole_matches_ring(&tile, &setup, &REV_I32, false, v), "{case:?}");
            } else {
                prop_assert!(whole_matches_ring(&tile, &setup, &IRR_I16, true, |k, i| (v(k, i) * 40) as i16), "{case:?}");
                prop_assert!(whole_matches_ring(&tile, &setup, &IRR_F32, false, |k, i| v(k, i) as f32), "{case:?}");
            }
        }
    }
}

/// The lines a chain laid out for `setup` with `ops` gives from `value`'s
/// subbands with a ring at every level, each ring's lines brought through
/// the lifting steps by [`ensure`] where `ensured`, else by [`sweep`].
fn ring_lines<T: Lane>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    ensured: bool,
    value: &impl Fn(usize, usize) -> T,
) -> Vec<Vec<T>> {
    RING_ONLY.with(|r| r.set(true));
    ENSURED_ONLY.with(|r| r.set(ensured));
    let mut c = Chain::default();
    let laid = c.setup(setup, ops, fixed);
    RING_ONLY.with(|r| r.set(false));
    ENSURED_ONLY.with(|r| r.set(false));
    laid.unwrap();
    // Each way is the one asked for: a window from the resolution's first
    // line is swept unless every ring is to be brought by `ensure`.
    let levels = &c.levels[..c.level_count];
    let swept = !ensured && c.window.y0 == c.rect.y0;
    assert!(
        levels.iter().all(|l| l.whole || l.swept() == swept),
        "rings swept {swept} asked for"
    );
    fill(&mut c, 0.5, |k, i, _| value(k, i));
    let mut lines = Vec::new();
    run(tile, &mut c, ops, |_, line| lines.push(line.to_vec()));
    lines
}

/// Whether rings swept and rings brought by [`ensure`] give the same
/// lines from the same subbands.
fn swept_matches_ensured<T: Lane + PartialEq>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    value: impl Fn(usize, usize) -> T,
) -> bool {
    ring_lines(tile, setup, ops, fixed, true, &value)
        == ring_lines(tile, setup, ops, fixed, false, &value)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Rings swept ([`sweep`]), a line loaded at a time and then the
    /// lifting steps it lets run, give the samples of rings whose lines
    /// [`ensure`] brings through the steps, in every sample type, over the
    /// whole resolution and over a window that cuts its right and bottom
    /// off.
    #[test]
    fn rings_swept_give_the_lines_of_rings_ensured(case in cases(), cut in 0u32..4) {
        for reversible in [true, false] {
            let tile = layout(&case, reversible);
            let top = case.levels - case.reduce;
            let full = tile.comp_resolutions(0)[usize::from(top)].rect;
            let window = Rect {
                x1: full.x1.saturating_sub(cut).max(full.x0 + 1).min(full.x1),
                y1: full.y1.saturating_sub(cut / 2).max(full.y0 + 1).min(full.y1),
                ..full
            };
            let setup = Setup { tile: &tile, comp: 0, top, window, precision: 8, roi: 0, style: 0 };
            let (bands, _) = reference::<i32>(&tile, usize::from(top), case.seed, 300, |v| v);
            let v = |k: usize, i: usize| bands[k][i];
            if reversible {
                prop_assert!(swept_matches_ensured(&tile, &setup, &REV_I16, false, |k, i| v(k, i) as i16), "{case:?}");
                prop_assert!(swept_matches_ensured(&tile, &setup, &REV_I32, false, v), "{case:?}");
            } else {
                prop_assert!(swept_matches_ensured(&tile, &setup, &IRR_I16, true, |k, i| (v(k, i) * 40) as i16), "{case:?}");
                prop_assert!(swept_matches_ensured(&tile, &setup, &IRR_F32, false, |k, i| v(k, i) as f32), "{case:?}");
            }
        }
    }
}

/// The largest levels held whole ([`WHOLE`]) give the samples a ring of
/// lines gives, in every sample type: a level of 256 by 256, and one of
/// lines longer than that and fewer of them.
#[test]
fn the_largest_levels_held_whole_give_the_rings_lines() {
    for (w, h) in [(256, 256), (300, 211)] {
        let case = Case {
            x0: 3,
            y0: 6,
            w,
            h,
            levels: 2,
            reduce: 0,
            seed: u64::from(w * h),
        };
        assert!(
            u64::from(w * h) <= WHOLE,
            "{case:?} past the levels held whole"
        );
        for reversible in [true, false] {
            let tile = layout(&case, reversible);
            let window = tile.comp_resolutions(0)[2].rect;
            let setup = Setup {
                tile: &tile,
                comp: 0,
                top: 2,
                window,
                precision: 8,
                roi: 0,
                style: 0,
            };
            let (bands, _) = reference::<i32>(&tile, 2, case.seed, 300, |v| v);
            let v = |k: usize, i: usize| bands[k][i];
            if reversible {
                assert!(
                    whole_matches_ring(&tile, &setup, &REV_I16, false, |k, i| v(k, i) as i16),
                    "{case:?}"
                );
                assert!(
                    whole_matches_ring(&tile, &setup, &REV_I32, false, v),
                    "{case:?}"
                );
            } else {
                assert!(
                    whole_matches_ring(&tile, &setup, &IRR_I16, true, |k, i| (v(k, i) * 40) as i16),
                    "{case:?}"
                );
                assert!(
                    whole_matches_ring(&tile, &setup, &IRR_F32, false, |k, i| v(k, i) as f32),
                    "{case:?}"
                );
            }
        }
    }
}

/// The lines a chain laid out for `setup` with `ops` gives from `value`'s
/// subbands, its levels holding a ring each where `ring`, but for the
/// strips `zeros` names, of zeros: held as zeros ([`Strip::zero`]) where
/// `held`, their samples left as `junk` as an unwritten row's are, and
/// otherwise zeros written out.
#[expect(
    clippy::too_many_arguments,
    reason = "a chain's layout, its subbands and how its zeros are held"
)]
fn lines_with_zeros<T: Lane>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    ring: bool,
    value: &impl Fn(usize, usize) -> T,
    zeros: u64,
    (held, junk): (bool, T),
) -> Vec<Vec<T>> {
    RING_ONLY.with(|r| r.set(ring));
    let mut c = Chain::default();
    let laid = c.setup(setup, ops, fixed);
    RING_ONLY.with(|r| r.set(false));
    laid.unwrap();
    let zero = |k: usize| k < 64 && zeros >> k & 1 == 1;
    let fill_with = if held { junk } else { T::default() };
    fill(
        &mut c,
        0.5,
        |k, i, _| if zero(k) { fill_with } else { value(k, i) },
    );
    if held {
        let count = 1 + 3 * c.level_count;
        for (k, s) in c.strips[..count].iter_mut().enumerate() {
            s.zero = zero(k);
        }
    }
    let mut lines = Vec::new();
    run(tile, &mut c, ops, |_, line| lines.push(line.to_vec()));
    lines
}

/// Whether strips held as zeros give the lines their zeros written out
/// give, in a ring of lines and in levels held whole.
fn zeros_held_as_written<T: Lane + PartialEq>(
    tile: &Tile,
    setup: &Setup<'_>,
    ops: &Ops<T>,
    fixed: bool,
    value: impl Fn(usize, usize) -> T,
    zeros: u64,
    junk: T,
) -> bool {
    [true, false].into_iter().all(|ring| {
        lines_with_zeros(tile, setup, ops, fixed, ring, &value, zeros, (true, junk))
            == lines_with_zeros(tile, setup, ops, fixed, ring, &value, zeros, (false, junk))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Subbands of zeros, as a short prefix's finer ones are, held so and
    /// never written: copied out as zeros, an odd line of two of them
    /// written as zeros where it lies, and a row read where it lies
    /// written first; the lines are those of the zeros written out, in
    /// every sample type.
    #[test]
    fn subbands_held_as_zeros_give_the_lines_of_zeros(case in cases(), zeros in any::<u64>(), all in any::<bool>()) {
        // Half the cases, every subband above the lowest resolution's.
        let zeros = if all { !1 } else { zeros };
        for reversible in [true, false] {
            let tile = layout(&case, reversible);
            let top = case.levels - case.reduce;
            let window = tile.comp_resolutions(0)[usize::from(top)].rect;
            let setup = Setup { tile: &tile, comp: 0, top, window, precision: 8, roi: 0, style: 0 };
            let (bands, _) = reference::<i32>(&tile, usize::from(top), case.seed, 300, |v| v);
            let v = |k: usize, i: usize| bands[k][i];
            if reversible {
                prop_assert!(zeros_held_as_written(&tile, &setup, &REV_I16, false, |k, i| v(k, i) as i16, zeros, 1234), "{case:?}");
                prop_assert!(zeros_held_as_written(&tile, &setup, &REV_I32, false, v, zeros, 1234), "{case:?}");
            } else {
                prop_assert!(zeros_held_as_written(&tile, &setup, &IRR_I16, true, |k, i| (v(k, i) * 40) as i16, zeros, 1234), "{case:?}");
                prop_assert!(zeros_held_as_written(&tile, &setup, &IRR_F32, false, |k, i| v(k, i) as f32, zeros, 1234.5), "{case:?}");
            }
        }
    }
}

/// An 8-bit image, centred on zero, over a case's area: noise, or a smooth
/// picture with a full-contrast checkerboard in one corner.
fn picture(case: &Case, noise: bool) -> Vec<f64> {
    let mut rng = Rng(case.seed | 1);
    let (w, h) = (case.w, case.h);
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            if noise {
                f64::from(rng.next(128).clamp(-128, 127))
            } else if x < w / 2 && y < h / 2 {
                if (x + y) % 2 == 0 { 127.0 } else { -128.0 }
            } else {
                f64::from((x * 7 + y * 5) % 256) - 128.0
            }
        })
        .collect()
}

/// The forward 9/7 of an image over a tile's component, as subbands in the
/// chain's order, and each resolution's low band, coarsest first.
fn analyse(tile: &Tile, image: &[f64]) -> (Vec<Vec<f64>>, Vec<Vec<f64>>) {
    let res = tile.comp_resolutions(0);
    let levels = res.len() - 1;
    let mut cur = image.to_vec();
    let mut highs: Vec<Vec<Vec<f64>>> = Vec::new();
    let mut lows = vec![cur.clone()];
    for r in (1..=levels).rev() {
        let rect = res[r].rect;
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        let h = if w == 0 { 0 } else { h };
        let w = if h == 0 { 0 } else { w };
        // Vertically, then horizontally (F.4.2): the reverse of synthesis.
        for x in 0..w {
            let col: Vec<f64> = (0..h).map(|y| cur[y * w + x]).collect();
            for (y, v) in analyse_97(&col, rect.y0).into_iter().enumerate() {
                cur[y * w + x] = v;
            }
        }
        for y in 0..h {
            let row = analyse_97(&cur[y * w..(y + 1) * w], rect.x0);
            cur[y * w..(y + 1) * w].copy_from_slice(&row);
        }
        let take = |b: &Band| -> Vec<f64> {
            let (xob, yob) = b.orient.offsets();
            let mut out = Vec::new();
            for v in b.rect.y0..b.rect.y1 {
                for u in b.rect.x0..b.rect.x1 {
                    let (x, y) = (2 * u + xob - rect.x0, 2 * v + yob - rect.y0);
                    out.push(cur[y as usize * w + x as usize]);
                }
            }
            out
        };
        highs.push(tile.res_bands(&res[r]).iter().map(take).collect());
        let low = &res[r - 1].rect;
        let mut ll = Vec::new();
        for v in low.y0..low.y1 {
            for u in low.x0..low.x1 {
                ll.push(cur[(2 * v - rect.y0) as usize * w + (2 * u - rect.x0) as usize]);
            }
        }
        cur = ll;
        lows.push(cur.clone());
    }
    let mut bands = vec![cur];
    for level in highs.into_iter().rev() {
        bands.extend(level);
    }
    lows.reverse();
    (bands, lows)
}

fn fixed_point_matches(case: &Case, tile: &Tile, image: &[f64]) {
    for (y, g, w) in fixed_point_lines(case, tile, image) {
        assert!((g - w).abs() <= 1.0, "row {y}: {g} vs {w} in {case:?}");
    }
}

/// An image's samples as the 16-bit fixed point synthesises them from its
/// forward 9/7, in code values, each with its row and the sample it was.
fn fixed_point_lines(case: &Case, tile: &Tile, image: &[f64]) -> Vec<(u32, f64, f64)> {
    let (bands, lows) = analyse(tile, image);
    let top = usize::from(case.levels - case.reduce);
    let rect = tile.comp_resolutions(0)[top].rect;
    let width = rect.width() as usize;
    let unit = f64::from(1u32 << (FIX - 8));
    let setup = Setup {
        tile,
        comp: 0,
        top: top as u8,
        window: tile.comp_resolutions(0)[top].rect,
        precision: 8,
        roi: 0,
        style: 0,
    };
    let mut c = Chain::default();
    c.setup(&setup, &IRR_I16, true).unwrap();
    fill(&mut c, unit / 2.0, |k, i, fold| {
        (bands[k][i] * fold * unit).round() as i16
    });
    let want = &lows[top];
    let mut samples = Vec::new();
    run(tile, &mut c, &IRR_I16, |y, line| {
        let row = &want[(y - rect.y0) as usize * width..][..width];
        for (g, w) in line.iter().zip(row) {
            samples.push((y, f64::from(*g) / unit, *w));
        }
    });
    samples
}

/// The signs of the samples that take each of the forward 9/7's values
/// furthest from zero, over a period of 32 samples: the values a line's
/// odd samples hold after the first step and after the third, its even
/// ones after the second and after the fourth, and the sums of two
/// neighbours of each that the synthesis takes. A value is a sum of the
/// samples by fixed factors, so the samples at one end of their range or
/// the other, by each factor's sign, take it as far as samples can.
fn furthest() -> Vec<Vec<f64>> {
    use crate::transform::kernels as k;
    const N: usize = 32;
    let [alpha, beta, gamma, delta] = [k::ALPHA, k::BETA, k::GAMMA, k::DELTA].map(f64::from);
    // The four stages of each sample of a period.
    let stages = |x: &[f64]| -> [Vec<f64>; 4] {
        let at = |v: &[f64], i: usize| v[i % (N / 2)];
        let (e, o): (Vec<f64>, Vec<f64>) = (0..N / 2).map(|i| (x[2 * i], x[2 * i + 1])).unzip();
        let d1: Vec<f64> = (0..N / 2)
            .map(|i| o[i] + alpha * (e[i] + at(&e, i + 1)))
            .collect();
        let s1: Vec<f64> = (0..N / 2)
            .map(|i| e[i] + beta * (at(&d1, i + N / 2 - 1) + d1[i]))
            .collect();
        let d2: Vec<f64> = (0..N / 2)
            .map(|i| d1[i] + gamma * (s1[i] + at(&s1, i + 1)))
            .collect();
        let s2: Vec<f64> = (0..N / 2)
            .map(|i| s1[i] + delta * (at(&d2, i + N / 2 - 1) + d2[i]))
            .collect();
        [d1, s1, d2, s2]
    };
    let mut patterns = Vec::new();
    for stage in 0..4 {
        for neighbours in [false, true] {
            // What each sample alone adds to the value, or to two of them.
            let pattern = (0..N)
                .map(|j| {
                    let mut x = [0.0; N];
                    x[j] = 1.0;
                    let v = &stages(&x)[stage];
                    let sum = v[4] + if neighbours { v[5] } else { 0.0 };
                    if sum < 0.0 { -1.0 } else { 1.0 }
                })
                .collect();
            patterns.push(pattern);
        }
    }
    patterns
}

/// The images that take the transform's values furthest are those whose
/// rows take one of a line's values furthest and whose columns another's:
/// the 16-bit fixed point gives each back within a code value, so none of
/// its sums or samples has left 16 bits, at one level or at several, the
/// pattern as it is or at twice its size for the level below.
#[test]
fn the_images_that_reach_furthest_stay_within_sixteen_bits() {
    let patterns = furthest();
    for (levels, size) in [(1, 1), (2, 1), (2, 2), (4, 1)] {
        let case = Case {
            x0: 0,
            y0: 0,
            w: 64,
            h: 64,
            levels,
            reduce: 0,
            seed: 1,
        };
        let tile = layout(&case, false);
        for down in &patterns {
            for across in &patterns {
                let image: Vec<f64> = (0..64)
                    .flat_map(|y| (0..64).map(move |x| (x, y)))
                    .map(|(x, y): (usize, usize)| {
                        let sign = down[y / size % 32] * across[x / size % 32];
                        if sign > 0.0 { 127.0 } else { -128.0 }
                    })
                    .collect();
                fixed_point_matches(&case, &tile, &image);
            }
        }
    }
}

/// Fixed point's samples lie about floating point's: over an image of
/// noise, dark, mid-grey or light, their mean is the image's within a
/// hundredth of a code value, and they are within a tenth of one RMS.
///
/// A flat area comes through each level at its own value only where the
/// steps' factors, as 16 bits hold them, multiply out to it, and a step
/// that rounds a half the same way every time moves every sample a little
/// the same way: either leaves the mean of a dark or a light image several
/// hundredths of a code value out after five levels.
#[test]
fn fixed_point_keeps_an_images_mean() {
    for (base, seed) in [(-110.0, 3u64), (0.0, 5), (110.0, 7)] {
        let case = Case {
            x0: 0,
            y0: 0,
            w: 160,
            h: 160,
            levels: 5,
            reduce: 0,
            seed,
        };
        let tile = layout(&case, false);
        let mut rng = Rng(seed);
        let image: Vec<f64> = (0..160 * 160)
            .map(|_| base + f64::from(rng.next(17)))
            .collect();
        let lines = fixed_point_lines(&case, &tile, &image);
        let n = lines.len() as f64;
        let mean = lines.iter().map(|(_, g, w)| g - w).sum::<f64>() / n;
        let square = lines.iter().map(|(_, g, w)| (g - w) * (g - w)).sum::<f64>() / n;
        println!("base {base}: mean {mean:+.4}, RMS {:.4}", square.sqrt());
        assert!(mean.abs() < 0.01, "base {base}: mean {mean}");
        assert!(square.sqrt() < 0.1, "base {base}: RMS {}", square.sqrt());
    }
}

#[test]
fn full_contrast_patterns_stay_within_sixteen_bits() {
    for (w, h) in [(64, 64), (33, 17), (2, 40)] {
        let case = Case {
            x0: 0,
            y0: 0,
            w,
            h,
            levels: 5,
            reduce: 0,
            seed: 1,
        };
        let tile = layout(&case, false);
        // Every 2x2 phase of the checkerboard, and stripes either way.
        for pattern in 0..6u32 {
            let image: Vec<f64> = (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let on = match pattern {
                        0 => (x + y) % 2 == 0,
                        1 => (x + y) % 2 == 1,
                        2 => x % 2 == 0,
                        3 => y % 2 == 0,
                        4 => (x / 2 + y / 2) % 2 == 0,
                        _ => (x % 3 == 0) ^ (y % 2 == 0),
                    };
                    if on { 127.0 } else { -128.0 }
                })
                .collect();
            fixed_point_matches(&case, &tile, &image);
        }
    }
}

proptest! {
    /// The generic Tier-1 decoder's samples are dequantised exactly as the
    /// specialised decoder's rows are, vector forms included, so that a
    /// block's samples do not depend on which decoder took it.
    #[test]
    fn both_decoders_samples_dequantise_alike(
        mags in proptest::collection::vec(any::<u32>(), 1..80),
        factor in 1e-6f64..1e3,
    ) {
        let level = fearless_simd::Level::new();
        let f = factor as f32;
        let mut wide = vec![0f32; mags.len()];
        (IRR_F32.transfer)(level, &mut wide, mags.len(), &mags, mags.len(), f);
        let mut narrow = vec![0i16; mags.len()];
        (IRR_I16.transfer)(level, &mut narrow, mags.len(), &mags, mags.len(), f);
        for (i, &m) in mags.iter().enumerate() {
            let (mag, neg) = (u64::from(m & !NEG), m & NEG != 0);
            prop_assert_eq!((IRR_F32.sample)(mag, neg, f).to_bits(), wide[i].to_bits());
            prop_assert_eq!((IRR_I16.sample)(mag, neg, f), narrow[i]);
        }
    }
}

/// A tile-component of one sample under one decomposition level has one
/// coefficient, in the subband its origin's parities choose (T.800
/// Formula B-15), and each 1D_SR over a signal of length one gives it
/// whole at an even place and halved at an odd one (F.3.6), for either
/// wavelet: the sample is the LL coefficient, half the HL or the LH one,
/// or a quarter of the HH one.
#[test]
#[expect(
    clippy::items_after_statements,
    reason = "the helper stands beside the one loop that calls it"
)]
fn a_lone_coefficient_is_halved_along_each_odd_coordinate() {
    for (x0, y0, band, divisor) in [(0, 0, 0, 1), (1, 0, 1, 2), (0, 1, 2, 2), (1, 1, 3, 4)] {
        let case = Case {
            x0,
            y0,
            w: 1,
            h: 1,
            levels: 1,
            reduce: 0,
            seed: 0,
        };
        let areas = |tile: &Tile| -> Vec<u64> {
            tile.comp_resolutions(0)
                .iter()
                .flat_map(|r| tile.res_bands(r))
                .map(|b| b.rect.area())
                .collect()
        };
        let lone: Vec<u64> = (0..4).map(|k| u64::from(k == band)).collect();
        fn setup(tile: &Tile) -> Setup<'_> {
            Setup {
                tile,
                comp: 0,
                top: 1,
                window: tile.comp_resolutions(0)[1].rect,
                precision: 8,
                roi: 0,
                style: 0,
            }
        }

        let tile = layout(&case, true);
        assert_eq!(areas(&tile), lone, "{case:?}");
        let mut c = Chain::default();
        c.setup(&setup(&tile), &REV_I32, false).unwrap();
        fill(&mut c, 0.5, |_, _, _| 84i32);
        run(&tile, &mut c, &REV_I32, |_, line| {
            assert_eq!(line, [84 / divisor], "{case:?}");
        });
        let mut c = Chain::default();
        c.setup(&setup(&tile), &REV_I16, false).unwrap();
        fill(&mut c, 0.5, |_, _, _| -84i16);
        run(&tile, &mut c, &REV_I16, |_, line| {
            assert_eq!(line, [-84 / divisor as i16], "{case:?}");
        });

        let tile = layout(&case, false);
        assert_eq!(areas(&tile), lone, "{case:?}");
        let mut c = Chain::default();
        c.setup(&setup(&tile), &IRR_F32, false).unwrap();
        fill(&mut c, 0.5, |_, _, fold| (84.0 * fold) as f32);
        run(&tile, &mut c, &IRR_F32, |_, line| {
            let want = 84.0 / divisor as f32;
            assert!((line[0] - want).abs() <= 1e-4, "{} in {case:?}", line[0]);
        });
    }
}
