//! Binary PGM files of 8-bit samples, as command-line decoders write them.

/// Reads a binary (P5) PGM file with a maximum value of at most 255, giving
/// its width, height and samples.
pub(crate) fn read(file: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut fields = Vec::with_capacity(3);
    let mut pos = 2;
    if !file.starts_with(b"P5") {
        return Err("not a binary PGM file".into());
    }
    while fields.len() < 3 {
        match file.get(pos) {
            Some(b'#') => {
                while file.get(pos).is_some_and(|&b| b != b'\n') {
                    pos += 1;
                }
            }
            Some(b) if b.is_ascii_whitespace() => pos += 1,
            Some(b) if b.is_ascii_digit() => {
                let start = pos;
                while file.get(pos).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                }
                let text = std::str::from_utf8(&file[start..pos]).map_err(|e| e.to_string())?;
                fields.push(text.parse::<u32>().map_err(|e| e.to_string())?);
            }
            _ => return Err("malformed PGM header".into()),
        }
    }
    let (width, height, max) = (fields[0], fields[1], fields[2]);
    if max == 0 || max > 255 {
        return Err(format!("PGM maximum value {max} is not 8-bit"));
    }
    let start = pos + 1;
    let count = width as usize * height as usize;
    let samples = file
        .get(start..start + count)
        .ok_or("PGM file is shorter than its header says")?;
    Ok((width, height, samples.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_samples_after_the_header() {
        let file = b"P5\n# made by hand\n3 2\n255\n\x01\x02\x03\x04\x05\x06";
        assert_eq!(read(file).unwrap(), (3, 2, vec![1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn refuses_sixteen_bit_and_short_files() {
        assert!(read(b"P5 1 1 65535\n\x00\x00").is_err());
        assert!(read(b"P5 2 2 255\n\x00").is_err());
        assert!(read(b"P2 1 1 255\n0").is_err());
    }
}
