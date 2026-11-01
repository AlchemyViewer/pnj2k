# Architecture

How `pnj2k` decodes, stage by stage, and where each stage lives in
`crates/pnj2k/src`. Clause numbers are ITU-T T.800's (ISO/IEC 15444-1).
For what a decode does with truncated or damaged input, see
[behaviour.md](behaviour.md); for speed, [performance.md](performance.md).

## The stages

| Stage | Module | Reads | Writes |
|---|---|---|---|
| Parse | `codestream/` | the bytes | headers, tile-part offsets, each tile's coding parameters |
| Layout | `tile.rs` | a tile's parameters | its code-blocks, precincts and tag trees |
| Tier-2 | `tier2/` | packet headers | each code-block's contributions |
| Tier-1 | `tier1/` | a code-block's contributions | its coefficients |
| Inverse transform | `pipeline.rs`, `transform/` | coefficients | a tile-component's lines |
| Output | `decoder.rs`, `transform/` | lines | pixels or planes |

`Decoder` (`decoder.rs`) drives them a tile at a time and owns the working
memory of every stage, kept between decodes.

## Parse

`Codestream::parse` reads the main header, the JP2 boxes around it if
there are any, and every tile-part header it reaches (Annex A, Annex I),
and records where each tile-part's packet data lies, as offsets. It keeps
no reference to the bytes: each decode is handed the data again, the same
bytes or a longer prefix of them. Each tile's coding parameters are
resolved once, with A.6.1's precedence (`TileParams`): a tile whose
tile-part headers change nothing shares the main header's.

`Codestream::extend` takes a longer prefix: it parses the headers again,
which costs little, and reads every tile's packets on from where the last
call stopped (below), keeping them in the codestream. A decode given
exactly that data uses them rather than reading the packets itself.

## Layout

`Tile::layout` lays a tile out (Annex B): each tile-component's
resolutions, each resolution's subbands and precincts, each subband's
code-blocks, each precinct's two tag trees a subband. Everything lives in
flat arrays (`comps`, `resolutions`, `bands`, `precincts`,
`precinct_bands`, `blocks`, `contributions`, and one arena of tag-tree
nodes), each item naming where its children start in the next array, so
that laying out the next tile reuses the arrays. Limits on code-blocks
and precincts are checked before any is made.

## Tier-2

`tier2::read` walks a tile's packets in their progression (B.12,
`progression.rs`, with POC volumes) across its tile-parts, reading each
packet header's code-block entries (B.10: inclusion and zero bit-plane tag
trees, pass counts, lengths) from the packet data or from PPM or PPT, and
appending each code-block's contributions to its list. A precinct records
the layers whose packets the walk has reached and those read whole, which
give a decode's `Reach`.

Reading can be resumable: every change a packet makes (tag-tree nodes,
code-block state, the precinct's counts) is logged as the state before it,
until the packet has been read whole. Where the data ends inside a packet,
reading goes on as a fresh read of the prefix does, every change from that
packet on logged, and the log is kept with the position the packet began
at (`Resume`), so that a longer prefix puts those changes back, with what
they warned of, and reads again from that packet; the walk passes over the
packets already read. A tile-part that damage ended
stays ended, so a longer prefix carries on at the tile-part after it, and
PPT headers carry on from the last one read; a longer prefix that finds a
tile's packet headers elsewhere, PPT segments before those read, or other
coding parameters for it, reads the tile again from its start.
`Codestream::extend` reads this way, keeping every layer and resolution
(`Packets`).

## Tier-1

`tier1/` decodes a code-block's coding passes (Annex D) into magnitudes,
held at twice their value with the half bit of the last plane decoded, so
that whichever pass decoding stops at, every coefficient lies at the
middle of its interval (E.1, r = 1/2) with no pass to fix it up.

- **The generic decoder** (`tier1/mod.rs`, with the MQ decoder and the raw
  bit reader in `mq.rs`) takes every code-block style (bypass, reset,
  termination on every pass, vertically causal contexts, segmentation
  symbols), any size and up to 62 bit-planes. It is the reference the
  specialised decoder is tested against.
- **The specialised decoder** (`tier1/fast.rs`) takes blocks with no style
  flags, of at most 64x64 samples and 29 bit-planes: every block in the
  Second Life corpus. It keeps one context word per column of a stripe,
  holding the significance of the column's 3x6 neighbourhood, its signs,
  and each row's refinement and visit bits, so zero coding is one table
  lookup with nine of those bits. Padding columns and stripes, and rows
  outside the block marked visited, mean no pass tests a coordinate. A pass
  finds a stripe's columns with work for it from their words, 16 at a
  time, and visits only those, each column's four rows straight code. The
  MQ decoder holds its registers as locals of each pass, reads up to six
  bytes ahead, and decides each symbol, and its context's next state,
  without a branch on it or on renormalisation. The passes are compiled
  once for each instruction set level and run at the decoder's (below),
  which gives them the vectors that find columns with work, `lzcnt` and
  BMI2's shifts.

## Inverse transform

`pipeline.rs` synthesises a tile-component line by line (Annex F, in the
line-based form of Chrysafis and Ortega).

- A **`Strip`** is a subband, one row of code-blocks at a time: when the
  transform first needs a line of it, Tier-1 decodes the next row of
  code-blocks and their coefficients are dequantised into it (E.1).
- A **`Level`** synthesises one resolution from the level below and three
  subbands. Horizontally a line is lifted as two halves, its low-pass and
  high-pass samples, each step updating one half from the other read at
  two offsets; symmetric extension (F.3.7) fills a margin on either side
  of each half first, and the halves are interleaved at the end.
  Vertically the level keeps the eight lines its steps still need in a
  ring, each with the steps it has had; bringing a line to a step brings
  its neighbours to the step before, and extension is a reflected line
  index.
- A **`Chain`** holds a tile-component's strips and levels, rooted at the
  resolution a decode asks for, and hands out that resolution's lines in
  order, pulling lines down the levels to the strips. Nothing of the
  resolutions above the one asked for is decoded or made.

The 9/7's K is folded into each subband's dequantisation and applied to
the level below's lines as they enter a level, so every level has unit
gain; a line of one sample takes F.3.7's halving the same way. Components
of up to 8 bits run the 5/3 in 16-bit integers; the 9/7 runs in `f32`, or
in 16-bit fixed point with 13 fraction bits where a request asks for it
(`DecodeRequest::fixed_point`), with the odd samples held at half their
value through each direction's steps. Deeper components run in `i32` and
`f32`. A tile with a component too deep even for those (more than 26 bits
reversible or 30 bit-planes, more than 16 bits irreversible) is decoded
whole by the whole-plane transform in `transform/mod.rs`, in `i64` or
`f64`; that transform is also the line-based one's reference in tests.

## Output

`Decoder` pulls a line of each component a tile needs, runs the inverse
colour transform on the first three components' lines (Annex G), and
writes each line, level shifted, rounded and clamped (G.1.2), either
straight into the caller's interleaved 8-bit pixels, with its stride and
row flip, or into the component's plane. Pixel formats wider than 8 bits,
components of other depths or sizes, and JP2 palettes and channel
definitions go through planes first and are interleaved after
(`output.rs`).

## Kernels and instruction sets

The transform's and the output's kernels are in `transform/kernels.rs`
(scalar, and every kernel's reference) and `transform/vector.rs` (those
of the 16-bit paths, the 5/3 and the fixed-point 9/7, and of the `f32`
9/7 in vector form, through `fearless_simd`, at SSE4.2, AVX2, AVX-512 or
NEON; the 32-bit 5/3 and the deep path stay scalar). A `Decoder` finds the
best level the CPU has when
it is made and passes it to every kernel; each kernel gives exactly what
its scalar form gives, so a decode is the same on every machine. The crate
has no `unsafe` code.

## Memory

A `Decoder` keeps the tile layout, Tier-2's scratch, Tier-1's buffers,
every chain's strips, rings and half-lines, and the line buffers, and
grows them, never shrinking them. Once it has decoded an image, decoding
it or any no larger into a caller's buffer allocates nothing; the
`allocations` test holds that with a counting allocator. Parsing a
codestream allocates its headers' tables, a few allocations a parse.

## Tests

- Unit tests sit beside their modules, property tests among them:
  Tier-1's specialised decoder against the generic one and its MQ decoder
  against the reference; the line-based transform against the whole-plane
  one over random geometries, and the 16-bit fixed point against images
  of noise and full-contrast patterns; every vector kernel against its
  scalar form at every level the host runs; tag trees and resumable
  Tier-2 reading.
- `tests/conformance.rs` decodes the ISO/IEC 15444-4 streams within ITU-T
  T.803's limits, and `tests/allocations.rs` counts a warm decoder's
  allocations.
- `pnj2k-oracle/tests/` compares decodes of a corpus of real textures with
  OpenJPEG's and a command-line reference's, at every discard and at every
  prefix, decodes damaged copies, and checks that an extended codestream
  decodes each prefix as one parsed afresh does.
