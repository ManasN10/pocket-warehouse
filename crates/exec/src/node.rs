use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use arrow::array::RecordBatch;
use arrow::datatypes::{Field, Schema, SchemaRef};
use pw_planner::LogicalPlan;

use crate::aggregate::{AggregateShared, HashAggregate};
use crate::filter::Filter;
use crate::join::{HashJoin, JoinShared};
use crate::limit::{Limit, LimitShared};
use crate::memory::MemoryTracker;
use crate::metrics::{Counters, Metered, NodeProfile, Profile};
use crate::project::Project;
use crate::scan::{Scan, ScanShared};
use crate::sort::{Sort, SortShared};
use crate::sync::Cancel;
use crate::{Error, Operator, Options, Result};

/// The rows a plan produced, and where the time went.
#[derive(Debug)]
pub struct Output {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    pub profile: Profile,
}

/// What every operator of a query can reach.
#[derive(Clone)]
pub(crate) struct Context {
    pub threads: usize,
    pub batch_size: usize,
    pub memory: Arc<MemoryTracker>,
    pub cancel: Arc<Cancel>,
}

/// The state that workers share for one node of the plan.
enum Shared {
    Scan(Arc<ScanShared>),
    Filter(Arc<pw_expr::Expr>),
    Project(Arc<[pw_expr::Expr]>),
    Aggregate(Arc<AggregateShared>),
    Join(Arc<JoinShared>),
    Sort(Arc<SortShared>),
    Limit(Arc<LimitShared>),
}

struct Node {
    description: String,
    schema: SchemaRef,
    shared: Shared,
    children: Vec<Node>,
    counters: Arc<Counters>,
}

impl Node {
    fn new(plan: &LogicalPlan, ctx: &Context) -> Result<Node> {
        let fields: Vec<Field> = plan
            .columns()
            .into_iter()
            .map(|(name, ty)| Field::new(name, ty, true))
            .collect();
        let schema: SchemaRef = Arc::new(Schema::new(fields));
        let children = plan
            .children()
            .into_iter()
            .map(|c| Node::new(c, ctx))
            .collect::<Result<Vec<_>>>()?;
        let counters = Arc::new(Counters::default());
        let shared = match plan {
            LogicalPlan::Scan(s) => {
                Shared::Scan(Arc::new(ScanShared::new(s, &schema, ctx, &counters)))
            }
            LogicalPlan::Filter { predicate, .. } => Shared::Filter(Arc::new(predicate.clone())),
            LogicalPlan::Project { exprs, .. } => {
                Shared::Project(exprs.iter().map(|(e, _)| e.clone()).collect())
            }
            LogicalPlan::Aggregate {
                groups, aggregates, ..
            } => Shared::Aggregate(Arc::new(AggregateShared::new(
                groups, aggregates, &schema, ctx,
            )?)),
            LogicalPlan::Join(j) => Shared::Join(Arc::new(JoinShared::new(j, &schema, ctx))),
            LogicalPlan::Sort { keys, fetch, .. } => {
                Shared::Sort(Arc::new(SortShared::new(keys, *fetch, &schema, ctx)?))
            }
            LogicalPlan::Limit { offset, fetch, .. } => {
                Shared::Limit(Arc::new(LimitShared::new(*offset, *fetch)))
            }
        };
        Ok(Node {
            description: plan.describe(),
            schema,
            shared,
            children,
            counters,
        })
    }

    /// Builds one worker's copy of the operator tree.
    fn instance(&self) -> Box<dyn Operator> {
        let mut inputs = self.children.iter().map(Node::instance);
        let mut input = || inputs.next().expect("the plan has this input");
        let schema = Arc::clone(&self.schema);
        let inner: Box<dyn Operator> = match &self.shared {
            Shared::Scan(s) => Box::new(Scan::new(Arc::clone(s))),
            Shared::Filter(p) => Box::new(Filter::new(input(), Arc::clone(p))),
            Shared::Project(e) => Box::new(Project::new(input(), Arc::clone(e), schema)),
            Shared::Aggregate(s) => Box::new(HashAggregate::new(input(), Arc::clone(s))),
            Shared::Join(s) => Box::new(HashJoin::new(input(), input(), Arc::clone(s))),
            Shared::Sort(s) => Box::new(Sort::new(input(), Arc::clone(s))),
            Shared::Limit(s) => Box::new(Limit::new(input(), Arc::clone(s))),
        };
        Box::new(Metered {
            inner,
            counters: Arc::clone(&self.counters),
        })
    }

    fn profile(&self, depth: usize, threads: u32, out: &mut Vec<NodeProfile>) {
        let total = self.counters.snapshot();
        let below: Duration = self
            .children
            .iter()
            .map(|c| c.counters.snapshot().time)
            .sum();
        out.push(NodeProfile {
            depth,
            description: self.description.clone(),
            rows: total.rows,
            batches: total.batches,
            time: total.time.saturating_sub(below) / threads,
            bytes_read: self.counters.bytes_read.load(Relaxed),
            row_groups_read: self.counters.row_groups_read.load(Relaxed),
        });
        for child in &self.children {
            child.profile(depth + 1, threads, out);
        }
    }
}

/// Whether the plan returns the first rows it finds. Those should be the first
/// rows of the file, so such a plan runs on one thread.
fn wants_file_order(plan: &LogicalPlan) -> bool {
    fn streams(plan: &LogicalPlan) -> bool {
        match plan {
            LogicalPlan::Aggregate { .. } | LogicalPlan::Sort { .. } => false,
            other => other.children().into_iter().all(streams),
        }
    }
    match plan {
        LogicalPlan::Limit { input, .. } => streams(input),
        other => other.children().into_iter().any(wants_file_order),
    }
}

/// Runs `plan` and collects its rows.
pub fn execute(plan: &LogicalPlan, options: &Options) -> Result<Output> {
    let start = Instant::now();
    let threads = if wants_file_order(plan) {
        1
    } else {
        options.threads.max(1)
    };
    let ctx = Context {
        threads,
        batch_size: options.batch_size.max(1),
        memory: Arc::new(MemoryTracker::new(options.memory_limit)),
        cancel: Arc::default(),
    };
    let root = Node::new(plan, &ctx)?;

    // Each worker reports its rows, when it started and when it finished.
    let run = || {
        let started = Instant::now();
        let _guard = CancelOnPanic(&ctx.cancel);
        let result = drain(root.instance().as_mut(), &ctx.cancel);
        if result.is_err() {
            ctx.cancel.set();
        }
        (result, started, Instant::now())
    };
    let results: Vec<_> = if threads == 1 {
        vec![Ok(run())]
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads).map(|_| s.spawn(run)).collect();
            handles.into_iter().map(|h| h.join()).collect()
        })
    };

    let mut batches = Vec::new();
    let mut failure: Option<Error> = None;
    let mut clocks = Vec::new();
    for result in results {
        let error = match result {
            Ok((Ok(rows), started, finished)) => {
                batches.extend(rows);
                clocks.push((started, finished));
                continue;
            }
            Ok((Err(e), ..)) => e,
            Err(_) => Error::Internal("a worker thread panicked".into()),
        };
        if matches!(failure, None | Some(Error::Cancelled)) {
            failure = Some(error);
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }

    let workers = threads as u32;
    let mut nodes = Vec::new();
    root.profile(0, workers, &mut nodes);
    let last = clocks.iter().map(|c| c.1).max().unwrap_or(start);
    let average = |times: &mut dyn Iterator<Item = Duration>| times.sum::<Duration>() / workers;
    Ok(Output {
        schema: Arc::clone(&root.schema),
        batches,
        profile: Profile {
            threads,
            nodes,
            setup: average(&mut clocks.iter().map(|c| c.0 - start)),
            idle: average(&mut clocks.iter().map(|c| last - c.1)),
            peak_memory: ctx.memory.peak(),
        },
    })
}

fn drain(root: &mut dyn Operator, cancel: &Cancel) -> Result<Vec<RecordBatch>> {
    let mut batches = Vec::new();
    while let Some(batch) = root.next()? {
        cancel.check()?;
        batches.push(batch);
    }
    Ok(batches)
}

struct CancelOnPanic<'a>(&'a Cancel);

impl Drop for CancelOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.set();
        }
    }
}
