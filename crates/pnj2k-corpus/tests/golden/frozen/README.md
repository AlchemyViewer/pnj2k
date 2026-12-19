# Frozen codestreams

The codestreams the golden test holds the decoder to: the small corpus as
`cargo xtask corpus --scale small --out crates/pnj2k-corpus/tests/golden/frozen`
wrote it, less its 512 by 512 cut-out, and `manifest.tsv` as it describes
them. Their pixels are generated in integer arithmetic from a seed and
encoded by pnj2k, so they are this repository's own, under its licence.

They are not written again when the encoder changes, so that the decoder's
digests never move with it. The encoder's are of the corpus as it is
generated each time the test runs.
