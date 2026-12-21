//! `pnj2k transcode`: a Part 1 codestream to an HTJ2K one, or a JP2 file
//! to a JPH file, without decoding to pixels.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Instant;

use pnj2k::decode::{Planes, Samples};
use pnj2k::transcode::{Layers, Repairs, ScopedThreads, TranscodeParams, Transcoded, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

use crate::failure::{Failure, not_an_input, print_warnings, println, read_file, write_file};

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
    /// many HT sets to a code-block as its layers take, in more bytes. A
    /// layer that ends inside a codeword segment cut short may not, and
    /// the transcode counts the code-blocks where it does not.
    Exact,
}

/// Arguments of `pnj2k transcode`.
#[derive(clap::Args)]
pub(crate) struct TranscodeArgs {
    /// The Part 1 codestream or JP2 file: a whole one, or a prefix, of
    /// which the layers it holds whole are kept.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// The HTJ2K codestream (.jhc) to write, or the JPH file (.jph) of a
    /// JP2 file's.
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
    /// components and samples: the output strictly, so that it is checked
    /// to conform too, or, where the transcode carried a flaw of the input
    /// into it, leniently, as the input is.
    #[arg(long)]
    check: bool,
    /// Fail at the first departure from the standard, rather than working
    /// around it and repairing it, or carrying it, and reporting a warning:
    /// the input is parsed in strict mode, and the transcode refuses what a
    /// strict decode refuses.
    #[arg(long)]
    strict: bool,
    /// Transcode on N threads. By default, as many as the machine runs at
    /// once; the output is the same on any number.
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
}

/// Runs `pnj2k transcode`.
pub(crate) fn run(args: &TranscodeArgs) -> Result<(), Failure> {
    not_an_input([args.input.as_path()], &args.output)?;
    let data = read_file(&args.input)?;
    // A codestream parsed strictly is transcoded strictly, as a decode of
    // it is.
    let mode = if args.strict {
        Mode::Strict
    } else {
        Mode::Lenient
    };
    let cs = Codestream::parse(&data, mode)
        .map_err(|e| Failure::codec(&args.input, "cannot parse", &e))?;
    // What the parse worked around, as a decode prints it: a prefix's end
    // among it, of which the transcoder keeps the layers held whole, and
    // anything else, which it repairs or carries. A strict parse works
    // around nothing.
    print_warnings(&args.input, cs.warnings());
    check_extension(&args.output, cs.jp2_header().is_some())?;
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
    let start = Instant::now();
    let Transcoded {
        bytes: out, report, ..
    } = Transcoder::new(params)
        .parallel_in(&executor)
        .transcode(&cs, &data)
        .map_err(|e| Failure::codec(&args.input, "cannot transcode", &e))?;
    let elapsed = start.elapsed();
    // What a decode works around beyond the parse: the tiles' packets,
    // colour transforms and code-blocks.
    let parsed = cs.warnings().len().min(report.warnings.len());
    print_warnings(&args.input, &report.warnings[parsed..]);
    write_file(&args.output, &out)?;
    let declared = cs.info().layers;
    // An HTJ2K input is written as it is, the layers it holds in part
    // among them.
    let passed = report.repairs.contains(Repairs::PASSED_THROUGH);
    let held = if passed && report.layers_held < report.layers {
        format!(", of which the input holds {} whole", report.layers_held)
    } else if !passed && report.layers_held < declared {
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
    let (repaired, carried) = repairs(report.repairs);
    if !repaired.is_empty() {
        println(format!("repaired: {}", repaired.join(", ")))?;
    }
    if !carried.is_empty() {
        println(format!(
            "carried: {}, which a strict decode of the output refuses",
            carried.join(", ")
        ))?;
    }
    if report.code_blocks_inexact > 0 {
        println(format!(
            "{} code-blocks decode otherwise than the input's in a layer before the last, \
             which ends inside a codeword segment cut short and takes the HT set a later \
             layer refines; the full quality is the input's",
            report.code_blocks_inexact
        ))?;
    }
    if args.check {
        // Of the input, the layers the output was made of: those it held
        // whole, or every one of an input passed through.
        let of = if passed {
            report.layers
        } else {
            report.layers_held
        };
        let before =
            planes(&cs, &data, of).map_err(|e| Failure::codec(&args.input, "cannot decode", &e))?;
        let mode = if report.repairs.carried() {
            Mode::Lenient
        } else {
            Mode::Strict
        };
        let ht = Codestream::parse(&out, mode)
            .map_err(|e| Failure::codec(&args.output, "cannot parse", &e))?;
        let after = planes(&ht, &out, report.layers)
            .map_err(|e| Failure::codec(&args.output, "cannot decode", &e))?;
        if same_planes(&before, &after) {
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

/// What a transcode repaired, and what it carried, by name.
fn repairs(r: Repairs) -> (Vec<&'static str>, Vec<&'static str>) {
    let repaired = [
        (Repairs::HEADERS, "marker segments"),
        (Repairs::MISSING_TILES, "missing tiles"),
        (Repairs::PACKETS, "packets"),
        (Repairs::CODE_BLOCKS, "code-blocks"),
        (
            Repairs::COLOUR_TRANSFORM,
            "a colour transform a decode skips",
        ),
        (Repairs::BOXES, "JP2 boxes"),
        (Repairs::REGION_SHIFT, "a region shift past 37"),
        (
            Repairs::PROGRESSION_SAMPLING,
            "a progression over sampling it does not allow",
        ),
        (
            Repairs::PROGRESSION_VOLUMES,
            "progression changes past the limits",
        ),
    ];
    let carried = [
        (
            Repairs::COLOUR_TRANSFORM_DEPTH,
            "a colour transform over other bit depths",
        ),
        (
            Repairs::PASSED_THROUGH,
            "an HTJ2K input passed through as it is",
        ),
        (
            Repairs::BOXES_LEFT_OUT,
            "what a JPH file cannot say of the JP2 header",
        ),
        (
            Repairs::BACKGROUND_BITS,
            "background bits past Mb where cutting them leaves what HT cannot code",
        ),
    ];
    let named = |list: &[(Repairs, &'static str)]| {
        list.iter()
            .filter(|(f, _)| r.contains(*f))
            .map(|&(_, name)| name)
            .collect()
    };
    (named(&repaired), named(&carried))
}

/// Fails where the output's extension names another kind of file than the
/// transcode writes: a JPH file for a JP2 file (`jp2`), else an HTJ2K
/// codestream. Any other extension, or none, is the caller's choice.
fn check_extension(output: &Path, jp2: bool) -> Result<(), Failure> {
    let ext = output
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let codestream = matches!(ext.as_deref(), Some("j2c" | "j2k" | "jhc" | "jpc"));
    let file = matches!(ext.as_deref(), Some("jp2" | "jph" | "jpx" | "jpf"));
    if jp2 && (codestream || file && ext.as_deref() != Some("jph")) {
        return Err(Failure::usage(format!(
            "{}: a JP2 file transcodes to a JPH file; name it .jph",
            output.display()
        )));
    }
    if !jp2 && file {
        return Err(Failure::usage(format!(
            "{}: a codestream transcodes to an HTJ2K codestream; name it .jhc",
            output.display()
        )));
    }
    Ok(())
}

/// Every component of `layers` layers, unrounded.
fn planes(cs: &Codestream, data: &[u8], layers: u16) -> Result<Planes, pnj2k::Error> {
    let req = DecodeRequest::new().layers(layers).float_planes(true);
    Decoder::new().decode_planes(cs, data, &req)
}

/// Whether two decodes give as many planes, each with the same samples,
/// bit for bit.
fn same_planes(a: &Planes, b: &Planes) -> bool {
    a.planes().len() == b.planes().len()
        && a.planes()
            .iter()
            .zip(b.planes())
            .all(|(a, b)| same_samples(a.samples(), b.samples()))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A decode of fewer planes is not the same as one of more, whose first
    /// planes it matches.
    #[test]
    fn planes_compare_by_count_too() {
        let pixels: Vec<u8> = (0..24 * 16 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let image = pnj2k::ImageRef::new(&pixels, 24, 16, 24 * 3, 3);
        let data = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
            .encode(&image)
            .unwrap();
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let all = planes(&cs, &data, 1).unwrap();
        let req = DecodeRequest::new().float_planes(true).components(0..1);
        let first = Decoder::new().decode_planes(&cs, &data, &req).unwrap();
        assert_eq!((all.planes().len(), first.planes().len()), (3, 1));
        assert!(same_samples(
            all.planes()[0].samples(),
            first.planes()[0].samples()
        ));
        assert!(same_planes(&all, &all));
        assert!(!same_planes(&all, &first));
        assert!(!same_planes(&first, &all));
    }
}
