use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use arrow::array::{Array, ArrayRef, BooleanArray, RecordBatch, UInt32Array};
use arrow::buffer::NullBuffer;
use arrow::compute::{concat_batches, take};
use arrow::datatypes::SchemaRef;
use pw_expr::{Expr, evaluate, normalize_float_zero};
use pw_planner::BuildSide;

use crate::filter::apply_mask;
use crate::hash::{hash_rows, match_rows};
use crate::memory::{MemoryTracker, Reservation};
use crate::node::Context;
use crate::sync::Stage;
use crate::{Error, Operator, OperatorMetrics, Result, make_batch};

/// Marks the end of a chain in the hash table.
const END: u32 = u32::MAX;
/// Rows a worker adds to the hash table at a time.
const INSERT_CHUNK: usize = 64 * 1024;

pub(crate) struct JoinShared {
    schema: SchemaRef,
    build: BuildSide,
    build_keys: Vec<Expr>,
    probe_keys: Vec<Expr>,
    batch_size: usize,
    memory: Arc<MemoryTracker>,
    collect: Stage<BuildInput, BuildTable>,
    inserted: Stage<(), ()>,
}

impl JoinShared {
    pub fn new(join: &pw_planner::Join, schema: &SchemaRef, ctx: &Context) -> Self {
        let (left, right): (Vec<Expr>, Vec<Expr>) = join.on.iter().cloned().unzip();
        let (build_keys, probe_keys) = match join.build {
            BuildSide::Left => (left, right),
            BuildSide::Right => (right, left),
        };
        JoinShared {
            schema: Arc::clone(schema),
            build: join.build,
            build_keys,
            probe_keys,
            batch_size: ctx.batch_size,
            memory: Arc::clone(&ctx.memory),
            collect: Stage::new(ctx.threads, &ctx.cancel),
            inserted: Stage::new(ctx.threads, &ctx.cancel),
        }
    }
}

/// The rows one worker read from the build side.
struct BuildInput {
    schema: SchemaRef,
    batches: Vec<RecordBatch>,
    hashes: Vec<Vec<u64>>,
    reservation: Reservation,
}

/// All rows of the build side. Rows with the same bucket form a chain: `heads`
/// holds the first row of each bucket and `next` the row after each row.
struct BuildTable {
    rows: RecordBatch,
    keys: Vec<ArrayRef>,
    hashes: Vec<u64>,
    heads: Vec<AtomicU32>,
    next: Vec<AtomicU32>,
    inserted: AtomicUsize,
    _reservations: Vec<Reservation>,
}

impl BuildTable {
    fn new(shared: &JoinShared, inputs: Vec<BuildInput>) -> Result<Self> {
        let mut hashes = Vec::new();
        let mut batches = Vec::new();
        let mut reservations = Vec::new();
        let schema = Arc::clone(&inputs[0].schema);
        for input in inputs {
            batches.extend(input.batches);
            hashes.extend(input.hashes);
            reservations.push(input.reservation);
        }
        let count: usize = batches.iter().map(RecordBatch::num_rows).sum();
        if count >= END as usize {
            return Err(Error::TooManyRows(format!(
                "a join would load {count} rows into memory"
            )));
        }
        let bytes: usize = batches.iter().map(RecordBatch::get_array_memory_size).sum();
        let buckets = (count * 2).next_power_of_two();
        let mut table = Reservation::new(&shared.memory, "a hash join");
        table.grow(bytes + count * 12 + buckets * 4)?;
        let rows = if schema.fields().is_empty() {
            make_batch(&schema, vec![], count)?
        } else {
            concat_batches(&schema, &batches)?
        };
        drop(batches);
        reservations.clear();
        reservations.push(table);
        Ok(BuildTable {
            keys: evaluate_keys(&shared.build_keys, &rows)?,
            rows,
            hashes: hashes.concat(),
            heads: (0..buckets).map(|_| AtomicU32::new(END)).collect(),
            next: (0..count).map(|_| AtomicU32::new(END)).collect(),
            inserted: AtomicUsize::new(0),
            _reservations: reservations,
        })
    }

    fn bucket(&self, hash: u64) -> usize {
        hash as usize & (self.heads.len() - 1)
    }

    /// Links rows into their chains until none are left. Workers run this at the
    /// same time. The meeting that follows makes the links visible to all.
    fn insert(&self) {
        loop {
            let from = self.inserted.fetch_add(INSERT_CHUNK, Relaxed);
            if from >= self.hashes.len() {
                return;
            }
            let to = (from + INSERT_CHUNK).min(self.hashes.len());
            for row in from..to {
                let first = &self.heads[self.bucket(self.hashes[row])];
                self.next[row].store(first.swap(row as u32, Relaxed), Relaxed);
            }
        }
    }
}

fn evaluate_keys(keys: &[Expr], batch: &RecordBatch) -> Result<Vec<ArrayRef>> {
    keys.iter()
        .map(|k| Ok(normalize_float_zero(evaluate(k, batch)?)))
        .collect()
}

/// Drops rows with a null in any key, since null never equals anything.
fn without_null_keys(
    batch: RecordBatch,
    keys: &[Expr],
) -> Result<Option<(RecordBatch, Vec<ArrayRef>)>> {
    let values = evaluate_keys(keys, &batch)?;
    let nulls = values
        .iter()
        .fold(None, |all, k| NullBuffer::union(all.as_ref(), k.nulls()));
    match nulls.filter(|n| n.null_count() > 0) {
        None => Ok(Some((batch, values))),
        Some(valid) => {
            let mask = BooleanArray::new(valid.into_inner(), None);
            match apply_mask(batch, &mask)? {
                None => Ok(None),
                Some(batch) => {
                    let values = evaluate_keys(keys, &batch)?;
                    Ok(Some((batch, values)))
                }
            }
        }
    }
}

/// A batch of the probe side, part way through finding its matches.
struct Probe {
    batch: RecordBatch,
    keys: Vec<ArrayRef>,
    hashes: Vec<u64>,
    row: usize,
    /// The next build row to try for `row`.
    candidate: u32,
}

/// An inner join. One side is loaded into a hash table that all workers share,
/// and the other side is streamed past it.
pub(crate) struct HashJoin {
    build: Box<dyn Operator>,
    probe: Box<dyn Operator>,
    shared: Arc<JoinShared>,
    table: Option<Arc<BuildTable>>,
    current: Option<Probe>,
}

impl HashJoin {
    pub fn new(left: Box<dyn Operator>, right: Box<dyn Operator>, shared: Arc<JoinShared>) -> Self {
        let (build, probe) = match shared.build {
            BuildSide::Left => (left, right),
            BuildSide::Right => (right, left),
        };
        HashJoin {
            build,
            probe,
            shared,
            table: None,
            current: None,
        }
    }

    fn load(&mut self) -> Result<Arc<BuildTable>> {
        let shared = &self.shared;
        let mut input = BuildInput {
            schema: self.build.schema(),
            batches: vec![],
            hashes: vec![],
            reservation: Reservation::new(&shared.memory, "a hash join"),
        };
        while let Some(batch) = self.build.next()? {
            if let Some((batch, keys)) = without_null_keys(batch, &shared.build_keys)? {
                let bytes = batch.get_array_memory_size() + batch.num_rows() * 8;
                input.reservation.grow(bytes)?;
                input.hashes.push(hash_rows(&keys, batch.num_rows())?);
                input.batches.push(batch);
            }
        }
        let table = shared
            .collect
            .meet(input, |inputs| BuildTable::new(shared, inputs))?;
        table.insert();
        shared.inserted.meet((), |_| Ok(()))?;
        Ok(table)
    }

    /// Joins the next stretch of the current probe batch. `None` when it is done.
    fn advance(
        shared: &JoinShared,
        table: &BuildTable,
        probe: &mut Probe,
    ) -> Result<Option<RecordBatch>> {
        while probe.row < probe.hashes.len() {
            let mut probe_rows: Vec<u32> = Vec::with_capacity(shared.batch_size);
            let mut build_rows: Vec<u32> = Vec::with_capacity(shared.batch_size);
            'fill: while probe.row < probe.hashes.len() {
                let hash = probe.hashes[probe.row];
                while probe.candidate != END {
                    if build_rows.len() == shared.batch_size {
                        break 'fill;
                    }
                    let candidate = probe.candidate;
                    if table.hashes[candidate as usize] == hash {
                        probe_rows.push(probe.row as u32);
                        build_rows.push(candidate);
                    }
                    probe.candidate = table.next[candidate as usize].load(Relaxed);
                }
                probe.row += 1;
                probe.candidate = probe.first_candidate(table);
            }
            // Equal hashes almost always mean equal keys, but not always.
            let mut keep = vec![true; build_rows.len()];
            for (b, p) in table.keys.iter().zip(&probe.keys) {
                match_rows(b, &build_rows, p, &probe_rows, &mut keep)?;
            }
            if keep.contains(&false) {
                let mut k = keep.iter();
                build_rows.retain(|_| *k.next().unwrap_or(&false));
                let mut k = keep.iter();
                probe_rows.retain(|_| *k.next().unwrap_or(&false));
            }
            if build_rows.is_empty() {
                continue;
            }
            let count = build_rows.len();
            let (build_rows, probe_rows) =
                (UInt32Array::from(build_rows), UInt32Array::from(probe_rows));
            let pick = |batch: &RecordBatch, rows: &UInt32Array| {
                batch
                    .columns()
                    .iter()
                    .map(|c| take(c, rows, None))
                    .collect::<std::result::Result<Vec<_>, _>>()
            };
            let built = pick(&table.rows, &build_rows)?;
            let probed = pick(&probe.batch, &probe_rows)?;
            let (mut columns, rest) = match shared.build {
                BuildSide::Left => (built, probed),
                BuildSide::Right => (probed, built),
            };
            columns.extend(rest);
            return make_batch(&shared.schema, columns, count).map(Some);
        }
        Ok(None)
    }
}

impl Probe {
    fn first_candidate(&self, table: &BuildTable) -> u32 {
        self.hashes
            .get(self.row)
            .map_or(END, |&h| table.heads[table.bucket(h)].load(Relaxed))
    }
}

impl Operator for HashJoin {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.shared.schema)
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        let table = match &self.table {
            Some(t) => Arc::clone(t),
            None => {
                let table = self.load()?;
                self.table = Some(Arc::clone(&table));
                table
            }
        };
        if table.hashes.is_empty() {
            return Ok(None);
        }
        loop {
            if let Some(probe) = &mut self.current {
                if let Some(batch) = Self::advance(&self.shared, &table, probe)? {
                    return Ok(Some(batch));
                }
                self.current = None;
            }
            let Some(batch) = self.probe.next()? else {
                return Ok(None);
            };
            if let Some((batch, keys)) = without_null_keys(batch, &self.shared.probe_keys)? {
                let mut probe = Probe {
                    hashes: hash_rows(&keys, batch.num_rows())?,
                    keys,
                    batch,
                    row: 0,
                    candidate: END,
                };
                probe.candidate = probe.first_candidate(&table);
                self.current = Some(probe);
            }
        }
    }

    fn metrics(&self) -> OperatorMetrics {
        self.probe.metrics()
    }
}
