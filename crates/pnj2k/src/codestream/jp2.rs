//! JP2 boxes around a codestream. See T.800 Annex I.
//!
//! The decoder checks the file type box after the signature, if present,
//! for the JP2 brand or compatibility with it. It reads colour and channel
//! metadata from the header box and decodes the first contiguous codestream
//! box. It skips other boxes.

use std::ops::Range;

use super::reader::Reader;
use super::segments::Siz;
use crate::error::Warnings;
use crate::{Error, Warning};

/// The first twelve bytes of every JP2 file: its signature box.
pub(crate) const SIGNATURE: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";

const FTYP: [u8; 4] = *b"ftyp";
const JP2H: [u8; 4] = *b"jp2h";
const JP2C: [u8; 4] = *b"jp2c";
const IHDR: [u8; 4] = *b"ihdr";
const COLR: [u8; 4] = *b"colr";
const PCLR: [u8; 4] = *b"pclr";
const CMAP: [u8; 4] = *b"cmap";
const CDEF: [u8; 4] = *b"cdef";
const BPCC: [u8; 4] = *b"bpcc";
const RES: [u8; 4] = *b"res ";
const RESC: [u8; 4] = *b"resc";
const RESD: [u8; 4] = *b"resd";

/// What a JP2 file's header box says about the image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Jp2Header {
    /// The image width the image header box gives.
    pub width: u32,
    /// The image height the image header box gives.
    pub height: u32,
    /// The component count the image header box gives.
    pub components: u16,
    /// The bits per component the image header box gives (BPC): the
    /// components' precision less 1 in the low seven bits, with the high
    /// bit set where they are signed, or 255 where the components differ
    /// and [`component_bits`](Self::component_bits) gives each one's.
    pub bits_per_component: u8,
    /// The compression type the image header box gives (C): 7, the only
    /// value T.800 defines.
    pub compression: u8,
    /// Whether the image header box says the colour space is unknown
    /// (UnkC), as in an image transcoded from a format that did not say.
    /// The colour specification is still to be applied as if it were
    /// right (T.800 I.5.3.1).
    pub colourspace_unknown: bool,
    /// Whether the image header box says the file holds intellectual
    /// property rights information (IPR).
    pub intellectual_property: bool,
    /// Each component's bits as the bits per component box gives them, in
    /// codestream order and in the form of
    /// [`bits_per_component`](Self::bits_per_component); empty where the
    /// file has no such box.
    pub component_bits: Vec<u8>,
    /// The grid resolution at which the image was captured, where the
    /// file has a capture resolution box.
    pub capture_resolution: Option<Resolution>,
    /// The grid resolution at which the image is meant to be displayed,
    /// where the file has a default display resolution box.
    pub display_resolution: Option<Resolution>,
    /// The colour specification boxes of methods 1 and 2, in file order.
    /// A JP2 reader uses the first and ignores the rest (T.800 I.3.3), as
    /// [`DecodeRequest::srgb`](crate::DecodeRequest::srgb) does: a later
    /// box that is cut short is left out rather than failing the parse.
    /// Boxes of other methods are ignored whole, as I.5.3.3 says, and the
    /// precedence and approximation fields of every box are ignored.
    pub colour: Vec<Colour>,
    /// The palette, where the file has one.
    pub palette: Option<Palette>,
    /// How the output channels map to components and palette columns,
    /// where the file has a component mapping box.
    pub mapping: Vec<ComponentMapping>,
    /// What each channel is, where the file has a channel definition box.
    pub channels: Vec<ChannelDefinition>,
}

/// A colour specification box.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Colour {
    /// An enumerated colour space: 16 is sRGB, 17 greyscale, 18 sYCC.
    Enumerated(u32),
    /// A restricted ICC profile, its bytes as the file holds them.
    Icc(Vec<u8>),
}

impl Colour {
    /// sRGB (IEC 61966-2-1), enumerated colour space 16.
    pub const SRGB: Self = Self::Enumerated(16);
    /// Greyscale with sRGB's tone curve, enumerated colour space 17.
    pub const GREYSCALE: Self = Self::Enumerated(17);
    /// sYCC (IEC 61966-2-1 Amd. 1), enumerated colour space 18.
    pub const SYCC: Self = Self::Enumerated(18);
}

/// A capture or default display resolution box (T.800 I.5.3.7): each
/// axis's grid resolution as a numerator, a denominator and a power of
/// ten, (N / D) * 10^E reference grid points per metre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resolution {
    /// The vertical resolution's numerator.
    pub vertical_numerator: u16,
    /// The vertical resolution's denominator.
    pub vertical_denominator: u16,
    /// The vertical resolution's exponent.
    pub vertical_exponent: i8,
    /// The horizontal resolution's numerator.
    pub horizontal_numerator: u16,
    /// The horizontal resolution's denominator.
    pub horizontal_denominator: u16,
    /// The horizontal resolution's exponent.
    pub horizontal_exponent: i8,
}

impl Resolution {
    /// A resolution of `vertical` and `horizontal`, each a numerator, a
    /// denominator and a power of ten.
    pub fn new(vertical: (u16, u16, i8), horizontal: (u16, u16, i8)) -> Self {
        Self {
            vertical_numerator: vertical.0,
            vertical_denominator: vertical.1,
            vertical_exponent: vertical.2,
            horizontal_numerator: horizontal.0,
            horizontal_denominator: horizontal.1,
            horizontal_exponent: horizontal.2,
        }
    }

    /// The vertical resolution in reference grid points per metre, or
    /// `None` where its denominator is 0.
    pub fn vertical(&self) -> Option<f64> {
        per_metre(
            self.vertical_numerator,
            self.vertical_denominator,
            self.vertical_exponent,
        )
    }

    /// The horizontal resolution in reference grid points per metre, or
    /// `None` where its denominator is 0.
    pub fn horizontal(&self) -> Option<f64> {
        per_metre(
            self.horizontal_numerator,
            self.horizontal_denominator,
            self.horizontal_exponent,
        )
    }
}

fn per_metre(n: u16, d: u16, e: i8) -> Option<f64> {
    if d == 0 {
        return None;
    }
    let v = f64::from(n) / f64::from(d);
    let e = i32::from(e);
    // A negative power divides, so that a resolution such as 11/2 * 10^-2
    // gives the double nearest 0.055.
    Some(if e >= 0 {
        v * 10f64.powi(e)
    } else {
        v / 10f64.powi(-e)
    })
}

/// A palette box: columns of entries, each column with its own depth.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Palette {
    /// Number of entries.
    pub entries: u16,
    /// Each column's precision and signedness.
    pub columns: Vec<(u8, bool)>,
    /// The values, entry by entry, `entries * columns.len()` of them. Each
    /// is read from the low bits of its bytes, as many as its column's
    /// precision (the bits above are ignored), and sign-extended where the
    /// column is signed, so it lies in its column's range.
    pub values: Vec<i64>,
}

impl Palette {
    /// A palette of `columns`, each a precision of 1 to 38 bits and
    /// whether it is signed, holding `values` entry by entry: as many
    /// entries as `values` has whole rows of columns.
    pub fn new(columns: &[(u8, bool)], values: Vec<i64>) -> Self {
        let entries = values.len().checked_div(columns.len()).unwrap_or(0);
        Self {
            entries: u16::try_from(entries).unwrap_or(u16::MAX),
            columns: columns.to_vec(),
            values,
        }
    }
}

impl Jp2Header {
    /// The channels the component mapping makes where a palette maps them
    /// (T.800 I.5.3.5), of a codestream of `components` components, in
    /// order; `None` where the components are the channels.
    ///
    /// A channel that names a component past `components`, or a column
    /// the palette does not have, is [`Error::Invalid`].
    pub(crate) fn mapped(
        &self,
        components: usize,
    ) -> Option<impl Iterator<Item = Result<MappedChannel, Error>> + '_> {
        let palette = self.palette.as_ref().filter(|_| !self.mapping.is_empty())?;
        // The header keeps no box's offset, so no segment is named.
        let bad = |what| Error::Invalid { what, offset: 0 };
        Some(self.mapping.iter().map(move |m| {
            let component = usize::from(m.component);
            if component >= components {
                return Err(bad("JP2 component mapping"));
            }
            let column = match m.palette_column {
                None => None,
                Some(c) => {
                    let c = usize::from(c);
                    let &(precision, signed) =
                        palette.columns.get(c).ok_or(bad("JP2 palette column"))?;
                    Some((c, precision, signed))
                }
            };
            Ok(MappedChannel { component, column })
        }))
    }
}

/// A channel a JP2 file's component mapping makes.
pub(crate) struct MappedChannel {
    /// The codestream component it takes.
    pub(crate) component: usize,
    /// The palette column it looks the component's samples up in, with
    /// that column's precision and signedness; `None` where it takes them
    /// as they are.
    pub(crate) column: Option<(usize, u8, bool)>,
}

/// One entry of a component mapping box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ComponentMapping {
    /// The codestream component.
    pub component: u16,
    /// The palette column it indexes, or `None` where the component is
    /// used as it is.
    pub palette_column: Option<u8>,
}

impl ComponentMapping {
    /// A channel that is codestream component `component` as it is.
    pub fn direct(component: u16) -> Self {
        Self {
            component,
            palette_column: None,
        }
    }

    /// A channel that is column `column` of the palette, indexed by
    /// codestream component `component`.
    pub fn palette(component: u16, column: u8) -> Self {
        Self {
            component,
            palette_column: Some(column),
        }
    }
}

/// One entry of a channel definition box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChannelDefinition {
    /// The channel.
    pub channel: u16,
    /// 0 colour, 1 opacity, 2 premultiplied opacity, 65535 unspecified.
    pub kind: u16,
    /// The colour it is associated with, 1-based; 0 the whole image,
    /// 65535 none.
    pub association: u16,
}

impl ChannelDefinition {
    /// The kind of a colour channel.
    pub const COLOUR: u16 = 0;
    /// The kind of an opacity channel.
    pub const OPACITY: u16 = 1;
    /// The kind of a premultiplied opacity channel.
    pub const PREMULTIPLIED_OPACITY: u16 = 2;
    /// The kind of a channel whose kind is not specified.
    pub const UNSPECIFIED: u16 = 65535;
    /// The association of a channel with the whole image.
    pub const WHOLE_IMAGE: u16 = 0;
    /// The association of a channel with no colour.
    pub const NO_ASSOCIATION: u16 = 65535;

    /// Channel `channel`, of `kind`, associated with colour `association`
    /// (1-based), the whole image or none.
    pub fn new(channel: u16, kind: u16, association: u16) -> Self {
        Self {
            channel,
            kind,
            association,
        }
    }
}

/// A box: its type, and where its contents lie, clipped to the data.
struct JBox {
    kind: [u8; 4],
    contents: Range<usize>,
    /// Whether the box claims more bytes than the data holds.
    cut: bool,
    /// Whether its length is 0: it runs to the end of the file.
    to_end: bool,
}

/// Reads the box at `pos` within `end`. Where `whole`, the bytes up to
/// `end` are all there are (the contents of a box the data holds whole),
/// so a box that does not fit in them is invalid rather than cut short.
fn read_box(data: &[u8], pos: usize, end: usize, whole: bool) -> Result<Option<JBox>, Error> {
    if pos >= end {
        return Ok(None);
    }
    let invalid = Error::Invalid {
        what: "JP2 box length",
        offset: pos,
    };
    let short = if whole {
        invalid.clone()
    } else {
        Error::Truncated
    };
    let header = data.get(pos..end).unwrap_or_default();
    let mut r = Reader::new(header);
    let (Some(len), Some(kind)) = (r.u32(), r.bytes(4)) else {
        return Err(short);
    };
    let kind = [kind[0], kind[1], kind[2], kind[3]];
    let (start, box_end) = match len {
        0 => (pos + 8, None),
        1 => {
            let xl = r.u64().ok_or(short)?;
            if xl < 16 {
                return Err(Error::Invalid {
                    what: "JP2 box length",
                    offset: pos,
                });
            }
            (
                pos + 16,
                usize::try_from(xl).ok().and_then(|l| pos.checked_add(l)),
            )
        }
        2..=7 => {
            return Err(Error::Invalid {
                what: "JP2 box length",
                offset: pos,
            });
        }
        l => (pos + 8, pos.checked_add(l as usize)),
    };
    // None also represents a length that overflowed usize. Only LBox 0
    // means "to end". Overflowing explicit lengths still count as cut or
    // invalid.
    let (stop, cut) = match box_end {
        None if len == 0 => (end, false),
        Some(e) if e <= end => (e, false),
        _ if whole => return Err(invalid),
        _ => (end, true),
    };
    Ok(Some(JBox {
        kind,
        contents: start.min(stop)..stop,
        cut,
        to_end: len == 0,
    }))
}

/// What a file whose boxes hold no codestream box fails with. One whose
/// last box runs to the end of the file is whole, and invalid; one that
/// ends between boxes may be a prefix of a longer file, and is truncated.
fn no_codestream(whole: bool) -> Error {
    if whole {
        Error::Invalid {
            what: "JP2 file without a codestream box",
            offset: 0,
        }
    } else {
        Error::Truncated
    }
}

/// Checks a file type box: a JP2 reader reads a file that names JP2 as its
/// brand or among the brands it is compatible with (T.800 I.5.2).
fn check_file_type(data: &[u8], pos: usize, b: &JBox) -> Result<(), Error> {
    const JP2: &[u8; 4] = b"jp2 ";
    let contents = &data[b.contents.clone()];
    // A complete box needs a brand, minor version and whole compatibility entries.
    if !b.cut && (contents.len() < 8 || !contents.len().is_multiple_of(4)) {
        return Err(Error::Invalid {
            what: "JP2 file type",
            offset: pos,
        });
    }
    let brand = contents.first_chunk::<4>();
    let (compatible, _) = contents.get(8..).unwrap_or_default().as_chunks::<4>();
    if brand == Some(JP2) || compatible.contains(JP2) {
        return Ok(());
    }
    if b.cut {
        return Err(Error::Truncated);
    }
    match brand {
        _ if contents.len() < 8 => Err(Error::Invalid {
            what: "JP2 file type",
            offset: pos,
        }),
        Some(b"mjp2" | b"mj2s") => Err(Error::Unsupported("Motion JPEG 2000 files (Part 3)")),
        Some(b"jpx ") => Err(Error::Unsupported(
            "JPX files that are not JP2 compatible (Part 2)",
        )),
        _ => Err(Error::Unsupported("JPEG 2000 file formats other than JP2")),
    }
}

/// Where the first contiguous codestream box's contents lie, without
/// allocating: for a probe.
pub(crate) fn find_codestream(data: &[u8]) -> Result<Range<usize>, Error> {
    let mut pos = SIGNATURE.len();
    let mut whole = false;
    let mut file_type = false;
    while let Some(b) = read_box(data, pos, data.len(), false)? {
        if b.kind == FTYP && !file_type {
            check_file_type(data, pos, &b)?;
            file_type = true;
        }
        if b.kind == JP2C {
            return Ok(b.contents);
        }
        if b.cut {
            break;
        }
        whole = b.to_end;
        pos = b.contents.end;
    }
    Err(no_codestream(whole))
}

/// Where the image header, component mapping and channel definition boxes
/// a header was read from start, for [`check_against`] once the
/// codestream's SIZ is read.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Places {
    ihdr: Option<usize>,
    cmap: Option<usize>,
    cdef: Option<usize>,
}

/// Reads a JP2 file's header box and finds its codestream, recording in
/// `w` each box that is missing or out of place (T.800 I.2.2 and I.5).
pub(crate) fn read(
    data: &[u8],
    w: &mut Warnings,
) -> Result<(Range<usize>, Jp2Header, Places), Error> {
    let mut header = None;
    let mut file_type = false;
    let mut pos = SIGNATURE.len();
    let mut whole = false;
    while let Some(b) = read_box(data, pos, data.len(), false)? {
        if b.kind == FTYP {
            if !file_type {
                check_file_type(data, pos, &b)?;
            }
            // The file type box must follow the signature box (T.800 I.2.2).
            if pos != SIGNATURE.len() {
                w.push(Warning::MisplacedBox {
                    kind: FTYP,
                    offset: pos,
                })?;
            }
            file_type = true;
        }
        if b.kind == JP2C {
            if !file_type {
                w.push(Warning::MissingBox { kind: FTYP })?;
            }
            let (header, places) = match header {
                Some(h) => h,
                None => header_after(data, &b, w)?,
            };
            return Ok((b.contents, header, places));
        }
        if b.kind == JP2H && !b.cut {
            if header.is_some() {
                w.push(Warning::MisplacedBox {
                    kind: JP2H,
                    offset: pos,
                })?;
            } else {
                header = Some(read_header(data, b.contents.clone(), w)?);
            }
        }
        if b.cut {
            break;
        }
        whole = b.to_end;
        pos = b.contents.end;
    }
    Err(no_codestream(whole))
}

/// The header of a file whose codestream box `cs` comes before any header
/// box: the first header box after it, read all the same, or where the
/// data holds none, an empty header.
fn header_after(data: &[u8], cs: &JBox, w: &mut Warnings) -> Result<(Jp2Header, Places), Error> {
    let mut pos = cs.contents.end;
    // Boxes past the codestream box are not needed to decode it, so
    // damage there ends the search rather than the parse.
    let mut more = !cs.cut && !cs.to_end;
    while more && let Ok(Some(b)) = read_box(data, pos, data.len(), false) {
        if b.kind == JP2H && !b.cut {
            w.push(Warning::MisplacedBox {
                kind: JP2H,
                offset: pos,
            })?;
            return match read_header(data, b.contents, w) {
                // Damaged, it is passed over as though there were none.
                Err(Error::Invalid { .. } | Error::Truncated) => {
                    w.push(Warning::InvalidBox {
                        kind: JP2H,
                        offset: pos,
                    })?;
                    Ok((Jp2Header::default(), Places::default()))
                }
                read => read,
            };
        }
        more = !b.cut && !b.to_end;
        pos = b.contents.end;
    }
    w.push(Warning::MissingBox { kind: JP2H })?;
    Ok((Jp2Header::default(), Places::default()))
}

/// Reads a header box, recording in `w` the boxes it must hold and lacks,
/// and those out of place, and noting where the boxes [`check_against`]
/// checks start.
fn read_header(
    data: &[u8],
    range: Range<usize>,
    w: &mut Warnings,
) -> Result<(Jp2Header, Places), Error> {
    // The boxes a header box holds once at most.
    const ONCE: [[u8; 4]; 6] = [IHDR, BPCC, PCLR, CMAP, CDEF, RES];
    let mut h = Jp2Header::default();
    let mut places = Places::default();
    let mut seen = [false; ONCE.len()];
    let mut colour_box = false;
    let mut pos = range.start;
    while let Some(b) = read_box(data, pos, range.end, true)? {
        let invalid = |what| Error::Invalid { what, offset: pos };
        let misplaced = Warning::MisplacedBox {
            kind: b.kind,
            offset: pos,
        };
        if let Some(i) = ONCE.iter().position(|&k| k == b.kind) {
            if seen[i] {
                w.push(misplaced)?;
                pos = b.contents.end;
                continue;
            }
            seen[i] = true;
        }
        // The image header box comes first (I.5.3.1).
        if b.kind == IHDR && pos != range.start {
            w.push(misplaced)?;
        }
        colour_box |= b.kind == COLR;
        let mut r = Reader::new(&data[b.contents.clone()]);
        match b.kind {
            IHDR => {
                places.ihdr = Some(pos);
                h.height = r.u32().ok_or(invalid("JP2 image header"))?;
                h.width = r.u32().ok_or(invalid("JP2 image header"))?;
                h.components = r.u16().ok_or(invalid("JP2 image header"))?;
                // The fields after NC are read where the box holds them.
                h.bits_per_component = r.u8().unwrap_or(0);
                h.compression = r.u8().unwrap_or(0);
                h.colourspace_unknown = r.u8().is_some_and(|v| v != 0);
                h.intellectual_property = r.u8().is_some_and(|v| v != 0);
            }
            BPCC => h.component_bits = r.rest().to_vec(),
            RES => read_resolutions(data, b.contents.clone(), &mut h),
            COLR => {
                // PREC and APPROX are ignored, as T.800 I.5.3.3 says readers
                // do. A reader uses only the first box of method 1 or 2
                // (I.3.3), so damage in a later one is ignored with it.
                let method = r.u8();
                let _precedence = r.u8();
                let _approximation = r.u8();
                let colour = match method {
                    Some(1) => r.u32().map(Colour::Enumerated),
                    Some(2) => Some(Colour::Icc(r.rest().to_vec())),
                    Some(_) => {
                        pos = b.contents.end;
                        continue;
                    }
                    None => None,
                };
                match colour {
                    Some(c) => h.colour.push(c),
                    None if h.colour.is_empty() => {
                        return Err(invalid("JP2 colour specification"));
                    }
                    None => {}
                }
            }
            PCLR => h.palette = Some(read_palette(&mut r).ok_or(invalid("JP2 palette"))?),
            CMAP => {
                places.cmap = Some(pos);
                let mut reserved = false;
                while r.remaining() >= 4 {
                    let component = r.u16().unwrap_or(0);
                    let kind = r.u8().unwrap_or(0);
                    let column = r.u8().unwrap_or(0);
                    // Table I.14 reserves mapping types past 1.
                    reserved |= kind > 1;
                    h.mapping.push(ComponentMapping {
                        component,
                        palette_column: (kind == 1).then_some(column),
                    });
                }
                if reserved {
                    w.push(Warning::InvalidBox {
                        kind: CMAP,
                        offset: pos,
                    })?;
                }
            }
            CDEF => {
                places.cdef = Some(pos);
                let n = r.u16().ok_or(invalid("JP2 channel definition"))?;
                for _ in 0..n {
                    let (Some(channel), Some(kind), Some(association)) =
                        (r.u16(), r.u16(), r.u16())
                    else {
                        return Err(invalid("JP2 channel definition"));
                    };
                    h.channels.push(ChannelDefinition {
                        channel,
                        kind,
                        association,
                    });
                }
            }
            _ => {}
        }
        pos = b.contents.end;
    }
    if !seen[0] {
        w.push(Warning::MissingBox { kind: IHDR })?;
    }
    if !colour_box {
        w.push(Warning::MissingBox { kind: COLR })?;
    }
    Ok((h, places))
}

/// Checks header `h` against the codestream's `siz` and records mismatches
/// in `w`. `places` supplies the box offsets.
///
/// Checks image dimensions and component count against SIZ, component and
/// palette indices in the component mapping, and channel definitions. See
/// T.800 I.5.3.1, I.5.3.5 and I.5.3.6. Channel indices refer to palette-mapped
/// channels when a palette applies, or directly to components otherwise.
pub(crate) fn check_against(
    h: &Jp2Header,
    places: Places,
    siz: &Siz,
    w: &mut Warnings,
) -> Result<(), Error> {
    let size = (siz.x1.saturating_sub(siz.x0), siz.y1.saturating_sub(siz.y0));
    let components = siz.components.len();
    if let Some(offset) = places.ihdr
        && ((h.width, h.height) != size || usize::from(h.components) != components)
    {
        w.push(Warning::InvalidBox { kind: IHDR, offset })?;
    }
    if let Some(offset) = places.cmap
        && h.mapped(components)
            .is_some_and(|mut m| m.any(|c| c.is_err()))
    {
        w.push(Warning::InvalidBox { kind: CMAP, offset })?;
    }
    let channels = h.mapped(components).map_or(components, Iterator::count);
    if let Some(offset) = places.cdef
        && !channels_allowed(&h.channels, channels, colours(h))
    {
        w.push(Warning::InvalidBox { kind: CDEF, offset })?;
    }
    Ok(())
}

/// The colours of the colour space `h` gives, where the decoder knows it.
fn colours(h: &Jp2Header) -> usize {
    crate::colour::Conversion::of(Some(h)).map_or(0, |c| c.colours())
}

/// Checks channel definitions against T.800 I.5.3.6: every channel index
/// must exist, every channel must be defined, and every colour must have
/// an associated colour channel. Distinct channels cannot share a type
/// and association unless either field is unspecified.
fn channels_allowed(defs: &[ChannelDefinition], channels: usize, colours: usize) -> bool {
    let mut defined = vec![false; channels];
    for d in defs {
        match defined.get_mut(usize::from(d.channel)) {
            Some(seen) => *seen = true,
            None => return false,
        }
    }
    let colour = |k: usize| {
        defs.iter()
            .any(|d| d.kind == ChannelDefinition::COLOUR && usize::from(d.association) == k)
    };
    // Repeated definitions of the same channel with the same type and
    // association are allowed; only collisions between channels fail.
    let mut pairs: Vec<_> = defs
        .iter()
        .filter(|d| {
            d.kind != ChannelDefinition::UNSPECIFIED
                && d.association != ChannelDefinition::NO_ASSOCIATION
        })
        .map(|d| (d.kind, d.association, d.channel))
        .collect();
    pairs.sort_unstable();
    defined.iter().all(|&d| d)
        && (1..=colours).all(colour)
        && pairs
            .windows(2)
            .all(|w| (w[0].0, w[0].1) != (w[1].0, w[1].1) || w[0].2 == w[1].2)
}

/// Reads a resolution box's capture and display resolution boxes. They
/// describe the image without changing what is decoded, so a box that
/// does not fit, and what follows it, is ignored.
fn read_resolutions(data: &[u8], range: Range<usize>, h: &mut Jp2Header) {
    let mut pos = range.start;
    while let Ok(Some(b)) = read_box(data, pos, range.end, true) {
        let mut r = Reader::new(&data[b.contents.clone()]);
        let read = |r: &mut Reader<'_>| {
            let (vn, vd, hn, hd) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
            let (ve, he) = (r.u8()? as i8, r.u8()? as i8);
            Some(Resolution {
                vertical_numerator: vn,
                vertical_denominator: vd,
                vertical_exponent: ve,
                horizontal_numerator: hn,
                horizontal_denominator: hd,
                horizontal_exponent: he,
            })
        };
        match b.kind {
            RESC => h.capture_resolution = read(&mut r),
            RESD => h.display_resolution = read(&mut r),
            _ => {}
        }
        pos = b.contents.end;
    }
}

fn read_palette(r: &mut Reader<'_>) -> Option<Palette> {
    let entries = r.u16()?;
    let count = r.u8()?;
    if entries == 0 || entries > 1024 || count == 0 {
        return None;
    }
    let mut columns = Vec::with_capacity(count.into());
    let mut entry_bytes = 0;
    for _ in 0..count {
        let b = r.u8()?;
        let precision = (b & 0x7F) + 1;
        if precision > 38 {
            return None;
        }
        entry_bytes += usize::from(precision).div_ceil(8);
        columns.push((precision, b & 0x80 != 0));
    }
    // The box must hold every value before room is made for them.
    if r.remaining() < usize::from(entries) * entry_bytes {
        return None;
    }
    let mut values = Vec::with_capacity(usize::from(entries) * usize::from(count));
    for _ in 0..entries {
        for &(precision, signed) in &columns {
            let raw = r.bytes(usize::from(precision).div_ceil(8))?;
            // A value lies in the low bits of its bytes (T.800 I.5.3.4).
            let v = raw.iter().fold(0u64, |v, &b| v << 8 | u64::from(b)) & ((1 << precision) - 1);
            let v = if signed && v >> (precision - 1) == 1 {
                v as i64 - (1i64 << precision)
            } else {
                v as i64
            };
            values.push(v);
        }
    }
    Some(Palette {
        entries,
        columns,
        values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mode;

    fn lenient() -> Warnings {
        Warnings::new(Mode::Lenient)
    }

    fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let mut b = ((contents.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(contents);
        b
    }

    fn file(codestream: &[u8]) -> Vec<u8> {
        let mut f = SIGNATURE.to_vec();
        f.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&4u32.to_be_bytes());
        ihdr.extend_from_slice(&8u32.to_be_bytes());
        ihdr.extend_from_slice(&[0, 3, 7, 7, 0, 0]);
        let mut jp2h = boxed(b"ihdr", &ihdr);
        jp2h.extend(boxed(b"colr", &[1, 0, 0, 0, 0, 0, 16]));
        jp2h.extend(boxed(b"cdef", &[0, 1, 0, 2, 0, 1, 0, 0]));
        f.extend(boxed(b"jp2h", &jp2h));
        f.extend(boxed(b"jp2c", codestream));
        f
    }

    #[test]
    fn finds_the_codestream_and_reads_the_header() {
        let f = file(b"\xff\x4f\xff\x51");
        let (range, h, _) = read(&f, &mut lenient()).unwrap();
        assert_eq!(&f[range.clone()], b"\xff\x4f\xff\x51");
        assert_eq!(find_codestream(&f).unwrap(), range);
        assert_eq!((h.width, h.height, h.components), (8, 4, 3));
        assert_eq!(h.colour, vec![Colour::Enumerated(16)]);
        assert_eq!(
            h.channels,
            vec![ChannelDefinition {
                channel: 2,
                kind: 1,
                association: 0
            }]
        );
    }

    #[test]
    fn a_cut_codestream_box_runs_to_the_end() {
        let mut f = file(b"\xff\x4f\xff\x51\x00\x29");
        f.truncate(f.len() - 3);
        let range = find_codestream(&f).unwrap();
        assert_eq!(range.end, f.len());
    }

    #[test]
    fn a_file_without_a_codestream_box_is_truncated() {
        let f = file(b"");
        let cut = &f[..f.len() - 8];
        assert_eq!(find_codestream(cut), Err(Error::Truncated));
        assert_eq!(
            read(&f[..20], &mut lenient()).map(|r| r.0),
            Err(Error::Truncated)
        );
    }

    #[test]
    fn a_file_must_be_jp2_compatible() {
        let codestream = b"\xff\x4f\xff\x51";
        let with_type = |ftyp: &[u8]| {
            let mut f = file(codestream);
            let at = SIGNATURE.len();
            let old = usize::from(f[at + 3]);
            f.splice(at..at + old, boxed(b"ftyp", ftyp));
            f
        };
        for len in [4, 5, 6, 7, 9, 10, 11, 13, 14, 15] {
            let mut payload = b"jp2 \0\0\0\0jp2 ".to_vec();
            payload.resize(len, 0);
            let malformed = with_type(&payload);
            let invalid = Err(Error::Invalid {
                what: "JP2 file type",
                offset: SIGNATURE.len(),
            });
            assert_eq!(read(&malformed, &mut lenient()).map(|r| r.0), invalid);
            assert_eq!(find_codestream(&malformed), invalid);
        }
        let jpx = with_type(b"jpx \0\0\0\0jpx jp2 ");
        assert!(read(&jpx, &mut lenient()).is_ok());
        assert!(find_codestream(&jpx).is_ok());
        let jpx_only = with_type(b"jpx \0\0\0\0jpx jpxb");
        let refused = Err(Error::Unsupported(
            "JPX files that are not JP2 compatible (Part 2)",
        ));
        assert_eq!(read(&jpx_only, &mut lenient()).map(|r| r.0), refused);
        assert_eq!(find_codestream(&jpx_only), refused);
        let mj2 = with_type(b"mjp2\0\0\0\0mjp2");
        let refused = Err(Error::Unsupported("Motion JPEG 2000 files (Part 3)"));
        assert_eq!(read(&mj2, &mut lenient()).map(|r| r.0), refused);
        assert_eq!(find_codestream(&mj2), refused);
        let other = with_type(b"jpm \0\0\0\0jpm ");
        assert!(matches!(
            read(&other, &mut lenient()),
            Err(Error::Unsupported(_))
        ));
        // A prefix that ends before the compatibility list names JP2 is
        // truncated.
        let cut = &jpx[..SIGNATURE.len() + 8 + 10];
        assert_eq!(
            read(cut, &mut lenient()).map(|r| r.0),
            Err(Error::Truncated)
        );
        assert_eq!(find_codestream(cut), Err(Error::Truncated));
    }

    #[test]
    fn damage_inside_a_whole_header_box_is_invalid() {
        let ihdr = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
        let with_header = |jp2h: &[u8]| {
            let mut f = SIGNATURE.to_vec();
            f.extend(boxed(b"jp2h", jp2h));
            f.extend(boxed(b"jp2c", b"\xff\x4f\xff\x51"));
            f
        };
        let invalid = Err(Error::Invalid {
            what: "JP2 box length",
            offset: SIGNATURE.len() + 8 + ihdr.len(),
        });
        for pad in 1..8 {
            let f = with_header(&[&ihdr[..], &vec![0; pad]].concat());
            assert_eq!(
                read(&f, &mut lenient()).map(|r| r.0),
                invalid,
                "{pad} bytes of padding"
            );
        }
        // A box that claims more than the header box holds.
        let mut long = ihdr.clone();
        long[3] += 4;
        let f = with_header(&long);
        assert_eq!(
            read(&f, &mut lenient()).map(|r| r.0),
            Err(Error::Invalid {
                what: "JP2 box length",
                offset: SIGNATURE.len() + 8
            })
        );
    }

    /// A box framed as one larger than 4 GiB is: LBox 1, then the box's
    /// whole length in the 64-bit XLBox.
    fn xl_boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let mut b = 1u32.to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(&((contents.len() + 16) as u64).to_be_bytes());
        b.extend_from_slice(contents);
        b
    }

    #[test]
    fn a_box_may_give_its_length_in_64_bits() {
        let codestream = b"\xff\x4f\xff\x51";
        let ihdr = boxed(b"ihdr", &[0, 0, 0, 4, 0, 0, 0, 8, 0, 3, 7, 7, 0, 0]);
        let mut jp2h = xl_boxed(b"colr", &[1, 0, 0, 0, 0, 0, 16]);
        jp2h.splice(0..0, ihdr);
        let mut f = SIGNATURE.to_vec();
        f.extend(xl_boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
        f.extend(xl_boxed(b"jp2h", &jp2h));
        f.extend(xl_boxed(b"jp2c", codestream));
        // A box after the codestream box, which the contents must not take.
        f.extend(boxed(b"free", &[0; 4]));
        let (range, h, _) = read(&f, &mut lenient()).unwrap();
        assert_eq!(&f[range.clone()], codestream);
        assert_eq!(find_codestream(&f).unwrap(), range);
        assert_eq!((h.width, h.height, h.components), (8, 4, 3));
        assert_eq!(h.colour, vec![Colour::Enumerated(16)]);
        // An XLBox of 16 frames a box with no contents.
        let mut empty = SIGNATURE.to_vec();
        empty.extend(xl_boxed(b"free", b""));
        empty.extend(boxed(b"jp2c", codestream));
        assert_eq!(&empty[find_codestream(&empty).unwrap()], codestream);
        // An XLBox longer than the data is a box cut short.
        let mut cut = SIGNATURE.to_vec();
        cut.extend(xl_boxed(b"jp2c", codestream));
        cut.truncate(cut.len() - 1);
        let range = find_codestream(&cut).unwrap();
        assert_eq!(range, SIGNATURE.len() + 16..cut.len());
    }

    #[test]
    fn a_box_length_under_its_header_is_invalid() {
        let at = SIGNATURE.len();
        let invalid = Err(Error::Invalid {
            what: "JP2 box length",
            offset: at,
        });
        let with_box = |b: Vec<u8>| [&SIGNATURE[..], &b, &boxed(b"jp2c", b"\xff\x4f")].concat();
        // An XLBox shorter than the 16 bytes of the box's header.
        let mut short = xl_boxed(b"free", b"");
        short[15] = 15;
        // LBox 2 to 7, which T.800 I.4 reserves.
        let mut reserved = boxed(b"free", b"");
        reserved[3] = 5;
        for (f, name) in [
            (with_box(short), "XLBox 15"),
            (with_box(reserved), "LBox 5"),
        ] {
            assert_eq!(read(&f, &mut lenient()).map(|r| r.0), invalid, "{name}");
            assert_eq!(find_codestream(&f), invalid, "{name}");
        }
        // Data that ends inside the XLBox is a prefix of a longer file.
        let f = &with_box(xl_boxed(b"free", b""))[..at + 12];
        assert_eq!(read(f, &mut lenient()).map(|r| r.0), Err(Error::Truncated));
        assert_eq!(find_codestream(f), Err(Error::Truncated));
        // Inside a whole header box, the same cut XLBox is invalid.
        let mut jp2h = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
        let inner = jp2h.len();
        jp2h.extend_from_slice(&xl_boxed(b"free", b"")[..12]);
        let f = [&SIGNATURE[..], &boxed(b"jp2h", &jp2h), &boxed(b"jp2c", b"")].concat();
        assert_eq!(
            read(&f, &mut lenient()).map(|r| r.0),
            Err(Error::Invalid {
                what: "JP2 box length",
                offset: at + 8 + inner,
            })
        );
    }

    #[test]
    fn header_boxes_too_short_for_their_fields_are_invalid() {
        // Where with_header_boxes puts the first box after the image
        // header: past the signature, the file type box, the header box's
        // own header and the image header box.
        let after_ihdr = SIGNATURE.len() + 20 + 8 + 22;
        let invalid = |what| {
            Err(Error::Invalid {
                what,
                offset: after_ihdr,
            })
        };
        for (cdef, name) in [
            (&[0][..], "no count"),
            (&[0, 1, 0, 0, 0, 0][..], "a cut channel"),
        ] {
            let f = with_header_boxes(&[boxed(b"cdef", cdef)]);
            assert_eq!(
                read(&f, &mut lenient()).map(|r| r.0),
                invalid("JP2 channel definition"),
                "{name}"
            );
        }
        // An image header box without the whole of its NC field.
        let mut f = with_header_boxes(&[]);
        let ihdr = SIGNATURE.len() + 20 + 8;
        let jp2h = ihdr - 8;
        f.drain(ihdr + 8 + 9..ihdr + 22);
        f[ihdr + 3] -= 5;
        f[jp2h + 3] -= 5;
        assert_eq!(
            read(&f, &mut lenient()).map(|r| r.0),
            Err(Error::Invalid {
                what: "JP2 image header",
                offset: ihdr,
            })
        );
        // A file type box too short to hold its minor version.
        let mut f = SIGNATURE.to_vec();
        f.extend(boxed(b"ftyp", b"jpx \0\0"));
        f.extend(boxed(b"jp2c", b"\xff\x4f\xff\x51"));
        let invalid = Err(Error::Invalid {
            what: "JP2 file type",
            offset: SIGNATURE.len(),
        });
        assert_eq!(read(&f, &mut lenient()).map(|r| r.0), invalid);
        assert_eq!(find_codestream(&f), invalid);
    }

    #[test]
    fn a_whole_file_without_a_codestream_box_is_invalid() {
        let ihdr = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
        let mut f = SIGNATURE.to_vec();
        f.extend(boxed(b"jp2h", &ihdr));
        // The last box runs to the end of the file, so the file is whole.
        let mut whole = f.clone();
        whole.extend_from_slice(b"\0\0\0\0free\0\0\0\0");
        let invalid = Err(Error::Invalid {
            what: "JP2 file without a codestream box",
            offset: 0,
        });
        assert_eq!(read(&whole, &mut lenient()).map(|r| r.0), invalid);
        assert_eq!(find_codestream(&whole), invalid);
        // A file that ends between boxes may be a prefix of a longer one.
        f.extend(boxed(b"free", &[0; 4]));
        assert_eq!(read(&f, &mut lenient()).map(|r| r.0), Err(Error::Truncated));
        assert_eq!(find_codestream(&f), Err(Error::Truncated));
    }

    /// A file with `boxes` in its header box after its image header box.
    fn with_header_boxes(boxes: &[Vec<u8>]) -> Vec<u8> {
        let mut f = SIGNATURE.to_vec();
        f.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
        let mut jp2h = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 3, 7, 7, 0, 0]);
        for b in boxes {
            jp2h.extend_from_slice(b);
        }
        f.extend(boxed(b"jp2h", &jp2h));
        f.extend(boxed(b"jp2c", b"\xff\x4f\xff\x51"));
        f
    }

    #[test]
    fn only_the_first_colour_specification_must_be_whole() {
        // A reader uses the first colour specification box and ignores the
        // rest (T.800 I.3.3), so damage in a later one is no error.
        let f = with_header_boxes(&[
            boxed(b"colr", &[1, 0, 0, 0, 0, 0, 18]),
            boxed(b"colr", &[1, 0, 0, 0, 16]),
            boxed(b"colr", &[2, 0, 0]),
        ]);
        let (_, h, _) = read(&f, &mut lenient()).unwrap();
        assert_eq!(h.colour[0], Colour::Enumerated(18));
        assert_eq!(h.colour.len(), 2);
        // A box of another method is ignored whole, wherever it lies.
        let f = with_header_boxes(&[
            boxed(b"colr", &[3, 0, 0]),
            boxed(b"colr", &[1, 1, 1, 0, 0, 0, 17]),
        ]);
        assert_eq!(
            read(&f, &mut lenient()).unwrap().1.colour,
            vec![Colour::Enumerated(17)]
        );
        // The first is still read whole.
        let f = with_header_boxes(&[boxed(b"colr", &[1, 0, 0, 0, 16])]);
        assert!(matches!(
            read(&f, &mut lenient()),
            Err(Error::Invalid {
                what: "JP2 colour specification",
                ..
            })
        ));
    }

    #[test]
    fn the_image_header_bits_and_resolutions_are_read() {
        let mut f = SIGNATURE.to_vec();
        f.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
        let ihdr = [0, 0, 0, 8, 0, 0, 0, 8, 0, 2, 0xFF, 7, 1, 1];
        let mut jp2h = boxed(b"ihdr", &ihdr);
        jp2h.extend(boxed(b"bpcc", &[0x07, 0x8B]));
        jp2h.extend(boxed(b"colr", &[1, 0, 0, 0, 0, 0, 17]));
        let resc = [0, 3, 0, 1, 0, 0x0B, 0, 2, 0x02, 0xFE];
        let resd = [0x0E, 0xC4, 0, 1, 0x0E, 0xC4, 0, 0, 0, 0];
        let mut res = boxed(b"resc", &resc);
        res.extend(boxed(b"resd", &resd));
        jp2h.extend(boxed(b"res ", &res));
        f.extend(boxed(b"jp2h", &jp2h));
        f.extend(boxed(b"jp2c", b"\xff\x4f\xff\x51"));
        let (_, h, _) = read(&f, &mut lenient()).unwrap();
        assert_eq!((h.bits_per_component, h.compression), (0xFF, 7));
        assert!(h.colourspace_unknown && h.intellectual_property);
        assert_eq!(h.component_bits, vec![0x07, 0x8B]);
        let capture = h.capture_resolution.unwrap();
        assert_eq!(
            (
                capture.vertical_numerator,
                capture.vertical_denominator,
                capture.vertical_exponent
            ),
            (3, 1, 2)
        );
        assert_eq!(capture.vertical(), Some(300.0));
        assert_eq!(capture.horizontal(), Some(0.055));
        let display = h.display_resolution.unwrap();
        assert_eq!(display.vertical(), Some(3780.0));
        // A denominator of zero gives no resolution.
        assert_eq!(display.horizontal(), None);
    }

    #[test]
    fn palettes_sign_extend_their_columns() {
        let bytes = [0, 2, 2, 0x87, 0x03, 0x05, 0x00, 0xFF, 0x0F];
        let p = read_palette(&mut Reader::new(&bytes)).unwrap();
        assert_eq!(p.columns, vec![(8, true), (4, false)]);
        assert_eq!(p.values, vec![5, 0, -1, 15]);
    }

    #[test]
    fn palette_values_keep_only_their_columns_bits() {
        // Columns of 5 bits unsigned, 4 bits signed and 31 bits unsigned,
        // each value with every bit of its bytes set above its own.
        let mut bytes = vec![0, 1, 3, 0x04, 0x83, 0x1E];
        bytes.extend_from_slice(&[0xFF, 0xF8, 0xFF, 0xFF, 0xFF, 0xFF]);
        let p = read_palette(&mut Reader::new(&bytes)).unwrap();
        assert_eq!(p.values, vec![31, -8, 0x7FFF_FFFF]);
    }
}
