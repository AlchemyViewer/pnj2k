//! End-to-end decodes of codestreams built here byte by byte: requests
//! and buffers checked before decoding, memory counted against the
//! limits, depths and region-of-interest shifts the 32-bit paths cannot
//! hold, and code-blocks of chosen bytes.

use std::sync::atomic::AtomicBool;

use super::read_packets;
use crate::codestream::{RSIZ_HT, writer::cap_body};
use crate::tier1::mq::Context;
use crate::tier1::mq::encoder::MqEncoder;
use crate::tier2::Packets;
use crate::{
    Codestream, DecodeRequest, Decoder, Error, Limits, Mode, Warning,
    decode::{ImageMut, PixelFormat, Samples},
};

/// Packet header bits, with a zero stuffed after every 0xFF byte.
struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    n: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            n: 0,
        }
    }

    fn capacity(&self) -> u8 {
        if self.bytes.last() == Some(&0xFF) {
            7
        } else {
            8
        }
    }

    fn bit(&mut self, b: u32) {
        self.cur = self.cur << 1 | b as u8;
        self.n += 1;
        if self.n == self.capacity() {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.n = 0;
        }
    }

    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit(v >> i & 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let cap = self.capacity();
            self.bytes.push(self.cur << (cap - self.n));
        }
        if self.bytes.last() == Some(&0xFF) {
            self.bytes.push(0);
        }
        self.bytes
    }

    /// The bits of a raw codeword segment as predictable termination ends
    /// one (T.800 D.6): the last byte's bits after them 0, 1, 0 and so on,
    /// and after a last byte of 0xFF one more, its stuffed bit and seven
    /// such.
    fn finish_predictable(mut self) -> Vec<u8> {
        let cap = self.capacity();
        if self.n > 0 || cap == 7 {
            let pad = cap - self.n;
            self.bytes.push(self.cur << pad | 0x55 >> (8 - pad));
        }
        self.bytes
    }
}

fn segment(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// A 1x1 image of one component of `precision` bits holding `sample`,
/// with no decomposition levels: reversible with no quantisation, which
/// codes it losslessly, or irreversible with a step of 1, whose index is
/// reconstructed at the middle of its interval.
fn one_sample(precision: u8, signed: bool, sample: i64, reversible: bool) -> Vec<u8> {
    let coefficient = if signed {
        sample
    } else {
        sample - (1i64 << (precision - 1))
    };
    one_coefficient(precision, signed, coefficient, reversible, 0)
}

/// A 1x1 image of one component of `precision` bits, with no decomposition
/// levels, whose one quantised coefficient is `coefficient`: reversible
/// with no quantisation, or irreversible with the exponent `precision` and
/// `mantissa`, a step of 1 + `mantissa` / 2^11 (T.800 Formula E-3).
fn one_coefficient(
    precision: u8,
    signed: bool,
    coefficient: i64,
    reversible: bool,
    mantissa: u16,
) -> Vec<u8> {
    let p = u32::from(precision);
    let magnitude = coefficient.unsigned_abs();
    // Mb = guard bits + exponent - 1, with the exponent's 5 bits.
    let (guard, exponent) = if reversible {
        let mb = p.max(2);
        let guard = mb.saturating_sub(30).max(1);
        (guard, mb + 1 - guard)
    } else {
        (2, p)
    };
    let mb = guard + exponent - 1;
    let planes = 64 - magnitude.leading_zeros();
    let zero_planes = mb - planes;

    // Tier-1: the first cleanup pass makes the sample significant at its
    // top bit; each refinement pass gives one bit more.
    let mut enc = MqEncoder::new();
    let (mut zc, mut sign, mut first, mut later) = (
        Context::new(4),
        Context::new(0),
        Context::new(0),
        Context::new(0),
    );
    let passes = if magnitude == 0 {
        0
    } else {
        enc.encode(&mut zc, 1);
        enc.encode(&mut sign, u32::from(coefficient < 0));
        for plane in (0..planes - 1).rev() {
            let cx = if plane == planes - 2 {
                &mut first
            } else {
                &mut later
            };
            enc.encode(cx, (magnitude >> plane & 1) as u32);
        }
        3 * planes - 2
    };
    let body = if passes == 0 {
        Vec::new()
    } else {
        enc.finish()
    };

    // Tier-2: one packet, its one code-block included in layer 0.
    let mut w = BitWriter::new();
    if passes == 0 {
        w.bit(0);
    } else {
        w.bit(1);
        w.bit(1);
        for _ in 0..zero_planes {
            w.bit(0);
        }
        w.bit(1);
        match passes {
            1 => w.bit(0),
            2 => w.bits(0b10, 2),
            3..=5 => w.bits(0b1100 | (passes - 3), 4),
            6..=36 => w.bits(0b1_1110_0000 | (passes - 6), 9),
            _ => w.bits(0b1111_1111_1000_0000 | (passes - 37), 16),
        }
        let len = body.len() as u32;
        let base = 3 + passes.ilog2();
        let need = 32 - len.leading_zeros();
        let extra = need.saturating_sub(base);
        for _ in 0..extra {
            w.bit(1);
        }
        w.bit(0);
        w.bits(len, base + extra);
    }
    let header = w.finish();

    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [1u32, 1, 0, 0, 1, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, (precision - 1) | if signed { 0x80 } else { 0 }, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(
        &mut b,
        0xFF52,
        &[0, 0, 0, 1, 0, 0, 4, 4, 0, u8::from(reversible)],
    );
    let qcd = if reversible {
        vec![(guard as u8) << 5, (exponent as u8) << 3]
    } else {
        let v = (exponent as u16) << 11 | mantissa;
        vec![(guard as u8) << 5 | 2, (v >> 8) as u8, v as u8]
    };
    segment(&mut b, 0xFF5C, &qcd);
    let data_len = header.len() + body.len();
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((12 + 2 + data_len) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&header);
    b.extend_from_slice(&body);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// The codeword for `passes` coding passes in a packet header (T.800
/// Table B.4), 1 to 164.
fn pass_count(w: &mut BitWriter, passes: u32) {
    match passes {
        1 => w.bit(0),
        2 => w.bits(0b10, 2),
        3..=5 => w.bits(0b1100 | (passes - 3), 4),
        6..=36 => w.bits(0b1_1110_0000 | (passes - 6), 9),
        _ => w.bits(0xFF80 | (passes - 37), 16),
    }
}

/// A code-block contribution's length in a packet header: the increments
/// to Lblock, `lblock` before them, that `len` bytes in `passes` passes
/// need, then the length. Gives Lblock after them.
fn block_length(w: &mut BitWriter, lblock: u32, passes: u32, len: u32) -> u32 {
    let base = lblock + passes.ilog2();
    let extra = (32 - len.max(1).leading_zeros()).saturating_sub(base);
    for _ in 0..extra {
        w.bit(1);
    }
    w.bit(0);
    w.bits(len, base + extra);
    lblock + extra
}

/// A 1x1 image of one 8-bit unsigned component holding `sample` under a
/// region-of-interest shift of `shift`, with no decomposition levels: its
/// coefficient, `sample` less 128, coded shifted up by `shift` as a
/// coefficient of the region where `region` says so, and as it is, in the
/// background, otherwise. Reversible with no quantisation (Mb 8), or
/// irreversible with a step of 1 (Mb 9). The code-block has Mb plus the
/// shift bit-planes, none of them zero, and all their passes in one
/// codeword segment over as many quality layers as hold them at 164
/// passes, the most a packet header gives one, its bytes shared evenly.
fn roi_sample(sample: u8, shift: u8, region: bool, reversible: bool) -> Vec<u8> {
    let coefficient = i64::from(sample) - 128;
    let magnitude = coefficient.unsigned_abs();
    let (guard, exponent) = if reversible { (1u8, 8u8) } else { (2, 8) };
    let mb = u32::from(guard + exponent) - 1;
    let planes = mb + u32::from(shift);
    let bit = |plane: u32| -> u32 {
        let at = if region {
            plane.checked_sub(shift.into())
        } else {
            Some(plane)
        };
        at.and_then(|p| magnitude.checked_shr(p))
            .map_or(0, |m| (m & 1) as u32)
    };

    // Tier-1: each plane's cleanup pass decides a sample not yet
    // significant, and its refinement pass refines one that is; with no
    // neighbours, its significance propagation pass decides nothing.
    let mut enc = MqEncoder::new();
    let (mut zc, mut sign, mut first, mut later) = (
        Context::new(4),
        Context::new(0),
        Context::new(0),
        Context::new(0),
    );
    let (mut significant, mut refined) = (false, false);
    for plane in (0..planes).rev() {
        let b = bit(plane);
        if significant {
            enc.encode(if refined { &mut later } else { &mut first }, b);
            refined = true;
        } else {
            enc.encode(&mut zc, b);
            if b == 1 {
                enc.encode(&mut sign, u32::from(coefficient < 0));
                significant = true;
            }
        }
    }
    let body = enc.finish();
    let passes = 3 * planes - 2;
    let layers = passes.div_ceil(164);
    let share = body.len() as u32 / layers;

    // Tier-2: the code-block included in layer 0 with no zero bit-planes,
    // and in every layer after it.
    let mut packets = Vec::new();
    let (mut lblock, mut taken) = (3, 0);
    for layer in 0..layers {
        let n = (passes - 164 * layer).min(164);
        let mut len = if layer + 1 == layers {
            body.len() as u32 - taken
        } else {
            share
        };
        // A layer's bytes do not end with 0xFF, which moves to the next
        // (T.800 B.10.7).
        while layer + 1 < layers && len > 0 && body[(taken + len - 1) as usize] == 0xFF {
            len -= 1;
        }
        let mut w = BitWriter::new();
        w.bits(0b11, 2);
        if layer == 0 {
            w.bit(1);
        }
        pass_count(&mut w, n);
        lblock = block_length(&mut w, lblock, n, len);
        packets.extend_from_slice(&w.finish());
        packets.extend_from_slice(&body[taken as usize..(taken + len) as usize]);
        taken += len;
    }

    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [1u32, 1, 0, 0, 1, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    let l = (layers as u16).to_be_bytes();
    segment(
        &mut b,
        0xFF52,
        &[0, 0, l[0], l[1], 0, 0, 4, 4, 0, u8::from(reversible)],
    );
    let qcd = if reversible {
        vec![guard << 5, exponent << 3]
    } else {
        vec![guard << 5 | 2, exponent << 3, 0]
    };
    segment(&mut b, 0xFF5C, &qcd);
    segment(&mut b, 0xFF5E, &[0, 0, shift]);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((12 + 2 + packets.len()) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&packets);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// Expected output of [`roi_sample`] when planes below `dropped` are
/// omitted. ROI bits lie above those planes and survive the shift back
/// down. Background coefficients retain only decoded planes, with midpoint
/// reconstruction when lower planes are omitted.
fn truncated(sample: u8, region: bool, dropped: u32) -> i64 {
    let coefficient = i64::from(sample) - 128;
    let magnitude = coefficient.unsigned_abs();
    let kept = if region {
        magnitude
    } else {
        match magnitude.checked_shr(dropped).unwrap_or(0) {
            0 => 0,
            m => m << dropped | (1 << dropped) >> 1,
        }
    };
    128 + coefficient.signum() * kept as i64
}

/// A main header and EOC with no tile-parts, so that every tile is missing:
/// one 8-bit unsigned component over `x0..x1` by `y0..y1`, tiles of `tw`
/// by `th`, `levels` levels of the 5/3.
fn header_only(x0: u32, y0: u32, x1: u32, y1: u32, tw: u32, th: u32, levels: u8) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [x1, y1, x0, y0, tw, th, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, levels, 4, 4, 0, 1]);
    let bands = 3 * usize::from(levels) + 1;
    let qcd: Vec<u8> = std::iter::once(2 << 5)
        .chain(std::iter::repeat_n(9 << 3, bands))
        .collect();
    segment(&mut b, 0xFF5C, &qcd);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// A stride so large that the rows before the last overflow the address
/// space is refused, for 8-bit pixels written straight from the lines and
/// for 16-bit ones interleaved from planes.
#[test]
fn a_stride_past_the_address_space_is_refused() {
    let data = header_only(0, 0, 8, 5, 8, 5, 0);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let stride = 1usize << (usize::BITS - 2);
    let req = DecodeRequest::new().format(PixelFormat::Gray8);
    let mut buf = vec![0u8; 8];
    let r = Decoder::new().decode_into(&cs, &data, &req, ImageMut::new(&mut buf, 8, 5, stride));
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let req = DecodeRequest::new().format(PixelFormat::Gray16);
    let mut buf = vec![0u16; 8];
    let r = Decoder::new().decode_into(&cs, &data, &req, ImageMut::new_u16(&mut buf, 8, 5, stride));
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
}

/// Discarding more levels than the image has fails whether or not its
/// tiles' data has arrived.
#[test]
fn discarding_past_the_levels_fails_without_tile_data() {
    let data = header_only(0, 0, 8, 8, 8, 8, 1);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().reduce(2);
    let mut decoder = Decoder::new();
    let r = decoder.decode(&cs, &data, &req);
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let r = decoder.decode_planes(&cs, &data, &req);
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    decoder.decode(&cs, &data, &req.reduce(1)).unwrap();
}

/// The output of a decode into pixels counts toward `max_decoded_bytes`
/// before it is allocated, whether the decoder allocates it or the caller.
#[test]
fn the_output_counts_toward_the_decoded_bytes() {
    let data = header_only(0, 0, 4096, 4096, 64, 64, 0);
    let limits = Limits::default().max_decoded_bytes(1 << 20);
    let cs = Codestream::parse(&data, limits).unwrap();
    let mut decoder = Decoder::new();
    for req in [
        DecodeRequest::new(),
        DecodeRequest::new().format(PixelFormat::Gray16),
    ] {
        let r = decoder.decode(&cs, &data, &req);
        assert!(
            matches!(r, Err(Error::LimitExceeded { .. })),
            "{:?}",
            r.err()
        );
    }
    let mut buf = vec![0u8; 4096 * 4096];
    let r = decoder.decode_into(
        &cs,
        &data,
        &DecodeRequest::new(),
        ImageMut::new(&mut buf, 4096, 4096, 4096),
    );
    assert!(
        matches!(r, Err(Error::LimitExceeded { .. })),
        "{:?}",
        r.err()
    );
    // Room for the output and the lines.
    let limits = Limits::default().max_decoded_bytes(64 << 20);
    let cs = Codestream::parse(&data, limits).unwrap();
    decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
    // The largest image the default limits parse: its 4 GiB of pixels pass
    // no limit.
    let data = header_only(0, 0, 65535, 65535, 512, 512, 0);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let r = decoder.decode(&cs, &data, &DecodeRequest::new());
    assert!(
        matches!(r, Err(Error::LimitExceeded { .. })),
        "{:?}",
        r.err()
    );
}

/// One 8-bit component of `side` by `side` in one tile, one level of the
/// 5/3, empty packets, and a region-of-interest shift of `roi`.
fn empty_tile(side: u32, roi: Option<u8>) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [side, side, 0, 0, side, side, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 10 << 3, 10 << 3, 11 << 3]);
    if let Some(shift) = roi {
        segment(&mut b, 0xFF5E, &[0, 0, shift]);
    }
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&(12u32 + 2 + 2).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
    b
}

/// A tile decoded whole counts its subbands and synthesis toward
/// `max_decoded_bytes`: a region-of-interest shift of 25 takes this 8-bit
/// tile past the bit-planes the line-based paths hold.
#[test]
fn a_tile_decoded_whole_counts_toward_the_decoded_bytes() {
    let side = 512u32;
    let limits = Limits::default().max_decoded_bytes(21 * u64::from(side * side));
    let mut decoder = Decoder::new();
    let line = empty_tile(side, None);
    let cs = Codestream::parse(&line, limits).unwrap();
    decoder.decode(&cs, &line, &DecodeRequest::new()).unwrap();
    decoder
        .decode_planes(&cs, &line, &DecodeRequest::new())
        .unwrap();
    let deep = empty_tile(side, Some(25));
    let cs = Codestream::parse(&deep, limits).unwrap();
    let r = decoder.decode(&cs, &deep, &DecodeRequest::new());
    assert!(
        matches!(r, Err(Error::LimitExceeded { .. })),
        "{:?}",
        r.err()
    );
    let r = decoder.decode_planes(&cs, &deep, &DecodeRequest::new());
    assert!(
        matches!(r, Err(Error::LimitExceeded { .. })),
        "{:?}",
        r.err()
    );
    let cs = Codestream::parse(&deep, Mode::Lenient).unwrap();
    let image = decoder.decode(&cs, &deep, &DecodeRequest::new()).unwrap();
    assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
}

/// A request that cannot give pixels fails before anything is decoded: here
/// before a raised cancellation flag is seen.
#[test]
fn a_request_is_checked_before_decoding() {
    let data = header_only(0, 0, 8, 8, 8, 8, 0);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let flag = AtomicBool::new(true);
    let mut decoder = Decoder::new();
    let req = DecodeRequest::new().format(PixelFormat::Rgb8).cancel(&flag);
    let r = decoder.decode(&cs, &data, &req);
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let req = DecodeRequest::new()
        .format(PixelFormat::Gray16)
        .cancel(&flag);
    let mut buf = vec![0u16; 63];
    let r = decoder.decode_into(&cs, &data, &req, ImageMut::new_u16(&mut buf, 8, 8, 8));
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let mut buf = vec![0u8; 64];
    let r = decoder.decode_into(&cs, &data, &req, ImageMut::new(&mut buf, 8, 8, 8));
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let mut buf = vec![0u16; 64];
    let r = decoder.decode_into(&cs, &data, &req, ImageMut::new_u16(&mut buf, 8, 7, 8));
    assert!(matches!(r, Err(Error::InvalidRequest(_))), "{:?}", r.err());
    let r = decoder.decode_into(&cs, &data, &req, ImageMut::new_u16(&mut buf, 8, 8, 8));
    assert_eq!(r.err(), Some(Error::Cancelled));
}

/// An option that asks for something other than what a decode gives is
/// refused before anything is decoded, and one that says only how to
/// decode is taken where nothing is decoded that way.
#[test]
fn options_a_decode_cannot_honour_are_refused() {
    let data = header_only(0, 0, 8, 8, 8, 8, 0);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let flag = AtomicBool::new(true);
    let mut decoder = Decoder::new();
    let req = || DecodeRequest::new().cancel(&flag);
    for (what, req) in [
        ("a format", req().format(PixelFormat::Gray8)),
        ("flipped rows", req().flip_rows(true)),
        ("sRGB", req().srgb(true)),
    ] {
        let r = decoder.decode_planes(&cs, &data, &req);
        assert!(matches!(r, Err(Error::InvalidRequest(_))), "{what}: {r:?}");
    }
    let float = req().float_planes(true);
    let mut buf = vec![0u8; 64];
    let refused = [
        decoder.decode(&cs, &data, &float).err(),
        decoder
            .decode_into(&cs, &data, &float, ImageMut::new(&mut buf, 8, 8, 8))
            .err(),
        cs.decoded_shape(&float).err(),
    ];
    for r in refused {
        assert!(matches!(r, Some(Error::InvalidRequest(_))), "{r:?}");
    }
    // Nothing to upsample, and no irreversible wavelet.
    for fixed in [false, true] {
        let hints = DecodeRequest::new().interpolate(true).fixed_point(fixed);
        decoder.decode(&cs, &data, &hints).unwrap();
        decoder.decode_planes(&cs, &data, &hints).unwrap();
        cs.decoded_shape(&hints).unwrap();
    }
    // Options set to what they are by default ask for nothing.
    let plain = DecodeRequest::new().flip_rows(false).float_planes(false);
    decoder.decode_planes(&cs, &data, &plain).unwrap();
    decoder.decode(&cs, &data, &plain).unwrap();
}

fn decode_one(data: &[u8]) -> (Samples, u8) {
    let cs = Codestream::parse(data, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, data, &DecodeRequest::new())
        .unwrap();
    let p = &planes.planes()[0];
    (p.samples().clone(), p.precision())
}

#[test]
fn deep_reversible_samples_decode_exactly() {
    for (precision, signed, sample) in [
        (8, false, 200),
        (20, false, 0xA_BCDE),
        (31, false, 0x7FFF_FFFE),
        (32, false, 0xFFFF_FFFF),
        (32, true, -0x7FFF_FFFF),
        (36, false, 0x8_1234_5678),
        (36, true, -0x7_6543_2101),
        (36, false, 1 << 35),
    ] {
        let data = one_sample(precision, signed, sample, true);
        let (samples, p) = decode_one(&data);
        assert_eq!(p, precision);
        let got = match samples {
            Samples::I32(v) => i64::from(v[0]),
            Samples::I64(v) => v[0],
            other => panic!("{other:?}"),
        };
        assert_eq!(got, sample, "{precision} bits, signed {signed}");
        assert_eq!(
            precision > 31,
            matches!(decode_one(&data).0, Samples::I64(_))
        );
    }
}

/// A code-block of more bit-planes than Tier-1 holds, which only a large
/// region-of-interest shift gives, decodes its 62 most significant planes
/// and drops the passes of the rest (T.803 A.1.6), with no warning: a
/// coefficient of the region comes out whole, and one of the background as
/// truncating its bits to the planes decoded leaves it. Reversible blocks
/// go to a tile decoded whole, irreversible ones to the line-based path,
/// where a coefficient of the region lies at the middle of its last
/// plane's interval (E.1.1.2, r = 1/2), as floating-point planes show.
#[test]
fn deep_code_blocks_decode_their_most_significant_planes() {
    for reversible in [true, false] {
        let mb = if reversible { 8 } else { 9 };
        for shift in [54u8, 60, 100, 255] {
            let dropped = (mb + u32::from(shift)).saturating_sub(62);
            for (sample, region) in [
                (200, true),
                (20, true),
                (128, true),
                (255, true),
                (200, false),
                (20, false),
                (255, false),
            ] {
                let data = roi_sample(sample, shift, region, reversible);
                let cs = Codestream::parse(&data, Mode::Strict).unwrap();
                let planes = Decoder::new()
                    .decode_planes(&cs, &data, &DecodeRequest::new())
                    .unwrap();
                let got = match planes.planes()[0].samples() {
                    Samples::I32(v) => i64::from(v[0]),
                    Samples::I64(v) => v[0],
                    other => panic!("{other:?}"),
                };
                let at =
                    format!("reversible {reversible}, shift {shift}, {sample} region {region}");
                assert_eq!(got, truncated(sample, region, dropped), "{at}");
                assert!(planes.warnings().is_empty(), "{at}");
                if !reversible {
                    let req = DecodeRequest::new().float_planes(true);
                    let planes = Decoder::new().decode_planes(&cs, &data, &req).unwrap();
                    let got = match planes.planes()[0].samples() {
                        Samples::F32(v) => f64::from(v[0]),
                        Samples::F64(v) => v[0],
                        other => panic!("{other:?}"),
                    };
                    // The step is 1, and a coefficient of the background
                    // keeps its planes' midpoint, a whole number.
                    let coefficient = f64::from(sample) - 128.0;
                    let want = if region && coefficient != 0.0 {
                        128.0 + coefficient + 0.5 * coefficient.signum()
                    } else {
                        truncated(sample, region, dropped) as f64
                    };
                    assert_eq!(got, want, "{at}, floating point");
                }
            }
        }
    }
}

/// An irreversible quantisation index is reconstructed at the middle of
/// its interval, half a step from zero further than the index.
fn midpoint(precision: u8, signed: bool, sample: i64) -> f64 {
    let dc = if signed { 0 } else { 1i64 << (precision - 1) };
    let q = sample - dc;
    let half = 0.5 * q.signum() as f64;
    q as f64 + half + dc as f64
}

#[test]
fn deep_irreversible_samples_reconstruct_at_the_midpoint() {
    for (precision, signed, sample) in [
        (8, false, 77),
        (16, true, -12345),
        (20, false, 0xA_BCDE),
        (24, false, 0xAB_CDEF),
        (28, true, -0x7AB_CDEF),
        (30, false, 0x3FFF_FFF0),
    ] {
        let data = one_sample(precision, signed, sample, false);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut decoder = Decoder::new();
        let req = DecodeRequest::new().float_planes(true);
        let planes = decoder.decode_planes(&cs, &data, &req).unwrap();
        let got = match planes.planes()[0].samples() {
            Samples::F32(v) => f64::from(v[0]),
            Samples::F64(v) => v[0],
            other => panic!("{other:?}"),
        };
        assert_eq!(
            got,
            midpoint(precision, signed, sample),
            "{precision} bits, signed {signed}"
        );
        assert_eq!(
            precision > 16,
            matches!(planes.planes()[0].samples(), Samples::F64(_))
        );
        // Integer planes round half to even.
        let (ints, _) = decode_one(&data);
        let want = midpoint(precision, signed, sample).round_ties_even() as i64;
        let got = match ints {
            Samples::I32(v) => i64::from(v[0]),
            Samples::I64(v) => v[0],
            other => panic!("{other:?}"),
        };
        assert_eq!(got, want, "{precision} bits, signed {signed}");
    }
}

/// The colour transform must not join components whose samples occupy
/// different reference-grid positions, even when their sample counts match.
/// Here each component has one sample. The first is at x = 2 on its grid;
/// the others are at x = 1 on grids with half that resolution.
#[test]
fn a_colour_transform_over_components_in_different_places_is_skipped() {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [3u32, 1, 2, 0, 3, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 3, 7, 1, 1, 7, 2, 1, 7, 2, 1]);
    segment(&mut b, 0xFF51, &siz);
    // One layer, the colour transform, no levels, reversible.
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 1, 0, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 9 << 3]);
    // One empty packet per component.
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&(12u32 + 2 + 3).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93, 0, 0, 0, 0xFF, 0xD9]);

    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(
        planes.warnings(),
        [Warning::ColourTransformSkipped { tile: 0 }]
    );
    for p in planes.planes() {
        assert_eq!(p.samples(), &Samples::I32(vec![128]));
    }
}

/// The colour transform joins three components of one separation on the
/// reference grid (T.800 G.2, G.3): where one is sampled every second
/// column or row, the transform is not applied, with a warning, which
/// strict mode fails on, even in an image a sample wide or high, where the
/// three's samples are as many and lie alike. Such a transform was once
/// applied with no warning, and skipped in a larger image.
#[test]
fn a_colour_transform_over_components_of_other_separations_is_skipped() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(true))
        .levels(0)
        .build()
        .unwrap();
    let skipped = Warning::ColourTransformSkipped { tile: 0 };
    for (w, h) in [(1u32, 1u32), (1, 5), (3, 1), (4, 4)] {
        let rgb = busy_image(w, h, 3, w + h);
        let mut b = Encoder::new(params.clone())
            .encode(&ImageRef::new(&rgb, w, h, 3 * w as usize, 3))
            .unwrap();
        // The second component's XRsiz, or its YRsiz where the image is a
        // sample high: after SOC, SIZ's marker and length, Rsiz, the eight
        // grid values, Csiz, the first component and its Ssiz.
        let at = if h == 1 { 47 } else { 46 };
        assert_eq!(b[at], 1);
        b[at] = 2;
        let cs = Codestream::parse(&b, Mode::Strict).unwrap();
        let strict = Decoder::new().decode_planes(&cs, &b, &DecodeRequest::new());
        assert_eq!(
            strict.err(),
            Some(Error::Strict(skipped.clone())),
            "{w}x{h}"
        );
        // Leniently, each component as it is coded: as with no transform.
        let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, &b, &DecodeRequest::new())
            .unwrap();
        assert_eq!(planes.warnings(), std::slice::from_ref(&skipped));
        let cod = b.windows(2).position(|m| m == [0xFF, 0x52]).unwrap();
        assert_eq!(b[cod + 8], 1, "COD's colour transform");
        b[cod + 8] = 0;
        let cs = Codestream::parse(&b, Mode::Strict).unwrap();
        let plain = Decoder::new()
            .decode_planes(&cs, &b, &DecodeRequest::new())
            .unwrap();
        assert!(plain.planes() == planes.planes(), "{w}x{h}");
    }
}

/// The colour transform joins three components: in an image of fewer, a
/// COD that asks for it is warned of, and nothing is joined.
#[test]
fn a_colour_transform_over_fewer_than_three_components_is_skipped() {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [1u32, 1, 0, 0, 1, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 2, 7, 1, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    // One layer, the colour transform, no levels, reversible.
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 1, 0, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 9 << 3]);
    // One empty packet per component.
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&(12u32 + 2 + 2).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93, 0, 0, 0xFF, 0xD9]);

    let skipped = Warning::ColourTransformSkipped { tile: 0 };
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(planes.warnings(), std::slice::from_ref(&skipped));
    for p in planes.planes() {
        assert_eq!(p.samples(), &Samples::I32(vec![128]));
    }
    let cs = Codestream::parse(&b, Mode::Strict).unwrap();
    let strict = Decoder::new().decode_planes(&cs, &b, &DecodeRequest::new());
    assert_eq!(strict.err(), Some(Error::Strict(skipped)));
}

/// Decoding joins components with different bit depths when the encoder
/// used the colour transform, but warns because T.800 G.2 forbids this.
/// Here SIZ is changed to label a lossless RGB image's blue component as
/// 10-bit, shifting its decoded samples by 384.
#[test]
fn a_colour_transform_over_mixed_depths_is_applied() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let (w, h) = (8u32, 8u32);
    let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 37 % 256) as u8).collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(true))
        .build()
        .unwrap();
    let mut b = Encoder::new(params)
        .encode(&ImageRef::new(&rgb, w, h, 3 * w as usize, 3))
        .unwrap();
    // SIZ's third Ssiz, after SOC, SIZ's marker and length, Rsiz, the
    // eight grid values, Csiz and two components.
    assert_eq!(b[48], 7);
    b[48] = 9;

    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(
        planes.warnings(),
        [Warning::ColourTransformDepth { tile: 0 }]
    );
    for (c, p) in planes.planes().iter().enumerate() {
        let shift = if c == 2 { 384 } else { 0 };
        let expected: Vec<i32> = rgb
            .iter()
            .skip(c)
            .step_by(3)
            .map(|&v| i32::from(v) + shift)
            .collect();
        assert_eq!(p.samples(), &Samples::I32(expected), "{c}");
    }
    let cs = Codestream::parse(&b, Mode::Strict).unwrap();
    let strict = Decoder::new().decode_planes(&cs, &b, &DecodeRequest::new());
    assert!(matches!(
        strict,
        Err(Error::Strict(Warning::ColourTransformDepth { .. }))
    ));
}

/// The irreversible colour transform over components of different bit
/// depths joins their samples as they are, in fixed point as in floating
/// point: fixed point holds each component at its own depth's scale, so
/// the three are then synthesised in floating point. Here SIZ is changed
/// to label an RGB image's green component as 6-bit.
#[test]
fn an_irreversible_colour_transform_over_mixed_depths_is_the_same_in_fixed_point() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let (w, h) = (16u32, 16u32);
    let rgb = busy_image(w, h, 3, 5);
    let params = EncodeParams::builder()
        .reversible(false)
        .colour_transform(Some(true))
        .build()
        .unwrap();
    let mut b = Encoder::new(params)
        .encode(&ImageRef::new(&rgb, w, h, 3 * w as usize, 3))
        .unwrap();
    // SIZ's second Ssiz, three bytes before its third.
    assert_eq!(b[45], 7);
    b[45] = 5;

    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let fixed = decoder
        .decode_planes(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(
        fixed.warnings(),
        [Warning::ColourTransformDepth { tile: 0 }]
    );
    let float = decoder
        .decode_planes(&cs, &b, &DecodeRequest::new().fixed_point(false))
        .unwrap();
    for (c, (a, b)) in fixed.planes().iter().zip(float.planes()).enumerate() {
        let (a, b) = (integers(a.samples()), integers(b.samples()));
        let apart = a.iter().zip(&b).map(|(a, b)| (a - b).abs()).max();
        assert!(apart <= Some(1), "component {c}: {apart:?} apart");
    }
    // Pixels are of 8 bits, the image's deepest component scaled to them
    // as the planes' samples are.
    let pixels = decoder.decode(&cs, &b, &DecodeRequest::new()).unwrap();
    let exact = decoder
        .decode(&cs, &b, &DecodeRequest::new().fixed_point(false))
        .unwrap();
    let apart = pixels
        .as_u8()
        .unwrap()
        .iter()
        .zip(exact.as_u8().unwrap())
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(apart <= Some(4), "{apart:?} apart");
}

/// Reversible components the colour transform joins stay joined where one
/// takes the deep path and the others a 32-bit one: here a region of
/// interest shifts the first component's coefficients past 30 bit-planes.
#[test]
fn a_colour_transform_joins_reversible_components_on_any_path() {
    use crate::{
        EncodeParams, Encoder,
        encode::{PlanarImage, PlaneRef, Roi},
    };

    let (w, h) = (24u32, 20u32);
    let samples: Vec<Vec<i32>> = (0..3i32)
        .map(|c| {
            (0..w * h)
                .map(|i| (i as i32 * 7_919 + c * 104_729) % (1 << 20))
                .collect()
        })
        .collect();
    let comps: Vec<PlaneRef<'_>> = samples
        .iter()
        .map(|s| PlaneRef::new(&**s, w, h, w as usize).precision(20, false))
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(2)
        .roi(Roi::new().rect(4, 4, 8, 8).components(&[0]))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(w, h, &comps))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &DecodeRequest::new())
        .unwrap();
    assert_eq!(planes.warnings(), []);
    for (p, want) in planes.planes().iter().zip(&samples) {
        let got: Vec<i64> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| p.get(x, y))
            .collect();
        let want: Vec<i64> = want.iter().map(|&v| i64::from(v)).collect();
        assert_eq!(got, want);
    }
}

/// Noise of `precision` bits over a gradient, `width` by `height`.
fn noise(width: u32, height: u32, precision: u8, seed: u32) -> Vec<i32> {
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let top = 1i64 << precision;
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let ramp = (i64::from(x) * 3 + i64::from(y) * 5) * (top / 512).max(1);
            ((ramp + i64::from(state >> 24) * (top / 1024).max(1)) % top) as i32
        })
        .collect()
}

/// A component decodes to the same samples whatever else a decode asks
/// for. One too deep for the line-based paths is decoded whole, and the
/// components beside it line by line, as they are when asked for alone;
/// the colour transform's three take one path between them. Here a 20-bit
/// component lies beside components of 8 to 16 bits, irreversible in fixed
/// and in floating point and reversible, after the transform's three and
/// among them. A tile with one such component was once decoded whole, and
/// the others' samples came out up to a code value from their own.
#[test]
fn a_component_decodes_alike_beside_one_decoded_whole() {
    use crate::{
        EncodeParams, Encoder,
        encode::{PlanarImage, PlaneRef},
    };

    let executors = executors();
    let (w, h) = (96u32, 80u32);
    let cases: [(&[u8], bool); 5] = [
        (&[8, 20], false),
        (&[12, 20], false),
        (&[16, 20], false),
        (&[8, 8, 8, 20], true),
        (&[20, 20, 20, 8], true),
    ];
    for (reversible, fixed) in [(false, true), (false, false), (true, true)] {
        for (depths, mct) in cases {
            let samples: Vec<Vec<i32>> = (0u32..)
                .zip(depths)
                .map(|(c, &p)| noise(w, h, p, c + 1))
                .collect();
            let comps: Vec<PlaneRef<'_>> = samples
                .iter()
                .zip(depths)
                .map(|(s, &p)| PlaneRef::new(&**s, w, h, w as usize).precision(p, false))
                .collect();
            let params = EncodeParams::builder()
                .reversible(reversible)
                .levels(3)
                .code_blocks(32, 32)
                .colour_transform(Some(mct))
                .build()
                .unwrap();
            let bytes = Encoder::new(params)
                .encode(&PlanarImage::new(w, h, &comps))
                .unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            let req = DecodeRequest::new().fixed_point(fixed);
            let all = Decoder::new().decode_planes(&cs, &bytes, &req).unwrap();
            for executor in &executors {
                let spread = req.clone().parallel_in(&**executor);
                let spread = Decoder::new().decode_planes(&cs, &bytes, &spread).unwrap();
                assert!(spread.planes() == all.planes(), "{depths:?} over threads");
            }
            let n = depths.len() as u16;
            let asked: Vec<std::ops::RangeInclusive<u16>> = if mct {
                vec![0..=2, 3..=3]
            } else {
                (0..n).map(|c| c..=c).collect()
            };
            for range in asked {
                let alone = req.clone().components(range.clone());
                let part = Decoder::new().decode_planes(&cs, &bytes, &alone).unwrap();
                for (plane, c) in part.planes().iter().zip(range) {
                    assert!(
                        plane.samples() == all.planes()[usize::from(c)].samples(),
                        "{depths:?}, reversible {reversible}, fixed {fixed}: component {c} \
                         differs alone"
                    );
                }
            }
        }
    }
}

/// So it does in pixels: an 8-bit component of the 5/3 whose region of
/// interest shifts it past 30 bit-planes is decoded whole, into its channel
/// of the pixels, and 8-bit components of the 9/7 beside it go line by
/// line into their own in fixed point, as they do alone. The shift is put
/// in after encoding, over an image coded without one: every coefficient
/// lies above it, as in a region, and comes back down by it to its own
/// value, so that the 5/3 component decodes as it does with no shift.
#[test]
fn a_channel_decodes_alike_beside_one_decoded_whole() {
    use crate::{
        EncodeParams, Encoder, ImageRef,
        encode::{ComponentParams, Content, Layer},
    };

    let (w, h) = (96u32, 80u32);
    let px = busy_image(w, h, 3, 9);
    let params = EncodeParams::builder()
        .reversible(false)
        .content(Content::Data)
        .colour_transform(Some(false))
        .levels(3)
        .layers(&[Layer::Psnr(36.0)])
        .component(0, ComponentParams::new().reversible(true))
        .build()
        .unwrap();
    let plain = Encoder::new(params)
        .encode(&ImageRef::new(&px, w, h, 3 * w as usize, 3))
        .unwrap();
    // RGN for component 0, maxshift (Srgn 0), SPrgn 30, before the first
    // tile-part.
    let mut bytes = plain.clone();
    let sot = bytes.windows(2).position(|m| m == [0xFF, 0x90]).unwrap();
    bytes.splice(sot..sot, [0xFF, 0x5E, 0, 5, 0, 0, 30]);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let path = |c: usize| {
        let cp = &cs.main_params.comps[c];
        super::path_of(cp, 8, false, &DecodeRequest::new(), false)
    };
    assert_eq!((path(0), path(1)), (super::Path::Deep, super::Path::Irr16));

    let mut decoder = Decoder::new();
    let both = decoder.decode(&cs, &bytes, &DecodeRequest::new()).unwrap();
    assert_eq!(both.warnings(), []);
    let both = both.as_u8().unwrap();
    for executor in executors() {
        let spread = DecodeRequest::new().parallel_in(&*executor);
        let spread = decoder.decode(&cs, &bytes, &spread).unwrap();
        assert!(spread.as_u8() == Some(both), "over threads");
    }
    let channel = |k: usize| -> Vec<u8> { both.iter().skip(k).step_by(3).copied().collect() };
    let unshifted = Codestream::parse(&plain, Mode::Strict).unwrap();
    let shifted = [
        (0u16, &unshifted, &plain),
        (1, &cs, &bytes),
        (2, &cs, &bytes),
    ];
    for (c, cs, data) in shifted {
        let alone = DecodeRequest::new().components(c..=c);
        let alone = decoder.decode(cs, data, &alone).unwrap();
        assert!(
            alone.as_u8() == Some(&*channel(usize::from(c))),
            "channel {c} differs alone"
        );
    }
}

/// A flat colour coded with every pass at the default step decodes to the
/// colour, as floating point and OpenJPEG decode it. Its data is fine, so
/// the decode's default takes floating point once the packets are read
/// ([`super::coded_error`]). In fixed point alone these four came out with
/// 34 to 249 of their samples a code value off: fixed point's rounding,
/// alike over a flat area, came to up to 0.4 of a code value in a
/// component, which the colour transform multiplies by up to 1.772.
#[test]
fn a_flat_colour_coded_finely_decodes_to_the_colour() {
    use crate::encode::Layer;
    use crate::{EncodeParams, Encoder, ImageRef};

    let (w, h) = (64u32, 64u32);
    for colour in [[0u8, 3, 3], [0, 0, 1], [1, 0, 0], [0, 64, 127]] {
        let px: Vec<u8> = colour.repeat((w * h) as usize);
        let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
        let params = EncodeParams::builder()
            .levels(5)
            .layers(&[Layer::All])
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let decoded = Decoder::new()
            .decode(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        let (pixels, _) = decoded.as_u8().unwrap().as_chunks::<3>();
        let wrong = pixels.iter().filter(|p| **p != colour).count();
        assert_eq!(wrong, 0, "{colour:?}");
    }
}

/// A prefix is judged by the data it holds ([`super::coded_error`]), as
/// the whole file is: a prefix of a texture coded finely in one layer
/// takes floating point, its code-blocks yet to come adding nothing, and
/// gives floating point's pixels, where every prefix with packets still to
/// come once kept fixed point and some came out below floating point's
/// and OpenJPEG's. The first of two layers, coded coarsely, keeps fixed
/// point, as does a prefix that ends before any code-block's data, whose
/// samples are the middle of the range in either arithmetic.
#[test]
fn a_prefix_is_judged_by_the_data_it_holds() {
    use super::Path::{Irr16, Irr32};
    use crate::encode::Layer;
    use crate::{EncodeParams, Encoder, ImageRef};

    let (w, h) = (128u32, 128u32);
    let px = busy_image(w, h, 3, 9);
    let image = ImageRef::new(&px, w, h, w as usize * 3, 3);
    let encode = |layers: &[Layer]| {
        let params = EncodeParams::builder()
            .levels(5)
            .layers(layers)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    let mut decoder = Decoder::new();
    // The paths the first three components took in a decode of `len`
    // bytes of `data`, and whether it gave floating point's pixels.
    let mut paths = |data: &[u8], len: usize| {
        let cut = &data[..len];
        let cs = Codestream::parse(cut, Mode::Lenient).unwrap();
        let got = decoder.decode(&cs, cut, &DecodeRequest::new()).unwrap();
        let paths = decoder.paths[..3].to_vec();
        let float = DecodeRequest::new().fixed_point(false);
        let want = decoder.decode(&cs, cut, &float).unwrap();
        (paths, got.as_u8() == want.as_u8())
    };
    let fine = encode(&[Layer::All]);
    for share in [4, 2] {
        let (got, same) = paths(&fine, fine.len() / share);
        assert_eq!(got, [Irr32; 3], "a fine prefix, 1/{share}");
        assert!(same, "a fine prefix, 1/{share}, against floating point");
    }
    let sod = fine.windows(2).position(|b| b == [0xFF, 0x93]).unwrap();
    assert_eq!(paths(&fine, sod + 2).0, [Irr16; 3], "no code-block's data");
    let layered = encode(&[Layer::Psnr(30.0), Layer::All]);
    let cs = Codestream::parse(&layered, Mode::Strict).unwrap();
    let first = super::layer_ends(&cs, &layered).unwrap()[0];
    let first = usize::try_from(first).unwrap();
    assert_eq!(paths(&layered, first).0, [Irr16; 3], "a coarse first layer");
    assert_eq!(
        paths(&layered, layered.len()).0,
        [Irr32; 3],
        "the whole file"
    );
}

/// Prefixes of textures coded as data, with no colour transform, judge
/// each component alone, and so mix components in fixed point and in
/// floating point in any order. Their pixels go from the chains into the
/// pixels in fixed point, the components in floating point made the fixed
/// point's (`vector::pack_fix_floats`, `Packer::FixFloat`), and give the
/// pixels, reach and warnings of each line copied out of its chain and
/// each component packed on its own path ([`super::COPIED`]): a level held
/// whole, lines wider than that, and a lowest subband alone.
#[test]
fn components_mixed_in_fixed_and_floating_point_pack_as_copied() {
    use super::COPIED;
    use super::Path::{Irr16, Irr32};
    use crate::encode::Content;
    use crate::{EncodeParams, Encoder, ImageRef};

    let mut decoder = Decoder::new();
    let mut mixed = 0;
    for (side, channels, seed) in [(128u32, 3u8, 3u32), (128, 4, 5), (256, 3, 7), (256, 4, 11)] {
        // Smooth channels, coded finely in a few bytes, between busy ones,
        // which a prefix leaves coarse.
        let busy = busy_image(side, side, channels, seed);
        let px: Vec<u8> = busy
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let (c, at) = (i % usize::from(channels), i / usize::from(channels));
                let (x, y) = (at as u32 % side, at as u32 / side);
                if (c + seed as usize).is_multiple_of(2) {
                    ((x + y) * 255 / (2 * side)) as u8
                } else {
                    v
                }
            })
            .collect();
        let stride = side as usize * usize::from(channels);
        let image = ImageRef::new(&px, side, side, stride, channels);
        let params = EncodeParams::second_life()
            .into_builder()
            .content(Content::Data)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        for len in (300..bytes.len().min(9000)).step_by(150) {
            let cut = &bytes[..len];
            let Ok(cs) = Codestream::parse(cut, Mode::Lenient) else {
                continue;
            };
            for reduce in [0, 1, 5] {
                let req = DecodeRequest::new().reduce(reduce);
                COPIED.with(|s| s.set(true));
                let copied = decoder.decode(&cs, cut, &req);
                COPIED.with(|s| s.set(false));
                let straight = decoder.decode(&cs, cut, &req);
                let paths = &decoder.paths[..usize::from(channels)];
                let among = (0..paths.len() - 1).any(|c| paths[c] == Irr32);
                if among && paths.contains(&Irr16) {
                    mixed += 1;
                }
                assert!(
                    straight == copied,
                    "{side} px, {channels} channels, {len} bytes, reduce {reduce}: {paths:?}"
                );
            }
        }
    }
    assert!(mixed > 0, "no decode mixed the two");
}

/// Planes written a line at a time give what writing each sample alone
/// gives ([`super::A_SAMPLE_AT_A_TIME`]): of the 5/3 in 32 bits, of
/// components of 9 to 24 bits, signed and not, whole and cut short, where
/// samples fall past the range and are clamped, at two reductions; and of
/// the 5/3 in 16 bits beside them.
#[test]
fn planes_written_a_line_at_a_time_are_those_written_a_sample_at_a_time() {
    use super::A_SAMPLE_AT_A_TIME;
    use super::Path::{Rev16, Rev32};
    use crate::encode::{PlanarImage, PlaneRef};
    use crate::{EncodeParams, Encoder};

    let (w, h) = (80u32, 48u32);
    let mut decoder = Decoder::new();
    let mut paths = Vec::new();
    for (bits, signed) in [
        (8u8, false),
        (9, true),
        (10, false),
        (12, true),
        (16, false),
        (24, true),
    ] {
        let busy = busy_image(w, h, 2, u32::from(bits));
        let offset = if signed { 1 << (bits - 1) } else { 0 };
        let samples: Vec<Vec<i32>> = (0..2)
            .map(|c| {
                let at = busy.iter().skip(c).step_by(2);
                at.map(|&v| (i32::from(v) << (bits - 8)) - offset).collect()
            })
            .collect();
        let comps: Vec<PlaneRef<'_>> = samples
            .iter()
            .map(|s| PlaneRef::new(&**s, w, h, w as usize).precision(bits, signed))
            .collect();
        let params = EncodeParams::builder()
            .reversible(true)
            .colour_transform(Some(false))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode(&PlanarImage::new(w, h, &comps))
            .unwrap();
        for share in [1, 2, 3, 6] {
            let cut = &bytes[..bytes.len() * share / 6];
            let cs = Codestream::parse(cut, Mode::Lenient).unwrap();
            for reduce in [0, 1] {
                let req = DecodeRequest::new().reduce(reduce);
                A_SAMPLE_AT_A_TIME.with(|s| s.set(true));
                let alone = decoder.decode_planes(&cs, cut, &req);
                A_SAMPLE_AT_A_TIME.with(|s| s.set(false));
                let at_once = decoder.decode_planes(&cs, cut, &req);
                paths.push(decoder.paths[0]);
                assert!(
                    at_once == alone,
                    "{bits} bits, signed {signed}, {share}/6 of the bytes, reduce {reduce}"
                );
                if share == 6 && reduce == 0 {
                    let planes = at_once.unwrap();
                    for (plane, want) in planes.planes().iter().zip(&samples) {
                        assert_eq!(plane.as_i32(), Some(&**want), "{bits} bits, whole");
                    }
                }
            }
        }
    }
    assert!(
        paths.contains(&Rev32) && paths.contains(&Rev16),
        "{paths:?}"
    );
}

/// 16-bit pixels made from the lines ([`super::Decoder::run_wide`]) are
/// those made of the planes ([`super::PLANES_FIRST`]), by `decode` and by
/// `decode_into`: of components of 8 to 16 bits, signed and not, one, three
/// and four of them, through the reversible colour transform and not,
/// lossless and lossy, Part 1 and HT, in one tile and in several, whole and
/// cut short, at two reductions, of a region, rows flipped, and of the
/// components asked for alone.
#[test]
fn sixteen_bit_pixels_from_lines_are_those_of_planes() {
    use super::PLANES_FIRST;
    use crate::encode::{BlockStyle, PlanarImage, PlaneRef, Tiles};
    use crate::{EncodeParams, Encoder};

    let (w, h) = (72u32, 40u32);
    let mut decoder = Decoder::new();
    let mut decodes = 0;
    for (bits, signed, n, mct, lossless, ht, tiled) in [
        (12u8, false, 3usize, true, true, false, false),
        (10, false, 1, false, true, true, false),
        (16, false, 3, true, true, true, true),
        (16, true, 1, false, true, false, false),
        (9, true, 4, false, true, false, true),
        (12, false, 4, true, true, true, false),
        (15, false, 3, false, false, false, false),
        (12, true, 3, true, false, true, true),
        (8, false, 3, true, true, false, false),
    ] {
        let busy = busy_image(w, h, n as u8, u32::from(bits) * 7 + n as u32);
        let offset = if signed { 1 << (bits - 1) } else { 0 };
        let samples: Vec<Vec<i32>> = (0..n)
            .map(|c| {
                let at = busy.iter().skip(c).step_by(n);
                at.map(|&v| (i32::from(v) << (bits - 8)) - offset).collect()
            })
            .collect();
        let comps: Vec<PlaneRef<'_>> = samples
            .iter()
            .map(|s| PlaneRef::new(&**s, w, h, w as usize).precision(bits, signed))
            .collect();
        let mut params = EncodeParams::builder()
            .reversible(lossless)
            .colour_transform(Some(mct))
            .levels(3);
        if ht {
            params = params.block_style(BlockStyle::HT);
        }
        if tiled {
            params = params.tiles(Tiles::new(32, 24));
        }
        if !lossless {
            params = params.rate(2.0);
        }
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&PlanarImage::new(w, h, &comps))
            .unwrap();
        let format = (bits == 8).then(|| crate::decode::PixelFormat::from_channels(n, 16).unwrap());
        for share in [2, 5, 6] {
            let cut = &bytes[..bytes.len() * share / 6];
            let Ok(cs) = Codestream::parse(cut, Mode::Lenient) else {
                continue;
            };
            for reduce in [0, 1] {
                for (region, flip, first) in [(false, false, 0), (true, true, 0), (false, false, 1)]
                {
                    let mut req = DecodeRequest::new().reduce(reduce).flip_rows(flip);
                    if region {
                        req = req.region(5, 3, 41, 29);
                    }
                    if first > 0 {
                        req = req.components(1..2);
                    } else if let Some(f) = format {
                        req = req.format(f);
                    }
                    let case = format!(
                        "{bits} bits, signed {signed}, {n} components, colour {mct}, lossless \
                         {lossless}, HT {ht}, tiles {tiled}, {share}/6, reduce {reduce}, \
                         region {region}, flip {flip}, from {first}"
                    );
                    PLANES_FIRST.with(|s| s.set(true));
                    let planes = decoder.decode(&cs, cut, &req);
                    let shape = cs.decoded_shape(&req);
                    let mut into_planes = shape
                        .as_ref()
                        .map(|s| vec![0u16; (s.width * s.height) as usize * s.format.channels()]);
                    let into_planes_run = shape.as_ref().ok().map(|s| {
                        let stride = s.width as usize * s.format.channels();
                        let buf = into_planes.as_mut().unwrap();
                        let out = crate::decode::ImageMut::new_u16(buf, s.width, s.height, stride);
                        decoder.decode_into(&cs, cut, &req, out)
                    });
                    PLANES_FIRST.with(|s| s.set(false));
                    let lines = decoder.decode(&cs, cut, &req);
                    assert!(lines == planes, "{case}");
                    let mut into_lines = shape
                        .as_ref()
                        .map(|s| vec![0u16; (s.width * s.height) as usize * s.format.channels()]);
                    let into_lines_run = shape.as_ref().ok().map(|s| {
                        let stride = s.width as usize * s.format.channels();
                        let buf = into_lines.as_mut().unwrap();
                        let out = crate::decode::ImageMut::new_u16(buf, s.width, s.height, stride);
                        decoder.decode_into(&cs, cut, &req, out)
                    });
                    assert!(into_lines_run == into_planes_run, "{case}: into");
                    assert!(into_lines == into_planes, "{case}: into, pixels");
                    if let Ok(image) = &lines
                        && image.format().bits() == 16
                    {
                        decodes += 1;
                    }
                }
            }
        }
    }
    assert!(decodes > 100, "{decodes} decodes into 16-bit pixels");
}

/// The synthesis norms the estimate of a decode's quantisation error takes
/// are the transform's own: a coefficient of 1 in one band of a line,
/// synthesised through the levels above it in `f64`, comes to a line of
/// that norm, within its table's four or five digits, and past the table
/// within a hundredth.
#[test]
fn the_synthesis_norms_are_the_transforms() {
    use crate::transform::Coef;

    use super::{HIGH_NORMS, LOW_NORMS, synthesis_norm};

    let norm = |levels: usize, high: bool| {
        let mut half = vec![0.0f64; (1 << 16) >> levels];
        let mid = half.len() / 2;
        let mut line = Vec::new();
        let mut ext = Vec::new();
        for level in 0..levels {
            let (low, other) = if level == 0 && high {
                (vec![0.0; half.len()], {
                    let mut h = vec![0.0; half.len()];
                    h[mid] = 1.0;
                    h
                })
            } else {
                if level == 0 {
                    half[mid] = 1.0;
                }
                (half.clone(), vec![0.0; half.len()])
            };
            line.clear();
            for (l, h) in low.iter().zip(&other) {
                line.extend([*l, *h]);
            }
            f64::synthesize(&mut line, 0, &mut ext);
            half.clone_from(&line);
        }
        half.iter().map(|v| v * v).sum::<f64>().sqrt()
    };
    for levels in 1..=12 {
        for (high, table) in [(false, &LOW_NORMS), (true, &HIGH_NORMS)] {
            let (got, want) = (norm(levels, high), synthesis_norm(table, levels));
            let within = if levels <= 10 { 1e-4 } else { 1e-2 };
            assert!(
                (got / want - 1.0).abs() < within,
                "{levels} levels, high {high}: {got} against {want}"
            );
        }
    }
}

/// A region of interest's coefficients come back down by its shift (T.800
/// H.1) and are reconstructed as every other coefficient is, at the middle
/// of the interval their decoded bits leave (E.1.1.2, r = 1/2). So a whole
/// decode of an image coded with a region gives the samples of the same
/// image coded without one, in fixed and in floating point, from Part 1
/// and from HT code-blocks. The half bit of a coefficient decoded past the
/// shift once fell below it, and the region came out at the bottom of its
/// intervals, with about twice the error of the rest of the image.
#[test]
fn a_region_of_interest_is_reconstructed_as_the_rest() {
    use crate::{
        EncodeParams, Encoder, ImageRef,
        encode::{BlockStyle, Roi},
    };

    let (w, h) = (96u32, 80u32);
    let px: Vec<u8> = (0..w * h * 3)
        .map(|i| ((i * 37) ^ (i / 3 * 11) ^ (i / (3 * w) * 5)) as u8)
        .collect();
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for (name, style) in [("Part 1", BlockStyle::NONE), ("HT", BlockStyle::HT)] {
        let encode = |roi: Option<Roi>| {
            let mut b = EncodeParams::builder().block_style(style);
            if let Some(roi) = roi {
                b = b.roi(roi);
            }
            Encoder::new(b.build().unwrap()).encode(&image).unwrap()
        };
        let plain = encode(None);
        let region = encode(Some(Roi::new().rect(24, 16, 40, 32)));
        assert_ne!(plain, region, "{name}: no region was coded");
        for fixed in [true, false] {
            let req = DecodeRequest::new().fixed_point(fixed);
            let decode = |bytes: &[u8]| {
                let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
                Decoder::new().decode(&cs, bytes, &req).unwrap()
            };
            let (a, b) = (decode(&plain), decode(&region));
            let (a, b) = (a.as_u8().unwrap(), b.as_u8().unwrap());
            let differ = a.iter().zip(b).filter(|(a, b)| a != b).count();
            assert_eq!(differ, 0, "{name}, fixed point {fixed}: samples differ");
        }
    }
}

/// Packets read under some coding parameters are read again where a longer
/// prefix finds others for the tile, as it can where it resolves a damaged
/// segment's length otherwise: here the same tile-part under one
/// decomposition level rather than none.
#[test]
fn packets_kept_under_other_parameters_are_read_again() {
    let stream = |levels: u8| {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&[0, 1, 7, 1, 1]);
        segment(&mut b, 0xFF51, &siz);
        // One layer, irreversible, every subband's step derived from one.
        segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, levels, 4, 4, 0, 0]);
        segment(&mut b, 0xFF5C, &[0x41, 0x40, 0]);
        // A tile-part of one empty packet, where a longer prefix would hold
        // more.
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 100, 0, 1]);
        b.extend_from_slice(&[0xFF, 0x93, 0]);
        b
    };
    let (none, one) = (stream(0), stream(1));
    let old = Codestream::parse(&none, Mode::Lenient).unwrap();
    let new = Codestream::parse(&one, Mode::Lenient).unwrap();
    let mut packets = Packets::default();
    read_packets(&old, &none, &old, &mut packets).unwrap();
    read_packets(&new, &one, &old, &mut packets).unwrap();
    let kept = packets.tiles[0].as_deref().unwrap();
    assert_eq!(kept.tile.comps[0].levels, 1);
    assert_eq!(kept.tile.resolutions.len(), 2);
}

/// A pseudo-random generator for code-block bytes.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n)
            .map(|_| {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0 as u8
            })
            .collect()
    }
}

/// The coding parameters of a [`coded`] codestream.
struct Spec<'a> {
    precisions: &'a [u8],
    /// Whether the first three components are colour transformed.
    mct: bool,
    levels: u8,
    reversible: bool,
    /// The code-block style.
    style: u8,
    guard: u8,
    /// Every subband's exponent, and for the 9/7 its mantissa.
    exponent: u8,
    mantissa: u16,
    /// Region-of-interest shifts, as component and shift.
    roi: &'a [(u8, u8)],
}

/// A code-block's first inclusion in a packet header, in one codeword
/// segment: its zero bit-planes, passes and length.
fn block_header(w: &mut BitWriter, zero_planes: u32, passes: u32, len: u32) {
    w.bit(1);
    for _ in 0..zero_planes {
        w.bit(0);
    }
    w.bit(1);
    match passes {
        1 => w.bit(0),
        2 => w.bits(0b10, 2),
        3..=5 => w.bits(0b1100 | (passes - 3), 4),
        6..=36 => w.bits(0b1_1110_0000 | (passes - 6), 9),
        _ => w.bits(0xFF80 | (passes - 37), 16),
    }
    let base = 3 + passes.ilog2();
    let need = 32 - len.max(1).leading_zeros();
    for _ in base..need {
        w.bit(1);
    }
    w.bit(0);
    w.bits(len, base.max(need));
}

/// A codestream of one 64x64 tile, one layer, LRCP, 64x64 code-blocks, so
/// that every subband is one code-block: `blocks(c, r, b)` gives component
/// `c`'s code-block in subband `b` of resolution `r` as its zero bit-planes,
/// passes and bytes.
fn coded(
    s: &Spec<'_>,
    mut blocks: impl FnMut(usize, usize, usize) -> (u32, u32, Vec<u8>),
) -> Vec<u8> {
    let n = s.precisions.len();
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [64u32, 64, 0, 0, 64, 64, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&(n as u16).to_be_bytes());
    for &p in s.precisions {
        siz.extend_from_slice(&[p - 1, 1, 1]);
    }
    segment(&mut b, 0xFF51, &siz);
    let (mct, reversible) = (u8::from(s.mct), u8::from(s.reversible));
    let cod = [0, 0, 0, 1, mct, s.levels, 4, 4, s.style, reversible];
    segment(&mut b, 0xFF52, &cod);
    let bands = 3 * usize::from(s.levels) + 1;
    let mut qcd = Vec::new();
    if s.reversible {
        qcd.push(s.guard << 5);
        qcd.extend(std::iter::repeat_n(s.exponent << 3, bands));
    } else {
        qcd.push(s.guard << 5 | 2);
        let step = u16::from(s.exponent) << 11 | s.mantissa;
        for _ in 0..bands {
            qcd.extend_from_slice(&step.to_be_bytes());
        }
    }
    segment(&mut b, 0xFF5C, &qcd);
    for &(c, shift) in s.roi {
        segment(&mut b, 0xFF5E, &[c, 0, shift]);
    }
    let mut packets = Vec::new();
    for r in 0..=usize::from(s.levels) {
        for c in 0..n {
            let mut w = BitWriter::new();
            w.bit(1);
            let mut bodies = Vec::new();
            for band in 0..if r == 0 { 1 } else { 3 } {
                let (zero_planes, passes, bytes) = blocks(c, r, band);
                block_header(&mut w, zero_planes, passes, bytes.len() as u32);
                bodies.extend_from_slice(&bytes);
            }
            packets.extend_from_slice(&w.finish());
            packets.extend_from_slice(&bodies);
        }
    }
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((12 + 2 + packets.len()) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&packets);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// The 5/3 of a tile decoded whole takes hostile code-blocks without
/// overflowing: in `i64`, wrapping, where a region-of-interest shift takes
/// the component past 30 bit-planes; in `i32` for a shallow component
/// beside such a one, of the 26 bit-planes the 32-bit 5/3 takes at three
/// levels ([`super::rev32_planes`]); and in the colour transform over
/// such components.
#[test]
fn hostile_code_blocks_in_a_tile_decoded_whole_wrap() {
    for seed in 1..=3 {
        let spec = Spec {
            precisions: &[8],
            mct: false,
            levels: 3,
            reversible: true,
            style: 0,
            guard: 7,
            exponent: 31,
            mantissa: 0,
            roi: &[(0, 100)],
        };
        let mut rng = Rng::new(seed);
        let data = coded(&spec, |_, _, _| (75, 164, rng.bytes(1500)));
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let planes = Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new());
        assert!(planes.is_ok(), "{:?}", planes.err());
        let spec = Spec {
            precisions: &[8, 8],
            exponent: 20,
            roi: &[(1, 100)],
            ..spec
        };
        let data = coded(&spec, |c, _, _| {
            if c == 0 {
                (0, 76, rng.bytes(1500))
            } else {
                (100, 1, rng.bytes(4))
            }
        });
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let planes = Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new());
        assert!(planes.is_ok(), "{:?}", planes.err());
        let spec = Spec {
            precisions: &[8, 8, 8],
            mct: true,
            exponent: 31,
            roi: &[(0, 100), (1, 100), (2, 100)],
            ..spec
        };
        let data = coded(&spec, |_, _, _| (75, 164, rng.bytes(1500)));
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let image = Decoder::new().decode(&cs, &data, &DecodeRequest::new());
        assert!(image.is_ok(), "{:?}", image.err());
    }
}

/// The 32-bit 5/3 takes components of as many bit-planes as cannot take
/// its synthesis, or the colour transform after it, past 32 bits: 29 with
/// no level, 27 at one, 26 at two or three, 25 at four to eight, 24 at
/// nine to sixteen and 23 from there to the 32 a codestream may have.
#[test]
fn the_32_bit_53_takes_as_many_bit_planes_as_cannot_pass_32_bits() {
    use super::{REV32_PLANES, rev_reach, rev32_planes};

    let want = |levels: u8| match levels {
        0 => 29,
        1 => 27,
        2..=3 => 26,
        4..=8 => 25,
        9..=16 => 24,
        _ => 23,
    };
    for levels in 0..=40u8 {
        assert_eq!(
            rev32_planes(levels),
            want(levels.min(32)),
            "{levels} levels"
        );
    }
    for (levels, &planes) in REV32_PLANES.iter().enumerate() {
        let (planes, levels) = (u32::from(planes), levels as u32);
        let fits = |planes| i32::try_from(rev_reach(planes, levels)).is_ok();
        assert!(fits(planes) && !fits(planes + 1), "{levels} levels");
    }
}

/// [`super::rev_reach`] holds what the 5/3 makes of the coefficients that
/// take a sample furthest: every coefficient at the most `planes`
/// bit-planes hold, `2^planes - 1`, with the sign the sample answers it
/// with, found one coefficient at a time. Over a 32 by 32 image through one
/// to four levels, at a sample of each parity across and down; and twice
/// that, the most red or blue can be of three such components, the colour
/// transform having its greatest reach from luma and one chroma at their
/// most and the other at its least.
#[test]
fn the_53s_reach_holds_the_coefficients_that_take_a_sample_furthest() {
    use super::rev_reach;
    use crate::transform::{BandBuf, synthesize_level};

    const N: usize = 32;
    const PLANES: u32 = 20;
    // The image from coefficients laid out by level, each level's low-pass
    // band at the top left of the one above it.
    let synthesise = |coefficients: &[i64], levels: usize| {
        let mut size = N >> levels;
        let mut low: Vec<i64> = (0..size * size)
            .map(|i| coefficients[i / size * N + i % size])
            .collect();
        let (mut out, mut line, mut ext) = (Vec::new(), Vec::new(), Vec::new());
        while size < N {
            let band = |x0: usize, y0: usize| -> Vec<i64> {
                (0..size * size)
                    .map(|i| coefficients[(y0 + i / size) * N + x0 + i % size])
                    .collect()
            };
            let (hl, lh, hh) = (band(size, 0), band(0, size), band(size, size));
            let view = |data| BandBuf {
                x0: 0,
                y0: 0,
                width: size as u32,
                height: size as u32,
                data,
            };
            let to = 2 * size as u32;
            synthesize_level(
                &view(&low),
                &view(&hl),
                &view(&lh),
                &view(&hh),
                (0, 0, to, to),
                &mut out,
                &mut line,
                &mut ext,
            );
            std::mem::swap(&mut low, &mut out);
            size *= 2;
        }
        low
    };
    let most = (1i64 << PLANES) - 1;
    let middle = N / 2 * N + N / 2;
    for levels in 1..=4 {
        // Each coefficient's image, alone and large.
        let answers: Vec<Vec<i64>> = (0..N * N)
            .map(|i| {
                let mut one = vec![0; N * N];
                one[i] = 1 << 24;
                synthesise(&one, levels)
            })
            .collect();
        let mut furthest = 0;
        for at in [middle, middle + 1, middle + N, middle + N + 1] {
            let coefficients: Vec<i64> = answers.iter().map(|a| a[at].signum() * most).collect();
            furthest = furthest.max(synthesise(&coefficients, levels)[at].unsigned_abs());
        }
        // Four times the most at one level, 6.7 times at four: under half
        // the reach, which also counts the colour transform two and a
        // half times its samples.
        assert!(
            furthest > 3 * most.unsigned_abs(),
            "{levels} levels: {furthest}"
        );
        let reach = rev_reach(PLANES, levels as u32);
        assert!(
            2 * furthest <= reach,
            "{levels} levels: {furthest} against {reach}"
        );
    }
}

/// Predictable termination changes nothing for a decoder, so identical
/// code-block bytes decode the same with that style flag as without it,
/// as floating-point planes and as pixels, though the flag once sent each
/// block to the other Tier-1 decoder.
#[test]
fn predictable_termination_decodes_as_no_style() {
    let coded_as = |style: u8, seed: u64| {
        let spec = Spec {
            precisions: &[8],
            mct: false,
            levels: 2,
            reversible: false,
            style,
            guard: 2,
            exponent: 13,
            mantissa: 0x5A5,
            roi: &[],
        };
        let mut rng = Rng::new(seed);
        coded(&spec, |_, _, _| (1, 25, rng.bytes(700)))
    };
    let mut decoder = Decoder::new();
    for seed in 1..=40 {
        let (plain, erterm) = (coded_as(0, seed), coded_as(0x10, seed));
        let a = Codestream::parse(&plain, Mode::Lenient).unwrap();
        let b = Codestream::parse(&erterm, Mode::Lenient).unwrap();
        for req in [
            DecodeRequest::new(),
            DecodeRequest::new().float_planes(true),
        ] {
            let x = decoder.decode_planes(&a, &plain, &req).unwrap();
            let y = decoder.decode_planes(&b, &erterm, &req).unwrap();
            let bits = |p: &crate::decode::Planes| match p.planes()[0].samples() {
                Samples::F32(v) => v.iter().map(|s| i64::from(s.to_bits())).collect(),
                Samples::I32(v) => v.iter().map(|&s| i64::from(s)).collect::<Vec<_>>(),
                other => panic!("{other:?}"),
            };
            assert!(bits(&x) == bits(&y), "seed {seed}, {req:?}");
        }
        let x = decoder.decode(&a, &plain, &DecodeRequest::new()).unwrap();
        let y = decoder.decode(&b, &erterm, &DecodeRequest::new()).unwrap();
        assert!(x.as_u8() == y.as_u8(), "seed {seed}");
    }
}

/// A decoder's debug form names it and its instruction set, not the
/// working memory it keeps.
#[test]
fn a_warm_decoder_debugs_briefly() {
    let data = empty_tile(256, None);
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
    let text = format!("{decoder:?}");
    assert!(text.starts_with("Decoder"), "{text}");
    assert!(text.len() < 100, "{} bytes", text.len());
}

/// A code-block none of whose passes lie in the layers a decode takes is
/// not decoded, in a tile decoded whole as in one decoded line by line:
/// here one of more bit-planes than Tier-1 decodes, in packets an extended
/// codestream kept for every layer.
#[test]
fn a_block_with_no_pass_in_the_layers_taken_is_not_decoded() {
    let spec = Spec {
        precisions: &[8],
        mct: false,
        levels: 1,
        reversible: true,
        style: 0,
        guard: 7,
        exponent: 31,
        mantissa: 0,
        roi: &[(0, 100)],
    };
    // 37 bit-planes, 100 more for the shift, 74 of them zero: 63.
    let mut rng = Rng::new(5);
    let data = coded(&spec, |_, _, _| (74, 4, rng.bytes(20)));
    let mut cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let r = decoder.decode_planes(&cs, &data, &DecodeRequest::new());
    assert!(r.is_ok(), "{:?}", r.err());
    cs.extend(&data).unwrap();
    let planes = decoder
        .decode_planes(&cs, &data, &DecodeRequest::new().layers(0))
        .unwrap();
    assert_eq!(
        planes.planes()[0].samples(),
        &Samples::I32(vec![128; 64 * 64])
    );
}

/// An extended codestream decoded to fewer layers than it holds gives
/// what a parse of the same data does, over threads too, its tiles spread
/// however little they hold and split into two bands: the code-blocks
/// whose passes all lie in later layers decode to nothing on the threads
/// that decode ahead as on the caller's, and into the strips that hold
/// HT code-blocks' samples, and the 9/7 wavelet runs in the arithmetic
/// the layers taken call for. Of the Part 1 coding, the first layer's
/// data keeps fixed point and every layer's goes to floating point, so a
/// judgement of the later layers too would show.
#[test]
fn an_extended_codestream_decodes_fewer_layers_over_threads_as_a_parse() {
    use crate::encode::{BlockStyle, HtSets, Layer, Tiles};
    use crate::{EncodeParams, Encoder, ImageRef};

    let small = SmallBands::new();
    let (w, h) = (130u32, 70u32);
    let px = busy_image(w, h, 3, 7);
    let image = ImageRef::new(&px, w, h, 3 * w as usize, 3);
    let executors: Vec<_> = executors().into_iter().chain(grouped()).collect();
    let mut decoder = Decoder::new();
    for (style, sets) in [
        (BlockStyle::NONE, HtSets::Single),
        (BlockStyle::HT, HtSets::Single),
        (BlockStyle::HT, HtSets::Multiple),
    ] {
        let params = EncodeParams::builder()
            .levels(3)
            .code_blocks(16, 16)
            .tiles(Tiles::new(64, 64))
            .layers(&[Layer::Psnr(28.0), Layer::Psnr(38.0), Layer::All])
            .block_style(style)
            .ht_sets(sets)
            .build()
            .unwrap();
        let data = Encoder::new(params).encode(&image).unwrap();
        let fresh = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut extended = Codestream::parse(&data[..data.len() / 2], Mode::Lenient).unwrap();
        extended.extend(&data).unwrap();
        if style == BlockStyle::NONE {
            let mut float = |req: DecodeRequest<'_>| {
                let fixed = decoder.decode(&fresh, &data, &req).unwrap();
                let float = decoder.decode(&fresh, &data, &req.fixed_point(false));
                fixed == float.unwrap()
            };
            assert!(float(DecodeRequest::new()), "all layers");
            assert!(!float(DecodeRequest::new().layers(1)), "layer 1");
        }
        for req in [
            DecodeRequest::new().layers(1),
            DecodeRequest::new().layers(2),
            DecodeRequest::new().layers(1).reduce(1),
        ] {
            let pixels = decoder.decode(&fresh, &data, &req).unwrap();
            let planes = decoder.decode_planes(&fresh, &data, &req).unwrap();
            for (e, executor) in executors.iter().enumerate() {
                let threaded = req.clone().parallel_in(executor.as_ref());
                let at = format!("{style:?} {sets:?}, executor {e}, {req:?}");
                let again = decoder.decode(&extended, &data, &threaded).unwrap();
                assert!(again == pixels, "{at}: pixels");
                let again = decoder.decode_planes(&extended, &data, &threaded);
                assert!(again.unwrap() == planes, "{at}: planes");
            }
        }
    }
    assert!(small.split() > 0, "no tile was decoded in two bands");
}

/// Noise over a gradient, `channels` per pixel: every subband busy.
fn busy_image(width: u32, height: u32, channels: u8, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut out = Vec::with_capacity((width * height) as usize * usize::from(channels));
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let ramp = (x * 3 + y * 5 + c * 40) % 256;
                out.push(((ramp + (state >> 26)) % 256) as u8);
            }
        }
    }
    out
}

/// Rows `y..y + h` and columns `x..x + w` of interleaved pixels `width`
/// wide.
fn crop(px: &[u8], width: u32, channels: usize, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<u8> {
    let mut out = Vec::new();
    for row in y..y + h {
        let start = (row * width + x) as usize * channels;
        out.extend_from_slice(&px[start..start + w as usize * channels]);
    }
    out
}

/// A decode of every channel packs each line into the pixels from where
/// the wavelet holds it, through the colour transform on its way. For a
/// channel decoded alone, the transform runs in place on lines copied out
/// of the wavelet. Each gives the other's samples: for both wavelets and
/// the 9/7 in fixed point, with a fourth channel and without, at full size
/// and reduced.
#[test]
fn a_channel_decoded_alone_is_the_channel_of_the_whole() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let mut decoder = Decoder::new();
    for (width, height, channels) in [(200u32, 137u32, 3u8), (83, 41, 4)] {
        let px = busy_image(width, height, channels, width ^ height);
        let n = usize::from(channels);
        let image = ImageRef::new(&px, width, height, width as usize * n, channels);
        for (reversible, fixed) in [(false, false), (false, true), (true, false)] {
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            for reduce in 0..=cs.max_reduce().min(2) {
                let whole = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                let full = decoder.decode(&cs, &bytes, &whole).unwrap();
                let full = full.as_u8().unwrap();
                for c in 0..u16::from(channels) {
                    let alone = whole.clone().components(c..=c);
                    let part = decoder.decode(&cs, &bytes, &alone).unwrap();
                    let want: Vec<u8> = full
                        .iter()
                        .skip(usize::from(c))
                        .step_by(n)
                        .copied()
                        .collect();
                    assert!(
                        part.as_u8() == Some(&*want),
                        "{width}x{height}x{channels}, reversible {reversible}, fixed {fixed}, \
                         reduce {reduce}: channel {c} differs"
                    );
                }
            }
        }
    }
}

/// A region decodes to the pixels and samples a whole decode gives there,
/// exactly, for both wavelets and every sample type the transform runs
/// in, at every reduction, for regions at the corners, astride code-block
/// edges, of one pixel and reaching past the image.
#[test]
fn regions_decode_as_the_whole_image_cropped() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let mut decoder = Decoder::new();
    let mut compared = 0;
    for (width, height, channels) in [(200, 137, 3), (64, 64, 4), (130, 70, 1), (5, 3, 3)] {
        let px = busy_image(width, height, channels, width ^ height);
        let image = ImageRef::new(
            &px,
            width,
            height,
            width as usize * usize::from(channels),
            channels,
        );
        for (reversible, fixed) in [(false, false), (false, true), (true, false)] {
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            for reduce in 0..=cs.max_reduce() {
                let whole = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                let full = decoder.decode(&cs, &bytes, &whole).unwrap();
                let full_planes = decoder.decode_planes(&cs, &bytes, &whole).unwrap();
                let (w, h) = (full.width(), full.height());
                let n = usize::from(channels);
                let regions = [
                    (0, 0, w, h),
                    (0, 0, 1, 1),
                    (w - 1, h - 1, 1, 1),
                    (w / 3, h / 4, w / 3 + 1, h / 2 + 1),
                    (w / 2, h / 2, w, h),
                    (61.min(w - 1), 0, 7, h),
                    (0, 62.min(h - 1), w, 5),
                ];
                for (x, y, rw, rh) in regions {
                    let req = whole.clone().region(x, y, rw, rh);
                    let (rw, rh) = (rw.min(w - x), rh.min(h - y));
                    let part = decoder.decode(&cs, &bytes, &req).unwrap();
                    let at = format!(
                        "{width}x{height}x{channels} rev {reversible} fixed {fixed} reduce {reduce} region {x},{y} {rw}x{rh}"
                    );
                    assert_eq!((part.width(), part.height()), (rw, rh), "{at}");
                    let want = crop(full.as_u8().unwrap(), w, n, (x, y, rw, rh));
                    assert!(part.as_u8().unwrap() == want, "{at}: pixels differ");
                    let planes = decoder.decode_planes(&cs, &bytes, &req).unwrap();
                    for (p, f) in planes.planes().iter().zip(full_planes.planes()) {
                        let (Some(got), Some(all)) = (p.as_i32(), f.as_i32()) else {
                            panic!("{at}: integer planes");
                        };
                        let bytes: Vec<u8> = all.iter().map(|&v| v as u8).collect();
                        let want = crop(&bytes, w, 1, (x, y, rw, rh));
                        let got: Vec<u8> = got.iter().map(|&v| v as u8).collect();
                        assert!(got == want, "{at}: planes differ");
                        assert_eq!(p.origin(), (f.origin().0 + x, f.origin().1 + y), "{at}");
                    }
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 300, "{compared} regions compared");
}

/// The rows of `px`, `row` samples each, last first.
fn last_first<T: Copy>(px: &[T], row: usize) -> Vec<T> {
    px.chunks(row).rev().flatten().copied().collect()
}

/// Flipping rows must reverse the output of an otherwise identical
/// decode. Covers direct 8-bit output with both wavelets, interleaved
/// 16-bit planes, and an image missing a tile-part. Checks whole images,
/// reduced resolution and regions.
#[test]
fn flipped_rows_are_the_rows_last_first() {
    use crate::{EncodeParams, Encoder, ImageRef, encode::Tiles};

    let (width, height) = (70, 45);
    let px = busy_image(width, height, 3, 11);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let tiled = EncodeParams::builder()
        .tiles(Tiles::new(32, 32))
        .build()
        .unwrap();
    let mut decoder = Decoder::new();
    let mut compared = 0;
    for (name, params, missing) in [
        ("irreversible", EncodeParams::new(), false),
        (
            "reversible",
            EncodeParams::builder().reversible(true).build().unwrap(),
            false,
        ),
        ("tiled", tiled.clone(), false),
        ("missing", tiled, true),
    ] {
        let mut bytes = Encoder::new(params).encode(&image).unwrap();
        if missing {
            // Cut before the last tile's only tile-part: at its SOT, which
            // coded data never holds.
            let sot = bytes.windows(2).rposition(|m| m == [0xFF, 0x90]).unwrap();
            bytes.truncate(sot);
        }
        let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
        for req in [
            DecodeRequest::new(),
            DecodeRequest::new().reduce(1),
            DecodeRequest::new().region(5, 7, 40, 30),
            DecodeRequest::new().format(PixelFormat::Rgb16),
            DecodeRequest::new()
                .format(PixelFormat::Rgb16)
                .region(40, 3, 30, 42),
        ] {
            let at = format!("{name} {req:?}");
            let plain = decoder.decode(&cs, &bytes, &req).unwrap();
            if req.region.is_none() {
                // A decode that discards a level reads no packet of the
                // highest resolution, which comes after the others'.
                let complete = !missing && req.reduce == 0;
                assert_eq!(plain.reach().is_complete(), complete, "{at}");
            }
            let flipped = decoder
                .decode(&cs, &bytes, &req.clone().flip_rows(true))
                .unwrap();
            assert_eq!(
                (flipped.width(), flipped.height(), flipped.format()),
                (plain.width(), plain.height(), plain.format()),
                "{at}"
            );
            let row = plain.width() as usize * 3;
            match (plain.as_u8(), plain.as_u16()) {
                (Some(p), _) => assert!(flipped.as_u8() == Some(&last_first(p, row)), "{at}"),
                (_, Some(p)) => assert!(flipped.as_u16() == Some(&last_first(p, row)), "{at}"),
                _ => unreachable!("{at}: a decode gives 8 or 16 bits"),
            }
            compared += 1;
        }
    }
    assert_eq!(compared, 20);
}

/// A tile decoded whole writes its rows flipped as a decode in lines does:
/// here a 1x2 image of 1x1 tiles, each holding one sample under a
/// region-of-interest shift of 30, 38 bit-planes in all, and the same
/// image with its second tile missing.
#[test]
fn a_tile_decoded_whole_flips_its_rows() {
    let tile = |sample| roi_sample(sample, 30, true, true);
    let sot = |b: &[u8]| b.windows(2).position(|m| m == [0xFF, 0x90]).unwrap();
    let (top, bottom) = (tile(200), tile(60));
    let mut b = top[..top.len() - 2].to_vec();
    // SIZ's height, after SOC, the marker, its length, Rsiz and the width.
    b[12..16].copy_from_slice(&2u32.to_be_bytes());
    let missing = [&*b, &[0xFF, 0xD9]].concat();
    let mut part = bottom[sot(&bottom)..bottom.len() - 2].to_vec();
    // Isot, after the marker and its length.
    part[4..6].copy_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&part);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let mut decoder = Decoder::new();
    for (bytes, want) in [(b, [200, 60]), (missing, [200, 128])] {
        let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
        let cp = &cs.main_params.comps[0];
        assert_eq!(
            super::path_of(cp, 8, false, &DecodeRequest::new(), false),
            super::Path::Deep
        );
        let plain = decoder.decode(&cs, &bytes, &DecodeRequest::new()).unwrap();
        assert_eq!(plain.as_u8(), Some(&want[..]));
        let req = DecodeRequest::new().flip_rows(true);
        let flipped = decoder.decode(&cs, &bytes, &req).unwrap();
        assert_eq!(flipped.as_u8(), Some(&*last_first(&want, 1)));
    }
}

/// A region's decode runs Tier-1 only on the code-blocks its pixels need:
/// a corner of a 512x512 image takes few of them, and the whole image as
/// many as a decode with no region.
#[test]
fn a_region_decodes_only_the_code_blocks_it_needs() {
    use crate::pipeline::BLOCKS_DECODED;
    use crate::{EncodeParams, Encoder, ImageRef};

    let px = busy_image(512, 512, 3, 7);
    let image = ImageRef::new(&px, 512, 512, 512 * 3, 3);
    let params = EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let mut blocks = |req: &DecodeRequest<'_>| {
        BLOCKS_DECODED.with(|n| n.set(0));
        decoder.decode(&cs, &bytes, req).unwrap();
        BLOCKS_DECODED.with(std::cell::Cell::get)
    };
    let whole = blocks(&DecodeRequest::new());
    assert_eq!(blocks(&DecodeRequest::new().region(0, 0, 512, 512)), whole);
    // Each subband's first block, or two at the finest where the window's
    // margin crosses into the next: 16 or 19 per component.
    assert_eq!(whole, 3 * 70);
    let corner = blocks(&DecodeRequest::new().region(0, 0, 32, 32));
    assert!(corner <= 3 * 19, "{corner} of {whole}");
    let middle = blocks(&DecodeRequest::new().region(300, 300, 12, 12));
    assert!(middle <= 3 * 19, "{middle} of {whole}");
    // One row of code-blocks at each level: 28 per component.
    let row = blocks(&DecodeRequest::new().region(0, 300, 512, 1));
    assert!(row <= 3 * 28, "{row} of {whole}");
}

/// Tiles a region misses are not read: here a 2x1 image of 1x1 tiles whose
/// second tile has no tile-part, so that a decode of the whole image
/// reaches no layer, and one of the first tile's pixel reaches them all.
#[test]
fn tiles_a_region_misses_are_not_read() {
    let mut b = one_sample(8, false, 200, true);
    // SIZ's width, after SOC, the marker, its length and Rsiz.
    b[8..12].copy_from_slice(&2u32.to_be_bytes());
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    let whole = decoder
        .decode_planes(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(whole.planes()[0].samples(), &Samples::I32(vec![200, 128]));
    assert!(!whole.reach().is_complete());
    let first = decoder
        .decode_planes(&cs, &b, &DecodeRequest::new().region(0, 0, 1, 1))
        .unwrap();
    assert_eq!(first.planes()[0].samples(), &Samples::I32(vec![200]));
    assert!(first.reach().is_complete());
    let second = decoder
        .decode_planes(&cs, &b, &DecodeRequest::new().region(1, 0, 1, 1))
        .unwrap();
    assert_eq!(second.planes()[0].samples(), &Samples::I32(vec![128]));
    assert!(!second.reach().is_complete());
}

/// An empty region, one outside the image, and one holding no sample of a
/// subsampled component are refused, by the decode and by
/// `decoded_shape` alike.
#[test]
fn regions_with_no_samples_are_refused() {
    let bytes = header_only(0, 0, 8, 8, 8, 8, 1);
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    for req in [
        DecodeRequest::new().region(0, 0, 0, 4),
        DecodeRequest::new().region(8, 0, 1, 1),
        DecodeRequest::new().region(0, 4, 1, 1).reduce(1),
    ] {
        assert!(matches!(
            decoder.decode(&cs, &bytes, &req),
            Err(Error::InvalidRequest(_))
        ));
        cs.decoded_shape(&req).unwrap_err();
    }
    // A region reaching past the image is clipped to it.
    let req = DecodeRequest::new().region(3, 3, 100, 100).reduce(1);
    let image = decoder.decode(&cs, &bytes, &req).unwrap();
    assert_eq!((image.width(), image.height()), (1, 1));
    assert_eq!(cs.decoded_shape(&req).unwrap().height, 1);

    // Two components, the second subsampled two by two: the first's
    // sample (1, 1) lies between the second's, and (0, 0) on one.
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 2, 7, 1, 1, 7, 2, 2]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 9 << 3, 9 << 3, 9 << 3]);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let between = DecodeRequest::new().region(1, 1, 1, 1);
    assert!(matches!(
        decoder.decode_planes(&cs, &b, &between),
        Err(Error::InvalidRequest(_))
    ));
    let on = DecodeRequest::new().region(0, 0, 2, 2);
    let planes = decoder.decode_planes(&cs, &b, &on).unwrap();
    let sizes: Vec<_> = planes
        .planes()
        .iter()
        .map(|p| (p.width(), p.height()))
        .collect();
    assert_eq!(sizes, [(2, 2), (1, 1)]);
}

/// A component may hold no sample of the image: here the second,
/// subsampled 32 across, over the columns from 20 to 32, which round up
/// to the same column of its own. A decode of the whole image gives it as
/// an empty plane, at full and reduced resolution, and `decoded_shape`
/// says what a decode into pixels gives. A region must still hold a
/// sample of every component asked for, and upsampling, which takes each
/// pixel's sample from its component's, has none to take.
#[test]
fn a_whole_image_decode_takes_a_component_with_no_sample() {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [32u32, 32, 20, 0, 32, 32, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 2, 7, 1, 1, 7, 32, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 9 << 3, 9 << 3, 9 << 3]);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    for reduce in [0, 1] {
        let req = DecodeRequest::new().reduce(reduce);
        let planes = decoder.decode_planes(&cs, &b, &req).unwrap();
        let sizes: Vec<_> = planes
            .planes()
            .iter()
            .map(|p| (p.width(), p.height()))
            .collect();
        assert_eq!(sizes, [(12 >> reduce, 32 >> reduce), (0, 32 >> reduce)]);
        let alone = req.components(1..2);
        let planes = decoder.decode_planes(&cs, &b, &alone).unwrap();
        assert_eq!(planes.planes()[0].width(), 0);
    }
    let first = DecodeRequest::new().components(0..1);
    let image = decoder.decode(&cs, &b, &first).unwrap();
    assert_eq!((image.width(), image.height()), (12, 32));
    for req in [
        DecodeRequest::new(),
        DecodeRequest::new().components(1..2),
        DecodeRequest::new().reduce(1),
    ] {
        let pixels = decoder.decode(&cs, &b, &req);
        match (cs.decoded_shape(&req), &pixels) {
            (Ok(shape), Ok(image)) => {
                assert_eq!((shape.width, shape.height), (image.width(), image.height()));
            }
            (Err(_), Err(e)) => assert!(!matches!(e, Error::OutOfMemory), "{e}"),
            (shape, _) => panic!("shape {shape:?}, pixels {:?}", pixels.err()),
        }
    }
    for req in [
        DecodeRequest::new().region(0, 0, 4, 4),
        DecodeRequest::new().upsample(true),
        DecodeRequest::new().components(1..2).upsample(true),
    ] {
        assert!(matches!(
            decoder.decode_planes(&cs, &b, &req),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            decoder.decode(&cs, &b, &req),
            Err(Error::InvalidRequest(_))
        ));
        cs.decoded_shape(&req).unwrap_err();
    }
}

/// Runs every job on the caller's thread in turn, in the order given or
/// backwards: the transform's job before the workers' or after them.
struct InTurn {
    reverse: bool,
}

impl crate::decode::Executor for InTurn {
    fn threads(&self) -> usize {
        3
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if self.reverse {
            (0..count).rev().for_each(job);
        } else {
            (0..count).for_each(job);
        }
    }
}

/// The executors decodes spread over threads are tried on.
fn executors() -> Vec<Box<dyn crate::decode::Executor>> {
    #[cfg_attr(
        not(feature = "parallel"),
        expect(unused_mut, reason = "only the `parallel` feature adds an executor")
    )]
    let mut all: Vec<Box<dyn crate::decode::Executor>> = vec![
        Box::new(crate::decode::ScopedThreads::new(2)),
        Box::new(crate::decode::ScopedThreads::new(3)),
        Box::new(crate::decode::ScopedThreads::new(8)),
        Box::new(InTurn { reverse: false }),
        Box::new(InTurn { reverse: true }),
    ];
    #[cfg(feature = "parallel")]
    all.push(Box::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap(),
    ));
    all
}

/// A decode spread over threads gives what one on a single thread gives:
/// pixels, planes, warnings and reach, for both wavelets and every sample
/// type the transform runs in, at every reduction, whole and in regions,
/// on each executor however its jobs run.
///
/// Each request goes to two executors, and each reduction's requests
/// start one executor further on than the last's: so every executor
/// decodes every kind of request, of images and codings that differ.
/// Every executor for every request took nearly four minutes in a debug
/// build on a runner of two cores.
#[test]
fn threaded_decodes_match_one_thread() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let _spread = SpreadEvery::new();
    let executors = executors();
    let mut decoder = Decoder::new();
    // The decodes each executor has made of each kind of request, and the
    // reductions so far.
    let mut made = vec![[0u32; 3]; executors.len()];
    let mut turn = 0;
    for (width, height, channels) in [
        (200, 137, 3),
        (64, 64, 4),
        (130, 70, 1),
        (600, 300, 3),
        (512, 512, 3),
    ] {
        let px = busy_image(width, height, channels, width ^ height);
        let stride = width as usize * usize::from(channels);
        let image = ImageRef::new(&px, width, height, stride, channels);
        for (reversible, fixed) in [(false, false), (false, true), (true, false)] {
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            for reduce in 0..=cs.max_reduce() {
                let whole = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                let shape = cs.decoded_shape(&whole).unwrap();
                let (w, h) = (shape.width, shape.height);
                let requests = [
                    whole.clone(),
                    whole.clone().region(w / 3, h / 4, w / 2 + 1, h / 3 + 1),
                    whole.clone().region(0, h / 2, w, 1),
                ];
                for (kind, req) in requests.into_iter().enumerate() {
                    let pixels = decoder.decode(&cs, &bytes, &req);
                    let planes = decoder.decode_planes(&cs, &bytes, &req);
                    for e in [turn + kind, turn + kind + 1].map(|e| e % executors.len()) {
                        let threaded = req.clone().parallel_in(executors[e].as_ref());
                        let at = format!(
                            "{width}x{height}x{channels} rev {reversible} fixed {fixed} reduce {reduce} {req:?}"
                        );
                        assert!(
                            decoder.decode(&cs, &bytes, &threaded) == pixels,
                            "{at}: pixels"
                        );
                        assert!(
                            decoder.decode_planes(&cs, &bytes, &threaded) == planes,
                            "{at}: planes"
                        );
                        made[e][kind] += 1;
                    }
                }
                turn += 1;
            }
        }
    }
    for (e, made) in made.iter().enumerate() {
        assert!(made.iter().all(|&n| n > 0), "executor {e}: {made:?}");
    }
}

/// Runs jobs in turn, keeping the most it was asked to run at once.
struct Counting {
    most: std::sync::atomic::AtomicUsize,
}

impl crate::decode::Executor for Counting {
    fn threads(&self) -> usize {
        8
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.most
            .fetch_max(count, std::sync::atomic::Ordering::Relaxed);
        (0..count).for_each(job);
    }
}

/// A tile starts no more threads than its code-blocks repay: none past the
/// caller's for tiles of a few small blocks, which would otherwise start
/// them for every tile, and every one it may for a large tile. The small
/// tiles are too few, for the threads, to be decoded at once.
#[test]
fn tiles_start_the_threads_their_blocks_repay() {
    use crate::{
        EncodeParams, Encoder,
        encode::{PlanarImage, PlaneRef, Tiles},
    };

    for (width, side, tiles, threaded) in [(24u32, 8u32, 8, false), (512, 512, 512, true)] {
        let px = busy_image(width, side, 1, 7);
        let comps = [PlaneRef::new(&*px, width, side, width as usize)];
        let params = EncodeParams::builder()
            .reversible(true)
            .tiles(Tiles::new(tiles, tiles))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode(&PlanarImage::new(width, side, &comps))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let counting = Counting {
            most: std::sync::atomic::AtomicUsize::new(0),
        };
        let req = DecodeRequest::new();
        let alone = Decoder::new().decode(&cs, &bytes, &req);
        let spread = Decoder::new().decode(&cs, &bytes, &req.clone().parallel_in(&counting));
        assert!(spread == alone, "{tiles}x{tiles} tiles");
        let most = counting.most.into_inner();
        assert_eq!(most > 1, threaded, "{tiles}x{tiles} tiles ran {most} jobs");
    }
}

/// A tile whose code-blocks code too few bytes to repay other threads is
/// decoded on the caller's thread, the executor handed no job, and one
/// whose code-blocks code many is spread over the executor's threads, no
/// more than it has. Its pixels are those of one thread either way.
#[test]
fn tiles_go_to_the_executor_only_where_their_bytes_repay_it() {
    use crate::{EncodeParams, Encoder, ImageRef};

    for (side, busy, spread) in [(32u32, true, false), (128, false, false), (256, true, true)] {
        let px = if busy {
            busy_image(side, side, 3, 11)
        } else {
            vec![90u8; (side * side * 3) as usize]
        };
        let stride = side as usize * 3;
        let bytes = Encoder::new(EncodeParams::second_life())
            .encode(&ImageRef::new(&px, side, side, stride, 3))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let counting = Counting {
            most: std::sync::atomic::AtomicUsize::new(0),
        };
        let req = DecodeRequest::new();
        let alone = Decoder::new().decode(&cs, &bytes, &req);
        let threaded = Decoder::new().decode(&cs, &bytes, &req.clone().parallel_in(&counting));
        assert!(threaded == alone, "{side}x{side}, busy {busy}");
        let most = counting.most.into_inner();
        if spread {
            assert!((2..=8).contains(&most), "{side}x{side} ran {most} jobs");
        } else {
            assert_eq!(most, 0, "{side}x{side}, {} bytes, ran jobs", bytes.len());
        }
    }
}

/// A decode over threads claims a row's code-blocks by the bytes they
/// code: a block at a time where the image is busy, and several at once
/// where it is flat and its blocks code little or nothing. Its pixels are
/// those of one thread.
#[test]
fn rows_are_claimed_by_the_bytes_they_code() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let side = 512u32;
    // Busy above, flat below.
    let mut px = busy_image(side, side, 1, 11);
    px[(side * side / 2) as usize..].fill(90);
    let image = ImageRef::new(&px, side, side, side as usize, 1);
    let params = EncodeParams::builder().reversible(true).build().unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let req = DecodeRequest::new();
    let alone = Decoder::new().decode(&cs, &bytes, &req);
    let mut decoder = Decoder::new();
    for reverse in [false, true] {
        let turn = InTurn { reverse };
        let spread = decoder.decode(&cs, &bytes, &req.clone().parallel_in(&turn));
        assert!(spread == alone, "jobs run backwards: {reverse}");
        let sizes: Vec<u32> = decoder.ahead.claim_sizes().collect();
        assert!(sizes.contains(&1), "no busy row: {sizes:?}");
        assert!(sizes.iter().any(|&size| size > 1), "no flat row: {sizes:?}");
    }
}

/// A codestream whose code-blocks hold markers warns of each as a decode on
/// one thread does, in the same order, and in strict mode fails at the same
/// one; a cancelled decode is cancelled however it is spread.
#[test]
fn threaded_decodes_warn_and_fail_as_one_thread() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height) = (256u32, 256u32);
    let px = busy_image(width, height, 3, 9);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let mut bytes = Encoder::new(EncodeParams::second_life())
        .encode(&image)
        .unwrap();
    // Markers through the packet data, every 97 bytes past SOD.
    let sod = bytes.windows(2).position(|p| p == [0xFF, 0x93]).unwrap() + 2;
    let end = bytes.len() - 2;
    for at in (sod + 40..end - 2).step_by(97) {
        bytes[at] = 0xFF;
        bytes[at + 1] = 0x95;
    }
    let executors = executors();
    let mut decoder = Decoder::new();
    for mode in [Mode::Lenient, Mode::Strict] {
        let Ok(cs) = Codestream::parse(&bytes, mode) else {
            continue;
        };
        for reduce in [0, 1, 3] {
            let req = DecodeRequest::new().reduce(reduce);
            let want = decoder.decode(&cs, &bytes, &req);
            if mode == Mode::Lenient {
                let warned = want.as_ref().map_or(0, |i| i.warnings().len());
                assert!(warned > 0, "reduce {reduce}: no warning to compare");
            }
            for ex in &executors {
                let got = decoder.decode(&cs, &bytes, &req.clone().parallel_in(ex.as_ref()));
                assert!(got == want, "{mode:?} reduce {reduce}");
            }
        }
    }
    let cancel = AtomicBool::new(true);
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    for ex in &executors {
        let req = DecodeRequest::new()
            .cancel(&cancel)
            .parallel_in(ex.as_ref());
        assert!(matches!(
            decoder.decode(&cs, &bytes, &req),
            Err(Error::Cancelled)
        ));
    }
}

/// An executor whose threads fall into groups, as far as a decode can
/// tell: its jobs run as `E` runs them.
struct InGroups<E>(E, usize);

impl<E: crate::decode::Executor> crate::decode::Executor for InGroups<E> {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn groups(&self) -> usize {
        self.1
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.0.run(count, job);
    }
}

/// An executor that says it has more threads than  has: a decode then
/// makes ready for as many, whatever its jobs run on.
struct Of<E>(E, usize);

impl<E: crate::decode::Executor> crate::decode::Executor for Of<E> {
    fn threads(&self) -> usize {
        self.1
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.0.run(count, job);
    }
}

/// Rayon pools of these numbers of threads, a group each.
#[cfg(feature = "parallel")]
fn pools<const N: usize>(threads: [usize; N]) -> [rayon::ThreadPool; N] {
    threads.map(|threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    })
}

/// The executors of two groups, and those of three, that decodes in two
/// bands are tried on: threads of their own, jobs in turn in either
/// order, and with the `parallel` feature rayon pools a group each, of
/// one size and of several. Some have more than sixteen threads, over
/// which a band's feeds use every slot.
fn grouped() -> Vec<Box<dyn crate::decode::Executor>> {
    use crate::decode::ScopedThreads;

    #[cfg_attr(
        not(feature = "parallel"),
        expect(unused_mut, reason = "only the `parallel` feature adds an executor")
    )]
    let mut all: Vec<Box<dyn crate::decode::Executor>> = vec![
        Box::new(InGroups(ScopedThreads::new(2), 2)),
        Box::new(InGroups(ScopedThreads::new(3), 2)),
        Box::new(InGroups(ScopedThreads::new(8), 2)),
        Box::new(InGroups(ScopedThreads::new(7), 3)),
        Box::new(InGroups(InTurn { reverse: false }, 2)),
        Box::new(InGroups(InTurn { reverse: true }, 2)),
        Box::new(InGroups(ScopedThreads::new(18), 2)),
        Box::new(InGroups(Of(InTurn { reverse: false }, 20), 2)),
        Box::new(InGroups(Of(InTurn { reverse: true }, 20), 2)),
    ];
    #[cfg(feature = "parallel")]
    all.extend([
        Box::new(pools([3, 3])) as Box<dyn crate::decode::Executor>,
        Box::new(Vec::from(pools([2, 1, 2]))),
    ]);
    all
}

/// Spreads the tiles of the decodes made on this thread over their
/// executor's threads however little they hold, until dropped: a tile too
/// small to repay threads is otherwise decoded on the caller's.
struct SpreadEvery(u64);

impl SpreadEvery {
    fn new() -> Self {
        Self(super::LEAST_PARALLEL_BYTES.replace(0))
    }
}

impl Drop for SpreadEvery {
    fn drop(&mut self) {
        super::LEAST_PARALLEL_BYTES.set(self.0);
    }
}

/// Leaves a decode made on this thread that the limit refuses over threads
/// refused, rather than made again on fewer, until dropped: for tests of
/// what a decode over threads counts.
struct NoFewer(bool);

impl NoFewer {
    fn new() -> Self {
        Self(super::FEWER_ON_REFUSAL.replace(false))
    }
}

impl Drop for NoFewer {
    fn drop(&mut self) {
        super::FEWER_ON_REFUSAL.set(self.0);
    }
}

/// Splits the tiles of the decodes made on this thread into two bands
/// however few their rows, and spreads them over threads however little
/// they hold ([`SpreadEvery`]), until dropped, and counts those split.
struct SmallBands {
    rows: u32,
    _spread: SpreadEvery,
}

impl SmallBands {
    fn new() -> Self {
        super::TILES_IN_BANDS.set(0);
        Self {
            rows: super::LEAST_BAND_ROWS.replace(0),
            _spread: SpreadEvery::new(),
        }
    }

    /// The tiles decoded in two bands since.
    fn split(&self) -> u32 {
        let _ = self;
        super::TILES_IN_BANDS.get()
    }
}

impl Drop for SmallBands {
    fn drop(&mut self) {
        super::LEAST_BAND_ROWS.set(self.rows);
    }
}

/// A decode on an executor whose threads fall into other groups than the
/// last decode's is not the same decode again: its budget counts all the
/// decoder keeps, a second band's chains, pipes and lines among it,
/// rather than the last decode's charge. A decode in one band after one
/// in two once took that charge, which counted nothing of the second
/// band's, though its buffers were still held.
#[test]
fn a_decode_on_other_groups_counts_what_the_decoder_keeps() {
    use crate::decode::ScopedThreads;
    use crate::{EncodeParams, Encoder, ImageRef};

    let small = SmallBands::new();
    let (w, h) = (128u32, 96u32);
    let px = busy_image(w, h, 3, 11);
    let bytes = Encoder::new(EncodeParams::second_life())
        .encode(&ImageRef::new(&px, w, h, 3 * w as usize, 3))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let two = InGroups(ScopedThreads::new(4), 2);
    let one = ScopedThreads::new(4);
    for (first, then) in [
        (
            &two as &dyn crate::decode::Executor,
            &one as &dyn crate::decode::Executor,
        ),
        (&one, &two),
    ] {
        let mut decoder = Decoder::new();
        let req = DecodeRequest::new().parallel_in(first);
        decoder.decode(&cs, &bytes, &req).unwrap();
        let held = decoder.held_bytes();
        let req = DecodeRequest::new().parallel_in(then);
        decoder.decode(&cs, &bytes, &req).unwrap();
        let charged = decoder.cache.as_ref().map(|c| c.extra);
        assert_eq!(
            charged,
            Some(held),
            "{} groups after {}",
            then.groups(),
            first.groups()
        );
    }
    assert_eq!(small.split(), 2, "a decode in two bands each time");
}

/// A decode over threads that the limit on decoded bytes would refuse is
/// made on fewer, down to the caller's thread alone: at the least limit a
/// decode on one thread passes, a decode on any executor passes too and
/// gives the same pixels and planes, and under it each fails as the decode
/// on one thread fails. Left refused over threads, the decode at that
/// limit is refused, so the threads' working memory is what was let go.
#[test]
fn the_limit_refuses_over_threads_only_what_it_refuses_on_one() {
    use crate::decode::{Executor, ScopedThreads};
    use crate::{EncodeParams, Encoder, ImageRef};

    let (w, h) = (256u32, 192u32);
    let px = busy_image(w, h, 4, 21);
    let bytes = Encoder::new(EncodeParams::second_life())
        .encode(&ImageRef::new(&px, w, h, 4 * w as usize, 4))
        .unwrap();
    let parse = |limit: u64| {
        let limits = Limits::default().max_decoded_bytes(limit);
        Codestream::parse(
            &bytes,
            crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
        )
        .unwrap()
    };
    let least = |passes: &dyn Fn(u64) -> bool| {
        let (mut lo, mut hi) = (0u64, 1 << 30);
        assert!(passes(hi));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if passes(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    };
    let alone = DecodeRequest::new();
    let pixels =
        |limit: u64, req: &DecodeRequest<'_>| Decoder::new().decode(&parse(limit), &bytes, req);
    let planes = |limit: u64, req: &DecodeRequest<'_>| {
        Decoder::new().decode_planes(&parse(limit), &bytes, req)
    };
    let for_pixels = least(&|limit| pixels(limit, &alone).is_ok());
    let for_planes = least(&|limit| planes(limit, &alone).is_ok());
    let two = ScopedThreads::new(2);
    let eight = ScopedThreads::new(8);
    let grouped = InGroups(ScopedThreads::new(4), 2);
    for executor in [&two as &dyn Executor, &eight, &grouped] {
        let req = alone.clone().parallel_in(executor);
        let at = format!(
            "{} threads, {} groups",
            executor.threads(),
            executor.groups()
        );
        for limit in [for_pixels, for_pixels - 1] {
            assert_eq!(pixels(limit, &req), pixels(limit, &alone), "{at}, {limit}");
        }
        for limit in [for_planes, for_planes - 1] {
            assert_eq!(planes(limit, &req), planes(limit, &alone), "{at}, {limit}");
        }
        let refused = NoFewer::new();
        assert!(pixels(for_pixels, &req).is_err(), "{at}");
        drop(refused);
    }
}

/// A tile decoded beside other decoders' tiles counts the room each of
/// its threads makes for a copy of a code-block's codewords as many times
/// over as there are decoders, each making as much for its own tile: in
/// one band of rows or in two. The decode in two bands once counted its
/// own room alone, which mattered nowhere only because the decodes beside
/// others run on executors of one group.
#[test]
fn a_tile_beside_others_counts_their_copies_in_one_band_or_two() {
    use crate::decode::{Executor, ScopedThreads};
    use crate::{EncodeParams, Encoder, ImageRef};

    let small = SmallBands::new();
    let _refused = NoFewer::new();
    let (w, h) = (128u32, 96u32);
    let px = busy_image(w, h, 3, 12);
    let bytes = Encoder::new(EncodeParams::second_life())
        .encode(&ImageRef::new(&px, w, h, 3 * w as usize, 3))
        .unwrap();
    let two = InGroups(ScopedThreads::new(4), 2);
    let one = ScopedThreads::new(4);
    for executor in [&two as &dyn Executor, &one] {
        let req = DecodeRequest::new().parallel_in(executor);
        // A decode under `limit` as one of `decoders` side by side.
        let decode = |limit: u64, decoders: u64| {
            let limits = Limits::default().max_decoded_bytes(limit);
            let cs = Codestream::parse(
                &bytes,
                crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
            )
            .unwrap();
            let mut decoder = Decoder::new();
            decoder.share = Some((u64::MAX, decoders));
            decoder.decode(&cs, &bytes, &req)
        };
        // The least limit it passes alone.
        let (mut lo, mut hi) = (0u64, 1 << 30);
        decode(hi, 1).unwrap();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if decode(mid, 1).is_ok() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let beside = decode(lo, 4).err();
        assert!(
            matches!(&beside, Some(Error::LimitExceeded { what, .. }) if *what == "decoded bytes"),
            "{} groups: {beside:?}",
            executor.groups()
        );
    }
    assert!(small.split() > 0, "a decode in two bands");
}

/// A decode on an executor of groups, which splits each tile's rows into
/// two bands, gives what a decode on one thread gives: pixels, warnings
/// and reach, for both wavelets and every sample type the transform runs
/// in, for code-blocks large and small and tiles, whole, reduced, in
/// regions, flipped and of some channels alone, on each executor however
/// its jobs run. Planes, which are decoded in one band, are a decode's on
/// one thread too.
///
/// Each request goes to two executors, and each reduction's requests
/// start one executor further on than the last's: so every executor
/// decodes every kind of request, and planes, of images and codings that
/// differ. Every executor for every request took five minutes in a debug
/// build on a runner of two cores.
#[test]
fn threaded_decodes_in_two_bands_match_one_thread() {
    use crate::{EncodeParams, Encoder, ImageRef, encode::Tiles};

    let executors = grouped();
    let small = SmallBands::new();
    let mut decoder = Decoder::new();
    let mut compared = 0;
    // The decodes each executor has made of each kind of request, planes
    // last, and the reductions so far.
    let mut made = vec![[0u32; 8]; executors.len()];
    let mut turn = 0;
    // The code-blocks' size, the levels, and the tiles' size.
    let codings = [
        (64, 64, 5, None),
        (16, 16, 3, None),
        (4, 4, 2, None),
        (32, 8, 4, Some((96, 80))),
    ];
    for (width, height, channels) in [(200, 137, 3), (97, 131, 4), (130, 70, 1)] {
        let px = busy_image(width, height, channels, width ^ height);
        let stride = width as usize * usize::from(channels);
        let image = ImageRef::new(&px, width, height, stride, channels);
        for (k, &(bw, bh, levels, tiles)) in codings.iter().enumerate() {
            // Fixed point, a decode's default, with the 9/7; and by turns
            // the 9/7 in floating point and the 5/3.
            let other = [(false, false), (true, false)][k % 2];
            for (reversible, fixed) in [(false, true), other] {
                let mut params = EncodeParams::builder()
                    .reversible(reversible)
                    .code_blocks(bw, bh)
                    .levels(levels);
                if let Some((tw, th)) = tiles {
                    params = params.tiles(Tiles::new(tw, th));
                }
                let bytes = Encoder::new(params.build().unwrap())
                    .encode(&image)
                    .unwrap();
                let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
                // Whole, and by turns at half the size and at the least.
                let top = cs.max_reduce();
                for reduce in [0, [1, top][k % 2]] {
                    let whole = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                    let shape = cs.decoded_shape(&whole).unwrap();
                    let (w, h) = (shape.width, shape.height);
                    let region = whole.clone().region(w / 3, h / 4, w / 2 + 1, h / 3 + 1);
                    let mut requests = vec![
                        whole.clone(),
                        whole.clone().flip_rows(true),
                        region.clone(),
                        region.flip_rows(true),
                        whole.clone().region(0, h / 2, w, h - h / 2),
                        whole.clone().components(0..=0),
                    ];
                    if channels >= 3 {
                        requests.push(whole.clone().components(1..u16::from(channels)));
                    }
                    let two =
                        |kind: usize| [turn + kind, turn + kind + 1].map(|e| e % executors.len());
                    for (kind, req) in requests.into_iter().enumerate() {
                        let pixels = decoder.decode(&cs, &bytes, &req);
                        assert!(pixels.is_ok(), "{pixels:?}");
                        for e in two(kind) {
                            let ex = &executors[e];
                            let threaded = req.clone().parallel_in(ex.as_ref());
                            assert!(
                                decoder.decode(&cs, &bytes, &threaded) == pixels,
                                "{width}x{height}x{channels} blocks {bw}x{bh} levels {levels} \
                                 tiles {tiles:?} rev {reversible} fixed {fixed} reduce {reduce} \
                                 {req:?} on {} threads: pixels",
                                ex.threads()
                            );
                            made[e][kind] += 1;
                            compared += 1;
                        }
                    }
                    let planes = decoder.decode_planes(&cs, &bytes, &whole);
                    for e in two(7) {
                        let ex = &executors[e];
                        let threaded = whole.clone().parallel_in(ex.as_ref());
                        assert!(
                            decoder.decode_planes(&cs, &bytes, &threaded) == planes,
                            "planes on {} threads",
                            ex.threads()
                        );
                        made[e][7] += 1;
                    }
                    turn += 1;
                }
            }
        }
    }
    for (e, made) in made.iter().enumerate() {
        assert!(made.iter().all(|&n| n > 0), "executor {e}: {made:?}");
    }
    let split = small.split();
    assert!(
        split > compared,
        "{split} tiles split in {compared} decodes"
    );
}

/// A tile's rows are split in two where an executor has groups and the
/// tile has rows enough of code-blocks high enough, and not otherwise:
/// then the tile is decoded in one band, as on an executor of one group.
#[test]
fn tiles_are_split_into_bands_where_their_rows_allow() {
    use crate::{EncodeParams, Encoder, ImageRef, decode::ScopedThreads};

    let px = busy_image(96, 1100, 1, 3);
    let image = ImageRef::new(&px, 96, 1100, 96, 1);
    let groups = InGroups(ScopedThreads::new(4), 2);
    let one = ScopedThreads::new(4);
    let mut decoder = Decoder::new();
    let mut split = |params: crate::encode::EncodeParamsBuilder, req: DecodeRequest<'_>| {
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let want = decoder.decode(&cs, &bytes, &req);
        super::TILES_IN_BANDS.set(0);
        let spread = decoder.decode(&cs, &bytes, &req.clone().parallel_in(&one));
        assert!(spread == want, "one group");
        assert_eq!(super::TILES_IN_BANDS.get(), 0, "one group");
        let banded = decoder.decode(&cs, &bytes, &req.clone().parallel_in(&groups));
        assert!(banded == want, "two groups");
        let pixels = super::TILES_IN_BANDS.get();
        let req = req.flip_rows(false);
        let planes = decoder.decode_planes(&cs, &bytes, &req);
        let grouped = decoder.decode_planes(&cs, &bytes, &req.parallel_in(&groups));
        assert!(planes.is_ok() && grouped == planes, "planes on two groups");
        assert_eq!(super::TILES_IN_BANDS.get(), pixels, "planes are not split");
        pixels
    };
    let plain = || EncodeParams::builder().reversible(true).levels(3);
    // Code-blocks 64 lines high span 128 of the image: eight rows and
    // more, where four are enough.
    assert_eq!(split(plain(), DecodeRequest::new()), 1);
    assert_eq!(split(plain(), DecodeRequest::new().flip_rows(true)), 1);
    // A region of three rows of them, and the image at a quarter the
    // size, of two.
    let region = DecodeRequest::new().region(0, 300, 96, 400);
    assert_eq!(split(plain(), region), 0);
    assert_eq!(split(plain(), DecodeRequest::new().reduce(2)), 0);
    // Tiles of four rows each, and of two.
    let tiles = |h| plain().tiles(crate::encode::Tiles::new(96, h));
    assert_eq!(split(tiles(512), DecodeRequest::new()), 2);
    assert_eq!(split(tiles(256), DecodeRequest::new()), 0);
    // Precincts that hold the code-blocks to two lines: the bands would
    // share more rows of them than a feed keeps.
    let low = plain().precincts(&[(15, 2)]);
    assert_eq!(split(low, DecodeRequest::new()), 0);
}

/// A tile decoded in one band gives its pipes to the jobs of the output's
/// group before any other's: every job after the first has a place of its
/// own among the pipes, the output's group's jobs the first places in their
/// order and the rest the places after, so that a decode has as many pipes
/// filled as on one group. With one group, job `i` has pipe `i - 1`.
#[test]
fn a_tile_in_one_band_pipes_from_the_outputs_group_first() {
    for groups in 1..=5 {
        for count in 2..=40 {
            let places: Vec<usize> = (1..count)
                .map(|i| super::pipe_of(i, count, groups))
                .collect();
            let mut seen = places.clone();
            seen.sort_unstable();
            assert!(
                seen.iter().copied().eq(0..count - 1),
                "{count} jobs in {groups} groups: {places:?}"
            );
            // The jobs in their pipes' order: the output's group's, then
            // the others, each run in the jobs' own order.
            let mut jobs: Vec<usize> = (1..count).collect();
            jobs.sort_by_key(|&i| places[i - 1]);
            let own = jobs.iter().take_while(|&&i| i % groups == 0).count();
            assert_eq!(own, (count - 1) / groups, "{count} jobs in {groups}");
            assert!(jobs[..own].is_sorted() && jobs[own..].is_sorted());
            assert!(jobs[own..].iter().all(|&i| i % groups != 0));
            if groups == 1 {
                assert!(places.iter().copied().eq(0..count - 1));
            }
        }
    }
    // Sixteen jobs on two groups: three components' pipes go to jobs 2, 4
    // and 6, all in the output's group, and the odd jobs' places come
    // after every even job's.
    let pipes = |i| super::pipe_of(i, 16, 2);
    assert_eq!([pipes(2), pipes(4), pipes(6)], [0, 1, 2]);
    assert_eq!([pipes(1), pipes(3), pipes(15)], [7, 8, 14]);
}

/// A codestream whose code-blocks hold markers in one part of its data
/// and bad segmentation symbols in another, so that the two bands meet
/// warnings of different kinds, warns of each on an executor of groups as
/// a decode on one thread does, in the same order, and in strict mode
/// fails at the same one; a cancelled decode is cancelled.
#[test]
fn threaded_decodes_in_two_bands_warn_and_fail_as_one_thread() {
    use crate::{EncodeParams, Encoder, ImageRef, encode::BlockStyle};

    let (width, height) = (256u32, 256u32);
    let px = busy_image(width, height, 3, 9);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let params = EncodeParams::second_life()
        .into_builder()
        .code_blocks(32, 32)
        .block_style(BlockStyle::SEGMENTATION)
        .build()
        .unwrap();
    let clean = Encoder::new(params).encode(&image).unwrap();
    let sod = clean.windows(2).position(|p| p == [0xFF, 0x93]).unwrap() + 2;
    let end = clean.len() - 2;
    let executors = grouped();
    let small = SmallBands::new();
    let mut decoder = Decoder::new();
    let mut warned = 0;
    let mut kinds = 0;
    // Markers through quarters of the packet data, every 97 bytes, and a
    // flipped bit every 53 bytes through others: through all of it, and
    // through each part with the other kind before it or after it.
    let quarter = (end - sod) / 4;
    let spans = [
        ((0, 4), (0, 0)),
        ((0, 4), (0, 4)),
        ((0, 2), (2, 4)),
        ((2, 4), (0, 2)),
        ((1, 2), (3, 4)),
        ((3, 4), (1, 3)),
        ((0, 1), (1, 4)),
        ((0, 0), (0, 4)),
    ];
    for ((from, to), flipped) in spans {
        let mut bytes = clean.clone();
        let span = sod + from * quarter + 40..(sod + to * quarter).min(end - 2);
        for at in span.step_by(97) {
            bytes[at] = 0xFF;
            bytes[at + 1] = 0x95;
        }
        let span = sod + flipped.0 * quarter + 61..(sod + flipped.1 * quarter).min(end - 2);
        for at in span.step_by(53) {
            // No marker made or unmade by it.
            if bytes[at - 1] != 0xFF && bytes[at] != 0xFF && bytes[at] != 0xEF {
                bytes[at] ^= 0x10;
            }
        }
        for mode in [Mode::Lenient, Mode::Strict] {
            let Ok(cs) = Codestream::parse(&bytes, mode) else {
                continue;
            };
            for reduce in [0, 1, 3] {
                for flip in [false, true] {
                    let req = DecodeRequest::new().reduce(reduce).flip_rows(flip);
                    let want = decoder.decode(&cs, &bytes, &req);
                    if let Ok(image) = &want {
                        let distinct: std::collections::HashSet<_> = image
                            .warnings()
                            .iter()
                            .map(std::mem::discriminant)
                            .collect();
                        warned += image.warnings().len();
                        kinds = kinds.max(distinct.len());
                    }
                    for ex in &executors {
                        let got =
                            decoder.decode(&cs, &bytes, &req.clone().parallel_in(ex.as_ref()));
                        assert!(
                            got == want,
                            "{mode:?} reduce {reduce} flip {flip}, markers in quarters \
                             {from}..{to} and flipped bits in {flipped:?}, on {} threads",
                            ex.threads()
                        );
                    }
                }
            }
        }
    }
    assert!(warned > 0, "no warning to compare");
    assert!(kinds >= 2, "warnings of {kinds} kind to put in order");
    assert!(small.split() > 100, "{} tiles split", small.split());
    let cancel = AtomicBool::new(true);
    let cs = Codestream::parse(&clean, Mode::Lenient).unwrap();
    for ex in &executors {
        let req = DecodeRequest::new()
            .cancel(&cancel)
            .parallel_in(ex.as_ref());
        assert!(matches!(
            decoder.decode(&cs, &clean, &req),
            Err(Error::Cancelled)
        ));
    }
}

/// The bodies of a codestream's packets, each of which an SOP marker
/// segment starts and an EPH marker ends the header of: from past the
/// EPH to the next packet's SOP, or the codestream's end.
fn packet_bodies(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let at = |marker: u8, from: usize| {
        bytes[from..]
            .windows(2)
            .position(|p| p == [0xFF, marker])
            .map(|i| from + i)
    };
    let end = bytes.len() - 2;
    let mut bodies = Vec::new();
    let mut sop = at(0x91, 0);
    while let Some(start) = sop {
        let body = at(0x92, start).unwrap() + 2;
        sop = at(0x91, body);
        bodies.push(body..sop.unwrap_or(end));
    }
    bodies
}

/// A tile decoded in two bands whose code-blocks warn of more than one
/// thing warns of them in the order a decode on one thread does, and in
/// strict mode fails at the same one, on every executor: a marker in the
/// last row of the lowest resolution's code-blocks, below the bands'
/// edge, and bad segmentation symbols in the first row of the finest
/// level's. On one thread the small levels are held whole and their
/// code-blocks all decoded at the first line, the marker's among them,
/// where each band holds the rows of its own half; the first band met
/// the bad symbols, and a decode in two bands once warned of them first,
/// or failed at them.
#[test]
fn threaded_decodes_in_two_bands_warn_in_the_order_of_one_thread() {
    use crate::encode::{BlockStyle, Markers};
    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height) = (256u32, 256u32);
    let px = busy_image(width, height, 1, 13);
    let params = EncodeParams::builder()
        .levels(2)
        .code_blocks(16, 16)
        .block_style(BlockStyle::SEGMENTATION)
        .markers(Markers::SOP | Markers::EPH)
        .build()
        .unwrap();
    let mut bytes = Encoder::new(params)
        .encode(&ImageRef::new(&px, width, height, width as usize, 1))
        .unwrap();
    // One layer of one component: a packet to each resolution, the lowest
    // first, its code-blocks in rows from the first.
    let bodies = packet_bodies(&bytes);
    assert_eq!(bodies.len(), 3, "{bodies:?}");
    let lowest = bodies[0].end - 4;
    bytes[lowest] = 0xFF;
    bytes[lowest + 1] = 0x95;
    let finest = &bodies[2];
    for at in (finest.start + 3..finest.start + finest.len() / 48).step_by(11) {
        // No marker made or unmade by it.
        if bytes[at - 1] != 0xFF && bytes[at] != 0xFF && bytes[at] != 0xEF {
            bytes[at] ^= 0x10;
        }
    }
    let small = SmallBands::new();
    let mut all = grouped();
    all.extend(executors());
    let mut decoder = Decoder::new();
    for mode in [Mode::Lenient, Mode::Strict] {
        let cs = Codestream::parse(&bytes, mode).unwrap();
        for flip in [false, true] {
            let req = DecodeRequest::new().flip_rows(flip);
            let want = decoder.decode(&cs, &bytes, &req);
            match (&want, mode) {
                (Ok(image), Mode::Lenient) => assert_eq!(
                    image.warnings(),
                    [
                        Warning::MarkerInCodeBlock { tile: 0 },
                        Warning::BadSegmentationSymbol { tile: 0 }
                    ],
                    "one thread"
                ),
                (Err(e), Mode::Strict) => assert_eq!(
                    *e,
                    Error::Strict(Warning::MarkerInCodeBlock { tile: 0 }),
                    "one thread"
                ),
                _ => panic!("{mode:?}, one thread: {:?}", want.as_ref().err()),
            }
            for ex in &all {
                let got = decoder.decode(&cs, &bytes, &req.clone().parallel_in(ex.as_ref()));
                assert!(
                    got == want,
                    "{mode:?}, flip {flip}, on {} threads in {} groups: {:?} against {:?}",
                    ex.threads(),
                    ex.groups(),
                    got.as_ref().map(|i| i.warnings().to_vec()),
                    want.as_ref().map(|i| i.warnings().to_vec())
                );
            }
        }
    }
    assert!(small.split() > 0, "no tile split into two bands");
}

/// A decode in two bands that is cancelled as its second band starts lets
/// every job go, on each executor, and the decoder decodes again once the
/// flag is lowered. Each band has more lines than its pipes hold, so that
/// no job has synthesised them all before the flag is raised.
#[test]
fn threaded_decodes_in_two_bands_stop_when_cancelled_and_decode_again() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height) = (48u32, 1400u32);
    let px = busy_image(width, height, 3, 21);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let params = EncodeParams::builder().code_blocks(16, 16).build().unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let small = SmallBands::new();
    let want = Decoder::new().decode(&cs, &bytes, &DecodeRequest::new());
    for ex in grouped() {
        let cancel = Arc::new(AtomicBool::new(false));
        let starts = Arc::new(AtomicUsize::new(0));
        let mut decoder = Decoder::new();
        decoder.ahead.transform_started = Some(Box::new({
            let (cancel, starts) = (Arc::clone(&cancel), Arc::clone(&starts));
            move || {
                // The second band's output starts: the first may be at
                // any line of its own.
                if starts.fetch_add(1, Ordering::Relaxed) == 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }));
        let req = DecodeRequest::new()
            .cancel(&cancel)
            .parallel_in(ex.as_ref());
        let got = decoder.decode(&cs, &bytes, &req);
        assert_eq!(starts.load(Ordering::Relaxed), 2, "two bands start");
        // In turn, the first band's rows are written before the second
        // starts: its jobs then run to their end.
        assert_eq!(got, Err(Error::Cancelled), "{} threads", ex.threads());
        decoder.ahead.transform_started = None;
        cancel.store(false, Ordering::Relaxed);
        let again = decoder.decode(&cs, &bytes, &req);
        assert!(again == want, "{} threads, decoded again", ex.threads());
    }
    assert!(small.split() > 0);
}

/// A band's output thread that panics as it starts unwinds the decode on
/// each executor, whichever band's it is: no job of the other band waits
/// on for it.
#[test]
fn threaded_decodes_in_two_bands_unwind_when_a_band_panics() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height) = (160u32, 192u32);
    let px = busy_image(width, height, 3, 22);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let params = EncodeParams::builder().code_blocks(16, 16).build().unwrap();
    let bytes = Arc::new(Encoder::new(params).encode(&image).unwrap());
    let executors = grouped().len();
    for which in 0..executors {
        // The first output thread to start, or the second.
        for at in 0..2 {
            let (done, finished) = mpsc::channel();
            let bytes = Arc::clone(&bytes);
            std::thread::spawn(move || {
                let _small = SmallBands::new();
                let ex = grouped().swap_remove(which);
                let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
                let starts = AtomicUsize::new(0);
                let mut decoder = Decoder::new();
                decoder.ahead.transform_started = Some(Box::new(move || {
                    assert_ne!(
                        starts.fetch_add(1, Ordering::Relaxed),
                        at,
                        "a band's output thread panics"
                    );
                }));
                let req = DecodeRequest::new().parallel_in(ex.as_ref());
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = decoder.decode(&cs, &bytes, &req);
                }));
                let _ = done.send(unwound.is_err());
            });
            let unwound = finished
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("executor {which}, start {at}: the decode hung"));
            assert!(unwound, "executor {which}, start {at}: the decode returned");
        }
    }
}

/// A decode runs the 9/7 wavelet of components of up to 8 bits in 16-bit
/// fixed point unless it is asked for floating point: its pixels and its
/// planes are the fixed point's, within two code values of the floating
/// point's and not the same. The 5/3 decodes exactly either way, and deeper
/// components in floating point either way.
#[test]
fn a_decode_is_in_fixed_point_unless_asked_for_floating_point() {
    use crate::{
        EncodeParams, Encoder, ImageRef,
        encode::{PlanarImage, PlaneRef},
    };

    let (width, height) = (96u32, 64u32);
    let px = busy_image(width, height, 3, 11);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let lossy = Encoder::new(EncodeParams::second_life())
        .encode(&image)
        .unwrap();
    let cs = Codestream::parse(&lossy, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let (plain, fixed, floating) = (
        DecodeRequest::new(),
        DecodeRequest::new().fixed_point(true),
        DecodeRequest::new().fixed_point(false),
    );
    let by_default = decoder.decode(&cs, &lossy, &plain).unwrap();
    assert_eq!(by_default, decoder.decode(&cs, &lossy, &fixed).unwrap());
    let in_floating = decoder.decode(&cs, &lossy, &floating).unwrap();
    let (a, b) = (by_default.as_u8().unwrap(), in_floating.as_u8().unwrap());
    assert_ne!(a, b, "fixed point gave floating point's pixels");
    let apart = a.iter().zip(b).map(|(&a, &b)| a.abs_diff(b)).max();
    assert!(apart <= Some(2), "{apart:?} code values apart");
    let planes = |d: &mut Decoder, req| d.decode_planes(&cs, &lossy, req).unwrap();
    let by_default = planes(&mut decoder, &plain);
    assert_eq!(by_default, planes(&mut decoder, &fixed));
    assert_ne!(by_default, planes(&mut decoder, &floating));

    // The 5/3, in integers whatever is asked.
    let reversible = EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .build()
        .unwrap();
    let lossless = Encoder::new(reversible).encode(&image).unwrap();
    let cs = Codestream::parse(&lossless, Mode::Strict).unwrap();
    for req in [&plain, &floating] {
        let exact = decoder.decode(&cs, &lossless, req).unwrap();
        assert_eq!(exact.as_u8().unwrap(), px);
    }

    // Sixteen bits, which fixed point does not hold.
    let samples: Vec<u16> = px.iter().map(|&v| u16::from(v) * 257).collect();
    let component = PlaneRef::new(&samples[..(width * height) as usize], width, height, 96);
    let lossy = EncodeParams::builder().reversible(false).build().unwrap();
    let deep = Encoder::new(lossy)
        .encode(&PlanarImage::new(width, height, &[component]))
        .unwrap();
    let cs = Codestream::parse(&deep, Mode::Strict).unwrap();
    assert_eq!(
        decoder.decode_planes(&cs, &deep, &plain).unwrap(),
        decoder.decode_planes(&cs, &deep, &floating).unwrap()
    );
}

/// An encode of `px` with every quantisation step quadrupled: each exponent
/// two lower under two more guard bits, which leaves each band its
/// bit-planes. Its decode is the image four times as far from mid-grey,
/// which no image's samples are: what a codestream's first bytes may give,
/// where a code-block's data is cut.
fn four_times_as_far(px: &[u8], width: u32, height: u32, channels: usize) -> Vec<u8> {
    use crate::{EncodeParams, Encoder, ImageRef};

    let image = ImageRef::new(px, width, height, width as usize * channels, channels as u8);
    let params = EncodeParams::builder().reversible(false).build().unwrap();
    let mut data = Encoder::new(params).encode(&image).unwrap();
    let qcd = data.windows(2).position(|w| w == [0xFF, 0x5C]).unwrap();
    let len = usize::from(u16::from_be_bytes([data[qcd + 2], data[qcd + 3]]));
    let guard = data[qcd + 4] >> 5;
    assert_eq!(data[qcd + 4] & 0x1F, 2, "a step for each band");
    assert!(guard <= 5, "{guard} guard bits leave no room for two more");
    data[qcd + 4] += 2 << 5;
    let (steps, rest) = data[qcd + 5..qcd + 2 + len].as_chunks_mut::<2>();
    assert!(rest.is_empty(), "half a step");
    for [high, _] in steps {
        // The exponent is the top five bits of the 16.
        assert!(*high >> 3 >= 2, "an exponent of {}", *high >> 3);
        *high -= 2 << 3;
    }
    data
}

/// How far from mid-grey a decode's furthest sample lies, in code values,
/// before any clamp.
fn furthest(decoder: &mut Decoder, cs: &Codestream, data: &[u8]) -> f32 {
    let unclamped = DecodeRequest::new().float_planes(true);
    let planes = decoder.decode_planes(cs, data, &unclamped).unwrap();
    let apart = planes.planes().iter().flat_map(|p| match p.samples() {
        Samples::F32(v) => v.iter().map(|&s| (s - 128.0).abs()),
        other => panic!("{other:?}"),
    });
    apart.fold(0.0, f32::max)
}

/// The 9/7's 16-bit fixed point holds a flat area out to about 1.3 times a
/// component's range from its middle: 338 code values from 128. Past that
/// the sum of two neighbours passed 16 bits and wrapped, and the area came
/// back from the other end of the range: white pixels where floating
/// point clamps to black, in the dip a codestream's first bytes had
/// decoded to. The kernels saturate instead. A dip a little past what
/// fixed point holds, as that one was, decodes to the floating point's
/// pixels within its two code values, in grey and where it is a chroma
/// that goes too far.
#[test]
fn a_dip_past_what_fixed_point_holds_decodes_as_in_floating_point() {
    let (width, height) = (96u32, 64u32);
    // A smooth dip in mid-grey: to 96 below it, 384 once quadrupled, and
    // to a red whose chroma is 94 above it, 377.
    for (channels, deepest) in [(1usize, [32u8, 32, 32]), (3, [220, 30, 40])] {
        let px: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (f64::from(i % width) - 30.0, f64::from(i / width) - 32.0);
                let depth = (-(x * x + y * y) / 200.0).exp();
                (0..channels)
                    .map(move |c| (128.0 + (f64::from(deepest[c]) - 128.0) * depth).round() as u8)
            })
            .collect();
        let data = four_times_as_far(&px, width, height, channels);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut decoder = Decoder::new();
        let reach = furthest(&mut decoder, &cs, &data);
        assert!(
            (345.0..410.0).contains(&reach),
            "{channels} channels reach {reach}"
        );
        let fixed = decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
        let floating = DecodeRequest::new().fixed_point(false);
        let floating = decoder.decode(&cs, &data, &floating).unwrap();
        let (a, b) = (fixed.as_u8().unwrap(), floating.as_u8().unwrap());
        let apart = a.iter().zip(b).map(|(&a, &b)| a.abs_diff(b)).max();
        assert!(
            apart <= Some(2),
            "{channels} channels, {apart:?} code values apart"
        );
    }
}

/// A wide flat area further out than fixed point holds keeps its end of
/// the range, as floating point has it, where wrapping scattered both
/// ends over it and over the area beside it. What saturated there is not
/// what floating point computes, and the samples beside such an area are
/// shaded by it; within the area the clamp takes the difference.
#[test]
fn an_area_far_out_of_range_keeps_its_end_in_fixed_point() {
    let (width, height) = (96u32, 64u32);
    // Beside mid-grey: a grey 100 below it, 400 once quadrupled, and the
    // red of the dip above.
    for (channels, dark) in [(1usize, [28u8, 28, 28]), (3, [220, 30, 40])] {
        let px: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let left = i % width < width / 2;
                (0..channels).map(move |c| if left { dark[c] } else { 128 })
            })
            .collect();
        let data = four_times_as_far(&px, width, height, channels);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut decoder = Decoder::new();
        let reach = furthest(&mut decoder, &cs, &data);
        assert!(reach > 345.0, "{channels} channels reach {reach}");
        let fixed = decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
        let floating = DecodeRequest::new().fixed_point(false);
        let floating = decoder.decode(&cs, &data, &floating).unwrap();
        let (a, b) = (fixed.as_u8().unwrap(), floating.as_u8().unwrap());
        let ends = if channels == 1 {
            vec![0]
        } else {
            vec![255, 0, 0]
        };
        let row = width as usize * channels;
        for (y, (a, b)) in a.chunks(row).zip(b.chunks(row)).enumerate() {
            let (a, b) = (&a[..row / 2], &b[..row / 2]);
            assert_eq!(b[..channels], ends[..], "{channels} channels, row {y}");
            assert_eq!(a, b, "{channels} channels, row {y}");
        }
    }
}

/// A decode of the lowest resolution alone synthesises nothing, and one to
/// an image of 32 by 32 pixels or fewer little: both run in floating point,
/// which costs them nothing, and give floating point's bytes, where fixed
/// point, holding each sample to a 32nd of a code value, put up to three
/// in a hundred a code value from them. A decode that synthesises a level
/// of a larger image keeps fixed point.
#[test]
fn the_lowest_resolution_and_small_images_decode_in_floating_point() {
    use super::Path::{self, Irr16, Irr32};
    use crate::{EncodeParams, Encoder, ImageRef};

    // A square of `side` pixels in `levels` levels: gradients in each
    // channel with noise over them, so that every resolution holds a
    // spread of values in luma and in both chroma.
    let encode = |side: u32, levels: u8| {
        let mut seed = 0x2545_F491u32;
        let px: Vec<u8> = (0..side * side)
            .flat_map(|i| {
                let (x, y) = (i % side, i / side);
                let base = [x + y, 2 * x, 255u32.saturating_sub(2 * y)];
                base.map(|b| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (b + (seed >> 28)).min(255) as u8
                })
            })
            .collect();
        let image = ImageRef::new(&px, side, side, side as usize * 3, 3);
        let params = EncodeParams::builder()
            .reversible(false)
            .levels(levels)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image).unwrap()
    };
    // The paths for each number of levels discarded, from none: the lowest
    // resolution of 256 pixels in two levels is 64 by 64, more than small;
    // 128 pixels in three levels give 64 by 64 discarding one, more than
    // small, and 32 by 32 discarding two, one level synthesised.
    let cases: [(u32, u8, &[Path]); 2] = [
        (256, 2, &[Irr16, Irr16, Irr32]),
        (128, 3, &[Irr16, Irr16, Irr32, Irr32]),
    ];
    let mut decoder = Decoder::new();
    for (side, levels, paths) in cases {
        let data = encode(side, levels);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let cp = &cs.main_params.comps[0];
        for (reduce, &want) in (0..=levels).zip(paths) {
            let req = DecodeRequest::new().reduce(reduce);
            let small = super::small_image(&cs.siz, reduce);
            let path = super::path_of(cp, 8, false, &req, small);
            assert_eq!(path, want, "{side} pixels, reduce {reduce}");
            if path == Irr32 {
                let fixed = decoder.decode(&cs, &data, &req).unwrap();
                let floating = req.fixed_point(false);
                let floating = decoder.decode(&cs, &data, &floating).unwrap();
                let (a, b) = (fixed.as_u8().unwrap(), floating.as_u8().unwrap());
                assert_eq!(a, b, "{side} pixels, reduce {reduce}");
            }
        }
    }
}

/// A decode over threads has a job of its own synthesise each component, as
/// far as it has the jobs. Run before the output's job, each fills the
/// batches its pipe has room for and returns; the output's job writes
/// those out and synthesises the rest itself, to the pixels of one thread.
/// Run after it, they find nothing to fill. The executor runs every job on
/// this thread, which counts the batches its helpers fill and no other
/// test's.
#[test]
fn components_are_synthesised_on_jobs_of_their_own() {
    use crate::pipeline::relay::{HELPED, RING};
    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height) = (512u32, 512u32);
    let px = busy_image(width, height, 3, 5);
    let image = ImageRef::new(&px, width, height, width as usize * 3, 3);
    let bytes = Encoder::new(EncodeParams::second_life())
        .encode(&image)
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let req = DecodeRequest::new();
    let want = Decoder::new().decode(&cs, &bytes, &req).unwrap();
    // Three jobs, the output's last: two helpers, a component each, each
    // filling its pipe, which holds a component's lines.
    let turn = InTurn { reverse: true };
    let before = HELPED.get();
    let got = Decoder::new()
        .decode(&cs, &bytes, &req.clone().parallel_in(&turn))
        .unwrap();
    let helped = HELPED.get() - before;
    assert_eq!(got, want);
    assert_eq!(helped, 2 * RING, "helpers filled {helped} batches");
    // The output's job first: no helper comes while it runs, and it
    // synthesises every component itself.
    let turn = InTurn { reverse: false };
    let before = HELPED.get();
    let got = Decoder::new()
        .decode(&cs, &bytes, &req.clone().parallel_in(&turn))
        .unwrap();
    assert_eq!(got, want);
    assert_eq!(HELPED.get() - before, 0, "helpers after the output");
}

/// Changing layouts must count retained capacities, even where the new
/// tile has no contributions to trigger another layout-memory check.
#[test]
fn changing_tile_layouts_stays_within_the_layout_limit() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let pixels = [128u8; 64 * 64];
    let make = |levels, blocks| {
        Encoder::new(
            EncodeParams::builder()
                .reversible(true)
                .levels(levels)
                .code_blocks(blocks, blocks)
                .build()
                .unwrap(),
        )
        .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
        .unwrap()
    };
    let warm = make(0, 4);
    let next = make(1, 16);
    let req = DecodeRequest::new();
    let mut decoder = Decoder::new();
    let cs = Codestream::parse(&warm, Mode::Strict).unwrap();
    decoder.decode(&cs, &warm, &req).unwrap();
    let limit = decoder.tile.layout_bytes();
    let cs = Codestream::parse(
        &next,
        crate::ParseOptions::new()
            .mode(Mode::Strict)
            .limits(Limits::default().max_layout_bytes(limit)),
    )
    .unwrap();
    let expected = Decoder::new().decode(&cs, &next, &req).unwrap();
    assert_eq!(decoder.decode(&cs, &next, &req).unwrap(), expected);
    assert!(
        decoder.tile.layout_bytes() <= limit,
        "retained {} layout bytes under limit {limit}",
        decoder.tile.layout_bytes()
    );
}

/// A kept layout past a later codestream's layout limit is dropped alone:
/// the sample-path buffers stay for the next decode.
#[test]
fn an_oversized_kept_layout_goes_alone() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let pixels = [128u8; 64 * 64];
    let bytes = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .code_blocks(4, 4)
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
    .unwrap();
    let req = DecodeRequest::new();
    let mut decoder = Decoder::new();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    decoder.decode(&cs, &bytes, &req).unwrap();
    let layout = decoder.tile.layout_bytes();
    let held = decoder.held_bytes();
    assert!(layout > 0 && held > 0);
    let tight = Codestream::parse(
        &bytes,
        crate::ParseOptions::new()
            .mode(Mode::Strict)
            .limits(Limits::default().max_layout_bytes(layout - 1)),
    )
    .unwrap();
    let counted = decoder.budget(&tight, &bytes, &req, true, 0).unwrap();
    assert_eq!(decoder.tile.layout_bytes(), 0);
    assert_eq!(decoder.held_bytes(), held);
    assert_eq!(counted, held);
}

/// `n` 8-bit components of 8 by 8 in one tile, one level of the 5/3, no
/// colour transform, empty packets.
fn many_components(n: u16) -> Vec<u8> {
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

/// Every chain a decoder keeps counts its lock, as [`super::state_bytes`]
/// counts it, of whichever sample type and whether or not a decode has
/// taken the lock: on pthreads each allocates its lock when first taken.
#[test]
fn every_kept_chain_counts_its_lock() {
    use std::sync::Mutex;

    use crate::limits::held;
    use crate::pipeline::ahead::LOCK_BYTES;

    let mut decoder = Decoder::new();
    let base = decoder.held_bytes();
    decoder.first.chains16.resize_with(2, Mutex::default);
    decoder.first.chains32.resize_with(3, Mutex::default);
    decoder.first.chains_f.resize_with(4, Mutex::default);
    let vectors = held(&decoder.first.chains16)
        + held(&decoder.first.chains32)
        + held(&decoder.first.chains_f);
    assert_eq!(super::lock(&decoder.first.chains16[0]).held_bytes(), 0);
    assert_eq!(
        decoder.held_bytes(),
        base + vectors + 9 * LOCK_BYTES,
        "empty chains of each sample type"
    );

    // A decode of one of many components lays a chain of every sample
    // type out for each of them, though it takes one type of one alone.
    let n = 23;
    let data = many_components(n);
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let req = DecodeRequest::new().components(0..1);
    let mut decoder = Decoder::new();
    decoder.decode(&cs, &data, &req).unwrap();
    for len in [
        decoder.first.chains16.len(),
        decoder.first.chains32.len(),
        decoder.first.chains_f.len(),
    ] {
        assert_eq!(len, usize::from(n));
    }
    let total = decoder.held_bytes();
    let vectors = held(&decoder.first.chains16)
        + held(&decoder.first.chains32)
        + held(&decoder.first.chains_f);
    decoder.first.chains16 = Vec::new();
    decoder.first.chains32 = Vec::new();
    decoder.first.chains_f = Vec::new();
    let chains = total - decoder.held_bytes();
    assert!(
        chains >= vectors + 3 * u64::from(n) * LOCK_BYTES,
        "{n} components' chains counted {chains} bytes, {vectors} of them their vectors"
    );
}

/// A viewer's stream of textures of three and four components, each
/// quantised its own way or not at all: the decoder keeps a layout of
/// each number of components, and a chain set up for a component of one
/// is taken again for another's whose subbands lie alike, with the steps of
/// the texture decoded and the factors of its wavelet. Each decodes as on
/// a fresh decoder, and no chain is set up anew but for a component, or a
/// path, no texture before took.
#[test]
fn chains_are_taken_again_for_layouts_that_lie_alike() {
    use crate::encoder::Quantisation;
    use crate::pipeline::CHAINS_SET_UP;
    use crate::{EncodeParams, Encoder, ImageRef};

    // No step for the 5/3. Of 64 pixels a side, so that the 9/7 is in
    // fixed point: an image of 32 by 32 or fewer is in floating point.
    let encode = |channels: u8, seed: u32, step: Option<f64>| {
        let pixels = busy_image(64, 64, channels, seed);
        let params = EncodeParams::second_life().into_builder();
        let params = match step {
            Some(step) => params.quantisation(Quantisation::new().step(step)),
            None => params.reversible(true),
        };
        let stride = 64 * usize::from(channels);
        Encoder::new(params.build().unwrap())
            .encode(&ImageRef::new(&pixels, 64, 64, stride, channels))
            .unwrap()
    };
    // The 5/3 first, whose levels take no factor from the level below,
    // where the 9/7's take K squared.
    let stream = [
        encode(3, 5, None),
        encode(4, 2, Some(1.0 / 128.0)),
        encode(3, 3, Some(1.0 / 64.0)),
        encode(4, 4, Some(1.0 / 32.0)),
        encode(3, 1, Some(1.0 / 256.0)),
        encode(3, 5, None),
        encode(4, 6, None),
        encode(4, 2, Some(1.0 / 128.0)),
    ];
    let parsed: Vec<_> = stream
        .iter()
        .map(|d| Codestream::parse(d, Mode::Strict).unwrap())
        .collect();
    let req = DecodeRequest::new();
    let fresh: Vec<_> = stream
        .iter()
        .zip(&parsed)
        .map(|(d, cs)| Decoder::new().decode(cs, d, &req).unwrap())
        .collect();
    let mut decoder = Decoder::new();
    for (i, (d, cs)) in stream.iter().zip(&parsed).enumerate() {
        let before = CHAINS_SET_UP.get();
        assert_eq!(
            decoder.decode(cs, d, &req).unwrap(),
            fresh[i],
            "texture {i}"
        );
        let set_up = CHAINS_SET_UP.get() - before;
        // The first of three components sets each up; the first of four
        // the fourth's, its alpha, which the 9/7 takes in floating point
        // and the 5/3 in 16 bits.
        let expected = [3, 1, 0, 0, 0, 0, 1, 0][i];
        assert_eq!(set_up, expected, "chains set up for texture {i}");
    }
}

/// A viewer's stream of textures of five geometries, three and four
/// components of three sizes but one: the decoder keeps a layout of each
/// beside its tile's, so that once each has been decoded, each takes its
/// own again, the first among them, which four others followed; and each
/// decodes as on a fresh decoder.
#[test]
fn layouts_are_kept_for_five_geometries() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let encode = |w: u32, h: u32, channels: u8| {
        let pixels = busy_image(w, h, channels, w + h);
        let stride = w as usize * usize::from(channels);
        Encoder::new(EncodeParams::second_life())
            .encode(&ImageRef::new(&pixels, w, h, stride, channels))
            .unwrap()
    };
    let stream = [
        encode(32, 32, 3),
        encode(32, 32, 4),
        encode(48, 32, 3),
        encode(48, 32, 4),
        encode(32, 48, 3),
    ];
    let parsed: Vec<_> = stream
        .iter()
        .map(|d| Codestream::parse(d, Mode::Strict).unwrap())
        .collect();
    let req = DecodeRequest::new();
    let mut decoder = Decoder::new();
    let mut made = Vec::new();
    for (d, cs) in stream.iter().zip(&parsed) {
        decoder.decode(cs, d, &req).unwrap();
        made.push(decoder.tile.generation());
    }
    for (i, (d, cs)) in stream.iter().zip(&parsed).enumerate() {
        let image = decoder.decode(cs, d, &req).unwrap();
        assert_eq!(image, Decoder::new().decode(cs, d, &req).unwrap());
        assert_eq!(
            decoder.tile.generation(),
            made[i],
            "texture {i} made its layout anew"
        );
    }
}

/// A chain of no level, which hands a region of the lowest resolution out,
/// is set up anew for a texture whose region there is the same but whose
/// lowest resolution is wider: its subband does not lie as the one the
/// chain took.
#[test]
fn a_chain_is_set_up_anew_for_subbands_that_lie_otherwise() {
    use crate::pipeline::CHAINS_SET_UP;
    use crate::{EncodeParams, Encoder, ImageRef};

    let encode = |width: u32| {
        let pixels = busy_image(width, 16, 1, width);
        let params = EncodeParams::builder().levels(2).build().unwrap();
        Encoder::new(params)
            .encode(&ImageRef::new(&pixels, width, 16, width as usize, 1))
            .unwrap()
    };
    let (narrow, wide) = (encode(16), encode(24));
    let req = DecodeRequest::new().reduce(2).region(0, 0, 4, 4);
    let mut decoder = Decoder::new();
    for data in [&narrow, &wide, &narrow] {
        let cs = Codestream::parse(data, Mode::Strict).unwrap();
        let expected = Decoder::new().decode(&cs, data, &req).unwrap();
        let before = CHAINS_SET_UP.get();
        assert_eq!(decoder.decode(&cs, data, &req).unwrap(), expected);
        assert_eq!(CHAINS_SET_UP.get() - before, 1);
    }
}

/// A fresh layout that exceeds its limit cannot be repaired by throwing
/// away an earlier decode's storage and repeating the same decode.
#[test]
fn an_oversized_tile_layout_is_not_retried() {
    let warm = empty_tile(128, None);
    let next = empty_tile(256, None);
    let req = DecodeRequest::new();
    let mut decoder = Decoder::new();
    decoder
        .decode(
            &Codestream::parse(&warm, Mode::Lenient).unwrap(),
            &warm,
            &req,
        )
        .unwrap();
    let mut fresh = Decoder::new();
    fresh
        .decode(
            &Codestream::parse(&next, Mode::Lenient).unwrap(),
            &next,
            &req,
        )
        .unwrap();
    let limit = fresh.tile.layout_bytes() - 1;
    let cs = Codestream::parse(&next, Limits::default().max_layout_bytes(limit)).unwrap();
    let expected = Decoder::new().decode(&cs, &next, &req).unwrap_err();
    assert!(matches!(
        expected,
        Error::LimitExceeded {
            what: "layout bytes in a tile",
            ..
        }
    ));
    let mut attempts = 0;
    let result = decoder.cached(&req, |d, req| {
        attempts += 1;
        d.decode_image(&cs, &next, req)
    });
    assert_eq!(result.unwrap_err(), expected);
    assert_eq!(
        attempts, 1,
        "an intrinsically oversized layout cannot benefit from a retry"
    );
    // The decoder remains usable after the failed request.
    decoder
        .decode(
            &Codestream::parse(&warm, Mode::Lenient).unwrap(),
            &warm,
            &req,
        )
        .unwrap();
}

/// A late limit failure is retried without old buffers only where they
/// could account for the excess: a decode past the limit without them
/// keeps them and runs once.
#[test]
fn only_failures_old_buffers_cause_are_retried() {
    use super::{CachedDecode, CachedRequest};

    let limit = 1000;
    for (what, value, extra, retried) in [
        ("decoded bytes", 1200, 300, true),
        ("decoded bytes", 1300, 300, true),
        ("decoded bytes", 1301, 300, false),
        ("decoded bytes", 1200, 0, false),
        ("layout bytes in a tile", 1200, 500, false),
        ("layout bytes across tiles", 1200, 500, false),
    ] {
        let mut decoder = Decoder::new();
        decoder.cache = Some(CachedDecode {
            stream: None,
            request: CachedRequest::new(&DecodeRequest::new(), false),
            extra,
        });
        let failed: Result<(), Error> = Err(Error::LimitExceeded { what, value, limit });
        assert_eq!(
            decoder.retry_without_cache(&failed),
            retried,
            "{what} {value} with {extra} held"
        );
        assert_eq!(decoder.cache.is_none(), retried);
    }
    let mut decoder = Decoder::new();
    let failed: Result<(), Error> = Err(Error::LimitExceeded {
        what: "decoded bytes",
        value: 1200,
        limit,
    });
    assert!(!decoder.retry_without_cache(&failed));
}

/// A decoder keeps a decode's working-memory estimate for the next decode
/// of the same headers with the same request, and what it keeps is what it
/// would work out again.
mod kept_estimates {
    use std::fmt::Debug;

    use super::{InGroups, NoFewer, SmallBands, SpreadEvery, busy_image};
    use crate::decode::{Decoded, Image, ImageMut, PixelFormat, Planes, ScopedThreads};
    use crate::decoder::ESTIMATES_MADE;
    use crate::{
        Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Limits, Mode,
    };

    /// A Second Life texture of `width` by `height` busy pixels of
    /// `channels` channels, told apart from another of its size by `seed`.
    fn texture(width: u32, height: u32, channels: u8, seed: u32) -> Vec<u8> {
        let pixels = busy_image(width, height, channels, seed);
        let stride = width as usize * usize::from(channels);
        Encoder::new(EncodeParams::second_life())
            .encode(&ImageRef::new(&pixels, width, height, stride, channels))
            .unwrap()
    }

    fn parse(data: &[u8]) -> Codestream {
        Codestream::parse(data, Mode::Lenient).unwrap()
    }

    /// A decode of `data`, parsed as `cs`, into an image.
    fn image<'a>(
        cs: &'a Codestream,
        data: &'a [u8],
        req: &'a DecodeRequest<'a>,
    ) -> impl Fn(&mut Decoder) -> Result<Image, Error> + 'a {
        move |d| d.decode(cs, data, req)
    }

    /// A decode of `data`, parsed as `cs`, into a buffer of the size and
    /// format it gives, and the buffer.
    fn buffer<'a>(
        cs: &'a Codestream,
        data: &'a [u8],
        req: &'a DecodeRequest<'a>,
    ) -> impl Fn(&mut Decoder) -> (Result<Decoded, Error>, Vec<u8>) + 'a {
        move |d| {
            let shape = cs.decoded_shape(req).unwrap();
            let stride = shape.width as usize * shape.format.channels();
            let mut buf = vec![0u8; stride * shape.height as usize];
            let out = ImageMut::new(&mut buf, shape.width, shape.height, stride);
            (d.decode_into(cs, data, req, out), buf)
        }
    }

    /// A decode of `data`, parsed as `cs`, into planes.
    fn planes<'a>(
        cs: &'a Codestream,
        data: &'a [u8],
        req: &'a DecodeRequest<'a>,
    ) -> impl Fn(&mut Decoder) -> Result<Planes, Error> + 'a {
        move |d| d.decode_planes(cs, data, req)
    }

    /// Runs `decode` on `decoder`, checks that it gives what it gives on a
    /// fresh decoder, and gives whether `decoder` took the estimate it
    /// kept rather than work one out.
    fn kept<T: PartialEq + Debug>(
        decoder: &mut Decoder,
        decode: impl Fn(&mut Decoder) -> T,
    ) -> bool {
        let before = ESTIMATES_MADE.get();
        let got = decode(decoder);
        let kept = ESTIMATES_MADE.get() == before;
        assert_eq!(got, decode(&mut Decoder::new()));
        kept
    }

    /// Decodes of the same data, of prefixes of it parsed alone, of a
    /// prefix's parse with longer data, and of another texture whose main
    /// header is the same take the estimate kept; decodes of other headers
    /// or another request work one out. Each gives what it gives on a
    /// fresh decoder, into an image, into a buffer and into planes.
    #[test]
    fn a_kept_estimate_decodes_as_a_fresh_decoder() {
        let _spread = SpreadEvery::new();
        let a = texture(64, 64, 4, 1);
        let like_a = texture(64, 64, 4, 2);
        let b = texture(48, 32, 3, 3);
        assert_ne!(a, like_a);
        let (cs, like, other) = (parse(&a), parse(&like_a), parse(&b));
        let end = cs.estimate_end().expect("a texture's estimate is kept");
        assert_eq!(like.estimate_end(), Some(end));
        assert_eq!(a[..end], like_a[..end], "the textures' main headers differ");
        assert_ne!(other.estimate_end().map(|end| &b[..end]), Some(&a[..end]));

        let whole = DecodeRequest::new();
        let mut decoder = Decoder::new();
        assert!(!kept(&mut decoder, image(&cs, &a, &whole)));
        assert!(kept(&mut decoder, image(&cs, &a, &whole)));
        // Prefixes, each parsed alone, and then decoded with longer data.
        for len in [a.len() / 4, a.len() / 2, a.len() - 1] {
            let prefix = parse(&a[..len]);
            assert_eq!(prefix.estimate_end(), Some(end));
            assert!(kept(&mut decoder, image(&prefix, &a[..len], &whole)));
            assert!(kept(&mut decoder, image(&prefix, &a, &whole)));
        }
        // Another texture of the same main header, and one of another.
        assert!(kept(&mut decoder, image(&like, &like_a, &whole)));
        assert!(!kept(&mut decoder, image(&other, &b, &whole)));
        assert!(kept(&mut decoder, image(&other, &b, &whole)));

        // Every other request works its own out, and keeps it.
        let two = ScopedThreads::new(2);
        let three = ScopedThreads::new(3);
        let grouped = InGroups(ScopedThreads::new(3), 2);
        let requests = [
            DecodeRequest::new().reduce(1),
            DecodeRequest::new().reduce(2),
            DecodeRequest::new().region(3, 5, 40, 17),
            DecodeRequest::new().region(3, 5, 40, 17).reduce(1),
            DecodeRequest::new().components(0..3),
            DecodeRequest::new().components(3..4),
            DecodeRequest::new().fixed_point(false),
            DecodeRequest::new().format(PixelFormat::Rgba16),
            DecodeRequest::new().upsample(true),
            DecodeRequest::new().parallel_in(&two),
            DecodeRequest::new().parallel_in(&three),
            // As many threads, in groups: the decode may split a tile.
            DecodeRequest::new().parallel_in(&grouped),
            DecodeRequest::new().parallel_in(&grouped).reduce(1),
        ];
        for req in &requests {
            assert!(!kept(&mut decoder, image(&cs, &a, req)), "{req:?}");
            assert!(kept(&mut decoder, image(&cs, &a, req)), "{req:?}");
        }
        // Tiles split however few their rows, which the estimate counts.
        let small = SmallBands::new();
        let split = DecodeRequest::new().parallel_in(&grouped);
        assert!(!kept(&mut decoder, image(&cs, &a, &split)));
        assert!(kept(&mut decoder, image(&cs, &a, &split)));
        assert!(small.split() > 0);
        drop(small);

        // Into a buffer, as into an image of the decoder's own: a request
        // no decode made before works its own out.
        let fresh = DecodeRequest::new().parallel_in(&two).reduce(1);
        let threaded = &fresh;
        assert!(!kept(&mut decoder, image(&cs, &a, &whole)));
        assert!(kept(&mut decoder, buffer(&cs, &a, &whole)));
        assert!(!kept(&mut decoder, buffer(&cs, &a, threaded)));
        assert!(kept(&mut decoder, buffer(&cs, &a, threaded)));
        // Planes count no pixels, and work their own out.
        for req in [&whole, &requests[0], threaded] {
            assert!(!kept(&mut decoder, planes(&cs, &a, req)), "{req:?}");
            assert!(kept(&mut decoder, planes(&cs, &a, req)), "{req:?}");
        }
        // The pixels' shape is among the last eight kept, four decodes
        // of planes after it.
        assert!(kept(&mut decoder, image(&cs, &a, &whole)));
    }

    /// Textures of one shape whose main headers differ in their
    /// quantisation, as a viewer streams them, take the estimate kept for
    /// the shape, among the shapes of others decoded between, and it is
    /// what each would work out; a texture of another shape, or a decode of
    /// another request, works its own out.
    #[test]
    fn an_estimate_is_kept_for_textures_of_one_shape() {
        use crate::encoder::Quantisation;
        let stepped = |step: f64, seed: u32| {
            let pixels = busy_image(32, 32, 3, seed);
            let params = EncodeParams::second_life()
                .into_builder()
                .quantisation(Quantisation::new().step(step))
                .build()
                .unwrap();
            Encoder::new(params)
                .encode(&ImageRef::new(&pixels, 32, 32, 96, 3))
                .unwrap()
        };
        let (a, b) = (stepped(1.0 / 256.0, 5), stepped(1.0 / 64.0, 6));
        let (ca, cb) = (parse(&a), parse(&b));
        let (ea, eb) = (ca.estimate_end().unwrap(), cb.estimate_end().unwrap());
        assert_ne!(a[..ea], b[..eb], "the textures' main headers are the same");
        let others = [texture(32, 32, 4, 7), texture(48, 32, 3, 8)];
        let others = others.map(|o| (parse(&o), o));
        let whole = DecodeRequest::new();
        let mut decoder = Decoder::new();
        assert!(!kept(&mut decoder, image(&ca, &a, &whole)));
        for (cs, data) in &others {
            assert!(!kept(&mut decoder, image(cs, data, &whole)));
        }
        assert!(kept(&mut decoder, image(&cb, &b, &whole)));
        assert!(kept(&mut decoder, image(&ca, &a, &whole)));
        for (cs, data) in &others {
            assert!(kept(&mut decoder, image(cs, data, &whole)));
        }
        let reduced = DecodeRequest::new().reduce(1);
        assert!(!kept(&mut decoder, image(&cb, &b, &reduced)));
        assert!(kept(&mut decoder, image(&ca, &a, &reduced)));
    }

    /// A viewer's stream of textures of eight shapes, three and four
    /// components of four sizes: once each has been decoded, each takes the
    /// estimate kept for its shape, the first among them, which seven others
    /// followed.
    #[test]
    fn estimates_are_kept_for_eight_shapes() {
        let sizes = [(32, 32), (48, 32), (32, 48), (40, 40)];
        let stream: Vec<_> = sizes
            .iter()
            .flat_map(|&(w, h)| [3, 4].map(|channels| texture(w, h, channels, w + h)))
            .collect();
        let parsed: Vec<_> = stream.iter().map(|d| parse(d)).collect();
        let req = DecodeRequest::new().reduce(1);
        let mut decoder = Decoder::new();
        for (cs, data) in parsed.iter().zip(&stream) {
            assert!(!kept(&mut decoder, image(cs, data, &req)));
        }
        for (i, (cs, data)) in parsed.iter().zip(&stream).enumerate() {
            assert!(kept(&mut decoder, image(cs, data, &req)), "texture {i}");
        }
    }

    /// `data` with its first component's quantisation given again in its
    /// tile-part header, as a QCC marker segment of the main header's
    /// QCD body: the same parameters, but the tile's own.
    fn own_quantisation(data: &[u8]) -> Vec<u8> {
        let at = |code: [u8; 2]| data.windows(2).position(|w| w == code).unwrap();
        let qcd = at([0xFF, 0x5C]);
        let len = usize::from(u16::from_be_bytes([data[qcd + 2], data[qcd + 3]]));
        let mut body = vec![0];
        body.extend_from_slice(&data[qcd + 4..qcd + 2 + len]);
        let mut qcc = Vec::new();
        super::segment(&mut qcc, 0xFF5D, &body);
        let sot = at([0xFF, 0x90]);
        let mut out = data[..sot + 12].to_vec();
        let psot = u32::from_be_bytes(out[sot + 6..sot + 10].try_into().unwrap());
        if psot != 0 {
            let longer = psot + qcc.len() as u32;
            out[sot + 6..sot + 10].copy_from_slice(&longer.to_be_bytes());
        }
        out.extend_from_slice(&qcc);
        out.extend_from_slice(&data[sot + 12..]);
        out
    }

    /// Textures of one tile whose tile-part headers give its parameters,
    /// which their first bytes then do not, take the estimate kept for
    /// their shape, and it is what each would work out; the estimate kept
    /// for another's first bytes stays.
    #[test]
    fn an_estimate_is_kept_for_the_shape_of_a_tile_of_its_own_parameters() {
        use crate::encoder::Quantisation;
        let stepped = |step: f64, seed: u32| {
            let pixels = busy_image(32, 32, 3, seed);
            let params = EncodeParams::second_life()
                .into_builder()
                .quantisation(Quantisation::new().step(step))
                .build()
                .unwrap();
            let data = Encoder::new(params)
                .encode(&ImageRef::new(&pixels, 32, 32, 96, 3))
                .unwrap();
            own_quantisation(&data)
        };
        let (a, b) = (stepped(1.0 / 256.0, 5), stepped(1.0 / 64.0, 6));
        let (ca, cb) = (parse(&a), parse(&b));
        assert_eq!(
            ca.estimate_end(),
            None,
            "the tile's parameters are not its own"
        );
        assert_eq!(cb.estimate_end(), None);
        let other = texture(32, 32, 4, 7);
        let co = parse(&other);
        let whole = DecodeRequest::new();
        let mut decoder = Decoder::new();
        assert!(!kept(&mut decoder, image(&co, &other, &whole)));
        assert!(!kept(&mut decoder, image(&ca, &a, &whole)));
        assert!(kept(&mut decoder, image(&cb, &b, &whole)));
        assert!(kept(&mut decoder, image(&ca, &a, &whole)));
        assert!(decoder.estimate.made.is_some());
        assert_eq!(decoder.estimate.header, other[..co.estimate_end().unwrap()]);
        assert!(kept(&mut decoder, image(&co, &other, &whole)));
    }

    /// The estimate a decoder keeps is made for the codestream's mode and
    /// limits, and is forgotten where a decode fails: one of the same
    /// bytes parsed otherwise works its own out, and so does one after a
    /// decode of data that is not the data parsed.
    #[test]
    fn a_kept_estimate_is_of_one_mode_and_limits() {
        let a = texture(32, 32, 3, 4);
        let req = DecodeRequest::new();
        let lenient = parse(&a);
        let strict = Codestream::parse(&a, Mode::Strict).unwrap();
        let limits = Limits::default().max_decoded_bytes(1 << 24);
        let limited = Codestream::parse(&a, limits).unwrap();
        let mut decoder = Decoder::new();
        assert!(!kept(&mut decoder, image(&lenient, &a, &req)));
        assert!(!kept(&mut decoder, image(&strict, &a, &req)));
        assert!(kept(&mut decoder, image(&strict, &a, &req)));
        assert!(!kept(&mut decoder, image(&limited, &a, &req)));
        assert!(kept(&mut decoder, image(&limited, &a, &req)));
        // Data whose main header differs from the data parsed fails, and
        // the estimate made for its bytes, which is the parse's, is not
        // kept for a decode of its own parse.
        let end = limited.estimate_end().unwrap();
        let qcd = a[..end].windows(2).position(|w| w == [0xFF, 0x5C]).unwrap();
        let mut changed = a.clone();
        // The exponent of the first subband's step.
        changed[qcd + 5] ^= 1 << 3;
        let failed = decoder.decode(&limited, &changed, &req);
        assert_eq!(failed, Err(Error::DataMismatch));
        assert!(decoder.estimate.made.is_none());
        let own = Codestream::parse(&changed, limits).unwrap();
        assert!(!kept(&mut decoder, image(&own, &changed, &req)));
        assert!(kept(&mut decoder, image(&own, &changed, &req)));
    }

    /// The codestream of `data` parsed under a limit of `limit` decoded
    /// bytes.
    fn under(data: &[u8], limit: u64) -> Codestream {
        let limits = Limits::default().max_decoded_bytes(limit);
        Codestream::parse(data, limits).unwrap()
    }

    /// Whether `e` is a refusal for passing the limit on decoded bytes.
    fn over(e: &Error) -> bool {
        matches!(e, Error::LimitExceeded { what, .. } if *what == "decoded bytes")
    }

    /// The least limit under which `passes` says a decode passes, from
    /// `lo` up.
    fn least(mut lo: u64, passes: impl Fn(u64) -> bool) -> u64 {
        let mut hi = 1u64 << 30;
        assert!(passes(hi));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if passes(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    }

    /// A limit just under what a decode needs refuses it on a kept
    /// estimate as on a fresh decoder, and the limit it needs passes it on
    /// either. On one thread a decode is refused before it decodes, so no
    /// decode of the same headers and request passes a limit that refuses
    /// another: the estimate is kept as such a decode keeps it. The decode
    /// that passes, whose budget lets the kept storage go, keeps the
    /// estimate it took for the next, and the one refused forgets it.
    #[test]
    fn a_kept_estimate_meets_the_limit_as_a_fresh_one() {
        let a = texture(64, 64, 4, 5);
        let req = DecodeRequest::new();
        let needed = least(0, |limit| {
            Decoder::new().decode(&under(&a, limit), &a, &req).is_ok()
        });
        for limit in [needed - 1, needed] {
            let cs = under(&a, limit);
            let fresh = Decoder::new().decode(&cs, &a, &req);
            assert_eq!(fresh.is_ok(), limit == needed);
            assert!(fresh.as_ref().err().is_none_or(over), "{fresh:?}");
            let mut decoder = Decoder::new();
            let (_, made) = decoder.estimated_line_bytes(&cs, &a, &req, true);
            decoder.keep_estimate(&a, made.as_ref());
            let before = ESTIMATES_MADE.get();
            assert_eq!(decoder.decode(&cs, &a, &req), fresh, "under {limit}");
            assert_eq!(ESTIMATES_MADE.get(), before, "the estimate was not kept");
            assert_eq!(decoder.estimate.made.is_some(), fresh.is_ok());
            if fresh.is_ok() {
                assert!(kept(&mut decoder, image(&cs, &a, &req)));
            }
        }
    }

    /// Spread over threads, each thread counts a copy of the largest
    /// code-block's codewords as it decodes, and a prefix holds fewer of
    /// them: its decode passes limits that refuse the whole texture's. The
    /// whole texture's decode then takes the estimate the prefix's kept,
    /// and is refused or passed as on a decoder that decoded the prefix and
    /// forgot its estimate. Limits about the least each decode needs alone
    /// are tried: a decode past its budget in old buffers may pass where
    /// one under it fails. The prefix is a sixteenth of the texture, so
    /// that the two need limits far enough apart for the decode on a kept
    /// estimate to be refused, whatever the bytes a decoder's state takes.
    #[test]
    fn a_kept_estimate_meets_a_later_limit_as_one_worked_out() {
        let _spread = SpreadEvery::new();
        let _refused = NoFewer::new();
        let a = texture(64, 64, 4, 5);
        let prefix = &a[..a.len() / 16];
        let threads = ScopedThreads::new(2);
        let req = DecodeRequest::new().parallel_in(&threads);
        let alone = |data: &[u8], limit: u64| {
            Decoder::new()
                .decode(&under(data, limit), data, &req)
                .is_ok()
        };
        let short = least(0, |limit| alone(prefix, limit));
        let whole = least(0, |limit| alone(&a, limit));
        // The whole texture's decode after the prefix's, and whether it
        // took the prefix's estimate.
        let after_prefix = |limit: u64, forget: bool| {
            let mut decoder = Decoder::new();
            decoder.decode(&under(prefix, limit), prefix, &req).unwrap();
            if forget {
                decoder.estimate.made = None;
            }
            let before = ESTIMATES_MADE.get();
            let image = decoder.decode(&under(&a, limit), &a, &req);
            (image, ESTIMATES_MADE.get() == before)
        };
        let (mut refused, mut passed) = (false, false);
        for limit in [short, short + 1, whole - 1, whole, 1 << 30] {
            if !alone(prefix, limit) {
                continue;
            }
            let (image, kept) = after_prefix(limit, false);
            assert_eq!(image, after_prefix(limit, true).0, "under {limit}");
            match &image {
                Ok(_) => passed = true,
                Err(e) => {
                    assert!(over(e), "{e:?}");
                    refused |= kept;
                }
            }
        }
        assert!(refused, "no decode on a kept estimate was refused");
        assert!(passed);
    }

    /// A decode allocates nothing for the estimate it keeps once the
    /// storage for the longest header has grown: another texture's header
    /// is taken into the same storage.
    #[test]
    fn a_kept_estimate_reuses_its_storage() {
        let a = texture(64, 64, 4, 6);
        let b = texture(32, 16, 1, 7);
        let (cs, other) = (parse(&a), parse(&b));
        let req = DecodeRequest::new();
        let mut decoder = Decoder::new();
        decoder.decode(&cs, &a, &req).unwrap();
        decoder.decode(&other, &b, &req).unwrap();
        let header = decoder.estimate.header.as_ptr();
        let capacity = decoder.estimate.header.capacity();
        for _ in 0..3 {
            decoder.decode(&cs, &a, &req).unwrap();
            decoder.decode(&other, &b, &req).unwrap();
        }
        assert_eq!(decoder.estimate.header.as_ptr(), header);
        assert_eq!(decoder.estimate.header.capacity(), capacity);
        assert_eq!(decoder.estimate.header, b[..other.estimate_end().unwrap()]);
    }

    /// Data that is not the data parsed is refused with
    /// [`Error::DataMismatch`] by a decoder that kept an estimate for the
    /// headers the data begins with, into pixels or into a buffer, before
    /// the estimate is taken, and the decoder then decodes as before. The
    /// codestream is another texture's whose headers are as long, of
    /// another size.
    #[test]
    fn data_not_parsed_is_refused_before_a_kept_estimate_is_taken() {
        let encode = |size: u32| {
            let pixels = busy_image(size, size, 3, size);
            let params = EncodeParams::second_life()
                .into_builder()
                .levels(5)
                .build()
                .unwrap();
            let stride = (size * 3) as usize;
            Encoder::new(params)
                .encode(&ImageRef::new(&pixels, size, size, stride, 3))
                .unwrap()
        };
        let (a, b) = (encode(256), encode(512));
        let (cs, other) = (parse(&a), parse(&b));
        assert!(cs.estimate_end().is_some());
        assert_eq!(cs.estimate_end(), other.estimate_end());
        let req = DecodeRequest::new();
        let mut decoder = Decoder::new();
        let want = decoder.decode(&cs, &a, &req).unwrap();
        assert!(decoder.estimate.made.is_some());
        let refused = decoder.decode(&other, &a, &req).map(|_| ());
        assert_eq!(refused, Err(Error::DataMismatch));
        decoder.decode(&cs, &a, &req).unwrap();
        let mut buf = vec![0u8; 512 * 512 * 3];
        let out = ImageMut::new(&mut buf, 512, 512, 512 * 3);
        let refused = decoder.decode_into(&other, &a, &req, out).map(|_| ());
        assert_eq!(refused, Err(Error::DataMismatch));
        assert_eq!(decoder.decode(&cs, &a, &req).unwrap(), want);
    }
}

/// Cancellation while a worker holds an unfinished block releases every
/// job, and the same decoder can decode again once the flag is lowered.
#[test]
fn threaded_cancellation_after_worker_progress_allows_reuse() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use crate::{
        EncodeParams, Encoder, ImageRef,
        decode::{Executor, ScopedThreads},
    };

    const TIMEOUT: Duration = Duration::from_secs(10);

    struct AfterWorker(Mutex<mpsc::Receiver<()>>);

    impl Executor for AfterWorker {
        fn threads(&self) -> usize {
            2
        }

        fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
            assert_eq!(count, 2);
            std::thread::scope(|scope| {
                scope.spawn(|| job(1));
                self.0.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                job(0);
            });
        }
    }

    let side = 128;
    let pixels = busy_image(side, side, 1, 37);
    let bytes = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .code_blocks(16, 16)
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, side, side, side as usize, 1))
    .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let (progress, progressed) = mpsc::channel();
    let (running, started) = mpsc::channel();
    let (resume, resumed) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let worker_cancel = std::sync::Arc::clone(&cancel);
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| {
            let mut decoder = Decoder::new();
            let resumed = Mutex::new(resumed);
            let once = AtomicBool::new(false);
            decoder.ahead.worker_block_done = Some(Box::new(move || {
                if !once.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    progress.send(()).unwrap();
                    resumed.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                }
            }));
            decoder.ahead.transform_started = Some(Box::new(move || {
                running.send(()).unwrap();
            }));
            // The worker has decoded a block and claimed the next before
            // the transform starts, so the latter cannot finish first.
            let executor = AfterWorker(Mutex::new(progressed));
            let request = DecodeRequest::new()
                .cancel(&worker_cancel)
                .parallel_in(&executor);
            assert_eq!(decoder.decode(&cs, &bytes, &request), Err(Error::Cancelled));

            decoder.ahead.worker_block_done = None;
            decoder.ahead.transform_started = None;
            worker_cancel.store(false, std::sync::atomic::Ordering::Relaxed);
            let threads = ScopedThreads::new(2);
            let request = DecodeRequest::new()
                .cancel(&worker_cancel)
                .parallel_in(&threads);
            let image = decoder.decode(&cs, &bytes, &request).unwrap();
            assert_eq!(image.as_u8().unwrap(), pixels);
        });
        finished.send(result).unwrap();
    });
    // The transform has entered its scheduler after real worker progress.
    // The worker is still holding the next block until this thread resumes it.
    started
        .recv_timeout(TIMEOUT)
        .expect("transform did not start");
    assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    resume.send(()).unwrap();
    if let Err(panic) = done.recv_timeout(TIMEOUT).expect("cancelled decode hung") {
        std::panic::resume_unwind(panic);
    }
}

/// `codestream` in a JP2 file whose header box holds an image header for
/// `components` and then `boxes`, each a type and its contents.
fn jp2_file(codestream: &[u8], components: u16, boxes: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let boxed = |kind: &[u8; 4], contents: &[u8]| {
        let mut b = ((contents.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(contents);
        b
    };
    let mut ihdr = [0, 0, 0, 8, 0, 0, 0, 8, 0, 0, 7, 7, 0, 0];
    ihdr[8..10].copy_from_slice(&components.to_be_bytes());
    let mut jp2h = boxed(b"ihdr", &ihdr);
    for (kind, contents) in boxes {
        jp2h.extend(boxed(kind, contents));
    }
    let mut f = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    f.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
    f.extend(boxed(b"jp2h", &jp2h));
    f.extend(boxed(b"jp2c", codestream));
    f
}

/// An 8x8 image of `channels` channels, coded losslessly.
fn lossless(px: &[u8], channels: u8) -> Vec<u8> {
    use crate::{EncodeParams, Encoder, ImageRef, encode::Content};
    let params = EncodeParams::second_life()
        .into_builder()
        .reversible(true)
        .content(Content::Data)
        .build()
        .unwrap();
    let image = ImageRef::new(px, 8, 8, 8 * usize::from(channels), channels);
    Encoder::new(params).encode(&image).unwrap()
}

/// A component mapping with a missing component or palette column must
/// produce a warning. Pixel decoding and `decoded_shape` reject the
/// mapping. Plane decoding and requests that select components bypass
/// channel mapping and return the components.
#[test]
fn a_component_mapping_past_the_file_is_refused_where_it_applies() {
    let px = busy_image(8, 8, 1, 7);
    let cs = lossless(&px, 1);
    // Four entries of two 8-bit columns.
    let pclr = vec![0, 4, 2, 7, 7, 0, 255, 80, 170, 170, 80, 255, 0];
    let colr = vec![1, 0, 0, 0, 0, 0, 17];
    let cmap = |entries: [(u16, u8); 2]| {
        let mut b = Vec::new();
        for (component, column) in entries {
            b.extend_from_slice(&component.to_be_bytes());
            b.extend_from_slice(&[1, column]);
        }
        b
    };
    // Grey, then a channel of no type, which T.800 I.5.3.6 has the file
    // define.
    let cdef = vec![0, 2, 0, 0, 0, 0, 0, 1, 0, 1, 255, 255, 255, 255];
    let file = |entries| {
        let boxes = [
            (b"colr", colr.clone()),
            (b"pclr", pclr.clone()),
            (b"cmap", cmap(entries)),
            (b"cdef", cdef.clone()),
        ];
        jp2_file(&cs, 1, &boxes)
    };
    let pixels = DecodeRequest::new();
    let good = file([(0, 0), (0, 1)]);
    let parsed = Codestream::parse(&good, Mode::Strict).unwrap();
    assert_eq!(
        parsed.decoded_shape(&pixels).unwrap().format,
        PixelFormat::GrayAlpha8
    );
    Decoder::new().decode(&parsed, &good, &pixels).unwrap();

    for (entries, what) in [
        ([(1, 0), (0, 1)], "JP2 component mapping"),
        ([(0, 0), (0, 2)], "JP2 palette column"),
    ] {
        let f = file(entries);
        assert!(
            matches!(
                Codestream::parse(&f, Mode::Strict),
                Err(Error::Strict(Warning::InvalidBox { kind, .. })) if kind == *b"cmap"
            ),
            "{what}"
        );
        let parsed = Codestream::parse(&f, Mode::Lenient).unwrap();
        assert!(
            parsed
                .warnings()
                .iter()
                .any(|w| matches!(w, Warning::InvalidBox { kind, .. } if *kind == *b"cmap")),
            "{what}: {:?}",
            parsed.warnings()
        );
        let refused = Error::Invalid { what, offset: 0 };
        assert_eq!(parsed.decoded_shape(&pixels).unwrap_err(), refused);
        let mut d = Decoder::new();
        assert_eq!(d.decode(&parsed, &f, &pixels).unwrap_err(), refused);
        let planes = d.decode_planes(&parsed, &f, &pixels).unwrap();
        assert_eq!(planes.planes().len(), 1, "{what}");
        let named = DecodeRequest::new().components(0..1);
        assert_eq!(d.decode(&parsed, &f, &named).unwrap().as_u8().unwrap(), px);
    }
}

/// One grey channel the channel definitions make red, green and blue
/// (T.800 I.5.3.6 lets a channel have several descriptions) decodes as
/// RGB, each colour the channel's samples, with or without sRGB.
#[test]
fn a_channel_defined_as_three_colours_gives_each() {
    let px = busy_image(8, 8, 1, 5);
    let cs = lossless(&px, 1);
    let mut cdef = vec![0, 3];
    for association in 1u16..=3 {
        for v in [0, 0, association] {
            cdef.extend_from_slice(&v.to_be_bytes());
        }
    }
    let f = jp2_file(
        &cs,
        1,
        &[(b"colr", vec![1, 0, 0, 0, 0, 0, 16]), (b"cdef", cdef)],
    );
    let parsed = Codestream::parse(&f, Mode::Strict).unwrap();
    assert!(parsed.warnings().is_empty(), "{:?}", parsed.warnings());
    let rgb: Vec<u8> = px.iter().flat_map(|&v| [v; 3]).collect();
    let mut decoder = Decoder::new();
    for req in [DecodeRequest::new(), DecodeRequest::new().srgb(true)] {
        assert_eq!(
            parsed.decoded_shape(&req).unwrap().format,
            PixelFormat::Rgb8
        );
        let image = decoder.decode(&parsed, &f, &req).unwrap();
        assert_eq!(image.as_u8().unwrap(), rgb);
    }
}

/// sYCC channels, put in the colour order the channel definitions give and
/// with opacity after them, convert to sRGB; the opacity is left as it is.
#[test]
fn srgb_converts_a_jp2_files_channels() {
    let px = busy_image(8, 8, 4, 3);
    let cs = lossless(&px, 4);
    // The codestream holds opacity, Cr, Cb and Y.
    let mut cdef = vec![0, 4];
    for (channel, kind, association) in [(0u16, 1u16, 0u16), (1, 0, 3), (2, 0, 2), (3, 0, 1)] {
        for v in [channel, kind, association] {
            cdef.extend_from_slice(&v.to_be_bytes());
        }
    }
    let f = jp2_file(
        &cs,
        4,
        &[(b"colr", vec![1, 0, 0, 0, 0, 0, 18]), (b"cdef", cdef)],
    );
    let parsed = Codestream::parse(&f, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let plain = decoder.decode(&parsed, &f, &DecodeRequest::new()).unwrap();
    let req = DecodeRequest::new().srgb(true);
    let image = decoder.decode(&parsed, &f, &req).unwrap();
    assert_eq!(image.format(), PixelFormat::Rgba8);
    assert_eq!(
        parsed.decoded_shape(&req).unwrap().format,
        PixelFormat::Rgba8
    );
    let ycc = plain.as_u8().unwrap();
    let rgb = image.as_u8().unwrap();
    for (a, b) in ycc.chunks(4).zip(rgb.chunks(4)) {
        let (y, cb, cr) = (
            f64::from(a[0]),
            f64::from(a[1]) - 128.0,
            f64::from(a[2]) - 128.0,
        );
        let want = [
            y + 1.402 * cr,
            y - 0.344_136 * cb - 0.714_136 * cr,
            y + 1.772 * cb,
        ];
        for (w, &got) in want.iter().zip(&b[..3]) {
            assert!((w.clamp(0.0, 255.0) - f64::from(got)).abs() <= 0.5 + 1e-3);
        }
        assert_eq!(a[3], b[3]);
    }
    // The same into a caller's buffer, at 16 bits.
    let req = req.format(PixelFormat::Rgba16);
    let mut buf = vec![0u16; 8 * 8 * 4];
    let out = ImageMut::new_u16(&mut buf, 8, 8, 32);
    decoder.decode_into(&parsed, &f, &req, out).unwrap();
    for (&wide, &narrow) in buf.iter().zip(rgb) {
        assert!((i32::from(wide) - i32::from(narrow) * 257).abs() <= 128);
    }
}

/// A monochrome ICC profile converts grey through its curve; a profile
/// outside the restricted set, or one damaged, fails the decode before
/// anything is decoded, and only where sRGB is asked for.
#[test]
fn srgb_applies_a_monochrome_profile() {
    let px = busy_image(8, 8, 1, 5);
    let cs = lossless(&px, 1);
    let mut profile = vec![0u8; 128];
    profile[12..16].copy_from_slice(b"scnr");
    profile[16..20].copy_from_slice(b"GRAY");
    profile[20..24].copy_from_slice(b"XYZ ");
    profile.extend_from_slice(&1u32.to_be_bytes());
    profile.extend_from_slice(b"kTRC");
    profile.extend_from_slice(&144u32.to_be_bytes());
    profile.extend_from_slice(&14u32.to_be_bytes());
    // A gamma of 1.8 (461 / 256).
    profile.extend_from_slice(b"curv\0\0\0\0\0\0\0\x01\x01\xCD");
    let size = profile.len() as u32;
    profile[..4].copy_from_slice(&size.to_be_bytes());
    let mut colr = vec![2, 0, 0];
    colr.extend_from_slice(&profile);
    let f = jp2_file(&cs, 1, &[(b"colr", colr.clone())]);
    let parsed = Codestream::parse(&f, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let image = decoder
        .decode(&parsed, &f, &DecodeRequest::new().srgb(true))
        .unwrap();
    assert_eq!(image.format(), PixelFormat::Gray8);
    for (&v, &got) in px.iter().zip(image.as_u8().unwrap()) {
        let linear = (f64::from(v) / 255.0).powf(461.0 / 256.0);
        let want = crate::colour::encode_srgb(linear) * 255.0;
        assert_eq!(f64::from(got), want.round(), "{v}");
    }
    // A printer profile, which strict mode refuses (T.800 Table I.9).
    let mut printer = colr.clone();
    printer[3 + 12..3 + 16].copy_from_slice(b"prtr");
    let f = jp2_file(&cs, 1, &[(b"colr", printer)]);
    let parsed = Codestream::parse(&f, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().srgb(true);
    assert!(matches!(
        parsed.decoded_shape(&req),
        Err(Error::Unsupported(_))
    ));
    decoder.decode(&parsed, &f, &DecodeRequest::new()).unwrap();
    // A profile cut short, which strict mode refuses too.
    let f = jp2_file(&cs, 1, &[(b"colr", colr[..100].to_vec())]);
    let parsed = Codestream::parse(&f, Mode::Lenient).unwrap();
    assert!(matches!(
        decoder.decode(&parsed, &f, &req),
        Err(Error::Invalid {
            what: "ICC profile",
            ..
        })
    ));
}

/// sRGB is refused with components named, which turn the channels off,
/// and by decode_planes, whose planes are components.
#[test]
fn srgb_needs_the_channels() {
    let cs = lossless(&busy_image(8, 8, 3, 1), 3);
    let parsed = Codestream::parse(&cs, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let named = DecodeRequest::new().srgb(true).components(0..3);
    assert!(matches!(
        decoder.decode(&parsed, &cs, &named),
        Err(Error::InvalidRequest(_))
    ));
    parsed.decoded_shape(&named).unwrap_err();
    assert!(matches!(
        decoder.decode_planes(&parsed, &cs, &DecodeRequest::new().srgb(true)),
        Err(Error::InvalidRequest(_))
    ));
    // sYCC needs three channels, which a file of one does not have, and
    // which strict mode refuses (T.800 I.5.3.6): the shape of a lenient
    // parse says so before anything is decoded.
    let grey = lossless(&busy_image(8, 8, 1, 1), 1);
    let f = jp2_file(&grey, 1, &[(b"colr", vec![1, 0, 0, 0, 0, 0, 18])]);
    Codestream::parse(&f, Mode::Strict).unwrap_err();
    let short = Codestream::parse(&f, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().srgb(true);
    let missing = Err(Error::Invalid {
        what: "JP2 colour channels",
        offset: 0,
    });
    assert_eq!(short.decoded_shape(&req).map(|_| ()), missing);
    assert_eq!(decoder.decode(&short, &f, &req).map(|_| ()), missing);
    // A raw codestream says nothing of its colours, which are left as
    // they are.
    let plain = decoder.decode(&parsed, &cs, &DecodeRequest::new()).unwrap();
    let srgb = decoder
        .decode(&parsed, &cs, &DecodeRequest::new().srgb(true))
        .unwrap();
    assert_eq!(plain.as_u8(), srgb.as_u8());
}

/// Components subsampled on the grid upsample to the image's size, each
/// pixel taking the sample at or before it, for pixels, planes and regions
/// alike; without upsampling, interleaving them is refused.
#[test]
fn subsampled_components_upsample_to_the_image() {
    // Two components over 1..8 by 1..8, the second subsampled 2 by 2: its
    // samples lie at even places, the first at 2 on the grid.
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 1, 1, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 2, 7, 1, 1, 7, 2, 2]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[2 << 5, 9 << 3, 9 << 3, 9 << 3, 9 << 3]);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    assert!(matches!(
        decoder.decode(&cs, &b, &DecodeRequest::new()),
        Err(Error::InvalidRequest(_))
    ));
    let req = DecodeRequest::new().upsample(true);
    let image = decoder.decode(&cs, &b, &req).unwrap();
    assert_eq!((image.width(), image.height()), (7, 7));
    assert_eq!(image.format(), PixelFormat::GrayAlpha8);
    let planes = decoder.decode_planes(&cs, &b, &req).unwrap();
    for p in planes.planes() {
        assert_eq!((p.width(), p.height(), p.origin()), (7, 7, (1, 1)));
    }
    // A pixel between the second component's samples, which the region
    // alone does not hold, takes the one before it.
    let one = DecodeRequest::new().upsample(true).region(2, 2, 1, 1);
    let planes = decoder.decode_planes(&cs, &b, &one).unwrap();
    assert!(
        planes
            .planes()
            .iter()
            .all(|p| (p.width(), p.height()) == (1, 1))
    );
    assert_eq!(cs.decoded_shape(&one).unwrap().width, 1);
}

/// An image of three components over 13 by 11 grid points from (3, 2),
/// the second at every other point each way and the third at every other
/// point across, coded exactly with `offsets` as their registration.
/// Upsampled, each pixel repeats the sample at or before it whatever the
/// offsets; interpolated, it is the blend of the four samples about it,
/// each placed by its component's offset against the first's: for planes,
/// and for regions at full and at half resolution, which hold what the
/// whole does there. Pixels, which take the planes' rows as they are
/// upsampled, hold what the planes do: in an image or a caller's buffer,
/// rows flipped or not, whole or a region.
#[test]
fn interpolated_components_blend_the_samples_about_each_pixel() {
    use crate::{
        EncodeParams, Encoder,
        decode::Plane,
        encode::{PlanarImage, PlaneRef},
    };

    let (x0, y0, width, height) = (3u32, 2u32, 13u32, 11u32);
    let subs = [(1u32, 1u32), (2, 2), (2, 1)];
    let size = |d: u32, from: u32, len: u32| (from + len).div_ceil(d) - from.div_ceil(d);
    let samples: Vec<Vec<u8>> = subs
        .iter()
        .zip(1..)
        .map(|(&(dx, dy), seed)| busy_image(size(dx, x0, width), size(dy, y0, height), 1, seed))
        .collect();
    let coded = |offsets: &[(u16, u16)]| {
        let comps: Vec<_> = samples
            .iter()
            .zip(subs)
            .map(|(s, (dx, dy))| {
                let w = size(dx, x0, width);
                PlaneRef::new(&**s, w, size(dy, y0, height), w as usize)
                    .subsampling(dx as u8, dy as u8)
            })
            .collect();
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(2)
            .registration(offsets)
            .build()
            .unwrap();
        Encoder::new(params)
            .encode(&PlanarImage::new(width, height, &comps).offset(x0, y0))
            .unwrap()
    };
    // The blend at grid point (x, y) of a component's samples, `dx` and
    // `dy` points apart and lying `on` 256ths of that past where the grid
    // numbers them: exact, and rounded once.
    let blend = |plane: &Plane, (dx, dy): (u32, u32), on: (i64, i64), x: u32, y: u32| {
        let (px, py) = plane.origin();
        let at = |i: i64, j: i64| {
            let col = (i - i64::from(px)).clamp(0, i64::from(plane.width()) - 1);
            let row = (j - i64::from(py)).clamp(0, i64::from(plane.height()) - 1);
            plane.get(col as u32, row as u32)
        };
        let (qx, qy) = (
            i64::from(x) * 256 / i64::from(dx) - on.0,
            i64::from(y) * 256 / i64::from(dy) - on.1,
        );
        let (i, wx, j, wy) = (
            qx.div_euclid(256),
            qx.rem_euclid(256),
            qy.div_euclid(256),
            qy.rem_euclid(256),
        );
        let sum = (at(i, j) * (256 - wx) + at(i + 1, j) * wx) * (256 - wy)
            + (at(i, j + 1) * (256 - wx) + at(i + 1, j + 1) * wx) * wy;
        (2 * sum + (1 << 16)).div_euclid(2 << 16)
    };
    let mut decoder = Decoder::new();
    let cases: [&[(u16, u16)]; 3] = [
        &[],
        // Centred among the first component's samples, as the chroma of
        // most 4:2:0 pictures is, and a whole point on.
        &[(0, 0), (1 << 14, 1 << 14), (1 << 15, 0)],
        // The first component itself half a point on: the others are
        // placed against it, and its own samples are the pixels.
        &[(1 << 15, 0), (3 << 14, 1 << 14), (1 << 14, 0)],
    ];
    for offsets in cases {
        let bytes = coded(offsets);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.registration(), offsets);
        let own = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        for (p, s) in own.planes().iter().zip(&samples) {
            let held: Vec<i64> = s.iter().map(|&v| i64::from(v)).collect();
            assert_eq!(integers(p.samples()), held);
        }
        // Each component's offset against the first's, in 256ths of its
        // own separation.
        let first = offsets.first().copied().unwrap_or_default();
        let on = |c: usize| {
            let (own, (dx, dy)) = (offsets.get(c).copied().unwrap_or_default(), subs[c]);
            let along = |own: u16, d: u32, first: u16| {
                (i64::from(own) * i64::from(d) - i64::from(first)) / (256 * i64::from(d))
            };
            (along(own.0, dx, first.0), along(own.1, dy, first.1))
        };
        let repeat = DecodeRequest::new().upsample(true);
        let smooth = repeat.clone().interpolate(true);
        let repeated = decoder.decode_planes(&cs, &bytes, &repeat).unwrap();
        let blended = decoder.decode_planes(&cs, &bytes, &smooth).unwrap();
        for (c, &(dx, dy)) in subs.iter().enumerate() {
            let (p, r, b) = (
                &own.planes()[c],
                &repeated.planes()[c],
                &blended.planes()[c],
            );
            for plane in [r, b] {
                let shape = (plane.width(), plane.height(), plane.origin());
                assert_eq!(shape, (width, height, (x0, y0)));
            }
            for y in y0..y0 + height {
                for x in x0..x0 + width {
                    let at = (x - x0, y - y0);
                    let before = blend(p, (dx, dy), (0, 0), x - x % dx, y - y % dy);
                    assert_eq!(r.get(at.0, at.1), before, "{c} {x} {y}");
                    let want = blend(p, (dx, dy), on(c), x, y);
                    assert_eq!(b.get(at.0, at.1), want, "{offsets:?} {c} {x} {y}");
                }
            }
        }
        // The first component's samples are the pixels, whatever its own
        // offset.
        assert_eq!(blended.planes()[0].samples(), own.planes()[0].samples());
        // Pixels hold the planes: in a decode's own image, rows flipped
        // or not, and in a caller's buffer whose rows are spaced past
        // their width.
        for (req, planes) in [(&repeat, &repeated), (&smooth, &blended)] {
            let want = interleaved(planes.planes());
            let image = decoder.decode(&cs, &bytes, req).unwrap();
            assert_eq!((image.width(), image.height()), (width, height));
            assert_eq!(image.as_u8().unwrap(), want);
            let row = width as usize * 3;
            let flip = req.clone().flip_rows(true);
            let flipped = decoder.decode(&cs, &bytes, &flip).unwrap();
            let rows: Vec<&[u8]> = want.chunks(row).rev().collect();
            assert_eq!(flipped.as_u8().unwrap(), rows.concat());
            let stride = row + 5;
            let mut buf = vec![0xAA; stride * (height as usize - 1) + row];
            let out = ImageMut::new(&mut buf, width, height, stride);
            decoder.decode_into(&cs, &bytes, req, out).unwrap();
            for (y, line) in want.chunks(row).enumerate() {
                assert_eq!(&buf[y * stride..][..row], line, "{offsets:?} {y}");
                // The bytes between rows are the caller's still.
                assert!(buf[y * stride + row..].iter().take(5).all(|&b| b == 0xAA));
            }
        }
        // A region's planes are the whole's there, at either resolution.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        };
        for req in [&repeat, &smooth] {
            for reduce in [0, 1] {
                let whole = req.clone().reduce(reduce);
                let all = decoder.decode_planes(&cs, &bytes, &whole).unwrap();
                let (w, h) = (all.planes()[0].width(), all.planes()[0].height());
                for _ in 0..48 {
                    let (rx, ry) = (next() % w, next() % h);
                    let (rw, rh) = (1 + next() % (w - rx), 1 + next() % (h - ry));
                    let part = whole.clone().region(rx, ry, rw, rh);
                    let shape = cs.decoded_shape(&part).unwrap();
                    assert_eq!((shape.width, shape.height), (rw, rh));
                    let planes = decoder.decode_planes(&cs, &bytes, &part).unwrap();
                    let image = decoder.decode(&cs, &bytes, &part).unwrap();
                    assert_eq!(image.as_u8().unwrap(), interleaved(planes.planes()));
                    for (p, a) in planes.planes().iter().zip(all.planes()) {
                        assert_eq!((p.width(), p.height()), (rw, rh));
                        for y in 0..rh {
                            for x in 0..rw {
                                let want = a.get(rx + x, ry + y);
                                let place = (reduce, rx, ry, rw, rh, x, y);
                                assert_eq!(p.get(x, y), want, "{offsets:?} {place:?}");
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Components a sample to every grid point, 8 bits each, whose lines
/// would go straight into pixels, are interpolated all the same where
/// their registration places them between the first's: the pixels hold
/// what the planes do, whole and for a region, which is the size asked
/// for.
#[test]
fn offset_components_at_every_point_are_interpolated_into_pixels() {
    use crate::{
        EncodeParams, Encoder,
        encode::{PlanarImage, PlaneRef},
    };

    let (width, height) = (24u32, 20u32);
    let samples: Vec<Vec<u8>> = (1..=3).map(|s| busy_image(width, height, 1, s)).collect();
    let comps: Vec<_> = samples
        .iter()
        .map(|s| PlaneRef::new(&**s, width, height, width as usize))
        .collect();
    let offsets = [(0, 0), (1 << 15, 0), (1 << 14, 3 << 14)];
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .registration(&offsets)
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(width, height, &comps))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.registration(), offsets);
    let mut decoder = Decoder::new();
    let smooth = DecodeRequest::new().upsample(true).interpolate(true);
    let planes = decoder.decode_planes(&cs, &bytes, &smooth).unwrap();
    // The second and third components lie between the first's samples.
    for (c, s) in samples.iter().enumerate() {
        let held: Vec<i64> = s.iter().map(|&v| i64::from(v)).collect();
        assert_eq!(integers(planes.planes()[c].samples()) == held, c == 0);
    }
    let image = decoder.decode(&cs, &bytes, &smooth).unwrap();
    assert_eq!(image.as_u8().unwrap(), interleaved(planes.planes()));
    let part = smooth.clone().region(5, 4, 9, 7);
    let shape = cs.decoded_shape(&part).unwrap();
    assert_eq!((shape.width, shape.height), (9, 7));
    let image = decoder.decode(&cs, &bytes, &part).unwrap();
    assert_eq!((image.width(), image.height()), (9, 7));
    let row = width as usize * 3;
    let whole = interleaved(planes.planes());
    let want: Vec<u8> = (4..11)
        .flat_map(|y| whole[y * row + 5 * 3..y * row + 14 * 3].iter().copied())
        .collect();
    assert_eq!(image.as_u8().unwrap(), want);
    // Repeated, no sample is moved.
    let repeat = DecodeRequest::new().upsample(true);
    let image = decoder.decode(&cs, &bytes, &repeat).unwrap();
    let own: Vec<u8> = (0..(width * height) as usize)
        .flat_map(|i| samples.iter().map(move |s| s[i]))
        .collect();
    assert_eq!(image.as_u8().unwrap(), own);
}

/// Planes of 8-bit samples as interleaved pixels.
fn interleaved(planes: &[crate::decode::Plane]) -> Vec<u8> {
    let channel = |p: &crate::decode::Plane| integers(p.samples());
    let channels: Vec<Vec<i64>> = planes.iter().map(channel).collect();
    (0..channels[0].len())
        .flat_map(|i| channels.iter().map(move |c| c[i] as u8))
        .collect()
}

/// The pixels of an upsampled decode are its planes' samples scaled to
/// the format, whether they take the planes' rows as they are made, as
/// planes of the format's own depth allow, or the planes are made whole
/// first: unsigned and signed, of 8, 12 and 16 bits and of two depths,
/// repeated and interpolated.
#[test]
fn upsampled_pixels_scale_the_planes_at_any_depth() {
    use crate::{
        EncodeParams, Encoder,
        encode::{PlanarImage, PlaneRef},
    };

    let (width, height) = (9u32, 7u32);
    // The first component at every point, the second at every other each
    // way.
    let sizes = [
        (width, height, 1u8),
        (width.div_ceil(2), height.div_ceil(2), 2),
    ];
    let cases = [
        [(8u8, false), (8, false)],
        [(8, true), (8, true)],
        [(16, false), (16, false)],
        [(16, true), (16, false)],
        [(12, false), (12, false)],
        [(8, false), (12, false)],
    ];
    let mut decoder = Decoder::new();
    for depths in cases {
        let samples: Vec<Vec<i32>> = depths
            .iter()
            .zip(sizes)
            .zip(1..)
            .map(|((&(bits, signed), (w, h, _)), seed)| {
                let low = if signed { -(1i32 << (bits - 1)) } else { 0 };
                busy_image(w, h, 2, seed)
                    .chunks(2)
                    .map(|b| low + ((i32::from(b[0]) << 8) | i32::from(b[1])) % (1 << bits))
                    .collect()
            })
            .collect();
        let comps: Vec<_> = samples
            .iter()
            .zip(depths)
            .zip(sizes)
            .map(|((s, (bits, signed)), (w, h, d))| {
                PlaneRef::new(&**s, w, h, w as usize)
                    .precision(bits, signed)
                    .subsampling(d, d)
            })
            .collect();
        let params = EncodeParams::builder().reversible(true).build().unwrap();
        let bytes = Encoder::new(params)
            .encode(&PlanarImage::new(width, height, &comps))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let bits = if depths.iter().any(|d| d.0 > 8) {
            16
        } else {
            8
        };
        for interpolate in [false, true] {
            let req = DecodeRequest::new().upsample(true).interpolate(interpolate);
            let planes = decoder.decode_planes(&cs, &bytes, &req).unwrap();
            let want: Vec<u32> = (0..(width * height) as usize)
                .flat_map(|i| {
                    let scaled = |p: &crate::decode::Plane| {
                        crate::output::scale(p.samples().int(i), p.precision(), p.signed(), bits)
                    };
                    planes.planes().iter().map(scaled).collect::<Vec<_>>()
                })
                .collect();
            let image = decoder.decode(&cs, &bytes, &req).unwrap();
            let got: Vec<u32> = match image.pixels() {
                crate::decode::Pixels::U8(v) => v.iter().map(|&s| u32::from(s)).collect(),
                crate::decode::Pixels::U16(v) => v.iter().map(|&s| u32::from(s)).collect(),
            };
            assert_eq!(image.format().bits(), bits, "{depths:?}");
            assert_eq!(got, want, "{depths:?} {interpolate}");
        }
    }
}

/// The codestream of T.800 J.10.
const WORKED_EXAMPLE: [u8; 100] = [
    0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x09,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x09,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x01, 0xFF, 0x5C, 0x00,
    0x07, 0x40, 0x40, 0x48, 0x48, 0x50, 0xFF, 0x52, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01,
    0x04, 0x04, 0x00, 0x01, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1E, 0x00, 0x01,
    0xFF, 0x93, 0xC7, 0xD4, 0x0C, 0x01, 0x8F, 0x0D, 0xC8, 0x75, 0x5D, 0xC0, 0x7C, 0x21, 0x80, 0x0F,
    0xB1, 0x76, 0xFF, 0xD9,
];

/// Each pixel of `image`, whatever its depth.
fn pixel_values(pixels: &crate::decode::Pixels) -> Vec<u32> {
    match pixels {
        crate::decode::Pixels::U8(v) => v.iter().map(|&s| u32::from(s)).collect(),
        crate::decode::Pixels::U16(v) => v.iter().map(|&s| u32::from(s)).collect(),
    }
}

/// The planes' samples interleaved, each made a pixel's of `bits` bits by
/// `f`.
fn interleaved_by(
    planes: &[crate::decode::Plane],
    f: impl Fn(&crate::decode::Plane, usize) -> u32,
) -> Vec<u32> {
    let len = planes
        .first()
        .map_or(0, |p| (p.width() * p.height()) as usize);
    (0..len)
        .flat_map(|i| planes.iter().map(|p| f(p, i)).collect::<Vec<_>>())
        .collect()
}

/// A floating-point plane's sample `i` narrowed to `bits` bits, once, as
/// interleaving narrows it.
fn narrowed(p: &crate::decode::Plane, i: usize, bits: u32) -> u32 {
    let plane = crate::output::Plane {
        precision: p.precision(),
        signed: p.signed(),
        samples: Samples::F32(Vec::new()),
        width: 0,
        height: 0,
        x0: 0,
        y0: 0,
    };
    let n = crate::output::Narrow::of(&plane, bits).unwrap();
    match p.samples() {
        Samples::F32(s) => n.apply(f64::from(s[i])),
        Samples::F64(s) => n.apply_f64(s[i]),
        other => panic!("{other:?}"),
    }
}

/// Pixels shallower than a lossy component are its 9/7's samples rounded
/// once, to the pixels' depth: the floating-point planes narrowed, through
/// `decode` and `decode_into`, on one thread and with tiles at once over
/// threads, of 10 to 20 bits, signed and not, grey and colour. Rounding to
/// the component's depth first, as decodes did, gives other pixels, but
/// from 16 bits to 8, where the pixels are the integer planes' as they
/// were.
#[test]
fn pixels_shallower_than_a_lossy_component_round_once() {
    use crate::encode::{PlanarImage, PlaneRef, Tiles};
    use crate::{EncodeParams, Encoder};

    let (width, height) = (61u32, 47u32);
    let threads = crate::decode::ScopedThreads::new(3);
    // Whether rounding twice gives other pixels of these: not where the
    // pixels' most divides the component's, as 255 does 65,535, since
    // every half of the pixels' then lies on a half of the component's,
    // but the `f32` planes may (an `f32` holds a 16-bit sample to 1/256,
    // and can put one on such a half); nor, likely, from 20 bits to 8,
    // where one sample in about 16,500 lies that near a half.
    for (precision, signed, format, differs) in [
        (10u8, false, PixelFormat::Gray8, Some(true)),
        (12, false, PixelFormat::Rgb8, Some(true)),
        (12, true, PixelFormat::Gray8, Some(true)),
        (16, false, PixelFormat::Rgba8, None),
        (20, false, PixelFormat::Gray8, None),
        (20, true, PixelFormat::Gray16, Some(true)),
    ] {
        let channels = format.channels();
        let low = if signed {
            -(1i32 << (precision - 1))
        } else {
            0
        };
        // A ramp's top bits and noise below.
        let samples: Vec<Vec<i32>> = (0..channels)
            .map(|c| {
                busy_image(width, height, 3, c as u32 + 7)
                    .chunks(3)
                    .map(|b| {
                        let v = (i32::from(b[0]) << 16) | (i32::from(b[1]) << 8) | i32::from(b[2]);
                        low + (v >> (24 - precision))
                    })
                    .collect()
            })
            .collect();
        let comps: Vec<_> = samples
            .iter()
            .map(|s| {
                PlaneRef::new(&**s, width, height, width as usize).precision(precision, signed)
            })
            .collect();
        let params = EncodeParams::builder()
            .reversible(false)
            .tiles(Tiles::new(32, 32))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode(&PlanarImage::new(width, height, &comps))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let at = format!("{precision} bits, signed {signed}, {format:?}");
        let bits = format.bits();
        let mut decoder = Decoder::new();
        let floats = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new().float_planes(true))
            .unwrap();
        let once = interleaved_by(floats.planes(), |p, i| narrowed(p, i, bits));
        let ints = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        let twice = interleaved_by(ints.planes(), |p, i| {
            crate::output::scale(p.samples().int(i), p.precision(), p.signed(), bits)
        });
        if let Some(differs) = differs {
            assert_eq!(twice != once, differs, "{at}: rounding twice");
        }
        // Where the pixels' most divides the component's, rounding to the
        // component first never crosses a half of the pixels', and the
        // pixels come of the integer planes.
        let divides = ((1u64 << precision) - 1).is_multiple_of((1u64 << bits) - 1);
        let want = if divides { twice } else { once };
        let req = DecodeRequest::new().format(format);
        for (how, req) in [
            ("one thread", req.clone()),
            ("threads", req.clone().parallel_in(&threads)),
        ] {
            let image = decoder.decode(&cs, &bytes, &req).unwrap();
            assert_eq!(image.format(), format, "{at}, {how}");
            assert_eq!(pixel_values(image.pixels()), want, "{at}, {how}");
            let stride = width as usize * channels;
            let len = stride * height as usize;
            let got = if bits == 8 {
                let mut buf = vec![0u8; len];
                let out = ImageMut::new(&mut buf, width, height, stride);
                decoder.decode_into(&cs, &bytes, &req, out).unwrap();
                buf.into_iter().map(u32::from).collect::<Vec<_>>()
            } else {
                let mut buf = vec![0u16; len];
                let out = ImageMut::new_u16(&mut buf, width, height, stride);
                decoder.decode_into(&cs, &bytes, &req, out).unwrap();
                buf.into_iter().map(u32::from).collect()
            };
            assert_eq!(got, want, "{at}, {how}, into a buffer");
        }
    }
}

/// Pixels shallower than a lossless component that an upsampling blends
/// are its blended samples rounded once, to the pixels' depth; repeated,
/// its samples are whole and scale as they did.
#[test]
fn blended_pixels_shallower_than_their_component_round_once() {
    use crate::encode::{PlanarImage, PlaneRef};
    use crate::{EncodeParams, Encoder};

    let (width, height) = (33u32, 29u32);
    let sizes = [
        (width, height, 1u8),
        (width.div_ceil(2), height.div_ceil(2), 2),
    ];
    let samples: Vec<Vec<i32>> = sizes
        .iter()
        .zip(1..)
        .map(|(&(w, h, _), seed)| {
            busy_image(w, h, 2, seed)
                .chunks(2)
                .map(|b| ((i32::from(b[0]) << 8) | i32::from(b[1])) >> 4)
                .collect()
        })
        .collect();
    let comps: Vec<_> = samples
        .iter()
        .zip(sizes)
        .map(|(s, (w, h, d))| {
            PlaneRef::new(&**s, w, h, w as usize)
                .precision(12, false)
                .subsampling(d, d)
        })
        .collect();
    let params = EncodeParams::builder().reversible(true).build().unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(width, height, &comps))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    for interpolate in [false, true] {
        let req = DecodeRequest::new().upsample(true).interpolate(interpolate);
        let floats = decoder
            .decode_planes(&cs, &bytes, &req.clone().float_planes(true))
            .unwrap();
        let want = interleaved_by(floats.planes(), |p, i| narrowed(p, i, 8));
        let ints = decoder.decode_planes(&cs, &bytes, &req).unwrap();
        let twice = interleaved_by(ints.planes(), |p, i| {
            crate::output::scale(p.samples().int(i), p.precision(), p.signed(), 8)
        });
        // Repeated, every sample is whole, and rounds as it did.
        assert_eq!(twice == want, !interpolate, "interpolate {interpolate}");
        let image = decoder
            .decode(&cs, &bytes, &req.clone().format(PixelFormat::GrayAlpha8))
            .unwrap();
        assert_eq!(
            pixel_values(image.pixels()),
            want,
            "interpolate {interpolate}"
        );
    }
}

/// A 16-bit lossy sample in 8-bit pixels rounds from its plane of
/// integers, as it did: 255 divides 65,535, so every half of an 8-bit step
/// lies halfway between two 16-bit values, and rounding to 16 bits first
/// never crosses one. A plane of `f32` would: index 511 over a step of
/// 1 + 8/2^11 is 513.498046875, level shifted 33,281.498046875, which an
/// `f32` holds as 33,281.5, 129.5 steps of 8 bits exactly; rounded from
/// there to the even it is 130, where the sample's nearest is 129.
#[test]
fn a_16_bit_lossy_sample_in_8_bit_pixels_rounds_from_its_integer() {
    let data = one_coefficient(16, false, 511, false, 8);
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    let req = DecodeRequest::new().float_planes(true);
    let planes = decoder.decode_planes(&cs, &data, &req).unwrap();
    assert_eq!(floats(planes.planes()[0].samples()), [33_281.5]);
    let (ints, _) = decode_one(&data);
    assert_eq!(integers(&ints), [33_281]);
    let req = DecodeRequest::new().format(PixelFormat::Gray8);
    let image = decoder.decode(&cs, &data, &req).unwrap();
    assert_eq!(image.as_u8().unwrap(), [129]);
}

/// A whole sample past 31 bits that an interpolating upsampling takes as
/// floating point rounds as [`scale`](crate::output::scale) rounds it: of
/// 37 bits, 70,936,200,224 is just over 33,824.5 in 16 bits, which one
/// multiply in `f64` makes exactly 33,824.5, and the even 33,824.
#[test]
fn a_deep_whole_sample_upsampled_rounds_as_it_scales() {
    let sample = 70_936_200_224;
    let data = one_sample(37, false, sample, true);
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let req = DecodeRequest::new()
        .upsample(true)
        .interpolate(true)
        .format(PixelFormat::Gray16);
    let image = Decoder::new().decode(&cs, &data, &req).unwrap();
    assert_eq!(crate::output::scale(sample, 37, false, 16), 33_825);
    assert_eq!(image.as_u16().unwrap(), [33_825]);
}

fn integers(samples: &Samples) -> Vec<i64> {
    match samples {
        Samples::I32(v) => v.iter().map(|&s| i64::from(s)).collect(),
        Samples::I64(v) => v.clone(),
        other => panic!("{other:?}"),
    }
}

fn floats(samples: &Samples) -> Vec<f64> {
    match samples {
        Samples::F32(v) => v.iter().map(|&s| f64::from(s)).collect(),
        Samples::F64(v) => v.clone(),
        other => panic!("{other:?}"),
    }
}

/// The codestream of T.800 J.10 decodes to the samples J.10.5 gives, as
/// pixels and as planes, with nothing to warn of; a level discarded leaves
/// its low-pass coefficients of J.10.4, level shifted (G.1.2).
#[test]
fn the_worked_example_decodes_to_its_samples() {
    let data = &WORKED_EXAMPLE[..];
    for mode in [Mode::Strict, Mode::Lenient] {
        let cs = Codestream::parse(data, mode).unwrap();
        assert_eq!(cs.warnings(), []);
        let mut decoder = Decoder::new();
        let req = DecodeRequest::new().format(PixelFormat::Gray8);
        let image = decoder.decode(&cs, data, &req).unwrap();
        assert_eq!((image.width(), image.height()), (1, 9));
        assert_eq!(
            image.as_u8().unwrap(),
            [101, 103, 104, 105, 96, 97, 96, 102, 109]
        );
        assert_eq!(image.warnings(), []);
        let planes = decoder
            .decode_planes(&cs, data, &DecodeRequest::new())
            .unwrap();
        let p = &planes.planes()[0];
        assert_eq!(
            (p.width(), p.height(), p.precision(), p.signed()),
            (1, 9, 8, false)
        );
        assert_eq!(
            integers(p.samples()),
            [101, 103, 104, 105, 96, 97, 96, 102, 109]
        );
        assert_eq!(planes.warnings(), []);

        let low = [-26 + 128, -22 + 128, -30 + 128, -32 + 128, -19 + 128];
        let image = decoder.decode(&cs, data, &req.reduce(1)).unwrap();
        assert_eq!((image.width(), image.height()), (1, 5));
        assert_eq!(image.as_u8().unwrap(), low.map(|v| v as u8));
        let planes = decoder
            .decode_planes(&cs, data, &DecodeRequest::new().reduce(1))
            .unwrap();
        assert_eq!(integers(planes.planes()[0].samples()), low);
    }
}

/// An irreversible coefficient is its index, taken half a step further
/// from zero, times the step (T.800 Formulae E-3 and E-6): E-6 adds r
/// steps to an index whose every bit-plane is decoded too, r the decoder's
/// to choose and 1/2 here, and gives an index of 0 as 0. Exponent 8 over 8
/// bits (Formula E-4) and a mantissa of 0x400 give a step of 1.5, one of
/// 0x200 a step of 1.25.
#[test]
fn a_mantissa_scales_the_reconstruction() {
    for (mantissa, index, want) in [
        (0x400, 51, 128.0 + 51.5 * 1.5),
        (0x400, -51, 128.0 - 51.5 * 1.5),
        (0x400, 0, 128.0),
        (0x200, 3, 128.0 + 3.5 * 1.25),
        (0x200, -100, 128.0 - 100.5 * 1.25),
    ] {
        let data = one_coefficient(8, false, index, false, mantissa);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut decoder = Decoder::new();
        let req = DecodeRequest::new().float_planes(true);
        let planes = decoder.decode_planes(&cs, &data, &req).unwrap();
        let at = format!("mantissa {mantissa:#x}, index {index}");
        assert_eq!(floats(planes.planes()[0].samples()), [want], "{at}");
        assert_eq!(planes.warnings(), [], "{at}");
        // 205.25, 50.75, 128, 132.375 and 2.375: none of them a tie.
        let (ints, _) = decode_one(&data);
        assert_eq!(integers(&ints), [want.round() as i64], "{at}");
    }
}

/// Only an unsigned component is level shifted (T.800 G.1.2): the same
/// coefficient decodes as itself in a signed component, and half the
/// component's range higher in an unsigned one.
#[test]
fn only_unsigned_components_are_level_shifted() {
    for (precision, coefficient, shifted) in [
        (8, -100, 28),
        (8, 100, 228),
        (12, -2000, 48),
        (20, -500_000, 24_288),
        (20, 500_000, 1_024_288),
    ] {
        for (signed, want) in [(true, coefficient), (false, shifted)] {
            let data = one_coefficient(precision, signed, coefficient, true, 0);
            let cs = Codestream::parse(&data, Mode::Strict).unwrap();
            let planes = Decoder::new()
                .decode_planes(&cs, &data, &DecodeRequest::new())
                .unwrap();
            let p = &planes.planes()[0];
            let at = format!("{precision} bits, signed {signed}");
            assert_eq!((p.precision(), p.signed()), (precision, signed), "{at}");
            assert_eq!(integers(p.samples()), [want], "{at}");
            assert_eq!(planes.warnings(), [], "{at}");
        }
    }
}

/// One tile at the origin of one component, 64x64 code-blocks, LRCP, the
/// 5/3.
struct Single<'a> {
    width: u32,
    height: u32,
    ssiz: u8,
    layers: u8,
    levels: u8,
    /// The code-block style.
    style: u8,
    qcd: &'a [u8],
    /// A region-of-interest shift.
    rgn: Option<u8>,
    /// Part 15's capabilities, Ccap15, of an HTJ2K codestream: Rsiz names
    /// Part 15, and a CAP marker segment gives them (T.814 A.2, A.3).
    ht: Option<u16>,
}

impl Single<'_> {
    /// The codestream whose one tile-part holds `packets`.
    fn codestream(&self, packets: &[u8]) -> Vec<u8> {
        let mut b = vec![0xFF, 0x4F];
        let rsiz = if self.ht.is_some() { RSIZ_HT } else { 0 };
        let mut siz = rsiz.to_be_bytes().to_vec();
        for v in [self.width, self.height, 0, 0, self.width, self.height, 0, 0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&[0, 1, self.ssiz, 1, 1]);
        segment(&mut b, 0xFF51, &siz);
        if let Some(ccap15) = self.ht {
            segment(&mut b, 0xFF50, &cap_body(ccap15));
        }
        let cod = [0, 0, 0, self.layers, 0, self.levels, 4, 4, self.style, 1];
        segment(&mut b, 0xFF52, &cod);
        segment(&mut b, 0xFF5C, self.qcd);
        if let Some(shift) = self.rgn {
            segment(&mut b, 0xFF5E, &[0, 0, shift]);
        }
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
        b.extend_from_slice(&((12 + 2 + packets.len()) as u32).to_be_bytes());
        b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
        b.extend_from_slice(packets);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }
}

/// In a coding pass's decisions, the label of a bit that selective
/// arithmetic coding bypass sends raw.
const RAW: usize = 19;

/// A coding pass: its decisions in order, each under its context label of
/// T.800 Tables D.1 to D.4, 17 for the run-length context and 18 for
/// UNIFORM, or [`RAW`].
type Pass = Vec<(usize, u32)>;

/// A code-block's passes as codeword segments, each its passes and its
/// bytes, under the code-block `style`: terminated where T.800 Tables D.8
/// and D.9 say, the passes from the eleventh on that are not cleanup
/// passes raw under selective arithmetic coding bypass (D.6), the contexts
/// set as Table D.7 has them at first and, where the style resets them,
/// after every pass. A segment of no decision has no byte (D.4.1).
fn code_passes(passes: &[Pass], style: u8) -> Vec<(u32, Vec<u8>)> {
    let (bypass, reset, every) = (style & 1 != 0, style & 2 != 0, style & 4 != 0);
    let predictable = style & 0x10 != 0;
    let initial = crate::tier1::mq::spec::initial;
    let mut contexts = initial();
    let (mut mq, mut raw) = (MqEncoder::new(), BitWriter::new());
    let (mut count, mut decisions) = (0, 0);
    let mut segments = Vec::new();
    for (i, pass) in passes.iter().enumerate() {
        let (cleanup, refinement) = (i % 3 == 0, i % 3 == 2);
        let is_raw = bypass && i >= 10 && !cleanup;
        for &(label, bit) in pass {
            assert_eq!(label == RAW, is_raw, "pass {i}");
            if is_raw {
                raw.bit(bit);
            } else {
                mq.encode(&mut contexts[label], bit);
            }
        }
        count += 1;
        decisions += pass.len();
        if reset {
            contexts = initial();
        }
        let last = i + 1 == passes.len();
        if last || every || bypass && i >= 9 && (cleanup || refinement) {
            let bytes = if decisions == 0 {
                Vec::new()
            } else if is_raw {
                let raw = std::mem::replace(&mut raw, BitWriter::new());
                if predictable {
                    raw.finish_predictable()
                } else {
                    raw.finish()
                }
            } else {
                let mq = std::mem::replace(&mut mq, MqEncoder::new());
                if predictable {
                    mq.finish_predictable()
                } else {
                    mq.finish()
                }
            };
            segments.push((count, bytes));
            (count, decisions) = (0, 0);
        }
    }
    segments
}

/// The lengths of a code-block's codeword segments in a packet header
/// (T.800 B.10.7.2), each segment its passes and its bytes: the increments
/// to Lblock, `lblock` before them, that the longest needs, once, then
/// every length. Gives Lblock after them.
fn segment_lengths(w: &mut BitWriter, lblock: u32, segments: &[(u32, usize)]) -> u32 {
    let extra = segments
        .iter()
        .map(|&(passes, len)| (usize::BITS - len.leading_zeros()).saturating_sub(passes.ilog2()))
        .max()
        .map_or(0, |bits| bits.saturating_sub(lblock));
    for _ in 0..extra {
        w.bit(1);
    }
    w.bit(0);
    for &(passes, len) in segments {
        w.bits(len as u32, lblock + extra + passes.ilog2());
    }
    lblock + extra
}

/// A packet of one code-block, first included in it with `zero_planes`
/// zero bit-planes: its header, then its segments' bytes.
fn first_packet(zero_planes: u32, segments: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.bits(0b11, 2);
    for _ in 0..zero_planes {
        w.bit(0);
    }
    w.bit(1);
    pass_count(&mut w, segments.iter().map(|s| s.0).sum());
    let lengths: Vec<(u32, usize)> = segments.iter().map(|s| (s.0, s.1.len())).collect();
    segment_lengths(&mut w, 3, &lengths);
    let mut packet = w.finish();
    for (_, bytes) in segments {
        packet.extend_from_slice(bytes);
    }
    packet
}

/// The passes of a code-block of one sample, of the bit-planes from the
/// first 1 of `magnitude` down. With no neighbour, the sample becomes
/// significant in the first cleanup pass under context label 0, its sign
/// under 9, and each bit-plane after refines it, under 14 first and then
/// 16, between a significance propagation pass and a cleanup pass that
/// decide nothing. With `segmentation`, every cleanup pass ends in the
/// segmentation symbol (T.800 D.5).
fn lone_passes(magnitude: u64, negative: bool, segmentation: bool) -> Vec<Pass> {
    let planes = 64 - magnitude.leading_zeros();
    let symbol: Pass = if segmentation {
        vec![(18, 1), (18, 0), (18, 1), (18, 0)]
    } else {
        Vec::new()
    };
    let mut first = vec![(0, 1), (9, u32::from(negative))];
    first.extend_from_slice(&symbol);
    let mut passes = vec![first];
    for plane in (0..planes - 1).rev() {
        let label = if plane == planes - 2 { 14 } else { 16 };
        passes.push(Vec::new());
        passes.push(vec![(label, (magnitude >> plane & 1) as u32)]);
        passes.push(symbol.clone());
    }
    passes
}

/// A 1x1 image of one unsigned 8-bit component, reversible with no
/// decomposition levels and 8 bit-planes (T.800 Formula E-2), whose
/// code-block of the `style` holds `passes`, in one layer.
fn lone_styled(style: u8, passes: &[Pass]) -> Vec<u8> {
    let planes = (passes.len() as u32).div_ceil(3);
    let packet = first_packet(8 - planes, &code_passes(passes, style));
    Single {
        width: 1,
        height: 1,
        ssiz: 7,
        layers: 1,
        levels: 0,
        style,
        qcd: &[1 << 5, 8 << 3],
        rgn: None,
        ht: None,
    }
    .codestream(&packet)
}

/// The cleanup segment of the last HT set the HT coder makes of a `w` by
/// `h` block of `data`, magnitudes with the sign in bit 31, of `planes`
/// bit-planes: one that codes every bit-plane, down to the lowest.
fn ht_cleanup(data: &[u32], (w, h): (usize, usize), planes: u32) -> Vec<u8> {
    use crate::encoder::block::Job;
    use crate::encoder::ht::{Coder, SET_VALUES, Sets};
    let job = Job {
        data,
        width: w,
        height: h,
        orient: crate::tile::Orient::Ll,
        planes,
        passes: 3 * planes - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
        style: crate::codestream::block_style::HT,
    };
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job,
        false,
        Sets::EVERY,
        true,
        &mut out,
        &mut passes,
        &mut sets,
    );
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    out[last[0] as usize..][..last[1] as usize].to_vec()
}

/// A 4x4 image of one unsigned 8-bit component, `px`, reversible with no
/// decomposition levels, in an HTJ2K codestream of Part 15's capabilities
/// `ccap15`: its one HT code-block a cleanup pass that codes the
/// coefficients down to the lowest bit-plane, after a set of placeholder
/// passes for each plane above it (T.814 B.1), of a sub-band that QCD
/// gives `mb` bit-planes with a guard bit (T.800 E-2). Irreversible where
/// `irreversible` says, the step 1.
fn ht_lone(px: &[u8; 16], mb: u8, ccap15: u16, irreversible: bool) -> Vec<u8> {
    ht_lone_of(&px.map(u16::from), 8, mb, ccap15, irreversible)
}

/// [`ht_lone`] of a component of `precision` bits.
fn ht_lone_of(px: &[u16; 16], precision: u8, mb: u8, ccap15: u16, irreversible: bool) -> Vec<u8> {
    let mid = 1i32 << (precision - 1);
    let data: Vec<u32> = px
        .iter()
        .map(|&p| {
            let v = i32::from(p) - mid;
            v.unsigned_abs() | u32::from(v < 0) << 31
        })
        .collect();
    let passes = 3 * (u32::from(mb) - 1) + 1;
    let planes = u32::from(precision);
    let packet = first_packet(0, &[(passes, ht_cleanup(&data, (4, 4), planes))]);
    let qcd: &[u8] = if irreversible {
        &[1 << 5 | 2, mb << 3, 0]
    } else {
        &[1 << 5, mb << 3]
    };
    let mut data = Single {
        width: 4,
        height: 4,
        ssiz: precision - 1,
        layers: 1,
        levels: 0,
        style: crate::codestream::block_style::HT,
        qcd,
        rgn: None,
        ht: Some(ccap15),
    }
    .codestream(&packet);
    if irreversible {
        // COD's wavelet, its last byte: the 9/7.
        let cod = data.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
        data[cod + 13] = 0;
    }
    data
}

/// An HT cleanup pass's magnitudes have no bit above their sub-band's Mb
/// (T.814 7.6), which 7.6 gives no place: a code-block whose magnitudes do
/// is damaged, which a strict decode refuses, and a lenient one reports
/// and decodes as it decodes damage, to zeros where no set before decodes.
/// Here the magnitude 128 of the sample 0 takes the top of 8 bit-planes,
/// and one more than 7.
#[test]
fn an_ht_magnitude_past_mb_is_damage() {
    let px = [
        0, 255, 128, 3, 77, 200, 1, 128, 64, 191, 128, 9, 250, 5, 140, 99,
    ];
    let decode = |bytes: &[u8], mode| {
        let cs = Codestream::parse(bytes, mode)?;
        Decoder::new().decode(&cs, bytes, &DecodeRequest::new())
    };
    let image = decode(&ht_lone(&px, 8, 0, false), Mode::Strict).unwrap();
    assert_eq!(image.as_u8().unwrap(), px);
    let past = ht_lone(&px, 7, 0, false);
    let warning = Warning::BadHtCodeBlock { tile: 0 };
    assert_eq!(
        decode(&past, Mode::Strict).err(),
        Some(Error::Strict(warning.clone()))
    );
    let image = decode(&past, Mode::Lenient).unwrap();
    assert_eq!(image.warnings(), [warning]);
    assert_eq!(image.as_u8().unwrap(), [128; 16]);
}

/// An HT cleanup pass's magnitudes lie below the bound of the MAGBP set
/// the codestream's CAP marker segment declares (T.814 A.3.7): 2^B under
/// the reversible wavelet, and under the irreversible 2^(B + nb - 1), nb
/// the sub-band's decomposition level, 31 bits at most (8.7.3). A strict
/// decode refuses a code-block whose magnitudes reach past it, and a
/// lenient one, which does not look, decodes it as any. Here, in a
/// sub-band of no decomposition level, the magnitude 256 of the sample 0
/// of 9 bits, reversible, lies below 2^9 but not 2^8; and the magnitude
/// 128 of the sample 0 of 8 bits, irreversible, below 2^8 but not 2^7.
#[test]
fn an_ht_magnitude_past_the_magnitude_bound_fails_strict_mode() {
    let px: [u8; 16] = [
        0, 255, 128, 3, 77, 200, 1, 128, 64, 191, 128, 9, 250, 5, 140, 99,
    ];
    let decode = |bytes: &[u8], mode| {
        let cs = Codestream::parse(bytes, mode)?;
        let planes = Decoder::new().decode_planes(&cs, bytes, &DecodeRequest::new())?;
        Ok((
            integers(planes.planes()[0].samples()),
            planes.warnings().to_vec(),
        ))
    };
    // B of 9 and of 8, Ccap15's least; and the irreversible wavelet
    // declared where it is used (A.3.6).
    for (irreversible, precision, ccap15) in [(false, 9u8, 1u16), (true, 8, 1 << 5 | 1)] {
        let px = px.map(|p| u16::from(p) << (precision - 8));
        let at = format!("irreversible {irreversible}");
        let lone = |ccap15| ht_lone_of(&px, precision, precision, ccap15, irreversible);
        let (samples, warnings) = decode(&lone(ccap15), Mode::Strict).unwrap();
        assert_eq!(warnings, [], "{at}");
        if !irreversible {
            assert_eq!(samples, px.map(i64::from), "{at}");
        }
        let past = lone(ccap15 & !1);
        let warning = Warning::BadHtCodeBlock { tile: 0 };
        assert_eq!(
            decode(&past, Mode::Strict).err(),
            Some(Error::Strict(warning)),
            "{at}"
        );
        assert_eq!(decode(&past, Mode::Lenient), Ok((samples, vec![])), "{at}");
    }
}

fn decoded_integers(data: &[u8]) -> Vec<i64> {
    let cs = Codestream::parse(data, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, data, &DecodeRequest::new())
        .unwrap();
    assert_eq!(planes.warnings(), []);
    integers(planes.planes()[0].samples())
}

/// A segmentation symbol of 1010 under the UNIFORM context ends every
/// cleanup pass of a code-block whose style has them (T.800 D.5, Table
/// A.19): the sample decodes past them. Another symbol is a warning, and
/// fails a strict decode.
#[test]
fn segmentation_symbols_end_each_cleanup_pass() {
    for (sample, magnitude, negative) in [(219, 91, false), (37, 91, true), (129, 1, false)] {
        let passes = lone_passes(magnitude, negative, true);
        assert_eq!(decoded_integers(&lone_styled(0x20, &passes)), [sample]);
    }
    let mut passes = lone_passes(91, false, true);
    passes.last_mut().unwrap().last_mut().unwrap().1 = 1;
    let data = lone_styled(0x20, &passes);
    let wrong = Warning::BadSegmentationSymbol { tile: 0 };
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &data, &DecodeRequest::new())
        .unwrap();
    assert_eq!(planes.warnings(), std::slice::from_ref(&wrong));
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let strict = Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new());
    assert_eq!(strict.err(), Some(Error::Strict(wrong)));
}

/// A code-block whose style resets the context probabilities takes every
/// coding pass with the contexts as T.800 Table D.7 sets them (Table
/// A.19): here the refinement context of every bit-plane from the third.
#[test]
fn contexts_reset_after_each_coding_pass() {
    for (sample, magnitude, negative) in [(219, 91, false), (37, 91, true), (255, 127, false)] {
        let passes = lone_passes(magnitude, negative, false);
        let data = lone_styled(0x02, &passes);
        assert_ne!(data, lone_styled(0, &passes));
        assert_eq!(decoded_integers(&data), [sample]);
    }
}

/// Under predictable termination, each codeword segment ends as T.800
/// D.4.2 has it end: a strict decode refuses a code-block one of whose
/// segments, holding its last pass, ends otherwise, and a lenient decode,
/// which does not look, decodes it as any. Here a sample's passes,
/// terminated on each pass or once at the block's last, each segment
/// flushed (C.2.9) where the style says the termination is predictable.
#[test]
fn a_segment_not_terminated_predictably_fails_strict_mode() {
    let passes = lone_passes(91, false, false);
    let planes = (passes.len() as u32).div_ceil(3);
    for style in [0x10, 0x14] {
        let data = lone_styled(style, &passes);
        assert_eq!(decoded_integers(&data), [219], "style {style:#x}");
        let flushed = first_packet(8 - planes, &code_passes(&passes, style & !0x10));
        let data = Single {
            width: 1,
            height: 1,
            ssiz: 7,
            layers: 1,
            levels: 0,
            style,
            qcd: &[1 << 5, 8 << 3],
            rgn: None,
            ht: None,
        }
        .codestream(&flushed);
        let warning = Warning::BadTermination { tile: 0 };
        let decode = |mode| {
            let cs = Codestream::parse(&data, mode)?;
            Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new())
        };
        assert_eq!(
            decode(Mode::Strict).err(),
            Some(Error::Strict(warning)),
            "style {style:#x}"
        );
        let planes = decode(Mode::Lenient).unwrap();
        assert_eq!(planes.warnings(), [], "style {style:#x}");
        assert_eq!(integers(planes.planes()[0].samples()), [219]);
    }
}

/// A packet must not give a code-block bytes that end with 0xFF (T.800
/// B.10.7): a strict decode refuses a codestream whose packet does, and a
/// lenient decode, which does not look, decodes it as without the byte,
/// which the 0xFF a decoder supplies past a segment's end stands in for.
#[test]
fn a_contribution_ending_with_ff_fails_strict_mode() {
    let passes = lone_passes(91, false, false);
    let planes = (passes.len() as u32).div_ceil(3);
    let mut segments = code_passes(&passes, 0);
    assert_ne!(segments[0].1.last(), Some(&0xFF));
    segments[0].1.push(0xFF);
    let data = Single {
        width: 1,
        height: 1,
        ssiz: 7,
        layers: 1,
        levels: 0,
        style: 0,
        qcd: &[1 << 5, 8 << 3],
        rgn: None,
        ht: None,
    }
    .codestream(&first_packet(8 - planes, &segments));
    let decode = |mode| {
        let cs = Codestream::parse(&data, mode)?;
        Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new())
    };
    assert_eq!(
        decode(Mode::Strict).err(),
        Some(Error::Strict(Warning::BadTermination { tile: 0 }))
    );
    let planes = decode(Mode::Lenient).unwrap();
    assert_eq!(planes.warnings(), []);
    assert_eq!(integers(planes.planes()[0].samples()), [219]);
}

/// Strict mode's checks of a code-block's data hold wherever the block is
/// decoded: on the decode's own thread, by the jobs that decode blocks
/// ahead of the lines, by the jobs that fill a pipe's lines for the
/// output, in one band of rows and in two, into pixels and into planes.
/// Here every code-block of a lossless image is coded with its segment
/// flushed (T.800 C.2.9) under a COD that says it ends predictably
/// (D.4.2): a strict decode refuses it on every executor, and a lenient
/// one, which does not look, decodes it as it decodes the same image
/// without the flag. (A lossy encode leaves its blocks' last passes out,
/// and a segment cut short of the block's last pass is not held.)
#[test]
fn strict_checks_of_code_blocks_hold_on_threads() {
    use crate::{EncodeParams, Encoder, ImageRef};

    let (width, height, channels) = (256u32, 192u32, 3u8);
    let px = busy_image(width, height, channels, 11);
    let image = ImageRef::new(&px, width, height, width as usize * 3, channels);
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(4)
        .build()
        .unwrap();
    let plain = Encoder::new(params).encode(&image).unwrap();
    let mut flagged = plain.clone();
    let cod = flagged.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    assert_eq!(flagged[cod + 12], 0, "COD's code-block style");
    flagged[cod + 12] = crate::codestream::block_style::ERTERM;
    let parse = |data: &[u8], mode| Codestream::parse(data, mode).unwrap();
    let (plain_cs, lenient) = (parse(&plain, Mode::Lenient), parse(&flagged, Mode::Lenient));
    let strict = parse(&flagged, Mode::Strict);
    let refused = Some(Error::Strict(Warning::BadTermination { tile: 0 }));
    let mut decoder = Decoder::new();
    let (ungrouped, grouped) = (executors(), grouped());
    let mut on: Vec<Option<&dyn crate::decode::Executor>> = vec![None];
    on.extend(ungrouped.iter().chain(&grouped).map(|e| Some(e.as_ref())));
    // Tiles split into two bands however few their rows.
    let small = SmallBands::new();
    for (e, &ex) in on.iter().enumerate() {
        // In full, and at the levels held whole alone.
        for reduce in 0..=4 {
            let at = format!("executor {e}, reduce {reduce}");
            let mut req = DecodeRequest::new().reduce(reduce);
            if let Some(ex) = ex {
                req = req.parallel_in(ex);
            }
            let pixels = decoder.decode(&strict, &flagged, &req);
            assert_eq!(pixels.err(), refused, "{at}");
            let planes = decoder.decode_planes(&strict, &flagged, &req);
            assert_eq!(planes.err(), refused, "{at}");
            let want = decoder.decode(&plain_cs, &plain, &req).unwrap();
            let got = decoder.decode(&lenient, &flagged, &req).unwrap();
            assert_eq!(got.warnings(), [], "{at}");
            assert!(got.as_u8() == want.as_u8(), "{at}");
        }
    }
    assert!(small.split() > 0, "no tile was decoded in two bands");
}

/// A code-block whose style terminates every coding pass gives each its
/// own codeword segment, their lengths one after another in the packet
/// header (T.800 Table D.8, B.10.7.2), alone and with the other styles of
/// one sample.
#[test]
fn each_coding_pass_terminates_in_its_own_segment() {
    for style in [0x04, 0x06, 0x24, 0x26] {
        for (sample, magnitude, negative) in [(219, 91, false), (37, 91, true), (1, 127, true)] {
            let passes = lone_passes(magnitude, negative, style & 0x20 != 0);
            assert_eq!(code_passes(&passes, style).len(), passes.len());
            let data = lone_styled(style, &passes);
            assert_eq!(decoded_integers(&data), [sample], "style {style:#x}");
        }
    }
}

/// The passes of a code-block one sample wide and three high, of six
/// bit-planes, holding -34, -1 and 3 from the top, under selective
/// arithmetic coding bypass. Too short for the run-length context, its
/// samples go under their contexts of T.800 Table D.1 for the LL subband:
/// 3 for the second while the first alone is significant above it, 0 for
/// the third until the fifth bit-plane's cleanup pass makes it
/// significant. The fifth and sixth bit-planes' significance propagation
/// and magnitude refinement passes are raw (Table D.9), a raw sign of 1
/// negative (Formula D-2).
fn bypassed_column(segmentation: bool) -> Vec<Pass> {
    let mut passes: Vec<Pass> = vec![
        vec![(0, 1), (9, 1), (3, 0), (0, 0)],
        vec![(3, 0)],
        vec![(14, 0)],
        vec![(0, 0)],
        vec![(3, 0)],
        vec![(16, 0)],
        vec![(0, 0)],
        vec![(3, 0)],
        vec![(16, 0)],
        vec![(0, 0)],
        vec![(RAW, 0)],
        vec![(RAW, 1)],
        vec![(0, 1), (9, 0)],
        vec![(RAW, 1), (RAW, 1)],
        vec![(RAW, 0), (RAW, 1)],
        vec![],
    ];
    if segmentation {
        for pass in passes.iter_mut().step_by(3) {
            pass.extend_from_slice(&[(18, 1), (18, 0), (18, 1), (18, 0)]);
        }
    }
    passes
}

/// [`bypassed_column`] as a 1x3 image of one unsigned 8-bit component,
/// reversible with no decomposition levels and 8 bit-planes.
fn bypassed(style: u8) -> Vec<u8> {
    let segments = code_passes(&bypassed_column(style & 0x20 != 0), style);
    Single {
        width: 1,
        height: 3,
        ssiz: 7,
        layers: 1,
        levels: 0,
        style,
        qcd: &[1 << 5, 8 << 3],
        rgn: None,
        ht: None,
    }
    .codestream(&first_packet(2, &segments))
}

/// Under selective arithmetic coding bypass the first ten passes are one
/// arithmetic codeword, then each bit-plane gives a raw segment of its
/// significance propagation and magnitude refinement passes and an
/// arithmetic one of its cleanup pass (T.800 D.6, Table D.9): raw bits
/// from the most significant of each byte, the last byte padded.
#[test]
fn selective_bypass_reads_raw_passes() {
    let segments = code_passes(&bypassed_column(false), 0x01);
    let passes: Vec<u32> = segments.iter().map(|s| s.0).collect();
    assert_eq!(passes, [10, 2, 1, 2, 1]);
    assert_eq!(segments[1].1, [0x40]);
    assert_eq!(segments[3].1, [0xD0]);
    assert_eq!(decoded_integers(&bypassed(0x01)), [94, 127, 131]);
}

/// Selective arithmetic coding bypass with the other styles: terminating
/// every pass ends the raw significance propagation passes too (T.800
/// D.6), and the arithmetic passes between raw ones keep or reset their
/// contexts and end in segmentation symbols as their style says.
#[test]
fn selective_bypass_joins_the_other_styles() {
    let segments = code_passes(&bypassed_column(false), 0x05);
    assert_eq!(segments.len(), 16);
    for (pass, byte) in [(10, 0x00), (11, 0x80), (13, 0xC0), (14, 0x40)] {
        assert_eq!(segments[pass], (1, vec![byte]));
    }
    for style in [0x03, 0x05, 0x07, 0x21, 0x23, 0x25, 0x27] {
        assert_eq!(
            decoded_integers(&bypassed(style)),
            [94, 127, 131],
            "style {style:#x}"
        );
    }
}

/// Under predictable termination the bits of a raw segment's last byte
/// past its passes' alternate 0 and 1 (T.800 D.6), a sequence that D.6
/// says "should start with a 0": a recommendation, so that a strict decode
/// takes padding that starts with a 1 as it takes padding that starts with
/// a 0, and refuses padding that does not alternate, which a lenient
/// decode, which does not look, decodes as any. Here [`bypassed`]'s raw
/// segments, whose passes leave six and four bits of their one byte.
#[test]
fn raw_padding_from_either_bit_passes_strict_mode() {
    let style = 0x11;
    let codestream = |segments: &[(u32, Vec<u8>)]| {
        Single {
            width: 1,
            height: 3,
            ssiz: 7,
            layers: 1,
            levels: 0,
            style,
            qcd: &[1 << 5, 8 << 3],
            rgn: None,
            ht: None,
        }
        .codestream(&first_packet(2, segments))
    };
    let decode = |data: &[u8], mode| {
        let cs = Codestream::parse(data, mode)?;
        let planes = Decoder::new().decode_planes(&cs, data, &DecodeRequest::new())?;
        Ok::<_, Error>((
            integers(planes.planes()[0].samples()),
            planes.warnings().to_vec(),
        ))
    };
    let mut segments = code_passes(&bypassed_column(false), style);
    // The passes' bits 01 and 1101, padded from 0.
    assert_eq!((&segments[1].1, &segments[3].1), (&vec![0x55], &vec![0xD5]));
    assert_eq!(decoded_integers(&codestream(&segments)), [94, 127, 131]);
    // From 1.
    segments[1].1 = vec![0x6A];
    segments[3].1 = vec![0xDA];
    let data = codestream(&segments);
    assert_eq!(decoded_integers(&data), [94, 127, 131]);
    assert_eq!(
        decode(&data, Mode::Lenient),
        Ok((vec![94, 127, 131], vec![]))
    );
    // Neither: 1011.
    segments[3].1 = vec![0xDB];
    let data = codestream(&segments);
    let wrong = Warning::BadTermination { tile: 0 };
    assert_eq!(decode(&data, Mode::Strict), Err(Error::Strict(wrong)));
    assert_eq!(
        decode(&data, Mode::Lenient),
        Ok((vec![94, 127, 131], vec![]))
    );
}

/// The last byte of a raw segment is not 0xFF (T.800 D.6): either of
/// [`bypassed`]'s raw segments, each its significance propagation and
/// refinement passes' bits, with 0xFF after it decodes to the same samples,
/// the 0xFF unread, and is warned of, which a strict decode refuses, and
/// so does a transcode, which copies only what it can read whole.
#[test]
fn a_raw_segment_ending_with_ff_fails_strict_mode() {
    use crate::transcoder::{TranscodeParams, Transcoder};
    let wrong = Warning::BadTermination { tile: 0 };
    for segment in [1, 3] {
        let mut segments = code_passes(&bypassed_column(false), 0x01);
        segments[segment].1.push(0xFF);
        let data = Single {
            width: 1,
            height: 3,
            ssiz: 7,
            layers: 1,
            levels: 0,
            style: 0x01,
            qcd: &[1 << 5, 8 << 3],
            rgn: None,
            ht: None,
        }
        .codestream(&first_packet(2, &segments));
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, &data, &DecodeRequest::new())
            .unwrap();
        assert_eq!(integers(planes.planes()[0].samples()), [94, 127, 131]);
        let warnings = planes.warnings();
        assert_eq!(warnings, std::slice::from_ref(&wrong), "segment {segment}");
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let strict = Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new());
        assert_eq!(
            strict.err(),
            Some(Error::Strict(wrong.clone())),
            "segment {segment}"
        );
        let transcoded = Transcoder::new(TranscodeParams::new()).transcode(&cs, &data);
        assert_eq!(
            transcoded.err(),
            Some(Error::Strict(wrong.clone())),
            "segment {segment}"
        );
    }
    // Without the 0xFF it transcodes.
    let segments = code_passes(&bypassed_column(false), 0x01);
    let data = Single {
        width: 1,
        height: 3,
        ssiz: 7,
        layers: 1,
        levels: 0,
        style: 0x01,
        qcd: &[1 << 5, 8 << 3],
        rgn: None,
        ht: None,
    }
    .codestream(&first_packet(2, &segments));
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    Transcoder::new(TranscodeParams::new())
        .transcode(&cs, &data)
        .unwrap();
}

/// A coefficient under a region-of-interest shift s belongs to the region
/// where one of its first Mb bits is set, and is then those Mb bits; one
/// with none set is of the background, and is the bits after its first s
/// (T.800 H.1, Formulae H-1 and H-3). Here s is the 8 of Mb, in a 10-bit
/// component: 2^s coded is 1 of the region, as is 2^(s + 1) - 1, and
/// 2^s - 1 is the background's 255.
#[test]
fn a_region_of_interest_shift_divides_at_its_power_of_two() {
    for (coded, negative, sample) in [
        (0x0100, false, 512 + 1),
        (0x0100, true, 512 - 1),
        (0x01FF, false, 512 + 1),
        (0x00FF, false, 512 + 255),
        (0x00FF, true, 512 - 255),
        (0x0080, true, 512 - 128),
        (0x0001, false, 512 + 1),
        (0xFFFF, true, 512 - 255),
        (0x8000, false, 512 + 128),
        (0x80FF, false, 512 + 128),
    ] {
        let passes = lone_passes(coded, negative, false);
        let planes = (passes.len() as u32).div_ceil(3);
        let packet = first_packet(16 - planes, &code_passes(&passes, 0));
        let data = Single {
            width: 1,
            height: 1,
            ssiz: 9,
            layers: 1,
            levels: 0,
            style: 0,
            qcd: &[1 << 5, 8 << 3],
            rgn: Some(8),
            ht: None,
        }
        .codestream(&packet);
        assert_eq!(
            decoded_integers(&data),
            [sample],
            "{coded:#x}, negative {negative}"
        );
    }
}

/// An 8 by 8 image of one `precision`-bit component and no decomposition
/// level, coded reversibly or not, in Part 1 or HT code-blocks, with a
/// region of interest over its first four columns, which hold a ramp, and
/// a background 5 above mid-grey: its codestream, the offset of the RGN
/// marker segment's shift, that shift, and its one sub-band's Mb.
fn region_over_a_flat_background(
    precision: u8,
    reversible: bool,
    ht: bool,
) -> (Vec<u8>, usize, u8, u8) {
    use crate::{
        EncodeParams, Encoder,
        encode::{BlockStyle, PlanarImage, PlaneRef, Quantisation, Roi},
    };

    let (w, h) = (8u32, 8u32);
    let mid = 1i32 << (precision - 1);
    let samples: Vec<i32> = (0..h as i32)
        .flat_map(|y| (0..w as i32).map(move |x| (x, y)))
        .map(|(x, y)| {
            if x < 4 {
                (16 * x + 20 * y) << (precision - 8)
            } else {
                mid + 5
            }
        })
        .collect();
    let comps = [PlaneRef::new(&*samples, w, h, w as usize).precision(precision, false)];
    let style = if ht { BlockStyle::HT } else { BlockStyle::NONE };
    let params = EncodeParams::builder()
        .reversible(reversible)
        .levels(0)
        .block_style(style)
        // A step of one code value.
        .quantisation(Quantisation::new().step(0.5f64.powi(precision.into())))
        .roi(Roi::new().rect(0, 0, 4, 8))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(w, h, &comps))
        .unwrap();
    let find = |marker: u8| {
        (0..bytes.len() - 1)
            .find(|&i| bytes[i] == 0xFF && bytes[i + 1] == marker)
            .unwrap()
    };
    // Lrgn, Crgn of one byte, Srgn (Maxshift), then SPrgn.
    let rgn = find(0x5E);
    assert_eq!(bytes[rgn + 5], 0, "Maxshift");
    // Sqcd's guard bits, and the exponent in SPqcd's first five bits.
    let qcd = find(0x5C);
    let mb = (bytes[qcd + 4] >> 5) + (bytes[qcd + 5] >> 3) - 1;
    let shift = bytes[rgn + 6];
    (bytes, rgn + 6, shift, mb)
}

/// A coefficient of the background under a region-of-interest shift s
/// keeps the last Mb of its Mb + s bit-planes (T.800 H.1 step 4, Formulae
/// H-1 and H-2): its first s are discarded, which where s passes Mb take
/// in its bits from 2^Mb up, bits E-2 leaves no conforming encoder to
/// write. A decode cuts them and warns, which strict mode fails on. Here
/// the RGN shift of an image with a region over its first four columns
/// and a background 5 above mid-grey is raised by d planes, at least Mb,
/// so that every coefficient decodes 2^d times larger: the region comes
/// down by the new shift as it came down by the old, and the background,
/// 5 x 2^d, keeps no bit and is mid-grey, where it came out 5 x 2^d above
/// it, at the top of the range. Through the line-based paths and, past
/// the bit-planes they take (29 of the 5/3 at no level, 16 bits of the
/// 9/7), the whole tile's, and past the 62 bit-planes a code-block
/// decoder holds; of Part 1 and HT code-blocks, 5/3 and 9/7; on the
/// caller's thread and over two.
#[test]
fn background_bits_past_mb_under_a_region_shift_are_cut() {
    use crate::decode::{Executor, ScopedThreads};

    let two = ScopedThreads::new(2);
    let _spread = SpreadEvery::new();
    let tile = Warning::BackgroundPastMb { tile: 0 };
    // Each case's precision, transform and code-blocks, and the bit-planes
    // the raised shift takes Mb and the shift to at least.
    for (precision, reversible, ht, least) in [
        (8, true, false, 0),
        (8, true, true, 0),
        (8, false, false, 0),
        (8, false, true, 0),
        (8, true, false, 30),
        (8, true, true, 30),
        (17, false, false, 0),
        (17, false, true, 0),
        (8, true, false, 68),
    ] {
        let (bytes, at, shift, mb) = region_over_a_flat_background(precision, reversible, ht);
        let d = mb.max(u8::saturating_sub(least, mb + shift));
        let mut raised = bytes.clone();
        raised[at] = shift + d;
        let case = format!(
            "{precision} bits, reversible {reversible}, HT {ht}, Mb {mb}, shift {shift} + {d}"
        );
        let decode = |data: &[u8], mode: Mode, executor: Option<&dyn Executor>| {
            let cs = Codestream::parse(data, mode).unwrap();
            let mut req = DecodeRequest::new();
            if let Some(executor) = executor {
                req = req.parallel_in(executor);
            }
            Decoder::new().decode_planes(&cs, data, &req)
        };
        let before = decode(&bytes, Mode::Strict, None).unwrap();
        assert_eq!(before.warnings(), [], "{case}");
        let before = &before.planes()[0];
        let mid = 1i64 << (precision - 1);
        assert!((mid + 4..=mid + 6).contains(&before.get(7, 7)), "{case}");
        for executor in [None, Some(&two as &dyn Executor)] {
            let at = format!("{case}, on threads {}", executor.is_some());
            assert_eq!(
                decode(&raised, Mode::Strict, executor).err(),
                Some(Error::Strict(tile.clone())),
                "{at}"
            );
            let after = decode(&raised, Mode::Lenient, executor).unwrap();
            assert_eq!(after.warnings(), std::slice::from_ref(&tile), "{at}");
            let after = &after.planes()[0];
            for (x, y) in (0..8).flat_map(|y| (0..8).map(move |x| (x, y))) {
                let want = if x < 4 { before.get(x, y) } else { mid };
                assert_eq!(after.get(x, y), want, "{at}: ({x}, {y})");
            }
        }
    }
}

/// An 8-bit image of 4 by 4 samples at no decomposition level, or of 8 by
/// 8 at one, reversible or under the 9/7 at a step of 1, whose LL
/// sub-band, of Mb 8, has one code-block of 7 zero bit-planes and one pass
/// of `bytes`, its length written in `wider` bits more than it needs, and
/// whose other sub-bands have none: of Part 1's code-blocks (`style` 0),
/// HT ones (`HT`) or both kinds (`HT | MIXED`, T.814 A.4), the last two in
/// an HTJ2K codestream that says so (Ccap15 HTONLY or HTMIXED, MAGB 8, and
/// HTIRV where it is irreversible).
fn one_pass(bytes: &[u8], wider: u32, (levels, reversible): (u8, bool), style: u8) -> Vec<u8> {
    use crate::codestream::block_style::{HT, MIXED};
    let len = bytes.len() as u32;
    let fewest = (u32::BITS - len.leading_zeros()).saturating_sub(3);
    let mut w = BitWriter::new();
    w.bits(0b11, 2);
    for _ in 0..7 {
        w.bit(0);
    }
    w.bit(1);
    pass_count(&mut w, 1);
    for _ in 0..fewest + wider {
        w.bit(1);
    }
    w.bit(0);
    w.bits(len, 3 + fewest + wider);
    let mut packets = w.finish();
    packets.extend_from_slice(bytes);
    // The empty packet of the level's three sub-bands.
    if levels > 0 {
        packets.push(0);
    }
    // Each sub-band's exponent; under the 9/7 a mantissa of 0 after it.
    let mut qcd = vec![if reversible { 1 << 5 } else { 1 << 5 | 2 }];
    for eps in [8u8, 9, 9, 10].iter().take(1 + 3 * usize::from(levels)) {
        qcd.push(eps << 3);
        if !reversible {
            qcd.push(0);
        }
    }
    let ccap15 = if style & MIXED != 0 { 3 << 14 } else { 0 } | u16::from(!reversible) << 5;
    let mut data = Single {
        width: 4 << levels,
        height: 4 << levels,
        ssiz: 7,
        layers: 1,
        levels,
        style,
        qcd: &qcd,
        rgn: None,
        ht: (style & HT != 0).then_some(ccap15),
    }
    .codestream(&packets);
    if !reversible {
        // COD's wavelet, its last byte: the 9/7.
        let cod = data.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
        data[cod + 13] = 0;
    }
    data
}

/// A code-block in a tile-component of both kinds (T.814 A.4) whose first
/// length could be an HT code-block's, as T.800's written in more bits
/// than it needs is (B.10.7.1), and whose bytes read as an HT cleanup
/// segment, is an HT code-block only where that reading keeps to T.814:
/// one that breaks a "shall" of it is no HT code-block of a conforming
/// codestream, and A.4's NOTE takes it for T.800's. Here the reviewer's
/// two blocks of 15 bytes, which read as an HT cleanup segment with 0xFF
/// at byte Pcup-1 (7.1.1) and as one with a quad whose exponent bound U_q
/// none of its samples reaches (7.3.2), decode in either mode to the
/// samples their bytes give as T.800's passes in a Part 1 codestream, with
/// no warning: the first came out other samples with
/// `Warning::BadHtCodeBlock`, the second other samples with none, and a
/// strict decode refused both. An HT cleanup segment the HT coder makes
/// still decodes as an HT code-block. Reversibly and under the 9/7, at no
/// level and at one, where an irreversible decode holds the LL sub-band
/// as Tier-1 gives it ([`HELD_I16`](crate::pipeline::HELD_I16)), into which
/// the HT decoder writes an HT code-block's samples itself.
#[test]
fn a_code_block_of_either_kind_that_breaks_t814_as_ht_is_part_1s() {
    use crate::codestream::block_style::{HT, MIXED};
    use crate::pipeline::STRIPS_ONLY;
    let pcup_ff = [
        0x00, 0xEE, 0x67, 0x5F, 0x0B, 0xA5, 0x1E, 0xC8, 0x25, 0xFF, 0x71, 0x48, 0x62, 0xE5, 0x00,
    ];
    let short_uq = [
        0x05, 0x4D, 0x35, 0xDB, 0xB8, 0xD3, 0x1C, 0x16, 0x0E, 0x28, 0x9A, 0x89, 0x12, 0xD5, 0x00,
    ];
    // Magnitudes of one bit-plane, with the sign in bit 31.
    let data: Vec<u32> = (0..16u32)
        .map(|i| match i % 5 {
            0 | 3 => 1,
            1 => 1 | 1 << 31,
            _ => 0,
        })
        .collect();
    let ht = ht_cleanup(&data, (4, 4), 1);
    // Each decoded straight into a level's lines, as a small image is, and
    // from the strips, which hold a sub-band as Tier-1 gives it.
    let decode = |bytes: &[u8], mode: Mode| {
        let cs = Codestream::parse(bytes, mode).unwrap();
        let [direct, strips] = [false, true].map(|strips| {
            STRIPS_ONLY.with(|s| s.set(strips));
            let image = Decoder::new().decode(&cs, bytes, &DecodeRequest::new());
            STRIPS_ONLY.with(|s| s.set(false));
            let image = image.unwrap_or_else(|e| panic!("{mode:?}: {e}"));
            (image.as_u8().unwrap().to_vec(), image.warnings().to_vec())
        });
        assert_eq!(direct, strips, "{mode:?}");
        direct
    };
    for shape in [(0, true), (1, true), (0, false), (1, false)] {
        for (name, bytes) in [("Pcup-1", &pcup_ff[..]), ("U_q", &short_uq[..])] {
            let at = format!("{name}, levels and reversible {shape:?}");
            let want = decode(&one_pass(bytes, 0, shape, 0), Mode::Strict);
            assert_eq!(want.1, [], "{at}");
            // In the fewest bits, the length begins with a 1: T.800's.
            let fewest = one_pass(bytes, 0, shape, HT | MIXED);
            let wider = one_pass(bytes, 2, shape, HT | MIXED);
            for mode in [Mode::Lenient, Mode::Strict] {
                assert_eq!(decode(&fewest, mode), want, "{at}, fewest bits, {mode:?}");
                assert_eq!(decode(&wider, mode), want, "{at}, wider, {mode:?}");
            }
        }
        let at = format!("HT, levels and reversible {shape:?}");
        let want = decode(&one_pass(&ht, 1, shape, HT), Mode::Strict);
        assert_eq!(want.1, [], "{at}");
        let as_part1 = decode(&one_pass(&ht, 1, shape, 0), Mode::Lenient);
        assert_ne!(want.0, as_part1.0, "{at}");
        let mixed = one_pass(&ht, 1, shape, HT | MIXED);
        for mode in [Mode::Lenient, Mode::Strict] {
            assert_eq!(decode(&mixed, mode), want, "{at}, {mode:?}");
        }
        if shape == (0, true) {
            let samples: Vec<u8> = data
                .iter()
                .map(|&m| if m >> 31 != 0 { 127 } else { 128 + m as u8 })
                .collect();
            assert_eq!(want.0, samples, "{at}");
        }
    }
}

/// A 1x1 tile-component under one decomposition level has a resolution
/// level 1 whose one precinct holds no code-block (T.800 Formulae B-14 to
/// B-16), and whose packet is in every layer all the same, empty (B.6,
/// B.9). Here two layers under LRCP: the second layer's passes of the one
/// LL code-block come after the first layer's empty packet. The lone LL
/// coefficient is the sample (F.3.6).
#[test]
fn packets_of_an_empty_precinct_are_in_every_layer() {
    for (sample, magnitude, negative) in [(219, 91, false), (37, 91, true)] {
        let passes = lone_passes(magnitude, negative, false);
        let segments = code_passes(&passes, 0);
        let (count, body) = (segments[0].0, &segments[0].1);
        assert_eq!(count, 19);
        let cut = body.len() / 2;

        let mut packets = Vec::new();
        // Mb is 2 + 8 - 1 for the LL subband: 2 zero bit-planes over 7.
        let mut w = BitWriter::new();
        w.bits(0b11, 2);
        w.bits(0b001, 3);
        pass_count(&mut w, 10);
        let lblock = block_length(&mut w, 3, 10, cut as u32);
        packets.extend_from_slice(&w.finish());
        packets.extend_from_slice(&body[..cut]);
        packets.push(0);
        let mut w = BitWriter::new();
        w.bits(0b11, 2);
        pass_count(&mut w, 9);
        block_length(&mut w, lblock, 9, (body.len() - cut) as u32);
        packets.extend_from_slice(&w.finish());
        packets.extend_from_slice(&body[cut..]);
        packets.push(0);

        let data = Single {
            width: 1,
            height: 1,
            ssiz: 7,
            layers: 2,
            levels: 1,
            style: 0,
            qcd: &[2 << 5, 8 << 3, 9 << 3, 9 << 3, 10 << 3],
            rgn: None,
            ht: None,
        }
        .codestream(&packets);
        assert_eq!(decoded_integers(&data), [sample]);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let image = Decoder::new()
            .decode(&cs, &data, &DecodeRequest::new())
            .unwrap();
        assert_eq!(image.as_u8().unwrap(), [sample as u8]);
        assert_eq!(image.warnings(), []);
    }
}

/// The decodes this thread has made with their tiles at once.
fn at_once() -> usize {
    super::at_once::AT_ONCE.get()
}

/// A busy image of `channels` channels cut into tiles `tile` samples a
/// side, encoded with Part 1's defaults.
fn tiled(width: u32, height: u32, channels: u8, tile: u32, reversible: bool) -> Vec<u8> {
    use crate::encode::Tiles;
    use crate::{EncodeParams, Encoder, ImageRef};

    let px = busy_image(width, height, channels, width ^ height ^ tile);
    let stride = width as usize * usize::from(channels);
    let params = EncodeParams::builder()
        .reversible(reversible)
        .tiles(Tiles::new(tile, tile))
        .build()
        .unwrap();
    Encoder::new(params)
        .encode(&ImageRef::new(&px, width, height, stride, channels))
        .unwrap()
}

/// An image of many tiles, spread over threads, is decoded with its tiles
/// at once, and gives what a decode on one thread gives: pixels, planes,
/// warnings and reach, for both wavelets and sample types, at several
/// reductions, whole, in a region and with its rows flipped, on each
/// executor however its jobs run.
#[test]
fn tiles_decoded_at_once_match_one_thread() {
    let executors = executors();
    let mut decoder = Decoder::new();
    let (mut compared, mut taken) = (0, 0);
    // The last is of few tiles: on the executors of more threads a few are
    // decoded at a time, each spread over a share of the threads.
    for (width, height, channels, tile) in [
        (300, 200, 3, 64),
        (257, 131, 4, 50),
        (200, 180, 1, 37),
        (300, 200, 3, 100),
    ] {
        for (reversible, fixed) in [(false, false), (false, true), (true, false)] {
            let bytes = tiled(width, height, channels, tile, reversible);
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            for reduce in [0, 1, cs.max_reduce()] {
                let whole = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                let shape = cs.decoded_shape(&whole).unwrap();
                let (w, h) = (shape.width, shape.height);
                let requests = [
                    whole.clone(),
                    whole.clone().flip_rows(true),
                    // A region that misses the first tiles of each row.
                    whole.clone().region(w / 4, h / 5, w * 2 / 3, h * 3 / 5),
                    whole
                        .clone()
                        .region(w / 4, h / 5, w * 2 / 3, h * 3 / 5)
                        .flip_rows(true),
                    whole.clone().float_planes(true),
                ];
                for (i, req) in requests.into_iter().enumerate() {
                    // What pixels and what planes can be asked for of it.
                    let to_pixels = req.clone().float_planes(false);
                    let to_planes = req.clone().flip_rows(false);
                    let pixels = decoder.decode(&cs, &bytes, &to_pixels);
                    let planes = decoder.decode_planes(&cs, &bytes, &to_planes);
                    assert!(pixels.is_ok() && planes.is_ok());
                    let before_all = at_once();
                    for ex in &executors {
                        let to_pixels = to_pixels.clone().parallel_in(ex.as_ref());
                        let to_planes = to_planes.clone().parallel_in(ex.as_ref());
                        let at = format!(
                            "{width}x{height}x{channels} in {tile}s, rev {reversible} fixed \
                             {fixed} reduce {reduce} {req:?}"
                        );
                        let before = at_once();
                        assert!(
                            decoder.decode(&cs, &bytes, &to_pixels) == pixels,
                            "{at}: pixels"
                        );
                        assert!(
                            decoder.decode_planes(&cs, &bytes, &to_planes) == planes,
                            "{at}: planes"
                        );
                        compared += 2;
                        taken += at_once() - before;
                    }
                    // The largest image's regions too, at full size.
                    if (width, tile, reduce, i) == (300, 64, 0, 2) {
                        assert!(at_once() > before_all, "no region with its tiles at once");
                    }
                }
            }
        }
    }
    // Not those of images reduced to a few samples, of regions of a few
    // tiles, or of more threads than twice the tiles.
    assert!(
        taken * 3 > compared,
        "{taken} of {compared} decodes with tiles at once"
    );
}

thread_local! {
    /// The group of a [`Noting`] executor's that this thread's job runs in.
    static GROUP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Whether this thread's job has yet to make its first run in a group.
    static FIRST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// An executor of groups on threads of its own that notes the runs a
/// decode makes: the jobs of each run, and for each run in one group that
/// group and the group of the thread that made it.
///
/// A decode hands its tiles to whichever job asks first, so a job whose
/// thread starts late, as on a loaded machine, could find them all taken.
/// Each job's first run in a group waits until every job of the run has
/// made one, so that each job decodes a tile whatever order its thread
/// starts in: the runs this executor is given have a tile for every job.
struct Noting {
    threads: usize,
    groups: usize,
    runs: std::sync::Mutex<Vec<usize>>,
    asked: std::sync::Mutex<Vec<(usize, Option<usize>)>>,
    /// The jobs of the latest run that have made their first run in a
    /// group, and the jobs of that run.
    arrived: std::sync::Mutex<(usize, usize)>,
    all_arrived: std::sync::Condvar,
}

impl Noting {
    fn new(threads: usize, groups: usize) -> Self {
        Self {
            threads,
            groups,
            runs: std::sync::Mutex::default(),
            asked: std::sync::Mutex::default(),
            arrived: std::sync::Mutex::default(),
            all_arrived: std::sync::Condvar::new(),
        }
    }

    /// Runs each job on a thread of its own, in the group `group` gives it.
    fn each(count: usize, job: &(dyn Fn(usize) + Sync), group: &(dyn Fn(usize) -> usize + Sync)) {
        std::thread::scope(|s| {
            for i in 0..count {
                s.spawn(move || {
                    GROUP.set(Some(group(i)));
                    job(i);
                });
            }
        });
    }
}

impl crate::decode::Executor for Noting {
    fn threads(&self) -> usize {
        self.threads
    }

    fn groups(&self) -> usize {
        self.groups
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.runs.lock().unwrap().push(count);
        *self.arrived.lock().unwrap() = (0, count);
        let first = |i: usize| {
            FIRST.set(true);
            job(i);
        };
        Self::each(count, &first, &|i| i % self.groups);
    }

    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        self.asked.lock().unwrap().push((group, GROUP.get()));
        if FIRST.replace(false) {
            let mut arrived = self.arrived.lock().unwrap();
            arrived.0 += 1;
            self.all_arrived.notify_all();
            let (arrived, waited) = self
                .all_arrived
                .wait_timeout_while(arrived, std::time::Duration::from_secs(30), |a| a.0 < a.1)
                .unwrap();
            drop(arrived);
            assert!(!waited.timed_out(), "a job of the run claimed no tile");
        }
        Self::each(count, job, &|_| group);
    }
}

/// Tiles decoded at once, each over a share of the threads, have their
/// jobs run in the group their own job is in, on an executor of one group
/// or several, and give what a decode on one thread gives. The tiles' jobs
/// are as many as the groups divide, so that each group has as many tiles
/// at a time: one more job where that leaves a tile three threads, and
/// fewer where it does not.
#[test]
fn tiles_decoded_at_once_stay_in_their_jobs_group() {
    let mut decoder = Decoder::new();
    #[cfg(feature = "parallel")]
    let mut on_pools = 0;
    // An image in tiles of 100, the threads, and the jobs its tiles have
    // on one group, two and three.
    for (width, height, threads, jobs) in [
        // Six tiles on eight threads: two jobs of four threads.
        (300, 200, 8, [2, 2, 2]),
        // Nine on sixteen: three jobs of five threads, or four of four.
        (300, 300, 16, [3, 4, 3]),
        // Fifteen on sixteen: five jobs of three threads. Six would have
        // two threads each, so two groups have four jobs and three three.
        (500, 300, 16, [5, 4, 3]),
    ] {
        let bytes = tiled(width, height, 3, 100, false);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let tiles = (width / 100 * (height / 100)) as usize;
        let req = DecodeRequest::new();
        let pixels = decoder.decode(&cs, &bytes, &req);
        let planes = decoder.decode_planes(&cs, &bytes, &req);
        assert!(pixels.is_ok() && planes.is_ok());
        for groups in 1..=3 {
            let at = format!("{tiles} tiles, {threads} threads, {groups} groups");
            let noting = Noting::new(threads, groups);
            let before = at_once();
            let threaded = req.clone().parallel_in(&noting);
            assert!(decoder.decode(&cs, &bytes, &threaded) == pixels, "{at}");
            assert!(
                decoder.decode_planes(&cs, &bytes, &threaded) == planes,
                "{at}"
            );
            assert_eq!(at_once() - before, 2, "{at}");
            // One run of each decode's tiles, and no tile's jobs among the
            // runs that spread over every group.
            let jobs = jobs[groups - 1];
            assert_eq!(noting.runs.into_inner().unwrap(), [jobs, jobs], "{at}");
            let asked = noting.asked.into_inner().unwrap();
            assert_eq!(asked.len(), 2 * tiles, "{at}: a run for each tile");
            for &(group, from) in &asked {
                assert_eq!(Some(group), from, "{at}");
            }
            // Each group with a job has tiles.
            for group in 0..groups.min(jobs) {
                assert!(asked.iter().any(|&(g, _)| g == group), "{at}");
            }
        }
        // On rayon's pools, a group each, which run a group's jobs on its
        // pool alone: at once where the tiles are enough for the threads.
        #[cfg(feature = "parallel")]
        for sizes in [&[4, 4][..], &[8, 8], &[3, 3, 3]] {
            let pools: Vec<rayon::ThreadPool> = sizes
                .iter()
                .map(|&threads| {
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .build()
                        .unwrap()
                })
                .collect();
            let before = at_once();
            let threaded = req.clone().parallel_in(&pools);
            assert!(
                decoder.decode(&cs, &bytes, &threaded) == pixels,
                "{sizes:?}"
            );
            assert!(
                decoder.decode_planes(&cs, &bytes, &threaded) == planes,
                "{sizes:?}"
            );
            on_pools += at_once() - before;
        }
    }
    #[cfg(feature = "parallel")]
    assert!(on_pools >= 8, "{on_pools} decodes at once on pools");
}

/// An executor that says nothing of groups runs the jobs of a run in one
/// as it runs any: each once.
#[test]
fn a_run_in_a_group_is_a_run_where_an_executor_has_none() {
    use crate::decode::{Executor, ScopedThreads};

    let executors: [&dyn Executor; 3] = [
        &ScopedThreads::new(3),
        &InTurn { reverse: false },
        &InGroups(InTurn { reverse: true }, 2),
    ];
    for executor in executors {
        let ran = std::sync::Mutex::new(vec![0; 5]);
        executor.run_in(1, 5, &|i| ran.lock().unwrap()[i] += 1);
        assert_eq!(ran.into_inner().unwrap(), [1; 5]);
    }
}

/// The output's split between the rows of tiles counts against the limit
/// on decoded bytes before the tiles are decoded at once: a lock for each
/// row and a strip of every plane for each. Here 1,000 rows of tiles of 32
/// components take over a megabyte of them beside a megabyte of planes,
/// so under limits a megabyte apart the planes are decoded, in turn, where
/// the split does not fit.
#[test]
fn the_rows_of_tiles_decoded_at_once_count_against_the_limit() {
    use crate::encode::{PlanarImage, PlaneRef, Tiles};
    use crate::{EncodeParams, Encoder, Limits};

    let (width, height, count) = (8u32, 1000u32, 32usize);
    let samples = busy_image(width, height, 1, 9);
    let comps: Vec<_> = (0..count)
        .map(|_| PlaneRef::new(&*samples, width, height, width as usize))
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(0)
        .colour_transform(Some(false))
        .tiles(Tiles::new(width, 1))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(width, height, &comps))
        .unwrap();
    let threads = crate::decode::ScopedThreads::new(4);
    let req = DecodeRequest::new().parallel_in(&threads);
    let mut decoder = Decoder::new();
    // Whether a decode under `limit` succeeds, and with its tiles at once.
    let mut decode = |limit: u64| {
        let limits = Limits::default().max_decoded_bytes(limit);
        let cs = Codestream::parse(
            &bytes,
            crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
        )
        .unwrap();
        let before = at_once();
        let decoded = decoder.decode_planes(&cs, &bytes, &req).is_ok();
        (decoded, at_once() > before)
    };
    assert_eq!(decode(1 << 30), (true, true));
    let steps = (4..40).map(|k| decode(k << 18));
    let in_turn = steps.filter(|&taken| taken == (true, false)).count();
    assert!(in_turn >= 4, "{in_turn} limits of 256 KiB apart");
}

/// The pixels each job decodes a tile into count against the limit on
/// decoded bytes at the size they are made in: where grey, grey and alpha,
/// or RGB is widened to RGBA, four bytes each. The least limit that lets
/// the tiles be decoded at once is then past that of the image's own format
/// by the larger output and the larger tile of every job; a byte under it
/// the tiles are decoded in turn, into the same pixels.
#[test]
fn the_tiles_widened_at_once_count_against_the_limit() {
    use crate::Limits;

    let (side, tile, jobs) = (512u32, 128u32, 4usize);
    let threads = crate::decode::ScopedThreads::new(jobs);
    for channels in 1..4u8 {
        let bytes = tiled(side, side, channels, tile, true);
        let own = DecodeRequest::new().parallel_in(&threads);
        let rgba = own.clone().format(PixelFormat::Rgba8);
        // A fresh decoder's image under `limit`, and whether its tiles were
        // decoded at once.
        let decode = |req: &DecodeRequest<'_>, limit: u64| {
            let limits = Limits::default().max_decoded_bytes(limit);
            let cs = Codestream::parse(
                &bytes,
                crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
            )
            .unwrap();
            let before = at_once();
            let image = Decoder::new().decode(&cs, &bytes, req);
            (image, at_once() > before)
        };
        let least = |req: &DecodeRequest<'_>| {
            let (mut lo, mut hi) = (0u64, 1 << 30);
            assert!(decode(req, hi).1, "{channels} channels");
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if decode(req, mid).1 {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            lo
        };
        let limit = least(&rgba);
        let wider = u64::from(4 - channels);
        let output = wider * u64::from(side * side);
        let staged = wider * u64::from(tile * tile) * jobs as u64;
        assert_eq!(limit - least(&own), output + staged, "{channels} channels");
        let (at_once, (in_turn, taken)) = (decode(&rgba, limit).0, decode(&rgba, limit - 1));
        assert!(!taken, "{channels} channels");
        assert_eq!(in_turn.unwrap(), at_once.unwrap(), "{channels} channels");
    }
}

/// A tiled codestream whose code-blocks hold markers warns of each as a
/// decode on one thread does, in the tiles' order, and in strict mode
/// fails at the same one; a cancelled decode is cancelled.
#[test]
fn tiles_decoded_at_once_warn_and_fail_as_one_thread() {
    let mut bytes = tiled(300, 200, 3, 64, false);
    // Markers through each tile-part's packets, from its SOD to the next
    // SOT or the EOC: neither marker's bytes occur in packets.
    let starts: Vec<usize> = (0..bytes.len() - 1)
        .filter(|&i| bytes[i] == 0xFF && bytes[i + 1] == 0x93)
        .collect();
    assert!(starts.len() > 8);
    for sod in starts {
        let end = (sod + 2..bytes.len() - 1)
            .find(|&i| bytes[i] == 0xFF && matches!(bytes[i + 1], 0x90 | 0xD9))
            .unwrap();
        for at in (sod + 30..end.saturating_sub(2)).step_by(61) {
            bytes[at] = 0xFF;
            bytes[at + 1] = 0x95;
        }
    }
    let executors = executors();
    let mut decoder = Decoder::new();
    for mode in [Mode::Lenient, Mode::Strict] {
        let Ok(cs) = Codestream::parse(&bytes, mode) else {
            continue;
        };
        let req = DecodeRequest::new();
        let want = decoder.decode(&cs, &bytes, &req);
        if mode == Mode::Lenient {
            let image = want.as_ref().unwrap();
            let warned: std::collections::HashSet<u32> = image
                .warnings()
                .iter()
                .filter_map(|w| match w {
                    Warning::MarkerInCodeBlock { tile } => Some(*tile),
                    _ => None,
                })
                .collect();
            assert!(warned.len() > 2, "{} tiles warned", warned.len());
        } else {
            assert!(matches!(want, Err(Error::Strict(_))));
        }
        for ex in &executors {
            let before = at_once();
            let got = decoder.decode(&cs, &bytes, &req.clone().parallel_in(ex.as_ref()));
            assert!(got == want, "{mode:?}");
            // A decode that fails is not one with its tiles at once: it is
            // made again in turn, for that decode's error.
            assert_eq!(at_once() - before, usize::from(mode == Mode::Lenient));
        }
    }
    let cancel = AtomicBool::new(true);
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    for ex in &executors {
        let req = DecodeRequest::new()
            .cancel(&cancel)
            .parallel_in(ex.as_ref());
        assert_eq!(decoder.decode(&cs, &bytes, &req), Err(Error::Cancelled));
    }
}

/// Tiles decoded at once take more working memory than tiles in turn. A
/// decode whose limit holds only the tiles in turn decodes them so, as
/// does one whose layout limit holds one tile's layout and no more; with
/// room for a layout to each job and one kept, the tiles go at once.
#[test]
fn tiles_go_in_turn_where_the_limits_hold_no_more() {
    let bytes = tiled(300, 200, 3, 64, false);
    let pool = crate::decode::ScopedThreads::new(4);
    let req = DecodeRequest::new().parallel_in(&pool);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let want = Decoder::new().decode(&cs, &bytes, &DecodeRequest::new());
    assert!(want.is_ok());
    let decode = |limits: Limits| {
        let cs = Codestream::parse(
            &bytes,
            crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
        )
        .unwrap();
        let before = at_once();
        let got = Decoder::new().decode(&cs, &bytes, &req);
        (got, at_once() - before)
    };
    assert!(
        decode(Limits::default()) == (want.clone(), 1),
        "the default limits"
    );

    // The least the decode over threads takes with its tiles in turn: each
    // limit it does not fit says how much it had counted.
    let mut least = 1;
    let fitted = loop {
        match decode(Limits::default().max_decoded_bytes(least)) {
            (Err(Error::LimitExceeded { value, .. }), _) if value > least => least = value,
            other => break other,
        }
    };
    assert!(fitted == (want.clone(), 0), "in {least} bytes");

    // The least layout limit the tiles decode under, one at a time.
    let (mut low, mut high) = (0u64, 1 << 28);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if decode(Limits::default().max_layout_bytes(mid)).0.is_ok() {
            high = mid;
        } else {
            low = mid;
        }
    }
    assert!(
        decode(Limits::default().max_layout_bytes(high)) == (want.clone(), 0),
        "a layout limit of {high}"
    );
    // Four jobs, and the decoder's own.
    assert!(
        decode(Limits::default().max_layout_bytes(5 * high)) == (want, 1),
        "a layout limit of five times {high}"
    );
}

/// Tiles with no tile-part are filled, not decoded, and count toward the
/// reach as they do in turn, with the rest decoded at once.
#[test]
fn tiles_decoded_at_once_leave_those_with_no_tile_part() {
    let bytes = tiled(300, 200, 3, 64, true);
    // Cut before the last third of the tile-parts.
    let sots: Vec<usize> = (0..bytes.len() - 1)
        .filter(|&i| bytes[i] == 0xFF && bytes[i + 1] == 0x90)
        .collect();
    let cut = &bytes[..sots[sots.len() * 2 / 3]];
    let cs = Codestream::parse(cut, Mode::Lenient).unwrap();
    let mut decoder = Decoder::new();
    for req in [DecodeRequest::new(), DecodeRequest::new().flip_rows(true)] {
        let to_planes = req.clone().flip_rows(false);
        let pixels = decoder.decode(&cs, cut, &req);
        let planes = decoder.decode_planes(&cs, cut, &to_planes);
        assert!(!pixels.as_ref().unwrap().reach().is_complete());
        assert!(planes.is_ok());
        for ex in &executors() {
            let threaded = req.clone().parallel_in(ex.as_ref());
            assert!(decoder.decode(&cs, cut, &threaded) == pixels, "pixels");
            let threaded = to_planes.clone().parallel_in(ex.as_ref());
            assert!(
                decoder.decode_planes(&cs, cut, &threaded) == planes,
                "planes"
            );
        }
    }
    assert!(at_once() > 0);
}

/// Components of different sizes, in tiles whose rows each component has
/// its own rows of, decode at once into planes as on one thread.
#[test]
fn subsampled_tiles_decoded_at_once_match_one_thread() {
    use crate::encode::{PlanarImage, PlaneRef, Tiles};
    use crate::{EncodeParams, Encoder};

    let (width, height) = (512u32, 384u32);
    let luma = busy_image(width, height, 1, 3);
    let chroma = busy_image(width / 2, height / 2, 1, 5);
    let half = PlaneRef::new(&*chroma, width / 2, height / 2, width as usize / 2).subsampling(2, 2);
    let comps = [
        PlaneRef::new(&*luma, width, height, width as usize),
        half,
        half,
    ];
    let mut decoder = Decoder::new();
    for tile in [48, 50] {
        let params = EncodeParams::builder()
            .reversible(true)
            .tiles(Tiles::new(tile, tile))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode(&PlanarImage::new(width, height, &comps))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        for req in [
            DecodeRequest::new(),
            DecodeRequest::new().reduce(1),
            DecodeRequest::new().components(1..3),
            DecodeRequest::new().region(140, 80, 300, 240),
            DecodeRequest::new().upsample(true),
        ] {
            let planes = decoder.decode_planes(&cs, &bytes, &req);
            assert!(planes.is_ok(), "{req:?}");
            let before = at_once();
            for ex in &executors() {
                let threaded = req.clone().parallel_in(ex.as_ref());
                assert!(
                    decoder.decode_planes(&cs, &bytes, &threaded) == planes,
                    "tiles of {tile}, {req:?}"
                );
            }
            assert!(at_once() > before, "tiles of {tile}, {req:?}");
        }
    }
}

mod into_whole_levels {
    use proptest::prelude::*;

    use super::busy_image;
    use crate::encode::Roi;
    use crate::pipeline::{FILLED_DIRECT, STRIPS_ONLY};
    use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

    /// Code-blocks decoded straight into levels held whole give the
    /// pixels, reach and warnings, and the error, of code-blocks decoded
    /// into strips and gathered from them: for both wavelets, one to four
    /// components, code-blocks of 4 to 64 a side, with a region of
    /// interest and without, whole and cut short, with markers through the
    /// packet data, at every reduction, in fixed and floating point,
    /// leniently and strictly. Over the cases some levels are decoded
    /// straight into, and none where the decode is through strips, and
    /// some whole streams decode strictly with no error (a stream cut short
    /// lacks EOC, which strict mode refuses).
    #[test]
    fn code_blocks_decoded_into_whole_levels_decode_as_through_strips() {
        let filled = std::cell::Cell::new(0u64);
        let strict = std::cell::Cell::new(0u64);
        proptest!(ProptestConfig::with_cases(48), |(
            width in 1u32..140,
            height in 1u32..140,
            channels in 1u8..=4,
            reversible in any::<bool>(),
            levels in 0u8..=5,
            blocks in 2u32..=6,
            roi in any::<bool>(),
            seed in any::<u32>(),
            cut in proptest::option::of(0.3f64..1.0),
            marked in any::<bool>(),
        )| {
            let px = busy_image(width, height, channels, seed);
            let stride = width as usize * usize::from(channels);
            let image = ImageRef::new(&px, width, height, stride, channels);
            let mut params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .levels(levels)
                .code_blocks(1 << blocks, 1 << blocks);
            if roi {
                params = params.roi(Roi::new().rect(0, 0, width / 2 + 1, height / 2 + 1));
            }
            let mut bytes = Encoder::new(params.build().unwrap()).encode(&image).unwrap();
            if marked
                && let Some(sod) = bytes.windows(2).position(|p| p == [0xFF, 0x93])
            {
                let end = bytes.len() - 2;
                for at in (sod + 12..end.saturating_sub(2)).step_by(41) {
                    bytes[at] = 0xFF;
                    bytes[at + 1] = 0x95;
                }
            }
            let whole = cut.is_none();
            if let Some(cut) = cut {
                bytes.truncate(((bytes.len() as f64 * cut) as usize).max(1));
            }
            let mut decoder = Decoder::new();
            for mode in [Mode::Lenient, Mode::Strict] {
                let cs = match Codestream::parse(&bytes, mode) {
                    Ok(cs) => cs,
                    // Strict mode refuses a stream without EOC, and either
                    // mode one cut short in its main header.
                    Err(e) => {
                        prop_assert!(!whole, "{mode:?}: {e}");
                        continue;
                    }
                };
                for reduce in 0..=levels {
                    for fixed in [true, false] {
                        let req = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                        let before = FILLED_DIRECT.get();
                        STRIPS_ONLY.with(|s| s.set(true));
                        let strips = decoder.decode(&cs, &bytes, &req);
                        STRIPS_ONLY.with(|s| s.set(false));
                        prop_assert_eq!(FILLED_DIRECT.get(), before, "through strips");
                        let direct = decoder.decode(&cs, &bytes, &req);
                        filled.set(filled.get() + FILLED_DIRECT.get() - before);
                        prop_assert!(
                            direct == strips,
                            "{mode:?}, reduce {reduce}, fixed {fixed}: {:?} against {:?}",
                            direct.as_ref().map(|d| d.warnings().to_vec()),
                            strips.as_ref().map(|d| d.warnings().to_vec()),
                        );
                        if mode == Mode::Strict && direct.is_ok() {
                            strict.set(strict.get() + 1);
                        }
                    }
                }
            }
        });
        assert!(filled.get() > 0, "no level was decoded straight into");
        assert!(strict.get() > 0, "no stream decoded strictly");
    }

    /// A flat texture's code-blocks, which code nothing and are left
    /// undecoded, are zeros where a busy texture of its size decoded before
    /// it left its samples: decoded straight into the levels and through
    /// strips, in fixed and floating point, it decodes as on a decoder of
    /// its own.
    #[test]
    fn undecoded_code_blocks_are_zeros_where_another_textures_samples_were() {
        let (width, height, channels) = (32, 32, 3);
        let stride = width as usize * usize::from(channels);
        let encode = |px: &[u8]| {
            let image = ImageRef::new(px, width, height, stride, channels);
            Encoder::new(EncodeParams::second_life())
                .encode(&image)
                .unwrap()
        };
        let busy = encode(&busy_image(width, height, channels, 7));
        let flat = encode(&vec![128; stride * height as usize]);
        for strips in [false, true] {
            STRIPS_ONLY.with(|s| s.set(strips));
            for fixed in [true, false] {
                let req = DecodeRequest::new().fixed_point(fixed);
                let decode = |decoder: &mut Decoder, bytes: &[u8]| {
                    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
                    decoder.decode(&cs, bytes, &req).unwrap()
                };
                let want = decode(&mut Decoder::new(), &flat);
                let mut decoder = Decoder::new();
                decode(&mut decoder, &busy);
                let got = decode(&mut decoder, &flat);
                assert!(got == want, "strips {strips}, fixed {fixed}");
            }
        }
        STRIPS_ONLY.with(|s| s.set(false));
    }

    /// The halves of a level's odd lines, decoded straight into and left
    /// unwritten until a code-block of LH or HH is decoded, are zeros
    /// wherever none of theirs was once one is, where a busy texture of
    /// the size decoded before left its samples: a texture busy in its last
    /// quarter alone, whose first rows of code-blocks code nothing, decodes
    /// as on a decoder of its own, in fixed and floating point.
    #[test]
    fn odd_lines_left_unwritten_are_zeros_where_another_textures_samples_were() {
        let (width, height, channels) = (64usize, 64usize, 3usize);
        let stride = width * channels;
        let encode = |px: &[u8]| {
            let image = ImageRef::new(px, width as u32, height as u32, stride, channels as u8);
            let params = EncodeParams::second_life()
                .into_builder()
                .code_blocks(8, 8)
                .build()
                .unwrap();
            Encoder::new(params).encode(&image).unwrap()
        };
        let busy_px = busy_image(width as u32, height as u32, channels as u8, 7);
        let mut corner_px = vec![128; stride * height];
        for y in 40..height {
            let row = y * stride + 40 * channels..(y + 1) * stride;
            corner_px[row.clone()].copy_from_slice(&busy_px[row]);
        }
        let (busy, corner) = (encode(&busy_px), encode(&corner_px));
        for fixed in [true, false] {
            let req = DecodeRequest::new().fixed_point(fixed);
            let decode = |decoder: &mut Decoder, bytes: &[u8]| {
                let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
                decoder.decode(&cs, bytes, &req).unwrap()
            };
            let want = decode(&mut Decoder::new(), &corner);
            let mut decoder = Decoder::new();
            decode(&mut decoder, &busy);
            let got = decode(&mut decoder, &corner);
            assert!(got == want, "fixed {fixed}");
        }
    }

    /// The odd lines of zeros of a level held whole whose first lifting
    /// step is skipped, which its second step writes rather than reads
    /// (`Ops::second_from_zeros`), are that step's own where a busy texture
    /// of the size decoded before left its samples: short prefixes of a
    /// texture of 256 by 256, whose finer levels' LH and HH code-blocks
    /// code nothing, decode as on a decoder of their own, in fixed and
    /// floating point.
    #[test]
    fn second_step_odd_lines_ignore_another_textures_samples() {
        let (width, height, channels) = (256u32, 256u32, 3u8);
        let stride = width as usize * usize::from(channels);
        let px = busy_image(width, height, channels, 7);
        let image = ImageRef::new(&px, width, height, stride, channels);
        let busy = Encoder::new(EncodeParams::second_life())
            .encode(&image)
            .unwrap();
        for fixed in [true, false] {
            let req = DecodeRequest::new().fixed_point(fixed);
            let decode = |decoder: &mut Decoder, bytes: &[u8]| {
                let cs = Codestream::parse(bytes, Mode::Lenient).unwrap();
                decoder.decode(&cs, bytes, &req).unwrap()
            };
            for len in [600, 1500, 4000] {
                let prefix = &busy[..len.min(busy.len())];
                let want = decode(&mut Decoder::new(), prefix);
                let mut decoder = Decoder::new();
                decode(&mut decoder, &busy);
                let got = decode(&mut decoder, prefix);
                assert!(got == want, "fixed {fixed}, {len} bytes");
            }
        }
    }
}

mod lines_together {
    use proptest::prelude::*;

    use super::super::{HELD_WRITTEN, RUNS_WRITTEN};
    use super::busy_image;
    use crate::pipeline::{LINES_ALONE, LOADED_ONLY, TAKEN_HELD};
    use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

    /// What the decodes `f` makes on this thread add to `counter`.
    fn counted<R>(
        counter: &'static std::thread::LocalKey<std::cell::Cell<u64>>,
        f: impl FnOnce() -> R,
    ) -> (R, u64) {
        let before = counter.get();
        let r = f();
        (r, counter.get() - before)
    }

    /// The lines of chains of no level, written a row of code-blocks at a
    /// time and joined into one where they follow one another, give the
    /// pixels, reach and warnings, and the error, of each line pulled and
    /// written alone: one to four components and an alpha in floating
    /// point, both wavelets, code-blocks of 4 to 64 a side, rows written
    /// last first and a region, whole and cut short, at every reduction,
    /// in fixed and floating point. Over the cases some tiles' lines are
    /// written a row at a time, and none where each is written alone;
    /// some streams are whole, and every decode of one gives an image.
    #[test]
    fn lines_packed_together_decode_as_each_alone() {
        let runs = std::cell::Cell::new(0u64);
        let whole_decodes = std::cell::Cell::new(0u64);
        proptest!(ProptestConfig::with_cases(48), |(
            width in 1u32..200,
            height in 1u32..200,
            channels in 1u8..=4,
            reversible in any::<bool>(),
            levels in 0u8..=5,
            blocks in 2u32..=6,
            seed in any::<u32>(),
            cut in proptest::option::of(0.3f64..1.0),
            flip in any::<bool>(),
            region in any::<bool>(),
        )| {
            let px = busy_image(width, height, channels, seed);
            let stride = width as usize * usize::from(channels);
            let image = ImageRef::new(&px, width, height, stride, channels);
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .levels(levels)
                .code_blocks(1 << blocks, 1 << blocks)
                .build()
                .unwrap();
            let mut bytes = Encoder::new(params).encode(&image).unwrap();
            let whole = cut.is_none();
            if let Some(cut) = cut {
                bytes.truncate(((bytes.len() as f64 * cut) as usize).max(1));
            }
            // A stream cut short in its main header is refused.
            let parsed = Codestream::parse(&bytes, Mode::Lenient);
            prop_assume!(whole || parsed.is_ok(), "cut in the main header");
            let cs = parsed.unwrap();
            let mut decoder = Decoder::new();
            for reduce in 0..=levels {
                for fixed in [true, false] {
                    let mut req = DecodeRequest::new()
                        .reduce(reduce)
                        .fixed_point(fixed)
                        .flip_rows(flip);
                    // A region inside the image at this reduction.
                    if region {
                        let shape = cs.decoded_shape(&req).unwrap();
                        let (x, y) = (shape.width / 3, shape.height / 4);
                        let w = (shape.width - x).div_ceil(2);
                        let h = (shape.height - y).div_ceil(2);
                        req = req.region(x, y, w, h);
                    }
                    LINES_ALONE.with(|s| s.set(true));
                    let (alone, none) = counted(&RUNS_WRITTEN, || decoder.decode(&cs, &bytes, &req));
                    LINES_ALONE.with(|s| s.set(false));
                    prop_assert_eq!(none, 0, "each line alone");
                    let (together, written) = counted(&RUNS_WRITTEN, || decoder.decode(&cs, &bytes, &req));
                    runs.set(runs.get() + written);
                    prop_assert!(
                        together == alone,
                        "reduce {reduce}, fixed {fixed}: {:?} against {:?}",
                        together.as_ref().map(|d| d.warnings().to_vec()),
                        alone.as_ref().map(|d| d.warnings().to_vec()),
                    );
                    if whole {
                        prop_assert!(together.is_ok(), "{:?}", together.err());
                        whole_decodes.set(whole_decodes.get() + 1);
                    }
                }
            }
        });
        assert!(
            runs.get() > 0,
            "no tile's lines were written a row at a time"
        );
        assert!(whole_decodes.get() > 0, "no stream was whole");
    }

    /// The lines of levels held whole, written into the pixels at once
    /// once the first has synthesised them, give the pixels, reach and
    /// warnings, and the error, of each line pulled and written alone:
    /// resolutions whose lines are 16 to 256 samples, the widths written at
    /// once, of one to four components and an alpha in floating point,
    /// both wavelets, rows written last first, whole and cut short, in
    /// fixed and floating point. Over the cases some tiles' lines are
    /// written at once, and none where each is written alone; some
    /// streams are whole, and every decode of one gives an image.
    #[test]
    fn lines_of_levels_held_whole_decode_as_each_alone() {
        let held = std::cell::Cell::new(0u64);
        let whole_decodes = std::cell::Cell::new(0u64);
        proptest!(ProptestConfig::with_cases(48), |(
            sixteens in 1u32..=16,
            reduce in 0u8..=2,
            height in 2u32..120,
            channels in 1u8..=4,
            reversible in any::<bool>(),
            seed in any::<u32>(),
            cut in proptest::option::of(0.3f64..1.0),
            flip in any::<bool>(),
        )| {
            let width = (16 * sixteens) << reduce;
            let px = busy_image(width, height, channels, seed);
            let stride = width as usize * usize::from(channels);
            let image = ImageRef::new(&px, width, height, stride, channels);
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .levels(reduce + 2)
                .code_blocks(16, 16)
                .build()
                .unwrap();
            let mut bytes = Encoder::new(params).encode(&image).unwrap();
            let whole = cut.is_none();
            if let Some(cut) = cut {
                bytes.truncate(((bytes.len() as f64 * cut) as usize).max(1));
            }
            // A stream cut short in its main header is refused.
            let parsed = Codestream::parse(&bytes, Mode::Lenient);
            prop_assume!(whole || parsed.is_ok(), "cut in the main header");
            let cs = parsed.unwrap();
            let mut decoder = Decoder::new();
            for fixed in [true, false] {
                let req = DecodeRequest::new()
                    .reduce(reduce)
                    .fixed_point(fixed)
                    .flip_rows(flip);
                LINES_ALONE.with(|s| s.set(true));
                let (alone, none) = counted(&HELD_WRITTEN, || decoder.decode(&cs, &bytes, &req));
                LINES_ALONE.with(|s| s.set(false));
                prop_assert_eq!(none, 0, "each line alone");
                let (together, written) = counted(&HELD_WRITTEN, || decoder.decode(&cs, &bytes, &req));
                held.set(held.get() + written);
                prop_assert!(
                    together == alone,
                    "fixed {fixed}: {:?} against {:?}",
                    together.as_ref().map(|d| d.warnings().to_vec()),
                    alone.as_ref().map(|d| d.warnings().to_vec()),
                );
                if whole {
                    prop_assert!(together.is_ok(), "{:?}", together.err());
                    whole_decodes.set(whole_decodes.get() + 1);
                }
            }
        });
        assert!(held.get() > 0, "no tile's lines were written at once");
        assert!(whole_decodes.get() > 0, "no stream was whole");
    }

    /// Images a few samples wide, whose levels hold their lines whole but
    /// synthesise them a line at a time, give the pixels, reach and
    /// warnings, and the error, of each line loaded and gathered through
    /// the strips' calls and written alone, where their lines are taken
    /// from the rows the strips hold and written from where the levels
    /// hold them: widths 1 to 6 at either parity of the origin, one to
    /// four components, both wavelets, code-blocks of 4 to 64 a side,
    /// whole and cut short, at every reduction, in fixed and floating
    /// point. Over the cases some lines are taken from the rows held and
    /// some tiles' lines written from where the levels hold them, and
    /// none where every line goes through the calls.
    #[test]
    fn narrow_lines_taken_from_held_rows_decode_as_through_calls() {
        let (taken, held) = (std::cell::Cell::new(0u64), std::cell::Cell::new(0u64));
        proptest!(ProptestConfig::with_cases(48), |(
            width in 1u32..=6,
            height in 2u32..160,
            x0 in 0u32..4,
            y0 in 0u32..3,
            channels in 1u8..=4,
            reversible in any::<bool>(),
            levels in 0u8..=5,
            blocks in 2u32..=6,
            seed in any::<u32>(),
            cut in 0.2f64..1.0,
        )| {
            let px = busy_image(width, height, channels, seed);
            let stride = width as usize * usize::from(channels);
            let image = ImageRef::new(&px, width, height, stride, channels).offset(x0, y0);
            let Ok(params) = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .levels(levels)
                .code_blocks(1 << blocks, 1 << blocks)
                .build()
            else {
                return Ok(());
            };
            let Ok(mut bytes) = Encoder::new(params).encode(&image) else {
                return Ok(());
            };
            bytes.truncate(((bytes.len() as f64 * cut) as usize).max(1));
            let Ok(cs) = Codestream::parse(&bytes, Mode::Lenient) else {
                return Ok(());
            };
            let mut decoder = Decoder::new();
            for reduce in 0..=levels {
                for fixed in [true, false] {
                    let req = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                    let mut decode = || {
                        let ((r, lines), rows) = counted(&TAKEN_HELD, || {
                            counted(&HELD_WRITTEN, || decoder.decode(&cs, &bytes, &req))
                        });
                        (r, rows, lines)
                    };
                    LINES_ALONE.with(|s| s.set(true));
                    LOADED_ONLY.with(|s| s.set(true));
                    let (called, rows, lines) = decode();
                    LINES_ALONE.with(|s| s.set(false));
                    LOADED_ONLY.with(|s| s.set(false));
                    prop_assert_eq!((rows, lines), (0, 0), "through the calls");
                    let (from_held, rows, lines) = decode();
                    taken.set(taken.get() + rows);
                    held.set(held.get() + lines);
                    prop_assert!(
                        from_held == called,
                        "reduce {reduce}, fixed {fixed}: {:?} against {:?}",
                        from_held.as_ref().map(|d| d.warnings().to_vec()),
                        called.as_ref().map(|d| d.warnings().to_vec()),
                    );
                }
            }
        });
        assert!(taken.get() > 0, "no line was taken from the rows held");
        assert!(
            held.get() > 0,
            "no tile's lines were written from the levels"
        );
    }
}

mod counted_chains {
    use proptest::prelude::*;

    use super::{InGroups, InTurn, Of, SmallBands, busy_image};
    use crate::decode::Executor;
    use crate::decoder::{
        Path, alpha_at, band_line, block_grid, chain_bytes, has_parts, joined_path, may_band,
        needs, path_of, requested, small_image, transform_in,
    };
    use crate::encode::{ComponentParams, PlanarImage, PlaneRef, Roi, Tiles};
    use crate::pipeline::{self, ahead, relay};
    use crate::tile::{
        ColourTransform, TileParams, band_rect, component_rect, rect_at_level, subbands,
    };
    use crate::{Codestream, DecodeRequest, EncodeParams, Encoder, Mode};

    /// [`chain_bytes`] as it was when it zeroed each component's strips
    /// and levels for every sample type and resolved the colour
    /// transform's path for each of its three components: what it counts
    /// is to stay the same.
    fn chain_bytes_reference(cs: &Codestream, req: &DecodeRequest<'_>, pixels: bool) -> u64 {
        let Ok((comps, area)) = requested(cs, req) else {
            return 0;
        };
        let siz = &cs.siz;
        let n = siz.components.len();
        let deep = req.region.is_some();
        let wanted = |c: usize| (usize::from(comps.start)..usize::from(comps.end)).contains(&c);
        // The components asked for, and those the colour transform joins.
        let partners = (0..3.min(n)).filter(|&c| !wanted(c));
        let ahead = req.threads() > 1;
        // The tiles whose rows are split into two bands.
        let split =
            |t: u32| band_line(cs, t, cs.tile_params(t), req, &comps, area, pixels).is_some();
        let banded =
            may_band(req, pixels) && (0..siz.tiles()).any(|t| has_parts(cs, t) && split(t));
        // The slots each feed of a tile split in two uses.
        let band_slots = ahead::slots_for(2, req.threads());
        let mut total = 0u64;
        // The widest line any component hands out in each sample type.
        let mut handed = [0u64; 3];
        for c in (usize::from(comps.start)..usize::from(comps.end)).chain(partners.clone()) {
            let comp = siz.components[c];
            // Per sample type: each strip's samples, each level's ring and
            // half-line, and the widest line handed out.
            let mut strips = [[0u64; 1 + 3 * 32]; 3];
            let mut rings = [[0u64; 32]; 3];
            let mut halves = [[0u64; 32]; 3];
            let mut lines = [0u64; 3];
            let mut tops = [None::<u8>; 3];
            // Decoded ahead: the cells each strip's row is cut into, the
            // code-blocks in one and the samples of the largest; the line a
            // chain of no level gathers; and the most levels any tile gives
            // the component. Only a decode over threads decodes ahead.
            #[expect(
                clippy::unnecessary_lazy_evaluations,
                reason = "`then_some` would zero them where nothing reads them"
            )]
            let mut cells = ahead.then(|| [[(0u64, 0u64, 0u64); 1 + 3 * 32]; 3]);
            let mut gathered = [0u64; 3];
            let mut most_levels = [None::<u8>; 3];
            // The second band's, over the tiles split in two: its strips'
            // cells with the rows each feed keeps for both bands, its levels'
            // rings and half-lines, its lines; and whether some tile of the
            // sample type is decoded in one band. Only a decode over threads
            // splits a tile so.
            #[expect(
                clippy::unnecessary_lazy_evaluations,
                reason = "`then_some` would zero them where nothing reads them"
            )]
            let mut cells2 = banded.then(|| [[(0u64, 0u64, 0u64, 0u64); 1 + 3 * 32]; 3]);
            let mut rings2 = [[0u64; 32]; 3];
            let mut halves2 = [[0u64; 32]; 3];
            let mut lines2 = [0u64; 3];
            let mut gathered2 = [0u64; 3];
            let mut tops2 = [None::<u8>; 3];
            let mut most_levels2 = [None::<u8>; 3];
            let mut whole = [false; 3];
            for t in (0..siz.tiles()).filter(|&t| has_parts(cs, t)) {
                let p = cs.tile_params(t);
                let Some(path) = tile_path_reference(cs, t, p, req, &wanted, c) else {
                    continue;
                };
                let two = banded && split(t);
                let cp = &p.comps[c];
                let tc = component_rect(siz.tile_rect(t), comp.dx.into(), comp.dy.into());
                let levels = cp.style.levels;
                let Some(top) = levels.checked_sub(req.reduce) else {
                    continue;
                };
                let rows = 1u64 << cp.style.ycb;
                for &lane in path.counted_lanes() {
                    whole[lane] |= !two;
                    for r in 0..=top {
                        if r > 0 {
                            let size = if lane == 0 { 2 } else { 4 };
                            let rect = rect_at_level(tc, (levels - r).into());
                            let (ring, half) = pipeline::level_samples(rect, deep, size);
                            let j = usize::from(r) - 1;
                            rings[lane][j] = rings[lane][j].max(ring);
                            halves[lane][j] = halves[lane][j].max(half);
                            if two {
                                let (ring, half) = pipeline::level_samples(rect, true, size);
                                rings2[lane][j] = rings2[lane][j].max(ring);
                                halves2[lane][j] = halves2[lane][j].max(half);
                            }
                        }
                        // One strip a subband, in the order of T.800 F.3.1.
                        let (xcb, ycb) = cp.style.block_size(r);
                        for s in subbands(levels, r) {
                            let band = band_rect(tc, s.level.into(), s.orient);
                            let high = rows.min(band.height().into());
                            let samples = high * u64::from(band.width());
                            strips[lane][s.index] = strips[lane][s.index].max(samples);
                            let Some(cells) = &mut cells else {
                                continue;
                            };
                            let (across, _) = block_grid(cp, r, band);
                            let (count, group, wide) =
                                ahead::cell_grid(across, xcb, band.width().into());
                            let most = &mut cells[lane][s.index];
                            *most = (
                                most.0.max(count),
                                most.1.max(group),
                                most.2.max(wide * high),
                            );
                            if let (true, Some(cells2)) = (two, &mut cells2) {
                                let most = &mut cells2[lane][s.index];
                                *most = (
                                    most.0.max(count),
                                    most.1.max(group),
                                    most.2.max(wide * high),
                                    most.3.max(ahead::edge_rows(ycb)),
                                );
                            }
                        }
                    }
                    let width = rect_at_level(tc, (levels - top).into()).width();
                    lines[lane] = lines[lane].max(width.into());
                    if top == 0 {
                        gathered[lane] = gathered[lane].max(width.into());
                    }
                    tops[lane] = tops[lane].max(Some(top));
                    most_levels[lane] = most_levels[lane].max(Some(levels));
                    if two {
                        lines2[lane] = lines2[lane].max(width.into());
                        if top == 0 {
                            gathered2[lane] = gathered2[lane].max(width.into());
                        }
                        tops2[lane] = tops2[lane].max(Some(top));
                        most_levels2[lane] = most_levels2[lane].max(Some(levels));
                    }
                }
            }
            let mut widest = 0;
            for lane in 0..3 {
                // Decoded ahead, a strip's row lies in cells, as each of its
                // feed's slots' does: the slots of a tile decoded in one band,
                // or where every tile is split in two, those of a band.
                let slots = if whole[lane] {
                    ahead::SLOTS
                } else {
                    band_slots
                };
                let rows = if let Some(cells) = &cells {
                    let row = |&(count, _, most): &(u64, u64, u64)| count.saturating_mul(most);
                    let held = cells[lane].iter().map(row).fold(0u64, u64::saturating_add);
                    held.saturating_mul(1 + slots as u64)
                        .saturating_add(gathered[lane])
                } else {
                    strips[lane].iter().sum::<u64>()
                };
                let samples = rows
                    + rings[lane].iter().sum::<u64>()
                    + 2 * halves[lane].iter().sum::<u64>()
                    + lines[lane];
                let size = if lane == 0 { 2 } else { 4 };
                total = total.saturating_add(samples.saturating_mul(size));
                if let Some(top) = tops[lane] {
                    total = total.saturating_add(pipeline::chain_struct_bytes(top));
                }
                if let (Some(cells), Some(levels)) = (&cells, most_levels[lane]) {
                    // Its feeds, one per strip at every level, and what each
                    // feed's rows take beside their samples.
                    let rows = cells[lane]
                        .iter()
                        .map(|&(count, group, _)| ahead::row_bytes(count, group));
                    total = total
                        .saturating_add(ahead::feed_bytes(1 + 3 * u64::from(levels)))
                        .saturating_add(rows.fold(0u64, u64::saturating_add));
                }
                widest = widest.max(lines[lane]);
                handed[lane] = handed[lane].max(lines[lane]);
                // The second band's chain of the sample type: each strip's row
                // in cells, its feed's slots and the rows the feed keeps for
                // both bands; its rings, half-lines and line; its levels and
                // strips; and its feeds with what their rows take.
                let (Some(levels), Some(cells2)) = (most_levels2[lane], &cells2) else {
                    continue;
                };
                let row = |&(count, _, most, edge): &(u64, u64, u64, u64)| {
                    count
                        .saturating_mul(most)
                        .saturating_mul(1 + band_slots as u64 + edge)
                };
                let samples = cells2[lane]
                    .iter()
                    .map(row)
                    .fold(gathered2[lane], u64::saturating_add)
                    + rings2[lane].iter().sum::<u64>()
                    + 2 * halves2[lane].iter().sum::<u64>()
                    + lines2[lane];
                total = total.saturating_add(samples.saturating_mul(size));
                if let Some(top) = tops2[lane] {
                    total = total.saturating_add(pipeline::chain_struct_bytes(top));
                }
                let kept = cells2[lane]
                    .iter()
                    .map(|&(count, group, _, edge)| ahead::kept_row_bytes(count, group, edge));
                total = total
                    .saturating_add(ahead::feed_bytes(1 + 3 * u64::from(levels)))
                    .saturating_add(kept.fold(0u64, u64::saturating_add));
            }
            // The pixels a line of the component makes, in each band.
            total = total.saturating_add(widest);
            if most_levels2.iter().any(Option::is_some) {
                total = total.saturating_add(widest);
            }
        }
        if ahead {
            // The pipes of the jobs that synthesise a component each: as many
            // as the jobs beside the output's, each counted in every sample
            // type at the widest line a component hands out in it, with the
            // component each is for.
            // Split in two, the second band's jobs have pipes of their own:
            // half the jobs' at the most, the first band's being counted
            // among those of a tile decoded in one band. A band lays a pipe
            // for each component at the most.
            let lined = (comps.len() + partners.clone().count()) as u64;
            let second = if banded {
                (req.threads() as u64 / 2).min(lined)
            } else {
                0
            };
            let helpers = (req.threads() as u64)
                .saturating_sub(1)
                .min(lined)
                .saturating_add(second);
            let pipes = relay::pipe_bytes(handed[0], 2)
                .saturating_add(relay::pipe_bytes(handed[1], 4))
                .saturating_add(relay::pipe_bytes(handed[2], 4))
                .saturating_add(size_of::<u32>() as u64);
            total = total.saturating_add(helpers.saturating_mul(pipes));
            // The list of rows of code-blocks: the most any tile lists.
            let mut most = 0u64;
            for t in (0..siz.tiles()).filter(|&t| has_parts(cs, t)) {
                let p = cs.tile_params(t);
                let mut rows = 0u64;
                let range = usize::from(comps.start)..usize::from(comps.end);
                for c in range.chain(partners.clone()) {
                    match tile_path_reference(cs, t, p, req, &wanted, c) {
                        None | Some(Path::Deep) => continue,
                        Some(_) => {}
                    }
                    let cp = &p.comps[c];
                    let comp = siz.components[c];
                    let Some(top) = cp.style.levels.checked_sub(req.reduce) else {
                        continue;
                    };
                    let tc = component_rect(siz.tile_rect(t), comp.dx.into(), comp.dy.into());
                    for r in 0..=top {
                        for s in subbands(cp.style.levels, r) {
                            let band = band_rect(tc, s.level.into(), s.orient);
                            let (_, down) = block_grid(cp, r, band);
                            rows += down;
                        }
                    }
                }
                most = most.max(rows);
            }
            // Split in two, a tile lists each band's rows, which are the
            // tile's and no more: a row both bands need is listed once.
            total = total
                .saturating_add(ahead::list_bytes(most))
                .saturating_add(ahead::worker_bytes(req.threads()));
        }
        total
    }

    /// The path of a tile-component as [`chain_bytes_reference`] resolved
    /// it: the colour transform's three each resolve the path it runs
    /// them in.
    fn tile_path_reference(
        cs: &Codestream,
        t: u32,
        p: &TileParams,
        req: &DecodeRequest<'_>,
        wanted: &dyn Fn(usize) -> bool,
        c: usize,
    ) -> Option<Path> {
        let siz = &cs.siz;
        let n = siz.components.len();
        let rect = siz.tile_rect(t);
        let joins = p.mct && n >= 3 && (0..3).any(wanted);
        if c >= p.comps.len() || !needs(siz, rect, joins, wanted(c), c) {
            return None;
        }
        let own = |c: usize| {
            path_of(
                &p.comps[c],
                siz.components[c].precision,
                alpha_at(n, c),
                req,
                small_image(siz, req.reduce),
            )
        };
        if c < 3 {
            let needed =
                [0, 1, 2].map(|c| c < p.comps.len() && needs(siz, rect, joins, wanted(c), c));
            if matches!(
                transform_in(siz, p, joins, &needed),
                ColourTransform::Applied { .. }
            ) {
                return Some(joined_path(siz, (0..3).map(own)));
            }
        }
        Some(own(c))
    }

    /// A marker segment that sets a coding parameter, put into the first
    /// tile-part header of tile `tile`: by `kind`, a COC or a COD that sets
    /// the levels, the code-blocks' size and the wavelet, and the COD the
    /// colour transform by `value`'s low bit; an RGN that shifts by
    /// `value`; or a QCD or QCC that sets guard bits and steps by `value`.
    #[derive(Clone, Debug)]
    struct Spliced {
        tile: u16,
        kind: u8,
        comp: u8,
        levels: u8,
        blocks: (u8, u8),
        reversible: bool,
        value: u8,
    }

    impl Spliced {
        /// The segment's marker code and body, in an image of `n`
        /// components.
        fn segment(&self, n: u8) -> (u16, Vec<u8>) {
            let c = self.comp % n;
            let (xcb, ycb) = (self.blocks.0 - 2, self.blocks.1 - 2);
            let wavelet = u8::from(self.reversible);
            let guard = (self.value % 8) << 5;
            match self.kind {
                0 => (0xFF53, vec![c, 0, self.levels, xcb, ycb, 0, wavelet]),
                1 => (0xFF5E, vec![c, 0, self.value % 40]),
                2 => {
                    let mct = self.value & 1;
                    let body = vec![0, 0, 0, 1, mct, self.levels, xcb, ycb, 0, wavelet];
                    (0xFF52, body)
                }
                3 => {
                    let step = (u16::from(self.value % 24) + 6) << 11 | u16::from(self.value) << 3;
                    let [high, low] = step.to_be_bytes();
                    (0xFF5C, vec![guard | 1, high, low])
                }
                _ => {
                    let mut body = vec![c, guard];
                    body.extend((0..19u8).map(|b| (6 + self.value.wrapping_add(b) % 20) << 3));
                    (0xFF5D, body)
                }
            }
        }
    }

    fn spliced() -> impl Strategy<Value = Spliced> {
        (
            0u16..4,
            0u8..5,
            0u8..4,
            0u8..=8,
            (2u8..=6, 2u8..=6),
            any::<bool>(),
            any::<u8>(),
        )
            .prop_map(
                |(tile, kind, comp, levels, blocks, reversible, value)| Spliced {
                    tile,
                    kind,
                    comp,
                    levels,
                    blocks,
                    reversible,
                    value,
                },
            )
    }

    /// `data` with each segment put after the SOT of the first tile-part
    /// of the tile it is for, the tile-part's length grown by it; `None`
    /// where the codestream's tile-parts cannot be followed.
    fn spliced_into(data: &[u8], segments: &[(u16, (u16, Vec<u8>))]) -> Option<Vec<u8>> {
        let word = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?));
        // The main header's segments, after SOC, up to the first SOT.
        let mut at = 2;
        while word(at)? != 0xFF90 {
            at += 2 + usize::from(word(at + 2)?);
        }
        let mut out = data[..at].to_vec();
        while word(at) == Some(0xFF90) {
            let sot = data.get(at..at + 12)?;
            let tile = u16::from_be_bytes([sot[4], sot[5]]);
            let length = u32::from_be_bytes([sot[6], sot[7], sot[8], sot[9]]) as usize;
            let end = if length == 0 { data.len() } else { at + length };
            let mut added = Vec::new();
            if sot[10] == 0 {
                for (_, (code, body)) in segments.iter().filter(|s| s.0 == tile) {
                    added.extend_from_slice(&code.to_be_bytes());
                    added.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
                    added.extend_from_slice(body);
                }
            }
            let mut sot = sot.to_vec();
            if length != 0 {
                sot[6..10].copy_from_slice(&((length + added.len()) as u32).to_be_bytes());
            }
            out.extend_from_slice(&sot);
            out.extend_from_slice(&added);
            out.extend_from_slice(data.get(at + 12..end)?);
            at = end;
        }
        out.extend_from_slice(&data[at..]);
        Some(out)
    }

    /// A request, as a case draws it: the levels it discards; the first
    /// component it asks for and how many after it; a region, in
    /// hundredths of the decoded size from its corner and of what is left
    /// after it; fixed point, floating planes and upsampling; the executor
    /// it spreads over, by its place in [`executors`] after none; and
    /// whether tiles are split in two however few their rows.
    #[derive(Clone, Debug)]
    struct Ask {
        reduce: u8,
        comps: Option<(u16, u16)>,
        region: Option<(u32, u32, u32, u32)>,
        fixed: bool,
        float_planes: bool,
        upsample: bool,
        executor: usize,
        small_bands: bool,
    }

    fn ask() -> impl Strategy<Value = Ask> {
        (
            0u8..=8,
            prop::option::of((0u16..4, 0u16..4)),
            prop::option::of((0u32..100, 0u32..100, 1u32..=100, 1u32..=100)),
            (any::<bool>(), any::<bool>(), any::<bool>()),
            prop_oneof![1 => Just(0usize), 2 => 1usize..=9],
            any::<bool>(),
        )
            .prop_map(
                |(
                    reduce,
                    comps,
                    region,
                    (fixed, float_planes, upsample),
                    executor,
                    small_bands,
                )| {
                    Ask {
                        reduce,
                        comps,
                        region,
                        fixed,
                        float_planes,
                        upsample,
                        executor,
                        small_bands,
                    }
                },
            )
    }

    /// The executors a request may spread over: threads of one group and
    /// threads in groups, some past the sixteen up to which a feed of a
    /// tile split in two uses one slot. None runs a job.
    fn executors() -> Vec<Box<dyn Executor>> {
        let turn = || InTurn { reverse: false };
        vec![
            Box::new(Of(turn(), 2)),
            Box::new(Of(turn(), 3)),
            Box::new(Of(turn(), 8)),
            Box::new(Of(turn(), 20)),
            Box::new(InGroups(Of(turn(), 2), 2)),
            Box::new(InGroups(Of(turn(), 3), 2)),
            Box::new(InGroups(Of(turn(), 7), 3)),
            Box::new(InGroups(Of(turn(), 16), 2)),
            Box::new(InGroups(Of(turn(), 20), 2)),
        ]
    }

    /// The samples a component `d` apart holds of `width` grid points from
    /// `x0` (T.800 B.2).
    fn span(x0: u32, width: u32, d: u8) -> u32 {
        (x0 + width).div_ceil(d.into()) - x0.div_ceil(d.into())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// A decode's chains count the bytes the reference counts: for
        /// images of one to four components of 8 and 12 bits, subsampled
        /// or not, of 1 to 300 samples a side, whole or in tiles, a
        /// component's levels and wavelet its own, with a region of
        /// interest or none, some cut short of their later tiles, and some
        /// whose tile-part headers change a tile's coding parameters; and
        /// for requests at every reduction and past it, of some components,
        /// in regions, in fixed and floating point, of floating planes,
        /// upsampled, on one thread, on threads and on threads in groups,
        /// with tiles split in two however few their rows, into pixels and
        /// into planes.
        #[test]
        fn chains_count_the_bytes_the_reference_counts(
            (width, height) in (
                prop_oneof![1u32..=48, 1u32..=300],
                prop_oneof![1u32..=48, 1u32..=300],
            ),
            offset in prop::option::of((0u32..40, 0u32..40)),
            (channels, wide, sub) in (
                prop_oneof![1 => 1u8..=2, 3 => 3u8..=4],
                prop_oneof![3 => Just(0u8), 1 => any::<u8>()],
                prop::option::weighted(0.25, (1u8..=3, 1u8..=3)),
            ),
            (reversible, levels, blocks) in (any::<bool>(), 0u8..=6, (2u8..=6, 2u8..=6)),
            tiles in prop::option::weighted(0.6, (8u32..=96, 8u32..=96, 0u32..8, 0u32..8)),
            own in prop::option::weighted(0.3, (0u16..4, 0u8..=6, any::<bool>())),
            (roi, second_life, seed) in (any::<bool>(), any::<bool>(), any::<u32>()),
            cut in prop::option::of(0.2f64..1.0),
            splices in prop::collection::vec(spliced(), 0..6),
            asks in prop::collection::vec(ask(), 8..16),
        ) {
            let (x0, y0) = offset.unwrap_or((0, 0));
            let n = usize::from(channels);
            // Each component's separation, its samples of 8 bits, and of
            // 12 bits in 16 where `wide` says so.
            let apart = |c: usize| if c == 0 { (1, 1) } else { sub.unwrap_or((1, 1)) };
            let size = |c: usize| {
                let (dx, dy) = apart(c);
                (span(x0, width, dx), span(y0, height, dy))
            };
            let narrow: Vec<Vec<u8>> = (0..n)
                .map(|c| {
                    let (w, h) = size(c);
                    busy_image(w, h, 1, seed ^ c as u32)
                })
                .collect();
            let deep: Vec<Vec<u16>> = narrow
                .iter()
                .map(|s| s.iter().map(|&v| u16::from(v) << 4).collect())
                .collect();
            let comps: Vec<PlaneRef<'_>> = (0..n)
                .map(|c| {
                    let (w, h) = size(c);
                    let (dx, dy) = apart(c);
                    let comp = if wide >> c & 1 != 0 {
                        PlaneRef::new(&*deep[c], w, h, w as usize).precision(12, false)
                    } else {
                        PlaneRef::new(&*narrow[c], w, h, w as usize)
                    };
                    comp.subsampling(dx, dy)
                })
                .collect();
            let preset = if second_life {
                EncodeParams::second_life().into_builder()
            } else {
                EncodeParams::builder()
            };
            let mut params = preset
                .reversible(reversible)
                .levels(levels)
                .code_blocks(1 << blocks.0, 1 << blocks.1);
            if let Some((tw, th, back_x, back_y)) = tiles {
                // The grid's origin at or before the image's, its first
                // tile reaching into the image.
                let tx = x0 - back_x.min(x0).min(tw - 1);
                let ty = y0 - back_y.min(y0).min(th - 1);
                params = params.tiles(Tiles::new(tw, th).offset(tx, ty));
            }
            if let Some((c, levels, reversible)) = own {
                let own = ComponentParams::new().levels(levels).reversible(reversible);
                params = params.component(c % u16::from(channels), own);
            }
            if roi {
                params = params.roi(Roi::new().rect(x0, y0, width / 2 + 1, height / 2 + 1));
            }
            // A component the image's area holds no sample of is invalid.
            let empty = (0..n).any(|c| size(c).0 == 0 || size(c).1 == 0);
            prop_assume!(!empty, "a component with no samples");
            let image = PlanarImage::new(width, height, &comps).offset(x0, y0);
            let mut bytes = Encoder::new(params.build().unwrap())
                .encode(&image)
                .unwrap();
            let segments: Vec<_> = splices.iter().map(|s| (s.tile, s.segment(channels))).collect();
            if let Some(with) = spliced_into(&bytes, &segments) {
                bytes = with;
            }
            if let Some(cut) = cut {
                bytes.truncate(((bytes.len() as f64 * cut) as usize).max(2));
            }
            // A stream cut short in its main header is refused.
            let parsed = Codestream::parse(&bytes, Mode::Lenient);
            prop_assume!(cut.is_none() || parsed.is_ok(), "cut in the main header");
            let cs = parsed.unwrap();
            let executors = executors();
            for ask in &asks {
                let mut req = DecodeRequest::new()
                    .reduce(ask.reduce)
                    .fixed_point(ask.fixed)
                    .float_planes(ask.float_planes)
                    .upsample(ask.upsample);
                if let Some((first, more)) = ask.comps {
                    let first = first % u16::from(channels);
                    let last = first + more % (u16::from(channels) - first);
                    req = req.components(first..=last);
                }
                if let Some(i) = ask.executor.checked_sub(1) {
                    req = req.parallel_in(executors[i].as_ref());
                }
                if let Some((x, y, w, h)) = ask.region
                    && let Ok(shape) = cs.decoded_shape(&req.clone().float_planes(false))
                {
                    let (x, y) = (shape.width * x / 100, shape.height * y / 100);
                    let w = (shape.width.saturating_sub(x) * w).div_ceil(100).max(1);
                    let h = (shape.height.saturating_sub(y) * h).div_ceil(100).max(1);
                    req = req.region(x, y, w, h);
                }
                let small = ask.small_bands.then(SmallBands::new);
                for pixels in [false, true] {
                    prop_assert_eq!(
                        chain_bytes(&cs, &req, pixels),
                        chain_bytes_reference(&cs, &req, pixels),
                        "{:?}, pixels {}",
                        ask,
                        pixels
                    );
                }
                drop(small);
            }
        }
    }
}

/// Every instruction set level this host can run, best first, down to the
/// scalar fallback, which a target without SIMD runs.
fn host_levels() -> Vec<fearless_simd::Level> {
    use fearless_simd::Level;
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
    all.push(Level::fallback());
    all
}

/// Decodes at every instruction set level the host has, and at the scalar
/// fallback a target without SIMD runs, fit in half the stack of a Windows
/// program's main thread ([`crate::HALF_MAIN_STACK`]): Part 1 and HT, the
/// 9/7 in 16-bit fixed point and in floating point and the 5/3, levels held
/// as rings, whole and in groups, into pixels of 8 and 16 bits and into
/// planes. With `fix_lanes` inlined in an unoptimised build, the 16-bit
/// 9/7's lifting took 1.2 MB at SSE2 and SSE4.2, past all the thread has,
/// and this test overflowed there; with the rounding high multiply inlined,
/// and the kernels that pack and synthesise lines in groups, it overflowed
/// at the fallback, whose vectors are arrays.
#[test]
fn decodes_at_every_level_fit_a_main_threads_stack() {
    use crate::encode::{BlockStyle, Layer};
    use crate::{EncodeParams, Encoder, ImageRef};

    // Its top level larger than a level held whole, so that it takes a
    // ring; its lowest of 10 by 10 lines, laid in groups.
    let (w, h) = (320u32, 320u32);
    let px = busy_image(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, w as usize * 3, 3);
    let mut files = Vec::new();
    for style in [BlockStyle::NONE, BlockStyle::HT] {
        for reversible in [false, true] {
            let params = EncodeParams::builder()
                .levels(5)
                .reversible(reversible)
                .block_style(style)
                .layers(&[Layer::Psnr(30.0), Layer::All])
                .build()
                .unwrap();
            files.push(Encoder::new(params).encode(&image).unwrap());
        }
    }
    let requests = [
        // The whole file: floating point for the 9/7.
        DecodeRequest::new(),
        // The first, coarse layer: the 9/7 in 16-bit fixed point.
        DecodeRequest::new().layers(1),
        DecodeRequest::new().layers(1).format(PixelFormat::Rgb16),
        DecodeRequest::new().reduce(3),
        DecodeRequest::new().fixed_point(false).reduce(1),
    ];
    std::thread::Builder::new()
        .stack_size(crate::HALF_MAIN_STACK)
        .spawn(move || {
            for level in host_levels() {
                let mut decoder = Decoder {
                    level,
                    t1: crate::tier1::Decoder::new(level),
                    ..Decoder::default()
                };
                for data in &files {
                    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
                    for req in &requests {
                        decoder.decode(&cs, data, req).unwrap();
                    }
                    decoder.decode_planes(&cs, data, &requests[1]).unwrap();
                }
            }
        })
        .unwrap()
        .join()
        .expect("decodes fit the stack at every level");
}

/// The rows of a band lie from its first row on, however far down the
/// image it is: the bytes of the rows above it may be more than a `usize`
/// counts, as four thousand million are on a 32-bit machine.
#[test]
fn a_bands_rows_lie_from_its_first_row() {
    use super::{Rect, Target, pixel_lines, pixel_row};
    let mut band = [0, 1, 2, 3, 4, 5, 6, 7];
    let mut target = Target::Pixels {
        out: &mut band,
        stride: usize::MAX / 4,
        height: 2000,
        x0: 10,
        y0: 0,
        flip: false,
        skip: 1000,
        rows: crate::rows::RowTap::NONE,
        rgba: false,
    };
    let rect = Rect {
        x0: 11,
        y0: 0,
        x1: 12,
        y1: 2000,
    };
    let row = pixel_row(&mut target, 3, rect, 1000).unwrap();
    assert_eq!(row, [3, 4, 5]);
    let (_, lines) = pixel_lines(&mut target, 3, rect, 1000, 1).unwrap();
    assert_eq!(lines.first, 3);
}
