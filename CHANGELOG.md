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
- `pnj2k_abi_version` and `PNJ2K_ABI_VERSION` in the C API.
