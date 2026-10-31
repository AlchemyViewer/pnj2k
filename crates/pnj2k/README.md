# pnj2k

A JPEG 2000 codec: decoding and encoding for Part 1 (ISO/IEC 15444-1,
[ITU-T T.800]) codestreams and JP2 files.

**Status:** early development. The crate has no API yet.

## Goals

- **All of Part 1 by default.** Every progression order, precincts, tiles,
  regions of interest, both wavelets and both colour transforms, at any
  precision Part 1 allows. A strict mode reports every departure from the
  standard; the default mode decodes what it can and lists what it worked
  around.
- **A prefix decodes.** A file cut short decodes to the best image its whole
  packets give, and the result says how much of each resolution that was.
- **Fast where images are alike.** Single-tile 8-bit images, such as Second
  Life's textures, take paths written for them, with SSE4.1, AVX2, AVX-512 and
  NEON kernels chosen at run time. No work is done for samples a request does
  not need, and a decoder allocates nothing once it has warmed up.
- **Safe on hostile input.** No panic on any input. `unsafe` lives only in the
  SIMD kernels.

Not covered: Part 2 extensions, Motion JPEG 2000, JPIP, JPX and HTJ2K (Part
15). A codestream that needs them is refused with an error naming what it
needs.

## Minimum supported Rust version

Rust 1.89. Raising it takes a minor release.

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license] at
your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
