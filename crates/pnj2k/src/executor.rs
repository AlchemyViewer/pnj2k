//! Threads a decode spreads its code-blocks over: the [`Executor`] trait, an
//! implementation on scoped threads with no dependency, and, behind the
//! `parallel` feature, one on rayon's thread pools.

/// Runs a decode's jobs on threads, for
/// [`DecodeRequest::executor`](crate::DecodeRequest::executor).
///
/// A decode asks it for [`threads`](Self::threads) jobs at once: one runs the
/// inverse transform and the others decode code-blocks ahead of it. The
/// decode's output is the same whatever the executor, the threads and the
/// order the jobs run in. Jobs may run at once or one after another: a job
/// that decodes code-blocks waits for work only while the transform's job
/// runs, so an executor that runs them in turn leaves the work to the
/// transform's.
///
/// ```
/// use pnj2k::Executor;
///
/// /// Runs every job on the caller's thread, one after another.
/// struct InTurn;
///
/// impl Executor for InTurn {
///     fn threads(&self) -> usize {
///         2
///     }
///     fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
///         (0..count).for_each(job);
///     }
/// }
///
/// # let grey = vec![128u8; 64 * 64];
/// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
/// #     .encode(&pnj2k::ImageRef::new(&grey, 64, 64, 64, 1))?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
/// let req = pnj2k::DecodeRequest::new().executor(&InTurn);
/// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
/// assert_eq!(image.width(), 64);
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub trait Executor: Sync {
    /// How many jobs it runs at once: the threads a decode spreads over. A
    /// decode with one thread runs on the caller's alone.
    fn threads(&self) -> usize;

    /// Runs `job(0)` to `job(count - 1)`, each once, at once or in turn,
    /// returning once every one has returned.
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));
}

/// Threads started for each tile a decode spreads with
/// [`std::thread::scope`]: the jobs past the first on threads of their own,
/// the first on the caller's. Each tile starts its threads again, a few
/// allocations and tens of microseconds each, so a tile starts no more
/// than its code-blocks repay, none past the caller's for a tile of a few
/// small ones; a pool that keeps them, such as rayon's behind the
/// `parallel` feature, does not start them again.
///
/// ```
/// let threads = pnj2k::ScopedThreads::new(4);
/// let req = pnj2k::DecodeRequest::new().executor(&threads);
/// # let _ = req;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ScopedThreads {
    threads: usize,
}

impl ScopedThreads {
    /// An executor of `threads` threads, the caller's among them; 0 counts
    /// as 1.
    pub fn new(threads: usize) -> Self {
        Self {
            threads: threads.max(1),
        }
    }
}

impl Executor for ScopedThreads {
    fn threads(&self) -> usize {
        self.threads
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        std::thread::scope(|s| {
            for i in 1..count {
                s.spawn(move || job(i));
            }
            if count > 0 {
                job(0);
            }
        });
    }
}

/// A rayon pool's threads; the caller's thread waits while they run.
#[cfg(feature = "parallel")]
#[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
impl Executor for rayon::ThreadPool {
    fn threads(&self) -> usize {
        self.current_num_threads()
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        self.install(|| (0..count).into_par_iter().for_each(job));
    }
}
