use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ripper_io::{Error, Result};

/// Tells other threads how far a long task is, and lets them cancel it.
#[derive(Clone, Default)]
pub struct Progress(Arc<State>);

#[derive(Default)]
struct State {
    step: Mutex<String>,
    done: AtomicUsize,
    total: AtomicUsize,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn start(&self, step: impl Into<String>, total: usize) {
        *self.0.step.lock().unwrap() = step.into();
        self.0.done.store(0, Ordering::Relaxed);
        self.0.total.store(total, Ordering::Relaxed);
    }

    pub fn advance(&self) {
        self.0.done.fetch_add(1, Ordering::Relaxed);
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// An error if the task was cancelled.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() { Err(Error::new("cancelled")) } else { Ok(()) }
    }

    /// The current step, and the part of it which is done if that is known.
    pub fn state(&self) -> (String, Option<f32>) {
        let total = self.0.total.load(Ordering::Relaxed);
        let done = self.0.done.load(Ordering::Relaxed);
        (self.0.step.lock().unwrap().clone(), (total > 0).then(|| (done as f32 / total as f32).min(1.0)))
    }
}
