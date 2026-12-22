//! Pools of threads that decoders, encoders and transcoders share, and a
//! decode's, an encode's or a transcode's share of one.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::Builder;
#[cfg(feature = "parallel")]
use std::thread::JoinHandle;

use pnj2k::decode::Executor;

use crate::ffi::catch;

/// The threads the machine runs at once, asked of the system once: the
/// answer can cost a read of several files, which a decode of a small image
/// on one thread would otherwise pay each time.
pub(crate) fn most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| std::thread::available_parallelism().map_or(1, usize::from))
}

/// A rayon pool that has no thread left once it is dropped.
///
/// rayon tells a dropped pool's threads to end and does not wait for them,
/// and one still running the library's code when a program unloads the
/// library crashes it.
#[cfg(feature = "parallel")]
#[derive(Debug)]
pub(crate) struct Kept {
    /// Before `_started`, as fields are dropped in order: the threads end
    /// once this is dropped, and only then can be waited for.
    pool: rayon::ThreadPool,
    _started: Started,
}

/// The threads of a pool, waited for as they are dropped.
#[cfg(feature = "parallel")]
#[derive(Debug)]
struct Started(Vec<JoinHandle<()>>);

#[cfg(feature = "parallel")]
impl Drop for Started {
    fn drop(&mut self) {
        for thread in self.0.drain(..) {
            // A thread that panicked has ended too.
            let _ = thread.join();
        }
    }
}

#[cfg(feature = "parallel")]
impl Kept {
    /// The pool `builder` describes, or `None` where the system does not
    /// start its threads.
    pub(crate) fn new(builder: rayon::ThreadPoolBuilder) -> Option<Self> {
        // Where only some of the threads start, rayon tells those to end.
        let mut started = Started(Vec::new());
        let pool = builder
            // As rayon starts its threads, but keeping hold of them.
            .spawn_handler(|thread| {
                let mut builder = Builder::new();
                if let Some(name) = thread.name() {
                    builder = builder.name(name.to_owned());
                }
                started.0.push(builder.spawn(|| thread.run())?);
                Ok(())
            })
            .build()
            .ok()?;
        Some(Self {
            pool,
            _started: started,
        })
    }

    /// The pool, to run jobs on.
    pub(crate) fn pool(&self) -> &rayon::ThreadPool {
        &self.pool
    }
}

/// Threads started for each set of jobs, as `ScopedThreads` starts them, and
/// none left once the set is done.
///
/// A scope waits for its threads' jobs alone, and each thread runs the
/// library's code for a moment after its own: long enough to crash a program
/// that unloads the library. Waiting costs a decode on 4 threads some 50 to
/// 100 microseconds, which `ScopedThreads` spares the Rust programs that never
/// unload it, and a pool that keeps its threads spares every one.
#[derive(Debug)]
pub(crate) struct JoinedThreads {
    threads: usize,
}

impl JoinedThreads {
    /// `threads` threads, the caller's among them.
    pub(crate) fn new(threads: usize) -> Self {
        Self { threads }
    }
}

impl Executor for JoinedThreads {
    fn threads(&self) -> usize {
        self.threads
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        std::thread::scope(|scope| {
            let mut started = Vec::with_capacity(count.saturating_sub(1));
            // Caught, so that every thread is waited for whichever job panics.
            let mut ended = catch_unwind(AssertUnwindSafe(|| {
                for i in 1..count {
                    match Builder::new().spawn_scoped(scope, move || job(i)) {
                        Ok(thread) => started.push(thread),
                        // The system has no thread to give. A worker run
                        // before the transform decodes what it can and
                        // returns, as the trait allows.
                        Err(_) => job(i),
                    }
                }
                if count > 0 {
                    job(0);
                }
            }));
            for thread in started {
                ended = ended.and(thread.join());
            }
            if let Err(panic) = ended {
                resume_unwind(panic);
            }
        });
    }
}

/// A pool of threads that any number of decoders decode on at once, and
/// encoders encode and transcoders transcode on.
///
/// Decodes, encodes and transcodes given one pool share its threads between
/// them, where decoders, encoders and transcoders with threads of their own
/// would each run as many as their calls ask for. An opaque handle: any
/// number of threads may decode, encode and transcode on it at once, and it
/// is freed once, on any thread, with `pnj2k_pool_free`.
#[derive(Debug)]
pub struct pnj2k_pool {
    /// The most threads a decode on the pool spreads over.
    threads: usize,
    /// The pool's threads; `None` where they could not be started, and the
    /// pool lends its decodes threads to start instead.
    #[cfg(feature = "parallel")]
    kept: Option<Kept>,
    /// The threads no decode has borrowed, of those the pool lends where it
    /// keeps none: one fewer than `threads`, a decode's caller being one.
    spare: AtomicUsize,
}

impl pnj2k_pool {
    /// A pool of `threads` threads, which it keeps where `keep` is set and
    /// the crate has its `parallel` feature, and otherwise lends.
    pub(crate) fn new(threads: usize, keep: bool) -> Self {
        let threads = threads.max(1);
        #[cfg(not(feature = "parallel"))]
        let _ = keep;
        #[cfg(feature = "parallel")]
        let kept = (keep && threads > 1)
            .then(|| {
                Kept::new(
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .thread_name(|i| format!("pnj2k-pool-{i}")),
                )
            })
            .flatten();
        Self {
            threads,
            #[cfg(feature = "parallel")]
            kept,
            spare: AtomicUsize::new(threads - 1),
        }
    }

    /// A decode's share of the pool, of at most `threads` threads and of
    /// every one where `threads` is 0; `None` where the decode runs on its
    /// caller's thread alone.
    pub(crate) fn share(&self, threads: u32) -> Option<Share<'_>> {
        let threads = match threads {
            0 => self.threads,
            n => (n as usize).min(self.threads),
        };
        if threads <= 1 {
            return None;
        }
        #[cfg(feature = "parallel")]
        if let Some(kept) = &self.kept {
            let pool = kept.pool();
            return Some(Share(Shared::Kept { pool, threads }));
        }
        let lent = Lent::of(&self.spare, threads - 1);
        (lent.threads > 0).then(|| {
            Share(Shared::Started {
                scoped: JoinedThreads::new(1 + lent.threads),
                _lent: lent,
            })
        })
    }
}

/// Threads borrowed of a pool that starts them for each decode, given back
/// when dropped.
#[derive(Debug)]
struct Lent<'a> {
    spare: &'a AtomicUsize,
    threads: usize,
}

impl<'a> Lent<'a> {
    /// Up to `most` of the threads `spare` counts, perhaps none.
    fn of(spare: &'a AtomicUsize, most: usize) -> Self {
        let mut left = spare.load(Ordering::Acquire);
        loop {
            let threads = left.min(most);
            match spare.compare_exchange_weak(
                left,
                left - threads,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Self { spare, threads },
                Err(now) => left = now,
            }
        }
    }
}

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        self.spare.fetch_add(self.threads, Ordering::AcqRel);
    }
}

/// One decode's share of a pool: an executor of no more threads than the
/// decode asked for.
#[derive(Debug)]
pub(crate) struct Share<'a>(Shared<'a>);

#[derive(Debug)]
enum Shared<'a> {
    /// Up to `threads` jobs at once on the pool's own threads, beside
    /// whatever other decodes run there.
    #[cfg(feature = "parallel")]
    Kept {
        pool: &'a rayon::ThreadPool,
        threads: usize,
    },
    /// Threads started for the decode, the pool's until it ends.
    Started {
        scoped: JoinedThreads,
        _lent: Lent<'a>,
    },
}

impl Executor for Share<'_> {
    fn threads(&self) -> usize {
        match &self.0 {
            #[cfg(feature = "parallel")]
            Shared::Kept { threads, .. } => *threads,
            Shared::Started { scoped, .. } => scoped.threads(),
        }
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        #[cfg(test)]
        crate::tests::hook::fire_inside();
        match &self.0 {
            #[cfg(feature = "parallel")]
            Shared::Kept { pool, .. } => Executor::run(*pool, count, job),
            Shared::Started { scoped, .. } => scoped.run(count, job),
        }
    }
}

/// Makes a pool of `threads` threads for decodes, encodes and transcodes to
/// share: as many as the machine runs at once for 0, and never more than
/// that.
///
/// A decode whose `pnj2k_decode_params.pool` names the pool, an encode
/// whose `pnj2k_encode_params.pool` does, or a transcode whose
/// `pnj2k_transcode_params.pool` does, spreads over the pool's threads
/// rather than its decoder's, encoder's or transcoder's own, so that they
/// run no more threads between them, on however many threads they are
/// called, than the pool has. With the crate's `parallel` feature the pool keeps its threads: a
/// decode runs on its caller's thread, which writes its output, and the
/// rest of its jobs go to the pool, whose threads take them as they come
/// free, so a call that finds them busy goes on alone until they do. A
/// decode with too little to repay other threads runs on its caller's
/// thread alone and hands the pool nothing. Without the feature the pool
/// starts threads for each call, as a decoder does, and a call that finds
/// them all taken runs on its caller's thread.
///
/// NULL only after an internal error, a panic caught at the boundary;
/// running out of memory aborts. Free it with `pnj2k_pool_free`.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_pool_new(threads: u32) -> *mut pnj2k_pool {
    catch(|| {
        let threads = match threads {
            0 => most(),
            // No more than the machine runs at once, as a decoder's own.
            n => (n as usize).min(most()),
        };
        Box::into_raw(Box::new(pnj2k_pool::new(threads, true)))
    })
    .unwrap_or(ptr::null_mut())
}

/// The most threads a decode, an encode or a transcode on `pool` spreads
/// over; 0 for NULL.
///
/// # Safety
///
/// `pool` is NULL or a pool from `pnj2k_pool_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_pool_threads(pool: *const pnj2k_pool) -> u32 {
    // SAFETY: as this function's contract.
    unsafe { pool.as_ref() }.map_or(0, |p| u32::try_from(p.threads).unwrap_or(u32::MAX))
}

/// Frees a pool, on any thread, once no decode, encode or transcode given
/// it runs. NULL is ignored.
///
/// The call waits for the threads the pool kept to end, a fraction of a
/// millisecond, so a program can unload the library straight after it. On
/// Windows, don't call it from a DLL's `DllMain`, or from what runs there,
/// such as the destructor of a DLL's global object: a thread can't end while
/// that runs, so the call can hang.
///
/// # Safety
///
/// `pool` is NULL or a pool from `pnj2k_pool_new` that no decode, encode or
/// transcode is using, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_pool_free(pool: *mut pnj2k_pool) {
    if !pool.is_null() {
        // SAFETY: as this function's contract, `pool` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(pool) }));
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pnj2k::decode::Executor;

    use super::{JoinedThreads, pnj2k_pool};

    /// The threads started for a set of jobs have ended once it is done, down
    /// to what each keeps for itself, whichever job panics, and the panic is
    /// passed on as it was.
    #[test]
    fn threads_started_end_with_their_jobs() {
        static ENDED: AtomicUsize = AtomicUsize::new(0);

        /// Counts the thread that drops it as it ends.
        struct Last;

        impl Drop for Last {
            fn drop(&mut self) {
                // Late enough that a run that doesn't wait returns first.
                std::thread::sleep(std::time::Duration::from_millis(20));
                ENDED.fetch_add(1, Ordering::Relaxed);
            }
        }

        thread_local!(static LAST: Last = const { Last });

        let caller = std::thread::current().id();
        let run = |panics: Option<usize>| {
            JoinedThreads::new(4).run(4, &|i| {
                if std::thread::current().id() != caller {
                    LAST.with(|_| ());
                }
                assert!(panics != Some(i), "a job's panic");
            });
        };
        run(None);
        assert_eq!(ENDED.load(Ordering::Relaxed), 3);
        for i in 0..4 {
            let panic = catch_unwind(AssertUnwindSafe(|| run(Some(i)))).unwrap_err();
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"a job's panic"));
            assert_eq!(ENDED.load(Ordering::Relaxed), 6 + 3 * i);
        }
    }

    /// A pool's threads have ended once it is freed, and those a decoder
    /// kept once it is, down to what each thread keeps for itself: nothing
    /// runs the library's code after.
    #[cfg(feature = "parallel")]
    #[test]
    fn freed_pools_have_no_threads_left() {
        use crate::decoder::{Spread, Threads};

        static ENDED: AtomicUsize = AtomicUsize::new(0);

        /// Counts the thread that drops it as it ends.
        struct Last;

        impl Drop for Last {
            fn drop(&mut self) {
                // Late enough that a call that doesn't wait returns first.
                std::thread::sleep(std::time::Duration::from_millis(20));
                ENDED.fetch_add(1, Ordering::Relaxed);
            }
        }

        thread_local!(static LAST: Last = const { Last });

        let pool = pnj2k_pool::new(3, true);
        let kept = pool.kept.as_ref().expect("a pool of three threads");
        kept.pool().broadcast(|_| LAST.with(|_| ()));
        assert_eq!(ENDED.load(Ordering::Relaxed), 0);
        // SAFETY: from `Box::into_raw`, as `pnj2k_pool_new` makes one, and
        // freed once.
        unsafe { super::pnj2k_pool_free(Box::into_raw(Box::new(pool))) };
        assert_eq!(ENDED.load(Ordering::Relaxed), 3);

        // Two, on a machine of one processor none.
        let mut own = Threads::default();
        let _ = own.executor(Spread::new(2, None), &mut None);
        let threads = own.kept().map_or(0, |pool| {
            pool.broadcast(|_| LAST.with(|_| ()));
            pool.current_num_threads()
        });
        drop(own);
        assert_eq!(ENDED.load(Ordering::Relaxed), 3 + threads);
    }

    /// A pool that lends its threads lends each to one decode at a time: a
    /// decode that finds none spare runs on its caller's, and a decode's
    /// threads are the pool's again once it ends.
    #[test]
    fn a_pool_lends_each_thread_to_one_decode() {
        let pool = pnj2k_pool::new(4, false);
        let all = pool.share(0).expect("a share of four threads");
        assert_eq!(all.threads(), 4);
        assert!(pool.share(0).is_none());
        drop(all);
        let some = pool.share(3).expect("a share of three threads");
        assert_eq!(some.threads(), 3);
        // The one thread left, beside the caller's.
        assert_eq!(pool.share(16).expect("a share of two").threads(), 2);
        drop(some);
        assert_eq!(pool.spare.load(Ordering::Acquire), 3);
        // One thread is the caller's alone, whatever the pool.
        assert!(pool.share(1).is_none());
        assert!(pnj2k_pool::new(1, false).share(0).is_none());
        assert!(pnj2k_pool::new(1, true).share(0).is_none());
    }

    /// Callers on more threads than a pool has each have every job run
    /// once, and a job that panics unwinds its own caller and leaves the
    /// pool to the rest.
    #[test]
    #[cfg_attr(miri, ignore = "minutes under Miri")]
    fn a_job_that_panics_leaves_the_pool_to_the_rest() {
        for keep in [true, false] {
            let pool = pnj2k_pool::new(2, keep);
            std::thread::scope(|scope| {
                for caller in 0..8 {
                    let pool = &pool;
                    scope.spawn(move || {
                        for round in 0..200 {
                            let Some(share) = pool.share(0) else {
                                continue;
                            };
                            let count = share.threads();
                            let ran = AtomicUsize::new(0);
                            let panics = caller == 0 && round % 4 == 0;
                            let run = catch_unwind(AssertUnwindSafe(|| {
                                share.run(count, &|i| {
                                    ran.fetch_add(1, Ordering::Relaxed);
                                    assert!(!(panics && i == count - 1), "a job's panic");
                                });
                            }));
                            assert_eq!(run.is_err(), panics, "caller {caller}, round {round}");
                            assert_eq!(ran.load(Ordering::Relaxed), count);
                        }
                    });
                }
            });
            assert_eq!(pool.spare.load(Ordering::Acquire), 1, "keep {keep}");
        }
    }
}
