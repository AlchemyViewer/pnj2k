# pnj2k-capi

The C API of [pnj2k], the JPEG 2000 codec.

**Status:** beta. The decoder (probing, codestreams parsed once and decoded
many times, decodes into a caller's buffer or into planes, warnings, reach
and cancellation) and the encoder, from Part 1's defaults or Second
Life's upload profile, to codestreams and JP2 files (`pnj2k_encoder_new`,
`pnj2k_encode`, `pnj2k_encode_components`, `pnj2k_resize`).
[docs/c-api.md] describes how to use it.

## Building

    cargo build --package pnj2k-capi --release

writes the static and shared libraries to `target/release`. To install the
library as `pnj2k`, with its header and a pkg-config file, use [cargo-c]:

    cargo cinstall --package pnj2k-capi --release --prefix /usr/local

## Header

[`include/pnj2k.h`](include/pnj2k.h) is generated from this crate by
cbindgen: `cargo xtask header` writes it, and `cargo xtask header --check`
fails if the committed copy is stale. `cargo xtask c-test` builds
[`ctest/pnj2k_test.c`](ctest/pnj2k_test.c), which calls every function the
header declares and checks every struct's layout, against the static
library, as C and as C++, and runs both.

## ABI

A program checks once, before anything else, that the library it loaded
implements the ABI its header describes:

```c
#include <pnj2k.h>

if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
    /* built against another pnj2k: do not call it */
}
```

`PNJ2K_ABI_VERSION` increases with every change that would break a program
built against an earlier header. The structs' layouts are those of 64-bit
targets.

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license] at
your option.

[pnj2k]: ../pnj2k
[docs/c-api.md]: ../../docs/c-api.md
[cargo-c]: https://github.com/lu-zero/cargo-c
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
