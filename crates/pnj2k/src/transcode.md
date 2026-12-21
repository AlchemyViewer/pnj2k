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
    transcode writes as none (below);
  - in a lenient transcode of a codestream whose parse worked around
    damage to its headers, every header, made again from what the parse
    took (below).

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
gives the layers it holds whole. Where tiles have layers of their own,
that is each layer that every tile with it holds whole. A prefix that
holds none whole, as one that has not yet reached every tile, is refused,
in either mode ([`Error::InvalidRequest`](crate::Error::InvalidRequest)),
and a cache waits for more of it.

A transcode keeps the mode the codestream was parsed in. A codestream
parsed in strict mode is transcoded strictly: what a strict decode of it
refuses, the transcode refuses, with the same warning. One parsed in
lenient mode, as a cache of textures from anywhere parses them, is
transcoded wherever a lenient decode of it succeeds, and the output
decodes, at every resolution and every layer the transcode keeps, to the
samples that decode gives. What has a pixel-free repair is repaired, so
that the output conforms:

- what a lenient decode does not look for, as codeword segments that end
  otherwise than the predictable termination their style declares, is
  written again conforming;
- damaged headers, which the parse works around, are made again from
  what it took, each tile's tile-parts in the order a decode reads them,
  and a missing tile becomes a tile-part of no packets;
- a colour transform that a decode skips, as one named for a single
  component, is written as none;
- damaged packets are written again as a lenient read recovers them,
  those it cannot read written empty so that the packets after them keep
  their places;
- a damaged code-block is coded again from what a lenient decode
  recovers of it, ended where the decode ends it, and its background
  bits past Mb under a region-of-interest shift cut as the decode cuts
  them.

What has none is carried into the output, which a lenient decode then
reads as one of the input, and a strict decode refuses: a colour
transform of components of other bit depths, which a lenient decode
applies all the same; and background bits past Mb in a code-block where
cut they leave a coefficient no HT set codes (a SigProp pass's, whose
significant neighbours the cut took), coded as they were for a decode of
the output to cut as one of the input does. (Packets in an order T.800
does not allow over the components' sampling are written in CPRL order,
which allows any, and progression changes past the codestream's limits
cut to those a decode walks.)
The [`TranscodeReport`] says what a lenient decode of the input warns of
([`TranscodeReport::warnings`]), and what the transcode repaired or
carried ([`Repairs`]). A transcode of an undamaged codestream does what
it did before, to the same bytes: the repairs belong to the damaged.

An input that is HTJ2K already, an HTJ2K codestream or a JPH file,
passes through as it is, once a decode of it succeeds in its mode, and
the report says so. So does a prefix of one, even one that holds no layer
whole: [`TranscodeReport::layers_held`] counts the layers it does.

A JP2 file gives a JPH file (T.814 Annex D): its codestream transcoded,
in a file of the JPH brand whose header box says what the input's does,
written by the JP2 file writer ([`Jp2`](crate::jp2::Jp2)). Its first
colour specification, the one a JP2 reader uses, is kept; boxes outside
the header box, as XML and UUID boxes, are not. A JPH file has one
opacity channel at most, of the whole image (T.814 D.6.1): a strict
transcode refuses a JP2 file of more. Where the writer refuses what a
leniently parsed file's header says, a lenient transcode writes what a
lenient decode uses of it, as its channels in the order the decode gives
them, so that a decode into pixels gives what one of the input does, and
leaves out what a JPH file has no way to say (opacity it cannot hold,
CIELab and other spaces past sRGB, greyscale and sYCC, an ICC profile
that cannot be read, a channel kind Table I.16 reserves), which the
report says it carried.

A transcode runs on the caller's thread, or spread over the threads of
an [`Executor`] the caller gives it ([`Transcoder::parallel_in`]): each code-block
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
let ht = transcoder.transcode(&cs, &part1)?.bytes;

// The same pixels, from HT code-blocks.
let mut decoder = Decoder::new();
let before = decoder.decode(&cs, &part1, &DecodeRequest::new())?;
let ht_cs = Codestream::parse(&ht, Mode::Strict)?;
let after = decoder.decode(&ht_cs, &ht, &DecodeRequest::new())?;
assert_eq!(before.pixels(), after.pixels());
# Ok::<(), pnj2k::Error>(())
```
