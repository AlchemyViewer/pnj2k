//! The marker segments that carry coding parameters (T.800 A.5 and A.6),
//! parsed from their bodies: the bytes after the length field.

use super::reader::Reader;
use crate::{Error, Limits, limits};

/// The order packets follow through a tile (T.800 Table A.16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Progression {
    /// Layer, resolution, component, position.
    #[default]
    Lrcp,
    /// Resolution, layer, component, position.
    Rlcp,
    /// Resolution, position, component, layer.
    Rpcl,
    /// Position, component, resolution, layer.
    Pcrl,
    /// Component, position, resolution, layer.
    Cprl,
}

impl Progression {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Lrcp,
            1 => Self::Rlcp,
            2 => Self::Rpcl,
            3 => Self::Pcrl,
            4 => Self::Cprl,
            _ => return None,
        })
    }
}

/// The order's initials, as T.800 names it: `LRCP`, `RLCP`, `RPCL`, `PCRL`
/// or `CPRL`.
impl std::fmt::Display for Progression {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Lrcp => "LRCP",
            Self::Rlcp => "RLCP",
            Self::Rpcl => "RPCL",
            Self::Pcrl => "PCRL",
            Self::Cprl => "CPRL",
        })
    }
}

/// One component as the SIZ marker segment describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Component {
    /// Bits per sample, 1 to 38.
    pub precision: u8,
    /// Whether samples are signed.
    pub signed: bool,
    /// Horizontal subsampling: one sample every `dx` reference grid points.
    pub dx: u8,
    /// Vertical subsampling.
    pub dy: u8,
}

/// The SIZ marker segment: the image, its tiles and its components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Siz {
    pub(crate) rsiz: u16,
    pub(crate) x1: u32,
    pub(crate) y1: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) tw: u32,
    pub(crate) th: u32,
    pub(crate) tx0: u32,
    pub(crate) ty0: u32,
    pub(crate) tiles_x: u32,
    pub(crate) tiles_y: u32,
    pub(crate) components: Vec<Component>,
}

impl Siz {
    pub(crate) fn tiles(&self) -> u32 {
        self.tiles_x * self.tiles_y
    }

    /// Tile `index`'s area on the reference grid (T.800 B.3).
    pub(crate) fn tile_rect(&self, index: u32) -> Rect {
        let p = index % self.tiles_x;
        let q = index / self.tiles_x;
        let x0 = u64::from(self.tx0) + u64::from(p) * u64::from(self.tw);
        let y0 = u64::from(self.ty0) + u64::from(q) * u64::from(self.th);
        let clamp = |v: u64, lo: u32, hi: u32| v.clamp(u64::from(lo), u64::from(hi)) as u32;
        Rect {
            x0: clamp(x0, self.x0, self.x1),
            y0: clamp(y0, self.y0, self.y1),
            x1: clamp(x0 + u64::from(self.tw), self.x0, self.x1),
            y1: clamp(y0 + u64::from(self.th), self.y0, self.y1),
        }
    }
}

/// A rectangle on some grid, `x0..x1` by `y0..y1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) x1: u32,
    pub(crate) y1: u32,
}

impl Rect {
    pub(crate) fn width(&self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    pub(crate) fn height(&self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub(crate) fn area(&self) -> u64 {
        u64::from(self.width()) * u64::from(self.height())
    }

    /// The part `other` shares, empty where they meet nowhere.
    pub(crate) fn intersect(&self, other: Rect) -> Rect {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        Rect {
            x0,
            y0,
            x1: self.x1.min(other.x1).max(x0),
            y1: self.y1.min(other.y1).max(y0),
        }
    }
}

/// SIZ's fields, checked as [`parse_siz`] checks them, its components left
/// in the body: what a probe reads without allocating.
pub(crate) struct SizFields<'a> {
    pub(crate) rsiz: u16,
    pub(crate) x1: u32,
    pub(crate) y1: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) tw: u32,
    pub(crate) th: u32,
    pub(crate) tx0: u32,
    pub(crate) ty0: u32,
    pub(crate) tiles_x: u32,
    pub(crate) tiles_y: u32,
    /// Ssiz, XRsiz and YRsiz per component.
    components: &'a [[u8; 3]],
    /// Whether the body holds bytes past the last component's fields.
    pub(crate) extra: bool,
}

impl SizFields<'_> {
    pub(crate) fn components(&self) -> impl Iterator<Item = Component> + '_ {
        self.components.iter().map(|&[s, dx, dy]| Component {
            precision: (s & 0x7F) + 1,
            signed: s & 0x80 != 0,
            dx,
            dy,
        })
    }
}

/// The Part 2 capabilities Rsiz flags in bits 0 to 11 where its bit 15 is
/// set (T.801 Table A.2), from bit 0 up.
const PART2_CAPABILITIES: [&str; 12] = [
    "variable DC offsets (Part 2)",
    "variable scalar quantisation (Part 2)",
    "trellis coded quantisation (Part 2)",
    "visual masking (Part 2)",
    "single sample overlap transforms (Part 2)",
    "arbitrary decomposition styles (Part 2)",
    "arbitrary transformation kernels (Part 2)",
    "whole sample symmetric transformation kernels (Part 2)",
    "multiple component transformations (Part 2)",
    "non-linear point transformations (Part 2)",
    "arbitrary shaped regions of interest (Part 2)",
    "precinct-dependent quantisation (Part 2)",
];

/// Checks SIZ's fields against T.800 and `lim`, without allocating. A
/// codestream whose Rsiz flags a Part 2 capability is refused: each changes
/// what the marker segments mean, or how samples are reconstructed.
pub(crate) fn check_siz<'a>(
    body: &'a [u8],
    offset: usize,
    lim: &Limits,
) -> Result<SizFields<'a>, Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let rsiz = r.u16().ok_or(invalid("SIZ length"))?;
    let mut next = || r.u32().ok_or(invalid("SIZ length"));
    let (x1, y1, x0, y0) = (next()?, next()?, next()?, next()?);
    let (tw, th, tx0, ty0) = (next()?, next()?, next()?, next()?);
    let count = r.u16().ok_or(invalid("SIZ length"))?;
    if rsiz & 0x8000 != 0
        && let Some(bit) = (0..12).find(|b| rsiz & 1 << b != 0)
    {
        return Err(Error::Unsupported(PART2_CAPABILITIES[bit]));
    }
    if x1 <= x0 || y1 <= y0 {
        return Err(invalid("SIZ image size"));
    }
    // The tile grid starts at or before the image area, and tile 0 holds
    // at least one of its points (T.800 Equations B-3 and B-4).
    if tw == 0 || th == 0 || tx0 > x0 || ty0 > y0 {
        return Err(invalid("SIZ tile grid"));
    }
    if u64::from(tx0) + u64::from(tw) <= u64::from(x0)
        || u64::from(ty0) + u64::from(th) <= u64::from(y0)
    {
        return Err(invalid("SIZ tile grid"));
    }
    // Csiz is 1 to 16 384 (T.800 Table A.9).
    if count == 0 || count > 16384 {
        return Err(invalid("SIZ component count"));
    }
    let (width, height) = (x1 - x0, y1 - y0);
    limits::check("image width", width.into(), lim.max_width.into())?;
    limits::check("image height", height.into(), lim.max_height.into())?;
    limits::check(
        "image area",
        u64::from(width) * u64::from(height),
        lim.max_area,
    )?;
    limits::check("component count", count.into(), lim.max_components.into())?;
    let tiles_x = (u64::from(x1 - tx0)).div_ceil(u64::from(tw));
    let tiles_y = (u64::from(y1 - ty0)).div_ceil(u64::from(th));
    let tiles = tiles_x * tiles_y;
    // Isot numbers tiles 0 to 65 534 (T.800 Table A.5).
    if tiles > 65535 {
        return Err(invalid("SIZ tile count"));
    }
    limits::check("tile count", tiles, lim.max_tiles.into())?;
    let extra = r.remaining() > 3 * usize::from(count);
    let (components, _) = r
        .bytes(3 * usize::from(count))
        .ok_or(invalid("SIZ length"))?
        .as_chunks::<3>();
    for &[s, dx, dy] in components {
        // Ssiz gives 1 to 38 bits (T.800 Table A.11).
        if (s & 0x7F) + 1 > 38 {
            return Err(invalid("SIZ component precision"));
        }
        if dx == 0 || dy == 0 {
            return Err(invalid("SIZ component subsampling"));
        }
    }
    Ok(SizFields {
        rsiz,
        x1,
        y1,
        x0,
        y0,
        tw,
        th,
        tx0,
        ty0,
        tiles_x: tiles_x as u32,
        tiles_y: tiles_y as u32,
        components,
        extra,
    })
}

/// Parses SIZ, and says whether its body holds bytes past its last
/// component's fields.
///
/// The components are put in `components`, emptied, whose storage a parse
/// may have kept from an earlier one.
pub(crate) fn parse_siz(
    body: &[u8],
    offset: usize,
    lim: &Limits,
    mut components: Vec<Component>,
) -> Result<(Siz, bool), Error> {
    let f = check_siz(body, offset, lim)?;
    if components.capacity() == 0 {
        components = f.components().collect();
    } else {
        components.clear();
        components.extend(f.components());
    }
    let siz = Siz {
        rsiz: f.rsiz,
        x1: f.x1,
        y1: f.y1,
        x0: f.x0,
        y0: f.y0,
        tw: f.tw,
        th: f.th,
        tx0: f.tx0,
        ty0: f.ty0,
        tiles_x: f.tiles_x,
        tiles_y: f.tiles_y,
        components,
    };
    Ok((siz, f.extra))
}

/// The per-component half of COD and COC (SPcod, SPcoc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodingStyle {
    pub(crate) levels: u8,
    /// Code-block width exponent.
    pub(crate) xcb: u8,
    /// Code-block height exponent.
    pub(crate) ycb: u8,
    pub(crate) block_style: u8,
    pub(crate) reversible: bool,
    /// Precinct exponents per resolution: PPx in the low nibble, PPy in the
    /// high; 0xFF where none is signalled.
    pub(crate) precincts: [u8; 33],
}

/// Code-block style flags (T.800 Table A.19, T.814 Tables A.3 and A.4).
pub(crate) mod block_style {
    pub(crate) const BYPASS: u8 = 0x01;
    pub(crate) const RESET: u8 = 0x02;
    pub(crate) const TERMALL: u8 = 0x04;
    pub(crate) const VCAUSAL: u8 = 0x08;
    pub(crate) const ERTERM: u8 = 0x10;
    pub(crate) const SEGMARK: u8 = 0x20;
    /// Every code-block of the tile-component is an HT code-block (T.814
    /// A.4), of which only [`VCAUSAL`] changes anything.
    pub(crate) const HT: u8 = 0x40;
    /// With [`HT`], the tile-component's code-blocks are of either kind
    /// (T.814 Table A.4).
    pub(crate) const MIXED: u8 = 0x80;
}

/// The CAP marker segment (T.800 A.5.2): which parts' capabilities the
/// codestream uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cap {
    /// Part 15's capabilities, Ccap15 (T.814 Table A.2), where Pcap15 is
    /// set.
    pub(crate) ccap15: Option<u16>,
}

/// The bit of SIZ's Rsiz that says the codestream is an HTJ2K one (T.814
/// A.2).
pub(crate) const RSIZ_HT: u16 = 1 << 14;

/// Rsiz's profile, its low twelve bits, where a PRF marker segment gives
/// the profile's number instead (T.800 A.5.3).
pub(crate) const RSIZ_PRF: u16 = 0x0FFF;

/// Pcap15: the fifteenth bit of Pcap from its most significant (T.800
/// Table A.11ter).
const PCAP15: u32 = 1 << (32 - 15);

/// Parses CAP, and says whether its body's length is not what its Pcap
/// asks for: a Ccap for each part it flags.
///
/// # Errors
///
/// [`Error::Unsupported`] where Pcap flags a part other than Part 15, whose
/// capabilities may change what the codestream decodes to.
pub(crate) fn parse_cap(body: &[u8], offset: usize) -> Result<(Cap, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let pcap = r.u32().ok_or(invalid("CAP length"))?;
    if pcap & !PCAP15 != 0 {
        return Err(Error::Unsupported(
            "capabilities of parts other than Part 15 (CAP)",
        ));
    }
    let ccap15 = if pcap & PCAP15 != 0 {
        Some(r.u16().ok_or(invalid("CAP length"))?)
    } else {
        None
    };
    Ok((Cap { ccap15 }, r.remaining() > 0))
}

/// Whether Rsiz is a value T.800 Table A.10 reserves "for future use":
/// bits 12 or 13 set, or a profile in its low twelve bits that the table
/// does not list (Profiles 0 and 1, the cinema, long-term storage,
/// broadcast and IMF profiles, and 4095, a profile PRF gives). Bit 14, a
/// CAP marker segment, leaves the profile to the low bits; a codestream
/// whose bit 15 is set is T.801's, whose Rsiz Part 1 does not read.
pub(crate) const fn rsiz_reserved(rsiz: u16) -> bool {
    if rsiz & 0x8000 != 0 {
        return false;
    }
    rsiz & 0x3000 != 0
        || !matches!(
            rsiz & 0x0FFF,
            0..=7 | 0x100..=0x10F | 0x200..=0x20F | 0x306 | 0x307 | 0x400..=0x9FF | 0xFFF
        )
}

/// Whether Part 15's capabilities `ccap15` set a bit T.814 Table A.2
/// reserves, which A.1 has a codestream hold at zero: bits 6 to 10 ("r"),
/// or bits 15 and 14 as 01, "reserved for future use". Neither changes
/// what pnj2k reads of the rest.
pub(crate) const fn ccap15_reserved(ccap15: u16) -> bool {
    ccap15 & 0x07C0 != 0 || ccap15 >> 14 == 0b01
}

/// The magnitude bound B that each value of Ccap15's low five bits gives
/// (T.814 A.3.7, Table 4): every HT cleanup magnitude lies below a bound
/// that B sets (8.7.3).
pub(crate) const MAGNITUDE_BOUNDS: [u8; 32] = {
    let mut b = [0; 32];
    let mut p = 0;
    while p < 32 {
        b[p] = match p {
            0..=19 => p as u8 + 8,
            20..=30 => 4 * (p as u8 - 19) + 27,
            _ => 74,
        };
        p += 1;
    }
    b
};

/// The magnitude bound B that Part 15's capabilities `ccap15` declare
/// (T.814 A.3.7).
pub(crate) const fn magnitude_bound(ccap15: u16) -> u8 {
    MAGNITUDE_BOUNDS[(ccap15 & 31) as usize]
}

/// Writes a CAP marker segment's body for Part 15's capabilities `ccap15`.
pub(crate) fn cap_body(ccap15: u16) -> [u8; 6] {
    let mut body = [0; 6];
    body[..4].copy_from_slice(&PCAP15.to_be_bytes());
    body[4..].copy_from_slice(&ccap15.to_be_bytes());
    body
}

/// Parses CPF (T.814 A.6): the profile of the Part 1 codestream an HTJ2K
/// one corresponds to, CPFnum, which is one less than the number its
/// 16-bit words hold from the least significant; the most a `u32` holds
/// where it is more. `None` for a body that is no such number: an odd
/// length, no word, or a last word of zero.
pub(crate) fn parse_cpf(body: &[u8]) -> Option<u32> {
    let (words, rest) = body.as_chunks::<2>();
    if !rest.is_empty() || matches!(words.last(), None | Some([0, 0])) {
        return None;
    }
    let mut sum = 0u64;
    for (i, &w) in words.iter().enumerate() {
        let w = u64::from(u16::from_be_bytes(w));
        sum = match i {
            0..=2 => sum | w << (16 * i),
            _ if w == 0 => sum,
            _ => u64::MAX,
        };
    }
    Some(u32::try_from(sum - 1).unwrap_or(u32::MAX))
}

/// Parses PRF (T.800 A.5.3): the profile number of a codestream whose
/// Rsiz has no room for it, PRFnum, which is 4095 more than the number its
/// 16-bit words hold from the least significant; the most a `u32` holds
/// where it is more. `None` for a body that is no such number: an odd
/// length, no word, or a last word of zero.
pub(crate) fn parse_prf(body: &[u8]) -> Option<u32> {
    // CPF's words hold one more than its number, and are otherwise these.
    let held = u64::from(parse_cpf(body)?) + 1;
    Some(u32::try_from(held + u64::from(RSIZ_PRF)).unwrap_or(u32::MAX))
}

/// Writes a CPF marker segment's body for corresponding profile `num`.
pub(crate) fn cpf_body(num: u16) -> Vec<u8> {
    let sum = u32::from(num) + 1;
    let mut body = (sum as u16).to_be_bytes().to_vec();
    if sum > 0xFFFF {
        body.extend_from_slice(&((sum >> 16) as u16).to_be_bytes());
    }
    body
}

impl CodingStyle {
    /// Precinct width and height exponents at resolution `r`.
    pub(crate) fn precinct(&self, r: usize) -> (u8, u8) {
        let p = self.precincts[r.min(32)];
        (p & 15, p >> 4)
    }

    /// Code-block width and height exponents at resolution `r`: the coding
    /// style's, each at most its precinct's, which above resolution 0 is
    /// one less in each subband than in the resolution (T.800 B.7).
    pub(crate) fn block_size(&self, r: u8) -> (u8, u8) {
        let (ppx, ppy) = self.precinct(r.into());
        let (pbx, pby) = if r == 0 {
            (ppx, ppy)
        } else {
            (ppx - 1, ppy - 1)
        };
        (self.xcb.min(pbx), self.ycb.min(pby))
    }
}

/// The COD marker segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cod {
    /// Whether COD gives each resolution's precinct size (Scod bit 0, T.800
    /// Table A.13), where every precinct is otherwise 2^15 by 2^15. The
    /// style's precincts hold the same bytes for sizes of (15, 15) given
    /// and for none, which only `Info` tells apart.
    pub(crate) explicit_precincts: bool,
    pub(crate) sop: bool,
    pub(crate) eph: bool,
    pub(crate) progression: Progression,
    pub(crate) layers: u16,
    pub(crate) mct: bool,
    pub(crate) style: CodingStyle,
}

/// Parses the shared SPcod and SPcoc fields of COD and COC, and says
/// whether they set a bit T.800 A.1.3 marks "x" or T.814 A.1 marks "r".
/// See T.800 A.6.1 and A.6.2, and T.814 A.4.
fn parse_spcod(
    r: &mut Reader<'_>,
    precincts: bool,
    offset: usize,
) -> Result<(CodingStyle, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let short = || invalid("coding style length");
    let levels = r.u8().ok_or_else(short)?;
    let xcb = r.u8().ok_or_else(short)?;
    let ycb = r.u8().ok_or_else(short)?;
    let block_style = r.u8().ok_or_else(short)?;
    let transform = r.u8().ok_or_else(short)?;
    if levels > 32 {
        return Err(invalid("decomposition level count"));
    }
    // The four high bits of each exponent's byte are assigned to no field
    // (Table A.18's "xxxx"), which a codestream holds at zero and a decoder
    // ignores (A.1.3).
    let x_bits = (xcb | ycb) & 0xF0 != 0;
    let (xcb, ycb) = (xcb & 0x0F, ycb & 0x0F);
    // Each stored exponent is two less than the actual log2 dimension.
    // The sum limit therefore caps code-block area at 2^12 samples.
    if xcb > 8 || ycb > 8 || xcb + ycb > 8 {
        return Err(invalid("code-block size"));
    }
    // Bit 6 gives HT code-blocks, whose other bits but the vertically
    // causal one are reserved (T.814 Table A.3). With bit 7 a code-block
    // is of either kind, and T.800's use neither selective arithmetic
    // coding bypass nor termination on each pass, whose bits are reserved
    // (Table A.4). A reserved bit, which T.814 A.1 has a codestream hold
    // at zero, is read as clear and noted with the "x" bits.
    let (block_style, r_bits) = match block_style & (block_style::HT | block_style::MIXED) {
        0 => (block_style, 0),
        block_style::HT => {
            let kept = block_style & (block_style::HT | block_style::VCAUSAL);
            (kept, block_style & !kept)
        }
        block_style::MIXED => {
            return Err(Error::Unsupported("code-block style bit 7 (Part 15)"));
        }
        _ => {
            let reserved = block_style::BYPASS | block_style::TERMALL;
            (block_style & !reserved, block_style & reserved)
        }
    };
    let x_bits = x_bits || r_bits != 0;
    let reversible = match transform {
        0 => false,
        1 => true,
        _ => {
            return Err(Error::Unsupported(
                "wavelet kernels other than 9/7 and 5/3 (Part 2)",
            ));
        }
    };
    let mut sizes = [0xFF; 33];
    if precincts {
        for (res, size) in sizes.iter_mut().enumerate().take(usize::from(levels) + 1) {
            let p = r.u8().ok_or_else(short)?;
            #[expect(
                clippy::verbose_bit_mask,
                reason = "the two nibbles are PPx and PPy, and are tested alike"
            )]
            if res > 0 && (p & 15 == 0 || p >> 4 == 0) {
                return Err(invalid("precinct size"));
            }
            *size = p;
        }
    }
    let style = CodingStyle {
        levels,
        xcb: xcb + 2,
        ycb: ycb + 2,
        block_style,
        reversible,
        precincts: sizes,
    };
    Ok((style, x_bits))
}

/// Parses COD, and says whether its body holds bytes past its last field
/// and whether it sets a bit T.800 A.1.3 marks "x", which is ignored.
pub(crate) fn parse_cod(body: &[u8], offset: usize) -> Result<(Cod, bool, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let scod = r.u8().ok_or(invalid("COD length"))?;
    let order = r.u8().ok_or(invalid("COD length"))?;
    let layers = r.u16().ok_or(invalid("COD length"))?;
    let mct = r.u8().ok_or(invalid("COD length"))?;
    if scod & !0x07 != 0 {
        return Err(Error::Unsupported("coding style options outside Part 1"));
    }
    let progression = Progression::from_u8(order).ok_or(invalid("progression order"))?;
    if layers == 0 {
        return Err(invalid("layer count"));
    }
    let mct = match mct {
        0 => false,
        1 => true,
        2 => {
            return Err(Error::Unsupported(
                "array-based component transforms (Part 2)",
            ));
        }
        _ => return Err(invalid("component transform")),
    };
    let (style, x_bits) = parse_spcod(&mut r, scod & 1 != 0, offset)?;
    let cod = Cod {
        explicit_precincts: scod & 1 != 0,
        sop: scod & 2 != 0,
        eph: scod & 4 != 0,
        progression,
        layers,
        mct,
        style,
    };
    Ok((cod, r.remaining() > 0, x_bits))
}

/// Parses COC: its component and coding style, whether its body holds
/// bytes past its last field, and whether it sets a bit T.800 A.1.3 marks
/// "x", which is ignored.
pub(crate) fn parse_coc(
    body: &[u8],
    offset: usize,
    components: usize,
) -> Result<(u16, CodingStyle, bool, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let c = r.component(components).ok_or(invalid("COC length"))?;
    if usize::from(c) >= components {
        return Err(invalid("COC component index"));
    }
    let scoc = r.u8().ok_or(invalid("COC length"))?;
    if scoc & !1 != 0 {
        return Err(Error::Unsupported("coding style options outside Part 1"));
    }
    let (style, x_bits) = parse_spcod(&mut r, scoc & 1 != 0, offset)?;
    Ok((c, style, r.remaining() > 0, x_bits))
}

/// Quantisation as QCD or QCC gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Quant {
    /// 0 none, 1 scalar derived, 2 scalar expounded.
    pub(crate) style: u8,
    pub(crate) guard_bits: u8,
    /// Exponent and mantissa per subband, in the subband order of T.800
    /// F.3.1, their bits as Tables A.29 and A.30 lay them out.
    pub(crate) steps: Vec<(u8, u16)>,
}

impl Quant {
    /// The exponent and mantissa of subband `band`, counted in the order of
    /// T.800 F.3.1 (0 the lowest LL), where the tile-component has `levels`
    /// decomposition levels and the subband lies at level `level`.
    pub(crate) fn step(&self, band: usize, level: u8, levels: u8) -> Option<(i32, u16)> {
        if self.style == 1 {
            let (e, m) = self.steps[0];
            let e = i32::from(e) - i32::from(levels) + i32::from(level);
            Some((e, m))
        } else {
            self.steps.get(band).map(|&(e, m)| (i32::from(e), m))
        }
    }

    /// The bit-planes Mb that a subband of exponent `eps` codes, less any
    /// region-of-interest shift: its guard bits and its exponent less one
    /// (T.800 E.1.1.1, Equation E-2).
    pub(crate) fn mb(&self, eps: i32) -> i32 {
        i32::from(self.guard_bits) + eps - 1
    }
}

/// The most subbands a tile-component has, and so the most steps a QCD or
/// QCC holds: the LL band and three for each of Part 1's 32 decomposition
/// levels.
const MAX_SUBBANDS: usize = 3 * 32 + 1;

/// Parses Sqcd and SPqcd, and says whether bytes follow them and whether
/// they set a bit T.800 A.1.3 marks "x".
fn parse_sqcd(r: &mut Reader<'_>, offset: usize) -> Result<(Quant, bool, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let s = r.u8().ok_or(invalid("quantisation length"))?;
    let style = s & 0x1F;
    let guard_bits = s >> 5;
    let mut steps = Vec::new();
    let mut x_bits = false;
    match style {
        0 => {
            let bytes = r.bytes(r.remaining().min(MAX_SUBBANDS)).unwrap_or_default();
            steps.reserve_exact(bytes.len());
            // An exponent takes a byte's five high bits; the three low are
            // assigned to no field (Table A.29's "xxx"), which a codestream
            // holds at zero and a decoder ignores (A.1.3).
            for &b in bytes {
                x_bits |= b & 0x07 != 0;
                steps.push((b >> 3, 0));
            }
        }
        1 | 2 => {
            let count = if style == 1 {
                1
            } else {
                (r.remaining() / 2).min(MAX_SUBBANDS)
            };
            steps.reserve_exact(count);
            for _ in 0..count {
                let v = r.u16().ok_or(invalid("quantisation length"))?;
                steps.push(((v >> 11) as u8, v & 0x7FF));
            }
        }
        _ => return Err(Error::Unsupported("quantisation styles outside Part 1")),
    }
    if steps.is_empty() {
        return Err(invalid("quantisation length"));
    }
    let quant = Quant {
        style,
        guard_bits,
        steps,
    };
    Ok((quant, r.remaining() > 0, x_bits))
}

/// Parses QCD, and says whether its body holds bytes past its last field
/// and whether it sets a bit T.800 A.1.3 marks "x", which is ignored.
pub(crate) fn parse_qcd(body: &[u8], offset: usize) -> Result<(Quant, bool, bool), Error> {
    parse_sqcd(&mut Reader::new(body), offset)
}

/// Parses QCC: its component and quantisation, whether its body holds
/// bytes past its last field, and whether it sets a bit T.800 A.1.3 marks
/// "x", which is ignored.
pub(crate) fn parse_qcc(
    body: &[u8],
    offset: usize,
    components: usize,
) -> Result<(u16, Quant, bool, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let c = r.component(components).ok_or(invalid("QCC length"))?;
    if usize::from(c) >= components {
        return Err(invalid("QCC component index"));
    }
    let (quant, extra, x_bits) = parse_sqcd(&mut r, offset)?;
    Ok((c, quant, extra, x_bits))
}

/// The RGN marker segment: a component and its region-of-interest shift,
/// and whether its body holds bytes past its last field.
pub(crate) fn parse_rgn(
    body: &[u8],
    offset: usize,
    components: usize,
) -> Result<(u16, u8, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let mut r = Reader::new(body);
    let c = r.component(components).ok_or(invalid("RGN length"))?;
    if usize::from(c) >= components {
        return Err(invalid("RGN component index"));
    }
    let style = r.u8().ok_or(invalid("RGN length"))?;
    if style != 0 {
        return Err(Error::Unsupported(
            "region-of-interest styles other than maxshift (Part 2)",
        ));
    }
    let shift = r.u8().ok_or(invalid("RGN length"))?;
    Ok((c, shift, r.remaining() > 0))
}

/// One progression of a POC marker segment (T.800 A.6.6): the packets of
/// the layers, resolution levels and components it bounds, in its order.
/// Every end is exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Poc {
    /// The first resolution level (RSpoc).
    pub(crate) res_start: u8,
    /// The first component (CSpoc).
    pub(crate) comp_start: u16,
    /// The layer it ends before (LYEpoc), counting from 0.
    pub(crate) layer_end: u16,
    /// The resolution level it ends before (REpoc).
    pub(crate) res_end: u8,
    /// The component it ends before (CEpoc); a CEpoc of 0 means 256, of
    /// either width (Table A.32).
    pub(crate) comp_end: u16,
    /// The order it follows (Ppoc).
    pub(crate) progression: Progression,
    /// The index (TPsot) of the tile-part whose header holds it: 0 for the
    /// main header's, and for a tile's first tile-part's. Its packets come
    /// in that tile-part or after (T.800 A.6.6, B.12.3).
    pub(crate) part: u8,
}

/// Parses POC's progressions, and says whether its body holds bytes past
/// the last, and whether any progression has bounds Table A.32 does not
/// allow.
pub(crate) fn parse_poc(
    body: &[u8],
    offset: usize,
    components: usize,
) -> Result<(Vec<Poc>, bool, bool), Error> {
    let invalid = |what| Error::Invalid { what, offset };
    let wide = components >= 257;
    let size = if wide { 9 } else { 7 };
    if body.len() < size {
        return Err(invalid("POC length"));
    }
    let mut r = Reader::new(body);
    let mut pocs = Vec::with_capacity(body.len() / size);
    let mut out_of_range = false;
    while r.remaining() >= size {
        let res_start = r.u8().unwrap_or(0);
        let comp_start = r.component(components).unwrap_or(0);
        let layer_end = r.u16().unwrap_or(0);
        let res_end = r.u8().unwrap_or(0);
        let mut comp_end = r.component(components).unwrap_or(0);
        // Table A.32 allows a CEpoc of 0 at either width, and reads it as
        // 256.
        if comp_end == 0 {
            comp_end = 256;
        }
        let order = r.u8().unwrap_or(0);
        let progression = Progression::from_u8(order).ok_or(invalid("POC progression order"))?;
        let comps_ok = comp_start < comp_end && comp_end <= 16_384;
        out_of_range |=
            res_start > 32 || res_end <= res_start || res_end > 33 || layer_end == 0 || !comps_ok;
        pocs.push(Poc {
            res_start,
            comp_start,
            layer_end,
            res_end,
            comp_end,
            progression,
            part: 0,
        });
    }
    Ok((pocs, r.remaining() > 0, out_of_range))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn siz_body(width: u32, height: u32, components: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut b = vec![0, 0];
        for v in [width, height, 0, 0, width, height, 0, 0] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&(components.len() as u16).to_be_bytes());
        for &(s, dx, dy) in components {
            b.extend_from_slice(&[s, dx, dy]);
        }
        b
    }

    #[test]
    fn siz_reads_the_image_and_its_components() {
        let body = siz_body(640, 480, &[(7, 1, 1), (0x8B, 2, 2)]);
        let (siz, extra) = parse_siz(&body, 0, &Limits::default(), Vec::new()).unwrap();
        assert!(!extra);
        assert_eq!((siz.x1, siz.y1, siz.tiles()), (640, 480, 1));
        assert_eq!(
            siz.components[1],
            Component {
                precision: 12,
                signed: true,
                dx: 2,
                dy: 2
            }
        );
    }

    #[test]
    fn siz_checks_limits_before_allocating() {
        let body = siz_body(5000, 10, &[(7, 1, 1)]);
        let lim = Limits::default().max_width(4096);
        assert!(matches!(
            parse_siz(&body, 0, &lim, Vec::new()),
            Err(Error::LimitExceeded {
                what: "image width",
                ..
            })
        ));
        let mut short = siz_body(16, 16, &[(7, 1, 1), (7, 1, 1)]);
        short.truncate(short.len() - 1);
        parse_siz(&short, 0, &Limits::default(), Vec::new()).unwrap_err();
    }

    #[test]
    fn siz_refuses_impossible_values() {
        parse_siz(
            &siz_body(16, 16, &[(38, 1, 1)]),
            0,
            &Limits::default(),
            Vec::new(),
        )
        .unwrap_err();
        parse_siz(
            &siz_body(16, 16, &[(7, 0, 1)]),
            0,
            &Limits::default(),
            Vec::new(),
        )
        .unwrap_err();
        parse_siz(
            &siz_body(0, 16, &[(7, 1, 1)]),
            0,
            &Limits::default(),
            Vec::new(),
        )
        .unwrap_err();
    }

    #[test]
    fn tile_rects_clip_to_the_image() {
        let (mut siz, _) = parse_siz(
            &siz_body(100, 50, &[(7, 1, 1)]),
            0,
            &Limits::default(),
            Vec::new(),
        )
        .unwrap();
        siz.tw = 64;
        siz.th = 32;
        siz.tiles_x = 2;
        siz.tiles_y = 2;
        let r = siz.tile_rect(3);
        assert_eq!((r.x0, r.y0, r.x1, r.y1), (64, 32, 100, 50));
    }

    #[test]
    fn cod_reads_coding_parameters() {
        // SOP, EPH and precincts; RPCL; 3 layers; MCT; 2 levels, 32x16 blocks.
        let body = [7, 2, 0, 3, 1, 2, 3, 2, 0x09, 1, 0x55, 0x66, 0x77];
        let (cod, extra, _) = parse_cod(&body, 0).unwrap();
        assert!(!extra);
        assert!(cod.sop && cod.eph && cod.mct);
        assert_eq!(cod.progression, Progression::Rpcl);
        assert_eq!(cod.layers, 3);
        assert_eq!((cod.style.xcb, cod.style.ycb), (5, 4));
        assert!(cod.style.reversible);
        assert_eq!(cod.style.precinct(2), (7, 7));
        assert_eq!(cod.style.block_style, 9);
    }

    /// SPcod's bit 6 gives HT code-blocks, of which only the vertically
    /// causal bit is kept; with bit 7 the code-blocks are of either kind,
    /// and T.800's keep their flags but bypass and termination on each
    /// pass; bit 7 alone is refused (T.814 A.4). The bits Tables A.3 and
    /// A.4 mark "r", which T.814 A.1 has a codestream hold at zero, are
    /// read as clear and noted, as T.800's "x" bits are.
    #[test]
    fn cod_reads_ht_and_mixed_blocks() {
        let style = |s: u8| {
            parse_cod(&[0, 0, 0, 1, 0, 5, 4, 4, s, 0], 0).map(|c| (c.0.style.block_style, c.2))
        };
        assert_eq!(style(0x40).unwrap(), (block_style::HT, false));
        assert_eq!(
            style(0x48).unwrap(),
            (block_style::HT | block_style::VCAUSAL, false)
        );
        // Table A.3's reserved bits, each of 01rr xrrr.
        for bit in [0, 1, 2, 4, 5] {
            let got = style(0x40 | 1 << bit).unwrap();
            assert_eq!(got, (block_style::HT, true), "bit {bit}");
        }
        assert_eq!(style(0x77).unwrap(), (block_style::HT, true));
        assert!(matches!(style(0x80), Err(Error::Unsupported(_))));
        let both = block_style::HT | block_style::MIXED;
        assert_eq!(style(0xC0).unwrap(), (both, false));
        assert_eq!(style(0xFA).unwrap(), (0xFA, false));
        // Table A.4's, of 11xx xrxr.
        for s in [0xC1, 0xC4, 0xC5] {
            assert_eq!(style(s).unwrap(), (both, true), "{s:#04X}");
        }
        assert_eq!(style(0xFF).unwrap(), (0xFA, true));
    }

    /// PRF holds 4095 less than the profile's number, in 16-bit words
    /// from the least significant, the last of them not zero.
    #[test]
    fn prf_reads_the_profile_number() {
        assert_eq!(parse_prf(&[0, 1]), Some(4096));
        assert_eq!(parse_prf(&[0x12, 0x34]), Some(4095 + 0x1234));
        assert_eq!(parse_prf(&[0xFF, 0xFF]), Some(4095 + 0xFFFF));
        assert_eq!(parse_prf(&[0, 0, 0, 1]), Some(4095 + 0x1_0000));
        assert_eq!(parse_prf(&[0xF0, 0x00, 0xFF, 0xFF]), Some(u32::MAX));
        assert_eq!(parse_prf(&[0xF0, 0x01, 0xFF, 0xFF]), Some(u32::MAX));
        assert_eq!(parse_prf(&[0, 0, 0, 0, 0, 1]), Some(u32::MAX));
        for bad in [&[][..], &[1], &[0, 0], &[0, 1, 0], &[0, 1, 0, 0]] {
            assert_eq!(parse_prf(bad), None, "{bad:?}");
        }
    }

    /// CPF holds one more than the corresponding profile's number, in
    /// 16-bit words from the least significant, the last not zero (T.814
    /// A.6).
    #[test]
    fn cpf_reads_the_corresponding_profile() {
        assert_eq!(parse_cpf(&[0, 2]), Some(1));
        assert_eq!(parse_cpf(&[0, 3]), Some(2));
        assert_eq!(parse_cpf(&[0, 1]), Some(0));
        assert_eq!(parse_cpf(&[0xFF, 0xFF]), Some(0xFFFE));
        assert_eq!(parse_cpf(&[0, 0, 0, 1]), Some(0xFFFF));
        assert_eq!(parse_cpf(&[0x12, 0x34, 0, 2]), Some(0x2_1233));
        assert_eq!(parse_cpf(&[0, 0, 0, 0, 0, 1]), Some(u32::MAX));
        for bad in [&[][..], &[0], &[0, 0], &[0, 2, 0], &[0, 2, 0, 0]] {
            assert_eq!(parse_cpf(bad), None, "{bad:?}");
        }
        for num in [0, 1, 2, 4094, 0xFFFE, 0xFFFF] {
            assert_eq!(parse_cpf(&cpf_body(num)), Some(u32::from(num)));
        }
        assert_eq!(cpf_body(1), [0, 2]);
    }

    /// CAP holds a Ccap for each part its Pcap flags, Part 15's the
    /// fifteenth bit from the top (T.800 Table A.11ter).
    #[test]
    fn cap_reads_part_15s_capabilities() {
        let (cap, extra) = parse_cap(&cap_body(0x0825), 0).unwrap();
        assert_eq!((cap.ccap15, extra), (Some(0x0825), false));
        assert_eq!(cap_body(0)[..4], [0, 2, 0, 0]);
        let (cap, extra) = parse_cap(&[0, 0, 0, 0], 0).unwrap();
        assert_eq!((cap.ccap15, extra), (None, false));
        assert!(parse_cap(&[0, 2, 0, 0, 0, 0, 0], 0).unwrap().1);
        assert!(matches!(
            parse_cap(&[0, 2, 0, 0, 0], 0),
            Err(Error::Invalid { .. })
        ));
        // Part 2's capabilities, flagged beside Part 15's.
        assert!(matches!(
            parse_cap(&[0x40, 2, 0, 0, 0, 0, 0, 0], 0),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn cod_refuses_part2_kernels_and_large_blocks() {
        let atk = [0, 0, 0, 1, 0, 5, 4, 4, 0, 2];
        assert!(matches!(parse_cod(&atk, 0), Err(Error::Unsupported(_))));
        let big = [0, 0, 0, 1, 0, 5, 5, 4, 0, 0];
        assert!(matches!(parse_cod(&big, 0), Err(Error::Invalid { .. })));
    }

    #[test]
    fn precinct_exponents_above_resolution_zero_are_nonzero() {
        let body = [1, 0, 0, 1, 0, 1, 4, 4, 0, 0, 0x00, 0x10];
        parse_cod(&body, 0).unwrap_err();
        let body = [1, 0, 0, 1, 0, 1, 4, 4, 0, 0, 0x00, 0x11];
        assert_eq!(parse_cod(&body, 0).unwrap().0.style.precinct(0), (0, 0));
    }

    #[test]
    fn derived_quantisation_steps_follow_the_level() {
        let (q, ..) = parse_qcd(&[0x41, 0x48, 0x10], 0).unwrap();
        assert_eq!((q.style, q.guard_bits), (1, 2));
        assert_eq!(q.step(0, 5, 5), Some((9, 0x010)));
        assert_eq!(q.step(13, 1, 5), Some((5, 0x010)));
        let (none, ..) = parse_qcd(&[0x20, 9 << 3, 10 << 3], 0).unwrap();
        assert_eq!(none.step(1, 1, 1), Some((10, 0)));
        assert_eq!(none.step(2, 1, 1), None);
    }

    #[test]
    fn poc_widens_its_component_fields_past_256_components() {
        let body = [0, 1, 0, 2, 3, 0, 4];
        let (pocs, _, bad) = parse_poc(&body, 0, 3).unwrap();
        assert_eq!(pocs[0].comp_end, 256);
        assert_eq!(pocs[0].progression, Progression::Cprl);
        assert!(!bad);
        let wide = [0, 0, 1, 0, 2, 3, 1, 0, 1];
        let (pocs, _, bad) = parse_poc(&wide, 0, 300).unwrap();
        assert_eq!((pocs[0].comp_start, pocs[0].comp_end), (1, 256));
        assert!(!bad);
        // A CEpoc of 0 is 256 in 16 bits as in 8 (Table A.32).
        let zero = [0, 0, 1, 0, 2, 3, 0, 0, 1];
        let (pocs, _, bad) = parse_poc(&zero, 0, 300).unwrap();
        assert_eq!((pocs[0].comp_start, pocs[0].comp_end), (1, 256));
        assert!(!bad);
    }

    /// Each bound of Table A.32, at its last value allowed and past it.
    #[test]
    fn poc_bounds_past_table_a32_are_noted() {
        let bad = |body: &[u8], n| parse_poc(body, 0, n).unwrap().2;
        // RSpoc, CSpoc, LYEpoc, REpoc, CEpoc, Ppoc.
        assert!(!bad(&[32, 0, 0, 1, 33, 1, 0], 3));
        assert!(bad(&[33, 0, 0, 1, 34, 1, 0], 3));
        assert!(bad(&[0, 0, 0, 1, 34, 1, 0], 3));
        assert!(bad(&[2, 0, 0, 1, 2, 1, 0], 3));
        assert!(bad(&[0, 0, 0, 0, 1, 1, 0], 3));
        assert!(!bad(&[0, 254, 0, 1, 1, 255, 0], 3));
        assert!(bad(&[0, 2, 0, 1, 1, 2, 0], 3));
        assert!(!bad(&[0, 0x3F, 0xFF, 0, 1, 1, 0x40, 0, 0], 300));
        assert!(!bad(&[0, 0, 5, 0, 1, 1, 0, 0, 0], 300));
        // A 16-bit CEpoc of 0 is 256, which CSpoc must come before.
        assert!(!bad(&[0, 0, 255, 0, 1, 1, 0, 0, 0], 300));
        assert!(bad(&[0, 1, 0, 0, 1, 1, 0, 0, 0], 300));
        assert!(bad(&[0, 0x40, 0, 0, 1, 1, 0x40, 1, 0], 300));
        assert!(bad(&[0, 0, 5, 0, 1, 1, 0, 5, 0], 300));
    }

    /// A COD body of one layer, one level and 64x64 code-blocks with byte
    /// `at` set to `v`.
    fn cod_with(at: usize, v: u8) -> [u8; 10] {
        let mut body = [0, 0, 0, 1, 0, 1, 4, 4, 0, 1];
        body[at] = v;
        body
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "takes a parse's result as the call returns it"
    )]
    fn invalid<T: std::fmt::Debug>(parsed: Result<T, Error>) -> bool {
        matches!(parsed, Err(Error::Invalid { .. }))
    }

    /// SGcod at the ends of its ranges: the five progression orders of
    /// T.800 Table A.16, 1 to 65 535 layers (Table A.14) and the two
    /// component transformation values of Table A.17.
    #[test]
    fn sgcod_fields_are_held_to_tables_a14_to_a17() {
        for (v, order) in [
            (0, Progression::Lrcp),
            (1, Progression::Rlcp),
            (2, Progression::Rpcl),
            (3, Progression::Pcrl),
            (4, Progression::Cprl),
        ] {
            let (cod, extra, _) = parse_cod(&cod_with(1, v), 0).unwrap();
            assert_eq!((cod.progression, extra), (order, false));
        }
        assert!(invalid(parse_cod(&cod_with(1, 5), 0)));
        assert!(invalid(parse_cod(&cod_with(1, 0xFF), 0)));
        for layers in [1u16, 2, 0x0100, 65535] {
            let mut body = cod_with(0, 0);
            body[2..4].copy_from_slice(&layers.to_be_bytes());
            assert_eq!(parse_cod(&body, 0).unwrap().0.layers, layers);
        }
        assert!(invalid(parse_cod(&cod_with(3, 0), 0)));
        assert!(!parse_cod(&cod_with(4, 0), 0).unwrap().0.mct);
        assert!(parse_cod(&cod_with(4, 1), 0).unwrap().0.mct);
    }

    /// SPcod and SPcoc at the ends of their ranges (T.800 Table A.15): 0 to
    /// 32 decomposition levels; code-block exponents xcb and ycb of 2 to
    /// 10, the byte plus 2, that sum to 12 at most (Table A.18); the six
    /// code-block style bits (Table A.19); the two wavelets (Table A.20).
    #[test]
    fn spcod_fields_are_held_to_tables_a15_to_a20() {
        // COD's SPcod starts at byte 5, COC's SPcoc after Ccoc and Scoc.
        let coc_with = |at: usize, v: u8| {
            let body = cod_with(at, v);
            [&[0, 0][..], &body[5..]].concat()
        };
        let styles = |at: usize, v: u8| {
            let cod = parse_cod(&cod_with(at, v), 0).map(|(cod, ..)| cod.style);
            let coc = parse_coc(&coc_with(at, v), 0, 1).map(|(_, style, ..)| style);
            assert_eq!(cod, coc, "byte {at} of {v}");
            cod
        };
        for levels in [0, 1, 32] {
            assert_eq!(styles(5, levels).unwrap().levels, levels);
        }
        assert!(invalid(styles(5, 33)));
        for (x, y) in [(0, 0), (8, 0), (0, 8), (4, 4), (6, 2), (2, 6), (7, 1)] {
            let mut body = cod_with(6, x);
            body[7] = y;
            let style = parse_cod(&body, 0).unwrap().0.style;
            assert_eq!((style.xcb, style.ycb), (x + 2, y + 2));
            let coc = [&[0, 0][..], &body[5..]].concat();
            assert_eq!(parse_coc(&coc, 0, 1).unwrap().1, style);
        }
        // An exponent of 11, and sums of 13.
        for (x, y) in [(9, 0), (0, 9), (5, 4), (4, 5), (8, 1), (1, 8), (8, 8)] {
            let mut body = cod_with(6, x);
            body[7] = y;
            assert!(invalid(parse_cod(&body, 0)), "{x} and {y}");
            let coc = [&[0, 0][..], &body[5..]].concat();
            assert!(invalid(parse_coc(&coc, 0, 1)), "{x} and {y}");
        }
        for style in 0..0x40 {
            assert_eq!(styles(8, style).unwrap().block_style, style);
        }
        assert!(!styles(9, 0).unwrap().reversible);
        assert!(styles(9, 1).unwrap().reversible);
    }

    /// The four high bits of each code-block exponent's byte (T.800 Table
    /// A.18, "xxxx 0000 to xxxx 1000") and the three low bits of a
    /// reversible step's (Table A.29, "0000 0xxx to 1111 1xxx") are
    /// assigned to no field: a codestream holds them at zero and a decoder
    /// ignores them (A.1.3). They are read past and noted, and an exponent
    /// past 8 stays reserved whatever they hold.
    #[test]
    fn bits_marked_x_are_ignored_and_noted() {
        let coc_of = |cod: &[u8]| [&[0, 0][..], &cod[5..]].concat();
        for (x, y, set) in [
            (4, 4, false),
            (0x14, 4, true),
            (4, 0xF4, true),
            (0x80, 0x10, true),
        ] {
            let mut body = cod_with(6, x);
            body[7] = y;
            let (cod, extra, x_bits) = parse_cod(&body, 0).unwrap();
            let want = (x & 0x0F) + 2;
            assert_eq!(
                (cod.style.xcb, cod.style.ycb, extra, x_bits),
                (want, (y & 0x0F) + 2, false, set),
                "{x:#04X} {y:#04X}"
            );
            // The same as with the bits clear.
            let mut plain = cod_with(6, x & 0x0F);
            plain[7] = y & 0x0F;
            assert_eq!(parse_cod(&plain, 0).unwrap().0, cod, "{x:#04X} {y:#04X}");
            let (_, style, extra, x_bits) = parse_coc(&coc_of(&body), 0, 1).unwrap();
            assert_eq!((style, extra, x_bits), (cod.style, false, set));
        }
        for (x, y) in [(0x19, 0), (0xF9, 0x10), (0x15, 0x14)] {
            let mut body = cod_with(6, x);
            body[7] = y;
            assert!(invalid(parse_cod(&body, 0)), "{x:#04X} {y:#04X}");
            assert!(invalid(parse_coc(&coc_of(&body), 0, 1)));
        }
        for (low, set) in [(0, false), (1, true), (4, true), (7, true)] {
            let body = [0x40, 9 << 3, 10 << 3 | low, 11 << 3];
            let (q, extra, x_bits) = parse_qcd(&body, 0).unwrap();
            assert_eq!(q.steps, [(9, 0), (10, 0), (11, 0)], "{low}");
            assert_eq!((extra, x_bits), (false, set), "{low}");
            let (c, qcc, extra, x_bits) = parse_qcc(&[&[1][..], &body].concat(), 0, 2).unwrap();
            assert_eq!((c, qcc, extra, x_bits), (1, q, false, set), "{low}");
        }
        // Scalar quantisation's step sizes take every bit.
        for style in [1, 2] {
            let (_, _, x_bits) = parse_qcd(&[0x40 | style, 0x48, 0x17], 0).unwrap();
            assert!(!x_bits, "{style}");
        }
    }

    /// Precinct sizes are present where bit 0 of Scod or Scoc says so, a
    /// byte for each resolution from the lowest, PPx in its low four bits
    /// and PPy in its high (T.800 Table A.21); absent, both are 15 (Tables
    /// A.13 and A.23). Lcod runs to 45 and Lcoc to 43 (Tables A.12 and
    /// A.22).
    #[test]
    fn precinct_sizes_are_a_byte_for_each_resolution() {
        let body = [1, 0, 0, 1, 0, 2, 4, 4, 0, 1, 0x00, 0x21, 0xFE];
        let (cod, extra, _) = parse_cod(&body, 0).unwrap();
        assert!(!extra);
        let sizes: Vec<_> = (0..3).map(|r| cod.style.precinct(r)).collect();
        assert_eq!(sizes, [(0, 0), (1, 2), (14, 15)]);
        let coc = [&[0, 1][..], &body[5..]].concat();
        assert_eq!(parse_coc(&coc, 0, 1).unwrap(), (0, cod.style, false, false));
        // A byte short, and a byte over.
        assert!(invalid(parse_cod(&body[..12], 0)));
        assert!(parse_cod(&[&body[..], &[0x11]].concat(), 0).unwrap().1);

        let (cod, extra, _) = parse_cod(&cod_with(5, 2), 0).unwrap();
        assert!(!extra);
        for r in 0..3 {
            assert_eq!(cod.style.precinct(r), (15, 15));
        }

        // 32 levels: 33 resolutions.
        let mut most = vec![1, 0, 0, 1, 0, 32, 4, 4, 0, 1];
        most.extend((0..33).map(|r| 0x11 + (r % 15)));
        assert_eq!(most.len() + 2, 45);
        let (cod, extra, _) = parse_cod(&most, 0).unwrap();
        assert!(!extra);
        assert_eq!(cod.style.precinct(0), (1, 1));
        assert_eq!(cod.style.precinct(32), (3, 1));
        let coc = [&[1, 0, 1][..], &most[5..]].concat();
        assert_eq!(coc.len() + 2, 43);
        assert_eq!(
            parse_coc(&coc, 0, 257).unwrap(),
            (256, cod.style, false, false)
        );
    }

    /// Sqcd holds the guard bits, 0 to 7, in its three high bits and the
    /// style in its five low (T.800 Table A.28).
    #[test]
    fn sqcd_holds_guard_bits_and_style() {
        for guard in 0..8u8 {
            for style in 0..3u8 {
                let (q, extra, _) = parse_qcd(&[guard << 5 | style, 0x48, 0x10], 0).unwrap();
                assert_eq!((q.guard_bits, q.style), (guard, style));
                // Two exponents, or one step size.
                assert_eq!(
                    (q.steps.len(), extra),
                    (if style == 0 { 2 } else { 1 }, false)
                );
                let (c, qcc, ..) = parse_qcc(&[2, guard << 5 | style, 0x48, 0x10], 0, 3).unwrap();
                assert_eq!((c, qcc), (2, q));
            }
        }
    }

    /// SPqcd by style (T.800 Tables A.27 to A.30): with no quantisation an
    /// exponent in the five high bits of a byte for each subband, Lqcd
    /// 4 + 3 NL; scalar derived one step size of an exponent of five bits
    /// and a mantissa of eleven, Lqcd 5; scalar expounded one for each
    /// subband, Lqcd 5 + 6 NL, 197 at most.
    #[test]
    fn spqcd_lengths_follow_the_quantisation_style() {
        for levels in [0usize, 1, 5, 32] {
            let bands = 3 * levels + 1;
            let exponent = |band: usize| (band % 32) as u8;
            let mantissa = |band: usize| (band * 21 % 0x800) as u16;

            let mut none = vec![0x40];
            none.extend((0..bands).map(|b| exponent(b) << 3));
            assert_eq!(none.len() + 2, 4 + 3 * levels);
            let (q, extra, _) = parse_qcd(&none, 0).unwrap();
            assert!(!extra);
            let want: Vec<_> = (0..bands).map(|b| (exponent(b), 0)).collect();
            assert_eq!(q.steps, want, "{levels} levels");

            let mut expounded = vec![0x42];
            for b in 0..bands {
                let v = u16::from(exponent(b)) << 11 | mantissa(b);
                expounded.extend_from_slice(&v.to_be_bytes());
            }
            assert_eq!(expounded.len() + 2, 5 + 6 * levels);
            let (q, extra, _) = parse_qcd(&expounded, 0).unwrap();
            assert!(!extra);
            let want: Vec<_> = (0..bands).map(|b| (exponent(b), mantissa(b))).collect();
            assert_eq!(q.steps, want, "{levels} levels");
            for (band, step) in want.iter().enumerate() {
                let (e, m) = q.step(band, 0, levels as u8).unwrap();
                assert_eq!((e, m), (i32::from(step.0), step.1));
            }
        }

        let (q, extra, _) = parse_qcd(&[0x41, 0xFF, 0xFF], 0).unwrap();
        assert_eq!((q.steps, extra), (vec![(31, 0x7FF)], false));
        let (q, extra, _) = parse_qcd(&[0x41, 0x00, 0x01], 0).unwrap();
        assert_eq!((q.steps, extra), (vec![(0, 1)], false));
        // Lqcd 5 holds all a derived step size is.
        let (q, extra, _) = parse_qcd(&[0x41, 0x48, 0x10, 0x50, 0x20], 0).unwrap();
        assert_eq!((q.steps, extra), (vec![(9, 0x10)], true));

        // Lqcd below 4, or no whole step size.
        assert!(invalid(parse_qcd(&[0x40], 0)));
        assert!(invalid(parse_qcd(&[0x41, 0x48], 0)));
        assert!(invalid(parse_qcd(&[0x42, 0x48], 0)));
        assert!(invalid(parse_qcd(&[], 0)));
    }

    /// SPrgn is a shift of 0 to 255 (T.800 Table A.26) for a component the
    /// image has (Table A.24).
    #[test]
    fn rgn_reads_a_shift_for_a_component_of_the_image() {
        for shift in [0, 1, 37, 255] {
            assert_eq!(parse_rgn(&[2, 0, shift], 0, 3).unwrap(), (2, shift, false));
        }
        assert!(invalid(parse_rgn(&[3, 0, 5], 0, 3)));
        assert!(invalid(parse_rgn(&[2, 0], 0, 3)));
        assert_eq!(
            parse_rgn(&[0x3F, 0xFF, 0, 5], 0, 16384).unwrap(),
            (16383, 5, false)
        );
        assert!(invalid(parse_rgn(&[0x40, 0x00, 0, 5], 0, 16384)));
    }
}
