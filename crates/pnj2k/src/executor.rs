//! Threads a decode, an encode or a transcode spreads over: the
//! [`Executor`] trait, an implementation on scoped threads with no
//! dependency, and, behind the `parallel` feature, those on rayon's thread
//! pools: the pool the calling thread is in, one pool named, and several
//! as a group each.

#[cfg(feature = "parallel")]
use std::borrow::Borrow;

/// Runs jobs for [`DecodeRequest::parallel_in`](crate::DecodeRequest::parallel_in),
/// [`Encoder::parallel_in`](crate::Encoder::parallel_in) and
/// [`Transcoder::parallel_in`](crate::transcode::Transcoder::parallel_in).
///
/// A decode submits up to [`threads`](Self::threads) jobs per tile, fewer
/// for tiles with little code-block work, and none for a tile whose
/// code-blocks code too few bytes to repay other threads: that tile is
/// decoded on the caller's thread, as with no executor. One writes the
/// output; the
/// others decode code-blocks ahead of the inverse transform, and as many
/// of them as there are components each run a component's transform
/// ahead of the output. An image of many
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
/// An encode submits up to three sets of jobs per tile, one after
/// another: to read the rows of interleaved pixels in and take them
/// through the colour transform, to transform each component by its
/// wavelet, and to quantise and code the code-blocks. Each set is of up to
/// [`threads`](Self::threads) jobs, of fewer where the tile has little for
/// them, and a small tile is encoded on the caller's thread with no job
/// submitted. The bytes do not depend on the executor, thread count or job
/// order; what the threads reserve counts against what the image allows
/// its tile layouts
/// ([`Encoder::parallel_in`](crate::Encoder::parallel_in)), by the jobs
/// [`threads`](Self::threads) gives the tile. An encode's jobs wait for
/// nothing: each takes what is left to
/// do, so that any one of them, run alone, does it all. An encode takes no
/// account of [`groups`](Self::groups), and its jobs go to
/// [`run`](Self::run).
///
/// A transcode submits one set of jobs per tile, to decode its code-blocks
/// and code them again, of up to [`threads`](Self::threads) jobs, fewer
/// where the tile has little for them, and none where it has least. As an
/// encode's, its jobs wait for nothing, take no account of
/// [`groups`](Self::groups) and go to [`run`](Self::run); its bytes do not
/// depend on the executor, thread count or job order.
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
/// let req = pnj2k::DecodeRequest::new().parallel_in(&InTurn);
/// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
/// assert_eq!(image.width(), 64);
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub trait Executor: Sync {
    /// How many jobs it runs at once: the threads a decode, an encode or a
    /// transcode spreads over.
    ///
    /// One with one thread runs on the caller's alone.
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
    /// the band of its parity. A tile decoded in one band, as every tile
    /// decoded into planes is, has the job that writes its rows and the
    /// jobs that run its transforms in the first group, and a transform
    /// in another only where the first has no job left for it.
    ///
    /// One group, the default, is a decode as it has always run.
    ///
    /// # Examples
    ///
    /// With the `parallel` feature an array or a `Vec` of rayon pools is an
    /// executor of as many groups. Two pools, the threads of each held to
    /// the cores of one cache group as they start:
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
    /// let req = pnj2k::DecodeRequest::new().parallel_in(&groups);
    /// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
    /// assert_eq!(image.width(), 64);
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// An executor on pools of another kind does as those do: it gives
    /// its groups here, runs job `i` in group `i % groups`, and runs the
    /// jobs of one group in that group ([`run_in`](Self::run_in)).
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
    /// A decode or an encode whose executor returns with work left that no
    /// job was run to do fails with [`Error::ExecutorStopped`](crate::Error::ExecutorStopped):
    /// a decode where a job that writes output was not run, or not run to
    /// its end. A job not run that would have decoded ahead of the output,
    /// or taken tiles the other jobs take, leaves none, and the decode
    /// gives what it gives on one thread.
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync));

    /// Runs `job(0)` to `job(count - 1)` as [`run`](Self::run) does, every
    /// one on a thread of group `group`, which is under
    /// [`groups`](Self::groups).
    ///
    /// A decode of an image of several tiles gives each of a few jobs
    /// tiles to decode in turn, and where the tiles are fewer than the
    /// threads spreads each tile over a share of them: from inside a job
    /// it runs the tile's jobs here, in the group its own job is in, so
    /// that what a tile's jobs pass between them stays in one cache.
    ///
    /// By default the jobs go to [`run`](Self::run), which is all an
    /// executor of one group needs. An executor of several that leaves it
    /// so has each such tile's jobs in every group.
    fn run_in(&self, group: usize, count: usize, job: &(dyn Fn(usize) + Sync)) {
        let _ = group;
        self.run(count, job);
    }
}

/// Starts scoped threads for each set of jobs using [`std::thread::scope`].
///
/// A decode hands it a set of jobs for each tile, or one set for an image
/// of many tiles, an encode up to three sets for each tile, and a
/// transcode one for each tile. The first job runs on the caller's
/// thread; other jobs get their own threads.
/// Starting threads costs allocations and tens of microseconds, so small
/// tiles run on fewer threads, perhaps the caller's alone.
/// A persistent pool, such as rayon with the `parallel` feature, avoids
/// this startup cost.
///
/// A job whose thread the system refuses to start runs on the caller's
/// thread instead, so a decode, an encode or a transcode short of threads
/// is slower, never failed.
///
/// # Examples
///
/// ```
/// let threads = pnj2k::decode::ScopedThreads::new(4);
/// let req = pnj2k::DecodeRequest::new().parallel_in(&threads);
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

/// The rayon pool the calling thread is in, or rayon's global pool where it
/// is in none: what [`DecodeRequest::parallel`](crate::DecodeRequest::parallel),
/// [`Encoder::parallel`](crate::Encoder::parallel) and
/// [`Transcoder::parallel`](crate::transcode::Transcoder::parallel) run on.
///
/// Called from a thread of a pool, the jobs run on that pool's threads,
/// that one among them. Called from any other, the caller's thread runs the
/// first job and hands the rest to the global pool, as
/// [`rayon::ThreadPool`]'s executor does with its own pool; rayon starts
/// the global pool the first time, as any rayon call outside a pool does.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Current;

#[cfg(feature = "parallel")]
impl Executor for Current {
    fn threads(&self) -> usize {
        rayon::current_num_threads()
    }

    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        use rayon::iter::{IntoParallelIterator, ParallelIterator};
        if count <= 1 {
            (0..count).for_each(job);
        } else if rayon::current_thread_index().is_some() {
            (0..count).into_par_iter().for_each(job);
        } else {
            rayon::in_place_scope(|s| {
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
