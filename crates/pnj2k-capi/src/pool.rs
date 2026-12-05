//! Pools of threads that decoders, encoders and transcoders share, and a
//! decode's, an encode's or a transcode's share of one.

use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use pnj2k::decode::{Executor, ScopedThreads};

use crate::ffi::catch;

/// The threads the machine runs at once, asked of the system once: the
/// answer can cost a read of several files, which a decode of a small image
/// on one thread would otherwise pay each time.
pub(crate) fn most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| std::thread::available_parallelism().map_or(1, usize::from))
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
    kept: Option<rayon::ThreadPool>,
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
        Self {
            threads,
            #[cfg(feature = "parallel")]
            kept: (keep && threads > 1)
                .then(|| {
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .thread_name(|i| format!("pnj2k-pool-{i}"))
                        .build()
                        .ok()
                })
                .flatten(),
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
        if let Some(pool) = &self.kept {
            return Some(Share(Shared::Kept { pool, threads }));
        }
        let lent = Lent::of(&self.spare, threads - 1);
        (lent.threads > 0).then(|| {
            Share(Shared::Started {
                scoped: ScopedThreads::new(1 + lent.threads),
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
        scoped: ScopedThreads,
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

    use super::pnj2k_pool;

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
