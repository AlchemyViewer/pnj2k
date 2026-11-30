//! Threads a decode spreads its code-blocks over: the [`Executor`] trait, an
//! implementation on scoped threads with no dependency, and, behind the
//! `parallel` feature, one on rayon's thread pools.

/// Runs jobs for [`DecodeRequest::executor`](crate::DecodeRequest::executor).
///
/// A decode submits up to [`threads`](Self::threads) jobs per tile, fewer
/// for tiles with little code-block work. One runs the inverse
/// transform; the others decode code-blocks ahead of it. An image of many
/// tiles is submitted as one set of jobs instead, each decoding whole
/// tiles. Output does not depend on the executor, thread count or job
/// order. An executor whose threads fall into groups that share a cache
/// says so ([`groups`](Self::groups)), and a decode then keeps each half
/// of a tile's rows to one group.
///
/// Where such an image's tiles are too few for a thread each, a job
/// submits the jobs of each tile it decodes: [`run`](Self::run) is then
/// called from inside a job it is running, and must not wait there for the
/// thread that job is on.
///
/// Jobs may run concurrently or in sequence. Workers wait for work only
/// while the transform job runs. If the executor runs a worker first, that
/// worker decodes what it can and returns. The transform handles the rest.
///
/// # Examples
///
/// ```
/// use pnj2k::decode::Executor;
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
    /// How many jobs it runs at once: the threads a decode spreads over.
    ///
    /// A decode with one thread runs on the caller's alone.
    fn threads(&self) -> usize;

    /// How many groups its threads fall into, the threads of a group
    /// sharing a cache: 1 unless an executor says otherwise.
    ///
    /// The library starts no threads and pins none, so only the caller
    /// knows which of its threads share a cache: on a processor of two
    /// cache groups, an executor made of a pool held to each has two. A
    /// decode on such an executor splits a tile's rows into two bands and
    /// keeps the jobs of each in one group ([`run`](Self::run)), so that
    /// the samples a band's jobs pass between them stay in one cache.
    /// More groups than two get two bands, each group's jobs working for
    /// the band of its parity.
    ///
    /// One group, the default, is a decode as it has always run.
    ///
    /// # Examples
    ///
    /// Two rayon pools, the threads of each held to the cores of one cache
    /// group as they start:
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
    /// use pnj2k::decode::Executor;
    /// use rayon::prelude::*;
    ///
    /// struct TwoGroups([rayon::ThreadPool; 2]);
    ///
    /// impl Executor for TwoGroups {
    ///     fn threads(&self) -> usize {
    ///         let [even, odd] = &self.0;
    ///         even.current_num_threads() + odd.current_num_threads()
    ///     }
    ///
    ///     fn groups(&self) -> usize {
    ///         2
    ///     }
    ///
    ///     fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
    ///         let [even, odd] = &self.0;
    ///         // Job `i` in group `i % 2`. A thread of the first pool
    ///         // starts the second, then runs the first's jobs with the
    ///         // rest of its pool while it waits.
    ///         even.install(|| {
    ///             rayon::join(
    ///                 || odd.install(|| (1..count).into_par_iter().step_by(2).for_each(job)),
    ///                 || (0..count).into_par_iter().step_by(2).for_each(job),
    ///             );
    ///         });
    ///     }
    /// }
    ///
    /// /// Holds the calling thread to the cores of cache group `group`:
    /// /// the system's own call, or a crate's.
    /// fn pin(group: usize) {
    ///     # let _ = group;
    /// }
    ///
    /// let pool = |group| {
    ///     rayon::ThreadPoolBuilder::new()
    ///         // As many as the group has cores.
    ///         .num_threads(2)
    ///         .start_handler(move |_| pin(group))
    ///         .build()
    /// };
    /// let groups = TwoGroups([pool(0)?, pool(1)?]);
    /// let req = pnj2k::DecodeRequest::new().executor(&groups);
    /// # let _ = req;
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    fn groups(&self) -> usize {
        1
    }

    /// Runs `job(0)` to `job(count - 1)`, each once, at once or in turn.
    ///
    /// It returns once every one has returned.
    ///
    /// An executor of several [`groups`](Self::groups) runs job `i` on a
    /// thread of group `i % groups`.
    ///
    /// A decode whose executor returns with a job not run, or not run to
    /// its end, fails with [`Error::InvalidRequest`](crate::Error::InvalidRequest).
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));
}

/// Starts scoped threads for each set of jobs using [`std::thread::scope`].
///
/// A decode hands it a set of jobs for each tile, or one set for an image
/// of many tiles. The first job runs on the caller's thread; other jobs
/// get their own threads. Starting threads costs allocations and tens of
/// microseconds, so small tiles run on fewer threads, perhaps the caller's
/// alone.
/// A persistent pool, such as rayon with the `parallel` feature, avoids
/// this startup cost.
///
/// A job whose thread the system refuses to start runs on the caller's
/// thread instead, so a decode short of threads is slower, never failed.
///
/// # Examples
///
/// ```
/// let threads = pnj2k::decode::ScopedThreads::new(4);
/// let req = pnj2k::DecodeRequest::new().executor(&threads);
/// # let _ = req;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScopedThreads {
    threads: usize,
}

impl ScopedThreads {
    /// An executor of `threads` threads, the caller's among them; 0 counts
    /// as 1.
    #[must_use]
    pub fn new(threads: usize) -> Self {
        Self {
            threads: threads.max(1),
        }
    }

    /// How many threads a decode spreads over, the caller's among them.
    #[must_use]
    pub fn threads(&self) -> usize {
        self.threads
    }
}

impl Executor for ScopedThreads {
    fn threads(&self) -> usize {
        Self::threads(self)
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        std::thread::scope(|s| {
            for i in 1..count {
                let spawned = std::thread::Builder::new().spawn_scoped(s, move || job(i));
                if spawned.is_err() {
                    // The system has no thread to give. A worker run before
                    // the transform decodes what it can and returns, as
                    // the trait allows.
                    job(i);
                }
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
