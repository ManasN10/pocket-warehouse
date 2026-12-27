use std::sync::Arc;

use arrow::array::{BooleanArray, RecordBatch};
use arrow::compute::filter_record_batch;
use arrow::datatypes::SchemaRef;
use pw_expr::{Expr, evaluate_predicate};

use crate::{Operator, OperatorMetrics, Result, make_batch};

/// Keeps the rows where a condition is true.
pub(crate) struct Filter {
    input: Box<dyn Operator>,
    predicate: Arc<Expr>,
}

impl Filter {
    pub fn new(input: Box<dyn Operator>, predicate: Arc<Expr>) -> Self {
        Filter { input, predicate }
    }
}

impl Operator for Filter {
    fn schema(&self) -> SchemaRef {
        self.input.schema()
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        while let Some(batch) = self.input.next()? {
            let mask = evaluate_predicate(&self.predicate, &batch)?;
            if let Some(kept) = apply_mask(batch, &mask)? {
                return Ok(Some(kept));
            }
        }
        Ok(None)
    }

    fn metrics(&self) -> OperatorMetrics {
        self.input.metrics()
    }
}

/// `None` when no row is left.
pub(crate) fn apply_mask(batch: RecordBatch, mask: &BooleanArray) -> Result<Option<RecordBatch>> {
    let kept = mask.true_count();
    if kept == 0 {
        Ok(None)
    } else if kept == mask.len() {
        Ok(Some(batch))
    } else if batch.num_columns() == 0 {
        Ok(Some(make_batch(&batch.schema(), vec![], kept)?))
    } else {
        Ok(Some(filter_record_batch(&batch, mask)?))
    }
}
