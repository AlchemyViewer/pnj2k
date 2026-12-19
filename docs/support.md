# What pnj2k supports

This page lists what pnj2k reads and writes, and where it stops. Use it
to check whether pnj2k suits your files before you build on it.

**In short:** pnj2k reads and writes JPEG 2000 Part 1 and HTJ2K, as
codestreams or as JP2 and JPH files. It does not support JPEG 2000
Part 2, JPX files that need it, Motion JPEG 2000 or JPIP.

To find out about one file, ask the [command-line tool]. `info` describes
the file, and names anything in it that pnj2k cannot read:

```sh
pnj2k info image.jp2
```

Some terms here are explained in the [glossary](glossary.md).

## Contents

- [Reading](#reading)
- [Writing](#writing)
- [Transcoding to HTJ2K](#transcoding-to-htj2k)
- [Platforms](#platforms)
- [Limits when reading](#limits-when-reading)
- [Limits when writing](#limits-when-writing)
- [Quality layers in HTJ2K](#quality-layers-in-htj2k)
- [Limits of each interface](#limits-of-each-interface)

## Reading

| | Supported |
|---|---|
| **Part 1 codestreams** | Every coding feature, within the [limits below](#limits-when-reading) |
| **HTJ2K codestreams** | HT code-blocks, alone or mixed with Part 1 code-blocks in one tile-component, with every other Part 1 feature |
| **JP2 and JPH files** | The first codestream in the file, its header, palette and channel definitions |
| **Samples** | 1 to 38 bits, signed or unsigned, full size or subsampled |
| **Partial files** | Any prefix that holds the whole main header |
| **Partial decodes** | Any resolution, any rectangle, any range of components, or the first few quality layers |

"Every coding feature" of Part 1 means:

- all five progression orders, and progression order changes;
- tiles, tile-parts and precincts;
- packed packet headers (PPM and PPT), and SOP and EPH markers;
- every code-block style;
- both wavelets, and both colour transforms;
- regions of interest (maxshift).

**Colour.** By default you get the channels as the file holds them. You
can ask for:

- **Conversion to sRGB**, from sYCC and from the restricted ICC profiles
  that a JP2 file may carry: monochrome, and three-component matrix-based
  input and display profiles. Grey converts to sRGB's greyscale. A JPH
  file's parameterised colour converts for H.273's standard dynamic range
  code points. Conversion upsamples subsampled components first, as the
  JP2 reader tests in ITU-T T.803 Annex G do.
- **Upsampling** alone, without a colour conversion.
- **Interpolation** between a subsampled component's samples, in either
  of those, rather than repeating them.

## Writing

| | Supported |
|---|---|
| **Formats** | Part 1 or HTJ2K codestreams, and JP2 or JPH files |
| **Lossless or lossy** | Either, chosen for each component if you like |
| **Samples** | 1 to 38 bits, signed or unsigned, full size or subsampled |
| **Quality layers** | Targets in bytes, as a PSNR or as a slope, or every pass |
| **Layout** | Tiles, tile-parts, precincts, all five progression orders and changes between them, image offsets |
| **Coding** | Decomposition levels, code-block sizes and styles, quantisation, regions of interest, optional markers |
| **Profiles** | Profile 0 and Profile 1 |

There is also a preset for streamed textures. It covers colour, data and
normal maps, lossy or lossless. It writes one tile, five decomposition
levels, and layers that end at 600 bytes, at 2000 bytes, then at four
times more each, up to an eighth of the raw image.

## Transcoding to HTJ2K

A transcode turns a Part 1 codestream into HTJ2K, or a JP2 file into a
JPH file with the same header. The output decodes to the same samples as
the input, and the transcode is several times as fast as decoding the
image and encoding it again.

You choose what happens to the quality layers:

| Choice | What you get |
|---|---|
| **One** (the default) | A single layer, with the fewest packets. |
| **Kept** | The input's layers and packets, as T.814 8.8 defines. A decode of fewer layers than the input has may lack some code-blocks. |
| **Exact** | The input's layers, each decoding to what it did before. With many layers this takes several times the bytes, and some decoders do not read it. |

You can also hold the output to the magnitude bound of a decoder that
claims one, and transcode a prefix to the layers it holds whole.

## Platforms

| Platform | Instruction sets |
|---|---|
| x86-64 | SSE2, SSE4.2, AVX2 and AVX-512 |
| AArch64 | NEON |
| WebAssembly | simd128 |
| Elsewhere | Scalar code |

pnj2k picks the best one the CPU has at run time, and **gives the same
output on all of them, bit for bit**. CI tests Windows, Linux on x86-64
and AArch64, and macOS.

**Little-endian only.** The codec, the C API and the tool refuse to build
for a big-endian target. The vector code reads memory in little-endian
order, so a big-endian build would give wrong results, and refusing to
build is the safer failure.

## Limits when reading

**Part 2 and other file types** are refused, with an error that names
what the file needs. They include Motion JPEG 2000, and JPX files that do
not say they are JP2 or JPH compatible.

**Part 2 marker segments** in a file that does not declare a Part 2
capability are skipped with a warning, as T.800 A.1 asks. Strict mode
refuses them.

**Colour spaces** past those [listed above](#reading) are refused when you
ask for sRGB. Other enumerated spaces, such as JPX's, and other ICC
profiles are among them. You can still decode such a file without the
conversion.

**Upsampling** repeats samples, or interpolates linearly between them.
There is no longer filter. Interpolation places each component by its
registration offset (CRG) against the first component's. Repeating takes
no account of the offsets. A component that a palette looks up holds
indices, so it is always repeated.

**Very deep code-blocks** decode their 62 most significant bit-planes,
and drop the rest. Only a large region-of-interest shift can make a
code-block that deep. T.803 A.1.6 allows this: its highest compliance
class asks a decoder for 30.

**Warnings** stop at 256 distinct ones for each parse or decode. The rest
are dropped.

**JPIP**, the protocol for browsing images over a network, is outside the
project's scope.

## Limits when writing

**Size and channels.** Interleaved pixels may have 1 to 16 channels, and
up to 32,768 samples a side.

**JP2 and JPH files** hold the header boxes and the codestream. pnj2k does
not write XML, UUID or intellectual property boxes.

**One set of coding parameters.** You choose parameters for the image and
for each component. They are written in the main header and apply to every
tile: tile-part headers carry no COD, COC, QCD, QCC, RGN or POC of their
own.

**Profiles.** Only Profile 0 and Profile 1 can be declared, and
parameters that break the one you declare are refused. Cinema, broadcast
and IMF profiles describe sequences of frames, whose limits one image
cannot establish.

**Comments** hold what ISO/IEC 8859-15 (Latin-9) can encode, as T.800
registers them. Other text is refused.

**Byte targets** count the codestream's headers and packet data. A JP2
file's boxes come on top. Headers, and passes that earlier layers already
took, can exceed a small target on their own.

**Encodes that fail.** A few unusual combinations cannot be written:

- lossless samples that need more than Part 1's 37 magnitude bit-planes,
  which can happen only above 33 bits of input precision;
- a region-of-interest shift that pushes a code-block past 62 bit-planes;
- an "every pass" layer that cannot hold every pass. A packet can add at
  most 164 passes to a code-block (T.800 Table B.4), and a large
  region-of-interest shift can need more.

## Quality layers in HTJ2K

In Part 1, splitting an image into quality layers costs almost nothing.
In HTJ2K it does, because each set of a code-block's passes codes the
block over again. So you have a choice when you encode several layers:

| Choice | What it does |
|---|---|
| **Single** (the default) | Writes each code-block once, whole, in one layer. Every decoder reads it. |
| **Multiple** | Lets a later layer send a code-block again, at higher quality. Each layer is then nearer the best for its size, but few decoders read it. |

pnj2k reads both. A decode uses the last set of each code-block within
the layers you ask for.

## Limits of each interface

| Interface | Limit |
|---|---|
| **C API** | 64-bit targets only, since the layout of its structs is fixed. [c-api-reference.md](c-api-reference.md#not-in-the-c-api) lists the parts of the Rust API it does not reach. |
| **JavaScript** | One thread and no cancellation. To decode in parallel, use workers, with a decoder in each. |

[command-line tool]: ../crates/pnj2k-cli/README.md
