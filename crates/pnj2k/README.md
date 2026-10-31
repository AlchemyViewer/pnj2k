# pnj2k

A JPEG 2000 codec: decoding and encoding for Part 1 (ISO/IEC 15444-1,
[ITU-T T.800]) codestreams and JP2 files.

**Status:** early development. The crate parses codestreams and JP2 files;
decoding is still to come, and the API may change before a first release.

## Parsing

[`probe`] reads a codestream's size and structure from its main header
without allocating. [`Codestream::parse`] reads the headers and records
where the packet data lies, keeping offsets rather than the bytes:

```rust
# let bytes = pnj2k::doc_sample();
let info = pnj2k::probe(&bytes)?;
println!("{}x{}, {} components", info.width, info.height, info.components);

let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
assert_eq!(cs.info(), info);
# Ok::<(), pnj2k::Error>(())
```

A file cut short parses once its main header is whole. The default mode,
[`Mode::Lenient`], parses every conforming codestream and works around
damage where it can: a tile-part length that runs past the data or misses
the next marker, unknown marker segments, bytes after the end of the
codestream. Each is reported as a [`Warning`]. [`Mode::Strict`] fails at
the first instead:

```rust
# let bytes = pnj2k::doc_sample();
let prefix = &bytes[..bytes.len() - 3];
let cs = pnj2k::Codestream::parse(prefix, pnj2k::Mode::Lenient)?;
assert!(cs.warnings().contains(&pnj2k::Warning::Truncated));
assert!(pnj2k::Codestream::parse(prefix, pnj2k::Mode::Strict).is_err());
# Ok::<(), pnj2k::Error>(())
```

[`Limits`] bound the image size and the component and tile counts,
checked before anything is allocated:

```rust
# let bytes = pnj2k::doc_sample();
let limits = pnj2k::Limits::default()
    .max_width(4096)
    .max_height(4096)
    .max_components(5);
let cs = pnj2k::Codestream::parse_with_limits(&bytes, pnj2k::Mode::Lenient, limits)?;
# Ok::<(), pnj2k::Error>(())
```

Not covered: Part 2 extensions, Motion JPEG 2000, JPIP, JPX and HTJ2K (Part
15). A codestream that needs them is refused with [`Error::Unsupported`],
naming what it needs.

## Safety

No panic on any input. The crate has no `unsafe` code.

## Minimum supported Rust version

Rust 1.89. Raising it takes a minor release.

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license] at
your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
