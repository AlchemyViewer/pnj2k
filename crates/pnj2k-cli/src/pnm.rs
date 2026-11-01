//! Binary PGM (P5), PPM (P6) and PAM (P7) images, as Netpbm defines them.

use crate::raster::{Raster, Samples};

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
