//! hayro-jpeg2000, a pure-Rust decoder.

use hayro_jpeg2000::{DecodeSettings, DecoderContext, Image};

use crate::{Decoder, Error, Pixels, facts};

/// hayro-jpeg2000 as a [`Decoder`].
#[derive(Debug, Default)]
pub struct Hayro;

impl Decoder for Hayro {
    fn name(&self) -> &'static str {
        "hayro-jpeg2000"
    }

    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error> {
        // hayro takes the resolution wanted rather than a level count, and
        // discards as many levels as halve the image to it.
        let facts = facts::read(data).ok_or_else(|| Error::new("no codestream headers"))?;
        let target = (reduce > 0).then(|| {
            (
                (facts.width >> reduce).max(1),
                (facts.height >> reduce).max(1),
            )
        });
        let settings = DecodeSettings {
            target_resolution: target,
            ..DecodeSettings::default()
        };
        let image = Image::new(data, &settings).map_err(|e| Error::new(format!("{e:?}")))?;
        let (width, height) = (image.width(), image.height());
        let mut context = DecoderContext::default();
        let decoded = image
            .decode(&mut context)
            .map_err(|e| Error::new(format!("{e:?}")))?;
        let channels = decoded.components().len() as u32;
        Ok(Pixels {
            width,
            height,
            channels,
            data: decoded
                .data_u8()
                .map_err(|e| Error::new(format!("{e:?}")))?,
        })
    }
}
