use std::collections::BTreeSet;

use pw_catalog::Catalog;
use pw_expr::Expr;

use super::OptimizerRule;
use crate::plan::{Aggregate, Join, SortKey};
use crate::{LogicalPlan, Result};

/// Removes columns that nothing above needs, down to the Parquet reader.
pub struct ColumnPruning;

impl OptimizerRule for ColumnPruning {
    fn name(&self) -> &str {
        "column_pruning"
    }

    fn apply(&self, plan: LogicalPlan, _: &Catalog) -> Result<LogicalPlan> {
        let all: BTreeSet<usize> = (0..plan.width()).collect();
        Ok(restore(prune(plan, &all), &all))
    }
}

/// A pruned plan and, for each of its columns, the position it had before.
type Pruned = (LogicalPlan, Vec<usize>);

/// Position of old column `c` in the pruned output.
fn find(kept: &[usize], c: usize) -> usize {
    kept.iter()
        .position(|&k| k == c)
        .expect("a pruned plan keeps every column that was asked for")
}

fn remap(expr: Expr, kept: &[usize]) -> Expr {
    expr.remap(&|c| find(kept, c))
}

fn with_columns<'a>(
    needed: &BTreeSet<usize>,
    exprs: impl IntoIterator<Item = &'a Expr>,
) -> BTreeSet<usize> {
    let mut all = needed.clone();
    exprs.into_iter().for_each(|e| all.extend(e.columns()));
    all
}

/// Adds a projection when `plan` returns more than `wanted`, or in another order.
fn restore((plan, kept): Pruned, wanted: &BTreeSet<usize>) -> LogicalPlan {
    if kept.iter().eq(wanted.iter()) {
        return plan;
    }
    let columns = plan.columns();
    let exprs = wanted
        .iter()
        .map(|&c| {
            let i = find(&kept, c);
            let (name, ty) = columns[i].clone();
            (Expr::column(i, name.clone(), ty), name)
        })
        .collect();
    LogicalPlan::Project {
        input: Box::new(plan),
        exprs,
    }
}

/// Returns a plan with at least the `needed` columns, and perhaps a few more.
fn prune(plan: LogicalPlan, needed: &BTreeSet<usize>) -> Pruned {
    match plan {
        LogicalPlan::Scan(mut scan) => {
            let kept: Vec<usize> = needed.iter().copied().collect();
            scan.columns = kept.iter().map(|&c| scan.columns[c]).collect();
            (LogicalPlan::Scan(scan), kept)
        }
        LogicalPlan::Filter { input, predicate } => {
            let (input, kept) = prune(*input, &with_columns(needed, [&predicate]));
            let plan = LogicalPlan::Filter {
                input: Box::new(input),
                predicate: remap(predicate, &kept),
            };
            (plan, kept)
        }
        LogicalPlan::Project { input, exprs } => {
            let kept: Vec<usize> = needed.iter().copied().collect();
            let exprs: Vec<_> = kept.iter().map(|&c| exprs[c].clone()).collect();
            let below = with_columns(&BTreeSet::new(), exprs.iter().map(|(e, _)| e));
            let (input, below) = prune(*input, &below);
            let exprs = exprs
                .into_iter()
                .map(|(e, n)| (remap(e, &below), n))
                .collect();
            let plan = LogicalPlan::Project {
                input: Box::new(input),
                exprs,
            };
            (plan, kept)
        }
        LogicalPlan::Aggregate {
            input,
            groups,
            aggregates,
        } => {
            // Group keys decide the number of rows, so they always stay.
            let kept: Vec<usize> = (0..groups.len())
                .chain(needed.iter().copied().filter(|&c| c >= groups.len()))
                .collect();
            let aggregates: Vec<Aggregate> = kept[groups.len()..]
                .iter()
                .map(|&c| aggregates[c - groups.len()].clone())
                .collect();
            let used = groups
                .iter()
                .chain(aggregates.iter().filter_map(|a| a.input.as_ref()));
            let (input, below) = prune(*input, &with_columns(&BTreeSet::new(), used));
            let plan = LogicalPlan::Aggregate {
                input: Box::new(input),
                groups: groups.into_iter().map(|g| remap(g, &below)).collect(),
                aggregates: aggregates
                    .into_iter()
                    .map(|a| Aggregate {
                        input: a.input.map(|e| remap(e, &below)),
                        ..a
                    })
                    .collect(),
            };
            (plan, kept)
        }
        LogicalPlan::Join(join) => {
            let split = join.left.width();
            let left_needed: BTreeSet<usize> =
                needed.iter().copied().filter(|&c| c < split).collect();
            let right_needed: BTreeSet<usize> = needed
                .iter()
                .filter(|&&c| c >= split)
                .map(|c| c - split)
                .collect();
            let left_needed = with_columns(&left_needed, join.on.iter().map(|(l, _)| l));
            let right_needed = with_columns(&right_needed, join.on.iter().map(|(_, r)| r));
            let (left, left_kept) = prune(*join.left, &left_needed);
            let (right, right_kept) = prune(*join.right, &right_needed);
            let on = join
                .on
                .into_iter()
                .map(|(l, r)| (remap(l, &left_kept), remap(r, &right_kept)))
                .collect();
            let kept: Vec<usize> = left_kept
                .iter()
                .copied()
                .chain(right_kept.iter().map(|c| c + split))
                .collect();
            let plan = LogicalPlan::Join(Join {
                left: Box::new(left),
                right: Box::new(right),
                on,
                build: join.build,
            });
            // Join keys are often not needed again. Dropping them here keeps
            // them out of every row that later joins copy.
            let result = restore((plan, kept), needed);
            (result, needed.iter().copied().collect())
        }
        LogicalPlan::Sort { input, keys, fetch } => {
            let (input, kept) = prune(*input, &with_columns(needed, keys.iter().map(|k| &k.expr)));
            let keys = keys
                .into_iter()
                .map(|k| SortKey {
                    expr: remap(k.expr, &kept),
                    ..k
                })
                .collect();
            let plan = LogicalPlan::Sort {
                input: Box::new(input),
                keys,
                fetch,
            };
            (plan, kept)
        }
        LogicalPlan::Limit {
            input,
            offset,
            fetch,
        } => {
            let (input, kept) = prune(*input, needed);
            let plan = LogicalPlan::Limit {
                input: Box::new(input),
                offset,
                fetch,
            };
            (plan, kept)
        }
    }
}
