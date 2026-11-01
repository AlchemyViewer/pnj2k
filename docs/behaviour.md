# Truncated and damaged input

What `pnj2k` does with a codestream that is cut short or that departs from
ISO/IEC 15444-1 (ITU-T T.800): the contract a caller can rely on. Clause
numbers are T.800's.

## Modes

Every parse and decode runs in one of two modes, chosen at
`Codestream::parse` and kept by every decode of that codestream.

- **Lenient** (the default) decodes every conforming codestream, and also
  works around the truncation and damage this document lists. Each
  workaround is recorded as a `Warning`, given by `Codestream::warnings`
  and on every decode's result (`Image::warnings`, `Planes::warnings`,
  `Decoded::warnings`). A warning is recorded once, however often its
  cause recurs.
- **Strict** fails with `Error::Strict` where lenient mode would record a
  warning, so a codestream that strict mode decodes conforms in every
  respect checked here. Strict mode suits validators and checking an
  encoder's output; it refuses truncated data.

## In either mode

- **No panic**, on any input.
- **No read past the data** and no allocation beyond the `Limits`, which are
  checked before anything is allocated for what they bound: image width,
  height and area, components, tiles, code-blocks and precincts in a tile,
  and the bytes of samples a decode holds.

## Truncation

A codestream cut anywhere after its main header decodes, in lenient mode,
to the best image its whole packets give. The main header must be whole:
data that ends inside it is `Error::Truncated`. It may end anywhere after
that, even before the first tile-part, which decodes to an image of every
component's mid-level (zero coefficients).

A prefix decodes to exactly this:

- **Packet headers.** Every packet header is read in its progression
  order. A code-block's entry in a header (whether it is included, its zero
  bit-planes when first included, the coding passes it gains and their
  lengths) counts only once every bit of the entry has been read. A header
  cut mid-entry leaves that code-block as it was, and nothing after a cut
  header in that tile-part is read.
- **Packet bodies.** Each code-block takes the contributions whose bytes are
  wholly present and decodes the passes their headers counted. A
  contribution cut short is dropped whole, with every later contribution to
  that code-block. Without termination on every pass, a contribution's
  bytes hold several passes of one codeword with no boundary between them
  that a decoder could find, so no part of a cut contribution is decoded.
- **The codeword runs on.** Where a code-block's passes span several
  contributions as one codeword, the last pass a prefix holds is decoded as
  the arithmetic decoder reads past the end of its data, as 1 bits (T.800
  Annex C), where the whole file would hold the next contribution's bytes.
- **Reconstruction at the midpoint.** A coefficient whose bit-planes are not
  all decoded is reconstructed at the middle of the interval its decoded
  bits leave (T.800 E.1, with r = 1/2); a reversible coefficient whose
  bit-planes are all decoded is exact.
- **What the data held.** Every decode's result carries a `Reach`: for each
  number of discarded levels, the quality layers whose packets were all
  wholly present for the resolutions such a decode needs, and whether every
  packet of the codestream was. A longer prefix of the same data never
  reaches less.

A `Warning::Truncated` is recorded wherever the data ends before the
codestream's EOC marker.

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

## Damage

In lenient mode:

- **Tile-part lengths.** A length (Psot) that runs past the data is read to
  the end, as a truncated tile-part (`Warning::LengthPastEnd`), unless an
  SOT or EOC marker lies in the data it claims, which then ends it. A length
  that ends on neither an SOT nor an EOC marker, or a length of zero on a
  tile-part other than the last, ends the tile-part at the next SOT or EOC
  marker found by searching forward from its packet data
  (`Warning::LengthMismatch`); packet data can hold neither marker. A zero
  length on the last tile-part runs to EOC, as T.800 A.4.2 allows.
- **The end of the codestream.** A missing EOC marker is truncation. Bytes
  after EOC are ignored (`Warning::TrailingData`).
- **Unknown markers.** Codes 0xFF30 to 0xFF3F carry no segment and are
  skipped, as T.800 A.1.3 requires, with no warning. Any other code Part 1
  does not assign, met in a main or tile-part header, is skipped by its
  length where that lands exactly on a marker valid at that point or on the
  end of the data; otherwise the decoder searches forward from it for the
  next valid marker (`Warning::UnknownMarker`). Codes that Part 2, Part 8
  and Part 11 define are named in the warning.
- **Marker segment lengths.** A main header segment whose length ends
  neither on a marker (one whose own length, where it has one, ends on a
  marker in turn) nor at the end of the data is taken to run to the next
  valid marker found by searching forward (`Warning::BadSegmentLength`). A
  tile-part header segment that runs past its tile-part ends the header
  there, and the tile-part has no packet data
  (`Warning::SegmentOverrun`).
- **Misplaced markers.** A marker segment where T.800 does not allow it is
  skipped: a COD, COC, QCD, QCC or RGN in a tile-part other than its
  tile's first, or a main header segment in a tile-part header
  (`Warning::MisplacedMarker`). A tile-part naming a tile the image does not
  have is skipped (`Warning::BadTileIndex`).
- **Packet headers.** A header holding values that cannot be right (a
  code-block with more zero bit-planes than the code allows, a length of
  more than 32 bits), or one that references bytes its tile-part does not
  hold where the tile-part itself is whole, ends the reading of that
  tile-part (`Warning::BadPacketHeader`). A missing EPH marker that the
  coding style promises is skipped over (`Warning::MissingEph`); SOP
  markers are optional, and read where present.
- **Code-block data.** A marker (0xFF followed by a byte above 0x8F) inside
  a code-block's data ends that code-block's data there
  (`Warning::MarkerInCodeBlock`). Passes beyond what a code-block's
  bit-planes allow are not decoded (`Warning::TooManyPasses`). A wrong
  segmentation symbol ends the code-block's decoding at that bit-plane
  (`Warning::BadSegmentationSymbol`).
- **Colour transforms.** Where the three components a colour transform
  joins differ in their samples, in number or in place on the reference
  grid, or in wavelet, the transform is not applied to that tile
  (`Warning::ColourTransformSkipped`).

Refused in either mode, with an error:

- A main header without SIZ first, or without COD or QCD
  (`Error::Invalid`).
- Header values T.800 does not allow: image and tile geometry, precision,
  subsampling, code-block and precinct sizes, decomposition levels,
  progression orders, component indices (`Error::Invalid`).
- Features outside Part 1: HTJ2K code-blocks, Part 2 wavelet kernels,
  colour transforms, quantisation and region-of-interest styles
  (`Error::Unsupported`).
- PPM and PPT marker segments in the same codestream (`Error::Invalid`).
