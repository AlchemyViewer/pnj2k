# Architecture

This document is for contributors. It explains how `pnj2k` decodes,
encodes and transcodes to HTJ2K, stage by stage, and where each stage
lives in `crates/pnj2k/src`. Each stage's section opens with what the
stage does; the details after that are the design notes behind the code,
including measurements that explain why it is built as it is.

- For what a decode does with truncated, damaged or hostile input, see
  [behaviour.md](behaviour.md).
- For speed and quality, see [performance.md](performance.md).

Clause numbers are ITU-T T.800's (ISO/IEC 15444-1), and T.814's
(ISO/IEC 15444-15, HTJ2K) where they say so.

## Contents

- [Terms](#terms)
- [The stages](#the-stages)
- [Parse](#parse)
- [Layout](#layout)
- [Tier-2](#tier-2)
- [Tier-1](#tier-1)
- [Inverse transform](#inverse-transform)
- [Output](#output)
- [Kernels and instruction sets](#kernels-and-instruction-sets)
- [Memory](#memory)
- [Encoding](#encoding)
- [Transcoding](#transcoding)
- [Tests](#tests)

## Terms

The README's [JPEG 2000 in five minutes](../README.md#jpeg-2000-in-five-minutes)
and the crate guide's [glossary](../crates/pnj2k/README.md#new-to-jpeg-2000)
explain codestreams, resolution levels, quality layers, tiles, HTJ2K,
components, the main header, marker segments, code-blocks, coding passes,
precincts and packets. This document also uses:

- **Reference grid.** The coordinate system every component and tile is
  placed on (B.2). A subsampled component has a sample every few grid
  points.
- **Subband.** Each wavelet level splits an image into four subbands: a
  low-pass one, which the next level splits again, and three of detail.
- **Synthesis and lifting.** The inverse wavelet, *synthesis*, rebuilds
  a resolution from the one below and its three detail subbands. It runs
  as a few *lifting steps*, each updating every other sample from its
  neighbours, first along each line (horizontal) and then down the
  columns (vertical).
- **Progression order.** The order of a tile's packets: LRCP, RLCP,
  RPCL, PCRL or CPRL, for layer, resolution, component and position. A
  POC marker segment changes it partway, in *progression volumes*.
- **Tag tree.** The code a packet header uses to say which code-blocks
  are included and how many zero bit-planes each has (B.10.2).
- **Tier-2 and Tier-1.** Tier-2 reads packet headers, to learn which
  bytes belong to which code-block. Tier-1 is the block coder: it
  decodes a code-block's coding passes into wavelet coefficients.
- **MQ coder.** Part 1's arithmetic coder (Annex C). Each context holds a
  probability state, whose estimate is called Qe.
- **HT set.** An HTJ2K code-block's cleanup pass, with the significance
  propagation (SigProp) and magnitude refinement (MagRef) passes that
  may follow it (T.814).
- **Mb.** A subband's number of magnitude bit-planes (E.1).

## The stages

A decode runs six stages for each tile:

| Stage | Module | Reads | Writes |
|---|---|---|---|
| Parse | `codestream/` | the bytes | headers, tile-part offsets, each tile's coding parameters |
| Layout | `tile.rs` | a tile's parameters | its code-blocks, precincts and tag trees |
| Tier-2 | `tier2/` | packet headers | each code-block's contributions |
| Tier-1 | `tier1/` | a code-block's contributions | its coefficients |
| Inverse transform | `pipeline.rs`, `transform/` | coefficients | a tile-component's lines |
| Output | `decoder.rs`, `output.rs`, `colour.rs`, `transform/` | lines | pixels or planes |

`Decoder` (`decoder.rs`) drives them one tile at a time. It owns the
working memory of every stage, and keeps it between decodes.

## Parse

**In short:** `Codestream::parse` reads the headers and notes where each
tile-part's packet data lies, without keeping the input.

- `Codestream::parse` reads the main header, the JP2 boxes around it and
  every tile-part header it reaches. See Annexes A and I.
- It records packet-data offsets without borrowing the input. Each
  decode receives the bytes again, either unchanged or extended with a
  longer prefix, and checks the parsed prefix's 64-bit digest.
- `codestream/jp2.rs` checks JP2 compatibility, and warns about missing
  or misplaced boxes.
- `codestream/segments.rs` reads each marker segment's body, and
  `codestream/writer.rs` writes them, for the encoder and the transcoder
  alike.
- COM text stays stored as bytes. `Comment::text` and the encoder use
  `latin9.rs` for ISO/IEC 8859-15 conversion.

### Coding parameters

`codestream/params.rs` keeps each tile's coding parameters:

- It stores COC, QCC and RGN entries only for the components they name,
  and shares quantisation data.
- It resolves each tile once, with A.6.1 to A.6.6's precedence.
- A `CompList` holds default parameters and sparse component overrides.
  If a tile sets neither COD nor QCD, unnamed components use the main
  header's parameters.

So storage follows the headers' length, rather than the tile count
multiplied by the component count. The parser checks an input-based
bound on parameter entries before resolving them.

### Extending a parse

`Codestream::extend` reparses the headers, and resumes each tile at its
first incomplete packet.

- If coding parameters, tile-parts or packed-header placement change, it
  rereads that tile from the start.
- It caches the packets in the codestream, and with them the working
  memory of their reading for the next extension. A clone does not take
  that memory.
- Decodes and reach queries using exactly that data reuse the cache.

### Parsing again

`Codestream::parse_again` parses other data in place of a parse, reusing
the storage of its tiles.

- It keeps a raw codestream's main header and the four bytes after it,
  up to 4 KiB, where the parse warned of nothing before the header's end
  and the header holds no PPM marker segment.
- Such a header was read from its own bytes, so data that begins with
  them has the same header. A later parse compares them and walks only
  the tile-parts, keeping the parsed main header and its tile
  parameters.
- `Codestream::extend` carries the kept header over, once it has compared
  those bytes with the longer data's.

### A file as it arrives

`Stream` (`stream.rs`) chooses among these calls for a file that comes a
piece at a time: a parse, the main header alone while the data is too
short for one, then `extend`. It holds the codestream and not the bytes.
`Stream::reset` keeps the last file's codestream, for `parse_again` to
parse the next file in place of. The JavaScript bindings' `Codestream`
is a `Stream` and the bytes.

### Listing markers

`Codestream::markers`, which comes with the `markers` feature, lists the
markers a codestream holds outside its packet data. It parses the
codestream again, noting each.

- The parser is generic over what it notes of the markers it meets
  (`MarkerLog`).
- Every other parse notes `()`, which compiles to no code. This one
  alone keeps a list. So without the feature, no parse or decode
  compiles any of it.

## Layout

**In short:** `Tile::layout` lays a tile out (Annex B): each
tile-component's resolutions, each resolution's subbands and precincts,
each subband's code-blocks, and each precinct's two tag trees per
subband.

- Everything lives in flat arrays: `comps`, `resolutions`, `bands`,
  `precincts`, `precinct_bands`, `blocks`, `contributions`, and one
  arena of tag-tree nodes. Each item names where its children start in
  the next array.
- Before it allocates, the layout counts its bytes against
  `Limits::max_layout_bytes`, and the code-block and precinct counts
  against `max_code_blocks`. It allocates each array to its exact size.

A decoder avoids laying the same thing out twice, in three ways.

### One template for each kind of component

A decoder's layout made anew lays out the first tile-component of each
kind in full, and copies it for the others of that kind (`Template`).

- Tile-components of the same sample separations, precision and coding
  parameters lie on the same grid and come to the same subbands' steps.
  So each of their resolutions, subbands, code-blocks, precincts,
  precinct-bands and tag trees is the template's, except for where it
  names its children.
- A texture's three or four components are of one kind.
- A copy passes every count's limit where its totals do, as the counts
  only grow. Where they do not, it is laid out in full, which fails where
  it should.

### Reusing a tile's layout

A decoder's layout keeps its code-blocks, precincts and tag trees, with
copies of the tile-components, resolutions and subbands they were made
for (`Made`).

- A later tile of the same geometry, under the same limits, takes them
  again with their packet state reset, rather than making them anew. So
  a viewer re-decoding a texture from a longer prefix lays it out once.
- Of the code-blocks, only those a packet included are reset. Tier-2
  changes a code-block only as a packet includes it, and a prefix of a
  large texture includes few of its thousands.
- The copies count against `max_layout_bytes`. The kept arrays go first
  where they leave no room for a different layout.

### Layouts of other geometries

Beside its tile's layout, a decoder keeps up to four layouts of other
geometries, each of at most 64 KiB (`Decoder::lay_kept`). A viewer
streaming textures of a few kinds, such as small textures of three and
four components in a few sizes, lossy and lossless, then makes each
kind's code-blocks, precincts and tag trees once. They count as storage
the decoder keeps.

- A layout of the same geometry keeps its generation
  (`Tile::generation`) and its tile-components, resolutions and
  subbands. It lays out only their quantisation anew (`Tile::restep`). A
  tile-component of the same precision, parameters and levels as the one
  before it takes that one's steps.
- A component's chain set up for it is taken again, its strips taking
  the new subbands' steps (`Chain::restep`). So is one set up for another
  layout whose subbands and levels lie alike (`Chain::lies_as`), or for
  the other of the 5/3 and the 9/7 in 16 bits, whose factors it takes.
- The working-memory estimate is kept for the last eight shapes of
  codestream, compared value by value, among them those of a tile whose
  tile-part headers give its parameters. It is also kept for the last
  main header, compared to the byte.

## Tier-2

**In short:** `tier2::read` walks a tile's packets in progression order,
across tile-parts, and reads each packet header to learn which bytes
belong to which code-block.

- Packet headers come from inline data, PPM or PPT.
- Each header supplies inclusion, zero bit-planes, pass counts and
  lengths, as B.10 defines.
- The reader appends contributions to each code-block's list. A block
  closes once it has every pass its bit-planes allow.
- Precincts record both the layers visited and the layers read
  completely. Complete layers determine `Reach`.

### Decodes that discard levels

A decode that discards levels keeps the contributions of the resolutions
it decodes alone. But a packet's length is known only from its header,
so every packet before the last it needs is read.

- That last packet is known before the walk. It is counted, of each
  component's resolutions up to its levels less those discarded, as
  every precinct's packet in every layer, the components the decode
  leaves out among them.
- Once the walk has given that many, the read stops. In LRCP this
  passes over the last layer's higher resolutions.
- Its reach then counts for its own number of discards and more, and is
  not complete where a packet went unread.
- A resumable read reads every packet. For each number of discards, it
  notes where such a read would stop: how many warnings came before the
  first packet past the last it needs, once the walk gives one.
- A decode from an extended codestream's packets takes those warnings
  alone. It counts the tile not complete where there was such a packet,
  as its own read would have.

### Progression

`progression.rs` implements B.12 without scanning empty reference-grid
positions.

- Position-driven orders merge precincts through a heap, with one cursor
  per component and resolution.
- Other skips pass over completed layers, resolutions and progression
  volumes in one step.
- A tile reads at most `Limits::max_progression_volumes`, default
  2,387,055. That is the most a conforming codestream gives a tile: a
  full POC segment of 9,361 in each of its 255 tile-part headers.
  Additional volumes produce `Warning::TooManyVolumes`.

### HT code-blocks in packets

An HT code-block's passes (T.814 Annex B) come in HT sets of three: a
cleanup pass, with a codeword segment of its own, then a significance
propagation and a refinement pass that share the next.

- The passes before its first cleanup pass are placeholders, three for
  each bit-plane skipped. They hold no bytes, and a packet header does
  not say how many there are.
- The packet that brings the first cleanup pass brings no second
  segment (B.3). So the reader takes the last pass of a contribution
  that can be one, with the placeholders before it, as a segment. A
  length of zero there says the passes are all placeholders, whose one
  length is zero in its remaining bits too.

Where a tile-component's code-blocks are of either kind (T.814 Table
A.4), the same segment tells a code-block's kind:

- An HT code-block's first segment of bytes holds more than one byte, in
  a length of more than three bits that begins with a 0.
- What is not one is a segment of Part 1's passes: the packet's, in one
  length.
- The code-block keeps its kind (`tile::Kind`) for the segments after,
  and for Tier-1, which decodes it under the flags of its own kind.
  Passes of no bytes before its kind is told count as Part 1's.

### Resumable reads

Resumable reads log the previous tag-tree, block and precinct states
until a packet is complete.

- If a packet is incomplete, its changes and all later changes stay
  logged.
- `Resume` stores the log, the packet's starting position and the
  warning state needed for rollback.
- The current prefix still produces the same result as a fresh read.
- A longer prefix rolls back to the first incomplete packet and retries
  it, skipping completed packets.
- `Codestream::extend` uses resumable reads, while retaining every layer
  and resolution in `Packets`.

### Damage

- Damage normally stops that tile for all longer prefixes. SOP markers
  can permit recovery at a later tile-part.
- A packet that the data of its tile's last tile-part, whole, ends
  inside is no damage. B.11 lets the tile's last packet be cut short, and
  the tile's reading ends there; or, while the codestream is cut short, a
  longer prefix retries it.
- Changed header placement, newly inserted PPT segments or changed
  coding parameters instead require a fresh read from the tile's start.

## Tier-1

**In short:** `tier1/` decodes coding passes into coefficient magnitudes,
as Annex D describes. A generic decoder takes every code-block, and a
specialised one takes the common case faster. HT code-blocks have a pair
of decoders of their own, on the same pattern.

| Decoder | File | Takes |
|---|---|---|
| Generic | `tier1/mod.rs`, with its MQ decoder and raw reader in `mq.rs` | every code-block size, depth and style; at most the 62 most significant bit-planes |
| Specialised | `tier1/fast.rs` | blocks up to 64x64 samples and 29 bit-planes, without most style flags |
| HT | `tier1/ht.rs` | HT code-blocks (T.814 clause 7) |
| Specialised HT | `tier1/ht/fast.rs` | HT code-blocks up to 64x64 samples and 29 bit-planes |

**Reconstruction.** Magnitudes are stored doubled, with the half bit from
the last decoded plane. Each reconstructed coefficient is at its
interval's midpoint, using E.1 with r = 1/2, without a later correction
pass. Both decoders use the same dequantisation definition.

### The generic decoder

`tier1/mod.rs` supports every code-block size, depth and style:
including bypass, reset, per-pass termination, vertically causal
contexts, predictable termination and segmentation symbols. Its MQ
decoder and raw reader are in `mq.rs`. It decodes at most the 62 most
significant bit-planes, and is the specialised decoder's test reference.

### The specialised decoder

`tier1/fast.rs` supports blocks up to 64x64 samples and 29 bit-planes.

- Its only supported flags are predictable termination and selective
  arithmetic coding bypass, but in a strict decode bypass alone. It does
  not check the ends predictable termination promises (D.4.2, D.6), so a
  strict decode, which does, sends a block under that flag to the generic
  decoder (`goes_fast`).
- Without bypass, the block must have one codeword segment.
- This covers every block in the Second Life corpus.

The rest of this section describes how it is made fast.

#### Maps of samples

Three maps say which samples a pass codes, a bit for each sample: the
significant ones, those the plane's significance propagation coded, and
those refined before.

- A map word holds 16 columns of a stripe, in the order a pass visits
  their samples, from the top bit down. So a pass takes a word's set bits
  one after another, each found by a count of leading zeros, with no test
  of the samples between.
- The order runs from the top because a count of trailing zeros waits,
  on some CPUs, for the register it writes
  ([performance.md](performance.md#build-settings-and-the-allocator)).
- **Significance propagation** finds its samples by spreading the
  significant samples' bits to the eight places around each. A sample
  made significant adds the ones it reaches.
- **Refinement** takes the samples significant before the plane.
- **Cleanup** takes the rest a column at a time, with fixed shifts for
  each of the four rows, since a column it visits has most of its rows to
  code.

**Narrow blocks (`Narrow`).** A block of at most eight columns and more
than one stripe, as the subbands of a strip texture a few samples wide
have, and of a width the column passes below do not take, lays its
stripes one after another in a word instead. An 8 by 64 block's samples
fill eight words, where a stripe a word would take 16, and a pass pays
for each word it looks at. Such a block's passes are compiled apart from
any other's and run in place. Its refinements are taken a word at a
time, from a list only where a pass has many.

#### Context words

Each stripe column has a context word containing its 3x6 significance
neighbourhood and signs.

- Zero coding uses a lookup indexed by nine significance bits.
- Padding columns and stripes remove coordinate checks.

#### Keeping values in registers

- **Cleanup's column words.** Cleanup holds the column's word and the
  words either side in registers while it codes the column, and writes
  them back as it leaves. A sample made significant marks the words
  either side, and the compiler stores some of those marks a byte at a
  time. The next row's sign context, reading such a word back whole,
  could not take it from the store and would wait for the store to
  finish.
- **Zero coding contexts** read only the significance of the samples
  around. They come from a copy of the column's word without the signs
  decoded in it, so that a row's context does not wait on the sign
  decision before it.
- **Significance propagation** also takes a column at a time, with fixed
  shifts, where significance spreads through the block, as in a dense
  block's first planes: while three in four of the samples it has coded
  have become significant, each decision is all but certain and so are
  the rows it leaves to code. Elsewhere it takes a sample at a time, its
  row a variable, since a branch on each row would mispredict with the
  decision before it.
- **Each group's decisions** take the context words, the magnitudes and
  the zero coding table out of the block as the group begins (`Here`).
  Read through the block, a slice's pointer and length would be read
  again after every word or magnitude a decision stores, since the
  compiler cannot tell that the store leaves the block's fields as they
  were.
- **The zero coding table** holds its contexts as a type of nine values
  (`Zero`), so that a decision reads its context's state with no check
  that the context lies among the 19.
- **Rows.** A group takes its context words as three rows (`Rows`): its
  stripe's, from the column before its first to the one after its last,
  and the same columns' in the stripes above and below. A sample's
  column comes from a count of leading zeros of a map word that is not
  zero, which the compiler knows is under 16, so it indexes each row with
  no check. The words' bounds are checked once a group, as the rows are
  taken, and not at each read and mark of each sample.

#### The MQ decoder

- MQ registers remain local to each pass.
- The decoder reads up to six bytes ahead. Bytes that can carry into
  0xFF wait until C.3's BYTEIN would consume them.
- Symbol decisions, context updates and renormalisation use branch-free
  arithmetic, each choice marked for the compiler as one no branch
  predicts.
- A context holds its state's Qe beside the state, so that a decision
  starts from the context alone, and the lookup of the states that may
  follow runs beside it.
- A refinement pass, whose three contexts mostly repeat from one sample
  to the next, reads its next sample's context before it stores the one
  it has just used. It hands that one on in a register where the two are
  the same, so the next decision does not wait to read what has only just
  been stored.
- Passes compile for each instruction set, each kind a function of its
  own, using vectors to find a stripe's empty columns and, on AVX2,
  `lzcnt` and BMI2 shifts. They run at AVX2 where the CPU has more, since
  they use nothing more of AVX-512 than wider vectors, except for the
  list below.

#### Listing a refinement pass's samples

Which samples a refinement pass takes, and the context of each, do not
depend on its decisions. So the pass lists them before it makes any.

1. For a group of 64 samples, vectors hold the place among the
   magnitudes and the context of every one, made from the maps. A
   sample's context is whether it was refined before and, if not,
   whether any of the eight around it is significant. The map of
   significant samples gives that for a stripe's four groups at once.
2. The entries of the samples the pass takes are then kept and closed
   up, by AVX-512's compress, 32 at a time, or by a shuffle whose places
   come from a table, 8 at a time, at SSE4.2, AVX2 and NEON. No branch
   looks at a sample. At those three, the two maps a context is made of
   reach 16 lanes together: a shuffle gives each lane its sample's byte
   of either map, and one multiplication moves the sample's bit of each
   to the entry's top two bits, which are its context.
3. A group's entries go into room the list is checked for once for the
   group, as many entries as the group has samples, so no store of them
   is checked on its own.
4. The decisions run over the list in one loop that holds a decision,
   its context and its sample. A pass taken a group at a time finds each
   sample as it goes, and mispredicts where each group's samples run
   out.

Details:

- Where all but one in sixteen entries take one context, as a dense
  block's do once refined, the loop takes a run of one context at a time,
  handing the context on in a register with no context read or stored
  between decisions. Where contexts change often, the end of each run
  would mispredict, and the one loop is kept.
- A vector's lanes run from a map word's lowest bit, which is its
  group's last sample. So the list is written from the pass's last
  sample to its first, and read backwards.
- Where the instruction set has neither a compress nor such a shuffle,
  the pass takes a group at a time.

#### Cleanup runs

A cleanup pass takes a run of columns with nothing significant in or
around them together. Each codes one run-length decision. While those are
certain to be the more probable symbol with no renormalisation, each only
takes Qe from the registers, so the decoder takes that many times Qe in
one step.

#### Blocks one to four samples wide

Blocks one, two or four samples wide, without bypass, take passes of
their own instead (`tier1/fast/column.rs`). A narrow texture's high
resolutions are made of them: a 16 px wide texture's subbands are 8, 4,
2 and 1 samples wide. A group of 16 columns holding one to four of
theirs costs each pass its set-up and its stripes' groups for a few
decisions.

- A word of a bit for each row holds each column of the significant
  samples, row `y` at bit `63 - y`. So the samples with a significant
  neighbour, or with none, are a few shifts of a column's word and the
  words either side, for a whole column at once.
- **A block one column wide** is visited in the order of its rows. Each
  map is a single word, a pass finds every sample it codes in it by
  counts of leading zeros, and a sample's contexts come from the bits
  either side of its own.
- **A wider block's pass** takes its samples from words that hold the
  block in the order a pass visits it: a stripe's columns in turn, each
  column's four rows a nibble, made from the column words a map at a
  time. It goes from sample to sample by a count of leading zeros,
  whatever column and stripe the next lies in, where a loop over a
  stripe's columns would mispredict as each ran out.
- A sample made significant adds the samples it gives a significant
  neighbour that the pass has yet to reach. In a cleanup pass it takes
  the run-length mode from the columns it reaches, by a pattern for its
  column and row.
- Its samples' contexts come from a context word for each stripe's
  column, laid out as the group path's.

#### Bypass

Under bypass, the MQ decoder restarts at each arithmetic segment. Raw
significance-propagation and refinement passes take the same samples,
but read bits directly.

### HT code-blocks

HT code-blocks go to `tier1/ht.rs` (T.814 clause 7). It decodes one HT
set, the last that has a cleanup pass, into the generic decoder's
magnitudes and flags; where that set's cleanup segment does not decode,
it decodes the last before it that does.

The cleanup pass codes every bit-plane down to its own at once, for quads
of two by two samples, from three bit-streams:

- a **VLC** bit-stream, read backwards from the segment's end, gives each
  quad's significance pattern and a bound on the bits its magnitudes
  take;
- a **MEL** bit-stream says, of a quad with nothing significant beside
  it, whether it holds anything;
- a **MagSgn** bit-stream holds the magnitude and sign bits.

The first two depend on no magnitude. So a first sweep reads them into a
word for each quad, kept where the quad's top left magnitude goes, and a
second reads the magnitudes, each quad's bound predicted from the row
above. The decoder holds no buffer of its own.

- The two passes after the cleanup pass are Part 1's under bypass, except
  that the signs of each four columns follow their significance bits, and
  the refinement bits are read backwards.
- Segments T.814 gives no meaning to leave the block's coefficients
  zero, where no earlier set decodes.
- A block of more than 62 bit-planes keeps its 62 most significant, as
  the generic decoder does. A cleanup pass below them is read whole, its
  magnitudes in 128 bits, and each is stored cut to the planes kept,
  while the exponent the row below predicts from waits in the high bits
  of the sample's flags.

The CxtVLC code's tables (Annex C) are in `tier1/ht/tables.rs`, as Annex
C lists them, with the decoding and encoding lookups made of them at
compile time.

### The specialised HT decoder

An HT code-block of up to 64x64 samples and 29 bit-planes goes first to
`tier1/ht/fast.rs`. It decodes its set into the specialised decoder's
rows, so that the transform takes them a row at a time, as it takes that
decoder's.

**Unstuffing.** It unstuffs each bit-stream before it reads it, eight
bytes at a time where none of the eight can hold a stuffed bit. Bits are
then read from the bytes they lie in with no state but a place. A marker
in the cleanup segment begins with 0xFF, and the unstuffers look at each
byte with the one after it, so they find it as they unstuff. Only the
pairs of bytes between the bit-streams' bytes are looked at apart.

**The first sweep** goes as fast as each codeword's length follows from
the bits before it:

- A pair of quads is three looks in tables. An entry has its length
  where a shift takes it as it is, with no mask, and its part of the
  next quad's context where an index does.
- A pair's first look reads the bits the pair before it left, while the
  word is filled.
- The MEL decoder reads a word filled eight bytes at a time where none
  of them is 0xFF. Its runs are decoded a few at a time into a list
  ahead of the sweep.
- A row of quads where the row before took a run or more for every seven
  pairs, whose symbols a branch would mispredict, is read with no branch
  on a MEL symbol.

**The second sweep** takes four quads to a vector, one to each 128 bits:

- The sixteen bytes from a quad's first bit hold its four samples, and a
  byte shuffle picks each sample's out.
- The magnitudes, the signs and the exponents the next row of quads
  predicts from are made sixteen samples at once.
- Whether a magnitude is wider than the rows or the sub-band allow is
  looked at once a block, from the largest value each of eight lanes
  took.
- A strict decode takes a copy of the second sweep that also holds each
  quad with a residual to T.814's rule that one of its samples reaches
  the quad's exponent bound (7.3.2, 7.3.7). The OR of each quad's four
  values, from the upper and lower samples' lanes and then the quad's
  two columns', is compared with the bound's top bit, four quads at once.
  A lenient decode's copy does not look.
- Where a block's samples go to a strip that holds Tier-1's samples in
  16 bits as they come, decoded on the thread that synthesises, the
  lenient second sweep of a set whose cleanup pass no pass follows writes
  them there itself, as the strip's transfer would hold the rows, eight
  of a row at a time.

**The two passes after the cleanup pass** (`fast/passes.rs`) are a
kernel of their own, so that their code leaves the sweeps' as it is.
They touch no sample as they read:

- Which samples are significant is a word of bits for each row. The
  passes read their bit-streams against those words and leave words of
  their own, and the rows are then changed from the words, sixteen
  samples at once.
- The significance propagation pass knows most of the samples it is to
  visit before it reads a stripe, from the words of the stripe's rows
  and of the rows either side. It goes from one column that has any to
  the next, where a table gives the samples it finds and the bits it
  reads from the column's samples to visit, those not yet significant,
  and the next four bits of its bit-stream. In a stripe of eight or more
  such columns, it takes the first two for every column at once, a byte
  a column, from vectors of the rows' bits.
- The signs of a group of four columns where it found more than one
  sample are read in one take, and put in place a column at a time from
  a table.

**Falling back.** The decoder gives what `ht.rs` gives, or nothing. These
send the block to `ht.rs`, which reads the segments again:

- damage;
- a cleanup magnitude wider than the rows hold, than its sub-band's
  bit-planes allow (`Block::top`), or, in a strict decode, than the
  MAGBP set its CAP marker segment declares (`tier1::Strict`);
- a sample of more than 25 bits in the MagSgn bit-stream.

A strict decode's check of each quad's exponent bound U_q (T.814 7.3.2,
7.3.7) is made in the second sweep itself, and a breach is a fault of
the block, as in `ht.rs`.

### Markers inside codeword segments

Both decoders report a marker inside a codeword segment they began.

- The generic one searches each segment whole.
- The specialised one's arithmetic decoder has looked at every byte it
  read with the byte before it, and reads none past a marker. So its
  segment is searched from the last byte it read: a few bytes, where the
  passes took the segment to its end.
- In a strict decode, the pipeline also looks at the last byte of the
  bytes a packet gives each code-block, which B.10.7 says is not 0xFF
  (`ends_with_ff`). It reports one that is as `Faults::termination`, the
  fault of a segment that ends as T.800 forbids.

## Inverse transform

**In short:** `pipeline.rs` implements Annex F as a line-based transform,
following Chrysafis and Ortega. It decodes code-blocks only as synthesis
needs their lines, and hands out a tile-component's lines in order at the
requested resolution. Higher resolutions are not decoded or constructed.

The pieces:

- A **`Strip`** holds one row of code-blocks from a subband.
- A **`Level`** synthesises one resolution from the level below and three
  subbands.
- A **`Chain`** owns all strips and levels for a tile-component, and
  returns lines in order at the requested resolution.

### Strips

Tier-1 decodes a strip's row when synthesis first needs one of its
lines. It then dequantises the coefficients into the strip, a code-block
at a time. See E.1.

**16-bit strips of the floating-point 9/7 (`HELD_I16`).** A strip of the
floating-point 9/7 whose subband's magnitudes fit in 15 bits (Mb at most
14, no region-of-interest shift: no coefficient passes the bit-planes its
subband declares) holds them instead as Tier-1 gives them, in 16 bits,
the sign in the top bit.

- It dequantises a line as it copies it into a level's halves
  (`Ops::unhold`): the same conversion, the same product by the same
  factor and the same sign, so the same bits, from half the bytes,
  written once and read once.
- Rows of such a strip decoded ahead on other threads lie in cells of
  such integers too, so that half the bytes move between cores.
- A chain of no level's strip, whose rows are handed out where they lie,
  and levels decoded straight into their halves, keep samples dequantised
  as Tier-1 gives them.

**Rows of zeros (`Strip::zero`).** A row none of whose code-blocks the
decode needs was decoded, as none of a short prefix's finer subbands is,
is held as zeros. Its samples are never written, and its lines are copied
out as zeros. A row decoded ahead none of whose code-blocks has a pass to
decode is taken the same way.

**No strip at all (`Level::direct`, `fill_direct`).** Where every level
of a chain is held whole and synthesised by lines, and no code-block is
decoded ahead, there is no strip between Tier-1 and a level. Code-blocks
are decoded straight into the level's halves, in the order the strips
would decode them, so that warnings and failures come as they would.

**Odd lines of zeros (`Level::odd_zeros`).** The odd lines of such a
level whose two subbands hold no decoded code-block are zeros after the
horizontal steps, which keep zeros as they are. So they are written as
zeros, and the even lines alone synthesised. For a short prefix, these
are most of what the upper levels do.

### Horizontal lifting

Horizontal lifting operates on separate low-pass and high-pass halves.
Each step reads the other half at two offsets. Symmetric extension fills
margins before lifting, then the halves are interleaved.

- Where each step runs in the halves, and which samples the margins
  take, is the same for every line of a level, and worked out once as the
  level is laid out. A line's steps and its interleaving then run under
  one dispatch to the instruction set's kernels, since a dispatch for
  each step costs about what a step over a short line does.
- At AVX-512, a line of the 9/7 is synthesised in one sweep, as many
  pairs of samples at a time as a register holds samples: 32 of the
  16-bit fixed point and 16 of floating point. Each step runs a sample
  behind the one before it, so that what it reads of that step's results
  is the last sample of the block before and the rest of this one, both
  in registers. A sample is read from the halves once and written to the
  line once.
- The halves keep 32 samples before their first and 36 after their last,
  for what a sweep reads around a line.
- The narrower instruction sets move a register's samples along in more
  instructions than they save, and keep the steps.

### Vertical lifting

Vertical lifting keeps the lines it needs, and their stages, in a ring
buffer, using reflected row indices for extension. See F.3.7.

- Each line of a ring starts on a cache line, so that the vectors a row
  is lifted from, as long as a cache line where the instruction set's are
  widest, do not each lie across two.
- The normal ring has eight lines, or fewer for short levels, with
  capacity rounded up to a power of two.
- Before a line advances a lifting stage, its neighbours advance to the
  previous stage.
- Lines are asked of a ring in order (`sweep`). So a ring loads the line
  after the last it loaded, then runs every lifting step that line lets
  run, line after line, until the line asked for has had its last. The
  lines it loads, and so the code-blocks it decodes and the lines it asks
  of the level below, are those the line's steps need, in the order a
  line's neighbours asked for in turn would load them, without a call for
  each neighbour at each stage.

### Levels held whole

A level of at most 256 by 256 samples, every line and column of which
the decode needs, holds every line instead of a ring: the even lines and
then the odd, each a line's width after the last.

- The first line asked of it synthesises the level whole. Every line's
  halves are gathered, then synthesised horizontally under one dispatch.
  Then each lifting step runs under one dispatch over every line it
  updates, the first and last lines taking their reflected neighbours one
  at a time.
- Its samples are the ring's: each step reads only lines that no step
  between changes.
- **Why:** a ring's calls and bookkeeping cost several hundred
  instructions a line whatever its width. That is about what the
  arithmetic of a line of 256 samples does, and more than that of a
  shorter one. So small textures, the low resolutions of a streamed
  texture's first steps, and its prefixes up to 256 pixels a side decode
  in less time.
- **Gathering from strips (`gather_held`, `load_held`).** A line whose
  subbands' strips each hold the row of code-blocks the line reads, and
  whose level below has synthesised its lines, is gathered from those
  rows where they lie, with no call a strip. That is most of a small
  level's lines, since its strips each hold all their rows once a line
  has reached each. A level of lines one sample wide, which is not
  synthesised by lines, has its lines loaded so. On a texture a sample or
  two wide, whose levels are such columns, a call for each strip of each
  line had cost several times what the line's samples did.
- **With code-blocks decoded ahead** on other threads, only a level of at
  most 128 by 128 samples' area (`WHOLE_AHEAD`) is held whole.
  Synthesised whole, a level takes every row of code-blocks of its
  subbands at once, where a ring takes them in about the order the
  threads decode them. On eight threads, levels of 256 by 256 held whole
  made decodes of 1024 by 1024 textures 5% slower.

#### Short lines in groups

Such a level of lines of at most 32 samples lays each line's halves in a
group of 8 or 16 samples, half its row's stride, with no margin
(`Level::grouped`). Of floating-point samples, whose lines lie with
nothing between them, it takes lines of 2, 4, 8, 16 or 32 alone, whose
halves fill groups of 1 to 16.

- A vector then holds whole lines' halves, two or more of them, and
  their horizontal synthesis runs in registers.
- Each step takes the other half's samples either side of a sample by a
  swizzle within each group, where the one past a line's end is the one
  at that end, as the symmetric extension reflects it.
- Then the odd samples are restored, the halves interleaved and the rows
  stored, a vector of them at a time.
- The extension's margins, which each step keeps at the samples they
  reflect, are not filled. No lane is spent on them or on samples between
  the lines. On such lines, filling margins, stepping over them and
  interleaving each line alone had been most of the work.
- AVX-512 swizzles a whole vector's bytes in one instruction. SSE4.2 and
  AVX2 swizzle a 128-bit block's in one, and a whole vector's only in
  several. So there, groups of 8 16-bit samples, which lie inside a
  block, are swizzled within each block, and floating-point lines take
  the samples either side by moving the vector a lane along, the lane at
  each group's end keeping its own: the same samples in the same lanes.

### Regions

For `DecodeRequest::region`, the chain returns only the window's lines.

- Each level synthesises the columns needed by the level above,
  extending four positions on either side for lifting.
- Strips decode only the code-blocks under those columns.
- Sample-by-sample kernels make the result identical to a crop of the
  full decode.
- A window starting below the first line can request lower-level rows in
  reverse order. Its levels start with 32-line rings instead of eight,
  reduced for short levels, and bring each line through the steps by
  first bringing its neighbours to the stage before (`ensure`). This
  avoids lifting a line again after its neighbours have advanced too
  far.
- Once the window's first line is handed out, the lines before it are
  needed no more, and those after it stand as a sweep from the
  resolution's first line would have left them. So each level moves the
  lines it still needs into the eight-line ring and goes on in that: a
  quarter of the memory to keep in a core's cache.
- Untouched tiles are not read.

### Decoding code-blocks ahead

`pipeline/ahead.rs` decodes blocks before synthesis, on executor threads.

1. Each strip has two row slots.
2. The shared list orders rows by their relative positions within each
   subband's requested rows, approximating transform order.
3. Workers claim a row's blocks a few at a time, and decode them with
   private Tier-1 decoders.
4. A row can reuse a slot after the transform takes or passes its
   previous row.

**Claims.** A claim is as many of a row's blocks as code 768 bytes
between them, eight at the most and 4096 samples' worth at the least.
So a row that codes few bytes takes few trips to the list's lock: with
every block of 64 by 64 a claim, sixteen threads decoding an image of a
bit a pixel spent a tenth of their time on it. A row whose blocks each
code as much is still claimed a block at a time, since it waits for a
claim's blocks together.

**Cells.** A row decoded ahead lies in cells, each the code-block columns
of 512 samples across, eight of 64.

- Every cell has its own samples and its own lock, held only to store a
  block, and a row's claims go round its cells. So threads at work on one
  row seldom store into the same cell.
- One buffer for the row would make every store wait on the others: a
  store writes memory another core read last, and on 16 threads those
  waits took a fifth to half of the workers' time.
- A strip swaps a row's cells with its own, and reads each line from them
  cell by cell, which at that width costs the transform nothing
  measurable. A cell for each code-block of 64 would cost it 4 to 7% on
  12 to 16 threads.

**The lock and wake-ups.** One lock guards the list, and which row each
slot holds.

- A thread takes it once for each claim, and counts off the blocks it
  decoded before as it does.
- No thread is woken for a block that leaves it nothing to do. The
  transform wakes when the row it waits for is whole, and a waiting
  worker when another's claim leaves blocks to claim.
- The transform wakes a worker itself only where none is at work to do
  so, or where it waits for the row.
- Wake-ups are counted, so that no more are sent than workers wait. They
  are sent after the list's lock is released, so that a thread does not
  wake only to wait for it.

**The transform's side.**

- The transform swaps a ready row into its strip, decodes unclaimed
  blocks itself, and waits for claimed blocks. Meanwhile it decodes a
  claim of another row, where there is one: a wait for each row would
  leave idle a transform that has come to rows the workers have not
  finished.
- It reports outcomes in block order, so samples, warnings and errors
  match a single-threaded decode.
- If a row has been passed or its slot reused, the strip decodes it
  itself, and workers skip its unclaimed blocks.
- Workers wait only while the output thread runs, which allows executors
  to run jobs in sequence without deadlock.
- A tile-component decoded whole stays on the caller's thread, and the
  tile's other components then go over the threads line by line.

### Tiles at once

`decoder/at_once.rs` decodes an image of many tiles with its tiles at
once. A tile of a few hundred samples a side has little to spread: over
16 threads, an image cut into tiles of 512 took 1.5 to 2.3 times as long
as the image in one tile, and longer than over 8.

- Each job has a decoder of its own, kept between decodes, and takes
  whole tiles in turn.
- The jobs cannot each hold the output. So a job decodes a tile into
  samples of its own, and copies them into the output's rows, which are
  split between the rows of tiles, each behind a lock.
- With a tile or more for each thread, every job decodes on its thread
  alone, as a decode on one thread does.
- With fewer, down to three tiles a job, a job spreads each tile over its
  share of the threads, three or more, as a decode spreads a tile: tiles
  differ in what they take, and a thread with one tile idles until the
  longest ends.
- Fewer tiles still are decoded in turn, each over every thread.

**Warnings and errors.** Each tile's warnings are kept apart, and
recorded in the tiles' order. A decode at once that ends in anything but
success is put aside, and the tiles are decoded in turn, so that every
error is the one a decode on one thread gives: a tile that fails, a
warning in strict mode, a decode cancelled, a tile decoded whole, or a
limit that a job's share does not fit.

**Memory.** Before any job starts:

- each job's working memory and a tile's samples are counted against
  `max_decoded_bytes`, and with them the output's split between the rows
  of tiles: a lock for each row, and under planes a strip of every plane
  for each;
- each job's tile is laid out in an equal share of `max_layout_bytes`,
  one share left for the layout the decoder itself keeps. A layout kept
  from an earlier decode that is past its share is given up first.

### The relay

`pipeline/relay.rs` takes the transform off the thread that writes the
output.

- The first job writes lines out. Each of the next jobs, as many as there
  are components, is a helper that synthesises one component, and the
  rest decode code-blocks.
- A helper fills batches of its chain's lines, 32768 samples or 64 lines
  each, into a pipe that holds eight. The output thread takes them in
  order, and hands each back when its lines are written.
- One thread at a time has a chain, whoever fills a batch: the helper
  while it is there, and the output thread where none has come or it has
  gone. So a decode never waits for a job its executor has not started.
- A thread with a batch to wait for decodes code-blocks meanwhile, a
  claim at a time. The pipe is deep enough that the thread at its other
  end has batches to take, or room to fill, until it is back.
- Components past the helpers are synthesised by the output thread, as
  on one thread, and read where their chains hold them.

**Order of warnings.** A decode on one thread takes a line of each
component in turn, and meets its warnings and its error in that order. A
batch keeps each warning met in synthesising its lines with the line it
was met on, and the error that ended it. The output thread records and
fails with them as it comes to each line, so that their order is that of
one thread however far ahead the batches ran.

### Cache groups and bands

On an executor whose threads fall into groups that share a cache
(`Executor::groups`), a tile decoded into pixels is split into two bands
of its rows, each decoded by the jobs of one group.

- The library starts no threads and pins none, so the executor says
  which of its threads share a cache. It runs job `i` in group
  `i % groups`, and a decode numbers its jobs so that a band's share a
  parity.
- The first two jobs write the two bands' rows, each band's next
  synthesise a component each, and the rest decode code-blocks.
- A band has chains of its own, laid for its rows as a region's are, and
  pipes of its own. One decode ahead serves both.
- Each band's strips have feeds of their own, so each band has slots of
  its own, and its rows are listed by their place in its own sweep.
- A job claims rows of its own band first, and the other's only when its
  own has none within reach. So most rows are decoded in the cache they
  are synthesised in, and no job is idle while either band has
  code-blocks to decode. A job that has written its band's rows goes on
  decoding code-blocks for the other.

**Rayon pools as groups.** With the `parallel` feature, an array or a
`Vec` of rayon pools is such an executor, a group to a pool
(`executor.rs`).

- A thread of each pool starts the next, then runs its own pool's jobs
  with the rest of its pool while it waits. So the pools run at once, and
  the jobs they are handed stand on the waiting threads' stacks.
- Jobs go to the pools in turn. So such an executor says it runs as many
  at once as leave no pool with more jobs than it has threads: every
  thread of pools of one size.

**Why bands.** The bands exist for the cache.

- A whole decode on sixteen threads has one output job and three helpers
  however many threads it has, and on images whose code-blocks are cheap
  they set its pace.
- Two bands on threads free to run anywhere gained nothing there: with
  the workers' sleep gone, synthesis and the pack cost 39% and 71% more
  thread-time, their samples crossing from one cache group to the other.
- Held to a group each, a 25.6 megapixel HT photograph decodes 1.36
  times as fast on sixteen threads and 1.66 on thirty-two, and
  photographs at about a bit a pixel 1.1 and 1.25 to 1.4. Those whose
  code-blocks set the pace gain 1 to 5%.
- One group, which every executor has unless it says otherwise, is a
  decode in one band.

**Where the bands meet.** Both bands need the rows of code-blocks at
their edge: eight lines of a subband at the most, the reach of the
lifting steps on either side at each level.

- The tile is split halfway down a row of the top level's code-blocks,
  so that the bands share one such row of each subband there.
- A row both need is listed once and decoded once, into a slot the lower
  band's feed keeps for it beside its others (`Ahead::twin`,
  `Ahead::take_edge`). The band below comes to it first, as its sweep
  starts, and copies it. The band above comes to it as its own sweep
  ends, and swaps it away as any row is taken.
- A tile is split only where its rows allow: every component it decodes
  hands out the same samples on a line-based path, its code-blocks are at
  least four lines high, so that a subband's shared rows are three at the
  most, and it has four rows of the top level's code-blocks or more.
  Other tiles, and every decode into planes, are decoded in one band.

**One band, kept in one cache.** A tile decoded in one band on such an
executor keeps its lines in one cache as well.

- Its output is the first job, and the jobs that synthesise its
  components are those of the first job's group before any other's
  (`pipe_of`): jobs `groups`, `2 * groups` and so on, where on one group
  they are jobs 1, 2 and 3.
- Taken in the jobs' own order, two of a colour image's three transforms
  would run in the other group and pass every line across. On two pools
  held to a cache group each, a 25.6 megapixel HT photograph in one band
  then decoded 0.81 times as fast as on one pool over both.
- With the output's job and the transforms' in one group, it decodes
  1.24 times as fast as on that pool, and photographs at about a bit a
  pixel 1.1 times.
- Where the first group has fewer jobs than there are components to
  synthesise, the other groups' jobs take the rest, so that a decode on
  few threads has as many pipes as on one group.

That is most of what two groups give on sixteen threads, and the bands
are the rest. Over one band so kept, the HT photograph decodes 1.06
times as fast in two bands on sixteen threads and 1.33 on thirty-two,
and photographs at about a bit a pixel no faster on sixteen and 1.1 to
1.2 times on thirty-two.

**Tiles at once, in groups.** Tiles decoded at once keep to a group each
too.

- A job that spreads its tile over a share of the threads does so from
  inside the job. A run of the tile's jobs through `Executor::run` put
  them in every group in turn, whichever group the tile's own job was
  in: on two pools, a 25.6 megapixel HT photograph in 8 or 12 tiles
  decoded 0.86 to 0.94 times as fast as on one pool.
- The job asks instead for the tile's jobs in its own group
  (`Executor::run_in`, through `Part` in `decoder/at_once.rs`). The pools
  of `executor.rs` run them on that group's pool alone, and an executor
  that says nothing of it runs them as it runs any. Such a tile is one
  group's, so it is decoded in one band, as on an executor of one group.
- The photograph in 8 to 16 tiles then decodes 1.36 to 1.53 times as fast
  as it did on sixteen threads with HT code-blocks, and 1.18 to 1.34
  times without; 1.56 to 1.71 and 1.18 to 1.38 on thirty-two; and 1.07
  to 1.6 times as fast as on one pool.
- A tile to a thread has no jobs to place.
- The trait could not keep a tile in a group as it stood. A run that
  hands every group the jobs and has only one group's do anything goes
  through the other pools, its jobs on their waiting threads' stacks. It
  read 0.68 to 0.86 of asking the one pool, and on sixteen threads less
  than doing nothing where the code-blocks are not HT.

**How many jobs.** The tiles' jobs go to the groups in turn. So they are
made as many as the groups divide, which gives each group as many tiles
at a time, and so as many jobs as it has threads: the next such number up
where that leaves a tile three threads, and the next down where it does
not.

- Three jobs of five threads on two pools of eight gave one pool ten jobs
  and the other five, and the photograph without HT then decoded no
  faster than on one pool. Four jobs of four decode it 1.07 to 1.09 times
  as fast.
- Rounding down instead, to two jobs of eight, took the HT photograph
  from 1.35 times one pool's speed to 1.16, a tile's transforms having
  little use for the threads past five.

**Slots.** A band's feed uses one of its two slots on up to sixteen
threads. Two bands of two slots hold seven rows of each subband's
code-blocks where one band holds three, and five with a slot each, which
on sixteen threads is no slower. With more threads the workers of a band
outnumber the code-blocks one row ahead of each strip leaves them: on
thirty-two, the 25.6 megapixel photograph at a bit a pixel decodes in
17.0 ms with one slot and 14.7 ms with two.

**Warnings and errors in bands.**

- The first band's warnings are recorded before the second's.
- The first band's error is the decode's, which then ends the second.
  The second band's error is the decode's only where the first has none,
  so the first goes on to its end.
- A code-block the second band's first line reaches, that the first band
  has reached too, warns of nothing the first band has not warned of
  already.
- So the bands warn of what a decode on one thread warns of, but not
  always in its order: that decode holds a small level whole and decodes
  all its code-blocks at the level's first line, where each band holds
  the rows of its own half.
- Where the bands warn of more than one thing, or a strict decode fails
  at a code-block, the tile is decoded again in one band, which meets its
  code-blocks as one thread does.

**Waiting.** Workers wait for work while either band's output job runs,
and return once neither does, between the two where an executor runs
them in turn. A job that synthesises a component waits for room in its
pipe only while its own band's output job runs: the other band's makes
no room there, and where an executor runs a group's jobs in turn on one
thread, its own may be waiting behind it.

### Scaling

The 9/7 scaling factor K is folded into subband dequantisation, and
applied to lines entering from the level below. Each level has unit
gain. The one-sample case applies 1D_SR's halving through the same
mechanism. See F.3.6.

### Integer, fixed and floating point

Each component takes the narrowest arithmetic that is exact enough for
it:

| Path | Takes |
|---|---|
| 16-bit integer 5/3 | components of up to 8 bits with at most 14 bit-planes |
| 16-bit fixed-point 9/7 | components of up to 8 bits, for integer output, except those `f32` takes below |
| `f32` 9/7 | a request for floating point or floating-point planes; an image's alpha; a component with no level synthesised; every component of an image of 32 by 32 pixels or fewer; a component whose data is fine; deeper components |
| `i32` 5/3 | deeper components of up to 26 bits, with as many bit-planes as `rev32_planes` allows |
| Whole-plane, `transform/mod.rs` | a component whose precision or bit-planes exceed these paths, including ROI shifts |

#### The 16-bit 5/3

Components up to 8 bits use 16-bit integer 5/3 when they have at most 14
bit-planes. Coefficients of that many planes keep an image's transform
within 16 bits, but not every codestream's: one step can take a sample to
about 2.5 times 2^14. So:

- Each step works out its term without the sum of its two neighbours,
  which may pass 16 bits: `floor((a + b) / 2)` as
  `(a & b) + ((a ^ b) >> 1)`, the update's term as that halved and
  rounded up.
- It saturates what the sample becomes. The reversible colour transform
  takes its chroma's quarter sum the same way, and saturates green, red
  and blue.
- Where a step's result fits 16 bits, that is the 32-bit path's. Where it
  does not, the sample stops at the end it passed, as the output's clamp
  would take the 32-bit path's.

#### When the 9/7 runs in `f32`

The 9/7 of components up to 8 bits uses 16-bit fixed point for integer
output. It uses `f32` instead:

- where a request asks for floating point or for floating-point planes;
- for an image's alpha, the second component of two or the fourth of
  four. Over a flat area fixed point's error is alike from sample to
  sample, and it turned a transparent area's 0 into 1 and an opaque
  area's 255 into 254 often enough to cut holes in masks and to make
  opaque textures look translucent;
- for a component whose decode synthesises no level, its lowest
  resolution alone. It goes from dequantisation to the output with
  nothing between;
- for every component of a decode to an image of 32 by 32 pixels or
  fewer (`SMALL_IMAGE`, judged from the headers on the whole image, so a
  small region or tile of a large one keeps fixed point). It has little
  to synthesise.

For those last two, `f32` measured no slower, and fixed point's rounding
of each sample to a 32nd of a code value put up to three in a hundred a
code value from floating point's, most of them samples that landed on a
half.

**Fine data (`float_where_fine`).** These are decided from the headers,
as the decode's budget decides them. Once a tile's packets are read, a
component the headers give fixed point goes to `f32` too where its data
is fine: where the quantisation error its code-blocks leave, as
`coded_error` estimates it, is under 4 squared code values a sample
(`FINE_ERROR`).

- **Why.** Fixed point rounds at every lifting step, and leaves about
  0.08 code values RMS in a component, up to 0.4 over a flat area, alike
  from sample to sample there. Under data that fine that is a measurable
  part of the decode's error: whole near-lossless textures came out up to
  7.7 dB below `f32` and OpenJPEG, a flat colour in six a code value off.
- **The estimate** takes each code-block's passes to the lowest bit-plane
  they reach; the error of a coefficient spread evenly over its interval
  there; its subband's step; and the synthesis's norm for its subband. It
  takes as many coefficients as the block's bytes can have given signs
  to, at eight a byte, where that is fewer than the block's, the encoder
  having found the rest under the step it stopped at. A block no packet
  included counts as exact.
- **Prefixes.** It is the error of the data the decode holds. So a
  prefix, or a decode of fewer layers than the codestream has, is judged
  as the whole file is: what packets are still to come add to its error
  only as an estimate of the whole file's, which both arithmetics share.
  Only the passes of the layers and resolutions the decode keeps count. A
  tile an extended codestream kept holds every layer's and resolution's,
  and is judged as a parse of the same data is.
- **Colour.** The colour transform's three components go together, by
  the error the transform's red, green and blue take from theirs.
- **Result.** Nearly every whole decode of a texture, and of its reduced
  resolutions, runs in `f32`, as do its later prefixes. Its first bytes,
  whose data is coarse, keep fixed point.
- **Budget.** The budget counts a component the headers give fixed point
  at both sample types' sizes (`counted_lanes`), for a tile's packets may
  send it to `f32` and another tile's not. `tile_body` checks the
  headers' paths against the budget's before it switches any.
- **Mixed pixels.** Pixels of fixed-point colour and a floating-point
  alpha are still packed straight from the chains, the alpha's line first
  turned into fixed-point samples that pack to the bytes it packs to
  itself.

#### Fixed point's range

Fixed point maps the component's range to 13 bits. It holds a line's odd
samples at half their value during the lifting steps across it, and every
sample at its own down the columns, which keeps an image's transform
within 16 bits.

- What a codestream's first bytes decode to may lie outside them. So may
  what a damaged codestream decodes to, or one whose coefficients were
  made for another image's geometry though it parses without a warning. A
  flat area further than about 1.3 times the range from its middle takes
  the sum of two low-pass samples past 16 bits.
- Every sum and difference of that path saturates, the colour
  transform's with them. So such an area keeps its end of the range,
  rather than coming back from the other, and samples beside it may lie
  tens of code values from `f32`'s.
- Saturating costs about 1% of the decode of a codestream's first bytes,
  and nothing of a whole file's.

#### Deeper components

Deeper components use `i32` or `f32`.

- **The 5/3 in `i32`** takes components of up to 26 bits, and as many
  bit-planes as cannot take any step of its synthesis, or of the
  reversible colour transform after it, past 32 bits, whatever the
  coefficients (`rev32_planes`): 29 with no level, 25 at four to eight
  levels, 23 at 17 or more, bounded step by step (`rev_reach`).
- Its steps wrap. At the 30 bit-planes it once took, a codestream's
  coefficients could take one past 32 bits and send a sample to the other
  end of the range.
- Saturating the steps, as the 16-bit 5/3 does, made a lossless decode
  of a whole Part 1 file up to 2% slower, of a whole HTJ2K file up to 12%,
  and of a codestream's first bytes up to a fifth (commit a670008). The
  32-bit 5/3 then had no vector form, and SSE2 no saturating 32-bit sum.
- A component of up to 16 bits has 18 or 19 bit-planes with one or two
  guard bits, and keeps the path. One past the bound goes to the 64-bit
  path.
- An HT block's cleanup pass can code magnitudes past the sub-band's
  bit-planes, which T.814 7.6 gives no place. Tier-1 takes such a set for
  damage (`Block::top`), so that the bound holds for every code-block.

#### The whole-plane transform

A component whose precision or bit-planes exceed these paths, including
ROI shifts, goes to `transform/mod.rs` for whole-plane synthesis, with
the other two where the colour transform joins it to them.

- Each uses `i32` or `f32` where sufficient, and `i64` or `f64`
  otherwise.
- The tile's other components stay on the line-based paths, so that a
  component decodes to the same samples whatever else a decode asks for.
- The whole-plane transform is also the line-based transform's test
  reference.
- Neither's integer lifting overflows, because hostile blocks can
  produce arbitrary coefficients. The 5/3 in 32 and 64 bits wraps in
  both, the 32-bit one only on what its bound leaves out. The 16-bit 5/3
  and 9/7, which the line-based transform alone has, saturate.

## Output

**In short:** `Decoder` pulls a line from each needed component and
applies the inverse colour transform to the first three. It then applies
the DC level shift and, for integer output, rounding and clamping. See
Annex G and G.1.2.

There are several routes from the wavelet to the caller's pixels, each
taken where its conditions hold.

### Straight into 8-bit pixels

Lines can go directly into interleaved 8-bit pixels, with the caller's
stride and row order.

**One-pass packers.** Where one vector packer takes every channel of the
pixels, a line goes from the wavelet into them in one pass. The packer
reads each component's line where its chain holds it, runs the colour
transform on the pixels of a register, and stores them from it:

- sixteen pixels of four channels as the words they are, a channel in
  each byte;
- of three channels, by a shuffle that closes each four pixels up to
  their twelve bytes, the last twelve stored from the register as eight
  and four, not copied through the stack;
- of one or two channels, as the words narrowed to their low bytes or
  halves, in one store.

**Mixed fixed and floating point.** Channels in floating point among
channels in 16-bit fixed point, as an alpha always is, and as any
component is where no colour transform joins them and each is judged
alone, go with them in fixed point. Each such line is made the fixed
point's samples that pack to the bytes it packs to alone
(`vector::f32_as_fix`): a part of the line at a time
(`vector::pack_fix_floats`), or a level at a time where the levels are
held whole.

Otherwise the lines are copied out of the chains, and the transform runs
on the copies in place. That happens for channels on other mixes of
paths, for one channel decoded without the others its colour transform
joins, and for planes.

**Levels held whole.** Where every channel's chain hands out the lines of
a level held whole, of whole vectors and up to 256 samples, the first
line synthesises them, and the rest go into the pixels under one call
(`vector::pack_level`, or `vector::pack_level_f32` where every channel is
in floating point). They go in the order the level lays them out, even
lines then odd.

- On such short lines, the packer's call, its constants and the checks
  for a line's tail, with each chain's check of where it stands, cost
  more than packing the line.
- A line goes 32 samples at a time and then 16, so that a line of a 32
  by 32 texture's level is one pass with no loop. Two passes of 16 had a
  loop whose exit, taken every other pass, the one packing a decode makes
  paid for in mispredictions wherever the predictor's entries for it had
  not lasted the rest of the decode, which moved with where the code lay.
- Channels in floating point among them go through a packer of their
  own, so that the others pay nothing for them.
- Lines of other widths, as of a texture a few samples wide, where no
  channel in floating point goes with channels in fixed point, go in turn
  through the packer each would take alone, read from where each level
  holds it (`HeldRows::line`), with no chain asked for a line. There each
  channel's call on its chain for each line had cost more than packing
  the line's pixel or two.

**No level of synthesis (`Chain::lines`).** Where every channel's chain
has no level of synthesis, as where a decode keeps a texture's lowest
subband alone, a strip's row of code-blocks holds the lines that follow
the first it gives, decoded and ready. They go into the pixels together:
where each channel's lines and the pixels' rows follow one another with
nothing between, as one line, with one packer's call for the row of
code-blocks where it took one for each line.

### Through component planes

Wider pixel formats, other component depths or sizes, and JP2 palettes
or channel definitions use component planes first, then interleave
through `output.rs`.

- Planes whose samples are 32-bit integers of the output's own depth, as
  those of most such decodes are, are interleaved a pixel at a time, each
  sample offset where signed, clamped and narrowed without a branch
  (`Rows::pack`).
- A plane of another depth, or of 64-bit or floating-point samples, sends
  every plane through `scale` a sample at a time, which rescales with a
  rounded division.
- Of those, a plane of 32-bit integers whose depth and the output's come
  to 31 bits or fewer, as 9 to 15 bits into 16-bit pixels do, divides by
  a multiply and a shift that give the same quotient for every sample
  (`Rescale`).

### Straight into 16-bit pixels

Lines of components of up to 16 bits, none subsampled, go straight into
16-bit pixels too, where the channels are the components as they stand
and the decode is not of tiles at once over threads (`Decoder::run_wide`).

- A channel at a time, as each would go into its plane, each line is made
  the samples its plane would hold, and those the pixels' samples that
  `output.rs` would make of them (`Scale16`, which
  `vector::rev32::scale16_line` applies sixteen samples at a time, the
  rescaling's multiply in 64-bit lanes).
- Where the pixels are the colour transform's three components alone, of
  one precision and signedness and on one path, the three lines go into
  the pixels in one pass (`vector::packs::scale16_rgb`, through
  `Parts::wide_rgb`): 32 pixels at a time, each eight pixels' 24 samples
  three shuffles of the three channels' bytes within their blocks and two
  choices between them. Before, each channel went into a line of its own,
  and from there into the pixels a sample at a time.
- Such a decode makes no plane, and so neither fills one nor reads it
  back. It counts the planes against the limit as before, so that it
  succeeds and fails where it did.

### Upsampling

Upsampling brings each subsampled component's plane to the image's
dimensions, a row of pixels at a time (the `Upsampled` rows of
`output.rs`).

- **Where the pixels lie.** The pixels lie on the reference grid at the
  resolution decoded. For an sRGB decode not asked to upsample, they lie
  M grid points apart instead, M the greatest common divisor of every
  component's subsampling (T.800 I.5.3.1.1's default image size; `pitch`
  in `decoder.rs`). A component's lattice is then its subsampling over M,
  and the area a region reaches is worked out on the grid as before.
- **Repeated** (`Repeated`): a row is made once for each line of
  samples.
- **Interpolated** (`Blended`): a line of samples is first blended down
  the columns of the two lines the row lies between, and the row then
  blended along it. The pixels of a component subsampled by 1 or 2 across
  are made in a loop over pairs of samples, any other from a table of
  each pixel's place among the samples, which repeats with the
  subsampling. Integers are summed as sample times weight and rounded
  once, in 32 bits wherever the plane's largest sample leaves the sums
  room.
- **Offsets.** A registration offset (CRG) moves a component's samples
  against the first component's, whose samples the pixels are. The
  weights are then 256ths.
- **The usual case** has a form of its own (`Halved`): samples 1 or 2
  pixels apart each way, with no offset and sums that fit 32 bits, where
  every weight is a whole or a half and a pixel is a sum and a shift. A
  compiler makes vector instructions of those for any processor, which it
  does not of 32-bit multiplications by weights it learns as it runs.

**What is held.** Who takes the rows decides what is held.

- A decode into planes gathers each plane's rows as a plane of the
  pixels' size (`Plane::upsample`), its memory written once and in order.
- A decode into pixels whose channels are the components as they stand,
  in 32-bit integers of the format's own depth, interleaves the rows as
  they are made (`interleave_upsampled`), and makes no plane of the
  pixels' size. Beside the components' planes it holds a row and a line
  of samples for each.
- A palette, a component mapping, channel definitions, a conversion to
  sRGB or planes of another depth take whole planes first.

### Colour

For sRGB output, palette lookup and channel definitions first form the
channels.

- `colour.rs` then converts sYCC or a restricted ICC profile to sRGB,
  using `f64`.
- `colour/icc.rs` parses the profiles.
- `colour/cicp.rs` converts a JPH file's parameterised colour space
  (T.814 D.4.3), the code points of ITU-T H.273.

## Kernels and instruction sets

**In short:** the decoder's transform and output kernels run on the best
vector instructions the CPU has, and each gives exactly what its scalar
form gives, so a decode is the same on every machine. The crate forbids
`unsafe` code.

| File | Holds |
|---|---|
| `transform/kernels.rs` | the scalar kernels, and every kernel's reference |
| `transform/vector.rs` | the vector kernels, through `fearless_simd`: the floating-point 9/7, the 9/7 in 16-bit fixed point, the 5/3 in 16-bit integers, the colour transforms, the transfers from Tier-1 and the packers into pixels |
| `transform/vector/rev32.rs` | the 5/3 in 32-bit integers, its colour transform and transfer, and the scaling of deep lines into 16-bit pixels |

The whole-plane transform stays scalar.

| Platform | Levels |
|---|---|
| x86-64 | SSE2, SSE4.2, AVX2 and AVX-512 |
| AArch64 | NEON |
| WebAssembly | simd128 |
| Elsewhere | `fearless_simd`'s scalar fallback runs the same functions |

A `Decoder` finds the best level the CPU has when it is made, and passes
it to every kernel.

**The one exception.** The kernels are written over `fearless_simd`'s
vectors, as many lanes at a time as an AVX-512 register holds, with one
exception: the rounding high multiply of the 16-bit fixed point, which
those vectors have no operation for.

- On x86 it is the instruction `pmulhrsw`, from SSSE3 on, and on AArch64
  `sqrdmulh`, each called through `fearless_simd::kernel!`. The macro
  makes an instruction set's instructions safe to call for a caller that
  holds the set's token, and the crate's own code stays without `unsafe`.
- `sqrdmulh` saturates the one product `pmulhrsw` wraps, that of -32768
  by itself, so a factor of -32768 is not given to it.
- On other targets, and at SSE2, the multiply is made of the vectors'
  operations.
- Every form of it is tested against the scalar multiply, on every level
  the host runs.

## Memory

**In short:** a `Decoder` keeps its working memory between decodes, so
repeated decodes allocate little or nothing, and it counts what it will
hold against the caller's limits before it allocates.

### What a decoder keeps

A `Decoder` retains the tile layout, Tier-2 scratch, Tier-1 buffers,
transform strips and rings, half-lines and output lines.

- Before a changed request, one whose executor has other threads or
  groups among them, it adds retained storage to the new memory
  estimate, and releases retained buffers if the total exceeds the
  limits.
- Retained buffers grow only to the largest requirement encountered.
  Before growing, they release the smaller allocation.
- Fallible reservations return `Error::OutOfMemory`. The exception is
  Tier-1 storage grown beyond its reservation while decoding one block,
  at most 4096 samples and that block's codewords. Failure of those
  allocations aborts.

### Decodes that allocate nothing

Repeated successful decodes reuse buffers when the parsed `Codestream`,
input data and request are unchanged. Writing into a caller's buffer then
allocates nothing if:

- lines go directly into 8-bit pixels;
- no tile-component is decoded whole;
- there are no more than two warnings, which the result holds in place
  (`few.rs`).

This holds from the second decode on, or for an image of more than five
tiles from the sixth at the latest. A decoder keeps five tile layouts
(`Decoder::lay_kept`), its tile's and four beside it, which a larger
image's tiles take turns in, and their storage grows to the largest
tile's over those decodes.

`allocations` checks this with a counting allocator. It also checks peak
memory against the sample and layout limits, with the measured
worker-thread running cost allowed for parallel decodes.

### Layout memory

Tile layouts count retained capacity before growing, and trim unused
storage when needed for `max_layout_bytes`. Contributions count as their
lists grow, alongside packet-walk storage. So a layout that fits at its
minimum limit can fit the same request again. If it still exceeds the
limit, decoding fails without restarting the layout.

### What `max_decoded_bytes` counts

Before allocating samples, `max_decoded_bytes` accounts for:

- Output pixels or planes, including caller-supplied buffers, working
  planes and plane lists.
- One transform chain per component and sample type. Each strip holds a
  row of code-blocks; each level holds its ring and half-lines, and a
  level small enough to be held whole every line and each line's halves.
  - Capacities follow the largest tile that needs that component and
    sample type, using each tile's own dimensions and levels.
  - The budget selects paths from the headers as decoding does,
    colour-transform components using the widest of their three paths.
  - A component the headers give 16-bit fixed point, which its packets
    may send to `f32` (`float_where_fine`), is counted in both sample
    types (`Path::counted_lanes`).
- Each Tier-1 buffer at the largest size any permitted code-block needs.
  Generic and specialised decoders retain separate buffers.
- State retained for every component of a tile, including components
  not selected for output.

Parsing separately allocates header tables.

### Parallel decodes

Parallel decoding also counts:

- row slots, the list of rows, one Tier-1 decoder per thread, and a
  pipe's batches for each thread past the first, at the widest line a
  component hands out;
- a strip's row and its slots, cell by cell, at the most cells and the
  largest cell any tile gives the strip, which is the row's samples or a
  little over.

Tile layout charges each thread's copy of the largest block's codewords,
as many times over as there are decoders where tiles are decoded at
once, a tile in one band of rows or in two. On one thread, those copies
grow with input.

Cells and worker buffers are sized for the tile's largest rows and
blocks. A strip uses the same feed at every reduction, preserving
allocation-free repeated decodes on a persistent pool regardless of which
worker claims each block.

### Two bands

A decode that may split a tile into two bands also counts the second
band's memory, over the tiles that are split:

- its chains, with 32-line rings for its first line;
- for each strip, its row, its feed's slots and the rows the feed keeps
  for both bands: two where the code-blocks are eight lines high or
  more, and three where they are four;
- its pipes, for half the threads;
- what the decoder keeps for each component.

The first band's feeds then count a band's slots, unless some tile is
decoded in one band.

What a decoder holds after it has decoded a 25.6 megapixel image of
three components:

| Threads | After a decode in one band | In two |
|---|---|---|
| Sixteen | 26 MB | 44 MB |
| Thirty-two, where a band's feeds use both their slots | 27 MB | 59 MB |

## Encoding

**In short:** `encoder/` writes any of Part 1's parameters (`params.rs`).
It reuses the decoder's `Tile` geometry and progression walk.

Second Life's upload profile is among them, as a preset:

- one tile the image's size;
- 8-bit components;
- LRCP;
- 64x64 code-blocks with no style flags, and default precincts;
- five decomposition levels at every size;
- quality layers whose cumulative sizes are 600 and 2000 bytes, then four
  times larger up to an eighth of the raw image, and one more with no
  limit when lossless.

| Stage | Module | Does |
|---|---|---|
| Plan | `plan.rs` | the codestream in the decoder's own types (SIZ, each component's coding style and quantisation, the progression and its changes), checked against Part 1's limits and a declared profile's |
| Prepare | `prepare.rs`, `source.rs`, `samples.rs` | reads the caller's interleaved rows where they lie, top to bottom however they are stored, and copies them only for a fill or a resize; drops an alpha that is opaque everywhere, by reading only the channels before it, fills under transparent pixels where asked (neither for an alpha a JP2 palette looks up), resizes (by nearest pixels where a JP2 palette looks up a component); takes planar components of any depth |
| Colour and wavelet | `mod.rs`, `forward.rs`, `kernels.rs`, `vector.rs` | level shifts, the forward colour transform and the forward wavelet (F.4) over each tile-component from wherever it starts on the grid, in `f32` for the 9/7 of up to 16 bits and `f64` past them, and integers for the 5/3 |
| Regions of interest | `roi.rs` | which coefficients a region's samples need, traced back through each level, and the shift that puts them above the rest (Annex H) |
| Tier-1 | `block.rs`, `mq.rs` | quantises each code-block and codes its passes in every style, with each pass's length and distortion, on 32- or 64-bit magnitudes |
| Blocks in order | `blocks.rs` | stages each code-block on the caller's thread or an executor's, and commits them to the tile's lists in the one order they are coded in |
| Weights | `weights.rs` | what a unit of error in each subband and component costs in the image |
| Allocation and Tier-2 | `alloc.rs`, `packets.rs` | decides what each layer holds, over every tile or tile by tile, and writes the packets in the decoder's progression walk |
| Markers | `write.rs`, `codestream/writer.rs` | the main and tile-part headers, every optional marker segment, tile-parts split where the plan says |
| JP2 | `jp2.rs` | the signature, file type and header boxes around the codestream, from the JP2 reader's types |

### Admitting an encode

Before it reads a sample, an encode lays every tile out, and holds what
its parameters ask to what the image allows (`admit` in `mod.rs`). It
counts:

- the resolutions, subbands and packets held, and the steps its
  progression changes take through the tiles' resolutions to order the
  packets, counted from the geometry before any tile is laid out;
- the bytes of the tile layouts, each tile laid out within what the tiles
  before it left, and with them what the threads of an encode spread over
  an executor will reserve;
- the fewest sizings its layers can take;
- a region of interest's rectangles.

Then:

- **Reusing the last layout (`Laid`).** An encode of the same plan,
  layers and band weights as the last takes that encode's layout as it
  is, counted as it was: the tiles' layouts, packets and tile-parts, the
  bands as they were made, and its code-blocks new. The copy of the bands
  kept for that is counted with the layouts, and kept only where it fits
  with them and the threads' reserve.
- A lossless normal map's estimates follow it, on the tiles it laid out.
- The allocator then counts every sizing of a layer against the same
  allowance as it runs.
- A region's rectangles are marked through a table of how many cover
  each sample, summed in one pass. So a mask costs the samples and the
  rectangles, and not their product.
- The planes, the transform's and a resize's buffers, the masks and the
  layouts are reserved before they are filled, and fail with
  `Error::OutOfMemory` where the system refuses them. So are the
  magnitudes of a tile's largest code-block, for each thread that codes
  blocks, and each thread's own working memory of the transform.

### What threads reserve

Those last two are counted as well (`count_threads` in `mod.rs`), for
each thread past the first, against the allowance the tile layouts have:
16 bytes for each sample of the image, plus 64 MiB.

- A thread that codes blocks counts the magnitudes of the largest
  code-block of any tile: 4 bytes a sample, and 12 where a component is
  past 16 bits or under a region of interest and is quantised in 64 bits
  as well.
- A thread that transforms counts the transform's working memory, the
  most a component takes of it in each sample type: about a quarter as
  many samples again as the component has, two rings of its rows and its
  longest row's halves (`forward::working_samples`).
- The threads are the jobs the executor's threads give the tiles, the
  most any tile is given, since a thread keeps what it reserved from tile
  to tile.
- The caller's thread counts nothing, as on one thread before, so that
  no encode one thread took is refused on one thread.
- An encode whose layouts come near the allowance is refused on many
  threads where few are taken, before it reads a sample.
- What a thread holds beyond the two is not counted: a block's context
  words and its codeword, which grow as one thread's do.

Under the preset, by the count:

| Image | Layouts | Sixteen threads add | Allowed |
|---|---|---|---|
| a megapixel texture of three components | 0.07 MiB | about 2.3 MiB | 112 MiB |
| a photograph of 6400 by 4000 | 1.7 MiB | about 50 MiB | 1.2 GiB |

Fifteen threads' magnitudes are a quarter of a megabyte of each; the rest
is two threads' working memory.

### Preparation

- Preparation resizes colour in linear light, using sRGB lookup tables
  that match the formula exactly.
- It renormalises normal vectors, and averages packed data without
  colour conversion.
- An image a JP2 palette looks up a component of holds indices, and is
  resized by nearest pixels instead, each pixel a copy of the image's
  pixel nearest it.
- Transparent fill propagates colour through a pyramid, interpolating
  bilinearly for lossy output and using the parent colour for lossless
  output. Components a JP2 palette looks up are copied instead, from the
  pixel with alpha each level of the pyramid picks.

### The forward wavelet

The forward wavelet transforms each component in place, columns then
rows of the current LL band, with low-pass and high-pass halves as in
decoding. A level is one pass down its rows, through a ring of eight, a
row taken along as soon as it is done down its column (`forward.rs`).

**Streaming large tiles (`forward::stream`).** A component of an
interleaved tile of 2^19 samples or more is transformed as it is read
in:

- Each row goes from the pixels, level shifted and through the colour
  transform, straight into the first level's ring.
- Every level runs in the one pass down the rows, each taking its turn on
  a row as soon as the level before it sends one: the low-pass half of
  each of that level's low-pass rows.
- The plane is then written once, each sample with its band's
  coefficient, and no level's low-pass band but the last is written to it
  or read back.
- On one thread the components go down their rows together, so that each
  pixel is read once, the colour transform's three components from it at
  once. Spread over threads, each component's thread reads the pixels for
  its own.

On a smaller tile, the stream's work for each tile and each turn
outweighs the passes it saves: 32 to 128 samples a side took up to 5%
longer streamed. So its components are read into their planes, together,
each pixel once, and transformed there a level at a time, as planar
components are.

**Sample types.** The 9/7 uses `f32` for components up to 16 bits and
`f64` above that. Coarse-band steps can be only a few hundredths of a
code value, too fine for 16-bit fixed point. K and 1/K are folded into
band quantisation.

### Lossless normal maps

Lossless normal maps use the reversible colour transform when estimated
bits favour it.

- If the estimates differ by no more than 5%, or the image has at most
  64x64 samples, both versions are encoded and the smaller is kept.
- If transformed coefficients exceed the codestream's bit-plane range,
  the encoder disables that colour transform.

### Quantisation

Quantisation divides by the base step over the square root of each
band's energy gain. The step is fine enough for layer truncation to
determine the rate. Six fraction bits support distortion estimates.
ORing magnitudes gives the block's bit-plane count.

### Tier-1: Part 1 code-blocks

Tier-1 keeps a block as the specialised decoder does: in maps of 64
bits, a word for each 16 columns of a stripe, in the order a pass scans
them. The maps hold the samples significant, their signs, those refined,
those the plane's significance propagation pass visited, the plane's
bits, and the samples the block has. The samples are put in the order of
the scan once a block.

**Listing decisions.** A pass lists its decisions, a byte each, before
the arithmetic encoder codes them.

- For each word, which of its 64 samples the pass codes, and the context
  each is coded in, are worked out in the maps all at once: a zero coding
  context from the counts of a sample's significant neighbours, a sign
  context from the four nearest and their signs. Each neighbour is taken
  as the pass leaves it where it comes before the sample, and as the pass
  found it after.
- They are made bytes in a vector, and the bytes of the samples coded are
  closed up onto the list by a compress.
- Which samples a significance propagation pass makes significant is a
  fixed point over the word. A cleanup pass makes significant every
  sample it codes with its bit set.
- A significance propagation pass finds which samples have a significant
  neighbour four words of a stripe at a time, in a vector (two for blocks
  of one or two words a stripe), from the maps as they stand at the
  first. Of the samples it makes significant after that, a word's
  neighbours are the word before's, which reach its first column alone.

**Error sums.** A figure a pass sums for the squared error it removes is
twice a coefficient's value below the plane and a half. The values alone
run on in a vector's lanes to the pass's end, one 32-bit sum a lane
where they fit, and the doubling and the halves are added there.

**The MQ encoder.**

- The encoder's contexts hold Qe beside their state, as the decoder's
  do.
- A decision is coded with no branch on the symbol, on the exchange of
  the sub-intervals or on renormalisation. The one branch is on whether
  the shift fills the byte in hand.
- Each kind of pass is a function of its own, with the encoder's
  registers in a local.
- A cleanup pass's columns with nothing significant in or around them,
  and no bit of the plane, each code one run-length decision of 0. The
  list holds a run of them as one byte, and as many of a run's decisions
  as cannot renormalise are one step of the arithmetic encoder.

**Pass lengths.** MQ register snapshots after each pass determine the
shortest byte prefix that decodes all passes through that point,
including the decoder's synthetic 1 bits beyond the prefix. Nearly every
pass's prefix ends past the byte the encoder held. One that ends at or
before it needs the interval to hold the one multiple of the last output
byte's unit it can, which one pass in 64 or fewer finds, and the bytes
below the byte held all but full. So the lengths there are only tried
then, and only as far down as the bytes allow.

### Tier-1: HT code-blocks

An HT code-block (`ht.rs`, T.814 Annex F) is coded as an HT set for each
bit-plane it could be cut at: the cleanup pass down to that plane, and
the two refinement passes of the plane below.

- A set codes the block over again, rather than adding to the set before
  it.
- The cuts are Part 1's, a pass apart, and each removes the squared
  error Part 1's pass of the same place removes. So the allocation runs
  on them unchanged.
- What a cut costs is its own set's bytes, and a cut that takes as many
  bytes as a later one is given no gain.
- The packet writer then writes the set the layer's threshold picks: the
  bit-planes above its cleanup pass as zero bit-planes, its cleanup
  segment, and what the cut keeps of its refinement segment.
- An encode whose layers end in one of every pass codes one set of each
  block alone ([below](#every-pass-ht-encodes)).

#### The fast HT coder

A block of 32-bit magnitudes, at most 64 samples a side and 30 bits deep
with its fraction bits, is coded by the passes of `ht/fast.rs`. They put
into the packers what the others put, bit for bit.

- **Bit packing.** A packer stuffs a bit after some bytes, and so takes
  its bits a byte at a time at best. These passes put theirs one after
  another into a word and from there into bytes, with nothing stuffed,
  and stuff them into the packer when the pass is over, seven bytes at a
  time where none is one a bit follows.
- **The cleanup pass** takes a row of quads in three steps, so that none
  waits on what another keeps:
  1. It makes the row ready sixteen samples at once: each sample's
     exponent and the value it is coded as, each quad's bound and its
     residual over the predictor; and for the whole row, as words of four
     bits a quad, which samples are significant, which reach the bound
     where it lies above the predictor, and the quads' contexts.
  2. The quads are then coded one by one: a codeword looked up, and a
     pair's codewords and residuals put into the VLC bit-stream together.
     Their MEL symbols go into a word that the MEL coder takes when the
     row is done. A run of quads with nothing in or around them is so many
     symbols of zero, passed over without a branch on it.
  3. Last, the bits each sample has in the MagSgn bit-stream, and its
     value below them, are made sixteen samples at once and put a quad at
     a time.
- **The MEL coder** codes a row's word with its state in locals and its
  bytes in an array of its own, put on its `Vec` when the word is done. A
  push onto the `Vec`, which may grow it, kept the state in memory, read
  and written for every symbol.
- **The two refinement passes** read no sample: significance, the
  plane's bits and the signs are words of bits a row.
  - The significance propagation pass goes down a stripe's columns one
    after another, and a sample it finds gives a neighbour to the one
    under it and to the three beside it in the next column. Which samples
    it comes to code is worked out for the stripe's four rows as words,
    every column at once, over again until no more are found. The
    stripe's bits are then turned column by column, sixteen columns to a
    word, and put a group of four columns at a time: the group's coded
    samples' and the signs of those found.
  - The magnitude refinement pass puts its bits the same way.
- **Error sums.** The squared error a cleanup pass leaves is summed in
  integers, sixteen samples at once. The square of twice a sample's
  distance from what it decodes to is a whole number, so the sum is the
  same whatever order it is summed in. What a refinement pass removes
  takes no square: every sample the significance propagation pass finds
  decodes to one value, and a refined sample's distances before and after
  differ by its plane's bit alone. So the samples' bits summed, and how
  many they are, give the same whole number.

#### Coding fewer HT sets

A layer takes one set of a block, so the sets above and below it are
wasted work.

**Estimating (`ht::sketch`).** Where every layer has a size, a first
sweep estimates each block's sets from its magnitudes alone: a set's
bytes from the bit lengths of each quad's widest magnitude, and its error
from the magnitudes each plane leaves insignificant.

- Both are sums by bit length, taken two rows of sixteen samples at a
  time.
- Their bit lengths come from the exponent of each magnitude as a float,
  with each bit that has a one above it cleared, so that none rounds up.
  Each quad's widest and their squares come at once.
- Then, for each bit length the block has, the samples of it are counted,
  and their quads' widest and squares added to its sums under a mask.
- The estimates tell the threshold the last layer will come to.

**Coding on trust (`window`).** One tile's blocks are then each coded as
one set: the set a layer at that threshold takes of the block's estimated
ones, or the set before it where its slope lies within three eighths of
an octave of the threshold. That is how far an estimate's slopes run
above those of the sets as coded.

- A set's two refinement passes take its block as far as the next set's
  cleanup pass would, in a few more bytes. So the allocation still has
  three cuts of each block to choose among, and the set before a doubtful
  choice loses less than the choice does where it was wrong.
- Those two passes are a third and more of a block's coding, and take
  the block towards the next set. So a set is coded with them where it is
  the one before a doubtful choice, where the next set's estimated slope
  lies within the same three eighths of an octave below the threshold, or
  where the block's estimate ends with the set, as it does where a
  quality cap cuts it. Otherwise it is coded as its cleanup pass alone.
- The trust costs what the estimate gets wrong, some tenths of a decibel
  against coding every set
  ([performance.md](performance.md#three-textures-coded-alone)), and the
  encoder takes that for the sets it does not code.

**When the estimate is far out (`Skip::held`).** The encoder does not
take an estimate that is far out. The sets chosen then take more than
the size, a block coded as one set has no shorter one to fall back to,
and the allocation's threshold rises until whole blocks go: by several
decibels where it was tried.

- So where the allocation comes to a threshold more than an octave above
  the one expected, the blocks are coded again, every set of each.
- The threshold is the one the last layer's passes were chosen at
  (`Done::last`). Over several layers of one set to a block, that is the
  last layer's as it is allocated first, its own after that being of
  whole blocks.
- Slope targets give the threshold itself, and their blocks are coded as
  one set with nothing to hold it against.
- The tiles of several are each estimated against a share of the size
  and allocated together, or written one by one with no second look.
  Their blocks are coded over each set whose estimated slope lies from
  two octaves above the expected threshold to one and a half below.

#### Every-pass HT encodes

Where the estimates say the size takes every pass of every block, there
is no threshold to code near. A layer that takes every pass takes each
block's cut of least error, written as one set: a reversible block's last
set, exact at plane 0, and an irreversible block's set and refinement
passes that leave the least error (`ht::Coder::code`, given `whole`).

- One tile is then coded as an encode with no size is, each block so, or
  under a quality cap as the last set its estimate has above the cap,
  where the cap ends its passes.
- The allocation says whether the size did take every pass. Where it did
  not, the blocks are coded again, over every set.
- With no cap the codestream is then the one no size gives, or over
  several layers the one a last layer of every pass gives.

**The cut of least error.** An irreversible block's last set is not its
cut of least error where the image was decoded from a JPEG 2000
codestream.

- Its coefficients lie where that codestream's last passes left them, in
  the middle of what a bit-plane leaves open. A set that stops at that
  plane, or a refinement pass of one above it, decodes to them nearly
  exactly, in fewer bytes than the sets below it, which put every
  coefficient half a step from them.
- Written as its last set alone, every pass of such an image decoded up
  to 12.8 dB below the same encode in Part 1 code-blocks: one of them
  55.3 dB in 287,091 bytes, where the cut of least error gives 67.5 dB in
  171,278.
- Every pass of an HT block now ends where a Part 1 block's does, at its
  hull's last point. Over a quarter of the Second Life sample, every-pass
  encodes in the two block styles decode to the same PSNR on every
  texture.

**Finding the cut (`ht::fast::gains`).** The cut is found without coding
the sets that are not written.

- What each pass removes is a whole number summed over the samples it
  codes, and which those are follows from the magnitudes:
  - a cleanup pass finds significant the samples at its plane or above;
  - the significance propagation pass at the plane below finds some of
    those with that plane's bit, worked out on words of bits as the pass
    works them out;
  - the cleanup pass at that plane finds the rest, each removing what a
    sample the propagation pass found removes.
- So the error each cleanup pass leaves follows from the one before. One
  sweep a plane, over the rows with a sample at it or above, gives the
  samples with the plane's bit, and the sums of those newly significant
  and of what a refinement pass at the plane reads.
- Those are the numbers coding every set sums, made `f64` and added in
  its order. So the cut is the one coding every set chooses, ties and
  all, and only its set is coded, with no error measured.
- A block whose coding a slope may stop before its last set, which reads
  the sets' lengths, is still coded set by set.
- An every-pass HT lossy encode so takes 0.43 to 0.61 of the time coding
  every set took (one thread, AVX-512 and AVX2), about one and a half
  times what coding the last set alone took before the fix. The preset's
  HT lossy encodes take 0.66 to 0.84.

#### HT sets over several layers

Over several layers (`alloc.rs`, `HtSets`), a block is written with one
set, whole, in one layer, unless asked otherwise.

1. The last layer is allocated first, as though alone, at the lowest
   threshold any layer's target gives, since no layer takes back what one
   before it took (every pass where any layer takes every pass).
2. Each layer then takes of a block what that leaves it, where it is
   worth all its bytes, or nothing.
3. Every block's zero bit-planes are then known before a packet is
   written, which a precinct's tag tree needs.

Asked for several sets, a later layer adds the refinement passes a
block's set lacks, or sends another set whole, after passes of no bytes
for those between. A block's first packet gives the sets its own skips as
placeholder passes, since its tag tree cannot wait to learn them.

`write.rs` declares the codestream:

- bit 14 of Rsiz;
- a CAP marker segment whose Ccap15 says which of T.814 clause 8's sets
  it is in, and bounds its magnitudes;
- under a profile, a CPF marker segment that names it as the profile of
  the Part 1 codestream this one corresponds to.

### Encoding on threads

An encode made through `Encoder::parallel_in` spreads each tile over an
executor's threads in two steps, each a set of jobs of its own, and gives
the bytes it gives on one thread.

- No job waits for another: each takes the next piece of work none has
  taken. So the jobs run at once, in turn or in any order, and one run
  alone does it all.
- A step with little to do takes fewer threads, or the caller's with no
  job made.

The two steps:

1. **The transform.** Each component is transformed by a thread of its
   own, where it has 2^17 samples, with working memory of its own: about
   a quarter as many samples again as the component has, two rings of its
   rows and its longest row's halves, for each thread, where one thread
   has one component's. More threads than components gain nothing more
   here.
   - A component of an interleaved tile of 2^19 samples or more is read
     in by the thread that transforms it, in the same pass
     (`samples.rs`). Smaller tiles and planar components are read in on
     the caller's thread before.
   - A level is one pass down its rows through a ring of eight, each
     lifting step taking a row as soon as the rows either side have had
     the step before. A high-pass row waits only until its place below is
     read (`forward.rs`). So the steps find their rows in the cache: the
     three components of a photograph of 3500 by 2630 took 9.3 ms on
     three threads (commit 9704440).
   - When each step passed over the whole level, as the transform did
     before commit cfbf1a7, it was bound by memory, and components past
     what a cache holds gained nothing from threads of their own.
2. **The code-blocks** are quantised and coded on a thread for each 2^14
   samples (`blocks.rs`).

**Staged, then committed.** What a block is coded to turns on the blocks
before it, in two ways:

- its codeword, hull and lengths follow theirs in the tile's lists;
- where the last layer's size bounds the passes coded, the bound on that
  layer's threshold is raised from the hulls of the blocks so far, every
  sixteen blocks, and a block's coding stops a bit-plane after its slope
  falls an octave below the bound.

So a block is *staged* and then *committed*.

- A job stages blocks, a few at a time, into buffers of its own: it
  quantises and codes each under the bound as it stands.
- It then hands them over. Whichever job holds the tile's lock commits,
  in the blocks' order, every block that those before it no longer keep
  waiting: it appends the block to the lists, counts its hull, and raises
  the bound.
- On one thread a block is staged and committed at once, through the
  same two functions.

**Staging again.** A block staged ahead of the blocks before it may have
been coded under a lower bound than it was due, and so past the plane
where its own bound would have stopped it.

- Both block coders report the least slope they coded past. Under any
  stopping slope up to it they make the same bytes, since they would stop
  nowhere sooner, and under any above it they stop sooner.
- A block is held to the bound it was due when that is known, and staged
  again only where that bound would have stopped it sooner. It is then
  first in line, under a bound that can no longer move before it is
  committed.
- The bound moves once in sixteen blocks, often by a sixteenth of an
  octave, and few blocks have a plane's slope in so narrow a band. Of 42
  Second Life textures and three photographs under the preset, four or
  five had any block staged again: a block in 1,000 to 4,000 over them
  all. The one with most, a dense texture of 512 by 512, had 12 of its
  210 on two threads and 53 on sixteen.
- The sweep that estimates a tile's HT sets, and the one that counts
  bit-planes for a tile allocated alone, go through the same line with
  nothing to hold a block to.
- The first block to fail, in the blocks' order, gives the encode its
  error, as on one thread.

**What stays on the caller's thread:** resizing and the fill under alpha,
the layers' allocation, the writing of packets and markers, the rows of
planar components, and the sweep that measures a region of interest's
shift. On sixteen threads the allocation is a fifth to a third of an
encode under the preset; the code-blocks are two fifths to a half of a
texture's, and the wavelet half of a photograph's.

### Bypass and termination

Selective arithmetic coding bypass is a code-block style like the others
(`BlockStyle::BYPASS`, through `block_style`), off in the upload preset.
`unstable-measure` adds only a toggle for it, `bypass`.

- In D.6's default termination pattern, the first ten passes share an MQ
  segment. Later significance-propagation and refinement pairs share raw
  segments, and each cleanup pass has an MQ segment.
- Each segment is terminated, and each packet contribution supplies the
  lengths for the segments it reaches.
- TERMALL instead terminates every pass.
- Predictable termination retains its complete termination bytes.

### Distortion and hulls

- Passes record the exact squared-error reduction for midpoint
  reconstruction. After the square terms cancel, this is linear in the
  coefficient's fraction below the coded plane. The calculation sums
  fractions and counts decisions.
- A block's distortion-rate hull retains strictly decreasing slopes, as
  16-bit logarithms.
- A lossless block always has a final point, extended to include later
  passes that add no bytes.

### Skipping passes

Pass skipping starts with coarse resolutions.

- A histogram of their hull bytes by slope provides a lower bound on the
  last layer's threshold.
- A block stops after a bit-plane whose slope falls an octave below that
  bound.
- A plane with no error reduction cannot trigger stopping, since
  refinement can add error that lower planes remove.
- The quality cap does not trigger pass skipping either. A whole plane's
  slope cannot establish the slopes of individual passes near the cap.

### Allocation for byte targets

For byte targets, allocation searches layer thresholds that never
increase between layers.

- It sizes the main and tile-part headers, length-marker segments and
  packet headers exactly, including empty packets, by running the tag
  trees and length codes as written.
- A bounded fill then tries each block's next hull point, steepest
  first, retaining points that fit.

**The search.** A search sizes its layer four or five times: its empty
packets; every pass, which it takes where that fits; and then the
threshold an estimate gives.

- The estimate is the codeword bytes of the hull points whose slopes lie
  above the threshold, from one list of every block's points, sorted by
  counting on their slopes' two bytes. From that it takes the bytes the
  blocks have from the layers before, and adds what the last exact size
  came to beyond its own estimate, its packet headers mostly.
- Those change little near a layer's threshold, so the second or third
  try is mostly the threshold itself. Where the tries stall, the search
  interpolates on log bytes and bisects in turn.
- It stops within its tolerance, or at the lowest threshold that fits.
- The fill sizes the layer up to 64 more times. So a texture's layers are
  sized about 80 times under the preset, and a photograph's 100 to 180.

**Reusing packet sizes.** Most of a sizing's packets come out as they did
at the sizing before.

- A packet is a function of what its blocks take, the layer, its
  precinct's earlier packets and the points the fill forced on its
  blocks. A T.800 code-block takes the same points at every threshold
  between two slopes of its hull.
- So each precinct keeps what its packet came to the last two times it
  was sized, each with the thresholds over which none of its blocks takes
  otherwise. A trial sizing within those takes the bytes kept, and sizes
  nothing of that precinct. Of the blocks a trial sizing goes through, a
  fifth to a third are in precincts sized again.
- A fill's trial sizes its block's precinct again, and that alone, the
  layer's other packets coming to what they came to at its threshold. It
  puts back what was kept where the point is not kept.
- A sizing goes through one list of the precincts of the tiles
  allocated, not tile by tile.
- An HT code-block's sets are chosen by their error as well as their
  slope, so its choice holds over the thresholds both leave
  (`choose_over`). Those bound what a precinct of HT code-blocks keeps.
- A trial sizing works on a copy of its precinct bands' tag trees. They
  are held as one list of nodes, each tree's after the one before
  (`packets::Forest`), made again each allocation in the lists of the
  last. A precinct is made the committed state's again by copying one run
  of nodes, and an encode of more bands than the last makes no tree.
- A sizing that reuses packets is counted against the allocation's steps
  as one that sizes every packet, so the bytes and every refusal are as
  they would be without the reuse.
- **Writing (`Kept`).** With that reuse, the sizing that writes a layer's
  packets once its threshold is chosen was a third to a half of the
  packets an encode sized. It takes each packet whose last trial sizing
  is the one its precinct keeps for that threshold as that sizing wrote
  it: its header bits, its trees and its blocks' states.
- **Empty packets.** An empty packet is the same in every layer and
  changes nothing. So a precinct whose packet in a layer was empty keeps
  what it knows of its empty packets for the next layer, whose search
  first sizes the layer at the threshold the last came to, where every
  packet is empty.

**Overhead.** PLM, PLT, PPM, PPT and packed-header overhead are first
estimated, then measured after allocation. Allocation repeats until the
layers fit the measured overhead.

### The quality cap and alpha

- A quality cap, which a caller sets and no preset has, ends hulls at the
  slope corresponding to the image's unweighted error target, scaled for
  comparison with weighted slopes.
- It leaves an alpha's hulls whole, under any parameters: the second
  component of two or the fourth of four (`prepare::alpha_channel`), by
  the components coded, so an alpha dropped for being opaque leaves none.
- **Why.** The cap is where an error in colour stops being seen, and
  alpha is tested and blended by rather than looked at. So its passes are
  added up to each layer's size, as with no cap.

### Error weights

Error weights combine the quantisation step squared, wavelet synthesis
energy, inverse colour-transform column energy, and visual weight.

- The Second Life preset uses T.800's recommended frequency weights at
  the nearest viewing distance. Other distances, a measured chroma
  weighting, or no visual weighting can be selected. See J.11.4 and
  Tables J.24 and J.25.
- Visual weights apply to distortion rather than quantisation steps, as
  J.11.2 describes.
- All weights use an 8-bit code-value scale, so different component
  precisions share one allocation.

**Strength and alpha's weight.** A weighting is applied at a strength,
the power each weight is raised to (`at_strength` in `mod.rs`), and alpha
has a weight of its own in every band. The preset takes half strength,
which is T.800's weight on a band's squared error where full strength is
that weight squared, and weighs alpha 1.5.

- **Why half strength.** The weights buy how a texture's smaller sizes
  look with its PSNR at full size, all the way from none to full. At full
  strength the preset's colour fell under an OpenJPEG-based viewer's
  uploads in PSNR at 128,000 and 512,000 bytes. With none it fell under
  in SSIMULACRA 2 from 32,000 to 512,000. At a half it is over in both at
  every layer's size.
- **Why 1.5 for alpha.** Alpha at 1 was 0.3 to 1.0 dB under in the
  prefixes a viewer fetches first; 1.5 brings it level, out of what the
  weaker weights give colour. Alpha's exact 0s and 255s in a prefix
  follow no weight.
- The square root is taken exactly, so that the preset's codestreams do
  not turn on a platform's `pow`.

## Transcoding

**In short:** `transcoder/` writes a Part 1 codestream again as an HTJ2K
one (T.814), without the wavelet. What changes is how each code-block is
coded, and the headers and packets that say so.

| Stage | Module | Does |
|---|---|---|
| Find | `transcoder/markers.rs` | the main header's marker segments and every tile-part whose header the data holds, where they lie |
| Read | `tile.rs`, `tier2/` | each tile laid out and its packets read as a decode reads them, every layer the data holds whole kept; `tier2::Scratch::record` notes each packet in the order read, with the tile-part it came from |
| Recode | `transcoder/block.rs`, `tier1/`, `encoder/ht.rs` | each code-block's passes decoded and the HT sets the output's layers take of them coded |
| Packets | `transcoder/packets.rs` | each packet the input had, its header written again, in the tile-part that held it |
| Markers | `transcoder/markers.rs`, `codestream/writer.rs` | the input's headers with Rsiz, CAP, CPF, the code-block style, the layer count and every length written again |
| File | `transcoder.rs`, `encoder/jp2.rs` | for a JP2 file, a JPH file: the JP2 file writer's boxes for the input's header, then the codestream box |

### On threads

`Transcoder::parallel_in` spreads the recoding over an executor's threads
(`transcoder/blocks.rs`), and gives the bytes one thread gives.

- Each code-block of a tile is decoded and coded again alone, from the
  data and the tile's layout, into the lists of the job that took it. A
  job takes up to eight blocks at a time from those left.
- What each block became is then gathered in the blocks' order, so the
  packets written from the lists are the same on any number of threads.
- A tile has a job for each 2^14 samples of code-blocks
  (`SAMPLES_PER_JOB`). One of fewer than twice that stays on the caller's
  thread, as do reading the packet headers and writing the packets and
  marker segments.
- The transcoder keeps a code-block decoder, an HT block coder and their
  buffers for each thread it has run on. What the threads past the first
  reserve counts against `max_decoded_bytes`, as a decode's code-block
  decoders do, and so does what a transcode writes, reserved before it is
  written.

### How Part 1's passes map to HT sets

Part 1's pass `i` of a code-block, counted from the first after its zero
bit-planes, is:

| `i % 3` | Part 1 pass |
|---|---|
| 0 | cleanup |
| 1 | significance propagation |
| 2 | refinement |

HT set `k` is the cleanup pass at `3k`, and the SigProp and MagRef passes
of the plane below at `3k + 1` and `3k + 2`, numbered alike (T.814 Annex
B).

- An HT cleanup pass at a plane codes every bit down to it, which is what
  Part 1's passes up to its own cleanup pass there decoded.
- HT SigProp visits the samples Part 1's significance propagation pass
  visits: those not yet significant with a significant neighbour, a
  sample made significant earlier in the stripe scan counting, and the
  next stripe left out under vertically causal contexts, which the HT
  code-block style keeps (T.814 7.4).
- MagRef refines the samples the refinement pass refines.
- So a decode of an HT set up to pass `3k + r` gives each coefficient
  the bits, and the place in its interval, that Part 1's passes up to the
  same place gave.

**Recoding a block.**

1. Each code-block is decoded to its last pass by the decoder's Tier-1,
   whatever its style. Under `Exact` it is decoded again to each layer
   that ends inside a codeword segment later layers bring more bytes of
   and takes a set of its own. A decoder of that layer reads the
   segment's last symbols before the cut from the 1 bits fed past its end
   (D.4.1), and where an encoder cut it short (D.4.3 leaves the length to
   it) decodes them otherwise than a decoder of every layer.
2. Its magnitudes are held doubled, with the half bit of the last plane
   decoded set. `m & (m - 1)` clears that bit, and `>> 1` leaves the bits
   decoded, sixteen samples at a time in a kernel dispatched to the
   transcoder's instruction set (`block::halved`) for a block of the
   specialised decoder.
3. The encoder's HT coder then codes from them each set the output needs
   (`ht::Coder::code` with `Sets` naming one), with no fraction bits.

Bypass, context reset, termination, predictable termination and
segmentation symbols say only how Part 1's passes were read, and go.

### Placing passes over layers

Three forms place a code-block's passes over the layers (`Layers`):

- `One` puts them all in its precinct's first packet, as one set at the
  block's last cleanup pass, and drops the packets of later layers. COD
  and each POC then say one layer.
- `Kept` keeps every packet with the passes it held, the block taking
  one set at its last cleanup pass (T.814 8.8). The passes of a layer
  before that set are placeholder passes, which hold no bytes. Every
  whole set of them before the block's first packet is counted with its
  zero bit-planes instead, except for the one to three passes that keep
  the block in the packets that held it, as T.803's HTJ2K codestreams
  have them.
- `Exact` keeps every packet too, and gives each layer the set and
  refinement passes its own truncation point lies in: a layer that takes
  a block past the set it has sends another, whole.
  - The passes between are an empty refinement segment and empty sets
    (T.814 B.3 NOTE 2), which a decoder skips to the last set with a
    cleanup pass.
  - Each set is coded from a decode of the layers up to the last that
    takes it. So a layer that ends within a bit-plane's passes, whose set
    a later layer refines, takes the set as the later decodes it. Where a
    short cut makes the two read it otherwise, no one set decodes as both,
    every pass staying in its packet.
  - Where the earlier layer's cut is not the later's, the block is
    decoded to it as well, and the set coded from that decode compared
    with the one taken: its cleanup segment, and its SigProp segment
    where the layer takes it. The HT coder codes those from the bits of
    the passes they hold alone, so the two are alike just where the layer
    decodes as the input's, and `TranscodeReport` counts the blocks where
    they are not.

**Segments.** A contribution's codeword segments end where T.814 B.2
ends them: at a cleanup pass, which takes the placeholder passes before
it into its segment; at a MagRef pass; and with the contribution. A set
whose SigProp pass one layer takes and whose MagRef pass a later one
takes is coded with its MagRef bytes apart (`layered`), so that the
second segment follows the first.

### Packet headers and marker segments

Each packet header is written again from the blocks' contributions: the
tag trees, made with every leaf known since every layer is known, the
pass counts, Lblock, and a length for each segment (B.10).

- SOP numbers the packets written.
- Headers go where each tile's went in the input: inline, into PPM, or,
  for a tile whose input packs them in PPT, into a PPT series in the
  header of each tile-part that holds their packets, wherever the input's
  PPT segments lay. A.7.5 lets them lie in an earlier tile-part's header,
  and one tile pack its headers while another does not.
- PPM, PPT, PLT and PLM are written again from the new headers and
  lengths, each segment ending on a whole header or length (A.7).
- SIZ says Part 15 and no profile, and CAP follows it.
- CPF names the input's profile where the output is its T.814 8.8
  transcoding, `Kept` or `Exact`: Rsiz's, or where Rsiz says 4095 the PRF
  marker segment's. That PRF goes, as T.800 Table A.10 has PRF name a
  profile beside an Rsiz of 4095 alone. A CPF the input carried goes too.
- QCD, QCC, RGN, CRG, COM and the rest are copied.

### The magnitude bound

Ccap15's magnitude bound (T.814 A.3.7) is the least B that holds every
cleanup pass written, to two rules at once:

- A pass is held, as T.803's transcodings count it, by the bit-planes
  from its subband's Mb down to it, S_blk + 1: B of them for the
  reversible wavelet, and B and the subband's decomposition level, 31 at
  most, for the irreversible (`block::bound_planes`).
- Its magnitudes are held to 8.7.3 as printed, which gives the
  irreversible wavelet one bit fewer (`block::bound_bits`), as a strict
  decode reads the bound.

The two differ only where a magnitude of an irreversible subband reaches
the subband's top bit-plane; there the transcode declares the next B.
Where a bound is asked for, a block drops its passes past the last
cleanup pass within both, and the SigProp and MagRef passes after that
cleanup pass stay (T.814 8.8).

### Prefixes

A prefix gives the layers `Codestream::reach` finds whole at full size:
the read keeps them, the packets of later layers go, and COD says as
many.

## Tests

**Unit tests** sit beside their modules, property tests among them:

- Tier-1's specialised decoder against the generic one, and its MQ
  decoder against the reference.
- Both Tier-1 decoders against a code-block encoder written from T.800
  Annexes C and D alone (`tier1/reference.rs`), which shares none of
  their tables or schedule, over every code-block style, cut after every
  pass.
- Both HT decoders against a decoder written from T.814 clause 7 alone
  (`tier1/ht/reference.rs`), with its own copy of Annex C's tables as the
  Recommendation prints them, which a test holds to `tables.rs` entry by
  entry, on the encoder's sets and on random and changed segments.
- The progression walk against B.12's loops.
- The line-based transform against the whole-plane one over random
  geometries, and the 16-bit fixed point against images of noise and
  full-contrast patterns.
- Every vector kernel against its scalar form, at every level the host
  runs.
- Tag trees, and resumable Tier-2 reading.
- Every component's coding parameters against A.6's precedence.

**`crates/pnj2k/tests/`** holds:

| Test | Checks |
|---|---|
| `conformance.rs` | decodes the ISO/IEC 15444-4 streams within ITU-T T.803's limits |
| `jp2_reader.rs` | converts T.803 Annex G's JP2 files to sRGB within its Table G.1 |
| `allocations.rs` | counts a warm decoder's allocations, and holds each decode's peak memory to its limit |
| `parse_memory.rs`, `layout_memory.rs` | hold the memory a parse and a tile's layout take to what the data and the limits allow |
| `transcode.rs` | transcodes each Part 1 stream in every form, and makes T.803's HTJ2K transcodings again at their magnitude bounds |
| `threads.rs` | checks at compile time which types are `Send` and `Sync` |

**The transcoder's unit tests** transcode the encoder's codestreams of
every code-block style, tiling, tile-part split, packed header,
progression change, region of interest and 12-bit depth, and their
prefixes. They decode each against its input: at full quality in every
form, and at every layer count where every layer is kept exact.

**`pnj2k-oracle/tests/`** compares decodes of a corpus of real textures
with OpenJPEG's and those of the decoder in `PNJ2K_REF_DECODE`, at
every discard and at
every prefix. It decodes damaged copies, and checks that an extended
codestream decodes each prefix as one parsed afresh does.

**The encoder's tests** hold:

- each pass's length to the least that decodes it;
- each pass's distortion to what the decoder's reconstruction removes;
- the forward wavelet to the decoder's reference analysis;
- every vector kernel to its scalar form;
- a comment's text through Latin-9 and back;
- every encode of random images to a strict decode at every discard,
  with its layers where they belong.

**Encodes spread over threads** are held to the bytes of one thread:

- over the encoder's property cases and its styles, tiles, regions and
  HT sweeps, with every tile spread however small;
- on executors that run their jobs at once, in turn, backwards, nested,
  twice over and not at all;
- with every block staged before its bound is known, which stages some
  again;
- where a job is refused its memory, by a hook and by a failing
  allocator (`encode_oom.rs`);
- under the preset's digests (`second_life.rs`).

The block coders are held to what they report of the slopes they coded
past. What the threads count is held to what they come to hold, and an
allowance a byte short of it refuses eight threads where it takes one and
two.
