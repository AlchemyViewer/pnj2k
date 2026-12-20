# pnj2k-cli

**`pnj2k` is the command-line tool for the [pnj2k] JPEG 2000 codec.**
Use it to look inside JPEG 2000 files, decode them to ordinary images,
encode images as JPEG 2000, and transcode JPEG 2000 to HTJ2K.

| Command | What it does |
|---|---|
| [`pnj2k info`](#pnj2k-info-file) | Describes codestreams and JP2 files. |
| [`pnj2k decode`](#pnj2k-decode-input--o-output) | Decodes them to PNG or Netpbm images. |
| [`pnj2k encode`](#pnj2k-encode-input--o-output) | Encodes PNG, Netpbm or PGX input as codestreams or JP2 files, starting from Part 1's defaults or the Second Life upload preset. |
| [`pnj2k transcode`](#pnj2k-transcode-input--o-output) | Transcodes Part 1 codestreams to HTJ2K, and JP2 files to JPH files, without decoding to pixels. |

New to JPEG 2000? The repository README's
[JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains the terms this page uses.

## Contents

- [Installing](#installing)
- [Commands](#commands)
- [Image formats](#image-formats)
- [Exit codes](#exit-codes)
- [JSON output](#json-output)
- [Licence](#licence)

## Installing

From crates.io:

```sh
cargo install pnj2k-cli
```

Or from a checkout of the repository:

```sh
cargo install --path crates/pnj2k-cli
```

## Commands

### `pnj2k info <file>...`

Describes each file: its container, image geometry, profile, components,
tiles, tile-parts and coding parameters. The coding parameters include
the progression, code-blocks, precincts, wavelet, colour transform,
quantisation, packet markers, header markers and comments.

- **JP2 files.** It also reports the image-header fields, bits per
  component, colour specifications, palette, component mapping, channel
  definitions, and capture and display resolutions. The first colour
  specification is used; later ones are marked ignored.
- **Reach.** For every number of discarded resolution levels, the report
  lists the quality layers whose packets are complete.
- **Truncated files** are described as far as the available data allows.

```text
$ pnj2k info texture.j2c
texture.j2c
  container         raw codestream, 24573 bytes, parsed in lenient mode
  image             256x256 at (0, 0)
  profile           0 (Part 1, no restrictions)
  components        3
    0               8 bits, unsigned, 1x1 sub-sampling, 5 levels
    1               8 bits, unsigned, 1x1 sub-sampling, 5 levels
    2               8 bits, unsigned, 1x1 sub-sampling, 5 levels
  tiles             1 of 256x256, in 1 tile-part
  levels            5, and at least 5 in every tile-component
  layers            4
  progression       LRCP
  code-blocks       64x64, no style flags
  precincts         maximal
  wavelet           9/7 irreversible
  colour transform  yes
  quantisation      scalar expounded, 1 guard bit
  packet markers    SOP no, EPH no
  markers           SOC SIZ COD QCD COM SOT SOD EOC
  comment           "uploaded"
  reach             complete
    reduce 0        4 layers, 256x256
    reduce 1        4 layers, 128x128
    reduce 2        4 layers, 64x64
    reduce 3        4 layers, 32x32
    reduce 4        4 layers, 16x16
    reduce 5        4 layers, 8x8
  warnings          none
```

Options:

- `--strict` parses in strict mode: a departure from the standard that
  lenient mode works around, and reports as a warning, fails the file
  instead.
- `--json` prints JSON instead of text ([JSON output](#json-output)).
- `--layer-ends` reports the shortest prefix containing each complete
  quality layer at full resolution, including all earlier layers. It
  reads packet headers once, as `Codestream::layer_ends` does.

**Warnings** are those the parse reports, about the headers and the
tile-parts. Damage inside packets shows only when the file is decoded,
except that `--strict` fails a file whose packet headers are damaged.

**Tile-parts and markers** are those the parse meets, as the library
reads them. Where a length leads to bytes that are not a marker, the
parse searches on for the next marker and warns, and the `tiles` and
`markers` lines count what it read past that point too.

**Code-block style flags** are named:

| Name | Flag |
|---|---|
| `bypass` | selective arithmetic coding bypass |
| `reset` | context reset on each pass |
| `termall` | termination on each pass |
| `vcausal` | vertically causal context |
| `pterm` | predictable termination |
| `segmark` | segmentation symbols |
| `ht` | HTJ2K |
| `mixed` | with `ht`: code-blocks of either kind |

#### Details: where the coding parameters come from

The code-block style, the precincts, the quantisation and each
component's levels are the main header's. Tile-part headers may change
them. The `levels` line gives the fewest levels any tile-component has.

- The code-block style, the precincts and the packet markers are what
  the library reads of the main header's COD (`pnj2k::Info`), past any
  damage the parse works around. The packet markers also count those a
  tile-part header's COD asks for.
- The quantisation, the levels a COC gives a component, and the
  tile-part headers' packet markers are read by a walk of the tool's
  own. It follows each segment's length, and stops where a length leads
  to no marker, where the parse searches on.
- Where the walk stops in the main header:
  - the quantisation, if the walk read no QCD, is printed as unknown (in
    JSON, `null`);
  - so are the levels of each component it read no COC for, unless the
    parse met no COC at all, when they are COD's.
- Packet markers that only a tile-part header past that point asks for
  go unseen.

### `pnj2k decode <input> -o <output>`

Decodes a codestream or JP2 file to the image format the output's
extension names ([Image formats](#image-formats)). Warnings go to
standard error, and a line saying what was written goes to standard
output.

```text
$ pnj2k decode texture.j2c -o small.png --reduce 2
wrote small.png: 64x64, RGB, 8 bits per sample
```

Options:

- `--reduce N` discards N resolution levels: each side is halved N
  times, rounding up.
- `--layers N` decodes at most N quality layers, N at least 1. By
  default it decodes all of them. `--layers 0` is a usage error: 0 means
  every layer to the C API and none to the library's
  `DecodeRequest::layers`.
- `--components A..B` decodes components A to B, B excluded, so `0..3` is
  components 0, 1 and 2. `--components A` decodes component A alone.
- `--format 8` or `--format 16` sets the bits per sample of the output.
  By default it is 16 where a component has more than 8 bits, and 8
  otherwise. Samples are scaled to it with rounding, and signed samples
  offset by half their range.
- `--strict` decodes in strict mode.
- `--threads N` decodes on N threads. By default a decode takes as many
  as the machine runs at once. The image is the same on any number.
- `--floating-point` runs the irreversible (9/7) wavelet in 32-bit
  floating point for components of up to 8 bits, rather than the 16-bit
  fixed point a decode runs it in by default. It is slower. For an image
  that decodes within its components' range, it lands within about a
  code value of fixed point; truncated or damaged data that decodes far
  outside the range can saturate fixed point. Some components run in
  floating point either way ([below](#fixed-or-floating-point)).
- `--srgb` converts a JP2 file's colours to sRGB, and its grey to sRGB's
  greyscale, as its first colour specification says
  ([below](#colour-and-upsampling)). It cannot be given with
  `--components`.
- `--upsample` upsamples sub-sampled components to the image's size, each
  pixel taking the sample at or before it, so that they go to one image.
- `--interpolate` makes `--upsample` and `--srgb` interpolate linearly
  between a sub-sampled component's samples, rather than repeat them
  ([below](#colour-and-upsampling)).

**Truncated files.** A file cut short decodes to what its whole packets
give, with a warning. The line on standard output says how many layers
the data held at the size decoded.

**JP2 channels.** For a JP2 file with a palette or channel definitions,
and no `--components`, the image is the file's channels: palette indices
looked up, colour channels in the order the channel definitions give,
and opacity after them. Premultiplied opacity is written as the file
holds it, the colours still multiplied by it, with a warning: a PNG's or
PAM's alpha is not premultiplied.

**Components written one to a file.** The components decoded cannot be
one image of interleaved pixels when they are more than four, or when
they differ in size (as sub-sampled chroma does) and neither `--srgb`
nor `--upsample` is given. Then each is written as a grey image of its
own, numbered by component: `-o out.png` writes `out-0.png`,
`out-1.png` and on. These are the codestream's components as they are,
with no JP2 palette or channel definitions applied.

#### Fixed or floating point

These run in floating point with or without `--floating-point`:

- A component whose packets the decode reads hold data fine enough for
  fixed point's own rounding to count: a quantisation error of under
  about two code values RMS. Most finely quantised whole files do. A
  prefix, or a decode of fewer layers, does where what it reads is that
  fine (the repository's
  [`docs/behaviour.md`](../../docs/behaviour.md#fixed-or-floating-point),
  "Fixed or floating point").
- An image's alpha: the second component of two, or the fourth of four.
- A component no level of which is synthesised: its lowest resolution
  alone, where `--reduce` discards all its levels.
- An image of 32 by 32 pixels or fewer, as decoded.

#### Colour and upsampling

`--srgb`:

- converts from sYCC and from restricted ICC profiles: monochrome and
  three-component matrix-based input and display profiles, without
  lookup tables for rendering intent 0;
- upsamples sub-sampled components first, to T.800 I.5.3.1.1's default
  image size. That is the reference grid, unless every component is
  sub-sampled, when it is the grid divided by their common sub-sampling.
  (`--upsample` takes them to the grid too);
- writes sRGB and greyscale files, and raw codestreams, as they are.

`--interpolate`:

- places each component by its registration offset (CRG);
- gives a smoother picture, with colour where the samples lie, in no
  more time;
- repeats a component a JP2 file's palette looks up all the same: it
  holds indices, not samples to blend;
- does not give the picture ITU-T T.803 Annex G's reference image of a
  sub-sampled file holds, which repeats samples.

### `pnj2k encode <input> -o <output>`

Encodes a PNG, PGM, PPM or PAM image, or PGX components, as a
codestream. For an output ending in `.jp2`, or with `--jp2`, it writes a
JP2 file.

By default it takes Part 1's usual parameters:

- one tile;
- five decomposition levels of the 9/7 wavelet, or the 5/3 with
  `--lossless`;
- 64x64 code-blocks;
- the colour transform, where the first three components allow it;
- LRCP;
- one quality layer of every pass.

`--second-life` takes Second Life's upload profile instead:

- quality layers of 600 and 2000 bytes, then four times larger, up to an
  eighth of the raw image;
- contrast sensitivity weighting at half strength, with alpha weighted
  1.5;
- an alpha channel that is opaque everywhere dropped.

It prints what it read, what it wrote, and where each layer ends, found
by parsing the file written. `end` is the length of the shortest prefix
that holds the layer whole, and `bytes` the layer's share of it. The EOC
marker's two bytes follow the last layer.

```text
$ pnj2k encode texture.png -o texture.j2c --second-life --comment "uploaded"
read texture.png: 256x256, PNG, 3 channels
wrote texture.j2c: 24573 bytes, 256x256, 3 components, 9/7 wavelet, colour transform
  layer    end  bytes
  1        600    600
  2       1999   1399
  3       7999   6000
  4      24571  16572
```

#### What the image is and how it is weighed

- `--second-life` starts from Second Life's upload profile.
- `--lossless` codes losslessly: the 5/3 wavelet, the reversible colour
  transform, and a last layer that holds every pass.
- `--content colour|data|normal` says what the image holds. `color` is
  taken for `colour`.
  - `data` (masks, packed channels) is coded with no colour transform,
    and every component weighted the same.
  - `normal` (a normal map) is coded as data, and resized with its
    vectors renormalised.
  - With `--lossless`, an estimate chooses whether to use the reversible
    colour transform. If estimates are close, the encoder tries both and
    keeps the smaller result.
- `--weighting near|chroma|off|distance=N` sets how the error of each
  subband is weighted when the encoder decides what each layer holds:
  - `near`, `--second-life`'s default, weights by contrast sensitivity
    for texels seen close up;
  - `chroma` weights chroma down;
  - `off`, the default otherwise, weights nothing;
  - `distance=N` weights by contrast sensitivity at N texels per degree
    of view.
- `--weighting-strength F` says how strongly the weighting is applied,
  from 0 to 1: the power each weight is raised to. It is 1 unless given,
  and 0.5 with `--second-life`, which a `--weighting` given with it
  keeps. Weaker weights give a texture PSNR at full size, and take from
  how its smaller sizes look.
- `--alpha-weight F` says how many times alpha's error counts against
  colour's, from 1/64 to 64, for an image whose second channel of two or
  fourth of four is kept. It is 1 unless given, and 1.5 with
  `--second-life`.
- `--rate F` takes Second Life's layer schedule, its last lossy layer F
  times the raw image's bytes, above 0 and at most 1. The preset's is
  0.125.
- `--quality-cap MSE` stops adding passes at an estimated mean squared
  error of MSE per sample, in 8-bit code values.
  - Without it, layers are filled up to their byte targets, with
    `--second-life` as without. `--no-quality-cap` asks for that by
    name, and is taken for the scripts that pass it.
  - Lossless encodes include every pass regardless of the cap.
  - So does an image's alpha, the second channel of two or the fourth of
    four, as far as each layer's byte target allows: the cap is colour's.
- `--resize WxH` resizes an 8-bit image before coding: colour averaged
  in linear light, normal maps renormalised, data averaged as it is.
- `--fill-transparent` fills the colour of fully transparent pixels of
  an 8-bit image smoothly from their neighbours before coding. This
  saves bytes and stops halos where the texture is filtered, but changes
  pixels an opaque use of the texture would show.
- `--comment TEXT` carries TEXT in a comment marker segment, written in
  ISO/IEC 8859-15 (Latin-9) as its registration says. Repeat it for more
  comments.
  - TEXT holds at most 65,531 characters, each one Latin-9 has, or the
    encode fails as a usage error.
  - Empty TEXT writes no segment, since none holds it.
- `--threads N` encodes on N threads. By default an encode takes as many
  as the machine runs at once, and no more of them than the image has
  work for. The file is the same, byte for byte, on any number. What the
  threads keep counts against what the image allows its parameters, so
  code-blocks or precincts of a few samples that one thread takes may be
  refused on many: the message says so, and `--threads 1` takes them.

#### How it is coded

- `--origin X,Y` places the image at X,Y on the reference grid.
- `--tiles WxH[@X,Y]` tiles the image, the grid starting from X,Y, or
  from the image's origin without them.
- `--tile-parts one|resolution|layer|component` starts a tile-part where
  the resolution, layer or component changes. `--per-tile` meets the
  layer targets tile by tile, each tile taking its share of each.
- `--levels N` sets the decomposition levels, 0 to 32.
- `--mct on|off` turns the colour transform on or off.
- `--blocks WxH` sets the code-block size: powers of two from 4 to 1024,
  and at most 4096 samples.
- `--block-style` takes `bypass`, `reset`, `termall`, `vcausal`, `pterm`
  and `segmark`, comma-separated, or `ht` for HTJ2K's block coder, alone
  or with `vcausal`.
- `--ht-sets single|multiple` says how HT code-blocks go into several
  layers:
  - `single`, the default: each code-block's one HT set whole in one
    layer. Every decoder reads this, and it leaves the last layer as good
    as one layer of its size.
  - `multiple`: a layer may add to a code-block or send it another set.
    This brings each layer nearer the best for its size and makes the
    codestream larger, and few decoders read it.
- `--precincts WxH[,WxH...]` sets power-of-two precinct sizes. List them
  from highest resolution to lowest: the last size is the lowest
  resolution's. If fewer sizes than resolutions are given, the first
  size repeats for the remaining higher resolutions. So with five levels,
  `--precincts 64x64,32x32` gives the lowest resolution 32x32 and the
  five above it 64x64.
- `--progression lrcp|rlcp|rpcl|pcrl|cprl` sets the progression order,
  and `--poc RS,CS,LYE,RE,CE,ORDER[;...]` progression order changes.
- `--layers` sets the quality layers, comma-separated, in any mix of:
  byte counts, `bpp:F` (bits per pixel of the image), `psnr:DB`,
  `slope:S` or `all` (every pass).
- `--quantisation expounded|derived`, `--step F` (the base step, a
  fraction of each component's range) and `--guard-bits N` set the
  quantisation.
- `--roi X,Y,W,H[:C,...]` prioritises a region of interest using
  maxshift, on the listed components or all components. Repeat it for
  more rectangles.
- `--sop`, `--eph`, `--tlm`, `--plt` (or `--packet-lengths`), `--plm`,
  `--ppm` and `--ppt` write the optional marker segments.
- `--profile 0|1` declares Profile 0 or 1, refusing what breaks it. An
  HTJ2K codestream names it as the profile it corresponds to, in a CPF
  marker segment.
- `--crg X,Y[;X,Y...]` writes component registration offsets.
- `--jp2` writes a JP2 file whatever the extension. `--colour
  srgb|grey|sycc` or `--icc FILE` sets its colour space. By default it
  is sRGB for three components or more, and greyscale for fewer.
  - The enumerated spaces take unsigned colour channels alone (T.800
    Table I.10), so signed colour components need `--icc`.
  - A PNG's own colour chunks are not carried. Where it has an ICC
    profile, a cICP chunk naming another space than sRGB, or, with no
    sRGB chunk, a gamma or (for colour) chromaticities other than
    sRGB's, the JP2 file still names the default space. But it says its
    colour space is unknown (UnkC, T.800 I.5.3.1), with a warning,
    unless `--colour` or `--icc` names one. `--icc` takes a profile saved
    from the PNG as a file of its own.
- `--alpha opacity|premultiplied|unspecified` says what a JP2 file's
  last channel of an image of two or four is (T.800 Table I.16).
  - By default a PNG's, PGM's, PPM's or PAM's alpha is opacity, of the
    whole image, as those formats' alpha is.
  - PGX components' last is of unspecified type.
  - `unspecified` leaves the channel undefined, as T.800 I.5.3.6 then
    writes it.
- `--component FILE`, repeated, reads PGX components in place of an
  image, one a component, in order. One smaller than the largest is
  subsampled to fit it.

Parameters the encoder refuses (levels past 32, a layer list of no
layers, what breaks a declared profile) are usage errors, and the
message names them.

### `pnj2k transcode <input> -o <output>`

Transcodes a Part 1 codestream to an HTJ2K codestream, or a JP2 file to a
JPH file (ITU-T T.814 Annex D), without decoding to pixels.

How: each code-block's passes are decoded to the quantised values they
give, and coded again with the HT block coder. The wavelet, the
quantisation, the tiles and the progression stay as they were, so the
output decodes to the samples the input decodes to. A line saying what
was written goes to standard output.

```text
$ pnj2k transcode texture.j2c -o texture.jhc --check
393089 bytes to 427313 (108.7%), 1 layer, magnitude bound 8 (T.814 8.7.3), in 25.3 ms
check: the output decodes to the input's samples
```

**JPH files.** A JPH file's header says what the JP2 file's does: its
first colour specification (the one a JP2 reader uses), its palette,
channel definitions and resolutions. Boxes outside the header box, such
as XML and UUID boxes, are not carried. An output named for the other
kind of file than the input makes is a usage error: `.jhc`, `.j2c` or
`.j2k` for a JP2 file's output, `.jph` or `.jp2` for a codestream's.

Options:

- `--layers one|kept|exact` says which quality layers to write.
  - `one`, the default, writes one: each code-block's passes go in its
    precinct's first packet.
  - `kept` keeps the input's layers and packets, one HT set to a
    code-block, as ITU-T T.814 8.8 transcodes. It names the input's
    profile in a CPF marker segment. A decode of fewer layers than the
    input has lacks every code-block whose last cleanup pass lies in a
    later layer.
  - `exact` keeps them too, each layer decoding to what the input's
    does, in as many HT sets to a code-block as its layers take. That is
    several times the bytes for a codestream of many layers. Some
    decoders read one HT set of a code-block only.
- `--magnitude-bound B` holds the output to the magnitude bound B (8 to
  74) that a decoder claims (T.814 8.7.3, T.803's MMAGB). It drops as
  few of each code-block's last passes as that takes. The output then
  decodes close to the input, and the tool says how many passes went.
- `--check` decodes the input and the output, and fails if they differ
  in their count of components or in any sample, unless passes were
  dropped. The output is parsed and decoded in strict mode, which checks
  that it conforms too. Where the transcode carried a flaw into it, the
  output is decoded in lenient mode instead, as the input is.
- `--strict` parses the input in strict mode, and so transcodes it
  strictly: what a strict decode refuses fails the transcode, before
  anything is written. Without it, the input is parsed in lenient mode,
  and the transcode succeeds wherever a lenient decode of it does,
  repairing or carrying what the decode works around.
- `--threads N` transcodes on N threads. By default a transcode takes as
  many as the machine runs at once, and no more than the code-blocks
  have work for. The output is the same on any number.

#### Prefixes and damaged input

A prefix of a codestream, as a viewer holds of a texture still arriving,
is transcoded to the quality layers it holds whole.

What a lenient decode of the input works around goes to standard error
as a warning, as `decode` prints it; a prefix's end is one such warning.
The transcode then either:

- **repairs** it, where the samples stay as they are, so that the output
  conforms; or
- **carries** it into the output, otherwise. A strict decode of the
  output refuses what was carried.

A line on standard output says what was repaired, and one what was
carried:

```text
$ pnj2k transcode damaged.j2c -o damaged.jhc --check
warning: damaged.j2c: the tile-part at byte 86 has a length that does not end on a marker
16253 bytes to 21685 (133.4%), 1 layer, magnitude bound 11 (T.814 8.7.3), in 11.6 ms
repaired: marker segments
check: the output decodes to the input's samples
```

#### Inputs it passes through or refuses

- An HTJ2K input or JPH file passes through as it is, a prefix of one
  included, and the tool says how many of its layers a prefix holds
  whole.
- Any other prefix that holds no layer whole is refused.
- These are refused with `--strict`, and handled without it:

  | Input | With `--strict` | Without |
  |---|---|---|
  | A region-of-interest shift past 37 bit-planes, which HTJ2K does not allow | refused | the shift is lowered to the least that still sets the region apart, which HTJ2K always allows |
  | A JP2 file of more than one opacity channel, or of one of a single colour, which a JPH file cannot hold | refused | those channel definitions are left out |

### `pnj2k bench <path>...`

Times decodes and encodes of every codestream, JP2 or JPH file in the
paths given (folders searched throughout, following no link in them),
and of prefixes of them, and
reports megapixels a second by size class and channel count, with what
the machine was and was doing:

    $ pnj2k bench corpus --cpu 12 --runs 3
    pnj2k 0.3.0 bench
    CPU        AMD Ryzen 9 9950X3D 16-Core Processor (32 logical), AVX-512
    System     Microsoft Windows [Version 10.0.26200.9974]
    Pinning    pinned to CPU 12
    Power      power plan Balanced
    Load       before: all CPUs 7% busy, CPU 12 0%, CPU 13 0%
               after:  all CPUs 10% busy, CPU 12 0%, CPU 13 1%
    Runs       least of 3 after one, 1 thread(s), reduce 0; guard 432 us at least, 436 at the end; 219 measurement(s) stayed disturbed
    Files      160 read, 0 failed

    Megapixels a second, by largest side and channels:
    side        ch  files        MP    decode    encode
    ...
    <= 512       3     19      4.59      71.2      75.5
    <= 1024      3     51     51.64     116.9     118.9
    <= 1024      4     14     14.68      94.8      87.9
    <= 2048      3     25    102.76     120.4     132.2
    ...

Each figure is a file's least time over its runs, after one that is not
timed, summed over the files of a size class: a decode takes parsing the
codestream and decoding it into a buffer kept from one decode to the
next, as a viewer does. Each measurement is guarded: a fixed piece of
arithmetic is timed before and after it, and a measurement taken while
that reads more than 5% over the least of its last 512 readings is
taken again, up to three times; the report counts those that stayed
disturbed, as a busy SMT sibling of the CPU pinned to leaves them.

A file that cannot be read, parsed, decoded or encoded is reported with
why, and the others are timed and make up the figures.

Options:

- `--decode`, `--encode` say what to time; with neither, both. An encode
  is of each decoded image, with Second Life's preset, lossless where the
  file is.
- `--prefixes LIST` decodes prefixes of each file too: percentages of its
  bytes (`25%`), byte counts (`600`, `2000`, the first fetches a viewer
  makes), or `layers`, where each quality layer ends. A prefix that ends
  inside the main header is not timed, since it does not decode.
- `--cpu N` pins the tool to logical CPU N, or to a list (`0,2,4`), with
  the system's own tool (PowerShell on Windows, `taskset` on Linux; macOS
  has no CPU affinity); `--cpu none` does not pin. The last CPU the tool
  may run on by default, and on Linux only those: the affinity it is
  started with, as `taskset` sets one, is kept to.
- `--threads N` decodes and encodes on N threads; one by default.
- `--runs N` times each file N times after one untimed run; 5 by default.
- `--reduce N` discards N resolution levels in every decode.
- `--json` writes the machine, every file's times and the tables as JSON.
- `--stages` adds each stage's share of the least decode, by size class:
  packet headers, code-blocks, the wavelet, packing and the rest (the tool
  built with its `timing` feature, which slows every decode a little).

The power plan is the active Windows power scheme, the CPU governor,
energy preference and platform profile on Linux, or the low-power mode
on macOS. The load is the share of every CPU and of the CPUs pinned to
and their SMT siblings that was busy over a second, on Windows and
Linux, and the load averages on Linux and macOS.

## Image formats

`decode` writes, by the output's extension:

| Extension | Format | Channels per pixel |
|---|---|---|
| `.png` | PNG | 1 to 4: grey, grey and alpha, RGB, RGBA |
| `.pgm` | binary PGM (P5) | 1 |
| `.ppm` | binary PPM (P6) | 3 |
| `.pnm` | PGM or PPM | 1 or 3 |
| `.pam` | PAM (P7) | any |

- Each is written at 8 or 16 bits per sample. Netpbm files hold 16-bit
  samples big-endian, with a maximum of 65535.
- Any other extension, or a format that cannot hold the image's
  channels, is a usage error.

`encode` reads:

- PNG, binary PGM (P5), binary PPM (P6) and PAM (P7) files of 8 or 16
  bits per sample, telling them apart by their first bytes.
  - PNG palettes are looked up, and transparency chunks become alpha.
  - Netpbm samples whose maximum is below 255 are scaled to 255. Those
    whose maximum is past it are coded at as many bits as the maximum
    takes, scaled so that the maximum stays white: a maximum of 4095 or
    65535 leaves them as they are, and one of 1000 scales them to 1023.
  - A PAM file may have 1 to 16 channels.
- With `--component`, PGX files, one component each, of 1 to 32 bits,
  signed or not.

`encode` writes codestreams and JP2 files:

- It refuses an output named `.jpx` or `.jpf`.
- An output named `.jhc` (an HTJ2K codestream) or `.jph` (a JPH file) is
  coded with HT code-blocks, as `--block-style ht` codes any.
- HT code-blocks under a JP2 header make a JPH file, so an output named
  `.jp2` does not take them.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | A file could not be read, parsed, decoded, encoded or written. `info` and `bench` exit 1 if any file failed, after describing or timing the rest. |
| 2 | A usage error: arguments that are missing or malformed, an output extension the tool does not write, an output that names an input file (which the tool never writes over), or a request the image cannot meet, such as components it does not have, more levels discarded than it has, or an output format that cannot hold its channels. `bench` exits 2 if that is why every file that failed did. |

Errors go to standard error as `error: <file>: <what failed>: <why>`,
and warnings as `warning: <file>: <warning>`.

## JSON output

`pnj2k info --json` prints one JSON array, holding an object for each
file in the order given.

- A file that failed is `{"file": ..., "error": ...}`, where the error is
  the message printed to standard error.
- Otherwise the object has these members, in this order:

| Member | Type | Meaning |
|--------|------|---------|
| `file` | string | The path as given. |
| `container` | string | `"codestream"`, `"jp2"` or `"jph"`. |
| `bytes` | number | The file's length. |
| `mode` | string | `"lenient"` or `"strict"`. |
| `width`, `height` | number | The image size. |
| `x_offset`, `y_offset` | number | The image's offset on the reference grid. |
| `profile` | number | The capabilities field (Rsiz). |
| `profile_number` | number or null | The profile number a PRF marker segment gives, past what Rsiz holds; `null` where there is none. |
| `corresponding_profile` | number or null | For an HTJ2K codestream with a CPF marker segment, the Rsiz of the Part 1 codestream it corresponds to: 1 for Profile 0, 2 for Profile 1. |
| `components` | array | Per component: `precision` (bits), `signed`, `dx` and `dy` (sub-sampling), and `levels` (the main header's decomposition levels for it, a COC's or else COD's, or `null` where the walk above stopped before it could tell which). |
| `tiles` | object | `count`, nominal `width` and `height`, and `parts`, the tile-parts found. |
| `levels` | number | The main header's decomposition levels. |
| `min_levels` | number | The fewest levels any tile-component has: the most a decode can discard. |
| `layers` | number | Quality layers. |
| `progression` | string | `"LRCP"`, `"RLCP"`, `"RPCL"`, `"PCRL"` or `"CPRL"`. |
| `code_block` | object | Nominal `width` and `height`, and `style`, an array of the flag names above. |
| `precincts` | array or null | Per resolution, lowest first, the precinct `[width, height]`; `null` where COD gives no sizes and precincts are maximal. |
| `reversible` | boolean | Whether the wavelet is the reversible 5/3. |
| `colour_transform` | boolean | Whether the first three components go through a colour transform. |
| `quantisation` | object or null | `style` (`"none"`, `"derived"` or `"expounded"`) and `guard_bits`; `null` where the main header's QCD could not be read. |
| `sop`, `eph` | boolean | Whether the main header's coding style, or a tile-part header's, allows SOP markers before packets and puts EPH markers after their headers. |
| `markers` | array | Per marker the headers hold, in the order each first appears: `name` (such as `"SIZ"`, or `"0xFF59"` for one without a name here) and `count`. |
| `comments` | array | Per comment: `registration` (0 binary, 1 text), `length` in bytes, and `text`, or `null` where it is not text. |
| `jp2` | object or null | JP2 header metadata, described below. `null` for raw codestreams. |
| `reach` | object | `complete`, whether every packet was wholly present, and `layers`, per number of discarded levels from 0, the layers wholly present. |
| `layer_ends` | array or null | With `--layer-ends`, per layer the data holds whole, where its last packet ends: the prefix that holds it; otherwise `null`. |
| `warnings` | array | The parse's warnings, as text. |

The `jp2` object has these members:

| Member | Meaning |
|---|---|
| `width`, `height`, `components` | Values from the image header. |
| `bits_per_component` | BPC: precision minus 1, with the high bit set for signed samples. 255 means components differ. |
| `compression`, `colourspace_unknown`, `intellectual_property` | The image header's C, UnkC and IPR fields. |
| `component_bits` | Bits-per-component box values in BPC form. Empty if the box is absent. |
| `colour` | Colour specifications in file order; the first is used. See below. |
| `palette` | `null`, or an object with `entries` and `columns`. Each column gives `precision` and `signed`. |
| `mapping` | Per channel, `component` and `palette_column`. The latter is `null` for a direct mapping. |
| `channels` | Per definition, `channel`, `kind` and `association`. See below. |
| `capture_resolution`, `display_resolution` | `null`, or `vertical` and `horizontal` in grid points per metre. A zero denominator gives `null` for that value. |

Each `colour` entry is one of:

- `{"kind": "enumerated", "space": N}`, with 16 for sRGB, 17 for
  greyscale or 18 for sYCC;
- `{"kind": "icc", "length": N}`;
- `{"kind": "parameterised", "primaries": N, "transfer": N, "matrix": N, "full_range": B}`:
  a JPH file's colour specification, by ITU-T H.273's code points (T.814
  Table D.3);
- `{"kind": "unknown"}`, for a kind a later library reads that this tool
  does not describe.

Each channel's `kind` is:

| Kind | Meaning |
|---|---|
| 0 | colour |
| 1 | opacity |
| 2 | premultiplied opacity |
| 3 | a JPH file's application-defined colour (T.814 D.6.3), whose `association` is a number the application gives it |
| 65535 | unspecified |

Later versions may add members. Existing member names and meanings
remain unchanged.

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license]
at your option.

[pnj2k]: ../pnj2k
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
