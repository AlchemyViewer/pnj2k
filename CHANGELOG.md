# Changelog

Notable changes to the pnj2k crates. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - Unreleased

The first release.

### Decoder

- `probe`, `Codestream`, `Decoder` and `DecodeRequest`: a decoder for every
  JPEG 2000 Part 1 codestream and JP2 file, into interleaved 8- or 16-bit
  pixels (`Image`, or the caller's buffer through `ImageMut`) or one plane
  per component (`Planes`), at any reduced resolution, with at most a given
  number of quality layers, for a range of components, with rows flipped,
  with the 9/7 wavelet in 16-bit fixed point on request, and cancellable.
- `Codestream::decoded_shape`, giving a `DecodedShape`: the pixel format
  and size a decode gives, from the headers alone.
- `DecodeRequest::region`: a rectangle of the image decoded alone, its
  samples those of a whole decode, reading only the tiles it touches and
  decoding only the code-blocks and transform samples it needs.
- `DecodeRequest::srgb`: a JP2 file's colours converted to sRGB, and its
  grey to sRGB's greyscale, as ITU-T T.803 Annex G tests a JP2 reader:
  from sYCC, and from restricted ICC profiles (monochrome and
  three-component matrix-based input and display profiles, read by the
  crate itself) through XYZ under D50 and the Bradford adaptation, in
  `f64` and rounded once to the output's depth, opacity left as it is.
  The first colour specification box is the one used.
- `DecodeRequest::upsample`: subsampled components upsampled to the
  image's size, so that `decode` and `decode_into` take them; implied by
  `srgb`.
- `DecodeRequest::executor`, `Executor` and `ScopedThreads`: a decode
  spread over threads, its code-blocks decoded ahead of the transform, its
  pixels, warnings and errors those of a decode on one thread. The
  `parallel` feature implements `Executor` for rayon's `ThreadPool`.
- Prefixes: a file cut short decodes to what its whole packets give.
  `Reach` says how many quality layers the data held for each number of
  discarded levels; `Codestream::reach` says it without decoding, and
  `Codestream::extend` takes a longer prefix of the same data, reading only
  the packets it adds.
- Code-blocks of any depth: one of more than 62 bit-planes, which only a
  large region-of-interest shift gives, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows.
- A codestream that declares Profile 0 or Profile 1 is held to the
  profile's restrictions (T.800 Table A.45): each one it breaks is a
  `Warning::ProfileRestriction`, which strict mode fails on.
- `Mode::Lenient`, which works around truncation and damage and reports
  each workaround as a `Warning` (at most 256 distinct ones per parse or
  decode), and `Mode::Strict`, which fails at the first.
- `Error`, among its variants `Unsupported` for Part 2, HTJ2K, Motion JPEG
  2000 and JPX files a JP2 reader cannot read, `LimitExceeded`,
  `OutOfMemory` where the system refuses a decode's memory, `DataMismatch`
  and `Cancelled`.
- `Limits` on the image's size, components and tiles, the code-blocks and
  precincts per tile, the bytes of a tile's layout (`max_layout_bytes`),
  the bytes of samples a decode holds, and the progression volumes a
  tile's walk takes from its POC segments (`max_progression_volumes`), past
  which a decode warns (`Warning::TooManyVolumes`) rather than fails; in
  the C API, `pnj2k_parse_params.max_progression_volumes`, where its
  reserved field was.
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
  `PNJ2K_WARNING_MISPLACED_BOX` in C), and a header box after the
  codestream box is read. An image header box whose size is not SIZ's,
  and a channel definition box that names a channel the image does not
  have, are warned of too (`Warning::InvalidBox`;
  `PNJ2K_WARNING_INVALID_BOX` in C).
- Vector kernels for SSE2 to AVX-512, NEON and WebAssembly simd128 through
  `fearless_simd`, chosen at run time, each giving what its scalar form
  gives bit for bit.

### Encoder

- `Encoder`, `EncodeParams`, `ImageRef`, `Content` and `Weighting`: an
  encoder for Second Life's upload profile, lossy or lossless, through
  `Encoder::encode` or into the caller's buffer through
  `Encoder::encode_into`. Quality layers land on their byte targets with
  every header counted; passes are cut at exact lengths and allocated by
  weighted distortion, with T.800's contrast sensitivity weights by
  default; a quality cap; an opaque alpha dropped; data maps coded without
  the colour transform; lossless normal maps with the colour transform an
  estimate says codes smaller; an opt-in fill under transparent pixels;
  packet lengths (PLT) on request; comments written in Latin-9.
- `resize`, and `EncodeParams::resize`: resampling in linear light for
  colour, with normal maps renormalised.
- The feature `unstable-measure`, outside semantic versioning: `Report`,
  `Encoder::report`, `EncodeParams::chroma_weights`,
  `EncodeParams::pass_skipping` and `EncodeParams::bypass`, for the
  repository's measurement tools.

### C API

- `pnj2k.h`, ABI 2 (`pnj2k_abi_version`, `PNJ2K_ABI_VERSION`), with the
  structs' layouts of 64-bit targets, the only ones the library builds for.
- The decoder: `pnj2k_probe`; decoders with an optional allocator
  (`pnj2k_decoder_new`, `pnj2k_decoder_free`); `pnj2k_decode` and
  `pnj2k_decode_planes`, into a caller's buffer and stride or into
  allocated pixels (`pnj2k_image_free`, `pnj2k_planes_count`,
  `pnj2k_planes_get`, `pnj2k_planes_free`), of the whole image or a
  region of it, converted to sRGB (`PNJ2K_SRGB`) or upsampled
  (`PNJ2K_UPSAMPLE`) on request; codestreams parsed once with limits
  (`pnj2k_codestream_parse`, `pnj2k_parse_params`), decoded many times,
  extended over appended bytes, and asked their information,
  components, comments, image layout and reach; warnings and a message
  per decoder; cancellation tokens (`pnj2k_cancel_new` and the rest); a
  decode spread over `pnj2k_decode_params.threads` threads, which the
  `parallel` feature keeps in a pool per decoder.
- The encoder: `pnj2k_encoder_new`, `pnj2k_encode`, `pnj2k_resize`,
  `pnj2k_buffer_free`, `pnj2k_encoder_free` and
  `pnj2k_encoder_last_error`. A comment is taken as UTF-8 and written in
  Latin-9, and the rate is above 0 and at most 1.
- Conventions: every struct opens with `struct_size` and names its padding
  as reserved fields; statuses are `uint32_t` values with named constants
  (`pnj2k_status_message` describes each); decode flags use bits 0 to 4
  and encode flags bits 16 and up; an image or buffer still holding the
  library's memory is refused until freed; every stride and size is
  checked; no panic crosses the boundary. `pnj2k_version` gives the
  library's version.

### Command-line tool

- `pnj2k info`, describing JPEG 2000 files: the container, image,
  components, tiles, coding style, markers, comments, JP2 header (its
  bits, flags, colour specifications and resolutions among it) and reach,
  as text or JSON, with optional layer ends.
- `pnj2k decode`, to PNG, PGM, PPM, PNM or PAM at 8 or 16 bits per sample,
  with a reduction, a layer count, a component range, strict mode, fixed
  point, conversion to sRGB (`--srgb`) and upsampling (`--upsample`).
- `pnj2k encode`, from PNG, PGM, PPM or PAM images of up to 8 bits per
  sample to codestreams in Second Life's upload profile, with the
  encoder's options.
- Exit code 1 for a file that could not be read, parsed, decoded, encoded
  or written, and 2 for a usage error.
