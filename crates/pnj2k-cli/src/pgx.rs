//! PGX images: one component each, as JPEG 2000's conformance suite holds
//! its reference images.
//!
//! A header line `PG ML|LM [+|-]depth width height`, its byte order big
//! (`ML`) or little endian and a sign of `-` for signed samples, then the
//! samples row after row, of one byte to 8 bits of depth, two to 16 and
//! four past it.

use crate::raster::room_for;

/// One component read from a PGX file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Pgx {
    /// Width in samples.
    pub(crate) width: u32,
    /// Height in samples.
    pub(crate) height: u32,
    /// Bits per sample, 1 to 32.
    pub(crate) precision: u8,
    /// Whether the samples are signed.
    pub(crate) signed: bool,
    /// The samples, row after row.
    pub(crate) samples: Vec<i64>,
}

/// Reads the PGX image in `data`.
pub(crate) fn decode(data: &[u8]) -> Result<Pgx, String> {
    let end = data
        .iter()
        .take(256)
        .position(|&b| b == b'\n')
        .ok_or("not a PGX file: no header line")?;
    let header = std::str::from_utf8(&data[..end]).map_err(|_| "a PGX header not in ASCII")?;
    let mut fields = header.split_ascii_whitespace();
    if fields.next() != Some("PG") {
        return Err("not a PGX file".to_owned());
    }
    let big_endian = match fields.next() {
        Some("ML") => true,
        Some("LM") => false,
        _ => return Err("a PGX byte order other than ML or LM".to_owned()),
    };
    // The sign may stand alone or be joined to the depth.
    let mut rest: Vec<&str> = fields.collect();
    let mut signed = false;
    match rest.first().copied() {
        Some("+") => {
            rest.remove(0);
        }
        Some("-") => {
            rest.remove(0);
            signed = true;
        }
        Some(s) if s.starts_with('-') => {
            rest[0] = &s[1..];
            signed = true;
        }
        Some(s) if s.starts_with('+') => rest[0] = &s[1..],
        _ => {}
    }
    let [depth, width, height] = rest[..] else {
        return Err("a PGX header without a depth, width and height".to_owned());
    };
    let number = |s: &str, what: &str| {
        s.parse::<u32>()
            .map_err(|_| format!("a PGX {what} of {s:?}"))
    };
    let (depth, width, height) = (
        number(depth, "depth")?,
        number(width, "width")?,
        number(height, "height")?,
    );
    if !(1..=32).contains(&depth) {
        return Err(format!("a PGX depth of {depth}: 1 to 32"));
    }
    if width == 0 || height == 0 {
        return Err("a PGX image of no samples".to_owned());
    }
    let bytes = match depth {
        1..=8 => 1,
        9..=16 => 2,
        _ => 4,
    };
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or("a PGX image too large to hold")?;
    let body = data
        .get(end + 1..)
        .and_then(|b| b.get(..count.checked_mul(bytes)?))
        .ok_or("the data ends before the samples the PGX header gives")?;
    let lo = if signed { -(1i64 << (depth - 1)) } else { 0 };
    let hi = if signed {
        (1i64 << (depth - 1)) - 1
    } else {
        (1i64 << depth) - 1
    };
    let mut samples = room_for(count)?;
    for c in body.chunks_exact(bytes) {
        let mut v = 0u64;
        for k in 0..bytes {
            let b = if big_endian { c[k] } else { c[bytes - 1 - k] };
            v = v << 8 | u64::from(b);
        }
        let bits = 8 * bytes as u32;
        let v = if signed && v >> (bits - 1) & 1 == 1 {
            v as i64 - (1i64 << bits)
        } else {
            v as i64
        };
        if !(lo..=hi).contains(&v) {
            return Err(format!("a PGX sample of {v}, outside its {depth} bits"));
        }
        samples.push(v);
    }
    Ok(Pgx {
        width,
        height,
        precision: depth as u8,
        signed,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_byte_orders_and_signs_read() {
        let mut big = b"PG ML + 12 2 1\n".to_vec();
        big.extend_from_slice(&[0x0F, 0xFF, 0x00, 0x01]);
        let p = decode(&big).unwrap();
        assert_eq!(
            (p.width, p.height, p.precision, p.signed),
            (2, 1, 12, false)
        );
        assert_eq!(p.samples, [4095, 1]);
        let mut little = b"PG LM -9 1 2\n".to_vec();
        little.extend_from_slice(&[0x00, 0xFF, 0xFF, 0x00]);
        let p = decode(&little).unwrap();
        assert!(p.signed);
        assert_eq!(p.samples, [-256, 255]);
        let mut wide = b"PG ML 20 1 1\n".to_vec();
        wide.extend_from_slice(&[0, 0x0F, 0xFF, 0xFF]);
        assert_eq!(decode(&wide).unwrap().samples, [(1 << 20) - 1]);
    }

    #[test]
    fn damaged_files_are_refused() {
        let good = b"PG ML + 8 2 2\n\x01\x02\x03\x04".to_vec();
        decode(&good).unwrap();
        for n in 0..good.len() {
            assert!(decode(&good[..n]).is_err(), "{n} bytes");
        }
        for bad in [
            &b"PG XX 8 1 1\n\0"[..],
            b"PG ML 0 1 1\n\0",
            b"PG ML 33 1 1\n\0",
            b"PG ML 8 0 1\n",
            b"PG ML 4 1 1\n\x10",
            b"P5 1 1 255\n\0",
        ] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
    }
}
