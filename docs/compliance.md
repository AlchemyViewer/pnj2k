# Compliance

This is pnj2k's formal compliance statement: which parts of the JPEG 2000
conformance tests it passes, and the test behind each claim. It is written for
people who need to check that.

**In short,** with the [settings below](#settings), pnj2k passes the official
conformance tests for JPEG 2000 Profiles 0 and 1, JP2 files, HTJ2K and JPH
files, in both lenient and strict mode. [Table E.1](#table-e1) is the summary.
If you want to know whether your files will work, read
[support.md](support.md) instead.

The statement follows Annex E of ITU-T T.803 | ISO/IEC 15444-4. Clause and
table numbers refer to T.803 (02/2024) | ISO/IEC 15444-4:2024 unless T.800 is
named explicitly. Claims apply only to the configurations and inputs described
here.

The claims were first made under T.803 (06/2021). The tests still hold
`p0_05` and `p1_03` to its class 1 limits, which are stricter than 02/2024's
([below](#j2k-profile-0-and-profile-1-cclass-0-and-cclass-1)). Every other
limit they hold is 02/2024's.

## Settings

T.803 B.2.2 asks a statement to note the settings its claims were tested
with. Every claim below holds with these settings:

- `DecodeRequest::new().fixed_point(false)`, with `reduce` and
  `components` set to the resolution and components each reference image
  holds, as B.2.2 allows. The 9/7 wavelet then runs in 32-bit floating
  point, or 64-bit for components deeper than 16 bits, and coefficients
  whose bit-planes are not all decoded are reconstructed at the middle of
  their interval (T.800 E.1, r = 1/2), as A.1.7 suggests. In the C API
  that is `PNJ2K_FLOATING_POINT`, and `--floating-point` to
  `pnj2k decode`.
- `Mode::Lenient` and `Mode::Strict` alike: each test runs in both.
- The default `Limits`.

One of these is not a decode's default. Left to itself, a decode runs the
9/7 wavelet of components of up to 8 bits in 16-bit fixed point, which is
faster ([performance.md](performance.md)) and lies within about a code
value of floating point, but in floating point where the packets it reads
hold data fine enough for fixed point's own rounding to count
([architecture.md](architecture.md)). That holds where the image lies
within its components' range. A codestream that decodes to samples far
outside it, as a truncated one often does and a damaged one may though it
parses without a warning, saturates fixed point past about 1.3 times the
range from its middle, and samples beside such an area may lie tens of
code values from floating point's (`DecodeRequest::fixed_point`). The Cclass 1 and Cclass 1h claims
hold with the default too ([below](#the-default-in-fixed-point)), and the Cclass 1HF and
Cclass 1HFh claims were tested both ways. The others were tested in
floating point alone: the Cclass 0 test converts floating-point planes,
which fixed point does not give. An
image's alpha, the second component of two or the fourth of four, runs in
floating point either way, as do a component whose decode synthesises
no level, its lowest resolution alone, and a decode to an image of 32 by
32 pixels or fewer. The 5/3
wavelet and components deeper than 8 bits decode the same either way. The
JP2 claim also applies with `DecodeRequest::srgb` enabled
([JP2 files](#jp2-files)).

For Cclass 0 the test converts the decoder's output as B.2.3 describes:
it decodes the first three components where a colour transform joins
them, as floating-point planes, applies the forward transform (T.800
Formula G-3 or G-9, B.2.3.1.2), rounds, clips and shifts to at most 8 bits
(B.2.3.1.3 to B.2.3.1.5), and crops to the reference (B.2.3.1.7).

## Table E.1

| Cclass | J2K Profile-0 | J2K Profile-1 | HTJ2K DS0-HT | HTJ2K DS0-HM | HTJ2K DS1-HT | HTJ2K DS1-HM |
|---|---|---|---|---|---|---|
| Cclass 0 / Cclass 0h | Supported | Supported | Supported | Supported | Supported | Supported |
| Cclass 1 / Cclass 1h | Supported | Supported | Supported | Supported | Supported | Supported |
| Cclass 1HF / Cclass 1HFh ([below](#cclass-1hf-and-cclass-1hfh)) | No test suite | Supported | No test suite | No test suite | Supported | No test suite |
| Cclass 2 / Cclass 2h | No test suite (below) | No test suite (below) | No test suite (below) | No test suite (below) | No test suite (below) | No test suite (below) |

| File format | |
|---|---|
| JP2 file | Supported, with `DecodeRequest::srgb` on ([JP2 files](#jp2-files)) |
| JPH file | Supported ([HTJ2K and JPH](#htj2k-and-jph)) |

## J2K Profile-0 and Profile-1, Cclass 0 and Cclass 1

Tested against the executable test suite of C.2, in lenient and in strict
mode, by `crates/pnj2k/tests/conformance.rs`:

| Compliance point | Table | Test | What it compares |
|---|---|---|---|
| Profile-0 Cclass 0 | C.1 | `class_0_references_match_at_reduced_resolution`, `class_0_references_match_in_strict_mode` | The 18 reference images of `p0_01` to `p0_16` |
| Profile-1 Cclass 0 | C.4 | the same | The 8 reference images of `p1_01` to `p1_07` |
| Profile-0 Cclass 1 | C.6 | `profile_0_and_1_streams_decode_within_t803_limits`, `profile_0_and_1_streams_decode_in_strict_mode` | Every component the table lists of `p0_01` to `p0_16`: 35 reference images |
| Profile-1 Cclass 1 | C.7 | the same | Every component the table lists of `p1_01` to `p1_07`: 17 reference images |

Each decoded component meets the peak-error and mean-squared-error limits
its table gives, measured as B.2.4 and B.2.5 define. Cclass 0 compares component 0 at the resolution
specified in its table. Cclass 1 compares every listed component.
The codestreams and references are version 1.5 of the ISO/IEC 15444-4 set
from OpenJPEG's test data repository. `cargo xtask testdata` fetches them.
[CONTRIBUTING.md](../CONTRIBUTING.md) gives the test commands. CI runs them
on Linux.

The default `Limits` and decoder support cover Annex A's parameters for
these classes, W, H, C, Ncb, Ncomp, Lbody, M, P, B, TL, L, progressions,
tile-parts and precincts, but at one edge
([behaviour.md](behaviour.md#compliance-classes)). A tile is laid out
whole, every component and resolution whatever a decode discards, within
`max_layout_bytes`: 256 MiB by default, about four million code-blocks
at one precinct to a resolution. A tile past that is refused
(`Error::LimitExceeded`), where A.1.2, A.1.3 and A.1.5 have a decoder
decode a codestream past its class's sizes at a lower resolution, or up
to its class's Ncb or Lbody. Inside Cclass 1's sizes only precincts of a
few samples come near it: 2048 × 2048 samples of four components in
precincts of 4 × 4 samples pass it.

A tile's walk takes up to 2,387,055 progression volumes from its POC
segments by default (`max_progression_volumes`): a full segment of 9,361
in each of the 255 tile-part headers a tile can have, the most a
conforming codestream gives a tile. So no packet is skipped for the
number of progression order changes, as A.1.11 asks of a decoder above
Cclass 0.

The Cclass 2 table below gives the bounds.
The tests establish coverage only for combinations present in the suite.
Its streams hold code-block styles 0x00, 0x04, 0x05, 0x0A, 0x10, 0x19,
0x20, 0x28 and 0x34, and not selective arithmetic coding bypass alone or
with predictable termination, which pnj2k decodes with its specialised
decoder (but in strict mode, under the flag, with the generic one). The unit tests hold both Tier-1 decoders, over all 64 styles, to
a code-block encoder written from T.800 Annexes C and D alone
(`tier1/reference.rs`), which shares none of their tables or pass
schedule.

T.803 (02/2024) allows `p0_05` and `p1_03` more mean squared error at
Cclass 1 than these limits and changes no other of them, so the claims
hold under it too. It adds Cclass 1HF and 1HFh
([below](#cclass-1hf-and-cclass-1hfh)).

### The default, in fixed point

The settings above ask for floating point. Left at its default, a decode
meets the Cclass 1 limits of the 23 codestreams too, and the Cclass 1h
limits of the 40 HTJ2K ones, in lenient and in strict mode
(`the_default_fixed_point_decodes_within_t803_limits`). The default runs
the 9/7 in 16-bit fixed point but where a decode's data is fine, and
T.803's codestreams are quantised finely: whole, 22 of the 23 decode in
floating point by default, `p1_05` in fixed point, and 39 of the 40
HTJ2K ones, `ds1_ht_05_b11` in fixed point. A prefix of each takes
floating point where the data it holds is that fine and keeps fixed point
where it is coarser, and the prefixes are held to floating point's decode
of them (`prefixes_decode_alike_in_fixed_and_floating_point`).

`p0_05` and `p1_03` leave the least room: both are quantised finely
enough that their limits lie near what a decoder's own rounding costs.
The default decodes both in floating point. Peak error and mean squared
error, where either arithmetic is nearest its limit, fixed point's as it
decodes them where nothing sends them to floating point:

| Component | Floating point | Fixed point | Limit, 06/2021 | Limit, 02/2024 |
|---|---|---|---|---|
| `p0_05` 2 | 1, 0.229 | 1, 0.229 | 2, 0.269 | 2, 0.317 |
| `p1_03` 1 | 1, 0.194 | 1, 0.199 | 2, 0.210 | 2, 0.280 |
| `p1_03` 2 | 1, 0.180 | 1, 0.187 | 1, 0.200 | 1, 0.267 |

Fixed point's samples lie 0.06 to 0.1 code values RMS from floating
point's in a component, and up to 0.17 in the red and blue an
irreversible colour transform makes of three; their mean is floating
point's ([architecture.md](architecture.md)). On `p1_05` and
`ds1_ht_05_b11`, which the default decodes in fixed point, that puts its
mean squared error against the reference images 0.9 to 2.6% above
floating point's.

### The reference images and the 9/7's K

T.803's reference images were made with the 9/7's 2/K taken as
13318/8192, which is 2/K rounded to 13 fraction bits: 1/K is then
0.8128662 where T.800 Table F.4 gives 0.8128931, and a high-pass sample
comes out about 0.0033% smaller. OpenJPEG 2.5.4 takes that constant
on purpose: its source says that T.800's value fails the conformance
tests on mean squared error and peak. pnj2k follows Table F.4, as
OpenHTJ2K does.

So on 16 component rows of the Part 1 codestreams `p0_04`, `p0_05`,
`p0_06`, `p1_02`, `p1_03` and `p1_04`, pnj2k's decode in floating point
lies a little further from the reference than the nearer of OpenJPEG and
OpenHTJ2K: by up to 0.7% in mean squared error (`p0_06`'s component 1),
under 0.12% but for `p0_06`, with the same peak error. Where pnj2k's and
OpenJPEG's samples differ, OpenJPEG's is nearer the reference on most of
them: 4,291 of 5,068 in `p1_04`. On 13 rows of the DS0 and DS1 HTJ2K
sets made from these codestreams, against OpenHTJ2K, the gap is under
0.007% but for `p0_06`'s component 0, of a region of interest, at 0.03%.

With 1/K taken as 13318/16384 in pnj2k's synthesis, in an experiment not
kept, those rows came within 0.021% of the nearer decoder, a few samples
each, and `p0_06`'s component 0 ahead of both. But seven rows moved the
other way by about 0.02%, where OpenHTJ2K had been nearer than OpenJPEG,
`p1_03`'s component 1, the tightest of T.803's margins, among them.
Against original images the constant changes nothing: 30 Second Life
textures, encoded by pnj2k and by OpenJPEG at 0.25, 1 and 4 bits a
pixel, decode to within 0.0002 dB of the same PSNR with either 1/K. So
pnj2k keeps Table F.4. Every one of these rows lies well within T.803's
limits, which the tests above hold.

### The irreversible colour transform's factors

T.800 G.3.2 gives the inverse ICT's green factors to five decimals,
0.34413 and 0.71414, and says that its formulae "do not imply a required
precision for the coefficients". They are BT.601's: 0.114 times 1.772
and 0.299 times 1.402, each over 0.587. Components of more than 16 bits,
which the 9/7 synthesises in `f64` and the encoder analyses in `f64`,
take both directions' factors worked out from BT.601's weights, so that
the encoder's forward transform and the decoder's inverse undo each other
to the precision of `f64`. With both rounded to six decimals they did so
only to about a millionth of the range: a 32-bit colour round trip at a
quarter of a code value's step came back about 2,480 code values off,
and now comes back 13 to 19 off, its quantisation through the inverse's
gain.

Components of up to 16 bits, in `f32` and in 16-bit fixed point, keep
BT.601's factors to six decimals, 0.344136 and 0.714136, and the
encoder's forward ones likewise: there the rounding is under 0.04 of a
code value. The exact factors there moved one sample in about a million
by a code value, over the OpenJPEG conformance and nonregression sets,
T.803's codestreams, the HTJ2K codestreams and 532 textures, leaving
about as many component planes nearer OpenJPEG's decode as further and
the squared error to it 0.04% larger over all; and they changed a
quarter to a third of texture encodes by a few bytes, for no measurable
quality.

## Cclass 1HF and Cclass 1HFh

T.803 (02/2024) adds two classes (Table A.3): Cclass 1HF, which is
Cclass 1 with the decoded bit-plane guarantee M raised from 15 to 20, and
Cclass 1HFh, which is Cclass 1h with M and MMAGB raised to 20. Its test
suite (C.2.5) is two codestreams of Profile 1, `hifi_p1_02.j2k` of
Part 1 and `hifi_ht1_02.j2k` of HTJ2K, held to the same three reference
images. Each is 128 × 128, of three 12-bit components through the 9/7
and the irreversible colour transform, and quantised so finely that its
sub-bands reach 20 bit-planes. In a decoder whose inverse transforms run
in 16-bit fixed point, much of the error would then be those
transforms' own (A.2).

`crates/pnj2k/tests/conformance.rs` holds both to Table C.8's limits,
in lenient and in strict mode, decoded by default and in floating point
(`hifi_streams_decode_within_t803_limits`). Peak error and mean squared
error, in 12-bit code values:

| Component | `hifi_p1_02` | Limit | `hifi_ht1_02` | Limit |
|---|---|---|---|---|
| 0 | 28, 36.9 | 43, 80 | 32, 39.0 | 47, 82 |
| 1 | 18, 19.1 | 33, 62 | 21, 21.7 | 36, 65 |
| 2 | 23, 29.3 | 38, 72 | 27, 42.9 | 42, 86 |

The two decodes give the same samples, and the test holds them to that.
A decode runs the 9/7 in 16-bit fixed point only for components of up
to 8 bits, so these of 12 take 32-bit floating point whatever the
request asks. This class therefore does not exercise pnj2k's fixed
point; the Cclass 1 and 1h claims above do, at 8 bits.

`hifi_streams_reach_past_class_1` holds what the codestreams declare.
Both quantise sub-bands to 20 bit-planes, past the 15 Cclass 1
guarantees and within the 62 pnj2k decodes. The Part 1 codestream
declares nothing of Part 15. The HTJ2K one declares HT code-blocks
alone, which makes it of DS1-HT, and a magnitude bound B of 14 (T.814
A.3), within the class's MMAGB of 20. T.803 gives the classes no
codestream of Profile 0 or of mixed code-blocks, so Table E.1 makes no
claim for Profile-0, DS0-HT, DS0-HM or DS1-HM.

The codestreams and references are in the JPEG committee's repository,
at the commit the HTJ2K codestreams are fetched from: `cargo xtask
testdata` fetches them with those, and `PNJ2K_HTJ2K_CONFORMANCE` names
them. The `files` directory of T.803's 2024 electronic attachment holds
the same files, byte for byte, and can be named instead. C.2.5.1 places
the codestreams in `codestreams_profile1`; both hold them in
`codestreams_hifi`.

## Cclass 2

T.803 defines no test suite for Cclass 2 (E.2), so pnj2k makes no Cclass 2
claim. Against Table A.1's Cclass 2 parameters, and Cclass 1's for
comparison, it supports this:

| Parameter | Cclass 1 | Cclass 2 | pnj2k |
|---|---|---|---|
| W × H | 2048 × 2048 | 16384 × 16384 | 65535 × 65535 by default (`max_width`, `max_height`, `max_area`). Decoded into a plane, one 16384 × 16384 component takes 1 GiB of 32-bit samples, the whole of the default `max_decoded_bytes`, which a caller decoding such images raises |
| C | 4 | 256 | 16384 by default (`max_components`) |
| Ncb | 66 048 | 268 468 224 | The layout of one tile within 256 MiB by default (`max_layout_bytes`), about four million code-blocks at one precinct to a resolution, which a tile meets before the 2^24 code-blocks of `max_code_blocks`; a tile past either is refused, not decoded up to its Ncb-th code-block, so a tile of more needs both raised |
| Ncomp | 256 | 16 384 | 16384, as C |
| Lbody | 2^23 bytes | 2^30 bytes | No limit of its own: the data is read as handed, and what its packets add to a tile's layout counts towards `max_layout_bytes` |
| M | 15 | 30 | 62 bit-planes; a code-block of more decodes its 62 most significant and drops the passes of the rest, as A.1.6 allows |
| P | 16-bit fixed point | 32-bit floating point | 32-bit floating point, 64-bit for components deeper than 16 bits |
| B | 12 | 16 | The 5/3 and the reversible colour transform in integers, for components of 1 to 38 bits |
| TL | 7 | 12 | 32 decomposition levels, any of them discarded |
| L | 255 | 65 535 | 65535 layers |
| Progressions, tile-parts, precincts | All, up to Ncb and Lbody | All, up to Ncb and Lbody | Every progression order and progression order change, every tile-part, every precinct; a tile's walk takes up to 2,387,055 progression volumes from its POC segments by default (`max_progression_volumes`), the most a conforming codestream gives a tile |

The tests above exercise these only as far as the Cclass 0 and 1 suites
do. Beyond them, OpenJPEG's nonregression files
(`crates/pnj2k/tests/nonregression.rs`) hold the decoder to its limits,
with no panic, on damaged and hostile input.

## JP2 files

Tested by Annex G's procedure, in lenient and in strict mode, by
`crates/pnj2k/tests/jp2_reader.rs` (`jp2_files_convert_to_srgb_within_t803_limits`,
`jp2_files_convert_in_strict_mode`). Each of `file1.jp2` to `file9.jp2`,
from the same ISO/IEC 15444-4 set, is decoded at full resolution with
`DecodeRequest::srgb(true)` into 8-bit pixels, and compared with its
reference image, which is RGB: a greyscale decode is compared with each
of the reference's three channels. All nine lie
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

The claim requires `srgb`. This option upsamples components to the image's
default size (T.800 I.5.3.1.1: the reference grid divided by the greatest
common divisor of every component's subsampling, the grid itself in each
of the nine files, which hold a component not subsampled), converts sYCC
and restricted ICC profiles to sRGB, and converts grey to sRGB greyscale. Without it, decoding applies palettes and channel
definitions but does not upsample or convert colour, which Annex G does
not test. Each pixel uses its component's sample at or before that pixel
on the reference grid, whatever registration offsets CRG gives.

`DecodeRequest::interpolate` (`PNJ2K_INTERPOLATE`, `--interpolate`)
interpolates between a subsampled component's samples instead, and places
them by the CRG offsets; a component a palette looks up holds indices and
is repeated all the same. T.803 G.3 leaves the upsampling method open, and
T.800 A.9.1 has CRG change nothing a decoder decodes, but the claim is
made without the option: `file3.jp2`, the one file of the nine with
subsampled components, then differs from its reference image by up to 110,
since the reference repeats samples. The other eight are as above.

## HTJ2K and JPH

HTJ2K codestreams (ITU-T T.814 | ISO/IEC 15444-15) decode, whether a
tile-component's code-blocks are all of one kind or of both: the derived
sets DS0-HT, DS0-HM, DS1-HT and DS1-HM of T.803 Table 1, at an MMAGB
limit of 62 bit-planes, which takes every test codestream.
`crates/pnj2k/tests/conformance.rs` holds the 40 codestreams of T.803's
BSETs (C.2.1.1 and C.2.2.1), the three of both kinds of code-block among
them, to the references and limits of the Part 1 streams they were
transcoded from, in lenient and in strict mode:

- Cclass 1h: every codestream, each component within Table C.6 or C.7's
  limits and what Table C.1bis or C.4bis adds for the passes its
  transcoding dropped.
- Cclass 0h: the codestream of each BSET with the largest MAGB, of HT
  code-blocks alone and of both kinds, which is the one a decoder of this
  precision is tested on (T.803 B.2), within Tables C.1 and C.4's limits.
  `ds0_ht_03_b11` and `ds0_ht_15_b11`, of a smaller MAGB, drop passes
  from a region of interest that the class 0 reference is cropped to, and
  are 0.43 in mean squared error there against an allowance of 0.15,
  which their error over the whole component, 0.11, is within.

T.803 gives DS1-HM no codestreams of its own: a decoder that claims it
is tested on DS1-HT's and DS0-HM's (E.2).

The 25 codestreams whose transcoding dropped no pass decode to the
samples the Part 1 streams decode to, the mixed ones among them, in
fixed and in floating point
(`htj2k_streams_that_dropped_nothing_decode_as_their_part_1_streams`).

The suite reaches as far as its codestreams' CAP marker segments declare
(T.814 A.3), which `htj2k_streams_declare_how_far_they_reach` holds: 37
of HT code-blocks alone and 3 that may hold both kinds in a
tile-component, none of the HTDECLARED set alone; none that may hold
more than one HT set in a code-block (MULTIHT); and a magnitude bound B
of at most 18 bits. Past that the evidence is this crate's own: what its
encoder writes with several HT sets to a code-block decodes as it was
coded (`crates/pnj2k/src/encoder/tests/ht.rs`); both HT block decoders
decode as a decoder written from T.814 clause 7's procedures alone does
(`crates/pnj2k/src/tier1/ht/reference.rs`) wherever it gives values
that the 62 bit-planes they hold take, and report damage wherever it
reaches error() or gives no value, on the encoder's sets of every shape
a code-block has and on random and changed segments, some ten thousand
in the ordinary suite and 1.2 million in its ignored sweeps; and
`crates/pnj2k/tests/mixed_blocks.rs` holds Part 1 code-blocks whose
lengths read as an HT code-block's, in one layer and in two
([behaviour.md](behaviour.md)).

The codestreams are the JPEG committee's, at
<https://gitlab.com/wg1/htj2k-codestreams>; `cargo xtask testdata`
fetches them at a pinned commit, and `PNJ2K_HTJ2K_CONFORMANCE` names
them.

A decoder takes one HT set of a code-block (T.814 7.1.1), and pnj2k takes
the last that has a cleanup pass within the layers decoded: of a
codestream that holds several, the most precise. Strict mode holds every
HT segment of those layers, of the set taken and of those it supersedes,
to the rules 7.1.1 and B.3 give a segment, and the MagSgn and SigProp
bytes it reads to the stuffing of 7.1.2 and 7.1.5
([behaviour.md](behaviour.md)). Either mode holds the cleanup
magnitudes of the set decoded to the bit-planes 7.6 gives them, none
above the sub-band's Mb and region-of-interest shift together, and takes
a set whose magnitudes reach above them for damage. Strict mode holds
them to the MAGBP set the CAP marker segment declares (A.3.7), 8.7.3 as
printed: below 2^B, and under
the irreversible wavelet below 2^min(31, B + nb - 1), nb the sub-band's
decomposition level, where B is 31 or less. It holds each quad whose
exponent bound U_q lies above its predictor to the largest exponent of
its samples (7.3.2), its residual the least that holds them (7.3.7).
Lenient mode, whose decode these do not change, does not look for them.
`an_exponent_bound_past_every_exponent_is_a_fault_of_a_strict_decode`,
in `crates/pnj2k/src/encoder/ht/tests.rs`, codes quads whose bound
passes them and holds both block decoders to the fault.
`an_ht_magnitude_past_mb_is_damage` and
`an_ht_magnitude_past_the_magnitude_bound_fails_strict_mode`, in
`crates/pnj2k/src/decoder/tests.rs`, decode codestreams whose QCD gives
a bit-plane too few or whose Ccap15 a bound too low, the second under
both wavelets, in both modes;
`ht_magnitudes_past_their_bands_bit_planes_are_damage`, in
`crates/pnj2k/src/transform/tests.rs`, decodes ones whose magnitudes
would take the 32-bit 5/3 past 32 bits; and
`a_cleanup_magnitude_past_mb_is_damage` and
`a_cleanup_magnitude_past_magb_is_a_fault_of_a_strict_decode`,
in `crates/pnj2k/src/tier1/ht/tests.rs`, hold both block decoders to
them. Every T.803 HTJ2K codestream, BSET, HiFi and JPH, keeps its
magnitudes at least a bit inside both.

### Transcoding from Part 1

The transcoder (`transcode`) writes a Part 1 codestream as an HTJ2K one
whose code-blocks hold the quantised values the input's passes decode
to. Its output decodes, in pnj2k, to the input's samples bit for bit:
`tests/transcode.rs` holds every Profile 0 and Profile 1 stream to that
in all three forms of `Layers`, and in `Layers::Exact` at every layer
count too. With `Layers::Kept` and `Layers::Exact` the output is in the
set CPF_N of T.814 8.8, named in a CPF marker segment: each packet holds
the input's passes, and a code-block's last HT cleanup pass is the
input's last cleanup pass. The bit-planes above a code-block's first HT
set are counted with its zero bit-planes but for the placeholder passes
that keep it in the packets that held it, as T.803's BSETs, which carry
CPF, count them. `Layers::One`, one layer, is not in CPF_N and writes no
CPF.

A transcode keeps the mode the codestream was parsed in. A strictly
parsed codestream is refused, with `Error::Strict` of the same warning,
what a strict decode of it refuses: among it a code-block declaring
predictable termination whose segments end otherwise (T.800 D.4.2), a
code-block's bytes in a packet that end with 0xFF (B.10.7), and an SOP
marker segment numbered otherwise than its packet (A.8.1), which a
lenient decode does not look for. A leniently parsed one is transcoded
wherever a lenient decode of it succeeds, and decodes, at every
resolution and every layer the transcode keeps, to the samples that
decode gives; the output has those three written again conforming: the
HT code-blocks are coded afresh, their style declares no termination,
and SOP numbers the packets written.
`a_strict_codestream_transcodes_strictly` holds an input of each, in
every form and on threads, to both.

What a lenient decode works around, a lenient transcode repairs where a
repair leaves the samples as they are, so that the output conforms, and
carries otherwise, and `TranscodeReport` gives the decode's warnings and
what it repaired or carried (`Repairs`). Where the parse worked around
damage to the headers (segments misplaced, repeated, unknown or of a
wrong length, bits and values T.800 reserves, TLM, PLM or PLT that do
not describe the codestream, tile-parts out of order, misnumbered, of a
wrong length or of a tile the image lacks), the output's headers are
made again from what the parse took, which is what a decode reads: SIZ,
each tile's coding parameters (the main header's, and a tile's own where
they differ, in its first tile-part), comments and registration offsets,
and each tile's tile-parts in the order a decode reads them, a tile's
past the 255 Table A.5 numbers folded into its 255th; a tile the
codestream holds no tile-part of, which B.11 does not allow and a decode
gives as the middle of each component's range, becomes a tile-part of no
packets, which decodes so too. Where the output is `Layers::Kept` or
`Layers::Exact`, it is in CPF_N all the same: the input with its headers
so mended is a conforming C1, whose 8.8 transcoding the output is; of an
input that breaks the profile its Rsiz declares, CPF names none (Rsiz
0's). Damaged packets are written again as Tier-2's lenient read
recovers them, the read recording each packet the damage leaves unread,
which the transcode writes empty, as no decode gives it anything, so
that the packets after it keep their places. A damaged code-block is
coded again from its lenient decode, ended where the decode ends it (a
segmentation symbol, passes past the bit-planes). The JP2 header boxes
of a JPH file are the JP2 file writer's, of the header the parse read;
where the writer refuses that header, they say what a lenient decode uses
of it (a palette it applies, its channels in the order it gives them), so
that a decode into pixels gives what one of the input does, and what a
JPH file has no way to say is left out and reported carried.
`marker_segments_a_parse_works_around_are_written_again`,
`tile_parts_out_of_place_are_written_in_the_order_a_decode_reads_them`,
`a_missing_tile_is_written_as_one_of_no_packets`,
`a_codestream_that_breaks_its_profile_names_none`,
`damaged_packets_are_written_as_a_lenient_read_recovers_them` and the
tests beside them in `transcoder/lenient_tests.rs` hold each kind of
damage to an output that parses and decodes strictly, with no warning,
to the input's lenient samples, at every resolution and, for
`Layers::Exact`, every layer, alone and on threads. A codestream whose
parse works around nothing has its headers copied as before, to the
same bytes: every transcode of T.803's streams, OpenJPEG's conformance
and nonregression files and a 532-texture corpus that parse with no
warning is byte for byte what it was before these repairs.

Under a region-of-interest shift past a subband's Mb, which T.800 H.2.2
allows, a code-block's passes can give a coefficient of the background
bits from 2^Mb, which no conforming encoder writes (E-2) and H.1
discards: a decode cuts them and warns (`Warning::BackgroundPastMb`).
The transcoder decodes and codes each code-block itself, and cuts such
bits in each of its decodes of a block, as a decode does, before it
codes the block again, which gives H.1's coefficients and a conforming
block; a strict transcode refuses the block, with
`Error::Strict(BackgroundPastMb)`, as a strict decode does. A transcode
without such a shift pays one compare a code-block decode.
`background_bits_past_mb_under_a_region_shift_are_cut` holds the
reviewer's case, an 8 by 8 image whose RGN shift is raised from 4 by its
Mb of 8, under the 5/3 and the 9/7, to the cut in every form and on
threads, and the same image, its shift raised to Mb or past it without
reaching the background's bits, to an exact transcode.

T.800 G.2 and G.3 give the colour transform three components of the
same separation on the reference grid and the same bit depth, and the
RCT the 5-3 wavelet and the ICT the 9-7. Where a COD names it for fewer
components, or for three that differ in separation or wavelet, a decode
skips it (`Warning::ColourTransformSkipped`), and where they differ in
bit depth applies it all the same (`Warning::ColourTransformDepth`); a
strict decode refuses both, and so does a strict transcode. A lenient
transcode writes a transform the decode skips as none, in the main
header's COD where every tile that takes it skips it and in a tile's own
COD, so that the output conforms and decodes to the same samples, as
OpenJPEG's nonregression `123.j2c`, of one component, now does. Where it
writes `Layers::Kept` or `Layers::Exact`, the output is in CPF_N all the
same: it is the T.814 8.8 transcoding of the input with that byte
mended, a conforming codestream of the same profile that decodes to the
same samples. Where some tiles apply the main header's transform and
others skip it, the headers are made again, the tiles that skip it given
a COD of their own that names none, which Ccap15's bit 11 says (T.814
A.3.5): the input with those CODs is the conforming C1. A transform of
other bit depths has no repair that keeps the samples: a lenient
transcode carries it, the output's COD naming it, so that a lenient
decode of the output applies it as one of the input does, and a strict
decode refuses it; `Repairs::carried` says so. Packets in RPCL or
PCRL order over a component sampled other than by powers of two
(B.12.1.3, B.12.1.4) are written in CPRL order, which B.12.1.5 allows
over any sampling, under a tile POC of that one volume, each the read
took as it was and the rest empty, in the tile's first tile-part; and
progression changes past the codestream's limits are cut to those a
decode walks. Both outputs conform.
`a_colour_transform_a_decode_skips_is_written_as_none` holds one
component, a component subsampled, tiles of their own COD and a tile's
own COC to that, and `a_colour_transform_of_one_component_transcodes_to_none`,
in `tests/transcode.rs`, holds `123.j2c` to it.
`a_colour_transform_over_other_bit_depths_is_carried` holds three
components of 8, 8 and 6 bits to the carry, and the strict refusal.

The output's Rsiz names no profile, as in T.803's BSETs (Rsiz 0x4000, CPF
naming Profile 0 or 1): CPFnum is the profile the input's Rsiz names, or
where Rsiz says 4095 its PRF marker segment's PRFnum (T.814 A.6). That
PRF goes. T.800 Table A.10 signals a profile in PRF beside an Rsiz of
4095 alone, its row for "Profiles that use only Part 1" other than those
Rsiz names; the output's Rsiz does not say 4095, and its HT code-blocks
are not Part 1's. T.814 8.8 has a transcoding modify or introduce PRF as
Annex A requires, and its NOTE 1 and A.6's NOTE hold a codestream to any
profile PRF signals, which the input's no longer describes. A.5.3, which
forbids PRF under an Rsiz from 0x0000 to 0x0FFE, does not reach the
output's 0x4000 as printed, and is not the reason. CPF so follows SIZ
and CAP, as A.6 places it, and is the codestream's one CPF, the input's
own, where it has one, going.
`a_profile_in_prf_goes_to_cpf` holds an input of Rsiz 4095 and a PRF
segment, and one with a CPF segment besides, to an output that parses
strictly in every form.

`Layers::Exact` codes each HT set from a decode of the input's layers up
to the last layer that takes it. A decoder of fewer layers reads a
codeword segment that a layer ends inside from fewer bytes, the 1 bits
fed past its end (T.800 D.4.1) standing in for the next layer's, and
D.4.3 leaves the length of a pass not terminated to the encoder, which
may cut it short enough that the last symbols before the cut decode
otherwise. OpenJPEG 1.x did so in the nonregression stream
`Bretagne2.j2k`, whose first of three layers now transcodes exactly. A
layer that ends within a bit-plane's passes, whose set the next layer
refines, cannot have both layers decode as the input's where such a cut
makes them differ: T.814 8.8 keeps every pass in its packet, and the
set's cleanup pass is in the first. The later layer is kept, and with it
the full quality; Bretagne2's second layer differs so in one code-block,
75, 37 and 37 samples of its three components. So it is where the end
of a prefix, or of a tile (B.11), cuts a contribution short that keeps
no pass of its own, and the passes before it in its segment read on
into the bytes left: the layer before it takes the set the cut layer's
decode gives.
`TranscodeReport::code_blocks_inexact` counts such code-blocks, from the
set each such earlier layer's own decode would code, compared with the
one it takes: 1 for Bretagne2, and 0 for every stream of T.803 and every
encoder-made one the tests hold each layer of to the input's. Where no
layer ends inside a segment later layers bring bytes of, as under
termination on every pass, no block is decoded again. `exact_layers_decode_as_the_input_where_a_segment_is_cut_short`
cuts a code-block's segment short at the end of a first layer and holds
every layer of `Layers::Exact` to the input's; and, the second layer
refining the first's set, the full quality in every form, and the report
to one such block, Exact's alone.
`layers_cut_short_transcode_as_they_decode`, in `tests/transcode.rs`,
holds Bretagne2's first layer and its full quality to the input's, its
second layer otherwise, and the report to one block.

Packet headers stay where each tile of the input has them: inline, in
PPM, or in PPT. T.800 A.7.5 lets a tile's PPT segments lie in the header
of the tile-part that holds their packets or of an earlier one of the
tile, and lets one tile pack its headers while another does not; the
output writes a tile's packed headers in a PPT segment in the header of
each tile-part that holds their packets, which A.7.5 allows wherever the
input's lay. `packet_headers_transcode_wherever_they_lie` transcodes a
tile packing its headers beside tiles that do not, every PPT segment of a
tile in its first tile-part, a tile-part's in the one before, and tiles'
tile-parts taking turns under PPT and under PPM, each exactly in every
form.

The transcoder writes its PLT, PLM, PPM and PPT series with code of its
own beside the encoder's, which writes them from what it allocates.
`plt_and_ppt_series_agree_with_the_encoders` and
`plm_and_ppm_series_agree_with_the_encoders` give both the same packet
lengths and headers, of one segment's worth and of several, read each
series as T.800 A.7 has it (indices from 0, every segment ending with a
whole length or header, Nplm and Nppm counting their tile-part's), and
hold the two to the same values, and to the same bytes where one segment
holds them. They split long series at different places: the encoder's
PLT segments hold 65,000 bytes of lengths at most and its PLM never
splits a tile-part's lengths, while the transcoder's fill each segment
and may carry a tile-part's lengths on into the next, which A.7.2
allows. The values themselves are held to the output they describe,
where a strict parse holds TLM to the tile-parts but no decode reads the
packet lengths: in `tests/transcode.rs`,
`pointer_marker_segments_describe_the_codestream_written` walks every
transcode, in every form, of encoder-made codestreams with TLM, PLT and
PLM, inline headers, PPM and PPT, tile-parts split each way, SOP marker
segments or none, a TLM of ST 0 and one of ST 2 (256 tiles), and a
prefix. Each TLM entry is held to its tile-part's tile and its length
from SOT, each tile-part's PLT and PLM lengths to each other and to its
bytes after SOD, and, where SOP marker segments begin the packets, each
length to its packet's, the SOP found where the lengths place a packet
and numbered as it; `Layers::Kept` and `Layers::Exact` list the input's
packets in each tile-part. `every_part_1_stream_transcodes_exactly` walks
the transcodes of T.803's streams so too, among them the TLM segments of
five and `p0_07`'s PLT with SOP. The HT packets are the transcoder's
own too, beside the encoder's: `one_layer_packets_are_the_ht_encoders`
holds a one-layer transcode of a lossless Part 1 encode to the HT encode
of the same image and parameters, tile-part for tile-part, byte for
byte, over five levels, small code-blocks with precincts and tiles, and
SOP and EPH with vertically causal contexts. Packets of several HT sets, which the
encoder sizes by its own allocation, are held to the decoder alone, as
every transcode test decodes them.

T.814 8.8 lets a transcoding drop the fewest passes that keep its HT
cleanup magnitudes within the bound CAP declares, which is how T.803's
BSETs hold several values of MAGB. Its magnitudes are bounded here as
those codestreams bound them: by the bit-planes from a subband's Mb down
to a cleanup pass, S_blk + 1, within B for the reversible wavelet and
within B and the subband's decomposition level, 31 at most, for the
irreversible. 8.7.3 as printed gives the irreversible one fewer, and
bounds the magnitudes' values rather than their bit-planes, which a
strict decode holds a codestream's magnitudes to, as the encoder
declares its own codestreams' B. A transcode holds its cleanup passes to
both: the bit-planes from Mb to T.803's count, and the magnitudes, which
lie within the bit-planes below the block's zero bit-planes, to 8.7.3
as printed. The two differ only where a magnitude of an irreversible
subband reaches the subband's top bit-plane, a guard bit's, which no
T.803 stream's does; there the transcode declares the next B or, held
to a bound, drops that block's pass.
`magnitudes_in_a_subbands_top_bit_plane_keep_to_the_bound_declared`
encodes a 16-bit checkerboard at a step of a code value with no guard
bit to spare, at 0, 1 and 3 levels, and decodes its transcodes strictly,
unbounded and held to a B one less. With T.803's count
`the_committees_transcodings_are_made_again` makes each of the 37
BSETs of HT code-blocks alone again from its Part 1 stream at its MAGB,
dropping the passes it dropped, and decodes it to the samples the
committee's codestream decodes to. T.803's 2024 attachment adds the JPH
versions of its JP2 files and the committee's scripts that made them: a
transcoder at each MAGB, then a box merger that wraps the codestream in
the JP2 file's header boxes. The transcoder takes a JP2 file and writes
a JPH file (T.814 Annex D) through the JP2 file writer: the JPH brand,
and the header the input's header box gives, its first colour
specification, the one a JP2 reader uses (T.800 I.5.3.3), kept, as the
committee's files keep it. `the_committees_jph_files_are_made_again`
transcodes each of the nine JP2 files to a JPH file whose header is the
input's and which decodes to its samples, and makes the 18 JPH files
again at their MAGB: each decodes to the samples the committee's does,
with the same colour specification, palette and channels. The
committee's files say UnkC 1 where the JP2 files say 0; pnj2k keeps the
input's. Boxes outside the header box (the XML boxes of two of the
files, which the committee's keep) are not carried, and T.814 D.6.1's
single opacity channel of the whole image refuses a JP2 file of more in
a strict transcode; a lenient one leaves the definitions out and says
so.

Readers of the output, beside pnj2k: the `j2k` crate (0.14) decodes the
subbands of every transcode of the Profile 0 and 1 streams to the
input's, but p0_06's, where it decodes the committee's HTJ2K
transcoding no better; OpenHTJ2K reads one HT set of a code-block, and
`Layers::Exact` of several is past it; OpenJPH reads codestreams of one
quality layer, which `Layers::One` writes. OpenJPEG is not held to HTJ2K
output here.

JPH files (T.814 Annex D) are read as JP2 files are, with the JPH brand,
colour specifications of methods 3 and 5, a header with no colour
specification where its colour space is unknown, and JPH's channel
definitions. T.803 asks a JPH reader to parse the format's boxes and to
pass the codestream's tests, and not to interpret colour (G.1).
`tests/jp2_reader.rs` holds its 20 JPH files (G.5) to that: each parses
in strict mode and decodes; of the first nine, which are the JP2 files
with their codestreams transcoded, those transcoded without loss convert
to sRGB within Table G.1's peak error of the JP2 references, within 1 of
4; and the tenth, of four channels of an application's own colours and
one of opacity with no colour specification, decodes to its components'
references exactly. `DecodeRequest::srgb` converts a parameterised
colour space for H.273's standard dynamic range code points; that
conversion has no reference images and is tested against the formulae.

Against other decoders: the nonregression test decodes OpenJPEG's HTJ2K
codestreams and JPH file, to OpenJPEG 2.5.4's samples; pnj2k and OpenJPH
0.33.0 decode each other's encodes alike (`pnj2k-oracle`'s
`tests/openjph.rs`); and the HTJ2K reference software decodes pnj2k's
lossless encodes of several layers to the image.

## Packed headers in strict mode

T.800 A.7.4 and A.7.5 end every PPM and PPT marker segment with a
completed packet header, A.7.4 letting the next segment carry on only a
tile-part's packet headers, and B.10 keeps an EPH marker together with
its header. Strict mode holds a codestream to that
(`Warning::PackedHeaderSplit`, naming the segment), and lenient mode
reads across the segment's end and warns. A PPM segment that ends inside
a tile-part's Nppm fails the parse. A segment that ends inside a packet
header, or between one and its EPH marker, fails the decode that reads
the packet: it is found as packets are read, so a decode that stops
short of the packet, or reads other tiles, does not look at its header.
A PPM segment that ends between a tile-part's Nppm and its first header
is read as it stands.

A.7.5 also has a tile's PPT segments appear before the packet data whose
headers they hold: in the header of its tile-part or of one with a lower
TPsot. Strict mode refuses a packet whose data a tile-part holds and
whose header a PPT segment in a later tile-part's header holds
(`Warning::MisplacedMarker`, naming the segment), found as packets are
read; lenient mode reads it with no warning.
`a_ppt_segment_after_its_packets_data_fails_strict_mode`, in
`crates/pnj2k/src/tier2/mod.rs`, moves a tile-part's PPT segment into the
next one's header.

The suite's codestreams of packed headers keep the rule, and pass in
strict mode as the tables above say. Of those in several segments,
`p1_05` holds its headers in 225 PPM segments, `p1_06` in a PPT segment
in each of its 16 tile-parts' headers, and `ds1_ht_05_b11` in two PPM
segments, the first, of 65,533 bytes (Lppm), ending between two
headers; `p1_02`, `p1_03`, `ds1_ht_02_b11` and `_b12` and
`ds1_ht_03_b11` and `_b12` hold theirs in one segment each.

`packed_segments_end_with_whole_headers`, in
`crates/pnj2k/src/tier2/mod.rs`, cuts the same two headers, under PPM and
under PPT, inside the first, between it and its EPH marker, inside the
marker, and between the headers;
`a_packed_segment_cut_inside_a_header_fails_strict_mode` decodes such a
cut in both modes; and `a_ppm_segment_ending_inside_an_nppm_is_reported`,
in `crates/pnj2k/src/codestream/tests.rs`, cuts two tile-parts' PPM
series after each of its bytes and parses each in both modes.

## Code-block termination in strict mode

T.800 D.6 has the last byte of a raw codeword segment, which selective
arithmetic coding bypass codes, be other than 0xFF. Strict mode holds
every raw segment that holds its last pass as Table D.9 ends it, its
refinement pass or under termination on every pass its one, to that
(`Warning::BadTermination`), and lenient mode decodes such a segment as
it would without the byte and warns; one that a decode's layers cut
short of its last pass is not held to it.
`a_raw_segment_ending_with_ff_is_a_fault`, in
`crates/pnj2k/src/tier1/tests.rs`, puts 0xFF after a raw segment of
blocks the reference encoder coded and decodes them after every pass,
and `a_raw_segment_ending_with_ff_fails_strict_mode`, in
`crates/pnj2k/src/decoder/tests.rs`, decodes such a codestream in both
modes.

Under predictable termination (D.4.2), strict mode holds each segment
that ends with a termination, holding its last pass as Tables D.8 and
D.9 end it or the code-block's last, to the end the procedure gives an
arithmetic segment and D.6's padding of alternating bits a raw one
(`Warning::BadTermination`): the decoder has read every byte of an
arithmetic segment and then the one or two 0xFF bytes it supplies past
its end that put the procedure's last byte, or the 0xFF it leaves off,
at the top of the code register, which holds no bit from there up, and
the code value has never stood at or above the top of the interval,
where a byte's carry bit can put it and the 32-bit register shift the
excess out of sight; and a raw segment's bits after the last read
alternate 0 and 1 to the end of its last byte, which is its last, or,
where that byte is 0xFF, which D.6 says a last byte shall not be, one
byte more of the stuffed 0 and seven such bits, 0x2A or 0x55. D.6 says
the alternation "should start with a 0": a recommendation, which pnj2k's
encoder follows, so strict mode takes either start. A segment that a
decode's layers cut short, or a code-block's last of fewer passes than
its bit-planes allow, is not held to it: an encoder may have stopped
coding there, or cut it short. Nor is one whose bytes the end of its
tile cuts short, as T.800 B.11 allows, of which a decode takes the
passes those bytes decide (see `behaviour.md`). Lenient mode does not
look. The specialised decoder keeps its coders' state in registers, so a
strict decode sends a code-block under the flag to the generic one,
which looks at each segment's end.
`a_segment_ending_otherwise_than_predictable_termination_is_a_fault`,
in `crates/pnj2k/src/tier1/tests.rs`, codes blocks under every style
with the flag by the reference encoder, and again flushed (C.2.9) and
padded with 0s, and holds both decoders to the fault just where a
segment held differs from its predictable termination; J.10's worked
example decodes strictly under the flag with none; and
`a_segment_not_terminated_predictably_fails_strict_mode`, in
`crates/pnj2k/src/decoder/tests.rs`, decodes flushed segments under it
in both modes. `a_raw_segment_padded_from_1_passes_a_strict_decode`, in
`crates/pnj2k/src/tier1/tests.rs`, and
`raw_padding_from_either_bit_passes_strict_mode`, in
`crates/pnj2k/src/decoder/tests.rs`, decode raw segments padded from 1
strictly with no fault.
`a_segment_whose_value_passes_its_interval_is_a_fault_of_a_strict_decode`,
in `crates/pnj2k/src/tier1/tests.rs`, puts a byte of 0x80 to 0x8F after
a segment's last 0xFF where it decodes the same, and
`no_other_last_byte_after_ff_ends_predictably`, in
`crates/pnj2k/src/tier1/mq.rs`, tries every other last byte after 0xFF
of every codeword of up to 13 decisions in the UNIFORM context.

## Position orders in strict mode

T.800 B.12.1.3 has XRsiz and YRsiz powers of two for each component of
an RPCL progression ("must"), and B.12.1.4 of a PCRL one ("shall").
The encoder refuses other parameters (below), and a decode warns of a
tile whose packets follow either order over a component sampled
otherwise (`Warning::ProgressionSampling`), so strict mode refuses it:
the coding style's order where no POC gives the tile volumes, and each
volume's order over the components it covers otherwise. CPRL, which
B.12.1.5 leaves unrestricted, is not warned of.
`position_orders_need_sampling_by_powers_of_two`, in
`crates/pnj2k/src/tier2/mod.rs`, decodes each order over a component
sampled 3 or 6 apart, and under POC volumes over one component or both,
in both modes.

T.800 A.6.6 and B.12.3 put a tile's first POC marker segment in its
first tile-part's header, and have each progression described in a
tile-part header before any of its packets. A parse warns of a tile's
first POC in a later tile-part's header (`Warning::MisplacedMarker`), so
strict mode refuses it; a strict decode fails where it reads a packet
that a later tile-part's POC gives in an earlier tile-part, naming that
segment. Lenient mode takes a tile's progressions in tile-part order for
the whole tile, as before. `a_tiles_first_poc_comes_in_its_first_tile_part_header`
and `a_progression_is_described_before_its_packets`, in
`crates/pnj2k/src/codestream/tests.rs`, hold both, the second against
T.800 Figure B.15b's placement, which decodes strictly.

## Marker segments of other parts

T.800 A.1: "When a marker segment that is not specified in this
Recommendation | International Standard appears in a codestream, the
decoder shall use the length parameter to discard the marker segment."
Part 2's marker segments (T.801 Table A.19) are each "present only if"
the capability it carries is flagged in Rsiz (T.801 A.2.1), and a
codestream whose Rsiz flags a Part 2 capability is refused in either
mode (`Error::Unsupported`). In any other, such a segment is one Part 1
does not specify, its code reserved by T.800 Table A.1, as Part 8's SEC
(T.807) and Part 11's JPWL segments (T.810) are. Lenient mode discards
each by its length, as A.1 asks, and warns of it
(`Warning::UnknownMarker`, naming its part): the codestream decodes as
it does without the segment, which is not what a decoder of that part
gives where the segment changes decoding. Strict mode refuses it.
`part_2_segments_are_skipped_by_their_length_where_rsiz_flags_no_part_2`
and `sec_and_jpwl_marker_segments_are_unknown_and_name_their_parts`, in
`crates/pnj2k/src/codestream/tests.rs`, put each code in a main header
and in a tile-part header, and parse and decode each in both modes.

## Packet data in strict mode

Strict mode holds an SOP marker segment to Table A.40's length, 4
(`Warning::BadSegmentLength`), and to its packet's number, counted from
0 in the tile modulo 65,536 (A.8.1, `Warning::InvalidSegment`); lenient
mode reads past either. Both modes warn of tile-part data that no
packet of a codestream whole takes (B.11, `Warning::TrailingPacketData`):
bytes after a tile-part's last packet that its length counts, and the
data of a tile-part whose packets' headers PPM or PPT does not hold. So
they do of each tile of which a codestream whole holds no tile-part,
where it holds others (B.11, `Warning::MissingTile`): the tile decodes
as missing, and a prefix, which a longer one may complete, is not warned
of (`a_whole_codestream_missing_a_tiles_tile_parts_is_reported`, in
`crates/pnj2k/src/codestream/tests.rs`). Among the OpenJPEG data, `issue726.j2k`, written by OpenJPEG 1.2.0,
holds such bytes and fails strict mode. B.10.7's "must not end in a
0xFF", of the bytes a packet gives a code-block, is held in strict mode
too (`Warning::BadTermination`, one warning where a raw segment's last
byte breaks D.6's rule as well), for each code-block a decode decodes,
but for bytes the end of their tile cuts short (B.11), whose last byte
held is not their last; lenient mode does not look, and decodes the bytes as without that 0xFF,
which a decoder supplies past a segment's end. OpenJPEG 1.x wrote such
bytes: `j2k32.j2k`, `orb-blue10-lin-j2k.j2k` and
`orb-blue10-win-j2k.j2k` fail strict mode on them, and the two JP2
files of the same codestreams fail it before, on their colour
specification boxes (`contributions_ending_with_ff_fail_strict_mode`,
in `crates/pnj2k/tests/nonregression.rs`, and
`a_contribution_ending_with_ff_fails_strict_mode`, in
`crates/pnj2k/src/decoder/tests.rs`).
`strict_mode_holds_sop_segments_to_their_length_and_number` and
`bytes_past_a_tiles_packets_are_warned_of`, in
`crates/pnj2k/src/tier2/mod.rs`, read each case in both modes.

The pointer segments, which the decoder does not read, are held to what
a parse can see of them without the packets: in a codestream whole,
TLM's tile indices and lengths to the tile-parts it holds and their
Psot (A.7.1), and each PLT and PLM segment, and each tile-part's series
of lengths in PLM, to ending with a whole packet length (A.7.2, A.7.3);
so are reserved Rsiz values (Table A.10), COM's Rcom (Table A.44) and a
CAP of Pcap 0, each `Warning::InvalidSegment`, which strict mode fails
on. The packet lengths PLT and PLM give are not checked against the
packets, so a codestream whose lengths are wrong passes strict mode
where they end whole: a client that seeks by them would misread it
(`tile_part_lengths_are_those_of_the_tile_parts`,
`packet_length_segments_end_with_whole_lengths` and
`reserved_rsiz_rcom_and_an_empty_cap_are_warned_of`, in
`crates/pnj2k/src/codestream/tests.rs`).

Part 1 lets a code-block's zero bit-planes run to Mb and a region of
interest's shift together, past 255 where the shift passes 218, and a
length be written in any number of bits (B.10.7.1 NOTE 2): pnj2k reads
zero bit-planes up to 292, the most any code-block codes, and lengths of
any number of bits up to Lblock 65,535, those above the last 32 zero
(`zero_bit_planes_run_past_255_under_a_region_shift`,
`lengths_may_take_more_than_32_bits`).

## Encoder

The informative Annex D defines encoder compliance by successful decoding
with the T.804 | ISO/IEC 15444-5 reference decoder, over the images and
parameters the encoder is designed to support. pnj2k has not been tested
with that decoder and makes no Annex D claim. Its supported parameters
are bounded by the README's known limits and include the Second Life
preset. Validation uses the following tests and decoders:

- The `encode` fuzz target checks that every codestream it makes parses
  and decodes in pnj2k's strict mode at every discard and, for Part 1's
  parameters, with every number of layers, that each of Second Life's
  layers ends where the encoder reports, and that a lossless encode
  decodes to its image. The encoder's unit tests decode their codestreams
  in strict mode too.
- `tests/encode_params.rs` encodes valid combinations of the encoder's
  parameters (tiles and tile-parts, levels, code-blocks and every style,
  HT code-blocks among them,
  precincts, progressions and their changes, quantisation, per component,
  layers of every kind, every optional marker, profiles, regions of
  interest, component registration, images of 1 to 38 bits anywhere on
  the grid) and decodes each in strict mode at every reduction and layer
  count, lossless ones exactly; `pnj2k-oracle`'s twin decodes the same
  encodes in OpenJPEG, the 5/3 bit for bit and the 9/7 within 2 of an
  8-bit range, but for the cases below.
- JP2 files the encoder writes parse in strict mode: the writer reads
  each header box it writes back as a strict parse does, and refuses one
  the reader would refuse, so that the two hold a header to the reader's
  rules (in a debug build it also holds the header read to the one
  asked for). That holds the
  file type, header and image header boxes to their places, and the
  header box to one image header, bits per component, palette, component
  mapping, channel definition and resolution box at most; the image
  header and bits per component boxes to SIZ, field by field (T.800
  I.5.3.1, I.5.3.2); a palette and a component mapping to each other and
  to the components, the palette's values to NPC times NE, each padded
  with zeros above its bits, and the mapping to one entry at least
  (I.5.3.4, I.5.3.5); the channel definitions to the channels, and their
  types and associations to Tables I.16 to I.18, and without them the
  colour space to no more colours than channels (I.5.3.6); an enumerated
  colour space, and opacity, to unsigned channels (Tables I.10 and
  I.16); the colour specification to its method, enumerated space,
  layout and, for a restricted ICC profile, class and tags (I.3.3,
  I.5.3.3, Table I.9); the resolution box to whole capture and display
  resolution boxes, each numerator and denominator 1 to 65,535 (I.5.3.7,
  Tables I.20 and I.21); and the file type box's compatibility list to
  its brand, and a JPH file's codestream to HTJ2K (I.5.2, T.814 D.3 and
  D.5). A JPH file's parameterised colour space (T.814 D.4.3) is written
  with the H.273 code points given, whether or not `DecodeRequest::srgb`
  converts them. The headers read back through
  pnj2k's JP2 reader as written: colour specifications enumerated and
  ICC, palettes, component mappings, channel definitions, resolutions and
  bits per component.
  `pnj2k-oracle`'s `jp2_files` has OpenJPEG read a palette image and
  channel definitions that reorder the colours, to the channels pnj2k's
  reader gives.
- `pnj2k-oracle`'s `encode_quality --check` decodes each encode of a
  sample of Second Life textures in pnj2k's strict mode, in OpenJPEG and
  with the decoder in `PNJ2K_REF_DECODE` (CONTRIBUTING.md); it runs
  where such a sample is at hand, not in CI.

### Parameters the standards leave no codestream for

Some parameters a caller can set have no codestream or file the
standards allow as asked. The encoder writes what they allow where that
leaves the image as it is, and otherwise refuses the parameters with
`Error::InvalidParameter`, its message naming the clause:

| Parameters | The encoder | Clause |
|---|---|---|
| An empty comment | writes no COM marker segment for it | T.800 Table A.43: Lcom is 5 to 65,535, so a segment holds Rcom and at least a byte of comment |
| A region of interest whose shift passes 37, where any component's code-blocks are HT ones | refuses it | T.814 A.5: SPrgn is at most 37 in an HTJ2K codestream, whatever its profile |
| RPCL or PCRL, as the progression or in a progression change, over an image a component of which is sampled other than a power of two apart on either axis | refuses it | T.800 B.12.1.3 ("must") and B.12.1.4 ("shall"): XRsiz and YRsiz are powers of two for each component |
| A JP2 file in an enumerated colour space, sRGB, greyscale or sYCC, by default or asked for, of a colour channel of signed values, a component's or a palette column's | refuses it | T.800 Table I.10: each "shall be used with channels carrying unsigned values only" |
| A JP2 file of an opacity or premultiplied opacity channel of signed values, a component's or a palette column's | refuses it | T.800 Table I.16: "All opacity channels shall be mapped from unsigned components" |
| A JP2 file of two opacity channels, premultiplied or not, for one colour, each its own or the whole image's | refuses it | T.800 I.5.3.6: "either exactly one opacity channel, exactly one pre-multiplied opacity channel, or neither" for each colour, and one of the whole image goes with every colour |

### What OpenJPEG misreads

OpenJPEG 2.5.4 misreads or refuses some valid codestreams the property
test draws, which its twin passes over:

| Codestream | OpenJPEG | T.800 |
|---|---|---|
| PPM holding the packet headers of tile-parts of several tiles that take turns | takes the headers tile by tile | A.7.4 gives the kth to the kth tile-part in the codestream |
| PPT segments in more than one tile-part header of a tile | keeps a tile's segments by their index through all its tile-parts, and refuses the second header's 0 ("Zppt 0 already read") | A.7.5 counts Zppt among the segments of its own header, as T.804's JJ2000 writes and reads it |
| A tile-part with no bytes after SOD, its packets' headers packed elsewhere and every packet empty | fails the tile | Part 1 allows it |
| A tile holding no sample of a component | fails the tile | Part 1 allows it: B.3's bounds may be empty |
| A tile whose component keeps neither a column nor a row at a reduced resolution, as a tile of one sample at the image's edge | fails the tile at that reduction: with no packet to decode, it takes the resolution as decoded all the same, and its inverse wavelet fails to allocate an empty buffer | B.5's bounds may be empty |
| A region of interest over code-blocks coded with bypass | codes passes without the arithmetic coder from the block's planes less the shift | D.6 counts from the first plane coded |
| Code-blocks of more than 30 bit-planes with the region of interest's shift | refuses them | Part 1 bounds the shift at 255 (37 in Profiles 0 and 1) |
| Samples of more than 16 bits | holds them in 32 bits, its 9/7 in `f32` | Part 1 takes up to 38 bits |
| HT code-blocks a region of interest shifts | refuses them | T.814 A.5 allows a shift of up to 37 |

Of an HT code-block, OpenJPEG reads one HT set, from one packet: it
refuses a code-block of more passes than a set's three, and takes a
refinement pass that a later packet brings for more of the cleanup
segment. The cases write each code-block's one HT set whole in one layer
(`HtSets::Single`), which it reads; OpenJPH reads one quality layer, and
the HTJ2K reference software one set of a code-block. A codestream of
several sets to a code-block (`HtSets::Multiple`) has been decoded by
pnj2k alone.

The encoder also works around OpenJPEG's ROI magnitude comparison.
OpenJPEG compares doubled decoded magnitudes against 2^s for ROI shift s.
That can classify a coefficient outside the ROI as inside it when its top
bit-plane is set. T.800 H.1 allows a shift equal to the number of bit-planes
used outside the ROI. pnj2k writes one extra plane of shift, which remains
valid under H.1 and avoids OpenJPEG's misclassification.

OpenJPEG also brings a region's doubled magnitudes down by the shift,
which drops their half bit, so it reconstructs a coefficient of the
region at the bottom of its interval (r = 0). pnj2k takes the middle
(r = 1/2), as for every other coefficient; T.800 E.1.1.2 leaves r to the
decoder. The property test's twin holds an irreversible component of a
case with a region to OpenJPEG's decode and size alone; reversible ones
still match bit for bit. On T.803's p0_06, whose region has coarse steps,
pnj2k's decode is the nearer of the two to the class 1 reference image
(a mean squared error of 2,515 against OpenJPEG's 2,646 on the region's
component), and the oracle's conformance comparison checks that in place
of the samples.