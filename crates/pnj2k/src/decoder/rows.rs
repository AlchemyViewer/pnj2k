//! A decode whose rows are handed out a band at a time
//! ([`Decoder::decode_rows`]).

use super::{Decoder, Shape, shape};
use crate::codestream::Codestream;
use crate::output::{Decoded, ImageMut};
use crate::rows::{BAND, Outlet, RowSink};
use crate::{DecodeRequest, Error};

impl Decoder {
    /// Decodes as [`decode_into`](Self::decode_into) does, handing the
    /// image's rows to `sink` four at a time, top to bottom.
    ///
    /// Every row comes once, a band of four rows from a row that is a
    /// multiple of four. The rows are 8-bit pixels of the format the request
    /// asks for or its components give ([`Codestream::decoded_shape`]). The
    /// image is decoded first and handed out from there.
    ///
    /// # Errors
    ///
    /// As [`decode_into`](Self::decode_into); [`Error::InvalidRequest`]
    /// where the request flips rows, asks for a format of 16-bit samples or
    /// RGBA of fewer channels than four, or gives an image with no pixels;
    /// and the error the sink gives, which ends the decode.
    pub fn decode_rows(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        sink: &mut dyn RowSink,
    ) -> Result<Decoded, Error> {
        let shape = rows_shape(cs, req)?;
        self.rows_whole(cs, data, req, &shape, sink)
    }

    /// Decodes the image whole, then hands out its rows a band at a time.
    fn rows_whole(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        req: &DecodeRequest<'_>,
        shape: &Shape,
        sink: &mut dyn RowSink,
    ) -> Result<Decoded, Error> {
        let (width, height) = (shape.width, shape.height);
        let channels = shape.format.channels();
        let stride = width as usize * channels;
        let len = stride
            .checked_mul(height as usize)
            .ok_or(Error::OutOfMemory)?;
        let mut image = Vec::new();
        image.try_reserve_exact(len)?;
        image.resize(len, 0);
        let req = req.clone().format(shape.format);
        let out = ImageMut::new(&mut image, width, height, stride);
        let decoded = self.decode_into(cs, data, &req, out)?;
        let mut outlet = Outlet::new(sink, shape.format, width);
        for top in (0..height).step_by(BAND as usize) {
            let count = BAND.min(height - top);
            outlet.base_band(top, count, &image[top as usize * stride..], stride)?;
        }
        Ok(decoded)
    }
}

/// The shape of a decode of `req` whose rows are handed out, checked.
fn rows_shape(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<Shape, Error> {
    if req.flip_rows {
        return Err(Error::InvalidRequest("rows handed out are not flipped"));
    }
    let shape = shape(cs, req)?;
    if shape.format.bits() != 8 {
        return Err(Error::InvalidRequest("rows are handed out as 8-bit pixels"));
    }
    if shape.rgba {
        return Err(Error::InvalidRequest(
            "rows are handed out in the channels the components give",
        ));
    }
    if shape.width == 0 || shape.height == 0 {
        return Err(Error::InvalidRequest("the image has no pixels"));
    }
    Ok(shape)
}
