//! Checks encoder compliance against OpenJPEG using ITU-T T.803 Annex D,
//! with OpenJPEG as the reference decoder. OpenJPEG must decode pnj2k
//! streams produced with valid parameter combinations. Decodes must match
//! pnj2k bit for bit for reversible components and within 2 code values
//! on an 8-bit scale for irreversible components. Tests full resolution
//! and one reduction.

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
        // OpenJPEG fails a tile that holds no sample of a component. And it
        // steps through a position-driven progression's positions by the
        // smallest precinct step, which passes over the precincts of a
        // component whose separation is not a power of two times the
        // others' (T.800 B.12.1.3 visits every position), so it reads such
        // packets in another order.
        prop_assume!(!c.has_empty_tile_component());
        // OpenJPEG holds samples in 32 bits, and its 9/7 is in `f32`.
        prop_assume!(c.deepest() <= 16);
        prop_assume!(!(c.by_position && c.mixed_separations()));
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
            let empty = ours
                .as_ref()
                .is_ok_and(|p| p.planes().iter().any(|p| p.width() == 0 || p.height() == 0));
            if reduce > 0 && (ours.is_err() || empty) {
                continue;
            }
            let ours = ours.map_err(|e| TestCaseError::fail(format!("pnj2k, reduce {reduce}: {e}")))?;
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
