//! Binary PGM (P5), PPM (P6) and PAM (P7) images, as Netpbm defines them.

use std::cmp::Ordering;

use crate::raster::{Input, InputSamples, Raster, Samples, room_for};

/// Whether `data` starts like a binary PGM, PPM or PAM file.
pub(crate) fn is_pnm(data: &[u8]) -> bool {
    matches!(data.get(..2), Some(b"P5" | b"P6" | b"P7"))
}

/// Encodes `raster`: as PAM where `pam` says to or the channels are
/// neither one nor three, and otherwise as PGM or PPM; with a maximum of
/// 255 or 65535, 16-bit samples big-endian.
pub(crate) fn encode(raster: &Raster<'_>, pam: bool) -> Vec<u8> {
    let (w, h, channels) = (raster.width, raster.height, raster.channels);
    let max = if raster.bits() == 8 { 255 } else { 65535 };
    let mut out = match channels {
        1 if !pam => format!("P5\n{w} {h}\n{max}\n"),
        3 if !pam => format!("P6\n{w} {h}\n{max}\n"),
        _ => {
            let tuple = match channels {
                1 => "TUPLTYPE GRAYSCALE\n",
                2 => "TUPLTYPE GRAYSCALE_ALPHA\n",
                3 => "TUPLTYPE RGB\n",
                4 => "TUPLTYPE RGB_ALPHA\n",
                _ => "",
            };
            format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH {channels}\nMAXVAL {max}\n{tuple}ENDHDR\n")
        }
    }
    .into_bytes();
    match raster.samples {
        Samples::U8(v) => out.extend_from_slice(v),
        Samples::U16(v) => out.extend(v.iter().flat_map(|s| s.to_be_bytes())),
    }
    out
}

/// Decodes the first image of a binary PGM, PPM or PAM file. The maximum
/// is white (Netpbm), so samples are scaled to the full range of the bits
/// they are kept in: a maximum below 255 up to 8 bits, and one above to
/// as many bits as it takes, 9 to 16, where it is not already all ones.
pub(crate) fn decode(data: &[u8]) -> Result<Input, String> {
    let (header, format) = match data.get(..2) {
        Some(b"P5") => (pnm_header(data, 1)?, "PGM"),
        Some(b"P6") => (pnm_header(data, 3)?, "PPM"),
        Some(b"P7") => (pam_header(data)?, "PAM"),
        _ => return Err("not a binary PGM, PPM or PAM file".to_owned()),
    };
    let Header {
        width,
        height,
        depth,
        max,
        start,
    } = header;
    if width == 0 || height == 0 {
        return Err("an image of no pixels".to_owned());
    }
    if depth == 0 || depth > 16 {
        return Err(format!(
            "{depth} channels per pixel; the encoder takes 1 to 16"
        ));
    }
    if max == 0 || max > 65535 {
        return Err(format!("a maximum sample value of {max}"));
    }
    // Samples past 255 take two bytes, most significant first.
    let unit = if max > 255 { 2 } else { 1 };
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(depth as usize))
        .and_then(|n| n.checked_mul(unit))
        .ok_or("an image too large to hold")?;
    let raster = data
        .get(start..)
        .and_then(|r| r.get(..len))
        .ok_or("the data ends before the pixels the header gives")?;
    let samples = match max.cmp(&255) {
        Ordering::Greater => {
            // As many bits as the maximum takes, each sample scaled to their
            // range, which leaves it as it is where the maximum fills them.
            let bits = 32 - max.leading_zeros();
            let full = (1u32 << bits) - 1;
            let pairs = raster.as_chunks::<2>().0;
            let mut samples = room_for(pairs.len())?;
            samples.extend(pairs.iter().map(|&b| {
                let v = u32::from(u16::from_be_bytes(b)).min(max);
                ((v * full + max / 2) / max) as u16
            }));
            InputSamples::U16 {
                samples,
                bits: bits as u8,
            }
        }
        Ordering::Equal => {
            let mut samples = room_for(raster.len())?;
            samples.extend_from_slice(raster);
            InputSamples::U8(samples)
        }
        Ordering::Less => {
            let mut samples = room_for(raster.len())?;
            samples.extend(
                raster
                    .iter()
                    .map(|&v| ((u32::from(v).min(max) * 255 + max / 2) / max) as u8),
            );
            InputSamples::U8(samples)
        }
    };
    Ok(Input {
        width,
        height,
        channels: depth as u8,
        samples,
        format,
        colour_doubt: None,
    })
}

/// What a header says, and where the samples start.
struct Header {
    width: u32,
    height: u32,
    depth: u32,
    max: u32,
    start: usize,
}

/// Reads a P5 or P6 header: width, height and maximum, separated by
/// whitespace and comments, then one whitespace byte.
fn pnm_header(data: &[u8], depth: u32) -> Result<Header, String> {
    let mut pos = 2;
    let mut fields = [0u32; 3];
    for field in &mut fields {
        pos = skip_space(data, pos);
        let (value, next) = number(data, pos)?;
        *field = value;
        pos = next;
    }
    match data.get(pos) {
        Some(c) if c.is_ascii_whitespace() => {}
        _ => return Err("a header that does not end in whitespace".to_owned()),
    }
    Ok(Header {
        width: fields[0],
        height: fields[1],
        depth,
        max: fields[2],
        start: pos + 1,
    })
}

/// Reads a P7 header: lines of a keyword and a value, up to ENDHDR.
fn pam_header(data: &[u8]) -> Result<Header, String> {
    let mut pos = 2;
    let (mut width, mut height, mut depth, mut max) = (None, None, None, None);
    loop {
        let rest = data.get(pos..).unwrap_or_default();
        let Some(eol) = rest.iter().position(|&c| c == b'\n') else {
            return Err("a PAM header without ENDHDR".to_owned());
        };
        let line = std::str::from_utf8(&rest[..eol])
            .map_err(|_| "a PAM header that is not text")?
            .trim();
        pos += eol + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let value = value.trim();
        let parse = |v: &str| {
            v.parse::<u32>()
                .map_err(|_| format!("a PAM {key} of {}", quoted(v)))
        };
        match key {
            "ENDHDR" => break,
            "WIDTH" => width = Some(parse(value)?),
            "HEIGHT" => height = Some(parse(value)?),
            "DEPTH" => depth = Some(parse(value)?),
            "MAXVAL" => max = Some(parse(value)?),
            // The tuple type names what the channels are; the encoder
            // takes them as they come.
            "TUPLTYPE" => {}
            _ => return Err(format!("an unknown PAM header line {}", quoted(line))),
        }
    }
    let (Some(width), Some(height), Some(depth), Some(max)) = (width, height, depth, max) else {
        return Err("a PAM header without WIDTH, HEIGHT, DEPTH and MAXVAL".to_owned());
    };
    Ok(Header {
        width,
        height,
        depth,
        max,
        start: pos,
    })
}

/// Skips whitespace and comments, which run from `#` to the end of the
/// line.
fn skip_space(data: &[u8], mut pos: usize) -> usize {
    while let Some(&c) = data.get(pos) {
        if c == b'#' {
            while data.get(pos).is_some_and(|&c| c != b'\n') {
                pos += 1;
            }
        } else if c.is_ascii_whitespace() {
            pos += 1;
        } else {
            break;
        }
    }
    pos
}

/// Reads a decimal number at `pos`, giving it and where it ends.
fn number(data: &[u8], pos: usize) -> Result<(u32, usize), String> {
    let digits = data
        .get(pos..)
        .unwrap_or_default()
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    if digits == 0 {
        return Err("a header with a missing or malformed number".to_owned());
    }
    let text = std::str::from_utf8(&data[pos..pos + digits]).unwrap_or_default();
    let value = text
        .parse::<u32>()
        .map_err(|_| format!("a header number too large: {}", quoted(text)))?;
    Ok((value, pos + digits))
}

/// The most characters of a header an error quotes.
const QUOTED: usize = 40;

/// `text` as an error quotes it: no more than its first [`QUOTED`]
/// characters, since a header's number or line can be as long as the
/// file.
fn quoted(text: &str) -> String {
    match text.char_indices().nth(QUOTED) {
        Some((end, _)) => format!("{:?}...", &text[..end]),
        None => format!("{text:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgm_and_pam_round_trip() {
        let pixels: Vec<u8> = (0..24).collect();
        for channels in [1, 2, 3, 4] {
            let raster = Raster {
                width: 3,
                height: 2,
                channels,
                samples: Samples::U8(&pixels[..6 * channels]),
            };
            for pam in [false, true] {
                let image = decode(&encode(&raster, pam)).unwrap();
                assert_eq!((image.width, image.height), (3, 2));
                assert_eq!(usize::from(image.channels), channels);
                assert_eq!(image.as_u8().unwrap(), &pixels[..6 * channels]);
            }
        }
    }

    #[test]
    fn comments_and_small_maxima_are_read() {
        let mut data = b"P5 # a comment\n2 # width\n1\n15\n".to_vec();
        data.extend_from_slice(&[0, 15]);
        let image = decode(&data).unwrap();
        assert_eq!(image.as_u8().unwrap(), [0, 255]);
    }

    #[test]
    fn maxima_past_255_are_read_as_their_bits() {
        let mut data = b"P5\n2 1\n4095\n".to_vec();
        data.extend_from_slice(&[0x0F, 0xFF, 0xFF, 0xFF]);
        let image = decode(&data).unwrap();
        assert_eq!(
            image.samples,
            InputSamples::U16 {
                samples: vec![4095, 4095],
                bits: 12
            }
        );
    }

    /// The maximum is white, also where it is not a power of two less one.
    #[test]
    fn maxima_past_255_are_scaled_to_their_bits() {
        let mut data = b"P5
3 1
256
"
        .to_vec();
        data.extend_from_slice(&[0, 0, 0, 128, 1, 0]);
        let image = decode(&data).unwrap();
        assert_eq!(
            image.samples,
            InputSamples::U16 {
                samples: vec![0, 256, 511],
                bits: 9
            }
        );
    }

    /// A header's number or line can be as long as the file, and an error
    /// quotes only its start.
    #[test]
    fn errors_quote_the_start_of_a_long_header() {
        let nines = "9".repeat(100_000);
        for data in [
            format!("P5\n{nines} 1\n255\n"),
            format!("P7\nWIDTH {nines}\n"),
            format!("P7\n{nines}\n"),
        ] {
            let error = decode(data.as_bytes()).unwrap_err();
            assert!(error.len() < 100, "{} bytes", error.len());
            assert!(error.contains("\"99999999"), "{error}");
        }
        assert_eq!(
            decode(b"P5\n99999999999 1\n255\n").unwrap_err(),
            "a header number too large: \"99999999999\""
        );
    }

    #[test]
    fn bad_headers_are_refused() {
        for data in [
            &b"P5\n"[..],
            b"P6\n2 2\n255\n\0\0",
            b"P5\n99999999999 1\n255\n",
            b"P5\n1 1\n65535\n\0",
            b"P7\nWIDTH 1\nENDHDR\n",
            b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 17\nMAXVAL 255\nENDHDR\n",
        ] {
            assert!(decode(data).is_err(), "{data:?}");
        }
    }
}
