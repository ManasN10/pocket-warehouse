use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{Error, Result};

/// Counts the bytes held by operators that keep their input, and refuses to go
/// past a limit. The engine never spills to disk.
#[derive(Debug)]
pub struct MemoryTracker {
    limit: usize,
    used: AtomicUsize,
    peak: AtomicUsize,
}

impl MemoryTracker {
    pub fn new(limit: usize) -> Self {
        MemoryTracker {
            limit,
            used: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }
}

/// One operator's share. The bytes are given back when it is dropped.
#[derive(Debug)]
pub struct Reservation {
    tracker: Arc<MemoryTracker>,
    operator: &'static str,
    held: usize,
}

impl Reservation {
    pub fn new(tracker: &Arc<MemoryTracker>, operator: &'static str) -> Self {
        Reservation {
            tracker: Arc::clone(tracker),
            operator,
            held: 0,
        }
    }

    pub fn grow(&mut self, bytes: usize) -> Result<()> {
        self.resize(self.held + bytes)
    }

    /// Sets the number of bytes held.
    pub fn resize(&mut self, bytes: usize) -> Result<()> {
        if bytes <= self.held {
            self.tracker
                .used
                .fetch_sub(self.held - bytes, Ordering::Relaxed);
            self.held = bytes;
            return Ok(());
        }
        let more = bytes - self.held;
        let total = self.tracker.used.fetch_add(more, Ordering::Relaxed) + more;
        self.held = bytes;
        if total > self.tracker.limit {
            return Err(Error::Memory {
                operator: self.operator,
                needed_mb: total >> 20,
                limit_mb: self.tracker.limit >> 20,
            });
        }
        self.tracker.peak.fetch_max(total, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.tracker.used.fetch_sub(self.held, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_past_the_limit_and_gives_bytes_back() {
        let tracker = Arc::new(MemoryTracker::new(100));
        let mut a = Reservation::new(&tracker, "a");
        a.grow(60).unwrap();
        {
            let mut b = Reservation::new(&tracker, "b");
            assert!(matches!(
                b.grow(60),
                Err(Error::Memory { operator: "b", .. })
            ));
        }
        a.grow(30).unwrap();
        a.resize(10).unwrap();
        assert_eq!(tracker.used.load(Ordering::Relaxed), 10);
        assert_eq!(tracker.peak(), 90);
    }
}
