//! Threads a decode, an encode or a transcode spreads over: the
//! [`Executor`] trait, an implementation on scoped threads with no
//! dependency, and, behind the `parallel` feature, those on rayon's thread
//! pools: one pool, and several as a group each.

#[cfg(feature = "parallel")]
use std::borrow::Borrow;

/// A source of threads for a decode, an encode or a transcode.
///
/// You only need to implement this to use a thread pool of your own.
/// Otherwise use [`ScopedThreads`], or a rayon pool with the `parallel`
/// feature.
///
/// Give one to [`DecodeRequest::executor`](crate::DecodeRequest::executor),
/// [`Encoder::on`](crate::Encoder::on) or
/// [`Transcoder::on`](crate::transcode::Transcoder::on). The output never
/// depends on the executor, the number of threads, or the order its jobs run
/// in.
///
/// # Implementing it
///
/// Two methods are enough: [`threads`](Self::threads) says how many jobs to
/// make, and [`run`](Self::run) runs them. Jobs may run at once or one after
/// another.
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
///
/// # The jobs you are given
///
/// **A decode** submits up to [`threads`](Self::threads) jobs for each tile:
/// fewer for a tile with little work, and none for one whose data is too
/// small to repay other threads. One job writes the output. The others decode
/// code-blocks ahead of it, and as many as there are components each run a
/// component's transform ahead. They wait for work only while the job that
/// writes the output runs. If one of them runs first, it decodes what it can
/// and returns, and the output job does the rest.
///
/// An image of many tiles is submitted as one set of jobs instead, each
/// decoding whole tiles. Where there are too few tiles for a thread each, a
/// job submits further jobs for its tile. So `run` **may be called from
/// inside a job it is running**, and must not wait there for the thread that
/// job is on.
///
/// **An encode** submits up to three sets of jobs for each tile, one after
/// another: to read the pixels in and apply the colour transform, to run each
/// component's wavelet, and to quantise and code the code-blocks.
///
/// **A transcode** submits one set for each tile, to decode its code-blocks
/// and code them again.
///
/// The jobs of an encode or a transcode wait for nothing: each takes what is
/// left to do, so any one of them, run alone, does it all. Small tiles stay
/// on the calling thread with no job submitted. What an encode's threads
/// reserve counts against what the image allows its layouts, by the number of
/// jobs: see [`Encoder::on`](crate::Encoder::on).
///
/// # Threads that share a cache
///
/// On a processor whose cores fall into groups with a cache each, an executor
/// can say so through [`groups`](Self::groups). A decode then keeps each half
/// of a tile's rows within one group. An encode and a transcode take no
/// account of groups, and use [`run`](Self::run) alone.
pub trait Executor: Sync {
    /// How many jobs it runs at once: the threads a decode, an encode or a
    /// transcode spreads over.
    ///
    /// One with one thread runs on the caller's alone.
    fn threads(&self) -> usize;

    /// How many groups of threads it has, where the threads of a group share a
    /// cache. 1, unless an executor says otherwise.
    ///
    /// Override this only for a processor whose cores fall into several cache
    /// groups, and only with threads you have pinned to them. The library starts
    /// and pins no threads, so it cannot know.
    ///
    /// A decode on several groups splits a tile's rows into two bands, and keeps
    /// each band's jobs in one group, so that the samples they pass to each other
    /// stay in one cache. With more than two groups there are still two bands:
    /// the even groups work for one, and the odd groups for the other. A tile
    /// decoded in one band, as every tile decoded into planes is, has its output
    /// and its transforms in the first group, and uses another for a transform
    /// only where the first has no job left.
    ///
    /// # Examples
    ///
    /// With the `parallel` feature, an array or a `Vec` of rayon pools is an
    /// executor with a group for each. Here are two pools, each pinned to the
    /// cores of one cache group as its threads start:
    ///
    /// ```
    /// # #[cfg(feature = "parallel")] {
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
    /// let groups = [pool(0)?, pool(1)?];
    ///
    /// # let grey = vec![128u8; 64 * 64];
    /// # let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    /// #     .encode(&pnj2k::ImageRef::new(&grey, 64, 64, 64, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let req = pnj2k::DecodeRequest::new().executor(&groups);
    /// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
    /// assert_eq!(image.width(), 64);
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Implementing it on other pools
    ///
    /// Return the number of groups here, run job `i` in group `i % groups`, and
    /// run the jobs of one group in that group ([`run_in`](Self::run_in)).
    fn groups(&self) -> usize {
        1
    }

    /// Runs `job(0)` to `job(count - 1)`, each once, at once or in turn. Returns
    /// once every one has returned.
    ///
    /// An executor of several [`groups`](Self::groups) runs job `i` on a thread
    /// of group `i % groups`.
    ///
    /// **Run every job.** If one whose work nobody else does is left out, the
    /// decode, encode or transcode fails with
    /// [`Error::InvalidRequest`](crate::Error::InvalidRequest). For a decode,
    /// that is a job that writes output. Leaving out one that would only have
    /// worked ahead does no harm.
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));

    /// Runs `job(0)` to `job(count - 1)` as [`run`](Self::run) does, all on
    /// threads of group `group`, which is below [`groups`](Self::groups).
    ///
    /// Only an executor of several groups needs this. The default calls
    /// [`run`](Self::run), which spreads the jobs over every group.
    ///
    /// It is used for an image with several tiles, but fewer tiles than threads.
    /// Each tile is then spread over a share of the threads, from inside a job.
    /// Keeping a tile's jobs in the group of the job that submits them keeps its
    /// samples in one cache.
    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        let _ = group;
        self.run(count, job);
    }
}

/// Threads started for each call, with [`std::thread::scope`].
///
/// This is the simplest executor, and needs no other crate. Starting threads
/// costs allocations and tens of microseconds each time, so small tiles use
/// fewer threads, or only the calling one. To avoid that cost, use a pool
/// that keeps its threads, such as rayon's with the `parallel` feature.
///
/// Threads are started for each set of jobs: one set for each tile of a
/// decode or a transcode, or one for an image of many tiles, and up to three
/// for each tile of an encode. The first job runs on the calling thread.
///
/// If the system refuses to start a thread, its job runs on the calling
/// thread instead. The work is then slower, but does not fail.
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

    /// How many threads a decode, an encode or a transcode spreads over,
    /// the caller's among them.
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

/// A rayon pool's threads.
///
/// Called from a thread of the pool, the jobs run on the pool's threads,
/// that one among them. Called from any other, the caller's thread runs the
/// first job, which in a decode writes the output and can finish the
/// decode alone, and hands the rest to the pool, whose threads take them as
/// they come free; the call returns once they have. So a decode started on
/// a thread of the caller's own, such as a program's worker for decodes,
/// starts at once and goes on there however busy the pool is, where
/// handed whole to the pool it would wait for a thread first and keep its
/// caller's idle. That hand-off allocates once, as rayon's own queue does.
///
/// A single job runs on the caller's thread, wherever it is.
#[cfg(feature = "parallel")]
#[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
impl Executor for rayon::ThreadPool {
    fn threads(&self) -> usize {
        self.current_num_threads()
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        if count <= 1 {
            (0..count).for_each(job);
        } else if self.current_thread_index().is_some() {
            self.install(|| (0..count).into_par_iter().for_each(job));
        } else {
            self.in_place_scope(|s| {
                s.spawn(|_| (1..count).into_par_iter().for_each(job));
                job(0);
            });
        }
    }
}

/// Rayon pools, a group each ([`groups`](Executor::groups)): job `i` runs
/// on pool `i % N`, the pools at once, and the jobs of one group
/// ([`run_in`](Executor::run_in)) on that group's pool alone.
///
/// Hold each pool's threads to the cores of one cache group as they start
/// ([`rayon::ThreadPoolBuilder::start_handler`]), and a decode keeps each
/// half of a tile's rows in one cache. Give every pool the same number of
/// threads: jobs go to the pools in turn, so the smallest sets how many
/// run at once. The pools may be owned, borrowed or shared
/// (`[&ThreadPool; N]`, `[Arc<ThreadPool>; N]`).
///
/// A decode hands a job to each pool past the first, whatever thread it is
/// made on, and rayon's queue takes a block for every 63rd job a pool is
/// handed from outside it.
#[cfg(feature = "parallel")]
#[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
impl<P: Borrow<rayon::ThreadPool> + Sync, const N: usize> Executor for [P; N] {
    fn threads(&self) -> usize {
        at_once(self)
    }

    fn groups(&self) -> usize {
        N.max(1)
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        run_in_turn(self, count, job);
    }

    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        run_on(self, group, count, job);
    }
}

/// Rayon pools, a group each, as an array of them is, where their number
/// is found as the program runs.
///
/// With no pool, jobs run on the caller's thread.
#[cfg(feature = "parallel")]
#[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
impl<P: Borrow<rayon::ThreadPool> + Sync> Executor for Vec<P> {
    fn threads(&self) -> usize {
        at_once(self)
    }

    fn groups(&self) -> usize {
        self.len().max(1)
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        run_in_turn(self, count, job);
    }

    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        run_on(self, group, count, job);
    }
}

/// How many jobs `pools` run at once, taking them in turn: the most that
/// leave no pool with more jobs than it has threads, and 1 with no pool.
///
/// Pool `g` of `n` takes jobs `g`, `g + n` and so on: of `n` times its
/// threads and `g` more jobs, it takes as many as it has threads, and of
/// one job more, one too many.
#[cfg(feature = "parallel")]
fn at_once<P: Borrow<rayon::ThreadPool>>(pools: &[P]) -> usize {
    pools
        .iter()
        .enumerate()
        .map(|(group, pool)| {
            let threads = pool.borrow().current_num_threads();
            threads.saturating_mul(pools.len()).saturating_add(group)
        })
        .min()
        .unwrap_or(1)
}

/// Runs `job(0)` to `job(count - 1)`, job `i` on pool `i % pools.len()`,
/// the pools at once; on the caller's thread with no pool.
#[cfg(feature = "parallel")]
fn run_in_turn<P>(pools: &[P], count: usize, job: &(dyn Fn(usize) + Sync))
where
    P: Borrow<rayon::ThreadPool> + Sync,
{
    if pools.is_empty() {
        (0..count).for_each(job);
    } else {
        run_from(pools, 0, count, job);
    }
}

/// Runs `job(0)` to `job(count - 1)` on pool `group` alone, counted round
/// the pools; on the caller's thread with no pool. Made from a thread of
/// that pool, as a decode makes it, the run takes no thread of another.
#[cfg(feature = "parallel")]
fn run_on<P>(pools: &[P], group: usize, count: usize, job: &(dyn Fn(usize) + Sync))
where
    P: Borrow<rayon::ThreadPool> + Sync,
{
    use rayon::iter::{IntoParallelIterator, ParallelIterator};

    if pools.is_empty() {
        (0..count).for_each(job);
    } else {
        pools[group % pools.len()]
            .borrow()
            .install(|| (0..count).into_par_iter().for_each(job));
    }
}

/// Runs the jobs of pool `group` and of those after it.
///
/// A thread of the pool starts the next, then runs its own pool's jobs
/// with the rest of the pool while it waits for the next's. Nothing here
/// allocates: the jobs a pool is handed stand on the stack of the thread
/// that waits for them.
#[cfg(feature = "parallel")]
fn run_from<P>(pools: &[P], group: usize, count: usize, job: &(dyn Fn(usize) + Sync))
where
    P: Borrow<rayon::ThreadPool> + Sync,
{
    use rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};

    let jobs = || {
        (group..count)
            .into_par_iter()
            .step_by(pools.len())
            .for_each(job);
    };
    let next = group + 1;
    pools[group].borrow().install(|| {
        // A pool with no job is left asleep.
        if next < pools.len() && next < count {
            rayon::join(|| run_from(pools, next, count, job), jobs);
        } else {
            jobs();
        }
    });
}

#[cfg(all(test, feature = "parallel"))]
mod tests;
