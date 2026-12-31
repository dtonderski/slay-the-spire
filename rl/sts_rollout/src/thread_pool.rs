//! Zero-unsafe, zero-dependency persistent worker thread pool for parallel wave execution.

use std::sync::mpsc;
use std::thread::{self, JoinHandle};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Persistent thread pool with per-worker channels (zero OS thread spawns per wave).
pub struct WorkerPool {
    senders: Vec<mpsc::Sender<Job>>,
    handles: Vec<JoinHandle<()>>,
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
                    job();
                }
            });
            senders.push(tx);
            handles.push(handle);
        }
        Self { senders, handles }
    }

    pub fn num_threads(&self) -> usize {
        self.senders.len()
    }

    /// Map `items` in parallel across the persistent threads, preserving exact input order.
    pub fn par_map<T, R, F>(&self, items: Vec<T>, f: F) -> Vec<R>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T) -> R + Send + Sync + 'static,
    {
        let n = items.len();
        if n == 0 {
            return Vec::new();
        }
        let workers = self.senders.len().min(n);
        if workers <= 1 {
            return items.into_iter().map(f).collect();
        }
        let f = std::sync::Arc::new(f);
        let base = n / workers;
        let rem = n % workers;
        let mut iter = items.into_iter();
        let mut receivers = Vec::with_capacity(workers);
        for w in 0..workers {
            let sz = base + usize::from(w < rem);
            let chunk: Vec<T> = iter.by_ref().take(sz).collect();
            let (rtx, rrx) = mpsc::sync_channel::<Vec<R>>(1);
            let f_cl = std::sync::Arc::clone(&f);
            let job: Job = Box::new(move || {
                let res: Vec<R> = chunk.into_iter().map(|x| f_cl(x)).collect();
                let _ = rtx.send(res);
            });
            self.senders[w].send(job).expect("worker thread died");
            receivers.push(rrx);
        }
        let mut out = Vec::with_capacity(n);
        for rrx in receivers {
            out.extend(rrx.recv().expect("worker result channel dropped"));
        }
        out
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.senders.clear();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}
