Converting JPEG 2000 files to HTJ2K, without decoding them to pixels.

HTJ2K files decode several times as fast as ordinary (Part 1) ones, and
are slightly larger. A [`Transcoder`] converts a file you already have.
The samples stay exactly the same, and it is several times as fast as
decoding the image and encoding it again.

```rust
use pnj2k::transcode::{TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

// A Part 1 codestream to convert.
let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect();
let part1 = Encoder::new(EncodeParams::new())
    .encode(&ImageRef::new(&pixels, 64, 64, 64 * 3, 3))?;

let codestream = Codestream::parse(&part1, Mode::Lenient)?;
let ht = Transcoder::new(TranscodeParams::new()).transcode(&codestream, &part1)?;

// Both decode to the same pixels.
let mut decoder = Decoder::new();
let before = decoder.decode(&codestream, &part1, &DecodeRequest::new())?;
let ht_codestream = Codestream::parse(&ht, Mode::Strict)?;
let after = decoder.decode(&ht_codestream, &ht, &DecodeRequest::new())?;
assert_eq!(before.pixels(), after.pixels());
# Ok::<(), pnj2k::Error>(())
```

| You pass in | You get |
|---|---|
| A Part 1 codestream | An HTJ2K codestream |
| A JP2 file | A JPH file that says the same of its colours, palette, channels and resolution |
| The start of either, still arriving | The quality layers it holds whole |
| HTJ2K, or a JPH file | The same bytes back, once a decode of them succeeds |

# Choosing the quality layers

[`TranscodeParams::layers`] takes one of these:

| [`Layers`] | What you get | Choose it when |
|---|---|---|
| [`One`](Layers::One), the default | A single layer, with the fewest packets | You always fetch whole files, or want lower resolutions first |
| [`Kept`](Layers::Kept) | The input's layers and packets, each code-block written once | You need the input's layout. A decode of only the first layers may lack some code-blocks. |
| [`Exact`](Layers::Exact) | The input's layers, each decoding to what it did before | Every layer matters, and size does not. With many layers it takes several times the bytes, and some decoders do not read it. |

Some decoders state the largest magnitudes they can handle.
[`TranscodeParams::magnitude_bound`] holds the output to such a bound, and
drops as little as that takes. This is the one setting that can change
the samples.

# Damaged files

A transcode follows the [`Mode`](crate::Mode) that the codestream was
parsed in.

- **Strict:** a transcode refuses what a strict decode refuses.
- **Lenient:** a transcode succeeds wherever a lenient decode does, and
  the output decodes to the same samples as the input, at every
  resolution and in every layer it keeps.

In lenient mode, each problem is **repaired** if it can be without
touching the samples, so that the output conforms to the standard.
Otherwise it is **carried** into the output, which lenient decoders still
read and strict ones refuse. To find out what happened,
[`transcode_into`](Transcoder::transcode_into) returns a
[`TranscodeReport`]: its `warnings` say what was wrong, and its
[`Repairs`] what was done about each.

# Threads

A transcode runs on the thread that calls it, unless you go through
[`Transcoder::on`], which takes an [`Executor`]. The bytes are the same on
any number of threads.

# What changes, and what does not

A transcode decodes each code-block to its quantised values, and codes the
same values again with HTJ2K's block coder (ITU-T T.814 | ISO/IEC
15444-15). The wavelet, the quantisation, any region of interest, the
tiles, precincts and progression stay as they are.

So do the marker segments, except for these:

- **Those that describe the code-blocks, layers and lengths**, and those
  that hold packet headers. A tile's packet headers stay inline or packed,
  as the input has them. Those packed in PPT go to the header of the
  tile-part that holds their packets.
- **SIZ and CAP.** SIZ's Rsiz says that the codestream is HTJ2K (T.814
  A.2) and names no profile. CAP is added after it, and says what the HT
  code-blocks need (A.3).
- **PRF and CPF.** Both are removed. [`Layers::Kept`] and
  [`Layers::Exact`] write a CPF that names the input's profile (A.6, 8.8).
- **COD's colour transform**, where a decode skips it. A lenient transcode
  writes it as none.
- **Every header**, in a lenient transcode of a file whose headers were
  damaged. They are written again from what the parse read.

A JPH file keeps the input's first colour specification, the one a JP2
reader uses, and its palette, channel definitions and resolutions. Boxes
outside the header box, such as XML and UUID boxes, are not kept.
