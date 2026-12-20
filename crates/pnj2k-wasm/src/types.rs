//! The TypeScript types of the option objects the bindings read and the
//! plain objects they return, and the Rust types that stand for them.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r#"
/** How a parse treats damage, and what it may allocate. */
export interface ParseOptions {
  /**
   * Fail at the first thing lenient mode would work around, truncation
   * included, rather than working around it and reporting a warning.
   * Default `false`.
   */
  strict?: boolean;
  /** Bounds on what a file's headers can make a parse or decode allocate. */
  limits?: Limits;
}

/** What a probe may allocate: a probe has no strict mode. */
export interface ProbeOptions {
  /** Bounds on what a file's headers can make the probe allocate. */
  limits?: Limits;
}

/**
 * Bounds on what hostile headers can make a parse or decode allocate, each
 * checked before what it bounds is allocated. A bound left out keeps its
 * default.
 */
export interface Limits {
  /** The widest image. Default 65535. */
  maxWidth?: number;
  /** The tallest image. Default 65535. */
  maxHeight?: number;
  /** The most pixels. Default 65535 × 65535. */
  maxArea?: number;
  /** The most components. Default 16384. */
  maxComponents?: number;
  /** The most tiles. Default 65535. */
  maxTiles?: number;
  /** The most code-blocks a tile has. Default 2^24. */
  maxCodeBlocks?: number;
  /** The most bytes of samples and working memory a decode holds. Default 1 GiB. */
  maxDecodedBytes?: number;
  /** The most bytes a tile's layout takes. Default 256 MiB. */
  maxLayoutBytes?: number;
  /**
   * The most progression volumes a tile's packets are read in. Default
   * 255 × 9361. It refuses nothing: past it a tile's packets are not read,
   * with a `TooManyVolumes` warning.
   */
  maxProgressionVolumes?: number;
}

/** A decode's pixel format: channels, and 8 or 16 bits each. */
export type PixelFormat =
  | "gray8" | "grayAlpha8" | "rgb8" | "rgba8"
  | "gray16" | "grayAlpha16" | "rgb16" | "rgba16";

/** A rectangle, in pixels. */
export interface Region {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** What a decode gives. */
export interface DecodeOptions {
  /**
   * Resolution levels to discard: the image's sides are divided by
   * 2^reduce, rounding up. Default 0. At most `Codestream.maxReduce`;
   * `Codestream.reduceFor` gives it for a size.
   */
  reduce?: number;
  /** Decode at most this many quality layers. Default: every layer. */
  layers?: number;
  /**
   * Decode only this rectangle of the image as decoded, after `reduce`,
   * clipped to the image. Only the code-blocks its pixels depend on are
   * decoded.
   */
  region?: Region;
  /** Decode `count` components from `first` (default: to the last). */
  components?: { first?: number; count?: number };
  /**
   * The pixel format. Default: one to four channels give gray, grayAlpha,
   * rgb or rgba, 16 bits a channel where any is deeper than 8.
   * `decodePlanes` throws for one.
   */
  format?: PixelFormat;
  /**
   * Write the last row first, for bottom-up storage. `decodePlanes` throws
   * for it.
   */
  flipRows?: boolean;
  /**
   * Convert colours to sRGB as a JP2 file's colour specification says, and
   * grey to sRGB's greyscale. `decodePlanes` throws for it.
   */
  srgb?: boolean;
  /** Upsample subsampled components to the image's size. */
  upsample?: boolean;
  /**
   * Interpolate between a subsampled component's samples where a decode
   * upsamples or converts to sRGB, rather than repeating them.
   */
  interpolate?: boolean;
  /**
   * Run the irreversible (9/7) wavelet in 16-bit fixed point, the faster
   * and the default for components of up to 8 bits, or with `false` in
   * 32-bit floating point.
   */
  fixedPoint?: boolean;
  /**
   * For `decodePlanes`: floating-point samples, unrounded and unclamped,
   * rather than integers. A decode into pixels throws for it.
   */
  floatPlanes?: boolean;
}

/** The size and pixel format a decode gives. */
export interface DecodedShape {
  /** The width in pixels. */
  width: number;
  /** The height in pixels. */
  height: number;
  /** The pixel format. */
  format: PixelFormat;
  /** Channels a pixel: 1 to 4. */
  channels: number;
  /** Bits a channel: 8 or 16. */
  bitDepth: 8 | 16;
}

/** One component's samples, at its own size, precision and signedness. */
export interface Plane {
  /** The width in samples. */
  width: number;
  /** The height in samples. */
  height: number;
  /** The first sample's place, in the component's own samples. */
  x: number;
  /** The first sample's row, in the component's own samples. */
  y: number;
  /** Bits a sample. */
  precision: number;
  /** Whether the samples are signed. */
  signed: boolean;
  /**
   * The samples, row after row: integers of up to 31 bits, deeper ones
   * as BigInts, and with `floatPlanes` floating point.
   */
  data: Int32Array | BigInt64Array | Float32Array | Float64Array;
}

/** A decode into a plane for each component. */
export interface DecodedPlanes {
  /** The components asked for, in order. */
  planes: Plane[];
  /** What the parse and the decode worked around. */
  warnings: Warning[];
  /** How much of the codestream the decode's data held. */
  reach: Reach;
}

/** A component, as the SIZ marker segment describes it. */
export interface Component {
  /** Bits a sample, 1 to 38. */
  precision: number;
  /** Whether its samples are signed. */
  signed: boolean;
  /** Its horizontal subsampling: a sample every `dx` reference grid points. */
  dx: number;
  /** Its vertical subsampling. */
  dy: number;
}

/** A comment marker segment. */
export interface Comment {
  /** Its registration: 0 binary data, 1 ISO/IEC 8859-15 text. */
  registration: number;
  /** Its bytes. */
  data: Uint8Array;
  /** Its text, for registration 1. */
  text: string | null;
}

/** The options of a one-call `decode`: its parse's and its decode's. */
export type DecodeFileOptions = ParseOptions & DecodeOptions;

/** A progression order. */
export type Progression = "LRCP" | "RLCP" | "RPCL" | "PCRL" | "CPRL";

/** A summary of a codestream's main header. */
export interface Info {
  /** The image's width: the reference grid's less the image offset. */
  width: number;
  /** The image's height. */
  height: number;
  /** The image's horizontal offset on the reference grid. */
  xOffset: number;
  /** The image's vertical offset on the reference grid. */
  yOffset: number;
  /** The number of components. */
  components: number;
  /** The largest component precision, in bits. */
  precision: number;
  /** Whether any component is signed. */
  signed: boolean;
  /** Whether any component is subsampled. */
  subsampled: boolean;
  /** The nominal tile width. */
  tileWidth: number;
  /** The nominal tile height. */
  tileHeight: number;
  /** The number of tiles. */
  tiles: number;
  /**
   * Decomposition levels in the main header's coding style. Tiles and
   * components may override it.
   */
  levels: number;
  /** Quality layers in the main header's coding style. */
  layers: number;
  /** The main header's progression order. */
  progression: Progression;
  /** Whether the wavelet is the reversible 5/3 (lossless); 9/7 where not. */
  reversible: boolean;
  /** Whether the first three components go through a colour transform. */
  colourTransform: boolean;
  /** The nominal code-block width. */
  codeBlockWidth: number;
  /** The nominal code-block height. */
  codeBlockHeight: number;
  /** Whether the code-blocks are HTJ2K's (T.814) rather than Part 1's. */
  ht: boolean;
  /** Whether packets may begin with SOP marker segments. */
  sop: boolean;
  /** Whether each packet header ends with an EPH marker. */
  eph: boolean;
  /** The capabilities field, Rsiz: 0 for unrestricted Part 1. */
  profile: number;
  /** Whether the data is a JP2 file rather than a raw codestream. */
  jp2: boolean;
}

/** Something lenient mode worked around. */
export interface Warning {
  /** Its kind, such as `"Truncated"` or `"BadPacketHeader"`. */
  kind: string;
  /** What happened, and where. */
  message: string;
}

/** How much of the codestream the data held. */
export interface Reach {
  /** Whether every packet of every tile read was wholly present. */
  complete: boolean;
  /**
   * For each number of discarded levels, from 0, the quality layers whose
   * packets were all wholly present: `layers[reduce]`. `null` where some
   * tile has fewer levels than that, and below the levels a decode
   * discarded, whose packets it did not read.
   */
  layers: (number | null)[];
}

/** A decoded image of interleaved pixels, row after row with no padding. */
export interface DecodedImage {
  /** The width in pixels. */
  width: number;
  /** The height in pixels. */
  height: number;
  /** The pixel format. */
  format: PixelFormat;
  /** Channels a pixel: 1 to 4. */
  channels: number;
  /** Bits a channel: 8 or 16. */
  bitDepth: 8 | 16;
  /**
   * The pixels: `Uint8ClampedArray` at 8 bits, which `new ImageData(data,
   * width, height)` takes as it is for rgba8, and `Uint16Array` at 16.
   */
  data: Uint8ClampedArray | Uint16Array;
  /** What the parse and the decode worked around. */
  warnings: Warning[];
  /** How much of the codestream the decode's data held. */
  reach: Reach;
}

/** What a pnj2k error's `code` says failed. */
export type ErrorCode =
  | "notJpeg2000" | "truncated" | "invalid" | "unsupported"
  | "limitExceeded" | "invalidRequest" | "invalidParameter"
  | "invalidImage" | "outOfMemory" | "dataMismatch" | "strict"
  | "cancelled" | "internal" | "other";

/**
 * The `Error` a parse, decode, encode or transcode throws. An option of the
 * wrong type or out of range throws a `TypeError` or a `RangeError`
 * instead.
 */
export interface Pnj2kError extends Error {
  name: "Pnj2kError";
  code: ErrorCode;
  /** For code `"strict"`, what strict mode refused. */
  warning?: Warning;
}
"#;

#[cfg(feature = "encode")]
#[wasm_bindgen(typescript_custom_section)]
const ENCODE_TYPES: &str = r#"
/** A quality layer's target. */
export type Layer =
  /** The bytes from the codestream's start to the end of the layer. */
  | { bytes: number }
  /** The passes that remove at least this much weighted squared error a byte. */
  | { slope: number }
  /** The passes that bring the image's PSNR to this, in decibels. */
  | { psnr: number }
  /** Every pass left. */
  | "all";

/** A code-block style flag. */
export type BlockStyleFlag =
  | "bypass" | "reset" | "terminateAll" | "verticallyCausal"
  | "predictable" | "segmentation" | "ht";

/** An optional marker or marker segment. */
export type Marker = "sop" | "eph" | "tlm" | "plt" | "plm" | "ppm" | "ppt";

/** The quantisation of the irreversible wavelet's coefficients. */
export interface Quantisation {
  /** Expounded, a step for each subband, or derived from the lowest's. */
  style?: "expounded" | "derived";
  /** The step, finite and positive. */
  step?: number;
  /** Guard bits, 0 to 7. */
  guardBits?: number;
}

/** A component's parameters where they differ from the image's. */
export interface ComponentParams {
  /** The component. */
  component: number;
  levels?: number;
  lossless?: boolean;
  codeBlocks?: [number, number];
  blockStyle?: BlockStyleFlag[];
  ht?: boolean;
  precincts?: [number, number][];
  quantisation?: Quantisation;
}

/** A progression order change (POC). */
export interface ProgressionChange {
  progression: Progression;
  /** The resolutions, `[start, end)`. */
  resolutions: [number, number];
  /** The components, `[start, end)`. */
  components: [number, number];
  /** The layers below this. */
  layerEnd: number;
}

/** A region of interest, prioritised by maxshift. */
export interface Roi {
  /** Rectangles on the reference grid. */
  rects?: Region[];
  /** A mask over the image's area: `inside` holds `width × height` values, true or non-zero inside. */
  mask?: { width: number; height: number; inside: Uint8Array | boolean[] };
  /** The components the region applies to. Default: every component. */
  components?: number[];
}

/** A resolution: each axis `[numerator, denominator, exponent]`, points a metre. */
export interface Resolution {
  vertical: [number, number, number];
  horizontal: [number, number, number];
}

/** A JP2 header's contents. */
export interface Jp2Options {
  /** An enumerated colour space's number (16 sRGB, 17 greyscale, 18 sYCC), or an ICC profile's bytes. */
  colour?: number | Uint8Array;
  /** Mark the colour space as unknown. */
  colourspaceUnknown?: boolean;
  /** A palette, with `mapping`: each column's depth, and its values entry by entry. */
  palette?: { columns: { bits: number; signed?: boolean }[]; values: number[] };
  /** How channels come from components: as they are, or through a palette column. */
  mapping?: { component: number; paletteColumn?: number }[];
  /** Channel definitions: each channel's kind (0 colour, 1 opacity, 2 premultiplied opacity) and association. */
  channels?: { channel: number; kind: number; association: number }[];
  captureResolution?: Resolution;
  displayResolution?: Resolution;
}

/** How an image is encoded. */
export interface EncodeOptions {
  /**
   * The parameters to start from: `"default"`, Part 1's usual defaults
   * (one layer of every pass, 5 levels, 9/7 wavelet), or `"secondLife"`,
   * Second Life's texture upload profile. The other options change them.
   */
  preset?: "default" | "secondLife";
  /** The reversible 5/3 wavelet: the image decodes exactly. */
  lossless?: boolean;
  /** HTJ2K's block coder (T.814), added to or taken from `blockStyle`. */
  ht?: boolean;
  /** The code-block style flags. */
  blockStyle?: BlockStyleFlag[];
  /** How HT code-blocks are written over several layers: one HT set each, or several. */
  htSets?: "single" | "multiple";
  /** Decomposition levels, 0 to 32. */
  levels?: number;
  /** Code-block width and height: powers of two from 4 to 1024, at most 4096 samples. */
  codeBlocks?: [number, number];
  /** Precinct size exponents from the lowest resolution up, the last repeating. */
  precincts?: [number, number][];
  /** The quantisation of the irreversible wavelet's coefficients. */
  quantisation?: Quantisation;
  /** The progression order. */
  progression?: Progression;
  /** Progression order changes, in place of the progression order. */
  progressionChanges?: ProgressionChange[];
  /**
   * Second Life's layer schedule, its last lossy layer `rate` times the raw
   * image's bytes. The Second Life preset's is 1/8.
   */
  rate?: number;
  /** The quality layers, one per target, in place of a schedule. */
  layers?: Layer[];
  /** The tile grid. Default: one tile. */
  tiles?: { width: number; height: number; x0?: number; y0?: number };
  /** How tiles are split into tile-parts. */
  tileParts?: "one" | "resolutions" | "layers" | "components";
  /** How layers' bytes are shared out among tiles. */
  tileAllocation?: "global" | "perTile";
  /** Whether the first three components go through the colour transform. Default: where they can. */
  colourTransform?: boolean;
  /** Components' parameters where they differ from the image's. */
  componentParams?: ComponentParams[];
  /** Optional markers and marker segments. */
  markers?: Marker[];
  /** Write every packet's length in the tile-part headers (PLT). */
  packetLengths?: boolean;
  /** The restrictions the codestream declares and keeps to. */
  profile?: "unrestricted" | "profile0" | "profile1";
  /** A region of interest. */
  roi?: Roi;
  /** What the image holds: colour, data, or a normal map. Default colour. */
  content?: "colour" | "data" | "normal";
  /**
   * How each subband's error is weighted: not, chroma down, contrast
   * sensitivity for texels seen close up (`"near"`), or at this many
   * texels a degree.
   */
  weighting?: "off" | "chroma" | "near" | number;
  /** How strongly the weighting applies, 0 to 1. */
  weightingStrength?: number;
  /** How many times alpha's error counts against colour's, 1/64 to 64. */
  alphaWeight?: number;
  /** The mean squared error a sample, in 8-bit code values, at which passes stop being added. */
  qualityCap?: number;
  /** Resize the image to `[width, height]` first (8-bit interleaved images). */
  resize?: [number, number];
  /** Whether the image's rows run bottom to top. */
  flipRows?: boolean;
  /** Leave out an alpha channel that is opaque everywhere (8-bit interleaved images). */
  dropOpaqueAlpha?: boolean;
  /** Fill fully transparent pixels with their neighbours' colour first (8-bit interleaved images). */
  fillTransparent?: boolean;
  /** Comments: text, written in ISO/IEC 8859-15, or binary data. */
  comments?: (string | Uint8Array)[];
  /** Each component's registration offset (CRG), horizontal then vertical. */
  registration?: [number, number][];
  /** Write a JP2 file rather than a raw codestream, with this header. */
  jp2?: boolean | Jp2Options;
  /** For `encode` of a `Uint16Array`: the samples' bits, 1 to 16, default 16. */
  precision?: number;
}

/** One component of a planar image. */
export interface ComponentSource {
  /**
   * Its samples, row after row: up to 8 bits in a Uint8Array, 16 in a
   * Uint16Array, 32 in an Int32Array, 38 in a BigInt64Array.
   */
  data: Uint8Array | Uint8ClampedArray | Uint16Array | Int32Array | BigInt64Array;
  /** Its width in samples. */
  width: number;
  /** Its height in samples. */
  height: number;
  /** Bits a sample. Default 8 for a Uint8Array, 16 for the others. */
  precision?: number;
  /** Whether its samples are signed. */
  signed?: boolean;
  /** Its horizontal subsampling, 1 to 255. */
  dx?: number;
  /** Its vertical subsampling, 1 to 255. */
  dy?: number;
}

/** A planar image: the reference grid's size and offset, and its components. */
export interface ComponentImage {
  width: number;
  height: number;
  x0?: number;
  y0?: number;
  components: ComponentSource[];
}

/** How a resize averages. */
export interface ResizeOptions {
  /** Colour in linear light, normal maps renormalised, data as it is. Default colour. */
  content?: "colour" | "data" | "normal";
}
"#;

#[cfg(feature = "transcode")]
#[wasm_bindgen(typescript_custom_section)]
const TRANSCODE_TYPES: &str = r#"
/** What a transcode writes. */
export interface TranscodeOptions {
  /**
   * `"one"` layer (the default), the input's layers `"kept"` with one HT
   * set a code-block, or `"exact"`: each layer decoding to what the
   * input's does.
   */
  layers?: "one" | "kept" | "exact";
  /** Hold HT magnitudes to MAGB's bound for this B, 8 to 74, dropping passes where it must. */
  magnitudeBound?: number;
}

/** The options of a one-call `transcode`: its parse's and its transcode's. */
export type TranscodeFileOptions = ParseOptions & TranscodeOptions;

/** What a lenient transcode repaired. */
export type Repair =
  | "headers" | "missingTiles" | "packets" | "codeBlocks"
  | "colourTransform" | "colourTransformDepth" | "progressionSampling"
  | "progressionVolumes" | "boxes" | "passedThrough" | "boxesLeftOut"
  | "regionShift" | "backgroundBits";

/** What a transcode did. */
export interface TranscodeReport {
  /** The quality layers the input held whole: 0 only for an HTJ2K prefix that holds none. */
  layersHeld: number;
  /** The quality layers written: of an input passed through, those its headers give. */
  layers: number;
  /** The code-blocks that held a coding pass. */
  codeBlocks: number;
  /** The coding passes dropped to keep to the magnitude bound. */
  passesDropped: number;
  /** The code-blocks that lost a pass to the magnitude bound. */
  codeBlocksDropping: number;
  /** The HT sets written beyond one a code-block. */
  extraHtSets: number;
  /** The code-blocks of which an `"exact"` layer decodes otherwise than the input's. */
  codeBlocksInexact: number;
  /** The MAGB parameter B the output declares. */
  magnitudeBound: number;
  /** What a lenient decode of the input warns of. */
  warnings: Warning[];
  /** What the transcode repaired of those. */
  repairs: Repair[];
}

/** A transcode's output: the HTJ2K codestream or JPH file, and its report. */
export interface Transcoded {
  data: Uint8Array;
  report: TranscodeReport;
}
"#;

#[wasm_bindgen]
extern "C" {
    /// A `ParseOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "ParseOptions")]
    pub type ParseOptions;

    /// A `ProbeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "ProbeOptions")]
    pub type ProbeOptions;

    /// A `DecodeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "DecodeOptions")]
    pub type DecodeOptions;

    /// A `DecodeFileOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "DecodeFileOptions")]
    pub type DecodeFileOptions;

    /// An `Info` object.
    #[wasm_bindgen(typescript_type = "Info")]
    pub type Info;

    /// An array of `Warning` objects.
    #[wasm_bindgen(typescript_type = "Warning[]")]
    pub type Warnings;

    /// A `Reach` object.
    #[wasm_bindgen(typescript_type = "Reach")]
    pub type Reach;

    /// A `DecodedImage` object.
    #[wasm_bindgen(typescript_type = "DecodedImage")]
    pub type DecodedImage;

    /// An array of numbers.
    #[wasm_bindgen(typescript_type = "number[]")]
    pub type Numbers;

    /// An array of pairs of numbers.
    #[wasm_bindgen(typescript_type = "[number, number][]")]
    pub type Pairs;

    /// A `DecodedShape` object.
    #[wasm_bindgen(typescript_type = "DecodedShape")]
    pub type DecodedShape;

    /// A `DecodedPlanes` object.
    #[wasm_bindgen(typescript_type = "DecodedPlanes")]
    pub type DecodedPlanes;

    /// An array of `Component` objects.
    #[wasm_bindgen(typescript_type = "Component[]")]
    pub type Components;

    /// An array of `Comment` objects.
    #[wasm_bindgen(typescript_type = "Comment[]")]
    pub type Comments;
}

#[cfg(feature = "encode")]
#[wasm_bindgen]
extern "C" {
    /// An `EncodeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "EncodeOptions")]
    pub type EncodeOptions;

    /// An image's samples, interleaved.
    #[wasm_bindgen(typescript_type = "Uint8Array | Uint8ClampedArray | Uint16Array")]
    pub type Pixels;

    /// An image's 8-bit samples, interleaved.
    #[wasm_bindgen(typescript_type = "Uint8Array | Uint8ClampedArray")]
    pub type Pixels8;

    /// A `ComponentImage` object.
    #[wasm_bindgen(typescript_type = "ComponentImage")]
    pub type ComponentImage;

    /// A `ResizeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "ResizeOptions")]
    pub type ResizeOptions;
}

#[cfg(feature = "transcode")]
#[wasm_bindgen]
extern "C" {
    /// A `TranscodeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "TranscodeOptions")]
    pub type TranscodeOptions;

    /// A `TranscodeFileOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "TranscodeFileOptions")]
    pub type TranscodeFileOptions;

    /// A `TranscodeReport` object.
    #[wasm_bindgen(typescript_type = "TranscodeReport")]
    pub type TranscodeReport;

    /// A `Transcoded` object.
    #[wasm_bindgen(typescript_type = "Transcoded")]
    pub type Transcoded;
}
