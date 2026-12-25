//! JP2 boxes around a codestream. See T.800 Annex I.
//!
//! The decoder checks the first file type box, wherever it lies (one that
//! does not follow the signature is warned of), for the JP2 or JPH brand,
//! as its own or among those it is compatible with. It reads colour and
//! channel metadata from the header box and decodes the first contiguous
//! codestream box. It skips other boxes.

use std::ops::Range;

use super::reader::Reader;
use super::segments::{Component, RSIZ_HT, Siz};
use crate::error::Warnings;
use crate::{Error, Mode, Warning};

/// The first twelve bytes of every JP2 file: its signature box.
pub(crate) const SIGNATURE: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";

const FTYP: [u8; 4] = *b"ftyp";
const JP2H: [u8; 4] = *b"jp2h";
const JP2C: [u8; 4] = *b"jp2c";
/// The signature box's type.
const JP: [u8; 4] = *b"jP  ";
const IHDR: [u8; 4] = *b"ihdr";
const COLR: [u8; 4] = *b"colr";
const PCLR: [u8; 4] = *b"pclr";
const CMAP: [u8; 4] = *b"cmap";
const CDEF: [u8; 4] = *b"cdef";
const BPCC: [u8; 4] = *b"bpcc";
const RES: [u8; 4] = *b"res ";
const RESC: [u8; 4] = *b"resc";
const RESD: [u8; 4] = *b"resd";
/// The intellectual property box's type (I.6).
const JP2I: [u8; 4] = *b"jp2i";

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
    /// The bits per component the image header box gives (BPC).
    ///
    /// It is the components' precision less 1 in the low seven bits, with the
    /// high bit set where they are signed, or 255 where the components differ
    /// and [`component_bits`](Self::component_bits) gives each one's.
    pub bits_per_component: u8,
    /// The compression type the image header box gives (C): 7, the only
    /// value T.800 defines.
    pub compression: u8,
    /// Whether the image header box says the colour space is unknown (UnkC).
    ///
    /// An image transcoded from a format that did not say its colour space is
    /// one such. The colour specification is still to be applied as if it
    /// were right (T.800 I.5.3.1).
    pub colourspace_unknown: bool,
    /// Whether the image header box says the file holds intellectual
    /// property rights information (IPR).
    pub intellectual_property: bool,
    /// Each component's bits, as the bits per component box gives them.
    ///
    /// They are in codestream order and in the form of
    /// [`bits_per_component`](Self::bits_per_component), and empty where the
    /// file has no such box.
    pub component_bits: Vec<u8>,
    /// The grid resolution at which the image was captured.
    ///
    /// `None` where the file has no capture resolution box.
    pub capture_resolution: Option<Resolution>,
    /// The grid resolution at which the image is meant to be displayed.
    ///
    /// `None` where the file has no default display resolution box.
    pub display_resolution: Option<Resolution>,
    /// The colour specification boxes of the methods the reader knows, in
    /// file order: 1 and 2, and in a JPH file 3 and 5 too (T.814 Table
    /// D.1).
    ///
    /// A JP2 reader uses the first and ignores the rest (T.800 I.3.3), as
    /// [`DecodeRequest::srgb`](crate::DecodeRequest::srgb) does: a later box
    /// that is cut short is left out rather than failing the parse. Boxes of
    /// other methods are ignored whole, as I.5.3.3 says, and the precedence
    /// and approximation fields of every box are ignored.
    pub colour: Vec<Colour>,
    /// Whether the file is a JPH file (T.814 Annex D), around an HTJ2K
    /// codestream.
    ///
    /// Its file type box then names the JPH brand. Such a file's colour
    /// specifications may also be of methods 3 and 5, and it need hold none
    /// where it says its colour space is unknown.
    pub jph: bool,
    /// The palette, where the file has one.
    pub palette: Option<Palette>,
    /// How the output channels map to components and palette columns.
    ///
    /// Empty where the file has no component mapping box.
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
    /// An ICC profile, its bytes as the file holds them.
    ///
    /// A JP2 file holds a restricted one (method 2), and a JPH file any input
    /// profile (method 3, T.814 D.4.2). The two are not told apart: a
    /// profile is written as method 2 ([`Jp2::colour`](crate::jp2::Jp2::colour)),
    /// and an encode refuses one outside the restricted set, a JPH file's
    /// of another class among them.
    Icc(Vec<u8>),
    /// A JPH file's parameterised colour space (method 5, T.814 D.4.3).
    ///
    /// Its fields are the code points of Rec. ITU-T H.273.
    Parameterised {
        /// ColourPrimaries: 1 is Rec. ITU-R BT.709's, which sRGB shares.
        primaries: u16,
        /// TransferCharacteristics: 13 is sRGB's.
        transfer: u16,
        /// MatrixCoefficients: 0 is the identity, for RGB.
        matrix: u16,
        /// VideoFullRangeFlag: whether samples take their whole range.
        full_range: bool,
    },
}

impl Colour {
    /// sRGB (IEC 61966-2-1), enumerated colour space 16.
    pub const SRGB: Self = Self::Enumerated(16);
    /// Greyscale with sRGB's tone curve, enumerated colour space 17.
    pub const GREYSCALE: Self = Self::Enumerated(17);
    /// sYCC (IEC 61966-2-1 Amd. 1), enumerated colour space 18.
    pub const SYCC: Self = Self::Enumerated(18);
}

/// A capture or default display resolution box (T.800 I.5.3.7).
///
/// It gives each axis's grid resolution as a numerator, a denominator and a
/// power of ten: (N / D) * 10^E reference grid points per metre.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// A resolution of `vertical` and `horizontal`.
    ///
    /// Each is a numerator, a denominator and a power of ten.
    #[must_use]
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

    /// The vertical resolution in reference grid points per metre.
    ///
    /// `None` where its denominator is 0.
    #[must_use]
    pub fn vertical(&self) -> Option<f64> {
        per_metre(
            self.vertical_numerator,
            self.vertical_denominator,
            self.vertical_exponent,
        )
    }

    /// The horizontal resolution in reference grid points per metre.
    ///
    /// `None` where its denominator is 0.
    #[must_use]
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
    /// The values, entry by entry, `entries * columns.len()` of them.
    ///
    /// Each is read from the low bits of its bytes, as many as its column's
    /// precision (the bits above are ignored), and sign-extended where the
    /// column is signed, so it lies in its column's range.
    pub values: Vec<i64>,
}

impl Palette {
    /// A palette of `columns`, holding `values` entry by entry.
    ///
    /// Each column is a precision of 1 to 38 bits and whether it is signed.
    /// The palette has as many entries as `values` has whole rows of columns.
    #[must_use]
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
    /// The palette the component mapping looks channels up in: a palette
    /// box with a component mapping box, as T.800 I.5.3.4 and I.5.3.5 have
    /// them come. Either alone is ignored.
    fn mapping_palette(&self) -> Option<&Palette> {
        self.palette.as_ref().filter(|_| !self.mapping.is_empty())
    }

    /// Whether the image's channels are other than its components as
    /// decoded, in their order: a palette maps them, or channel
    /// definitions say what each is (T.800 I.5.3.4 to I.5.3.6). Every
    /// decode that asks goes by this one rule, as the mapping does.
    pub(crate) fn remaps(&self) -> bool {
        self.mapping_palette().is_some() || !self.channels.is_empty()
    }

    /// How many channels the image has, of a codestream of `components`
    /// components: as many as the component mapping makes where a palette
    /// maps them (T.800 I.5.3.5), else the components.
    pub(crate) fn channel_count(&self, components: usize) -> usize {
        self.mapped(components).map_or(components, Iterator::count)
    }

    /// Which of a codestream's `components` components the component
    /// mapping looks up in the palette, whose samples are so indices
    /// (T.800 I.5.3.5), each true where it does; empty where no palette
    /// maps them.
    pub(crate) fn indexed(&self, components: usize) -> Vec<bool> {
        let Some(channels) = self.mapped(components) else {
            return Vec::new();
        };
        let mut indexed = vec![false; components];
        for c in channels.flatten() {
            indexed[c.component] |= c.column.is_some();
        }
        indexed
    }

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
        let palette = self.mapping_palette()?;
        // The header keeps no box's offset, so no segment is named.
        let bad = |what| Error::Invalid { what, offset: 0 };
        Some(self.mapping.iter().map(move |m| {
            step();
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

#[cfg(test)]
thread_local! {
    /// The component mapping entries and channel descriptions the header's
    /// checks have looked at on this thread.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts a look at a mapping entry or a channel description, for tests
/// that hold a parse's work linear in a header's boxes.
fn step() {
    #[cfg(test)]
    STEPS.with(|s| s.set(s.get() + 1));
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    #[must_use]
    pub fn direct(component: u16) -> Self {
        Self {
            component,
            palette_column: None,
        }
    }

    /// A channel that is column `column` of the palette, indexed by
    /// codestream component `component`.
    #[must_use]
    pub fn palette(component: u16, column: u8) -> Self {
        Self {
            component,
            palette_column: Some(column),
        }
    }
}

/// One entry of a channel definition box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// The kind of a JPH file's channel whose colour the application defines.
    ///
    /// Its association names that colour (T.814 D.6.3).
    pub const APPLICATION: u16 = 3;
    /// The kind of a channel whose kind is not specified.
    pub const UNSPECIFIED: u16 = 65535;
    /// The association of a channel with the whole image.
    pub const WHOLE_IMAGE: u16 = 0;
    /// The association of a channel with no colour.
    pub const NO_ASSOCIATION: u16 = 65535;

    /// Channel `channel`, of `kind`, associated with colour `association`
    /// (1-based), the whole image or none.
    #[must_use]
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

/// What a file type box says of its file.
struct FileType {
    /// Whether the file is a JPH file.
    jph: bool,
    /// Whether the box lists what its brand names: a JP2 file "shall
    /// contain the value 'jp2\040' in one of the CLi fields" (T.800
    /// I.5.2), and a JPH file's "One CLi field shall be equal to the value
    /// 'jph\040'" (T.814 D.3), which a JP2 file, its brand T.800's, does
    /// not hold. True of a box the data cuts short, whose list may go on,
    /// and of a file of another brand, which only says what reads it.
    listed: bool,
    /// Whether the compatibility list holds "J2P0", and "J2P1": the
    /// first codestream "is restricted as described for Profile-0 [or
    /// Profile-1] from Table A.45" (T.800 I.5.2).
    profiles: [bool; 2],
}

/// Checks a file type box: a JP2 reader reads a file that names JP2 as its
/// brand or among the brands it is compatible with (T.800 I.5.2), and a
/// JPH file is one that so names JPH (T.814 D.3).
fn check_file_type(data: &[u8], pos: usize, b: &JBox) -> Result<FileType, Error> {
    const JP2: &[u8; 4] = b"jp2 ";
    const JPH: &[u8; 4] = b"jph ";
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
    let listed = b.cut
        || match brand {
            Some(JP2) => compatible.contains(JP2) && !compatible.contains(JPH),
            Some(JPH) => compatible.contains(JPH),
            _ => true,
        };
    let profiles = [compatible.contains(b"J2P0"), compatible.contains(b"J2P1")];
    let jph = brand == Some(JPH) || compatible.contains(JPH);
    if jph || brand == Some(JP2) || compatible.contains(JP2) {
        return Ok(FileType {
            jph,
            listed,
            profiles,
        });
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
        _ => Err(Error::Unsupported(
            "JPEG 2000 file formats other than JP2 and JPH",
        )),
    }
}

/// Where the first contiguous codestream box's contents lie, and whether
/// the box is whole (it ends where its own length says, within the data),
/// without allocating: for a probe.
pub(crate) fn find_codestream_box(data: &[u8]) -> Result<(Range<usize>, bool), Error> {
    let mut pos = SIGNATURE.len();
    let mut whole = false;
    let mut file_type = false;
    while let Some(b) = read_box(data, pos, data.len(), false)? {
        if b.kind == FTYP && !file_type {
            check_file_type(data, pos, &b)?;
            file_type = true;
        }
        if b.kind == JP2C {
            let whole = !b.cut && !b.to_end;
            return Ok((b.contents, whole));
        }
        if b.cut {
            break;
        }
        whole = b.to_end;
        pos = b.contents.end;
    }
    Err(no_codestream(whole))
}

/// Where the first contiguous codestream box's contents lie.
#[cfg(test)]
pub(crate) fn find_codestream(data: &[u8]) -> Result<Range<usize>, Error> {
    find_codestream_box(data).map(|(contents, _)| contents)
}

/// Where the image header, bits per component, colour specification,
/// component mapping, channel definition and codestream boxes a file was
/// read from start, for [`check_against`] once the codestream's SIZ is
/// read; and whether the codestream box is whole.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Places {
    ihdr: Option<usize>,
    /// Whether the image header box is the 22 bytes I.5.3.1 gives it, with
    /// C 7 and UnkC and IPR each 0 or 1 (Table I.5): its fields that
    /// [`check_against`] has no SIZ field to compare with.
    ihdr_fields: bool,
    bpcc: Option<usize>,
    /// The colour specification box a reader uses, the first it reads.
    colr: Option<usize>,
    cmap: Option<usize>,
    cdef: Option<usize>,
    /// Whether the codestream box ends where its own length says, within
    /// the data: a longer prefix of the file then brings the codestream
    /// nothing more, and what follows the box is not its data.
    codestream_whole: bool,
    /// Where the codestream box starts.
    jp2c: usize,
    /// Where the file type box a reader checks starts, and the profiles
    /// its compatibility list names ([`FileType::profiles`]).
    ftyp: Option<(usize, [bool; 2])>,
}

impl Places {
    /// Whether the codestream box is whole.
    pub(crate) fn codestream_whole(&self) -> bool {
        self.codestream_whole
    }
}

/// Reads a JP2 file's header box and finds its codestream, recording in
/// `w` each box that is missing or out of place (T.800 I.2.2 and I.5).
pub(crate) fn read(
    data: &[u8],
    w: &mut Warnings,
) -> Result<(Range<usize>, Jp2Header, Places), Error> {
    let mut header = None;
    let mut file_type = false;
    let mut ftyp = None;
    let mut jph = false;
    let mut rights = false;
    let mut pos = SIGNATURE.len();
    let mut whole = false;
    while let Some(b) = read_box(data, pos, data.len(), false)? {
        // "All files shall contain one and only one JPEG 2000 Signature
        // box" (I.5.1), the first: another is read past.
        if b.kind == JP {
            w.push(Warning::MisplacedBox {
                kind: JP,
                offset: pos,
            })?;
        }
        rights |= b.kind == JP2I;
        if b.kind == FTYP {
            if !file_type {
                let checked = check_file_type(data, pos, &b)?;
                jph = checked.jph;
                ftyp = Some((pos, checked.profiles));
                if !checked.listed {
                    w.push(Warning::InvalidBox {
                        kind: FTYP,
                        offset: pos,
                    })?;
                }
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
            let (header, mut places) = match header {
                Some(h) => h,
                None => header_after(data, &b, jph, w)?,
            };
            places.codestream_whole = !b.cut && !b.to_end;
            places.jp2c = pos;
            places.ftyp = ftyp;
            if w.mode() == Mode::Strict {
                check_after(data, &b, rights, &header, places, w)?;
            }
            return Ok((b.contents, header, places));
        }
        if b.kind == JP2H && !b.cut {
            if header.is_some() {
                w.push(Warning::MisplacedBox {
                    kind: JP2H,
                    offset: pos,
                })?;
            } else {
                header = Some(read_header(data, b.contents.clone(), jph, b.to_end, w)?);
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

/// Reads the contents `jp2h` of a header box a writer made, of a JPH file
/// where `jph`, around a codestream of `siz`, as a strict parse reads
/// a file's: the header it reads, or the warning strict mode fails on.
/// The writer holds what it writes to the reader's rules this way, so
/// that the two hold a header to one set of them.
pub(crate) fn read_written(jp2h: &[u8], jph: bool, siz: &Siz) -> Result<Jp2Header, Error> {
    let mut w = Warnings::new(Mode::Strict);
    let (h, places) = read_header(jp2h, 0..jp2h.len(), jph, false, &mut w)?;
    check_against(&h, places, siz, &mut w)?;
    Ok(h)
}

/// The header of a file whose codestream box `cs` comes before any header
/// box: the first header box after it, read all the same, or where the
/// data holds none, an empty header.
fn header_after(
    data: &[u8],
    cs: &JBox,
    jph: bool,
    w: &mut Warnings,
) -> Result<(Jp2Header, Places), Error> {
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
            return match read_header(data, b.contents, jph, b.to_end, w) {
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

/// Holds what follows the codestream box `cs` to I.2.2, and the image
/// header's IPR field to the file's intellectual property boxes: for a
/// strict parse alone, as a decode needs neither. `rights` says whether a
/// box before `cs` is one; `h` and `places` are what the header box gave.
///
/// "All information contained within a JP2 file shall be in the box
/// format", and "the last byte of the last box shall be the last byte of
/// the file" (I.2.2): after a whole codestream box the data holds whole
/// boxes, the first that is not, or bytes too few for a box's header, is
/// `InvalidBox` (its type as far as the data holds it). IPR 0 says "the
/// file does not contain an IPR box", and 1 that it does (I.5.3.1): one
/// that says otherwise of the boxes at the top level is `InvalidBox` of
/// the image header box. A file that ends inside its codestream box may
/// hold such a box past the data, so its IPR 1 is not held.
fn check_after(
    data: &[u8],
    cs: &JBox,
    mut rights: bool,
    h: &Jp2Header,
    places: Places,
    w: &mut Warnings,
) -> Result<(), Error> {
    let mut pos = cs.contents.end;
    let mut more = !cs.cut && !cs.to_end;
    while more {
        match read_box(data, pos, data.len(), true) {
            Ok(Some(b)) => {
                rights |= b.kind == JP2I;
                more = !b.to_end;
                pos = b.contents.end;
            }
            Ok(None) => more = false,
            Err(_) => {
                let mut kind = [0; 4];
                let held = data.get(pos + 4..).unwrap_or_default();
                let n = held.len().min(4);
                kind[..n].copy_from_slice(&held[..n]);
                return w.push(Warning::InvalidBox { kind, offset: pos });
            }
        }
    }
    if let Some(offset) = places.ihdr
        && h.intellectual_property != rights
        && (rights || !cs.cut)
    {
        w.push(Warning::InvalidBox { kind: IHDR, offset })?;
    }
    Ok(())
}

/// Reads a header box, of a JPH file where `jph`, that runs to the end of
/// the file where `to_end`, recording in `w` the boxes it must hold and
/// lacks, and those out of place, and noting where the boxes
/// [`check_against`] checks start.
fn read_header(
    data: &[u8],
    range: Range<usize>,
    jph: bool,
    to_end: bool,
    w: &mut Warnings,
) -> Result<(Jp2Header, Places), Error> {
    // The boxes a header box holds once at most.
    const ONCE: [[u8; 4]; 6] = [IHDR, BPCC, PCLR, CMAP, CDEF, RES];
    let mut h = Jp2Header {
        jph,
        ..Jp2Header::default()
    };
    let mut places = Places::default();
    let mut seen = [false; ONCE.len()];
    let mut colour_box = false;
    // Whether a box other than a colour specification box has followed
    // one, and where the first holds a restricted ICC profile (method 2).
    let mut colours_ended = false;
    let mut restricted = None;
    let mut pos = range.start;
    while let Some(b) = read_box(data, pos, range.end, true)? {
        let invalid = |what| Error::Invalid { what, offset: pos };
        let misplaced = Warning::MisplacedBox {
            kind: b.kind,
            offset: pos,
        };
        // "If a box of length 0 is contained within another box (its
        // superbox), then the length of that superbox shall also be 0"
        // (I.4). Such a box is read to the end of the header box.
        if b.to_end && !to_end {
            w.push(Warning::InvalidBox {
                kind: b.kind,
                offset: pos,
            })?;
        }
        // "All Colour Specification boxes shall be contiguous within the
        // JP2 Header box" (I.5.3).
        if b.kind == COLR && colours_ended {
            w.push(misplaced.clone())?;
        }
        colours_ended |= colour_box && b.kind != COLR;
        let first_colour = b.kind == COLR && !colour_box;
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
                let [bpc, c, unknown, ipr] = [r.u8(), r.u8(), r.u8(), r.u8()];
                h.bits_per_component = bpc.unwrap_or(0);
                h.compression = c.unwrap_or(0);
                h.colourspace_unknown = unknown.is_some_and(|v| v != 0);
                h.intellectual_property = ipr.is_some_and(|v| v != 0);
                let flag = |v: Option<u8>| v.is_some_and(|v| v <= 1);
                places.ihdr_fields =
                    b.contents.end - pos == 22 && c == Some(7) && flag(unknown) && flag(ipr);
            }
            BPCC => {
                places.bpcc = Some(pos);
                h.component_bits = r.rest().to_vec();
            }
            RES => read_resolutions(data, pos, &b, &mut h, w)?,
            COLR => {
                // PREC and APPROX are ignored, as T.800 I.5.3.3 says readers
                // do, but a box of a method read holds them. A reader uses
                // only the first box of method 1 or 2 (I.3.3), so damage
                // in a later one is ignored with it.
                let method = r.u8();
                let held = r.u8().and(r.u8()).is_some();
                // "The first method found in the file ... shall be one of
                // the methods as defined and restricted in this
                // Recommendation" (I.3.3): 1 or 2 (Table I.9), and in a
                // JPH file 3 or 5 too (T.814 Table D.1). A reader passes
                // over a box of another, as I.5.3.3 has it.
                let known = matches!(method, Some(1 | 2)) || jph && matches!(method, Some(3 | 5));
                if first_colour && method.is_some() && !known {
                    w.push(Warning::InvalidBox {
                        kind: COLR,
                        offset: pos,
                    })?;
                }
                let colour = match method {
                    Some(1 | 2) | None if !held => None,
                    Some(3 | 5) if jph && !held => None,
                    Some(1) => r.u32().map(Colour::Enumerated),
                    Some(2) => Some(Colour::Icc(r.rest().to_vec())),
                    // A JPH file's own methods (T.814 Table D.1).
                    Some(3) if jph => Some(Colour::Icc(r.rest().to_vec())),
                    Some(5) if jph => (|| {
                        Some(Colour::Parameterised {
                            primaries: r.u16()?,
                            transfer: r.u16()?,
                            matrix: r.u16()?,
                            full_range: r.u8()? & 0x80 != 0,
                        })
                    })(),
                    Some(_) => {
                        pos = b.contents.end;
                        continue;
                    }
                    None => None,
                };
                match colour {
                    Some(c) => {
                        if h.colour.is_empty() {
                            places.colr = Some(pos);
                        }
                        // The first box as its method restricts it: an
                        // enumerated space of Table I.10's three
                        // (I.5.3.3), EnumCS the box's last field (Table
                        // I.9), and H.273's code points VIDFRNG's byte
                        // last (T.814 Table D.3). A restricted profile's
                        // class is checked once the box is read.
                        let restricted_as_laid_out = match c {
                            Colour::Enumerated(space) => {
                                (16..=18).contains(&space) && r.remaining() == 0
                            }
                            Colour::Parameterised { .. } => r.remaining() == 0,
                            Colour::Icc(_) => true,
                        };
                        if first_colour && !restricted_as_laid_out {
                            w.push(Warning::InvalidBox {
                                kind: COLR,
                                offset: pos,
                            })?;
                        }
                        if first_colour && method == Some(2) {
                            restricted = Some(pos);
                        }
                        h.colour.push(c);
                    }
                    None if h.colour.is_empty() => {
                        return Err(invalid("JP2 colour specification"));
                    }
                    None => {}
                }
            }
            PCLR => {
                let (palette, laid_out) = read_palette(&mut r).ok_or(invalid("JP2 palette"))?;
                h.palette = Some(palette);
                if !laid_out {
                    w.push(Warning::InvalidBox {
                        kind: PCLR,
                        offset: pos,
                    })?;
                }
            }
            CMAP => {
                places.cmap = Some(pos);
                // Whole entries of four bytes, the number of channels "determined
                // by the length of the box" (I.5.3.5); a tail is not read. A
                // box of none makes no channel, and so none for a colour.
                let mut bad = r.remaining() == 0 || !r.remaining().is_multiple_of(4);
                while r.remaining() >= 4 {
                    let component = r.u16().unwrap_or(0);
                    let kind = r.u8().unwrap_or(0);
                    let column = r.u8().unwrap_or(0);
                    // Table I.14 reserves mapping types past 1, and PCOL
                    // "shall be 0" where MTYP is 0 (I.5.3.5).
                    bad |= kind > 1 || kind == 0 && column != 0;
                    h.mapping.push(ComponentMapping {
                        component,
                        palette_column: (kind == 1).then_some(column),
                    });
                }
                if bad {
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
                // N is 1 to 65535, and the box holds its N descriptions
                // alone (Table I.19).
                if n == 0 || r.remaining() != 0 {
                    w.push(Warning::InvalidBox {
                        kind: CDEF,
                        offset: pos,
                    })?;
                }
            }
            _ => {}
        }
        pos = b.contents.end;
    }
    // "If the JP2 Header box does not contain a Colour Specification box
    // ... no Typi field shall be equal to 0" (T.814 D.2): a JPH file's
    // colour channels need a colour space.
    if let Some(offset) = places.cdef
        && jph
        && !colour_box
        && h.channels
            .iter()
            .any(|d| d.kind == ChannelDefinition::COLOUR)
    {
        w.push(Warning::InvalidBox { kind: CDEF, offset })?;
    }
    if !seen[0] {
        w.push(Warning::MissingBox { kind: IHDR })?;
    }
    // A JPH file that says its colour space is unknown need not specify
    // one (T.814 D.2).
    if !(colour_box || jph && h.colourspace_unknown) {
        w.push(Warning::MissingBox { kind: COLR })?;
    }
    // A restricted profile "shall conform to either the Monochrome Input,
    // the Three-Component Matrix-Based Input profile class, the
    // Monochrome Display or the Three-Component Matrix-Based Display class
    // and contain all the required tags specified therein" (Table I.9).
    // Reading the profile takes its curves' tables, which a lenient parse,
    // whose decode does not depend on it, leaves to an sRGB decode.
    if w.mode() == Mode::Strict
        && let Some(offset) = restricted
        && let Some(Colour::Icc(profile)) = h.colour.first()
        && !crate::colour::restricted_profile(profile)
    {
        w.push(Warning::InvalidBox { kind: COLR, offset })?;
    }
    // A palette box and a component mapping box come together, or neither
    // comes (I.5.3.4, I.5.3.5). Either alone is ignored.
    if h.palette.is_some() && places.cmap.is_none() {
        w.push(Warning::MissingBox { kind: CMAP })?;
    }
    if let Some(offset) = places.cmap
        && h.palette.is_none()
    {
        w.push(Warning::InvalidBox { kind: CMAP, offset })?;
    }
    Ok((h, places))
}

/// Checks header `h` against the codestream's `siz` and records mismatches
/// in `w`. `places` supplies the box offsets.
///
/// Checks the image header's dimensions, component count and bits per
/// component, and the bits per component box, against SIZ, component and
/// palette indices in the component mapping, and channel definitions. See
/// T.800 I.5.3.1, I.5.3.2, I.5.3.5 and I.5.3.6. Channel indices refer to
/// palette-mapped channels when a palette applies, or directly to
/// components otherwise.
pub(crate) fn check_against(
    h: &Jp2Header,
    places: Places,
    siz: &Siz,
    w: &mut Warnings,
) -> Result<(), Error> {
    let size = (siz.x1.saturating_sub(siz.x0), siz.y1.saturating_sub(siz.y0));
    let components = siz.components.len();
    // A JPH file's codestream box "shall contains a valid and complete
    // HTJ2K codestream" (T.814 D.5), whose Rsiz sets bit 14 (A.2).
    if h.jph && siz.rsiz & RSIZ_HT == 0 {
        w.push(Warning::InvalidBox {
            kind: JP2C,
            offset: places.jp2c,
        })?;
    }
    // "J2P0" in the compatibility list says the codestream "is restricted
    // as described for Profile-0 from Table A.45", and "J2P1" for
    // Profile-1 (I.5.2), whose first restriction is Rsiz 1, or 2. A
    // codestream of Profile 0 keeps to every other restriction of Profile
    // 1, so it is taken for J2P1 too. The rest of the profile's
    // restrictions are held where Rsiz declares it.
    if let Some((offset, [zero, one])) = places.ftyp
        && (zero && siz.rsiz != 1 || one && !matches!(siz.rsiz, 1 | 2))
    {
        w.push(Warning::InvalidBox { kind: FTYP, offset })?;
    }
    // Each component's bits as BPC and BPCi give them: its precision less
    // 1, and its sign in the high bit. BPC is the components' bits where
    // they are all alike, and 255 where they differ, a bits per component
    // box then giving each one's (I.5.3.1); the box is found only then
    // (I.5.3.2).
    let depths = || {
        siz.components
            .iter()
            .map(|c| (c.precision - 1) | u8::from(c.signed) << 7)
    };
    let alike = depths().all(|b| Some(b) == depths().next());
    let bpc = depths().next().filter(|_| alike).unwrap_or(255);
    if let Some(offset) = places.ihdr
        && ((h.width, h.height) != size
            || usize::from(h.components) != components
            || h.bits_per_component != bpc
            || !places.ihdr_fields)
    {
        w.push(Warning::InvalidBox { kind: IHDR, offset })?;
    }
    match places.bpcc {
        Some(offset) if alike || !h.component_bits.iter().copied().eq(depths()) => {
            w.push(Warning::InvalidBox { kind: BPCC, offset })?;
        }
        None if !alike && places.ihdr.is_some() => {
            w.push(Warning::MissingBox { kind: BPCC })?;
        }
        _ => {}
    }
    if let Some(offset) = places.cmap
        && h.mapped(components)
            .is_some_and(|mut m| m.any(|c| c.is_err()))
    {
        w.push(Warning::InvalidBox { kind: CMAP, offset })?;
    }
    let channels = h.channel_count(components);
    let colours = colours(h, components);
    // "If the codestream contains only colour channels and those channels
    // are ordered in the same order as the associated colours ... then
    // this box shall not exist. If there are any auxiliary channels ...
    // the Channel Definition box ... shall be found" (I.5.3.6), where the
    // decoder knows the colours.
    let in_order = |d: &ChannelDefinition| {
        d.kind == ChannelDefinition::COLOUR
            && usize::from(d.association) == usize::from(d.channel) + 1
    };
    let restated = channels == colours && h.channels.iter().all(in_order);
    match places.cdef {
        Some(offset)
            if !channels_allowed(&h.channels, channels, colours, h.jph)
                || colours > 0 && restated =>
        {
            w.push(Warning::InvalidBox { kind: CDEF, offset })?;
        }
        None if colours > 0 && channels > colours => {
            w.push(Warning::MissingBox { kind: CDEF })?;
        }
        _ => {}
    }
    // Without channel definitions channel i is colour i + 1, and every
    // colour "required by the colourspace specification" needs a channel
    // (I.5.3.6): a colour space of more colours than the image has
    // channels leaves one without.
    if places.cdef.is_none()
        && channels < colours
        && let Some(offset) = places.colr
    {
        w.push(Warning::InvalidBox { kind: COLR, offset })?;
    }
    // sRGB, greyscale and sYCC are each "used with channels carrying
    // unsigned values only" (T.800 Table I.10): their colour channels, the
    // channels defined so or with no definitions the first, a colour each.
    let signs = Signs::of(h, siz);
    let signed_colour = if h.channels.is_empty() {
        (0..colours).any(|i| signs.signed(i))
    } else {
        h.channels.iter().any(|d| {
            step();
            d.kind == ChannelDefinition::COLOUR && signs.signed(usize::from(d.channel))
        })
    };
    if let Some(offset) = places.colr
        && matches!(h.colour.first(), Some(Colour::Enumerated(16..=18)))
        && signed_colour
    {
        w.push(Warning::InvalidBox { kind: COLR, offset })?;
    }
    // "All opacity channels shall be mapped from unsigned components"
    // (T.800 Table I.16), premultiplied ones among them.
    let opacity = [
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    ];
    if let Some(offset) = places.cdef
        && h.channels.iter().any(|d| {
            step();
            opacity.contains(&d.kind) && signs.signed(usize::from(d.channel))
        })
    {
        w.push(Warning::InvalidBox { kind: CDEF, offset })?;
    }
    Ok(())
}

/// Whether each channel of a file carries signed values: its palette
/// column's, where the component mapping looks it up in one, or its
/// component's (T.800 I.5.3.3's BPCi). The mapping is walked once, not
/// for each channel asked about, which a header of many channel
/// descriptions would make quadratic.
enum Signs<'a> {
    /// The channels the component mapping makes, each `None` where the
    /// mapping names a component or column the file does not have.
    Mapped(Vec<Option<bool>>),
    /// The codestream's components, which are the channels.
    Components(&'a [Component]),
}

impl<'a> Signs<'a> {
    /// The signs of the channels of the file `h` heads, of a codestream of
    /// `siz`.
    fn of(h: &Jp2Header, siz: &'a Siz) -> Self {
        let components = &siz.components;
        match h.mapped(components.len()) {
            Some(channels) => Self::Mapped(
                channels
                    .map(|c| {
                        let c = c.ok()?;
                        match c.column {
                            Some((_, _, signed)) => Some(signed),
                            None => components.get(c.component).map(|c| c.signed),
                        }
                    })
                    .collect(),
            ),
            None => Self::Components(components),
        }
    }

    /// Whether channel `i` carries signed values: false for a channel the
    /// file does not have.
    fn signed(&self, i: usize) -> bool {
        match self {
            Self::Mapped(signs) => signs.get(i).copied().flatten(),
            Self::Components(components) => components.get(i).map(|c| c.signed),
        }
        .unwrap_or(false)
    }
}

/// The colours of the colour space `h` gives, over a codestream of
/// `components` components, where the decoder knows it: read from the
/// colour specification alone, an ICC profile's header, so that a parse
/// builds no curve and the channel rules hold for a space an sRGB decode
/// does not convert ([`crate::colour::colours`]).
fn colours(h: &Jp2Header, components: usize) -> usize {
    crate::colour::colours(h, components)
}

/// Checks channel definitions against T.800 I.5.3.6: every channel index
/// must exist, every channel must be defined, and every colour must have
/// an associated colour channel. Distinct channels cannot share a type
/// and association unless either field is unspecified, and no colour has
/// two opacity channels, of either kind, its own or the whole image's.
/// Every type is one Table I.16 defines, and every association past the
/// whole image names a colour of the colour space, where its `colours`
/// are known (not 0).
///
/// A JPH file's channels may share them (T.814 D.6.2), as the channels of
/// one colour of a Bayer pattern do, but it has one opacity channel at
/// most, of the whole image (D.6.1).
fn channels_allowed(
    defs: &[ChannelDefinition],
    channels: usize,
    colours: usize,
    jph: bool,
) -> bool {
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
    let apart = if jph {
        let opacity = [
            ChannelDefinition::OPACITY,
            ChannelDefinition::PREMULTIPLIED_OPACITY,
        ];
        let mut opacities = defs.iter().filter(|d| opacity.contains(&d.kind));
        let first = opacities.next();
        first.is_none_or(|d| d.association == ChannelDefinition::WHOLE_IMAGE)
            && opacities.all(|d| Some(d) == first)
    } else {
        pairs
            .windows(2)
            .all(|w| (w[0].0, w[0].1) != (w[1].0, w[1].1) || w[0].2 == w[1].2)
            && one_opacity(defs)
    };
    // Types 0 to 2 and 65535, Table I.16 reserving the others, and in a
    // JPH file 3 too (T.814 Table D.4); associations of the colour space's
    // colours, where the decoder knows them (Tables I.17 and I.18), but a
    // JPH channel's of an application's own colour (D.6.3).
    let known = |d: &ChannelDefinition| {
        let application = jph && d.kind == ChannelDefinition::APPLICATION;
        let kind = matches!(d.kind, 0..=2 | ChannelDefinition::UNSPECIFIED) || application;
        let association = application
            || colours == 0
            || matches!(
                d.association,
                ChannelDefinition::WHOLE_IMAGE | ChannelDefinition::NO_ASSOCIATION
            )
            || usize::from(d.association) <= colours;
        kind && association
    };
    defined.iter().all(|&d| d) && (1..=colours).all(colour) && apart && defs.iter().all(known)
}

/// Whether each colour of channel definitions `defs` has "either exactly
/// one opacity channel, exactly one pre-multiplied opacity channel, or
/// neither" (T.800 I.5.3.6). One of the whole image goes with every
/// colour (Table I.17), and a channel described for several colours, or
/// twice alike, is one channel.
///
/// The descriptions are sorted once by association, so that a box of
/// many, up to the 65,535 Table I.19 allows, is checked in time that
/// grows with them rather than with their square.
fn one_opacity(defs: &[ChannelDefinition]) -> bool {
    let opacity = [
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    ];
    // Each association's opacity channels, each once however often it is
    // described so; the whole image's, association 0, first.
    let mut with: Vec<(u16, u16)> = defs
        .iter()
        .filter(|d| {
            step();
            opacity.contains(&d.kind) && d.association != ChannelDefinition::NO_ASSOCIATION
        })
        .map(|d| (d.association, d.channel))
        .collect();
    with.sort_unstable();
    with.dedup();
    let whole = with.partition_point(|&(a, _)| a == ChannelDefinition::WHOLE_IMAGE);
    if whole > 1 {
        return false;
    }
    // A colour's own opacity channel, one at most, must be the whole
    // image's where that has one.
    let whole = with.first().filter(|_| whole == 1).map(|&(_, c)| c);
    with.chunk_by(|a, b| a.0 == b.0)
        .filter(|own| own[0].0 != ChannelDefinition::WHOLE_IMAGE)
        .all(|own| own.len() == 1 && whole.is_none_or(|c| own[0].1 == c))
}

/// Reads the capture and display resolution boxes of resolution box `res`,
/// which starts at `at`. They describe the image without changing what is
/// decoded, so damage is warned of and passed over:
///
/// - A resolution box "shall contain either a Capture Resolution box, or a
///   Default Display Resolution box, or both" (I.5.3.7): one that holds
///   neither, or bytes that are not whole boxes (I.4), which are not
///   read, is `InvalidBox` of the resolution box, and a second capture or
///   display resolution box, which is ignored, `MisplacedBox`.
/// - Each holds its six fields alone, its numerators and denominators 1
///   to 65,535 (Tables I.20 and I.21): one of other contents is
///   `InvalidBox` of it, and read where it holds the fields; and so is a
///   box of length 0 in a resolution box of another length (I.4).
fn read_resolutions(
    data: &[u8],
    at: usize,
    res: &JBox,
    h: &mut Jp2Header,
    w: &mut Warnings,
) -> Result<(), Error> {
    let mut pos = res.contents.start;
    let mut seen = [false; 2];
    loop {
        let b = match read_box(data, pos, res.contents.end, true) {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(_) => {
                w.push(Warning::InvalidBox {
                    kind: RES,
                    offset: at,
                })?;
                break;
            }
        };
        let invalid = Warning::InvalidBox {
            kind: b.kind,
            offset: pos,
        };
        if b.to_end && !res.to_end {
            w.push(invalid.clone())?;
        }
        let (i, resolution) = match b.kind {
            RESC => (0, &mut h.capture_resolution),
            RESD => (1, &mut h.display_resolution),
            _ => {
                pos = b.contents.end;
                continue;
            }
        };
        if seen[i] {
            w.push(Warning::MisplacedBox {
                kind: b.kind,
                offset: pos,
            })?;
        } else {
            seen[i] = true;
            let mut r = Reader::new(&data[b.contents.clone()]);
            let read = (|| {
                let (vn, vd, hn, hd) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
                let (ve, he) = (r.u8()? as i8, r.u8()? as i8);
                Some(Resolution::new((vn, vd, ve), (hn, hd, he)))
            })();
            let fields = read.is_some_and(|r| {
                [
                    r.vertical_numerator,
                    r.vertical_denominator,
                    r.horizontal_numerator,
                    r.horizontal_denominator,
                ]
                .iter()
                .all(|&v| v != 0)
            });
            if !fields || r.remaining() != 0 {
                w.push(invalid)?;
            }
            *resolution = read;
        }
        pos = b.contents.end;
    }
    if seen == [false; 2] {
        w.push(Warning::InvalidBox {
            kind: RES,
            offset: at,
        })?;
    }
    Ok(())
}

/// Reads a palette box's contents: the palette, and whether the box holds
/// it as I.5.3.4 lays it out, its values "padded with zeros" above their
/// bits and "the number of palette columns ... times the number of
/// entries" of them, with no byte after. `None` where the box is too short
/// for its values, or gives no entry or column, more than 1024 entries or
/// a column deeper than 38 bits (Tables I.12 and I.13).
fn read_palette(r: &mut Reader<'_>) -> Option<(Palette, bool)> {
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
    let mut padded = true;
    for _ in 0..entries {
        for &(precision, signed) in &columns {
            let raw = r.bytes(usize::from(precision).div_ceil(8))?;
            // A value lies in the low bits of its bytes (T.800 I.5.3.4).
            let raw = raw.iter().fold(0u64, |v, &b| v << 8 | u64::from(b));
            let v = raw & ((1 << precision) - 1);
            padded &= raw == v;
            let v = if signed && v >> (precision - 1) == 1 {
                v as i64 - (1i64 << precision)
            } else {
                v as i64
            };
            values.push(v);
        }
    }
    let palette = Palette {
        entries,
        columns,
        values,
    };
    Some((palette, padded && r.remaining() == 0))
}

#[cfg(test)]
mod tests;
