//! Which types cross threads, checked as the test compiles: a parsed
//! codestream is shared by any number of decoding threads, a decoder or an
//! encoder moves to the thread that uses it, and what a call takes or
//! gives may go to any thread and be shared there.

const fn send<T: Send>() {}

const fn send_sync<T: Send + Sync>() {}

const _: () = {
    send_sync::<pnj2k::Codestream>();
    send::<pnj2k::Decoder>();
    send::<pnj2k::Encoder>();

    // What a call takes.
    send_sync::<pnj2k::DecodeRequest<'static>>();
    send_sync::<pnj2k::EncodeParams>();
    send_sync::<pnj2k::ImageRef<'static>>();
    send_sync::<pnj2k::ImageMut<'static>>();
    send_sync::<pnj2k::Limits>();

    // What a call gives.
    send_sync::<pnj2k::Info>();
    send_sync::<pnj2k::Component>();
    send_sync::<pnj2k::Comment>();
    send_sync::<pnj2k::Jp2Header>();
    send_sync::<pnj2k::DecodedShape>();
    send_sync::<pnj2k::Image>();
    send_sync::<pnj2k::Decoded>();
    send_sync::<pnj2k::Planes>();
    send_sync::<pnj2k::Plane>();
    send_sync::<pnj2k::Reach>();
    send_sync::<pnj2k::Error>();
    send_sync::<pnj2k::Warning>();
    #[cfg(feature = "unstable-measure")]
    send_sync::<pnj2k::Report>();
};
