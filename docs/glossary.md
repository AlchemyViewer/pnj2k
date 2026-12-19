# Glossary

JPEG 2000 has a vocabulary of its own. This page explains the terms that
pnj2k's documentation uses, starting with the ones you will meet first.

You do not need all of it. To decode and encode images,
[the basics](#the-basics) are enough. Read on when a page sends you here.

## Contents

- [The basics](#the-basics)
- [Inside a codestream](#inside-a-codestream)
- [Inside the codec](#inside-the-codec)
- [Markers](#markers)
- [The standards](#the-standards)

## The basics

| Term | What it means |
|---|---|
| **Codestream** | The compressed image on its own, with no file format around it. Usually named `.j2c` or `.j2k`. |
| **JP2 file** | A codestream wrapped in *boxes* that add a colour space, a palette, a resolution and other metadata. Named `.jp2`. |
| **HTJ2K** | High-Throughput JPEG 2000, Part 15 of the standard. It replaces the slowest part of the codec with a much faster one, for slightly larger files. Codestreams are often named `.jhc`. |
| **JPH file** | What JP2 is to JPEG 2000, for HTJ2K. Named `.jph`. |
| **Part 1** | Ordinary JPEG 2000, as opposed to HTJ2K. |
| **Reversible, irreversible** | Lossless and lossy. A reversible encode uses the 5/3 wavelet and gives back exactly the pixels you put in. An irreversible one uses the 9/7 wavelet and makes much smaller files. |
| **Resolution level** | The wavelet stores an image as a small version of itself, plus the detail needed to double its size, several times over. Each level you *discard* halves the width and the height. |
| **Quality layer** | A slice of the data that refines the whole image. The first layer gives a coarse picture, and each one after it sharpens the picture. |
| **Prefix** | The start of a file: the bytes that have arrived so far. |
| **Reach** | How much of the image a prefix holds: for each resolution, the number of complete quality layers. |
| **Component** | One channel of the image as coded, such as red or alpha. Components can differ in size and in bit depth. |
| **Subsampled** | Stored at a lower resolution than the image, as the colour channels of a 4:2:0 photograph are. |
| **Tile** | A rectangle of the image that is coded independently, so that it can be decoded without the rest. Many images are a single tile. |
| **Lenient, strict** | pnj2k's two modes. Lenient works around damage and tells you what it did. Strict refuses anything that departs from the standard. |
| **Transcode** | To rewrite a Part 1 codestream as HTJ2K without decoding it to pixels. |

## Inside a codestream

| Term | What it means |
|---|---|
| **Marker segment** | One field of a header, named by a two-byte marker such as SIZ or COD ([the list](#markers)). |
| **Main header** | The marker segments at the start of a codestream. They describe the whole image. |
| **Tile-part** | A tile's data can be split into several parts, each with a header of its own. |
| **Code-block** | The wavelet's output is cut into small rectangles, 64 by 64 samples by default, and each is coded on its own. |
| **Coding pass** | A code-block is coded one bit-plane at a time, most significant first, in passes that each add detail. A quality layer holds some of each code-block's passes. |
| **Precinct** | A group of code-blocks: those of one area of one resolution of one component, in one tile. |
| **Packet** | One quality layer of one precinct. Packets are what a codestream's data is made of. |
| **Progression order** | The order of the packets in a tile: LRCP, RLCP, RPCL, PCRL or CPRL, where the letters stand for layer, resolution, component and position. The first letter changes slowest. |
| **Progression volume** | A range of layers, resolutions and components whose packets come next. A POC marker segment lists them to change the order partway through a tile. |
| **Region of interest (ROI)** | An area coded to arrive earlier, or at higher quality, than the rest. Part 1's method for it is called *maxshift*. |
| **Reference grid** | The coordinate system that the image, its tiles and its components are placed on. A subsampled component has a sample every few grid points. |
| **Quantisation** | Rounding the wavelet's output to coarser steps. It is where a lossy encode discards detail. |

## Inside the codec

These are for readers of [architecture.md](architecture.md) and
[behaviour.md](behaviour.md).

| Term | What it means |
|---|---|
| **Subband** | Each wavelet level splits an image into four subbands: a low-pass one, which the next level splits again, and three of detail. |
| **Synthesis, lifting** | *Synthesis* is the inverse wavelet. It rebuilds a resolution from the one below it and its three detail subbands. It runs as a few *lifting steps*, each updating every other sample from its neighbours: first along each line (horizontal), then down the columns (vertical). |
| **Tier-2** | The stage that reads packet headers, to learn which bytes belong to which code-block. |
| **Tier-1** | The block coder: it decodes a code-block's coding passes into wavelet coefficients. |
| **Tag tree** | The code that a packet header uses to say which code-blocks it includes, and how many zero bit-planes each has (T.800 B.10.2). |
| **MQ coder** | Part 1's arithmetic coder (T.800 Annex C). Each context holds a probability state, whose estimate is called Qe. |
| **Contribution** | What one packet gives one code-block: the coding passes, and their bytes, that one quality layer adds. |
| **Codeword** | The bytes of a run of a code-block's passes, coded as one unit. Unless every pass is terminated, one codeword spans several passes, and often several contributions. |
| **HT set** | An HTJ2K code-block's passes come in sets: a cleanup pass, then up to two refinement passes, significance propagation (SigProp) and magnitude refinement (MagRef). Each set codes the block over again. |
| **Mb** | The number of magnitude bit-planes in a subband's coefficients (T.800 E.1). |

## Markers

Markers and the fields of their segments go by the standard's names.

| Marker | What it is |
|---|---|
| SOC | The start of the codestream |
| SIZ | The image's size, tiles and components. Its field Rsiz gives the capabilities the codestream needs, Csiz the component count, and XRsiz and YRsiz each component's subsampling. |
| CAP, PRF, CPF | Capabilities (such as HTJ2K's), the profile, and the corresponding profile |
| COD, COC | Coding style, for every component or for one |
| QCD, QCC | Quantisation, for every component or for one |
| RGN | A region-of-interest shift, for one component |
| POC | Progression order changes |
| TLM, PLM, PLT | Lengths of tile-parts, and of packets |
| PPM, PPT | Packed packet headers, in the main header or in a tile-part header |
| CRG, COM | Component registration offsets, and comments |
| SOT | The start of a tile-part. Its fields are the tile-part's length (Psot), its index among its tile's tile-parts (TPsot), and the count of its tile's tile-parts (TNsot). |
| SOD | The start of a tile-part's packet data |
| SOP, EPH | The start of a packet, with its number (Nsop), and the end of a packet header. Both are optional. |
| EOC | The end of the codestream |

## The standards

The documents cite clauses of these standards. You do not need them to
use pnj2k.

| ITU-T | ISO/IEC | What it covers |
|---|---|---|
| [T.800](https://www.itu.int/rec/T-REC-T.800) | 15444-1 | Part 1: the JPEG 2000 codestream and the JP2 file format |
| T.801 | 15444-2 | Part 2: extensions, which pnj2k does not support |
| T.803 | 15444-4 | Part 4: conformance testing |
| T.804 | 15444-5 | Part 5: reference software |
| [T.814](https://www.itu.int/rec/T-REC-T.814) | 15444-15 | Part 15: HTJ2K and the JPH file format |
