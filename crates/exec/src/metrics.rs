use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;

use crate::{Operator, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperatorMetrics {
    pub rows: u64,
    pub batches: u64,
    /// Time inside the operator and everything below it, added up over workers.
    pub time: Duration,
}

/// Counters shared by every worker's copy of one operator.
#[derive(Debug, Default)]
pub(crate) struct Counters {
    rows: AtomicU64,
    batches: AtomicU64,
    nanos: AtomicU64,
    pub row_groups_read: AtomicU64,
    pub bytes_read: AtomicU64,
}

impl Counters {
    pub fn snapshot(&self) -> OperatorMetrics {
        OperatorMetrics {
            rows: self.rows.load(Relaxed),
            batches: self.batches.load(Relaxed),
            time: Duration::from_nanos(self.nanos.load(Relaxed)),
        }
    }
}

/// Counts and times each call to the operator inside.
pub(crate) struct Metered {
    pub inner: Box<dyn Operator>,
    pub counters: Arc<Counters>,
}

impl Operator for Metered {
    fn schema(&self) -> SchemaRef {
        self.inner.schema()
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        let start = Instant::now();
        let result = self.inner.next();
        let nanos = start.elapsed().as_nanos() as u64;
        self.counters.nanos.fetch_add(nanos, Relaxed);
        if let Ok(Some(batch)) = &result {
            self.counters
                .rows
                .fetch_add(batch.num_rows() as u64, Relaxed);
            self.counters.batches.fetch_add(1, Relaxed);
        }
        result
    }

    fn metrics(&self) -> OperatorMetrics {
        self.counters.snapshot()
    }
}

/// What one operator did, for `EXPLAIN ANALYZE`.
#[derive(Debug, Clone)]
pub struct NodeProfile {
    pub depth: usize,
    pub description: String,
    pub rows: u64,
    pub batches: u64,
    /// Time in this operator alone, averaged over workers. It includes time spent
    /// waiting for other workers to finish the same step.
    pub time: Duration,
    /// Compressed bytes read, for scans.
    pub bytes_read: u64,
    pub row_groups_read: u64,
}

/// Where the time of one run went. Each part is measured, and none is worked out
/// as a remainder, so comparing [`Profile::total`] with a wall clock is a real check.
#[derive(Debug, Clone)]
pub struct Profile {
    pub threads: usize,
    pub nodes: Vec<NodeProfile>,
    /// Building shared state and starting threads, until the average worker began.
    pub setup: Duration,
    /// Workers that ran out of work before the last one finished, on average.
    pub idle: Duration,
    pub peak_memory: usize,
}

impl Profile {
    pub fn total(&self) -> Duration {
        self.setup + self.idle + self.nodes.iter().map(|n| n.time).sum::<Duration>()
    }
}
