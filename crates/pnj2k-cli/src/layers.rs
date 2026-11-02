//! Where each quality layer ends, found from the codestream itself.

use pnj2k::{Codestream, Mode};

/// For each quality layer `data` holds whole at full size, where its last
/// packet ends: the prefix that holds it ([`Codestream::layer_ends`]). A single
/// tile coded layer by layer, as Second Life's textures are, has each
/// layer end where the next begins, and the last end where the EOC marker
/// begins; under other progressions a layer's last packet lies later.
/// None where `data` cannot be parsed.
pub(crate) fn layer_ends(data: &[u8]) -> Vec<u64> {
    Codestream::parse(data, Mode::Lenient)
        .and_then(|cs| cs.layer_ends(data))
        .unwrap_or_default()
}
