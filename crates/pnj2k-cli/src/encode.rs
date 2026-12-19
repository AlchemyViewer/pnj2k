//! `pnj2k encode`: a PNG, PNM or PGX image to a JPEG 2000 codestream or
//! JP2 file, with Part 1's defaults or Second Life's upload profile.

use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use pnj2k::{
    Codestream, EncodeParams, Encoder, ImageRef, Mode, Progression,
    encode::{
        BlockStyle, ComponentRef, ComponentSamples, Components, Content, HtSets, ImageRef16, Layer,
        Markers, Profile, ProgressionChange, Quantisation, QuantisationStyle, Roi, ScopedThreads,
        TileAllocation, TileParts, Tiles, Weighting,
    },
    jp2::{ChannelDefinition, Colour, Jp2},
};

use crate::failure::{Failure, not_an_input, print, read_file, warn, write_file};
use crate::info::count;
use crate::layers::layer_ends;
use crate::pgx::{self, Pgx};
use crate::raster::{self, Input, InputSamples, MAX_SIDE};
use crate::scan::BLOCK_STYLES;

/// Arguments of `pnj2k encode`.
#[derive(clap::Args)]
pub(crate) struct EncodeArgs {
    /// The image to encode: PNG, binary PGM, binary PPM or PAM, of 8 or 16
    /// bits per sample (PNM's maximum up to 65535, its bits as many as the
    /// maximum takes).
    #[arg(value_name = "INPUT", required_unless_present = "component")]
    input: Option<PathBuf>,
    /// A PGX file holding one component, of 1 to 32 bits, signed or not, in
    /// place of INPUT; repeated, one a component in order. A component
    /// smaller than the largest is subsampled to fit it.
    #[arg(long, value_name = "FILE", conflicts_with = "input")]
    component: Vec<PathBuf>,
    /// The file to write: a codestream (.j2c, .j2k) or, where it ends in
    /// .jp2, a JP2 file. An HTJ2K codestream (.jhc) or JPH file (.jph) is
    /// coded with HT code-blocks.
    #[arg(short, long, value_name = "OUTPUT")]
    output: PathBuf,
    /// Start from Second Life's upload profile rather than Part 1's
    /// defaults: one tile, 5 levels, layers of 600 and 2000 bytes and four
    /// times larger up to an eighth of the raw image, contrast sensitivity
    /// weighting, and an opaque alpha channel dropped.
    #[arg(long)]
    second_life: bool,
    /// Code losslessly: the 5/3 wavelet, the reversible colour transform,
    /// and a last layer that holds every pass.
    #[arg(long)]
    lossless: bool,
    /// Second Life's layer schedule, its last lossy layer this fraction of
    /// the raw image's bytes, above 0 and at most 1. The preset's is 0.125.
    #[arg(long, value_name = "F", value_parser = parse_rate)]
    rate: Option<f64>,
    /// What the image holds: colour, data (channels of numbers, such as
    /// masks; no colour transform) or normal (a normal map: coded as data,
    /// its vectors renormalised when resized).
    #[arg(long, value_enum, default_value_t = ContentArg::Colour)]
    content: ContentArg,
    /// How the error of each subband is weighted: near (contrast
    /// sensitivity for texels seen close up, --second-life's default),
    /// chroma (chroma weighted down), off (the default otherwise), or
    /// distance=N (contrast sensitivity at N texels per degree).
    #[arg(long, value_name = "WEIGHTING", value_parser = parse_weighting)]
    weighting: Option<Weighting>,
    /// How strongly the weighting is applied, 0 to 1: the power each
    /// weight is raised to. 1 by default, 0.5 with --second-life.
    #[arg(long, value_name = "STRENGTH", value_parser = parse_strength)]
    weighting_strength: Option<f64>,
    /// How many times alpha's error counts against colour's, 1/64 to 64:
    /// 1 by default, 1.5 with --second-life.
    #[arg(long, value_name = "WEIGHT", value_parser = parse_alpha_weight)]
    alpha_weight: Option<f64>,
    /// Fill every layer to its size, which is the default with
    /// --second-life as without: taken for the scripts that pass it.
    #[arg(long, conflicts_with = "quality_cap")]
    no_quality_cap: bool,
    /// Stop adding passes once the mean squared error per sample, in 8-bit
    /// code values, falls to MSE. An image's alpha is left out.
    #[arg(long, value_name = "MSE", value_parser = parse_quality_cap)]
    quality_cap: Option<f64>,
    /// Resize the image to W by H before coding (8-bit images only).
    #[arg(long, value_name = "WxH", value_parser = parse_size)]
    resize: Option<(u32, u32)>,
    /// Carry TEXT in a comment marker segment, written in ISO/IEC 8859-15
    /// (Latin-9) as its registration says: at most 65,531 characters, each
    /// one Latin-9 has. Repeat for more comments.
    #[arg(long, value_name = "TEXT")]
    comment: Vec<String>,
    /// Fill the colour of fully transparent pixels smoothly from their
    /// neighbours before coding: smaller, and no halos where the texture
    /// is filtered, but it changes pixels an opaque use would show.
    #[arg(long)]
    fill_transparent: bool,
    /// The image's origin on the reference grid.
    #[arg(long, value_name = "X,Y", value_parser = parse_pair)]
    origin: Option<(u32, u32)>,
    /// Tiles of W by H, their grid from X,Y (the origin by default).
    #[arg(long, value_name = "WxH[@X,Y]", value_parser = parse_tiles)]
    tiles: Option<TilesArg>,
    /// A tile-part where the resolution, layer or component changes, or
    /// one a tile.
    #[arg(long, value_enum)]
    tile_parts: Option<TilePartsArg>,
    /// Meet the layer targets tile by tile, each tile its share of each,
    /// its tile-parts written together.
    #[arg(long)]
    per_tile: bool,
    /// Decomposition levels, 0 to 32.
    #[arg(long, value_name = "N")]
    levels: Option<u8>,
    /// The colour transform over the first three components: on or off.
    #[arg(long, value_enum)]
    mct: Option<OnOff>,
    /// Code-blocks of W by H: powers of two from 4 to 1024, at most 4096
    /// samples.
    #[arg(long, value_name = "WxH", value_parser = parse_blocks)]
    blocks: Option<(u32, u32)>,
    /// Code-block style flags, comma-separated: bypass, reset, termall,
    /// vcausal, pterm, segmark, ht (HTJ2K's block coder, with vcausal or
    /// alone).
    #[arg(long, value_name = "FLAGS", value_parser = parse_block_style)]
    block_style: Option<BlockStyle>,
    /// How HT code-blocks go into several layers: single, each
    /// code-block's one HT set whole in one layer, which every decoder
    /// reads (the default), or multiple, where a later layer may add to a
    /// code-block or send it another set, each layer nearer the best for
    /// its size and the codestream larger.
    #[arg(long, value_name = "SETS", value_parser = parse_ht_sets)]
    ht_sets: Option<HtSets>,
    /// Precinct sizes, powers of two, listed from the highest resolution
    /// down: WxH[,WxH...]. The last is the lowest resolution's; with fewer
    /// sizes than resolutions, the first repeats for the higher ones.
    #[arg(long, value_name = "SIZES", value_parser = parse_precincts)]
    precincts: Option<List<(u8, u8)>>,
    /// The progression order: lrcp, rlcp, rpcl, pcrl or cprl.
    #[arg(long, value_name = "ORDER", value_parser = parse_progression)]
    progression: Option<Progression>,
    /// Progression order changes: RS,CS,LYE,RE,CE,ORDER[;...], each the
    /// first resolution and component, the layer past the last, the
    /// resolution and component past the last, and the order.
    #[arg(long, value_name = "VOLUMES", value_parser = parse_poc)]
    poc: Option<List<ProgressionChange>>,
    /// The quality layers, comma-separated, each a byte count, bpp:F (bits
    /// per pixel of the image), psnr:DB, slope:S or all (every pass).
    #[arg(long, value_name = "TARGETS", value_parser = parse_layers)]
    layers: Option<List<LayerArg>>,
    /// The fewest guard bits, 0 to 7.
    #[arg(long, value_name = "N")]
    guard_bits: Option<u8>,
    /// How the 9/7's steps are signalled: expounded or derived.
    #[arg(long, value_enum)]
    quantisation: Option<QuantisationArg>,
    /// The base quantisation step, as a fraction of each component's
    /// range.
    #[arg(long, value_name = "F")]
    step: Option<f64>,
    /// A region of interest, coded first: a rectangle on the reference
    /// grid, on the components listed or on every one. Repeat for more
    /// rectangles, all on the same components.
    #[arg(long, value_name = "X,Y,W,H[:C,...]", value_parser = parse_roi)]
    roi: Vec<RoiArg>,
    /// A start of packet marker segment before each packet (SOP).
    #[arg(long)]
    sop: bool,
    /// An end of packet header marker after each packet header (EPH).
    #[arg(long)]
    eph: bool,
    /// Tile-part lengths in the main header (TLM).
    #[arg(long)]
    tlm: bool,
    /// Every packet's length in the tile-part headers (PLT).
    #[arg(long, alias = "packet-lengths")]
    plt: bool,
    /// Every packet's length in the main header (PLM).
    #[arg(long)]
    plm: bool,
    /// The packet headers in the main header (PPM).
    #[arg(long, conflicts_with = "ppt")]
    ppm: bool,
    /// The packet headers in the tile-part headers (PPT).
    #[arg(long)]
    ppt: bool,
    /// Declare Profile 0 or 1, and refuse what breaks it. An HTJ2K
    /// codestream names it as the profile it corresponds to (CPF).
    #[arg(long, value_name = "N", value_parser = parse_profile)]
    profile: Option<Profile>,
    /// Component registration offsets (CRG), in 65,536ths of a sample:
    /// X,Y[;X,Y...], one pair a component.
    #[arg(long, value_name = "OFFSETS", value_parser = parse_crg)]
    crg: Option<List<(u16, u16)>>,
    /// Write a JP2 file, whatever the output's extension: a JPH file
    /// where the code-blocks are HT ones.
    #[arg(long)]
    jp2: bool,
    /// The JP2 file's colour space: srgb, grey or sycc. By default sRGB
    /// for three components or more and greyscale for fewer.
    #[arg(long, value_enum, conflicts_with = "icc")]
    colour: Option<ColourArg>,
    /// The JP2 file's colour space as a restricted ICC profile, read from
    /// FILE. A PNG's own profile is not carried: the file is then marked
    /// as of unknown colour space unless this or --colour names one.
    #[arg(long, value_name = "FILE")]
    icc: Option<PathBuf>,
    /// What the JP2 file says the last channel of an image of two or four
    /// is: opacity (straight, as a PNG's or PAM's alpha is), premultiplied
    /// (opacity the colours are already multiplied by) or unspecified. By
    /// default opacity for a PNG, PGM, PPM or PAM image, and unspecified
    /// for PGX components.
    #[arg(long, value_enum)]
    alpha: Option<AlphaArg>,
    /// Encode on N threads. By default, as many as the machine runs at
    /// once; the file is the same on any number.
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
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

/// How tiles split into tile-parts.
#[derive(Clone, Copy, clap::ValueEnum)]
enum TilePartsArg {
    /// One a tile.
    One,
    /// Where the resolution changes.
    Resolution,
    /// Where the layer changes.
    Layer,
    /// Where the component changes.
    Component,
}

/// On or off.
#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

/// How quantisation steps are signalled.
#[derive(Clone, Copy, clap::ValueEnum)]
enum QuantisationArg {
    Expounded,
    Derived,
}

/// A JP2 file's enumerated colour space.
#[derive(Clone, Copy, clap::ValueEnum)]
enum ColourArg {
    Srgb,
    #[value(alias = "gray")]
    Grey,
    Sycc,
}

/// What a JP2 file's last channel of two or four is (T.800 Table I.16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum AlphaArg {
    /// Opacity, the colours not multiplied by it.
    Opacity,
    /// Premultiplied opacity.
    Premultiplied,
    /// A channel of unspecified type.
    Unspecified,
}

/// What a JP2 or JPH file's header takes from the image read, beside what
/// the arguments name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HeaderFacts {
    /// The last channel's definition, where it is opacity.
    alpha: Option<ChannelDefinition>,
    /// Whether the header says its colour space is unknown (UnkC): the
    /// image read may not be in the colour space the header names.
    colour_unknown: bool,
}

/// The definition of the last channel of an image of `channels`, read as
/// a raster image (PNG, PGM, PPM, PAM) where `raster` and as PGX
/// components otherwise: opacity of the whole image, as `--alpha` says or
/// by default for a raster image's alpha, or none.
fn alpha_definition(
    args: &EncodeArgs,
    channels: usize,
    raster: bool,
) -> Result<Option<ChannelDefinition>, Failure> {
    let last = match u16::try_from(channels) {
        Ok(n @ (2 | 4)) => n - 1,
        _ if args.alpha.is_some() => {
            return Err(Failure::usage(format!(
                "--alpha describes the last channel of an image of two or four; this one has \
                 {channels}"
            )));
        }
        _ => return Ok(None),
    };
    let default = if raster {
        AlphaArg::Opacity
    } else {
        AlphaArg::Unspecified
    };
    let kind = match args.alpha.unwrap_or(default) {
        AlphaArg::Opacity => ChannelDefinition::OPACITY,
        AlphaArg::Premultiplied => ChannelDefinition::PREMULTIPLIED_OPACITY,
        AlphaArg::Unspecified => return Ok(None),
    };
    Ok(Some(ChannelDefinition::new(
        last,
        kind,
        ChannelDefinition::WHOLE_IMAGE,
    )))
}

/// Whether a JP2 file written from `image`, read from `path`, says its
/// colour space is unknown: where the image's colour may not be the space
/// the header names by default ([`Input::colour_doubt`]) and neither
/// `--colour` nor `--icc` names one. It says so on standard error.
fn colour_unknown(args: &EncodeArgs, path: &Path, image: &Input) -> bool {
    if args.colour.is_some() || args.icc.is_some() {
        return false;
    }
    let Some(why) = image.colour_doubt else {
        return false;
    };
    warn(
        path,
        format_args!(
            "{why}: the JP2 file's colour space is marked unknown (UnkC); --icc or --colour \
             names one"
        ),
    );
    true
}

/// A layer target as given: bits per pixel wait for the image's size.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LayerArg {
    Layer(Layer),
    Bpp(f64),
}

/// A list given as one argument, which clap would take for one of several
/// arguments were it a `Vec`.
#[derive(Clone, Debug, PartialEq)]
struct List<T>(Vec<T>);

/// A region of interest rectangle and the components it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RoiArg {
    rect: (u32, u32, u32, u32),
    components: Option<Vec<u16>>,
}

/// Parses a rate above 0 and at most 1.
fn parse_rate(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(r) if r > 0.0 && r <= 1.0 => Ok(r),
        _ => Err("the rate is a number above 0 and at most 1".to_owned()),
    }
}

/// Parses a weighting's strength: 0 to 1.
fn parse_strength(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if (0.0..=1.0).contains(&v) => Ok(v),
        _ => Err("the weighting's strength is a number from 0 to 1".to_owned()),
    }
}

/// Parses alpha's weight: 1/64 to 64.
fn parse_alpha_weight(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if (1.0 / 64.0..=64.0).contains(&v) => Ok(v),
        _ => Err("alpha's weight is a number from 1/64 to 64".to_owned()),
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

/// Parses `AxB`, each a number.
fn parse_dims(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once(['x', 'X'])?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Parses `WxH`, each side 1 to 32768.
fn parse_size(s: &str) -> Result<(u32, u32), String> {
    match parse_dims(s) {
        Some((w, h)) if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) => Ok((w, h)),
        _ => Err(format!("the size is WxH, each side 1 to {MAX_SIDE}")),
    }
}

/// Parses `X,Y`.
fn parse_pair(s: &str) -> Result<(u32, u32), String> {
    s.split_once(',')
        .and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
        .ok_or_else(|| "the position is X,Y".to_owned())
}

/// Tiles as `--tiles` gives them: a size, and where the grid starts if
/// it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TilesArg {
    width: u32,
    height: u32,
    at: Option<(u32, u32)>,
}

impl TilesArg {
    /// The tile grid, from the image's origin `origin` where no start is
    /// given: T.800 B.3 has the grid start at or before the image and its
    /// first tile reach into it.
    fn tiles(self, origin: (u32, u32)) -> Tiles {
        let (x, y) = self.at.unwrap_or(origin);
        Tiles::new(self.width, self.height).offset(x, y)
    }
}

/// Parses `WxH[@X,Y]`.
fn parse_tiles(s: &str) -> Result<TilesArg, String> {
    let bad = || "the tiles are WxH or WxH@X,Y, each side at least 1".to_owned();
    let (size, at) = match s.split_once('@') {
        Some((size, at)) => (size, Some(parse_pair(at).map_err(|_| bad())?)),
        None => (s, None),
    };
    let (w, h) = parse_dims(size)
        .filter(|&(w, h)| w > 0 && h > 0)
        .ok_or_else(bad)?;
    Ok(TilesArg {
        width: w,
        height: h,
        at,
    })
}

/// Parses code-blocks of `WxH`.
fn parse_blocks(s: &str) -> Result<(u32, u32), String> {
    parse_dims(s).ok_or_else(|| "the code-blocks are WxH".to_owned())
}

/// Parses comma-separated code-block style flags, by the names `info`
/// gives them.
fn parse_block_style(s: &str) -> Result<BlockStyle, String> {
    s.split(',').try_fold(BlockStyle::NONE, |style, flag| {
        let Some(&(f, _)) = BLOCK_STYLES.iter().find(|&&(_, name)| name == flag) else {
            let names: Vec<&str> = BLOCK_STYLES.iter().map(|&(_, name)| name).collect();
            let (last, rest) = names.split_last().expect("flags have names");
            return Err(format!("{flag:?} is not {} or {last}", rest.join(", ")));
        };
        Ok(style | f)
    })
}

/// Parses precinct sizes, powers of two, listed from the highest resolution
/// down, into exponents from the lowest up: the last size listed is the
/// lowest resolution's, and the encoder repeats the first for resolutions
/// above those listed.
fn parse_precincts(s: &str) -> Result<List<(u8, u8)>, String> {
    let exponent = |v: u32| v.is_power_of_two().then(|| v.trailing_zeros() as u8);
    let mut out = s
        .split(',')
        .map(|p| {
            parse_dims(p)
                .and_then(|(w, h)| Some((exponent(w)?, exponent(h)?)))
                .ok_or_else(|| format!("{p:?} is not WxH of powers of two"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    out.reverse();
    Ok(List(out))
}

/// Parses a progression order.
fn parse_progression(s: &str) -> Result<Progression, String> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "lrcp" => Progression::Lrcp,
        "rlcp" => Progression::Rlcp,
        "rpcl" => Progression::Rpcl,
        "pcrl" => Progression::Pcrl,
        "cprl" => Progression::Cprl,
        _ => return Err(format!("{s:?} is not lrcp, rlcp, rpcl, pcrl or cprl")),
    })
}

/// Parses `RS,CS,LYE,RE,CE,ORDER[;...]`.
fn parse_poc(s: &str) -> Result<List<ProgressionChange>, String> {
    s.split(';')
        .map(|v| {
            let bad = || format!("{v:?} is not RS,CS,LYE,RE,CE,ORDER");
            let f: Vec<&str> = v.split(',').collect();
            let [rs, cs, lye, re, ce, order] = f[..] else {
                return Err(bad());
            };
            let n = |t: &str| t.parse::<u16>().map_err(|_| bad());
            let r = |t: &str| t.parse::<u8>().map_err(|_| bad());
            Ok(ProgressionChange::new(
                parse_progression(order)?,
                r(rs)?..r(re)?,
                n(cs)?..n(ce)?,
                n(lye)?,
            ))
        })
        .collect::<Result<_, _>>()
        .map(List)
}

/// Parses comma-separated layer targets.
fn parse_layers(s: &str) -> Result<List<LayerArg>, String> {
    s.split(',')
        .map(|t| {
            let number = |v: &str, what: &str| match v.parse::<f64>() {
                Ok(x) if x.is_finite() && x > 0.0 => Ok(x),
                _ => Err(format!("{t:?}: {what} is a finite number above 0")),
            };
            Ok(if t == "all" {
                LayerArg::Layer(Layer::All)
            } else if let Some(v) = t.strip_prefix("bpp:") {
                LayerArg::Bpp(number(v, "a bit rate")?)
            } else if let Some(v) = t.strip_prefix("psnr:") {
                LayerArg::Layer(Layer::Psnr(number(v, "a PSNR")?))
            } else if let Some(v) = t.strip_prefix("slope:") {
                LayerArg::Layer(Layer::Slope(number(v, "a slope")?))
            } else {
                LayerArg::Layer(Layer::Bytes(t.parse().map_err(|_| {
                    format!("{t:?} is not a byte count, bpp:F, psnr:DB, slope:S or all")
                })?))
            })
        })
        .collect::<Result<_, _>>()
        .map(List)
}

/// Parses `X,Y,W,H[:C,...]`.
fn parse_roi(s: &str) -> Result<RoiArg, String> {
    let bad = || format!("{s:?} is not X,Y,W,H or X,Y,W,H:C,...");
    let (rect, comps) = match s.split_once(':') {
        Some((r, c)) => (r, Some(c)),
        None => (s, None),
    };
    let v: Vec<u32> = rect
        .split(',')
        .map(|t| t.parse().map_err(|_| bad()))
        .collect::<Result<_, _>>()?;
    let [x, y, w, h] = v[..] else {
        return Err(bad());
    };
    let components = comps
        .map(|c| {
            c.split(',')
                .map(|t| t.parse::<u16>().map_err(|_| bad()))
                .collect()
        })
        .transpose()?;
    Ok(RoiArg {
        rect: (x, y, w, h),
        components,
    })
}

/// Parses `0` or `1`.
fn parse_ht_sets(s: &str) -> Result<HtSets, String> {
    match s {
        "single" => Ok(HtSets::Single),
        "multiple" => Ok(HtSets::Multiple),
        _ => Err("the HT sets are single or multiple".to_owned()),
    }
}

fn parse_profile(s: &str) -> Result<Profile, String> {
    match s {
        "0" => Ok(Profile::Zero),
        "1" => Ok(Profile::One),
        _ => Err("the profile is 0 or 1".to_owned()),
    }
}

/// Parses `X,Y[;X,Y...]`.
fn parse_crg(s: &str) -> Result<List<(u16, u16)>, String> {
    s.split(';')
        .map(|p| {
            p.split_once(',')
                .and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
                .ok_or_else(|| format!("{p:?} is not X,Y, each 0 to 65535"))
        })
        .collect::<Result<_, _>>()
        .map(List)
}

/// The output's extension, in lower case.
fn extension(args: &EncodeArgs) -> Option<String> {
    args.output
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// Whether the output is a JP2 or JPH file, by the flag or its extension;
/// fails for the extensions of files pnj2k does not write.
fn writes_jp2(args: &EncodeArgs) -> Result<bool, Failure> {
    let ext = extension(args);
    if matches!(ext.as_deref(), Some("jpx" | "jpf")) {
        return Err(Failure::usage(format!(
            "{}: pnj2k writes codestreams, JP2 files and JPH files; use .j2c, .j2k, .jhc, .jp2 \
             or .jph",
            args.output.display()
        )));
    }
    Ok(args.jp2 || matches!(ext.as_deref(), Some("jp2" | "jph")))
}

/// The code-block style: the flags given, with HT code-blocks where the
/// output's extension is an HTJ2K codestream's or a JPH file's (T.814
/// Annex E). Fails where the extension and the flags disagree.
fn block_style(args: &EncodeArgs) -> Result<Option<BlockStyle>, Failure> {
    let ext = extension(args);
    let ht = args.block_style.map(|s| s.contains(BlockStyle::HT));
    match (ext.as_deref(), ht) {
        (Some("jhc" | "jph"), Some(false)) => Err(Failure::usage(format!(
            "{}: an HTJ2K codestream or JPH file holds HT code-blocks; add ht to --block-style",
            args.output.display()
        ))),
        (Some("jhc" | "jph"), None) => Ok(Some(BlockStyle::HT)),
        (Some("jp2"), Some(true)) => Err(Failure::usage(format!(
            "{}: HT code-blocks make a JPH file; name it .jph",
            args.output.display()
        ))),
        _ => Ok(args.block_style),
    }
}

/// The encode's parameters: Part 1's defaults or Second Life's upload
/// profile, with what the arguments change, for an image of `area`
/// reference grid points, read from `path`; a JP2 or JPH file's header
/// where `jp2` gives what it takes from the image.
fn params(
    args: &EncodeArgs,
    path: &Path,
    area: u64,
    jp2: Option<HeaderFacts>,
) -> Result<EncodeParams, Failure> {
    let mut p = if args.second_life {
        EncodeParams::second_life().into_builder()
    } else {
        EncodeParams::builder()
    };
    p = p
        .reversible(args.lossless)
        .content(match args.content {
            ContentArg::Colour => Content::Colour,
            ContentArg::Data => Content::Data,
            ContentArg::Normal => Content::Normal,
        })
        .fill_transparent(args.fill_transparent);
    if let Some(rate) = args.rate {
        p = p.rate(rate);
    }
    if let Some(weighting) = args.weighting {
        p = p.weighting(weighting);
    }
    if let Some(strength) = args.weighting_strength {
        p = p.weighting_strength(strength);
    }
    if let Some(weight) = args.alpha_weight {
        p = p.alpha_weight(weight);
    }
    if args.no_quality_cap {
        p = p.quality_cap(None);
    } else if let Some(cap) = args.quality_cap {
        p = p.quality_cap(Some(cap));
    }
    if let Some((w, h)) = args.resize {
        p = p.resize(w, h);
    }
    for comment in &args.comment {
        p = p.comment(comment);
    }
    if let Some(tiles) = args.tiles {
        p = p.tiles(tiles.tiles(args.origin.unwrap_or((0, 0))));
    }
    if let Some(parts) = args.tile_parts {
        p = p.tile_parts(match parts {
            TilePartsArg::One => TileParts::One,
            TilePartsArg::Resolution => TileParts::Resolutions,
            TilePartsArg::Layer => TileParts::Layers,
            TilePartsArg::Component => TileParts::Components,
        });
    }
    if args.per_tile {
        p = p.tile_allocation(TileAllocation::PerTile);
    }
    if let Some(levels) = args.levels {
        p = p.levels(levels);
    }
    if let Some(mct) = args.mct {
        p = p.colour_transform(Some(matches!(mct, OnOff::On)));
    }
    if let Some((w, h)) = args.blocks {
        p = p.code_blocks(w, h);
    }
    if let Some(style) = block_style(args)? {
        p = p.block_style(style);
    }
    if let Some(sets) = args.ht_sets {
        p = p.ht_sets(sets);
    }
    if let Some(List(precincts)) = &args.precincts {
        p = p.precincts(precincts);
    }
    if let Some(order) = args.progression {
        p = p.progression(order);
    }
    if let Some(List(poc)) = &args.poc {
        p = p.progression_changes(poc);
    }
    if let Some(List(layers)) = &args.layers {
        let layers: Vec<Layer> = layers
            .iter()
            .map(|l| match *l {
                LayerArg::Layer(l) => l,
                LayerArg::Bpp(bpp) => Layer::Bytes((bpp * area as f64 / 8.0).round() as u64),
            })
            .collect();
        p = p.layers(&layers);
    }
    if args.guard_bits.is_some() || args.quantisation.is_some() || args.step.is_some() {
        let mut q = Quantisation::new();
        if let Some(bits) = args.guard_bits {
            q = q.guard_bits(bits);
        }
        if let Some(style) = args.quantisation {
            q = q.style(match style {
                QuantisationArg::Expounded => QuantisationStyle::Expounded,
                QuantisationArg::Derived => QuantisationStyle::Derived,
            });
        }
        if let Some(step) = args.step {
            q = q.step(step);
        }
        p = p.quantisation(q);
    }
    if !args.roi.is_empty() {
        let components = &args.roi[0].components;
        if args.roi.iter().any(|r| &r.components != components) {
            return Err(Failure::usage(
                "every --roi rectangle is on the same components",
            ));
        }
        let mut roi = Roi::new();
        for r in &args.roi {
            roi = roi.rect(r.rect.0, r.rect.1, r.rect.2, r.rect.3);
        }
        if let Some(c) = components {
            roi = roi.components(c);
        }
        p = p.roi(roi);
    }
    let mut markers = Markers::NONE;
    for (on, m) in [
        (args.sop, Markers::SOP),
        (args.eph, Markers::EPH),
        (args.tlm, Markers::TLM),
        (args.plt, Markers::PLT),
        (args.plm, Markers::PLM),
        (args.ppm, Markers::PPM),
        (args.ppt, Markers::PPT),
    ] {
        if on {
            markers |= m;
        }
    }
    if markers != Markers::NONE {
        p = p.markers(markers);
    }
    if let Some(profile) = args.profile {
        p = p.profile(profile);
    }
    if let Some(List(crg)) = &args.crg {
        p = p.registration(crg);
    }
    if let Some(facts) = jp2 {
        let mut header = Jp2::new().colourspace_unknown(facts.colour_unknown);
        if let Some(colour) = args.colour {
            header = header.colour(match colour {
                ColourArg::Srgb => Colour::SRGB,
                ColourArg::Grey => Colour::GREYSCALE,
                ColourArg::Sycc => Colour::SYCC,
            });
        }
        if let Some(path) = &args.icc {
            header = header.colour(Colour::Icc(read_file(path)?));
        }
        // The library defines the colours before it: a definition of the
        // alpha alone defines every channel (T.800 I.5.3.6), and an alpha
        // the encode drops takes its definition with it.
        if let Some(alpha) = facts.alpha {
            header = header.channels(&[alpha]);
        }
        p = p.jp2(header);
    } else if args.colour.is_some() || args.icc.is_some() || args.alpha.is_some() {
        return Err(Failure::usage(
            "--colour, --icc and --alpha describe a JP2 file: add --jp2 or name a .jp2 output",
        ));
    }
    // A parameter out of its range fails as an encode's refusal does.
    p.build().map_err(|e| cannot_encode(path, &e))
}

/// A failure to encode the file at `path`. Parameters that ask more of the
/// encoder than the image allows are a usage failure, as ones out of their
/// range are.
fn cannot_encode(path: &Path, error: &pnj2k::Error) -> Failure {
    if matches!(error, pnj2k::Error::LimitExceeded { .. }) {
        return Failure::usage(format!("{}: cannot encode: {error}", path.display()));
    }
    Failure::codec(path, "cannot encode", error)
}

/// What the encode read: an image of interleaved samples, or PGX
/// components.
enum Source {
    Raster(PathBuf, Input),
    Pgx(Vec<Pgx>),
}

/// Reads what the arguments name.
fn read_source(args: &EncodeArgs) -> Result<Source, Failure> {
    if let Some(input) = &args.input {
        let data = read_file(input)?;
        return Ok(Source::Raster(input.clone(), raster::read(input, &data)?));
    }
    args.component
        .iter()
        .map(|path| {
            let data = read_file(path)?;
            pgx::decode(&data).map_err(|e| Failure::failed(path, "cannot read the component", e))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Source::Pgx)
}

/// The sample separation that sizes a component of `n` samples to the
/// image's `span` from `lo` (T.800 B.2), where one does.
fn separation(lo: u32, span: u32, n: u32) -> Option<u8> {
    // In u64: an origin near the grid's end runs the span past u32, which
    // the encoder then refuses.
    let (lo, end) = (u64::from(lo), u64::from(lo) + u64::from(span));
    (1..=255u8).find(|&d| {
        let d = u64::from(d);
        end.div_ceil(d) - lo.div_ceil(d) == u64::from(n)
    })
}

/// Runs `pnj2k encode`.
pub(crate) fn run(args: &EncodeArgs) -> Result<(), Failure> {
    let inputs = args.input.iter().chain(&args.component).chain(&args.icc);
    not_an_input(inputs.map(PathBuf::as_path), &args.output)?;
    let jp2 = writes_jp2(args)?;
    let source = read_source(args)?;
    let (x0, y0) = args.origin.unwrap_or((0, 0));
    let mut encoder = Encoder::new(EncodeParams::new());
    // On every core unless told, as a decode is: the encoder takes no
    // more of them than the image has work for.
    let threads = args
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get);
    let executor = ScopedThreads::new(threads);
    let (bytes, read) = match &source {
        Source::Raster(path, image) => {
            // Bit rates are of the image as coded, so after any resize.
            let (w, h) = args.resize.unwrap_or((image.width, image.height));
            let area = u64::from(w) * u64::from(h);
            let n = usize::from(image.channels);
            let header = if jp2 {
                Some(HeaderFacts {
                    alpha: alpha_definition(args, n, true)?,
                    colour_unknown: colour_unknown(args, path, image),
                })
            } else {
                None
            };
            encoder.set_params(params(args, path, area, header)?);
            let mut encoder = encoder.on(&executor);
            let encoded = match &image.samples {
                InputSamples::U8(px) => encoder.encode(
                    &ImageRef::new(
                        px,
                        image.width,
                        image.height,
                        image.width as usize * n,
                        image.channels,
                    )
                    .offset(x0, y0),
                ),
                InputSamples::U16 { samples, .. } => encoder.encode(
                    &ImageRef16::new(
                        samples,
                        image.width,
                        image.height,
                        image.width as usize * n,
                        image.channels,
                    )
                    .precision(image.bits())
                    .offset(x0, y0),
                ),
            };
            let bits = image.bits();
            let read = format!(
                "read {}: {}x{}, {}, {}{}\n",
                path.display(),
                image.width,
                image.height,
                image.format,
                count(image.channels, "channel"),
                if bits == 8 {
                    String::new()
                } else {
                    format!(", {bits} bits")
                }
            );
            (encoded.map_err(|e| cannot_encode(path, &e))?, read)
        }
        Source::Pgx(comps) => {
            let w = comps.iter().map(|c| c.width).max().unwrap_or(0);
            let h = comps.iter().map(|c| c.height).max().unwrap_or(0);
            let header = if jp2 {
                Some(HeaderFacts {
                    alpha: alpha_definition(args, comps.len(), false)?,
                    colour_unknown: false,
                })
            } else {
                None
            };
            encoder.set_params(params(
                args,
                &args.component[0],
                u64::from(w) * u64::from(h),
                header,
            )?);
            let mut refs = Vec::with_capacity(comps.len());
            for (k, c) in comps.iter().enumerate() {
                let (Some(dx), Some(dy)) =
                    (separation(x0, w, c.width), separation(y0, h, c.height))
                else {
                    return Err(Failure::usage(format!(
                        "{}: a component of {}x{} that no subsampling fits to {w}x{h}",
                        args.component[k].display(),
                        c.width,
                        c.height
                    )));
                };
                refs.push(
                    ComponentRef::new(
                        ComponentSamples::I64(&c.samples),
                        c.width,
                        c.height,
                        c.width as usize,
                    )
                    .precision(c.precision, c.signed)
                    .subsampling(dx, dy),
                );
            }
            let first = &args.component[0];
            let encoded = encoder
                .on(&executor)
                .encode(&Components::new(w, h, &refs).offset(x0, y0))
                .map_err(|e| cannot_encode(first, &e))?;
            let read = format!(
                "read {} PGX components: {w}x{h}, {}\n",
                comps.len(),
                comps
                    .iter()
                    .map(|c| format!(
                        "{} bits{}",
                        c.precision,
                        if c.signed { " signed" } else { "" }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            (encoded, read)
        }
    };
    write_file(&args.output, &bytes)?;
    print(format_args!("{read}{}", summary(args, &bytes)?))?;
    Ok(())
}

/// What the encode wrote, from the file itself.
fn summary(args: &EncodeArgs, bytes: &[u8]) -> Result<String, Failure> {
    let cs = Codestream::parse(bytes, Mode::Strict)
        .map_err(|e| Failure::failed(&args.output, "cannot parse what was written", e))?;
    let info = cs.info();
    let mut out = format!(
        "wrote {}: {} bytes, {}{}x{}, {}, {} wavelet{}\n",
        args.output.display(),
        bytes.len(),
        match cs.jp2_header() {
            Some(h) if h.jph => "JPH, ",
            Some(_) => "JP2, ",
            None => "",
        },
        info.width,
        info.height,
        count(info.components, "component"),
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
    let cannot_fail = "a String takes every write";
    writeln!(
        out,
        "  {:<w0$}  {:>w1$}  {:>w2$}",
        header[0], header[1], header[2]
    )
    .expect(cannot_fail);
    for [layer, end, size] in &rows {
        writeln!(out, "  {layer:<w0$}  {end:>w1$}  {size:>w2$}").expect(cannot_fail);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_parse() {
        assert_eq!(parse_size("512x256"), Ok((512, 256)));
        parse_size("0x1").unwrap_err();
        parse_size("40000x1").unwrap_err();
        parse_size("512").unwrap_err();
        assert_eq!(parse_rate("0.5"), Ok(0.5));
        for bad in ["0", "-1", "1.5", "NaN", "inf"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_weighting("near"), Ok(Weighting::NEAR));
        assert_eq!(
            parse_weighting("distance=30"),
            Ok(Weighting::Distance(30.0))
        );
        parse_weighting("distance=-1").unwrap_err();
        parse_weighting("far").unwrap_err();
        parse_quality_cap("NaN").unwrap_err();
        assert_eq!(parse_strength("0.5"), Ok(0.5));
        for bad in ["-0.1", "1.5", "NaN", "half"] {
            parse_strength(bad).unwrap_err();
        }
        assert_eq!(parse_alpha_weight("1.5"), Ok(1.5));
        for bad in ["0", "65", "inf", "NaN"] {
            parse_alpha_weight(bad).unwrap_err();
        }
    }

    /// The tool's bound on a side, which the library does not export, is
    /// the library's: an image `MAX_SIDE` samples across encodes, and one
    /// a sample wider is refused as a request.
    #[test]
    fn the_side_bound_is_the_encoders() {
        let row = vec![128u8; MAX_SIDE as usize + 1];
        let across =
            |width: u32| ImageRef::new(&row[..width as usize], width, 1, width as usize, 1);
        let mut encoder = Encoder::new(EncodeParams::new());
        encoder.encode(&across(MAX_SIDE)).unwrap();
        assert!(matches!(
            encoder.encode(&across(MAX_SIDE + 1)),
            Err(pnj2k::Error::InvalidImage(_))
        ));
    }

    #[test]
    fn codestream_arguments_parse() {
        let at = parse_tiles("64x32@1,2").unwrap();
        assert_eq!(at.tiles((5, 6)), Tiles::new(64, 32).offset(1, 2));
        // Without a start, the grid starts at the image's origin.
        let from_origin = parse_tiles("64x32").unwrap();
        assert_eq!(from_origin.tiles((0, 0)), Tiles::new(64, 32));
        assert_eq!(from_origin.tiles((5, 6)), Tiles::new(64, 32).offset(5, 6));
        parse_tiles("0x32").unwrap_err();
        assert_eq!(
            parse_block_style("bypass,segmark"),
            Ok(BlockStyle::BYPASS | BlockStyle::SEGMENTATION)
        );
        assert_eq!(
            parse_block_style("bypass,reset,termall,vcausal,pterm,segmark,ht")
                .map(BlockStyle::bits),
            Ok(0x7F)
        );
        assert_eq!(
            parse_block_style("bypass,fast"),
            Err(
                r#""fast" is not bypass, reset, termall, vcausal, pterm, segmark or ht"#.to_owned()
            )
        );
        assert_eq!(
            parse_precincts("256x256,128x64"),
            Ok(List(vec![(7, 6), (8, 8)]))
        );
        parse_precincts("100x100").unwrap_err();
        assert_eq!(parse_progression("RPCL"), Ok(Progression::Rpcl));
        assert_eq!(
            parse_poc("0,0,1,2,3,rlcp;2,0,1,33,3,cprl"),
            Ok(List(vec![
                ProgressionChange::new(Progression::Rlcp, 0..2, 0..3, 1),
                ProgressionChange::new(Progression::Cprl, 2..33, 0..3, 1),
            ]))
        );
        parse_poc("0,0,1,2,3").unwrap_err();
        assert_eq!(
            parse_layers("600,bpp:0.5,psnr:40,slope:12,all"),
            Ok(List(vec![
                LayerArg::Layer(Layer::Bytes(600)),
                LayerArg::Bpp(0.5),
                LayerArg::Layer(Layer::Psnr(40.0)),
                LayerArg::Layer(Layer::Slope(12.0)),
                LayerArg::Layer(Layer::All),
            ]))
        );
        parse_layers("psnr:-1").unwrap_err();
        parse_layers("lots").unwrap_err();
        assert_eq!(
            parse_roi("1,2,3,4:0,2"),
            Ok(RoiArg {
                rect: (1, 2, 3, 4),
                components: Some(vec![0, 2])
            })
        );
        parse_roi("1,2,3").unwrap_err();
        assert_eq!(parse_crg("0,0;32768,0"), Ok(List(vec![(0, 0), (32768, 0)])));
        parse_profile("2").unwrap_err();
        assert_eq!(separation(0, 10, 5), Some(2));
        assert_eq!(separation(1, 10, 5), Some(2));
        assert_eq!(separation(0, 10, 4), Some(3));
        assert_eq!(separation(0, 10, 11), None);
    }
}
