//! pnj2k against OpenJPH on HTJ2K codestreams (ITU-T T.814), each way:
//! what pnj2k encodes with HT code-blocks, OpenJPH decodes to the samples
//! pnj2k decodes; and what OpenJPH encodes, pnj2k decodes to the samples
//! OpenJPH decodes. Reversible codestreams bit for bit, and the image
//! itself where pnj2k encoded it; irreversible ones within 2.
//!
//! `PNJ2K_OPENJPH_DIR` names a directory that holds OpenJPH's
//! `ojph_compress` and `ojph_expand`, which read and write binary PGM and
//! PPM images. OpenJPH decodes one quality layer, so pnj2k's encodes have
//! one; and of one image its encoder is not lossless, a sample of 0 with
//! no decomposition levels, which is why its encodes are held to its own
//! decodes rather than to the image.

use std::path::{Path, PathBuf};
use std::process::Command;

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode, Progression,
    decode::PixelFormat,
    encode::{BlockStyle, EncodeParamsBuilder, Layer, Tiles},
};

/// OpenJPH's tools, and a directory of this process's own for the files
/// they read and write.
struct OpenJph {
    compress: PathBuf,
    expand: PathBuf,
    dir: PathBuf,
}

impl OpenJph {
    fn new(test: &str) -> Self {
        let tools = std::env::var_os("PNJ2K_OPENJPH_DIR")
            .map(PathBuf::from)
            .expect("set PNJ2K_OPENJPH_DIR to the directory of ojph_compress and ojph_expand");
        let exe = std::env::consts::EXE_SUFFIX;
        let dir = std::env::temp_dir().join(format!("pnj2k-openjph-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            compress: tools.join(format!("ojph_compress{exe}")),
            expand: tools.join(format!("ojph_expand{exe}")),
            dir,
        }
    }

    /// Runs `tool` with `args`, giving what it printed where it failed.
    fn run(tool: &Path, args: &[&str]) -> Result<(), String> {
        let output = Command::new(tool)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("{}: {e}", tool.display()));
        if output.status.success() {
            Ok(())
        } else {
            let said = [output.stdout, output.stderr].concat();
            Err(String::from_utf8_lossy(&said).trim().to_owned())
        }
    }

    /// OpenJPH's decode of `codestream`, of `channels` channels.
    fn decode(&self, codestream: &[u8], channels: usize) -> Result<Vec<u8>, String> {
        let input = self.dir.join("in.j2c");
        let output = self
            .dir
            .join(if channels == 1 { "out.pgm" } else { "out.ppm" });
        std::fs::write(&input, codestream).unwrap();
        let _ = std::fs::remove_file(&output);
        let (input, out) = (input.to_string_lossy(), output.to_string_lossy());
        Self::run(&self.expand, &["-i", &input, "-o", &out])?;
        Ok(read_pnm(&std::fs::read(&output).unwrap()).2)
    }

    /// OpenJPH's encode of `image`, of `channels` channels, with `options`.
    fn encode(
        &self,
        image: &[u8],
        (width, height, channels): (u32, u32, usize),
        options: &[&str],
    ) -> Result<Vec<u8>, String> {
        let input = self
            .dir
            .join(if channels == 1 { "in.pgm" } else { "in.ppm" });
        let output = self.dir.join("out.j2c");
        let magic = if channels == 1 { "P5" } else { "P6" };
        let mut file = format!("{magic}\n{width} {height}\n255\n").into_bytes();
        file.extend_from_slice(image);
        std::fs::write(&input, file).unwrap();
        let _ = std::fs::remove_file(&output);
        let (input, out) = (input.to_string_lossy(), output.to_string_lossy());
        let mut args = vec!["-i", &*input, "-o", &*out];
        args.extend(options);
        Self::run(&self.compress, &args)?;
        Ok(std::fs::read(&output).unwrap())
    }
}

impl Drop for OpenJph {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A binary PGM or PPM image of 8-bit samples: its width, height and
/// samples.
fn read_pnm(file: &[u8]) -> (u32, u32, Vec<u8>) {
    let channels = match &file[..2] {
        b"P5" => 1,
        b"P6" => 3,
        _ => panic!("neither a binary PGM nor a PPM image"),
    };
    let (mut fields, mut pos) = (Vec::new(), 2);
    while fields.len() < 3 {
        match file[pos] {
            b'#' => pos += file[pos..].iter().position(|&b| b == b'\n').unwrap(),
            b if b.is_ascii_whitespace() => pos += 1,
            _ => {
                let end = pos
                    + file[pos..]
                        .iter()
                        .position(|b| !b.is_ascii_digit())
                        .unwrap();
                let text = std::str::from_utf8(&file[pos..end]).unwrap();
                fields.push(text.parse::<u32>().unwrap());
                pos = end;
            }
        }
    }
    assert_eq!(fields[2], 255, "an 8-bit image");
    let samples = fields[0] as usize * fields[1] as usize * channels;
    (fields[0], fields[1], file[pos + 1..][..samples].to_vec())
}

/// An image of `channels` interleaved 8-bit channels: a ramp with a
/// little noise, noise, a few bright samples on black, or black.
fn image(width: u32, height: u32, channels: usize, kind: usize, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let mut px = Vec::with_capacity((width * height) as usize * channels);
    for y in 0..height {
        for x in 0..width {
            for c in 0..channels as u32 {
                let r = random();
                px.push(match kind {
                    0 => {
                        let ramp = (x * (3 + c) + y * (5 - c) + x * y / 7) * 255
                            / (8 * (width + height) + width * height / 7 + 1);
                        (ramp + r % 5).min(255) as u8
                    }
                    1 => r as u8,
                    2 if r % 50 == 0 => 255,
                    _ => 0,
                });
            }
        }
    }
    px
}

/// pnj2k's decode of `codestream` as `channels` interleaved 8-bit
/// channels, in strict mode.
fn decode(codestream: &[u8], channels: usize) -> Vec<u8> {
    let cs = Codestream::parse(codestream, Mode::Strict).expect("parses strictly");
    assert_eq!(cs.warnings(), &[], "no warnings");
    let format = if channels == 1 {
        PixelFormat::Gray8
    } else {
        PixelFormat::Rgb8
    };
    let request = DecodeRequest::new()
        .fixed_point(false)
        .components(0..channels as u16)
        .format(format);
    let decoded = Decoder::new().decode(&cs, codestream, &request);
    decoded.expect("decodes").as_u8().unwrap().to_vec()
}

/// The largest difference between two decodes.
fn worst(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len(), "decodes of one size");
    a.iter()
        .zip(b)
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0)
}

/// A change to an encode's parameters.
type Change = fn(EncodeParamsBuilder) -> EncodeParamsBuilder;

const SHAPES: [(u32, u32); 7] = [
    (1, 1),
    (2, 3),
    (17, 33),
    (64, 64),
    (127, 93),
    (256, 256),
    (300, 200),
];

#[test]
#[ignore = "needs OpenJPH: set PNJ2K_OPENJPH_DIR"]
fn openjph_decodes_what_pnj2k_encodes() {
    let openjph = OpenJph::new("decode");
    let ht = || EncodeParams::builder().block_style(BlockStyle::HT);
    let changes: [(&str, Change); 10] = [
        ("as it is", |p| p),
        ("blocks of 16", |p| p.code_blocks(16, 16)),
        ("blocks of 4 by 256", |p| p.code_blocks(4, 256)),
        ("vertically causal", |p| {
            p.block_style(BlockStyle::HT | BlockStyle::VERTICALLY_CAUSAL)
        }),
        ("RLCP", |p| p.progression(Progression::Rlcp)),
        ("RPCL", |p| p.progression(Progression::Rpcl)),
        ("PCRL", |p| p.progression(Progression::Pcrl)),
        ("CPRL", |p| p.progression(Progression::Cprl)),
        ("tiles", |p| p.tiles(Tiles::new(96, 80))),
        ("precincts", |p| p.precincts(&[(6, 6), (5, 5)])),
    ];
    let mut failures = Vec::new();
    let mut cases = 0;
    for (s, (width, height)) in SHAPES.into_iter().enumerate() {
        for channels in [1usize, 3] {
            for kind in 0..4 {
                let px = image(width, height, channels, kind, (s * 8 + kind) as u32);
                let stride = width as usize * channels;
                let source = ImageRef::new(&px, width, height, stride, channels as u8);
                let levels = (width.min(height).ilog2() as u8).min(5);
                // Every change on one shape, and the first on the rest.
                let changes = if (width, height) == (127, 93) {
                    &changes[..]
                } else {
                    &changes[..1]
                };
                for (name, change) in changes {
                    // Lossless, lossy at every pass, and lossy to a size.
                    let size = u64::from(width * height) * channels as u64 / 6 + 400;
                    for (lossless, layers) in [
                        (true, Layer::All),
                        (false, Layer::All),
                        (false, Layer::Bytes(size)),
                    ] {
                        let params = change(ht().levels(levels).reversible(lossless))
                            .layers(&[layers])
                            .build()
                            .unwrap();
                        let codestream = Encoder::new(params).encode(&source).unwrap();
                        let at = format!(
                            "{width}x{height}x{channels}, image {kind}, {name}, \
                             lossless {lossless}, {layers:?}"
                        );
                        cases += 1;
                        let ours = decode(&codestream, channels);
                        let theirs = match openjph.decode(&codestream, channels) {
                            Ok(theirs) => theirs,
                            Err(e) => {
                                failures.push(format!("{at}: OpenJPH: {e}"));
                                continue;
                            }
                        };
                        if lossless && (ours != px || theirs != px) {
                            failures.push(format!("{at}: not the image"));
                        } else if worst(&ours, &theirs) > 2 {
                            failures.push(format!("{at}: {} apart", worst(&ours, &theirs)));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {cases}:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
#[ignore = "needs OpenJPH: set PNJ2K_OPENJPH_DIR"]
fn pnj2k_decodes_what_openjph_encodes() {
    let openjph = OpenJph::new("encode");
    let changes: [(&str, &[&str]); 7] = [
        ("as it is", &[]),
        ("blocks of 16", &["-block_size", "{16,16}"]),
        ("blocks of 4 by 256", &["-block_size", "{4,256}"]),
        ("LRCP", &["-prog_order", "LRCP"]),
        ("RLCP", &["-prog_order", "RLCP"]),
        ("PCRL", &["-prog_order", "PCRL"]),
        ("tiles", &["-tile_size", "{96,80}"]),
    ];
    let mut failures = Vec::new();
    let mut cases = 0;
    for (s, (width, height)) in SHAPES.into_iter().enumerate() {
        for channels in [1usize, 3] {
            for kind in 0..4 {
                let px = image(width, height, channels, kind, (s * 8 + kind) as u32 + 100);
                let levels = (width.min(height).ilog2() as u8).min(5).to_string();
                let changes = if (width, height) == (127, 93) {
                    &changes[..]
                } else {
                    &changes[..1]
                };
                for (name, change) in changes {
                    for reversible in ["true", "false"] {
                        let mut options = vec!["-num_decomps", &*levels, "-reversible", reversible];
                        if channels == 3 {
                            options.extend(["-colour_trans", "true"]);
                        }
                        options.extend(*change);
                        let at = format!(
                            "{width}x{height}x{channels}, image {kind}, {name}, \
                             reversible {reversible}"
                        );
                        let shape = (width, height, channels);
                        // What its encoder does not take of an image this
                        // small is no decode to compare.
                        let Ok(codestream) = openjph.encode(&px, shape, &options) else {
                            continue;
                        };
                        cases += 1;
                        let theirs = openjph.decode(&codestream, channels).unwrap();
                        let ours = decode(&codestream, channels);
                        let apart = worst(&ours, &theirs);
                        if apart > if reversible == "true" { 0 } else { 2 } {
                            failures.push(format!("{at}: {apart} apart"));
                        }
                    }
                }
            }
        }
    }
    assert!(cases > 100, "{cases} encodes");
    assert!(
        failures.is_empty(),
        "{} of {cases}:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
