# Truncated, damaged and hostile input

What `pnj2k` does with a codestream or JP2 file that is cut short, that
departs from ISO/IEC 15444-1 (ITU-T T.800), or that asks for more than a
caller allows: the contract a caller can rely on. Clause numbers are
T.800's.

## Modes

Every parse and decode runs in one of two modes, chosen at
`Codestream::parse` and kept by every decode of that codestream.

- **Lenient** (the default) decodes every conforming codestream, and also
  works around the truncation and damage this document lists. Each
  workaround is recorded as a `Warning`, given by `Codestream::warnings`
  and on every decode's result (`Image::warnings`, `Planes::warnings`,
  `Decoded::warnings`).
- **Strict** fails with `Error::Strict` where lenient mode would record a
  warning, so a codestream that strict mode decodes conforms in every
  respect this document lists. Strict mode suits validators and checking
  an encoder's output; it refuses truncated data.

A warning equal to one already recorded, of the same kind at the same
offset or in the same tile, is not recorded again. A parse or decode
records at most 256 distinct warnings, the first it meets, and drops the
rest.

## In either mode

- **No panic**, on any input.
- **No read past the data.**
- **No allocation past the `Limits`**, each checked before what it bounds
  is allocated (below).
- **The same data, or a longer prefix of it.** A decode, a reach or an
  extend is handed the data again, and fails with `Error::DataMismatch`
  where it is shorter than the data parsed or its first bytes differ from
  them, compared by a 64-bit digest of every byte parsed.

## Limits

`Limits`, given to `Codestream::parse_with_limits` and kept by every
decode of the codestream, bound what headers can make the crate allocate
and how many progression volumes a tile's walk takes:

| Limit | Bounds | Default |
|---|---|---|
| `max_width`, `max_height`, `max_area` | the image on the reference grid, checked as SIZ is read | 65,535, 65,535 and their product |
| `max_components` | the components (Csiz) | 16,384 |
| `max_tiles` | the tiles in the image's grid | 65,535 |
| `max_code_blocks` | the code-blocks, and the precincts, in one tile, checked as it is laid out | 2^24 |
| `max_layout_bytes` | the memory a tile's layout of code-blocks, precincts and tag trees takes, with the contributions its packets add, counted as their list grows: one tile's for a decode or a reach, every tile's together for a codestream `extend` has read | 256 MiB |
| `max_decoded_bytes` | the memory a decode takes for samples: its output, or the caller's buffer standing for it, its working planes, those of tiles decoded whole included, the strips and lines of its inverse transform, each at the most any tile needs of it, its code-block decoder's flags and magnitudes, each at the most any code-block the coding styles allow needs of it, what it keeps for each component of a tile, whichever it decodes, and the planes upsampling and a colour conversion make, with a conversion's tables; spread over threads, a code-block decoder per thread, the rows of code-blocks decoded ahead, each thread's copy of the codewords of the tile's largest code-block, counted as each tile is laid out, and the locks the threads share, counted at the most any system takes for one | 1 GiB |
| `max_progression_volumes` | the progression volumes a tile's walk through its packets takes from its POC segments, each of which costs a step for every component and resolution it covers | 9,361, the most one POC segment holds |

Each but `max_progression_volumes` is refused with `Error::LimitExceeded`.
A tile whose POC segments give more volumes than `max_progression_volumes`
is walked through that many: its packets that only later volumes give are
not read, and the decode warns (`Warning::TooManyVolumes`), which strict
mode fails on.

Whatever else a parse holds grows with the length of the data, not with
what its headers claim: a parse whose tile-part headers would have it hold
coding parameters for more tile-components than the data has bytes (at
least 65,536) fails with `Error::LimitExceeded` before holding them, which
no conforming codestream does.

An image wider, taller or of more samples than `max_width`, `max_height`
or `max_area` allow is refused as SIZ is read, before the parse allocates
anything: to take one, raise those three (and `max_tiles` where it has
more tiles). A decode of it at a reduced resolution
(`DecodeRequest::reduce`) or of a region (`DecodeRequest::region`) then
holds samples for what it gives, and the transform's few lines across it,
not for the whole image; each tile it reads is still laid out whole,
within `max_code_blocks` and `max_layout_bytes`, and a tile too deep for
the line-based transform is decoded whole.

A decode reserves its output and working planes before it fills them.
Where the system refuses that memory, the decode fails with
`Error::OutOfMemory` rather than aborting.

A decoder reuses working buffers between decodes. Before a changed
decode, it releases retained buffers if keeping them alongside the new
decode's memory budget would exceed the current codestream's limits.
Consecutive successful decodes of the same parsed codestream and its
parsed data with the same request keep reusing those buffers.

The limits bound a decode's memory, and its time only through it. A
decode decodes every coding pass the packet headers give a code-block,
as T.800 D.4.1 requires, with 0xFF where the pass's bytes run out; T.803
A.1.6 asks a decoder of compliance class 2 for up to 88 passes of each
code-block. A few bytes of header give a 64 by 64 code-block that many,
so a small file can take as long to decode as a real image of its size:
about 2 to 4 minutes on one thread for one of about 1 MB that claims the
1 GiB of samples the default limits allow. A smaller `max_area` or
`max_decoded_bytes` bounds that time, and so does
`DecodeRequest::cancel`, whose flag a decode checks before each tile and
each code-block.

## Truncation

A codestream cut anywhere after its main header decodes, in lenient mode,
to the best image its whole packets give. The main header must be whole:
data that ends inside it is `Error::Truncated`. It may end anywhere after
that, even before the first tile-part, which decodes to an image of every
component's mid-level (zero coefficients). A JP2 file that ends before its
codestream box, or between boxes with none of them a codestream box, is
`Error::Truncated` too, since a longer file could go on.

A prefix decodes to exactly this:

- **Packet headers.** Every packet header is read in its progression
  order. A code-block's entry in a header (whether it is included, its zero
  bit-planes when first included, the coding passes it gains and their
  lengths) counts only once every bit of the entry has been read, so a
  header cut mid-entry leaves that code-block as it was.
- **Cut packets.** A packet the data cuts short, in its header, an SOP or
  EPH marker, or its bodies, ends the reading of its tile-part, with no
  warning but `Warning::Truncated`. A longer prefix reads it again from
  its start. Under PPT, packed headers or bodies that end while the
  codestream is cut short are treated the same way, since a later
  tile-part may hold the rest. A last tile-part of length 0, which runs to
  EOC (A.4.2), stays open until a longer prefix shows its EOC or the next
  SOT.
- **Packet bodies.** Each code-block takes the contributions whose bytes are
  wholly present and decodes the passes their headers counted. A
  contribution cut short is dropped whole, with every later contribution to
  that code-block. Without termination on every pass, a contribution's
  bytes hold several passes of one codeword with no boundary between them
  that a decoder could find, so no part of a cut contribution is decoded.
- **The codeword runs on.** Where a code-block's passes span several
  contributions as one codeword, the last pass a prefix holds is decoded as
  the arithmetic decoder reads past the end of its data, as 1 bits (Annex
  C), where the whole file would hold the next contribution's bytes.
- **Reconstruction at the midpoint.** A coefficient whose bit-planes are not
  all decoded is reconstructed at the middle of the interval its decoded
  bits leave (E.1, with r = 1/2). The exception is a coefficient of a
  region of interest decoded only below the region's shift, which is
  reconstructed at the bottom of its interval. A reversible coefficient
  whose bit-planes are all decoded is exact.
- **What the data held.** Every decode's result carries a `Reach`: for each
  number of discarded levels, the quality layers whose packets were all
  wholly present for the resolutions such a decode needs, and whether every
  packet of the codestream was. `Codestream::reach` gives the same without
  decoding. A longer prefix of the same data never reaches less. A decode
  of a region reads only the tiles the region touches, so its reach, and
  the warnings it gives of packets, cover those tiles alone.

A `Warning::Truncated` is recorded wherever the data ends before the
codestream's EOC marker.

`Codestream::extend` takes a longer prefix of the same data. It parses
every header again and reads every tile's packets on from where the last
call stopped, and a decode or reach given exactly that data uses the
packets it read. Each prefix decodes as a codestream parsed afresh from it
would.

### Quality as bytes arrive

Adding bytes adds whole packets, and a code-block never decodes fewer
passes from a longer prefix. The image's error against the whole file's
decode is nevertheless not guaranteed to fall with every packet, for any
decoder that uses every whole packet:

- A component's packet can land before those of the components a colour
  transform joins it with. Luminance with no chrominance yet can lie
  further from a saturated colour than the mid-grey before it, and the
  inverse colour transform's output is clamped to the samples' range.
- A subband's coefficients can land before the rest of their level's. The
  5/3 and 9/7 synthesis filters are biorthogonal, so the image synthesised
  from part of a level's coefficients is not the least-squares fit to the
  image, and even an exact coefficient can raise the error while its
  neighbours are missing.

## Compliance classes

ISO/IEC 15444-4 (ITU-T T.803) Annex A bounds what a decoder of each
compliance class must decode, and lets a decoder stop parsing at its
resource limits and decode what came before (A.1.3 to A.1.5). Where a
codestream asks for more than the decoder holds, it decodes what those
bounds allow:

- **Image size** (A.1.2). A decoder decodes an image larger than its
  class, at the largest resolution the class holds: 16,384 samples a side
  in the highest. The default `max_width` and `max_height`, 65,535, pass
  that, and an image past them is refused as SIZ is read
  (`Error::LimitExceeded`). With the limits raised, a decode that discards
  levels (`DecodeRequest::reduce`) gives the image at the resolution a
  class asks for, and its memory follows that resolution (above).
- **Deep code-blocks** (A.1.6). A code-block of more than 62 bit-planes,
  which only a large region-of-interest shift can give (Mb is at most 37,
  and the shift at most 255), decodes its 62 most significant planes, in
  either mode and with no warning: the passes of the planes below them
  are dropped, and its coefficients are reconstructed at the middle of
  the interval the planes decoded leave. A.1.6 asks a decoder only for
  the passes of a code-block's most significant M bit-planes, M being 30
  in the highest class. A coefficient of the region keeps every bit it
  has, since its bits lie in the code-block's top Mb planes.
- **Progression volumes** (A.1.11). The classes above 0 put no explicit
  limit on the progression order changes a codestream holds, so a tile's
  walk takes as many volumes from its POC segments as
  `Limits::max_progression_volumes` allows, 9,361 by default (the most
  one POC segment holds, so that a tile one segment orders is walked
  whole), and warns
  where they give more (`Warning::TooManyVolumes`). Raising the limit walks
  them all.

## Damage

In lenient mode:

### The codestream's structure

- **Tile-part lengths.** A length (Psot) that runs past the data is read to
  the end, as a truncated tile-part (`Warning::LengthPastEnd`), unless an
  SOT or EOC marker lies in the data it claims, which then ends it. A length
  that ends on neither an SOT nor an EOC marker, or a length of zero on a
  tile-part other than the last, ends the tile-part at the next SOT or EOC
  marker found by searching forward from its packet data
  (`Warning::LengthMismatch`); packet data can hold neither marker. A zero
  length on the last tile-part runs to EOC, as A.4.2 allows.
- **Tile-parts.** A tile-part naming a tile the image does not have is
  skipped (`Warning::BadTileIndex`). A tile-part whose index (TPsot) is not
  the number of its tile's tile-parts before it is read where the
  codestream holds it (`Warning::TilePartOrder`), as is one whose count of
  its tile's tile-parts (TNsot) is neither 0 nor, in a codestream whole,
  how many it holds. A codestream whose EOC
  follows its main header, with no tile-part at all, decodes every tile as
  missing (`Warning::NoTileParts`).
- **The end of the codestream.** A missing EOC marker is truncation. Bytes
  after EOC are ignored (`Warning::TrailingData`).

### Marker segments

- **Unknown markers.** Codes 0xFF30 to 0xFF3F carry no segment and are
  skipped, as A.1.3 requires, with no warning. Any other code Part 1 does
  not assign, met in a main or tile-part header, is skipped by its length
  where that lands exactly on a marker valid at that point or on the end of
  the data or its tile-part; otherwise the decoder searches forward from it
  for the next valid marker (`Warning::UnknownMarker`). The warning names
  the part of ISO/IEC 15444 that defines the code, where one does.
- **Misplaced markers.** A marker segment Part 1 assigns, where T.800 does
  not allow it, is skipped (`Warning::MisplacedMarker`): a COD, COC, QCD,
  QCC or RGN in a tile-part other than its tile's first, a main header
  segment in a tile-part header, or a second POC in one header (A.6.6
  allows one). An SOT or EOC marker in a tile-part header ends that header,
  and the tile-part has no packet data.
- **Repeated segments.** A second COD or QCD in one header is used in place
  of the first (`Warning::DuplicateSegment`). The same warning marks a TLM,
  PLT, PPM or PPT segment whose index (Ztlm, Zplt, Zppm or Zppt) one before
  it in the header has: A.7 numbers each kind's segments in a header
  apart, which no more than 256 can be. Packed headers of one index are
  read in the order the header holds them.
- **Marker segment lengths.** In a main header, a segment whose length ends
  neither on a marker nor at the end of the data is taken to run to the
  next valid marker found by searching forward; where there is none, the
  main header ends with the data. In a tile-part header, a length that ends
  on bytes that are not a marker is searched past the same way. An SOT
  segment whose length is not 10 is skipped to the next SOT or EOC marker.
  A segment whose length counts bytes past its last field (SIZ longer than
  38 + 3 Csiz, or bytes after a COD, COC, QCD, QCC, RGN or POC segment's
  fields) has them ignored. Each is `Warning::BadSegmentLength`.
- **Damaged tile-part headers.** A tile-part header segment that runs past
  its tile-part or the data, or has a length below 2
  (`Warning::SegmentOverrun`), or holds a value T.800 does not allow, such
  as a COC for a component the image lacks or a POC with a reserved
  progression (`Warning::InvalidSegment`), ends that tile-part's header.
  The tile-part then has no packet data; the tiles and tile-parts before
  and after it are read as usual.
- **POC bounds.** A POC progression whose bounds Table A.32 does not
  allow (a start resolution past 32, an end resolution past 33 or not past
  its start, an end component not past its start, or no layer) gives the
  packets its bounds cover in the tile, if any, in a main or tile-part
  header alike (`Warning::InvalidSegment`).

### Profiles

- **Profile restrictions.** A codestream whose Rsiz declares Profile 0 or
  Profile 1 (Table A.10) but breaks one of the restrictions Table A.45 sets
  for the profile is decoded as any other, with a warning for each
  restriction broken (`Warning::ProfileRestriction`, which names the
  table's row), so strict mode refuses it. Every row is checked as the
  table states it: image size, tiles, image and tile origin, the RGN
  shift, sub-sampling, code-block size and style, packed headers, coding
  segments in tile-part headers, the LL resolution, the first progression
  of a POC, the order of tile-parts and precinct size. Profile 0's
  precincts are counted in tile 0, which has as many as any tile has
  where the tiles, their origin and the sub-sampling keep the profile's
  restrictions.

### Packets

- **Packet headers.** A packet is damaged where its header holds values
  that cannot be right (a code-block with 255 or more zero bit-planes, a
  length of more than 32 bits) or runs into a marker (0xFF
  followed by a byte of 0x80 or more), where it references bytes past a
  tile-part that is whole, or, under PPM, where the PPM headers end inside
  it (`Warning::BadPacketHeader`). Damage ends the reading of the tile: its
  later packets, in that tile-part and later ones, are not read, since
  they are coded against what the damaged one set. Where the coding style
  allows SOP marker segments and the headers are not PPT's, reading takes
  up again at the first SOP marker segment of a later tile-part, by the
  packet number its Nsop gives (modulo 65,536, A.8.1), for the packets of
  precincts that lost none before; a number further on than the bytes
  passed over could hold packets is not taken.
- **EPH markers.** A missing EPH marker that the coding style promises is
  read past (`Warning::MissingEph`). Where the data ends where the marker
  would be, that is truncation instead. SOP marker segments are optional,
  and read where present.
- **Packed headers.** PPM holds one Nppm for each SOT marker the
  codestream holds, in order (A.7.4), whether or not the parse kept that
  tile-part, and a tile-part with Nppm 0 holds no packets. PPM segments
  that end before the last of those Nppm's bytes, or, in a codestream
  whole, hold bytes past them, are `Warning::BadSegmentLength`; each
  tile-part takes what they hold of its headers. A tile's PPT
  segments are read in the order of the tile-parts whose headers hold
  them, then by Zppt within each header (A.7.5). Packed headers that end
  inside a packet's header, or PPT bodies past the last tile-part's data,
  are damage once the codestream is whole, and truncation while it is cut
  short.
- **Code-block data.** A marker (0xFF followed by a byte above 0x8F) inside
  a code-block's data ends that code-block's data there
  (`Warning::MarkerInCodeBlock`). A code-block's headers that give it more
  passes than its bit-planes allow, as where its zero bit-planes reach its
  Mb (B.10.5) and leave it none, are warned of once read whole, and the
  passes past the last are neither kept nor decoded
  (`Warning::TooManyPasses`). A wrong segmentation symbol ends the
  code-block's decoding at that bit-plane
  (`Warning::BadSegmentationSymbol`).
- **Colour transforms.** Where the three components a colour transform
  joins differ in their samples, in number or in place on the reference
  grid, or in wavelet, or the image has fewer than three, the transform is
  not applied to that tile (`Warning::ColourTransformSkipped`). Where they
  differ in bit depth alone, which G.2 and G.3 do not allow either, it is
  applied, as the encoder applied it (`Warning::ColourTransformDepth`).

### JP2 boxes

- **Missing boxes.** A file with no file type box, no header box, or a
  header box without an image header box or a colour specification box
  is read without it (`Warning::MissingBox`, naming the box's type).
- **Boxes out of place.** A file type box that does not follow the
  signature, a header box after the codestream box where none comes
  before it, and an image header box that is not its header box's first
  are read where they lie. A second header box, and a second image
  header, bits per component, palette, component mapping, channel
  definition or resolution box in one header box, are ignored. Each is
  `Warning::MisplacedBox`, naming the box's type and where it starts.
  Boxes after the codestream box are read only to find a header box the
  file holds nowhere else, and damage there ends the search, not the
  parse.
- **Boxes that disagree with the codestream.** An image header box whose
  height, width or component count is not that of SIZ's image (I.5.3.1),
  a component mapping box with a mapping type Table I.14 reserves (MTYP
  past 1), read as direct use, or that names a component the codestream
  does not have or a column the palette does not have (I.5.3.5), and a
  channel definition box that I.5.3.6 does not allow, are
  `Warning::InvalidBox`, naming the box's type and where it starts. A
  decode into pixels, which applies the mapping, refuses a mapping that
  names what the file does not have with `Error::Invalid`; a decode of
  planes, or of components named, does not apply it. A channel definition box must name only the image's
  channels, and each of them; give each colour of the colour space a
  channel, where the decoder knows the colour space; and give no two
  channels one type and association, but where either is unspecified.
  The image is decoded as SIZ gives it, the definitions are read as they
  are, and a definition of a channel the image lacks is ignored.

## Refused in either mode

- **Not JPEG 2000.** Data that is neither a codestream nor a JP2 file
  (`Error::NotJpeg2000`).
- **A broken main header.** A main header without SIZ first, or without COD
  or QCD, or one of whose segments holds a value T.800 does not allow:
  image and tile geometry, precision, subsampling, code-block and precinct
  sizes, decomposition levels, progression orders, component indices
  (`Error::Invalid`). PPM and PPT marker segments in the same codestream
  (`Error::Invalid`).
- **Part 2 and later.** Part 2 marker segments (T.801 Table A.19), in a
  main or tile-part header, all but RLT, an index of precinct lengths that
  changes nothing decoded and is skipped as an unknown marker; a SIZ whose
  Rsiz sets bit 15 with any of the capability bits 0 to 11; Part 2 values
  in Part 1's own segments (wavelet kernels, array-based component
  transforms, quantisation and region-of-interest styles); HTJ2K (Part 15)
  code-blocks (`Error::Unsupported`, naming what the data needs).
- **Other file formats.** A JP2 file's file type box must name JP2 as its
  brand or in its compatibility list (I.5.2). Motion JPEG 2000 files, JPX
  files that are not JP2 compatible and other formats are
  `Error::Unsupported`. The first file type box is checked wherever it
  lies; a file with none is read as JP2 (below).
- **Broken JP2 boxes.** A box inside a whole header box that does not fit,
  or a whole file with no codestream box, is `Error::Invalid`. Of the
  colour specification boxes, a reader uses only the first of method 1 or
  2 and ignores the rest (I.3.3), so only that one must be whole: a later
  one cut short is ignored, and so is any box of another method.
- **Colour spaces.** A decode asked for sRGB reads the first colour
  specification box. An enumerated space other than sRGB, greyscale and
  sYCC (16 to 18), or an ICC profile other than a monochrome or
  three-component matrix-based input or display profile with an XYZ
  connection space, is `Error::Unsupported`; so is a curve of more than
  65,536 entries. A profile whose size, tag table or tags do not fit its
  bytes, or whose tags do not hold what their types need, is
  `Error::Invalid`, as are fewer channels than the colour space has
  colours. A decode that does not ask for sRGB reads no profile.
