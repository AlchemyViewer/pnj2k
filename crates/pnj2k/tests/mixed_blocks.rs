//! T.800's code-blocks in a tile-component that may hold HT ones too
//! (T.814 A.4, code-block style bits 6 and 7).
//!
//! A.4 has an HT code-block's first length of bytes begin with a 0, in
//! more than three bits (Lblock), and asks nothing of the lengths of
//! T.800's code-blocks. One written in a bit more than it needs, as T.800
//! B.10.7.1 lets any be, reads the same in its packet header as an HT
//! code-block's, and only its bytes tell the two apart (A.4's NOTE): they
//! are no HT code-block's, and decode as T.800's passes.
//!
//! Most such bytes do not end as an HT cleanup segment does (T.814 7.1.1),
//! which tells the code-block for one of T.800's as its packet is read,
//! before a later packet's lengths are. Those that do are decoded as an HT
//! code-block first.

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

/// A codestream of one tile, one component, no decomposition level and
/// one code-block, reversible, with EPH: what [`rewrite`] takes.
struct Fixture {
    side: usize,
    hex: &'static str,
    sample: fn(usize) -> u8,
    /// Whether the code-block's first bytes end as an HT cleanup segment
    /// does: their last two give a length within them.
    cleanup: bool,
}

const FIXTURES: [Fixture; 5] = [
    // One bit-plane in one pass of five bytes.
    Fixture {
        side: 4,
        hex: concat!(
            "ff4fff51002900000000000400000004000000000000000000000004000000040000",
            "0000000000000001070101ff52000c04000001000004040001ff5c00042008ff9000",
            "0a0000000000160001ff93e5ff921020afff3fffd9",
        ),
        sample: |i| [127, 129, 128][i % 3],
        cleanup: false,
    },
    // Eight bit-planes in 22 passes of 69 bytes; the header's first byte
    // is 0xFF, so a bit is stuffed after it.
    Fixture {
        side: 8,
        hex: concat!(
            "ff4fff51002900000000000800000008000000000000000000000008000000080000",
            "0000000000000001070101ff52000c04000001000004040001ff5c00042040ff9000",
            "0a0000000000580001ff93ff0228ff921235f443ceba6294eae48cbdb6efe49c347f",
            "fc579a8c7b97ccb565cef9265cb69a2225a2352392491040a5b6c964ac93c8abdaa5",
            "4f2a525841c76cc02e16184af8b0e60ca7ffd9",
        ),
        sample: pattern::<8, 0>,
        cleanup: false,
    },
    // And in 263 bytes.
    Fixture {
        side: 16,
        hex: concat!(
            "ff4fff51002900000000001000000010000000000000000000000010000000100000",
            "0000000000000001070101ff52000c04000001000004040001ff5c00042040ff9000",
            "0a00000000011a0001ff93ff068300ff921237f960eaa9f13945d3f362febe5fd352",
            "92b125f3da8c7da5f7b9cec9414deaea4fce992e2938b62bf74665174a3ebc469790",
            "6369397418607faf716061f016a030df2ce46db0c3b6980fe1b4fa275431c298723a",
            "cc58ac9b6deb876f6e4bb3b9709b10c743ba90cd2c9cf0657ad8115ca3b8ac4c6f63",
            "83ef48edf4944e614596776745ea393decf8f94fc61b49b01ce505e63757f203394f",
            "8bdde5172992cba11198cc55bb4380cc325bfb2c75744de0c4fcf44c6fe7fec74ba8",
            "c30aa6c7412febe154ff4413ef3d70d10b8ae15496f3c3f8d643eb6c1613d893b628",
            "5b0998f45a5171ad9fadfcacbb267b7f3bcc355545795e28b8f96c3a4917159ac3f7",
            "cc71b0fe23cd89ffd9",
        ),
        sample: pattern::<16, 0>,
        cleanup: false,
    },
    // 262 bytes whose last two, 0xDD and 0x0F, give the length an HT
    // cleanup segment's would, 253: its bytes are told from an HT
    // code-block's by decoding them as one.
    Fixture {
        side: 16,
        hex: concat!(
            "ff4fff51002900000000001000000010000000000000000000000010000000100000",
            "0000000000000001070101ff52000c04000001000004040001ff5c00042040ff9000",
            "0a00000000011a0001ff93ff068300ff921235402f4941d0aaf8eec1cbfd4a750f50",
            "7e938111ff475838e88cc2e8f1f55190ed10a30a8ac70bb307544aeadd07b09ae4de",
            "2cb7b6583541c567d470704c47b0896ff45e88d244bab1a245f846548ff0f5779916",
            "770087544402631d4c7f4c1a80fb0be59f84b5e037aeb4cde7ca43353b631b9102bf",
            "be6ee53c41f57367f881849f96cf1b3d91c5a3a62048346e1b9cfe46383f09ee12f2",
            "d50b3f294817f02470ba407fd92f5cd23d5168fcbc202b3caf6afb7b22fd39686735",
            "4fae8ce6aab2ed3199faa327956c1371ba81c3843e9f995fd7e18d7675f9c78ec121",
            "3d2d862c14a5805443ef8ae127935733336720640b88d8514f58b9bac31ca93bdae7",
            "8dacd5af6ddd0fffd9",
        ),
        sample: pattern::<16, 13>,
        cleanup: true,
    },
    // Two layers: four passes of 45 bytes, then eighteen of 217, which an
    // HT code-block would hold in a length for each of its segments and
    // T.800's code-block holds in one.
    Fixture {
        side: 16,
        hex: concat!(
            "ff4fff51002900000000001000000010000000000000000000000010000000100000",
            "0000000000000001070101ff52000c04000002000004040001ff5c00042040ff9000",
            "0a00000000011d0001ff93fb5aff921237f960eaa9f13945d3f362febe5fd35292b1",
            "25f3da8c7da5f7b9cec9414deaea4fce992e2938b62bf7466517fd8d90ff924a3ebc",
            "4697906369397418607faf716061f016a030df2ce46db0c3b6980fe1b4fa275431c2",
            "98723acc58ac9b6deb876f6e4bb3b9709b10c743ba90cd2c9cf0657ad8115ca3b8ac",
            "4c6f6383ef48edf4944e614596776745ea393decf8f94fc61b49b01ce505e63757f2",
            "03394f8bdde5172992cba11198cc55bb4380cc325bfb2c75744de0c4fcf44c6fe7fe",
            "c74ba8c30aa6c7412febe154ff4413ef3d70d10b8ae15496f3c3f8d643eb6c1613d8",
            "93b6285b0998f45a5171ad9fadfcacbb267b7f3bcc355545795e28b8f96c3a491715",
            "9ac3f7cc71b0fe23cd89ffd9",
        ),
        sample: pattern::<16, 0>,
        cleanup: false,
    },
];

/// Sample `i` of the image of `SIDE` samples a side the larger fixtures
/// were encoded from.
fn pattern<const SIDE: usize, const SEED: usize>(i: usize) -> u8 {
    ((i * 37 + (i / SIDE) * 11 + (i % 7) * 29 + SEED * (i % 13)) % 251) as u8
}

fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// A packet header's bits as they are read (T.800 B.10.1): the byte after
/// one of 0xFF holds seven.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    byte: u8,
    left: u32,
}

impl Reader<'_> {
    fn bit(&mut self) -> u32 {
        if self.left == 0 {
            let stuffed = self.at > 0 && self.byte == 0xFF;
            self.byte = self.bytes[self.at];
            self.at += 1;
            self.left = if stuffed { 7 } else { 8 };
        }
        self.left -= 1;
        u32::from(self.byte >> self.left) & 1
    }

    fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit())
    }

    /// The bytes the header took: a last one of 0xFF has a byte of stuffing
    /// after it.
    fn end(&self) -> usize {
        self.at + usize::from(self.byte == 0xFF)
    }
}

/// A packet header's bits as they are written.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    byte: u8,
    held: u32,
}

impl Writer {
    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.byte = self.byte << 1 | (v >> i & 1) as u8;
            self.held += 1;
            if self.held == self.room() {
                self.bytes.push(self.byte);
                (self.byte, self.held) = (0, 0);
            }
        }
    }

    fn room(&self) -> u32 {
        if self.bytes.last() == Some(&0xFF) {
            7
        } else {
            8
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.held > 0 {
            self.bytes.push(self.byte << (self.room() - self.held));
        }
        if self.bytes.last() == Some(&0xFF) {
            self.bytes.push(0);
        }
        self.bytes
    }
}

/// What a packet gives the code-block: its passes, its bytes, the bits
/// their length is written in, and whether the bytes end as an HT cleanup
/// segment does.
#[derive(Debug, PartialEq, Eq)]
struct Packet {
    passes: u32,
    len: u32,
    bits: u32,
    cleanup: bool,
}

/// The codestream of a [`Fixture`] written again: with its code-block's
/// lengths in a bit more than they have, Lblock raised by one more in its
/// first packet, where `wide`; and its code-blocks declared of either
/// kind, by Rsiz's bit 14, a CAP marker segment for Part 15 and bits 6 and
/// 7 of the code-block style, where `mixed`. Also what each packet gives
/// the code-block.
fn rewrite(stream: &[u8], wide: bool, mixed: bool) -> (Vec<u8>, Vec<Packet>) {
    let u16_at = |i: usize| usize::from(u16::from_be_bytes([stream[i], stream[i + 1]]));
    let mut out = stream[..2].to_vec();
    let mut at = 2;
    while stream[at..at + 2] != [0xFF, 0x90] {
        let end = at + 2 + u16_at(at + 2);
        let mut segment = stream[at..end].to_vec();
        match (mixed, segment[1]) {
            // Rsiz: bit 14 says Part 15's capabilities are used. And after
            // SIZ, CAP: Pcap's bit for Part 15, and a Ccap15 whose bits 14
            // and 15 allow code-blocks of both kinds (T.814 A.3).
            (true, 0x51) => {
                segment[4] |= 0x40;
                segment.extend_from_slice(&[0xFF, 0x50, 0, 8, 0, 2, 0, 0, 0xC0, 0]);
            }
            // COD: the code-block style follows the code-block's sizes.
            (true, 0x52) => segment[12] |= 0xC0,
            _ => {}
        }
        out.extend_from_slice(&segment);
        at = end;
    }
    // The one tile-part: SOT, SOD, and for each layer a packet header,
    // EPH, and the bytes.
    assert_eq!(stream[at + 12..at + 14], [0xFF, 0x93]);
    let end = stream.len() - 2;
    let mut pos = at + 14;
    let mut body = Vec::new();
    let mut packets = Vec::new();
    // Lblock, from 3, as the codestream has it.
    let mut lblock = 3;
    while pos < end {
        let mut read = Reader {
            bytes: &stream[pos..end],
            at: 0,
            byte: 0,
            left: 0,
        };
        let mut written = Writer::default();
        // Not empty, and the code-block included.
        assert_eq!(read.bits(2), 0b11);
        written.bits(0b11, 2);
        if packets.is_empty() {
            // Its zero bit-planes: 0s to the value, and a 1.
            loop {
                let bit = read.bit();
                written.bits(bit, 1);
                if bit == 1 {
                    break;
                }
            }
        }
        // Its passes (T.800 Table B.4).
        let passes = match read.bits(1) {
            0 => {
                written.bits(0, 1);
                1
            }
            _ => match read.bits(1) {
                0 => {
                    written.bits(0b10, 2);
                    2
                }
                _ => match read.bits(2) {
                    3 => {
                        let more = read.bits(5);
                        assert_ne!(more, 31, "at most 36 passes");
                        written.bits(0b1111 << 5 | more, 9);
                        6 + more
                    }
                    few => {
                        written.bits(0b1100 | few, 4);
                        3 + few
                    }
                },
            },
        };
        // Lblock: a 1 for each bit more, and a 0.
        while read.bit() == 1 {
            lblock += 1;
            written.bits(1, 1);
        }
        let wider = u32::from(wide);
        if wide && packets.is_empty() {
            written.bits(1, 1);
        }
        written.bits(0, 1);
        // The length, in Lblock bits and one for each doubling of the
        // passes.
        let more = passes.ilog2();
        let len = read.bits(lblock + more);
        written.bits(len, lblock + wider + more);
        let rest = &stream[pos + read.end()..end];
        assert_eq!(rest[..2], [0xFF, 0x92], "EPH after the header");
        let bytes = &rest[2..2 + len as usize];
        let suffix = match bytes {
            [.., a, b] => 16 * usize::from(*b) + usize::from(a & 15),
            _ => 0,
        };
        packets.push(Packet {
            passes,
            len,
            bits: lblock + wider + more,
            cleanup: (2..=bytes.len().min(4079)).contains(&suffix),
        });
        body.extend(written.finish());
        body.extend_from_slice(&rest[..2 + len as usize]);
        pos += read.end() + 2 + len as usize;
    }
    assert_eq!(pos, end);
    out.extend_from_slice(&stream[at..at + 6]);
    out.extend_from_slice(&(14 + body.len() as u32).to_be_bytes());
    out.extend_from_slice(&stream[at + 10..at + 14]);
    out.extend_from_slice(&body);
    out.extend_from_slice(&[0xFF, 0xD9]);
    (out, packets)
}

#[test]
fn a_code_block_of_t800_with_a_wider_length_decodes_among_ht_ones() {
    let mut decoder = Decoder::new();
    for (n, fixture) in FIXTURES.iter().enumerate() {
        let stream = unhex(fixture.hex);
        let want: Vec<i64> = (0..fixture.side * fixture.side)
            .map(|i| i64::from((fixture.sample)(i)))
            .collect();
        // Written again as it was, the bytes are the same: the rewriting
        // reads the headers as they are.
        let (same, packets) = rewrite(&stream, false, false);
        assert_eq!(same, stream, "fixture {n}");
        // The first bytes come with one pass, or a bit-plane's last: the
        // passes an HT code-block's first bytes end with a cleanup pass
        // in, so that the header reads the same for either kind.
        assert_eq!(packets[0].passes % 3, 1, "fixture {n}");
        assert_eq!(packets[0].cleanup, fixture.cleanup, "fixture {n}");
        for (wide, mixed) in [(false, false), (true, false), (false, true), (true, true)] {
            let at = format!("fixture {n}, wide {wide}, mixed {mixed}");
            let (bytes, _) = rewrite(&stream, wide, mixed);
            for mode in [Mode::Strict, Mode::Lenient] {
                let cs = Codestream::parse(&bytes, mode).unwrap_or_else(|e| panic!("{at}: {e}"));
                assert_eq!(cs.warnings(), [], "{at}");
                let planes = decoder
                    .decode_planes(&cs, &bytes, &DecodeRequest::new())
                    .unwrap_or_else(|e| panic!("{at}: {e}"));
                assert_eq!(planes.warnings(), [], "{at}");
                let plane = &planes.planes()[0];
                let side = fixture.side as u32;
                assert_eq!((plane.width(), plane.height()), (side, side), "{at}");
                let got: Vec<i64> = (0..side * side)
                    .map(|i| plane.get(i % side, i / side))
                    .collect();
                assert_eq!(got, want, "{at}");
            }
        }
        // The wider length is an HT code-block's by its header (T.814 A.4):
        // more than a byte, in more than three bits of Lblock, the first
        // bit of the length 0.
        let (_, wider) = rewrite(&stream, true, true);
        let first = &wider[0];
        assert!(
            first.len > 1
                && first.bits - first.passes.ilog2() > 3
                && first.len >> (first.bits - 1) == 0,
            "fixture {n}: {first:?}"
        );
    }
}

/// The last fixture's second packet is what a code-block's kind decides
/// the reading of: eighteen passes, which T.800's code-block holds in one
/// length and an HT code-block in one for each of its segments.
#[test]
fn the_two_layers_end_a_bit_plane_and_then_go_on() {
    let (_, packets) = rewrite(&unhex(FIXTURES[4].hex), false, false);
    let passes: Vec<(u32, u32)> = packets.iter().map(|p| (p.passes, p.len)).collect();
    assert_eq!(passes, [(4, 45), (18, 217)]);
}

/// The smallest fixture written wider among code-blocks of either kind is
/// the codestream that first showed the fault, byte for byte: it failed as
/// an HT code-block (`Warning::BadHtCodeBlock`) where the same code-block
/// in the fewest bits, or in a codestream of T.800's alone, decoded.
#[test]
fn the_rewritten_fixture_is_the_codestream_that_failed() {
    let (bytes, packets) = rewrite(&unhex(FIXTURES[0].hex), true, true);
    assert_eq!(
        packets,
        [Packet {
            passes: 1,
            len: 5,
            bits: 4,
            cleanup: false
        }]
    );
    let failed = concat!(
        "ff4fff51002940000000000400000004000000000000000000000004000000040000",
        "0000000000000001070101ff50000800020000c000ff52000c0400000100000404c0",
        "01ff5c00042008ff90000a0000000000170001ff93e940ff921020afff3fffd9",
    );
    assert_eq!(bytes, unhex(failed));
}
