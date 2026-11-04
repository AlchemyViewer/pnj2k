# Architecture

How `pnj2k` decodes and encodes, stage by stage, and where each stage lives
in `crates/pnj2k/src`. Clause numbers are ITU-T T.800's (ISO/IEC 15444-1).
For what a decode does with truncated, damaged or hostile input, see
[behaviour.md](behaviour.md); for speed and quality,
[performance.md](performance.md).

## The stages

| Stage | Module | Reads | Writes |
|---|---|---|---|
| Parse | `codestream/` | the bytes | headers, tile-part offsets, each tile's coding parameters |
| Layout | `tile.rs` | a tile's parameters | its code-blocks, precincts and tag trees |
| Tier-2 | `tier2/` | packet headers | each code-block's contributions |
| Tier-1 | `tier1/` | a code-block's contributions | its coefficients |
| Inverse transform | `pipeline.rs`, `transform/` | coefficients | a tile-component's lines |
| Output | `decoder.rs`, `output.rs`, `colour.rs`, `transform/` | lines | pixels or planes |

`Decoder` (`decoder.rs`) drives them one tile at a time and owns the
working memory of every stage, kept between decodes.

## Parse

`Codestream::parse` reads the main header, the JP2 boxes around it if there
are any, and every tile-part header it reaches (Annex A, Annex I), and
records where each tile-part's packet data lies, as offsets. It keeps no
reference to the bytes: each decode is handed the data again, the same
bytes or a longer prefix of them, and checks it against a 64-bit digest of
every byte the parse read. A JP2 file's file type box is checked for JP2
before anything else, and boxes missing or out of place are warned of
(`jp2.rs`).

Headers keep the components their COC, QCC and RGN segments name as sparse
lists, and quantisation is shared rather than copied
(`codestream/params.rs`). Each tile's coding parameters are resolved once,
under A.6.1 to A.6.6's precedence, into a `CompList`: one set that most
components take and the components that differ from it. A tile whose
headers set neither COD nor QCD defers to the main header's parameters,
so a parse grows with the headers' bytes, not with tiles times
components; before resolving, the parse bounds the entries it would hold
by the data's length. Comments are kept as bytes, and `Comment::text`
reads them as ISO/IEC 8859-15 (Latin-9) through `latin9.rs`, which the
encoder writes them through too.

`Codestream::extend` takes a longer prefix: it parses every header again,
which costs little, and reads every tile's packets on from where the last
call stopped (below), keeping them in the codestream. A decode or reach
given exactly that data uses them rather than reading the packets again.

## Layout

`Tile::layout` lays a tile out (Annex B): each tile-component's
resolutions, each resolution's subbands and precincts, each subband's
code-blocks, and each precinct's two tag trees per subband. Everything
lives in flat arrays (`comps`, `resolutions`, `bands`, `precincts`,
`precinct_bands`, `blocks`, `contributions`, and one arena of tag-tree
nodes), each item naming where its children start in the next array. The
layout counts its bytes before it allocates them, against
`Limits::max_layout_bytes` and the code-block and precinct counts against
`max_code_blocks`, and allocates each array to its exact size.

## Tier-2

`tier2::read` walks a tile's packets in their progression across its
tile-parts, reading each packet header's code-block entries (B.10:
inclusion and zero bit-plane tag trees, pass counts, lengths) from the
packet data or from PPM or PPT, and appending each code-block's
contributions to its list. A code-block whose passes reach what its
bit-planes allow is closed and takes no more. A precinct records the
layers whose packets the walk has reached and those read whole, which give
a decode's `Reach`.

The walk (`progression.rs`, B.12) visits packets in the order the
progression and its POC volumes give, without stepping over empty
positions of the reference grid. For the position-driven orders it merges
each component and resolution's precincts by where each starts, through a
heap of one cursor per resolution; for every order it passes over a layer,
resolution or volume whose packets have all been reached in one step. A
tile's walk takes at most `Limits::max_progression_volumes` progression
volumes, 9,361 by default (the most one POC segment holds), and a tile
whose POC segments give more warns (`Warning::TooManyVolumes`) as it is
read.

Reading can be resumable: every change a packet makes (tag-tree nodes,
code-block state, the precinct's counts) is logged as the state before it,
until the packet has been read whole. Where the data ends inside a packet,
reading goes on as a fresh read of the prefix does, every change from that
packet on logged, and the log is kept with the place the packet began at
(`Resume`), so that a longer prefix puts those changes back, with what
they warned of, and reads again from that packet; the walk passes over the
packets already read. Damage ends a tile's reading for every longer prefix
too, unless SOP marker segments let it take up again at a later tile-part;
a longer prefix that finds a tile's packet headers elsewhere, PPT segments
before those read, or other coding parameters for it, reads the tile again
from its start. `Codestream::extend` reads this way, keeping every layer
and resolution (`Packets`).

## Tier-1

`tier1/` decodes a code-block's coding passes (Annex D) into magnitudes,
held at twice their value with the half bit of the last plane decoded, so
that whichever pass decoding stops at, every coefficient lies at the middle
of its interval (E.1, r = 1/2) with no pass to fix it up. The coefficients
are dequantised by one definition, whichever decoder ran.

- **The generic decoder** (`tier1/mod.rs`, with the MQ decoder of Annex C
  and the raw bit reader in `mq.rs`) takes every code-block style (bypass,
  reset, termination on every pass, vertically causal contexts,
  predictable termination, segmentation symbols), any size and any
  depth, decoding a block's 62 most significant bit-planes and dropping
  the passes of any below them. It is the reference the specialised
  decoder is tested against.
- **The specialised decoder** (`tier1/fast.rs`) takes blocks with no style
  flags but predictable termination and selective arithmetic coding
  bypass, of at most 64x64 samples and 29 bit-planes, those without bypass
  in one codeword segment: every block in the Second Life corpus. It keeps one context word per column of a stripe, holding the
  significance of the column's 3x6 neighbourhood, its signs, and each
  row's refinement and visit bits, so zero coding is one table lookup with
  nine of those bits. Padding columns and stripes, and rows outside the
  block marked visited, mean no pass tests a coordinate. A pass finds a
  stripe's columns with work for it from their words, 16 at a time, and
  visits only those, each column's four rows straight code. The MQ decoder
  holds its registers as locals of each pass, reads up to six bytes ahead
  (adding a byte that may carry into a 0xFF only where C.3's BYTEIN would
  reach it), and decides each symbol, and its context's next state,
  without a branch on it or on renormalisation. The passes are compiled
  once for each instruction set level and run at the decoder's (below),
  which gives them the vectors that find columns with work and, at AVX2
  and above, `lzcnt` and BMI2's shifts. Under bypass it takes the block's
  codeword segments, the MQ decoder starting again on each arithmetic one,
  and raw twins of the significance propagation and refinement passes
  read a bit where those decide one.

## Inverse transform

`pipeline.rs` synthesises a tile-component line by line (Annex F, in the
line-based form of Chrysafis and Ortega).

- A **`Strip`** is a subband, one row of code-blocks at a time: when the
  transform first needs a line of it, Tier-1 decodes the row of
  code-blocks that holds it and their coefficients are dequantised into
  it (E.1).
- A **`Level`** synthesises one resolution from the level below and three
  subbands. Horizontally a line is lifted as two halves, its low-pass and
  high-pass samples, each step updating one half from the other read at
  two offsets; symmetric extension (F.3.7) fills a margin on either side of
  each half first, and the halves are interleaved at the end. Vertically
  the level keeps the eight lines its steps still need in a ring, each with
  the steps it has had, or, where the level is shorter, its lines rounded
  up to a power of two; bringing a line to a step brings its neighbours to
  the step before, and extension is a reflected line index.
- A **`Chain`** holds a tile-component's strips and levels, rooted at the
  resolution a decode asks for, and hands out that resolution's lines in
  order, pulling lines down the levels to the strips. Nothing of the
  resolutions above the one asked for is decoded or made.
- A **region** (`DecodeRequest::region`) is a window of that resolution.
  The chain hands out only the window's lines, and each level synthesises
  only the columns the level above needs: the window's at the top, then
  below each level the samples of the positions four either side of its
  columns, as far as the lifting steps reach. Strips decode only the
  code-blocks under their columns. Every kernel works sample by sample,
  so a window's samples are the whole decode's. A window that starts
  below the resolution's first line asks each level below for its lines
  from the last down, so its levels keep 32 lines rather than eight
  (fewer where a level is shorter): a line lifted twice would take
  neighbours already past the step it needs. Tiles a region misses are
  not read.
- **Decoding ahead** (`pipeline/ahead.rs`), where a decode spreads over an
  `Executor`'s threads: each strip has a feed of two slots for rows of its
  code-blocks, and one list holds every code-block the decode needs, by
  where its row starts among its subband's rows needed. Workers claim
  blocks from the list, decode each with a Tier-1 decoder of their own
  into its row's slot, and keep what decoding it gave; a row takes a slot
  once the transform has taken or passed the row the slot held. The
  transform, where its strip would decode a row, takes it from the slot,
  decoding itself the blocks no worker has claimed, and reports each
  block's warnings and errors in order where the strip would have, so the
  output, warnings and errors are a decode's on one thread. A row asked
  for again once passed, or whose slot a later row holds, the strip
  decodes. Workers wait only while the transform runs, so an executor that
  runs the jobs in turn cannot deadlock. Tiles decoded whole run on the
  caller's thread.

The 9/7's K is folded into each subband's dequantisation and applied to
the level below's lines as they enter a level, so every level has unit
gain; a line of one sample takes 1D_SR's halving (F.3.6) the same way.
Components of up to 8 bits run the 5/3 in 16-bit integers where they have
at most 14 bit-planes, and the 9/7 in `f32`, or in 16-bit fixed point with
13 fraction bits where a request asks for it
(`DecodeRequest::fixed_point`), with the odd samples held at half their
value through each direction's steps. Deeper components run in `i32` and
`f32`. A tile with a component whose precision or bit-planes overflow
those, a region-of-interest shift counting toward the bit-planes, is
decoded whole by the whole-plane transform in `transform/mod.rs`, each
component in `i32` or `f32` where those hold it and in `i64` or `f64` where
not; that transform is also the line-based one's reference in tests.
Integer lifting wraps, in both, since hostile code-blocks can give any
coefficients.

## Output

`Decoder` pulls a line of each component a tile needs, runs the inverse
colour transform on the first three components' lines (Annex G), and
writes each line, level shifted (G.1.2), and for integer output rounded
and clamped, either straight into the caller's interleaved 8-bit pixels,
with its stride and row flip, or into the component's plane. Pixel formats
wider than 8 bits, components of other depths or sizes, and JP2 palettes
and channel definitions go through planes first and are interleaved after
(`output.rs`). A request for sRGB, or for upsampling, upsamples those
planes to the image's size by replication; for sRGB the channels the
palette and channel definitions make are then converted, from sYCC or
through a restricted ICC profile, which `colour/icc.rs` reads, to sRGB
in `f64` (`colour.rs`).

## Kernels and instruction sets

The decoder's transform and output kernels are in `transform/kernels.rs`
(scalar, and every kernel's reference) and `transform/vector.rs` (in
vector form through `fearless_simd`: the floating-point 9/7, the 9/7 in
16-bit fixed point, the 5/3 in 16-bit integers, the colour transforms, the
transfers from Tier-1 and the packers into pixels; the 32-bit 5/3 and the
whole-plane transform stay scalar). The levels are SSE2, SSE4.2, AVX2 and
AVX-512 on x86-64, NEON on AArch64 and simd128 on WebAssembly, and
`fearless_simd`'s scalar fallback runs the same functions elsewhere. A
`Decoder` finds the best level the CPU has when it is made and passes it
to every kernel; each kernel gives exactly what its scalar form gives, so
a decode is the same on every machine. The crate forbids `unsafe` code.

## Memory

A `Decoder` keeps the tile layout, Tier-2's scratch, Tier-1's buffers,
every chain's strips, rings and half-lines, and the line buffers for reuse.
Before a changed decode, it counts retained storage beside the new
decode's memory estimate and releases the retained buffers if their
combined budget would exceed the current limits. Consecutive successful
decodes using the same parsed `Codestream`, the data it was parsed from
and the same request reuse those buffers. Writing those decodes into a
caller's buffer allocates nothing where the lines go straight into 8-bit
pixels, no tile is decoded whole and nothing is warned of. The
`allocations` test holds that with a counting allocator, and holds each
decode's peak memory to its `max_decoded_bytes` and `max_layout_bytes`
together. Tile layouts check their retained capacities before growing,
trimming unused storage when needed to fit `max_layout_bytes`. Packet
contributions do the same as they grow, counted with the packet walk as
laying the tile out counts it, so that a layout kept at its least limit
fits again for the same request. A layout that still exceeds its
limit fails without restarting the decode. A decode counts against the
first limit, before allocating anything,
its output and working planes and the list of them; its chains as the
decoder keeps them, one per component and sample type, each strip (a row
of its subband's code-blocks) and each level (its ring and half-lines) at
the most any tile needs of it, at that tile's own size and levels, with
the paths taken from the headers alone, as the tile resolves them, the
colour transform's three components at the widest of their paths; the
Tier-1 decoder's buffers, each at the most any code-block the coding
styles allow needs of it, since the generic and specialised decoders
each keep their own; and what the decoder
keeps for every component of a tile, whichever it decodes. Each buffer a
decoder keeps between blocks or tiles grows to what the largest of them
needs and no more, letting the smaller go before it takes the larger. It
reserves them with `try_reserve`, so that memory the system refuses is
`Error::OutOfMemory`, all but a Tier-1 decoder's buffers for one
code-block, grown as a block needs past the room it was given: at most
4096 samples and the block's own codewords, whose refusal aborts. A
tile's layout counts the list of contributions its packets add as the
list grows. Spread over threads, a decode counts
each strip's slots as more of its strips, the list of code-blocks and the
outcomes it keeps, and a Tier-1 decoder per thread, and as it lays each
tile out each thread's copy of the codewords of the tile's largest
code-block, which on one thread grows only with the input; it sizes
every slot and every thread's Tier-1 decoder for the largest of the
tile's rows and code-blocks as it lays them out, and gives each strip the
same feed at every reduction, so the repeated decodes described above
allocate nothing on a pool whichever thread decodes which block.
Parsing a codestream makes a few
allocations for its headers' tables.

## Encoding

`encoder/` writes any of Part 1's parameters (`params.rs`), Second Life's
upload profile among them as a preset: one tile the image's size, 8-bit
components, LRCP, 64x64 code-blocks with no style flags, default
precincts, five decomposition levels at every size, and quality layers
whose cumulative sizes are 600 and 2000 bytes, then four times larger up
to an eighth of the raw image (and one more with no limit when lossless).

| Stage | Module | Does |
|---|---|---|
| Plan | `plan.rs` | the codestream in the decoder's own types (SIZ, each component's coding style and quantisation, the progression and its changes), checked against Part 1's limits and a declared profile's |
| Prepare | `prepare.rs`, `source.rs`, `samples.rs` | packs interleaved rows top to bottom, drops an alpha that is opaque everywhere, fills under transparent pixels where asked, resizes; takes planar components of any depth |
| Colour and wavelet | `mod.rs`, `forward.rs`, `kernels.rs`, `vector.rs` | level shifts, the forward colour transform and the forward wavelet (F.4) over each tile-component from wherever it starts on the grid, in `f32` for the 9/7 of up to 16 bits and `f64` past them, and integers for the 5/3 |
| Regions of interest | `roi.rs` | which coefficients a region's samples need, traced back through each level, and the shift that puts them above the rest (Annex H) |
| Tier-1 | `block.rs`, `mq.rs` | quantises each code-block and codes its passes in every style, with each pass's length and distortion, on 32- or 64-bit magnitudes |
| Weights | `weights.rs` | what a unit of error in each subband and component costs in the image |
| Allocation and Tier-2 | `alloc.rs`, `packets.rs` | decides what each layer holds, over every tile or tile by tile, and writes the packets in the decoder's progression walk |
| Markers | `write.rs` | the main and tile-part headers, every optional marker segment, tile-parts split where the plan says |
| JP2 | `jp2.rs` | the signature, file type and header boxes around the codestream, from the JP2 reader's types |

- **Preparing** resizes colour in linear light, through tables of the sRGB
  curve that give exactly what its formula gives, renormalises normal
  maps' vectors, and averages data as it is. The fill under fully
  transparent pixels pushes colour down a pyramid, interpolated bilinearly
  between the coarser pixels for a lossy encode and taken from the parent
  for a lossless one.
- **The wavelet** transforms each component's plane in place, each level
  the columns and then the rows of the last low-pass band, lifting each
  line as two halves as the decoder does. The 9/7 runs in `f32`: the
  coarsest bands' steps are a few hundredths of a code value, finer than
  16-bit fixed point holds them, and what a texture shows at a distance is
  made of them. Its factors K and 1/K are folded into each band's
  quantisation. A lossless normal map takes the reversible colour
  transform or none, whichever an estimate of both transforms' bits says
  is smaller; where the estimates lie within 5%, and for images of 64x64
  samples or fewer, both are coded and the smaller kept. Where the
  transform leaves coefficients past the bit-planes a codestream
  describes, the image is coded without it.
- **Quantisation** divides by one step per band, the base step over the
  square root of the band's energy gain, fine enough that every layer's
  rate is decided by truncation; it keeps six fraction bits for the
  distortion model, and ORs the magnitudes to count the block's
  bit-planes.
- **Tier-1** is the decoder's specialised block decoder run forwards: the
  same context words and tables. The MQ encoder keeps its registers at the
  end of every pass; once the codeword is flushed, each pass gets the least
  number of bytes that, with the 1 bits a decoder reads past them, decode
  it correctly. Under selective arithmetic coding bypass, which
  `unstable-measure` turns on for measuring and the upload profile leaves
  off, the passes are codeword segments instead (D.6): the first ten one
  MQ codeword, then each plane's significance propagation and refinement
  passes raw bits and its cleanup an MQ codeword of its own, each segment
  terminated and cut to the bytes its last pass needs, so that a packet
  gives a length for each segment a contribution reaches into. Each pass
  also gives the squared error it removes, exactly for the midpoint
  reconstruction decoders use: linear in each coefficient's fraction below
  the coded plane, so a pass sums fractions and counts decisions. A block's hull keeps the points whose slopes fall
  strictly, as 16-bit logs; a lossless block's last pass is always a point,
  extended over the passes after it that add no bytes.
- **Passes no layer can take** are not coded. The coarse resolutions of
  every component are coded first; a histogram of hull bytes by slope then
  bounds the last layer's threshold from below, and a block stops after a
  bit-plane whose slope falls an octave below the bound. A plane that
  removes no error stops nothing, since refinement can add error that the
  planes below take away again, and the quality cap stops nothing either: a
  plane's slope over its passes is no guide to the slopes of the passes at
  the cap.
- **Allocation** searches each layer's threshold on the hulls' slopes,
  thresholds never rising from layer to layer, so that the codestream up
  to the end of the layer's packets lands on its size with every header
  counted: the main and tile-part headers, the packet length segments as
  the writer splits them, and every packet header, the tag trees and
  length codes run as they will be written, empty packets included. A fill
  then adds blocks' next points, steepest first, where the layer still
  fits. The quality cap ends each block's hull where its passes take the
  image's own error, as estimated from their slopes, to the cap, whatever
  the weighting.
- **Weights** take a unit squared error in a band's quantised coefficient
  to the image: the step squared, the band's synthesis energy gain, the
  inverse colour transform's column energy and the visual weight
  (`Weighting`): for lossy colour, by default T.800's recommended
  frequency weighting tables (J.11.4, Tables J.24 and J.25) at their
  nearest viewing distance, any distance on request, applied to the
  distortion rather than the steps (J.11.2); or a measured chroma-only
  profile, or none. They are taken to an 8-bit range's code values
  whatever a component's precision, so components of several depths
  share one allocation.
- **The layout** is the decoder's: tiles laid out with its `Tile`, packets
  ordered by its progression walk, so that the two agree on every
  precinct, code-block and packet by construction. Out-of-band bytes
  (PLM, PLT, PPM, PPT and the packet headers they hold) are guessed,
  allocated, measured and allocated again until the layers fit.

## Tests

- Unit tests sit beside their modules, property tests among them:
  Tier-1's specialised decoder against the generic one and its MQ decoder
  against the reference; the progression walk against B.12's loops; the
  line-based transform against the whole-plane one over random
  geometries, and the 16-bit fixed point against images of noise and
  full-contrast patterns; every vector kernel against its scalar form at
  every level the host runs; tag trees and resumable Tier-2 reading;
  every component's coding parameters against A.6's precedence.
- `crates/pnj2k/tests/` holds `conformance.rs`, which decodes the ISO/IEC
  15444-4 streams within ITU-T T.803's limits; `jp2_reader.rs`, which
  converts T.803 Annex G's JP2 files to sRGB within its Table G.1;
  `allocations.rs`, which
  counts a warm decoder's allocations and holds each decode's peak memory
  to its limit; `parse_memory.rs` and `layout_memory.rs`, which hold the
  memory a parse and a tile's layout take to what the data and the limits
  allow; and `threads.rs`, which checks at compile time which types are
  `Send` and `Sync`.
- `pnj2k-oracle/tests/` compares decodes of a corpus of real textures with
  OpenJPEG's and the resilience reference's, at every discard and at every
  prefix, decodes damaged copies, and checks that an extended codestream
  decodes each prefix as one parsed afresh does.
- The encoder's tests hold each pass's length to the least that decodes it,
  each pass's distortion to what the decoder's reconstruction removes, the
  forward wavelet to the decoder's reference analysis, every vector kernel
  to its scalar form, a comment's text through Latin-9 and back, and every
  encode of random images to a strict decode at every discard with its
  layers where they belong.
