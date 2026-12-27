use std::sync::{Arc, Mutex, PoisonError};

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;

use crate::{Operator, OperatorMetrics, Result};

/// Rows still to skip and to return, over all workers.
pub(crate) struct LimitShared(Mutex<(usize, usize)>);

impl LimitShared {
    pub fn new(offset: usize, fetch: Option<usize>) -> Self {
        LimitShared(Mutex::new((offset, fetch.unwrap_or(usize::MAX))))
    }
}

/// Skips `offset` rows, returns the next `fetch`, and then stops reading.
pub(crate) struct Limit {
    input: Box<dyn Operator>,
    shared: Arc<LimitShared>,
}

impl Limit {
    pub fn new(input: Box<dyn Operator>, shared: Arc<LimitShared>) -> Self {
        Limit { input, shared }
    }
}

impl Operator for Limit {
    fn schema(&self) -> SchemaRef {
        self.input.schema()
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            // Stopping here is safe even if other workers are still below. A row
            // was returned, so every meeting point under this node has passed.
            if self
                .shared
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1
                == 0
            {
                return Ok(None);
            }
            let Some(batch) = self.input.next()? else {
                return Ok(None);
            };
            let mut left = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            let skip = left.0.min(batch.num_rows());
            let take = left.1.min(batch.num_rows() - skip);
            left.0 -= skip;
            left.1 -= take;
            drop(left);
            if take > 0 {
                return Ok(Some(batch.slice(skip, take)));
            }
        }
    }

    fn metrics(&self) -> OperatorMetrics {
        self.input.metrics()
    }
}
