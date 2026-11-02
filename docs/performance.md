# Performance

How fast `pnj2k` decodes and encodes, how much image quality its encodes
give for their bytes, and how each was measured. Each set of numbers gives
the machine, the commit and the date it was measured at, and says where
it predates the code as it now is. For the pipeline behind the numbers,
see [architecture.md](architecture.md).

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

The irreversible (9/7) wavelet runs in 32-bit floating point by default.
`DecodeRequest::fixed_point` runs it in 16-bit fixed point for components
of up to 8 bits, within about a code value of the floating point (about
0.12 code values RMS), which is outside the tightest limits of ITU-T
T.803's conformance tests.

## The sample

The numbers below come from a sample of 526 Second Life textures that
`cargo xtask corpus` drew from one viewer's texture cache: single-tile,
8-bit, 3 to 5 components, mostly irreversible. The encoder's numbers use
every fifth texture of it (`--every 5`): 106 textures, 37.8 megapixels.
The sample is not in the repository; CONTRIBUTING.md says how to draw
one.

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
cargo xtask corpus --cache <a viewer's texture cache> --out target/test-data/corpus
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline target/test-data/corpus --pin 4 --only OpenJPEG,pnj2k
```

`--pin` holds the process to one core (Windows; use `taskset` elsewhere).
Timings need a quiet machine: nothing else running, the same core every
run, and a change believed only when repeated runs agree.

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
second, and its p99 times were 1.39 to 1.65 times shorter. At discard 1
it decoded 1.35 to 1.58 times OpenJPEG's megapixels per second, and at
discard 2 1.32 to 1.50 times; the same run gave p99 times 1.44 to 1.63 and
1.45 to 1.57 times shorter there, whose milliseconds are not reproduced
here. The sample's few five-component textures (four at each size),
decoded as RGBA and a fifth channel, ran at 1.71 to 2.14 times OpenJPEG's
speed at discard 0. pnj2k's decodes lay within two code values of the
resilience reference's at every discard, as OpenJPEG's did, and its
reversible ones matched OpenJPEG's bit for bit; it decoded the 13 textures
whose tile-part lengths run past their data, which OpenJPEG refuses.

**Where the time goes**, in the same run. Tier-1 took nearly all of it:
90 to 98% of a decode at discard 0, and about 70% at discard 2, where
Tier-2's packet headers and the transform took most of the rest. On
high-rate textures a code-block's arithmetic decoder makes 8 to 11
decisions per byte, most of them renormalising, at about 36 cycles each on
average, so a decode ran at 13 to 18 megabytes of codestream per second.
Significance propagation took half of Tier-1's time: its outcomes are
close to a coin's toss, and the branches they decide mispredict, about
one decision in two.

**Memory.** A warm `Decoder` decodes the same codestream into a caller's
buffer again with no allocation where nothing is warned of
(`tests/allocations.rs` holds that). In the same run, each decode also
parsed its codestream, which took 14 or 15 allocations for its headers'
tables; OpenJPEG made 600 to 9,600 per decode and asked for 1 to 87 MB.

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
| pnj2k, defaults | 16.2 |
| pnj2k, no quality cap | 16.0 to 16.3 |
| pnj2k, every pass coded | 12.4 to 13.0 |
| OpenJPEG 2.5.4 as a Second Life viewer uploads | 10.6 to 11.0 |

Tier-1 coding is about nine tenths of an encode; the passes no layer can
take, about three fifths of what coding every pass would write, are not
coded. Only the last layer's budget, from 64 KB up, rules passes out; the
quality cap ends what layers take but skips nothing.

## Encoded quality

### Method

`encode_quality` encodes each texture of the sample, decoded at full
quality, with pnj2k's defaults (`pnj2k`) and with OpenJPEG as an
OpenJPEG-based Second Life viewer uploads, with the viewer's component
weights (`openjpeg-w`). It cuts each codestream at each quality layer's
byte target (600, 2000, then four times larger up to an eighth of the raw
image, and that eighth), or keeps it whole where it is shorter, decodes
the cut with pnj2k at full size and with levels discarded, and scores the
decode against the original, reduced exactly for a discard: PSNR over
every channel, and SSIMULACRA 2 of the colour channels. A texture counts
toward a target only where its layers reach it, so fewer textures count
toward the larger targets; the last lossy layer is each texture's largest.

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
