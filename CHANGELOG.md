# Changelog

Notable changes to the pnj2k crates. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- A JPEG 2000 Part 1 decoder for codestreams and JP2 files: `probe`,
  `Codestream`, `Decoder` and `DecodeRequest`, giving interleaved 8- and
  16-bit pixels or one plane a component, at any reduced resolution, from
  whole files or prefixes of them, in lenient and strict modes, within
  `Limits`.
- `Codestream::decoded_shape`: the pixel format and size a decode gives,
  from the headers alone.
- An encoder for Second Life's upload profile: `Encoder`, `EncodeParams`,
  `ImageRef`, `Content` and `Weighting`; quality layers sized with every
  header counted, exact pass lengths, distortion-weighted allocation, a
  quality cap, an opaque alpha dropped, data maps without the colour
  transform, lossless normal maps by the smaller transform, an opt-in fill
  under transparent pixels, and `resize` in linear light.
- The C API's encoder: `pnj2k_encoder_new`, `pnj2k_encode`,
  `pnj2k_resize`, `pnj2k_buffer_free` and `pnj2k_encoder_last_error`.
- The C API's decoder (`pnj2k.h`, ABI 1): `pnj2k_probe`; decoders with an
  optional allocator; codestreams parsed once, decoded many times, extended
  over appended bytes and asked their reach; decodes into a caller's buffer
  and stride or into allocated pixels, with discard, components, pixel
  format and row flip; planes; warnings, cancellation tokens and a message
  per decoder. Every struct opens with `struct_size`, statuses are an
  enumeration, and no panic crosses the boundary.
