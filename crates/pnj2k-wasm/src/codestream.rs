//! A codestream that holds its file's bytes and is parsed as they arrive.

use pnj2k::{Error, Stream, StreamState};
use wasm_bindgen::prelude::*;

use crate::decode;
use crate::js::{self, Options};
use crate::types::{
    Comments, Components, DecodeOptions, DecodedShape, Info, Numbers, Pairs, ParseOptions, Reach,
    Warnings,
};

/// A JPEG 2000 codestream or JP2 file, parsed as its bytes arrive.
///
/// It holds the bytes it is given, so that a stream copies each chunk into
/// the module once, and a decode copies none. `append` adds a stream's next
/// chunk; until the main header has come whole the codestream waits, and
/// `ready` is false. From then on it decodes: to mid-grey while it holds the
/// main header alone, and to what the data holds once the first tile-part
/// has begun, more with each chunk. `reset` starts the next file, keeping the
/// memory of this one's parse, and its main header where the next file's is
/// the same.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Codestream {
    data: Vec<u8>,
    /// How many of those bytes the codestream was parsed from: fewer than
    /// are held once an append has thrown.
    parsed: usize,
    stream: Stream,
}

impl Codestream {
    /// Parses the data held, as far as it goes, and returns `ready`.
    fn parse(&mut self) -> Result<bool, JsValue> {
        self.stream.update(&self.data).map_err(js::thrown)?;
        self.parsed = self.data.len();
        Ok(self.ready())
    }

    /// The parse, and the data it was made from: without the bytes a parse
    /// has refused since, which a decode would read as more of the file and
    /// a transcode of HTJ2K copies into its output.
    pub(crate) fn parsed(&self) -> Result<(&pnj2k::Codestream, &[u8]), Error> {
        let cs = self.stream.codestream().ok_or(Error::Truncated)?;
        Ok((cs, &self.data[..self.parsed]))
    }
}

#[wasm_bindgen]
impl Codestream {
    /// Starts a codestream, from the file's first bytes if any have come.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` where the bytes are not the start of a JPEG
    /// 2000 file, or break `options.limits`; a `TypeError` or `RangeError`
    /// for an option of the wrong type or out of range.
    #[wasm_bindgen(constructor)]
    pub fn new(
        data: Option<Vec<u8>>,
        options: Option<ParseOptions>,
    ) -> Result<Codestream, JsValue> {
        let options = Options::new(
            options.map_or(JsValue::UNDEFINED, Into::into),
            "options",
            js::PARSE_KEYS,
        )?;
        let (mode, limits) = js::parse_options(&options)?;
        let mut cs = Self {
            data: data.unwrap_or_default(),
            parsed: 0,
            stream: Stream::new(pnj2k::ParseOptions::new().mode(mode).limits(limits)),
        };
        cs.parse()?;
        Ok(cs)
    }

    /// Adds the file's next bytes, and parses what they complete. Returns
    /// `ready`.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` where the data is not a JPEG 2000 file, breaks
    /// the limits, or, in strict mode, is damaged. The bytes are kept all
    /// the same, and the codestream decodes what it did before.
    pub fn append(&mut self, chunk: &[u8]) -> Result<bool, JsValue> {
        self.data.extend_from_slice(chunk);
        self.parse()
    }

    /// Starts another file, from its first bytes if any have come, with the
    /// parse options this codestream was made with.
    ///
    /// The next parse takes the memory of the last, and its main header
    /// where the new file begins with the same bytes: a viewer that decodes
    /// one texture after another keeps one codestream for them all. Returns
    /// `ready`.
    ///
    /// # Errors
    ///
    /// Throws as `append` does.
    pub fn reset(&mut self, data: Option<Vec<u8>>) -> Result<bool, JsValue> {
        self.stream.reset();
        self.data.clear();
        self.parsed = 0;
        match data {
            Some(data) => {
                self.data = data;
                self.parse()
            }
            None => Ok(false),
        }
    }

    /// Whether the main header has come whole, so that a decode can be
    /// made.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn ready(&self) -> bool {
        self.stream.state() != StreamState::Waiting
    }

    /// Whether the data holds the main header and no tile-part yet: a
    /// decode then gives the image's size and format, every sample at the
    /// middle of its range.
    #[wasm_bindgen(getter, js_name = headerOnly)]
    #[must_use]
    pub fn header_only(&self) -> bool {
        self.stream.state() == StreamState::HeaderOnly
    }

    /// The bytes held.
    #[wasm_bindgen(getter, js_name = byteLength)]
    #[must_use]
    pub fn byte_length(&self) -> usize {
        self.data.len()
    }

    /// A summary of the main header, once it has come.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn info(&self) -> Option<Info> {
        self.parsed().ok().map(|(cs, _)| js::info(&cs.info()))
    }

    /// What the parse worked around.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn warnings(&self) -> Warnings {
        js::warnings(self.parsed().map_or(&[], |(cs, _)| cs.warnings()))
    }

    /// The comment marker segments, main header first.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn comments(&self) -> Comments {
        js::comments(self.parsed().map_or(&[], |(cs, _)| cs.comments()))
    }

    /// The components, as the SIZ marker segment describes them.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn components(&self) -> Components {
        js::components(self.parsed().map_or(&[], |(cs, _)| cs.components()))
    }

    /// Each component's registration offset (CRG), horizontal then
    /// vertical, in 65,536ths of its sample separation: empty where the
    /// main header holds none.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn registration(&self) -> Pairs {
        let offsets = self.parsed().map_or(&[][..], |(cs, _)| cs.registration());
        let array: js_sys::Array = offsets
            .iter()
            .map(|&(x, y)| js_sys::Array::of2(&x.into(), &y.into()))
            .collect();
        array.unchecked_into()
    }

    /// The size and pixel format a decode with `options` gives, found from
    /// the headers without decoding.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` with code `"truncated"` where the codestream is
    /// not `ready`, and as a decode with `options` fails for its request;
    /// a `TypeError` or `RangeError` for an option of the wrong type or out
    /// of range.
    #[wasm_bindgen(js_name = decodedShape)]
    pub fn decoded_shape(&self, options: Option<DecodeOptions>) -> Result<DecodedShape, JsValue> {
        let options = js::Options::new(
            options.map_or(JsValue::UNDEFINED, Into::into),
            "options",
            decode::DECODE_KEYS,
        )?;
        let req = decode::request(&options)?;
        let (cs, _) = self.parsed().map_err(js::thrown)?;
        let shape = cs.decoded_shape(&req).map_err(js::thrown)?;
        Ok(js::shape(&shape))
    }

    /// The most resolution levels a decode can discard (`reduce`): the
    /// fewest decomposition levels any tile-component has.
    #[wasm_bindgen(getter, js_name = maxReduce)]
    #[must_use]
    pub fn max_reduce(&self) -> Option<u8> {
        self.parsed().ok().map(|(cs, _)| cs.max_reduce())
    }

    /// The most resolution levels a decode can discard and still give an
    /// image of at least `width` by `height` pixels: what to give `reduce`
    /// for a thumbnail of that size. 0 where the image itself is smaller.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` with code `"truncated"` where the codestream is
    /// not `ready`.
    #[wasm_bindgen(js_name = reduceFor)]
    pub fn reduce_for(&self, width: u32, height: u32) -> Result<u8, JsValue> {
        let (cs, _) = self.parsed().map_err(js::thrown)?;
        Ok(cs.reduce_for(width, height))
    }

    /// How much of the codestream the data holds, found without decoding.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` with code `"truncated"` where the codestream is
    /// not `ready`, and, in strict mode, `"strict"` for a damaged packet.
    pub fn reach(&self) -> Result<Reach, JsValue> {
        let (cs, data) = self.parsed().map_err(js::thrown)?;
        let reach = cs.reach(data).map_err(js::thrown)?;
        Ok(js::reach(&reach))
    }

    /// For each quality layer, the length of the shortest prefix of the
    /// file that holds it and every layer before it at full resolution:
    /// what to fetch for a decode of that many layers.
    ///
    /// # Errors
    ///
    /// Throws as `reach` does.
    #[wasm_bindgen(js_name = layerEnds)]
    pub fn layer_ends(&self) -> Result<Numbers, JsValue> {
        let (cs, data) = self.parsed().map_err(js::thrown)?;
        let ends = cs.layer_ends(data).map_err(js::thrown)?;
        let array: js_sys::Array = ends.iter().map(|&e| JsValue::from(e as f64)).collect();
        Ok(array.unchecked_into())
    }
}
