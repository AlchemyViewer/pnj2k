//! What a codestream's main header says, read without allocating.

use super::jp2;
use super::markers::{self, COD, SIZ, SOC, SOT};
use super::reader::{Reader, u16_at};
use super::segments::Progression;
use crate::Error;

/// A summary of what a codestream's main header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Info {
    /// Image width: the reference grid's width less the image offset.
    pub width: u32,
    /// Image height.
    pub height: u32,
    /// Horizontal offset of the image on the reference grid.
    pub x_offset: u32,
    /// Vertical offset of the image on the reference grid.
    pub y_offset: u32,
    /// Number of components.
    pub components: u16,
    /// The largest component precision, in bits.
    pub precision: u8,
    /// Whether any component is signed.
    pub signed: bool,
    /// Whether any component is subsampled.
    pub subsampled: bool,
    /// Nominal tile width.
    pub tile_width: u32,
    /// Nominal tile height.
    pub tile_height: u32,
    /// Number of tiles.
    pub tiles: u32,
    /// Decomposition levels in the main header's coding style. Tiles and
    /// components may override it; a decode may discard at most the fewest
    /// any of them has.
    pub levels: u8,
    /// Quality layers.
    pub layers: u16,
    /// Progression order in the main header.
    pub progression: Progression,
    /// Whether the main header's wavelet is the reversible 5/3.
    pub reversible: bool,
    /// Whether the main header asks for a colour transform on the first
    /// three components.
    pub colour_transform: bool,
    /// Nominal code-block width.
    pub code_block_width: u32,
    /// Nominal code-block height.
    pub code_block_height: u32,
    /// The capabilities field (Rsiz): 0 for unrestricted Part 1, 1 and 2
    /// for Profiles 0 and 1, other values for later profiles.
    pub profile: u16,
    /// Whether the data is a JP2 file rather than a raw codestream.
    pub jp2: bool,
}

/// Reads the size, components, levels and layers of a codestream or JP2
/// file from its main header, without allocating and without decoding.
///
/// Only the main header is read, up to its coding style (COD) marker
/// segment, so a prefix holding that much is enough.
///
/// # Errors
///
/// [`Error::NotJpeg2000`] for data that is neither, [`Error::Truncated`]
/// where the data ends before the coding style, and [`Error::Invalid`] or
/// [`Error::Unsupported`] for headers that cannot be decoded.
///
/// ```
/// # let bytes = pnj2k::doc_sample();
/// let info = pnj2k::probe(&bytes)?;
/// assert_eq!((info.width, info.height, info.components), (8, 8, 1));
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub fn probe(data: &[u8]) -> Result<Info, Error> {
    let (start, end, jp2) = if data.starts_with(jp2::SIGNATURE) {
        let range = jp2::find_codestream(data)?;
        (range.start, range.end, true)
    } else {
        start_of_codestream(data)?;
        (0, data.len(), false)
    };
    let data = &data[..end];
    match u16_at(data, start) {
        Some(SOC) => {}
        None => return Err(Error::Truncated),
        Some(_) => return Err(Error::NotJpeg2000),
    }
    let mut pos = start + 2;
    let body = segment(data, pos, SIZ)?;
    let mut r = Reader::new(body);
    let short = Error::Invalid {
        what: "SIZ length",
        offset: pos,
    };
    let profile = r.u16().ok_or(short)?;
    let mut f = [0u32; 8];
    for v in &mut f {
        *v = r.u32().ok_or(short)?;
    }
    let [x1, y1, x0, y0, tw, th, tx0, ty0] = f;
    let components = r.u16().ok_or(short)?;
    if x1 <= x0 || y1 <= y0 || tw == 0 || th == 0 || tx0 > x0 || ty0 > y0 || components == 0 {
        return Err(Error::Invalid {
            what: "SIZ",
            offset: pos,
        });
    }
    let (mut precision, mut signed, mut subsampled) = (0, false, false);
    for _ in 0..components {
        let (s, dx, dy) = (
            r.u8().ok_or(short)?,
            r.u8().ok_or(short)?,
            r.u8().ok_or(short)?,
        );
        precision = precision.max((s & 0x7F) + 1);
        signed |= s & 0x80 != 0;
        subsampled |= dx != 1 || dy != 1;
    }
    let tiles_x = u64::from(x1 - tx0).div_ceil(u64::from(tw));
    let tiles_y = u64::from(y1 - ty0).div_ceil(u64::from(th));
    pos += 2 + body.len() + 2;

    loop {
        let code = u16_at(data, pos).ok_or(Error::Truncated)?;
        if markers::is_lengthless(code) {
            pos += 2;
            continue;
        }
        if code == SOT {
            return Err(Error::Invalid {
                what: "main header without COD",
                offset: start,
            });
        }
        let body = segment(data, pos, code)?;
        if code == COD {
            let (cod, _) = super::segments::parse_cod(body, pos)?;
            return Ok(Info {
                width: x1 - x0,
                height: y1 - y0,
                x_offset: x0,
                y_offset: y0,
                components,
                precision,
                signed,
                subsampled,
                tile_width: tw,
                tile_height: th,
                tiles: (tiles_x * tiles_y).min(u64::from(u32::MAX)) as u32,
                levels: cod.style.levels,
                layers: cod.layers,
                progression: cod.progression,
                reversible: cod.style.reversible,
                colour_transform: cod.mct,
                code_block_width: 1 << cod.style.xcb,
                code_block_height: 1 << cod.style.ycb,
                profile,
                jp2,
            });
        }
        pos += 2 + body.len() + 2;
    }
}

/// Checks that `data` begins as a raw codestream would.
pub(crate) fn start_of_codestream(data: &[u8]) -> Result<(), Error> {
    match data {
        [] | [0xFF] => Err(Error::Truncated),
        [0xFF, 0x4F, ..] => Ok(()),
        _ if data.len() < jp2::SIGNATURE.len() && jp2::SIGNATURE.starts_with(data) => {
            Err(Error::Truncated)
        }
        _ => Err(Error::NotJpeg2000),
    }
}

/// The body of the marker segment at `pos`, which must carry `code`.
fn segment(data: &[u8], pos: usize, code: u16) -> Result<&[u8], Error> {
    let found = u16_at(data, pos).ok_or(Error::Truncated)?;
    if found != code {
        return Err(Error::Invalid {
            what: "SIZ must follow SOC",
            offset: pos,
        });
    }
    let len = usize::from(u16_at(data, pos + 2).ok_or(Error::Truncated)?);
    if len < 2 {
        return Err(Error::Invalid {
            what: "marker segment length",
            offset: pos,
        });
    }
    data.get(pos + 4..pos + 2 + len).ok_or(Error::Truncated)
}
