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
- how far each decode lies from OpenJPEG's.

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
| 512 | 3 | 46 | 18.2 | 20.6 | 44.4 | 38.9 | 11.2 | 12.2 | 7.2 | 8.1 |
| 512 | 4 | 35 | 21.9 | 25.6 | 18.2 | 15.8 | 12.8 | 13.7 | 8.0 | 8.9 |
| 1024 | 3 | 37 | 13.4 | 15.9 | 262 | 217 | 11.1 | 12.5 | 9.0 | 10.2 |
| 1024 | 4 | 31 | 22.1 | 27.7 | 72.5 | 58.3 | 14.2 | 15.0 | 9.7 | 9.9 |
| 2048 | 3 | 37 | 10.9 | 13.5 | 956 | 895 | 9.4 | 10.9 | 8.1 | 9.2 |
| 2048 | 4 | 21 | 24.7 | 35.1 | 287 | 222 | 15.4 | 19.0 | 10.6 | 12.4 |

At discard 0, pnj2k decodes 1.13 to 1.42 times OpenJPEG's megapixels a
second, and its p99 times are 1.07 to 1.30 times shorter; at discards 1 and
2, 1.0 to 1.2 times. The sample's few five-component textures (four at
each size), decoded as RGBA and a fifth channel, run 1.35 to 2.0 times
OpenJPEG's speed at discard 0. Its irreversible decodes lie within one code
value of OpenJPEG's, and its reversible ones match bit for bit.

**Where the time goes.** Tier-1 takes nearly all of it: 90 to 98% of a
decode at discard 0, and about 70% at discard 2, where Tier-2's packet
headers and the transform take most of the rest. On high-rate textures a
code-block's arithmetic decoder makes 8 to 11 decisions a byte, most of
them renormalising, at 6 to 12 ns each depending on the pass, so a decode
runs at 10 to 14 megabytes of codestream a second.

**Memory.** A warm `Decoder` decodes into a caller's buffer with no
allocation (`tests/allocations.rs` holds that over a corpus). Each decode
above also parses its codestream, which takes 14 or 15 allocations for its
headers' tables; OpenJPEG makes 600 to 9,600 a decode and asks for 1 to 87
MB.

[fearless_simd]: https://crates.io/crates/fearless_simd
