What a decode gives, and the threads it can run on.

A [`Decoder`](crate::Decoder) gives a decode's samples in one of three
forms, and each form's types are here:

- [`Decoder::decode`](crate::Decoder::decode) returns an [`Image`]:
  interleaved pixels of a [`PixelFormat`], held as [`Pixels`].
- [`Decoder::decode_into`](crate::Decoder::decode_into) writes the same
  pixels into a caller's buffer, an [`ImageMut`], and returns a
  [`Decoded`]. [`Codestream::decoded_shape`](crate::Codestream::decoded_shape)
  gives the [`DecodedShape`] such a buffer needs, from the headers alone.
- [`Decoder::decode_planes`](crate::Decoder::decode_planes) returns
  [`Planes`]: one [`Plane`] for each component, its [`Samples`] at the
  component's own size, precision and signedness. It is the form for
  components no pixel format holds: subsampled, signed, or deeper than
  16 bits.

Every result carries the [`Warning`](crate::Warning)s of its decode and a
[`Reach`], which says how many quality layers the data held whole for
each number of discarded resolution levels. A truncated file decodes to
what it holds, and its reach says how much that was.
[`Codestream::reach`](crate::Codestream::reach) gives the same without
decoding.

A decode runs on the caller's thread unless its request names an
[`Executor`] ([`DecodeRequest::parallel_in`](crate::DecodeRequest::parallel_in)).
[`ScopedThreads`] is the executor the crate supplies, and the `parallel`
feature implements the trait for rayon's thread pools, and adds
`DecodeRequest::parallel`, a decode on the rayon pool the calling thread
is in. Another pool serves once it implements the trait: a decode's
samples, warnings and errors are the same on any number of threads. An
encode takes the same executors
([`Encoder::parallel_in`](crate::Encoder::parallel_in)). An executor made of a pool
for each cache group of a processor says how many it has
([`Executor::groups`]), and a decode into pixels then keeps each half of an
image's rows in one group's cache. With the `parallel` feature an array or
a `Vec` of rayon's pools is one.

# Examples

The planes of a subsampled image, decoded on four threads:

```rust
use pnj2k::decode::{Samples, ScopedThreads};
use pnj2k::encode::{PlanarImage, PlaneRef};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Mode};

// One component at full size and one at half size.
let (luma, chroma) = (vec![128u8; 16 * 16], vec![64u8; 8 * 8]);
let components = [
    PlaneRef::new(&luma[..], 16, 16, 16),
    PlaneRef::new(&chroma[..], 8, 8, 8).subsampling(2, 2),
];
let bytes = Encoder::new(EncodeParams::builder().reversible(true).build()?)
    .encode(&PlanarImage::new(16, 16, &components))?;

let cs = Codestream::parse(&bytes, Mode::Strict)?;
let threads = ScopedThreads::new(4);
let request = DecodeRequest::new().parallel_in(&threads);
let planes = Decoder::new().decode_planes(&cs, &bytes, &request)?;

assert!(planes.reach().is_complete());
let chroma = &planes.planes()[1];
assert_eq!((chroma.width(), chroma.height(), chroma.precision()), (8, 8, 8));
match chroma.samples() {
    Samples::I32(samples) => assert!(samples.iter().all(|&s| s == 64)),
    _ => unreachable!("integer samples of up to 31 bits are `i32`"),
}
# Ok::<(), pnj2k::Error>(())
```
