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
kernel runs at that level. Tier-1, scalar code, is compiled for each
level too, for the bit instructions that come with AVX2 (`lzcnt`, BMI2's
shifts); the decoder's runs at AVX2 where the CPU has AVX-512, of which
its passes use nothing but wider vectors. Every kernel gives exactly what
its scalar form gives, so a decode or an encode is the same on every
machine.

The irreversible (9/7) wavelet runs in 16-bit fixed point by default for
components of up to 8 bits, the faster of its two forms, and in 32-bit
floating point for deeper ones. `DecodeRequest::fixed_point(false)` runs
it in floating point for every component. Fixed point lies within about a
code value of the floating point (about 0.12 code values RMS), which is
outside the tightest limits of ITU-T T.803's conformance tests
([compliance.md](compliance.md)). In the harness, `pnj2k` is the decoder
with its defaults and `pnj2k-float` the decoder asked for floating point;
below, pnj2k with nothing more said is the decoder with its defaults.

## The samples

The decoding numbers below come from a sample of 508 Second Life textures
taken from a viewer's texture cache on 2026-11-11: of the textures the
cache held whole, up to 40 of each size class and component count, spread
evenly over the cache's order. They are single-tile and 8-bit, with 1, 3,
4 or 5 components, 462.6 megapixels in all, and 148 of them are
reversible. The tables of reversible textures add 69 more from the same
cache, enough to make 24 of each size class and component count where the
cache has as many.

The encoder's numbers come from an earlier sample of 526 such textures,
and use every fifth texture of it (`--every 5`): 106 textures, 37.8
megapixels. Neither sample is in the repository; CONTRIBUTING.md describes
their form.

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
compared with the first decode of the resilience reference or of
OpenJPEG. `--pin` then takes a list of cores, one for each thread at
least: on a CPU with two hardware threads to a core, one of each core's.

### Measured

Measured on 2026-11-11 with rustc 1.99.1, the library as of commit
5e62678, on an AMD Ryzen 9 9950X3D (Zen 5, 16 cores) under Windows 11, the
process pinned to one core, with other work running on the machine;
release build, default target (x86-64, kernels at AVX-512 by run-time
dispatch). OpenJPEG 2.5.4, statically linked with AVX2. Every figure is
the mean of two runs. The second ran 4 to 11% faster than the first for
every decoder alike, so the ratios between decoders are steadier than the
megapixels.

The sample as drawn, megapixels per second by discard level:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 40 | 20.5 | 39.7 | 10.8 | 19.4 | 6.7 | 12.3 |
| 512 | 4 | 40 | 17.5 | 35.2 | 10.4 | 19.0 | 6.6 | 12.0 |
| 1024 | 3 | 40 | 19.5 | 39.0 | 11.4 | 21.0 | 7.8 | 14.1 |
| 1024 | 4 | 40 | 17.1 | 36.5 | 10.6 | 20.3 | 7.2 | 13.2 |
| 2048 | 3 | 40 | 13.5 | 26.8 | 9.8 | 18.5 | 7.6 | 14.1 |
| 2048 | 4 | 40 | 18.0 | 40.6 | 11.1 | 22.2 | 7.4 | 13.9 |

p99 milliseconds per image, at discard 0:

| Size | Components | OpenJPEG | pnj2k |
|---|---|---|---|
| 512 | 3 | 31.3 | 18.5 |
| 512 | 4 | 21.5 | 11.4 |
| 1024 | 3 | 171 | 93.6 |
| 1024 | 4 | 86.7 | 42.6 |
| 2048 | 3 | 1,140 | 585 |
| 2048 | 4 | 349 | 167 |

At discard 0, pnj2k decoded 1.94 to 2.26 times OpenJPEG's megapixels per
second, and OpenJPEG's p99 time was 1.70 to 2.09 times pnj2k's. At
discard 1, throughput was 1.79 to 2.00 times OpenJPEG's, and at discard 2
it was 1.81 to 1.89 times. In floating point (`pnj2k-float`) pnj2k ran
within 2% of these numbers, the slower of the two: on one thread Tier-1
takes most of a decode in either.

Most of the sample is irreversible, and a reversible texture is far
longer for its size: of the textures of 512 and up with 3 or 4
components, the irreversible ones have 2.5 bits per pixel between them
and the reversible ones 11.2. The two kinds are timed apart below. The
sample's irreversible textures (the 9/7 wavelet), megapixels per second:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 36 | 21.5 | 42.3 | 10.8 | 19.5 | 6.6 | 12.1 |
| 512 | 4 | 27 | 17.6 | 35.5 | 10.5 | 19.1 | 6.6 | 12.0 |
| 1024 | 3 | 36 | 21.8 | 45.3 | 11.7 | 21.8 | 7.8 | 14.1 |
| 1024 | 4 | 40 | 17.1 | 36.5 | 10.6 | 20.3 | 7.2 | 13.2 |
| 2048 | 3 | 29 | 22.5 | 49.4 | 12.7 | 24.4 | 8.6 | 16.0 |
| 2048 | 4 | 39 | 18.0 | 40.6 | 11.1 | 22.2 | 7.4 | 13.9 |

Reversible textures (the 5/3 wavelet, lossless), the sample's and the 69
added to them, megapixels per second:

| Size | Components | Images | d0 OpenJPEG | d0 pnj2k | d1 OpenJPEG | d1 pnj2k | d2 OpenJPEG | d2 pnj2k |
|---|---|---|---|---|---|---|---|---|
| 512 | 3 | 24 | 9.2 | 16.5 | 8.6 | 15.1 | 7.9 | 14.2 |
| 512 | 4 | 24 | 12.0 | 19.1 | 7.3 | 11.7 | 3.7 | 7.0 |
| 1024 | 3 | 24 | 6.6 | 12.2 | 6.1 | 11.2 | 5.8 | 10.8 |
| 2048 | 3 | 24 | 6.3 | 11.7 | 5.8 | 10.8 | 5.6 | 10.3 |
| 2048 | 4 | 5 | 17.9 | 34.6 | 14.6 | 27.4 | 12.2 | 22.9 |

On irreversible textures pnj2k decoded 1.97 to 2.26 times OpenJPEG's
megapixels per second at discard 0, 1.80 to 2.00 times at discard 1 and
1.82 to 1.89 times at discard 2. On reversible ones it decoded 1.59 to
1.93 times at discard 0, 1.59 to 1.87 times at discard 1 and 1.79 to 1.89
times at discard 2. Reversible textures of four components are few at
the larger sizes: the cache held five of them whole at 2048, and one at
1024, which the table leaves out.

The sample has 13, 12 and 3 five-component textures at the three sizes.
Decoding them as RGBA plus a fifth channel ran at 2.38 to 2.61 times
OpenJPEG's speed at discard 0.

pnj2k, in fixed point and in floating point, and OpenJPEG all stayed
within two code values of the resilience reference on the irreversible
textures at every discard, and matched it bit for bit on the reversible
ones, the 69 added among them. Against OpenJPEG, pnj2k lay within two
code values in fixed point and within one in floating point. pnj2k also
decoded the one texture whose tile-part length exceeds its data, which
OpenJPEG refuses.

Where the time goes was measured apart, with timers around Tier-1 and
each kind of its passes in a copy of the library made for it, on the
sample's textures of 512 and up with 3 or 4 components. Tier-1 took 91%
of the decoding time at discard 0, 89% on irreversible textures and 97%
on reversible ones, and between 65% and 92% of it on four textures in
five; at discard 2 it took 92%. Of its passes' time, significance
propagation took 53%, cleanup 31% and refinement 16%. On textures coded
at a bit per pixel or more, the arithmetic decoder made 9 to 12 decisions
one at a time for each byte of codestream, at about 7 ns each with all of
Tier-1's time counted (6 on reversible textures), and on irreversible
textures took a third as many again together, in the runs of a cleanup
pass. Four decodes in five ran at 7 to 16 megabytes of codestream per
second on irreversible textures and at 14 to 18 on reversible ones.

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

Measured on 2026-11-11 with rustc 1.99.1, the library as of commit
5e62678, on the machine of the numbers above, the process held to one
hardware thread of each core, with other work running on the machine.
OpenJPEG 2.5.4, statically linked with AVX2. Megapixels per second at
discard 0, in two runs; the two 9.2-megapixel images are timed together,
and floating point is pnj2k asked for its 9/7 transform in floating point
(`pnj2k-float` in the harness):

| Threads | 9.2 MP OpenJPEG | 9.2 MP pnj2k | 9.2 MP pnj2k, floating point | 25.6 MP OpenJPEG | 25.6 MP pnj2k | 25.6 MP pnj2k, floating point |
|---|---|---|---|---|---|---|
| 1 | 25 | 50 to 52 | 51 | 34 to 40 | 86 to 96 | 80 to 96 |
| 2 | 41 | 99 to 100 | 96 to 97 | 55 to 61 | 170 | 158 to 160 |
| 4 | 58 to 60 | 194 to 197 | 188 to 189 | 71 to 72 | 337 to 343 | 316 |
| 6 | 71 to 73 | 273 to 275 | 262 to 263 | 83 | 466 to 472 | 428 to 430 |
| 8 | 79 to 83 | 347 to 351 | 331 to 334 | 92 to 97 | 567 to 594 | 516 to 523 |
| 12 | 92 to 95 | 494 to 497 | 458 to 460 | 100 to 101 | 776 to 792 | 660 to 693 |
| 16 | 97 to 100 | 584 to 595 | 517 to 525 | 101 to 114 | 878 to 929 | 698 to 755 |

pnj2k decoded 2.0 to 2.5 times OpenJPEG's megapixels per second on one
thread, 4.2 to 6.1 times on 8 and 6.0 to 8.7 times on 16. Its own
throughput on 8 threads was 6.2 to 6.9 times one thread's, and on 16
threads 9.1 to 11.6 times: from 8 threads to 16 it rose by 48 to 69%.
Every thread decodes code-blocks; each component's inverse transform
runs on a job of its own, and one thread writes the output (see
[architecture.md](architecture.md)). In floating point, whose transform
and output take longer, pnj2k ran 2 to 9% under these numbers on 2 to 6
threads, 4 to 12% under on 8, 7 to 15% on 12 and 11 to 21% on 16; on one
thread the two were within the runs' spread of each other.

OpenJPEG's decodes over threads gave the samples of its decode on one.
pnj2k's lay within two code values of them over every number of threads,
as on one, and within one in floating point. On the kept pool, a pnj2k
decode over any number of threads made the 13 allocations of its
codestream's parse and no other. OpenJPEG made 21,000 to 104,000 for
each decode, about twice as many over threads as on one, and asked for
148 to 476 MB.

## Build settings and the allocator

The workspace's release profile, which the command-line tool, the C
library and the measuring tools are built with, sets one codegen unit and
thin LTO. A program that depends on the crates is built with its own
profile.

Measured on 2026-11-11 at commit 5e62678 with rustc 1.99.1, on the
machine of the numbers above, one thread pinned to a core: a program of
its own linking `pnj2k`, built each way, on the two 3840 by 2400
photographs of [Over threads](#over-threads). It decoded them encoded at
0.81 and 2 bits per pixel and losslessly, and encoded their decodes again
with the Second Life preset; each of five rounds timed every build in
turn, and a build's figure is the median of its ratios to the first in
the same round. Megapixels per second against a release build with
cargo's defaults (sixteen codegen units, no LTO across crates, the
baseline x86-64 target):

| Build | Decode | Encode |
|---|---|---|
| `codegen-units = 1` | 1.01 times | 1.04 to 1.05 times |
| `lto = "thin"` | within 1% | within 2% |
| `codegen-units = 1` and `lto = "thin"` | within 1% | 1.03 to 1.05 times |
| `codegen-units = 1` and `lto = "fat"` | 1.01 times | 1.03 to 1.05 times |
| `-C target-cpu=x86-64-v3` | 1.05 to 1.07 times | 1.04 to 1.06 times |
| `-C target-cpu=x86-64-v4` | 1.02 times | 1.03 to 1.04 times |
| `-C target-cpu=native`, a Zen 5 | 1.09 to 1.10 times | 1.11 to 1.16 times |

Every build decoded to the same samples and encoded to codestreams of the
same length. The profile's settings are worth about 1% to the decoder at
most: its hot code lies within one crate, and its kernels and Tier-1's
passes are compiled for each instruction set whatever the build's
target. One codegen unit is worth 4 to 5% to the encoder. Thin LTO is
worth nothing to the decoder and little to the encoder; it makes the C
library smaller where that is built alone (see [c-api.md](c-api.md)).
Naming the machine's own CPU is worth 9 to 10% to the decoder and 11 to
16% to the encoder, naming x86-64-v3 5 to 7% and 4 to 6%, and naming
x86-64-v4 2% and 3 to 4%. At commit 401dc59, where a decode ran in
floating point by default and Tier-1 tested each row of a column,
x86-64-v3 decoded 6 to 8% slower than the baseline target and only the
machine's own CPU gained.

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
decodes ran within 0.5% of what it does with the system's allocator,
since it allocates nothing but the tables of its parse. A decode that
makes its decoder and its buffers anew (`pnj2k-fresh` in the harness)
took 2 to 5% longer than the kept decoder's on the sample's textures of
512 and up with the system's allocator, and within 0.5% of it with
mimalloc; on smaller textures, up to 2% longer with either. With 8 and
with 16 such decodes at once, each on a thread of its own, mimalloc
decoded 1.01 to 1.07 and 1.03 to 1.13 times the megapixels per second:
the least on a 256 by 256 texture and the most on a 9.2-megapixel
photograph.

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
other cores; over every fifth texture of the earlier sample, in two runs:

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
