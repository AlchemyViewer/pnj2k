What a decode returns, and the threads it can run on.

# Choosing a form

A [`Decoder`](crate::Decoder) can give you an image in three forms:

| Method | Gives | Use it when |
|---|---|---|
| [`decode`](crate::Decoder::decode) | An [`Image`] of interleaved [`Pixels`] | You want ordinary pixels. Start here. |
| [`decode_into`](crate::Decoder::decode_into) | The same pixels, in your buffer | You have a texture or a frame buffer to fill. |
| [`decode_planes`](crate::Decoder::decode_planes) | [`Planes`], with a [`Plane`] for each component | The components are subsampled, signed or deeper than 16 bits, or you want them untouched. |

For `decode_into`,
[`Codestream::decoded_shape`](crate::Codestream::decoded_shape) says how
big a buffer you need, and an [`ImageMut`] describes it.

# What comes with every result

- **Warnings.** `warnings()` lists what was worked around in the file.
- **Reach.** `reach()` gives a [`Reach`]: how many quality layers the data
  held whole, for each resolution. A file cut short decodes to what it
  holds, and its reach says how much that was.

# Threads

A decode runs on the thread that calls it, unless you name an [`Executor`]
in [`DecodeRequest::executor`](crate::DecodeRequest::executor). You can
use:

- [`ScopedThreads`], which starts threads for each call;
- a rayon thread pool, with the `parallel` feature;
- a pool of your own, by implementing [`Executor`].

The samples, warnings and errors are the same on any number of threads.

On a processor whose cores fall into groups with a cache each, a pool for
each group can be faster. See [`Executor::groups`].

# Examples

Decoding the planes of a subsampled image on four threads:

```rust
use pnj2k::decode::{Samples, ScopedThreads};
use pnj2k::encode::{ComponentRef, Components};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Mode};

// One component at full size and one at half size.
let (luma, chroma) = (vec![128u8; 16 * 16], vec![64u8; 8 * 8]);
let components = [
    ComponentRef::new(&luma[..], 16, 16, 16),
    ComponentRef::new(&chroma[..], 8, 8, 8).subsampling(2, 2),
];
let bytes = Encoder::new(EncodeParams::builder().reversible(true).build()?)
    .encode_components(&Components::new(16, 16, &components))?;

let codestream = Codestream::parse(&bytes, Mode::Strict)?;
let threads = ScopedThreads::new(4);
let request = DecodeRequest::new().executor(&threads);
let planes = Decoder::new().decode_planes(&codestream, &bytes, &request)?;

assert!(planes.reach().is_complete());
let chroma = &planes.planes()[1];
assert_eq!((chroma.width(), chroma.height(), chroma.precision()), (8, 8, 8));
match chroma.samples() {
    Samples::I32(samples) => assert!(samples.iter().all(|&s| s == 64)),
    _ => unreachable!("integer samples of up to 31 bits are `i32`"),
}
# Ok::<(), pnj2k::Error>(())
```
