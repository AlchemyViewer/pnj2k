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
   * 2^reduce, rounding up. Default 0. At most the fewest levels any tile
   * has (`Codestream.minLevels`).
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
   */
  format?: PixelFormat;
  /** Write the last row first, for bottom-up storage. */
  flipRows?: boolean;
  /**
   * Convert colours to sRGB as a JP2 file's colour specification says, and
   * grey to sRGB's greyscale.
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
  /** HTJ2K's block coder (T.814): much faster to encode and decode. */
  ht?: boolean;
  /** Decomposition levels, 0 to 32. */
  levels?: number;
  /** Code-block width and height: powers of two from 4 to 1024, at most 4096 samples. */
  codeBlocks?: [number, number];
  /** The progression order. */
  progression?: Progression;
  /**
   * Second Life's layer schedule, its last lossy layer `rate` times the raw
   * image's bytes. The Second Life preset's is 1/8.
   */
  rate?: number;
  /** The quality layers, one per target, in place of a schedule. */
  layers?: Layer[];
  /** What the image holds: colour, data, or a normal map. Default colour. */
  content?: "colour" | "data" | "normal";
  /** Write a JP2 file rather than a raw codestream. */
  jp2?: boolean;
  /** Whether the image's rows run bottom to top. */
  flipRows?: boolean;
  /** Leave out an alpha channel that is opaque everywhere (8-bit images). */
  dropOpaqueAlpha?: boolean;
  /** Fill fully transparent pixels with their neighbours' colour first (8-bit images). */
  fillTransparent?: boolean;
  /** Write every packet's length in the tile-part headers (PLT). */
  packetLengths?: boolean;
  /** A comment, written in ISO/IEC 8859-15. */
  comment?: string;
  /** The samples' precision in bits, for a `Uint16Array`'s: 1 to 16, default 16. */
  precision?: number;
}

/** What a pnj2k error's `code` says failed. */
export type ErrorCode =
  | "notJpeg2000" | "truncated" | "invalid" | "unsupported"
  | "limitExceeded" | "invalidRequest" | "invalidParameter"
  | "outOfMemory" | "dataMismatch" | "strict" | "cancelled" | "other";

/**
 * The `Error` a parse, decode or encode throws. An option of the wrong type
 * or out of range throws a `TypeError` or a `RangeError` instead.
 */
export interface Pnj2kError extends Error {
  name: "Pnj2kError";
  code: ErrorCode;
  /** For code `"strict"`, what strict mode refused. */
  warning?: Warning;
}
"#;

#[wasm_bindgen]
extern "C" {
    /// A `ParseOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "ParseOptions")]
    pub type ParseOptions;

    /// A `DecodeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "DecodeOptions")]
    pub type DecodeOptions;

    /// A `DecodeFileOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "DecodeFileOptions")]
    pub type DecodeFileOptions;

    /// An `EncodeOptions` object, or `undefined`.
    #[wasm_bindgen(typescript_type = "EncodeOptions")]
    pub type EncodeOptions;

    /// An image's samples, interleaved.
    #[wasm_bindgen(typescript_type = "Uint8Array | Uint8ClampedArray | Uint16Array")]
    pub type Pixels;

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
}
