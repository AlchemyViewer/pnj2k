//! The memory a tile's layout and its packets hold, from headers and
//! packet data a few bytes long.
//!
//! The global allocator here counts the bytes each thread holds, and the
//! most it has held at once.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use pnj2k::{Codestream, Error, Limits, Mode};

struct Counting;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn grow(n: usize) {
    let _ = LIVE.try_with(|live| {
        let now = live.get() + n as isize;
        live.set(now);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
    });
}

fn shrink(n: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get() - n as isize));
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        shrink(layout.size());
        grow(new_size);
        // SAFETY: as for alloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrink(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MB: usize = 1 << 20;

/// Runs `f`, giving what it returned, the most bytes this thread held at
/// once while it ran beyond those it held before, and the bytes it held
/// after.
fn measure<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let base = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let out = f();
    let peak = PEAK.with(Cell::get) - base;
    let held = LIVE.with(Cell::get) - base;
    (out, peak.max(0) as usize, held.max(0) as usize)
}

fn segment(b: &mut Vec<u8>, code: u16, body: &[u8]) {
    b.extend_from_slice(&code.to_be_bytes());
    b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    b.extend_from_slice(body);
}

/// SIZ for a `width` x `height` image of tiles `tile` square, its
/// components of 8 bits each `dx` x `dy` apart.
fn siz(width: u32, height: u32, tile: u32, comps: &[(u8, u8)]) -> Vec<u8> {
    let mut s = vec![0, 0];
    for v in [width, height, 0, 0, tile, tile, 0, 0] {
        s.extend_from_slice(&v.to_be_bytes());
    }
    s.extend_from_slice(&(comps.len() as u16).to_be_bytes());
    for &(dx, dy) in comps {
        s.extend_from_slice(&[7, dx, dy]);
    }
    s
}

/// An empty tile-part of tile `t`.
fn empty_tile_part(b: &mut Vec<u8>, t: u16) {
    b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
    b.extend_from_slice(&t.to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
}

/// A `side` x `side` image of one component and one tile, no levels, its
/// precincts one sample square, so its code-blocks too; one empty
/// tile-part.
fn tiny_precincts(side: u32) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    segment(&mut b, 0xFF51, &siz(side, side, side, &[(1, 1)]));
    segment(&mut b, 0xFF52, &[1, 0, 0, 1, 0, 0, 4, 4, 0, 1, 0x00]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    empty_tile_part(&mut b, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// A `tiles` x 1 image of tiles one sample square and `comps` components,
/// 32 decomposition levels; every tile has one empty tile-part.
fn many_tiles(tiles: u32, comps: usize) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    segment(&mut b, 0xFF51, &siz(tiles, 1, 1, &vec![(1, 1); comps]));
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 32, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x41, 0x48, 0x10]);
    for t in 0..tiles {
        empty_tile_part(&mut b, t as u16);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// A tile's layout past the limits is refused before it is made: a header
/// of a few dozen bytes asks for four million code-blocks and precincts.
#[test]
fn a_layout_past_its_limit_is_refused_before_it_is_made() {
    let data = tiny_precincts(2048);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let (reach, peak, _) = measure(|| cs.reach(&data));
    assert!(
        matches!(reach, Err(Error::LimitExceeded { .. })),
        "{reach:?}"
    );
    assert!(peak < MB, "{} KB", peak >> 10);
}

/// A layout within the limits takes the memory its code-blocks, precincts
/// and tag trees need, and the limit counts all of them.
#[test]
fn a_layout_takes_what_it_needs_and_its_limit_counts_it() {
    let data = tiny_precincts(512);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let (reach, peak, _) = measure(|| cs.reach(&data));
    reach.unwrap();
    // 262,144 code-blocks and precincts, about 120 bytes each.
    assert!(peak < 40 * MB, "{} MB", peak / MB);
    let limits = Limits::default().max_layout_bytes(16 << 20);
    let cs = Codestream::parse_with_limits(&data, Mode::Lenient, limits).unwrap();
    let (reach, peak, _) = measure(|| cs.reach(&data));
    assert!(matches!(reach, Err(Error::LimitExceeded { .. })));
    assert!(peak < MB, "{} KB", peak >> 10);
}

/// The layouts a codestream that has been extended keeps, one per tile,
/// are held to the limit together: here 32 tiles of 256 components of 32
/// levels each, from 1.3 KB.
#[test]
fn extended_tiles_hold_no_more_layout_than_the_limit() {
    let data = many_tiles(32, 256);
    let parse =
        |limits| Codestream::parse_with_limits(&data[..data.len() - 2], Mode::Lenient, limits);
    let limits = Limits::default().max_layout_bytes(16 << 20);
    let mut cs = parse(limits).unwrap();
    let (extended, peak, _) = measure(|| cs.extend(&data));
    assert!(
        matches!(extended, Err(Error::LimitExceeded { .. })),
        "{extended:?}"
    );
    assert!(peak < 24 * MB, "{} MB", peak / MB);
    let mut cs = parse(Limits::default()).unwrap();
    let (extended, _, held) = measure(|| cs.extend(&data));
    extended.unwrap();
    assert!(held < 256 * MB, "{} MB", held / MB);
}

/// Two tiles 8 samples square of one component, no levels and precincts
/// one sample square, so code-blocks too, in an image whose origin cuts
/// the first tile to half the second: 32 precincts and 64. Each tile has
/// one empty tile-part.
fn halved_first_tile() -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut s = vec![0, 0];
    for v in [16u32, 8, 4, 0, 8, 8, 0, 0] {
        s.extend_from_slice(&v.to_be_bytes());
    }
    s.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &s);
    segment(&mut b, 0xFF52, &[1, 0, 0, 1, 0, 0, 4, 4, 0, 1, 0x00]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    empty_tile_part(&mut b, 0);
    empty_tile_part(&mut b, 1);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// An extend refuses a tile past the limit on its precincts or code-blocks
/// as a read of the tile alone does, whatever layouts of other tiles the
/// codestream holds beside it: only a layout past what they leave of the
/// limit on layout bytes is refused as theirs together. Found by the
/// extension fuzz target: the extend gave the count as layout bytes across
/// tiles, the other tiles' bytes added to it, and so gave one value
/// extended at once and another extended from a shorter prefix.
#[test]
fn a_tile_past_the_count_limit_is_refused_as_such_beside_others() {
    let data = halved_first_tile();
    let limits = Limits::default().max_code_blocks(48);
    let parse = |data: &[u8]| Codestream::parse_with_limits(data, Mode::Lenient, limits);
    let cs = parse(&data).unwrap();
    // A reach lays each tile out alone.
    let alone = cs.reach(&data).unwrap_err();
    assert!(
        matches!(
            alone,
            Error::LimitExceeded {
                what: "precincts in a tile",
                ..
            }
        ),
        "{alone:?}"
    );
    assert_eq!(cs.clone().extend(&data), Err(alone.clone()));
    // Extended from a prefix that holds the first tile alone.
    let first = data.len() - 2 - 14;
    let mut extended = parse(&data[..first]).unwrap();
    extended.extend(&data[..first]).unwrap();
    assert_eq!(extended.extend(&data), Err(alone));
}

/// Packet header bits as bytes, a zero bit stuffed after every 0xFF byte
/// (T.800 B.10.1).
fn stuffed(bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut byte, mut n) = (0u8, 0);
    let room = |out: &Vec<u8>| if out.last() == Some(&0xFF) { 7 } else { 8 };
    for &bit in bits {
        byte = byte << 1 | bit;
        n += 1;
        if n == room(&out) {
            out.push(byte);
            (byte, n) = (0, 0);
        }
    }
    if n > 0 {
        out.push(byte << (room(&out) - n));
    } else if out.last() == Some(&0xFF) {
        out.push(0);
    }
    out
}

/// One 64 x 64 code-block, termination on every pass, `packets` layers:
/// each packet gives the block 164 passes of no bytes.
fn zero_length_passes(packets: u16) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    segment(&mut b, 0xFF51, &siz(64, 64, 64, &[(1, 1)]));
    let l = packets.to_be_bytes();
    segment(&mut b, 0xFF52, &[0, 0, l[0], l[1], 0, 0, 4, 4, 0x04, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    let mut body = Vec::new();
    for p in 0..packets {
        // Non-empty, included, no zero bit-planes when first: 164 passes,
        // no length-bits increment, then 164 lengths of three zero bits.
        let mut bits: Vec<u8> = vec![1, 1];
        if p == 0 {
            bits.push(1);
        }
        bits.extend([1; 16]);
        bits.push(0);
        bits.extend([0; 164 * 3]);
        body.extend(stuffed(&bits));
    }
    let len = 14 + body.len() as u32;
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&len.to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&body);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// What a codestream that has been extended holds grows with its input,
/// not with the coding passes its packet headers count.
#[test]
fn contributions_stay_proportionate_to_the_input() {
    let data = zero_length_passes(2000);
    let (cs, _, held) = measure(|| {
        let mut cs = Codestream::parse(&data[..data.len() - 2], Mode::Lenient).unwrap();
        cs.extend(&data).unwrap();
        cs
    });
    assert!(cs.reach(&data).unwrap().is_complete());
    assert!(held < 8 * data.len(), "{held} B held for {} B", data.len());
}

/// `tiles` tiles of 64 x 64 in a row, each of 256 4 x 4 code-blocks in
/// precincts of their own, termination on every pass and 37 bit-planes:
/// one packet a precinct gives its block 109 passes of no bytes.
fn growing_tiles(tiles: u32) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    segment(&mut b, 0xFF51, &siz(64 * tiles, 64, 64, &[(1, 1)]));
    segment(&mut b, 0xFF52, &[1, 0, 0, 1, 0, 0, 0, 0, 0x04, 1, 0x22]);
    segment(&mut b, 0xFF5C, &[0xE0, 31 << 3]);
    // Non-empty, included, no zero bit-planes, 109 passes (37 and more:
    // 1111 11111 and seven bits), no length-bits increment, then 109
    // lengths of three zero bits.
    let mut bits: Vec<u8> = vec![1, 1, 1];
    bits.extend([1; 9]);
    bits.extend((0..7).rev().map(|i| ((109 - 37) >> i & 1) as u8));
    bits.push(0);
    bits.extend([0; 109 * 3]);
    let packet = stuffed(&bits);
    for t in 0..tiles {
        let body = packet.repeat(256);
        let len = 14 + body.len() as u32;
        b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        b.extend_from_slice(&(t as u16).to_be_bytes());
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
        b.extend_from_slice(&body);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// The contributions an extended codestream's tiles add as their packets
/// are read count against the limit with every tile it keeps, within the
/// one call that reads them: each tile here fits it alone, three do not.
#[test]
fn growing_tiles_hold_no_more_layout_than_the_limit() {
    let limit = 3 * MB / 2;
    let limits = Limits::default().max_layout_bytes(limit as u64);
    for (tiles, fits) in [(1, true), (3, false)] {
        let data = growing_tiles(tiles);
        let mut cs =
            Codestream::parse_with_limits(&data[..data.len() - 2], Mode::Lenient, limits).unwrap();
        let (extended, peak, _) = measure(|| cs.extend(&data));
        assert_eq!(extended.is_ok(), fits, "{tiles} tiles: {extended:?}");
        assert!(peak < limit + MB / 4, "{tiles} tiles: {} KB", peak >> 10);
    }
}

/// One tile of the reference grid's point (1, 1), and `comps` components
/// sampled every 255 points, none of which samples it, of 32 levels.
fn empty_components(comps: u16) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut s = vec![0, 0];
    for v in [2u32, 2, 1, 1, 1, 1, 1, 1] {
        s.extend_from_slice(&v.to_be_bytes());
    }
    s.extend_from_slice(&comps.to_be_bytes());
    for _ in 0..comps {
        s.extend_from_slice(&[7, 255, 255]);
    }
    segment(&mut b, 0xFF51, &s);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 32, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x41, 0x48, 0x10]);
    empty_tile_part(&mut b, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// Tile-components that sample none of the tile share one layout of
/// their resolutions and subbands, rather than each laying out 33 and 97:
/// here 16384 of them, which apart would take over 100 MB.
#[test]
fn empty_tile_components_share_their_layout() {
    let data = empty_components(16384);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let (reach, peak, _) = measure(|| cs.reach(&data));
    assert!(reach.unwrap().is_complete());
    assert!(peak < 4 * MB, "{} KB", peak >> 10);
    let (planes, _, _) =
        measure(|| pnj2k::Decoder::new().decode_planes(&cs, &data, &pnj2k::DecodeRequest::new()));
    assert_eq!(planes.unwrap().planes().len(), 16384);
}
