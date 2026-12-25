# Truncated, damaged and hostile input

This document says what pnj2k does with input that is not a clean,
whole, conforming file: files cut short, files that depart from the
standard, and files or requests that ask for more than the caller
allows. It is for anyone deciding how a program should treat such input,
choosing between lenient and strict mode, or setting limits.

Where to start:

- **Most readers** need only [Modes](#modes),
  [In either mode](#in-either-mode) and [Limits](#limits).
- **Streaming**, decoding files that are still arriving: read
  [Truncation](#truncation).
- **Reference.** [Compliance classes](#compliance-classes),
  [Damage](#damage) and [Refused in either mode](#refused-in-either-mode)
  list case by case what a parse or decode does.

Clause numbers refer to ISO/IEC 15444-1 (ITU-T T.800), unless another
standard is named. The others are T.801 (Part 2), T.803 (Part 4,
conformance testing), T.804 (Part 5, reference software) and T.814
(Part 15, HTJ2K).

## Contents

- [Terms](#terms)
- [Modes](#modes)
- [In either mode](#in-either-mode)
- [Limits](#limits)
- [Truncation](#truncation)
- [Compliance classes](#compliance-classes)
- [Damage](#damage)
- [Refused in either mode](#refused-in-either-mode)

## Terms

New to JPEG 2000? The README's
[JPEG 2000 in five minutes](../README.md#jpeg-2000-in-five-minutes) and
the crate guide's [glossary](../crates/pnj2k/README.md#new-to-jpeg-2000)
explain codestreams, resolution levels, quality layers, tiles,
components, code-blocks, coding passes, precincts and packets. This
document also uses:

- **Prefix.** The start of a file: the bytes that have arrived so far.
- **Tile-part.** A tile's data can be split into tile-parts, each with a
  header of its own.
- **Contribution.** What one packet gives one code-block: the coding
  passes, and their bytes, that one quality layer adds.
- **Codeword.** The bytes of a run of a code-block's passes, coded as one
  unit. Unless every pass is terminated, one codeword spans several
  passes, and often several contributions.
- **HT set.** An HTJ2K code-block's passes come in sets: a cleanup pass,
  then up to two refinement passes. Each set codes the block over again.
- **Progression volume.** A range of layers, resolutions and components
  whose packets come next, as a POC marker segment describes it.

Markers and the fields of marker segments go by the standard's names:

| Marker | What it is |
|---|---|
| SIZ | The image's size, tiles and components. Its field Rsiz gives the capabilities the codestream needs, Csiz the component count, and XRsiz and YRsiz each component's subsampling. |
| CAP, PRF, CPF | Capabilities (such as HTJ2K's), the profile, and the corresponding profile |
| COD, COC | Coding style, for every component or for one |
| QCD, QCC | Quantisation, for every component or for one |
| RGN | A region-of-interest shift, for one component |
| POC | Progression order changes |
| TLM, PLM, PLT | Lengths of tile-parts, and of packets |
| PPM, PPT | Packed packet headers, in the main header or in a tile-part header |
| CRG, COM | Component registration offsets, and comments |
| SOT | The start of a tile-part. Its fields are the tile-part's length (Psot), its index among its tile's tile-parts (TPsot), and the count of its tile's tile-parts (TNsot). |
| SOD | The start of a tile-part's packet data |
| SOP, EPH | The start of a packet, with its number (Nsop), and the end of a packet header. Both are optional. |
| EOC | The end of the codestream |

Mb is the number of magnitude bit-planes of a sub-band's coefficients.

## Modes

Every parse and decode runs in one of two modes. The mode is chosen at
`Codestream::parse`, and kept by every decode of that codestream.

- **Lenient**, the default, decodes every conforming codestream, and also
  works around the truncation and damage this document lists. It records
  each workaround as a `Warning`, given by `Codestream::warnings` and on
  every decode's result (`Image::warnings`, `Planes::warnings`,
  `Decoded::warnings`).
- **Strict** fails with `Error::Strict` where lenient mode would record a
  warning. So a codestream that strict mode decodes conforms in every
  respect this document lists. Strict mode suits validators and checking
  an encoder's output. It refuses truncated data.

How warnings are kept:

- A warning equal to one already recorded, of the same kind at the same
  offset or in the same tile, is not recorded again.
- A parse or decode records at most 256 distinct warnings, the first it
  meets, and drops the rest.

## In either mode

Whatever the mode:

- **No panic**, on any input.
- **No read past the data.**
- **No allocation past the `Limits`.** Each limit is checked before what
  it bounds is allocated ([Limits](#limits)).
- **The same data, or a longer prefix of it.** A decode, a reach or an
  extend is handed the data again. It fails with `Error::DataMismatch`
  where that data is shorter than the data parsed, or its first bytes
  differ from them. The bytes are compared by a 64-bit digest of every
  byte parsed.

## Limits

`Limits` bound what headers can make the crate allocate, and how many
progression volumes a tile's walk takes. Give them to
`Codestream::parse`; every decode of the codestream keeps
them.

| Limit | Bounds | Default |
|---|---|---|
| `max_width`, `max_height`, `max_area` | the image on the reference grid, checked as SIZ is read | 65,535, 65,535 and their product |
| `max_components` | the components (Csiz) | 16,384 |
| `max_tiles` | the tiles in the image's grid | 65,535 |
| `max_code_blocks` | the code-blocks, and the precincts, in one tile, checked as it is laid out | 2^24 |
| `max_layout_bytes` | tile layouts, including code-blocks, precincts, tag trees and packet contributions ([how they are counted](#details-how-memory-is-counted)) | 256 MiB |
| `max_decoded_bytes` | output samples and decode workspace, including parallel decoding and colour conversion ([how they are counted](#details-how-memory-is-counted)) | 1 GiB |
| `max_progression_volumes` | the progression volumes a tile's walk through its packets takes from its POC segments, each of which costs a step for every component and resolution it covers | 2,387,055, the most a conforming codestream gives a tile: a full POC segment of 9,361 in each of 255 tile-part headers |

### Past a limit

- Every limit but `max_progression_volumes` fails with
  `Error::LimitExceeded`.
- When POC segments exceed `max_progression_volumes`, the decoder walks
  only the permitted volumes, and records `Warning::TooManyVolumes`.
  Packets found only in later volumes are not read. Strict mode fails on
  the warning.

### Large images

An image wider, taller or of more samples than `max_width`, `max_height`
or `max_area` allow is refused as SIZ is read, before the parse
allocates anything. To take one, raise those three, and `max_tiles`
where it has more tiles.

A decode of such an image at a reduced resolution
(`DecodeRequest::reduce`), or of a region (`DecodeRequest::region`), then
holds samples for what it gives, and the transform's few lines across
it, not for the whole image. But:

- each tile it reads is still laid out whole, within `max_code_blocks`
  and `max_layout_bytes`;
- a tile-component too deep for the line-based transform is decoded
  whole.

### Out of memory

A decode reserves its output and working planes, and each tile's layout,
before it fills them. Where the system refuses that memory, the decode
fails with `Error::OutOfMemory` rather than aborting.

### Reused buffers

A decoder reuses working buffers between decodes.

- Before a changed decode, it releases retained buffers if keeping them
  alongside the new decode's memory budget would exceed the current
  codestream's limits.
- Consecutive successful decodes of the same parsed codestream and its
  parsed data, with the same request, on an executor of as many threads
  and groups, keep reusing those buffers.

### Decode time

The limits bound a decode's memory, and its time only through that.

- A decode decodes every coding pass the packet headers give a
  code-block, as T.800 D.4.1 requires, with 0xFF where the pass's bytes
  run out.
- T.803 A.1.6 asks a decoder of compliance class 2 for up to 88 passes
  of each code-block, and a few bytes of header give a 64 by 64
  code-block that many.
- So a small file can take as long to decode as a real image of its
  size: about 2 to 4 minutes on one thread, for a file of about 1 MB that
  claims the 1 GiB of samples the default limits allow.

To bound that time:

- set a smaller `max_area` or `max_decoded_bytes`; or
- use `DecodeRequest::cancel`. A decode checks its flag before each tile
  and each code-block.

### Details: how memory is counted

**`max_layout_bytes`**

- It counts one tile, for decoding or `reach`.
- For `extend`, it counts all retained tile layouts together.
- Packet contributions count as their lists grow.
- The limit on a tile's code-blocks and precincts is the tile's alone
  for `extend` too: `extend` refuses a tile past it as a decode does,
  whatever other tiles it holds.

**`max_decoded_bytes`** counts:

- the output or caller-supplied buffer;
- working planes;
- inverse-transform strips and lines;
- code-block flags and magnitudes;
- state for every tile-component, and tile-components decoded whole
  where needed;
- upsampling, and colour-conversion planes and lookup tables.

Each reusable buffer counts at the largest size any tile or permitted
code-block needs. Parallel decoding also counts:

- one code-block decoder per thread;
- rows decoded ahead;
- a few lines of a component synthesised ahead, for each thread past the
  first;
- a copy of the largest tile code-block's codewords per thread;
- shared locks, at their largest platform size.

**Transcodes.** A transcode counts what it writes against
`max_decoded_bytes`, apart from what its threads reserve:

- the HT bytes of a tile's code-blocks, with the packets of the tiles
  before it, as each block is transcoded;
- the tile's packets, beside those bytes;
- the output, beside the packets it is made of.

A codestream of many layers makes `Layers::Exact` several times its
size, which this bounds. A transcode spread over threads stops them past
the limit, and finds again on the caller's thread the block one thread
stops at, so that its error is one thread's.

**Other parse storage** grows with input length. Tile-component coding
parameters have an entry budget of `max(input_bytes, 65536)`. A parse
exceeding that budget fails with `Error::LimitExceeded` before
allocating the entries. Conforming codestreams stay within this budget.

## Truncation

In lenient mode, a codestream cut anywhere after its main header decodes
to the best image its whole packets give.

### Where the data may end

**The main header must be whole.** Data that ends inside it is
`Error::Truncated`, whatever the segment it ends in holds.

- Packed packet headers, registration offsets, quantisation steps and
  comments hold byte pairs that read as markers. So a segment whose
  length runs past the data is taken for one the data cuts short, and
  its bytes are not searched for the next marker
  ([Marker segment lengths](#marker-segment-lengths)).
- The main header ends at the first SOT marker (A.4.2), or at an EOC
  marker after it. Data that ends before one, between the header's
  segments, is `Error::Truncated` too, since a longer prefix may hold
  more of them: a COC, a POC or a CRG that changes what the parse gives.

**After the main header, the data may end anywhere**, even inside the
first tile-part's header. That decodes to an image of every component's
mid-level (zero coefficients).

- A tile-part header the data ends inside, or inside one of its segments
  or a segment's length, is truncated there with `Warning::Truncated`,
  and `Warning::LengthPastEnd` where its length runs past the data.
- The segment is not read, and neither it nor the rest of the data is
  searched for the next marker, for a comment can hold another
  codestream's markers, as tile 29's header in T.803's `p1_04` does.
- The tile-part holds no packet data until a longer prefix brings its
  SOD marker.

**Just the main header.** `Codestream::parse_main_header` gives that
image sooner. It reads the main header alone, as a codestream of no
tile-part:

- it reads the segments the data holds whole, up to the first SOT or EOC
  marker;
- once SIZ, COD and QCD are whole, it decodes to the same mid-level,
  with `Warning::Truncated`;
- its levels and comments are those of the segments read.

**JP2 files.**

- A JP2 file that ends before its codestream box, or between boxes with
  none of them a codestream box, is `Error::Truncated` too, since a
  longer file could go on.
- A main header that ends where a whole codestream box does is not
  truncated: no longer file brings it more, and the file is
  `Error::Invalid` ([Refused in either mode](#refused-in-either-mode)).

### What a prefix decodes to

A prefix decodes to exactly what the following sections describe.

#### Packet headers

Every packet header is read in its progression order. A code-block's
entry in a header counts only once every bit of the entry has been read:
whether it is included, its zero bit-planes when first included, the
coding passes it gains and their lengths. So a header cut mid-entry
leaves that code-block as it was.

#### Cut packets

- A packet the data cuts short, in its header, an SOP or EPH marker, or
  its bodies, ends the reading of its tile-part, with no warning but
  `Warning::Truncated`. A longer prefix reads it again from its start.
- Under PPT, packed headers or bodies that end while the codestream is
  cut short are treated the same way, since a later tile-part may hold
  the rest.
- A packet whose header PPM or PPT holds needs of the data its bodies
  alone. Where the data ends before its SOP marker segment, or inside
  it, it is read as one with none (A.8.1 makes the segment optional). So
  an empty packet is whole there, and the reach does not fall as the
  prefix grows into the segment.
- A last tile-part of length 0, which runs to EOC (A.4.2), stays open
  until a longer prefix shows its EOC or the next SOT.
- A tile's last packet that its last tile-part's length cuts short, as
  T.800 B.11 allows, is read the same way in a codestream whole, with no
  warning at all ([A tile cut short (B.11)](#a-tile-cut-short-b11)).

#### Packet bodies

Each code-block takes the contributions whose bytes are wholly present,
and decodes the passes their headers counted.

Of the contribution the end of the data cuts short, a decode keeps the
bytes present, and decodes the passes those bytes decide alone. The
passes before it in its codeword read on into those bytes, as they do in
the whole codestream.

How a decode finds the passes the bytes decide: without termination on
every pass, a contribution's bytes hold several passes of one codeword,
with no boundary between them that a decoder could find. So:

1. Each of its passes is decoded in turn.
2. The decode stops at the first pass whose decisions may have taken into
   the arithmetic decoder's code register a bit past those bytes: where
   the whole codestream's next bytes could decide otherwise than the 1
   bits the decoder is fed (Annex C).
3. That pass is undone, and ends the code-block's decode.

The passes it keeps are those a decode of the whole codestream gives,
bit for bit, and so is every pass before them, since the test counts
every bit taken since the codeword began.

More rules for the cut contribution:

- Where a pass before it reads past the bytes left, as one may read past
  those of its own contribution
  ([The codeword runs on](#the-codeword-runs-on)), the cut contribution
  keeps none of its own.
- Every later contribution to that code-block is dropped, and a longer
  prefix reads the cut packet again.
- A transcode codes the passes kept again, so that its output decodes as
  its input does.
- The cut contribution is dropped whole where it is an HT code-block's,
  whose segments are read from both ends; where its passes are raw
  (selective arithmetic coding bypass); and where the read takes the cut
  for damage.
- A strict decode holds its segment to no termination, since the cut
  leaves none, and its last byte to no rule
  ([Code-block termination in strict mode](compliance.md#code-block-termination-in-strict-mode)
  in compliance.md).

#### The codeword runs on

Where a code-block's passes span several contributions as one codeword,
the last pass a prefix holds is decoded as the arithmetic decoder reads
past the end of its data: as 1 bits (Annex C), where the whole file
would hold the next contribution's bytes.

#### Reconstruction at the midpoint

- A coefficient whose bit-planes are not all decoded is reconstructed at
  the middle of the interval its decoded bits leave (E.1, with r = 1/2).
- So is a coefficient of a region of interest, once its shift is taken
  off (H.1).
- A reversible coefficient whose bit-planes are all decoded is exact.

### Fixed or floating point

The 9/7 of a component of up to 8 bits runs in 16-bit fixed point by
default. It runs in floating point where the packets a decode reads hold
data fine enough for fixed point's own rounding to count: where the
quantisation error they leave comes to under about two code values RMS.

- That is judged from the data a decode holds. So a prefix, or a decode
  of fewer layers than the codestream has, takes floating point where
  what it holds is that fine, and keeps fixed point where it is coarser,
  as a texture's first bytes are.
- These take floating point too, judged from the headers:
  - an image's alpha, the second component of two or the fourth of four;
  - a component of which a decode synthesises no level;
  - every component of an image of 32 by 32 pixels or fewer, at the
    resolution decoded.
- `DecodeRequest::fixed_point(false)` asks for floating point
  throughout.

Where the image lies within its components' range, the two lie within
about a code value of each other. Where it does not, see
[Samples out of range](#samples-out-of-range).

### Samples out of range

A pass decoded past its codeword's data can give a coefficient several
times what the whole file gives it, and the image an area far outside a
component's range, which the output clamps to the range's end. A
damaged codestream can do the same, and so can one whose coefficients
were made for another image's geometry, though it parses without a
warning. Each transform holds such samples differently:

- **Floating point** holds any such sample.
- **The 9/7's 16-bit fixed point**, a decode's default for components of
  up to 8 bits, holds a flat area out to about 1.3 times the range from
  its middle, and saturates past that. The area keeps its end of the
  range, and samples beside such an area may lie tens of code values
  from floating point's.
- **The 5/3 in 16-bit integers**, which components of up to 8 bits whose
  subbands have at most 14 bit-planes take, saturates too.
  - An image's coefficients of that many planes never take it past 16
    bits, but a codestream's can, by up to two and a half times, at a
    single step.
  - Each step's term is worked out whole, and what a sample becomes
    stops at the end of 16 bits. So the output clamps such a sample to
    the end of the range the 32-bit path takes it to.
  - A step whose result fits 16 bits gives the 32-bit path's samples, so
    a lossless decode is exact as before.
- **The 5/3 in 32-bit integers** takes a component only of as many
  bit-planes as cannot take it past 32 bits: 23 to 29, by its levels.
  The rest go to 64 bits, so that a codestream's coefficients of more
  planes decode exactly and clamp.

No code-block's coefficients pass those bit-planes: an HT code-block's
cleanup magnitudes past them are damage ([HT code-blocks](#ht-code-blocks)).

### What the data held

Every decode's result carries a `Reach`: for each number of discarded
levels, the quality layers whose packets were all wholly present for the
resolutions such a decode needs, and whether every packet of the
codestream was.

- `Codestream::reach` gives the same without decoding.
- A longer prefix of the same data never reaches less.
- A decode of a region reads only the tiles the region touches, so its
  reach, and the warnings it gives of packets, cover those tiles alone.
- A decode that discards levels reads a tile's packets only as far as
  the last of the resolutions it keeps. Its reach counts for its own
  number of discards and more. It is complete only where it read every
  packet, and it gives no warning of a packet after that last.

A `Warning::Truncated` is recorded wherever the data ends before the
codestream's EOC marker.

### Extending and parsing again

`Codestream::extend` accepts a longer prefix of the same data, and
parses its headers again.

- Packet reading resumes at each tile's first incomplete packet.
- If parameters, tile-parts or packed-header placement change, the tile
  is read again from the start.
- A decode or `reach` given exactly the extended data uses those
  retained packets.
- Results match parsing that prefix afresh. The retained packets were
  read for every resolution, and a decode that discards levels takes the
  warnings of those before the last packet it keeps alone, and is not
  complete where a packet comes after that last.

`Codestream::parse_again` parses other data, or the same, in place of a
parse, in its mode and under its limits. It gives what a parse of that
data gives.

- One that fails leaves the codestream as it was.
- Where the data begins with the main header it parsed last, byte for
  byte, and the four bytes after it, and that parse warned of nothing in
  the main header, the main header is taken again and only the
  tile-parts are walked. Extending the codestream in between changes
  none of this.
- Every parse again has a cache identity of its own, so no decoder takes
  what it kept for one parse for another.

### A file as it arrives

`Stream::update` takes a file from its first byte, as far as it has
come, and gives one of three states:

| State | When | What decodes |
|---|---|---|
| `Waiting` | `Codestream::parse` and `parse_main_header` both find the data too short | nothing |
| `HeaderOnly` | `parse_main_header` alone takes the data | mid-level samples |
| `Parsed` | `Codestream::parse` takes the data | what the data holds |

- From `Parsed` on, an update extends the parse. The first update to
  reach it parses the data in place of the last file's parse, where
  `Stream::reset` kept one.
- An update that fails leaves the state and the codestream as they were,
  and the next one tries again. In lenient mode an error in the file is
  nearly always final.
- Once the main header is out, data that does not begin with the data of
  the last update that succeeded is `Error::DataMismatch`. While the
  stream waits, there is nothing to compare.
- Strict mode judges each prefix as a whole file. It never gives
  `HeaderOnly`. A prefix that ends inside the packet data of a tile-part
  that gives its length is `Error::Strict`. One that ends anywhere else
  before the file does waits, as in a tile-part of length 0, which runs
  to the end of the codestream.

### Quality as bytes arrive

Adding bytes adds whole packets, and the passes of the cut contribution
that its bytes decide. A code-block never decodes fewer passes from a
longer prefix, except where the longer one brings a later tile-part of
the cut packet's tile. B.11 lets only a tile's last packet be cut short,
so the cut is then damage, and the passes the cut contribution gave are
dropped ([A tile cut short (B.11)](#a-tile-cut-short-b11)).

Even so, the image's error against the whole file's decode is not
guaranteed to fall with every packet, for any decoder that uses every
whole packet:

- A component's packet can land before those of the components a colour
  transform joins it with. Luminance with no chrominance yet can lie
  further from a saturated colour than the mid-grey before it, and the
  inverse colour transform's output is clamped to the samples' range.
- A subband's coefficients can land before the rest of their level's.
  The 5/3 and 9/7 synthesis filters are biorthogonal, so the image
  synthesised from part of a level's coefficients is not the
  least-squares fit to the image, and even an exact coefficient can raise
  the error while its neighbours are missing.

## Compliance classes

ISO/IEC 15444-4 (ITU-T T.803) Annex A bounds what a decoder of each
compliance class must decode. It lets a decoder stop parsing once a
codestream passes its class's code-blocks, components or body bytes, and
decode what came before (A.1.3 to A.1.5). pnj2k's limits are its own.
Where a codestream asks for more than they hold, pnj2k does this:

**Image size** (A.1.2)

- A decoder decodes an image larger than its class at the largest
  resolution the class holds: 16,384 samples a side in the highest.
- The default `max_width` and `max_height`, 65,535, pass that. An image
  past them is refused as SIZ is read (`Error::LimitExceeded`).
- With the limits raised, a decode that discards levels
  (`DecodeRequest::reduce`) gives the image at the resolution a class
  asks for, and its memory follows that resolution
  ([Large images](#large-images)).

**Code-blocks and body bytes** (A.1.3, A.1.5)

- A tile is laid out whole, every component and resolution, whatever a
  decode discards, and its packets' contributions count towards the same
  layout.
- A tile whose layout passes `max_layout_bytes` is refused
  (`Error::LimitExceeded`). That is 256 MiB by default, about four
  million code-blocks at one precinct to a resolution. The tile is not
  decoded up to the code-block or byte the limit falls at, as A.1.3 and
  A.1.5 would have it.
- Within Cclass 1's sizes, only precincts of a few samples come near it:
  2048 by 2048 samples of four components in precincts of 4 by 4
  samples pass it.
- Under the default limits, `max_code_blocks`' 2^24 is never the first
  met.

**Deep code-blocks** (A.1.6)

- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give (Mb is at most 37, and the shift at
  most 255), decodes its 62 most significant planes, in either mode and
  with no warning.
- The passes of the planes below them are dropped, and its coefficients
  are reconstructed at the middle of the interval the planes decoded
  leave.
- An HT code-block's cleanup pass codes every plane down to its own
  together. So one that lies below those kept is read whole, and its
  magnitudes cut to them.
- A.1.6 asks a decoder only for the passes of a code-block's most
  significant M bit-planes, M being 30 in the highest class.
- A coefficient of the region keeps every bit it has, since its bits lie
  in the code-block's top Mb planes.

**Progression volumes** (A.1.11)

- The classes above 0 put no explicit limit on the progression order
  changes a codestream holds, and let a decoder skip packets only for its
  other limits, such as Ncb and Lbody.
- pnj2k's walk of a tile takes as many volumes from its POC segments as
  `Limits::max_progression_volumes` allows: 2,387,055 by default. That is
  a full POC segment of 9,361 volumes in each of the 255 tile-part
  headers a tile can have, the most a conforming codestream gives a
  tile. So every tile T.800 allows is walked whole.
- Only a damaged codestream gives a tile more. The walk then warns
  (`Warning::TooManyVolumes`) and leaves unread the packets only later
  volumes give, and strict mode fails.
- Each volume costs the walk a step for every component and resolution
  it covers. A caller can lower the limit to bound one tile's walk,
  though the steps a codestream's POC segments give still grow with its
  length, since each volume takes seven of its bytes.

## Damage

This section is a reference. It lists, kind by kind, the damage lenient
mode works around and how. Strict mode fails where lenient mode would
warn ([Modes](#modes)). Some checks, marked here, are made by a strict
decode alone.

What follows holds in lenient mode:

- [The codestream's structure](#the-codestreams-structure): tile-part
  lengths, tile-parts, the end of the codestream.
- [Marker segments](#marker-segments): unknown, misplaced, repeated and
  damaged segments, and values out of range.
- [Profiles](#profiles).
- [Packets](#packets): packet headers, cut tiles, packed headers, and
  the data of Part 1 and HT code-blocks.
- [JP2 boxes](#jp2-boxes).
- [Transcodes](#transcodes).

### The codestream's structure

#### Tile-part lengths

A tile-part's length (Psot) can be wrong in several ways.

**A length that runs past the data** is read to the end, as a truncated
tile-part (`Warning::LengthPastEnd`), unless an SOT or EOC marker lies
in the data it claims past its header, which then ends it. A header the
data ends inside is not searched
([Where the data may end](#where-the-data-may-end)).

**A length that ends on neither an SOT nor an EOC marker, or a length of
zero on a tile-part other than the last,** ends the tile-part at the
next SOT or EOC marker found by searching forward from its packet data
(`Warning::LengthMismatch`).

- Packet data can hold neither marker, except for the code an SOP marker
  segment's packet number (Nsop) and the byte after it may make, which
  the search passes over.
- A length that ends on one of them but holds another is searched past
  the same way: it would take the tile-parts it spans for packet data.
- So is a length that ends inside the tile-part's header, inside a
  marker segment or on one, where the header's segments run on from
  there by their lengths to SOD, or past the end of data that may be a
  prefix. The segments' lengths are taken over it, the header is read on
  to its SOD, and the search begins in the packet data after it. It
  never begins in a body the segments' lengths cover, which may hold
  another codestream's markers (A.4.2, A.4.3).

**The tile-part's length is taken** as it is
([Damaged tile-part headers](#damaged-tile-part-headers)) where:

- the header's segments do not run on so;
- the length lands on an EOC marker; or
- the length lands on an SOT marker segment whose own length is 0, runs
  past the data, or lands on an SOT or EOC marker in turn, as a
  following tile-part's does.

**Lengths taken without a search.** Lenient mode trusts some lengths
without searching the bytes they span:

- In an image of one tile, it takes a length that lands where the tile's
  next tile-part by its index (TPsot) begins, or on EOC once the tile has
  as many tile-parts as it counts (TNsot). A tile-part hidden in the
  bytes would make the index or the count wrong as well.
- In an image of several tiles, it takes the length of a tile-part so
  where, walking the tile-parts along their lengths, each with the index
  that follows its tile's last, every tile has a tile-part after it, or
  as many as it counts. One hidden in it would make an index or a count
  wrong.
- Strict mode searches every tile-part.

**A zero length on the last tile-part** runs to EOC, as A.4.2 allows.

#### Tile-parts

- **Unknown tiles.** A tile-part naming a tile the image does not have
  is skipped (`Warning::BadTileIndex`).
- **Order.** A tile-part whose index (TPsot) is not the number of its
  tile's tile-parts before it, or is 255, past the 254 Table A.5 allows,
  is warned of (`Warning::TilePartOrder`).
- **Shuffled tile-parts.** Where the indices of a tile's tile-parts the
  data holds are 0 to one less than their number, each once, its
  tile-parts are read in the order of those indices, as Table A.5 has
  them appear. So tile-parts shuffled whole decode as they were encoded:
  - Their packet headers do too: in the packets, in PPT marker segments,
    or in PPM ones, whose series of headers follow the tile-parts in the
    order the codestream holds them (A.7.4).
  - So do their coding parameters. Such a tile takes its COD, COC, QCD,
    QCC and RGN marker segments from the header of index 0, where A.6.1
    to A.6.5 put them, as a tile whose tile-parts come in order takes its
    first tile-part's. Those of the tile-part the codestream holds first
    are misplaced.
  - It takes the progressions its headers' POC marker segments describe
    in the order of the indices, in which its first POC must come in the
    header of index 0 (A.6.6).
  - The packets run on through the tile-parts in that order. So in a
    prefix, a tile-part the data cuts short ends them: those after it are
    read once a longer prefix holds it whole.
- **Otherwise**, where an index is missing or repeated, or a prefix holds
  only some, the tile-parts are read where the codestream holds them,
  and the tile takes the coding segments of the tile-part it holds
  first.
- **Counts.** A tile-part whose count of its tile's tile-parts (TNsot) is
  neither 0 nor, in a codestream whole, how many it holds is warned of
  the same way, and the count is not used.
- **Missing tiles.**
  - A codestream whose EOC follows its main header, with no tile-part at
    all, decodes every tile as missing (`Warning::NoTileParts`).
  - One that holds tile-parts, but none of some tile, which B.11 has hold
    one at least, decodes that tile as missing too. Each such tile is
    warned of once its EOC marker is met (`Warning::MissingTile`). A
    prefix, of which a longer one may hold the tile's tile-parts, is not.

#### The end of the codestream

- A missing EOC marker is truncation.
- Bytes after EOC are ignored (`Warning::TrailingData`).

### Marker segments

#### Unknown markers

- **0xFF30 to 0xFF3F.** These codes carry no segment, and are skipped,
  as A.1.3 requires, with no warning, however many come in a row. A main
  header segment's length that ends on a run of them is taken to be
  right, as one that ends on the marker after them is.
- **Other codes Part 1 does not assign**, met in a main or tile-part
  header, are skipped by their length where that lands exactly on:
  - a marker valid at that point;
  - the end of the data or of its tile-part; or
  - where the data may be a prefix, an 0xFF byte that ends it.

  Otherwise the decoder searches forward from the code for the next
  valid marker. Either way the decode warns `Warning::UnknownMarker`,
  which names the part of ISO/IEC 15444 that defines the code, where one
  does.
- In a tile-part header, as in a main header, an SOT or EOC marker is
  one such a length lands on and such a search stops at, and it ends the
  header ([Misplaced markers](#misplaced-markers)). Neither passes into
  the next tile-part.
- One whose length runs past data that may be a prefix is truncation,
  its bytes unsearched ([Truncation](#truncation)).

**Part 2's marker segments** (T.801 Table A.19) are among these codes.

- They are present only where Rsiz flags the Part 2 capability each
  carries, which is refused ([Refused in either mode](#refused-in-either-mode)).
- Elsewhere they are segments Part 1 does not specify, which A.1 has a
  decoder discard by their length, as it does Part 8's and Part 11's.
- A decode then gives what the codestream gives without them, which is
  not what a Part 2 decoder gives where they change decoding.

#### Misplaced markers

A marker segment Part 1 assigns, where T.800 does not allow it, is
skipped (`Warning::MisplacedMarker`):

- a COD, COC, QCD, QCC or RGN in a tile-part other than its tile's first
  (or, where its tile-parts are read in the order of their indices, other
  than the one of index 0: [Tile-parts](#tile-parts));
- a main header segment in a tile-part header;
- a second POC in one header (A.6.6 allows one).

An SOT or EOC marker in a tile-part header ends that header, and the
tile-part has no packet data.

These are warned of the same way, but read:

- a CAP, PRF or CPF marker segment after a main header segment it should
  come before: CAP straight after SIZ (A.5.2), then PRF (A.5.3), then
  CPF (T.814 A.6), before any other segment Part 1 defines;
- a codestream whose Rsiz sets bit 14, which says the main header holds
  a CAP marker segment (A.5.2), and which holds none. That is
  `Warning::InvalidSegment`, naming SIZ, where HT code-blocks do not make
  it `Warning::HtNotDeclared`.

#### Repeated segments

- A second COD or QCD in one header is used in place of the first
  (`Warning::DuplicateSegment`).
- So is a second COC, QCC or RGN for one component in one header, of
  which A.6.2, A.6.5 and A.6.3 allow one per component. The later one
  gives that component's values, as a later COD or QCD gives the
  header's.
- The same warning marks a TLM, PLM, PLT, PPM or PPT segment whose index
  (Ztlm, Zplm, Zplt, Zppm or Zppt) one before it in the header has. A.7
  numbers each kind's segments in a header apart, which no more than 256
  can be. Packed headers of one index are read in the order the header
  holds them.

#### Marker segment lengths

- **In a main header**, a segment whose length ends neither on a marker
  nor at the end of the data is taken to run to the next valid marker
  found by searching forward. Where there is none, the main header ends
  with the data in a codestream box that is whole, and elsewhere is
  `Error::Truncated`.
- **A length that runs past the end of the data** is wrong, and searched
  past the same way, only where the codestream ends with the data: in a
  codestream box that is whole, or with an EOC marker on which the last
  tile-part's length (Psot) lands, or before which it is 0. Elsewhere the
  data may be a prefix, and is `Error::Truncated`
  ([Truncation](#truncation)).
- **In a tile-part header**, a length that ends on bytes that are not a
  marker is searched past the same way.
- **An SOT segment whose length is not 10** is skipped to the next SOT
  or EOC marker.
- **A segment whose length counts bytes past its last field** has them
  ignored: SIZ longer than 38 + 3 Csiz, or bytes after a COD, COC, QCD,
  QCC, RGN or POC segment's fields.

Each of these is `Warning::BadSegmentLength`.

#### Damaged tile-part headers

A tile-part header segment like these ends that tile-part's header:

| The segment | Warning |
|---|---|
| runs past its tile-part, where the header's lengths do not run on to SOD past it ([Tile-part lengths](#tile-part-lengths)); runs past the data; or has a length below 2 | `Warning::SegmentOverrun` |
| holds a value T.800 does not allow, such as a COC for a component the image lacks or a POC with a reserved progression | `Warning::InvalidSegment` |

The tile-part then has no packet data. The tiles and tile-parts before
and after it are read as usual.

- A segment that runs past its tile-part gives way to the tile-part's
  length. The search for an SOT or EOC marker that ends the tile-part
  begins where that length lands, not in the segment.
- After a value T.800 does not allow, the header's segments are passed by
  their lengths, where those land on markers. Where one lands on bytes
  that are no marker, the walk searches on from there for the next
  marker, as in an undamaged header
  ([Marker segment lengths](#marker-segment-lengths)). So the search for
  an SOT or EOC marker that ends the tile-part
  ([Tile-part lengths](#tile-part-lengths)) begins after them, never
  inside a body their lengths cover, which may hold any bytes (A.4.2).

#### POC bounds

A POC progression whose bounds Table A.32 does not allow gives the
packets its bounds cover in the tile, if any, in a main or tile-part
header alike (`Warning::InvalidSegment`). Bounds it does not allow are:

- a start resolution past 32;
- an end resolution past 33, or not past its start;
- an end component not past its start;
- no layer.

#### POC placement

- A tile's POC marker segments replace the main header's for the whole
  tile, their progressions taken in the order the tile-parts that hold
  them are read in.
- A.6.6 and B.12.3 put a tile's first in its first tile-part's header.
  One that first comes in a later tile-part's header (TPsot above 0) is
  warned of (`Warning::MisplacedMarker`, naming POC) and taken all the
  same.
- They also have each progression described before any of its packets.
  In strict mode alone, a decode that reads a packet a later tile-part's
  POC gives in an earlier tile-part fails, naming that segment. Lenient
  mode reads it as the tile's progressions give it, and a prefix is read
  again once the later tile-part's header comes.

#### Bits marked "x"

A.1.3 has a codestream hold at zero the bits of a parameter that no
field is assigned, and a decoder ignore them:

- the four high bits of a COD or COC segment's code-block width and
  height bytes (Table A.18);
- the three low bits of a reversible step's byte in a QCD or QCC segment
  (Table A.29).

They are ignored, so a code-block width byte of 0x14 gives 64 samples.
The segment is warned of, in a main or tile-part header alike, ending
nothing (`Warning::InvalidSegment`).

T.814 A.1 has an HTJ2K codestream hold at zero the bits it marks "r",
and leaves a decoder's behaviour open where one is set. pnj2k reads them
as clear, and warns of their segment the same way:

- in a COD or COC segment's code-block style: for HT code-blocks, every
  bit but the vertically causal one (Table A.3); for code-blocks of both
  kinds, the selective arithmetic coding bypass and termination bits
  (Table A.4);
- in a CAP segment's Ccap15: bits 6 to 10, and the value 01 of bits 15
  and 14 (Table A.2).

None of T.803's HTJ2K codestreams sets one.

#### Values no decode reads

Some fields change no sample, and are read only to be held to Annex A.
Each of these is warned of naming its segment
(`Warning::InvalidSegment`), with nothing else changed:

- an Rsiz Table A.10 reserves: bits 12 or 13, or a profile number it
  does not list (one with bit 15 is Part 2's);
- a COM segment's registration other than 0 or 1 (Table A.44), whose
  comment is kept as it reads;
- a CAP segment that gives no part's capabilities (Pcap 0);
- a PLT or PLM segment, or a tile-part's series of lengths in PLM, whose
  last byte has bit 7 set, ending inside a packet length (A.7.2, A.7.3,
  Table A.36);
- once the codestream is whole, TLM segments that do not give each
  tile-part the codestream holds, in order, its tile and its length as
  Psot gives it, or the bytes to the next tile-part or EOC where Psot is
  0 (A.7.1; ST 0 numbering the tiles in order, one tile-part each).

A prefix's tile-parts are not held to TLM. The packet lengths PLT and
PLM give are not held to the packets: the decoder finds each packet's
end itself.

#### RPCL and PCRL over other sampling

- B.12.1.3 and B.12.1.4 have XRsiz and YRsiz powers of two for each
  component of an RPCL or PCRL progression.
- A tile whose packets follow either order over a component sampled
  otherwise apart, on either axis, is read in the order B.12's loops give
  all the same. It is warned of as a decode sets out to read its packets
  (`Warning::ProgressionSampling`, which names the tile).
- The order is the coding style's where no POC gives the tile volumes,
  and otherwise each volume's over the components it covers, as far as
  the volumes the walk takes.
- CPRL, which B.12.1.5 does not restrict, is not warned of.

### Profiles

A codestream whose Rsiz declares Profile 0 or Profile 1 (Table A.10),
but breaks one of the restrictions Table A.45 sets for the profile, is
decoded as any other. It gets a warning for each restriction broken
(`Warning::ProfileRestriction`, which names the table's row), so strict
mode refuses it.

Every row is checked as the table states it: image size; tiles; image
and tile origin; the RGN shift; sub-sampling; code-block size and style;
packed headers; coding segments in tile-part headers; the LL resolution;
the first progression of a POC; the order of tile-parts; and precinct
size.

Profile 0's precincts are counted in tile 0, which has as many as any
tile has where the tiles, their origin and the sub-sampling keep the
profile's restrictions.

### Packets

#### Damaged packet headers

Invalid header values include:

- zero bit-planes for a code-block past 292, the most any code-block
  codes (Mb is at most 37, and a region-of-interest shift at most 255,
  Annex H);
- a code-block length of 2^32 bytes or more. B.10.7.1 lets a length be
  written in any number of bits (its NOTE 2), and one of more than 32 is
  read whole, those above the last 32 zero. A header that raises Lblock
  past 65,535, as many bits of it, is damage.

A header also fails if the byte after 0xFF has its most significant bit
set, violating B.10.1's bit-stuffing rule. These are damage too:

- references beyond a complete tile-part that a later tile-part of the
  tile follows;
- PPM headers ending mid-packet.

Each records `Warning::BadPacketHeader`, and stops reading that tile's
later packets, whose state depends on the damaged header.

**Resuming.** If SOP is enabled and headers are not packed in PPT,
reading can resume at the first SOP of a later tile-part.

- Its Nsop selects the packet number modulo 65,536, as A.8.1 specifies.
- Only precincts that lost no earlier packets can resume.
- A jump is rejected if the skipped bytes could not hold that many
  packets.

#### A tile cut short (B.11)

T.800 B.11 lets whole packets be dropped from the end of a tile, and
its last packet be cut short, its tile-part's length (Psot) saying
where.

- Where the data of a tile's last tile-part, as its length gives it,
  ends inside a packet's SOP marker segment, header, EPH marker or
  bodies, that packet is the tile's last. The cut is not damage: nothing
  is warned of for it, and strict mode accepts it.
- As for a prefix, the packets before it are read. Of the cut packet,
  the decode reads the contributions whose bytes are all present, and
  the passes of the one it cuts that its bytes decide
  ([Packet bodies](#packet-bodies)).
- Its precinct's layer is not whole, so the decode's reach counts the
  layers before it, and is not complete.
- While the data ends before the codestream does, the last tile-part it
  holds of a tile may yet be followed by another. A longer prefix that
  brings one reads the cut packet again, as damage.
- A packet whose header PPM or PPT holds is cut short only where it
  begins in the data, with its SOP marker segment or bodies. B.11 drops
  one that lies wholly past the data whole, its header too
  ([Packed headers](#packed-headers)).

#### Packet data left over

A tile's tile-parts hold its packets (B.11). Once a codestream whole has
given a tile's packets, or every one its data and packed headers hold,
the bytes of its tile-parts' data that no packet takes are ignored, and
warned of at the first (`Warning::TrailingPacketData`). They are:

- bytes after a tile-part's last packet that its length counts;
- the data of a tile-part whose packets' headers PPM or PPT does not
  hold.

A decode that discards levels warns of them only where it reads to the
tile's last packet. None does for a tile whose walk takes fewer volumes
than its POC segments give.

#### EPH and SOP markers

- A missing EPH marker that the coding style promises is read past
  (`Warning::MissingEph`). Where the data ends where the marker would
  be, that is truncation instead.
- SOP marker segments are optional, and read where present.
  - Strict mode holds each to its length, 4 (Table A.40,
    `Warning::BadSegmentLength`), and to its packet's number, counted
    from 0 in the tile modulo 65,536 (A.8.1, `Warning::InvalidSegment`).
  - Lenient mode reads past either, and takes the number only to take up
    reading again after damage.

#### Packed headers

- **Nppm.** PPM holds one Nppm for each SOT marker the codestream holds,
  in order (A.7.4), whether or not the parse kept that tile-part. A
  tile-part with Nppm 0 holds no packets.
- **PPM segments of the wrong length.** PPM segments that end before the
  last of those Nppm's bytes, or, in a codestream whole, hold bytes past
  them, are `Warning::BadSegmentLength`. Each tile-part takes what they
  hold of its headers.
- **Split headers.** A.7.4 and A.7.5 end each PPM and PPT segment with a
  completed packet header, and B.10 keeps an EPH marker with its header.
  These are read across all the same (`Warning::PackedHeaderSplit`,
  which names the segment):
  - a segment that ends inside a header, or between one and its EPH
    marker;
  - a PPM segment that ends inside a tile-part's Nppm.

  An Nppm's split is found as the codestream is parsed, and a header's as
  packets are read, so for those a decode reads. A PPM segment may end
  between a tile-part's Nppm and its first header.
- **PPT order.** A tile's PPT segments are read in the order of the
  tile-parts whose headers hold them, then by Zppt within each header
  (A.7.5).
- **PPT placement.** A.7.5 puts a PPT segment in the header of the
  tile-part whose data holds the packets it describes, or of an earlier
  one. Strict mode refuses one in a later tile-part's header, found as
  the packets are read (`Warning::MisplacedMarker`, naming the segment).
  Lenient mode reads it with no warning.
- **Packed headers that end early.** Packed headers that end inside a
  packet's header, or PPT bodies past the last tile-part's data, are
  damage once the codestream is whole, and truncation while it is cut
  short.

#### Code-block data

**A marker inside.** A marker (0xFF followed by a byte above 0x8F)
inside a code-block's data:

- of Part 1's passes ends that code-block's data there;
- of an HT code-block, whose bit-streams are read from both ends of a
  segment, is read as data, and the segment decoded whole.

Either way it is `Warning::MarkerInCodeBlock`. Every HT segment of the
layers decoded is looked at for one, whether or not its passes are
decoded.

**Too many passes.** A code-block's headers that give it more passes
than its bit-planes allow are warned of once read whole, and the passes
past the last are neither kept nor decoded (`Warning::TooManyPasses`).
That happens, for example, where its zero bit-planes reach its Mb and
region-of-interest shift together (B.10.5, Annex H) and leave it none.

**A wrong segmentation symbol** ends the code-block's decoding at that
bit-plane (`Warning::BadSegmentationSymbol`).

**Ending with 0xFF.**

- A raw segment of selective arithmetic coding bypass that holds its
  last pass as Table D.9 ends it (its refinement pass, or under
  termination on every pass its one), and that ends with 0xFF, which D.6
  forbids, is decoded as it would be without that byte. The 0xFF a
  decoder supplies past a segment's end (D.4.1) stands in for it. It is
  warned of (`Warning::BadTermination`).
- So is, by a strict decode alone, a packet's bytes for a code-block it
  decodes that end with 0xFF, which B.10.7 says they must not, except
  for bytes the end of the data or of their tile cuts short.

**Predictable termination.** Under predictable termination, a segment
that holds its last pass as Table D.8 or D.9 ends it, or the
code-block's last, is decoded as any, even where it ends otherwise than
D.4.2's procedure ends an arithmetic one, or D.6's alternating padding a
raw one. A strict decode alone looks for that, with the generic decoder,
and fails on it (`Warning::BadTermination`). The padding may start with
either bit: D.6 says it should start with a 0, which pnj2k's encoder
does, but does not require it.

#### HT code-blocks

**Which set is decoded.** A decoder takes one HT set of a code-block
(T.814 7.1.1): the last that has a cleanup pass within the layers
decoded.

**Undecodable sets.** Where that set's cleanup segment is not as clause
7 has it, the last set before it that is takes its place. With none, the
code-block's coefficients are all zero. Either way the decode warns
`Warning::BadHtCodeBlock`. A cleanup segment is not as clause 7 has it
where:

- it is too short or too long, or its last two bytes give an impossible
  length for its MEL and VLC byte-streams;
- a VLC or MagSgn bit-stream runs out;
- the set's first bytes are in passes that do not end with a cleanup
  pass.

T.814 gives such data no meaning, and what part of it decoded is not
kept.

**Magnitudes.**

- A magnitude that reaches past the 62 bit-planes a decoder holds of a
  code-block, counted from the lowest it keeps, is taken for damage too,
  though a conforming codestream reaches them where Mb and a
  region-of-interest shift together pass 62.
- A cleanup magnitude may reach into the code-block's zero bit-planes.
  T.814 counts them among the bit-planes an HT set skips (S_blk, B.3),
  and gives them the magnitude's high bits (7.6), as T.803's HTJ2K
  codestreams have them.
- One past the sub-band's Mb and region-of-interest shift together,
  which 7.6 gives no bit, is damage in either mode, as Part 1's passes
  can code no such bit. So no coefficient passes the bit-planes the
  decoder sizes a component's samples by.
- One past the bound of the MAGBP set the CAP marker segment declares
  (A.3.7, 8.7.3) is decoded as its bits read. So is a quad whose
  exponent bound U_q lies above its predictor and above every exponent
  of its samples, where 7.3.2 has it the largest of them and 7.3.7 its
  residual the least that holds them. A strict decode alone looks for
  these, and fails on one (`Warning::BadHtCodeBlock`).
- A U_q above 63, though, which gives the quad's samples more bits each
  in the MagSgn bit-stream than a decoder reads for one, is damage in
  either mode, whatever exponents its samples have. In a code-block of
  at most 62 bit-planes only a quad that breaks 7.3.2 has one.

**Bits past the bytes.** The MEL bit-stream reads ones past its bytes,
and a refinement segment's bit-streams zeros, as 7.1.3, 7.1.5 and 7.1.6
have them. Neither is damage.

**Faults that leave a set decodable.** A set that breaks a rule of T.814
that leaves it decodable is decoded all the same, and warned of
(`Warning::BadHtCodeBlock`):

- a refinement segment of 2047 bytes or more, or that ends with 0xFF;
- a cleanup segment with 0xFF at byte Pcup-1 (7.1.1);
- a byte after one of 0xFF, with its stuffed bit set, that the MagSgn or
  SigProp bit-stream reads bits from (7.1.2, 7.1.5). Bytes past the last
  it reads, such as padding of 0xFF and 0x80 to 0x8F, are no fault;
- a refinement segment that holds bytes in a set whose cleanup segment
  holds none (B.3), which is not decoded.

The sets that the set decoded supersedes, which a decode of fewer layers
takes, are held to 7.1.1's rules too, impossible lengths among them, and
warned of so.

**Declarations.** These are decoded all the same:

- HT code-blocks that neither Rsiz's bit 14 nor a CAP marker segment
  declares (T.814 A.2, A.3): `Warning::HtNotDeclared`.
- An HTJ2K codestream whose RGN marker segment gives a shift past 37,
  which T.814 A.5 does not allow where Part 1 allows 255:
  `Warning::HtRestriction`, which names the segment.
- An HTJ2K codestream whose CAP marker segment's Ccap15 says it belongs
  to a set of T.814 clause 8 that it does not (A.3.2 to A.3.6): the same
  warning, naming the set.

| Set | Broken where |
|---|---|
| HTONLY | a tile-component takes an SPcod or SPcoc of bit 6 clear |
| HTDECLARED | a tile-component takes one of bit 7 set |
| SINGLEHT | an HT code-block's packet headers give it passes past its first HT set's three: a second set (B.1) |
| RGNFREE | an RGN marker segment is present |
| HOMOGENEOUS | a tile-part header holds a COD, COC, RGN, QCD, QCC or POC marker segment, or a PPT marker segment is present (8.5) |
| HTREV | a tile-component takes HT code-blocks and the irreversible transform |

- The coding style a tile-component takes, under A.6's precedence, is
  what counts: a COD whose every component a COC overrides says nothing
  of them.
- All but SINGLEHT are found as the codestream is parsed. SINGLEHT is
  found as a decode reads the packets, so in those a decode reads, like a
  damaged packet header.

**CPF.** A CPF marker segment's corresponding profile is reported
(`Info::corresponding_profile`), and the codestream is not held to it.

#### Tile-components of both kinds of code-block

A tile-component can hold both HT code-blocks and Part 1's (code-block
style bits 6 and 7, T.814 Table A.4).

**How the kind is told.** A code-block's first codeword segment that
holds bytes tells its kind:

- an HT code-block's ends with a cleanup pass, and holds more than one
  byte, in a length of more than three bits that begins with a 0;
- any other is of Part 1's passes.

Passes of no bytes before it count as Part 1's. A code-block that no
segment of bytes tells the kind of decodes to zeros, as an HT code-block
of placeholder passes does.

**Lengths that read both ways.** A.4 asks that length of an HT
code-block, and nothing of Part 1's. But Part 1's length may be written
in more bits than it needs (T.800 B.10.7.1), and so read as an HT
code-block's. A.4's NOTE has the bytes tell them apart. Where such a
length's passes end with what would be the cleanup pass, the packet's
header reads the same either way, and the bytes are looked at as the
packet is read:

- An HT cleanup segment's last two bytes give a length within it (T.814
  7.1.1).
- Bytes that give none are Part 1's passes, read and decoded as such
  from there on.
- Bytes that do give one are decoded as an HT code-block, held in either
  mode to every rule above that a strict decode holds one to.
- They are decoded as Part 1's passes in one segment instead, with no
  warning, where that fails (the damage listed above), or where the
  bytes break a rule of T.814 that leaves them decodable, as an HT
  code-block of a conforming codestream never does. Such rules are 0xFF
  at byte Pcup-1 (7.1.1), a quad whose exponent bound U_q lies above
  every exponent of its samples (7.3.2), a magnitude past the MAGBP
  bound Ccap15 declares (A.3.7), and the rest listed above.
- A code-block that keeps to them all is decoded, and warned of, as any
  HT code-block is.

What this cannot tell apart:

- Such a code-block's later packets are read as an HT code-block's. This
  misreads Part 1's where one holds passes an HT code-block has in two
  segments, which T.814 gives no way to tell.
- Bytes of Part 1's that also decode as an HT code-block that keeps to
  every rule are taken for one, which T.814 leaves open.

**Passes after the cleanup pass.** Where passes follow what would be the
cleanup pass, in the packet of the first bytes, the two readings are of
different header bits there. The code-block is read as the HT
code-block its length says, as T.804's decoder reads it. Part 1's
written so, with more bits than its length needs and its first bytes in
passes that do not end a bit-plane, is misread. One written in the
fewest bits never is.

#### Background bits past Mb

- A region-of-interest shift may be larger than a sub-band's Mb (H.2.2
  asks only that it be at least the background's).
- A code-block's passes may then give a coefficient of the background,
  one with no bit from 2^s up, bits from 2^Mb up, which no conforming
  encoder writes (E-2 makes Mb the coefficients' width).
- H.1 discards them with the first s of the coefficient's Mb + s
  bit-planes (step 4): it keeps its Mb lowest, and is zero where it has
  no bit decoded among them.
- A decode does so, of Part 1's code-blocks and HT ones alike, and warns
  (`Warning::BackgroundPastMb`).
- A shift of at most Mb, or none, leaves no room for such a bit.

#### Colour transforms

A colour transform joins three components. It is not applied to a tile
(`Warning::ColourTransformSkipped`) where:

- the three differ in their separation on the reference grid (XRsiz,
  YRsiz), which G.2 and G.3 do not allow;
- they differ in wavelet; or
- the image has fewer than three.

That holds even where their samples are as many and lie alike, as in a
tile or an image a sample wide or high.

Where they differ in bit depth alone, which G.2 and G.3 do not allow
either, it is applied, as the encoder applied it
(`Warning::ColourTransformDepth`).

### JP2 boxes

A JP2 or JPH file wraps a codestream in boxes. Clauses I.x are those of
T.800 Annex I.

#### Missing boxes

These are read without the box (`Warning::MissingBox`, naming the box's
type):

- a file with no file type box, or no header box;
- a header box without an image header box or a colour specification
  box;
- a header box with a palette box but no component mapping box
  (I.5.3.4). The palette is ignored;
- a header box with an image header box but no bits per component box,
  where the codestream's components differ in depth or sign (I.5.3.1).
  The components are read as SIZ gives them.

#### Boxes out of place

Each of these is `Warning::MisplacedBox`, naming the box's type and
where it starts.

Read where they lie:

- a file type box that does not follow the signature;
- a header box after the codestream box, where none comes before it;
- an image header box that is not its header box's first;
- a colour specification box that another box parts from those before
  it (I.5.3 has them contiguous).

Ignored:

- a second header box;
- a second signature box before the codestream box (I.5.1 allows one);
- a second image header, bits per component, palette, component mapping,
  channel definition or resolution box in one header box;
- a second capture or display resolution box in one resolution box.

**After the codestream box.**

- Boxes after the codestream box are read only to find a header box the
  file holds nowhere else. Damage there ends the search, not the parse.
- A strict parse alone also walks them. Bytes after a whole codestream
  box that are not whole boxes, which I.2.2 does not allow, are
  `Warning::InvalidBox` at the first, naming its type as far as the data
  holds it.
- So is an image header whose IPR says the file holds an intellectual
  property box at the top level where it holds none, or the reverse
  (I.5.3.1), naming the image header box.

#### Boxes that disagree with the codestream

Each of these is `Warning::InvalidBox`, naming the box's type and where
it starts:

- an image header box:
  - whose height, width, component count or bits per component (BPC) is
    not that of SIZ's image;
  - that is not 22 bytes long; or
  - whose compression type is not 7, or whose UnkC or IPR is past 1
    (I.5.3.1, Table I.5);
- a bits per component box whose bits are not SIZ's, one for each
  component, or whose components are all alike, where I.5.3.2 has the
  box not found;
- a component mapping box:
  - with a mapping type Table I.14 reserves (MTYP past 1), read as
    direct use;
  - that names a component the codestream does not have, or a column
    the palette does not have (I.5.3.5); or
  - in a header box with no palette box, which I.5.3.5 does not allow.
    That box is ignored;
- a channel definition box that I.5.3.6 does not allow, or that makes a
  channel of signed values opacity, which Table I.16 has come of
  unsigned components alone;
- a first colour specification box of sRGB, greyscale or sYCC over a
  colour channel of signed values, a component's or a palette column's,
  which Table I.10 gives none of them.

A decode into pixels, which applies the mapping, refuses a mapping that
names what the file does not have, with `Error::Invalid`. A decode of
planes, or of components named, does not apply it.

A channel definition box must (Table I.17):

- name only the image's channels, and each of them;
- give each colour of the colour space a channel, where the decoder
  knows the colour space;
- give no two channels one type and association, except where either is
  unspecified;
- give no colour two opacity channels of either kind, its own or the
  whole image's, which goes with every colour.

The image is decoded as SIZ gives it, the definitions are read as they
are, and a definition of a channel the image lacks is ignored.

#### Colour specifications

The first colour specification box is held to what I.3.3 has the first
method be, "one of the methods as defined and restricted in this
Recommendation". A box like these is `Warning::InvalidBox`, naming the
box:

- of a method neither T.800 (1 and 2) nor, in a JPH file, T.814 (3 and
  5) defines;
- of an enumerated space other than sRGB, greyscale and sYCC (16 to 18,
  I.5.3.3);
- with bytes after its enumerated space (Table I.9), or after its H.273
  code points (T.814 Table D.3).

Then:

- A lenient parse reads the first box of a method it knows, as before.
- A strict parse also reads a restricted ICC profile (method 2). It
  refuses one of a class Table I.9 does not allow, one without the tags
  its class needs, and one that cannot be read. A lenient parse, whose
  decode does not depend on it, leaves the profile to an sRGB decode.
- A JPH file's profile of method 3 may be of any class.
- A transform by lookup tables in a restricted profile is not refused by
  a parse, only by an sRGB decode, which does not convert by it.

#### Channels

Where the decoder knows the colour space's colours:

- an image of channels past them without a channel definition box is
  `Warning::MissingBox`;
- one of fewer channels than colours without the box, which leaves a
  colour no channel (I.5.3.6), is `Warning::InvalidBox`, naming the
  colour specification box;
- a box that only restates its colours in their order, which I.5.3.6 has
  no file hold, is `Warning::InvalidBox`.

These are `Warning::InvalidBox` too:

- a channel definition box of a type Table I.16 reserves (all but 0 to 2
  and 65535, and in a JPH file 3, T.814 Table D.4);
- one of an association past the colours (Tables I.17 and I.18; a JPH
  channel of type 3 names an application's own colour);
- one of no description, or of bytes past its N (Table I.19);
- one of a colour channel in a JPH file without a colour specification
  (T.814 D.2);
- a component mapping box that gives direct use a palette column other
  than 0; or that ends with part of an entry, which is not read; or that
  holds no entry, which makes no channel and is ignored with its palette
  (I.5.3.5).

The channels are decoded as before.

#### Palette indices

A sample a palette looks up that lies past its last entry takes the
last, and one below 0 the first, in either mode and without a warning:
T.800 I.5.3.4 does not say what a reader does with one.

#### File type

These are `Warning::InvalidBox`:

- a file type box of the JP2 brand whose compatibility list lacks JP2's,
  or holds JPH's, which goes only with the JPH brand;
- one of the JPH brand whose list lacks JPH's (I.5.2, T.814 D.3);
- a file type box that lists 'J2P0' over a codestream whose Rsiz is not
  Profile 0's, or 'J2P1' over one of neither Profile 0's nor Profile 1's
  (I.5.2, Table A.45);
- the codestream box of a JPH file whose codestream's Rsiz lacks bit 14,
  which makes it no HTJ2K codestream (T.814 D.5 and A.2). It is decoded
  all the same.

The file is read as its brands say: a file that names JPH anywhere is
read as a JPH file.

With no warning:

- a file of another brand that lists JP2 or JPH;
- a JP2 file around an HTJ2K codestream, which T.800 I.5.4 leaves open.

#### Box structure

Each of these is `Warning::InvalidBox`:

- A box of length 0 in the header box, or in its resolution box, where
  that box gives a length of its own, which I.4 does not allow, is read
  to the end of the box around it.
- A resolution box of neither a capture nor a display resolution box
  (I.5.3.7) is read as one of none.
- A resolution box of bytes that are not whole boxes is read up to them.
- A capture or display resolution box of other than its six fields, or
  of a numerator or denominator of 0 (Tables I.20 and I.21), is read
  where it holds the fields.
- A palette box of bytes after its values, or of a value with bits set
  above its column's, which I.5.3.4 pads with zeros, is read from its
  columns' bits.

### Transcodes

A transcode to HTJ2K (`Transcoder`) keeps the mode its codestream was
parsed in.

- **Lenient.** It succeeds wherever a lenient decode of the codestream
  succeeds, whatever the decode works around above. The output decodes,
  at every resolution and every layer the transcode keeps, to the
  samples the decode gives. Its only failures are those a lenient decode
  fails with, the limits, and a prefix of a Part 1 codestream that holds
  no layer whole. An HTJ2K one passes through, and the report counts no
  layer held.
- **Strict.** A strict transcode refuses what a strict decode refuses.

What has a pixel-free repair is repaired, and the output conforms. What
has none is carried, so that a lenient decode of the output reads it as
one of the input does, and a strict one refuses it.

| The input holds | The transcode |
|---|---|
| a region shift past 37, which HTJ2K does not allow | lowers it to the least that sets the region apart, every subband's Mb, which is 37 at the most |
| what a JPH file cannot say of a JP2 file's header, such as two opacity channels | leaves it out, and reports it carried |
| HTJ2K already | passes the input through as it is, once a decode of it succeeds |
| damaged headers | repairs them: makes them again from what the parse took |
| a missing tile | repairs it: writes a tile-part of no packets |
| damaged packets | repairs them: writes them as the lenient read recovers them |
| a damaged code-block | repairs it: codes it again from its lenient decode |
| a colour transform a decode skips | repairs it: writes it as none |
| a colour transform over components of other bit depths | carries it |
| RPCL or PCRL over sampling other than by powers of two | repairs it: writes the packets in CPRL order |
| progression changes past the limits | repairs them: cuts them to those a decode walks |

`TranscodeReport::warnings` gives the lenient decode's warnings, and
`TranscodeReport::repairs` what was repaired or carried.

## Refused in either mode

**Not JPEG 2000.** Data that is neither a codestream nor a JP2 file
(`Error::NotJpeg2000`).

**A broken main header** (`Error::Invalid`):

- a main header without SIZ first, or without COD or QCD;
- one of whose segments holds a value T.800 does not allow: image and
  tile geometry, precision, subsampling, code-block and precinct sizes,
  decomposition levels, progression orders, component indices;
- PPM and PPT marker segments in the same codestream.

**Part 2 and later** (`Error::Unsupported`, naming what the data needs):

- a SIZ whose Rsiz sets bit 15 with any of the capability bits 0 to 11;
- Part 2 values in Part 1's own segments: wavelet kernels, array-based
  component transforms, and quantisation and region-of-interest styles;
- Part 15's code-block style bit 7 without its bit 6;
- a CAP marker segment that flags a part other than Part 15.

Part 2's marker segments in a codestream that flags none of its
capabilities are skipped ([Unknown markers](#unknown-markers)), and
strict mode refuses them.

**Other file formats.**

- A JP2 file's file type box must name JP2 as its brand or in its
  compatibility list (I.5.2), or JPH, which makes it a JPH file (T.814
  D.3).
- Motion JPEG 2000 files, JPX files that are not JP2 compatible, and
  other formats are `Error::Unsupported`.
- The first file type box is checked wherever it lies. A file with none
  is read as JP2 ([Missing boxes](#missing-boxes)).

**Broken JP2 boxes.**

- A box inside a whole header box that does not fit, or a whole file
  with no codestream box, is `Error::Invalid`.
- So is a codestream box that is whole and ends inside the main header.
  The box gives its length and the data holds all of it, so its own
  length cuts the header short, and no longer file brings the header
  more.
- A codestream box of length 0, which runs to the end of the file (I.4),
  or one the data cuts short, leaves such a header `Error::Truncated`.
- Of the colour specification boxes, a reader uses only the first of
  method 1 or 2 and ignores the rest (I.3.3), so only that one must be
  whole. A later one cut short is ignored, and so is any box of another
  method.

**Colour spaces.** A decode asked for sRGB reads the first colour
specification box.

- These are `Error::Unsupported`:
  - an enumerated space other than sRGB, greyscale and sYCC (16 to 18);
  - an ICC profile other than a monochrome or three-component
    matrix-based input or display profile with an XYZ connection space;
  - a curve of more than 65,536 entries;
  - a profile, a JPH file's of any class (method 3) or a restricted one,
    that holds a transform by lookup tables for rendering intent 0 (an
    A2B0, B2A0, D2B0 or B2D0 tag) beside its curves and matrix. ISO
    15076-1 has colour management take the tables, which pnj2k does not
    read.
- These are `Error::Invalid`:
  - a profile whose size, tag table or tags do not fit its bytes, or
    whose tags do not hold what their types need;
  - fewer channels than the colour space has colours.
- An sRGB decode not asked to upsample gives I.5.3.1.1's default image
  size: the reference grid divided by the greatest common divisor of
  every component's subsampling, which is the grid's own wherever a
  component is not subsampled.
- A JPH file's parameterised colour space is luma alone where the
  channel definitions name one colour, or, naming none, where the image
  has one channel, as the codestream and its component mapping make the
  channels. The image header's component count, which may disagree, is
  not read.
- A decode that does not ask for sRGB reads no profile.
- A JPH file may give a colour several channels (T.814 D.6.2). A decode
  asked for sRGB takes the first of them by channel number and leaves the
  others out, so that none is read as another colour or given as
  opacity. One that is not asked for sRGB gives them all.
