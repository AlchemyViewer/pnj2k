//! What a codestream's main header says, read without allocating.

use super::markers::{COD, CPF, PRF, SIZ, SOC};
use super::reader::u16_at;
use super::segments::RSIZ_PRF;
use super::segments::{Progression, check_siz};
use super::{MainHeader, Marker, jp2};
use crate::{Error, Limits};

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
    /// Decomposition levels in the main header's coding style.
    ///
    /// Tiles and components may override it; a decode may discard at most the
    /// fewest any of them has.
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
    /// The capabilities field (Rsiz, T.800 Table A.10).
    ///
    /// It is 0 for unrestricted Part 1, 1 and 2 for Profiles 0 and 1, 3 to 7
    /// for the digital cinema and long-term storage profiles, 0x01xx to
    /// 0x09xx for the broadcast and IMF profiles. Bit 15 flags Part 2
    /// capabilities, listed in bits 0 to 11, and bit 14 a capabilities (CAP)
    /// marker segment. A codestream that flags a Part 2 capability is
    /// refused.
    pub profile: u16,
    /// The profile's number, 4096 or more, where a PRF marker segment gives
    /// it.
    ///
    /// Such a number (T.800 A.5.3) is too large for the twelve bits
    /// [`profile`](Self::profile) has for it, which are then all set. It is
    /// reported and not checked: T.800 Table A.55 keeps every such number for
    /// future use.
    pub profile_number: Option<u32>,
    /// The profile of the Part 1 codestream an HTJ2K codestream corresponds
    /// to.
    ///
    /// An HTJ2K codestream (bit 14 of [`profile`](Self::profile)) says so in
    /// a CPF marker segment (T.814 A.6), and the profile is as that Part 1
    /// codestream's Rsiz would give it: 1 and 2 for Profiles 0 and 1. It is
    /// reported and not checked: a parse holds a codestream to the profile
    /// its own Rsiz declares.
    pub corresponding_profile: Option<u32>,
    /// Whether the data is a JP2 file rather than a raw codestream.
    pub jp2: bool,
}

/// Reads a codestream's or JP2 file's main header, without allocating or
/// decoding.
///
/// The header gives the image's size, components, levels and layers.
///
/// Only the main header is read, up to its first coding style (COD) marker
/// segment, so a prefix holding that much is enough. Its marker segments
/// are walked as [`Codestream::parse`](crate::Codestream::parse) walks
/// them, a wrong length found as a parse finds it
/// ([`Warning::BadSegmentLength`](crate::Warning::BadSegmentLength)), so
/// the two read the same segments. They differ only in a main header
/// that breaks a rule of where its segments lie. Of one that holds a
/// second COD, a probe reports the first, and a parse uses the later one
/// and warns of it
/// ([`Warning::DuplicateSegment`](crate::Warning::DuplicateSegment)). Of
/// a PRF or CPF marker segment after COD, where T.800 A.5.3 and T.814 A.6
/// place it before, a parse reads the number all the same and warns of
/// it ([`Warning::MisplacedMarker`](crate::Warning::MisplacedMarker)),
/// and a probe, which stops at COD, reports none.
///
/// # Errors
///
/// [`Error::NotJpeg2000`] for data that is neither, [`Error::Truncated`]
/// where the data ends before the coding style, [`Error::Invalid`] or
/// [`Error::Unsupported`] for headers that cannot be decoded, and
/// [`Error::LimitExceeded`] for an image over the default [`Limits`]. The
/// image and coding style headers are checked as
/// [`Codestream::parse`](crate::Codestream::parse) checks them, so a probe
/// refuses whatever a parse refuses in them.
///
/// # Examples
///
/// ```
/// // An 8x8 mid-grey texture, encoded as Second Life uploads it.
/// let grey = vec![128u8; 8 * 8];
/// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
///
/// let info = pnj2k::probe(&bytes)?;
/// assert_eq!((info.width, info.height, info.components), (8, 8, 1));
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub fn probe(data: &[u8]) -> Result<Info, Error> {
    probe_with_limits(data, Limits::default())
}

/// Reads a main header as [`probe`] does, refusing an image larger than
/// `limits` allow.
///
/// [`Codestream::parse_with_limits`](crate::Codestream::parse_with_limits)
/// refuses the same images, so a probe ahead of a parse with raised limits
/// takes what the parse takes.
///
/// # Errors
///
/// As [`probe`], [`Error::LimitExceeded`] for an image over `limits`.
pub fn probe_with_limits(data: &[u8], limits: Limits) -> Result<Info, Error> {
    let (start, end, jp2, whole) = if data.starts_with(jp2::SIGNATURE) {
        let (range, whole) = jp2::find_codestream_box(data)?;
        (range.start, range.end, true, whole)
    } else {
        start_of_codestream(data)?;
        (0, data.len(), false, false)
    };
    main_header_info(&data[..end], start, jp2, whole, &limits)
        .map_err(|e| super::unextendable(e, whole, start))
}

/// What the main header of the codestream at `start`, which `data` ends
/// with, says of it; the data ends where the codestream box does where
/// `whole`.
fn main_header_info(
    data: &[u8],
    start: usize,
    jp2: bool,
    whole: bool,
    limits: &Limits,
) -> Result<Info, Error> {
    match u16_at(data, start) {
        Some(SOC) => {}
        None => return Err(Error::Truncated),
        Some(_) => return Err(Error::NotJpeg2000),
    }
    let pos = start + 2;
    match u16_at(data, pos) {
        Some(SIZ) => {}
        None => return Err(Error::Truncated),
        Some(_) => {
            return Err(Error::Invalid {
                what: "SIZ must follow SOC",
                offset: pos,
            });
        }
    }
    let mut header = MainHeader::new(data, data.len(), pos, whole, ());
    let (body, _) = header.segment()?;
    let siz = check_siz(body, pos, limits)?;
    let (mut components, mut precision, mut signed, mut subsampled) = (0, 0, false, false);
    for c in siz.components() {
        components += 1;
        precision = precision.max(c.precision);
        signed |= c.signed;
        subsampled |= c.dx != 1 || c.dy != 1;
    }
    let (mut prf, mut cpf) = (None, None);
    let numbered = siz.rsiz & RSIZ_PRF == RSIZ_PRF;
    let (body, pos) = loop {
        match header.next()? {
            Marker::Segment {
                code: COD,
                body,
                pos,
                ..
            } => break (body, pos),
            // The first that holds a number, as a parse takes it.
            Marker::Segment {
                code: CPF, body, ..
            } => cpf = cpf.or_else(|| super::segments::parse_cpf(body)),
            Marker::Segment {
                code: PRF, body, ..
            } if numbered => prf = prf.or_else(|| super::segments::parse_prf(body)),
            Marker::Segment { .. } | Marker::Unexpected { .. } => {}
            Marker::End => {
                return Err(Error::Invalid {
                    what: "main header without COD",
                    offset: start,
                });
            }
            Marker::Out => return Err(Error::Truncated),
        }
    };
    let (cod, ..) = super::segments::parse_cod(body, pos)?;
    Ok(Info {
        width: siz.x1 - siz.x0,
        height: siz.y1 - siz.y0,
        x_offset: siz.x0,
        y_offset: siz.y0,
        components,
        precision,
        signed,
        subsampled,
        tile_width: siz.tw,
        tile_height: siz.th,
        tiles: siz.tiles_x * siz.tiles_y,
        levels: cod.style.levels,
        layers: cod.layers,
        progression: cod.progression,
        reversible: cod.style.reversible,
        colour_transform: cod.mct,
        code_block_width: 1 << cod.style.xcb,
        code_block_height: 1 << cod.style.ycb,
        profile: siz.rsiz,
        profile_number: prf,
        corresponding_profile: cpf,
        jp2,
    })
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
