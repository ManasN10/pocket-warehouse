use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use pw_expr::{Expr, evaluate};

use crate::{Operator, OperatorMetrics, Result, make_batch};

/// Computes each output column from the input.
pub(crate) struct Project {
    input: Box<dyn Operator>,
    exprs: Arc<[Expr]>,
    schema: SchemaRef,
}

impl Project {
    pub fn new(input: Box<dyn Operator>, exprs: Arc<[Expr]>, schema: SchemaRef) -> Self {
        Project {
            input,
            exprs,
            schema,
        }
    }
}

impl Operator for Project {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        let Some(batch) = self.input.next()? else {
            return Ok(None);
        };
        let columns = self
            .exprs
            .iter()
            .map(|e| evaluate(e, &batch))
            .collect::<pw_expr::Result<Vec<_>>>()?;
        make_batch(&self.schema, columns, batch.num_rows()).map(Some)
    }

    fn metrics(&self) -> OperatorMetrics {
        self.input.metrics()
    }
}
