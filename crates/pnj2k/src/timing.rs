//! The time a decode spends in each stage, with the `timing` feature
//! ([`Decoder::timings`](crate::Decoder::timings)).
//!
//! Each thread that works for a decode keeps a clock: the stage it is in,
//! and when it last changed. Entering a stage ([`scope`]) charges the time
//! since the clock's last change to the stage it was in and makes the new
//! one the clock's; leaving charges the new one and goes back. So each
//! thread's time in a decode is split between the stages with nothing
//! counted twice, however the stages nest: a code-block decoded as a line
//! of the wavelet is pulled through is Tier-1's time, not the wavelet's,
//! which is how the stages are told apart in a decode that runs them line
//! by line.
//!
//! The caller's code that a decode calls, a row sink's and an executor's,
//! is the decode's rest ([`outside`]), whatever it does on the thread:
//! another decode, which keeps a clock of its own, a transcode, or other
//! work a thread pool runs while the decode waits for its jobs.
//!
//! Without the feature a scope holds nothing and its calls do nothing, so
//! the decoder's code is what it was.

/// A stage of a decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Whatever no other stage takes: laying a tile out, memory, waiting
    /// on another thread, and the caller's own code.
    Other,
    /// Packet headers read (Tier-2).
    Parse,
    /// Code-blocks decoded (Tier-1).
    Tier1,
    /// Dequantisation and the inverse wavelet.
    Wavelet,
    /// The colour transform, conversions, samples put into pixels or
    /// planes, and mip levels made.
    Pack,
}

#[cfg(feature = "timing")]
pub(crate) use on::{Sums, outside, scope, session};

#[cfg(feature = "timing")]
pub use on::Timings;

#[cfg(not(feature = "timing"))]
pub(crate) use off::scope;

#[cfg(feature = "timing")]
mod on {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use super::Stage;

    const STAGES: usize = 5;

    /// What the last decode spent in each stage ([`Decoder::timings`]).
    ///
    /// The stages are each the time the decode's threads spent in them,
    /// summed over the threads: on one thread they add up to
    /// [`wall`](Self::wall), and over several they may add up to more. A
    /// decode that runs its stages line by line, as most do, is timed
    /// inside: each stage's time is charged as the decode enters and leaves
    /// it, at the cost of reading the clock at each, some 20 to 40 ns.
    ///
    /// [`Decoder::timings`]: crate::Decoder::timings
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub struct Timings {
        /// The decode call, from entry to return.
        pub wall: Duration,
        /// Packet headers read (Tier-2). `Codestream::parse` and `extend`
        /// are the caller's to time.
        pub parse: Duration,
        /// Code-blocks decoded (Tier-1).
        pub tier1: Duration,
        /// Dequantisation and the inverse wavelet.
        pub wavelet: Duration,
        /// The colour transform, colour conversions, samples put into
        /// pixels or planes, and, with the `rows` feature, mip levels made.
        pub pack: Duration,
        /// The rest: laying tiles out, memory, a decode's threads waiting
        /// on one another, and what a row sink or an executor does of its
        /// own on them.
        pub other: Duration,
    }

    /// Each stage's nanoseconds, summed over the threads of a decode.
    #[derive(Debug, Default)]
    pub(crate) struct Sums([AtomicU64; STAGES]);

    impl Sums {
        /// Every stage at none.
        pub(crate) fn clear(&self) {
            for s in &self.0 {
                s.store(0, Ordering::Relaxed);
            }
        }

        /// The stages, and `wall`.
        pub(crate) fn timings(&self, wall: Duration) -> Timings {
            let at = |s: Stage| Duration::from_nanos(self.0[s as usize].load(Ordering::Relaxed));
            Timings {
                wall,
                parse: at(Stage::Parse),
                tier1: at(Stage::Tier1),
                wavelet: at(Stage::Wavelet),
                pack: at(Stage::Pack),
                other: at(Stage::Other),
            }
        }
    }

    /// A thread's clock while it works for a decode.
    struct Clock {
        sums: Arc<Sums>,
        stage: Stage,
        since: Instant,
        /// Whether the thread runs the caller's code ([`outside`]): a stage
        /// entered there is not this decode's.
        outside: bool,
    }

    impl Clock {
        /// Charges the time since the last change to the stage, from `now`.
        fn charge(&mut self, now: Instant) {
            let ns = now.saturating_duration_since(self.since).as_nanos();
            self.sums.0[self.stage as usize].fetch_add(ns as u64, Ordering::Relaxed);
            self.since = now;
        }
    }

    thread_local! {
        static CLOCK: RefCell<Option<Clock>> = const { RefCell::new(None) };
    }

    /// Makes `stage` the thread's clock's, giving the one it was in, where
    /// the thread has a clock.
    fn switch(stage: Stage) -> Option<Stage> {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            let clock = c.as_mut().filter(|clock| !clock.outside)?;
            clock.charge(Instant::now());
            Some(std::mem::replace(&mut clock.stage, stage))
        })
    }

    /// A stage entered, left as the scope is dropped.
    #[must_use]
    pub(crate) struct Scope(Option<Stage>);

    /// Enters `stage` until the scope is dropped, on a thread that works
    /// for a timed decode; nothing elsewhere.
    #[inline]
    pub(crate) fn scope(stage: Stage) -> Scope {
        Scope(switch(stage))
    }

    impl Drop for Scope {
        #[inline]
        fn drop(&mut self) {
            if let Some(stage) = self.0 {
                switch(stage);
            }
        }
    }

    /// The caller's code called, until dropped.
    #[must_use]
    pub(crate) struct Outside(Option<Stage>);

    /// Takes the thread out of its decode's stages until dropped, while it
    /// runs code of the caller's: its time is the decode's rest, and a
    /// stage that code enters is nothing to the decode.
    pub(crate) fn outside() -> Outside {
        let stage = switch(Stage::Other);
        if stage.is_some() {
            set_outside(true);
        }
        Outside(stage)
    }

    fn set_outside(outside: bool) {
        CLOCK.with(|c| {
            if let Some(clock) = c.borrow_mut().as_mut() {
                clock.outside = outside;
            }
        });
    }

    impl Drop for Outside {
        fn drop(&mut self) {
            if let Some(stage) = self.0 {
                set_outside(false);
                switch(stage);
            }
        }
    }

    /// A thread's clock for a decode, from `stage`, until dropped.
    #[must_use]
    pub(crate) struct Session {
        /// The clock the thread had, of the decode whose call of the
        /// caller's code led here, given back as this ends.
        previous: Option<Clock>,
        /// Whether the thread already worked for this decode, and keeps
        /// its clock.
        nested: bool,
        /// When the clock started, and when it stopped where that is
        /// before the session is dropped ([`end`](Self::end)).
        started: Instant,
        ended: Option<Instant>,
    }

    /// Starts the thread's clock for the decode whose stages `sums` adds
    /// up, in `stage`: on the decode's own thread, and on each thread as
    /// it runs one of the decode's jobs. A thread already working for the
    /// decode, running a job of it, keeps the clock it has.
    ///
    /// What another decode takes of a thread that [waits](outside) for it
    /// is the waiting one's rest; what a job of the waiting decode itself
    /// takes is in that job's stages, and is not its rest too.
    pub(crate) fn session(sums: &Arc<Sums>, stage: Stage) -> Session {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            let now = Instant::now();
            if c.as_ref()
                .is_some_and(|clock| !clock.outside && Arc::ptr_eq(&clock.sums, sums))
            {
                return Session {
                    previous: None,
                    nested: true,
                    started: now,
                    ended: None,
                };
            }
            let mut previous = c.replace(Clock {
                sums: Arc::clone(sums),
                stage,
                since: now,
                outside: false,
            });
            if let Some(p) = &mut previous {
                p.charge(now);
            }
            Session {
                previous,
                nested: false,
                started: now,
                ended: None,
            }
        })
    }

    impl Session {
        /// Whether the thread already worked for the decode, and this
        /// session starts nothing.
        pub(crate) fn nested(&self) -> bool {
            self.nested
        }

        /// Ends the session, giving the time it took: from the moment its
        /// clock started to the moment it stopped, so that on one thread
        /// what it charged comes to just that.
        pub(crate) fn end(mut self) -> Duration {
            let now = Instant::now();
            self.ended = Some(now);
            now.saturating_duration_since(self.started)
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            if self.nested {
                return;
            }
            CLOCK.with(|c| {
                let mut c = c.borrow_mut();
                let now = self.ended.unwrap_or_else(Instant::now);
                let mut previous = self.previous.take();
                if let Some(clock) = c.as_mut() {
                    clock.charge(now);
                    // Charged above: the same decode's, from here on.
                    if let Some(p) = &mut previous
                        && Arc::ptr_eq(&p.sums, &clock.sums)
                    {
                        p.since = now;
                    }
                }
                *c = previous;
            });
        }
    }
}

#[cfg(not(feature = "timing"))]
mod off {
    use super::Stage;

    /// Nothing, without the `timing` feature.
    pub(crate) struct Scope;

    #[inline(always)]
    pub(crate) fn scope(_: Stage) -> Scope {
        Scope
    }
}
