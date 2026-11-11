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
kernel runs at that level. Tier-1, scalar code, runs at the same level
too, for the bit instructions that come with AVX2 (`lzcnt`, BMI2's
shifts). Every kernel gives exactly what its scalar form gives, so a
decode or an encode is the same on every machine.

The irreversible (9/7) wavelet runs in 16-bit fixed point by default for
components of up to 8 bits, the faster of its two forms, and in 32-bit
floating point for deeper ones. `DecodeRequest::fixed_point(false)` runs
it in floating point for every component. Fixed point lies within about a
code value of the floating point (about 0.12 code values RMS), which is
outside the tightest limits of ITU-T T.803's conformance tests
([compliance.md](compliance.md)). In the harness, `pnj2k` is the decoder
with its defaults and `pnj2k-float` the decoder asked for floating point.
The numbers below were taken when floating point was the default and the
harness named fixed point `pnj2k-16`: where one of them says pnj2k
without saying which, it is floating point.

## The sample

The numbers below come from a sample of 526 Second Life textures:
single-tile, 8-bit, 3 to 5 components, mostly irreversible. The encoder's
numbers use every fifth texture of it (`--every 5`): 106 textures, 37.8
megapixels. The sample is not in the repository; CONTRIBUTING.md
describes its form.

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
- how far each decode lies from the resilience reference's (see
  [CONTRIBUTING.md](../CONTRIBUTING.md)), or from OpenJPEG's where none is
  named.

pnj2k is timed as an application decoding texture after texture uses it:
one `Decoder` and one output buffer kept between decodes, each decode
parsing the codestream afresh and writing interleaved 8-bit pixels into
the buffer with `decode_into`.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline target/test-data/corpus --pin 4 --only OpenJPEG,pnj2k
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
compared with the first decode of the resilience reference or of
OpenJPEG. `--pin` then takes a list of cores, one for each thread at
least: on a CPU with two hardware threads to a core, one of each core's.

### Measured

Measured at commit 29ed3c5 on 2026-10-31, **before the 0.1.0 review
fixes**, and not timed again since; the rustc version was not recorded.
AMD Zen 5 (family 26, model 68) under Windows 11, the process pinned to
one core; release build, default target (x86-64, kernels at AVX-512 by
run-time dispatch). OpenJPEG 2.5.4, statically linked with AVX2.

Megapixels per second, by discard level:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 46 | 18.1 | 26.4 | 11.1 | 15.8 | 7.2 | 10.6 |
| 512 | 4 | 35 | 21.9 | 31.9 | 12.7 | 17.4 | 8.0 | 11.4 |
| 1024 | 3 | 37 | 13.4 | 20.6 | 11.1 | 16.3 | 9.0 | 13.4 |
| 1024 | 4 | 31 | 21.9 | 34.6 | 14.2 | 19.1 | 9.7 | 12.8 |
| 2048 | 3 | 37 | 10.9 | 17.6 | 9.4 | 14.3 | 8.1 | 11.9 |
| 2048 | 4 | 21 | 24.6 | 43.7 | 15.3 | 24.1 | 10.5 | 15.8 |

p99 milliseconds per image, at discard 0:

| Size | Components | OpenJPEG | pnj2k |
|---|---|---|---|
| 512 | 3 | 44.3 | 29.3 |
| 512 | 4 | 18.2 | 12.2 |
| 1024 | 3 | 261 | 169 |
| 1024 | 4 | 72.9 | 45.5 |
| 2048 | 3 | 956 | 687 |
| 2048 | 4 | 286 | 174 |

At discard 0, pnj2k decoded 1.46 to 1.78 times OpenJPEG's megapixels per
second. OpenJPEG's p99 time was 1.39 to 1.65 times pnj2k's.
At discard 1, throughput was 1.35 to 1.58 times OpenJPEG's, and at discard
2 it was 1.32 to 1.50 times. OpenJPEG's p99 time was respectively 1.44 to
1.63 and 1.45 to 1.57 times pnj2k's. Those millisecond measurements are
not reproduced here.

The sample had four five-component textures at each size. Decoding them
as RGBA plus a fifth channel ran at 1.71 to 2.14 times OpenJPEG's speed
at discard 0. pnj2k and OpenJPEG both stayed within two code values of the
resilience reference at every discard. Reversible decodes matched
OpenJPEG bit for bit. pnj2k also decoded the 13 textures whose tile-part
lengths exceed their data, which OpenJPEG refuses.

In the same run, Tier-1 took most of the decoding time:
90 to 98% of a decode at discard 0, and about 70% at discard 2, where
Tier-2's packet headers and the transform took most of the rest. On
high-rate textures a code-block's arithmetic decoder makes 8 to 11
decisions per byte, most of them renormalising, at about 36 cycles each on
average, so a decode ran at 13 to 18 megabytes of codestream per second.
Significance propagation took half of Tier-1's time: its outcomes are
close to a coin's toss, and the branches they decide mispredict, about
one decision in two.

A warm `Decoder` decodes the same codestream into a caller's
buffer again with no allocation where nothing is warned of
(`tests/allocations.rs` holds that). In the same run, each decode also
parsed its codestream, which took 14 or 15 allocations for its headers'
tables; OpenJPEG made 600 to 9,600 per decode and asked for 1 to 87 MB.

### Over threads

The textures of the sample are too small to show how a decode spreads
over many threads. These numbers come from three photographs, the
Windows 11 wallpapers `Wallpaper\Windows\img19.jpg` (3840 by 2400),
`Wallpaper\ThemeC\img29.jpg` (3840 by 2400) and `Screen\img102.jpg` (6400
by 4000) under `C:\Windows\Web`, each converted to PNG and encoded by
`pnj2k encode` with its defaults: one tile, the 9/7 wavelet and the
colour transform, at 0.81, 3.44 and 1.03 bits per pixel.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline <the three codestreams' directory> --discards 0 \
  --threads 1,2,4,6,8,12,16 --runs 15 --only OpenJPEG,pnj2k,pnj2k-16 \
  --pin 0,2,4,6,8,10,12,14,16,18,20,22,24,26,28,30
```

Measured on 2026-11-11 with rustc 1.99.1, the library as of commit
17dae20, on an AMD Ryzen 9 9950X3D (16 cores) under Windows 11, the
process held to one hardware thread of each core, with other work
running on the machine. OpenJPEG 2.5.4, statically linked with AVX2.
Megapixels per second at discard 0, in two runs; the two 9.2-megapixel
images are timed together, and fixed point is pnj2k's 9/7 transform in
16-bit fixed point (`pnj2k-16` in the harness):

| Threads | 9.2 MP OpenJPEG | 9.2 MP pnj2k | 9.2 MP pnj2k, fixed point | 25.6 MP OpenJPEG | 25.6 MP pnj2k | 25.6 MP pnj2k, fixed point |
|---|---|---|---|---|---|---|
| 1 | 25 | 42 to 43 | 42 to 43 | 39 to 40 | 77 to 80 | 83 |
| 2 | 40 to 41 | 79 to 81 | 81 to 82 | 60 to 61 | 150 to 156 | 159 to 165 |
| 4 | 59 to 60 | 146 to 151 | 152 to 156 | 80 to 84 | 284 to 290 | 285 to 302 |
| 6 | 73 to 75 | 223 to 227 | 220 to 227 | 95 | 359 to 376 | 421 to 427 |
| 8 | 83 to 86 | 266 to 275 | 286 to 288 | 97 to 105 | 432 to 441 | 496 to 525 |
| 12 | 96 to 98 | 331 to 345 | 365 to 371 | 116 to 117 | 431 to 451 | 555 to 571 |
| 16 | 100 to 105 | 379 to 381 | 416 to 419 | 120 | 423 to 428 | 548 to 561 |

pnj2k decoded 1.7 to 2.0 times OpenJPEG's megapixels per second on one
thread, 3.2 to 4.6 times on 8 and 3.5 to 3.8 times on 16. Its own
throughput on 8 threads was 6.2 to 6.6 times one thread's on the
9.2-megapixel images and 5.5 to 5.6 times on the larger. From 8 threads
to 16 it rose by 38 to 43% on the 9.2-megapixel images and fell by 1 to
4% on the larger: one thread runs the whole of a tile's inverse
transform, colour transform and output (see
[architecture.md](architecture.md)), and on the larger image the
code-block decoders keep ahead of it from 8 threads. In fixed point,
whose transform and output take that thread less time, pnj2k ran within
7% of these numbers up to 4 threads; from 8 it ran 4 to 12% over them on
the 9.2-megapixel images, and from 6, 13 to 31% over them on the larger.

OpenJPEG's decodes over threads gave the samples of its decode on one.
pnj2k's lay within one code value of them over every number of threads,
as on one, and within two in fixed point. On the kept pool, a pnj2k
decode over any number of threads made the 13 allocations of its
codestream's parse and no other. OpenJPEG made 21,000 to 103,000 for
each decode, about twice as many over threads as on one, and asked for
148 to 476 MB.

## Build settings and the allocator

The workspace's release profile, which the command-line tool, the C
library and the measuring tools are built with, sets one codegen unit and
thin LTO. A program that depends on the crates is built with its own
profile.

Measured on 2026-11-11 at commit 401dc59 with rustc 1.99.1, on the
machine of the numbers above, one thread pinned to a core, best of three
to five runs: a program of its own linking `pnj2k`, built each way, on
the two 3840 by 2400 photographs of [Over threads](#over-threads). It
decoded them encoded at 0.81 and 2 bits per pixel and losslessly, and
encoded their decodes again with the Second Life preset. Megapixels per
second against a release build with cargo's defaults (sixteen codegen
units, no LTO across crates, the baseline x86-64 target):

| Build | Decode | Encode |
|---|---|---|
| `codegen-units = 1` | within 1% | 1.04 to 1.05 times |
| `lto = "thin"` | within 2% | within 1% |
| `codegen-units = 1` and `lto = "thin"` | within 2% | 1.01 to 1.04 times |
| `codegen-units = 1` and `lto = "fat"` | within 1% | 1.04 times |
| `-C target-cpu=x86-64-v3` | 0.92 to 0.94 times | 1.01 to 1.06 times |
| `-C target-cpu=x86-64-v4` | 0.96 to 1.01 times | 1.03 to 1.05 times |
| `-C target-cpu=native`, a Zen 5 | 1.08 to 1.20 times | 1.08 to 1.11 times |

Every build decoded to the same samples. No setting of the profile changes
the decoder's speed: its hot code lies within one crate, and its kernels
and Tier-1 are compiled for each instruction set whatever the build's
target. One codegen unit is worth 4% to the encoder. Thin LTO is worth
nothing to either; it makes the C library smaller where that is built
alone (see [c-api.md](c-api.md)). Naming the machine's own CPU is worth 8
to 20%, and naming x86-64-v3 or x86-64-v4, which add instruction sets and
no CPU, is not: the gain is in how the compiler tunes the code for that
CPU, not in any instruction it may then use. What of it a portable build
could have has not been looked into.

With mimalloc as Rust's allocator (`cargo xtask baseline --mimalloc`; the
`mimalloc` feature of `pnj2k-capi`), a decode by a decoder kept between
decodes ran as before, since it allocates nothing but the tables of its
parse. A decode that makes its decoder and its buffers anew (`pnj2k-fresh`
in the harness) took 3 to 5% longer than the kept decoder's on images of a
megapixel and more with the system's allocator, and under 1% longer with
mimalloc; on smaller images, under 1% with either. With 8 and with 16 such
decodes at once, each on a thread of its own, mimalloc decoded 1.02 to
1.10 and 1.01 to 1.17 times the megapixels per second, the most on the
largest image.

## Encoding speed

`pnj2k-oracle`'s `encode_quality --time` times encoders on one thread
over a sample, the time of each encode alone. It does not pin itself:
set the process's affinity to one core (Windows) or run it under
`taskset`.

```
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo run -p pnj2k-oracle --features openjpeg,quality --release --bin encode_quality -- \
  target/test-data/corpus --encoders pnj2k,pnj2k-nocap,pnj2k+noskip,openjpeg-w \
  --every 5 --time --discards 0 --no-ssimulacra2
```

Measured at commit f809ad8 on 2026-11-02 with rustc 1.99.1, on the
machine and core of the decoding numbers, with other work running on its
other cores; over every fifth texture of the sample, in two runs:

| Encoder | MP/s |
|---|---|
| pnj2k, Second Life preset | 16.2 |
| pnj2k, no quality cap | 16.0 to 16.3 |
| pnj2k, every pass coded | 12.4 to 13.0 |
| OpenJPEG 2.5.4 as a Second Life viewer uploads | 10.6 to 11.0 |

Tier-1 coding is about nine tenths of an encode; the passes no layer can
take, about three fifths of what coding every pass would write, are not
coded. Only the last layer's budget, from 64 KB up, rules passes out; the
quality cap ends what layers take but skips nothing.

## Encoded quality

### Method

`encode_quality` decodes each source texture at full quality, then encodes
it using pnj2k's Second Life preset (`pnj2k`) and the settings of an
OpenJPEG-based Second Life viewer, including its component weights
(`openjpeg-w`).

The tool cuts each codestream at the quality-layer byte targets: 600,
2000, then four times larger up to an eighth of the raw image, including
that eighth. A shorter codestream is kept whole. Each prefix is decoded
with pnj2k at full size and with resolution levels discarded. The decoded
image is compared with the source, reduced exactly when levels are
discarded. PSNR covers every channel. SSIMULACRA 2 covers colour channels.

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
targets its layers came out 3 to 5% smaller, since the quality cap stops
adding passes before the target, and at full size they scored 0.2 to 1.6
dB lower PSNR, with SSIMULACRA 2 as high or higher; with two levels
discarded they scored higher at every target. One texture reaches a
2,048,000-byte layer; it is left out of the tables.

[fearless_simd]: https://crates.io/crates/fearless_simd
