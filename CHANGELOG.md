# Changelog

Notable changes to the pnj2k crates. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `Decoder::decode_rows` (feature `rows`) hands a decode's rows to a
  `RowSink` four at a time as they are made, with the mip levels below
  them: box mips by default, each level the rounded 2x2 mean of the one
  above made from its rows as they come. Most decodes of an image one
  tile across make no image of the decode's size; its documentation lists
  the conditions. With `MipFilter::Wavelet` such a decode makes each level
  the codestream has a resolution for from the lines it passes through,
  with no second decode, and the levels below as 2x2 means.
  `Codestream::mip_size` gives each level's size, rounded down as a GPU's
  mip chain is. Flipped rows are taken, each level flipped, and
  `Mips::coverage` scales each lower level's alpha to bring the share
  passing an alpha test as near level 0's as one scale can.
- `Codestream::reduce_for(width, height)`: the most resolution levels a
  decode can discard and still give an image of at least that size;
  `reduceFor` in JavaScript.
- C API: `pnj2k_transcode_data`, from a file's bytes to the transcoded
  bytes in one call; `pnj2k_codestream_layer_ends`, where each quality
  layer ends; `PNJ2K_INIT`, which starts a struct where it is declared;
  and in `pnj2k_codestream_params`, `weighting_strength`, `alpha_weight`
  and `drop_opaque_alpha`.
- JavaScript bindings, `crates/pnj2k-wasm`, which `cargo xtask wasm`
  builds into an npm package of the codec compiled to WebAssembly with
  SIMD, for browsers, workers, bundlers, Deno and Node. They do what the
  C API does: `decode`, `decodePlanes`, `encode`, `encodeComponents`,
  `resize`, `transcode` and `probe` take option objects, the encoder's
  every parameter and a JP2 header's among them, and return plain
  objects, decoded pixels as a `Uint8ClampedArray` that `ImageData`
  takes, or a `Uint16Array`. A `Codestream` holds a stream's bytes as
  they arrive and decodes from its main header on, extending its parse
  with each chunk, and keeps its memory from file to file; a `Decoder`,
  an `Encoder` and a `Transcoder` keep their own. Errors are
  `Pnj2kError`s with a `code`, and options of the wrong type or range,
  unknown ones included, throw `TypeError` and `RangeError`. Decodes,
  encodes and transcodes give what the native library gives, bit for
  bit. The package holds a decode-only module too, `pnj2k/decode`, which
  leaves the encoder and the transcoder out: 373 KiB over brotli, against
  597 KiB. TypeScript types come with the package, and a CI job builds
  it and runs its Node tests.
- `pnj2k_codestream_parse_again` in `pnj2k-capi`, exposing
  `Codestream::parse_again` so C callers can reuse one `pnj2k_codestream`
  and its kept main header across textures; one-shot `pnj2k_decode` and
  `pnj2k_decode_planes` also reuse a kept small raw codestream on the
  decoder when mode and limits match.
- `Stream`, which parses a file as its bytes arrive. `update` takes the
  file from its first byte, as far as it has come, and says whether it is
  waiting for the main header, holds the header alone, or is parsed;
  `codestream` gives what to decode, and `reset` begins the next file with
  the memory of the last. It makes the calls a program had to choose among
  itself: `parse`, `parse_main_header`, `extend` and `parse_again`.
  `Stream::new` takes the options `parse` does, and `parsed_len` says how
  many of the file's bytes the codestream was parsed from. The JavaScript
  `Codestream` is built on it.
- C API: `pnj2k_stream`, which is `Stream` for C: `pnj2k_stream_new`,
  `_update`, `_codestream`, `_get_state`, `_parsed_len`, `_reset` and
  `_free`. A C program decodes a file as it arrives without choosing among
  `pnj2k_codestream_parse`, `_parse_main_header`, `_extend` and
  `_parse_again` itself. Also `pnj2k_codestream_reduce_for`, which is
  `Codestream::reduce_for`, and `pnj2k_info.ht`, whether the codestream is
  an HTJ2K one.
- `Warning::kind` gives a `WarningKind`, whose `name` stays as it is from
  release to release, and `Warning::offset`, `tile`, `marker` and
  `box_type` give the place a warning names. The C and JavaScript bindings
  take a warning apart with them.
- `Transcoder::set_params`, as `Encoder` has it, keeps the working memory
  from one set of parameters to the next, where a program had to make
  another transcoder. The C and JavaScript transcoders do so now.
- `Reach::layers_by_reduce`, `Markers::bits` and `from_bits`, and
  `Info::ht`.
- `PixelFormat::Rgba8` (C: `PNJ2K_FORMAT_RGBA8`) is taken for images of
  one to three channels, where it was refused: grey is put into red,
  green and blue, and alpha is 255 where there is none. Under the
  conditions `Decoder::decode_into` gives, the channels are
  widened as the decode packs them into the pixels, so a decode into a
  caller's buffer still allocates nothing once warm. `decode_rows` still
  gives the channels the components do.
- `Decoder::timings` (feature `timing`) gives the time the last decode
  spent reading packet headers, decoding code-blocks, in the
  dequantisation and the wavelet, and packing pixels, each summed over
  the decode's threads. The stages are timed inside the decode as it
  enters and leaves each, so a decode that runs them line by line is
  split too; the feature costs every decode about 1%.
- `pnj2k bench` times decodes and encodes of a folder of codestreams, by
  image size and channel count, and of prefixes of them (byte counts,
  shares of each file, or each quality layer's end), pinned to a core
  with the system's own tools, guarded against a disturbed core, and with
  the power plan or CPU governor and the system's load recorded beside
  the figures.
- `Codestream::code_block_style`: the code-block style a tile-component's
  code-blocks are coded with, from the tile's COC and COD marker segments
  and the main header's, as a decode takes it. `Info::code_block_style`
  gives the main header's COD alone, which a tile-part header or a COC
  may override: HT code-blocks where it gives Part 1 ones, or Part 1
  ones where it gives HT.
- `DecodeRequest::parallel`, `Encoder::parallel` and
  `Transcoder::parallel` (feature `parallel`) spread a decode, an encode
  or a transcode over the rayon pool the calling thread is in, or
  rayon's global pool where it is in none, as rayon's own calls do:
  inside `ThreadPool::install`, or in a `par_iter` over many textures,
  they run on that pool. The caller's thread works too.
- The `parallel` feature re-exports rayon as `pnj2k::rayon`, for building
  the pools the executors take from the version pnj2k uses. rayon is a
  public dependency: moving to a new major version of it is a breaking
  release of pnj2k.

### Changed

- **Breaking.** `DecodeRequest::executor`, `Encoder::on` and
  `Transcoder::on` are `parallel_in`, beside the new `parallel`: the
  pair rayon has itself, `rayon::scope` and `ThreadPool::scope`. They
  take the same `Executor` as before, and give the same bytes.
- **Breaking.** `Encoder::encode` and `encode_into` take every kind of
  image: a reference to an `ImageRef`, an `ImageRef16` or a `PlanarImage`
  (`encode::ImageSource`). `encode16`, `encode16_into`,
  `encode_components` and `encode_components_into` are gone, from the
  encoder and from what `Encoder::parallel_in` gives: call `encode` and
  `encode_into` with the same image. A variable that holds a reference is
  passed as it is, `encode(image)`, not `encode(&image)`.
- **Breaking.** `encode::Components` is `encode::PlanarImage`, and
  `encode::ComponentRef` is `encode::PlaneRef`: an image, and a plane of
  it, as `decode::Plane` is of a decode's.
- **Breaking, and not always a compile error.** `Transcoder::transcode_into`
  replaces what its buffer holds, as `Encoder::encode_into` does, where it
  wrote after it, and leaves the buffer empty where it fails. A program
  that wrote several transcodes into one buffer still compiles, and keeps
  only the last.
- **Breaking.** `Transcoder::transcode` gives a `Transcoded`, the bytes
  with their `TranscodeReport`, where it gave the bytes and dropped the
  report: a flaw carried into the output (`Repairs::carried`) went unseen.
- **Breaking.** `Codestream::parse` and `parse_main_header` take a `Mode`,
  `Limits`, or the new `ParseOptions` for both, and `parse_with_limits`
  and `parse_main_header_with_limits` are gone. `parse(&data, mode)` is as
  it was; `parse_with_limits(&data, mode, limits)` is
  `parse(&data, ParseOptions::new().mode(mode).limits(limits))`, or
  `parse(&data, limits)` in lenient mode.
- **Breaking.** `Codestream::min_levels` is `Codestream::max_reduce`: the
  most a decode can discard, as the C API's `pnj2k_info.max_reduce` is
  called. JavaScript's `minLevels` is `maxReduce`.
- **Breaking.** `EncodeParamsBuilder::packet_lengths` is gone: it was
  `Markers::PLT`, and a call of `markers` after it took it away. Write
  `.markers(Markers::PLT)`, with any others, `Markers::SOP | Markers::PLT`.
- `EncodeParamsBuilder::build` refuses what no image could be encoded with,
  which an encode refused before: a resize to no pixels or past 32,768 a
  side, precincts of a sample above the lowest resolution, code-blocks,
  packed packet headers and progression changes the declared profile does
  not allow, and a JP2 palette, mapping or parameterised colour no file can
  hold.
- **Breaking, and not a compile error.** Failures have kinds a caller can
  tell apart. `Error` gains `InvalidImage`, `ExecutorStopped` and
  `Internal`, and some failures move:

  | What failed | Was | Is |
  |---|---|---|
  | an image to encode or resize that is none: no samples, a short buffer or stride, components that do not fit it, a sample outside its precision | `InvalidRequest` or `InvalidParameter` | `InvalidImage` |
  | parameters that ask more memory or work than the image allows, and coded data past a tile-part's 4 GiB | `InvalidParameter`, `InvalidRequest` | `LimitExceeded` |
  | a size to resize to | `InvalidRequest` | `InvalidParameter` |
  | an executor that did not run every job | `InvalidRequest` | `ExecutorStopped` |
  | a check inside the crate | `InvalidRequest` | `Internal` |

  `InvalidRequest` is now a decode's or a transcode's alone. In C the
  first is the new `PNJ2K_INVALID_IMAGE` and the second
  `PNJ2K_LIMIT_EXCEEDED`, where both were `PNJ2K_INVALID_REQUEST`;
  JavaScript's `code` gains `"invalidImage"` and `"internal"`.
- **Breaking, and not a compile error.** A decode refuses an option that
  asks for something other than what it gives, with `InvalidRequest`,
  where it ignored it: `decode_planes` a format and flipped rows, and
  `decode`, `decode_into` and `decoded_shape` floating-point planes. The
  same holds in C and JavaScript. `fixed_point` and `interpolate`, which
  say only how to decode, still do nothing where nothing is decoded that
  way.
- `Codestream::decoded_shape` refuses a `reduce` past the levels of a tile
  the decode would come to, as the decode does, where it gave a shape.
- **Breaking.** C API: `PNJ2K_ENCODE_NO_QUALITY_CAP` is gone. It asked for
  the default since ABI 6. Every constant of the header is now a plain
  number, which generators of other languages' bindings read.
- **Breaking.** `pnj2k encode --no-quality-cap` is gone: it asked for the
  default.
- **Breaking, C API:** ABI 7. `pnj2k_sample_type` names the sample types
  of decoded planes and of components to encode alike:
  `PNJ2K_SAMPLES_U8` 0, `PNJ2K_SAMPLES_U16` 1, `PNJ2K_SAMPLES_I32` 2,
  `PNJ2K_SAMPLES_I64` 3, `PNJ2K_SAMPLES_F32` 4 and `PNJ2K_SAMPLES_F64` 5.
  `pnj2k_source_samples` and its `PNJ2K_SOURCE_` values, which are those of
  the first four, are gone. A program that reads planes is built again
  against the new header; `docs/c-api.md` lists the old values beside the
  new.
- `Codestream::extend` keeps the main header that `parse_again` kept, so
  the next file can take it again after one that came in pieces. An
  extension used to drop it.
- Encodes are faster, with the same bytes. On one thread of a Zen 5
  machine, at AVX-512 and held to AVX2 alike, as a fraction of the time
  they took before:
  - Part 1 under the Second Life preset: 0.96-0.97 on textures of 256 to
    2048 px, 0.93-0.94 on images of 32 to 128 px and on photographs;
    lossless 0.93-0.99; with precincts 0.85-0.93; on 64x64 tiles
    0.69-0.89.
  - HT under the preset, against the encoder with the fix below:
    0.62-0.67 on textures and photographs, 0.77 on images of 32 to 128
    px; with every pass kept 0.42-0.55; lossless 0.89-0.99.
  - On 4 and 16 threads, 0.64-0.96 on 1024 px textures and photographs.

  The Part 1 block coder finds a significance pass's neighbours four
  words at a time, sums a pass's error in vectors to the pass's end, and
  tries pass lengths below the byte in hand only where one can fit. The
  HT block coder finds a whole block's cut of least error from its
  magnitudes and codes that set alone, tallies magnitudes in vectors and
  keeps the MEL coder's state in registers. The rate allocation sizes
  packets with fewer bit writes, holds its tag trees as one list, sizes
  only the precinct a fill's trial changes, writes a layer's packets as
  its last trial sized them, keeps its lists from encode to encode, and
  takes the last encode's layout where an encode's plan is the same
  (counted with the layouts against what an image allows, and not kept
  where it does not fit). Tiles of 2^19 samples or more are transformed
  straight from their pixels, every wavelet level in one pass.
- Transcodes of textures take 0.99 of the time at AVX-512, with the same
  bytes: the magnitudes handed to the HT coder are halved in a kernel
  dispatched to the machine's instruction set. Transcodes of images of
  32 to 128 px, and at AVX2, take the time they did.
- Decoder output changes for truncated data: a decode of a prefix, or of
  a tile whose last packet its tile-part cuts short as T.800 B.11
  allows, now takes the passes of the code-block contribution the cut
  leaves short that its bytes decide alone, where it dropped that
  contribution whole. Without termination on every pass a contribution's
  passes are one codeword with no boundary a decoder could find, so each
  is decoded in turn, up to the first whose decisions may have taken
  into the arithmetic decoder's code register a bit past the bytes the
  data holds: the passes kept, and every pass before them, are those the
  whole codestream gives, bit for bit, and a longer prefix never keeps
  fewer, but where it brings a later tile-part of the cut packet's tile,
  which makes the cut damage. On 472 Second Life textures at the
  viewer's prefixes, against the whole file's decode, PSNR at 600 bytes
  rises from 14.97 to 16.03 dB at full size and from 16.29 to 17.78 dB
  with five levels discarded, and at 2400 bytes by 0.1 to 0.4 dB. Of
  10,386 prefix decodes, from 600 bytes up four times as much each step,
  4,657 come closer to the whole file's decode and 113 lie further from
  it, 8 by more than 1 dB, where part of a level's detail lands before
  the rest (see **Quality as bytes arrive** in `docs/behaviour.md`). On
  one thread of a Zen 5 machine, a prefix decode that the change reaches
  takes 1.02 times as long at full size, 1.04 to 1.07 with two levels
  discarded and 1.08 to 1.28 with four (the most at 600 bytes, of 10
  us): the cut block's passes are decoded where they were dropped. Whole
  files take the time they did. A transcode codes the passes kept again,
  so that its output still decodes as its input does. An HT code-block's
  cut contribution, and one of raw passes under selective arithmetic
  coding bypass, are still dropped whole. Whole codestreams decode as
  before but for a tile B.11 cuts short.
- Decoder output changes for pixels shallower than a lossy component, a
  10- or 12-bit lossy image decoded to 8-bit pixels or a 20-bit one to
  16-bit: each sample is now rounded once, from the 9/7's floating point
  to the pixels' depth. It was rounded to the component's depth first
  and that whole number then scaled, which put a sample a step off where
  the first rounding crossed a half of the pixels' step: one sample in
  16 of a 10-bit image in 8 bits, one in 64 of a 12-bit one, where their
  fractions are spread evenly. Samples that an interpolating upsampling
  blends round once too, lossless ones among them, and a colour
  conversion to sRGB of such components starts from their unrounded
  samples. A 16-bit component in 8-bit pixels that no upsampling blends
  gives what it did, from its plane of integers: every half of an 8-bit
  step lies halfway between two 16-bit values, which rounding to 16 bits
  first never crosses. So do pixels as deep as their components or
  deeper, `decode_planes`, lossless components that are not blended, and
  whole samples of those that are. A component that rounds once is
  decoded into a plane of floating point where it took one of integers,
  of the same size to 16 bits and twice it past 16, which the pixels are
  narrowed from by one multiply in `f64` a sample, but for a whole one
  past 31 bits, scaled in integers as before; and the 9/7's lines go
  into planes of `f32` in `f32` arithmetic, with the same bits. On one
  thread of a Zen 5 machine, a lossy 12-bit RGB image of 2048x1556
  decodes into 8-bit pixels in 0.94 of the time it took, and a 10-bit
  grey one of 1800x1800 in 0.97; lossless ones, and lossy ones into
  16-bit pixels, take the time they did.

### Fixed

- A lenient transcode repairs the headers of a file of more than 256
  distinct warnings, where it copied them as though they were sound. A
  parse keeps the first 256 and drops the rest, and the transcoder looked
  for damage among those kept: 256 spare boxes before the codestream of a
  JP2 file hid every warning after them. The transcode then panicked on a
  TLM marker segment too short for its Stlm, refused a codestream with a
  marker segment of a wrong length or of HT code-blocks it did not
  declare, or wrote one that does not conform or decodes to other samples.
- C API: a plane of `pnj2k_decode_planes` whose fields were copied into a
  `pnj2k_component_source` was encoded as another picture, with success:
  the two numbered the types of their samples apart, so that the plane's
  `int32_t` was read as `uint8_t`. They now share one enumeration (see
  ABI 7 above), and `pnj2k_encode_components` refuses the floating-point
  types by name.
- A lenient transcode of a code-block under a region-of-interest shift
  past Mb, whose background bits from 2^Mb a decode cuts, could decode
  otherwise than its input where the cut left only coefficients a
  SigProp pass had made significant: their significant neighbours were
  gone, and the block's HT SigProp pass, which reaches no sample without
  one, coded nothing. Where every coefficient the cut leaves was decoded
  to one bit-plane, the block is now coded in a cleanup pass there.
  Where they were decoded to two, a SigProp pass's beside earlier ones,
  no conforming HT set may code them: such a block is now coded as it
  was, its bits from 2^Mb carried for a decode of the output to cut as
  one of the input does, which a strict decode refuses, and the report
  says so with `Repairs::BACKGROUND_BITS` (C API
  `PNJ2K_TRANSCODE_BACKGROUND_BITS`, bit 13). Each such block is found
  by decoding the HT set its passes give and comparing it with the cut
  coefficients. A shift past 37, which the output lowers, leaves no room
  for carried bits at or above the lower shift: such a block is coded
  cut, as before. The transcode fuzz target found the first case in a
  damaged codestream.
- A transcode that keeps its input's layers, of a codestream whose PRF
  marker segment names a profile in three words or more, wrote a CPF
  marker segment naming another: that of the first two words. It writes
  none, as for any profile whose number passes 65,534.
- `Report::header_bytes`, behind the `unstable-measure` feature, counted
  the main header twice under `TileAllocation::PerTile` with more than one
  tile. The codestreams are as they were.
- An HT encode that keeps every pass of an irreversible code-block (one
  layer of every pass, a last layer of every pass, or a size the estimate
  finds takes every pass) wrote the block's last HT set, which leaves
  each coefficient at the middle of its step. Where an image was decoded
  from an earlier encode, its coefficients lie nearer the middles of a
  plane above, and the last set decoded up to 12.8 dB below the same
  encode in Part 1 code-blocks, in more bytes. Such a block is now
  written as its cut of least error, as a Part 1 block is. The cut is
  found from the block's magnitudes and only that set is coded: with the
  changes above, an HT lossy encode that keeps every pass takes 1.03 to
  1.39 times as long as in 0.3.0 (photographs to textures, one thread),
  and the preset's HT lossy encodes 0.89 to 1.09 times. Reversible
  blocks are unchanged.
- The report of a transcode that passes a prefix of an HTJ2K codestream or
  JPH file through gave every layer its headers declare as held whole. Its
  `layers_held` (`layersHeld` in JavaScript) now counts those the prefix
  holds, 0 where it holds none; `layers` stays the headers' count, and the
  output the input's bytes. The command-line tool says how many of the
  layers it copied a prefix holds whole.
- A transcode of a prefix whose tiles have layers of their own kept no more
  of any tile than the fewest layers a tile has, though the prefix held
  more whole: of three tiles of three layers beside a tile of one, without
  the EOC marker alone, it kept one layer. A tile that holds all of its own
  layers no longer bounds the others.
- C API: a program that unloaded the library straight after freeing a pool,
  or a decoder, an encoder or a transcoder that had spread its work over
  threads, could crash: the threads were still ending. The `_free` functions
  now wait for the threads kept. Without the `parallel` feature each call
  waits for the threads it starts, which adds about 10% to a decode of
  256x256 on 4 threads and 3 to 4% to one of 512x512.

## [0.3.0] - 2026-12-06

### Packaging

- `pnj2k`, `pnj2k-capi` and `pnj2k-cli` are published on crates.io, each
  with the licence texts and the repository's address.
  `cargo install pnj2k-cli` installs the command-line tool, and the
  READMEs name the crates.io releases where they named a checkout or a
  tag.

## [0.2.0] - 2026-12-06

The first release.

The crate root holds what a decode or an encode begins with: `Decoder`,
`DecodeRequest`, `Encoder`, `EncodeParams`, `ImageRef`, `Codestream`,
`Info`, `Component`, `Comment`, `Progression`, `probe`, `Error`,
`Warning`, `Mode` and `Limits`. The other items named below are in four
modules: `decode`, what a decode gives and the executors it runs on;
`encode`, an encode's parameters, its images beyond 8-bit pixels and the
same executors; `transcode`, the transcoder from Part 1 to HTJ2K and the
same executors; and `jp2`, the metadata of JP2 and JPH files as read and
as written.

### Decoder

- `probe`, `Codestream`, `Decoder` and `DecodeRequest` decode Part 1
  codestreams and JP2 files to interleaved 8- or 16-bit pixels (`Image`
  or the caller's buffer through `ImageMut`) or component planes (`Planes`).
  Requests select reduced resolution, a layer limit, a component range
  and flipped rows. Decoding supports cancellation.
- The 9/7 wavelet of components of up to 8 bits in 16-bit fixed point, a
  decode's default: faster than floating point, within about a code
  value of it for an image that decodes within its components' range,
  and within ITU-T T.803's class 1 limits on its test codestreams as
  floating point is. Its sums saturate, so that an area a truncated or
  damaged codestream decodes to far outside a component's range keeps
  its end of the range; samples beside such an area may lie tens of
  code values from floating point's.
  `DecodeRequest::fixed_point(false)` asks for floating point, as do
  `PNJ2K_FLOATING_POINT` in C and `pnj2k decode --floating-point`; the
  compliance statement's other claims are made with it.
  An image's alpha, the second component of two or the fourth of four,
  runs in floating point either way: over a flat area fixed point's error
  is alike from sample to sample, and it turned much of a transparent
  area's 0 into 1 and of an opaque area's 255 into 254. So do a
  component a decode synthesises no level of, its lowest resolution
  alone, and a decode to an image of 32 by 32 pixels or fewer, which
  floating point decodes no slower: fixed point put up to three of their
  samples in a hundred a code value from floating point's. And so does a
  component whose packets, once read, hold data fine enough for fixed
  point's own rounding to count: an estimated quantisation error under
  about two code values RMS. Whole near-lossless textures, which fixed
  point decoded up to 7.7 dB below floating point and OpenJPEG, and flat
  colours, a sixth of which it put a code value off, decode as floating
  point does. So do prefixes, and decodes of fewer layers than the
  codestream has, whose data is that fine, as a texture's later prefixes
  are, where in fixed point up to a sixth of them came out more than
  0.05 dB below OpenJPEG; a texture's first bytes, whose data is coarser,
  keep fixed point. A decode's memory budget counts such a component at
  floating point's size.
- The 5/3 wavelet and reversible colour transform in 16-bit integers,
  which components of up to 8 bits with at most 14 bit-planes take,
  saturate: coefficients a codestream gives that no image does can take a
  step past 16 bits, and such a sample then clamps to the end of the
  range the 32-bit path takes it to. A decode whose steps fit 16 bits,
  every lossless decode of an image, is exact as before.
- `Codestream::decoded_shape`, giving a `DecodedShape`: the pixel format
  and size a decode gives, from the headers alone.
- `Codestream::parse_main_header` and `parse_main_header_with_limits`
  (`pnj2k_codestream_parse_main_header` in C): the main header a stream's
  first bytes hold, read alone as a codestream of no tile-part, which
  decodes to mid-grey with `Warning::Truncated` at the image's size and in
  its format, for any request. `parse` refuses such a prefix as
  `Error::Truncated` until the SOT marker that ends the main header comes,
  since a longer one may hold more of its segments; before that refusal
  it parsed, and decoded so. `Codestream::markers` of such a codestream
  reads the main header alone again, as it was parsed.
- `probe_with_limits`, a probe under the `Limits` a parse is given
  (`pnj2k_probe_with_limits` in C).
- `Info` gives the main header's whole coding style (COD, T.800 A.6.1):
  beside the levels, layers, progression, wavelet, colour transform and
  code-block size, `code_block_style`, the flags of T.800 Table A.19 and
  T.814 Tables A.3 and A.4, HT code-blocks among them; `precincts()`,
  each resolution's precinct exponents where COD gives them; and `sop`
  and `eph`. A probe and a parse read them alike; a COC marker segment,
  or a tile-part header's COD or COC, changes none of them. Not in the C
  API's `pnj2k_info`.
- `DecodeRequest::region`: a rectangle of the image decoded alone, its
  samples those of a whole decode, reading only the tiles it touches and
  decoding only the code-blocks and transform samples it needs.
- `DecodeRequest::srgb` converts JP2 colour to sRGB and grey to sRGB
  greyscale, as tested by ITU-T T.803 Annex G. It supports sYCC and
  restricted ICC profiles read by the crate. Three-component matrix-based
  input and display profiles convert through XYZ D50, Bradford adaptation
  to D65, and sRGB. Monochrome profiles map grey to luminance, then apply
  the sRGB curve. A profile that also holds a transform by lookup tables
  for rendering intent 0 (A2B0, B2A0, D2B0 or B2D0), which colour
  management would use instead, is `Error::Unsupported`, a JPH file's
  of any class among them. Calculations use `f64`, with one rounding to
  the output depth. Opacity is unchanged. The first colour specification
  box is used.
  Of a colour a JPH file gives several channels (T.814 D.6.2), the first
  is converted and the others are left out.
- `DecodeRequest::upsample`: subsampled components upsampled to the
  image's size, so that `decode` and `decode_into` take them; implied by
  `srgb`, which upsamples to T.800 I.5.3.1.1's default image size, the
  reference grid divided by the greatest common divisor of every
  component's subsampling, unless asked to upsample too: smaller than the
  grid where every component is subsampled. Each pixel repeats the sample
  at or before it, which is what the reference images of ITU-T T.803
  Annex G hold.
- `DecodeRequest::interpolate` (`PNJ2K_INTERPOLATE` in C, `pnj2k decode
  --interpolate`): an upsampled component interpolated linearly between
  its samples rather than repeated, integers exactly and rounded once,
  in no more time than repeating takes. Each component is placed by its
  registration offset (CRG) against the first's, which
  `Codestream::registration` gives.
- `DecodeRequest::executor`, `Executor` and `ScopedThreads`: a decode
  spread over threads, its code-blocks decoded ahead of the transform and
  each component's transform run ahead of the output, its pixels, warnings
  and errors those of a decode on one thread. An image of many tiles is
  decoded with its tiles at once, a tile to a thread. The `parallel`
  feature implements `Executor` for rayon's `ThreadPool`.
- A tile goes to the executor only where its code-blocks code bytes
  enough to repay other threads (about 3 KB, a hundred and fifty
  microseconds or so on one thread), and then with a worker for each 768
  bytes, one at the least, beside the job that writes the output. Below
  that it decodes on the caller's thread, with no decode ahead readied and
  no job handed out, as with no executor: a 32x32 texture on a 16-thread
  rayon pool took 25 to 60 us and now takes what it takes alone (about
  4 us), and textures of 64 to 256 pixels, which jobs counted by samples
  sent to 2 to 16 jobs, are 1.1 to 1.6 times as fast on an idle pool. Called from a thread of no pool,
  rayon's `ThreadPool` runs the first job, which writes a decode's
  output, on the caller's thread and hands the rest to the pool, where it
  handed over every job and kept the caller waiting: a program's decode
  workers on one shared pool no longer queue small decodes behind large
  ones' jobs (nine workers over the 154-texture sample on a pool of 32
  threads, 4 a decode: 99th percentile 8.5 to 2.1 ms at 64 pixels, 10.8
  to 3.4 ms at 128, 13.0 to 5.9 ms at 256, throughput level; on a pool
  of 16, 16 a decode, 1.4 times the throughput). A single job runs on the
  caller's thread on any rayon pool.
- A decode over threads that `Limits::max_decoded_bytes` refuses is made
  again on half the threads, and so on down to the caller's thread alone,
  so the limit refuses only what it refuses on one thread, as
  `DecodeRequest::executor` and the C API's `threads` promised. A
  4096x4096 RGBA lossy texture of 8.4 MB under a limit of 128 MiB passed
  on one thread and was refused from 8 threads up (175 MB counted on
  32); it now passes on every count, and keeps all 32 of its jobs. The
  budget counts the pipes a tile lays, one for each component at the
  most, where it counted one for every thread past the first (1.6 MB
  each at 4096 pixels wide); the copies of codewords count the workers a
  tile starts, not the executor's threads; and a decode refused on its own
  working memory keeps the decoder's buffers for the decode on fewer
  threads that follows.
- `Executor::groups`: an executor whose threads fall into groups that
  share a cache, such as a pool held to each cache group of a processor,
  says so, and runs job `i` in group `i % groups`. A decode into pixels
  then splits each tile's rows into two bands, each decoded by one group's
  jobs with chains, pipes and an output job of its own, over one decode
  ahead whose jobs take their own band's code-blocks first. Its pixels,
  warnings and errors are still those of one thread. On a processor of two
  cache groups a 25.6 megapixel HT photograph decodes 1.36 times as fast
  on 16 threads and 1.66 times on 32. A tile decoded in one band, a short
  one or one decoded into planes, keeps the job that writes its rows and
  the jobs that run its transforms in the first group. One group, the
  default, is a decode as before. With the `parallel` feature an array or
  a `Vec` of rayon's pools, owned, borrowed or shared, is an executor of
  as many groups: job `i` runs on pool `i % groups`, the pools at once.
- `Executor::run_in` runs jobs all in one of an executor's groups. A
  decode of an image of a few tiles, which gives each of a few jobs tiles
  to decode and spreads each tile over a share of the threads, runs a
  tile's jobs in the group its own job is in, and makes those jobs as many
  as the groups divide. The method goes to `run` unless an executor says
  otherwise, and an array or a `Vec` of rayon's pools runs it on the
  group's pool alone. On two pools held to a cache group each, a 25.6
  megapixel photograph in 8 to 16 tiles decodes 1.2 to 1.5 times as fast
  as it did on 16 threads and 1.2 to 1.7 times on 32, where it was slower
  than on one pool. A tile to a thread, and one group, are as before.
- Truncated files decode once the main header is complete, using complete
  packet contributions. So does a tile whose last packet its last
  tile-part's length (Psot) cuts short, as T.800 B.11 allows: that is
  not damage, and strict mode decodes it with no warning. `Reach`
  reports complete layers for each number of discarded levels.
  `Codestream::reach` reports them without decoding. A packet whose
  header PPM or PPT holds needs of a prefix its bodies alone: one the
  prefix ends before or inside its SOP marker segment is read as one
  with none, so that reach does not fall as the prefix grows into it.
  A decode that discards levels reads packets only as far as the last it
  needs, and its reach counts for its own number of discards and more.
  `Codestream::layer_ends` reports each layer's last packet end, one
  whose header PPM holds ending no earlier than its tile-part's header,
  without which it is not read, and one whose header PPT holds no
  earlier than the PPT segment holding it, which is read only whole.
  `Codestream::markers` (the `markers` feature) lists the markers the
  parse met outside packet data, each with how many times, by parsing
  the data again with a log the parse otherwise compiles without
  (`MarkerCount`).
  `Codestream::extend` accepts a longer prefix and resumes packet reading,
  rereading a tile if parameters, tile-parts or packed-header placement
  change. A decode of the packets it read gives the samples, reach and
  warnings a decode of the prefix parsed afresh gives, at every discard:
  one that discards levels warns of no packet after the last it keeps,
  and is not complete where one comes after. `Codestream::parse_again`
  parses other data in place of a parse, taking the main header again
  where the data begins with the same bytes, so that a viewer keeps one
  codestream for every texture it decodes.
- Code-blocks of any depth: one of more than 62 bit-planes, which only a
  large region-of-interest shift gives, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows. A
  packet header's zero bit-planes are read as far as Mb and the shift
  together, 292 at most: past 255 too, as a shift of 219 to 255 (T.800
  Table A.26) gives them, the tile read on after them.
- A tile-component too deep for the line-based transforms (over 16 bits
  under the 9/7; under the 5/3, over 26 bits or more bit-planes than its
  levels let 32 bits hold, 23 to 29) is decoded whole, with the other two
  where the colour transform joins it to them, and the tile's other
  components line by line: a component decodes to the same samples
  whatever else a decode asks for.
- The 5/3 in 32-bit integers takes a component only where no
  coefficients of its bit-planes can take a step of its synthesis, or of
  the reversible colour transform after it, past 32 bits: 29 bit-planes
  with no level, 25 at four to eight levels, 23 at 17 or more. It took
  30, whose coefficients a codestream can make take a step past 32 bits,
  where it wrapped and sent a sample to the opposite end of the range
  from the exact transform's. A component of up to 16 bits with up to six
  guard bits and no region of interest keeps the path at any number of
  levels; one of more planes goes to the 64-bit one, which is exact. No
  code-block's coefficients pass its sub-band's bit-planes: an HT set
  whose cleanup magnitudes do is damaged (below).
- A code-block's length written in more than 32 bits, which T.800
  B.10.7.1 allows (its NOTE 2: any number of bits), is read as high bits
  that are zero and a 32-bit value, with Lblock held to 16 bits; a set
  high bit, a length no tile-part holds, is damage.
- A coefficient of a region of interest is reconstructed at the middle
  of the interval its decoded bits leave once its shift is taken off
  (T.800 H.1, E.1.1.2 with r = 1/2), as every other is, so that a whole
  decode gives the region the samples it would have without one.
- Under a region-of-interest shift larger than a sub-band's Mb, a
  coefficient of the background keeps its Mb lowest bit-planes, as T.800
  H.1 has it (step 4), where its bits from 2^Mb, which no conforming
  encoder writes (E-2), were kept: `Warning::BackgroundPastMb`, which
  strict mode fails on, reports them.
- In a tile-component of both kinds of code-block (T.814 A.4), a
  code-block whose length and bytes could be an HT code-block's is held,
  in either mode, to the rules a strict decode holds one to, and decodes
  as Part 1's passes where it breaks one, as no HT code-block of a
  conforming codestream does (0xFF at byte Pcup-1, a quad's U_q above
  every exponent of its samples, a magnitude past Ccap15's MAGBP bound):
  it was decoded as an HT code-block, with `Warning::BadHtCodeBlock` or
  none, and a strict decode refused it.
- A codestream that declares Profile 0 or Profile 1 is held to the
  profile's restrictions (T.800 Table A.45): each one it breaks is a
  `Warning::ProfileRestriction`, which strict mode fails on.
- A colour transform over three components that differ in their
  separation on the reference grid, which T.800 G.2 and G.3 do not
  allow, or in wavelet, is not applied to a tile
  (`Warning::ColourTransformSkipped`), even where their samples happen
  to coincide; one over components of different bit depths is applied
  (`Warning::ColourTransformDepth`). Strict mode fails on either.
- `Mode::Lenient`, which works around truncation and damage and reports
  each workaround as a `Warning` (at most 256 distinct ones per parse or
  decode), and `Mode::Strict`, which fails at the first.
- A PPM or PPT marker segment that does not end with a completed packet
  header, as T.800 A.7.4 and A.7.5 have each one do, is read across all
  the same and warned of (`Warning::PackedHeaderSplit`;
  `PNJ2K_WARNING_PACKED_HEADER_SPLIT` in C), which strict mode fails
  on: one that ends inside a packet header, or between one and its EPH
  marker, as a decode reads the packet; one that ends inside a
  tile-part's Nppm as the codestream is parsed.
- Strict mode refuses a PPT marker segment in the header of a tile-part
  after one whose data holds a packet whose header it holds, which T.800
  A.7.5 puts in that tile-part's header or an earlier one
  (`Warning::MisplacedMarker`, naming the segment), as a decode reads
  the packet; lenient mode reads it with no warning.
- A tile whose packets follow RPCL or PCRL over a component sampled
  other than a power of two apart, which T.800 B.12.1.3 and B.12.1.4 do
  not allow, is read in the order B.12 gives all the same and warned of
  as a decode reads it (`Warning::ProgressionSampling`;
  `PNJ2K_WARNING_PROGRESSION_SAMPLING` in C), which strict mode fails
  on.
- Strict mode holds an SOP marker segment to its length, 4 (T.800
  Table A.40, `Warning::BadSegmentLength`), and to its packet's number
  (A.8.1, `Warning::InvalidSegment`); lenient mode reads past either.
- Bytes of a tile-part's data that no packet of its tile takes, in a
  codestream whole, are warned of (`Warning::TrailingPacketData`; in C,
  `PNJ2K_WARNING_TRAILING_PACKET_DATA`), which strict mode fails on:
  bytes after a tile's last packet that its tile-part's length counts,
  and data of a tile-part whose packets' headers PPM or PPT does not
  hold (T.800 B.11). They are ignored.
- A codestream whole, its EOC marker met, that holds no tile-part of some
  tile, though T.800 B.11 has each tile hold one, is warned of for each
  such tile (`Warning::MissingTile`; in C, `PNJ2K_WARNING_MISSING_TILE`),
  which strict mode fails on; the tile decodes as missing, as it did
  without a word. A prefix is not warned of.
- A tile's first POC marker segment in a later tile-part's header than
  its first, where T.800 A.6.6 and B.12.3 put it, is warned of
  (`Warning::MisplacedMarker`) and read all the same; strict mode fails
  on it, and a strict decode fails on a packet that a later tile-part's
  POC gives in an earlier tile-part, which B.12.3 has described before
  its packets.
- Values no decode reads are held to T.800 Annex A and warned of
  (`Warning::InvalidSegment`), which strict mode fails on: an Rsiz Table
  A.10 reserves, a COM registration other than 0 and 1, a CAP of no
  capability, a PLT or PLM segment that ends inside a packet length, and,
  in a codestream whole, TLM segments that do not give the tile-parts it
  holds their tiles and lengths. PLT's and PLM's lengths are not held to
  the packets.
- A second COC, QCC or RGN marker segment for one component in one
  header, of which T.800 A.6.2, A.6.5 and A.6.3 allow one, is warned of
  as a second COD or QCD is (`Warning::DuplicateSegment`), which strict
  mode fails on; lenient mode takes the later one's values.
- A raw codeword segment of selective arithmetic coding bypass that ends
  with 0xFF, which T.800 D.6 forbids, is decoded as it would be without
  that byte and warned of (`Warning::BadTermination`; in C,
  `PNJ2K_WARNING_BAD_TERMINATION`), which strict mode fails on; and,
  which strict mode alone looks for, a segment of a code-block under
  predictable termination that ends otherwise than D.4.2's procedure or
  D.6's padding of alternating bits ends one, or bytes a packet gives a
  code-block that end with 0xFF (B.10.7).
- A tile-part whose length (Psot) lands on a later SOT or EOC marker past
  another, which packet data cannot hold, ends at the first
  (`Warning::LengthMismatch`), which strict mode fails on: the tile-parts
  it spanned are read as tile-parts, where they were taken for its packet
  data without a word. An SOP marker segment's packet number that makes
  an SOT or EOC code with the byte after it no longer ends a tile-part.
- A prefix that ends inside a main header marker segment is
  `Error::Truncated`, as `Codestream::parse` says, whatever byte pairs
  that read as markers the segment holds. Packed packet headers,
  registration offsets, quantisation steps and comments hold them, and
  such a prefix was read as a segment of wrong length, parsing with a
  garbled main header or failing with `Error::Invalid`. A length that
  runs past the data is taken for a wrong one only where the codestream
  ends with the data: in a codestream box that is whole, or with an EOC
  marker on which the last tile-part's length lands. So is a prefix that
  ends between main header segments, before the SOT marker that ends the
  main header, which parsed without the segments a longer one holds: a
  COC there changed `min_levels()` from one prefix to the next.
- A PLM marker segment is held to T.800 A.7.2 as TLM, PLT, PPM and PPT
  segments are: one whose index (Zplm) one before it in the main header
  has (`Warning::DuplicateSegment`), or of a length (Lplm) under 4, which
  Table A.35 does not allow (`Warning::BadSegmentLength`), is warned of,
  and strict mode fails on it.
- Any number of codes 0xFF30 to 0xFF3F, which carry no segment (T.800
  A.1.3), may follow a main header segment. A length that ended on more
  than eight in a row was taken for a wrong one and searched past, so
  that a segment whose body held bytes that read as a marker, such as
  registration offsets of 0xFF90, ended there, losing it and what came
  after it.
- A tile-part index (TPsot) of 255, past the 254 T.800 Table A.5 allows,
  is warned of as one out of order is (`Warning::TilePartOrder`), which
  strict mode fails on.
- Lenient mode reads a tile whose tile-parts come out of order in the
  order of their indices (TPsot) where those of the tile-parts the data
  holds are 0 to one less than their number, each once, as T.800 Table
  A.5 has the tile-parts appear, and warns of it
  (`Warning::TilePartOrder`), which strict mode fails on. A tile whose
  tile-parts were shuffled whole decodes as it was encoded, where it was
  read in the order the codestream holds it and garbled; a tile with an
  index missing or repeated still is. In a prefix, a tile-part the data
  cuts short ends the tile's packets in that order, so that a codestream
  extended to a longer prefix reads them as one parsed afresh does.
- Such a tile, read in the order of its tile-parts' indices, takes its
  COD, COC, QCD, QCC and RGN marker segments from the header of index 0,
  and the progressions of its POC marker segments in the order of the
  indices, as it reads its packets. It took them from the tile-part the
  codestream held first, and its progressions in the codestream's order,
  so that its packets were read with another header's coding style, or
  in another progression, and the segments where T.800 A.6 puts them were
  warned of as misplaced.
- In a tile-part header that holds no SOD, a segment of a code Part 1
  does not assign whose length lands on an SOT or EOC marker ends the
  header there, as a comment's does (`Warning::MisplacedMarker`), and
  the search past one whose length lands on no marker stops at such a
  marker. Both were searched past it, through the segment's body and
  into the next tile-part: a whole codestream could parse as truncated,
  packet data could start inside the segment's body, and the next tile's
  header and packet data were read as this tile's.
- A tile-part length (Psot) that lands inside the tile-part's header, in
  or on a marker segment from which the header's segments run on by
  their lengths to SOD, gives way to them, as one that lands inside
  packet data does (`Warning::LengthMismatch`): the header is read to
  its SOD, the tile-part keeps its packet data, and its end is searched
  for after it. It was taken over them: the header ended
  (`Warning::SegmentOverrun`), the tile-part lost its packet data, and
  the search for its end ran through the segment's body, so that a
  tile-part a comment held was read as one of the codestream's. Where
  the segments' lengths do not run on to SOD, or the tile-part's length
  lands on an EOC marker or on an SOT marker segment a tile-part may
  begin with, it is taken as before, and the search begins where it
  lands, not in the segment.
- After a tile-part header segment that holds a value T.800 does not
  allow, a later segment's length that lands on bytes that are no marker
  is searched past from where it lands, as in an undamaged header. The
  search for the tile-part's end began where that segment does, through
  its body, so that a tile-part a comment held before where its short
  length landed was read as one of the codestream's.
- Lenient mode discards a Part 2 marker segment (T.801 Table A.19) by its
  length, as T.800 A.1 has a decoder discard a segment it does not
  specify, where SIZ flags no Part 2 capability, and warns of it
  (`Warning::UnknownMarker`, naming Part 2), as it does Part 8's and
  Part 11's; strict mode refuses it. Such a codestream was refused with
  `Error::Unsupported` in either mode. One whose SIZ flags a Part 2
  capability still is.
- A CAP, PRF or CPF marker segment after a main header segment it should
  come before (T.800 A.5.2, A.5.3, T.814 A.6: CAP straight after SIZ,
  then PRF, then CPF, before any other) is warned of
  (`Warning::MisplacedMarker`) and read all the same, and so is a
  codestream whose Rsiz sets bit 14, which says it holds a CAP marker
  segment, and holds none (`Warning::InvalidSegment`, naming SIZ); strict
  mode fails on either.
- An HTJ2K codestream is held to what its CAP marker segment's Ccap15
  says of it (T.814 A.3.2 to A.3.6): a tile-component without HT
  code-blocks where it declares every code-block an HT one (HTONLY), one
  of code-blocks of either kind where it declares each tile-component's
  of one kind (HTDECLARED), an HT code-block of a second HT set where it
  declares one at most (SINGLEHT, found as a decode reads the packets),
  an RGN marker segment where it declares none (RGNFREE), a COD, COC,
  RGN, QCD, QCC or POC marker segment in a tile-part header, or a PPT
  one, where it declares its configuration all in the main header
  (HOMOGENEOUS), or a tile-component of HT code-blocks and the
  irreversible transform where it declares them reversible alone (HTREV)
  is warned of (`Warning::HtRestriction`, naming the set), which strict
  mode fails on.
- A bit T.814 marks "r", which its A.1 has an HTJ2K codestream hold at
  zero, is read as clear and its segment warned of
  (`Warning::InvalidSegment`), which strict mode fails on: in a COD or
  COC code-block style of HT code-blocks, any but the vertically causal
  bit, and of both kinds, the bypass and termination bits (Tables A.3
  and A.4); in Ccap15, bits 6 to 10 and the value 01 of bits 15 and 14
  (Table A.2).
- `Error`, among its variants `Unsupported` for Part 2, Motion JPEG 2000
  and JPX files a JP2 reader cannot read, `LimitExceeded`,
  `OutOfMemory` where the system refuses a decode's memory, for samples or
  for a tile's layout, `DataMismatch`
  and `Cancelled`. `Invalid`'s message names the byte where the fault
  lies, and none for a fault of no one byte (its `offset` of 0).
- `Limits` on the image's size, components and tiles, the code-blocks and
  precincts per tile, the bytes of a tile's layout (`max_layout_bytes`,
  every tile's together for an extended codestream, which refuses a tile
  past the code-block or precinct limit as a decode does), the bytes of
  samples a decode holds (with what the decoder keeps from earlier
  decodes, unless it repeats the last decode on an executor of as many
  threads and groups), and the progression volumes a tile's walk takes
  from its POC segments (`max_progression_volumes`, by default the most
  a conforming codestream gives a tile), past which a decode warns
  (`Warning::TooManyVolumes`) rather than fails; in the C API,
  `pnj2k_parse_params.max_progression_volumes`, where its reserved field
  was.
- `Codestream::comments`, read as ISO/IEC 8859-15 (Latin-9) by
  `Comment::text`.
- `Codestream::jp2_header`, giving a `Jp2Header`: the image header box's
  fields (BPC, C, UnkC and IPR among them), each component's bits from the
  bits per component box, the capture and default display resolutions
  (`Resolution`), the colour specification boxes, the palette, the
  component mapping and the channel definitions. A decode applies a JP2
  file's palette and channel definitions. Boxes a JP2 file lacks or holds
  out of place are warned of (`Warning::MissingBox`,
  `Warning::MisplacedBox`; `PNJ2K_WARNING_MISSING_BOX` and
  `PNJ2K_WARNING_MISPLACED_BOX` in C), a palette box without a component
  mapping box and components of differing bits without a bits per
  component box among them, and a header box after the codestream box is
  read. An image header box whose size, component count or bits per
  component is not SIZ's, or whose length, compression type, UnkC or IPR
  T.800 I.5.3.1 does not allow, a bits per component box whose bits are
  not SIZ's or whose components are all alike (I.5.3.2),
  a component mapping box of a reserved type, without a palette box, or
  that names a component or palette column the file does not have, a channel
  definition box that T.800 I.5.3.6 does not allow, and a colour
  specification of sRGB, greyscale or sYCC over signed colour channels
  (Table I.10), or channel definitions of signed opacity (Table I.16) or
  of two opacity channels for one colour (I.5.3.6), are warned of too (`Warning::InvalidBox`;
  `PNJ2K_WARNING_INVALID_BOX` in C). So is a first colour specification
  box of a method neither T.800 nor, in a JPH file, T.814 defines
  (I.3.3), of an enumerated space other than sRGB, greyscale and sYCC
  (I.5.3.3), with bytes after its enumerated space or H.273 code points,
  or, in strict mode, of a restricted ICC profile outside Table I.9's
  classes; and colour specification boxes apart from one another
  (`Warning::MisplacedBox`, I.5.3). Channel definitions are held to
  Tables I.16 to I.19 too: a type reserved, an association past the
  colours, a box that only restates the colours in order or that holds
  bytes past its descriptions, a JPH file's colour channel without a
  colour specification (T.814 D.2), and channels past the colours
  without the box (`Warning::MissingBox`); and a component mapping box
  to whole entries of PCOL 0 for direct use (I.5.3.5). A file type box
  whose compatibility list lacks its own brand's code, or of JP2's brand
  lists JPH's (I.5.2, T.814 D.3), and a JPH file's codestream whose Rsiz
  lacks bit 14 (T.814 D.5), are warned of too; and a box of length 0 in
  a header or resolution box of another length (I.4), a second signature
  box (I.5.1, `Warning::MisplacedBox`) and a resolution box of neither
  resolution (I.5.3.7).
- Vector kernels for SSE2 to AVX-512, NEON and WebAssembly simd128 through
  `fearless_simd`, chosen at run time, each giving what its scalar form
  gives bit for bit.
- HTJ2K (ITU-T T.814 | ISO/IEC 15444-15): codestreams of HT code-blocks,
  declared by Rsiz and a CAP marker segment, decode, with T.814's
  significance propagation and magnitude refinement passes, placeholder
  passes and vertically causal contexts, and tile-components that hold
  Part 1's code-blocks among their HT ones; T.803's HTJ2K test
  codestreams decode within its limits. A damaged HT set gives way to
  the last before it that decodes. A cleanup magnitude may reach into
  a code-block's zero bit-planes, which T.814 counts among those an HT
  set skips, as T.803's codestreams have it. JPH files are read, T.803's
  within its reader test: `Jp2Header::jph`, `Colour::Parameterised`, which
  `DecodeRequest::srgb` converts for H.273's standard dynamic range code
  points, as luma alone where the channel definitions name one colour or
  the image has one channel, counted from the codestream and its
  component mapping rather than the image header, and
  `ChannelDefinition::APPLICATION`.
  `Info::corresponding_profile` gives a CPF marker segment's profile,
  and `Info::profile_number` a PRF marker segment's: the number of a
  profile past those Rsiz has room for, of which T.800 has named none.
  `Warning::HtNotDeclared` and `Warning::BadHtCodeBlock` report what such
  data gets wrong, the latter also HT segments that break a rule of
  T.814 7.1.1, 7.1.2, 7.1.5 or B.3 that leaves them decodable, in the HT
  set decoded or in one it supersedes, which are decoded all the same,
  cleanup magnitudes with a bit above the sub-band's Mb and
  region-of-interest shift, which 7.6 gives no place, as damage in
  either mode, so that no coefficient passes the bit-planes a component's
  samples are sized by, and, which strict mode alone looks for, cleanup
  magnitudes past the bound of the MAGBP set Ccap15 declares (A.3.7,
  8.7.3), and quads whose exponent bound passes its predictor and every
  exponent of their samples (7.3.2, 7.3.7),
  and `Warning::HtRestriction` an RGN shift past the 37 T.814 A.5 allows
  an HTJ2K codestream; strict mode fails on each. An
  HT code-block of up to 64x64 samples and 29 bit-planes is decoded with
  vector code, where no sample of it takes more than 25 bits in its
  cleanup pass.

### Encoder

- A layer's search for its threshold sizes the layer four or five times
  where it took some seventeen: after its empty packets and every pass,
  it tries the threshold an estimate gives, the codeword bytes of the
  hull points above it, from every block's points sorted once, and what
  the last exact size came to beyond its own estimate. It stops within
  the same tolerance, at a threshold that may differ from the one the
  search before stopped at: of the Second Life preset's 319 cases one
  changes, and of 532 cache textures 22 change in a layer, their PSNR by
  -0.007 to +0.26 dB. The allocation takes 0.52 to 0.70 of the time, and
  an encode on sixteen threads 0.87 to 0.96 for megapixel textures and
  photographs.
- The layers' allocation sizes again only the packets that could have
  changed since a precinct was last sized: a T.800 code-block takes the
  same points over every threshold between two slopes of its hull, and a
  precinct keeps its packet's bytes with the thresholds that hold them.
  The search goes through the thresholds it went through, so no byte of
  an encode changes. The allocation is 2.4 to 2.5 times as fast for a
  megapixel texture under Second Life's preset, lossy and lossless, and
  2.7 to 3.4 times for a photograph; an encode on sixteen threads takes
  0.74 to 0.75 of the time for the texture and 0.60 to 0.67 for the
  photographs, and on one thread 0.85 to 0.96.
- `Encoder::on` spreads an encode over the threads of an `Executor`, the
  ones a decode takes, which `encode` names as `decode` does, with
  `ScopedThreads`. It gives a `Threaded` encoder with the encoder's own
  methods, whose bytes are those of an encode on one thread:
  on any executor, any number of threads and whatever order its jobs run
  in. A tile's rows are read in and taken through the colour transform,
  its components are transformed and its code-blocks are quantised and
  coded on the threads, each step on as many as it has work for; a
  resize, the layers' allocation and the writing of the codestream stay
  on the caller's thread, and a colour image of about a hundred pixels a
  side is encoded there whole. Textures of a megapixel under Second
  Life's profile encode 2.8, 3.8 to 4.0 and 4.3 to 4.7 times as fast on
  4, 8 and 16 threads, and lossless 3.1, 4.6 to 4.7 and 5.6 to 5.9
  times, the more on threads kept in a pool: on sixteen, two fifths of
  what is left is the layers' allocation. A thread that is refused its
  memory fails the encode with `Error::OutOfMemory`. What each thread
  past the first reserves, the magnitudes of the largest code-block and
  the wavelet's working memory, counts against what the image allows its
  tile layouts, so an encode whose layouts come near that is refused on
  many threads where it is taken on few, and one thread counts what it
  did: sixteen add 8 MiB to a megapixel texture's count, of 112 MiB.
- HT code-blocks of up to 64x64 samples are coded with vector code, to
  the bytes the code without gives.
- Under a size or a slope, an HT code-block of a one-tile image is coded
  as the one HT set an estimate of it chooses, where it was coded as
  each set a layer might take, and the image is coded again in full
  where the allocation shows the estimate far out. An encode whose size
  binds is faster for it and some tenths of a decibel further from its
  image, up to 4 dB where that is near lossless. A size that takes
  every pass codes each code-block once over several layers and under a
  quality cap as well.
- `BlockStyle::HT` codes HT code-blocks, HTJ2K's block coder: the
  allocation picks the HT set each code-block is written with, so layer
  targets hold as for Part 1's coder. Over several layers `HtSets` says
  how: each code-block's one set whole in one layer, which every decoder
  reads, or sets added layer by layer. One set is the one the last layer
  leaves a block, which is the most any layer's target asks for, every
  pass where any layer is `Layer::All`. The codestream is declared an
  HTJ2K one, names a profile it is given as the one it corresponds to
  (CPF), and a JP2 header around it makes a JPH file.

- `Encoder` and `EncodeParams`: an encoder for every parameter Part 1
  lets an encoder choose, from interleaved 8-bit pixels (`ImageRef`,
  placed on the reference grid by `ImageRef::offset`, `Encoder::encode`,
  `Encoder::encode_into`), interleaved 16-bit ones (`ImageRef16`,
  `Encoder::encode16`, `Encoder::encode16_into`) or planar components of
  1 to 38 bits, signed or not, subsampled and anywhere on the reference
  grid (`Components`, `ComponentRef`, `Encoder::encode_components`).
  `EncodeParams::new` gives Part 1's usual parameters, and
  `EncodeParams::builder` an `EncodeParamsBuilder` that sets on top of
  them, its `build` checking each against its range:
  tiles (`Tiles`) and tile-parts (`TileParts`), the layers' bytes shared
  over every tile at once or tile by tile (`TileAllocation`), each tile
  then given the least it takes and its area's share of what a size
  leaves after the tiles before it and the least of those after it,
  decomposition levels, the wavelet and the colour transform, code-blocks
  and their style (`BlockStyle`), precincts, the progression and its
  changes (`ProgressionChange`), RPCL and PCRL over sample separations
  that are powers of two alone, as T.800 B.12.1.3 and B.12.1.4 have
  them, quantisation (`Quantisation`,
  `QuantisationStyle`), each per component (`ComponentParams`); quality
  layers by bytes, slope, PSNR or every pass (`Layer`), of a 9/7
  code-block every pass to the last that removes error; SOP,
  EPH, TLM, PLT, PLM, PPM and PPT (`Markers`), a tile-part header's PPT
  segments indexed from 0 as T.800 A.7.5 has them, which OpenJPEG 2.5.4
  does not read once a tile has more than one tile-part; Profile 0 and
  Profile 1
  (`Profile`), refusing what breaks them; regions of interest by maxshift
  (`Roi`), their shift held to 37 in an HTJ2K codestream as T.814 A.5
  has it, whatever its profile; component registration; comments
  written in Latin-9, an empty one writing no segment, since a COM
  marker segment holds at least a byte (T.800 Table A.43); and JP2
  files (`Jp2`, `EncodeParamsBuilder::jp2`), their headers built from the JP2
  reader's types, an enumerated colour space over signed colour channels
  refused (T.800 Table I.10), and an opacity channel of signed values
  (Table I.16), or a second for one colour (I.5.3.6). Each header box is
  read back as a strict parse reads it, and refused where that parse
  would fail. An opaque alpha
  dropped (`EncodeParamsBuilder::drop_opaque_alpha`) takes with it the
  channels a palette's component mapping makes of it as it is, and their
  channel definitions; one the mapping looks up in the palette, whose
  samples are indices a file without it cannot give, is kept, as one
  that is not opaque is. Parameters outside Part 1's limits are refused with
  `Error::InvalidParameter`, and so are parameters that ask memory or work
  out of proportion to the image, before a sample is read: packets, tile
  layouts, the sizings the layers' allocation takes, counted as it runs,
  and a region's rectangles. Memory the system refuses for an encode's
  planes, transform, resize, region masks, tile layouts and the
  magnitudes of its largest code-block is `Error::OutOfMemory`.
- Quality layer byte targets count codestream headers and packet data.
  Required headers, empty packets or earlier layers can exceed a target;
  JP2 boxes are additional. Passes are cut at exact lengths, those of
  the arithmetic coder never ending with 0xFF (T.800 D.4.2), a
  bit-plane's bytes counted from what its codeword segments keep once
  cut, so that under termination on every pass a code-block is coded as
  far as without it, and
  allocated by weighted distortion over every tile, or tile by tile,
  each step of a code-block's hull weighing the error its own passes
  remove, so that a pass of a code-block of many bit-planes, a deep
  component at a fine step or a region of interest's, keeps its place
  however far below the first pass's its gain lies; a
  quality cap
  for a caller to set (`EncodeParamsBuilder::quality_cap`), which no
  preset has, and which is colour's and leaves an image's alpha, the
  second component of two or the fourth of four, its passes up to each
  layer's target;
  data maps coded without the colour transform; lossless normal maps with
  the colour transform an estimate says codes smaller; an opt-in fill
  under transparent pixels, which takes no alpha a JP2 palette looks up
  for opacity, its samples being indices, and under an alpha taken as it
  is copies the components such a palette looks up from a pixel with
  alpha near the one filled, rather than averaging indices.
- `EncodeParams::second_life`: Second Life's upload profile as a preset,
  with its layer schedule (`EncodeParamsBuilder::rate`), each layer
  filled to its size, T.800's contrast sensitivity weights
  (`Weighting::NEAR`) at half strength
  (`EncodeParamsBuilder::weighting_strength`), alpha's error counted one
  and a half times colour's (`EncodeParamsBuilder::alpha_weight`) and an
  opaque alpha dropped.
- Constructors for the JP2 reader's types, which the writer takes:
  `Palette::new`, `ComponentMapping::direct` and `::palette`,
  `ChannelDefinition::new` with its kinds and associations,
  `Resolution::new`, and `Colour::SRGB`, `GREYSCALE` and `SYCC`.
- `resize`, and `EncodeParamsBuilder::resize`: resampling in linear light for
  colour, with normal maps renormalised; an encode whose JP2 palette looks
  up a component of the image copies each pixel from the image's nearest
  it, since averaged indices look up other colours.
- The feature `unstable-measure`, outside semantic versioning: `Report`,
  `Encoder::report`, `EncodeParamsBuilder::chroma_weights`,
  `EncodeParamsBuilder::pass_skipping` and `EncodeParamsBuilder::bypass`, for the
  repository's measurement tools.

### Transcoder

- `Transcoder` and `TranscodeParams` transcode a Part 1 codestream to an
  HTJ2K one without decoding to pixels: each code-block's passes are
  decoded to their quantised values and coded again with the HT block
  coder, and the output decodes to the input's samples. The wavelet,
  quantisation, region of interest, tiles, tile-parts, precincts,
  progression and its changes, and every marker segment but those that
  say how code-blocks are coded, how many layers there are and how long
  packets are, stay as they were. Rsiz says HTJ2K and names no profile,
  and CAP follows SIZ: a profile the input's Rsiz or PRF marker segment
  names goes to CPF where that is written, and PRF goes. Packet headers stay inline or packed in PPM or PPT as
  each tile of the input has them, a tile's PPT segments going to the
  header of each tile-part that holds its packets, wherever T.800 A.7.5
  let the input's lie.
- `Layers` says which quality layers to write: one (`One`, the default);
  the input's layers and packets, one HT set to a code-block, as T.814
  8.8 transcodes (`Kept`); or the input's layers, each decoding as the
  input's does, in more HT sets (`Exact`), each coded from a decode of the
  layers up to the last that takes it, as a decoder of those layers reads
  a codeword segment its encoder cut short. A layer that ends within a
  bit-plane whose set a later layer refines takes it as the later layer
  decodes it, where a segment cut short there makes the two differ, and
  `TranscodeReport::code_blocks_inexact` counts the code-blocks where
  it does. A layer whose decode reads a wrong segmentation symbol there,
  short of the passes it takes, ends where that decode ends, at no more
  passes than a later layer holds; the block is counted where that is
  fewer than its own decode holds.
- `TranscodeParams::magnitude_bound` holds the output to a decoder's
  magnitude bound, dropping as few passes as that takes, as T.803's HTJ2K
  codestreams were made; `TranscodeReport` says what was written and
  dropped. A cleanup pass is held to T.803's count of bit-planes and its
  magnitudes to T.814 8.7.3 as printed, one bit fewer under the
  irreversible wavelet, both in the passes a bound drops and in the B
  that CAP declares, so that a strict decode takes every transcode.
- A JP2 file transcodes to a JPH file (T.814 Annex D): the JP2 file
  writer's boxes for the header the input's header box gives, under the
  JPH brand, its first colour specification kept, then the codestream.
  Boxes outside the header box are not carried. A strict transcode
  refuses a JP2 file of more than one opacity channel, or of one of a
  single colour, as a JPH file cannot hold it (D.6.1). An input that is HTJ2K already, an
  HTJ2K codestream or a JPH file, passes through as it is once a decode
  of it succeeds in its mode (`Repairs::PASSED_THROUGH`), rather than
  being refused.
- A prefix of a codestream gives the layers it holds whole; one that
  holds none whole is refused as an `Error::InvalidRequest`, which says
  so.
- A transcode keeps the codestream's mode. One parsed in strict mode is
  refused, as `Error::Strict` of the same warning, what a strict decode
  refuses: among it segments that end otherwise than the predictable
  termination their style declares, a code-block's bytes in a packet
  that end with 0xFF, and SOP marker segments numbered wrongly. One
  parsed in lenient mode is transcoded wherever a lenient decode of it
  succeeds, whatever the decode works around, and decodes, at every
  resolution and every layer the transcode keeps, to the samples that
  decode gives: what has a pixel-free repair is repaired, so that the
  output conforms, and what has none is carried and reported.
  `TranscodeReport::warnings` gives what a lenient decode warns of, and
  `TranscodeReport::repairs` (`Repairs`, a set of flags of fixed bits)
  what the transcode repaired or carried.
- A lenient transcode makes its headers again from what the parse took
  where the parse worked around damage to them (`Repairs::HEADERS`):
  segments it skipped (misplaced, unknown or superseded), reserved bits
  and values, wrong lengths, TLM, PLM and PLT that do not describe the
  codestream, tile-parts out of order, misnumbered, of wrong lengths, of
  a tile the image lacks or past the 255 a tile may have; a tile with no
  tile-part becomes one of no packets (`Repairs::MISSING_TILES`). It
  writes damaged packets again as a lenient read recovers them, those
  the read cannot read empty so that the packets after keep their
  places (`Repairs::PACKETS`), and codes a damaged code-block again from
  what a lenient decode recovers of it, ending it where the decode does
  (`Repairs::CODE_BLOCKS`). Strict transcodes and transcodes of
  undamaged codestreams are as they were, to the same bytes.
- A colour transform that a decode skips, named for fewer than three
  components or for three that differ in separation or wavelet, which
  T.800 G.2 and G.3 do not allow, is written as none by a lenient
  transcode, in the main header's COD or a tile's own, so that the
  output conforms and decodes to the same samples; a strict transcode
  refuses it. A main header's transform that some tiles apply and others
  skip has the headers made again, a tile COD naming none in the tiles
  that skip it. One over components of other bit depths, which a lenient
  decode applies all the same (`Warning::ColourTransformDepth`), has no
  pixel-free repair: a lenient transcode carries it
  (`Repairs::COLOUR_TRANSFORM_DEPTH`), so that a lenient decode of the
  output applies it too, and a strict transcode refuses it. A
  progression over sampling B.12 does not allow has the packets written
  in CPRL order, and progression changes past the limits are cut to
  those a decode walks.
- A codestream with an RGN marker segment whose shift passes T.814
  A.5's 37 is refused by a strict transcode: one in a main header that
  every tile overrides with a shift within it among them. A lenient one
  lowers the shift to the least that still sets the region apart from
  the background, every subband's Mb, which is 37 at the most, taking
  the region's coefficients down by the difference
  (`Repairs::REGION_SHIFT`). Background bits from 2^Mb under a shift
  past Mb, which a decode cuts (T.800 H.1, `Warning::BackgroundPastMb`),
  are cut before a lenient transcode codes the block again; a strict
  transcode refuses them.
- An input's CAP marker segment, of Part 15's capabilities over Part 1's
  code-blocks, gives way to the output's own rather than being refused.
- A lenient transcode of a JP2 file whose header the JP2 file writer
  will not write as it stands writes what a lenient decode uses of it,
  its channels in the order the decode gives them, so that a decode into
  pixels gives what one of the input does (`Repairs::BOXES`), and leaves
  out what a JPH file has no way to say, as opacity it cannot hold or
  CIELab, reporting it carried (`Repairs::BOXES_LEFT_OUT`).
- `TranscodeReport::layers_held` and `layers` count the most layers a
  tile has, whose own COD may give it more than the main header's.
- `Transcoder::on` spreads a transcode over the threads of an `Executor`,
  which `transcode` names as `decode` and `encode` do, with
  `ScopedThreads`. It gives a `Threaded` transcoder with the
  transcoder's own methods, whose bytes are those of a transcode on one
  thread: on any executor, any number of threads and whatever order its
  jobs run in. Each tile's code-blocks are decoded and coded again on as
  many threads as they have work for, and a tile of fewer than about
  32,000 samples on the caller's alone; reading the packet headers and
  writing the packets and marker segments stay on the caller's thread.
  Textures of 1024 and 2048 a side transcode 3.8, 7.0 and 10.6 to 11.1
  times as fast on 4, 8 and 16 threads kept in a pool, and 9.7 to 10.9
  on 16 started for each transcode. What each thread past the first
  reserves, a code-block decoder's buffers and the largest code-block's
  magnitudes, counts against `Limits::max_decoded_bytes`, as a decode's
  code-block decoders do; one thread reserves nothing.
- What a transcode writes counts against `Limits::max_decoded_bytes`: a
  tile's HT code-block bytes with the packets of the tiles before it,
  block by block, then the tile's packets beside those bytes, and then the
  output beside the packets: `Error::LimitExceeded`, the same on any number
  of threads, past it. That memory is reserved where the system may refuse
  it, `Error::OutOfMemory`, and the transcoder transcodes again after
  either.

### C API

- `pnj2k.h`, ABI 6 (`pnj2k_abi_version`, `PNJ2K_ABI_VERSION`), with the
  structs' layouts of 64-bit targets, the only ones the library builds for,
  and of those the little-endian ones, as for the codec, which refuses a
  big-endian target at compile time.
  ABI 3 made a zeroed `pnj2k_encode_params` Part 1's defaults, rather than
  Second Life's upload profile, which `preset` set to
  `PNJ2K_PRESET_SECOND_LIFE` keeps. ABI 4 made fixed point a decode's
  default, and its flag of value 2 `PNJ2K_FLOATING_POINT` where it was
  `PNJ2K_FIXED_POINT`. ABI 5 gave `pnj2k_reach` its `first`, the first
  discard a reduced decode's reach counts. ABI 6 made a `quality_cap` of 0
  no cap under Second Life's upload profile too, where it was the
  profile's cap, and with it the profile's weighting went to half
  strength with alpha weighted 1.5.
- The decoder: `pnj2k_probe` and `pnj2k_probe_with_limits`; decoders with
  an optional allocator (`pnj2k_decoder_new`, `pnj2k_decoder_free`);
  `pnj2k_decode` and `pnj2k_decode_planes`, into a caller's buffer and
  stride or into allocated pixels (`pnj2k_image_free`, `pnj2k_planes_count`,
  `pnj2k_planes_get`, `pnj2k_planes_free`), of the whole image or a
  region of it, converted to sRGB (`PNJ2K_SRGB`) or upsampled
  (`PNJ2K_UPSAMPLE`) on request; codestreams parsed once with limits
  (`pnj2k_codestream_parse`, `pnj2k_parse_params`), or their main header
  alone (`pnj2k_codestream_parse_main_header`), decoded many times,
  extended over appended bytes, and asked their information,
  components, comments, image layout and reach; warnings and a message
  per decoder; cancellation tokens (`pnj2k_cancel_new` and the rest); a
  decode spread over `pnj2k_decode_params.threads` threads, which the
  `parallel` feature keeps in a pool per decoder; and pools of threads
  that the decoders of many threads share (`pnj2k_pool_new`,
  `pnj2k_pool_threads`, `pnj2k_pool_free`,
  `pnj2k_decode_params.pool`), so that decodes at once run no more
  threads between them than one pool has.
- `pnj2k_warning_kind` has a kind for every `Warning`, with the marker
  code or box type, offset and tile the warning carries in
  `pnj2k_warning`; `PNJ2K_WARNING_OTHER` is for a warning the library
  has no kind for, and a program reads a kind past those its header
  names as it.
- The `mimalloc` feature: the library's own memory from mimalloc in
  place of the system's allocator, for programs that make a decoder for
  each image or decode on many threads at once.
- The encoder: `pnj2k_encoder_new`, `pnj2k_encode`,
  `pnj2k_encode_components`, `pnj2k_resize`, `pnj2k_buffer_free`,
  `pnj2k_encoder_free` and `pnj2k_encoder_last_error`, from Part 1's
  defaults or Second Life's upload profile (`pnj2k_preset`), with every
  codestream parameter (`pnj2k_codestream_params`, its `PNJ2K_CS_*` fields
  mask, and `pnj2k_layer`, `pnj2k_progression_change`,
  `pnj2k_component_params` and `pnj2k_roi`) and JP2 files
  (`pnj2k_jp2_params`, `pnj2k_channel_mapping`,
  `pnj2k_channel_definition`, `pnj2k_resolution`); rows of 8 bits or of 9
  to 16 bits in `uint16_t` (`pnj2k_source.bits`), and planar components
  (`pnj2k_components`, `pnj2k_component_source`). A comment is taken as
  UTF-8 and written in Latin-9, and the rate is above 0 and at most 1.
- Conventions: every struct opens with `struct_size` and names its padding
  as reserved fields; statuses are `uint32_t` values with named constants
  (`pnj2k_status_message` describes each); decode flags use bits 0 to 5
  and encode flags bits 16 and up; an image or buffer still holding the
  library's memory is refused until freed; every stride and size is
  checked, and a NULL pointer refused where its count or size is not 0,
  and `roi`, which has no count, where a `fields` bit names it; memory a
  caller's allocator returns off `PNJ2K_ALIGNMENT` is given back and
  refused; no panic crosses the boundary. `pnj2k_version` gives the
  library's version, and `pnj2k_version_string` its name and version,
  `ParanoidJ2K 0.2.0`.
- `PNJ2K_BLOCK_HT` codes HT code-blocks, written over several layers as
  `pnj2k_codestream_params.ht_sets` says: one HT set to a code-block or
  several (`pnj2k_ht_sets`).
- An encode spread over `pnj2k_encode_params.threads` threads, which the
  `parallel` feature keeps in a pool per encoder, or over a pool's that
  it shares with decodes and other encodes (`pnj2k_encode_params.pool`),
  to the bytes of an encode on the caller's thread. `threads` takes the
  four bytes that were reserved and zero, and `pool` is at the struct's
  end, so the ABI is 6 still: a program built before them encodes on its
  caller's thread as it did. An encode that its threads' working memory
  takes past what its image allows is `PNJ2K_INVALID_REQUEST`.
- The transcoder: `pnj2k_transcoder_new`, `pnj2k_transcode`,
  `pnj2k_transcoder_last_error`, `pnj2k_transcoder_warning_count`,
  `pnj2k_transcoder_warning` and `pnj2k_transcoder_free`, from a
  codestream `pnj2k_codestream_parse` made, whose mode it keeps, to an
  HTJ2K codestream, or from a JP2 file to a JPH file, in a `pnj2k_buffer`
  from the transcoder's allocator; with `pnj2k_transcode_params` (the
  layers, `pnj2k_transcode_layers`, one, kept or exact; the magnitude
  bound; threads and a pool, to the same bytes) and a
  `pnj2k_transcode_report` of what it did, the bytes and report those of
  the Rust transcoder: its `repairs` the `PNJ2K_TRANSCODE_*` flags of what
  a lenient transcode repaired or carried, one for each of `Repairs`, of
  the same bit, and `PNJ2K_TRANSCODE_CARRIED` the mask of those carried.
  The transcoder keeps what a lenient decode of the input warns of, as
  `pnj2k_warning`s, as a decoder keeps its own. Adding them leaves the ABI
  at 6.
- The message a decoder or an encoder keeps no longer opens with its
  status, which a program printing it after `pnj2k_status_message`'s
  description has just read: a request the C API or the codec refuses
  (such as a source buffer too short for its rows, an image of no
  samples or a region outside the image) drops the "invalid request: "
  it opened with, an unsupported codestream "unsupported: " and strict
  mode's refusal "strict mode: ". `pnj2k::Error`'s own text keeps them.

### Command-line tool

- `pnj2k transcode`, from a Part 1 codestream or a prefix of one to an
  HTJ2K codestream, or from a JP2 file to a JPH file, an output named
  for the other kind refused, with `--layers one|kept|exact`, `--magnitude-bound`,
  `--check`, which decodes both and compares their components and
  samples, `--strict`, which parses the input in strict mode and so
  transcodes it strictly, and `--threads`, every core by default. It prints the
  warnings of the input's lenient decode, as `decode` does, what the
  transcode repaired or carried, the passes the bound drops, and the
  code-blocks of which a layer of `exact` decodes otherwise than the
  input's. `--check` decodes the output strictly, or leniently where the
  transcode carried a flaw into it.

- `pnj2k encode` codes HT code-blocks with `--block-style ht`, or for an
  output named `.jhc` (an HTJ2K codestream) or `.jph` (a JPH file), over
  several layers as `--ht-sets` says; `pnj2k info` names a JPH file, the
  CAP marker segment and the profile an HTJ2K codestream corresponds to.

- `pnj2k info`, describing JPEG 2000 files: the container, image,
  components, tiles, coding style, markers, comments, JP2 header (its
  bits, flags, colour specifications and resolutions among it) and reach,
  as text or JSON, with optional layer ends. The tile-parts and markers
  it counts are the parse's own (`Codestream::markers`), so a length
  that leads to no marker, which the parse searches past, counts as the
  parse reads it, its warning beside.
- `pnj2k decode`, to PNG, PGM, PPM, PNM or PAM at 8 or 16 bits per sample,
  with a reduction, a layer count (at least 1: 0, which is every layer to
  the C API and none to `DecodeRequest::layers`, is a usage error), a
  component range, strict mode, floating point (`--floating-point`),
  conversion to sRGB (`--srgb`) and upsampling (`--upsample`), on every
  core unless `--threads` says otherwise.
- `pnj2k encode`, from PNG, PGM, PPM or PAM images of 8 or 16 bits per
  sample, or PGX components, to codestreams or JP2 files, with Part 1's
  defaults or Second Life's upload profile (`--second-life`) and every
  encoder parameter, on every core unless `--threads` says otherwise, to
  the same file on any number. In a JP2 or JPH file an image's alpha is
  defined as opacity of the whole image, or as `--alpha` says, and a
  PNG whose colour chunks say its colour may not be sRGB's is written
  with its colour space marked unknown (UnkC), with a warning.
- `decode` warns where it writes a JP2 file's premultiplied opacity to
  an alpha that is not premultiplied; `info` names a JPH file's
  application-defined colours, takes the main header's code-block
  style, precincts and packet markers from `Info`, so that past damage
  the parse works around it prints what the parse read, and says the
  quantisation its own walk did not reach is unknown, as are the levels
  of components a COC it did not reach may change.
- Exit code 1 for a file that could not be read, parsed, decoded, encoded
  or written, and 2 for a usage error, an output that names an input
  file among them.

[0.3.0]: https://github.com/AlchemyViewer/pnj2k/releases/tag/v0.3.0
[0.2.0]: https://github.com/AlchemyViewer/pnj2k/releases/tag/v0.2.0
