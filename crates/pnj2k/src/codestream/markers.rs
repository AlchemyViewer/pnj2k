//! Marker codes (T.800 Table A.2) and which may appear where.

pub(crate) const SOC: u16 = 0xFF4F;
pub(crate) const CAP: u16 = 0xFF50;
pub(crate) const SIZ: u16 = 0xFF51;
pub(crate) const COD: u16 = 0xFF52;
pub(crate) const COC: u16 = 0xFF53;
pub(crate) const TLM: u16 = 0xFF55;
pub(crate) const PRF: u16 = 0xFF56;
pub(crate) const PLM: u16 = 0xFF57;
pub(crate) const PLT: u16 = 0xFF58;
pub(crate) const CPF: u16 = 0xFF59;
pub(crate) const QCD: u16 = 0xFF5C;
pub(crate) const QCC: u16 = 0xFF5D;
pub(crate) const RGN: u16 = 0xFF5E;
pub(crate) const POC: u16 = 0xFF5F;
pub(crate) const PPM: u16 = 0xFF60;
pub(crate) const PPT: u16 = 0xFF61;
pub(crate) const CRG: u16 = 0xFF63;
pub(crate) const COM: u16 = 0xFF64;
pub(crate) const SOT: u16 = 0xFF90;
pub(crate) const SOP: u16 = 0xFF91;
pub(crate) const EPH: u16 = 0xFF92;
pub(crate) const SOD: u16 = 0xFF93;
pub(crate) const EOC: u16 = 0xFFD9;

/// Codes 0xFF30 to 0xFF3F carry no segment, and a decoder skips them
/// (T.800 A.1.3).
pub(crate) fn is_lengthless(code: u16) -> bool {
    (0xFF30..=0xFF3F).contains(&code)
}

/// Marker segments a main header may hold.
pub(crate) fn is_main_header_segment(code: u16) -> bool {
    matches!(
        code,
        CAP | COD | COC | TLM | PRF | PLM | CPF | QCD | QCC | RGN | POC | PPM | CRG | COM
    )
}

/// Marker segments a tile-part header may hold.
pub(crate) fn is_tile_part_segment(code: u16) -> bool {
    matches!(code, COD | COC | QCD | QCC | RGN | POC | PPT | PLT | COM)
}

/// Markers that may follow a marker segment in a main header: a skipped
/// unknown segment must land on one of these.
pub(crate) fn valid_in_main_header(code: u16) -> bool {
    is_main_header_segment(code) || is_lengthless(code) || code == SOT || code == EOC
}

/// Markers that may follow a marker segment in a tile-part header.
pub(crate) fn valid_in_tile_part_header(code: u16) -> bool {
    is_tile_part_segment(code) || is_lengthless(code) || code == SOD
}

/// Markers Part 1 defines anywhere in a codestream.
pub(crate) fn is_part1(code: u16) -> bool {
    is_main_header_segment(code)
        || is_tile_part_segment(code)
        || matches!(code, SOC | SIZ | SOT | SOP | EPH | SOD | EOC)
}

/// The part of ISO/IEC 15444 that defines a code Part 1 leaves reserved,
/// for warnings: Part 2's marker segments (T.801 Table A.19), Part 8's SEC
/// and Part 11's JPWL markers.
pub(crate) fn defined_by(code: u16) -> Option<&'static str> {
    match code {
        0xFF5A | 0xFF5B | 0xFF70..=0xFF79 | 0xFF94 => Some("Part 2"),
        0xFF65 => Some("Part 8"),
        0xFF66..=0xFF69 => Some("Part 11"),
        _ => None,
    }
}

/// The Part 2 capability a marker segment of T.801 Table A.19 carries,
/// where decoding the codestream needs it: every one but RLT, an index of
/// precinct lengths.
pub(crate) fn part2_capability(code: u16) -> Option<&'static str> {
    Some(match code {
        0xFF70 => "variable DC offsets (Part 2)",
        0xFF71 => "visual masking (Part 2)",
        0xFF72 | 0xFF73 => "arbitrary decomposition styles (Part 2)",
        0xFF74 | 0xFF75 | 0xFF77 | 0xFF78 => "multiple component transformations (Part 2)",
        0xFF76 => "non-linear point transformations (Part 2)",
        0xFF79 => "arbitrary transformation kernels (Part 2)",
        0xFF5A | 0xFF5B => "precinct-dependent quantisation (Part 2)",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengthless_markers_are_the_ff3x_block() {
        assert!(is_lengthless(0xFF30));
        assert!(is_lengthless(0xFF3F));
        assert!(!is_lengthless(0xFF40));
        assert!(!is_lengthless(0xFF2F));
    }

    #[test]
    fn headers_take_their_own_segments() {
        assert!(valid_in_main_header(PPM) && !valid_in_tile_part_header(PPM));
        assert!(valid_in_tile_part_header(PPT) && !valid_in_main_header(PPT));
        assert!(valid_in_main_header(SOT) && valid_in_tile_part_header(SOD));
        assert!(!is_part1(0xFF74) && defined_by(0xFF74) == Some("Part 2"));
        assert_eq!(defined_by(0xFF67), Some("Part 11"));
        for code in [0xFF5A, 0xFF5B, 0xFF70, 0xFF71, 0xFF79] {
            assert!(part2_capability(code).is_some() && defined_by(code) == Some("Part 2"));
        }
        assert!(part2_capability(0xFF94).is_none() && defined_by(0xFF94) == Some("Part 2"));
    }
}
