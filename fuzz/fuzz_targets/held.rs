//! Holds the input under test, to write it beside libFuzzer's artifacts if
//! the target panics.
//!
//! libfuzzer-sys turns a panic into `std::process::abort`, which on Windows
//! fails fast, past every handler libFuzzer saves a crashing input from, so
//! there the target saves it itself. Elsewhere the abort raises a signal
//! libFuzzer catches, and nothing is held.

use std::sync::Mutex;

static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Holds `input` until the next, to be saved should the target panic.
pub fn hold(input: &[u8]) {
    if cfg!(windows) {
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(|| {
            let next = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if let Ok(input) = INPUT.try_lock() {
                    save(&input);
                }
                next(info);
            }));
        });
        if let Ok(mut held) = INPUT.lock() {
            held.clear();
            held.extend_from_slice(input);
        }
    }
}

/// Writes `input` as libFuzzer would a crash: under `-artifact_prefix`,
/// named for its contents.
fn save(input: &[u8]) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let prefix = std::env::args()
        .find_map(|arg| arg.strip_prefix("-artifact_prefix=").map(str::to_owned))
        .unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);
    let path = format!("{prefix}panic-{:016x}", hasher.finish());
    if std::fs::write(&path, input).is_ok() {
        eprintln!("Saved the input that panicked to {path}");
    }
}
