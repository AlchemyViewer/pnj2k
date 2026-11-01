//! `pnj2k encode`: a PNG or PNM image to a JPEG 2000 codestream.

use std::path::{Path, PathBuf};

use pnj2k::{Codestream, Content, EncodeParams, Encoder, ImageRef, Mode, Weighting};

use crate::failure::{Failure, read_file, write_file};
use crate::layers::layer_ends;
use crate::raster::{self, Image8};

/// The most samples per side the encoder takes.
const MAX_SIDE: u32 = 32768;

/// The longest comment a COM marker segment holds, in bytes.
const MAX_COMMENT: usize = 65531;

/// Arguments of `pnj2k encode`.
#[derive(clap::Args)]
pub(crate) struct EncodeArgs {
    /// The image to encode: PNG, binary PGM, binary PPM or PAM, of 8 bits
    /// per sample.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// The codestream to write, such as out.j2c.
    #[arg(short, long, value_name = "OUTPUT")]
    output: PathBuf,
    /// Code losslessly: the 5/3 wavelet, the reversible colour transform,
    /// and a last layer that holds every pass.
    #[arg(long)]
    lossless: bool,
    /// The last lossy layer's size as a fraction of the raw image's bytes,
    /// above 0 and at most 1. Second Life's is 0.125.
    #[arg(long, value_name = "F", value_parser = parse_rate)]
    rate: Option<f64>,
    /// What the image holds: colour, data (channels of numbers, such as
    /// masks; no colour transform) or normal (a normal map: coded as data,
    /// its vectors renormalised when resized).
    #[arg(long, value_enum, default_value_t = ContentArg::Colour)]
    content: ContentArg,
    /// How the error of each subband is weighted: near (contrast
    /// sensitivity for texels seen close up, the default), chroma (chroma
    /// weighted down), off, or distance=N (contrast sensitivity at N
    /// texels per degree).
    #[arg(long, value_name = "WEIGHTING", value_parser = parse_weighting)]
    weighting: Option<Weighting>,
    /// Fill every layer to its size, rather than stopping where
    /// differences stop being visible.
    #[arg(long, conflicts_with = "quality_cap")]
    no_quality_cap: bool,
    /// Stop adding passes once the mean squared error per sample, in 8-bit
    /// code values, falls to MSE. By default the encoder's own cap, where
    /// differences stop being visible.
    #[arg(long, value_name = "MSE", value_parser = parse_quality_cap)]
    quality_cap: Option<f64>,
    /// Resize the image to W by H before coding.
    #[arg(long, value_name = "WxH", value_parser = parse_size)]
    resize: Option<(u32, u32)>,
    /// Carry TEXT in a comment marker segment.
    #[arg(long, value_name = "TEXT", value_parser = parse_comment)]
    comment: Option<String>,
    /// Fill the colour of fully transparent pixels smoothly from their
    /// neighbours before coding: smaller, and no halos where the texture
    /// is filtered, but it changes pixels an opaque use would show.
    #[arg(long)]
    fill_transparent: bool,
    /// Write every packet's length in the tile-part header (PLT).
    #[arg(long)]
    packet_lengths: bool,
}

/// What the image holds.
#[derive(Clone, Copy, clap::ValueEnum)]
enum ContentArg {
    /// Colour: any ordinary image.
    #[value(alias = "color")]
    Colour,
    /// Data packed into channels.
    Data,
    /// A normal map.
    Normal,
}

/// Parses a rate above 0 and at most 1.
fn parse_rate(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(r) if r > 0.0 && r <= 1.0 => Ok(r),
        _ => Err("the rate is a number above 0 and at most 1".to_owned()),
    }
}

/// Parses a quality cap: a finite mean squared error above 0.
fn parse_quality_cap(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(c) if c > 0.0 && c.is_finite() => Ok(c),
        _ => Err("the quality cap is a finite number above 0".to_owned()),
    }
}

/// Parses `near`, `chroma`, `off` or `distance=N`.
fn parse_weighting(s: &str) -> Result<Weighting, String> {
    match s {
        "near" => Ok(Weighting::NEAR),
        "chroma" => Ok(Weighting::Chroma),
        "off" => Ok(Weighting::Off),
        _ => match s.strip_prefix("distance=").map(str::parse::<f32>) {
            Some(Ok(d)) if d > 0.0 && d.is_finite() => Ok(Weighting::Distance(d)),
            Some(_) => {
                Err("the distance is a finite number of texels per degree above 0".to_owned())
            }
            None => Err("the weighting is near, chroma, off or distance=N".to_owned()),
        },
    }
}

/// Parses `WxH`, each side 1 to 32768.
fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let bad = || format!("the size is WxH, each side 1 to {MAX_SIDE}");
    let (w, h) = s.split_once(['x', 'X']).ok_or_else(bad)?;
    let side = |t: &str| match t.parse::<u32>() {
        Ok(n) if (1..=MAX_SIDE).contains(&n) => Ok(n),
        _ => Err(bad()),
    };
    Ok((side(w)?, side(h)?))
}

/// Takes a comment no longer than a COM marker segment holds.
fn parse_comment(s: &str) -> Result<String, String> {
    if s.len() > MAX_COMMENT {
        return Err(format!("a comment holds at most {MAX_COMMENT} bytes"));
    }
    Ok(s.to_owned())
}

/// The encode's parameters: Second Life's upload profile, with what the
/// arguments change.
fn params(args: &EncodeArgs) -> EncodeParams {
    let mut p = EncodeParams::second_life()
        .reversible(args.lossless)
        .content(match args.content {
            ContentArg::Colour => Content::Colour,
            ContentArg::Data => Content::Data,
            ContentArg::Normal => Content::Normal,
        })
        .fill_transparent(args.fill_transparent)
        .packet_lengths(args.packet_lengths);
    if let Some(rate) = args.rate {
        p = p.rate(rate);
    }
    if let Some(weighting) = args.weighting {
        p = p.weighting(weighting);
    }
    if args.no_quality_cap {
        p = p.quality_cap(None);
    } else if let Some(cap) = args.quality_cap {
        p = p.quality_cap(Some(cap));
    }
    if let Some((w, h)) = args.resize {
        p = p.resize(w, h);
    }
    if let Some(comment) = &args.comment {
        p = p.comment(comment);
    }
    p
}

/// Fails where `path` names a JP2 file, which the encoder does not write.
fn check_output(path: &Path) -> Result<(), Failure> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(ext.as_deref(), Some("jp2" | "jpx" | "jpf" | "jph")) {
        return Err(Failure::usage(format!(
            "{}: pnj2k writes raw codestreams, not JP2 files; use .j2c or .j2k",
            path.display()
        )));
    }
    Ok(())
}

/// Runs `pnj2k encode`.
pub(crate) fn run(args: &EncodeArgs) -> Result<(), Failure> {
    check_output(&args.output)?;
    let data = read_file(&args.input)?;
    let image = raster::read(&args.input, &data)?;
    let stride = image.width as usize * usize::from(image.channels);
    let input = ImageRef::new(
        &image.samples,
        image.width,
        image.height,
        stride,
        image.channels,
    );
    let bytes = Encoder::new(params(args))
        .encode(&input)
        .map_err(|e| Failure::failed(&args.input, "cannot encode", e))?;
    write_file(&args.output, &bytes)?;
    print!("{}", summary(args, &image, &bytes)?);
    Ok(())
}

/// What the encode read and wrote, from the codestream itself.
fn summary(args: &EncodeArgs, image: &Image8, bytes: &[u8]) -> Result<String, Failure> {
    let cs = Codestream::parse(bytes, Mode::Strict)
        .map_err(|e| Failure::failed(&args.output, "cannot parse what was written", e))?;
    let info = cs.info();
    let mut out = format!(
        "read {}: {}x{}, {}, {} channels\n",
        args.input.display(),
        image.width,
        image.height,
        image.format,
        image.channels
    );
    out += &format!(
        "wrote {}: {} bytes, {}x{}, {} components, {} wavelet{}\n",
        args.output.display(),
        bytes.len(),
        info.width,
        info.height,
        info.components,
        if info.reversible { "5/3" } else { "9/7" },
        if info.colour_transform {
            ", colour transform"
        } else {
            ""
        }
    );
    let mut rows = Vec::new();
    let mut last = 0;
    for (k, end) in layer_ends(bytes).into_iter().enumerate() {
        rows.push([
            (k + 1).to_string(),
            end.to_string(),
            (end - last).to_string(),
        ]);
        last = end;
    }
    let header = ["layer", "end", "bytes"];
    let width = |col: usize| {
        rows.iter()
            .map(|r| r[col].len())
            .chain([header[col].len()])
            .max()
            .unwrap_or(0)
    };
    let (w0, w1, w2) = (width(0), width(1), width(2));
    out += &format!(
        "  {:<w0$}  {:>w1$}  {:>w2$}\n",
        header[0], header[1], header[2]
    );
    for [layer, end, size] in &rows {
        out += &format!("  {layer:<w0$}  {end:>w1$}  {size:>w2$}\n");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_parse() {
        assert_eq!(parse_size("512x256"), Ok((512, 256)));
        assert!(parse_size("0x1").is_err());
        assert!(parse_size("40000x1").is_err());
        assert!(parse_size("512").is_err());
        assert_eq!(parse_rate("0.5"), Ok(0.5));
        for bad in ["0", "-1", "1.5", "NaN", "inf"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_weighting("near"), Ok(Weighting::NEAR));
        assert_eq!(
            parse_weighting("distance=30"),
            Ok(Weighting::Distance(30.0))
        );
        assert!(parse_weighting("distance=-1").is_err());
        assert!(parse_weighting("far").is_err());
        assert!(parse_quality_cap("NaN").is_err());
        assert!(parse_comment(&"x".repeat(MAX_COMMENT + 1)).is_err());
    }
}
