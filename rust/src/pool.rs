// Copyright 2026 Hannes Janetzek
// SPDX-License-Identifier: AGPL-3.0-or-later

//! CLAP's thread-pool for the plugin (clap.thread-pool, Oscairn's TaskRunner): a plugin that renders its voices as
//! tasks gets them run on `helpers` threads beside its audio thread, which takes tasks too, so one heavy plugin's
//! block is spread over cores within JACK's cycle (CLAPJACK.md "Threads").
//!
//! The helpers are made before the plugin (they never are on the audio thread) and wait parked between requests. A
//! request publishes its job, wakes them (unpark: a futex, no allocation, no lock), and every thread takes the next
//! task index from one counter until none is left; the audio thread returns once every task has ended and no helper
//! still looks at the job. The helpers take the audio thread's real-time scheduling (policy and priority) the first
//! time they work, so they run as JACK's thread does. A helper that can't (no real-time rights) would get next to nothing
//! of a busy machine while the audio thread waits for it: then the pool runs every task on the audio thread from the
//! next request on, and says so (Stats::refused; clapjack logs it once).

use oscairn_clap_host::TaskRunner;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering::*};
use std::sync::Arc;
use std::thread::{JoinHandle, Thread};

/// One request: the plugin's task, how many, the next index to take, how many have ended
struct Job<'a> {
    task: &'a (dyn Fn(u32) + Sync),
    total: u32,
    next: AtomicU32,
    done: AtomicU32,
}

struct Shared {
    job: AtomicPtr<Job<'static>>,
    /// Moves with each request: a helper works when it has not seen this one
    generation: AtomicU32,
    /// Helpers that may be looking at the job: the request returns when none is
    busy: AtomicU32,
    stop: AtomicBool,
    /// A helper couldn't take the audio thread's real-time scheduling: tasks run serially
    refused: AtomicBool,
    /// The audio thread's scheduling, for the helpers: policy, priority (-1: not yet known)
    policy: AtomicI32,
    priority: AtomicI32,
    /// Requests run, tasks run, tasks a helper ran
    pub requests: AtomicU64,
    pub tasks: AtomicU64,
    pub helped: AtomicU64,
}

/// The pool: `helpers` threads, joined when it is dropped
pub struct Pool {
    shared: Arc<Shared>,
    threads: Vec<Thread>,
    handles: Vec<JoinHandle<()>>,
}

/// What the pool has done
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub helpers: u32,
    pub requests: u64,
    pub tasks: u64,
    pub helped: u64,
    /// A helper was refused the audio thread's real-time scheduling: every task runs on the audio thread
    pub refused: bool,
}

#[repr(C)]
struct SchedParam {
    sched_priority: i32,
}
extern "C" {
    fn pthread_self() -> usize;
    fn pthread_getschedparam(thread: usize, policy: *mut i32, param: *mut SchedParam) -> i32;
    fn pthread_setschedparam(thread: usize, policy: i32, param: *const SchedParam) -> i32;
}
const SCHED_OTHER: i32 = 0;

impl Pool {
    pub fn new(helpers: u32) -> Pool {
        let shared = Arc::new(Shared {
            job: AtomicPtr::new(std::ptr::null_mut()),
            generation: AtomicU32::new(0),
            busy: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            policy: AtomicI32::new(-1),
            priority: AtomicI32::new(-1),
            requests: AtomicU64::new(0),
            tasks: AtomicU64::new(0),
            helped: AtomicU64::new(0),
        });
        let mut handles = Vec::new();
        for i in 0..helpers {
            let s = shared.clone();
            let spawned = std::thread::Builder::new().name(format!("clapjack-task{i}")).spawn(move || helper(&s));
            match spawned {
                Ok(h) => handles.push(h),
                Err(_) => break, // fewer helpers: the audio thread takes what they don't
            }
        }
        let threads = handles.iter().map(|h| h.thread().clone()).collect();
        Pool { shared, threads, handles }
    }

    pub fn stats(&self) -> Stats {
        Stats {
            helpers: self.threads.len() as u32,
            requests: self.shared.requests.load(Relaxed),
            tasks: self.shared.tasks.load(Relaxed),
            helped: self.shared.helped.load(Relaxed),
            refused: self.shared.refused.load(Relaxed),
        }
    }
}

impl TaskRunner for Pool {
    fn run(&self, tasks: u32, task: &(dyn Fn(u32) + Sync)) -> bool {
        let s = &*self.shared;
        if s.policy.load(Relaxed) < 0 {
            // The audio thread's scheduling, once, for the helpers to take
            let (mut policy, mut param) = (SCHED_OTHER, SchedParam { sched_priority: 0 });
            // SAFETY: this thread's own scheduling, read into our variables.
            if unsafe { pthread_getschedparam(pthread_self(), &mut policy, &mut param) } == 0 {
                s.priority.store(param.sched_priority, Relaxed);
                s.policy.store(policy, Release);
            }
        }
        s.requests.fetch_add(1, Relaxed);
        s.tasks.fetch_add(u64::from(tasks), Relaxed);
        let job = Job { task, total: tasks, next: AtomicU32::new(0), done: AtomicU32::new(0) };
        if tasks > 1 && !self.threads.is_empty() && !s.refused.load(Relaxed) {
            // SAFETY: the job outlives every helper's look at it: cleared, and no helper busy, before this returns.
            s.job.store(std::ptr::from_ref(&job).cast_mut().cast::<Job<'static>>(), Release);
            s.generation.fetch_add(1, Release);
            for t in self.threads.iter().take(tasks as usize - 1) {
                t.unpark();
            }
        }
        work(&job, &s.helped, false);
        while job.done.load(Acquire) < tasks {
            std::hint::spin_loop();
        }
        s.job.store(std::ptr::null_mut(), Release);
        while s.busy.load(Acquire) != 0 {
            std::hint::spin_loop();
        }
        true
    }
}

/// Take tasks from the job until none is left
fn work(job: &Job, helped: &AtomicU64, helper: bool) {
    loop {
        let i = job.next.fetch_add(1, AcqRel);
        if i >= job.total {
            return;
        }
        (job.task)(i);
        if helper {
            helped.fetch_add(1, Relaxed);
        }
        job.done.fetch_add(1, Release);
    }
}

fn helper(s: &Shared) {
    let mut seen = s.generation.load(Acquire);
    let mut scheduled = false;
    loop {
        // Briefly spinning catches the next block's request without a wake-up; then parked
        let mut spins = 0u32;
        while s.generation.load(Acquire) == seen && !s.stop.load(Acquire) {
            if spins < 2000 {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::park();
            }
        }
        if s.stop.load(Acquire) {
            return;
        }
        seen = s.generation.load(Acquire);
        if !scheduled && s.policy.load(Acquire) >= 0 {
            scheduled = true;
            let param = SchedParam { sched_priority: s.priority.load(Relaxed) };
            let policy = s.policy.load(Relaxed);
            // SAFETY: this thread's own scheduling.
            if unsafe { pthread_setschedparam(pthread_self(), policy, &param) } != 0 && policy != SCHED_OTHER {
                s.refused.store(true, Relaxed); // the request that woke it still gets its help; the next ones none
            }
        }
        s.busy.fetch_add(1, AcqRel);
        let job = s.job.load(Acquire);
        // SAFETY: a published job lives until the request returns, which waits for busy to be 0 again.
        if let Some(job) = unsafe { job.as_ref() } {
            work(job, &s.helped, true);
        }
        s.busy.fetch_sub(1, AcqRel);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.stop.store(true, Release);
        for t in &self.threads {
            t.unpark();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn every_task_runs_once() {
        let pool = Pool::new(3);
        for tasks in [1u32, 2, 7, 64] {
            let ran: Vec<AtomicU32> = (0..tasks).map(|_| AtomicU32::new(0)).collect();
            assert!(pool.run(tasks, &|i| {
                ran[i as usize].fetch_add(1, Relaxed);
            }));
            assert!(ran.iter().all(|n| n.load(Relaxed) == 1), "{tasks} tasks: each once");
        }
        let st = pool.stats();
        assert_eq!((st.helpers, st.requests, st.tasks), (3, 4, 74));
    }

    #[test]
    fn helpers_take_tasks_on_other_threads() {
        let pool = Pool::new(3);
        let threads = Mutex::new(std::collections::HashSet::new());
        for _ in 0..50 {
            pool.run(16, &|_| {
                std::thread::sleep(std::time::Duration::from_micros(200));
                threads.lock().unwrap().insert(std::thread::current().id());
            });
        }
        assert!(threads.lock().unwrap().len() > 1, "tasks ran on more than the calling thread");
        assert!(pool.stats().helped > 0);
    }

    #[test]
    fn refused_priority_runs_them_here() {
        let pool = Pool::new(3);
        pool.shared.refused.store(true, Relaxed);
        let here = std::thread::current().id();
        let elsewhere = AtomicU32::new(0);
        for _ in 0..20 {
            pool.run(8, &|_| {
                if std::thread::current().id() != here {
                    elsewhere.fetch_add(1, Relaxed);
                }
            });
        }
        assert_eq!(elsewhere.load(Relaxed), 0);
        assert!(pool.stats().refused);
    }

    #[test]
    fn no_helpers_runs_them_all_here() {
        let pool = Pool::new(0);
        let here = std::thread::current().id();
        let elsewhere = AtomicU32::new(0);
        pool.run(8, &|_| {
            if std::thread::current().id() != here {
                elsewhere.fetch_add(1, Relaxed);
            }
        });
        assert_eq!(elsewhere.load(Relaxed), 0);
    }

    #[test]
    fn parallel_is_faster_for_heavy_tasks() {
        let busy = |_| {
            let end = std::time::Instant::now() + std::time::Duration::from_micros(500);
            while std::time::Instant::now() < end {
                std::hint::spin_loop();
            }
        };
        let time = |pool: &Pool| {
            let start = std::time::Instant::now();
            for _ in 0..20 {
                pool.run(8, &busy);
            }
            start.elapsed()
        };
        let (serial, parallel) = (time(&Pool::new(0)), time(&Pool::new(3)));
        assert!(parallel * 2 < serial, "8 tasks of 0.5 ms: {parallel:?} with 3 helpers, {serial:?} without");
    }
}
