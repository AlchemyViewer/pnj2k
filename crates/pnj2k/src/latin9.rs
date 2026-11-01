//! ISO/IEC 8859-15 (Latin-9), the character set T.800 registers comment
//! text in (Rcom 1, Table A.44): ISO/IEC 8859-1's characters at their own
//! code points, but for eight bytes it gives to the euro sign, S and Z
//! with caron, the OE ligature and Y with diaeresis.

/// The eight bytes Latin-9 reassigns, and the characters it gives them.
const REASSIGNED: [(u8, char); 8] = [
    (0xA4, '\u{20AC}'),
    (0xA6, '\u{160}'),
    (0xA8, '\u{161}'),
    (0xB4, '\u{17D}'),
    (0xB8, '\u{17E}'),
    (0xBC, '\u{152}'),
    (0xBD, '\u{153}'),
    (0xBE, '\u{178}'),
];

/// The character byte `b` is.
pub(crate) fn decode(b: u8) -> char {
    REASSIGNED
        .iter()
        .find(|&&(r, _)| r == b)
        .map_or(char::from(b), |&(_, c)| c)
}

/// The byte that is `c`, where Latin-9 has `c`.
pub(crate) fn encode(c: char) -> Option<u8> {
    if let Some(&(b, _)) = REASSIGNED.iter().find(|&&(_, r)| r == c) {
        return Some(b);
    }
    // The characters ISO/IEC 8859-1 has at the reassigned bytes are not in
    // Latin-9.
    u8::try_from(c)
        .ok()
        .filter(|b| !REASSIGNED.iter().any(|&(r, _)| r == *b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_is_a_character_that_encodes_to_it() {
        for b in 0..=255u8 {
            assert_eq!(encode(decode(b)), Some(b), "{b:#04X}");
        }
    }

    #[test]
    fn only_latin_9_characters_encode() {
        assert_eq!(decode(0xA4), '\u{20AC}');
        assert_eq!(decode(0xE9), '\u{E9}');
        for c in ['\u{A4}', '\u{BD}', '\u{100}', '\u{65E5}', '\u{1F600}'] {
            assert_eq!(encode(c), None, "{c}");
        }
    }
}
