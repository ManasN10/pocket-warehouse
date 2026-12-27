use std::collections::BTreeSet;
use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use arrow::array::RecordBatch;
use arrow::compute::and;
use arrow::datatypes::SchemaRef;
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};
use pw_catalog::Table;
use pw_expr::{Expr, evaluate_predicate};

use crate::filter::apply_mask;
use crate::metrics::Counters;
use crate::node::Context;
use crate::sync::Cancel;
use crate::{Error, Operator, OperatorMetrics, Result, make_batch};

pub(crate) struct ScanShared {
    table: Arc<Table>,
    schema: SchemaRef,
    /// Row groups to read, and how many of them workers have taken.
    row_groups: Vec<usize>,
    taken: AtomicUsize,
    /// Table columns to read, which include those that only filters use.
    read: Vec<usize>,
    /// Position among `read` of each output column.
    output: Vec<usize>,
    /// Conditions, with positions among `read`.
    filters: Vec<Expr>,
    batch_size: usize,
    cancel: Arc<Cancel>,
    counters: Arc<Counters>,
}

impl ScanShared {
    pub fn new(
        scan: &pw_planner::Scan,
        schema: &SchemaRef,
        ctx: &Context,
        counters: &Arc<Counters>,
    ) -> Self {
        let mut wanted: BTreeSet<usize> = scan.columns.iter().copied().collect();
        scan.filters.iter().for_each(|f| wanted.extend(f.columns()));
        let read: Vec<usize> = wanted.into_iter().collect();
        let place = |c: usize| read.partition_point(|&r| r < c);
        ScanShared {
            schema: Arc::clone(schema),
            row_groups: match &scan.row_groups {
                Some(groups) => groups.clone(),
                None => (0..scan.table.row_groups.len()).collect(),
            },
            taken: AtomicUsize::new(0),
            output: scan.columns.iter().map(|&c| place(c)).collect(),
            filters: scan
                .filters
                .iter()
                .map(|f| f.clone().remap(&place))
                .collect(),
            table: Arc::clone(&scan.table),
            read,
            batch_size: ctx.batch_size,
            cancel: Arc::clone(&ctx.cancel),
            counters: Arc::clone(counters),
        }
    }

    fn read_error(&self, row_group: usize, message: impl ToString) -> Error {
        Error::Read {
            file: self.table.path.display().to_string(),
            row_group,
            message: message.to_string(),
        }
    }

    /// Takes the next row group from the queue and opens it.
    fn open_next(&self) -> Result<Option<(usize, ParquetRecordBatchReader)>> {
        let Some(&group) = self.row_groups.get(self.taken.fetch_add(1, Relaxed)) else {
            return Ok(None);
        };
        self.cancel.check()?;
        let stats = &self.table.row_groups[group];
        let bytes = self.read.iter().map(|&c| stats.bytes[c]).sum();
        self.counters.row_groups_read.fetch_add(1, Relaxed);
        self.counters.bytes_read.fetch_add(bytes, Relaxed);

        let file = File::open(&self.table.path).map_err(|e| self.read_error(group, e))?;
        let builder =
            ParquetRecordBatchReaderBuilder::new_with_metadata(file, self.table.metadata.clone());
        let columns = ProjectionMask::roots(builder.parquet_schema(), self.read.iter().copied());
        let reader = builder
            .with_projection(columns)
            .with_row_groups(vec![group])
            .with_batch_size(self.batch_size)
            .build()
            .map_err(|e| self.read_error(group, e))?;
        Ok(Some((group, reader)))
    }
}

/// Reads the columns a query needs, one row group at a time, and checks the
/// scan's conditions.
pub(crate) struct Scan {
    shared: Arc<ScanShared>,
    current: Option<(usize, ParquetRecordBatchReader)>,
}

impl Scan {
    pub fn new(shared: Arc<ScanShared>) -> Self {
        Scan {
            shared,
            current: None,
        }
    }

    fn filter(&self, batch: &RecordBatch) -> Result<Option<RecordBatch>> {
        let shared = &self.shared;
        let columns = shared
            .output
            .iter()
            .map(|&i| Arc::clone(batch.column(i)))
            .collect();
        let output = make_batch(&shared.schema, columns, batch.num_rows())?;
        let mut mask = None;
        for filter in &shared.filters {
            let next = evaluate_predicate(filter, batch)?;
            mask = Some(match mask {
                Some(m) => and(&m, &next)?,
                None => next,
            });
        }
        match mask {
            Some(mask) => apply_mask(output, &mask),
            None => Ok(Some(output)),
        }
    }
}

impl Operator for Scan {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.shared.schema)
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        loop {
            if self.current.is_none() {
                self.current = self.shared.open_next()?;
            }
            let Some((group, reader)) = &mut self.current else {
                return Ok(None);
            };
            match reader.next() {
                Some(Ok(batch)) => {
                    if let Some(kept) = self.filter(&batch)? {
                        return Ok(Some(kept));
                    }
                }
                Some(Err(e)) => return Err(self.shared.read_error(*group, e)),
                None => self.current = None,
            }
        }
    }

    fn metrics(&self) -> OperatorMetrics {
        self.shared.counters.snapshot()
    }
}
