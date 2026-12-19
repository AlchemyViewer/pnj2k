use super::*;
use proptest::prelude::*;

/// Every instruction set level the host can run, best first.
fn levels() -> Vec<Level> {
    let best = Level::new();
    let mut all = vec![best];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        all.extend(best.as_avx512().map(Level::Avx512));
        all.extend(best.as_avx2().map(Level::Avx2));
        all.extend(best.as_sse4_2().map(Level::Sse4_2));
        all.extend(best.as_sse2().map(Level::Sse2));
    };
    all.push(Level::baseline());
    all
}

proptest! {
    /// Every level makes the scalar kernel's row: of one to four channels,
    /// from a level above of any width, odd ones and one pixel wide too,
    /// one row high or two, with nothing after the rows or more.
    #[test]
    fn every_level_halves_a_row_as_the_scalar_kernel(
        ch in 1usize..=4,
        above in 1usize..400,
        one_row: bool,
        slack in prop_oneof![Just(0usize), 1usize..200],
        seed: u64,
    ) {
        let len = above * ch + slack;
        let mut state = seed | 1;
        let mut bytes = || -> Vec<u8> {
            (0..len)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    (state >> 24) as u8
                })
                .collect()
        };
        let a = bytes();
        let b = if one_row { a.clone() } else { bytes() };
        let width = (above / 2).max(1);
        let mut want = vec![0u8; width * ch];
        kernels::halve_row(&mut want, &a, &b, above, ch, 0);
        for level in levels() {
            let mut got = vec![0xA5u8; width * ch];
            row(level, &mut got, &a, &b, above, ch);
            prop_assert_eq!(&got, &want, "{:?}, {} channels, {} wide", level, ch, above);
        }
    }
}

/// Rows of extremes, where a sum's rounding and its carry into a ninth
/// bit show: every pixel 255, 0, and the four of a mean differing.
#[test]
fn extremes_round_as_the_scalar_kernel() {
    for ch in 1..=4 {
        for above in [64, 128, 130, 257, 1024] {
            for (pa, pb) in [(255u8, 255u8), (0, 0), (255, 0), (1, 2), (254, 255)] {
                let a: Vec<u8> = (0..above * ch)
                    .map(|i| if i % 3 == 0 { pa } else { pb })
                    .collect();
                let b: Vec<u8> = (0..above * ch)
                    .map(|i| if i % 5 == 0 { pb } else { pa })
                    .collect();
                let width = above / 2;
                let mut want = vec![0u8; width * ch];
                kernels::halve_row(&mut want, &a, &b, above, ch, 0);
                for level in levels() {
                    let mut got = vec![0u8; width * ch];
                    row(level, &mut got, &a, &b, above, ch);
                    assert_eq!(got, want, "{level:?}, {ch} channels, {above} wide");
                }
            }
        }
    }
}
