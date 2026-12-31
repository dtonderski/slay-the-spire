//! Zero-unsafe, zero-dependency persistent worker thread pool with timeout & panic recovery.

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolError {
    Timeout,
    WorkerPanicked(String),
}

/// Extract a human-readable message from a caught Rust panic payload.
pub fn panic_payload_string(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Persistent thread pool with per-worker channels (zero OS thread spawns per wave).
///
/// Worker threads catch panics per job so a panic never kills a worker permanently.
/// If a timed call hits its deadline, the pool detaches the wedged threads and respawns
/// a fresh set of workers so subsequent batches recover cleanly without hanging `Drop`.
pub struct WorkerPool {
    senders: Vec<mpsc::Sender<Job>>,
    handles: Vec<JoinHandle<()>>,
    detached: bool,
}

impl WorkerPool {
    pub fn new(num_threads: usize) -> Self {
        let count = num_threads.max(1);
        let mut senders = Vec::with_capacity(count);
        let mut handles = Vec::with_capacity(count);
        for _ in 0..count {
            let (tx, rx) = mpsc::channel::<Job>();
            let handle = thread::spawn(move || {
                while let Ok(job) = rx.recv() {
                    let _ = catch_unwind(AssertUnwindSafe(job));
                }
            });
            senders.push(tx);
            handles.push(handle);
        }
        Self {
            senders,
            handles,
            detached: false,
        }
    }

    pub fn num_threads(&self) -> usize {
        self.senders.len()
    }

    /// Detach current worker handles (so Drop will not block on wedged threads) and spawn fresh ones.
    pub fn respawn(&mut self) {
        let n = self.num_threads();
        self.detached = true;
        let fresh = Self::new(n);
        let _old = std::mem::replace(self, fresh);
    }

    /// Map `items` in parallel across the persistent threads with an optional wall-clock timeout,
    /// preserving exact input order.
    pub fn par_map_timeout<T, R, F>(
        &mut self,
        items: Vec<T>,
        timeout: Option<Duration>,
        f: F,
    ) -> Result<Vec<R>, PoolError>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T) -> R + Send + Sync + 'static,
    {
        let n = items.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        let workers = self.senders.len().min(n);
        if timeout.is_none() && workers <= 1 {
            return catch_unwind(AssertUnwindSafe(|| items.into_iter().map(f).collect()))
                .map_err(|p| PoolError::WorkerPanicked(panic_payload_string(p)));
        }

        let f = Arc::new(f);
        let base = n / workers;
        let rem = n % workers;
        let mut iter = items.into_iter();
        let mut receivers = Vec::with_capacity(workers);
        for w in 0..workers {
            let sz = base + usize::from(w < rem);
            let chunk: Vec<T> = iter.by_ref().take(sz).collect();
            let (rtx, rrx) = mpsc::sync_channel::<Result<Vec<R>, String>>(1);
            let f_cl = Arc::clone(&f);
            let job: Job = Box::new(move || {
                let res = catch_unwind(AssertUnwindSafe(|| {
                    chunk.into_iter().map(|x| f_cl(x)).collect::<Vec<R>>()
                }))
                .map_err(panic_payload_string);
                let _ = rtx.send(res);
            });
            if self.senders[w].send(job).is_err() {
                self.respawn();
                return Err(PoolError::WorkerPanicked(
                    "worker thread disconnected".to_owned(),
                ));
            }
            receivers.push(rrx);
        }

        let deadline = timeout.map(|d| Instant::now() + d);
        let mut out = Vec::with_capacity(n);
        for rrx in receivers {
            let chunk_res = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    match rrx.recv_timeout(rem) {
                        Ok(res) => res,
                        Err(RecvTimeoutError::Timeout) => {
                            self.respawn();
                            return Err(PoolError::Timeout);
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            self.respawn();
                            return Err(PoolError::WorkerPanicked(
                                "worker result channel dropped".to_owned(),
                            ));
                        }
                    }
                }
                None => match rrx.recv() {
                    Ok(res) => res,
                    Err(_) => {
                        self.respawn();
                        return Err(PoolError::WorkerPanicked(
                            "worker result channel dropped".to_owned(),
                        ));
                    }
                },
            };
            match chunk_res {
                Ok(v) => out.extend(v),
                Err(msg) => return Err(PoolError::WorkerPanicked(msg)),
            }
        }
        Ok(out)
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.senders.clear();
        if !self.detached {
            for h in self.handles.drain(..) {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn par_map_preserves_order_and_recovers_from_panic() {
        let mut pool = WorkerPool::new(4);
        let res = pool
            .par_map_timeout((0..20).collect(), None, |x| x * x)
            .expect("normal map should succeed");
        let expected: Vec<i32> = (0..20).map(|x| x * x).collect();
        assert_eq!(res, expected);

        let err = pool
            .par_map_timeout(vec![1, 2, 3, 4], None, |x| -> i32 {
                if x == 3 {
                    panic!("synthetic encoder boom");
                }
                x
            })
            .expect_err("panic must return WorkerPanicked");
        match err {
            PoolError::WorkerPanicked(msg) => assert!(msg.contains("synthetic encoder boom")),
            other => panic!("expected WorkerPanicked, got {other:?}"),
        }

        // Pool remains healthy after a worker panic
        let after = pool
            .par_map_timeout(vec![5, 6, 7, 8], None, |x| x + 1)
            .expect("pool must recover after panic");
        assert_eq!(after, vec![6, 7, 8, 9]);
    }

    #[test]
    fn par_map_timeout_detaches_hung_worker_and_recovers() {
        let mut pool = WorkerPool::new(2);
        let err = pool
            .par_map_timeout(vec![1, 2], Some(Duration::from_millis(30)), |x| {
                if x == 1 {
                    thread::sleep(Duration::from_millis(500));
                }
                x
            })
            .expect_err("slow job must time out");
        assert_eq!(err, PoolError::Timeout);

        // Immediately usable after timeout respawn
        let recovered = pool
            .par_map_timeout(vec![10, 20, 30], Some(Duration::from_secs(2)), |x| x * 2)
            .expect("respawned pool must handle subsequent batches");
        assert_eq!(recovered, vec![20, 40, 60]);
    }
}
