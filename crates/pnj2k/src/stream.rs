//! A file parsed as its bytes arrive.

use crate::{Codestream, Error, ParseOptions, Warning};

/// A file parsed as its bytes arrive, and the next file after it.
///
/// A program that fetches a file piece by piece hands [`update`](Self::update)
/// everything that has come so far, from the file's first byte, each time
/// more arrives. [`codestream`](Self::codestream) then gives what a
/// [`Decoder`](crate::Decoder) decodes: nothing until the main header is
/// whole, then mid-grey at the image's size, then the image, sharper with
/// each update. [`reset`](Self::reset) begins the next file.
///
/// Like a [`Codestream`], a stream holds no reference to the data, so the
/// buffer may be reallocated between calls. It does not keep the file: only
/// a copy of the main header, of up to 4 KiB, to compare the next file's
/// with.
///
/// # When the fetch ends
///
/// A stream cannot tell a file that is still arriving from one that was cut
/// short. If no more bytes will come and the state is still
/// [`StreamState::Waiting`], the file holds no image.
///
/// # What it saves
///
/// Each update past the first that reads a tile-part extends the parse
/// ([`Codestream::extend`]), which keeps the packets already read. The first
/// such update of a file parses it in place of the file before
/// ([`Codestream::parse_again`]), which reuses its memory.
///
/// # Strict mode
///
/// Strict mode judges each update's data as if it were the whole file. So a
/// strict stream never gives [`StreamState::HeaderOnly`], and an update
/// whose data ends inside the packet data of a tile-part that gives its
/// length fails with [`Error::Strict`]`(`[`Warning::LengthPastEnd`]`)`,
/// which may be damage or only a file still arriving. A later update with
/// more of the file can succeed. Where the data ends anywhere else before
/// the file does, the stream waits: in a tile-part of length 0, too, which
/// runs to the end of the codestream.
///
/// # Examples
///
/// ```
/// use pnj2k::{DecodeRequest, Decoder, Mode, Stream};
///
/// // Two 8x8 textures, encoded as Second Life uploads them.
/// let texture = |level: u8| {
///     pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
///         .encode(&pnj2k::ImageRef::new(&[level; 64], 8, 8, 8, 1))
/// };
/// let files = [texture(64)?, texture(192)?];
///
/// // One stream and one decoder for every texture.
/// let mut stream = Stream::new(Mode::Lenient);
/// let mut decoder = Decoder::new();
/// for file in &files {
///     stream.reset();
///     let mut data = Vec::new();
///     for chunk in file.chunks(50) {
///         data.extend_from_slice(chunk);
///         stream.update(&data)?;
///         let Some(cs) = stream.codestream() else {
///             continue; // the main header is not whole yet
///         };
///         let image = decoder.decode(cs, &data, &DecodeRequest::new())?;
///         assert_eq!((image.width(), image.height()), (8, 8));
///         if cs.reach(&data)?.is_complete() {
///             break; // every packet has come
///         }
///     }
/// }
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Stream {
    options: ParseOptions,
    state: StreamState,
    /// What the state's parse gave: none while waiting alone.
    current: Option<Codestream>,
    /// An earlier file's parse, which this file's first whole parse is made
    /// in place of: none once that has been made.
    spare: Option<Codestream>,
}

/// How far the parse of a [`Stream`]'s file has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StreamState {
    /// The main header has not come whole, so there is nothing to decode.
    Waiting,
    /// The main header has come, and nothing after it.
    ///
    /// The codestream is the one
    /// [`Codestream::parse_main_header`] gives: it decodes to mid-grey, at
    /// the image's size and in its pixel format. More of the main header may
    /// follow.
    HeaderOnly,
    /// The main header has ended, as [`Codestream::parse`] needs it to.
    ///
    /// The codestream decodes to what the data holds of the image.
    Parsed,
}

/// Whether `e` says only that the data ends before the main header does, or
/// in strict mode before the codestream does.
fn ends_too_soon(e: &Error) -> bool {
    matches!(e, Error::Truncated | Error::Strict(Warning::Truncated))
}

impl Stream {
    /// A stream that parses each file with `options`: a
    /// [`Mode`](crate::Mode), [`Limits`](crate::Limits), or
    /// [`ParseOptions`] for both, as [`Codestream::parse`] takes them.
    #[must_use]
    pub fn new(options: impl Into<ParseOptions>) -> Self {
        Self {
            options: options.into(),
            state: StreamState::Waiting,
            current: None,
            spare: None,
        }
    }

    /// Parses `data`, the file from its first byte as far as it has come,
    /// and gives the state that leaves the stream in.
    ///
    /// Data that ends before the main header does is not an error: the
    /// stream waits for more.
    ///
    /// # After an error
    ///
    /// The stream stays as it was. It keeps its state and its codestream,
    /// which still decodes the data of the last update that succeeded or a
    /// longer prefix of the file, and the next update tries again.
    ///
    /// In lenient mode an error from the file is nearly always final: stop
    /// fetching, and [`reset`](Self::reset) for the next file.
    /// [`Error::DataMismatch`] and [`Error::OutOfMemory`] are not the file's
    /// fault. In strict mode more data may clear the error (see
    /// [Strict mode](Self#strict-mode)).
    ///
    /// # Errors
    ///
    /// As [`Codestream::parse`], but for data that ends too soon.
    /// [`Error::DataMismatch`] where the state is not
    /// [`StreamState::Waiting`] and `data` does not begin with the data of
    /// the last update that succeeded: it is shorter, or another file's.
    /// While waiting there is no parse to compare it with. In strict mode,
    /// [`Error::Strict`] for damaged packets.
    pub fn update(&mut self, data: &[u8]) -> Result<StreamState, Error> {
        if let Some(cs) = &mut self.current {
            if self.state == StreamState::Parsed {
                cs.extend(data)?;
                return Ok(self.state);
            }
            cs.check_data(data)?;
        }
        // A parse again leaves the codestream it fails on as it was.
        let parsed = match self.spare.as_mut().or(self.current.as_mut()) {
            Some(cs) => cs.parse_again(data),
            None => Codestream::parse(data, self.options).map(|cs| self.current = Some(cs)),
        };
        match parsed {
            Ok(()) => {
                if let Some(cs) = self.spare.take() {
                    self.current = Some(cs);
                }
                self.state = StreamState::Parsed;
            }
            Err(e) if ends_too_soon(&e) => {
                match Codestream::parse_main_header(data, self.options) {
                    Ok(cs) => {
                        self.current = Some(cs);
                        self.state = StreamState::HeaderOnly;
                    }
                    Err(e) if ends_too_soon(&e) => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
        Ok(self.state)
    }

    /// How far the file's parse has come: what the last
    /// [`update`](Self::update) that succeeded gave.
    #[must_use]
    pub fn state(&self) -> StreamState {
        self.state
    }

    /// How many of the file's bytes the [`codestream`](Self::codestream)
    /// was parsed from: the length of the data the last
    /// [`update`](Self::update) that succeeded took. 0 while the stream is
    /// [waiting](StreamState::Waiting).
    ///
    /// A program that goes on adding to its buffer after an update has
    /// failed hands a decode or a transcode these first bytes of it, and
    /// not the ones the stream refused.
    #[must_use]
    pub fn parsed_len(&self) -> usize {
        self.current.as_ref().map_or(0, |cs| cs.data_len)
    }

    /// The codestream parsed from the data so far, or `None` while the
    /// stream is [waiting](StreamState::Waiting).
    ///
    /// Give it to a decode, or to its own [`reach`](Codestream::reach) or
    /// [`layer_ends`](Codestream::layer_ends), with the data last given to
    /// [`update`](Self::update).
    #[must_use]
    pub fn codestream(&self) -> Option<&Codestream> {
        self.current.as_ref()
    }

    /// Begins another file, with the same options, keeping the memory of the
    /// last file's parse for it.
    ///
    /// The stream waits again: the next [`update`](Self::update) takes the
    /// new file from its first byte. To free the memory, drop the stream.
    pub fn reset(&mut self) {
        // A spare left is an earlier file's whole parse, which the next is
        // better made in place of than a main header alone.
        let current = self.current.take();
        self.spare = self.spare.take().or(current);
        self.state = StreamState::Waiting;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codestream::HEADERS_TAKEN;
    use crate::encode::Tiles;
    use crate::jp2::Jp2;
    use crate::{DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Limits, Mode};

    const MODES: [Mode; 2] = [Mode::Lenient, Mode::Strict];

    /// A 40x24 colour image encoded with `params`, its samples varied by
    /// `seed` alone, so that every seed gives the same main header.
    fn encode(params: EncodeParams, seed: u32) -> Vec<u8> {
        let pixels: Vec<u8> = (0..40 * 24 * 3)
            .map(|i| ((i * 7 + seed * 31) % 251) as u8)
            .collect();
        Encoder::new(params)
            .encode(&ImageRef::new(&pixels, 40, 24, 40 * 3, 3))
            .unwrap()
    }

    fn raw(seed: u32) -> Vec<u8> {
        encode(EncodeParams::second_life(), seed)
    }

    fn jp2() -> Vec<u8> {
        let params = EncodeParams::second_life().into_builder().jp2(Jp2::new());
        encode(params.build().unwrap(), 1)
    }

    /// Four tiles, so that a prefix ends between tile-parts and inside
    /// their headers.
    fn tiled() -> Vec<u8> {
        let params = EncodeParams::second_life()
            .into_builder()
            .tiles(Tiles::new(24, 16));
        encode(params.build().unwrap(), 2)
    }

    /// A JP2 file with a box after its codestream's.
    fn jp2_and_a_box() -> Vec<u8> {
        let mut file = jp2();
        file.extend_from_slice(b"\0\0\0\x0Cxml <a/>");
        file
    }

    /// Where the main header of `data` ends.
    fn header_end(data: &[u8]) -> usize {
        data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap()
    }

    fn stream(mode: Mode) -> Stream {
        Stream::new(mode)
    }

    /// What the calls a stream makes give of a prefix on their own: the
    /// state and a codestream, or the error.
    fn by_hand(data: &[u8], mode: Mode) -> Result<(StreamState, Option<Codestream>), Error> {
        match Codestream::parse(data, mode) {
            Ok(cs) => return Ok((StreamState::Parsed, Some(cs))),
            Err(e) if ends_too_soon(&e) => {}
            Err(e) => return Err(e),
        }
        match Codestream::parse_main_header(data, mode) {
            Ok(cs) => Ok((StreamState::HeaderOnly, Some(cs))),
            Err(e) if ends_too_soon(&e) => Ok((StreamState::Waiting, None)),
            Err(e) => Err(e),
        }
    }

    /// Holds a stream's codestream to one parsed on its own: what it says of
    /// itself, its reach and layer ends, and the decode of each.
    fn assert_same(got: &Codestream, want: &Codestream, data: &[u8], decoder: &mut Decoder) {
        let n = data.len();
        assert_eq!(got.info(), want.info(), "{n} bytes");
        assert_eq!(got.warnings(), want.warnings(), "{n} bytes");
        assert_eq!(got.components(), want.components(), "{n} bytes");
        assert_eq!(got.max_reduce(), want.max_reduce(), "{n} bytes");
        assert_eq!(got.reach(data), want.reach(data), "{n} bytes");
        assert_eq!(got.layer_ends(data), want.layer_ends(data), "{n} bytes");
        for reduce in [0, 2] {
            let req = DecodeRequest::new().reduce(reduce);
            assert_eq!(
                decoder.decode(got, data, &req),
                Decoder::new().decode(want, data, &req),
                "{n} bytes, discard {reduce}"
            );
        }
    }

    /// For every prefix length of a raw codestream, a tiled one and JP2
    /// files, in both modes, a stream gives what the calls it makes give on
    /// their own: grown a byte at a time, and given the prefix at once, new
    /// or after another file. An error leaves the state as it was.
    #[test]
    fn every_prefix_gives_what_the_calls_give() {
        let before = raw(9);
        for (name, file) in [
            ("raw", raw(0)),
            ("tiled", tiled()),
            ("jp2", jp2()),
            ("jp2 and a box", jp2_and_a_box()),
        ] {
            for mode in MODES {
                let (mut grown, mut kept) = (stream(mode), stream(mode));
                let mut decoder = Decoder::new();
                let mut last = StreamState::Waiting;
                let mut states = Vec::new();
                for n in 0..=file.len() {
                    let data = &file[..n];
                    let want = by_hand(data, mode);
                    let mut anew = stream(mode);
                    kept.reset();
                    kept.update(&before).unwrap();
                    kept.reset();
                    let state = want.as_ref().map(|w| w.0).map_err(Clone::clone);
                    for s in [&mut anew, &mut kept, &mut grown] {
                        let before = s.parsed_len();
                        assert_eq!(s.update(data), state, "{name}, {mode:?}, {n} bytes");
                        let parsed = match state {
                            Ok(StreamState::Waiting) => 0,
                            Ok(_) => n,
                            Err(_) => before,
                        };
                        assert_eq!(s.parsed_len(), parsed, "{name}, {mode:?}, {n} bytes");
                    }
                    last = state.clone().unwrap_or(last);
                    assert_eq!(grown.state(), last, "{name}, {mode:?}, {n} bytes");
                    if states.last() != Some(&last) {
                        states.push(last);
                    }
                    let Ok((_, want)) = want else {
                        assert_eq!(anew.state(), StreamState::Waiting);
                        continue;
                    };
                    for s in [&anew, &kept, &grown] {
                        match (s.codestream(), &want) {
                            (Some(got), Some(want)) => assert_same(got, want, data, &mut decoder),
                            (got, want) => assert_eq!(got.is_some(), want.is_some()),
                        }
                    }
                }
                let through: &[StreamState] = match mode {
                    Mode::Lenient => &[
                        StreamState::Waiting,
                        StreamState::HeaderOnly,
                        StreamState::Parsed,
                    ],
                    Mode::Strict => &[StreamState::Waiting, StreamState::Parsed],
                };
                assert_eq!(states, through, "{name}, {mode:?}");
            }
        }
    }

    /// Every start of either signature too short to tell waits, in both
    /// modes, of a first file and a later one; what begins neither fails.
    #[test]
    fn a_signature_cut_short_waits() {
        let jp2 = &jp2()[..12];
        for mode in MODES {
            for signature in [&[0xFF, 0x4F, 0xFF, 0x51][..], jp2] {
                let mut later = stream(mode);
                later.update(&raw(0)).unwrap();
                later.reset();
                let mut first = stream(mode);
                for n in 0..signature.len() {
                    for s in [&mut first, &mut later] {
                        assert_eq!(s.update(&signature[..n]), Ok(StreamState::Waiting));
                        assert!(s.codestream().is_none());
                    }
                }
            }
            assert_eq!(stream(mode).update(&[1, 2, 3]), Err(Error::NotJpeg2000));
        }
    }

    /// Once the main header is out, data that is shorter or begins otherwise
    /// is a mismatch, and the stream goes on with its own file after it.
    /// While it waits, nothing is compared.
    #[test]
    fn other_data_is_a_mismatch_once_the_header_is_out() {
        let (file, other) = (raw(0), tiled());
        let end = header_end(&file);
        let mut s = stream(Mode::Lenient);
        assert_eq!(s.update(&other[..20]), Ok(StreamState::Waiting));
        for (n, state) in [
            (end, StreamState::HeaderOnly),
            (end + 60, StreamState::Parsed),
        ] {
            assert_eq!(s.update(&file[..n]), Ok(state));
            let mut changed = file.clone();
            changed[n - 1] ^= 1;
            let others: [&[u8]; 4] = [&file[..n - 1], &other, &changed, &[]];
            for data in others {
                assert_eq!(s.update(data), Err(Error::DataMismatch), "{state:?}");
                assert_eq!(s.state(), state);
                let reach = s.codestream().unwrap().reach(&file[..n]);
                assert!(!reach.unwrap().is_complete());
            }
        }
        assert_eq!(s.update(&file), Ok(StreamState::Parsed));
        let reach = s.codestream().unwrap().reach(&file).unwrap();
        assert!(reach.is_complete());
    }

    /// An error in what follows the main header read alone leaves that
    /// header, which still decodes, and every later update gives the error
    /// again until the next file.
    #[test]
    fn an_error_leaves_the_header_it_had() {
        let file = raw(0);
        let end = header_end(&file);
        // A COC of a component the image does not have, ahead of the SOT.
        let coc = [0xFF, 0x53, 0, 9, 200, 0, 5, 4, 4, 0, 1];
        let bad = [&file[..end], &coc, &file[end..]].concat();
        let want = Error::Invalid {
            what: "COC component index",
            offset: end,
        };
        let mut s = stream(Mode::Lenient);
        assert_eq!(s.update(&bad[..end]), Ok(StreamState::HeaderOnly));
        for data in [&bad[..end + coc.len()], &bad] {
            assert_eq!(s.update(data), Err(want.clone()));
            assert_eq!(s.state(), StreamState::HeaderOnly);
            assert_eq!(s.parsed_len(), end);
            let cs = s.codestream().unwrap();
            let image = Decoder::new()
                .decode(cs, data, &DecodeRequest::new())
                .unwrap();
            assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
        }
        s.reset();
        assert_eq!((s.state(), s.parsed_len()), (StreamState::Waiting, 0));
        assert_eq!(s.update(&file), Ok(StreamState::Parsed));
        assert_eq!(s.parsed_len(), file.len());
    }

    /// A stream's limits hold for each file, and to the header alone, given
    /// by themselves and with a mode.
    #[test]
    fn the_limits_hold_for_every_file() {
        let file = raw(0);
        let narrow = Limits::default().max_width(39);
        let strict = ParseOptions::new().mode(Mode::Strict).limits(narrow);
        for n in [header_end(&file), file.len()] {
            for mut s in [Stream::new(narrow), Stream::new(strict)] {
                for _ in 0..2 {
                    let refused = s.update(&file[..n]);
                    assert!(
                        matches!(refused, Err(Error::LimitExceeded { limit: 39, .. })),
                        "{refused:?}"
                    );
                    s.reset();
                }
            }
        }
    }

    /// A file's first whole parse takes the main header of the file before
    /// again, where that was parsed in place of another: at once, after its
    /// own header alone, after a file of which only the header came, and
    /// after one that came in pieces.
    #[test]
    fn a_reset_keeps_the_main_header() {
        let files = [raw(0), raw(1)];
        let end = header_end(&files[0]);
        assert_eq!(files[0][..end + 4], files[1][..end + 4]);
        let mut s = stream(Mode::Lenient);
        // Nothing to parse in place of, then a parse that keeps its header.
        for file in &files {
            s.update(file).unwrap();
            s.reset();
        }
        let taken = HEADERS_TAKEN.get();
        s.update(&files[0]).unwrap();
        assert_eq!(HEADERS_TAKEN.get() - taken, 1);
        s.reset();
        for _ in 0..2 {
            assert_eq!(s.update(&files[1][..end]), Ok(StreamState::HeaderOnly));
            s.reset();
        }
        assert_eq!(s.update(&files[1][..end]), Ok(StreamState::HeaderOnly));
        assert_eq!(s.update(&files[1]), Ok(StreamState::Parsed));
        assert_eq!(HEADERS_TAKEN.get() - taken, 2);
        for file in [&files[0], &files[1], &files[0]] {
            s.reset();
            for cut in [end, end + 40, end + 80, file.len()] {
                s.update(&file[..cut]).unwrap();
            }
        }
        assert_eq!(HEADERS_TAKEN.get() - taken, 5);
    }
}
