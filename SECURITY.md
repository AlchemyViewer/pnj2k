# Security

pnj2k reads untrusted input: JPEG 2000 files from anywhere, and images to
encode. This file says what counts as a security bug and how to report
one.

## Reporting

Report a security bug privately, not in a public issue: through GitHub's
[private vulnerability reporting][report] (the Security tab's "Report a
vulnerability"), or by email to <rye@alchemyviewer.org>. Include, if you
can:

- the input that triggers it, or how to make one;
- the version or commit, the platform and the CPU;
- what happens: the crash, the panic message, the memory used, the time
  taken.

## Supported versions

| Version | Fixes |
|---|---|
| 0.3.x | Yes |

Fixes go into the latest 0.3 release.

## Scope

In scope, on any input, however malformed or hostile:

- the `pnj2k` crate: probing, parsing, decoding, extending a codestream
  and asking its reach, transcoding a codestream or JP2 file to HTJ2K,
  and encoding and resizing images;
- the C API in `pnj2k-capi`, called as its header documents;
- the `pnj2k` command-line tool in `pnj2k-cli`.

Each of these is a security bug there:

- a crash, a panic or an abort;
- a read or write outside a buffer;
- a hang, or work out of proportion to the input's size, but for the
  coding passes T.800 requires decoded (below);
- memory use past what the `Limits` given to a parse or decode allow,
  a transcode's included (below).

Out of scope: `pnj2k-oracle`, `xtask` and the fuzz targets, which are
development tools that never ship, and misuse of the C API that its header
rules out, such as freeing an object twice.

## What `Limits` bound

`pnj2k::Limits` (and the C API's `pnj2k_parse_params`) bound what a parse
or decode may allocate, each checked before what it bounds is allocated:

- the image's width, height and area on the reference grid, its component
  count and its tile count, checked as the main header is read;
- the code-blocks and the precincts in one tile;
- the bytes of a tile's layout of code-blocks, precincts and tag trees,
  for one tile, and for every tile a codestream extended over growing
  prefixes keeps (256 MiB by default);
- the bytes of samples a decode holds, its output and working planes
  together (1 GiB by default). In C, pixels the decoder allocates for the
  caller, at the stride asked for, and planes it copies into the caller's
  allocator's memory count as that output before the allocator is asked
  for them.

A transcode holds what it writes to the bytes of samples
(`max_decoded_bytes`), and apart from that the working memory of each of
its threads past the first, as a decode holds its code-block decoders.

Whatever else a parse holds grows with the length of the data rather than
with what its headers claim. Memory for a decode's samples and working
planes, or for a tile's layout, that the system refuses fails the decode
with `Error::OutOfMemory` (`PNJ2K_OUT_OF_MEMORY` in C) rather than
aborting.

The encoder takes its memory from the image it is given, up to 32,768
samples per side and 16 channels, and refuses parameters that would ask
more of it than the image allows, before it reads a sample:

- packets, or the resolutions and subbands of its tiles, past four for
  each of the image's samples and 2^20 more;
- steps of ordering the tiles' packets, one for each progression change
  and each resolution of each tile, past 16 for each sample and 2^24
  more;
- tile layouts, the code-blocks, precincts and tag trees of every tile
  together, past 16 bytes for each sample and 64 MiB more: code-blocks of
  4 by 4 samples in precincts of 8 by 8 fit an image of any size, and
  smaller ones an image whose layouts the 64 MiB hold;
- sizings of a code-block or a packet for a layer, by the search for each
  layer's threshold, the fill after it and the layer's writing, past 16
  for each sample and 2^24 more: the fewest the layers can take are
  refused at the start, and the rest are counted as the allocation runs,
  which ends the encode where it passes them;
- a region of interest's rectangles, over the tile-components it applies
  to, past 16 for each sample and 2^24 more;
- a resize to more pixels than 64 times the image's and 2048 by 2048
  together.

Memory the system refuses for the encoder's working planes, its
transform's and a resize's buffers, a region's masks and its tiles'
layouts fails the encode or the resize with `Error::OutOfMemory`. What an
encode holds of its coded data, the codewords, each code-block's
truncation points and the packets, grows as it codes the image; memory
refused for those aborts.

The command-line tool reads a PNG whose samples, once its palette and
transparency are expanded, are no more than 1100 times its file's bytes
and 64 MiB more.

## Decoding time

A decode's time follows the coding passes its packet headers claim, not
the bytes behind them. T.800 D.4.1 has a decoder decode every pass a
header signals, reading 0xFF where the pass's bytes run out, and T.803's
compliance class 2 asks for up to 88 passes of each code-block of an image
of 16,384 by 16,384 samples. A few bytes of packet header can claim that
many passes for a 64 by 64 code-block, so a small file can take as long
to decode as a real image of its size: on one thread, about 2 to 4
minutes for a file of about 1 MB that claims the 1 GiB of samples the
default `Limits` allow. That is not a security bug. A caller that must
bound a decode's time sets a smaller `max_area` or `max_decoded_bytes`,
spreads the decode over threads, or raises its cancellation flag
(`DecodeRequest::cancel`, or `pnj2k_cancel_raise` in C), which a decode
checks before each tile and each code-block.

[report]: https://github.com/AlchemyViewer/pnj2k/security/advisories/new
