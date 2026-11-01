# Compliance

pnj2k's decoder implementation compliance statement, in the shape ITU-T
T.803 (06/2021) | ISO/IEC 15444-4:2021 gives one in its Annex E, with the
tests behind each entry. Clause and table numbers are T.803's unless they
name T.800. A claim here holds for what the tests show and no further.

## Settings

T.803 B.2.2 asks a statement to note the settings its claims were tested
with. Every claim below holds with the default settings:

- `DecodeRequest::new()`, with `reduce` and `components` set to the
  resolution and components each reference image holds, as B.2.2 allows.
  The 9/7 wavelet then runs in 32-bit floating point, or 64-bit for
  components deeper than 16 bits, and coefficients whose bit-planes are
  not all decoded are reconstructed at the middle of their interval
  (T.800 E.1, r = 1/2), as A.1.7 suggests.
- `Mode::Lenient` and `Mode::Strict` alike: each test runs in both.
- The default `Limits`.

They do not hold with `DecodeRequest::fixed_point`, which runs the 9/7 in
16-bit fixed point for components of up to 8 bits and misses the tightest
limits T.803 sets. The JP2 claim holds with `DecodeRequest::srgb` on too
([JP2 files](#jp2-files)).

For Cclass 0 the test converts the decoder's output as B.2.3 describes:
it decodes the first three components where a colour transform joins
them, as floating-point planes, applies the forward transform (T.800
Formula G-3 or G-9, B.2.3.1.2), rounds, clips and shifts to at most 8 bits
(B.2.3.1.3 to B.2.3.1.5), and crops to the reference (B.2.3.1.7).

## Table E.1

| Cclass | J2K Profile-0 | J2K Profile-1 | HTJ2K DS0-HT | HTJ2K DS0-HM | HTJ2K DS1-HT | HTJ2K DS1-HM |
|---|---|---|---|---|---|---|
| Cclass 0 / Cclass 0h | Supported | Supported | Not supported | Not supported | Not supported | Not supported |
| Cclass 1 / Cclass 1h | Supported | Supported | Not supported | Not supported | Not supported | Not supported |
| Cclass 2 / Cclass 2h | No test suite (below) | No test suite (below) | Not supported | Not supported | Not supported | Not supported |

| File format | |
|---|---|
| JP2 file | Supported, with `DecodeRequest::srgb` on ([JP2 files](#jp2-files)) |
| JPH file | Not supported |

## J2K Profile-0 and Profile-1, Cclass 0 and Cclass 1

Tested against the executable test suite of C.2, in lenient and in strict
mode, by `crates/pnj2k/tests/conformance.rs`:

| Compliance point | Table | Test | What it compares |
|---|---|---|---|
| Profile-0 Cclass 0 | C.1 | `class_0_references_match_at_reduced_resolution`, `class_0_references_match_in_strict_mode` | The 18 reference images of `p0_01` to `p0_16` |
| Profile-1 Cclass 0 | C.4 | the same | The 8 reference images of `p1_01` to `p1_07` |
| Profile-0 Cclass 1 | C.6 | `profile_0_and_1_streams_decode_within_t803_limits`, `profile_0_and_1_streams_decode_in_strict_mode` | Every component the table lists of `p0_01` to `p0_16`: 35 reference images |
| Profile-1 Cclass 1 | C.7 | the same | Every component the table lists of `p1_01` to `p1_07`: 17 reference images |

Each decoded component lies within its reference's peak error and mean
squared error (B.2.4, B.2.5). Cclass 0 compares component 0 at the
resolution its table gives; Cclass 1 every listed component. The
codestreams and references are the ISO/IEC 15444-4 set, version 1.5, as
OpenJPEG's test data repository holds it: `cargo xtask testdata` fetches
it, and CONTRIBUTING.md says how to run the tests, which CI runs on Linux.

Annex A's parameters for these classes (W, H, C, Ncb, Ncomp, Lbody, M, P,
B, TL, L, every progression, tile-part and precinct) all lie within the
default `Limits` and what the decoder implements, as the Cclass 2 table
below sets out. The suite exercises them only as far as its codestreams
reach, and so do these tests.

## Cclass 2

T.803 defines no test suite for Cclass 2 (E.2), so pnj2k makes no Cclass 2
claim. Against Table A.1's Cclass 2 parameters, and Cclass 1's for
comparison, it supports this:

| Parameter | Cclass 1 | Cclass 2 | pnj2k |
|---|---|---|---|
| W × H | 2048 × 2048 | 16384 × 16384 | 65535 × 65535 by default (`max_width`, `max_height`, `max_area`). Decoded into a plane, one 16384 × 16384 component takes 1 GiB of 32-bit samples, the whole of the default `max_decoded_bytes`, which a caller decoding such images raises |
| C | 4 | 256 | 16384 by default (`max_components`) |
| Ncb | 66 048 | 268 468 224 | 2^24 code-blocks in each tile by default (`max_code_blocks`), so a tile of more needs the limit raised; the layout of one tile within 256 MiB by default (`max_layout_bytes`) |
| Ncomp | 256 | 16 384 | 16384, as C |
| Lbody | 2^23 bytes | 2^30 bytes | No limit of its own: the data is read as handed, and what its packets add to a tile's layout counts towards `max_layout_bytes` |
| M | 15 | 30 | 62 bit-planes; a code-block of more decodes its 62 most significant and drops the passes of the rest, as A.1.6 allows |
| P | 16-bit fixed point | 32-bit floating point | 32-bit floating point, 64-bit for components deeper than 16 bits |
| B | 12 | 16 | The 5/3 and the reversible colour transform in integers, for components of 1 to 38 bits |
| TL | 7 | 12 | 32 decomposition levels, any of them discarded |
| L | 255 | 65 535 | 65535 layers |
| Progressions, tile-parts, precincts | All, up to Ncb and Lbody | All, up to Ncb and Lbody | Every progression order and progression order change, every tile-part, every precinct |

The tests above exercise these only as far as the Cclass 0 and 1 suites
do. Beyond them, OpenJPEG's nonregression files
(`crates/pnj2k/tests/nonregression.rs`) hold the decoder to its limits,
with no panic, on damaged and hostile input.

## JP2 files

Tested by Annex G's procedure, in lenient and in strict mode, by
`crates/pnj2k/tests/jp2_reader.rs` (`jp2_files_convert_to_srgb_within_t803_limits`,
`jp2_files_convert_in_strict_mode`). Each of `file1.jp2` to `file9.jp2`,
from the same ISO/IEC 15444-4 set, is decoded at full resolution with
`DecodeRequest::srgb(true)` into 8-bit pixels, RGB or grey as its
reference holds them, and compared with its reference image. All nine lie
within the peak error of 4 G.4.3 allows, in either mode:

| File | Peak error |
|---|---|
| `file1.jp2` | 0 |
| `file2.jp2` | 1 |
| `file3.jp2` | 1 |
| `file4.jp2` | 0 |
| `file5.jp2` | 1 |
| `file6.jp2` | 1 |
| `file7.jp2` | 1 |
| `file8.jp2` | 1 |
| `file9.jp2` | 0 |

The claim holds with `srgb` on, which upsamples subsampled components to
the image's size and converts sYCC and the restricted ICC profiles to
sRGB, and grey to sRGB's greyscale. A decode without it gives the
channels as the file holds them, its palette and channel definitions
applied but neither upsampled nor converted, which Annex G does not test.
Upsampling ignores component registration (CRG): each pixel takes the
sample of its component at or before it on the reference grid, whatever
offsets a CRG marker segment gives.

## HTJ2K and JPH

Not supported. HTJ2K (ITU-T T.814 | ISO/IEC 15444-15) codestreams, and
codestreams whose code-block style asks for HT code-blocks, fail with
`Error::Unsupported`, as do JPH files; the nonregression test holds
OpenJPEG's HTJ2K codestreams and JPH file to that.

## Encoder

Annex D, which is informative, has an encoder compliant when the
reference decoder of ITU-T T.804 | ISO/IEC 15444-5 fully decodes its
codestreams, over the images and parameters it is designed for. pnj2k's
encoder writes every parameter Part 1 lets an encoder choose, as the
README's "Known limits" bound them, with Second Life's upload profile a
preset of them, and has not been run against T.804's reference decoder,
so it makes no Annex D claim. Other decoders stand in for it:

- The `encode` fuzz target checks that every codestream it makes parses
  and decodes in pnj2k's strict mode at every discard and, for Part 1's
  parameters, with every number of layers, that each of Second Life's
  layers ends where the encoder reports, and that a lossless encode
  decodes to its image. The encoder's unit tests decode their codestreams
  in strict mode too.
- `tests/encode_params.rs` encodes valid combinations of the encoder's
  parameters (tiles and tile-parts, levels, code-blocks and every style,
  precincts, progressions and their changes, quantisation, per component,
  layers of every kind, every optional marker, profiles, regions of
  interest, component registration, images of 1 to 38 bits anywhere on
  the grid) and decodes each in strict mode at every reduction and layer
  count, lossless ones exactly; `pnj2k-oracle`'s twin decodes the same
  encodes in OpenJPEG, the 5/3 bit for bit and the 9/7 within 2 of an
  8-bit range, but for the cases below.
- JP2 files the encoder writes parse in strict mode, which holds every
  box to its place and to the codestream, their headers reading back
  through pnj2k's JP2 reader as written: colour specifications
  enumerated and ICC, palettes, component mappings, channel definitions,
  resolutions and bits per component. `pnj2k-oracle`'s `jp2_files` has
  OpenJPEG read a palette image and channel definitions that reorder the
  colours, to the channels pnj2k's reader gives.
- `pnj2k-oracle`'s `encode_quality --check` decodes each encode of a
  sample of Second Life textures in pnj2k's strict mode, in OpenJPEG and
  in the resilience reference (CONTRIBUTING.md); it runs where such a
  sample is at hand, not in CI.

### What OpenJPEG misreads

OpenJPEG 2.5.4 misreads or refuses some valid codestreams the property
test draws, which its twin passes over:

| Codestream | OpenJPEG | T.800 |
|---|---|---|
| RPCL or PCRL where components' separations are not powers of two apart | steps through positions by the smallest precinct step, passing over some precincts' packets | B.12.1.3 visits every position |
| PPM holding the packet headers of tile-parts of several tiles that take turns | takes the headers tile by tile | A.7.4 gives the kth to the kth tile-part in the codestream |
| A tile-part with no bytes after SOD, its packets' headers packed elsewhere and every packet empty | fails the tile | Part 1 allows it |
| A tile holding no sample of a component | fails the tile | Part 1 allows it: B.3's bounds may be empty |
| A region of interest over code-blocks coded with bypass | codes passes without the arithmetic coder from the block's planes less the shift | D.6 counts from the first plane coded |
| Code-blocks of more than 30 bit-planes with the region of interest's shift | refuses them | Part 1 bounds the shift at 255 (37 in Profiles 0 and 1) |
| Samples of more than 16 bits | holds them in 32 bits, its 9/7 in `f32` | Part 1 takes up to 38 bits |

One more the encoder works around: OpenJPEG tests the magnitudes it
decodes, at twice their value, against 2^s for a region of interest's
shift s, so it takes a coefficient outside the region in its top plane for
one of the region. The least shift H.1 allows is as many planes as the
coefficients outside the region reach; pnj2k's encoder writes one more,
which OpenJPEG then reads right and every decoder reads as H.1 has it.

## HTJ2K and JPH

Not supported. HTJ2K (ITU-T T.814 | ISO/IEC 15444-15) codestreams, and
codestreams whose code-block style asks for HT code-blocks, fail with
`Error::Unsupported`, as do JPH files; the nonregression test holds
OpenJPEG's HTJ2K codestreams and JPH file to that.

## Encoder

Annex D, which is informative, has an encoder compliant when the
reference decoder of ITU-T T.804 | ISO/IEC 15444-5 fully decodes its
codestreams, over the images and parameters it is designed for. pnj2k's
encoder writes the parameters the README's "Known limits" list, Second
Life's upload profile a preset of them, and has not been run against
T.804's reference decoder, so it makes no Annex D claim. Other decoders
stand in for it:

- The `encode` fuzz target checks that every codestream it makes parses
  and decodes in pnj2k's strict mode at every discard, that each quality
  layer ends where the encoder reports, and that a lossless encode decodes
  to its image. The encoder's unit tests decode their codestreams in
  strict mode too.
- `tests/encode_params.rs` encodes valid combinations of the encoder's
  parameters and decodes each in strict mode at every reduction and layer
  count, lossless ones exactly; `pnj2k-oracle`'s twin decodes the same
  encodes in OpenJPEG, the 5/3 bit for bit and the 9/7 within 2.
- JP2 files the encoder writes parse in strict mode, which holds every
  box to its place and to the codestream, their headers reading back
  through pnj2k's JP2 reader as written: colour specifications
  enumerated and ICC, palettes, component mappings, channel definitions,
  resolutions and bits per component. `pnj2k-oracle`'s `jp2_files` has
  OpenJPEG read a palette image and channel definitions that reorder the
  colours, to the channels pnj2k's reader gives.
- `pnj2k-oracle`'s `encode_quality --check` decodes each encode of a
  sample of Second Life textures in pnj2k's strict mode, in OpenJPEG and
  in the resilience reference (CONTRIBUTING.md); it runs where such a
  sample is at hand, not in CI.
