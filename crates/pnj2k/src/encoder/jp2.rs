//! JP2 files around the codestreams an encode writes (T.800 Annex I): the
//! signature, file type and header boxes, then the codestream box. The
//! header is described in the decoder's own types, so a written file's
//! header reads back as the one asked for.

use crate::codestream::jp2::SIGNATURE;
use crate::codestream::{RSIZ_HT, Siz};
use crate::colour::Conversion;
use crate::{
    Error,
    jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2Header, Palette, Resolution},
};

/// JP2 metadata written around a codestream. See T.800 Annex I and
/// [`EncodeParamsBuilder::jp2`](super::EncodeParamsBuilder::jp2).
///
/// The image header comes from the codestream. Components with different
/// depths also get a bits-per-component box. An explicit colour specification
/// is used as given. Otherwise, the default is sRGB for at least three
/// colour channels and greyscale for fewer. Opacity channels do not count
/// toward that choice. An enumerated colour space takes colour channels of
/// unsigned values alone (T.800 Table I.10): an encode refuses a signed
/// one under it, which an ICC profile takes. An image of more channels than its colour space has
/// colours gets a channel definition box, whether or not definitions are
/// supplied ([`Jp2::channels`]). Optional palette and resolution metadata
/// are written when supplied. The header box written is read back as a
/// strict parse reads it, and an encode is refused where that parse would
/// fail.
///
/// # Examples
///
/// ```
/// use pnj2k::jp2::{ChannelDefinition, Colour, Jp2};
/// use pnj2k::{EncodeParams, Encoder, ImageRef};
///
/// // RGBA pixels, the fourth channel opacity.
/// let px = vec![128u8; 16 * 16 * 4];
/// let jp2 = Jp2::new().colour(Colour::SRGB).channels(&[
///     ChannelDefinition::new(0, ChannelDefinition::COLOUR, 1),
///     ChannelDefinition::new(1, ChannelDefinition::COLOUR, 2),
///     ChannelDefinition::new(2, ChannelDefinition::COLOUR, 3),
///     ChannelDefinition::new(3, ChannelDefinition::OPACITY, ChannelDefinition::WHOLE_IMAGE),
/// ]);
/// let image = ImageRef::new(&px, 16, 16, 16 * 4, 4);
/// let bytes = Encoder::new(EncodeParams::builder().jp2(jp2).build()?).encode(&image)?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
/// assert_eq!(cs.jp2_header().unwrap().channels.len(), 4);
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Jp2 {
    colour: Option<Colour>,
    palette: Option<(Palette, Vec<ComponentMapping>)>,
    channels: Vec<ChannelDefinition>,
    capture: Option<Resolution>,
    display: Option<Resolution>,
    colourspace_unknown: bool,
}

impl Jp2 {
    /// A header of the default colour specification and nothing more.
    ///
    /// It still gets channel definitions where the image has channels past
    /// its colours ([`Jp2::channels`]).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The colour specification: an enumerated colour space, a restricted
    /// ICC profile, or in a JPH file, which an encode of HT code-blocks
    /// writes, H.273's code points ([`Colour::Parameterised`], method 5).
    ///
    /// JP2 allows three enumerated spaces ([`Colour::SRGB`],
    /// [`Colour::GREYSCALE`], [`Colour::SYCC`]), each of unsigned colour
    /// channels alone (T.800 Table I.10). A restricted ICC profile
    /// (T.800 I.3.2) is a monochrome or three-component matrix-based input or
    /// display profile, whose curves and matrix are its transform: one that
    /// also holds a transform by lookup tables for rendering intent 0 (an
    /// A2B0, B2A0, D2B0 or B2D0 tag), which colour management would take
    /// instead, is refused. A profile is written as method 2, a JPH file's
    /// too: one a JPH file read gave by method 3 is written so where it is
    /// a restricted one, and refused where it is not.
    ///
    /// H.273's code points are written as given, any of its values T.814
    /// Table D.3 takes, high dynamic range ones such as BT.2100's PQ and
    /// HLG among them: a decode to sRGB
    /// ([`DecodeRequest::srgb`](crate::DecodeRequest::srgb)) converts
    /// those it knows and is refused the others, which other decodes read
    /// as they are.
    #[must_use]
    pub fn colour(mut self, colour: Colour) -> Self {
        self.colour = Some(colour);
        self
    }

    /// A palette, and how the image's channels come from the codestream's
    /// components.
    ///
    /// Each mapping entry is one channel: a component used as it is, or one
    /// indexing a column of the palette.
    ///
    /// Where the encode drops an opaque alpha
    /// ([`drop_opaque_alpha`](super::EncodeParamsBuilder::drop_opaque_alpha)),
    /// the channels the mapping takes from it as it is are left out with
    /// it, and their definitions ([`Jp2::channels`]), each later channel
    /// taking the number of the one before it. An alpha the mapping looks
    /// up in the palette is a column of indices, which a file without it
    /// cannot give: it is kept, as an alpha that is not opaque is. Its
    /// indices say nothing of opacity, so
    /// [`fill_transparent`](super::EncodeParamsBuilder::fill_transparent)
    /// fills nothing under it. Under an alpha taken as it is, a fill copies
    /// the components the mapping looks up from a pixel with alpha near the
    /// one filled, rather than averaging indices.
    ///
    /// A resize ([`resize`](super::EncodeParamsBuilder::resize)) of an
    /// image the mapping looks up any component of averages nothing: each
    /// pixel it makes is a copy of the image's pixel nearest it.
    #[must_use]
    pub fn palette(mut self, palette: Palette, mapping: &[ComponentMapping]) -> Self {
        self.palette = Some((palette, mapping.to_vec()));
        self
    }

    /// Whether the palette's component mapping looks component `component`
    /// up in the palette: its samples are then indices, which a file
    /// without it cannot give.
    pub(super) fn looks_up(&self, component: usize) -> bool {
        self.palette.as_ref().is_some_and(|(_, mapping)| {
            mapping
                .iter()
                .any(|m| usize::from(m.component) == component && m.palette_column.is_some())
        })
    }

    /// How an encode may take the last of an interleaved image's
    /// `components` channels, which it takes for alpha
    /// ([`prepare::alpha_channel`](super::prepare::alpha_channel)), by what
    /// the header makes of the channels taken from that component as it
    /// is, its definitions completed as a written header's are (T.800
    /// I.5.3.6, Table I.16).
    ///
    /// Opacity of the whole image, or a channel of no type, as completing
    /// the definitions makes one past the colours, is dropped where it is
    /// opaque and filled under where it is transparent, as the last
    /// channel is with no header. Premultiplied opacity, or opacity of
    /// some colours alone, is dropped where opaque, which changes no
    /// colour, but nothing is filled under it: a premultiplied colour is 0
    /// where its opacity is, and other colours stay seen. A colour, or an
    /// application's (T.814 D.6.3), is neither: it is no opacity.
    pub(super) fn alpha_use(&self, components: usize) -> AlphaUse {
        let Some(alpha) = components.checked_sub(1) else {
            return AlphaUse::NEITHER;
        };
        let (channels, taken): (usize, Vec<usize>) = match &self.palette {
            Some((_, mapping)) => (
                mapping.len(),
                (0..mapping.len())
                    .filter(|&i| {
                        usize::from(mapping[i].component) == alpha
                            && mapping[i].palette_column.is_none()
                    })
                    .collect(),
            ),
            None => (components, vec![alpha]),
        };
        let mut defs = self.channels.clone();
        let opacity = defs.iter().filter(|c| matches!(c.kind, 1 | 2)).count();
        let colours = match &self.colour {
            None if channels.saturating_sub(opacity) >= 3 => 3,
            None => 1,
            Some(colour) => {
                let h = Jp2Header {
                    colour: vec![colour.clone()],
                    channels: defs.clone(),
                    palette: self.palette.as_ref().map(|(p, _)| p.clone()),
                    mapping: self
                        .palette
                        .as_ref()
                        .map_or_else(Vec::new, |(_, m)| m.clone()),
                    ..Jp2Header::default()
                };
                crate::colour::colours(&h, components)
            }
        };
        // A header the writer refuses is refused later; here the
        // definitions are only completed.
        let _ = complete_channels(&mut defs, channels, colours);
        taken.iter().fold(AlphaUse::BOTH, |u, &i| {
            let def = defs.iter().find(|d| usize::from(d.channel) == i);
            let each = match def.map(|d| (d.kind, d.association)) {
                // Undefined after completion: channel i is colour i + 1
                // where the colour space has one.
                None if i < colours => AlphaUse::NEITHER,
                None | Some((ChannelDefinition::UNSPECIFIED, _)) => AlphaUse::BOTH,
                Some((ChannelDefinition::OPACITY, ChannelDefinition::WHOLE_IMAGE)) => {
                    AlphaUse::BOTH
                }
                Some((
                    ChannelDefinition::OPACITY | ChannelDefinition::PREMULTIPLIED_OPACITY,
                    _,
                )) => AlphaUse::DROP,
                Some(_) => AlphaUse::NEITHER,
            };
            AlphaUse {
                drop: u.drop && each.drop,
                fill: u.fill && each.fill,
            }
        })
    }

    /// Sets channel definitions.
    ///
    /// If encoding drops an opaque alpha channel, its definition is omitted,
    /// and so are those of the channels a palette's mapping takes from it
    /// ([`Jp2::palette`]), later channels taking their numbers. See
    /// [`EncodeParamsBuilder::drop_opaque_alpha`](super::EncodeParamsBuilder::drop_opaque_alpha).
    ///
    /// Undefined channels take unclaimed colours in order. Once all colours
    /// are assigned, remaining channels get the unspecified type and no
    /// association. Supplying only the alpha definition is therefore enough
    /// to define every channel and colour as T.800 I.5.3.6 requires. With
    /// no definition given, an image of more channels than its colour
    /// space has colours is still written with the box, as I.5.3.6
    /// requires: its channels past the colours are of unspecified type.
    ///
    /// If the definitions only restate the implicit colour order and there
    /// are no other channels, the channel definition box is omitted, as
    /// I.5.3.6 requires.
    ///
    /// An opacity channel, premultiplied or not, is of unsigned values, a
    /// component's or a palette column's: an encode refuses a signed one
    /// (T.800 Table I.16). A colour has one at most, its own or the whole
    /// image's, which goes with every colour (I.5.3.6).
    #[must_use]
    pub fn channels(mut self, channels: &[ChannelDefinition]) -> Self {
        self.channels = channels.to_vec();
        self
    }

    /// The grid resolution at which the image was captured.
    #[must_use]
    pub fn capture_resolution(mut self, resolution: Resolution) -> Self {
        self.capture = Some(resolution);
        self
    }

    /// The grid resolution at which the image is meant to be displayed.
    #[must_use]
    pub fn display_resolution(mut self, resolution: Resolution) -> Self {
        self.display = Some(resolution);
        self
    }

    /// Whether the image header box says the colour space is unknown (UnkC).
    ///
    /// That is, not known to be right: a reader still applies the colour
    /// specification.
    #[must_use]
    pub fn colourspace_unknown(mut self, unknown: bool) -> Self {
        self.colourspace_unknown = unknown;
        self
    }

    /// Refuses a header no codestream can be given: a palette or mapping
    /// T.800 does not allow, or a parameterised colour specification where
    /// the file is a JP2 one, of a codestream with no HT code-blocks (`ht`).
    pub(super) fn check(&self, ht: bool) -> Result<(), Error> {
        if !ht && matches!(self.colour, Some(Colour::Parameterised { .. })) {
            return Err(Error::InvalidParameter(
                "a parameterised colour specification in a JP2 file: only a JPH file, of HT \
                 code-blocks, holds one (T.814 D.4.3)"
                    .to_owned(),
            ));
        }
        self.palette
            .as_ref()
            .map_or(Ok(()), |(palette, mapping)| check_palette(palette, mapping))
    }

    /// The boxes before the codestream box, for a codestream of `siz`
    /// whose encode dropped an opaque alpha channel where `dropped`.
    pub(crate) fn boxes(&self, siz: &Siz, dropped: bool) -> Result<Vec<u8>, Error> {
        // An HTJ2K codestream makes the file a JPH file (T.814 D.3, D.5).
        let jph = siz.rsiz & RSIZ_HT != 0;
        // An encode's parameters were built for some image, which may have
        // had HT code-blocks where this one has none; a transcode's header
        // comes here first.
        self.check(jph)?;
        let h = self.header(siz, dropped)?;
        let mut out = SIGNATURE.to_vec();
        let brand = if jph { b"jph " } else { b"jp2 " };
        write_box(&mut out, b"ftyp", |b| {
            // The brand, minor version 0, and a compatibility list of the
            // brand alone (Table I.4).
            b.extend_from_slice(brand);
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(brand);
        });
        let header_at = out.len();
        write_box(&mut out, b"jp2h", |b| {
            write_box(b, b"ihdr", |b| {
                b.extend_from_slice(&h.height.to_be_bytes());
                b.extend_from_slice(&h.width.to_be_bytes());
                b.extend_from_slice(&h.components.to_be_bytes());
                // The last byte, IPR, says the file has no IPR box.
                b.extend_from_slice(&[
                    h.bits_per_component,
                    h.compression,
                    u8::from(h.colourspace_unknown),
                    0,
                ]);
            });
            if !h.component_bits.is_empty() {
                write_box(b, b"bpcc", |b| b.extend_from_slice(&h.component_bits));
            }
            // METH selects the method. PREC and APPROX are zero in JP2
            // (Table I.11).
            write_box(b, b"colr", |b| match &h.colour[0] {
                Colour::Enumerated(space) => {
                    b.extend_from_slice(&[1, 0, 0]);
                    b.extend_from_slice(&space.to_be_bytes());
                }
                Colour::Icc(profile) => {
                    b.extend_from_slice(&[2, 0, 0]);
                    b.extend_from_slice(profile);
                }
                Colour::Parameterised {
                    primaries,
                    transfer,
                    matrix,
                    full_range,
                } => {
                    b.extend_from_slice(&[5, 0, 0]);
                    for v in [primaries, transfer, matrix] {
                        b.extend_from_slice(&v.to_be_bytes());
                    }
                    b.push(u8::from(*full_range) << 7);
                }
            });
            if let Some(p) = &h.palette {
                write_box(b, b"pclr", |b| {
                    b.extend_from_slice(&p.entries.to_be_bytes());
                    b.push(p.columns.len() as u8);
                    for &(precision, signed) in &p.columns {
                        b.push((precision - 1) | u8::from(signed) << 7);
                    }
                    // Store each value in the low-order bits of whole bytes.
                    // Pad the upper bits with zeros, including for signed
                    // columns (T.800 I.5.3.4).
                    for entry in p.values.chunks(p.columns.len()) {
                        for (&v, &(precision, _)) in entry.iter().zip(&p.columns) {
                            let n = usize::from(precision).div_ceil(8);
                            let v = v as u64 & ((1 << precision) - 1);
                            b.extend_from_slice(&v.to_be_bytes()[8 - n..]);
                        }
                    }
                });
                write_box(b, b"cmap", |b| {
                    for m in &h.mapping {
                        b.extend_from_slice(&m.component.to_be_bytes());
                        let (kind, column) = m.palette_column.map_or((0, 0), |c| (1, c));
                        b.extend_from_slice(&[kind, column]);
                    }
                });
            }
            if !h.channels.is_empty() {
                write_box(b, b"cdef", |b| {
                    b.extend_from_slice(&(h.channels.len() as u16).to_be_bytes());
                    for c in &h.channels {
                        for v in [c.channel, c.kind, c.association] {
                            b.extend_from_slice(&v.to_be_bytes());
                        }
                    }
                });
            }
            if h.capture_resolution.is_some() || h.display_resolution.is_some() {
                write_box(b, b"res ", |b| {
                    for (kind, r) in [
                        (b"resc", h.capture_resolution),
                        (b"resd", h.display_resolution),
                    ] {
                        if let Some(r) = r {
                            write_box(b, kind, |b| {
                                for v in [
                                    r.vertical_numerator,
                                    r.vertical_denominator,
                                    r.horizontal_numerator,
                                    r.horizontal_denominator,
                                ] {
                                    b.extend_from_slice(&v.to_be_bytes());
                                }
                                b.extend_from_slice(&[
                                    r.vertical_exponent as u8,
                                    r.horizontal_exponent as u8,
                                ]);
                            });
                        }
                    }
                });
            }
        });
        // The header box read back as a strict parse reads it: a header
        // the reader would refuse in strict mode is refused here, and one
        // it reads is the one asked for.
        match crate::codestream::jp2::read_written(&out[header_at + 8..], jph, siz) {
            Ok(read) => debug_assert_eq!(read, h, "a JP2 header reads back as written"),
            Err(Error::Strict(w)) => {
                return Err(invalid(format!("a header a strict reader refuses, as {w}")));
            }
            Err(e) => return Err(invalid(format!("a header that cannot be read back: {e}"))),
        }
        Ok(out)
    }

    /// The header a reader reads from the boxes [`boxes`](Self::boxes)
    /// writes, checked against what T.800 I.5.3 asks of each.
    fn header(&self, siz: &Siz, dropped: bool) -> Result<Jp2Header, Error> {
        let comps = &siz.components;
        let n = comps.len();
        let bits = |c: &crate::Component| (c.precision - 1) | u8::from(c.signed) << 7;
        let same = comps.iter().all(|c| bits(c) == bits(&comps[0]));
        // BPC is 255 where the components differ, sending a reader to the
        // bits-per-component box; C is always 7 (T.800 I.5.3.1).
        let mut h = Jp2Header {
            width: siz.x1 - siz.x0,
            height: siz.y1 - siz.y0,
            components: n as u16,
            bits_per_component: if same { bits(&comps[0]) } else { 255 },
            compression: 7,
            colourspace_unknown: self.colourspace_unknown,
            component_bits: if same {
                Vec::new()
            } else {
                comps.iter().map(bits).collect()
            },
            capture_resolution: self.capture,
            display_resolution: self.display,
            jph: siz.rsiz & RSIZ_HT != 0,
            ..Jp2Header::default()
        };
        // An opaque alpha is dropped from the end: it was component `n`. The
        // channels it made go with it, itself or each channel the mapping
        // takes from it as it is, and so do their definitions, the later
        // channels taking their numbers. An encode keeps an alpha the
        // mapping looks up in the palette (`Prepared::run`), whose indices
        // a file without it cannot give: should one come here, it is
        // refused rather than written without its channel.
        let mut gone = Vec::new();
        let mut mapping = self.palette.as_ref().map(|(_, m)| m.clone());
        if dropped {
            match &mut mapping {
                Some(m) => {
                    if self.looks_up(n) {
                        return Err(Error::Unsupported(
                            "an opaque alpha dropped that the component mapping looks up \
                             in the palette",
                        ));
                    }
                    let mut i = 0;
                    m.retain(|e| {
                        let kept = usize::from(e.component) != n;
                        if !kept {
                            gone.push(i);
                        }
                        i += 1;
                        kept
                    });
                }
                None => gone.push(n),
            }
        }
        // The image's channels: the mapping's where a palette makes them,
        // else the components.
        let channels = match (&self.palette, mapping) {
            (Some((palette, _)), Some(mapping)) => {
                check_mapped(&mapping, n)?;
                h.palette = Some(palette.clone());
                h.mapping = mapping;
                h.mapping.len()
            }
            _ => n,
        };
        h.channels = self
            .channels
            .iter()
            .filter(|c| !gone.contains(&usize::from(c.channel)))
            .map(|&c| {
                let before = gone.iter().filter(|&&g| g < usize::from(c.channel)).count();
                ChannelDefinition {
                    channel: c.channel - before as u16,
                    ..c
                }
            })
            .collect();
        let mut seen = vec![false; channels];
        for c in &h.channels {
            let channel = usize::from(c.channel);
            if channel >= channels || std::mem::replace(&mut seen[channel], true) {
                return Err(invalid(format!(
                    "a definition of channel {channel} of {channels}, or a second (T.800 I.5.3.6)"
                )));
            }
            if !matches!(c.kind, 0..=2 | 65535) {
                return Err(invalid(format!(
                    "channel {channel} of kind {}: 0, 1, 2 or 65535 (T.800 I.5.3.6)",
                    c.kind
                )));
            }
        }
        // A JPH file, which an HTJ2K codestream makes of it, has one
        // opacity channel at most, of the whole image (T.814 D.6.1).
        if siz.rsiz & RSIZ_HT != 0 {
            let mut opacities = h.channels.iter().filter(|c| matches!(c.kind, 1 | 2));
            let first = opacities.next();
            if first.is_some_and(|c| c.association != ChannelDefinition::WHOLE_IMAGE)
                || opacities.next().is_some()
            {
                return Err(invalid(
                    "more than one opacity channel, or one of a single colour, in a JPH file \
                     (T.814 D.6.1)"
                        .to_owned(),
                ));
            }
        }
        // Types 1 and 2: opacity and premultiplied opacity (Table I.16).
        let opacity = h
            .channels
            .iter()
            .filter(|c| matches!(c.kind, 1 | 2))
            .count();
        let colour = self.colour.clone().unwrap_or(if channels - opacity >= 3 {
            Colour::SRGB
        } else {
            Colour::GREYSCALE
        });
        h.colour = vec![colour];
        // A parameterised colour space is luma alone where the definitions
        // name one colour ([`Conversion::of`]). Definitions that name none,
        // and leave one channel undefined beside channels of opacity, leave
        // it the one colour that completing them makes it
        // ([`complete_channels`]): it is named so before the colour space
        // is read from them, as a reader reads them once written.
        let parameterised = matches!(h.colour[0], Colour::Parameterised { .. });
        let colour_named = h
            .channels
            .iter()
            .any(|c| c.kind == ChannelDefinition::COLOUR);
        if parameterised && !h.channels.is_empty() && !colour_named && opacity + 1 == channels {
            let defined = |i: usize| h.channels.iter().any(|c| usize::from(c.channel) == i);
            if let Some(lone) = (0..channels).find(|&i| !defined(i)) {
                let def = ChannelDefinition::new(lone as u16, ChannelDefinition::COLOUR, 1);
                h.channels.push(def);
            }
        }
        // An enumerated space and an ICC profile are held to the set T.800
        // restricts them to (Table I.10, I.3.2), which the conversion to
        // sRGB reads. H.273's code points are written as given: T.814
        // Table D.3 takes any of its enumerated values, and a decode to
        // sRGB, not the file, refuses those it does not convert. The
        // colours are counted alike either way.
        if !parameterised {
            Conversion::of(Some(&h), n).map_err(|e| match e {
                Error::Unsupported(what) => {
                    invalid(format!("a JP2 colour specification of {what}"))
                }
                _ => invalid("a JP2 ICC profile that cannot be read (T.800 I.3.2)".to_owned()),
            })?;
        }
        let colours = crate::colour::colours(&h, n);
        if channels < colours {
            return Err(invalid(format!(
                "a colour space of {colours} colours over {channels} channels (T.800 I.5.3.3)"
            )));
        }
        for c in &h.channels {
            if !matches!(c.association, 0 | 65535) && usize::from(c.association) > colours {
                return Err(invalid(format!(
                    "channel {} associated with colour {} of {colours} (T.800 I.5.3.6)",
                    c.channel, c.association
                )));
            }
        }
        complete_channels(&mut h.channels, channels, colours)?;
        // Whether channel `i` carries signed values: its palette column's,
        // or its component's (T.800 I.5.3.3's BPCi).
        let signed = |i: usize| match (&h.palette, h.mapping.get(i)) {
            (Some(palette), Some(m)) => m
                .palette_column
                .map_or(comps[usize::from(m.component)].signed, |k| {
                    palette.columns[usize::from(k)].1
                }),
            _ => comps[i].signed,
        };
        // The colour channels: those defined so, or with no definition the
        // first of the channels, a colour each.
        let colour_channels: Vec<usize> = if h.channels.is_empty() {
            (0..colours).collect()
        } else {
            h.channels
                .iter()
                .filter(|c| c.kind == ChannelDefinition::COLOUR)
                .map(|c| usize::from(c.channel))
                .collect()
        };
        // Each of JP2's enumerated colour spaces "shall be used with
        // channels carrying unsigned values only" (T.800 Table I.10).
        if let Colour::Enumerated(space) = h.colour[0]
            && let Some(&i) = colour_channels.iter().find(|&&i| signed(i))
        {
            return Err(invalid(format!(
                "colour channel {i} of signed values in enumerated colour space {space}: it takes \
                 unsigned channels alone (T.800 Table I.10)"
            )));
        }
        // "All opacity channels shall be mapped from unsigned components"
        // (T.800 Table I.16), premultiplied ones among them.
        let opacity = [
            ChannelDefinition::OPACITY,
            ChannelDefinition::PREMULTIPLIED_OPACITY,
        ];
        if let Some(c) = h
            .channels
            .iter()
            .find(|c| opacity.contains(&c.kind) && signed(usize::from(c.channel)))
        {
            return Err(invalid(format!(
                "opacity channel {} of signed values: opacity comes of unsigned components \
                 alone (T.800 Table I.16)",
                c.channel
            )));
        }
        // "There shall be either exactly one opacity channel, exactly one
        // pre-multiplied opacity channel, or neither associated with a
        // single colour channel" (T.800 I.5.3.6): one of the whole image
        // goes with every colour.
        for k in 1..=colours {
            let n = h
                .channels
                .iter()
                .filter(|c| {
                    opacity.contains(&c.kind)
                        && (c.association == ChannelDefinition::WHOLE_IMAGE
                            || usize::from(c.association) == k)
                })
                .count();
            if n > 1 {
                return Err(invalid(format!(
                    "{n} opacity channels with colour {k}, its own or the whole image's: one at \
                     most, opacity or premultiplied opacity (T.800 I.5.3.6)"
                )));
            }
        }
        // T.800 I.5.3.6 forbids a channel definition box that only restates
        // the implicit colour order and describes no other channels.
        if channels == colours
            && h.channels.iter().all(|c| {
                c.kind == ChannelDefinition::COLOUR
                    && usize::from(c.association) == usize::from(c.channel) + 1
            })
        {
            h.channels.clear();
        }
        for (what, r) in [
            ("capture", h.capture_resolution),
            ("display", h.display_resolution),
        ] {
            if r.is_some_and(|r| {
                [
                    r.vertical_numerator,
                    r.vertical_denominator,
                    r.horizontal_numerator,
                    r.horizontal_denominator,
                ]
                .contains(&0)
            }) {
                return Err(invalid(format!(
                    "a {what} resolution with a numerator or denominator of 0 (T.800 I.5.3.7)"
                )));
            }
        }
        Ok(h)
    }
}

/// How an encode may take an image's alpha ([`Jp2::alpha_use`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AlphaUse {
    /// Whether it is left out where it is opaque everywhere.
    pub(crate) drop: bool,
    /// Whether the colour under it is filled where it is transparent.
    pub(crate) fill: bool,
}

impl AlphaUse {
    const BOTH: Self = Self {
        drop: true,
        fill: true,
    };
    const DROP: Self = Self {
        drop: true,
        fill: false,
    };
    const NEITHER: Self = Self {
        drop: false,
        fill: false,
    };
}

/// Completes the channel definitions `defs` of an image of `channels`
/// channels in a colour space of `colours` colours, where any are given
/// or the image has channels past its colours: T.800 I.5.3.6 has a
/// channel definition box list every channel, and one for each colour,
/// and has an image of auxiliary channels hold the box. A channel left
/// out takes the first colour no channel has, and past them has no type
/// nor association; then each colour must have its channel, and no two
/// channels the same type and association, but where either is
/// unspecified.
fn complete_channels(
    defs: &mut Vec<ChannelDefinition>,
    channels: usize,
    colours: usize,
) -> Result<(), Error> {
    if defs.is_empty() && channels <= colours {
        return Ok(());
    }
    let has_colour = |defs: &[ChannelDefinition], k: usize| {
        defs.iter()
            .any(|c| c.kind == ChannelDefinition::COLOUR && usize::from(c.association) == k)
    };
    for channel in 0..channels {
        if defs.iter().any(|c| usize::from(c.channel) == channel) {
            continue;
        }
        let def = match (1..=colours).find(|&k| !has_colour(defs, k)) {
            Some(k) => ChannelDefinition::new(channel as u16, ChannelDefinition::COLOUR, k as u16),
            None => ChannelDefinition::new(
                channel as u16,
                ChannelDefinition::UNSPECIFIED,
                ChannelDefinition::NO_ASSOCIATION,
            ),
        };
        defs.push(def);
    }
    defs.sort_by_key(|c| c.channel);
    if let Some(k) = (1..=colours).find(|&k| !has_colour(defs, k)) {
        return Err(invalid(format!(
            "no channel of colour {k} of {colours} (T.800 I.5.3.6)"
        )));
    }
    for (i, a) in defs.iter().enumerate() {
        let specified = a.kind != ChannelDefinition::UNSPECIFIED
            && a.association != ChannelDefinition::NO_ASSOCIATION;
        if specified
            && defs[..i]
                .iter()
                .any(|b| (b.kind, b.association) == (a.kind, a.association))
        {
            return Err(invalid(format!(
                "two channels of type {} and association {} (T.800 I.5.3.6)",
                a.kind, a.association
            )));
        }
    }
    Ok(())
}

/// Refuses a palette or mapping T.800 I.5.3.4 and I.5.3.5 do not allow,
/// whatever components the codestream has ([`check_mapped`]).
fn check_palette(p: &Palette, mapping: &[ComponentMapping]) -> Result<(), Error> {
    let columns = p.columns.len();
    if !(1..=1024).contains(&p.entries)
        || !(1..=255).contains(&columns)
        || p.values.len() != usize::from(p.entries) * columns
    {
        return Err(invalid(format!(
            "a palette of {} values in {columns} columns: 1 to 1024 entries of 1 to 255 columns \
             (T.800 I.5.3.4)",
            p.values.len()
        )));
    }
    for (k, &(precision, signed)) in p.columns.iter().enumerate() {
        if !(1..=38).contains(&precision) {
            return Err(invalid(format!(
                "palette column {k} of {precision} bits: 1 to 38 (T.800 I.5.3.4)"
            )));
        }
        let (lo, hi) = if signed {
            (-(1i64 << (precision - 1)), (1i64 << (precision - 1)) - 1)
        } else {
            (0, (1i64 << precision) - 1)
        };
        if let Some(v) = p
            .values
            .iter()
            .skip(k)
            .step_by(columns)
            .find(|v| !(lo..=hi).contains(*v))
        {
            return Err(invalid(format!(
                "palette column {k} holding {v}, outside its {precision} bits"
            )));
        }
    }
    if mapping.is_empty() {
        return Err(invalid(
            "a palette without a component mapping (T.800 I.5.3.5)".to_owned(),
        ));
    }
    if mapping.len() > usize::from(u16::MAX) {
        return Err(invalid(format!(
            "a component mapping of {} channels: at most 65,535, as many as a \
             channel definition box describes (T.800 Table I.19)",
            mapping.len()
        )));
    }
    for m in mapping {
        if let Some(c) = m.palette_column
            && usize::from(c) >= columns
        {
            return Err(invalid(format!(
                "a mapping of component {} through palette column {c} of {columns} (T.800 I.5.3.5)",
                m.component
            )));
        }
    }
    Ok(())
}

/// Refuses a mapping of a component past the codestream's `n`.
fn check_mapped(mapping: &[ComponentMapping], n: usize) -> Result<(), Error> {
    match mapping.iter().find(|m| usize::from(m.component) >= n) {
        Some(m) => Err(invalid(format!(
            "a mapping of component {} of {n} (T.800 I.5.3.5)",
            m.component
        ))),
        None => Ok(()),
    }
}

fn invalid(what: impl std::fmt::Display) -> Error {
    Error::InvalidParameter(format!("JP2: {what}"))
}

/// Appends a box of `kind` whose contents `fill` writes.
fn write_box(out: &mut Vec<u8>, kind: &[u8; 4], fill: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(kind);
    fill(out);
    let len = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
}

/// Appends the header of a codestream box of `len` bytes of contents: an
/// extended length where the box passes what 32 bits count.
pub(crate) fn codestream_box(out: &mut Vec<u8>, len: u64) {
    if let Ok(n) = u32::try_from(len + 8) {
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(b"jp2c");
    } else {
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(b"jp2c");
        out.extend_from_slice(&(len + 16).to_be_bytes());
    }
}
