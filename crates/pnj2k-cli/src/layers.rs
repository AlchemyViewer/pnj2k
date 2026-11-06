//! Where each quality layer ends, found from the codestream itself.

use pnj2k::{Codestream, Mode};

/// Returns the byte offset after the last packet of each complete quality
/// layer in `data` at full resolution, using [`Codestream::layer_ends`].
/// Returns an empty list if the data cannot be parsed or scanned.
///
/// For one tile in layer order, as Second Life textures use, each layer
/// ends where the next starts. The last ends before EOC. Other progressions
/// can place a layer's last packet later in the file.
pub(crate) fn layer_ends(data: &[u8]) -> Vec<u64> {
    Codestream::parse(data, Mode::Lenient)
        .and_then(|cs| cs.layer_ends(data))
        .unwrap_or_default()
}
