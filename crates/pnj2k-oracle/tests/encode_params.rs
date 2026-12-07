//! Checks encoder compliance against OpenJPEG using ITU-T T.803 Annex D,
//! with OpenJPEG as the reference decoder. OpenJPEG must decode pnj2k
//! streams produced with valid parameter combinations. Decodes must match
//! pnj2k bit for bit for reversible components and within 2 code values
//! on an 8-bit scale for irreversible components, but for those of a case
//! with a region of interest, whose coefficients the two reconstruct at
//! different points of their interval. Tests full resolution and one
//! reduction.

#![cfg(feature = "openjpeg")]

#[path = "../../pnj2k/tests/encode_cases/mod.rs"]
mod encode_cases;

use encode_cases::case;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};
use pnj2k_oracle::openjpeg;
use proptest::prelude::*;

proptest! {
    // Cases the layout or the coefficients rule out, or a decoder cannot
    // take, are rejected rather than drawn around.
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_global_rejects: 1 << 16,
        ..ProptestConfig::default()
    })]

    #[test]
    fn openjpeg_decodes_what_pnj2k_encodes(c in case()) {
        // OpenJPEG fails a tile that holds no sample of a component.
        prop_assume!(!c.has_empty_tile_component());
        // OpenJPEG holds samples in 32 bits, and its 9/7 is in `f32`.
        prop_assume!(c.deepest() <= 16);
        // And it takes PPM's headers tile by tile, where T.800 A.7.4 gives
        // the kth of them to the kth tile-part in the codestream, so it
        // misreads them once tile-parts of several tiles take turns.
        prop_assume!(!c.ppm_interleaved);
        // And it codes a block's passes past its fourth bit-plane without
        // the arithmetic coder by its planes less the region of interest's
        // shift, where T.800 D.6 counts from the first plane coded, so it
        // misreads a shifted block coded with bypass.
        prop_assume!(!c.bypass_roi);
        // Nor does it decode an HT code-block a region of interest shifts.
        // (Of an HT code-block it decodes one HT set, and fails one that
        // holds more passes than a set's three: the cases write one set to
        // a code-block, however many their layers.)
        prop_assume!(!c.ht_roi);
        let bytes = c.encode_valid()?;
        // Nor does it take a tile-part with no bytes after SOD, as packed
        // packet headers leave one whose packets are all empty.
        prop_assume!(!has_empty_tile_part(&bytes));
        // And it takes a PPT segment's index as one through its tile, where
        // T.800 A.7.5 counts it among the segments of its own tile-part
        // header, so it refuses the 0 a tile's second such header begins
        // with.
        prop_assume!(!ppt_parts(&bytes).iter().any(|(_, at)| at.len() > 1));
        // Nor a code-block of more than 30 bit-planes with the region of
        // interest's shift.
        prop_assume!(shifted_planes(&bytes) <= 30);
        let cs = Codestream::parse(&bytes, Mode::Strict)
            .map_err(|e| TestCaseError::fail(format!("parse: {e}")))?;
        let mut dec = Decoder::new();
        for reduce in 0..=cs.min_levels().min(1) {
            let ours = dec.decode_planes(&cs, &bytes, &DecodeRequest::new().fixed_point(false).reduce(reduce));
            // At reduced resolution, a subsampled component can have no samples.
            // pnj2k returns an empty plane; OpenJPEG can fail to decode it.
            // OpenJPEG also derives reduced dimensions from the component's
            // full size instead of the reference grid in T.800 B.5. Compare
            // only components that both codecs decode at matching dimensions.
            // pnj2k failing to decode its own encode fails the case at any
            // discard.
            let ours = ours.map_err(|e| TestCaseError::fail(format!("pnj2k, reduce {reduce}: {e}")))?;
            let empty = ours.planes().iter().any(|p| p.width() == 0 || p.height() == 0);
            if reduce > 0 && empty {
                continue;
            }
            // And OpenJPEG fails a tile whose component keeps neither a
            // column nor a row at the reduced resolution: with no packet
            // there to decode, it takes the reduced resolution as decoded
            // all the same, and fails to allocate the empty buffer its
            // inverse wavelet then sizes.
            if reduce > 0 && c.has_tile_component_gone_at(reduce) {
                continue;
            }
            let theirs = openjpeg::decode_planes(&bytes, u32::from(reduce), 0)
                .map_err(|e| TestCaseError::fail(format!("OpenJPEG, reduce {reduce}: {}", e.0)))?;
            prop_assert_eq!(ours.planes().len(), theirs.len());
            let sizes = |p: &pnj2k::decode::Plane, b: &openjpeg::Plane| (p.width(), p.height()) == (b.width, b.height);
            if reduce > 0 && !ours.planes().iter().zip(&theirs).all(|(a, b)| sizes(a, b)) {
                continue;
            }
            for (k, (a, b)) in ours.planes().iter().zip(&theirs).enumerate() {
                prop_assert_eq!((a.width(), a.height()), (b.width, b.height), "component {}", k);
                let exact = is_reversible(&bytes, k);
                // OpenJPEG brings a region's doubled magnitudes down by the
                // shift and so reconstructs its coefficients at the bottom
                // of their interval (r = 0), where pnj2k takes the middle,
                // as for every other coefficient (T.800 E.1.1.2 leaves r to
                // the decoder): an irreversible component of a case with a
                // region lies up to half a step apart, through the
                // synthesis and the colour transform, so only its decode
                // and its size are held to OpenJPEG's. Reversible ones drop
                // the half bit and are still compared bit for bit.
                if c.roi && !exact {
                    continue;
                }
                // Within 2 of an 8-bit range, as wide again for each bit
                // past 8.
                let tolerance = if exact { 0 } else { 2u64 << a.precision().saturating_sub(8) };
                for y in 0..a.height() {
                    for x in 0..a.width() {
                        let (u, v) = (a.get(x, y), i64::from(b.samples[(y * b.width + x) as usize]));
                        prop_assert!(
                            u.abs_diff(v) <= tolerance,
                            "component {} at ({}, {}), reduce {}: pnj2k {}, OpenJPEG {}",
                            k, x, y, reduce, u, v
                        );
                    }
                }
            }
        }
    }
}

/// Each tile's tile-part headers that hold PPT segments: where the index
/// (Zppt) of each segment lies, one list a header, in the order of the
/// tile-parts.
fn ppt_parts(bytes: &[u8]) -> Vec<(u16, Vec<Vec<usize>>)> {
    let mut tiles: Vec<(u16, Vec<Vec<usize>>)> = Vec::new();
    let mut at = 2;
    while bytes[at..at + 2] != [0xFF, 0x90] {
        at += 2 + usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    }
    while bytes[at..at + 2] == [0xFF, 0x90] {
        let tile = u16::from_be_bytes([bytes[at + 4], bytes[at + 5]]);
        let psot = u32::from_be_bytes([bytes[at + 6], bytes[at + 7], bytes[at + 8], bytes[at + 9]])
            as usize;
        let mut found = Vec::new();
        let mut m = at + 12;
        while bytes[m..m + 2] != [0xFF, 0x93] {
            if bytes[m..m + 2] == [0xFF, 0x61] {
                found.push(m + 4);
            }
            m += 2 + usize::from(u16::from_be_bytes([bytes[m + 2], bytes[m + 3]]));
        }
        if !found.is_empty() {
            match tiles.iter_mut().find(|(t, _)| *t == tile) {
                Some((_, parts)) => parts.push(found),
                None => tiles.push((tile, vec![found])),
            }
        }
        at += psot;
    }
    tiles
}

/// What the encoder's PPT segments cost with OpenJPEG, held to what
/// OpenJPEG 2.5.4 does: Zppt counts a segment among those of its own
/// tile-part header (T.800 A.7.5), which the reference software of T.804
/// writes and reads, and OpenJPEG keeps a tile's segments by their index
/// through all its tile-parts ("Zppt 0 already read"). So it decodes a
/// tile of one tile-part as written, and one of several only with the
/// indices counted on through the tile, which is no other change to the
/// codestream: the packets, the headers and their order are what it reads.
#[test]
fn openjpeg_reads_ppt_indices_through_a_tile() {
    use pnj2k::encode::{Layer, Markers, TileParts, Tiles};
    use pnj2k::{EncodeParams, Encoder, ImageRef, Progression};

    let (w, h) = (96u32, 80u32);
    let px: Vec<u8> = (0..w * h)
        .map(|i| ((i * 13 + i / w * 41 + i % 37 * 7) & 255) as u8)
        .collect();
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let want: Vec<i32> = px.iter().map(|&v| i32::from(v)).collect();
    let ours = |bytes: &[u8]| {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, bytes, &DecodeRequest::new())
            .unwrap();
        planes.planes()[0].as_i32().unwrap().to_vec()
    };
    for (tiles, parts) in [
        (None, TileParts::One),
        (None, TileParts::Resolutions),
        (Some(Tiles::new(48, 40)), TileParts::Resolutions),
    ] {
        let mut params = EncodeParams::builder()
            .reversible(true)
            .levels(2)
            .layers(&[Layer::Bytes(900), Layer::All])
            .progression(Progression::Rlcp)
            .tile_parts(parts)
            .markers(Markers::PPT);
        if let Some(tiles) = tiles {
            params = params.tiles(tiles);
        }
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap();
        let at = format!("{tiles:?}, {parts:?}");
        assert_eq!(ours(&bytes), want, "{at}");
        let packed = ppt_parts(&bytes);
        let several = packed.iter().any(|(_, parts)| parts.len() > 1);
        assert_eq!(several, parts != TileParts::One, "{at}");
        // As written: each header's indices from 0.
        for (_, parts) in &packed {
            for header in parts {
                assert!(
                    header
                        .iter()
                        .enumerate()
                        .all(|(i, &z)| usize::from(bytes[z]) == i),
                    "{at}"
                );
            }
        }
        match openjpeg::decode_planes(&bytes, 0, 0) {
            Ok(theirs) => {
                assert!(!several, "{at}: OpenJPEG now reads Zppt within a header");
                assert_eq!(theirs[0].samples, want, "{at}");
            }
            Err(e) => assert!(several, "{at}: {}", e.0),
        }
        // Counted through the tile, OpenJPEG reads the same codestream, and
        // so does this decoder.
        let mut through = bytes.clone();
        for (_, parts) in &packed {
            for (i, &z) in parts.iter().flatten().enumerate() {
                through[z] = i as u8;
            }
        }
        assert_eq!(ours(&through), want, "{at}");
        let theirs = openjpeg::decode_planes(&through, 0, 0)
            .unwrap_or_else(|e| panic!("{at}, indices through the tile: {}", e.0));
        assert_eq!(theirs[0].samples, want, "{at}");
    }
}

/// Whether a tile-part of the codestream ends at its SOD.
fn has_empty_tile_part(bytes: &[u8]) -> bool {
    let mut at = 2;
    while bytes[at..at + 2] != [0xFF, 0x90] {
        at += 2 + usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    }
    while bytes[at..at + 2] == [0xFF, 0x90] {
        let psot = u32::from_be_bytes([bytes[at + 6], bytes[at + 7], bytes[at + 8], bytes[at + 9]])
            as usize;
        let mut m = at + 12;
        while bytes[m..m + 2] != [0xFF, 0x93] {
            m += 2 + usize::from(u16::from_be_bytes([bytes[m + 2], bytes[m + 3]]));
        }
        if m + 2 == at + psot {
            return true;
        }
        at += psot;
    }
    false
}

/// Whether component `k` of the codestream takes the reversible wavelet,
/// from its COC or the COD.
fn is_reversible(bytes: &[u8], k: usize) -> bool {
    let mut i = 2;
    let mut cod = None;
    let mut coc = None;
    // Csiz, after SOC and SIZ's marker, length, Rsiz and eight sizes.
    let wide = u16::from_be_bytes([bytes[40], bytes[41]]) > 256;
    while i + 4 <= bytes.len() {
        let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        let body = &bytes[i + 4..i + 2 + len];
        match code {
            0xFF52 => cod = Some(body[9] == 1),
            0xFF53 => {
                let (c, at) = if wide {
                    (usize::from(u16::from_be_bytes([body[0], body[1]])), 2)
                } else {
                    (usize::from(body[0]), 1)
                };
                if c == k {
                    coc = Some(body[at + 5] == 1);
                }
            }
            0xFF90 => break,
            _ => {}
        }
        i += 2 + len;
    }
    coc.or(cod).unwrap_or(false)
}

/// The most bit-planes, the region of interest's shift included, any
/// component's code-blocks can have: Mb, its guard bits plus its largest
/// exponent less 1, plus its shift, from the QCD, QCC and RGN segments.
fn shifted_planes(bytes: &[u8]) -> u32 {
    let n = usize::from(u16::from_be_bytes([bytes[40], bytes[41]]));
    let wide = n > 256;
    // Each component's Mb from the QCD, then its QCC, and its shift.
    let mb = |q: &[u8]| {
        let guard = u32::from(q[0] >> 5);
        let eps = match q[0] & 0x1F {
            0 => q[1..].iter().map(|&b| u32::from(b >> 3)).max(),
            _ => q[1..].chunks(2).map(|c| u32::from(c[0] >> 3)).max(),
        };
        (guard + eps.unwrap_or(0)).saturating_sub(1)
    };
    let (mut qcd, mut qcc, mut rgn) = (0, vec![None; n], vec![0; n]);
    let mut i = 2;
    while i + 4 <= bytes.len() {
        let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        let body = &bytes[i + 4..i + 2 + len];
        let (c, at) = if wide {
            (usize::from(u16::from_be_bytes([body[0], body[1]])), 2)
        } else {
            (usize::from(body[0]), 1)
        };
        match code {
            0xFF5C => qcd = mb(body),
            0xFF5D => qcc[c] = Some(mb(&body[at..])),
            0xFF5E => rgn[c] = u32::from(body[at + 1]),
            0xFF90 => break,
            _ => {}
        }
        i += 2 + len;
    }
    (0..n)
        .map(|c| qcc[c].unwrap_or(qcd) + rgn[c])
        .max()
        .unwrap_or(0)
}
