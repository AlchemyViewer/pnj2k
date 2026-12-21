//! `pnj2k decode`: a JPEG 2000 file to PNG, PGM, PPM or PAM.

use std::ffi::OsString;
use std::num::{NonZeroU16, NonZeroUsize};
use std::ops::Range;
use std::path::{Path, PathBuf};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, Mode,
    decode::{PixelFormat, Pixels, Plane, Reach, Samples, ScopedThreads},
    jp2::ChannelDefinition,
};

use crate::failure::{Failure, not_an_input, print_warnings, println, read_file, warn};
use crate::raster::{self, OutputFormat, Raster};

/// Arguments of `pnj2k decode`.
#[derive(clap::Args)]
pub(crate) struct DecodeArgs {
    /// The JPEG 2000 codestream or JP2 file.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// The image to write: .png, .pgm, .ppm, .pnm or .pam.
    #[arg(short, long, value_name = "OUTPUT")]
    output: PathBuf,
    /// Discard N resolution levels: each side is halved N times, rounding
    /// up.
    #[arg(long, value_name = "N", default_value_t = 0)]
    reduce: u8,
    /// Decode at most N quality layers, N at least 1; by default, all of
    /// them.
    #[arg(long, value_name = "N")]
    layers: Option<NonZeroU16>,
    /// Decode only components A to B, B excluded (0..3 is components 0, 1
    /// and 2), or component A alone.
    #[arg(long, value_name = "A..B", value_parser = parse_components)]
    components: Option<Range<u16>>,
    /// Bits per sample of the output, 8 or 16. By default, 16 where a
    /// component has more than 8 bits, and 8 otherwise.
    #[arg(long, value_name = "BITS", value_parser = parse_bits)]
    format: Option<u32>,
    /// Fail at the first departure from the standard, rather than working
    /// around it and reporting a warning.
    #[arg(long)]
    strict: bool,
    /// Run the irreversible (9/7) wavelet in 32-bit floating point for
    /// components of up to 8 bits, rather than 16-bit fixed point: slower,
    /// and within about a code value of it where the image decodes within
    /// its range (truncated or damaged data that decodes far outside it
    /// can saturate fixed point). A component whose data, as far
    /// as the file or the layers decoded go, is fine enough for fixed
    /// point's rounding to count (most finely quantised whole files), an
    /// image's alpha, a component no level of which is synthesised, and an
    /// image of 32 by 32 pixels or fewer as decoded run in floating point
    /// either way.
    #[arg(long)]
    floating_point: bool,
    /// Decode on N threads. By default, as many as the machine runs at
    /// once; the image is the same on any number.
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
    /// Convert a JP2 file's colours to sRGB, and its grey to sRGB's
    /// greyscale, as its colour specification says: sYCC, and restricted
    /// ICC profiles. Subsampled components are upsampled to the image's
    /// default size (T.800 I.5.3.1.1), the grid itself unless every
    /// component is subsampled; with --upsample, to the grid.
    #[arg(long, conflicts_with = "components")]
    srgb: bool,
    /// Upsample subsampled components to the image's size, so that they
    /// go to one image: each pixel takes the sample at or before it.
    #[arg(long)]
    upsample: bool,
    /// Where --upsample or --srgb upsamples a component, interpolate
    /// linearly between its samples rather than repeating them, each
    /// placed by its registration offset (CRG): a smoother picture, but
    /// not the one ITU-T T.803 Annex G's reference image of a subsampled
    /// file holds. A component a JP2 palette looks up holds indices and is
    /// repeated all the same.
    #[arg(long)]
    interpolate: bool,
}

/// Parses `A..B` or `A`.
fn parse_components(s: &str) -> Result<Range<u16>, String> {
    let number = |t: &str| {
        t.trim()
            .parse::<u16>()
            .map_err(|_| format!("{t:?} is not a component number"))
    };
    let range = if let Some((a, b)) = s.split_once("..") {
        number(a)?..number(b)?
    } else {
        let a = number(s)?;
        a..a.checked_add(1).ok_or("a component number too large")?
    };
    if range.is_empty() {
        return Err(format!("{s:?} names no components"));
    }
    Ok(range)
}

/// Parses 8 or 16.
fn parse_bits(s: &str) -> Result<u32, String> {
    match s {
        "8" => Ok(8),
        "16" => Ok(16),
        _ => Err("bits per sample are 8 or 16".to_owned()),
    }
}

/// Runs `pnj2k decode`.
pub(crate) fn run(args: &DecodeArgs) -> Result<(), Failure> {
    let format = OutputFormat::from_path(&args.output)?;
    not_an_input([args.input.as_path()], &args.output)?;
    let data = read_file(&args.input)?;
    let mode = if args.strict {
        Mode::Strict
    } else {
        Mode::Lenient
    };
    let cs = Codestream::parse(&data, mode)
        .map_err(|e| Failure::codec(&args.input, "cannot parse", &e))?;
    let threads = args
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let executor = ScopedThreads::new(threads);
    let mut req = DecodeRequest::new()
        .reduce(args.reduce)
        .fixed_point(!args.floating_point)
        .srgb(args.srgb)
        .upsample(args.upsample)
        .interpolate(args.interpolate);
    if threads > 1 {
        req = req.parallel_in(&executor);
    }
    if let Some(layers) = args.layers {
        req = req.layers(layers.get());
    }
    if let Some(range) = &args.components {
        req = req.components(range.clone());
    }
    let upsampled = args.srgb || args.upsample;
    if !args.srgb && one_image_per_component(&cs, args.components.clone(), args.reduce, upsampled) {
        decode_planes(args, format, &cs, &data, &req)
    } else {
        decode_pixels(args, format, &cs, &data, req)
    }
}

/// Whether the components asked for go one per image: where they are
/// more than four, or, unless they are `upsampled`, differ in size, which
/// interleaved pixels cannot hold. Components a request does not fit go
/// to the decode, which says why.
fn one_image_per_component(
    cs: &Codestream,
    range: Option<Range<u16>>,
    reduce: u8,
    upsampled: bool,
) -> bool {
    let all = cs.components();
    let range = range.unwrap_or(0..u16::try_from(all.len()).unwrap_or(u16::MAX));
    let Some(chosen) = all.get(usize::from(range.start)..usize::from(range.end)) else {
        return false;
    };
    if chosen.len() > 4 {
        return true;
    }
    if reduce > 32 || upsampled {
        return false;
    }
    let info = cs.info();
    let size = |dx: u8, dy: u8| {
        let side = |offset: u32, len: u32, d: u8| {
            let d = u64::from(d.max(1)) << reduce;
            let (start, end) = (u64::from(offset), u64::from(offset) + u64::from(len));
            end.div_ceil(d) - start.div_ceil(d)
        };
        (
            side(info.x_offset, info.width, dx),
            side(info.y_offset, info.height, dy),
        )
    };
    chosen
        .iter()
        .any(|c| size(c.dx, c.dy) != size(chosen[0].dx, chosen[0].dy))
}

/// Decodes into one image of interleaved pixels.
fn decode_pixels(
    args: &DecodeArgs,
    format: OutputFormat,
    cs: &Codestream,
    data: &[u8],
    req: DecodeRequest<'_>,
) -> Result<(), Failure> {
    let shape = cs
        .decoded_shape(&req)
        .map_err(|e| Failure::codec(&args.input, "cannot decode", &e))?;
    let channels = shape.format.channels();
    format.check(&args.output, channels)?;
    let req = match args
        .format
        .and_then(|bits| PixelFormat::from_channels(channels, bits))
    {
        Some(forced) => req.format(forced),
        None => req,
    };
    let image = Decoder::new()
        .decode(cs, data, &req)
        .map_err(|e| Failure::codec(&args.input, "cannot decode", &e))?;
    print_warnings(&args.input, image.warnings());
    if let Some(channel) = premultiplied(cs, args.components.is_some(), channels) {
        warn(
            &args.input,
            format_args!(
                "channel {channel} is premultiplied opacity (cdef), written as the file holds \
                 it to an alpha that is not premultiplied"
            ),
        );
    }
    let samples = match image.pixels() {
        Pixels::U8(v) => raster::Samples::U8(v),
        Pixels::U16(v) => raster::Samples::U16(v),
        _ => {
            return Err(Failure::failed(
                &args.input,
                "cannot decode",
                "a sample width this tool does not write",
            ));
        }
    };
    let out = Raster {
        width: image.width(),
        height: image.height(),
        channels,
        samples,
    };
    raster::write(&args.output, format, &out)?;
    println(format_args!(
        "wrote {}: {}x{}, {}, {} bits per sample{}",
        args.output.display(),
        out.width,
        out.height,
        channel_names(channels),
        out.bits(),
        partial(cs, image.reach(), args.reduce)
    ))
}

/// The JP2 channel whose premultiplied opacity a decode to pixels of
/// `channels` writes as an image's alpha, which PNG and PAM hold straight:
/// where the file defines one (T.800 Table I.16) and the pixels have an
/// alpha, and the decode is of the file's channels, not of `components`
/// named, which turns its channel definitions off.
fn premultiplied(cs: &Codestream, components: bool, channels: usize) -> Option<u16> {
    if components || !matches!(channels, 2 | 4) {
        return None;
    }
    cs.jp2_header()?
        .channels
        .iter()
        .find(|d| d.kind == ChannelDefinition::PREMULTIPLIED_OPACITY)
        .map(|d| d.channel)
}

/// Decodes into one grey image per component, `out-0.png` and on, numbered
/// by component.
fn decode_planes(
    args: &DecodeArgs,
    format: OutputFormat,
    cs: &Codestream,
    data: &[u8],
    req: &DecodeRequest<'_>,
) -> Result<(), Failure> {
    format.check(&args.output, 1)?;
    let planes = Decoder::new()
        .decode_planes(cs, data, req)
        .map_err(|e| Failure::codec(&args.input, "cannot decode", &e))?;
    print_warnings(&args.input, planes.warnings());
    let first = args.components.as_ref().map_or(0, |r| r.start);
    // No image is written where any would replace the input.
    for index in (u32::from(first)..).take(planes.planes().len()) {
        not_an_input([args.input.as_path()], &numbered(&args.output, index))?;
    }
    // Every image is written before any is reported: a reader of standard
    // output that has gone ends the reports, not the images.
    let mut reports = Vec::new();
    let written = planes
        .planes()
        .iter()
        .zip(u32::from(first)..)
        .try_for_each(|(plane, index)| {
            let bits = args
                .format
                .unwrap_or(if plane.precision() > 8 { 16 } else { 8 });
            let path = numbered(&args.output, index);
            let samples = grey(plane, bits)
                .map_err(|why| Failure::failed(&args.input, "cannot decode", why))?;
            let out = Raster {
                width: plane.width(),
                height: plane.height(),
                channels: 1,
                samples: match &samples {
                    Grey::U8(v) => raster::Samples::U8(v),
                    Grey::U16(v) => raster::Samples::U16(v),
                },
            };
            raster::write(&path, format, &out)?;
            reports.push(format!(
                "wrote {}: component {index}, {}x{}, grey, {bits} bits per sample",
                path.display(),
                out.width,
                out.height
            ));
            Ok(())
        });
    // The images written are reported even where a later one failed, and
    // that failure outranks a reader that has gone.
    let reported = reports.iter().try_for_each(println);
    written?;
    reported?;
    let note = partial(cs, planes.reach(), args.reduce);
    if !note.is_empty() {
        println(format_args!("{}{note}", args.input.display()))?;
    }
    Ok(())
}

/// A component's samples scaled to 8 or 16 bits.
enum Grey {
    U8(Vec<u8>),
    U16(Vec<u16>),
}

/// Scales `plane`'s samples to unsigned `bits`-bit samples, signed ones
/// offset by half their range, with rounding.
fn grey(plane: &Plane, bits: u32) -> Result<Grey, &'static str> {
    let (precision, signed) = (plane.precision(), plane.signed());
    let scaled: Vec<u32> = match plane.samples() {
        Samples::I32(v) => v
            .iter()
            .map(|&s| scale(i64::from(s), precision, signed, bits))
            .collect(),
        Samples::I64(v) => v
            .iter()
            .map(|&s| scale(s, precision, signed, bits))
            .collect(),
        _ => return Err("samples of a kind this tool does not write"),
    };
    Ok(if bits == 8 {
        Grey::U8(scaled.into_iter().map(|s| s as u8).collect())
    } else {
        Grey::U16(scaled.into_iter().map(|s| s as u16).collect())
    })
}

/// Sample `v` of a component of `precision` bits as an unsigned `bits`-bit
/// sample, scaled with rounding.
fn scale(v: i64, precision: u8, signed: bool, bits: u32) -> u32 {
    let p = u32::from(precision).clamp(1, 62);
    let u = if signed {
        v.saturating_add(1 << (p - 1))
    } else {
        v
    };
    let max_in = (1u64 << p) - 1;
    let u = (u.max(0) as u64).min(max_in);
    if p == bits {
        return u as u32;
    }
    let max_out = (1u64 << bits) - 1;
    ((u128::from(u) * u128::from(max_out) + u128::from(max_in / 2)) / u128::from(max_in)) as u32
}

/// `path` with `-index` before its extension.
fn numbered(path: &Path, index: u32) -> PathBuf {
    let mut name = path.file_stem().map(OsString::from).unwrap_or_default();
    name.push(format!("-{index}"));
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}

fn channel_names(channels: usize) -> &'static str {
    match channels {
        1 => "grey",
        2 => "grey and alpha",
        3 => "RGB",
        _ => "RGBA",
    }
}

/// A note of how many layers the data held at the size decoded, where it
/// did not hold them all.
fn partial(cs: &Codestream, reach: &Reach, reduce: u8) -> String {
    if reach.is_complete() {
        return String::new();
    }
    match reach.layers(reduce) {
        Some(held) => format!(
            "; the data held {held} of {} layers at this size",
            cs.info().layers
        ),
        None => "; the data is incomplete".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_parse() {
        assert_eq!(parse_components("0..3"), Ok(0..3));
        assert_eq!(parse_components("2"), Ok(2..3));
        parse_components("3..3").unwrap_err();
        parse_components("a..b").unwrap_err();
        parse_components("65535").unwrap_err();
    }

    #[test]
    fn samples_scale_with_rounding() {
        assert_eq!(scale(255, 8, false, 8), 255);
        assert_eq!(scale(255, 8, false, 16), 65535);
        assert_eq!(scale(1, 1, false, 8), 255);
        assert_eq!(scale(-128, 8, true, 8), 0);
        assert_eq!(scale(127, 8, true, 8), 255);
        assert_eq!(scale(4095, 12, false, 8), 255);
        assert_eq!(scale(2048, 12, false, 8), 128);
        assert_eq!(scale(i64::MAX, 38, false, 16), 65535);
        assert_eq!(scale(-5, 8, false, 8), 0);
    }

    #[test]
    fn numbered_paths_keep_their_extension() {
        assert_eq!(
            numbered(Path::new("dir/out.png"), 3),
            Path::new("dir/out-3.png")
        );
        assert_eq!(numbered(Path::new("out"), 0), Path::new("out-0"));
    }

    /// No damage to a codestream makes the choice of output, or the
    /// scaling of planes, panic.
    #[test]
    fn damaged_codestreams_decode_or_fail() {
        for channels in [3u8, 5] {
            let pixels: Vec<u8> = (0..16 * 12 * usize::from(channels))
                .map(|i| (i * 5 % 253) as u8)
                .collect();
            let image = pnj2k::ImageRef::new(&pixels, 16, 12, 16 * usize::from(channels), channels);
            let params = pnj2k::EncodeParams::second_life()
                .into_builder()
                .content(pnj2k::encode::Content::Data)
                .build()
                .unwrap();
            let base = pnj2k::Encoder::new(params).encode(&image).unwrap();
            for i in 0..base.len() {
                for v in [0x00, 0x01, 0xFF] {
                    let mut d = base.clone();
                    d[i] = v;
                    let Ok(cs) = Codestream::parse(&d, Mode::Lenient) else {
                        continue;
                    };
                    for reduce in [0, 1, 6, 40] {
                        let req = DecodeRequest::new().reduce(reduce);
                        if one_image_per_component(&cs, None, reduce, false) {
                            if let Ok(planes) = Decoder::new().decode_planes(&cs, &d, &req) {
                                for plane in planes.planes() {
                                    let _ = grey(plane, 8);
                                    let _ = grey(plane, 16);
                                }
                            }
                        } else {
                            let _ = cs.decoded_shape(&req);
                        }
                        let _ = one_image_per_component(&cs, Some(1..9), reduce, false);
                    }
                }
            }
        }
    }
}
