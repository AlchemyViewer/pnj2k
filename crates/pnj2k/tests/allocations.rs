//! A decoder that has decoded a codestream into a caller's buffer, its
//! lines straight into 8-bit pixels, allocates nothing to decode it again
//! with the same request where nothing is warned of; and no decode takes
//! more memory than its limits let it.
//!
//! The global allocator here counts the allocations each thread makes and
//! the bytes it holds.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;

use pnj2k::{
    Codestream, Content, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageMut, ImageRef,
    Limits, Mode, PixelFormat,
};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static HELD: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn hold(bytes: usize) {
    HELD.with(|h| {
        let now = h.get() + bytes;
        h.set(now);
        PEAK.with(|p| p.set(p.get().max(now)));
    });
}

fn release(bytes: usize) {
    HELD.with(|h| h.set(h.get().saturating_sub(bytes)));
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        hold(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        hold(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        hold(new_size);
        release(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        release(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

/// Runs `f`, giving its result and the most bytes held during it beyond
/// those held before.
fn peak<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = HELD.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    (r, PEAK.with(Cell::get) - base)
}

/// Pixels of `channels` channels: a smooth picture under noise.
fn picture(width: u32, height: u32, channels: u8, seed: u64) -> Vec<u8> {
    let mut s = seed | 1;
    let mut v = Vec::new();
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let smooth = (x * 3 + y * 5 + c * 40) % 256;
                v.push((smooth as u8).wrapping_add((s % 32) as u8));
            }
        }
    }
    v
}

/// A texture coded as a Second Life viewer uploads one.
fn texture(width: u32, height: u32, channels: u8, reversible: bool, seed: u64) -> Vec<u8> {
    let pixels = picture(width, height, channels, seed);
    let image = ImageRef::new(
        &pixels,
        width,
        height,
        width as usize * usize::from(channels),
        channels,
    );
    let params = EncodeParams::second_life()
        .reversible(reversible)
        .content(Content::Colour);
    Encoder::new(params).encode(&image).unwrap()
}

/// Decodes `data` into `out` at every discard up to five, warming the
/// decoder, then again, giving the allocations of the second round and
/// whether the decodes warned.
fn second_round(decoder: &mut Decoder, data: &[u8], out: &mut Vec<u8>) -> Option<(u64, bool)> {
    let cs = Codestream::parse(data, Mode::Lenient).ok()?;
    let info = cs.info();
    let n = usize::from(info.components);
    let format = PixelFormat::from_channels(n, 8)?;
    if info.precision != 8 || info.signed || info.subsampled {
        return None;
    }
    let levels = cs.min_levels().min(5);
    let mut warned = !cs.warnings().is_empty();
    let mut count = 0;
    for round in 0..2 {
        let before = allocations();
        for reduce in 0..=levels {
            let e = 1u32 << reduce;
            let (x0, y0) = (info.x_offset, info.y_offset);
            let w = (x0 + info.width).div_ceil(e) - x0.div_ceil(e);
            let h = (y0 + info.height).div_ceil(e) - y0.div_ceil(e);
            let len = w as usize * h as usize * n;
            if out.len() < len {
                out.resize(len, 0);
            }
            let image = ImageMut::new(&mut out[..len], w, h, w as usize * n);
            let req = DecodeRequest::new().reduce(reduce).format(format);
            let decoded = decoder.decode_into(&cs, data, &req, image).ok()?;
            warned |= !decoded.warnings().is_empty();
        }
        if round == 1 {
            count = allocations() - before;
        }
    }
    Some((count, warned))
}

/// Textures with coded data, lossy and lossless, of one to four channels,
/// decoded at every discard by one decoder, each a second time.
#[test]
fn a_warm_decoder_allocates_nothing() {
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    for (width, height, channels, reversible) in [
        (96, 80, 3, false),
        (64, 64, 4, false),
        (50, 70, 1, true),
        (33, 65, 2, false),
        (64, 48, 3, true),
    ] {
        let data = texture(width, height, channels, reversible, 7);
        let (count, warned) = second_round(&mut decoder, &data, &mut out).expect("it decodes");
        assert!(!warned, "{width}x{height}x{channels}");
        assert_eq!(
            count, 0,
            "{width}x{height}x{channels}, reversible {reversible}"
        );
    }
}

/// The smallest value of the limit `set` sets under which `decode`
/// succeeds, the others at their defaults: a value below it fails with
/// `LimitExceeded`, in the parse or the decode.
fn least_limit(
    data: &[u8],
    set: fn(Limits, u64) -> Limits,
    decode: &dyn Fn(&Codestream) -> Result<(), Error>,
) -> u64 {
    let accepts = |limit: u64| {
        let limits = set(Limits::default(), limit);
        let result =
            Codestream::parse_with_limits(data, Mode::Lenient, limits).and_then(|cs| decode(&cs));
        match result {
            Ok(()) => true,
            Err(Error::LimitExceeded { .. }) => false,
            Err(e) => panic!("{e}"),
        }
    };
    let (mut low, mut high) = (0u64, 1 << 30);
    assert!(accepts(high));
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if accepts(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    high
}

/// A decode of a codestream by a fresh decoder.
type Decode = fn(&mut Decoder, &Codestream, &[u8]) -> Result<(), Error>;

/// Under the smallest limits it is allowed, a fresh decoder holds no more
/// than those limits together at once, `max_decoded_bytes` for its samples
/// and `max_layout_bytes` for its tile's layout, whether it decodes into
/// pixels it allocates, pixels interleaved from planes, or planes, of the
/// whole image or a region starting below its first line; here for
/// textures decoded line by line, square, short and wide, and tall and
/// narrow, and for one whose region-of-interest shift has it decoded
/// whole.
#[test]
fn a_decode_holds_no_more_than_its_limit() {
    fn region(cs: &Codestream) -> DecodeRequest<'static> {
        let info = cs.info();
        let (w, h) = (info.width, info.height);
        DecodeRequest::new().region(w / 7, h / 3, w / 2, h / 2)
    }
    let decodes: [(&str, Decode); 5] = [
        ("pixels", |d, cs, data| {
            d.decode(cs, data, &DecodeRequest::new()).map(drop)
        }),
        ("16-bit pixels", |d, cs, data| {
            let format = PixelFormat::from_channels(usize::from(cs.info().components), 16);
            let req = DecodeRequest::new().format(format.unwrap());
            d.decode(cs, data, &req).map(drop)
        }),
        ("planes", |d, cs, data| {
            d.decode_planes(cs, data, &DecodeRequest::new()).map(drop)
        }),
        ("a region's pixels", |d, cs, data| {
            d.decode(cs, data, &region(cs)).map(drop)
        }),
        ("a region's planes", |d, cs, data| {
            d.decode_planes(cs, data, &region(cs)).map(drop)
        }),
    ];
    let streams = [
        ("lossy RGB", texture(256, 256, 3, false, 3)),
        ("lossless RGBA", texture(128, 96, 4, true, 4)),
        ("region of interest", region_of_interest(256)),
        ("wide strip", texture(2048, 8, 3, false, 5)),
        ("wide lossless strip", texture(1024, 4, 1, true, 6)),
        ("tall strip", texture(8, 2048, 3, false, 7)),
        ("lossy grey", texture(128, 128, 1, false, 8)),
        ("lossy RGB of 64x64 blocks", texture(192, 128, 3, false, 9)),
        ("tiles of both wavelets", mixed_tiles()),
        ("a narrow tile, then a wide one", offset_tiles()),
    ];
    for (name, data) in &streams {
        holds_within_limits(name, data, &decodes);
    }
}

/// A decoder keeps state for every component of a tile, whichever it
/// decodes: 64 components, of which a decode into pixels takes three.
#[test]
fn a_decode_of_many_components_holds_no_more_than_its_limit() {
    let decodes: [(&str, Decode); 3] = [
        ("planes", |d, cs, data| {
            d.decode_planes(cs, data, &DecodeRequest::new()).map(drop)
        }),
        ("a region's planes", |d, cs, data| {
            let req = DecodeRequest::new().region(2, 3, 4, 4);
            d.decode_planes(cs, data, &req).map(drop)
        }),
        ("three components' pixels", |d, cs, data| {
            let req = DecodeRequest::new().components(0..3);
            d.decode(cs, data, &req).map(drop)
        }),
    ];
    holds_within_limits("64 components", &many_components(64), &decodes);
}

/// Checks that each of `decodes` of the stream `data`, named `name`, by a
/// fresh decoder under the smallest limits it is allowed, holds no more
/// than those limits together at once. The stream is one tile, whose
/// layout every decode of it lays.
fn holds_within_limits(name: &str, data: &[u8], decodes: &[(&str, Decode)]) {
    let layout = least_limit(data, Limits::max_layout_bytes, &|cs| {
        Decoder::new()
            .decode_planes(cs, data, &DecodeRequest::new())
            .map(drop)
    });
    for &(kind, decode) in decodes {
        let fresh = |cs: &Codestream| decode(&mut Decoder::new(), cs, data);
        let decoded = least_limit(data, Limits::max_decoded_bytes, &fresh);
        let limits = Limits::default()
            .max_decoded_bytes(decoded)
            .max_layout_bytes(layout);
        let cs = Codestream::parse_with_limits(data, Mode::Lenient, limits).unwrap();
        let (r, held) = peak(|| fresh(&cs));
        r.unwrap();
        let limit = decoded + layout;
        eprintln!("{name}, {kind}: held {held} under limits of {decoded} and {layout}");
        assert!(
            held as u64 <= limit,
            "{name}, {kind}: held {held} under {decoded} and {layout}"
        );
    }
}

/// `n` 8-bit components of 8 by 8 in one tile, one level of the 5/3, no
/// colour transform, empty packets.
fn many_components(n: u16) -> Vec<u8> {
    let segment = |b: &mut Vec<u8>, code: u16, body: &[u8]| {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    };
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&n.to_be_bytes());
    for _ in 0..n {
        siz.extend_from_slice(&[7, 1, 1]);
    }
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 10 << 3, 10 << 3, 11 << 3]);
    // One empty packet for each resolution of each component.
    let packets = 2 * usize::from(n);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((14 + packets) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend(std::iter::repeat_n(0, packets));
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// One 8-bit component of 1024 by 32 in two tiles of 512 by 32, with empty
/// packets: the first one level of the 5/3, the second five of the 9/7, so
/// that a decoder keeps a chain of 16-bit samples and one of floats, each
/// of its own levels.
fn mixed_tiles() -> Vec<u8> {
    let segment = |b: &mut Vec<u8>, code: u16, body: &[u8]| {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    };
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [1024u32, 32, 0, 0, 512, 32, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    // Five levels of the 9/7, steps derived from one.
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 5, 4, 4, 0, 0]);
    segment(&mut b, 0xFF5C, &[2 << 5 | 1, 8 << 3, 0]);
    // Each tile-part: its header segments, then one empty packet per
    // resolution.
    let tile = |b: &mut Vec<u8>, index: u16, header: &[u8], packets: usize| {
        let psot = (12 + header.len() + 2 + packets) as u32;
        b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        b.extend_from_slice(&index.to_be_bytes());
        b.extend_from_slice(&psot.to_be_bytes());
        b.extend_from_slice(&[0, 1]);
        b.extend_from_slice(header);
        b.extend_from_slice(&[0xFF, 0x93]);
        b.extend(std::iter::repeat_n(0, packets));
    };
    // The first tile: one level of the 5/3, no quantisation.
    let mut first = Vec::new();
    segment(&mut first, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(
        &mut first,
        0xFF5C,
        &[2 << 5, 9 << 3, 10 << 3, 10 << 3, 11 << 3],
    );
    tile(&mut b, 0, &first, 2);
    tile(&mut b, 1, &[], 6);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// One 8-bit component in two tiles of the 8192 by 32 grid from x 3300,
/// one level of the 5/3, empty packets: the first tile 4892 wide, the
/// second 8192, so that each of the decoder's buffers grows by less than
/// it holds.
fn offset_tiles() -> Vec<u8> {
    let segment = |b: &mut Vec<u8>, code: u16, body: &[u8]| {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    };
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [16384u32, 32, 3300, 0, 8192, 32, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 10 << 3, 10 << 3, 11 << 3]);
    for index in 0u16..2 {
        b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        b.extend_from_slice(&index.to_be_bytes());
        b.extend_from_slice(&16u32.to_be_bytes());
        b.extend_from_slice(&[0, 1, 0xFF, 0x93, 0, 0]);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// One 8-bit component of `side` by `side` in one tile, one level of the
/// 5/3, empty packets, and a region-of-interest shift of 25, which takes
/// the tile past the bit-planes the line-based paths hold.
fn region_of_interest(side: u32) -> Vec<u8> {
    let segment = |b: &mut Vec<u8>, code: u16, body: &[u8]| {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    };
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [side, side, 0, 0, side, side, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 10 << 3, 10 << 3, 11 << 3]);
    segment(&mut b, 0xFF5E, &[0, 0, 25]);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&(12u32 + 2 + 2).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
    b
}

/// Every texture of a corpus sample that decodes without warnings, decoded
/// at every discard by one decoder after it has decoded them all once.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
fn corpus_decodes_allocate_nothing_in_steady_state() {
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a sample made by `cargo xtask corpus`");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "j2c"))
        .collect();
    files.sort();
    let datas: Vec<Vec<u8>> = files.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    // Warm the decoder on every texture, so that its memory reaches the
    // largest any needs.
    for data in &datas {
        let _ = second_round(&mut decoder, data, &mut out);
    }
    let mut failures = Vec::new();
    let mut counted = 0;
    for (path, data) in files.iter().zip(&datas) {
        let Some((count, warned)) = second_round(&mut decoder, data, &mut out) else {
            continue;
        };
        if warned {
            continue;
        }
        counted += 1;
        if count != 0 {
            failures.push(format!("{}: {count} allocations", path.display()));
        }
    }
    eprintln!("{counted} textures decoded with no warnings");
    assert!(counted > 0);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
