use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use arrow::array::{ArrayRef, RecordBatch};
use arrow::datatypes::SchemaRef;
use arrow::row::{RowConverter, SortField};
use hashbrown::HashTable;
use pw_expr::{Expr, evaluate, normalize_float_zero};
use pw_planner::Aggregate;

use crate::hash::hash_bytes;
use crate::memory::{MemoryTracker, Reservation};
use crate::node::Context;
use crate::state::State;
use crate::sync::Stage;
use crate::{Error, Operator, OperatorMetrics, Result, make_batch};

/// Below this many groups one worker merges everything, because splitting the
/// work would cost more than it saves.
const SMALL_MERGE: usize = 10_000;
const PARTITIONS: usize = 64;

pub(crate) struct AggregateShared {
    schema: SchemaRef,
    groups: Vec<Expr>,
    aggregates: Vec<Aggregate>,
    /// Turns the group keys of a row into bytes and back.
    converter: RowConverter,
    batch_size: usize,
    memory: Arc<MemoryTracker>,
    collected: Stage<GroupTable, Vec<GroupTable>>,
    split: Stage<Vec<Vec<u32>>, Vec<Vec<Vec<u32>>>>,
    /// Partitions that workers have taken.
    taken: AtomicUsize,
}

impl AggregateShared {
    pub fn new(
        groups: &[Expr],
        aggregates: &[Aggregate],
        schema: &SchemaRef,
        ctx: &Context,
    ) -> Result<Self> {
        let fields = groups
            .iter()
            .map(|g| SortField::new(g.data_type()))
            .collect();
        Ok(AggregateShared {
            schema: Arc::clone(schema),
            groups: groups.to_vec(),
            aggregates: aggregates.to_vec(),
            converter: RowConverter::new(fields)?,
            batch_size: ctx.batch_size,
            memory: Arc::clone(&ctx.memory),
            collected: Stage::new(ctx.threads, &ctx.cancel),
            split: Stage::new(ctx.threads, &ctx.cancel),
            taken: AtomicUsize::new(0),
        })
    }
}

/// Groups found so far, numbered in the order they appeared.
struct GroupTable {
    /// Finds a group's number from its key.
    index: HashTable<u32>,
    hashes: Vec<u64>,
    /// Encoded keys, end to end. Key `g` is at `ends[g - 1]..ends[g]`.
    keys: Vec<u8>,
    ends: Vec<usize>,
    states: Vec<State>,
    reservation: Reservation,
}

impl GroupTable {
    fn new(shared: &AggregateShared) -> Result<Self> {
        Ok(GroupTable {
            index: HashTable::new(),
            hashes: vec![],
            keys: vec![],
            ends: vec![],
            states: shared
                .aggregates
                .iter()
                .map(State::new)
                .collect::<Result<_>>()?,
            reservation: Reservation::new(&shared.memory, "GROUP BY"),
        })
    }

    fn len(&self) -> usize {
        self.hashes.len()
    }

    fn key(&self, group: usize) -> &[u8] {
        let start = if group == 0 { 0 } else { self.ends[group - 1] };
        &self.keys[start..self.ends[group]]
    }

    /// The number of the group with this key, adding it if it is new.
    #[inline]
    fn find_or_add(&mut self, hash: u64, key: &[u8]) -> u32 {
        let found = self.index.find(hash, |&g| {
            self.hashes[g as usize] == hash && self.key(g as usize) == key
        });
        if let Some(&group) = found {
            return group;
        }
        let group = self.hashes.len() as u32;
        self.hashes.push(hash);
        self.keys.extend_from_slice(key);
        self.ends.push(self.keys.len());
        let hashes = &self.hashes;
        self.index
            .insert_unique(hash, group, |&g| hashes[g as usize]);
        group
    }

    fn grow_states(&mut self) -> Result<()> {
        let groups = self.len();
        if groups >= u32::MAX as usize {
            return Err(Error::TooManyRows(
                "GROUP BY found over 4 billion groups".into(),
            ));
        }
        self.states.iter_mut().for_each(|s| s.resize(groups));
        let width: usize = self.states.iter().map(State::width).sum();
        self.reservation
            .resize(self.keys.len() + groups * (width + 24))
    }

    fn update(&mut self, shared: &AggregateShared, batch: &RecordBatch) -> Result<()> {
        let rows = batch.num_rows();
        let groups = if shared.groups.is_empty() {
            self.find_or_add(0, &[]);
            vec![0; rows]
        } else {
            let keys = shared
                .groups
                .iter()
                .map(|g| Ok(normalize_float_zero(evaluate(g, batch)?)))
                .collect::<Result<Vec<_>>>()?;
            let encoded = shared.converter.convert_columns(&keys)?;
            encoded
                .iter()
                .map(|key| self.find_or_add(hash_bytes(key.data()), key.data()))
                .collect()
        };
        self.grow_states()?;
        for (state, aggregate) in self.states.iter_mut().zip(&shared.aggregates) {
            let values = aggregate
                .input
                .as_ref()
                .map(|e| evaluate(e, batch))
                .transpose()?;
            state.update(&groups, values.as_ref())?;
        }
        Ok(())
    }

    /// Adds the listed groups of `other`.
    fn merge(&mut self, other: &GroupTable, groups: &[u32]) -> Result<()> {
        let to: Vec<u32> = groups
            .iter()
            .map(|&g| self.find_or_add(other.hashes[g as usize], other.key(g as usize)))
            .collect();
        self.grow_states()?;
        for (state, from) in self.states.iter_mut().zip(&other.states) {
            state.merge(from, groups, &to)?;
        }
        Ok(())
    }

    fn emit(&self, shared: &AggregateShared, range: Range<usize>) -> Result<RecordBatch> {
        let rows = range.len();
        let mut columns: Vec<ArrayRef> = if shared.groups.is_empty() {
            vec![]
        } else {
            let parser = shared.converter.parser();
            let keys = range.clone().map(|g| parser.parse(self.key(g)));
            shared.converter.convert_rows(keys)?
        };
        for state in &self.states {
            columns.push(state.finish(range.clone())?);
        }
        make_batch(&shared.schema, columns, rows)
    }

    /// Lists the groups of each partition, chosen by hash.
    fn split(&self, partitions: usize) -> Vec<Vec<u32>> {
        let mut lists = vec![Vec::with_capacity(self.len() / partitions + 1); partitions];
        for (g, hash) in self.hashes.iter().enumerate() {
            // The index uses the low bits and the top seven, so take others.
            lists[(hash >> 40) as usize % partitions].push(g as u32);
        }
        lists
    }
}

/// `GROUP BY`. Each worker groups its own rows, then the workers merge the
/// results, one hash partition at a time.
pub(crate) struct HashAggregate {
    input: Box<dyn Operator>,
    shared: Arc<AggregateShared>,
    merged: Option<Merged>,
    /// The table being returned, and how much of it already was.
    current: Option<(GroupTable, usize)>,
}

#[derive(Clone)]
struct Merged {
    tables: Arc<Vec<GroupTable>>,
    /// For each table, its groups by partition.
    lists: Arc<Vec<Vec<Vec<u32>>>>,
    partitions: usize,
}

impl HashAggregate {
    pub fn new(input: Box<dyn Operator>, shared: Arc<AggregateShared>) -> Self {
        HashAggregate {
            input,
            shared,
            merged: None,
            current: None,
        }
    }

    fn collect(&mut self) -> Result<Merged> {
        let shared = Arc::clone(&self.shared);
        let mut table = GroupTable::new(&shared)?;
        while let Some(batch) = self.input.next()? {
            table.update(&shared, &batch)?;
        }
        if shared.groups.is_empty() {
            // Without GROUP BY there is one row, even for no input.
            table.find_or_add(0, &[]);
            table.grow_states()?;
        }
        let tables = shared.collected.meet(table, Ok)?;
        let most = tables.iter().map(GroupTable::len).max().unwrap_or(0);
        let partitions = if most < SMALL_MERGE { 1 } else { PARTITIONS };
        // Take one table each to split. The order of the lists must follow the
        // order of the tables, so each list carries its table's place.
        let mut mine = Vec::new();
        let place = shared.taken.fetch_add(1, Relaxed);
        if let Some(table) = tables.get(place) {
            mine.push(vec![place as u32]);
            mine.extend(table.split(partitions));
        }
        let lists = shared.split.meet(mine, |mut all| {
            shared.taken.store(0, Relaxed);
            all.sort_by_key(|lists| lists[0][0]);
            Ok(all.into_iter().map(|mut l| l.split_off(1)).collect())
        })?;
        Ok(Merged {
            tables,
            lists,
            partitions,
        })
    }

    fn next_partition(&self, merged: &Merged) -> Result<Option<GroupTable>> {
        let partition = self.shared.taken.fetch_add(1, Relaxed);
        if partition >= merged.partitions {
            return Ok(None);
        }
        let mut result = GroupTable::new(&self.shared)?;
        for (table, lists) in merged.tables.iter().zip(merged.lists.iter()) {
            result.merge(table, &lists[partition])?;
        }
        Ok(Some(result))
    }
}

impl Operator for HashAggregate {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.shared.schema)
    }

    fn next(&mut self) -> Result<Option<RecordBatch>> {
        let merged = match &self.merged {
            Some(m) => m.clone(),
            None => {
                let merged = self.collect()?;
                self.merged = Some(merged.clone());
                merged
            }
        };
        loop {
            if let Some((table, done)) = &mut self.current {
                if *done < table.len() {
                    let range = *done..(*done + self.shared.batch_size).min(table.len());
                    *done = range.end;
                    return table.emit(&self.shared, range).map(Some);
                }
            }
            match self.next_partition(&merged)? {
                Some(table) => self.current = Some((table, 0)),
                None => return Ok(None),
            }
        }
    }

    fn metrics(&self) -> OperatorMetrics {
        self.input.metrics()
    }
}
