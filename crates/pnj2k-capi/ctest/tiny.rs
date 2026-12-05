//! The tiny codestream that the C API's tests, the C test program `cargo
//! xtask c-test` runs, and the command-line tool's tests read: one
//! source, included by its path where each needs it, so that they test
//! the same bytes.

/// A tiny codestream: an 8x8 image of `components` 8-bit unsigned
/// components whose packets are all empty, so that it decodes to
/// mid-grey, in one tile of one layer and one level of the 5/3; with a
/// comment registered as text where `comment` gives its bytes.
pub(crate) fn tiny_codestream(components: u16, comment: Option<&[u8]>) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    // SIZ: 8x8, one tile, the components each 8 bits and unsigned.
    let siz_len = 38 + 3 * components;
    b.extend_from_slice(&[0xFF, 0x51]);
    b.extend_from_slice(&siz_len.to_be_bytes());
    b.extend_from_slice(&[0, 0]);
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&components.to_be_bytes());
    for _ in 0..components {
        b.extend_from_slice(&[7, 1, 1]);
    }
    // COD: LRCP, one layer, one level, 64x64 code-blocks, 5/3.
    b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    // QCD: no quantisation, one guard bit.
    b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3]);
    if let Some(text) = comment {
        // COM, its registration 1, text.
        b.extend_from_slice(&[0xFF, 0x64]);
        b.extend_from_slice(&((4 + text.len()) as u16).to_be_bytes());
        b.extend_from_slice(&[0, 1]);
        b.extend_from_slice(text);
    }
    // One tile-part holding two empty packets a component.
    let packets = 2 * usize::from(components);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((14 + packets) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend(std::iter::repeat_n(0, packets));
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}
