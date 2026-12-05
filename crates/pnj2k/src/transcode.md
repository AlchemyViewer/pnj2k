Transcoding a Part 1 codestream to HTJ2K, without decoding to pixels.

A [`Transcoder`] decodes each code-block's coding passes to the quantised
magnitudes they give, and codes the same magnitudes again with the HT
block coder of ITU-T T.814 | ISO/IEC 15444-15. Nothing else changes:

- the wavelet, the quantisation and the region of interest;
- tiles, tile-parts, precincts and the progression, with its changes;
- every marker segment but these:
  - those that say how blocks are coded, how many layers there are, and
    how long packets and tile-parts are, and those that hold packet
    headers: a tile's headers stay inline or packed as the input has
    them, and those packed in PPT go to the header of the tile-part that
    holds their packets;
  - SIZ's Rsiz, which says the codestream is HTJ2K (T.814 A.2) and names
    no profile, a Part 2 flag kept; and CAP, added after SIZ, which says
    what its HT code-blocks need (A.3);
  - PRF, which goes, as does a CPF the input has; and CPF, added with
    [`Layers::Kept`] and [`Layers::Exact`], which names the input's
    profile (A.6, 8.8);
  - COD's colour transform where a decode skips it, which a lenient
    transcode writes as none (below).

A decoder reconstructs the same samples from the output as from the
input, and decodes HT code-blocks several times as fast.

[`TranscodeParams`] says which quality layers to write ([`Layers`]):

- **[`Layers::One`]**, the default, writes one layer. It has the fewest
  packets; where the input puts layers first in its progression, the
  output is in the order of its resolutions.
- **[`Layers::Kept`]** keeps the input's layers and packets, the
  transcoding T.814 8.8 defines. A code-block takes one HT set, at its
  last cleanup pass, so a decode of fewer layers than the input has
  lacks every block whose last cleanup pass lies in a later layer.
- **[`Layers::Exact`]** keeps them too, and every layer decodes to what
  the input's does. A block takes another HT set wherever a layer moves it
  past the one it has, so a codestream of many layers takes several times
  the bytes. Each set is coded from a decode of the layers up to the last
  that takes it, which reads a codeword segment its encoder cut short at
  a layer's end as a decoder of those layers does; a layer that ends
  within a bit-plane whose set a later layer refines takes the set as the
  later layer decodes it, where such a cut makes the two differ, and the
  [`TranscodeReport`] counts the code-blocks where it does.

A decoder that claims a magnitude bound (T.814 8.7.3, T.803's MMAGB)
below what a codestream needs refuses it.
[`TranscodeParams::magnitude_bound`] holds the output to such a bound,
dropping as few of each block's last passes as that takes. The
[`TranscodeReport`] counts what was dropped.

A prefix of a codestream, as a viewer holds of a texture still arriving,
gives the layers it holds whole.

A transcode keeps the mode the codestream was parsed in. A codestream
parsed in strict mode is transcoded strictly: what a strict decode of it
refuses, the transcode refuses, with the same warning. One parsed in
lenient mode is refused what a lenient decode works around, but for what
the output mends so that it conforms and decodes to the same samples:
what a lenient decode does not look for, as codeword segments that end
otherwise than the predictable termination their style declares, is
written again conforming; a colour transform that a decode skips, as one
named for a single component, is written as none; damaged packets are
written again as a lenient read recovers them, those it cannot read
written empty so that the packets after them keep their places; and a
damaged code-block is coded again from what a lenient decode recovers of
it, its
background bits past Mb under a region-of-interest shift cut as the
decode cuts them. A colour transform of components of other bit depths,
which a lenient decode applies all the same and no other marker segment
says, is carried into the output, which a strict decode then refuses.
The [`TranscodeReport`] says what a lenient decode of the input warns of,
and what the transcode repaired or carried.

A JP2 file gives a JPH file (T.814 Annex D): its codestream transcoded,
in a file of the JPH brand whose header box says what the input's does,
written by the JP2 file writer ([`Jp2`](crate::jp2::Jp2)). Its first
colour specification, the one a JP2 reader uses, is kept; boxes outside
the header box, as XML and UUID boxes, are not. A JPH file has one
opacity channel at most, of the whole image (T.814 D.6.1): a JP2 file of
more is refused.

A transcode runs on the caller's thread, or spread over the threads of
an [`Executor`] the caller gives it ([`Transcoder::on`]): each code-block
is decoded and coded again on its own, so the output is the same on any
number of threads.

# Examples

```rust
use pnj2k::transcode::{Layers, TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

// A Part 1 codestream of Second Life's upload profile.
let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect();
let part1 = Encoder::new(EncodeParams::second_life())
    .encode(&ImageRef::new(&pixels, 64, 64, 64 * 3, 3))?;

let cs = Codestream::parse(&part1, Mode::Strict)?;
let mut transcoder = Transcoder::new(TranscodeParams::new().layers(Layers::Kept));
let ht = transcoder.transcode(&cs, &part1)?;

// The same pixels, from HT code-blocks.
let mut decoder = Decoder::new();
let before = decoder.decode(&cs, &part1, &DecodeRequest::new())?;
let ht_cs = Codestream::parse(&ht, Mode::Strict)?;
let after = decoder.decode(&ht_cs, &ht, &DecodeRequest::new())?;
assert_eq!(before.pixels(), after.pixels());
# Ok::<(), pnj2k::Error>(())
```
