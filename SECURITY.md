# Security

pnj2k reads untrusted input. On any input, through the Rust API, the C API or
the command-line tool, each of these is a security bug:

- a crash, a panic or an abort;
- a read or write outside a buffer;
- a hang, or work out of proportion to the input's size;
- memory use past the limits a decode was given.

## Reporting

Report it privately to the maintainers, not in a public issue. Include the
input that triggers it if you can share it, the version or commit, and the
platform and CPU.

## Supported versions

Fixes go into the latest release.
