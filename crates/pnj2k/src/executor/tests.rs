//! The executors on rayon's pools a group each: which pool runs which job,
//! in turn or all in one group, that the pools run at once, and how many
//! jobs they say they run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::Executor;

/// A pool of `threads` threads, each named for `group`.
fn pool(group: usize, threads: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |i| format!("{group}/{i}"))
        .build()
        .unwrap()
}

/// Pools of these numbers of threads, named for their places.
fn pools(threads: &[usize]) -> Vec<rayon::ThreadPool> {
    threads
        .iter()
        .enumerate()
        .map(|(group, &threads)| pool(group, threads))
        .collect()
}

/// The group of the pool this thread is of, from its name: `None` on a
/// thread of no pool.
fn group_here() -> Option<usize> {
    let thread = std::thread::current();
    thread.name()?.split_once('/')?.0.parse().ok()
}

/// Runs `count` jobs on `executor`, giving the group each ran in, by job.
/// A job run twice, or not at all, fails the test.
fn groups_of(executor: &dyn Executor, count: usize) -> Vec<Option<usize>> {
    seen_by(count, |job| executor.run(count, job))
}

/// Runs `count` jobs in `group` of `executor`, giving the group each ran
/// in, by job. A job run twice, or not at all, fails the test.
fn groups_in(executor: &dyn Executor, group: usize, count: usize) -> Vec<Option<usize>> {
    seen_by(count, |job| executor.run_in(group, count, job))
}

/// The group each of `count` jobs ran in, by job, as `run` ran them.
fn seen_by(count: usize, run: impl FnOnce(&(dyn Fn(usize) + Sync))) -> Vec<Option<usize>> {
    let seen = Mutex::new(vec![Vec::new(); count]);
    run(&|i| seen.lock().unwrap()[i].push(group_here()));
    let seen = seen.into_inner().unwrap();
    seen.iter()
        .enumerate()
        .map(|(i, groups)| match groups[..] {
            [group] => group,
            _ => panic!("job {i} of {count} ran {} times", groups.len()),
        })
        .collect()
}

/// Every job in turn's pool: job `i` in pool `i % n` of `n`.
fn in_turn(n: usize, count: usize) -> Vec<Option<usize>> {
    (0..count).map(|i| Some(i % n)).collect()
}

/// Each job runs once, on a thread of the pool its turn gives it, however
/// many jobs there are for the pools' threads: fewer jobs than pools, as
/// many, and more than the pools have threads.
#[test]
fn each_job_runs_once_in_the_pool_of_its_turn() {
    for n in 1..=4 {
        let pools = pools(&vec![2; n]);
        assert_eq!(pools.groups(), n);
        for count in 0..=3 * n + 1 {
            assert_eq!(
                groups_of(&pools, count),
                in_turn(n, count),
                "{n} pools, {count} jobs"
            );
        }
    }
}

/// An array of pools runs its jobs as a `Vec` of them does, whether it
/// owns the pools, borrows them or shares them.
#[test]
fn arrays_of_pools_owned_borrowed_and_shared_run_alike() {
    let owned = [pool(0, 2), pool(1, 2)];
    let shared = [pool(0, 1), pool(1, 3), pool(2, 2)].map(Arc::new);
    let borrowed = [&owned[0], &owned[1]];
    let executors: [(&dyn Executor, usize); 4] = [
        (&owned, 2),
        (&borrowed, 2),
        (&shared, 3),
        (&vec![Arc::clone(&shared[0]), Arc::clone(&shared[1])], 2),
    ];
    for (executor, n) in executors {
        assert_eq!(executor.groups(), n);
        for count in [1, n, 2 * n + 1] {
            assert_eq!(
                groups_of(executor, count),
                in_turn(n, count),
                "{n} pools, {count} jobs"
            );
        }
    }
}

/// The pools run at once: with a thread each, a job of every pool is
/// running before any ends.
#[test]
fn the_pools_run_at_once() {
    for n in 2..=4 {
        let pools = pools(&vec![1; n]);
        let running = Mutex::new(0usize);
        let all = Condvar::new();
        let together = AtomicBool::new(true);
        pools.run(n, &|_| {
            let mut running = running.lock().unwrap();
            *running += 1;
            all.notify_all();
            let (_running, wait) = all
                .wait_timeout_while(running, Duration::from_secs(30), |running| *running < n)
                .unwrap();
            if wait.timed_out() {
                together.store(false, Ordering::Relaxed);
            }
        });
        assert!(together.into_inner(), "{n} pools ran one after another");
    }
}

/// A run made from a thread of one of the pools, the first or another,
/// still puts each job in its turn's pool.
#[test]
fn a_run_from_one_of_the_pools_keeps_each_job_in_its_own() {
    let pools = pools(&[2, 2, 2]);
    for from in 0..3 {
        let groups = pools[from].install(|| groups_of(&pools, 7));
        assert_eq!(groups, in_turn(3, 7), "from pool {from}");
    }
}

/// One pool given twice runs every job, once.
#[test]
fn a_pool_given_twice_runs_every_job() {
    let pool = pool(0, 3);
    let twice = [&pool, &pool];
    assert_eq!(twice.groups(), 2);
    assert_eq!(groups_of(&twice, 6), vec![Some(0); 6]);
}

/// The jobs pools run at once are the most that leave no pool with more
/// than it has threads: every thread of pools of one size, and where the
/// sizes differ what the smallest allows.
#[test]
fn pools_say_they_run_the_jobs_none_is_short_a_thread_for() {
    for (threads, at_once) in [
        (&[3][..], 3),
        (&[2, 2], 4),
        (&[4, 4, 4], 12),
        // The first pool takes jobs 0 and 2, the second 1 and 3.
        (&[2, 3], 4),
        // The first takes 0, 2 and 4, the second 1 and 3.
        (&[3, 2], 5),
        (&[4, 1, 4], 4),
        (&[1, 4, 4], 3),
    ] {
        let pools = pools(threads);
        assert_eq!(pools.threads(), at_once, "{threads:?}");
        // Whether some pool has more of these jobs than it has threads.
        let short = |groups: &[Option<usize>]| {
            threads
                .iter()
                .enumerate()
                .any(|(group, &has)| groups.iter().filter(|&&g| g == Some(group)).count() > has)
        };
        assert!(!short(&groups_of(&pools, at_once)), "{threads:?}");
        // One job more would leave a pool short.
        assert!(
            short(&in_turn(threads.len(), at_once + 1)),
            "{threads:?} could run more than {at_once}"
        );
    }
}

/// No pool is one thread, the caller's: its jobs run there, in turn.
#[test]
fn no_pool_runs_its_jobs_on_the_callers_thread() {
    let none: Vec<rayon::ThreadPool> = Vec::new();
    assert_eq!(none.threads(), 1);
    assert_eq!(none.groups(), 1);
    assert_eq!(groups_of(&none, 3), vec![None; 3]);
    let none: [rayon::ThreadPool; 0] = [];
    assert_eq!(none.threads(), 1);
    assert_eq!(none.groups(), 1);
    assert_eq!(groups_of(&none, 3), vec![None; 3]);
    assert_eq!(groups_in(&none, 2, 3), vec![None; 3]);
}

/// A run in a group puts every job on that group's pool, each once,
/// however many there are for its threads and whatever thread makes the
/// run: one of no pool, of that pool or of another. A group past the
/// pools is counted round them.
#[test]
fn a_run_in_a_group_keeps_every_job_in_its_pool() {
    for n in 1..=3 {
        let pools = pools(&vec![2; n]);
        for group in 0..2 * n {
            for count in [0, 1, 5] {
                let want = vec![Some(group % n); count];
                let at = format!("{n} pools, group {group}, {count} jobs");
                assert_eq!(groups_in(&pools, group, count), want, "{at}");
                for from in 0..n {
                    let got = pools[from].install(|| groups_in(&pools, group, count));
                    assert_eq!(got, want, "{at}, from pool {from}");
                }
            }
        }
    }
    let array = [pool(0, 1), pool(1, 2)];
    assert_eq!(groups_in(&array, 1, 3), vec![Some(1); 3]);
    assert_eq!(groups_in(&[&array[0], &array[1]], 0, 3), vec![Some(0); 3]);
}

/// Runs made in their own groups from inside the jobs of a run that takes
/// every thread, as a decode makes them for an image of a few tiles, end,
/// each with its jobs on its own job's pool and no other's.
#[test]
fn runs_in_their_jobs_groups_from_inside_a_run_end() {
    for threads in [&[1, 1][..], &[2, 2, 2]] {
        let pools = pools(threads);
        let n = threads.len();
        let outer = pools.threads();
        let inner = Mutex::new(Vec::new());
        pools.run(outer, &|i| {
            assert_eq!(group_here(), Some(i % n));
            let groups = groups_in(&pools, i % n, 3);
            inner.lock().unwrap().push((i % n, groups));
        });
        let inner = inner.into_inner().unwrap();
        assert_eq!(inner.len(), outer, "{threads:?}");
        for (group, groups) in inner {
            assert_eq!(groups, vec![Some(group); 3], "{threads:?}");
        }
    }
}

/// A run made from inside a job of another run, as a decode makes them
/// for an image of many tiles, puts each job in its turn's pool too, and
/// ends though every thread of the pools is in a job of the outer run.
#[test]
fn a_run_from_inside_a_job_keeps_each_job_in_its_own() {
    for threads in [&[1, 1][..], &[2, 2, 2]] {
        let pools = pools(threads);
        let n = threads.len();
        let outer = pools.threads();
        let inner = Mutex::new(Vec::new());
        pools.run(outer, &|_| {
            let groups = groups_of(&pools, 2 * n + 1);
            inner.lock().unwrap().push(groups);
        });
        let inner = inner.into_inner().unwrap();
        assert_eq!(inner.len(), outer, "{threads:?}");
        for groups in inner {
            assert_eq!(groups, in_turn(n, 2 * n + 1), "{threads:?}");
        }
    }
}

/// One pool runs a single job on the caller's thread, wherever that is.
/// Called from a thread of no pool, it runs the first of several jobs
/// there too, which in a decode writes the output, and the rest on its own
/// threads; called from one of its threads, it runs them all on its
/// threads.
#[test]
fn one_pool_runs_the_first_job_on_a_caller_from_outside_it() {
    let pool = pool(0, 2);
    assert_eq!(groups_of(&pool, 1), vec![None]);
    assert_eq!(groups_of(&pool, 0), Vec::<Option<usize>>::new());
    assert_eq!(groups_of(&pool, 4), vec![None, Some(0), Some(0), Some(0)]);
    assert_eq!(pool.install(|| groups_of(&pool, 4)), vec![Some(0); 4]);
    assert_eq!(pool.install(|| groups_of(&pool, 1)), vec![Some(0)]);
}
