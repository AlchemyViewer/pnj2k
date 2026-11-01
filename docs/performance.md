# Performance

How fast `pnj2k` decodes, how to measure it, and what it runs on. For the
pipeline the numbers below come from, see [architecture.md](architecture.md).

## Measuring

`pnj2k-oracle`'s `baseline` harness times decoders on a sample of
codestreams, one decode at a time on one thread, and reports for each size
class (the longest side rounded up to a power of two), component count and
discard level:

- megapixels decoded a second (output pixels over total time);
- the median (p50) and 99th-percentile (p99) time an image, each image's
  time being the median of at least three decodes and 30 ms of them;
- heap use a decode, counted from the second decode of each file: Rust
  allocations through a counting global allocator, and OpenJPEG's C heap
  calls where the oracle can count them;
- how far each decode lies from that of the command-line reference
  `PNJ2K_REF_DECODE` names (see [CONTRIBUTING.md](../CONTRIBUTING.md)),
  or from OpenJPEG's where it names none.

pnj2k is timed as an application decoding texture after texture uses it:
one `Decoder` and one output buffer kept between decodes, each decode
parsing the codestream afresh and writing interleaved 8-bit pixels into the
buffer with `decode_into`.

```
cargo xtask corpus --cache <a viewer's texture cache> --out target/test-data/corpus
PNJ2K_OPENJPEG_DIR=<an installed OpenJPEG 2.5> \
  cargo xtask baseline target/test-data/corpus --pin 4 --only OpenJPEG,pnj2k
```

`--pin` holds the process to one core (Windows; use `taskset` elsewhere).
Timings need a quiet machine: nothing else running, the same core every
run, and a change believed only when repeated runs agree.

## Instruction sets

The transform's and the output's kernels are written once over
[fearless_simd]'s vectors and compiled for each instruction set level it
has: SSE2, SSE4.2, AVX2 and AVX-512 on x86-64, NEON on AArch64. A
`Decoder` finds the best level the CPU has when it is made, and every
kernel runs at that level. Tier-1, scalar code, runs at the same level too,
for the bit instructions that come with it (`lzcnt`, BMI2's shifts). Every
kernel gives exactly what its scalar form gives, so a decode is the same on
every machine.

The irreversible (9/7) wavelet runs in 32-bit floating point by default.
`DecodeRequest::fixed_point` runs it in 16-bit fixed point for components
of up to 8 bits, within about a code value of the floating point (about
0.12 code values RMS), which is outside the tightest limits of ITU-T
T.803's conformance tests.

## Measured

AMD Zen 5 (family 26, model 68) under Windows 11, the process pinned to one
core; release build, default target (x86-64, kernels at AVX-512 by run-time
dispatch). The sample is 526 Second Life textures that `cargo xtask corpus`
drew from one viewer's texture cache: single-tile, 8-bit, 3 to 5
components, mostly irreversible. OpenJPEG is version 2.5.4, statically
linked with AVX2.

Megapixels a second, and p99 milliseconds, at discard levels 0 to 2:

| Size | C | Images | d0 OpenJPEG | d0 pnj2k | p99 OpenJPEG | p99 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 46 | 18.1 | 26.4 | 44.3 | 29.3 | 11.1 | 15.8 | 7.2 | 10.6 |
| 512 | 4 | 35 | 21.9 | 31.9 | 18.2 | 12.2 | 12.7 | 17.4 | 8.0 | 11.4 |
| 1024 | 3 | 37 | 13.4 | 20.6 | 261 | 169 | 11.1 | 16.3 | 9.0 | 13.4 |
| 1024 | 4 | 31 | 21.9 | 34.6 | 72.9 | 45.5 | 14.2 | 19.1 | 9.7 | 12.8 |
| 2048 | 3 | 37 | 10.9 | 17.6 | 956 | 687 | 9.4 | 14.3 | 8.1 | 11.9 |
| 2048 | 4 | 21 | 24.6 | 43.7 | 286 | 174 | 15.3 | 24.1 | 10.5 | 15.8 |

At discard 0, pnj2k decodes 1.46 to 1.78 times OpenJPEG's megapixels a
second, and its p99 times are 1.39 to 1.65 times shorter; at discard 1,
1.35 to 1.58 times, p99 1.44 to 1.63; at discard 2, 1.32 to 1.50 times,
p99 1.45 to 1.57. The sample's few five-component textures (four at each
size), decoded as RGBA and a fifth channel, run 1.71 to 2.14 times
OpenJPEG's speed at discard 0. Its decodes lie within two code values of
the command-line reference's at every discard, as OpenJPEG's do, and its
reversible ones match OpenJPEG's bit for bit; it decodes the 13 textures
whose tile-part lengths run past their data, which OpenJPEG refuses.

**Where the time goes.** Tier-1 takes nearly all of it: 90 to 98% of a
decode at discard 0, and about 70% at discard 2, where Tier-2's packet
headers and the transform take most of the rest. On high-rate textures a
code-block's arithmetic decoder makes 8 to 11 decisions a byte, most of
them renormalising, at about 36 cycles each on average, so a decode runs at
13 to 18 megabytes of codestream a second. Significance propagation takes
half of Tier-1's time: its outcomes are close to a coin's toss, and the
branches they decide mispredict, about one a decision in two.

**Memory.** A warm `Decoder` decodes into a caller's buffer with no
allocation (`tests/allocations.rs` holds that over a corpus). Each decode
above also parses its codestream, which takes 14 or 15 allocations for its
headers' tables; OpenJPEG makes 600 to 9,600 a decode and asks for 1 to 87
MB.

[fearless_simd]: https://crates.io/crates/fearless_simd

## Encoding

`pnj2k-oracle`'s `encode_quality --time` times encoders on one thread over
a sample, the time of each encode alone. On the same machine, pinned to one
core, over every fifth texture of the sample above (106 textures, 37.8
megapixels):

| Encoder | MP/s |
|---|---|
| pnj2k, defaults | 17.2 to 17.4 |
| pnj2k, no quality cap | 17.2 to 17.4 |
| pnj2k, every pass coded | 13.2 to 13.3 |
| OpenJPEG 2.5.4 as a Second Life viewer uploads | 11.1 |

Tier-1 coding is about nine tenths of an encode; the passes no layer can
take, about three fifths of what coding every pass would write, are not
coded. Only the last layer's budget, from 64 KB up, rules passes out; the
quality cap ends what layers take but skips nothing.
