use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use arrow::array::{RecordBatch, UInt32Array};
use arrow::compute::{SortOptions, concat_batches, take_record_batch};
use arrow::datatypes::SchemaRef;
use arrow::row::{RowConverter, SortField};
use pw_expr::{Expr, evaluate, normalize_float_zero};
use pw_planner::SortKey;

use crate::memory::{MemoryTracker, Reservation};
use crate::node::Context;
use crate::sync::Stage;
use crate::{Error, Operator, OperatorMetrics, Result};

/// With a limit, rows that cannot make the cut are dropped each time this many pile up.
const COMPACT_ROWS: usize = 64 * 1024;

pub(crate) struct SortShared {
    schema: SchemaRef,
    keys: Vec<Expr>,
    converter: RowConverter,
    fetch: Option<usize>,
    batch_size: usize,
    memory: Arc<MemoryTracker>,
    collected: Stage<(Vec<RecordBatch>, Reservation), RecordBatch>,
    /// Set by the worker that returns the sorted rows.
    claimed: AtomicBool,
}

impl SortShared {
    pub fn new(
        keys: &[SortKey],
        fetch: Option<usize>,
        schema: &SchemaRef,
        ctx: &Context,
    ) -> Result<Self> {
        let fields = keys
            .iter()
            .map(|k| {
                let options = SortOptions::new(k.descending, k.nulls_first);
                SortField::new_with_options(k.expr.data_type(), options)
            })
            .collect();
        Ok(SortShared {
            schema: Arc::clone(schema),
            keys: keys.iter().map(|k| k.expr.clone()).collect(),
            converter: RowConverter::new(fields)?,
            fetch,
            batch_size: ctx.batch_size,
            memory: Arc::clone(&ctx.memory),
            collected: Stage::new(ctx.threads, &ctx.cancel),
            claimed: AtomicBool::new(false),
        })
    }

    /// Sorts the rows of all batches, keeping only the first `fetch`.
    fn sort(&self, batches: &[RecordBatch]) -> Result<RecordBatch> {
        let rows = concat_batches(&self.schema, batches)?;
        if rows.num_rows() >= u32::MAX as usize {
            return Err(Error::TooManyRows("a sort has over 4 billion rows".into()));
        }
        let keys = self
            .keys
            .iter()
            .map(|k| Ok(normalize_float_zero(evaluate(k, &rows)?)))
            .collect::<Result<Vec<_>>>()?;
        // The encoded keys compare as plain bytes in the order SQL asks for.
        let keys = self.converter.convert_columns(&keys)?;
        let compare = |a: &u32, b: &u32| keys.row(*a as usize).cmp(&keys.row(*b as usize));
        let mut order: Vec<u32> = (0..rows.num_rows() as u32).collect();
        if let Some(n) = self.fetch.filter(|&n| n < order.len()) {
            if n > 0 {
                order.select_nth_unstable_by(n - 1, compare);
            }
            order.truncate(n);
        }
        order.sort_unstable_by(compare);
        Ok(take_record_batch(&rows, &UInt32Array::from(order))?)
    }
}

/// `ORDER BY`. Workers collect rows and one of them returns them in order.
pub(crate) struct Sort {
    input: Box<dyn Operator>,
    shared: Arc<SortShared>,
    /// Sorted rows still to return.
    rest: Option<RecordBatch>,
    started: bool,
}

impl Sort {
    pub fn new(input: Box<dyn Operator>, shared: Arc<SortShared>) -> Self {
        Sort {
            input,
            shared,
            rest: None,
            started: false,
        }
    }

    fn collect(&mut self) -> Result<Option<RecordBatch>> {
        let shared = &self.shared;
        let mut batches: Vec<RecordBatch> = Vec::new();
        let mut held = 0;
        let mut reservation = Reservation::new(&shared.memory, "ORDER BY");
        while let Some(batch) = self.input.next()? {
            held += batch.num_rows();
            reservation.grow(batch.get_array_memory_size())?;
            batches.push(batch);
            if let Some(n) = shared.fetch
                && held > COMPACT_ROWS.max(n.saturating_mul(4))
            {
                let top = shared.sort(&batches)?;
                held = top.num_rows();
                reservation.resize(top.get_array_memory_size())?;
                batches = vec![top];
            }
        }
        let sorted = shared.collected.meet((batches, reservation), |inputs| {
            let batches: Vec<RecordBatch> = inputs.iter().flat_map(|(b, _)| b.clone()).collect();
            shared.sort(&batches)
        })?;
        let first = !shared.claimed.swap(true, Relaxed);
        Ok(first.then(|| sorted.as_ref().clone()))
    }
}

impl Operator for Sort {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.shared.schema)
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        if !self.started {
            self.started = true;
            self.rest = self.collect()?;
        }
        let Some(rows) = self.rest.take().filter(|r| r.num_rows() > 0) else {
            return Ok(None);
        };
        let count = rows.num_rows().min(self.shared.batch_size);
        if count < rows.num_rows() {
            self.rest = Some(rows.slice(count, rows.num_rows() - count));
        }
        Ok(Some(rows.slice(0, count)))
    }

    fn metrics(&self) -> OperatorMetrics {
        self.input.metrics()
    }
}
