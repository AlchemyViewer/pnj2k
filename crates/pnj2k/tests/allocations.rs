//! Checks decoder allocation counts and peak memory.
//!
//! Repeated decodes into a caller's buffer allocate nothing when lines go
//! directly to 8-bit pixels and the request produces no warnings. This
//! holds on one thread, with a thread pool, and on an executor of groups,
//! where a tile's rows are decoded in two bands. Every decode must stay
//! within its memory limits.
//!
//! The global allocator counts calls and retained bytes per thread and
//! across all threads. Tests run one at a time so their allocations do not
//! mix.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Limits, Mode,
    decode::{ImageMut, PixelFormat},
    encode::{Content, Layer, PlanarImage, PlaneRef},
    jp2::{Colour, Jp2},
};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static HELD: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

/// Every thread's allocations, bytes held and most bytes held.
static ALL_ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static ALL_HELD: AtomicUsize = AtomicUsize::new(0);
static ALL_PEAK: AtomicUsize = AtomicUsize::new(0);

fn hold(bytes: usize) {
    HELD.with(|h| {
        let now = h.get() + bytes;
        h.set(now);
        PEAK.with(|p| p.set(p.get().max(now)));
    });
    let now = ALL_HELD.fetch_add(bytes, Ordering::Relaxed) + bytes;
    ALL_PEAK.fetch_max(now, Ordering::Relaxed);
}

fn release(bytes: usize) {
    HELD.with(|h| h.set(h.get().saturating_sub(bytes)));
    ALL_HELD.fetch_sub(bytes, Ordering::Relaxed);
}

fn count() {
    ALLOCATIONS.with(|c| c.set(c.get() + 1));
    ALL_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

/// The tests' turns: each holds this while it runs.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        hold(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        hold(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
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

/// The bytes this thread holds: those it allocated and has not freed.
fn held() -> usize {
    HELD.with(Cell::get)
}

/// Starts this thread's count of the most bytes it holds again from what
/// it holds now.
fn reset_peak() {
    let now = held();
    PEAK.with(|p| p.set(now));
}

/// The most bytes this thread has held since [`reset_peak`].
fn peak_held() -> usize {
    PEAK.with(Cell::get)
}

/// Every thread's allocations so far.
fn all_allocations() -> u64 {
    ALL_ALLOCATIONS.load(Ordering::Relaxed)
}

/// Runs `f`, giving its result and the most bytes every thread together
/// held during it beyond those held before.
fn peak<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = ALL_HELD.load(Ordering::Relaxed);
    ALL_PEAK.store(base, Ordering::Relaxed);
    let r = f();
    (r, ALL_PEAK.load(Ordering::Relaxed).saturating_sub(base))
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
        .into_builder()
        .reversible(reversible)
        .content(Content::Colour)
        .build()
        .unwrap();
    Encoder::new(params).encode(&image).unwrap()
}

/// Decodes `data` into `out` at every discard up to five, warming the
/// decoder, then again, giving the allocations of the second round and
/// whether the decodes warned.
fn second_round(decoder: &mut Decoder, data: &[u8], out: &mut Vec<u8>) -> Option<(u64, bool)> {
    second_round_on(decoder, data, out, None)
}

/// As [`second_round`], spread over `executor`'s threads where one is given,
/// counting every thread's allocations.
fn second_round_on(
    decoder: &mut Decoder,
    data: &[u8],
    out: &mut Vec<u8>,
    executor: Option<&dyn pnj2k::decode::Executor>,
) -> Option<(u64, bool)> {
    let allocations = || match executor {
        Some(_) => all_allocations(),
        None => allocations(),
    };
    let cs = Codestream::parse(data, Mode::Lenient).ok()?;
    let info = cs.info();
    let n = usize::from(info.components);
    let format = PixelFormat::from_channels(n, 8)?;
    if info.precision != 8 || info.signed || info.subsampled {
        return None;
    }
    let levels = cs.max_reduce().min(5);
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
            // The 9/7 in fixed point, a decode's default, and in floating
            // point: a decoder keeps the buffers of both.
            for fixed in [true, false] {
                let image = ImageMut::new(&mut out[..len], w, h, w as usize * n);
                let mut req = DecodeRequest::new()
                    .reduce(reduce)
                    .format(format)
                    .fixed_point(fixed);
                if let Some(executor) = executor {
                    req = req.parallel_in(executor);
                }
                let decoded = decoder.decode_into(&cs, data, &req, image).ok()?;
                warned |= !decoded.warnings().is_empty();
            }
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
    let _turn = turn();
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

/// Grey, grey and alpha, and RGB textures decoded into a caller's buffer
/// of RGBA pixels, widened as the lines are packed, allocate nothing once
/// warm, at every discard, in fixed and in floating point.
#[test]
fn a_warm_decoder_widening_to_rgba_allocates_nothing() {
    let _turn = turn();
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    for (width, height, channels, reversible) in [
        (96, 80, 3, false),
        (50, 70, 1, true),
        (33, 65, 2, false),
        (64, 48, 3, true),
        (128, 128, 1, false),
    ] {
        let data = texture(width, height, channels, reversible, 11);
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let levels = cs.max_reduce().min(5);
        let mut count = 0;
        for round in 0..2 {
            let before = allocations();
            for reduce in 0..=levels {
                for fixed in [true, false] {
                    let req = DecodeRequest::new()
                        .reduce(reduce)
                        .format(PixelFormat::Rgba8)
                        .fixed_point(fixed);
                    let shape = cs.decoded_shape(&req).unwrap();
                    let (w, h) = (shape.width, shape.height);
                    let len = w as usize * h as usize * 4;
                    if out.len() < len {
                        out.resize(len, 0);
                    }
                    let image = ImageMut::new(&mut out[..len], w, h, w as usize * 4);
                    let decoded = decoder.decode_into(&cs, &data, &req, image).unwrap();
                    assert_eq!(decoded.format(), PixelFormat::Rgba8);
                    assert_eq!(decoded.warnings(), []);
                }
            }
            if round == 1 {
                count = allocations() - before;
            }
        }
        assert_eq!(
            count, 0,
            "{width}x{height}x{channels}, reversible {reversible}"
        );
    }
}

/// One codestream parsed again for each texture, of textures whose main
/// headers are the same, and decoded into a caller's buffer, allocates
/// nothing once warm: the main header is taken again and the tile's
/// storage kept. Nor do the longer prefixes of a texture as they arrive.
#[test]
fn a_warm_parse_again_allocates_nothing() {
    let _turn = turn();
    let textures = [texture(64, 48, 3, false, 1), texture(64, 48, 3, false, 2)];
    // The main header and the SOT marker segment's length after it.
    let end = |d: &[u8]| d.windows(2).position(|w| w == [0xFF, 0x90]).unwrap() + 4;
    let [a, b] = &textures;
    assert_eq!(a[..end(a)], b[..end(b)], "the main headers differ");
    let mut cs = Codestream::parse(b, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let mut out = vec![0; 64 * 48 * 3];
    let req = DecodeRequest::new().format(PixelFormat::from_channels(3, 8).unwrap());
    for round in 0..2 {
        let before = allocations();
        for data in [a, b, a, b] {
            cs.parse_again(data).unwrap();
            let image = ImageMut::new(&mut out, 64, 48, 64 * 3);
            let decoded = decoder.decode_into(&cs, data, &req, image).unwrap();
            assert_eq!(decoded.warnings(), []);
        }
        if round == 1 {
            assert_eq!(allocations() - before, 0, "parses and decodes");
        }
    }
    let prefixes = [end(a), end(a).midpoint(a.len()), a.len() - 1, a.len()];
    for round in 0..2 {
        let before = allocations();
        for len in prefixes {
            cs.parse_again(&a[..len]).unwrap();
        }
        if round == 1 {
            assert_eq!(allocations() - before, 0, "parses of prefixes");
        }
    }
}

/// And spread over a rayon pool's threads, which it keeps: no thread
/// allocates once the decoder and the pool are warm.
///
/// The decodes are made from one of the pool's own threads. Handed to the
/// pool from outside it, a job goes through a queue rayon keeps in blocks
/// of 63, so every 63rd such decode would count the block rayon takes
/// then, which is none of the decoder's.
#[cfg(feature = "parallel")]
#[test]
fn a_warm_decoder_on_a_thread_pool_allocates_nothing() {
    let _turn = turn();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    for (width, height, channels, reversible) in [
        (512, 512, 3, false),
        (96, 80, 3, false),
        (64, 64, 4, false),
        (50, 70, 1, true),
        (256, 128, 3, true),
    ] {
        let data = texture(width, height, channels, reversible, 7);
        let (count, warned) = pool
            .install(|| second_round_on(&mut decoder, &data, &mut out, Some(&pool)))
            .expect("it decodes");
        assert!(!warned, "{width}x{height}x{channels}");
        assert_eq!(
            count, 0,
            "{width}x{height}x{channels}, reversible {reversible}"
        );
    }
}

/// An executor of two groups, as far as a decode can tell: its jobs run
/// as the executor within runs them. A decode on it splits the rows of a
/// tile that has rows enough into two bands.
struct TwoGroups<'a>(&'a dyn pnj2k::decode::Executor);

impl pnj2k::decode::Executor for TwoGroups<'_> {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn groups(&self) -> usize {
        2
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.0.run(count, job);
    }
}

/// And on an executor of groups, where the tiles that are tall enough are
/// decoded in two bands, the second with chains, pipes and lines of its
/// own: no thread allocates once the decoder and the pool are warm,
/// whether a decode splits its tile or, reduced, does not.
#[cfg(feature = "parallel")]
#[test]
fn a_warm_decoder_on_an_executor_of_groups_allocates_nothing() {
    let _turn = turn();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let groups = TwoGroups(&pool);
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    for (width, height, channels, reversible) in [
        (512, 512, 3, false),
        (96, 640, 3, true),
        (64, 1024, 4, false),
        (64, 64, 4, false),
        (160, 600, 1, true),
    ] {
        let data = texture(width, height, channels, reversible, 7);
        let (count, warned) = pool
            .install(|| second_round_on(&mut decoder, &data, &mut out, Some(&groups)))
            .expect("it decodes");
        assert!(!warned, "{width}x{height}x{channels}");
        assert_eq!(
            count, 0,
            "{width}x{height}x{channels}, reversible {reversible}"
        );
    }
}

/// And on rayon pools a group each, which the `parallel` feature makes an
/// executor of: no thread of either allocates once the decoder and the
/// pools are warm.
///
/// The decodes are made from a thread of the first pool, and each hands
/// the second a job from outside it, through the queue rayon keeps in
/// blocks of 63. So the pools are new and the decodes fewer than that:
/// the second pool's queue takes no block while they are counted.
#[cfg(feature = "parallel")]
#[test]
fn a_warm_decoder_on_pools_a_group_each_allocates_nothing() {
    let _turn = turn();
    let pools = [2, 2].map(|threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    });
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    for (width, height, channels, reversible) in [(512, 512, 3, false), (96, 640, 3, true)] {
        let data = texture(width, height, channels, reversible, 7);
        let (count, warned) = pools[0]
            .install(|| second_round_on(&mut decoder, &data, &mut out, Some(&pools)))
            .expect("it decodes");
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
        let result = Codestream::parse(data, limits).and_then(|cs| decode(&cs));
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

/// Limits that permit a fresh decoder to complete this request.
fn request_limits(data: &[u8], req: &DecodeRequest<'_>) -> Limits {
    let decode = |cs: &Codestream| Decoder::new().decode(cs, data, req).map(drop);
    Limits::default()
        .max_decoded_bytes(least_limit(data, Limits::max_decoded_bytes, &decode))
        .max_layout_bytes(least_limit(data, Limits::max_layout_bytes, &decode))
}

/// A sequence keeps every old buffer in the measurement. Measuring each
/// decode's new allocations alone would miss the storage already retained.
fn sequence_within_limits(cases: &[(&[u8], DecodeRequest<'_>)]) {
    let mut limits = Limits::default().max_decoded_bytes(0).max_layout_bytes(0);
    for (data, req) in cases {
        let needed = request_limits(data, req);
        limits.max_decoded_bytes = limits.max_decoded_bytes.max(needed.max_decoded_bytes);
        limits.max_layout_bytes = limits.max_layout_bytes.max(needed.max_layout_bytes);
    }
    let streams: Vec<_> = cases
        .iter()
        .map(|(data, _)| {
            Codestream::parse(
                data,
                pnj2k::ParseOptions::new().mode(Mode::Strict).limits(limits),
            )
            .unwrap()
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .zip(&streams)
        .map(|((data, req), cs)| Decoder::new().decode(cs, data, req).unwrap())
        .collect();
    let base = ALL_HELD.load(Ordering::Relaxed);
    let mut decoder = Decoder::new();
    let limit = limits.max_decoded_bytes + limits.max_layout_bytes;
    for (i, ((data, req), cs)) in cases.iter().zip(&streams).enumerate() {
        ALL_PEAK.store(ALL_HELD.load(Ordering::Relaxed), Ordering::Relaxed);
        let image = decoder.decode(cs, data, req).unwrap();
        let held = ALL_PEAK.load(Ordering::Relaxed).saturating_sub(base);
        assert_eq!(image, expected[i]);
        assert!(
            held as u64 <= limit,
            "decode {i} of a reused decoder held {held} under limit {limit}"
        );
    }
    // The last decode warmed this exact request. Budget enforcement must
    // preserve those useful buffers even under the small limits above.
    let (data, req) = cases.last().unwrap();
    let cs = streams.last().unwrap();
    let expected = expected.last().unwrap();
    let mut pixels = vec![0; expected.as_u8().unwrap().len()];
    let before = all_allocations();
    decoder
        .decode_into(
            cs,
            data,
            req,
            ImageMut::new(
                &mut pixels,
                expected.width(),
                expected.height(),
                expected.width() as usize * expected.format().channels(),
            ),
        )
        .unwrap();
    assert_eq!(
        all_allocations() - before,
        0,
        "a warm decode under tight limits"
    );
    assert_eq!(pixels, expected.as_u8().unwrap());
}

/// Switching between the line transform's sample types must not let old
/// chains evade the next request's memory limit.
#[test]
fn a_reused_decoder_counts_buffers_of_previous_sample_types() {
    let _turn = turn();
    let reversible = texture(2048, 64, 1, true, 7);
    let irreversible = texture(2048, 64, 1, false, 7);
    let samples: Vec<u16> = picture(2048, 64, 1, 7)
        .into_iter()
        .map(|v| u16::from(v) * 257)
        .collect();
    let component = PlaneRef::new(&*samples, 2048, 64, 2048);
    let wide = Encoder::new(EncodeParams::builder().reversible(true).build().unwrap())
        .encode(&PlanarImage::new(2048, 64, &[component]))
        .unwrap();

    // The 9/7 in floating point, which fixed point, a decode's default,
    // would run in the 16 bits of the 5/3.
    let floating = DecodeRequest::new().fixed_point(false);
    sequence_within_limits(&[
        (&reversible, DecodeRequest::new()),
        (&irreversible, floating.clone()),
        (&reversible, DecodeRequest::new()),
    ]);
    sequence_within_limits(&[
        (&irreversible, floating.clone()),
        (&wide, DecodeRequest::new().format(PixelFormat::Gray8)),
        (&reversible, DecodeRequest::new()),
        (&irreversible, floating),
        (&irreversible, DecodeRequest::new()),
    ]);
}

/// A component that a decode's headers give 16-bit fixed point goes to
/// floating point once its packets show its data is fine, and holds
/// floating point's chains: the limit the decode is checked against
/// counts them, on one thread and, with the `parallel` feature, on a pool
/// of several and over the rows of a tile in two bands. Each decode here
/// takes floating point, as a request for it gives the same pixels.
#[test]
fn a_decode_whose_fine_data_takes_floating_point_stays_within_its_limits() {
    let _turn = turn();
    // Every pass at the default step, a code value.
    let encode = |width: u32, height: u32, seed: u64| {
        let pixels = picture(width, height, 3, seed);
        let image = ImageRef::new(&pixels, width, height, width as usize * 3, 3);
        let params = EncodeParams::builder()
            .layers(&[Layer::All])
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let fine = encode(2048, 64, 21);
    let tall = encode(96, 1024, 22);
    let float = DecodeRequest::new().fixed_point(false);
    for data in [&fine, &tall] {
        let cs = Codestream::parse(data, Mode::Strict).unwrap();
        assert_eq!(
            Decoder::new()
                .decode(&cs, data, &DecodeRequest::new())
                .unwrap(),
            Decoder::new().decode(&cs, data, &float).unwrap(),
            "a fine texture's decode keeps fixed point"
        );
    }
    sequence_within_limits(&[(&fine, DecodeRequest::new()), (&tall, DecodeRequest::new())]);
    #[cfg(feature = "parallel")]
    {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let groups = TwoGroups(&pool);
        pool.install(|| {
            sequence_within_limits(&[(&fine, DecodeRequest::new().parallel_in(&pool))]);
            sequence_within_limits(&[(&tall, DecodeRequest::new().parallel_in(&groups))]);
        });
    }
}

/// A decode in two bands keeps a second band's chains, pipes and feeds,
/// which the requests after it must count, whether they split their tile
/// or not; and a decode in one band keeps slots that one in two does not
/// use.
#[test]
fn a_reused_decoder_counts_the_second_bands_buffers() {
    let _turn = turn();
    let lossy = texture(96, 1024, 3, false, 12);
    let lossless = texture(96, 640, 3, true, 13);
    let threads = pnj2k::decode::ScopedThreads::new(4);
    let groups = TwoGroups(&threads);
    let banded = DecodeRequest::new().parallel_in(&groups);
    let spread = DecodeRequest::new().parallel_in(&threads);
    // Each ends on one thread, whose warm decode starts none and so
    // allocates nothing.
    sequence_within_limits(&[
        (&lossy, banded.clone()),
        (&lossy, spread.clone()),
        (&lossless, DecodeRequest::new()),
        (&lossless, banded.clone().fixed_point(false)),
        (&lossy, banded.clone().fixed_point(false)),
        (&lossy, DecodeRequest::new().fixed_point(false)),
    ]);
    sequence_within_limits(&[
        (&lossless, spread),
        (&lossless, banded.clone()),
        (&lossy, banded.clone().reduce(2)),
        (&lossy, banded),
        (&lossy, DecodeRequest::new()),
    ]);
}

/// A smaller request may lower the budget after a larger parallel decode.
/// Its returned image and retained decoder state must fit the new limits,
/// including buffers and workers that only the previous request needed.
#[test]
fn a_reused_decoder_releases_storage_when_limits_tighten() {
    let _turn = turn();
    let large = texture(1024, 256, 3, false, 9);
    let small = texture(64, 64, 1, true, 8);
    let req = DecodeRequest::new();
    let limits = request_limits(&small, &req);
    let large_cs = Codestream::parse(&large, Mode::Strict).unwrap();
    let small_cs = Codestream::parse(
        &small,
        pnj2k::ParseOptions::new().mode(Mode::Strict).limits(limits),
    )
    .unwrap();
    let expected = Decoder::new().decode(&small_cs, &small, &req).unwrap();
    let threads = pnj2k::decode::ScopedThreads::new(4);
    let base = ALL_HELD.load(Ordering::Relaxed);
    let mut decoder = Decoder::new();
    drop(
        decoder
            .decode(
                &large_cs,
                &large,
                &DecodeRequest::new().parallel_in(&threads),
            )
            .unwrap(),
    );
    let limit = limits.max_decoded_bytes + limits.max_layout_bytes;
    let previously_held = ALL_HELD.load(Ordering::Relaxed).saturating_sub(base);
    assert!(previously_held as u64 > limit, "the budget must tighten");
    let image = decoder.decode(&small_cs, &small, &req).unwrap();
    let held = ALL_HELD.load(Ordering::Relaxed).saturating_sub(base);
    assert_eq!(image, expected);
    assert!(held as u64 <= limit, "retained {held} under limit {limit}");
}

/// A decoder keeps a chain of each sample type, each behind a lock, for
/// every component of the last tile it laid out, though a decode takes
/// only some of them. After a decode of one of many components, a decode
/// of one component keeps that storage only where its limits hold it:
/// what the decoder keeps then, and the most it holds in that decode
/// again, fit them at the least limit under which it keeps the storage,
/// and one byte less gives up the storage. No size is assumed for a lock;
/// on pthreads each allocates its own when first taken.
///
/// The decodes run on the test's thread alone, and the bytes counted are
/// that thread's. Counted over every thread, the test failed now and then
/// on Linux, some 900 bytes still held after the decoder was dropped: the
/// test harness allocates on its main thread after it starts the test's,
/// which on a busy machine can fall inside the count.
#[test]
fn a_reused_decoder_counts_the_lock_of_every_chain_it_keeps() {
    let _turn = turn();
    let small = many_components(1);
    let req = DecodeRequest::new().components(0..1);
    let fresh = request_limits(&small, &req);
    let layout = fresh.max_layout_bytes;
    let expected = {
        let cs = Codestream::parse(
            &small,
            pnj2k::ParseOptions::new().mode(Mode::Strict).limits(fresh),
        )
        .unwrap();
        Decoder::new().decode(&cs, &small, &req).unwrap()
    };
    // What a decoder that first decodes `warm`, where given, keeps after
    // decoding `small` under the decoded limit `decoded`, with the image
    // it gives, and the most it holds in that decode again. Both parses
    // are made before counting.
    let run = |warm: Option<&[u8]>, decoded: u64| -> (u64, u64) {
        let limits = Limits::default()
            .max_decoded_bytes(decoded)
            .max_layout_bytes(layout);
        let cs = Codestream::parse(
            &small,
            pnj2k::ParseOptions::new().mode(Mode::Strict).limits(limits),
        )
        .unwrap();
        let warm = warm.map(|data| (Codestream::parse(data, Mode::Strict).unwrap(), data));
        let base = held();
        let mut decoder = Decoder::new();
        if let Some((warm_cs, data)) = &warm {
            drop(decoder.decode(warm_cs, data, &req).unwrap());
        }
        let image = decoder.decode(&cs, &small, &req).unwrap();
        let kept = held().saturating_sub(base);
        assert_eq!(image, expected, "under the decoded limit {decoded}");
        drop(image);
        reset_peak();
        let again = decoder.decode(&cs, &small, &req).unwrap();
        let most = peak_held().saturating_sub(base);
        assert_eq!(again, expected, "again under the decoded limit {decoded}");
        drop((again, decoder));
        assert_eq!(held(), base, "a dropped decoder");
        (kept as u64, most as u64)
    };
    let (alone, _) = run(None, fresh.max_decoded_bytes);
    for n in [23, 64] {
        let warm = many_components(n);
        let keeps = |decoded| run(Some(&warm), decoded).0 > alone;
        let (mut low, mut high) = (fresh.max_decoded_bytes, 1 << 30);
        assert!(!keeps(low) && keeps(high), "{n} components");
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            if keeps(mid) {
                high = mid;
            } else {
                low = mid;
            }
        }
        let limit = high + layout;
        let (kept, most) = run(Some(&warm), high);
        assert!(
            kept <= limit && most <= limit,
            "after {n} components, kept {kept} and held {most} under limits of {high} and {layout}"
        );
        let (kept, most) = run(Some(&warm), high - 1);
        assert_eq!(kept, alone, "{n} components, one byte under");
        assert!(most < limit, "{n} components, one byte under");
    }
}

/// Cloning a parse preserves its reusable state; extending only one clone
/// and alternating it with the original must still charge retained buffers.
#[test]
fn a_reused_decoder_tracks_cloned_and_extended_codestreams() {
    let _turn = turn();
    let data = texture(512, 64, 1, false, 6);
    let req = DecodeRequest::new();
    let limits = request_limits(&data, &req);
    let prefix = &data[..data.len() / 2];
    let original = Codestream::parse(prefix, limits).unwrap();
    let mut extended = original.clone();
    extended.extend(&data).unwrap();
    let cases = [
        (&original, prefix),
        (&extended, &*data),
        (&original, &*data),
        (&extended, &*data),
    ];
    let expected: Vec<_> = cases
        .iter()
        .map(|(cs, bytes)| Decoder::new().decode(cs, bytes, &req).unwrap())
        .collect();
    let base = ALL_HELD.load(Ordering::Relaxed);
    let mut decoder = Decoder::new();
    for (i, (cs, bytes)) in cases.iter().enumerate() {
        ALL_PEAK.store(ALL_HELD.load(Ordering::Relaxed), Ordering::Relaxed);
        let image = decoder.decode(cs, bytes, &req).unwrap();
        let held = ALL_PEAK.load(Ordering::Relaxed).saturating_sub(base);
        assert_eq!(image, expected[i]);
        assert!(held as u64 <= limits.max_decoded_bytes + limits.max_layout_bytes);
    }
    let same_parse = extended.clone();
    let last = expected.last().unwrap();
    let mut out = vec![0; last.as_u8().unwrap().len()];
    let before = all_allocations();
    decoder
        .decode_into(
            &same_parse,
            &data,
            &req,
            ImageMut::new(&mut out, last.width(), last.height(), last.width() as usize),
        )
        .unwrap();
    assert_eq!(all_allocations() - before, 0, "cloning a warm parse");
    assert_eq!(out, last.as_u8().unwrap());
}

/// Error exits must not prevent a subsequent valid request from reclaiming
/// or reusing scratch under its tight budget.
#[test]
fn a_reused_decoder_recovers_after_cancelled_and_invalid_requests() {
    let _turn = turn();
    let data = texture(512, 64, 1, true, 3);
    let req = DecodeRequest::new();
    let limits = request_limits(&data, &req);
    let cs = Codestream::parse(
        &data,
        pnj2k::ParseOptions::new().mode(Mode::Strict).limits(limits),
    )
    .unwrap();
    let expected = Decoder::new().decode(&cs, &data, &req).unwrap();
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    let base = ALL_HELD.load(Ordering::Relaxed);
    let mut decoder = Decoder::new();
    drop(decoder.decode(&cs, &data, &req).unwrap());
    for (bad, cancellation) in [
        (DecodeRequest::new().cancel(&cancelled), true),
        (DecodeRequest::new().format(PixelFormat::Rgb8), false),
    ] {
        let result = decoder.decode(&cs, &data, &bad);
        assert!(matches!(
            (&result, cancellation),
            (Err(Error::Cancelled), true) | (Err(Error::InvalidRequest(_)), false)
        ));
        ALL_PEAK.store(ALL_HELD.load(Ordering::Relaxed), Ordering::Relaxed);
        let image = decoder.decode(&cs, &data, &req).unwrap();
        let held = ALL_PEAK.load(Ordering::Relaxed).saturating_sub(base);
        assert_eq!(image, expected);
        assert!(held as u64 <= limits.max_decoded_bytes + limits.max_layout_bytes);
    }
}

/// A tile decoded whole adds its working planes after the initial header
/// budget. Old line buffers must not make that later check reject a decode
/// that fits once those buffers are released.
#[test]
fn a_reused_decoder_releases_buffers_for_a_late_tile_budget() {
    let _turn = turn();
    let lines = texture(128, 64, 1, true, 8);
    let deep = region_of_interest(256);
    sequence_within_limits(&[
        (&lines, DecodeRequest::new()),
        (&deep, DecodeRequest::new()),
        (&lines, DecodeRequest::new()),
    ]);
    let pixels = picture(256, 256, 1, 8);
    let same_layout = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .levels(1)
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 256, 256, 256, 1))
    .unwrap();
    sequence_within_limits(&[
        (&same_layout, DecodeRequest::new()),
        (&deep, DecodeRequest::new()),
        (&same_layout, DecodeRequest::new()),
    ]);
}

/// Image validation can borrow a large parameter set before any samples
/// are encoded; rejecting the image must not first copy its ROI mask.
#[test]
fn rejected_encodes_do_not_copy_large_parameters() {
    let _turn = turn();
    let params = EncodeParams::builder()
        .levels(0)
        .roi(pnj2k::encode::Roi::new().mask(1024, 1024, vec![true; 1024 * 1024]))
        .build()
        .unwrap();
    let mut encoder = Encoder::new(params);
    let pixels = [12u8; 4];
    let image = ImageRef::new(&pixels, 2, 2, 2, 1);
    let component = [PlaneRef::new(&pixels[..], 2, 2, 2)];
    let planes = PlanarImage::new(2, 2, &component);
    for planar in [false, true] {
        let mut out = vec![99; 16];
        let (result, held) = peak(|| {
            if planar {
                encoder.encode_into(&planes, &mut out)
            } else {
                encoder.encode_into(&image, &mut out)
            }
        });
        assert!(
            matches!(result, Err(Error::InvalidParameter(_))),
            "{result:?}"
        );
        assert_eq!(out, [] as [u8; 0]);
        assert!(
            held < 64 * 1024,
            "copied large parameters: peak {held} bytes, planar={planar}"
        );
    }
}

/// Checks peak memory at the smallest limits that permit a decode.
/// Peak memory must fit `max_decoded_bytes` plus `max_layout_bytes`, plus
/// the four threads' own running cost for parallel decodes, whether output
/// is direct pixels, pixels interleaved from planes, or component planes.
///
/// Covers whole images and regions, square images, wide and tall strips,
/// and whole-tile decoding caused by an ROI shift.
#[test]
fn a_decode_holds_no_more_than_its_limit() {
    fn region(cs: &Codestream) -> DecodeRequest<'static> {
        let info = cs.info();
        let (w, h) = (info.width, info.height);
        DecodeRequest::new().region(w / 7, h / 3, w / 2, h / 2)
    }
    let _turn = turn();
    let running = four_threads_running();
    let decodes: [(&str, Decode); 14] = [
        ("pixels in two bands on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let groups = TwoGroups(&threads);
            let req = DecodeRequest::new().parallel_in(&groups);
            d.decode(cs, data, &req).map(drop)
        }),
        (
            "pixels in floating point in two bands on four threads",
            |d, cs, data| {
                let threads = pnj2k::decode::ScopedThreads::new(4);
                let groups = TwoGroups(&threads);
                let req = DecodeRequest::new().fixed_point(false).parallel_in(&groups);
                d.decode(cs, data, &req).map(drop)
            },
        ),
        (
            "a region's pixels in two bands on four threads",
            |d, cs, data| {
                let threads = pnj2k::decode::ScopedThreads::new(4);
                let groups = TwoGroups(&threads);
                d.decode(cs, data, &region(cs).parallel_in(&groups))
                    .map(drop)
            },
        ),
        ("pixels", |d, cs, data| {
            d.decode(cs, data, &DecodeRequest::new()).map(drop)
        }),
        ("pixels in floating point", |d, cs, data| {
            let req = DecodeRequest::new().fixed_point(false);
            d.decode(cs, data, &req).map(drop)
        }),
        ("planes in floating point", |d, cs, data| {
            let req = DecodeRequest::new().fixed_point(false);
            d.decode_planes(cs, data, &req).map(drop)
        }),
        ("pixels in floating point on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new()
                .fixed_point(false)
                .parallel_in(&threads);
            d.decode(cs, data, &req).map(drop)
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
        ("pixels on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new().parallel_in(&threads);
            d.decode(cs, data, &req).map(drop)
        }),
        ("planes on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new().parallel_in(&threads);
            d.decode_planes(cs, data, &req).map(drop)
        }),
        ("a region's pixels on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            d.decode(cs, data, &region(cs).parallel_in(&threads))
                .map(drop)
        }),
    ];
    let streams = [
        ("lossy RGB", texture(256, 256, 3, false, 3)),
        ("lossless RGBA", texture(128, 96, 4, true, 4)),
        ("region of interest", region_of_interest(256)),
        ("wide strip", texture(2048, 8, 3, false, 5)),
        ("wide lossless strip", texture(1024, 4, 1, true, 6)),
        ("tall strip", texture(8, 2048, 3, false, 7)),
        ("tall lossy RGB", texture(96, 1100, 3, false, 10)),
        ("tall lossless RGBA", texture(70, 640, 4, true, 11)),
        ("lossy grey", texture(128, 128, 1, false, 8)),
        ("lossy RGB of 64x64 blocks", texture(192, 128, 3, false, 9)),
        ("tiles of both wavelets", mixed_tiles()),
        ("a narrow tile, then a wide one", offset_tiles()),
        ("lossless RGB, one component's region", component_roi()),
    ];
    for (name, data) in &streams {
        holds_within_limits(name, data, &decodes, running);
    }
}

/// A decoder keeps state for every component of a tile, whichever it
/// decodes: 64 components, of which a decode into pixels takes three.
#[test]
fn a_decode_of_many_components_holds_no_more_than_its_limit() {
    let _turn = turn();
    let decodes: [(&str, Decode); 4] = [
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
        ("planes on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new().parallel_in(&threads);
            d.decode_planes(cs, data, &req).map(drop)
        }),
    ];
    let data = many_components(64);
    holds_within_limits("64 components", &data, &decodes, four_threads_running());
}

/// An image decoded whole to hand out its rows, as one of tiles side by
/// side is, is held to the limit before it is allocated.
#[cfg(feature = "rows")]
#[test]
fn a_refused_decode_of_rows_allocates_no_image() {
    struct Never;
    impl pnj2k::decode::RowSink for Never {
        fn rows(&mut self, _: pnj2k::decode::Rows<'_>) -> Result<(), Error> {
            panic!("a refused decode hands out no rows");
        }
    }
    let _turn = turn();
    let (side, channels) = (512, 3);
    let pixels = picture(side, side, channels, 5);
    let stride = side as usize * usize::from(channels);
    let image = ImageRef::new(&pixels, side, side, stride, channels);
    let params = EncodeParams::builder()
        .tiles(pnj2k::encode::Tiles::new(256, 256))
        .build()
        .unwrap();
    let data = Encoder::new(params).encode(&image).unwrap();
    let limits = Limits::default().max_decoded_bytes(1 << 10);
    let cs = Codestream::parse(&data, limits).unwrap();
    let mut decoder = Decoder::new();
    let (r, held) = peak(|| {
        decoder.decode_rows(
            &cs,
            &data,
            &DecodeRequest::new(),
            1,
            &pnj2k::decode::Mips::default(),
            &mut Never,
        )
    });
    assert!(matches!(r, Err(Error::LimitExceeded { .. })), "{r:?}");
    assert!(held < pixels.len() / 4, "held {held} bytes");
}

/// A sink that takes every row and keeps none.
#[cfg(feature = "rows")]
struct Drain;

#[cfg(feature = "rows")]
impl pnj2k::decode::RowSink for Drain {
    fn rows(&mut self, _: pnj2k::decode::Rows<'_>) -> Result<(), Error> {
        Ok(())
    }
}

/// A decode of rows alone counts its band of four once: an image of four
/// rows takes the limit its decode into pixels does.
#[cfg(feature = "rows")]
#[test]
fn a_band_of_rows_counts_once() {
    let _turn = turn();
    let data = texture(256, 4, 3, false, 9);
    let req = DecodeRequest::new();
    let pixels = least_limit(&data, Limits::max_decoded_bytes, &|cs| {
        Decoder::new().decode(cs, &data, &req).map(drop)
    });
    let rows = least_limit(&data, Limits::max_decoded_bytes, &|cs| {
        let mips = pnj2k::decode::Mips::default();
        Decoder::new()
            .decode_rows(cs, &data, &req, 1, &mips, &mut Drain)
            .map(drop)
    });
    let band = 256 * 4 * 3;
    assert!(rows < pixels + band, "{rows} for {pixels}");
}

/// A decode of the rows of every mip level, made as `mips` says.
#[cfg(feature = "rows")]
fn every_level(
    d: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    req: &DecodeRequest<'_>,
    mips: pnj2k::decode::Mips,
) -> Result<(), Error> {
    let shape = cs.decoded_shape(req)?;
    let levels = 32 - shape.width.max(shape.height).leading_zeros();
    d.decode_rows(cs, data, req, levels as u8, &mips, &mut Drain)
        .map(drop)
}

/// The levels held to go out flipped, or whole for their alpha, count in
/// full beside all else a decode whose rows go out as they are made holds.
#[cfg(feature = "rows")]
#[test]
fn what_is_held_of_the_levels_counts_in_full() {
    use pnj2k::decode::Mips;
    let _turn = turn();
    let side = 256;
    let data = texture(side, side, 4, false, 1);
    let least = |req: &DecodeRequest<'_>, mips: Mips| {
        least_limit(&data, Limits::max_decoded_bytes, &|cs| {
            every_level(&mut Decoder::new(), cs, &data, req, mips)
        })
    };
    // Levels 1 to 8 whole, and twelve rows of each of 0 to 8.
    let whole: u64 = (1..9).map(|m| u64::from(side >> m).pow(2) * 4).sum();
    let flipped: u64 = (0..9).map(|m| u64::from(side >> m) * 4 * 12).sum();
    let req = DecodeRequest::new();
    let plain = least(&req, Mips::new());
    assert_eq!(least(&req, Mips::new().coverage(128)), plain + whole);
    assert_eq!(least(&req.flip_rows(true), Mips::new()), plain + flipped);
}

/// A tall image's levels held whole for their alpha are more than its
/// decode has to spare: the limit its box mips just fit refuses them, also
/// where the image is decoded first.
#[cfg(feature = "rows")]
#[test]
fn levels_held_whole_do_not_pass_the_limit() {
    use pnj2k::decode::Mips;
    let _turn = turn();
    let (width, height) = (512, 16384);
    let pixels = vec![200; width as usize * height as usize * 4];
    let image = ImageRef::new(&pixels, width, height, width as usize * 4, 4);
    let tiles = pnj2k::encode::Tiles::new(256, 256);
    let tiled = EncodeParams::second_life().into_builder().tiles(tiles);
    for (name, params) in [
        ("one tile", EncodeParams::second_life()),
        ("tiled", tiled.build().unwrap()),
    ] {
        let data = Encoder::new(params).encode(&image).unwrap();
        let req = DecodeRequest::new();
        let limit = least_limit(&data, Limits::max_decoded_bytes, &|cs| {
            every_level(&mut Decoder::new(), cs, &data, &req, Mips::new())
        });
        let limits = Limits::default().max_decoded_bytes(limit);
        let cs = Codestream::parse(&data, limits).unwrap();
        let (r, held) = peak(|| {
            let mips = Mips::new().coverage(128);
            every_level(&mut Decoder::new(), &cs, &data, &req, mips)
        });
        eprintln!("{name}: held {held} under a limit of {limit}: {r:?}");
        assert!(
            matches!(r, Err(Error::LimitExceeded { .. })),
            "{name}: {r:?}"
        );
        assert!(held as u64 <= limit, "{name}: held {held} under {limit}");
    }
}

/// A decode of rows with every mip level counts what it holds of them: each
/// level's band, its rows waiting to go out flipped, the levels held whole
/// for their alpha, and the lines of one channel waiting for the others'.
/// Here of an image whose rows go out as they are made, of one decoded
/// first, and of one so narrow that a channel's lines are all made before
/// the next channel's.
#[cfg(feature = "rows")]
#[test]
fn a_decode_of_rows_holds_no_more_than_its_limit() {
    use pnj2k::decode::{MipFilter, Mips, ScopedThreads};
    const WAVELET: Mips = Mips::new().filter(MipFilter::Wavelet);
    let _turn = turn();
    let decodes: [(&str, Decode); 7] = [
        ("box", |d, cs, data| {
            every_level(d, cs, data, &DecodeRequest::new(), Mips::new())
        }),
        ("box, flipped", |d, cs, data| {
            every_level(
                d,
                cs,
                data,
                &DecodeRequest::new().flip_rows(true),
                Mips::new(),
            )
        }),
        ("box, coverage", |d, cs, data| {
            every_level(
                d,
                cs,
                data,
                &DecodeRequest::new(),
                Mips::new().coverage(128),
            )
        }),
        ("wavelet", |d, cs, data| {
            every_level(d, cs, data, &DecodeRequest::new(), WAVELET)
        }),
        ("wavelet, flipped, coverage", |d, cs, data| {
            let req = DecodeRequest::new().flip_rows(true);
            every_level(d, cs, data, &req, WAVELET.coverage(128))
        }),
        ("wavelet in floating point", |d, cs, data| {
            every_level(
                d,
                cs,
                data,
                &DecodeRequest::new().fixed_point(false),
                WAVELET,
            )
        }),
        ("wavelet on four threads", |d, cs, data| {
            let threads = ScopedThreads::new(4);
            every_level(
                d,
                cs,
                data,
                &DecodeRequest::new().parallel_in(&threads),
                WAVELET,
            )
        }),
    ];
    let tiled = {
        let pixels = picture(200, 150, 4, 3);
        let tiles = pnj2k::encode::Tiles::new(64, 64);
        let params = EncodeParams::builder().tiles(tiles).build().unwrap();
        let image = ImageRef::new(&pixels, 200, 150, 800, 4);
        Encoder::new(params).encode(&image).unwrap()
    };
    let stacked = {
        let pixels = picture(64, 600, 4, 4);
        let tiles = pnj2k::encode::Tiles::new(64, 200);
        let params = EncodeParams::builder().tiles(tiles).build().unwrap();
        let image = ImageRef::new(&pixels, 64, 600, 256, 4);
        Encoder::new(params).encode(&image).unwrap()
    };
    let running = four_threads_running();
    for (name, data) in [
        ("256x256 RGBA", texture(256, 256, 4, false, 1)),
        ("512x512 RGBA", texture(512, 512, 4, false, 2)),
        ("2x4096 RGBA", texture(2, 4096, 4, false, 5)),
        ("2x4096 RGBA, reversible", texture(2, 4096, 4, true, 6)),
        ("200x150 RGBA tiled", tiled),
        ("64x600 RGBA of stacked tiles", stacked),
    ] {
        holds_within_limits(name, &data, &decodes, running);
    }
}

/// A conversion to sRGB counts the planes it makes and the tables of its
/// channels' values: here from sYCC, from matrix and grey ICC profiles,
/// with tables of 8, 12 and 16-bit channels, and from signed greyscale,
/// whose channel alone is made again. The JP2 writer refuses signed
/// greyscale (T.800 Table I.10), but a reader still meets it, so that file
/// is put together here.
#[test]
fn an_srgb_decode_holds_no_more_than_its_limit() {
    let _turn = turn();
    let decodes: [(&str, Decode); 4] = [
        ("sRGB pixels", |d, cs, data| {
            d.decode(cs, data, &DecodeRequest::new().srgb(true))
                .map(drop)
        }),
        ("16-bit sRGB pixels", |d, cs, data| {
            let format = PixelFormat::from_channels(usize::from(cs.info().components), 16);
            let req = DecodeRequest::new().srgb(true).format(format.unwrap());
            d.decode(cs, data, &req).map(drop)
        }),
        ("a region's sRGB pixels", |d, cs, data| {
            let req = DecodeRequest::new().srgb(true).region(5, 9, 40, 30);
            d.decode(cs, data, &req).map(drop)
        }),
        ("sRGB pixels on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new().srgb(true).parallel_in(&threads);
            d.decode(cs, data, &req).map(drop)
        }),
    ];
    let streams = [
        ("sYCC", planar(3, 8, false, Colour::SYCC)),
        ("16-bit sYCC", planar(3, 16, false, Colour::SYCC)),
        (
            "a matrix profile",
            planar(3, 8, false, Colour::Icc(icc(false))),
        ),
        (
            "a 12-bit matrix profile",
            planar(3, 12, false, Colour::Icc(icc(false))),
        ),
        (
            "a grey profile",
            planar(1, 8, false, Colour::Icc(icc(true))),
        ),
        ("signed greyscale", signed_greyscale()),
    ];
    let running = four_threads_running();
    for (name, data) in &streams {
        holds_within_limits(name, data, &decodes, running);
    }
}

/// An upsampled decode counts what it makes of its subsampled components:
/// planes of the pixels' size where planes are what it gives or its pixels
/// are scaled from them, and rows alone where the pixels take them as they
/// are made. Here 4:2:0 components of 8, 12 and 16 bits, with and without
/// registration offsets, repeated and interpolated.
#[test]
fn an_upsampled_decode_holds_no_more_than_its_limit() {
    let _turn = turn();
    let decodes: [(&str, Decode); 8] = [
        ("repeated pixels", |d, cs, data| {
            d.decode(cs, data, &DecodeRequest::new().upsample(true))
                .map(drop)
        }),
        ("interpolated pixels", |d, cs, data| {
            let req = DecodeRequest::new().upsample(true).interpolate(true);
            d.decode(cs, data, &req).map(drop)
        }),
        ("16-bit interpolated pixels", |d, cs, data| {
            let format = PixelFormat::from_channels(usize::from(cs.info().components), 16);
            let req = DecodeRequest::new().upsample(true).interpolate(true);
            d.decode(cs, data, &req.format(format.unwrap())).map(drop)
        }),
        ("repeated planes", |d, cs, data| {
            d.decode_planes(cs, data, &DecodeRequest::new().upsample(true))
                .map(drop)
        }),
        ("interpolated planes", |d, cs, data| {
            let req = DecodeRequest::new().upsample(true).interpolate(true);
            d.decode_planes(cs, data, &req).map(drop)
        }),
        ("a region's repeated pixels", |d, cs, data| {
            let req = DecodeRequest::new().upsample(true).region(5, 9, 40, 30);
            d.decode(cs, data, &req).map(drop)
        }),
        ("a region's interpolated pixels", |d, cs, data| {
            let req = DecodeRequest::new().upsample(true).interpolate(true);
            d.decode(cs, data, &req.region(5, 9, 40, 30)).map(drop)
        }),
        ("interpolated pixels on four threads", |d, cs, data| {
            let threads = pnj2k::decode::ScopedThreads::new(4);
            let req = DecodeRequest::new().upsample(true).interpolate(true);
            d.decode(cs, data, &req.parallel_in(&threads)).map(drop)
        }),
    ];
    let centred = [(0, 0), (1 << 14, 1 << 14), (1 << 14, 1 << 14)];
    let streams = [
        ("4:2:0", subsampled(8, &[])),
        ("12-bit 4:2:0", subsampled(12, &[])),
        ("16-bit 4:2:0", subsampled(16, &[])),
        ("4:2:0 with centred chroma", subsampled(8, &centred)),
        ("16-bit 4:2:0 with centred chroma", subsampled(16, &centred)),
    ];
    let running = four_threads_running();
    for (name, data) in &streams {
        holds_within_limits(name, data, &decodes, running);
    }
}

/// A codestream of three components of `bits` bits over 96 by 64, the
/// second and third at every other point each way, with `offsets` as their
/// registration and no colour transform.
fn subsampled(bits: u8, offsets: &[(u16, u16)]) -> Vec<u8> {
    let (w, h) = (96u32, 64u32);
    let sizes = [(w, h, 1u8), (w / 2, h / 2, 2), (w / 2, h / 2, 2)];
    let samples: Vec<Vec<i32>> = sizes
        .iter()
        .zip(1..)
        .map(|(&(w, h, _), seed)| {
            let grey = picture(w, h, 1, seed);
            grey.iter().map(|&v| i32::from(v) << (bits - 8)).collect()
        })
        .collect();
    let comps: Vec<PlaneRef<'_>> = samples
        .iter()
        .zip(sizes)
        .map(|(s, (w, h, d))| {
            PlaneRef::new(&**s, w, h, w as usize)
                .precision(bits, false)
                .subsampling(d, d)
        })
        .collect();
    let params = EncodeParams::builder()
        .colour_transform(Some(false))
        .registration(offsets)
        .build()
        .unwrap();
    Encoder::new(params)
        .encode(&PlanarImage::new(w, h, &comps))
        .unwrap()
}

/// A JP2 file of `channels` components of 96 by 64 of `bits` bits, signed
/// where `signed`, in the colour space `colour`, with no colour transform.
fn planar(channels: u8, bits: u8, signed: bool, colour: Colour) -> Vec<u8> {
    planar_in(channels, bits, signed, Some(colour))
}

/// A JP2 file of one signed 8-bit component of 96 by 64 in greyscale: its
/// signature, file type, header of an image header box and a colour
/// specification of EnumCS 17, and the codestream box, as the JP2 writer
/// wrote them before T.800 Table I.10 held its enumerated colour spaces to
/// unsigned channels.
fn signed_greyscale() -> Vec<u8> {
    let cs = planar_in(1, 8, true, None);
    let boxed = |kind: &[u8; 4], body: &[u8]| {
        let mut b = (8 + body.len() as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(body);
        b
    };
    // HEIGHT, WIDTH, NC, BPC of 8 bits signed, C, UnkC and IPR (Table I.5).
    let mut ihdr = [64u32.to_be_bytes(), 96u32.to_be_bytes()].concat();
    ihdr.extend_from_slice(&[0, 1, 0x87, 7, 0, 0]);
    // METH 1, PREC, APPROX and EnumCS 17 (Table I.11).
    let colr = [1, 0, 0, 0, 0, 0, 17];
    [
        boxed(b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A]),
        boxed(b"ftyp", &[*b"jp2 ", [0; 4], *b"jp2 "].concat()),
        boxed(
            b"jp2h",
            &[boxed(b"ihdr", &ihdr), boxed(b"colr", &colr)].concat(),
        ),
        boxed(b"jp2c", &cs),
    ]
    .concat()
}

/// As [`planar`], or the codestream alone where `colour` is `None`.
fn planar_in(channels: u8, bits: u8, signed: bool, colour: Option<Colour>) -> Vec<u8> {
    let (w, h) = (96u32, 64u32);
    let pixels = picture(w, h, channels, u64::from(bits));
    let offset = if signed { 1 << (bits - 1) } else { 0 };
    let samples: Vec<Vec<i32>> = (0..usize::from(channels))
        .map(|c| {
            let at = pixels.iter().skip(c).step_by(usize::from(channels));
            at.map(|&v| (i32::from(v) << (bits - 8)) - offset).collect()
        })
        .collect();
    let comps: Vec<PlaneRef<'_>> = samples
        .iter()
        .map(|s| PlaneRef::new(&**s, w, h, w as usize).precision(bits, signed))
        .collect();
    let mut params = EncodeParams::builder().colour_transform(Some(false));
    if let Some(colour) = colour {
        params = params.jp2(Jp2::new().colour(colour));
    }
    Encoder::new(params.build().unwrap())
        .encode(&PlanarImage::new(w, h, &comps))
        .unwrap()
}

/// A restricted ICC display profile: monochrome where `grey`, else
/// three-component matrix-based, sRGB's primaries adapted to D50, under a
/// tone curve of gamma 1.8.
fn icc(grey: bool) -> Vec<u8> {
    let curve = b"curv\0\0\0\0\0\0\0\x01\x01\xCD".to_vec();
    let xyz = |x: f64, y: f64, z: f64| {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for v in [x, y, z] {
            t.extend_from_slice(&((v * 65536.0).round() as i32).to_be_bytes());
        }
        t
    };
    let tags: Vec<(&[u8; 4], Vec<u8>)> = if grey {
        vec![(b"kTRC", curve)]
    } else {
        vec![
            (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
            (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
            (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
            (b"rTRC", curve.clone()),
            (b"gTRC", curve.clone()),
            (b"bTRC", curve),
        ]
    };
    let mut p = vec![0u8; 128];
    p[12..16].copy_from_slice(b"mntr");
    p[16..20].copy_from_slice(if grey { b"GRAY" } else { b"RGB " });
    p[20..24].copy_from_slice(b"XYZ ");
    p[36..40].copy_from_slice(b"acsp");
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    let mut offset = 132 + 12 * tags.len();
    let mut data = Vec::new();
    for (sig, t) in &tags {
        p.extend_from_slice(*sig);
        p.extend_from_slice(&(offset as u32).to_be_bytes());
        p.extend_from_slice(&(t.len() as u32).to_be_bytes());
        data.extend_from_slice(t);
        offset += t.len();
    }
    p.extend(data);
    let size = p.len() as u32;
    p[..4].copy_from_slice(&size.to_be_bytes());
    p
}

/// What four threads take to run beside a decode's own memory: four jobs
/// that wait for each other, so that every thread is alive at once.
fn four_threads_running() -> u64 {
    use pnj2k::decode::Executor;
    let threads = pnj2k::decode::ScopedThreads::new(4);
    let all = std::sync::Barrier::new(4);
    let wait = |_| {
        all.wait();
    };
    peak(|| threads.run(4, &wait)).1 as u64
}

/// Checks each decode in `decodes` against the smallest limits that let
/// it succeed with a fresh decoder. Peak heap held during the decode must
/// fit the sum of those limits. Parallel decodes may also use `running`
/// bytes for four live threads. `name` labels the stream in messages.
fn holds_within_limits(name: &str, data: &[u8], decodes: &[(&str, Decode)], running: u64) {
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
        let cs = Codestream::parse(data, limits).unwrap();
        let (r, held) = peak(|| fresh(&cs));
        r.unwrap();
        let threads = if kind.ends_with("on four threads") {
            running
        } else {
            0
        };
        let limit = decoded + layout + threads;
        eprintln!(
            "{name}, {kind}: held {held} under limits of {decoded} and {layout}, threads {threads}"
        );
        assert!(
            held as u64 <= limit,
            "{name}, {kind}: held {held} under {decoded} and {layout}, threads {threads}"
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

/// A lossless RGB texture whose region of interest is in its second
/// component alone, so that its shift takes that component, and not the
/// others, past the bit-planes of 16-bit samples; the colour transform
/// then decodes all three in 32 bits.
fn component_roi() -> Vec<u8> {
    let (width, height) = (256, 128);
    let pixels = picture(width, height, 3, 11);
    let image = ImageRef::new(&pixels, width, height, width as usize * 3, 3);
    let roi = pnj2k::encode::Roi::new()
        .rect(32, 16, 64, 48)
        .components(&[1]);
    let params = EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .content(Content::Colour)
        .roi(roi)
        .build()
        .unwrap();
    Encoder::new(params).encode(&image).unwrap()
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
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn corpus_decodes_allocate_nothing_in_steady_state() {
    let _turn = turn();
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a corpus sample (see CONTRIBUTING.md)");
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
