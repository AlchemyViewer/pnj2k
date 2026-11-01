//! Which types cross threads, checked as the test compiles: a parsed
//! codestream is shared by any number of decoding threads, a decoder or an
//! encoder moves to the thread that uses it, and what a call takes or
//! gives may go to any thread and be shared there. And decodes of the
//! corpus sample spread over threads give what decodes on one thread give,
//! for whole files and for the prefixes a viewer's fetcher decodes.

use std::path::PathBuf;

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode, ScopedThreads};

const fn send<T: Send>() {}

const fn send_sync<T: Send + Sync>() {}

const _: () = {
    send_sync::<pnj2k::Codestream>();
    send::<pnj2k::Decoder>();
    send::<pnj2k::Encoder>();

    // What a call takes.
    send_sync::<pnj2k::DecodeRequest<'static>>();
    send_sync::<pnj2k::EncodeParams>();
    send_sync::<pnj2k::ImageRef<'static>>();
    send_sync::<pnj2k::ImageMut<'static>>();
    send_sync::<pnj2k::Limits>();
    send_sync::<pnj2k::ScopedThreads>();

    // What a call gives.
    send_sync::<pnj2k::Info>();
    send_sync::<pnj2k::Component>();
    send_sync::<pnj2k::Comment>();
    send_sync::<pnj2k::Jp2Header>();
    send_sync::<pnj2k::DecodedShape>();
    send_sync::<pnj2k::Image>();
    send_sync::<pnj2k::Decoded>();
    send_sync::<pnj2k::Planes>();
    send_sync::<pnj2k::Plane>();
    send_sync::<pnj2k::Reach>();
    send_sync::<pnj2k::Error>();
    send_sync::<pnj2k::Warning>();
    #[cfg(feature = "unstable-measure")]
    send_sync::<pnj2k::Report>();
};

/// Every texture of a corpus sample, whole and cut at 600 and 2000 bytes,
/// decoded at discards 0 to 2 on three and on eight threads: the same
/// pixels, warnings and reach as on one, or the same error.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
fn corpus_threaded_decodes_match_one_thread() {
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a sample made by `cargo xtask corpus`");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "j2c"))
        .collect();
    files.sort();
    let threads = [ScopedThreads::new(3), ScopedThreads::new(8)];
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for path in &files {
        let data = std::fs::read(path).unwrap();
        for cut in [600, 2000, data.len()] {
            let prefix = &data[..cut.min(data.len())];
            let Ok(cs) = Codestream::parse(prefix, Mode::Lenient) else {
                continue;
            };
            for reduce in 0..=cs.min_levels().min(2) {
                let req = DecodeRequest::new().reduce(reduce);
                let want = decoder.decode(&cs, prefix, &req);
                for ex in &threads {
                    let got = decoder.decode(&cs, prefix, &req.clone().executor(ex));
                    if got != want {
                        failures.push(format!(
                            "{} at {cut} bytes, reduce {reduce}, {} threads",
                            path.display(),
                            pnj2k::Executor::threads(ex)
                        ));
                    }
                    compared += 1;
                }
            }
        }
    }
    eprintln!("{compared} decodes compared");
    assert!(compared > 0);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
