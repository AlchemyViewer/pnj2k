//! Which textures a corpus holds.

use crate::{Coding, Entry, Kind};

/// Which corpus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scale {
    /// Forty textures of 8 to 512 pixels a side, of every kind, of one to
    /// five channels, reversible and not, mostly in Second Life's preset
    /// and some in other codings: the golden tests' corpus.
    Small,
    /// 160 textures of 32 to 2048 pixels a side in the mix of a viewer's
    /// cache: the benchmarks' corpus.
    Full,
}

/// A cell of the cache's mix: textures of one size class, channel count
/// and wavelet, how many of the cache's 18,701 there were, and how many
/// the full corpus holds.
struct Cell {
    class: u32,
    channels: u8,
    reversible: bool,
    cache: u32,
    count: u32,
}

const fn cell(class: u32, channels: u8, reversible: bool, cache: u32, count: u32) -> Cell {
    Cell {
        class,
        channels,
        reversible,
        cache,
        count,
    }
}

/// The cache's mix, by largest side, read 2026-12-12; every texture of it
/// was of 8-bit components, one tile, 64 by 64 code-blocks and five
/// levels. Two cells of reversible RGBA, five textures between them, are
/// left out; at least one texture of a cell is kept.
const CELLS: [Cell; 29] = [
    cell(32, 3, false, 11, 1),
    cell(32, 3, true, 23, 2),
    cell(32, 4, false, 16, 2),
    cell(32, 4, true, 12, 1),
    cell(64, 3, false, 31, 1),
    cell(64, 3, true, 104, 2),
    cell(64, 4, false, 42, 1),
    cell(64, 4, true, 257, 4),
    cell(128, 3, false, 61, 2),
    cell(128, 3, true, 74, 2),
    cell(128, 4, false, 51, 2),
    cell(128, 4, true, 78, 2),
    cell(256, 3, false, 398, 6),
    cell(256, 3, true, 45, 1),
    cell(256, 4, false, 261, 4),
    cell(256, 4, true, 42, 1),
    cell(512, 3, false, 1812, 18),
    cell(512, 3, true, 113, 1),
    cell(512, 4, false, 758, 8),
    cell(512, 4, true, 72, 1),
    cell(512, 5, false, 154, 2),
    cell(1024, 3, false, 7700, 47),
    cell(1024, 3, true, 688, 4),
    cell(1024, 4, false, 2381, 14),
    cell(1024, 5, false, 100, 1),
    cell(2048, 3, false, 2259, 20),
    cell(2048, 3, true, 580, 5),
    cell(2048, 4, false, 462, 4),
    cell(2048, 5, false, 111, 1),
];

/// Textures of a cell that are not square, as about one in sixteen of the
/// cache's are: by class, the sizes the first of the cell's textures of
/// three channels take, the common oblongs and strips.
fn oblongs(class: u32) -> &'static [(u32, u32)] {
    match class {
        128 => &[(32, 128)],
        256 => &[(16, 256)],
        512 => &[(512, 256), (512, 8)],
        1024 => &[(1024, 512), (1024, 512), (1024, 256)],
        2048 => &[(2048, 1024)],
        _ => &[],
    }
}

/// The kinds a cell's textures take in turn, by channels.
fn kinds(channels: u8) -> &'static [Kind] {
    match channels {
        3 => &[
            Kind::Photo,
            Kind::Normal,
            Kind::Photo,
            Kind::Graphic,
            Kind::Photo,
            Kind::Normal,
            Kind::Flat,
            Kind::Photo,
            Kind::Graphic,
            Kind::Photo,
        ],
        4 => &[
            Kind::Cutout,
            Kind::Blend,
            Kind::Graphic,
            Kind::Cutout,
            Kind::Blend,
            Kind::Normal,
        ],
        _ => &[Kind::Photo],
    }
}

/// The small corpus: width, height, kind, channels, reversible, coding.
const SMALL: [(u32, u32, Kind, u8, bool, Coding); 40] = [
    (8, 8, Kind::Flat, 3, false, Coding::SecondLife),
    (8, 8, Kind::Mask, 1, true, Coding::SecondLife),
    (16, 16, Kind::Graphic, 4, true, Coding::SecondLife),
    (17, 33, Kind::Photo, 3, false, Coding::SecondLife),
    (32, 32, Kind::Photo, 3, false, Coding::SecondLife),
    (32, 32, Kind::Normal, 3, true, Coding::SecondLife),
    (32, 32, Kind::Cutout, 4, false, Coding::SecondLife),
    (33, 17, Kind::Blend, 4, true, Coding::SecondLife),
    (64, 64, Kind::Photo, 3, false, Coding::SecondLife),
    (64, 64, Kind::Graphic, 3, true, Coding::SecondLife),
    (64, 64, Kind::Mask, 1, false, Coding::SecondLife),
    (64, 64, Kind::Mask, 2, false, Coding::SecondLife),
    (64, 64, Kind::Mask, 2, true, Coding::SecondLife),
    (100, 60, Kind::Photo, 3, false, Coding::SecondLife),
    (128, 128, Kind::Cutout, 4, false, Coding::SecondLife),
    (128, 128, Kind::Blend, 4, false, Coding::SecondLife),
    (128, 128, Kind::Normal, 4, false, Coding::SecondLife),
    (128, 128, Kind::Photo, 5, false, Coding::SecondLife),
    (128, 128, Kind::Flat, 3, false, Coding::SecondLife),
    (256, 256, Kind::Photo, 3, false, Coding::SecondLife),
    (256, 256, Kind::Photo, 3, true, Coding::SecondLife),
    (256, 256, Kind::Graphic, 4, false, Coding::SecondLife),
    (256, 64, Kind::Photo, 3, false, Coding::SecondLife),
    (16, 256, Kind::Strip, 3, false, Coding::SecondLife),
    (256, 8, Kind::Strip, 4, false, Coding::SecondLife),
    (512, 512, Kind::Photo, 3, false, Coding::SecondLife),
    (512, 512, Kind::Cutout, 4, false, Coding::SecondLife),
    (64, 64, Kind::Photo, 3, false, Coding::Part1),
    (64, 64, Kind::Photo, 3, true, Coding::Part1),
    (64, 64, Kind::Mask, 1, false, Coding::Part1),
    (128, 128, Kind::Photo, 3, false, Coding::Ht),
    (128, 128, Kind::Cutout, 4, true, Coding::Ht),
    (96, 96, Kind::Mask, 1, false, Coding::Ht),
    (160, 120, Kind::Photo, 3, false, Coding::Tiled),
    (160, 120, Kind::Blend, 4, true, Coding::Tiled),
    (200, 150, Kind::Graphic, 3, false, Coding::Tiled),
    (96, 64, Kind::Photo, 3, false, Coding::Markers),
    (80, 80, Kind::Cutout, 4, true, Coding::Markers),
    (128, 96, Kind::Photo, 3, false, Coding::Packed),
    (64, 64, Kind::Mask, 1, false, Coding::Packed),
];

/// The name an entry's fields give it, `index` telling apart those
/// fields alike.
fn name(
    (width, height, kind, channels, reversible, coding): (u32, u32, Kind, u8, bool, Coding),
    index: usize,
) -> String {
    let wavelet = if reversible { "rev" } else { "irr" };
    let coding = match coding {
        Coding::SecondLife => String::new(),
        other => format!("-{}", other.name()),
    };
    format!(
        "{width}x{height}-{}-{channels}c-{wavelet}{coding}-{index:02}",
        kind.name()
    )
}

/// The textures of a corpus, in a fixed order.
#[must_use]
pub fn entries(scale: Scale) -> Vec<Entry> {
    match scale {
        Scale::Small => SMALL
            .iter()
            .enumerate()
            .map(|(i, &fields)| {
                let (width, height, kind, channels, reversible, coding) = fields;
                Entry {
                    name: name(fields, i),
                    kind,
                    width,
                    height,
                    channels,
                    reversible,
                    coding,
                    seed: i as u32 + 1,
                    weight: 0.0,
                }
            })
            .collect(),
        Scale::Full => full(),
    }
}

fn full() -> Vec<Entry> {
    let cache: u32 = CELLS.iter().map(|c| c.cache).sum();
    let mut out = Vec::new();
    for c in &CELLS {
        let weight = f64::from(c.cache) / f64::from(c.count) / f64::from(cache);
        let oblong = if c.channels == 3 && !c.reversible {
            oblongs(c.class)
        } else {
            &[]
        };
        let kinds = kinds(c.channels);
        for k in 0..c.count as usize {
            let (width, height) = oblong.get(k).copied().unwrap_or((c.class, c.class));
            let thin = width.min(height) * 8 <= width.max(height);
            let kind = if thin {
                Kind::Strip
            } else {
                kinds[k % kinds.len()]
            };
            let fields = (
                width,
                height,
                kind,
                c.channels,
                c.reversible,
                Coding::SecondLife,
            );
            let index = out.len();
            out.push(Entry {
                name: name(fields, index),
                kind,
                width,
                height,
                channels: c.channels,
                reversible: c.reversible,
                coding: Coding::SecondLife,
                seed: 1000 + index as u32,
                weight,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_full_corpus_weighs_one() {
        let all = entries(Scale::Full);
        assert_eq!(all.len(), 160);
        let sum: f64 = all.iter().map(|e| e.weight).sum();
        assert!((sum - 1.0).abs() < 1e-9, "{sum}");
    }

    #[test]
    fn names_are_each_one_texture() {
        for scale in [Scale::Small, Scale::Full] {
            let all = entries(scale);
            let mut names: Vec<_> = all.iter().map(|e| e.name.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), all.len());
        }
    }
}
