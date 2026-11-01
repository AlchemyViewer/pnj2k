//! Where each quality layer ends, found from the codestream itself.

use pnj2k::{Codestream, Mode};

/// The quality layers a decode at full size of the first `n` bytes of
/// `data` would have whole, or 0 where the prefix cannot be parsed.
fn layers_held(data: &[u8], n: usize) -> u16 {
    let prefix = &data[..n.min(data.len())];
    Codestream::parse(prefix, Mode::Lenient)
        .and_then(|cs| cs.reach(prefix))
        .ok()
        .and_then(|reach| reach.layers(0))
        .unwrap_or(0)
}

/// For each quality layer `data` holds whole at full size, the length of
/// the shortest prefix that holds it: where its last packet ends. A single
/// tile coded layer by layer, as Second Life's textures are, has each
/// layer end where the next begins, and the last end where the EOC marker
/// begins; under other progressions a layer's last packet lies later.
///
/// The prefixes needed grow with the layer, so each is found by a binary
/// search over the lengths past the last, each step parsing the prefix
/// and reading its packet headers.
pub(crate) fn layer_ends(data: &[u8]) -> Vec<u64> {
    let whole = layers_held(data, data.len());
    let mut ends = Vec::with_capacity(usize::from(whole));
    let mut low = 0;
    for layer in 1..=whole {
        let mut high = data.len();
        while low < high {
            let mid = low + (high - low) / 2;
            if layers_held(data, mid) >= layer {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        ends.push(low as u64);
    }
    ends
}
