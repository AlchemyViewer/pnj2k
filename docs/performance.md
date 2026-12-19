# Performance

This document records decoding speed, encoding speed and encoded image
quality, with the method, machine, commit and date for each measurement.
Historical results are identified where they predate the current code.
See [architecture.md](architecture.md) for the codec pipeline.

## Instruction sets

The transform's and the output's kernels are written once over
[fearless_simd]'s vectors and compiled for each instruction set level it
has: SSE2, SSE4.2, AVX2 and AVX-512 on x86-64, NEON on AArch64 and simd128
on WebAssembly, with its scalar fallback elsewhere. A `Decoder` or an
`Encoder` finds the best level the CPU has when it is made, and every
kernel runs at that level. Tier-1, scalar code for the most part, is
compiled for each level too, for the bit instructions that come with AVX2
(`lzcnt`, BMI2's shifts) and for the vectors the decoder lists a
refinement pass's samples with. The decoder's passes run at AVX2 where
the CPU has AVX-512, of which they use nothing but wider vectors; that
list alone is made at AVX-512, by its compress. Every kernel gives
exactly what its scalar form gives, so a decode or an encode is the same
on every machine. One operation is an instruction set's own where it has
one: the 16-bit fixed point's rounding multiply is x86's `pmulhrsw` from
SSSE3 on and AArch64's `sqrdmulh`
([architecture.md](architecture.md#kernels-and-instruction-sets)).

The irreversible (9/7) wavelet runs in 16-bit fixed point by default for
components of up to 8 bits, the faster of its two forms, and in 32-bit
floating point for deeper ones and for an image's alpha, the second
component of two or the fourth of four, whose 0 and 255 fixed point does
not keep, and for a component whose decode synthesises no level, its
lowest resolution alone, and a decode to an image of 32 by 32 pixels or
fewer, which floating point decodes no slower and rounds as it should.
A component whose packets, once read, hold data fine enough for fixed
point's own rounding to count, an estimated quantisation error under
about two code values RMS, runs in floating point too: that sends nearly
every whole decode of a texture, and of its reduced resolutions, to
floating point, as it does a texture's later prefixes, and leaves fixed
point to coarse data, a texture's first bytes among it
([architecture.md](architecture.md)). `DecodeRequest::fixed_point(false)`
runs the wavelet in floating point for every component. For an image
that decodes within its components' range, fixed point lies within
about a code value of floating point (about 0.1 code values RMS), and
the default meets the limits of ITU-T T.803's class 1 conformance tests
as floating point does ([compliance.md](compliance.md)). In the harness,
`pnj2k` is the decoder with its defaults and `pnj2k-float` the decoder
asked for floating point; below, pnj2k with nothing more said is the
decoder with its defaults.

The fine-data rule (commits ca91053 and bb2e977, 2026-12-03) came after
every decode table below was measured. Their `pnj2k` columns are
fixed-point decodes of whole files that today's default decodes, nearly
all of them, in floating point, so for whole files today's default is
nearer their `pnj2k-float` columns.

## The samples

The decoding numbers below come from a sample of 508 Second Life textures
taken from a viewer's texture cache on 2026-11-11: of the textures the
cache held whole, up to 40 of each size class and component count, spread
evenly over the cache's order. They are single-tile and 8-bit, with 1, 3,
4 or 5 components, 462.6 megapixels in all, and 148 of them are
reversible. The tables of reversible textures add 69 more from the same
cache, enough to make 24 of each size class and component count where the
cache has as many.

The encoder's speed comes from every fifth texture of the same sample
(`--every 5`): 102 textures, 95.2 megapixels. The scores of what it
encodes come from an earlier sample of 526 such textures, every fifth of
it: 106 textures, 37.8 megapixels. Neither sample is in the repository;
CONTRIBUTING.md describes their form.

## Decoding speed

### Method

`pnj2k-oracle`'s `baseline` harness times decoders on a sample, one
decode at a time on one thread, and reports for each size class (the
longest side rounded up to a power of two), component count and discard
level:

- megapixels decoded per second (output pixels over total time);
- the median (p50) and 99th-percentile (p99) time per image, each image's
  time being the median of at least three decodes and 30 ms of them;
- heap use per decode, counted from the second decode of each file: Rust
  allocations through a counting global allocator, and OpenJPEG's C heap
  calls where the oracle can count them;
- how far each decode lies from that of the decoder in
  `PNJ2K_REF_DECODE` (see
  [CONTRIBUTING.md](../CONTRIBUTING.md)), or from OpenJPEG's where none is
  named.

pnj2k is timed as an application decoding texture after texture uses it:
one `Decoder`, one `Codestream` and one output buffer kept between
decodes, each file parsed with `Codestream::parse_again` in place of the
last, which reuses the tile storage and, where the main header is the
same, the header, and each decode writing interleaved 8-bit pixels into
the buffer with `decode_into`. `pnj2k-fresh` parses each file afresh
instead. The tables below, all measured before commit 8bee487
(2026-12-02), parsed afresh in `pnj2k` too.

OpenJPEG's figures below include the harness's own conversion of its
decoded planes to interleaved 8-bit pixels, into a new buffer and on one
thread whatever `--threads` says, which takes a larger share of the time
the more threads decode; they are to be timed again without it.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline target/test-data/corpus --pin 4 \
  --only OpenJPEG,pnj2k,pnj2k-float
```

`--pin` holds the process to one core (Windows; use `taskset` elsewhere).
Timings need a quiet machine: nothing else running, the same core every
run, and a change believed only when repeated runs agree.

`--threads 1,2,4,8` times each decode over each number of threads named,
and every table gains a Threads column. pnj2k runs on a rayon pool the
harness keeps between decodes, as it keeps the `Decoder`. OpenJPEG makes
a pool of that many threads for each decode, as `opj_decompress -threads`
does, and its calling thread waits for them. hayro-jpeg2000 and j2k are
timed on one thread alone. Each decode, over however many threads, is
compared with the first decode of the decoder in `PNJ2K_REF_DECODE`,
or of OpenJPEG. `--pin` then takes a list of cores, one for each thread at
least: on a CPU with two hardware threads to a core, one of each core's.

### Measured

Measured on 2026-11-12 with rustc 1.99.1, the library as of commit
26743ae, on an AMD Ryzen 9 9950X3D (Zen 5, 16 cores) under Windows 11, the
process pinned to one core, with other work running on the machine;
release build, default target (x86-64, kernels at AVX-512 by run-time
dispatch). OpenJPEG 2.5.4, statically linked with AVX2. Every figure is of
each decode's least time in three runs. The other work slowed whatever
was being timed by about a fifth, for minutes at a time and every decoder
alike: a run that fell within such a stretch came out 20 to 25% below
one that did not. The least of a decode's times is its time when the core
was its own, and OpenJPEG's figures, of the same OpenJPEG, are within 3%
of those taken at commit 5e62678.

The sample as drawn, megapixels per second by discard level:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 40 | 20.5 | 45.4 | 10.9 | 22.6 | 6.7 | 14.3 |
| 512 | 4 | 40 | 17.9 | 40.5 | 10.5 | 22.3 | 6.6 | 14.1 |
| 1024 | 3 | 40 | 19.5 | 43.7 | 11.6 | 24.4 | 8.0 | 16.7 |
| 1024 | 4 | 40 | 16.9 | 41.8 | 10.5 | 23.3 | 7.2 | 15.5 |
| 2048 | 3 | 40 | 13.5 | 30.5 | 9.8 | 21.3 | 7.7 | 16.3 |
| 2048 | 4 | 40 | 17.9 | 46.4 | 11.1 | 25.8 | 7.4 | 16.2 |

p99 milliseconds per image, at discard 0:

| Size | Components | OpenJPEG | pnj2k |
|---|---|---|---|
| 512 | 3 | 32.0 | 16.1 |
| 512 | 4 | 19.3 | 9.24 |
| 1024 | 3 | 174 | 80.4 |
| 1024 | 4 | 88.7 | 39.6 |
| 2048 | 3 | 1,120 | 485 |
| 2048 | 4 | 344 | 151 |

At discard 0, pnj2k decoded 2.21 to 2.59 times OpenJPEG's megapixels per
second, and OpenJPEG's p99 time was 1.98 to 2.30 times pnj2k's. At
discard 1, throughput was 2.06 to 2.32 times OpenJPEG's, and at discard 2
it was 2.09 to 2.18 times. In floating point (`pnj2k-float`) pnj2k ran
within 1% of these numbers: on one thread Tier-1 takes most of a decode in
either.

Most of the sample is irreversible, and a reversible texture is far
longer for its size: of the textures of 512 and up with 3 or 4
components, the irreversible ones have 2.5 bits per pixel between them
and the reversible ones 11.2. The two kinds are timed apart below. The
sample's irreversible textures (the 9/7 wavelet), megapixels per second:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 36 | 21.5 | 48.3 | 10.9 | 22.6 | 6.6 | 14.1 |
| 512 | 4 | 27 | 18.0 | 40.8 | 10.5 | 22.4 | 6.6 | 14.2 |
| 1024 | 3 | 36 | 21.9 | 51.4 | 12.0 | 25.4 | 8.0 | 16.8 |
| 1024 | 4 | 40 | 16.9 | 41.8 | 10.5 | 23.3 | 7.2 | 15.5 |
| 2048 | 3 | 29 | 22.5 | 55.9 | 12.7 | 28.2 | 8.7 | 18.5 |
| 2048 | 4 | 39 | 17.9 | 46.4 | 11.1 | 25.8 | 7.4 | 16.2 |

Reversible textures (the 5/3 wavelet, lossless), the sample's and the 69
added to them, megapixels per second:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 24 | 9.0 | 18.3 | 8.4 | 17.0 | 7.7 | 16.1 |
| 512 | 4 | 24 | 11.9 | 22.6 | 7.5 | 13.4 | 3.9 | 7.5 |
| 1024 | 3 | 24 | 6.3 | 13.4 | 5.9 | 12.6 | 5.6 | 11.9 |
| 2048 | 3 | 24 | 6.1 | 13.1 | 5.7 | 12.2 | 5.4 | 11.7 |
| 2048 | 4 | 5 | 16.8 | 36.8 | 14.0 | 30.1 | 11.6 | 24.5 |

On irreversible textures pnj2k decoded 2.24 to 2.59 times OpenJPEG's
megapixels per second at discard 0, 2.08 to 2.32 times at discard 1 and
2.11 to 2.18 times at discard 2. On reversible ones it decoded 1.90 to
2.19 times at discard 0, 1.79 to 2.14 times at discard 1 and 1.95 to 2.14
times at discard 2. Reversible textures of four components are few at
the larger sizes: the cache held five of them whole at 2048, and one at
1024, which the table leaves out.

The sample has 13, 12 and 3 five-component textures at the three sizes.
Decoding them as RGBA plus a fifth channel ran at 2.76 to 2.86 times
OpenJPEG's speed at discard 0.

pnj2k, in fixed point and in floating point, and OpenJPEG all stayed
within two code values of the decoder in `PNJ2K_REF_DECODE` on the
irreversible
textures at every discard, and matched it bit for bit on the reversible
ones, the 69 added among them. Against OpenJPEG, pnj2k lay within two
code values in fixed point and within one in floating point. pnj2k also
decoded the one texture whose tile-part length exceeds its data, which
OpenJPEG refuses.

Where the time goes was measured apart, with timers around Tier-1 and
each kind of its passes in a copy of the library made for it, on the
sample's textures of 512 and up with 3 or 4 components. Tier-1 took 90%
of the decoding time at discard 0, 87% on irreversible textures and 97%
on reversible ones, and between 69% and 97% of it on four textures in
five; at discard 2 it took 92%. Of its passes' time, significance
propagation took 51%, cleanup 34% and refinement 15%. On textures coded
at a bit per pixel or more, the arithmetic decoder made 9 to 12 decisions
one at a time for each byte of codestream, at 5 to 6 ns each with all of
Tier-1's time counted, and on irreversible textures took a third as many
again together, in the runs of a cleanup pass. Four decodes in five ran
at 8 to 18 megabytes of codestream per second on irreversible textures
and at 13 to 20 on reversible ones.

A warm `Decoder` decodes the same codestream into a caller's
buffer again with no allocation where nothing is warned of
(`tests/allocations.rs` holds that). In these runs each decode also
parsed its codestream, which took 13 to 29 allocations for its headers'
tables, 15 for most textures, and 1 to 2 KB; OpenJPEG made 560 to 15,600
for each decode of a texture of 512 and up and asked for 1.3 to 110 MB.

### Over threads

The textures of the sample are too small to show how a decode spreads
over many threads. These numbers come from three photographs, the
Windows 11 wallpapers `Wallpaper\Windows\img19.jpg` (3840 by 2400),
`Wallpaper\ThemeC\img29.jpg` (3840 by 2400) and `Screen\img102.jpg` (6400
by 4000) of the Windows directory's `Web` folder, each converted to PNG
and encoded by `pnj2k encode` with its defaults: one tile, the 9/7
wavelet and the colour transform, at 0.81, 3.44 and 1.03 bits per pixel.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline <the three codestreams' directory> --discards 0 \
  --threads 1,2,4,6,8,12,16 --runs 15 --only OpenJPEG,pnj2k,pnj2k-float \
  --pin 0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30
```

Measured on 2026-11-30 with rustc 1.100.0, the library as of commit
79af434, on the machine of the numbers above, the process held to one
hardware thread of each core, with other work on the machine taking a
core or two. OpenJPEG 2.5.4, statically linked with AVX2. Megapixels
per second at discard 0, of each decode's least time in six runs; the
two 9.2-megapixel images are timed together, and floating point is pnj2k
asked for its 9/7 transform in floating point (`pnj2k-float` in the
harness). Against the figures taken the same way at commit d7b1dd7,
OpenJPEG's own came out 1 to 7% above, and pnj2k's from 3% under to 7%
over, 9% over in floating point: a decode on one pool is what it was
there, within what the machine's other work moves.

| Threads | 9.2 MP OpenJPEG | 9.2 MP pnj2k | 9.2 MP pnj2k, floating point | 25.6 MP OpenJPEG | 25.6 MP pnj2k | 25.6 MP pnj2k, floating point |
|---|---|---|---|---|---|---|
| 1 | 26 | 65 | 63 | 40 | 117 | 109 |
| 2 | 42 | 128 | 122 | 61 | 230 | 214 |
| 4 | 64 | 246 | 235 | 81 | 432 | 409 |
| 6 | 80 | 364 | 346 | 95 | 617 | 570 |
| 8 | 89 | 477 | 451 | 107 | 888 | 744 |
| 12 | 104 | 666 | 603 | 120 | 1138 | 918 |
| 16 | 110 | 805 | 731 | 121 | 1346 | 1161 |

pnj2k decoded 2.5 to 2.9 times OpenJPEG's megapixels per second on one
thread, 5.4 to 8.3 times on 8 and 7.3 to 11.1 times on 16. Its own
throughput on 8 threads was 7.4 to 7.6 times one thread's, and on 16
threads 11.5 to 12.4 times: from 8 threads to 16 it rose by 52 to 69%.
Every thread decodes code-blocks; each component's inverse transform
runs on a job of its own, and one thread writes the output (see
[architecture.md](architecture.md)). In floating point, whose transform
and output take longer and whose samples are twice the bytes, pnj2k ran
3 to 7% under these numbers on one thread, 4 to 8% under on 2 to 6, 5 to
16% on 8, 9 to 19% on 12 and 9 to 14% on 16.

The CPU's sixteen cores are two groups of eight, each group with a
third-level cache of its own, and eight threads that may run on any of
the sixteen are spread over both, differently from run to run: five of
the six runs gave the 25.6-megapixel image 750 to 815 megapixels per
second on 8 threads, and one the table's 888. Held to the eight cores
of one group (`--pin 0,2,4,6,8,10,12,14`, or
`--pin 16,18,20,22,24,26,28,30` for the other; each decode's least time
in three runs), 8 threads decoded 473 and 868 megapixels per second on
the first and 486 and 861 on the second, within 3% of the table's 477
and 888, and every run gave the larger image 849 to 868. In floating
point they decoded 463 and 796 on the first and 460 and 754 on the
second, 1 to 7% over the table's 451 and 744. On the 25.6-megapixel
image floating point was 8% under fixed point on the first group and
12% under on the second, against 6 and 7% on one thread; on the two
smaller, 2% under on the first and 5% on the second, against 3 and 4%
on one thread.

An executor says which of its threads share a cache
(`Executor::groups`), and a decode on one of two groups keeps each half
of a tile's rows, with the jobs that transform and write them, in one
group (see [architecture.md](architecture.md)). The harness's pool is
one group. An executor of two was timed apart at the same commit, by a
program of its own linking `pnj2k` with its `parallel` feature: two
rayon pools, each pool's threads held to the cores of one group as they
start, against one pool held to the cores of both; on 16 threads, one
to a core, and on 32, two to a core. Each of eight rounds timed every
way in turn, by the median of 20 decodes of an image, and a figure is
the median over the rounds of the megapixels per second on two pools
over those on one. The last image is the 25.6-megapixel photograph
encoded again with HT code-blocks (`pnj2k encode` to a `.jhc` file), at
1.16 bits per pixel:

| Image | 16 threads | 32 threads | 16, floating point | 32, floating point |
|---|---|---|---|---|
| 9.2 MP at 0.81 bits per pixel | 1.10 | 1.33 | 1.37 | 1.73 |
| 9.2 MP at 3.44 bits per pixel | 1.03 | 1.05 | 1.03 | 1.18 |
| 25.6 MP at 1.03 bits per pixel | 1.08 | 1.33 | 1.38 | 1.67 |
| 25.6 MP, HT code-blocks | 1.36 | 1.63 | | |

Two pools gain least where Tier-1 sets a decode's pace, as on the image
of 3.44 bits per pixel, and most where the transforms and the output
do; more in floating point, whose samples are twice the bytes to pass
from one cache to the other. In fixed point on one pool, 32 threads
decoded 0.80 to 0.96 times what 16 did on every image but that one,
which they decoded 1.23 times as fast; on two pools, 0.94 times on the
HT image and 1.13 to 1.23 times on the others. A round's ratio lay from
0.79 to 1.29 times the median of its eight. Every way's pixels were
those of a decode on one thread.

OpenJPEG's decodes over threads gave the samples of its decode on one.
pnj2k's lay within two code values of them over every number of threads,
as on one, and within one in floating point. On the kept pool, a pnj2k
decode over any number of threads made the 13 allocations of its
codestream's parse and no other. OpenJPEG made 20,000 to 106,000 for
each decode, about twice as many over threads as on one, and asked for
144 to 476 MB.

### Partial streams

A viewer holds most textures while they are still arriving. Of the
18,701 codestreams in one viewer's cache on 2026-12-12, read from their
main headers and the length of their one tile-part, 25.6% were whole;
26% held only the first fetch of about 600 bytes, and the rest from 1 to
99% of theirs, most often 5 to 20% or 30 to 75%. A smaller cache had
half of its 5,756 whole.

These figures come from `pnj2k bench`, at commit bd36b1b7 with rustc
1.100.0, on one core of the same AMD Ryzen 9 9950X3D at AVX-512 under
Windows 11's balanced power plan, the process pinned to logical CPU 12
with its sibling idle, over the generated corpus (`cargo xtask corpus`):
160 textures of 32 to 2048 px in that cache's mix of sizes, channel
counts and wavelets, encoded with the Second Life preset. A decode is
`Codestream::parse` and `decode_into` into a buffer kept from decode to
decode, at full size, each file's least time of five after one; two
passes of every measurement agreed within 0.5% at the median.

```
pnj2k bench <corpus> --decode --cpu 12 --runs 5 \
  --prefixes 600,2000,5%,10%,20%,30%,50%,75%,layers --json
```

The time of a prefix's decode as a share of the whole file's, over the
textures of each size class (summed), and the whole file's mean time:

| Largest side | 600 B | 2,000 B | 5% | 10% | 20% | 30% | 50% | 75% | Whole |
|---|---|---|---|---|---|---|---|---|---|
| 32 | 0.25 | 0.62 | 0.06 | 0.12 | 0.24 | 0.33 | 0.49 | 0.71 | 0.05 ms |
| 64 | 0.09 | 0.22 | 0.04 | 0.09 | 0.16 | 0.23 | 0.34 | 0.55 | 0.28 ms |
| 128 | 0.04 | 0.09 | 0.05 | 0.08 | 0.17 | 0.28 | 0.42 | 0.65 | 0.78 ms |
| 256 | 0.05 | 0.08 | 0.06 | 0.10 | 0.20 | 0.30 | 0.47 | 0.70 | 1.64 ms |
| 512 | 0.09 | 0.10 | 0.11 | 0.17 | 0.26 | 0.34 | 0.52 | 0.74 | 3.87 ms |
| 1024 | 0.09 | 0.11 | 0.14 | 0.19 | 0.29 | 0.37 | 0.53 | 0.75 | 9.14 ms |
| 2048 | 0.10 | 0.08 | 0.14 | 0.19 | 0.29 | 0.38 | 0.55 | 0.76 | 32.11 ms |

A prefix's decode costs roughly its share of the bytes, above a floor: a
decode at full size synthesises and packs the whole image however little
of it has arrived, about a tenth of a whole decode at 512 px and up (0.8
ms at 1024 px, 3.2 ms at 2048). A decode that discards the levels the
prefix holds nothing of costs less. Weighted by how much each texture
of the cache held, at the shares of the 1024 px textures, decoding every
texture of the cache at full size as it stood would take about 45% of
the time of decoding them whole.

Decoding RGB textures into RGBA8 pixels, widened as the decode packs
them, against RGB8, over the corpus's 112 RGB textures, paired over five
rounds on the same core at commit 4cd8ac59: 0.999 in all; 1.005 to 1.014
of the RGB8 decode's time at 32 to 256 px, and none at 512 px and up.
The `timing` feature costs every decode 0.9% in all at commit 039bcd5c:
about 1% at 1024 and 2048 px, 0.3 to 0.6% at 128 to 512 px, and 6% at
32 px.

## Build settings and the allocator

The workspace's release profile, which the command-line tool, the C
library and the measuring tools are built with, sets one codegen unit and
thin LTO. A program that depends on the crates is built with its own
profile.

Measured on 2026-11-12 at commit 26743ae with rustc 1.99.1, on the
machine of the numbers above, one thread pinned to a core: a program of
its own linking `pnj2k`, built each way, on the two 3840 by 2400
photographs of [Over threads](#over-threads). It decoded them encoded at
0.81 and 2 bits per pixel and losslessly, and encoded their decodes again
with the Second Life preset; each of nine rounds, eleven for the encodes,
timed every build in turn, and a build's figure is the median of its
ratios to the first in the same round. Megapixels per second against a
release build with cargo's defaults (sixteen codegen units, no LTO across
crates, the baseline x86-64 target):

| Build | Decode | Encode |
|---|---|---|
| `codegen-units = 1` | 1.00 to 1.02 times | 1.01 to 1.02 times |
| `lto = "thin"` | within 1% | within 1% |
| `codegen-units = 1` and `lto = "thin"` | within 1% | 1.02 to 1.03 times |
| `codegen-units = 1` and `lto = "fat"` | within 1% | 1.02 to 1.03 times |
| `-C target-cpu=x86-64-v3` | 1.01 times | 1.02 times |
| `-C target-cpu=x86-64-v4` | 1.01 to 1.02 times | 1.01 to 1.02 times |
| `-C target-cpu=native`, a Zen 5 | 1.03 to 1.04 times | 1.09 to 1.12 times |

Every build decoded to the same samples and encoded to codestreams of the
same length. The profile's settings are worth 1 to 2% to the decoder at
most: its hot code lies within one crate, and its kernels and Tier-1's
passes are compiled for each instruction set whatever the build's
target. One codegen unit is worth 1 to 2% to the encoder, and 2 to 3%
with thin LTO, which alone is worth nothing to either; it makes the C
library smaller where that is built alone (see [c-api.md](c-api.md)).
Naming the machine's own CPU is worth 3 to 4% to the decoder and 9 to
12% to the encoder, naming x86-64-v3 1% and 2%, and naming x86-64-v4 1 to
2% to each. At commit 5e62678 the machine's own CPU was worth 9 to 10% to
the decoder and x86-64-v3 5 to 7%, and one codegen unit 4 to 5% to the
encoder. At commit 401dc59, where a decode ran in floating point by
default and Tier-1 tested each row of a column, x86-64-v3 decoded 6 to 8%
slower than the baseline target and only the machine's own CPU gained.

At commit e14592d and before, part of what naming x86-64-v3 gained the
decoder was one instruction's. A pass found its next sample with `tzcnt`,
and on a Zen 5 `tzcnt` waits for whatever last wrote the register it
writes, as `bsf`, `bsr`, `blsr`, `blsi` and `blsmsk` do; `lzcnt`,
`popcnt`, `andn`, `bzhi` and BMI2's shifts do not. Timed alone, in a loop
that multiplies a register and then counts into it, `tzcnt` took the
multiply's three cycles and one more for each turn, and `lzcnt` one
cycle. Where the compiler gave that count a register the arithmetic
decoder's decision had just written, a sample's table lookups could not
start until the decision before it was made, and significance
propagation, the pass that takes most, ran 8 to 13% slower. Which
register it gave turned on the code around, not on anything the source
said: of nine variants of the passes built while this was looked into,
five had it the slow way, among them one that only passed by the stripes
with nothing to code and one that only inlined the refill. The first of
those, built so that the compiler clears the register, ran as the
unchanged passes did. At e14592d the passes compiled for AVX2 had the
register that does not wait and those compiled for AVX-512 the one that
does, which is the 3 to 5% that commit measured between the two: built
so that the compiler clears the register, the two ran within 2% of each
other. The compiler clears it, with an `xor` of the register ahead of
the count, where the target CPU is one it knows to need that, which
x86-64-v3 and a Zen 5 by its own name are and the baseline target is
not. With the passes as e14592d has them, on one thread: x86-64-v3 1.02
times a build for the baseline target, x86-64-v4 1.02 to 1.03 times and
the machine's own CPU 1.03 to 1.04 times.

The maps that say which samples a pass codes now hold them from the top
bit down, and a pass finds its next with `lzcnt`, whatever register the
compiler gives it. Built for the baseline target, the passes compiled
for AVX-512 take the time those compiled for AVX2 do, Tier-1 within 2%
either way on three of the encodings above, and a build for x86-64-v3
takes 1 to 2% less time in Tier-1 than one for the baseline target.
Against e14592d, where the register fell well, a decode on one thread
has 0.99 to 1.02 times the megapixels per second: refinement takes 8 to
13% less time, for the context it now hands on (see
[architecture.md](architecture.md)), and significance propagation about
2% more, where taking a sample out of its word is now a shift and a mask
and was one instruction.

With mimalloc as Rust's allocator (`cargo xtask baseline --mimalloc`; the
`mimalloc` feature of `pnj2k-capi`), a decode by a decoder kept between
decodes ran within 2% of what it does with the system's allocator, since
it allocates nothing but the tables of its parse. A decode that makes
its decoder and its buffers anew (`pnj2k-fresh` in the harness) took 2
to 4% longer than the kept decoder's on the sample's textures of 512 and
up with the system's allocator, and within 1% of it with mimalloc; on
smaller textures, up to 2% longer with either. With 8 and with 16 such
decodes at once, each on a thread of its own, mimalloc decoded 0.99 to
1.08 and 0.99 to 1.09 times the megapixels per second: the least on a
256 by 256 texture and the most on a 9.2-megapixel photograph.

## Encoding speed

`pnj2k-oracle`'s `encode_quality --time` times encoders on one thread
over a sample, the time of each encode alone. It does not pin itself:
set the process's affinity to one core (Windows) or run it under
`taskset`.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo run -p pnj2k-oracle --features openjpeg,quality --release --bin encode_quality -- \
  target/test-data/corpus --encoders pnj2k,pnj2k+noskip,openjpeg-w \
  --every 5 --time --discards 0 --no-ssimulacra2
```

Every encode figure below was measured before commit 3af681e
(2026-11-30), when the Second Life preset stopped adding passes at an
estimated quality (its quality cap). The preset has none now, so
`pnj2k-nocap`, the preset without the cap and a row of the first table
below, is the preset itself; and where the text explains a result by the
cap, it explains the preset of its commit.

Measured at commit 26743ae on 2026-11-12 with rustc 1.99.1, on the
machine and core of the decoding numbers, with other work running on its
other cores; over every fifth texture of the sample, in five runs:

| Encoder | MP/s |
|---|---|
| pnj2k, Second Life preset | 17.6 to 17.7 |
| pnj2k, no quality cap | 17.5 to 18.1 |
| pnj2k, every pass coded | 15.6 to 16.2 |
| OpenJPEG 2.5.4 as a Second Life viewer uploads | 9.4 to 9.6 |

pnj2k encoded 1.8 to 1.9 times OpenJPEG's megapixels per second. The
figures are not to be set beside those of commit f809ad8, 16.2 for the
preset and 10.6 to 11.0 for OpenJPEG, which were of the earlier sample,
whose textures are smaller. On three photographs of 9.2 and 25.6
megapixels and five textures of 512 to 2048 encoded with the preset, each
timed alone at this commit and at d7777a9, the last before the block
coder was changed, the encoder ran 1.26 to 1.52 times the megapixels per
second.

Tier-1 coding took 77 to 91% of an encode of those five textures, the
most of the smallest; the passes no layer can take, about three fifths of
what coding every pass would write, are not coded. Only the last layer's
budget, from 64 KB up, rules passes out; the quality cap the preset then
had ended what layers took but skipped nothing.

## Encoded quality

### Method

`encode_quality` decodes each source texture at full quality, then encodes
it using pnj2k's Second Life preset (`pnj2k`) and the settings of an
OpenJPEG-based Second Life viewer, including its component weights
(`openjpeg-w`).

The tool cuts each codestream at the quality-layer byte targets: 600,
2000, then four times larger up to an eighth of the raw image, including
that eighth. A shorter codestream is kept whole. A cut is what a fetch of
that many bytes gets: pnj2k ends each layer at or under its target, but
OpenJPEG's rate allocation lands either side of it, and where its layer
ends past the target the cut drops that layer's last packets. The tool
now also scores each codestream, in PSNR, to where its own layer ends
whole (`PSNRend`, `bytesend`, `dPSNRend`) and prints both readings; the
tables below, measured before it did, are of the cuts alone. Each prefix
is decoded with pnj2k at full size and with resolution levels discarded.
The decoded image is compared with the source, reduced exactly when
levels are discarded. PSNR covers every channel. SSIMULACRA 2 covers colour channels.

A texture counts toward a target only if its layers reach that target,
so fewer textures count toward larger targets. The last lossy layer is
each texture's largest.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo run -p pnj2k-oracle --features openjpeg,quality --release --bin encode_quality -- \
  target/test-data/corpus --encoders pnj2k,openjpeg-w --every 5
```

### Measured

Measured at commit f809ad8 on 2026-11-02 with rustc 1.99.1, on an AMD
Ryzen 9 9950X3D (Zen 5) under Windows 11, against OpenJPEG 2.5.4 from
vcpkg; every figure is the same as at commit ea3b43a on 2026-11-01.
Quality does not depend on timing, so the run used eight threads.
Bytes are the mean length of the prefix decoded; "pnj2k higher" is the
share of textures where pnj2k's PSNR was higher.

Decoded at full size:

| Layer target | Textures | Bytes pnj2k | Bytes OpenJPEG | PSNR pnj2k | PSNR OpenJPEG | pnj2k higher | SSIMULACRA 2 pnj2k | SSIMULACRA 2 OpenJPEG |
|---|---|---|---|---|---|---|---|---|
| 600 | 81 | 580 | 582 | 33.19 | 32.37 | 87% | 35.13 | 32.19 |
| 2,000 | 61 | 1,804 | 1,856 | 38.47 | 37.69 | 72% | 47.26 | 47.33 |
| 8,000 | 39 | 6,481 | 6,808 | 42.03 | 42.19 | 58% | 60.35 | 60.15 |
| 32,000 | 24 | 27,370 | 28,168 | 43.31 | 43.61 | 64% | 63.16 | 62.42 |
| 128,000 | 20 | 83,533 | 87,906 | 48.09 | 49.64 | 28% | 72.74 | 71.33 |
| 512,000 | 11 | 281,665 | 291,846 | 55.84 | 57.36 | 30% | 86.78 | 85.81 |
| Last lossy layer | 106 | 75,031 | 80,243 | 51.44 | 51.19 | 38% | 92.22 | 92.16 |

With two levels discarded (a quarter of each side):

| Layer target | PSNR pnj2k | PSNR OpenJPEG | SSIMULACRA 2 pnj2k | SSIMULACRA 2 OpenJPEG |
|---|---|---|---|---|
| 600 | 39.44 | 38.05 | 61.52 | 56.60 |
| 2,000 | 44.81 | 43.77 | 76.40 | 75.02 |
| 8,000 | 48.52 | 47.64 | 83.65 | 82.68 |
| 32,000 | 50.58 | 49.90 | 86.69 | 86.29 |
| 128,000 | 55.19 | 55.14 | 92.39 | 91.42 |
| 512,000 | 61.45 | 61.41 | 96.33 | 95.82 |
| Last lossy layer | 56.78 | 55.78 | 97.63 | 97.31 |

At 600 and 2000 bytes, the layers a viewer fetches first, pnj2k's
encodes scored 0.8 dB higher PSNR at full size on average. At larger
targets its layers came out 3 to 5% smaller, since the quality cap the
preset then had stopped adding passes before the target, and at full
size they scored 0.2 to 1.6 dB lower PSNR, with SSIMULACRA 2 as high or higher; with two levels
discarded they scored higher at every target. One texture reaches a
2,048,000-byte layer; it is left out of the tables.

## HT code-blocks

HTJ2K's block coder (ITU-T T.814) trades bytes for speed. Both of
pnj2k's HT coders have vector code for code-blocks of up to 64 samples a
side (`tier1/ht/fast.rs`, `encoder/ht/fast.rs`), which every code-block
of these figures is.

### Three textures, coded alone

Three of the sample's larger textures, the 3rd, 20th and 38th by file
size, two of 2048 by 2048 and
one of 1024 by 2048, 10.5 megapixels of RGB, each decoded and coded
again as Part 1's code-blocks
and as HT ones, lossless and in one layer of an eighth of the raw
image. The command-line tool was timed whole, reading and writing its
files, the best of five runs of each, unpinned, with a browser playing
on the machine. Measured at commit 75f8594 on 2026-11-15 with rustc
1.99.1, on the machine of the decoding numbers:

| Code-blocks | Encode, MP/s | Decode on one thread, MP/s | Decode on every thread, MP/s | Bytes |
|---|---|---|---|---|
| Part 1, lossless | 11.7 | 18.0 | 127 | 11,882,113 |
| HT, lossless | 67.6 | 108 | 164 | 12,841,087 |
| Part 1, an eighth | 16.2 | 41.3 | 158 | 3,932,137 |
| HT, an eighth | 48.6 | 92.0 | 169 | 3,932,152 |

Lossless, HT coded 5.8 times and decoded six times Part 1's megapixels
per second on one thread, in 8% more bytes. At an eighth of the raw
image it coded three times as many and decoded 2.2 times as many, though
an HT set codes its block over again: the encoder codes one set of a
block, the one its estimate of the block chooses, with its two
refinement passes where the next set is expected near, where Part 1's
coder stops at the pass the layer ends with. On every thread the decodes
come nearer one another, the wavelet and the files being most of the
time there.

Of one of the 2048 by 2048 textures coded at an eighth in 94 ms, the
colour transform and the wavelet are 22 ms, quantising the blocks 5 ms
twice, once to estimate them and once to code them, the estimate 10 ms,
the block coder 26 ms, and the allocation and the packets 8 ms; the rest
is the tool's, reading and writing its files. Of the block coder's time
the cleanup passes are 19 ms, 16 of it their coding, the significance
propagation passes 4 ms and the magnitude refinement passes 3 ms.

The quality at that size, as PSNR over the three channels, in one layer
and in three of a hundredth, a thirtieth and an eighth of the raw image,
at commit 00d115f:

| Code-blocks | 1/100 | 1/30 | 1/8 |
|---|---|---|---|
| Part 1, one layer each | 23.4, 40.3, 23.7 | 27.3, 44.5, 30.1 | 35.3, 56.6, 53.4 |
| HT, one layer each | 23.2, 39.9, 23.3 | 27.1, 44.2, 29.7 | 34.4, 54.3, 50.2 |
| Part 1, three layers | 23.4, 40.3, 23.7 | 27.3, 44.5, 30.1 | 35.3, 56.6, 53.4 |
| HT, three layers, one set to a block | 21.2, 37.4, 19.6 | 24.5, 41.5, 23.2 | 34.4, 54.3, 50.0 |
| HT, three layers, several sets | 23.2, 40.1, 23.4 | 26.6, 43.5, 28.7 | 32.1, 50.5, 45.3 |

In one layer HT was 0.2 to 0.4 dB below Part 1 at the smaller sizes and
0.9 to 3.2 dB below at an eighth, where a texture is near lossless and a
decibel is few bytes. Of that, coding a block as the one set its
estimate chooses is up to 0.2 dB at the smaller sizes and 0.1 to 0.4 dB
at an eighth: coding each set the estimate put near the last layer's
threshold, two or three to a block, gave 23.2, 40.1 and 23.4 at a
hundredth and 34.6, 54.7 and 50.3 at an eighth. Part 1's layers cost it
nothing. HT's cost it the first layers or the last: written with one set
to a block (`HtSets::Single`), the last layer is one layer's, and the
layers before it hold whole blocks or none, 2 to 7 dB below a layer of
their size; written with several (`HtSets::Multiple`), the first layer
is one layer's, and the last 2.3 to 5 dB below.

### The sample, with the preset

`encode_quality --time` over every fifth texture of the sample, as
[Encoding speed](#encoding-speed) has it, with `+ht` for HT code-blocks:
the Second Life preset's layers and the quality cap it then had,
unpinned, with a
browser playing on the machine, at commit 75f8594 on 2026-11-15.

| Encoder | MP/s |
|---|---|
| pnj2k, Second Life preset | 21.4 |
| the same, HT code-blocks | 44.4 |
| the same, HT code-blocks of several sets | 30.9 |
| pnj2k, the preset lossless | 13.9 |
| the same, HT code-blocks | 69.8 |

With HT code-blocks the preset codes 2.1 times Part 1's megapixels per
second, and lossless five times.

These textures were JPEG 2000 codestreams, and an eighth of the raw
image is near what most of them were. For 43 of the 77 the estimate says
the size takes every pass the quality cap left, and each block is
coded once, as the set the cap ended at; three of them are coded again,
the size not having taken them. Of the other 34, 21 are coded twice,
their estimates having put the threshold more than an octave below where
the allocation came to it. Against the sets near the threshold, as coded
before, the last layers came 0.6 dB nearer their textures in the mean:
the 21 coded twice 2.2 dB nearer, one of them 15; the 13 coded once on
trust 1.0 dB further, seven of them by 0.8 to 3.8 dB, each a texture
above 42 dB; and the 40 coded once as the set the cap ended at 0.3 dB
nearer, from 2.1 dB further to 6.0 nearer.

The preset's last lossy layer is an eighth of the raw image, and its
first layers are 600 and 2000 bytes, which a viewer fetches first: with
one set to a block those layers were 8.7 and 11.5 dB below Part 1's, and
with several 4.5 and 6.3 dB. HT code-blocks are for images decoded
whole.

[fearless_simd]: https://crates.io/crates/fearless_simd
