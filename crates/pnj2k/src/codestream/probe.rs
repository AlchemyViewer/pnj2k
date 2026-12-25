//! What a codestream's main header says, read without allocating.

use super::markers::{COD, CPF, PRF, SIZ, SOC};
use super::reader::u16_at;
use super::segments::RSIZ_PRF;
use super::segments::{Cod, Progression, check_siz};
use super::{MainHeader, Marker, jp2};
use crate::{Error, Limits};

/// A summary of what a codestream's main header says.
///
/// Its coding style, from [`levels`](Self::levels) to [`eph`](Self::eph)
/// and [`precincts`](Self::precincts), is what the main header's coding
/// style default (COD) marker segment gives the image as a whole (T.800
/// A.6.1, Tables A.12 to A.21). A coding style component (COC) marker
/// segment may give a component a coding style of its own, a tile-part
/// header's COD or COC a tile or a tile-component one, and a progression
/// order change (POC) marker segment the packets another order (A.6's
/// precedence); none of them changes these fields.
/// [`Codestream::max_reduce`](crate::Codestream::max_reduce) gives the
/// fewest levels any tile-component has.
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
    /// Decomposition levels in the main header's coding style (NL, SPcod's
    /// first field: T.800 Table A.15).
    ///
    /// Tiles and components may override it; a decode may discard at most the
    /// fewest any of them has.
    pub levels: u8,
    /// Quality layers in the main header's coding style (SGcod's second
    /// field: T.800 Table A.14).
    pub layers: u16,
    /// Progression order in the main header's coding style (SGcod's first
    /// field: T.800 Tables A.14 and A.16).
    pub progression: Progression,
    /// Whether the main header's wavelet is the reversible 5/3 (SPcod's
    /// transformation: T.800 Table A.20); the irreversible 9/7 where not.
    pub reversible: bool,
    /// Whether the main header asks for a colour transform on the first
    /// three components (SGcod's multiple component transformation: T.800
    /// Table A.17).
    ///
    /// It is the reversible transform with the 5/3 wavelet and the
    /// irreversible one with the 9/7.
    pub colour_transform: bool,
    /// Nominal code-block width in the main header's coding style (2^xcb,
    /// T.800 Table A.18).
    pub code_block_width: u32,
    /// Nominal code-block height (2^ycb, T.800 Table A.18).
    pub code_block_height: u32,
    /// The code-block style flags of the main header's coding style
    /// (SPcod's fourth field), by bit as T.800 Table A.19 and T.814 Tables
    /// A.3 and A.4 give them.
    ///
    /// Bits 0 to 5 are Part 1's: selective arithmetic coding bypass (0x01),
    /// a reset of contexts on each coding pass (0x02), termination on each
    /// coding pass (0x04), vertically causal contexts (0x08), predictable
    /// termination (0x10) and segmentation symbols (0x20). Bit 6 (0x40)
    /// makes every code-block an HT one (T.814 Table A.3), of whose other
    /// flags only the vertically causal one is kept; bits 6 and 7 together
    /// (0xC0) leave each code-block to be of either kind (Table A.4), with
    /// neither bypass nor termination on each pass. A bit the tables
    /// reserve reads as clear, as a decode ignores it.
    /// [`BlockStyle::from_bits`](crate::encode::BlockStyle::from_bits)
    /// names bits 0 to 6, the flags an encode takes.
    ///
    /// A COC marker segment, or a tile-part header, may give a
    /// tile-component another style:
    /// [`Codestream::code_block_style`](crate::Codestream::code_block_style)
    /// gives the one each tile-component's code-blocks are coded with.
    pub code_block_style: u8,
    /// Each resolution's precinct size; see [`precincts`](Self::precincts).
    pub(super) precincts: Precincts,
    /// Whether the main header's coding style allows SOP marker segments
    /// before packets (Scod bit 1, T.800 Table A.13).
    ///
    /// A packet may then begin with one; where this is clear none does.
    pub sop: bool,
    /// Whether the main header's coding style puts an EPH marker after each
    /// packet header (Scod bit 2, T.800 Table A.13).
    pub eph: bool,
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

impl Info {
    /// The precinct sizes of the main header's coding style as width and
    /// height exponents (PPx and PPy, T.800 Table A.21), from the lowest
    /// resolution up: one pair for each resolution, of which there is one
    /// more than [`levels`](Self::levels), each giving precincts of 2^x by
    /// 2^y.
    ///
    /// Empty where COD gives no sizes (Scod bit 0, T.800 Table A.13), and
    /// every precinct takes the implicit exponents (15, 15), as an empty
    /// list given to
    /// [`EncodeParamsBuilder::precincts`](crate::encode::EncodeParamsBuilder::precincts)
    /// asks; sizes of (15, 15) that COD gives are listed.
    #[must_use]
    pub fn precincts(&self) -> &[(u8, u8)] {
        &self.precincts.exponents[..usize::from(self.precincts.count)]
    }

    /// Whether the main header's coding style has HT code-blocks, every one
    /// or some: bit 6 of [`code_block_style`](Self::code_block_style).
    ///
    /// The codestream is then an HTJ2K one. A tile-component may differ, as
    /// that field's documentation says.
    #[must_use]
    pub fn ht(&self) -> bool {
        self.code_block_style & 0x40 != 0
    }
}

/// A coding style's precinct sizes, as [`Info::precincts`] lists them.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Precincts {
    /// PPx and PPy for each resolution, lowest first; zero past `count`.
    exponents: [(u8, u8); 33],
    /// The resolutions COD gives a size: its levels and one, or none.
    count: u8,
}

impl Precincts {
    /// The sizes the coding style default `cod` gives, for a probe and a
    /// parse alike.
    pub(super) fn of(cod: &Cod) -> Self {
        let mut exponents = [(0, 0); 33];
        let count = if cod.explicit_precincts {
            cod.style.levels + 1
        } else {
            0
        };
        for (r, e) in exponents.iter_mut().enumerate().take(count.into()) {
            *e = cod.style.precinct(r);
        }
        Self { exponents, count }
    }
}

/// The sizes listed, as [`Info::precincts`] gives them.
impl std::fmt::Debug for Precincts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(&self.exponents[..usize::from(self.count)])
            .finish()
    }
}

/// Reads a codestream's or JP2 file's main header, without allocating or
/// decoding.
///
/// The header gives the image's size and components and the coding style
/// of the image as a whole: levels, layers, progression, code-blocks,
/// precincts and packet markers.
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
/// [`Codestream::parse`](crate::Codestream::parse) with the same limits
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
        code_block_style: cod.style.block_style,
        precincts: Precincts::of(&cod),
        sop: cod.sop,
        eph: cod.eph,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{BlockStyle, Layer, Markers};
    use crate::{Codestream, EncodeParams, Encoder, ImageRef, Mode};

    /// A 40x24 image of three 8-bit components whose samples vary, so
    /// that every code-block holds data, encoded with `params`.
    fn encode(params: EncodeParams) -> Vec<u8> {
        let pixels: Vec<u8> = (0..40 * 24 * 3).map(|i| (i * 7 % 251) as u8).collect();
        Encoder::new(params)
            .encode(&ImageRef::new(&pixels, 40, 24, 40 * 3, 3))
            .unwrap()
    }

    /// The summary a probe of `data` gives, held to the one its parse in
    /// `mode` gives.
    fn summary(data: &[u8], mode: Mode) -> Info {
        let probed = probe(data).unwrap();
        assert_eq!(probed, Codestream::parse(data, mode).unwrap().info());
        probed
    }

    /// Where the COD marker segment of the raw codestream `data` begins,
    /// found by the main header's segment lengths.
    fn cod_at(data: &[u8]) -> usize {
        let mut pos = 2;
        while data[pos..pos + 2] != [0xFF, 0x52] {
            pos += 2 + usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        }
        pos
    }

    /// One encode's coding style, and the precincts a summary lists of it.
    #[derive(Clone, Copy)]
    struct Case {
        progression: Progression,
        levels: u8,
        layers: &'static [Layer],
        reversible: bool,
        code_blocks: (u32, u32),
        style: BlockStyle,
        precincts: &'static [(u8, u8)],
        listed: &'static [(u8, u8)],
        markers: Markers,
    }

    /// A probe and a parse give the coding style each encode was asked
    /// for, over every progression order, Part 1's code-block style flags
    /// and HT code-blocks, precinct sizes given and implicit, and SOP and
    /// EPH markers alone and together: the code-block style byte, the
    /// precincts lowest resolution first, the last given repeated up to
    /// the levels as the encoder repeats it, and the packet markers.
    #[test]
    fn the_coding_style_is_what_was_encoded() {
        use Progression::{Cprl, Lrcp, Pcrl, Rlcp, Rpcl};
        let plain = Case {
            progression: Lrcp,
            levels: 5,
            layers: &[Layer::All],
            reversible: false,
            code_blocks: (64, 64),
            style: BlockStyle::NONE,
            precincts: &[],
            listed: &[],
            markers: Markers::NONE,
        };
        let cases = [
            Case {
                progression: Rpcl,
                levels: 2,
                layers: &[Layer::Psnr(30.0), Layer::All],
                reversible: true,
                code_blocks: (32, 16),
                style: BlockStyle::BYPASS | BlockStyle::SEGMENTATION,
                precincts: &[(4, 4), (5, 5)],
                listed: &[(4, 4), (5, 5), (5, 5)],
                markers: Markers::SOP | Markers::EPH,
            },
            Case {
                progression: Pcrl,
                levels: 3,
                code_blocks: (16, 64),
                style: BlockStyle::RESET
                    | BlockStyle::TERMINATE_ALL
                    | BlockStyle::VERTICALLY_CAUSAL
                    | BlockStyle::PREDICTABLE,
                precincts: &[(15, 15)],
                listed: &[(15, 15); 4],
                markers: Markers::SOP,
                ..plain
            },
            Case {
                progression: Cprl,
                levels: 1,
                style: BlockStyle::HT,
                precincts: &[(0, 3), (4, 4)],
                listed: &[(0, 3), (4, 4)],
                markers: Markers::EPH,
                ..plain
            },
            Case {
                progression: Rlcp,
                levels: 4,
                layers: &[Layer::Psnr(35.0), Layer::Psnr(45.0), Layer::All],
                reversible: true,
                code_blocks: (8, 8),
                style: BlockStyle::HT | BlockStyle::VERTICALLY_CAUSAL,
                ..plain
            },
            Case {
                levels: 0,
                reversible: true,
                code_blocks: (4, 1024),
                precincts: &[(7, 2)],
                listed: &[(7, 2)],
                markers: Markers::SOP | Markers::EPH,
                ..plain
            },
            plain,
        ];
        for c in cases {
            let params = EncodeParams::builder()
                .progression(c.progression)
                .levels(c.levels)
                .layers(c.layers)
                .reversible(c.reversible)
                .code_blocks(c.code_blocks.0, c.code_blocks.1)
                .block_style(c.style)
                .precincts(c.precincts)
                .markers(c.markers)
                .build()
                .unwrap();
            let info = summary(&encode(params), Mode::Strict);
            let case = format!(
                "{} {} levels {:#04X}",
                c.progression,
                c.levels,
                c.style.bits()
            );
            assert_eq!(info.progression, c.progression, "{case}");
            assert_eq!(info.levels, c.levels, "{case}");
            assert_eq!(usize::from(info.layers), c.layers.len(), "{case}");
            assert_eq!(info.reversible, c.reversible, "{case}");
            assert!(info.colour_transform, "{case}");
            let size = (info.code_block_width, info.code_block_height);
            assert_eq!(size, c.code_blocks, "{case}");
            assert_eq!(info.code_block_style, c.style.bits(), "{case}");
            assert_eq!(info.ht(), c.style.contains(BlockStyle::HT), "{case}");
            assert_eq!(info.precincts(), c.listed, "{case}");
            assert_eq!(info.sop, c.markers.contains(Markers::SOP), "{case}");
            assert_eq!(info.eph, c.markers.contains(Markers::EPH), "{case}");
            let debug = format!("{info:?}");
            let listed = format!("precincts: {:?}", c.listed);
            assert!(debug.contains(&listed), "{listed} in {debug}");
        }
    }

    /// Of an HT codestream's code-block style byte, a probe and a parse
    /// keep what T.814 Tables A.3 and A.4 give and read the bits they
    /// reserve as clear: of bit 6 alone, all but the vertically causal
    /// flag; of bits 6 and 7, code-blocks of either kind, bypass and
    /// termination on each pass.
    #[test]
    fn the_code_block_style_keeps_what_the_ht_tables_give() {
        let params = EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .build()
            .unwrap();
        let whole = encode(params);
        let style = cod_at(&whole) + 12;
        assert_eq!(whole[style], 0x40);
        for (byte, want) in [
            (0x48, 0x48),
            (0x77, 0x40),
            (0xC0, 0xC0),
            (0xC5, 0xC0),
            (0xFF, 0xFA),
        ] {
            let mut data = whole.clone();
            data[style] = byte;
            let info = summary(&data, Mode::Lenient);
            assert_eq!(info.code_block_style, want, "{byte:#04X}");
            assert!(info.ht(), "{byte:#04X}");
        }
    }
}
