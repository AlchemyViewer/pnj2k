# pnj2k-cli

**`pnj2k` is a command-line tool for JPEG 2000 images.** Use it to look
inside JPEG 2000 files, convert them to and from ordinary images, and turn
them into HTJ2K.

It is built on the [pnj2k] codec. New to JPEG 2000?
[JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains the ideas this page uses.

## Contents

- [Installing](#installing)
- [Recipes](#recipes)
- [Describing files: `pnj2k info`](#describing-files-pnj2k-info)
- [Decoding: `pnj2k decode`](#decoding-pnj2k-decode)
- [Encoding: `pnj2k encode`](#encoding-pnj2k-encode)
- [Converting to HTJ2K: `pnj2k transcode`](#converting-to-htj2k-pnj2k-transcode)
- [Image formats](#image-formats)
- [Exit codes](#exit-codes)
- [JSON output](#json-output)
- [Licence](#licence)

## Installing

```sh
cargo install pnj2k-cli
```

Or, from a checkout of the repository:

```sh
cargo install --path crates/pnj2k-cli
```

Run `pnj2k help` to list the commands, and `pnj2k help <command>` for the
options of one.

## Recipes

**What is in this file?**

```sh
pnj2k info photo.jp2
```

**Convert to PNG,** at full size, or an eighth of the width and height:

```sh
pnj2k decode photo.jp2 -o photo.png
pnj2k decode photo.jp2 -o thumbnail.png --reduce 3
```

**Convert to PNG with sRGB colours,** whatever colour space the file uses:

```sh
pnj2k decode photo.jp2 -o photo.png --srgb
```

**Make a lossless JPEG 2000 file:**

```sh
pnj2k encode photo.png -o photo.jp2 --lossless
```

**Make a smaller, lossy one,** for a quality of 40 dB, or a size of 200,000
bytes:

```sh
pnj2k encode photo.png -o photo.jp2 --layers psnr:40
pnj2k encode photo.png -o photo.jp2 --layers 200000
```

**Make a file to stream,** with a preview in the first 2000 bytes:

```sh
pnj2k encode photo.png -o photo.j2c --layers 2000,psnr:40
```

**Make a texture for Second Life or OpenSim:**

```sh
pnj2k encode texture.png -o texture.j2c --second-life
```

**Convert to HTJ2K,** and check that the samples did not change:

```sh
pnj2k transcode photo.jp2 -o photo.jph --check
```

**Check that a file follows the standard.** This fails if anything had to be
worked around:

```sh
pnj2k decode photo.jp2 -o photo.png --strict
```

**Use it in a script.** `info --json` prints JSON, and every command's
[exit code](#exit-codes) says whether it worked:

```sh
pnj2k info photo.jp2 --json
```

## Describing files: `pnj2k info`

```text
pnj2k info [options] <file>...
```

Describes each file: its size, its components, its tiles and layers, how it
was coded, and how much of it is there.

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

How to read some of it:

- **levels** is how many times you can halve the image with
  `decode --reduce`.
- **reach** is what the file holds. For each `--reduce`, it gives the size
  you would get, and how many quality layers are complete. A file cut short
  has fewer at the larger sizes.
- **warnings** are problems in the headers. Damage inside the image data
  shows only when you decode the file.

| Option | What it does |
|---|---|
| `--json` | Prints [JSON](#json-output) instead. |
| `--strict` | Fails a file that departs from the standard, where lenient mode, the default, reports a warning. This also finds damaged packet headers. |
| `--layer-ends` | Also says how many bytes you need for each quality layer at full resolution, with the layers before it. |

For a JP2 file, it also describes the image header, bits per component,
colour specifications, palette, component mapping, channel definitions, and
the capture and display resolutions. Only the first colour specification is
used, and later ones are marked ignored.

The code-block style flags are:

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

In a damaged file, the tile-parts and markers are those the parse met. Where
a length leads to bytes that are not a marker, the parse searches on for the
next one and warns, and the `tiles` and `markers` lines count what it read
past that point too. [Where the coding parameters come
from](#where-the-coding-parameters-come-from) has more on such files.

## Decoding: `pnj2k decode`

```text
pnj2k decode [options] <input> -o <output>
```

Decodes a codestream or a JP2 file to PNG or Netpbm. The output's extension
chooses [the format](#image-formats).

```text
$ pnj2k decode texture.j2c -o small.png --reduce 2
wrote small.png: 64x64, RGB, 8 bits per sample
```

**Choosing what to decode:**

| Option | What it does |
|---|---|
| `--reduce N` | Halves the width and the height N times, rounding up. |
| `--layers N` | Decodes at most N quality layers, N at least 1. The default is all of them. |
| `--components A..B` | Decodes components A up to, but not including, B: `0..3` is the first three. `--components A` decodes one. |

**Choosing what you get:**

| Option | What it does |
|---|---|
| `--format 8`, `--format 16` | Sets the bits for each sample. The default is 16 where a component has more than 8 bits, and 8 otherwise. Samples are scaled with rounding, and signed ones offset by half their range. |
| `--srgb` | Converts a JP2 file's colours to sRGB ([more](#colour-and-upsampling)). It cannot be used with `--components`. |
| `--upsample` | Brings sub-sampled components to the image's size, so that they fit in one image. |
| `--interpolate` | Makes `--srgb` and `--upsample` blend between samples, rather than repeat them. |

**Choosing how to decode:**

| Option | What it does |
|---|---|
| `--strict` | Fails on anything that departs from the standard. |
| `--threads N` | Uses N threads. The default is as many as the machine runs at once. The image is the same on any number. |
| `--floating-point` | Uses floating point for every lossy component, which is slower and slightly more precise ([more](#fixed-or-floating-point)). |

Warnings go to standard error, and a line that says what was written goes to
standard output.

### What you get from unusual files

**Incomplete files** decode to what they hold, with a warning. The line on
standard output says how many layers there were at the size decoded.

**More than one output file.** Some components cannot go in one image: more
than four of them, or ones of different sizes, where you gave neither
`--srgb` nor `--upsample`. Each then goes to a grey image of its own. `-o
out.png` writes `out-0.png`, `out-1.png` and so on, numbered by component.
These are the components as they are, without a JP2 file's palette or
channel definitions.

**JP2 palettes and channels** are applied, unless you give `--components`:
palette indices are looked up, the colours put in order, and opacity put
after them. Premultiplied opacity is written as the file holds it, with a
warning, because PNG's and PAM's alpha is not premultiplied.

### Colour and upsampling

`--srgb` converts sYCC and the restricted ICC profiles that JP2 allows:
monochrome, and three-component matrix-based input and display profiles
without lookup tables for rendering intent 0. It converts grey to sRGB's
greyscale. Files that are already sRGB or greyscale, and raw codestreams, are
written as they are.

It upsamples sub-sampled components first, to T.800 I.5.3.1.1's default image
size. That is the reference grid, unless every component is sub-sampled: then
it is the grid divided by their common sub-sampling. `--upsample` takes them
to the grid too.

`--interpolate` gives a smoother picture, in no more time. It places each
component by its registration offset (CRG), so that colour is where the
samples lie. A component that a palette looks up is still repeated, since it
holds indices. Repeating is what ITU-T T.803 Annex G's reference image of a
sub-sampled file does, so leave the option out to compare with one.

### Fixed or floating point

The lossy wavelet of components of up to 8 bits usually runs in 16-bit fixed
point, which is faster. For an ordinary image, it is within about one code
value of floating point. Truncated or damaged data that decodes far outside
its range can saturate it. `--floating-point` avoids both.

Some components use floating point whether you ask or not: most finely coded
whole files, an image's alpha, a component with every level discarded, and an
image that decodes to 32 by 32 pixels or fewer.
[behaviour.md](../../docs/behaviour.md#fixed-or-floating-point) has the exact
rules.

## Encoding: `pnj2k encode`

```text
pnj2k encode [options] <input> -o <output>
```

Encodes a PNG, PGM, PPM or PAM image as JPEG 2000. An output ending in `.jp2`
is a JP2 file, and one ending in `.jhc` or `.jph` is HTJ2K. Anything else is a
raw codestream.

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

The table shows where each quality layer ends. `end` is how many bytes of the
file you need for it, and `bytes` is its share of them. The last two bytes of
the file, its end marker, belong to no layer.

With no options, the encode is lossy, with one quality layer that holds
everything. That is large, so most encodes should set `--layers` or
`--lossless`.

### The options you will use most

| Option | What it does |
|---|---|
| `--lossless` | Keeps every pixel exactly. |
| `--layers LIST` | Says where each quality layer ends, separated by commas. Each is a number of bytes, `bpp:F` (bits for each pixel), `psnr:DB`, `slope:S`, or `all` for everything. |
| `--second-life` | Uses the [streaming preset](#the-second-life-preset). |
| `--content colour\|data\|normal` | Says what the image holds ([more](#what-the-image-holds)). |
| `--resize WxH` | Resizes an 8-bit image first. |
| `--jp2` | Writes a JP2 file, whatever the extension. |
| `--comment TEXT` | Adds a comment. Repeat it for more. |
| `--threads N` | Uses N threads. The default is as many as the machine runs at once. The file is the same on any number. |

### The Second Life preset

`--second-life` uses the upload profile that Second Life and OpenSim viewers
expect:

- quality layers that end at 600 bytes, at 2000 bytes, then at four times
  more each, up to an eighth of the raw image;
- more weight for detail seen close up, at half strength, and for alpha, by
  1.5;
- no alpha channel, if it is opaque everywhere.

### What the image holds

`--content` decides how the image is treated:

| Value | For | How it is coded |
|---|---|---|
| `colour` (or `color`), the default | Ordinary images | Through a colour transform, with colour weighted as colour |
| `data` | Masks, and values packed into channels | With no colour transform, and every component weighted the same |
| `normal` | Normal maps | As data. Resizing renormalises its vectors. |

With `--lossless`, a normal map uses the reversible colour transform if an
estimate says that is smaller. If the estimates are close, both are tried and
the smaller kept.

`--resize` averages colour in linear light, renormalises normal maps, and
averages data as it is.

### Where the bytes go

These decide what each quality layer spends its bytes on:

| Option | What it does |
|---|---|
| `--weighting near\|chroma\|off\|distance=N` | How error is weighed between the parts of the image. `near` favours what shows in texels seen close up, and is `--second-life`'s default. `chroma` weighs chroma down. `off` weighs nothing, and is the default otherwise. `distance=N` suits N texels for each degree of view. |
| `--weighting-strength F` | How strongly it is applied, from 0 to 1: the power each weight is raised to. The default is 1, or 0.5 with `--second-life`, even if you also give a `--weighting`. Weaker weights raise the PSNR at full size, and make smaller sizes look worse. |
| `--alpha-weight F` | How much alpha's error counts against colour's, from 1/64 to 64. The default is 1, or 1.5 with `--second-life`. |
| `--rate F` | Uses the preset's layer schedule, with its last lossy layer at F times the raw image's size, above 0 and at most 1. The preset's is 0.125. |
| `--quality-cap MSE` | Stops adding data once the estimated mean squared error for each sample, in 8-bit code values, is this low. |
| `--no-quality-cap` | The default, kept for scripts that pass it. |
| `--fill-transparent` | Fills the colour of fully transparent pixels from their neighbours, in an 8-bit image. It saves bytes and stops halos when a texture is filtered, but changes pixels that show if the texture is used as opaque. |

A quality cap does not apply to lossless encodes, or to an image's alpha,
which fills each layer's byte target as far as it can. An image's alpha is the
second channel of two, or the fourth of four.

### JP2 files

| Option | What it does |
|---|---|
| `--colour srgb\|grey\|sycc` | Names the colour space. The default is sRGB for three components or more, and greyscale for fewer. |
| `--icc FILE` | Uses an ICC profile instead. Signed colour components need this, since the named spaces take unsigned ones only (T.800 Table I.10). |
| `--alpha opacity\|premultiplied\|unspecified` | Says what the last channel of two or four is (T.800 Table I.16). The default is opacity of the whole image, or unspecified for PGX input. `unspecified` leaves the channel undefined, as T.800 I.5.3.6 then writes it. |

**A PNG's own colour information is not copied.** If it names a colour space
other than sRGB, the JP2 file still names the default one, but says that its
colour space is unknown (UnkC, T.800 I.5.3.1), and the tool warns you. This
happens where the PNG has an ICC profile, a cICP chunk that names another
space, or, with no sRGB chunk, a gamma or (for colour) chromaticities other
than sRGB's. Give `--colour` or `--icc` to say what it is. `--icc` takes a
profile that you have saved from the PNG as a file.

### Controlling the codestream

Most people never need these. They set the coding parameters of JPEG 2000
directly.

**Layout:**

| Option | What it does |
|---|---|
| `--tiles WxH[@X,Y]` | Cuts the image into tiles. The grid starts at X,Y, or at the image's origin. |
| `--tile-parts one\|resolution\|layer\|component` | Starts a tile-part where the resolution, layer or component changes. |
| `--per-tile` | Meets the layer targets tile by tile, each taking its share of them. |
| `--progression lrcp\|rlcp\|rpcl\|pcrl\|cprl` | Sets the order of the data. |
| `--poc RS,CS,LYE,RE,CE,ORDER[;...]` | Changes the order partway through. |
| `--origin X,Y` | Places the image at X,Y on the reference grid. |
| `--profile 0\|1` | Declares Profile 0 or 1, and refuses what breaks it. An HTJ2K codestream names it as the profile it corresponds to, in a CPF marker segment. |

**Coding:**

| Option | What it does |
|---|---|
| `--levels N` | Sets the decomposition levels, from 0 to 32. |
| `--blocks WxH` | Sets the code-block size: powers of two from 4 to 1024, and at most 4096 samples. |
| `--block-style LIST` | Takes `bypass`, `reset`, `termall`, `vcausal`, `pterm` and `segmark`, separated by commas; or `ht` for HTJ2K, alone or with `vcausal`. |
| `--ht-sets single\|multiple` | How HTJ2K splits code-blocks over several layers ([below](#layers-in-htj2k)). |
| `--precincts WxH[,WxH...]` | Sets the precinct sizes, in powers of two, from the highest resolution to the lowest ([below](#precinct-sizes)). |
| `--mct on\|off` | Turns the colour transform on or off. |
| `--quantisation expounded\|derived` | Sets the quantisation style. |
| `--step F` | Sets the base quantisation step, as a fraction of each component's range. |
| `--guard-bits N` | Sets the guard bits. |
| `--roi X,Y,W,H[:C,...]` | Puts a region first, with maxshift, on the components listed or on all. Repeat it for more rectangles. |

**Optional markers:** `--sop`, `--eph`, `--tlm`, `--plt` (or
`--packet-lengths`), `--plm`, `--ppm` and `--ppt` write each marker segment,
and `--crg X,Y[;X,Y...]` writes component registration offsets.

**Separate components:** `--component FILE`, repeated, reads PGX files in
place of an image, one for each component, in order. One smaller than the
largest is sub-sampled to fit it.

#### Precinct sizes

The last size you list is the lowest resolution's. If you list fewer sizes
than there are resolutions, the first repeats for the higher ones. So with
five levels, `--precincts 64x64,32x32` gives the lowest resolution 32x32, and
the five above it 64x64.

#### Layers in HTJ2K

- `--ht-sets single`, the default, writes each code-block whole, in one
  layer. Every decoder reads it, and the last layer is as good as a single
  layer of its size.
- `--ht-sets multiple` lets a later layer add to a code-block, or send it
  again. Each layer is then nearer the best for its size, but the file is
  larger, and few decoders read it.

#### Comments

A comment holds at most 65,531 characters, each one that ISO/IEC 8859-15
(Latin-9) has, as its registration says. Anything else is a usage error. An
empty comment writes nothing, since a marker segment cannot hold one.

#### When parameters are refused

Parameters that the encoder cannot use are usage errors, and the message names
them: more than 32 levels, an empty layer list, or anything that breaks the
profile you declare.

The memory that threads keep counts against what the image allows its
parameters. So code-blocks or precincts of a few samples may be refused on
many threads, though one takes them. The message says so, and `--threads 1`
then works.

## Converting to HTJ2K: `pnj2k transcode`

```text
pnj2k transcode [options] <input> -o <output>
```

Turns a Part 1 codestream into an HTJ2K codestream, or a JP2 file into a JPH
file. It never decodes to pixels, so it is fast, and the output decodes to the
same samples.

```text
$ pnj2k transcode texture.j2c -o texture.jhc --check
393089 bytes to 427313 (108.7%), 1 layer, magnitude bound 8 (T.814 8.7.3), in 25.3 ms
check: the output decodes to the input's samples
```

| Option | What it does |
|---|---|
| `--check` | Decodes both files, and fails if any sample differs. |
| `--layers one\|kept\|exact` | Says which quality layers to write (below). |
| `--magnitude-bound B` | Holds the output to a bound that a decoder claims, from 8 to 74 (T.814 8.7.3, T.803's MMAGB). It drops as few passes as that takes, so the output then decodes close to the input rather than exactly. The tool says how many went. |
| `--strict` | Refuses an input that a strict decode refuses, before anything is written. |
| `--threads N` | Uses N threads. The default is as many as the machine runs at once, and no more than there is work for. The output is the same on any number. |

| `--layers` | What you get |
|---|---|
| `one`, the default | A single layer. |
| `kept` | The input's layers and packets, as T.814 8.8 defines, with a CPF marker segment that names the input's profile. A decode of only the first layers lacks any code-block whose last cleanup pass is in a later one. |
| `exact` | The input's layers, each decoding to what it did before. With many layers this takes several times the bytes, and some decoders do not read it. |

Name the output to suit the input: `.jph` or `.jp2` for a JP2 file, and
`.jhc`, `.j2c` or `.j2k` for a codestream. The other way round is a usage
error.

A JPH file keeps the JP2 file's palette, channel definitions and resolutions,
and its first colour specification, the one a JP2 reader uses. Boxes outside
the header box, such as XML and UUID boxes, are not kept.

### Incomplete and damaged files

An incomplete file is transcoded to the quality layers it holds whole. If it
holds none, it is refused. An HTJ2K codestream or a JPH file passes through
unchanged.

Without `--strict`, a transcode works wherever a decode does. It prints what
was wrong as warnings, then one line for what it did about it:

- **repaired:** the problem is gone, the samples are the same, and the output
  conforms;
- **carried:** repairing it would have changed the samples, so the output has
  it too, and a strict decode refuses it.

```text
$ pnj2k transcode damaged.j2c -o damaged.jhc --check
warning: damaged.j2c: the tile-part at byte 86 has a length that does not end on a marker
16253 bytes to 21685 (133.4%), 1 layer, magnitude bound 11 (T.814 8.7.3), in 11.6 ms
repaired: marker segments
check: the output decodes to the input's samples
```

`--check` decodes the output in strict mode, which also checks that it
conforms. If a problem was carried, it uses lenient mode, as for the input. If
passes were dropped for a magnitude bound, the samples may differ.

Two things that HTJ2K cannot hold are refused with `--strict`, and handled
without it:

| Input | Without `--strict` |
|---|---|
| A region-of-interest shift past 37 bit-planes | The shift is lowered to the least that still sets the region apart, which HTJ2K always allows. |
| A JP2 file with more than one opacity channel, or one for a single colour | Those channel definitions are left out. |

## Image formats

`decode` writes these, by the output's extension, at 8 or 16 bits a sample:

| Extension | Format | Channels per pixel |
|---|---|---|
| `.png` | PNG | 1 to 4: grey, grey and alpha, RGB, RGBA |
| `.pgm` | binary PGM (P5) | 1 |
| `.ppm` | binary PPM (P6) | 3 |
| `.pnm` | PGM or PPM | 1 or 3 |
| `.pam` | PAM (P7) | any |

Netpbm files hold 16-bit samples big-endian, with a maximum of 65535. Any
other extension, or a format that cannot hold the image's channels, is a usage
error.

`encode` reads:

- **PNG,** with palettes looked up, and transparency chunks made into alpha;
- **binary PGM, PPM and PAM,** where a PAM file may have 1 to 16 channels;
- **PGX,** with `--component`: one component each, of 1 to 32 bits, signed or
  not.

It tells PNG and Netpbm apart by their first bytes, and takes 8 or 16 bits a
sample. Netpbm samples with a maximum below 255 are scaled to 255. Those with
a larger one are coded with as many bits as it takes, scaled so that white
stays white: a maximum of 4095 or 65535 changes nothing, and one of 1000
scales to 1023.

`encode` writes codestreams and JP2 files:

- An output named `.jhc` or `.jph` is HTJ2K, as with `--block-style ht`.
- HTJ2K in a file is a JPH file, so `.jp2` does not take it.
- An output named `.jpx` or `.jpf` is refused.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | A file could not be read, parsed, decoded, encoded or written. `info` exits 1 if any file failed, after describing the rest. |
| 2 | A usage error: arguments that are missing or malformed, an output extension the tool does not write, an output that names an input file (which the tool never writes over), or a request the image cannot meet, such as components it does not have, more levels discarded than it has, or an output format that cannot hold its channels. |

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
| `components` | array | Per component: `precision` (bits), `signed`, `dx` and `dy` (sub-sampling), and `levels` (the main header's decomposition levels for it, a COC's or else COD's, or `null` where the walk [below](#where-the-coding-parameters-come-from) stopped before it could tell which). |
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

### Where the coding parameters come from

This matters only for damaged files, and for files whose tiles are coded
differently. The code-block style, the precincts, the quantisation and each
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

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license]
at your option.

[pnj2k]: ../pnj2k
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
