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
mod tests {
    use super::*;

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
        read(&jpx, &mut lenient()).unwrap();
        find_codestream(&jpx).unwrap();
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
            let f = with_header(&[&*ihdr, &vec![0; pad]].concat());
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
        // The first is still read whole: its enumerated colour space, and
        // the two fields before a profile.
        for cut in [&[1, 0, 0, 0, 16][..], &[2], &[2, 0]] {
            let f = with_header_boxes(&[boxed(b"colr", cut)]);
            assert!(matches!(
                read(&f, &mut lenient()),
                Err(Error::Invalid {
                    what: "JP2 colour specification",
                    ..
                })
            ));
        }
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
        let (p, laid_out) = read_palette(&mut Reader::new(&bytes)).unwrap();
        assert_eq!(p.columns, vec![(8, true), (4, false)]);
        assert_eq!(p.values, vec![5, 0, -1, 15]);
        assert!(laid_out);
    }

    /// T.800 I.5.3.4: a value lies in the low bits of its bytes, "padded
    /// with zeros"; the bits above are not read, and the box is not as
    /// I.5.3.4 lays it out.
    #[test]
    fn palette_values_keep_only_their_columns_bits() {
        // Columns of 5 bits unsigned, 4 bits signed and 31 bits unsigned,
        // each value with every bit of its bytes set above its own.
        let mut bytes = vec![0, 1, 3, 0x04, 0x83, 0x1E];
        bytes.extend_from_slice(&[0xFF, 0xF8, 0xFF, 0xFF, 0xFF, 0xFF]);
        let (p, laid_out) = read_palette(&mut Reader::new(&bytes)).unwrap();
        assert_eq!(p.values, vec![31, -8, 0x7FFF_FFFF]);
        assert!(!laid_out);
    }

    const FILE_TYPE: &[u8] = b"jp2 \0\0\0\0jp2 ";
    const SRGB: [u8; 7] = [1, 0, 0, 0, 0, 0, 16];
    const GREYSCALE: [u8; 7] = [1, 0, 0, 0, 0, 0, 17];

    /// Samples of an 8 by 8 image of `channels` 8-bit channels.
    fn samples(channels: u8) -> Vec<u8> {
        (0..64 * u32::from(channels))
            .map(|i| (i * 37 % 251) as u8)
            .collect()
    }

    /// A lossless codestream of `px`, rows of `w` pixels of `channels`
    /// 8-bit channels, with no colour transform.
    fn lossless(px: &[u8], w: u32, channels: u8) -> Vec<u8> {
        let stride = w as usize * usize::from(channels);
        let h = (px.len() / stride) as u32;
        let image = crate::ImageRef::new(px, w, h, stride, channels);
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .colour_transform(Some(false))
            .build()
            .unwrap();
        crate::Encoder::new(params).encode(&image).unwrap()
    }

    /// The image header box of an 8 by 8 image of `nc` 8-bit components.
    fn ihdr(nc: u8) -> Vec<u8> {
        boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, nc, 7, 7, 0, 0])
    }

    /// A header box of `boxes`.
    fn header_box(boxes: &[Vec<u8>]) -> Vec<u8> {
        boxed(b"jp2h", &boxes.concat())
    }

    /// A file of the signature box and then `boxes`.
    fn file_of(boxes: &[Vec<u8>]) -> Vec<u8> {
        [&SIGNATURE[..], &boxes.concat()].concat()
    }

    /// A JP2 file of `codestream` whose header box holds `header`.
    fn jp2(header: &[Vec<u8>], codestream: &[u8]) -> Vec<u8> {
        file_of(&[
            boxed(b"ftyp", FILE_TYPE),
            header_box(header),
            boxed(b"jp2c", codestream),
        ])
    }

    /// Parses `f` strictly, which fails on anything a lenient parse warns
    /// of.
    fn strict(f: &[u8]) -> crate::Codestream {
        let cs = crate::Codestream::parse(f, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), []);
        cs
    }

    /// The pixels of `f`, parsed strictly and decoded in `format`.
    fn pixels(f: &[u8], format: crate::decode::PixelFormat) -> Vec<u8> {
        let cs = strict(f);
        let req = crate::DecodeRequest::new().format(format);
        let img = crate::Decoder::new().decode(&cs, f, &req).unwrap();
        img.as_u8().unwrap().to_vec()
    }

    /// A channel definition box of `defs`, each a channel, a type and an
    /// association (T.800 Table I.19).
    fn cdef(defs: &[(u16, u16, u16)]) -> Vec<u8> {
        let mut b = (defs.len() as u16).to_be_bytes().to_vec();
        for &(channel, kind, association) in defs {
            for v in [channel, kind, association] {
                b.extend_from_slice(&v.to_be_bytes());
            }
        }
        boxed(b"cdef", &b)
    }

    /// T.800 Table I.5: HEIGHT, WIDTH, NC, BPC, C, UnkC and then IPR.
    #[test]
    fn the_image_header_ends_with_unkc_and_then_ipr() {
        let px: Vec<u8> = (0..6 * 5 * 3).map(|i| (i * 7 % 256) as u8).collect();
        let cs = lossless(&px, 6, 3);
        for (tail, unknown, ipr) in [([1, 0], true, false), ([0, 1], false, true)] {
            let mut ihdr = vec![0, 0, 0, 5, 0, 0, 0, 6, 0, 3, 7, 7];
            ihdr.extend_from_slice(&tail);
            // IPR 1 says the file holds an intellectual property box.
            let rights = if ipr {
                boxed(b"jp2i", &[0; 4])
            } else {
                Vec::new()
            };
            let f = file_of(&[
                boxed(b"ftyp", FILE_TYPE),
                header_box(&[boxed(b"ihdr", &ihdr), boxed(b"colr", &SRGB)]),
                rights,
                boxed(b"jp2c", &cs),
            ]);
            let parsed = strict(&f);
            let h = parsed.jp2_header().unwrap();
            assert_eq!((h.height, h.width, h.components), (5, 6, 3));
            assert_eq!((h.bits_per_component, h.compression), (7, 7));
            assert_eq!(
                (h.colourspace_unknown, h.intellectual_property),
                (unknown, ipr),
                "{tail:?}"
            );
        }
    }

    /// T.800 I.4: a box of LBox 0 holds every byte to the end of the file,
    /// and one of LBox 1 gives its length, its 16-byte header counted, in
    /// XLBox.
    #[test]
    fn a_codestream_box_may_run_to_the_end_or_take_an_extended_length() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let before = [
            boxed(b"ftyp", FILE_TYPE),
            header_box(&[ihdr(3), boxed(b"colr", &SRGB)]),
        ];
        let mut to_end = file_of(&before);
        to_end.extend_from_slice(b"\0\0\0\0jp2c");
        let start = to_end.len();
        to_end.extend_from_slice(&cs);
        assert_eq!(
            read(&to_end, &mut Warnings::new(Mode::Strict)).unwrap().0,
            start..to_end.len()
        );
        assert_eq!(find_codestream(&to_end).unwrap(), start..to_end.len());
        assert_eq!(pixels(&to_end, crate::decode::PixelFormat::Rgb8), px);

        let mut extended = file_of(&before);
        extended.extend_from_slice(b"\0\0\0\x01jp2c");
        extended.extend_from_slice(&(cs.len() as u64 + 16).to_be_bytes());
        let start = extended.len();
        extended.extend_from_slice(&cs);
        extended.extend(boxed(b"xml ", b"<a/>"));
        let range = start..start + cs.len();
        assert_eq!(
            read(&extended, &mut Warnings::new(Mode::Strict)).unwrap().0,
            range
        );
        assert_eq!(find_codestream(&extended).unwrap(), range);
        assert_eq!(pixels(&extended, crate::decode::PixelFormat::Rgb8), px);
    }

    /// T.800 Tables I.12 and I.13: NE in two bytes, NPC in one, each B a
    /// sign bit over the depth less 1, and each value big-endian in the low
    /// bits of as many whole bytes as its column's depth needs.
    #[test]
    fn palette_fields_and_values_are_read_as_table_i12_lays_them_out() {
        let palette = |bytes: &[u8]| read_palette(&mut Reader::new(bytes)).unwrap().0;
        let p = palette(&[0, 1, 1, 0x09, 0x02, 0x01]);
        assert_eq!((p.entries, &*p.columns), (1, &[(10, false)][..]));
        assert_eq!(p.values, [513]);
        // Three entries of a signed 8-bit, a 4-bit and a 10-bit column.
        let p = palette(&[
            0, 3, 3, 0x87, 0x03, 0x09, 0x80, 0x00, 0x00, 0x00, 0xFF, 0x0F, 0x03, 0xFF, 0x7F, 0x05,
            0x01, 0x00,
        ]);
        assert_eq!(p.entries, 3);
        assert_eq!(p.columns, [(8, true), (4, false), (10, false)]);
        assert_eq!(p.values, [-128, 0, 0, -1, 15, 1023, 127, 5, 256]);
        // The deepest columns, of 38 bits, take five bytes a value.
        let p = palette(&[
            0, 2, 2, 0x25, 0xA5, 0x3F, 0xFF, 0xFF, 0xFF, 0xFE, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x02, 0x1F, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        assert_eq!(p.columns, [(38, false), (38, true)]);
        assert_eq!(p.values, [(1 << 38) - 2, -(1 << 37), 258, (1 << 37) - 1]);
    }

    /// T.800 Table I.12: a palette holds up to 1024 entries.
    #[test]
    fn a_palette_of_1024_entries_parses_strictly() {
        let mut pclr = vec![0x04, 0x00, 2, 0x00, 0x25];
        for e in 0..1024u64 {
            pclr.push((e % 2) as u8);
            pclr.extend_from_slice(&(e << 28).to_be_bytes()[3..]);
        }
        let cs = lossless(&samples(1), 8, 1);
        let f = jp2(
            &[
                ihdr(1),
                boxed(b"colr", &GREYSCALE),
                boxed(b"pclr", &pclr),
                boxed(b"cmap", &[0, 0, 1, 0]),
            ],
            &cs,
        );
        let parsed = strict(&f);
        let p = parsed.jp2_header().unwrap().palette.as_ref().unwrap();
        assert_eq!((p.entries, p.values.len()), (1024, 2048));
        assert_eq!(p.columns, [(1, false), (38, false)]);
        assert_eq!(p.values[2046..], [1, 1023 << 28]);
    }

    /// T.800 I.5.3.4 to I.5.3.6: a component mapping box makes each channel
    /// from a component, as it is (MTYP 0) or through a palette column
    /// (MTYP 1), and the channel definition box says what each channel is.
    /// A signed column's values are offset to unsigned and a column's
    /// values are scaled to the output depth, as every channel's are
    /// outside a conversion to sRGB.
    #[test]
    fn a_palette_and_a_direct_component_make_the_channels() {
        // Component 0 indexes the palette, whose first column is grey, and
        // component 1 is opacity.
        let px: Vec<u8> = (0..64u32)
            .flat_map(|i| [(i % 4) as u8, (i * 4 + 3) as u8])
            .collect();
        let cs = lossless(&px, 8, 2);
        let pclr = [
            0, 4, 3, 0x09, 0x87, 0x03, 0x00, 0x00, 0x80, 0x00, 0x03, 0xFF, 0xFF, 0x0F, 0x02, 0x01,
            0x00, 0x05, 0x01, 0x00, 0x7F, 0x03,
        ];
        let cmap = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2, 0, 1, 0, 0];
        let f = jp2(
            &[
                ihdr(2),
                boxed(b"colr", &GREYSCALE),
                boxed(b"pclr", &pclr),
                boxed(b"cmap", &cmap),
                cdef(&[(0, 0, 1), (1, 65535, 65535), (2, 65535, 65535), (3, 1, 0)]),
            ],
            &cs,
        );
        let parsed = strict(&f);
        let h = parsed.jp2_header().unwrap();
        assert_eq!(
            h.mapping,
            [
                ComponentMapping::palette(0, 0),
                ComponentMapping::palette(0, 1),
                ComponentMapping::palette(0, 2),
                ComponentMapping::direct(1),
            ]
        );
        assert_eq!(
            h.palette.as_ref().unwrap().values,
            [0, -128, 0, 1023, -1, 15, 513, 0, 5, 256, 127, 3]
        );
        // 0, 1023, 513 and 256 of 10 bits; -128, -1, 0 and 127 of 8 signed
        // bits; 0, 15, 5 and 3 of 4 bits.
        let colours = [[0, 0, 0], [255, 127, 255], [128, 128, 85], [64, 255, 51]];
        let got = pixels(&f, crate::decode::PixelFormat::Rgba8);
        for (i, (got, src)) in got.chunks(4).zip(px.chunks(2)).enumerate() {
            let c = colours[usize::from(src[0])];
            assert_eq!(got, [c[0], c[1], c[2], src[1]], "pixel {i}");
        }
    }

    /// "If the JP2 Header box contains a Palette box, then it shall also
    /// contain a Component Mapping box. If the JP2 Header box does not
    /// contain a Palette box, then it shall not contain a Component
    /// Mapping box" (T.800 I.5.3.4, I.5.3.5). A palette alone is warned of
    /// as a missing component mapping box (`MissingBox`), and a component
    /// mapping alone as invalid (`InvalidBox`, of that box), and strict
    /// mode refuses each; leniently the box alone is ignored, and the
    /// components are the channels.
    #[test]
    fn a_palette_and_a_component_mapping_come_together() {
        let decoded = |f: &[u8]| {
            let cs = crate::Codestream::parse(f, Mode::Lenient).unwrap();
            let img = crate::Decoder::new()
                .decode(&cs, f, &crate::DecodeRequest::new())
                .unwrap();
            (img.format(), img.as_u8().unwrap().to_vec())
        };
        let px = samples(1);
        let cs = lossless(&px, 8, 1);
        // Two entries of three 8-bit columns.
        let pclr = boxed(b"pclr", &[0, 2, 3, 7, 7, 7, 10, 20, 30, 40, 50, 60]);
        let cmap = boxed(b"cmap", &[0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2]);
        let grey = boxed(b"colr", &GREYSCALE);
        let f = jp2(&[ihdr(1), grey.clone(), pclr.clone()], &cs);
        let missing = Warning::MissingBox { kind: CMAP };
        assert_eq!(warned(&f), (vec![missing], true));
        assert_eq!(decoded(&f), (crate::decode::PixelFormat::Gray8, px));
        // Together, in either order, they parse strictly.
        let srgb = boxed(b"colr", &SRGB);
        for boxes in [[pclr.clone(), cmap.clone()], [cmap, pclr]] {
            let f = jp2(&[&[ihdr(1), srgb.clone()][..], &boxes].concat(), &cs);
            strict(&f);
        }
        // A mapping alone, which would reverse three components.
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let reverse = boxed(b"cmap", &[0, 2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        let f = jp2(&[ihdr(3), srgb, reverse], &cs);
        let invalid = Warning::InvalidBox {
            kind: CMAP,
            offset: f.windows(4).position(|w| w == b"cmap").unwrap() - 4,
        };
        assert_eq!(warned(&f), (vec![invalid], true));
        assert_eq!(decoded(&f), (crate::decode::PixelFormat::Rgb8, px));
    }

    /// T.800 I.5.2: a reader reads a file whatever its minor version, and
    /// any file with the JP2 brand among those it is compatible with,
    /// whatever its own brand and the others listed.
    #[test]
    fn a_file_type_naming_jp2_among_others_is_read() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let header = header_box(&[ihdr(3), boxed(b"colr", &SRGB)]);
        let with_type =
            |ftyp: &[u8]| file_of(&[boxed(b"ftyp", ftyp), header.clone(), boxed(b"jp2c", &cs)]);
        let plain = with_type(FILE_TYPE);
        let want = strict(&plain).jp2_header().cloned();
        for ftyp in [
            &b"jp2 \0\0\0\x01jp2 "[..],
            b"jp2 \xFF\xFF\xFF\xFFjp2 ",
            b"jp2 \0\0\0\0abcdjp2 wxyz",
            b"jpx \0\0\0\0jpx jp2 ",
            b"abcd\0\0\0\x07wxyzabcdjp2 ",
        ] {
            let f = with_type(ftyp);
            assert_eq!(strict(&f).jp2_header().cloned(), want, "{ftyp:?}");
            assert_eq!(pixels(&f, crate::decode::PixelFormat::Rgb8), px, "{ftyp:?}");
            assert_eq!(crate::probe(&f).unwrap(), crate::probe(&plain).unwrap());
        }
    }

    /// T.800 I.2.2, I.7 and I.8: boxes a reader does not know, or need not
    /// read, may lie between the boxes it reads, and are skipped; so are
    /// image header boxes outside the header box (I.5.3.1).
    #[test]
    fn boxes_a_reader_need_not_read_are_skipped() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let file_type = boxed(b"ftyp", FILE_TYPE);
        let header = header_box(&[ihdr(3), boxed(b"colr", &SRGB)]);
        let codestream = boxed(b"jp2c", &cs);
        let plain = file_of(&[file_type.clone(), header.clone(), codestream.clone()]);
        let want = strict(&plain).jp2_header().cloned();

        let uuid = [0x5A; 16];
        let ulst = boxed(b"ulst", &[&[0, 1][..], &uuid].concat());
        let url = boxed(b"url ", b"\0\0\0\0http://example.com/\0");
        let stray_ihdr = boxed(b"ihdr", &[0, 0, 0, 99, 0, 0, 0, 99, 0, 1, 15, 7, 1, 1]);
        let skipped = [
            boxed(b"xml ", b"<?xml version=\"1.0\"?><a/>"),
            boxed(b"uuid", &[&uuid[..], b"data"].concat()),
            boxed(b"uinf", &[ulst, url].concat()),
            boxed(b"rreq", &[1, 0x80, 0x80, 0, 0, 0, 0]),
            boxed(b"jpch", &boxed(b"lbl ", b"x")),
            boxed(b"jplh", &boxed(b"colr", &[1, 0, 0, 0, 0, 0, 18])),
            boxed(b"ftbl", &[]),
            boxed(b"\0\0\0\x01", &[0xFF; 9]),
            xl_boxed(b"free", &[0; 5]),
            stray_ihdr,
            boxed(b"colr", &[1, 0, 0, 0, 0, 0, 18]),
        ];
        let check = |f: &[u8], name: &str| {
            assert_eq!(strict(f).jp2_header().cloned(), want, "{name}");
            assert_eq!(pixels(f, crate::decode::PixelFormat::Rgb8), px, "{name}");
            assert_eq!(&f[find_codestream(f).unwrap()], &*cs, "{name}");
        };
        for b in &skipped {
            let name = String::from_utf8_lossy(&b[4..8]).into_owned();
            check(
                &file_of(&[
                    file_type.clone(),
                    b.clone(),
                    header.clone(),
                    codestream.clone(),
                ]),
                &format!("{name} before the header box"),
            );
            check(
                &file_of(&[
                    file_type.clone(),
                    header.clone(),
                    b.clone(),
                    codestream.clone(),
                ]),
                &format!("{name} before the codestream box"),
            );
            check(
                &file_of(&[
                    file_type.clone(),
                    header.clone(),
                    codestream.clone(),
                    b.clone(),
                ]),
                &format!("{name} after the codestream box"),
            );
        }
        let all = skipped.concat();
        check(
            &file_of(&[
                file_type.clone(),
                all.clone(),
                header.clone(),
                all.clone(),
                codestream.clone(),
                all,
            ]),
            "every box in every place",
        );
        // Inside the header box, boxes other standards define are ignored
        // (I.5.3).
        for unknown in [
            boxed(b"abcd", &[1, 2, 3]),
            boxed(b"lbl ", b"name"),
            xl_boxed(b"uuid", &uuid),
        ] {
            let f = jp2(&[ihdr(3), boxed(b"colr", &SRGB), unknown], &cs);
            check(&f, "inside the header box");
        }
    }

    /// T.800 I.5.3.3: a reader ignores a colour specification box of a
    /// method other than 1 and 2 whole, after the first, and the
    /// precedence and approximation of every box.
    #[test]
    fn colour_specifications_of_other_methods_are_ignored_strictly() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let f = jp2(
            &[
                ihdr(3),
                boxed(b"colr", &[1, 0x80, 0xFF, 0, 0, 0, 16]),
                boxed(b"colr", &[3, 0, 0, 0, 0, 0, 17, 9, 9]),
                boxed(b"colr", &[0xFF, 0, 0]),
                boxed(b"colr", &[1, 0, 0, 0, 0, 0, 12, 0]),
            ],
            &cs,
        );
        assert_eq!(
            strict(&f).jp2_header().unwrap().colour,
            [Colour::SRGB, Colour::Enumerated(12)]
        );
        assert_eq!(pixels(&f, crate::decode::PixelFormat::Rgb8), px);
    }

    /// "The first method found in the file ... shall be one of the
    /// methods as defined and restricted in this Recommendation" (T.800
    /// I.3.3): of methods 1 and 2 (Table I.9), and in a JPH file 3 and 5
    /// (T.814 Table D.1); an enumerated space of sRGB, greyscale or sYCC
    /// (I.5.3.3), EnumCS the box's last field (Table I.9); a profile of
    /// the restricted classes (Table I.9). And "All Colour Specification
    /// boxes shall be contiguous" (I.5.3). A file that breaks one is
    /// warned of (`InvalidBox`, or `MisplacedBox` for a box apart from the
    /// others) and refused in strict mode; a lenient parse reads the first
    /// box of a method it knows.
    #[test]
    fn the_first_colour_specification_is_one_this_format_restricts() {
        use crate::colour::test_profiles::{gamma, profile, tag_data};
        let grey = lossless(&samples(1), 8, 1);
        let at = |f: &[u8], n: usize| {
            let mut found = f.windows(4).enumerate().filter(|(_, w)| *w == b"colr");
            found.nth(n).unwrap().0 - 4
        };
        let invalid = |offset| Warning::InvalidBox { kind: COLR, offset };
        let colr = |meth: u8, rest: &[u8]| boxed(b"colr", &[&[meth, 0, 0][..], rest].concat());
        let enumerated = |space: u8| colr(1, &[0, 0, 0, space]);
        // Method 3 before greyscale; greyscale's EnumCS then two bytes;
        // CMYK; a profile of an output device.
        let printer = profile(b"prtr", b"GRAY", &[(b"kTRC", gamma(1.8))]);
        for (boxes, want) in [
            (vec![colr(3, &[1, 2, 3]), enumerated(17)], Colour::GREYSCALE),
            (vec![colr(1, &[0, 0, 0, 17, 0, 0])], Colour::GREYSCALE),
            (vec![enumerated(12)], Colour::Enumerated(12)),
        ] {
            let f = jp2(&[&[ihdr(1)][..], &boxes].concat(), &grey);
            assert_eq!(warned(&f), (vec![invalid(at(&f, 0))], true), "{want:?}");
            let (_, h, _) = read(&f, &mut lenient()).unwrap();
            assert_eq!(h.colour.first(), Some(&want));
        }
        // A profile's class is read in strict mode alone.
        let f = jp2(&[ihdr(1), colr(2, &printer)], &grey);
        assert_eq!(warned(&f), (vec![], true));
        assert_eq!(
            crate::Codestream::parse(&f, Mode::Strict).err(),
            Some(Error::Strict(invalid(at(&f, 0))))
        );
        // A restricted profile is, a transform by lookup tables beside its
        // curve among its tags.
        let monitor = |tags: &[(&[u8; 4], Vec<u8>)]| profile(b"mntr", b"GRAY", tags);
        let table = tag_data(b"mAB ", &[1, 1, 0, 0]);
        for p in [
            monitor(&[(b"kTRC", gamma(1.8))]),
            monitor(&[(b"kTRC", gamma(1.8)), (b"A2B0", table)]),
        ] {
            strict(&jp2(&[ihdr(1), colr(2, &p)], &grey));
        }
        // Colour specifications apart.
        let resolution = boxed(b"res ", &boxed(b"resd", &[0, 1, 0, 1, 0, 1, 0, 1, 0, 0]));
        let f = jp2(
            &[ihdr(1), enumerated(17), resolution, enumerated(17)],
            &grey,
        );
        let apart = Warning::MisplacedBox {
            kind: COLR,
            offset: at(&f, 1),
        };
        assert_eq!(warned(&f), (vec![apart], true));
        // A JPH file's: a method of none of the four, and H.273's code
        // points then a byte; any profile of method 3.
        let ht = lossless_ht(&samples(1), 8, 1);
        let jph = |boxes: &[Vec<u8>]| {
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(&[&[ihdr(1)][..], boxes].concat()),
                boxed(b"jp2c", &ht),
            ])
        };
        let code_points = [0, 1, 0, 13, 0, 0, 0x80];
        for boxes in [
            vec![colr(4, &[1]), enumerated(17)],
            vec![colr(5, &[&code_points[..], &[0]].concat())],
        ] {
            let f = jph(&boxes);
            assert_eq!(warned(&f), (vec![invalid(at(&f, 0))], true));
        }
        strict(&jph(&[colr(5, &code_points)]));
        strict(&jph(&[colr(3, &printer)]));
    }

    /// T.800 Table I.10: 16 is sRGB, 17 greyscale and 18 sYCC, in the four
    /// bytes after METH, PREC and APPROX (Table I.11).
    #[test]
    fn enumerated_colour_spaces_are_table_i10s() {
        for (nc, space, want) in [
            (3, 16, Colour::SRGB),
            (1, 17, Colour::GREYSCALE),
            (3, 18, Colour::SYCC),
        ] {
            let cs = lossless(&samples(nc), 8, nc);
            let f = jp2(&[ihdr(nc), boxed(b"colr", &[1, 0, 0, 0, 0, 0, space])], &cs);
            assert_eq!(strict(&f).jp2_header().unwrap().colour, [want]);
        }
    }

    /// T.800 I.5.4: a reader ignores every codestream after the first.
    #[test]
    fn a_second_codestream_box_is_ignored() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let other: Vec<u8> = (0..4 * 4).map(|i| i as u8).collect();
        let plain = jp2(&[ihdr(3), boxed(b"colr", &SRGB)], &cs);
        let want = strict(&plain).jp2_header().cloned();
        for second in [
            boxed(b"jp2c", &lossless(&other, 4, 1)),
            boxed(b"jp2c", b"\xff\x4f\xff\x51\x00"),
            boxed(b"jp2c", &[]),
        ] {
            let f = [&*plain, &second].concat();
            assert_eq!(strict(&f).jp2_header().cloned(), want);
            assert_eq!(&f[find_codestream(&f).unwrap()], &*cs);
            assert_eq!(pixels(&f, crate::decode::PixelFormat::Rgb8), px);
            let (got, first) = (crate::probe(&f).unwrap(), crate::probe(&plain).unwrap());
            assert_eq!(got, first);
        }
    }

    /// `Jp2Header::remaps`, by which a decode asks whether its channels
    /// are its components' planes as they come, holds exactly where the
    /// component mapping makes channels through a palette (`mapped`) or
    /// channel definitions say what each is; a palette box or a component
    /// mapping box alone, which is ignored, makes none.
    #[test]
    fn a_header_remaps_where_a_palette_maps_or_definitions_order() {
        let palette = Some(Palette::new(&[(8, false)], vec![0, 255]));
        let mapping = vec![ComponentMapping::palette(0, 0)];
        let defs = vec![ChannelDefinition::new(0, ChannelDefinition::COLOUR, 1)];
        for bits in 0..8 {
            let h = Jp2Header {
                palette: palette.clone().filter(|_| bits & 1 != 0),
                mapping: if bits & 2 != 0 {
                    mapping.clone()
                } else {
                    vec![]
                },
                channels: if bits & 4 != 0 { defs.clone() } else { vec![] },
                ..Jp2Header::default()
            };
            let mapped = h.mapped(1).is_some();
            assert_eq!(mapped, bits & 3 == 3, "{bits}");
            assert_eq!(h.remaps(), mapped || bits & 4 != 0, "{bits}");
        }
    }

    /// The writer reads the header box it wrote back as a strict parse
    /// reads a file's (`read_written`): a header the reader refuses in
    /// strict mode is refused, and one it reads is given.
    #[test]
    fn a_header_box_written_is_read_back_strictly() {
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let siz = crate::Codestream::parse(&cs, Mode::Strict).unwrap().siz;
        let colours = [(0, 0, 1), (1, 0, 2), (2, 0, 3)];
        let contents = |boxes: &[Vec<u8>]| boxes.concat();
        let good = contents(&[ihdr(3), boxed(b"colr", &SRGB)]);
        let h = read_written(&good, false, &siz).unwrap();
        assert_eq!((h.width, h.colour.as_slice()), (8, &[Colour::SRGB][..]));
        let restated = contents(&[ihdr(3), boxed(b"colr", &SRGB), cdef(&colours)]);
        let at = ihdr(3).len() + SRGB.len() + 8;
        assert_eq!(
            read_written(&restated, false, &siz),
            Err(Error::Strict(Warning::InvalidBox {
                kind: CDEF,
                offset: at
            }))
        );
    }

    /// T.800 I.4: "If a box of length 0 is contained within another box
    /// (its superbox), then the length of that superbox shall also be 0";
    /// I.5.1: "all files shall contain one and only one JPEG 2000 Signature
    /// box"; I.5.3.7: a resolution box "shall contain either a Capture
    /// Resolution box, or a Default Display Resolution box, or both". A
    /// file that breaks one is warned of (`InvalidBox` of the box of
    /// length 0, of the resolution box, or of a capture resolution box
    /// cut short, `MisplacedBox` of the second signature box), refused in
    /// strict mode and decoded as before.
    #[test]
    fn boxes_are_held_to_annex_is_structure() {
        let px = samples(1);
        let cs = lossless(&px, 8, 1);
        let to_end = |kind: &[u8; 4], contents: &[u8]| {
            let mut b = boxed(kind, contents);
            b[..4].fill(0);
            b
        };
        let at = |f: &[u8], kind: &[u8; 4]| f.windows(4).rposition(|w| w == kind).unwrap() - 4;
        let resolution = boxed(b"resd", &[0, 1, 0, 1, 0, 1, 0, 1, 0, 0]);
        let grey = boxed(b"colr", &GREYSCALE);
        // A box of length 0 last in a header box, and in a resolution box,
        // of their lengths; a resolution box of neither box, and of one
        // cut short.
        for (last, kind) in [
            (to_end(b"free", &[1, 2]), b"free"),
            (boxed(b"res ", &to_end(b"resd", &resolution[8..])), b"resd"),
            (boxed(b"res ", &[]), b"res "),
            (boxed(b"res ", &boxed(b"resc", &[0, 1, 0, 1])), b"resc"),
        ] {
            let f = jp2(&[ihdr(1), grey.clone(), last], &cs);
            let invalid = Warning::InvalidBox {
                kind: *kind,
                offset: at(&f, kind),
            };
            assert_eq!(warned(&f), (vec![invalid], true), "{kind:?}");
            assert_eq!(pixels_lenient(&f), px);
        }
        strict(&jp2(
            &[ihdr(1), grey.clone(), boxed(b"res ", &resolution)],
            &cs,
        ));
        // Of length 0 in a header box of length 0, after the codestream
        // box: the header box is out of place, and nothing more.
        let f = file_of(&[
            boxed(b"ftyp", FILE_TYPE),
            boxed(b"jp2c", &cs),
            to_end(b"jp2h", &[ihdr(1), to_end(b"colr", &GREYSCALE)].concat()),
        ]);
        let late = Warning::MisplacedBox {
            kind: JP2H,
            offset: at(&f, b"jp2h"),
        };
        assert_eq!(warned(&f), (vec![late], true));
        // A second signature box.
        let f = file_of(&[
            boxed(b"ftyp", FILE_TYPE),
            SIGNATURE.to_vec(),
            header_box(&[ihdr(1), grey]),
            boxed(b"jp2c", &cs),
        ]);
        let second = Warning::MisplacedBox {
            kind: JP,
            offset: SIGNATURE.len() + 20,
        };
        assert_eq!(warned(&f), (vec![second], true));
        assert_eq!(pixels_lenient(&f), px);
    }

    /// T.800 I.2.2: "all information contained within a JP2 file shall be
    /// in the box format", and "the last byte of the last box shall be the
    /// last byte of the file"; I.5.3.1: IPR 0 says the file "does not
    /// contain an IPR box", and 1 that it does. A strict parse, which alone
    /// reads past the codestream box, refuses bytes after it that are not
    /// whole boxes (`InvalidBox`, at the first, of its type as far as the
    /// data holds it), and an IPR that says otherwise of the file's boxes
    /// (`InvalidBox` of the image header box). A box of length 0 and type
    /// 0 is a box; a lenient parse decodes each file.
    #[test]
    fn the_boxes_after_the_codestream_box_and_ipr_are_held_strictly() {
        let px = samples(1);
        let cs = lossless(&px, 8, 1);
        let header = |ipr: u8| {
            let fields = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, ipr];
            header_box(&[boxed(b"ihdr", &fields), boxed(b"colr", &GREYSCALE)])
        };
        let file = |ipr: u8, before: &[u8], after: &[u8]| {
            let ftyp = boxed(b"ftyp", FILE_TYPE);
            let jp2c = boxed(b"jp2c", &cs);
            file_of(&[ftyp, header(ipr), before.to_vec(), jp2c, after.to_vec()])
        };
        let codestream_end = file(0, &[], &[]).len();
        let rights = boxed(b"jp2i", &[0; 4]);
        let past_end = &boxed(b"xml ", b"<a/>")[..10];
        for (f, kind, name) in [
            (file(0, &[], &[1, 2, 3]), [0; 4], "three bytes"),
            (file(0, &[], b"\0\0\0\x05free\0"), *b"free", "a length of 5"),
            (file(0, &[], past_end), *b"xml ", "a box past the end"),
        ] {
            let invalid = Warning::InvalidBox {
                kind,
                offset: codestream_end,
            };
            let refused = crate::Codestream::parse(&f, Mode::Strict).err();
            assert_eq!(refused, Some(Error::Strict(invalid)), "{name}");
            assert_eq!(pixels_lenient(&f), px, "{name}");
        }
        let ihdr_at = SIGNATURE.len() + 20 + 8;
        let ipr_wrong = Some(Error::Strict(Warning::InvalidBox {
            kind: IHDR,
            offset: ihdr_at,
        }));
        for (f, name) in [
            (file(1, &[], &[]), "IPR 1 and no box"),
            (file(0, &rights, &[]), "IPR 0 and a box before"),
            (file(0, &[], &rights), "IPR 0 and a box after"),
        ] {
            let refused = crate::Codestream::parse(&f, Mode::Strict).err();
            assert_eq!(refused, ipr_wrong, "{name}");
            assert_eq!(pixels_lenient(&f), px, "{name}");
        }
        strict(&file(1, &rights, &[]));
        strict(&file(1, &[], &rights));
        strict(&file(0, &[], &[0; 8]));
        strict(&file(
            0,
            &[],
            &[boxed(b"xml ", b"<a/>"), boxed(b"free", &[])].concat(),
        ));
    }

    /// T.800 I.5.3.7 and Tables I.20 and I.21: a capture or display
    /// resolution box holds its six fields alone, numerators and
    /// denominators 1 to 65,535, and a resolution box holds one of each at
    /// most, and boxes alone (I.4). One that departs from them is warned of
    /// (`InvalidBox` of the box, `MisplacedBox` of a second of a kind, which
    /// is ignored) and refused in strict mode; the first of each, whole, is
    /// read.
    #[test]
    fn resolution_boxes_are_held_to_tables_i20_and_i21() {
        let cs = lossless(&samples(1), 8, 1);
        let grey = boxed(b"colr", &GREYSCALE);
        let fields = [0, 3, 0, 1, 0, 0x0B, 0, 2, 0x02, 0xFE];
        let resc = boxed(b"resc", &fields);
        let read = Resolution::new((3, 1, 2), (11, 2, -2));
        let at = |f: &[u8], kind: &[u8; 4]| f.windows(4).rposition(|w| w == kind).unwrap() - 4;
        let with = |res: &[u8]| jp2(&[ihdr(1), grey.clone(), boxed(b"res ", res)], &cs);
        let header = |f: &[u8]| {
            let parsed = crate::Codestream::parse(f, Mode::Lenient).unwrap();
            let h = parsed.jp2_header().unwrap();
            (h.capture_resolution, h.display_resolution)
        };
        // Denominators of 0, numerators of 0, a byte over, and three bytes
        // after a whole box.
        let zero_d = boxed(b"resc", &[0, 3, 0, 0, 0, 0x0B, 0, 0, 0x02, 0xFE]);
        let zero_n = boxed(b"resd", &[0, 0, 0, 1, 0, 0, 0, 2, 0, 0]);
        let long = boxed(b"resc", &[&fields[..], &[0]].concat());
        let junk = [&*resc, &[1, 2, 3]].concat();
        for (res, kind) in [
            (zero_d, b"resc"),
            (zero_n, b"resd"),
            (long, b"resc"),
            (junk, b"res "),
        ] {
            let f = with(&res);
            let invalid = Warning::InvalidBox {
                kind: *kind,
                offset: at(&f, kind),
            };
            assert_eq!(warned(&f), (vec![invalid], true), "{kind:?}");
        }
        assert_eq!(header(&with(&[&*resc, &[1, 2, 3]].concat())).0, Some(read));
        // A second capture resolution box, whole and cut short.
        let other = boxed(b"resc", &[0, 1, 0, 1, 0, 1, 0, 1, 0, 0]);
        let short = boxed(b"resc", &[0, 1]);
        for second in [other, short] {
            let f = with(&[&*resc, &second].concat());
            let misplaced = Warning::MisplacedBox {
                kind: RESC,
                offset: at(&f, b"resc"),
            };
            assert_eq!(warned(&f), (vec![misplaced], true));
            assert_eq!(header(&f), (Some(read), None));
        }
        strict(&with(&resc));
    }

    /// T.800 I.5.3.4: "The number of Cji values shall be the number of
    /// palette columns ... times the number of entries", each "padded with
    /// zeros to a multiple of 8 bits"; T.800 I.5.2: "J2P0" or "J2P1" among
    /// the brands a file is compatible with says its codestream is
    /// restricted as Profile 0 or Profile 1 (Table A.45), whose Rsiz is 1
    /// or 2. A palette box of a byte over or of bits set above a value's
    /// (`InvalidBox` of the palette box), and a file type box naming a
    /// profile the codestream does not declare (of the file type box), are
    /// warned of and refused in strict mode; the palette's values are read
    /// from their bits.
    #[test]
    fn palette_padding_and_profile_brands_are_held_strictly() {
        use crate::encode::Profile;
        let index = lossless(&samples(1), 8, 1);
        let grey = boxed(b"colr", &GREYSCALE);
        let cmap = boxed(b"cmap", &[0, 0, 1, 0]);
        // Two entries of a 4-bit column.
        let file = |pclr: &[u8]| {
            let pclr = boxed(b"pclr", pclr);
            jp2(&[ihdr(1), grey.clone(), pclr, cmap.clone()], &index)
        };
        let invalid = |f: &[u8], kind: &[u8; 4]| Warning::InvalidBox {
            kind: *kind,
            offset: f.windows(4).position(|w| w == kind).unwrap() - 4,
        };
        for pclr in [&[0, 2, 1, 3, 0x05, 0x0A, 0][..], &[0, 2, 1, 3, 0xF5, 0x0A]] {
            let f = file(pclr);
            assert_eq!(warned(&f), (vec![invalid(&f, b"pclr")], true), "{pclr:?}");
            let parsed = crate::Codestream::parse(&f, Mode::Lenient).unwrap();
            let p = parsed.jp2_header().unwrap().palette.clone().unwrap();
            assert_eq!(p.values, [5, 10]);
        }
        strict(&file(&[0, 2, 1, 3, 0x05, 0x0A]));
        // The profiles' brands over codestreams of Rsiz 0, 1 and 2.
        let px = samples(1);
        let image = crate::ImageRef::new(&px, 8, 8, 8, 1);
        let encode = |profile: Profile| {
            let params = crate::EncodeParams::builder()
                .reversible(true)
                .profile(profile)
                .code_blocks(32, 32)
                .block_style(
                    crate::encode::BlockStyle::TERMINATE_ALL
                        | crate::encode::BlockStyle::SEGMENTATION
                        | crate::encode::BlockStyle::PREDICTABLE,
                )
                .precincts(&[(7, 7)])
                .build()
                .unwrap();
            crate::Encoder::new(params).encode(&image).unwrap()
        };
        let streams = [
            encode(Profile::Unrestricted),
            encode(Profile::Zero),
            encode(Profile::One),
        ];
        let branded = |list: &[u8], cs: &[u8]| {
            file_of(&[
                boxed(b"ftyp", &[&b"jp2 \0\0\0\0jp2 "[..], list].concat()),
                header_box(&[ihdr(1), grey.clone()]),
                boxed(b"jp2c", cs),
            ])
        };
        let ftyp = Warning::InvalidBox {
            kind: FTYP,
            offset: SIGNATURE.len(),
        };
        for (list, allowed) in [
            (&b"J2P0"[..], [false, true, false]),
            (b"J2P1", [false, true, true]),
            (b"J2P0J2P1", [false, true, false]),
        ] {
            for (cs, allowed) in streams.iter().zip(allowed) {
                let f = branded(list, cs);
                let want = if allowed { vec![] } else { vec![ftyp.clone()] };
                assert_eq!(warned(&f), (want, !allowed), "{list:?}");
            }
        }
    }

    /// The pixels of `f`, parsed leniently and decoded as they come.
    fn pixels_lenient(f: &[u8]) -> Vec<u8> {
        let cs = crate::Codestream::parse(f, Mode::Lenient).unwrap();
        let req = crate::DecodeRequest::new();
        let img = crate::Decoder::new().decode(&cs, f, &req).unwrap();
        img.as_u8().unwrap().to_vec()
    }

    /// T.800 I.5.1: the signature box's contents are 0D 0A 87 0A, which a
    /// transfer that clears bit 7 or rewrites line endings damages.
    #[test]
    fn a_damaged_signature_is_not_jpeg_2000() {
        assert_eq!(
            SIGNATURE,
            &[
                0, 0, 0, 0x0C, 0x6A, 0x50, 0x20, 0x20, 0x0D, 0x0A, 0x87, 0x0A
            ]
        );
        let cs = lossless(&samples(1), 8, 1);
        let plain = jp2(&[ihdr(1), boxed(b"colr", &GREYSCALE)], &cs);
        strict(&plain);
        let rest = &plain[SIGNATURE.len()..];
        for (contents, name) in [
            (&[0x0D, 0x0A, 0x07, 0x0A][..], "bit 7 cleared"),
            (&[0x0A, 0x87, 0x0A], "CR LF made LF"),
            (&[0x0D, 0x0D, 0x0A, 0x87, 0x0A], "LF made CR LF"),
            (&[0x0D, 0x0A, 0x87, 0x0D, 0x0A], "the last LF made CR LF"),
            (&[0x0D, 0x87, 0x0A], "CR LF made CR"),
        ] {
            // The length the box was written with, and the length it has.
            for len in [12, 8 + contents.len() as u8] {
                let f = [&[0, 0, 0, len][..], b"jP  ", contents, rest].concat();
                for mode in [Mode::Lenient, Mode::Strict] {
                    assert_eq!(
                        crate::Codestream::parse(&f, mode).err(),
                        Some(Error::NotJpeg2000),
                        "{name}"
                    );
                }
                assert_eq!(crate::probe(&f).err(), Some(Error::NotJpeg2000), "{name}");
            }
        }
    }

    /// T.800 Tables I.16 and I.17: types 0 colour, 1 opacity, 2
    /// premultiplied opacity and 65535 unspecified; associations 0 the
    /// whole image, 65535 none, and otherwise a colour. A channel may have
    /// several descriptions (I.5.3.6).
    #[test]
    fn channel_types_and_associations_are_read_strictly() {
        assert_eq!(
            cdef(&[(3, 2, 0), (1, 0, 0x0102)]),
            boxed(b"cdef", &[0, 2, 0, 3, 0, 2, 0, 0, 0, 1, 0, 0, 1, 2])
        );
        let cs = lossless(&samples(4), 8, 4);
        let colours = [(0, 0, 1), (1, 0, 2), (2, 0, 3)];
        for last in [
            &[(3, 2, 0)][..],
            &[(3, 1, 0)],
            &[(3, 1, 2)],
            &[(3, 2, 3)],
            &[(3, 1, 1), (3, 1, 2)],
            &[(3, 65535, 65535)],
            &[(3, 65535, 0)],
        ] {
            let defs = [&colours[..], last].concat();
            let f = jp2(&[ihdr(4), boxed(b"colr", &SRGB), cdef(&defs)], &cs);
            let want: Vec<_> = defs
                .iter()
                .map(|&(c, k, a)| ChannelDefinition::new(c, k, a))
                .collect();
            assert_eq!(strict(&f).jp2_header().unwrap().channels, want);
        }
        assert_eq!(
            (
                ChannelDefinition::COLOUR,
                ChannelDefinition::OPACITY,
                ChannelDefinition::PREMULTIPLIED_OPACITY,
                ChannelDefinition::UNSPECIFIED,
                ChannelDefinition::WHOLE_IMAGE,
                ChannelDefinition::NO_ASSOCIATION,
            ),
            (0, 1, 2, 65535, 0, 65535)
        );
    }

    /// T.800 I.5.3.6 and Table I.18: a colour channel's association names
    /// its colour, 1 red, 2 green and 3 blue, whatever the channel's place
    /// among the components, and a decode gives the colours in order with
    /// the other channels after them.
    #[test]
    fn channels_are_decoded_in_the_order_of_their_colours() {
        let px = samples(4);
        let cs = lossless(&px, 8, 4);
        // Blue, green, red and opacity; then opacity, blue, red and green.
        for (defs, order) in [
            ([(0, 0, 3), (1, 0, 2), (2, 0, 1), (3, 1, 0)], [2, 1, 0, 3]),
            ([(0, 1, 0), (1, 0, 3), (2, 0, 1), (3, 0, 2)], [2, 3, 1, 0]),
            ([(3, 0, 1), (2, 2, 0), (1, 0, 2), (0, 0, 3)], [3, 1, 0, 2]),
        ] {
            let f = jp2(&[ihdr(4), boxed(b"colr", &SRGB), cdef(&defs)], &cs);
            let got = pixels(&f, crate::decode::PixelFormat::Rgba8);
            for (i, (got, src)) in got.chunks(4).zip(px.chunks(4)).enumerate() {
                assert_eq!(got, order.map(|c| src[c]), "pixel {i} of {defs:?}");
            }
        }
        let px = samples(3);
        let cs = lossless(&px, 8, 3);
        let f = jp2(
            &[
                ihdr(3),
                boxed(b"colr", &SRGB),
                cdef(&[(0, 0, 3), (1, 0, 2), (2, 0, 1)]),
            ],
            &cs,
        );
        let got = pixels(&f, crate::decode::PixelFormat::Rgb8);
        for (got, src) in got.chunks(3).zip(px.chunks(3)) {
            assert_eq!(got, [src[2], src[1], src[0]]);
        }
    }

    /// T.800 I.5.3.1 and I.5.3.2: where the components differ in depth or
    /// sign, BPC is 255 and a bits per component box gives each one's, its
    /// sign bit over its depth less 1, in the codestream's order.
    #[test]
    fn components_of_differing_depths_take_a_bits_per_component_box() {
        let deep: Vec<u16> = (0..64).map(|i| i * 61 % 4096).collect();
        let signed: Vec<i32> = (0..64).map(|i| i * 3 - 96).collect();
        let comps = [
            crate::encode::ComponentRef::new(&*deep, 8, 8, 8).precision(12, false),
            crate::encode::ComponentRef::new(&*signed, 8, 8, 8).precision(8, true),
        ];
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .build()
            .unwrap();
        let cs = crate::Encoder::new(params)
            .encode_components(&crate::encode::Components::new(8, 8, &comps))
            .unwrap();
        let f = jp2(
            &[
                boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 2, 0xFF, 7, 0, 0]),
                boxed(b"bpcc", &[0x0B, 0x87]),
                boxed(b"colr", &GREYSCALE),
                cdef(&[(0, 0, 1), (1, 65535, 65535)]),
            ],
            &cs,
        );
        let parsed = strict(&f);
        let h = parsed.jp2_header().unwrap();
        assert_eq!(h.bits_per_component, 255);
        assert_eq!(h.component_bits, [0x0B, 0x87]);
        let depths: Vec<_> = parsed
            .components()
            .iter()
            .map(|c| (c.precision - 1) | u8::from(c.signed) << 7)
            .collect();
        assert_eq!(depths, h.component_bits);
    }

    /// The image header box is 22 bytes, its header counted; its BPC is
    /// SIZ's depth and sign where every component has the same, C is 7,
    /// and UnkC and IPR are 0 or 1 (T.800 I.5.3.1, Table I.5). One that
    /// departs from any is warned of (`InvalidBox`, of the image header
    /// box), and refused in strict mode; leniently the image decodes as
    /// SIZ gives it.
    #[test]
    fn the_image_header_holds_the_fields_and_bits_i_5_3_1_gives_it() {
        let px = samples(1);
        let cs = lossless(&px, 8, 1);
        let with = |ihdr: Vec<u8>| jp2(&[ihdr, boxed(b"colr", &GREYSCALE)], &cs);
        let fields = |bpc, c, unknown, ipr| {
            boxed(
                b"ihdr",
                &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, bpc, c, unknown, ipr],
            )
        };
        strict(&with(fields(7, 7, 0, 0)));
        strict(&with(fields(7, 7, 1, 0)));
        let long = [&ihdr(1)[8..], &[0]].concat();
        for (ihdr, name) in [
            (fields(11, 7, 0, 0), "BPC of 12 bits"),
            (fields(0x87, 7, 0, 0), "BPC signed"),
            (fields(255, 7, 0, 0), "BPC 255 of alike components"),
            (fields(7, 0, 0, 0), "C 0"),
            (fields(7, 7, 5, 0), "UnkC 5"),
            (fields(7, 7, 0, 9), "IPR 9"),
            (
                boxed(b"ihdr", &ihdr(1)[8..18]),
                "HEIGHT, WIDTH and NC alone",
            ),
            (boxed(b"ihdr", &long), "a byte after IPR"),
            (xl_boxed(b"ihdr", &ihdr(1)[8..]), "an extended length"),
        ] {
            let f = with(ihdr);
            let invalid = Warning::InvalidBox {
                kind: IHDR,
                offset: SIGNATURE.len() + 20 + 8,
            };
            assert_eq!(warned(&f), (vec![invalid], true), "{name}");
            let cs = crate::Codestream::parse(&f, Mode::Lenient).unwrap();
            let req = crate::DecodeRequest::new();
            let img = crate::Decoder::new().decode(&cs, &f, &req).unwrap();
            assert_eq!(img.as_u8().unwrap(), px, "{name}");
        }
    }

    /// Where the components differ in depth or sign, the image header's
    /// BPC is 255 and a bits per component box gives SIZ's bits for each
    /// component (T.800 I.5.3.1, I.5.3.2); where they do not, the box is
    /// not found. A header without the box is warned of (`MissingBox`), a
    /// box that departs from SIZ, or of components all alike, is
    /// (`InvalidBox`, of the box), as is a BPC other than 255 (of the
    /// image header box), and strict mode refuses each.
    #[test]
    fn a_bits_per_component_box_gives_sizs_bits() {
        let deep: Vec<u16> = (0..64).map(|i| i * 61 % 4096).collect();
        let signed: Vec<i32> = (0..64).map(|i| i * 3 - 96).collect();
        let comps = [
            crate::encode::ComponentRef::new(&*deep, 8, 8, 8).precision(12, false),
            crate::encode::ComponentRef::new(&*signed, 8, 8, 8).precision(8, true),
        ];
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .build()
            .unwrap();
        let mixed = crate::Encoder::new(params)
            .encode_components(&crate::encode::Components::new(8, 8, &comps))
            .unwrap();
        let ihdr_of =
            |nc: u8, bpc: u8| boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, nc, bpc, 7, 0, 0]);
        let file = |bpc: u8, bpcc: Option<&[u8]>| {
            let mut boxes = vec![ihdr_of(2, bpc)];
            boxes.extend(bpcc.map(|b| boxed(b"bpcc", b)));
            boxes.push(boxed(b"colr", &GREYSCALE));
            boxes.push(cdef(&[(0, 0, 1), (1, 65535, 65535)]));
            jp2(&boxes, &mixed)
        };
        let ihdr_at = SIGNATURE.len() + 20 + 8;
        let bpcc_at = ihdr_at + 22;
        let bad_ihdr = Warning::InvalidBox {
            kind: IHDR,
            offset: ihdr_at,
        };
        let bad_bpcc = Warning::InvalidBox {
            kind: BPCC,
            offset: bpcc_at,
        };
        strict(&file(255, Some(&[0x0B, 0x87])));
        for (f, want, name) in [
            (
                file(255, None),
                vec![Warning::MissingBox { kind: BPCC }],
                "no box",
            ),
            (
                file(0x0B, Some(&[0x0B, 0x87])),
                vec![bad_ihdr.clone()],
                "BPC of the first",
            ),
            (
                file(255, Some(&[0x0B, 0x07])),
                vec![bad_bpcc.clone()],
                "a sign",
            ),
            (
                file(255, Some(&[0x0B, 0x88])),
                vec![bad_bpcc.clone()],
                "a depth",
            ),
            (
                file(255, Some(&[0x0B])),
                vec![bad_bpcc.clone()],
                "one too few",
            ),
            (
                file(255, Some(&[0x0B, 0x87, 0x07])),
                vec![bad_bpcc.clone()],
                "one too many",
            ),
        ] {
            assert_eq!(warned(&f), (want, true), "{name}");
        }
        // One 8-bit component: a box of its bits is not found, nor BPC 255.
        let cs = lossless(&samples(1), 8, 1);
        let grey = boxed(b"colr", &GREYSCALE);
        let bpcc = boxed(b"bpcc", &[0x07]);
        let f = jp2(&[ihdr_of(1, 7), bpcc.clone(), grey.clone()], &cs);
        assert_eq!(warned(&f), (vec![bad_bpcc.clone()], true));
        let f = jp2(&[ihdr_of(1, 255), bpcc, grey], &cs);
        assert_eq!(warned(&f), (vec![bad_ihdr, bad_bpcc], true));
    }

    /// A lossless codestream of one 8 by 8 component of `precision` bits,
    /// signed where `signed`, of `samples`.
    fn component(samples: &[i32], precision: u8, signed: bool) -> Vec<u8> {
        let comps =
            [crate::encode::ComponentRef::new(samples, 8, 8, 8).precision(precision, signed)];
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .build()
            .unwrap();
        crate::Encoder::new(params)
            .encode_components(&crate::encode::Components::new(8, 8, &comps))
            .unwrap()
    }

    /// The warnings of a lenient parse of `f`, and whether a strict one
    /// refuses it.
    fn warned(f: &[u8]) -> (Vec<Warning>, bool) {
        let cs = crate::Codestream::parse(f, Mode::Lenient).unwrap();
        let strict = crate::Codestream::parse(f, Mode::Strict);
        (cs.warnings().to_vec(), strict.is_err())
    }

    /// sRGB, greyscale and sYCC "shall be used with channels carrying
    /// unsigned values only" (T.800 Table I.10): a file whose first
    /// colour specification names one over a colour channel of signed
    /// values, a component's or a palette column's, is warned of
    /// (`InvalidBox`, of the colour specification box), and refused in
    /// strict mode. A signed channel of no colour is not.
    #[test]
    fn enumerated_colour_spaces_take_unsigned_channels_alone() {
        let values: Vec<i32> = (0..64).map(|i| i * 3 - 96).collect();
        let signed = component(&values, 8, true);
        let header = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 0x87, 7, 0, 0];
        let f = jp2(
            &[boxed(b"ihdr", &header), boxed(b"colr", &GREYSCALE)],
            &signed,
        );
        let colr = f.windows(4).position(|w| w == b"colr").unwrap() - 4;
        let invalid = Warning::InvalidBox {
            kind: *b"colr",
            offset: colr,
        };
        assert_eq!(warned(&f), (vec![invalid.clone()], true));
        // A signed palette column as grey, and as a channel of no colour.
        let index = component(&(0..64).map(|i| i % 2).collect::<Vec<_>>(), 1, false);
        let one_bit = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 0, 7, 0, 0];
        // Two entries of an unsigned and a signed 8-bit column.
        let pclr = boxed(b"pclr", &[0, 2, 2, 7, 0x87, 0, 0x80, 255, 0x7F]);
        let cmap = |columns: &[u8]| {
            let b: Vec<u8> = columns.iter().flat_map(|&c| [0, 0, 1, c]).collect();
            boxed(b"cmap", &b)
        };
        let grey = boxed(b"colr", &GREYSCALE);
        let f = jp2(
            &[
                boxed(b"ihdr", &one_bit),
                grey.clone(),
                pclr.clone(),
                cmap(&[1]),
            ],
            &index,
        );
        let (got, refused) = warned(&f);
        assert!(
            refused && matches!(got[..], [Warning::InvalidBox { kind, .. }] if kind == *b"colr"),
            "{got:?}"
        );
        let f = jp2(
            &[
                boxed(b"ihdr", &one_bit),
                grey,
                pclr,
                cmap(&[0, 1]),
                cdef(&[(0, 0, 1), (1, 65535, 65535)]),
            ],
            &index,
        );
        strict(&f);
    }

    /// "All opacity channels shall be mapped from unsigned components"
    /// (T.800 Table I.16): a file whose channel definitions make a signed
    /// component, or a signed palette column, opacity or premultiplied
    /// opacity is warned of (`InvalidBox`, of the channel definition box),
    /// and refused in strict mode. Unsigned opacity is not.
    #[test]
    fn opacity_comes_of_unsigned_components_alone() {
        let grey: Vec<i32> = (0..64).map(|i| i * 3).collect();
        let codestream = |signed: bool| {
            let offset = if signed { 96 } else { 0 };
            let alpha: Vec<i32> = (0..64).map(|i| i * 3 - offset).collect();
            let comps = [
                crate::encode::ComponentRef::new(&*grey, 8, 8, 8).precision(8, false),
                crate::encode::ComponentRef::new(&*alpha, 8, 8, 8).precision(8, signed),
            ];
            let params = crate::EncodeParams::builder()
                .reversible(true)
                .build()
                .unwrap();
            crate::Encoder::new(params)
                .encode_components(&crate::encode::Components::new(8, 8, &comps))
                .unwrap()
        };
        let file = |signed: bool, kind: u16, association: u16| {
            let mut boxes = if signed {
                vec![
                    boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 2, 0xFF, 7, 0, 0]),
                    boxed(b"bpcc", &[0x07, 0x87]),
                ]
            } else {
                vec![ihdr(2)]
            };
            boxes.push(boxed(b"colr", &GREYSCALE));
            boxes.push(cdef(&[(0, 0, 1), (1, kind, association)]));
            jp2(&boxes, &codestream(signed))
        };
        let cdef_at = |f: &[u8]| f.windows(4).position(|w| w == b"cdef").unwrap() - 4;
        for kind in [1, 2] {
            for association in [0, 1] {
                let f = file(true, kind, association);
                let invalid = Warning::InvalidBox {
                    kind: *b"cdef",
                    offset: cdef_at(&f),
                };
                assert_eq!(warned(&f), (vec![invalid], true), "{kind}, {association}");
                strict(&file(false, kind, association));
            }
        }
        // Through a palette, an unsigned and a signed 8-bit column.
        let index = component(&(0..64).map(|i| i % 2).collect::<Vec<_>>(), 1, false);
        let one_bit = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 0, 7, 0, 0];
        let through = |signed: bool| {
            let b = if signed { 0x87 } else { 7 };
            let pclr = boxed(b"pclr", &[0, 2, 2, 7, b, 0, 0, 255, 0x7F]);
            let cmap = boxed(b"cmap", &[0, 0, 1, 0, 0, 0, 1, 1]);
            let defs = cdef(&[(0, 0, 1), (1, 1, 0)]);
            let grey = boxed(b"colr", &GREYSCALE);
            jp2(&[boxed(b"ihdr", &one_bit), grey, pclr, cmap, defs], &index)
        };
        let (got, refused) = warned(&through(true));
        assert!(
            refused && matches!(got[..], [Warning::InvalidBox { kind, .. }] if kind == *b"cdef"),
            "{got:?}"
        );
        strict(&through(false));
    }

    /// "There shall be either exactly one opacity channel, exactly one
    /// pre-multiplied opacity channel, or neither associated with a single
    /// colour channel in an image" (T.800 I.5.3.6): an RGB file of two
    /// opacity channels for one colour, its own or the whole image's, is
    /// warned of (`InvalidBox`, of the channel definition box) and refused
    /// in strict mode. Each colour may have its own, and one channel may be
    /// the opacity of several.
    #[test]
    fn a_colour_has_one_opacity_channel_at_most() {
        let cs = lossless(&samples(5), 8, 5);
        let colours = [(0, 0, 1), (1, 0, 2), (2, 0, 3)];
        let file = |extra: &[(u16, u16, u16)]| {
            let defs = [&colours[..], extra].concat();
            jp2(&[ihdr(5), boxed(b"colr", &SRGB), cdef(&defs)], &cs)
        };
        for extra in [
            &[(3, 1, 0), (4, 2, 0)][..],
            &[(3, 1, 1), (4, 2, 1)],
            &[(3, 2, 3), (4, 1, 0)],
            &[(3, 1, 0), (4, 1, 2)],
        ] {
            let f = file(extra);
            let invalid = Warning::InvalidBox {
                kind: *b"cdef",
                offset: f.windows(4).position(|w| w == b"cdef").unwrap() - 4,
            };
            assert_eq!(warned(&f), (vec![invalid], true), "{extra:?}");
        }
        for extra in [
            &[(3, 1, 1), (4, 2, 2)][..],
            &[(3, 1, 3), (4, 1, 2)],
            &[(3, 1, 1), (3, 1, 2), (4, 2, 3)],
            &[(3, 2, 0), (4, 65535, 65535)],
        ] {
            strict(&file(extra));
        }
    }

    /// Table I.19 allows a channel definition box 65,535 descriptions, and
    /// I.5.3.6 several of one channel; a component mapping box holds as
    /// many channels as its length gives (I.5.3.5). A parse checks them in
    /// steps that grow with their number, not with its square: a box of
    /// one colour and then 65,534 times the opacity of the whole image,
    /// and a JPH file's 65,535 channels of one colour, each a palette's,
    /// parse strictly, each mapping entry and description looked at a few
    /// times.
    #[test]
    fn many_channel_descriptions_are_checked_in_steps_that_grow_with_them() {
        let grey = lossless(&samples(1), 8, 1);
        let opacities = |n: u16| {
            let mut defs = vec![(0, 0, 1)];
            defs.extend((1..n).map(|_| (0, 1, 0)));
            jp2(&[ihdr(1), boxed(b"colr", &GREYSCALE), cdef(&defs)], &grey)
        };
        let ht = lossless_ht(&samples(1), 8, 1);
        let palette = |n: u16| {
            let cmap: Vec<u8> = (0..n).flat_map(|_| [0, 0, 1, 0]).collect();
            let defs: Vec<_> = (0..n).map(|i| (i, 0, 1)).collect();
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(&[
                    ihdr(1),
                    boxed(b"colr", &GREYSCALE),
                    boxed(b"pclr", &[0, 2, 1, 7, 10, 20]),
                    boxed(b"cmap", &cmap),
                    cdef(&defs),
                ]),
                boxed(b"jp2c", &ht),
            ])
        };
        // A small box first, whose square of steps is quick to count.
        for n in [1000, 65535] {
            for (f, name) in [(opacities(n), "opacities"), (palette(n), "palette")] {
                for mode in [Mode::Lenient, Mode::Strict] {
                    STEPS.with(|s| s.set(0));
                    let cs = crate::Codestream::parse(&f, mode).unwrap();
                    assert_eq!(cs.warnings(), [], "{name} of {n}");
                    let steps = STEPS.with(std::cell::Cell::get);
                    assert!(steps <= 8 * usize::from(n), "{name} of {n}: {steps} steps");
                }
            }
        }
    }

    /// T.800 I.5.3.6: a file of auxiliary channels holds a channel
    /// definition box, and one of its colours alone in their order holds
    /// none; Table I.16 reserves types past 2 but 65535, which T.814 Table
    /// D.4 gives a JPH file 3 of; Tables I.17 and I.18 have an association
    /// name a colour of the colour space; Table I.19 has the box hold N
    /// descriptions, N at least 1, and no more. A JPH file without a colour
    /// specification has no colour channel (T.814 D.2). I.5.3.5 has a
    /// component mapping box hold whole entries, and PCOL 0 where MTYP is
    /// 0. A file that breaks one is warned of (`MissingBox` of the channel
    /// definition box where it lacks one, `InvalidBox` naming the box
    /// otherwise), and refused in strict mode; its decode is as before.
    #[test]
    fn channel_definitions_and_mappings_are_held_to_tables_i14_to_i19() {
        let rgba = lossless(&samples(4), 8, 4);
        let rgb = lossless(&samples(3), 8, 3);
        let colr = |space: u8| boxed(b"colr", &[1, 0, 0, 0, 0, 0, space]);
        let invalid = |f: &[u8], kind: &[u8; 4]| Warning::InvalidBox {
            kind: *kind,
            offset: f.windows(4).position(|w| w == kind).unwrap() - 4,
        };
        let missing = Warning::MissingBox { kind: CDEF };
        // sRGB over four components, and greyscale over three.
        for (boxes, cs) in [
            (vec![ihdr(4), colr(16)], &rgba),
            (vec![ihdr(3), colr(17)], &rgb),
        ] {
            let f = jp2(&boxes, cs);
            assert_eq!(warned(&f), (vec![missing.clone()], true));
        }
        let colours = [(0, 0, 1), (1, 0, 2), (2, 0, 3)];
        // Types 3 and 7; colour 4 of three; opacity of colour 9.
        for last in [(3, 3, 1), (3, 7, 0), (3, 0, 4), (3, 1, 9)] {
            let defs = [&colours[..], &[last]].concat();
            let f = jp2(&[ihdr(4), colr(16), cdef(&defs)], &rgba);
            assert_eq!(warned(&f), (vec![invalid(&f, b"cdef")], true), "{last:?}");
        }
        // The three colours in order, which need no box.
        let f = jp2(&[ihdr(3), colr(16), cdef(&colours)], &rgb);
        assert_eq!(warned(&f), (vec![invalid(&f, b"cdef")], true));
        // Bytes after the descriptions; none.
        let defs = [&colours[..], &[(3, 1, 0)]].concat();
        let mut tail = cdef(&defs);
        tail.extend_from_slice(&[0, 9, 0, 9]);
        tail[3] += 4;
        let mut empty = cdef(&[]);
        empty.extend_from_slice(&cdef(&defs)[10..]);
        empty[3] = empty.len() as u8;
        for b in [tail, empty] {
            let f = jp2(&[ihdr(4), colr(16), b], &rgba);
            assert_eq!(warned(&f), (vec![invalid(&f, b"cdef")], true));
        }
        strict(&jp2(&[ihdr(4), colr(16), cdef(&defs)], &rgba));
        // A JPH file without a colour specification, its colour space
        // unknown: colour channels, and an application's own.
        let unknown = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 4, 7, 7, 1, 0]);
        let ht = lossless_ht(&samples(4), 8, 4);
        let jph = |defs: &[(u16, u16, u16)]| {
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(&[unknown.clone(), cdef(defs)]),
                boxed(b"jp2c", &ht),
            ])
        };
        let f = jph(&[(0, 0, 1), (1, 0, 2), (2, 0, 3), (3, 1, 0)]);
        assert_eq!(warned(&f), (vec![invalid(&f, b"cdef")], true));
        strict(&jph(&[(0, 3, 1), (1, 3, 2), (2, 3, 700), (3, 1, 0)]));
        // A palette's mapping: PCOL 5 for direct use, and two bytes over.
        let index = lossless(&samples(1), 8, 1);
        let pclr = boxed(b"pclr", &[0, 2, 3, 7, 7, 7, 10, 20, 30, 40, 50, 60]);
        let entries = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2];
        let mut pcol = entries.to_vec();
        pcol[10..].copy_from_slice(&[0, 5]);
        let over = [&entries[..], &[9, 9]].concat();
        for cmap in [pcol, over] {
            let f = jp2(
                &[ihdr(1), colr(16), pclr.clone(), boxed(b"cmap", &cmap)],
                &index,
            );
            assert_eq!(warned(&f), (vec![invalid(&f, b"cmap")], true));
        }
        strict(&jp2(
            &[ihdr(1), colr(16), pclr, boxed(b"cmap", &entries)],
            &index,
        ));
    }

    /// Without a channel definition box channel i is colour i + 1, and
    /// every colour the colour space needs has a channel (T.800 I.5.3.6);
    /// a component mapping box makes as many channels as it holds entries
    /// (I.5.3.5). sRGB over one component or two, sYCC over one and an RGB
    /// profile over one, with no channel definitions, are warned of
    /// (`InvalidBox`, of the colour specification box), and so is a
    /// palette's component mapping box of no entry (of that box); strict
    /// mode refuses each, as the writer does. Leniently each decodes as
    /// before, the palette and its empty mapping ignored, and an sRGB
    /// decode of too few channels fails.
    #[test]
    fn every_colour_of_the_colour_space_needs_a_channel() {
        use crate::colour::test_profiles::{gamma, profile, xyz};
        let rgb_profile = profile(
            b"scnr",
            b"RGB ",
            &[
                (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
                (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
                (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
                (b"rTRC", gamma(1.0)),
                (b"gTRC", gamma(1.0)),
                (b"bTRC", gamma(1.0)),
            ],
        );
        let colr = |space: u8| boxed(b"colr", &[1, 0, 0, 0, 0, 0, space]);
        let icc = boxed(b"colr", &[&[2, 0, 0][..], &rgb_profile].concat());
        let invalid = |f: &[u8], kind: &[u8; 4]| Warning::InvalidBox {
            kind: *kind,
            offset: f.windows(4).position(|w| w == kind).unwrap() - 4,
        };
        let one = lossless(&samples(1), 8, 1);
        let two = lossless(&samples(2), 8, 2);
        let pclr = boxed(b"pclr", &[0, 2, 3, 7, 7, 7, 10, 20, 30, 40, 50, 60]);
        for (f, kind, name) in [
            (jp2(&[ihdr(1), colr(16)], &one), b"colr", "sRGB over one"),
            (jp2(&[ihdr(2), colr(16)], &two), b"colr", "sRGB over two"),
            (jp2(&[ihdr(1), colr(18)], &one), b"colr", "sYCC over one"),
            (jp2(&[ihdr(1), icc.clone()], &one), b"colr", "RGB profile"),
            (
                jp2(
                    &[ihdr(1), colr(17), pclr.clone(), boxed(b"cmap", &[])],
                    &one,
                ),
                b"cmap",
                "an empty mapping",
            ),
        ] {
            assert_eq!(warned(&f), (vec![invalid(&f, kind)], true), "{name}");
            let cs = crate::Codestream::parse(&f, Mode::Lenient).unwrap();
            let decode = |req: &crate::DecodeRequest<'_>| {
                crate::Decoder::new().decode(&cs, &f, req).map(|_| ())
            };
            decode(&crate::DecodeRequest::new()).unwrap();
            let srgb = decode(&crate::DecodeRequest::new().srgb(true));
            if kind == b"colr" {
                assert!(matches!(srgb, Err(Error::Invalid { .. })), "{name}");
            }
        }
        // Each colour with a channel: grey over one, sRGB over three, a
        // palette's three columns, and the profile over three.
        let three = lossless(&samples(3), 8, 3);
        strict(&jp2(&[ihdr(1), colr(17)], &one));
        strict(&jp2(&[ihdr(3), colr(16)], &three));
        strict(&jp2(&[ihdr(3), icc], &three));
        let entries = [0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2];
        strict(&jp2(
            &[ihdr(1), colr(16), pclr, boxed(b"cmap", &entries)],
            &one,
        ));
    }

    /// The channel rules of T.800 I.5.3.6 count the colours of the colour
    /// space the file gives, whether an sRGB decode converts it or not: a
    /// restricted RGB profile that also holds a transform by lookup tables,
    /// and H.273's code points of BT.2100 PQ, each have three colours, so
    /// that either over too few channels is warned of (`InvalidBox` of the
    /// colour specification box), as sRGB is.
    #[test]
    fn colours_are_counted_whatever_an_srgb_decode_converts() {
        use crate::colour::test_profiles::{gamma, profile, tag_data, xyz};
        let tabled = profile(
            b"scnr",
            b"RGB ",
            &[
                (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
                (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
                (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
                (b"rTRC", gamma(1.0)),
                (b"gTRC", gamma(1.0)),
                (b"bTRC", gamma(1.0)),
                (b"A2B0", tag_data(b"mAB ", &[3, 3, 0, 0])),
            ],
        );
        let icc = boxed(b"colr", &[&[2, 0, 0][..], &tabled].concat());
        let one = lossless(&samples(1), 8, 1);
        let three = lossless(&samples(3), 8, 3);
        let invalid = |f: &[u8]| Warning::InvalidBox {
            kind: COLR,
            offset: f.windows(4).position(|w| w == b"colr").unwrap() - 4,
        };
        let f = jp2(&[ihdr(1), icc.clone()], &one);
        assert_eq!(warned(&f), (vec![invalid(&f)], true));
        strict(&jp2(&[ihdr(3), icc], &three));
        // PQ: BT.2020's primaries, transfer 16 and matrix 9, in a JPH file.
        let pq = boxed(b"colr", &[5, 0, 0, 0, 9, 0, 16, 0, 9, 0]);
        let jph = |nc: u8, cs: &[u8]| {
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(&[ihdr(nc), pq.clone()]),
                boxed(b"jp2c", cs),
            ])
        };
        let f = jph(2, &lossless_ht(&samples(2), 8, 2));
        assert_eq!(warned(&f), (vec![invalid(&f)], true));
        strict(&jph(3, &lossless_ht(&samples(3), 8, 3)));
        strict(&jph(1, &lossless_ht(&samples(1), 8, 1)));
    }

    /// An HTJ2K codestream of `px`, as [`lossless`] makes one.
    fn lossless_ht(px: &[u8], w: u32, channels: u8) -> Vec<u8> {
        let stride = w as usize * usize::from(channels);
        let h = (px.len() / stride) as u32;
        let image = crate::ImageRef::new(px, w, h, stride, channels);
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .colour_transform(Some(false))
            .block_style(crate::encode::BlockStyle::HT)
            .build()
            .unwrap();
        crate::Encoder::new(params).encode(&image).unwrap()
    }

    /// A file that names the JPH brand, as its own or among those it is
    /// compatible with, is a JPH file (T.814 D.3), and reads as a JP2 file
    /// does.
    #[test]
    fn a_jph_file_is_read_by_its_brand() {
        let px = samples(3);
        let cs = lossless_ht(&px, 8, 3);
        let header = header_box(&[ihdr(3), boxed(b"colr", &SRGB)]);
        for (ftyp, jph) in [
            (&b"jph \0\0\0\0jph "[..], true),
            (b"jph \0\0\0\0jph jp2 ", true),
            (b"abcd\0\0\0\0wxyzjph ", true),
            (b"jp2 \0\0\0\0jp2 ", false),
        ] {
            let f = file_of(&[boxed(b"ftyp", ftyp), header.clone(), boxed(b"jp2c", &cs)]);
            let h = strict(&f).jp2_header().cloned().unwrap();
            assert_eq!((h.jph, &*h.colour), (jph, &[Colour::SRGB][..]), "{ftyp:?}");
            assert_eq!(pixels(&f, crate::decode::PixelFormat::Rgb8), px, "{ftyp:?}");
        }
    }

    /// A JP2 file "shall contain the value 'jp2\040' in one of the CLi
    /// fields" (T.800 I.5.2), and of a JPH file "One CLi field shall be
    /// equal to the value 'jph\040'" and the brand 'jph\040' (T.814 D.3);
    /// its codestream box holds an HTJ2K codestream, whose Rsiz sets bit 14
    /// (D.5, A.2). A file that breaks one is warned of (`InvalidBox`, of
    /// the file type box or the codestream box) and refused in strict
    /// mode, and read as its brands say. A file of another brand that
    /// names JP2 or JPH among those it is compatible with is read without
    /// a warning.
    #[test]
    fn a_file_type_box_lists_its_own_brand() {
        let px = samples(3);
        let (part1, ht) = (lossless(&px, 8, 3), lossless_ht(&px, 8, 3));
        let header = header_box(&[ihdr(3), boxed(b"colr", &SRGB)]);
        let file = |ftyp: &[u8], cs: &[u8]| {
            file_of(&[boxed(b"ftyp", ftyp), header.clone(), boxed(b"jp2c", cs)])
        };
        let ftyp = Warning::InvalidBox {
            kind: FTYP,
            offset: SIGNATURE.len(),
        };
        // No list; a list without JP2; JP2 and JPH under JP2's brand; JPH
        // under its own brand but not in the list.
        for (types, cs, jph) in [
            (&b"jp2 \0\0\0\0"[..], &part1, false),
            (b"jp2 \0\0\0\0jpx ", &part1, false),
            (b"jp2 \0\0\0\0jp2 jph ", &ht, true),
            (b"jph \0\0\0\0jp2 ", &ht, true),
        ] {
            let f = file(types, cs);
            assert_eq!(warned(&f), (vec![ftyp.clone()], true), "{types:?}");
            let parsed = crate::Codestream::parse(&f, Mode::Lenient).unwrap();
            assert_eq!(parsed.jp2_header().unwrap().jph, jph, "{types:?}");
        }
        // A JPH file of a Part 1 codestream.
        let f = file(b"jph \0\0\0\0jph ", &part1);
        let codestream = Warning::InvalidBox {
            kind: JP2C,
            offset: f.len() - part1.len() - 8,
        };
        assert_eq!(warned(&f), (vec![codestream], true));
        // Files of other brands that JP2 and JPH readers read.
        for types in [
            &b"jpx \0\0\0\0jpx jp2 "[..],
            b"abcd\0\0\0\0wxyzjph ",
            b"jp2 \0\0\0\x07abcdjp2 ",
        ] {
            let jph = types.ends_with(b"jph ");
            strict(&file(types, if jph { &ht } else { &part1 }));
        }
    }

    /// A JPH file's colour specification may give any ICC profile (method
    /// 3) or H.273's code points (method 5), and it need give none where
    /// its image header says the colour space is unknown (T.814 D.2,
    /// D.4). In a JP2 file those methods are ignored, and the box is
    /// missed.
    #[test]
    fn a_jph_files_colour_methods_are_read() {
        let cs = lossless_ht(&samples(3), 8, 3);
        let file = |brand: &[u8; 4], boxes: &[Vec<u8>]| {
            let ftyp = [&brand[..], &[0; 4], brand].concat();
            file_of(&[
                boxed(b"ftyp", &ftyp),
                header_box(boxes),
                boxed(b"jp2c", &cs),
            ])
        };
        let colours = |f: &[u8]| {
            let (_, h, _) = read(f, &mut lenient()).unwrap();
            h.colour
        };
        // BT.709's primaries, sRGB's transfer, no matrix, full range.
        let srgb = boxed(b"colr", &[5, 0, 0, 0, 1, 0, 13, 0, 0, 0x80]);
        let parameterised = Colour::Parameterised {
            primaries: 1,
            transfer: 13,
            matrix: 0,
            full_range: true,
        };
        let f = file(b"jph ", &[ihdr(3), srgb.clone()]);
        assert_eq!(colours(&f), std::slice::from_ref(&parameterised));
        let header = strict(&f).jp2_header().cloned();
        assert_eq!(
            crate::colour::Conversion::of(header.as_ref(), 3).unwrap(),
            crate::colour::Conversion::Srgb(3)
        );
        let profile = boxed(b"colr", &[3, 0, 0, 9, 8, 7]);
        let f = file(b"jph ", &[ihdr(3), profile.clone()]);
        assert_eq!(colours(&f), [Colour::Icc(vec![9, 8, 7])]);
        // A box cut short of its code points is damage.
        let short = boxed(b"colr", &[5, 0, 0, 0, 1, 0, 13]);
        assert!(matches!(
            read(&file(b"jph ", &[ihdr(3), short]), &mut lenient()),
            Err(Error::Invalid { .. })
        ));
        // A JP2 reader knows neither method.
        for b in [srgb, profile] {
            assert_eq!(colours(&file(b"jp2 ", &[ihdr(3), b])), []);
        }

        // UnkC, the image header's second-last byte.
        let mut unknown = ihdr(3);
        let at = unknown.len() - 2;
        unknown[at] = 1;
        let missing = Warning::MissingBox { kind: COLR };
        for (brand, boxes, warned) in [
            (b"jph ", &[unknown.clone()], false),
            (b"jph ", &[ihdr(3)], true),
            (b"jp2 ", &[unknown], true),
        ] {
            let mut w = lenient();
            read(&file(brand, boxes), &mut w).unwrap();
            let expected: &[Warning] = if warned {
                std::slice::from_ref(&missing)
            } else {
                &[]
            };
            assert_eq!(w.into_vec(), expected, "{brand:?}");
        }
    }

    /// A parameterised colour space over one channel is luma alone, the
    /// channel counted as the codestream and the component mapping make
    /// it: an image header of another component count, or none, which a
    /// reader passes over for the codestream's (T.800 I.5.3.1), and a
    /// palette of one column, convert to grey.
    #[test]
    fn a_parameterised_colour_space_of_one_channel_is_grey() {
        use crate::decode::PixelFormat;
        let px = samples(1);
        let cs = lossless_ht(&px, 8, 1);
        // BT.709's primaries, sRGB's transfer, no matrix, full range.
        let colr = boxed(b"colr", &[5, 0, 0, 0, 1, 0, 13, 0, 0, 0x80]);
        let file = |header: &[Vec<u8>]| {
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(header),
                boxed(b"jp2c", &cs),
            ])
        };
        let srgb = |f: &[u8]| {
            let parsed = crate::Codestream::parse(f, Mode::Lenient).unwrap();
            let req = crate::DecodeRequest::new().srgb(true);
            let img = crate::Decoder::new().decode(&parsed, f, &req).unwrap();
            assert_eq!(parsed.decoded_shape(&req).unwrap().format, img.format());
            (img.format(), img.as_u8().unwrap().to_vec())
        };
        let grey = (PixelFormat::Gray8, px.clone());
        for header in [
            vec![ihdr(1), colr.clone()],
            vec![ihdr(3), colr.clone()],
            vec![colr.clone()],
        ] {
            assert_eq!(srgb(&file(&header)), grey);
        }
        // Each sample through a palette of one column, its value inverted.
        let mut pclr = vec![1, 0, 1, 7];
        pclr.extend((0..=255u8).rev());
        let mapped = file(&[
            ihdr(1),
            colr,
            boxed(b"pclr", &pclr),
            boxed(b"cmap", &[0, 0, 1, 0]),
        ]);
        let inverted = px.iter().map(|&v| 255 - v).collect();
        assert_eq!(srgb(&mapped), (PixelFormat::Gray8, inverted));
    }

    /// An ICC profile that holds a transform by lookup tables for
    /// rendering intent 0 beside its curves and matrix, a JPH file's of any
    /// class (method 3, T.814 D.4.2) or a JP2 file's restricted one
    /// (method 2), is not converted to sRGB (`Unsupported`): colour
    /// management would convert by the tables. A decode that does not
    /// convert reads no profile.
    #[test]
    fn an_icc_profile_of_lookup_tables_is_not_converted() {
        use crate::colour::test_profiles::{gamma, profile, tag_data, xyz};
        let px = samples(3);
        let profile = |table: Option<&[u8; 4]>| {
            let mut tags = vec![
                (b"rXYZ", xyz(0.4361, 0.2225, 0.0139)),
                (b"gXYZ", xyz(0.3851, 0.7169, 0.0971)),
                (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
                (b"rTRC", gamma(1.0)),
                (b"gTRC", gamma(1.0)),
                (b"bTRC", gamma(1.0)),
            ];
            tags.extend(table.map(|t| (t, tag_data(b"mAB ", &[3, 3, 0, 0]))));
            profile(b"scnr", b"RGB ", &tags)
        };
        for (brand, method, cs) in [
            (b"jph ", 3, lossless_ht(&px, 8, 3)),
            (b"jp2 ", 2, lossless(&px, 8, 3)),
        ] {
            for table in [None, Some(b"A2B0"), Some(b"B2A0")] {
                let colr = [&[method, 0, 0][..], &profile(table)].concat();
                let f = file_of(&[
                    boxed(b"ftyp", &[&brand[..], &[0; 4], brand].concat()),
                    header_box(&[ihdr(3), boxed(b"colr", &colr)]),
                    boxed(b"jp2c", &cs),
                ]);
                let parsed = strict(&f);
                let decode = |req: &crate::DecodeRequest<'_>| {
                    crate::Decoder::new().decode(&parsed, &f, req).map(|_| ())
                };
                let srgb = crate::DecodeRequest::new().srgb(true);
                let got = (decode(&srgb), parsed.decoded_shape(&srgb).map(|_| ()));
                if table.is_some() {
                    assert!(
                        matches!(
                            got,
                            (Err(Error::Unsupported(_)), Err(Error::Unsupported(_)))
                        ),
                        "{brand:?} {table:?}: {got:?}"
                    );
                } else {
                    assert_eq!(got, (Ok(()), Ok(())));
                }
                decode(&crate::DecodeRequest::new()).unwrap();
            }
        }
    }

    /// A JPH file's channels may share a colour, and name colours of the
    /// application's own, but only one is an opacity channel, of the
    /// whole image (T.814 D.6).
    #[test]
    fn a_jph_files_channels_may_share_a_colour() {
        let def = |channel, kind, association| ChannelDefinition {
            channel,
            kind,
            association,
        };
        let colour = ChannelDefinition::COLOUR;
        let bayer = [
            def(0, colour, 1),
            def(1, colour, 2),
            def(2, colour, 2),
            def(3, colour, 3),
        ];
        assert!(channels_allowed(&bayer, 4, 3, true));
        assert!(!channels_allowed(&bayer, 4, 3, false));
        let own = ChannelDefinition::APPLICATION;
        let opacity = ChannelDefinition::OPACITY;
        let mut named = vec![def(0, own, 700), def(1, own, 700), def(2, opacity, 0)];
        assert!(channels_allowed(&named, 3, 0, true));
        // A second opacity channel, or one of a single colour.
        named[1] = def(1, ChannelDefinition::PREMULTIPLIED_OPACITY, 0);
        assert!(!channels_allowed(&named, 3, 0, true));
        named[1] = def(1, own, 700);
        named[2] = def(2, opacity, 1);
        assert!(!channels_allowed(&named, 3, 0, true));
    }

    /// A JPH file whose colour has two channels, as a Bayer pattern's
    /// greens (T.814 D.6.2), parses strictly. A conversion to sRGB takes
    /// the first channel of each colour, by channel number, and leaves the
    /// others out, so that none is read as the next colour or given as
    /// opacity; a decode that does not convert gives every channel, the
    /// colours in their order.
    #[test]
    fn an_srgb_decode_takes_one_channel_of_each_colour() {
        use crate::decode::PixelFormat;
        // A file of 8 by 8 pixels `px` and channel definitions `defs`.
        let file = |colr: u8, defs: &[(u16, u16, u16)], px: &[u8]| {
            let channels = (px.len() / 64) as u8;
            let mut boxes = vec![ihdr(channels), boxed(b"colr", &[1, 0, 0, 0, 0, 0, colr])];
            boxes.extend((!defs.is_empty()).then(|| cdef(defs)));
            file_of(&[
                boxed(b"ftyp", b"jph \0\0\0\0jph "),
                header_box(&boxes),
                boxed(b"jp2c", &lossless_ht(px, 8, channels)),
            ])
        };
        let decode = |f: &[u8], srgb: bool| {
            let cs = strict(f);
            let req = crate::DecodeRequest::new().srgb(srgb);
            let img = crate::Decoder::new().decode(&cs, f, &req).unwrap();
            assert_eq!(cs.decoded_shape(&req).unwrap().format, img.format());
            (img.format(), img.as_u8().unwrap().to_vec())
        };
        let px = samples(5);
        let take = |n: usize, channels: &[usize]| -> Vec<u8> {
            px.chunks(n)
                .flat_map(|p| channels.iter().map(|&c| p[c]))
                .collect()
        };
        // Red, green twice and blue; the definitions in either order.
        let four = take(5, &[0, 1, 2, 3]);
        for defs in [
            &[(0, 0, 1), (1, 0, 2), (2, 0, 2), (3, 0, 3)][..],
            &[(3, 0, 3), (2, 0, 2), (0, 0, 1), (1, 0, 2)],
        ] {
            let f = file(16, defs, &four);
            let want = (PixelFormat::Rgb8, take(5, &[0, 1, 3]));
            assert_eq!(decode(&f, true), want, "{defs:?}");
            assert_eq!(decode(&f, false), (PixelFormat::Rgba8, four.clone()));
        }
        // With the whole image's opacity after them.
        let f = file(
            16,
            &[(0, 0, 1), (1, 0, 2), (2, 0, 2), (3, 0, 3), (4, 1, 0)],
            &px,
        );
        assert_eq!(
            decode(&f, true),
            (PixelFormat::Rgba8, take(5, &[0, 1, 3, 4]))
        );
        // sYCC is converted from the first Cb channel and from Cr, as the
        // file of those three channels alone is.
        let f = file(18, &[(0, 0, 1), (1, 0, 2), (2, 0, 2), (3, 0, 3)], &four);
        let alone = file(18, &[], &take(5, &[0, 1, 3]));
        assert_eq!(decode(&f, true), decode(&alone, true));
    }

    /// T.800 I.5.3.1.1: rendered "lacking other rendering or expansion
    /// directives", an image takes its default size, its reference grid
    /// divided by M, the greatest common divisor of every component's
    /// subsampling (Formulas I-1 and I-2). Where every component is
    /// subsampled, an sRGB decode gives that size, as a decode of
    /// components subsampled alike does, at every reduction, for a region
    /// and for its shape; asked to upsample too, it takes the grid's.
    #[test]
    fn an_srgb_decode_renders_at_the_default_image_size() {
        use crate::decode::PixelFormat;
        use crate::encode::{ComponentRef, Components};
        fn half(s: &[u8]) -> ComponentRef<'_> {
            ComponentRef::new(s, 4, 4, 4).subsampling(2, 2)
        }
        let encode = |comps: &[ComponentRef<'_>], x0: u32, y0: u32| {
            let params = crate::EncodeParams::builder()
                .reversible(true)
                .colour_transform(Some(false))
                .jp2(crate::jp2::Jp2::new().colour(Colour::SRGB))
                .build()
                .unwrap();
            let image = Components::new(8, 8, comps).offset(x0, y0);
            crate::Encoder::new(params)
                .encode_components(&image)
                .unwrap()
        };
        let decode = |f: &[u8], req: &crate::DecodeRequest<'_>| {
            let cs = strict(f);
            let img = crate::Decoder::new().decode(&cs, f, req).unwrap();
            let shape = cs.decoded_shape(req).unwrap();
            assert_eq!((shape.width, shape.height), (img.width(), img.height()));
            (img.width(), img.height(), img.as_u8().unwrap().to_vec())
        };
        let srgb = crate::DecodeRequest::new().srgb(true);
        // Three components at every other point each way of an 8 by 8 grid
        // from (3, 1): M is 2, and the default size ceil(11 / 2) - ceil(3
        // / 2) by ceil(9 / 2) - ceil(1 / 2), 4 by 4.
        let a: Vec<u8> = (0..16).map(|i| (i * 13 + 7) as u8).collect();
        let b: Vec<u8> = a.iter().map(|v| 255 - v).collect();
        let f = encode(&[half(&a), half(&b), half(&a)], 3, 1);
        let rgb: Vec<u8> = (0..16).flat_map(|i| [a[i], b[i], a[i]]).collect();
        assert_eq!(decode(&f, &srgb), (4, 4, rgb.clone()));
        for reduce in [0, 1, 2] {
            let plain = crate::DecodeRequest::new().reduce(reduce);
            assert_eq!(decode(&f, &srgb.clone().reduce(reduce)), decode(&f, &plain));
        }
        let (w, h, px) = decode(&f, &srgb.clone().region(1, 2, 2, 2));
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, [&rgb[27..33], &rgb[39..45]].concat());
        // Asked to upsample, or to upsample alone, the grid's 8 by 8.
        for req in [
            srgb.clone().upsample(true),
            crate::DecodeRequest::new().upsample(true),
        ] {
            let (w, h, _) = decode(&f, &req);
            assert_eq!((w, h), (8, 8));
        }
        // Blue at every fourth point: M is still 2, and each blue sample
        // stands for two pixels each way, repeated or blended.
        let c: Vec<u8> = (0..4).map(|i| i * 80).collect();
        let quarter = ComponentRef::new(&*c, 2, 2, 2).subsampling(4, 4);
        let f = encode(&[half(&a), half(&b), quarter], 0, 0);
        let (w, h, px) = decode(&f, &srgb);
        assert_eq!((w, h), (4, 4));
        for (i, p) in px.chunks(3).enumerate() {
            let (x, y) = (i % 4, i / 4);
            assert_eq!(p, [a[i], b[i], c[y / 2 * 2 + x / 2]], "pixel {i}");
        }
        let smooth = srgb.clone().interpolate(true);
        let (_, _, whole) = decode(&f, &smooth);
        // Between the first two blue samples, and past the last.
        assert_eq!([whole[5], whole[8], whole[11]], [40, 80, 80]);
        for (x, y, rw, rh) in [(1, 1, 2, 2), (0, 3, 4, 1), (3, 0, 1, 4)] {
            let (pw, _, part) = decode(&f, &smooth.clone().region(x, y, rw, rh));
            let want: Vec<u8> = (y..y + rh)
                .flat_map(|row| {
                    let at = (row * 4 + x) as usize * 3;
                    whole[at..at + pw as usize * 3].to_vec()
                })
                .collect();
            assert_eq!(part, want, "{x}, {y}");
            let mut buf = vec![0u8; part.len()];
            let req = smooth.clone().region(x, y, rw, rh);
            let cs = strict(&f);
            let shape = cs.decoded_shape(&req).unwrap();
            let out =
                crate::decode::ImageMut::new(&mut buf, shape.width, shape.height, pw as usize * 3);
            crate::Decoder::new()
                .decode_into(&cs, &f, &req, out)
                .unwrap();
            assert_eq!(buf, part);
            assert_eq!(shape.format, PixelFormat::Rgb8);
        }
    }

    /// An HTJ2K codestream is written into a JPH file, whose brand and
    /// compatibility list name JPH alone (T.814 D.3), and a parameterised
    /// colour specification is written as method 5.
    #[test]
    fn an_htj2k_codestream_is_written_as_a_jph_file() {
        let px = samples(3);
        let image = crate::ImageRef::new(&px, 8, 8, 24, 3);
        let colour = Colour::Parameterised {
            primaries: 1,
            transfer: 13,
            matrix: 0,
            full_range: true,
        };
        let params = |style, colour: &Colour| {
            crate::EncodeParams::builder()
                .reversible(true)
                .block_style(style)
                .jp2(crate::jp2::Jp2::new().colour(colour.clone()))
                .build()
                .unwrap()
        };
        // A JP2 file holds no parameterised colour specification.
        let refused =
            crate::Encoder::new(params(crate::encode::BlockStyle::NONE, &colour)).encode(&image);
        assert!(matches!(refused, Err(Error::InvalidParameter(_))));
        for (style, brand, colour) in [
            (crate::encode::BlockStyle::HT, b"jph ", colour),
            (crate::encode::BlockStyle::NONE, b"jp2 ", Colour::SRGB),
        ] {
            let f = crate::Encoder::new(params(style, &colour))
                .encode(&image)
                .unwrap();
            let ftyp = [&brand[..], &[0; 4], brand].concat();
            assert_eq!(f[SIGNATURE.len()..][..20], boxed(b"ftyp", &ftyp));
            let cs = crate::Codestream::parse(&f, Mode::Lenient).unwrap();
            let h = cs.jp2_header().unwrap();
            let jph = style == crate::encode::BlockStyle::HT;
            assert_eq!(h.jph, jph);
            assert_eq!(h.colour, [colour]);
            let req = crate::DecodeRequest::new().format(crate::decode::PixelFormat::Rgb8);
            let img = crate::Decoder::new().decode(&cs, &f, &req).unwrap();
            assert_eq!(img.as_u8().unwrap(), px);
        }
    }

    /// T.800 I.3.4: the palette turns a sample of its component into a
    /// tuple of colours, so the sample is an index, and an index between
    /// two others names an entry of neither's colour. An upsampling decode
    /// that interpolates repeats the samples of a component the palette
    /// looks up, as one that does not, and interpolates the rest: here a
    /// 4 by 2 image of indices 0 and 6, black and orange, each over two
    /// pixels, and an opacity of 0 and 200, both subsampled 2 by 1, the
    /// palette's entry 3 white.
    #[test]
    fn an_interpolating_decode_repeats_a_palettes_indices() {
        let index: Vec<u8> = vec![0, 6, 0, 6];
        let alpha: Vec<u8> = vec![0, 200, 0, 200];
        let comps = [
            crate::encode::ComponentRef::new(&*index, 2, 2, 2).subsampling(2, 1),
            crate::encode::ComponentRef::new(&*alpha, 2, 2, 2).subsampling(2, 1),
        ];
        let params = crate::EncodeParams::builder()
            .reversible(true)
            .build()
            .unwrap();
        let cs = crate::Encoder::new(params)
            .encode_components(&crate::encode::Components::new(4, 2, &comps))
            .unwrap();
        let mut pclr = vec![0, 7, 3, 7, 7, 7];
        for entry in [
            [0, 0, 0],
            [1, 1, 1],
            [2, 2, 2],
            [255, 255, 255],
            [4, 4, 4],
            [5, 5, 5],
            [200, 100, 50],
        ] {
            pclr.extend_from_slice(&entry);
        }
        let f = jp2(
            &[
                boxed(b"ihdr", &[0, 0, 0, 2, 0, 0, 0, 4, 0, 2, 7, 7, 0, 0]),
                boxed(b"colr", &SRGB),
                boxed(b"pclr", &pclr),
                boxed(b"cmap", &[0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2, 0, 1, 0, 0]),
                cdef(&[(0, 0, 1), (1, 0, 2), (2, 0, 3), (3, 1, 0)]),
            ],
            &cs,
        );
        let parsed = strict(&f);
        let decode = |req: crate::DecodeRequest<'_>| {
            let req = req.format(crate::decode::PixelFormat::Rgba8);
            let img = crate::Decoder::new().decode(&parsed, &f, &req).unwrap();
            img.as_u8().unwrap()[..16].to_vec()
        };
        let (black, orange) = ([0, 0, 0], [200, 100, 50]);
        let row = |alpha: [u8; 4]| {
            let colours = [black, black, orange, orange];
            let px = colours.iter().zip(alpha);
            px.flat_map(|(c, a)| [c[0], c[1], c[2], a])
                .collect::<Vec<u8>>()
        };
        let up = crate::DecodeRequest::new().upsample(true);
        assert_eq!(decode(up.clone()), row([0, 0, 200, 200]));
        assert_eq!(decode(up.interpolate(true)), row([0, 100, 200, 200]));
        let srgb = crate::DecodeRequest::new().srgb(true);
        assert_eq!(decode(srgb.clone()), row([0, 0, 200, 200]));
        assert_eq!(decode(srgb.interpolate(true)), row([0, 100, 200, 200]));
    }
}
