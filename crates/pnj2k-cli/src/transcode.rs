//! `pnj2k transcode`: a Part 1 codestream to an HTJ2K one, without decoding
//! to pixels.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Instant;

use pnj2k::decode::{Planes, Samples};
use pnj2k::transcode::{Layers, ScopedThreads, TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

use crate::failure::{Failure, println, read_file, write_file};

/// Which quality layers the output has.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum LayersArg {
    /// One layer, each code-block's passes in its first packet.
    One,
    /// The input's layers and packets, one HT set a code-block, as T.814
    /// 8.8 transcodes: a layer before a code-block's last cleanup pass
    /// holds none of it.
    Kept,
    /// The input's layers, each decoding to what the input's does: as
    /// many HT sets to a code-block as its layers take, in more bytes.
    Exact,
}

/// Arguments of `pnj2k transcode`.
#[derive(clap::Args)]
pub(crate) struct TranscodeArgs {
    /// The Part 1 codestream: a whole one, or a prefix, of which the
    /// layers it holds whole are kept.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// The HTJ2K codestream to write.
    #[arg(short, long, value_name = "OUTPUT")]
    output: PathBuf,
    /// Which quality layers to write.
    #[arg(long, value_enum, default_value = "one")]
    layers: LayersArg,
    /// Hold the HT magnitudes to the bound B (8 to 74) a decoder claims,
    /// dropping as few of each code-block's last passes as that takes.
    #[arg(long, value_name = "B")]
    magnitude_bound: Option<u8>,
    /// Decode the input and the output, and check that they give the same
    /// samples.
    #[arg(long)]
    check: bool,
    /// Transcode on N threads. By default, as many as the machine runs at
    /// once; the output is the same on any number.
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
}

/// Runs `pnj2k transcode`.
pub(crate) fn run(args: &TranscodeArgs) -> Result<(), Failure> {
    let data = read_file(&args.input)?;
    let cs = Codestream::parse(&data, Mode::Lenient)
        .map_err(|e| Failure::codec(&args.input, "cannot parse", &e))?;
    let layers = match args.layers {
        LayersArg::One => Layers::One,
        LayersArg::Kept => Layers::Kept,
        LayersArg::Exact => Layers::Exact,
    };
    let params = TranscodeParams::new()
        .layers(layers)
        .magnitude_bound(args.magnitude_bound);
    // On every core unless told, as a decode and an encode are: the
    // transcoder takes no more of them than the code-blocks have work for.
    let threads = args
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let executor = ScopedThreads::new(threads);
    let mut out = Vec::new();
    let start = Instant::now();
    let report = Transcoder::new(params)
        .on(&executor)
        .transcode_into(&cs, &data, &mut out)
        .map_err(|e| Failure::codec(&args.input, "cannot transcode", &e))?;
    let elapsed = start.elapsed();
    write_file(&args.output, &out)?;
    let declared = cs.info().layers;
    let held = if report.layers_held < declared {
        format!(
            ", from the {} of {declared} the input holds whole",
            report.layers_held
        )
    } else {
        String::new()
    };
    println(format!(
        "{} bytes to {} ({:.1}%), {} layer{}{held}, magnitude bound {} (T.814 8.7.3), \
         in {:.1} ms",
        data.len(),
        out.len(),
        100.0 * out.len() as f64 / data.len() as f64,
        report.layers,
        if report.layers == 1 { "" } else { "s" },
        report.magnitude_bound,
        elapsed.as_secs_f64() * 1000.0,
    ))?;
    if report.passes_dropped > 0 {
        println(format!(
            "{} coding passes dropped from {} code-blocks to keep to the bound",
            report.passes_dropped, report.code_blocks_dropping
        ))?;
    }
    if args.check {
        let before = planes(&cs, &data, report.layers_held)
            .map_err(|e| Failure::codec(&args.input, "cannot decode", &e))?;
        let ht = Codestream::parse(&out, Mode::Strict)
            .map_err(|e| Failure::codec(&args.output, "cannot parse", &e))?;
        let after = planes(&ht, &out, report.layers)
            .map_err(|e| Failure::codec(&args.output, "cannot decode", &e))?;
        let same = before
            .planes()
            .iter()
            .zip(after.planes())
            .all(|(a, b)| same_samples(a.samples(), b.samples()));
        if same {
            println("check: the output decodes to the input's samples")?;
        } else if report.passes_dropped > 0 {
            println("check: the samples differ where passes were dropped")?;
        } else {
            return Err(Failure::failed(
                &args.output,
                "check",
                "the output does not decode to the input's samples",
            ));
        }
    }
    Ok(())
}

/// Every component of `layers` layers, unrounded.
fn planes(cs: &Codestream, data: &[u8], layers: u16) -> Result<Planes, pnj2k::Error> {
    let req = DecodeRequest::new().layers(layers).float_planes(true);
    Decoder::new().decode_planes(cs, data, &req)
}

/// Whether two planes hold the same samples, bit for bit.
fn same_samples(a: &Samples, b: &Samples) -> bool {
    match (a, b) {
        (Samples::F32(a), Samples::F32(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::F64(a), Samples::F64(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::I32(a), Samples::I32(b)) => a == b,
        (Samples::I64(a), Samples::I64(b)) => a == b,
        _ => false,
    }
}
