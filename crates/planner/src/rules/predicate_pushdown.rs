use pw_catalog::Catalog;
use pw_expr::Expr;

use super::OptimizerRule;
use crate::plan::Join;
use crate::{LogicalPlan, Result};

/// Moves each condition as close to the data as it can go: through projections,
/// into the side of a join that it reads, and into the scan.
pub struct PredicatePushdown;

impl OptimizerRule for PredicatePushdown {
    fn name(&self) -> &str {
        "predicate_pushdown"
    }

    fn apply(&self, plan: LogicalPlan, _: &Catalog) -> Result<LogicalPlan> {
        push(plan, vec![])
    }
}

/// Rewrites `plan` so that its output also satisfies `filters`.
fn push(plan: LogicalPlan, mut filters: Vec<Expr>) -> Result<LogicalPlan> {
    match plan {
        LogicalPlan::Filter { input, predicate } => {
            filters.extend(predicate.split_conjunction());
            push(*input, filters)
        }
        LogicalPlan::Project { input, exprs } => {
            let sources: Vec<Expr> = exprs.iter().map(|(e, _)| e.clone()).collect();
            let filters = filters
                .into_iter()
                .map(|f| f.substitute(&sources))
                .collect();
            Ok(LogicalPlan::Project {
                input: Box::new(push(*input, filters)?),
                exprs,
            })
        }
        LogicalPlan::Join(join) => {
            let split = join.left.width();
            let (mut left, mut right, mut above) = (vec![], vec![], vec![]);
            for filter in filters {
                let columns = filter.columns();
                if columns.iter().all(|&c| c < split) {
                    left.push(filter);
                } else if columns.iter().all(|&c| c >= split) {
                    right.push(filter.remap(&|c| c - split));
                } else {
                    above.push(filter);
                }
            }
            let join = LogicalPlan::Join(Join {
                left: Box::new(push(*join.left, left)?),
                right: Box::new(push(*join.right, right)?),
                ..join
            });
            Ok(filtered(join, above))
        }
        LogicalPlan::Aggregate {
            input,
            groups,
            aggregates,
        } => {
            // A condition on group keys alone can run before grouping. With no
            // keys there is always one output row, so nothing may move.
            let (below, above): (Vec<Expr>, Vec<Expr>) = filters.into_iter().partition(|f| {
                let columns = f.columns();
                !columns.is_empty() && columns.iter().all(|&c| c < groups.len())
            });
            let below = below.into_iter().map(|f| f.substitute(&groups)).collect();
            let plan = LogicalPlan::Aggregate {
                input: Box::new(push(*input, below)?),
                groups,
                aggregates,
            };
            Ok(filtered(plan, above))
        }
        LogicalPlan::Scan(mut scan) => {
            let columns: Vec<usize> = scan.columns.clone();
            scan.filters
                .extend(filters.into_iter().map(|f| f.remap(&|c| columns[c])));
            Ok(LogicalPlan::Scan(scan))
        }
        // A condition cannot cross a limit without changing which rows it keeps.
        other @ (LogicalPlan::Sort { .. } | LogicalPlan::Limit { .. }) => Ok(filtered(
            other.map_children(&mut |c| push(c, vec![]))?,
            filters,
        )),
    }
}

fn filtered(input: LogicalPlan, filters: Vec<Expr>) -> LogicalPlan {
    match Expr::conjunction(filters) {
        Some(predicate) => LogicalPlan::Filter {
            input: Box::new(input),
            predicate,
        },
        None => input,
    }
}
