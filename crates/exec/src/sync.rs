use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::{Error, Result};

/// Tells every worker to stop after one of them fails.
#[derive(Debug, Default)]
pub struct Cancel(AtomicBool);

impl Cancel {
    pub fn set(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// A point where all workers meet. Each hands in a value, the last one to arrive
/// combines them, and everyone leaves with the shared result.
pub struct Stage<I, O> {
    workers: usize,
    cancel: Arc<Cancel>,
    state: Mutex<(Vec<I>, Option<Arc<O>>)>,
    done: Condvar,
}

impl<I, O> Stage<I, O> {
    pub fn new(workers: usize, cancel: &Arc<Cancel>) -> Self {
        Stage {
            workers,
            cancel: Arc::clone(cancel),
            state: Mutex::new((Vec::new(), None)),
            done: Condvar::new(),
        }
    }

    pub fn meet(&self, input: I, combine: impl FnOnce(Vec<I>) -> Result<O>) -> Result<Arc<O>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0.push(input);
        if state.0.len() == self.workers {
            let output = Arc::new(combine(std::mem::take(&mut state.0))?);
            state.1 = Some(Arc::clone(&output));
            self.done.notify_all();
            return Ok(output);
        }
        loop {
            if let Some(output) = &state.1 {
                return Ok(Arc::clone(output));
            }
            self.cancel.check()?;
            // The timeout matters only when another worker fails and never arrives.
            state = self
                .done
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyone_gets_the_combined_value() {
        let stage = Stage::new(4, &Arc::default());
        let totals: Vec<i32> = std::thread::scope(|s| {
            let handles: Vec<_> = (1..=4)
                .map(|i| {
                    let stage = &stage;
                    s.spawn(move || *stage.meet(i, |all| Ok(all.iter().sum::<i32>())).unwrap())
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(totals, [10, 10, 10, 10]);
    }

    #[test]
    fn a_failed_worker_releases_the_others() {
        let cancel = Arc::new(Cancel::default());
        let stage: Stage<(), ()> = Stage::new(2, &cancel);
        std::thread::scope(|s| {
            let waiting = s.spawn(|| stage.meet((), |_| Ok(())));
            cancel.set();
            assert!(matches!(waiting.join().unwrap(), Err(Error::Cancelled)));
        });
    }
}
