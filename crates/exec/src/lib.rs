//! Runs a logical plan.
//!
//! Every worker thread owns a full copy of the operator tree and pulls batches
//! from its root. The copies share state where it matters: scans take row groups
//! from one queue, and operators that need all of their input meet at a
//! [`Stage`](sync::Stage) to combine what each worker has seen.

mod aggregate;
mod error;
mod filter;
mod hash;
mod join;
mod limit;
mod memory;
mod metrics;
mod node;
mod project;
mod scan;
mod sort;
mod state;
mod sync;

pub use error::{Error, Result};
pub use memory::MemoryTracker;
pub use metrics::{NodeProfile, OperatorMetrics, Profile};
pub use node::{Output, execute};

use std::sync::Arc;

use arrow::array::{ArrayRef, RecordBatch, RecordBatchOptions};
use arrow::datatypes::SchemaRef;

/// Produces rows a batch at a time. `None` means there are no more.
pub trait Operator: Send {
    fn schema(&self) -> SchemaRef;
    fn next(&mut self) -> Result<Option<RecordBatch>>;
    /// Totals so far, over every worker's copy of this operator.
    fn metrics(&self) -> OperatorMetrics;
}

/// Choices that apply to one query.
#[derive(Debug, Clone)]
pub struct Options {
    pub threads: usize,
    /// Most rows in one batch.
    pub batch_size: usize,
    /// Most bytes that joins, groups and sorts may hold.
    pub memory_limit: usize,
}

/// Builds a batch, keeping the row count even when there are no columns.
fn make_batch(schema: &SchemaRef, columns: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    Ok(RecordBatch::try_new_with_options(
        Arc::clone(schema),
        columns,
        &options,
    )?)
}
