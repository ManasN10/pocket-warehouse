use pw_expr::{BinaryOp, Expr, Scalar};

use crate::LogicalPlan;

/// A rough row count, used only to choose which side of a join to load into memory.
pub fn estimated_rows(plan: &LogicalPlan) -> f64 {
    match plan {
        LogicalPlan::Scan(s) => {
            let groups = &s.table.row_groups;
            let rows: usize = match &s.row_groups {
                Some(keep) => keep.iter().map(|&g| groups[g].rows).sum(),
                None => s.table.rows(),
            };
            let share: f64 = s.filters.iter().map(selectivity).product();
            rows as f64 * share
        }
        LogicalPlan::Filter { input, predicate } => {
            let share: f64 = predicate
                .clone()
                .split_conjunction()
                .iter()
                .map(selectivity)
                .product();
            estimated_rows(input) * share
        }
        LogicalPlan::Project { input, .. } => estimated_rows(input),
        LogicalPlan::Aggregate { input, groups, .. } => {
            if groups.is_empty() {
                1.0
            } else {
                estimated_rows(input) * 0.1
            }
        }
        // Most joins here follow a foreign key, so each row on the larger side
        // finds about one match, less whatever the smaller side filtered out.
        LogicalPlan::Join(j) => {
            let (l, r) = (estimated_rows(&j.left), estimated_rows(&j.right));
            if j.on.is_empty() {
                return l * r;
            }
            let (small, small_plan, large) = if l < r {
                (l, &j.left, r)
            } else {
                (r, &j.right, l)
            };
            let share = small / unfiltered_rows(small_plan).max(1.0);
            large * share.min(1.0)
        }
        LogicalPlan::Sort { input, fetch, .. } | LogicalPlan::Limit { input, fetch, .. } => {
            let rows = estimated_rows(input);
            fetch.map_or(rows, |n| rows.min(n as f64))
        }
    }
}

/// Rows in the largest table below `plan`, before any filter.
fn unfiltered_rows(plan: &LogicalPlan) -> f64 {
    match plan {
        LogicalPlan::Scan(s) => s.table.rows() as f64,
        other => other
            .children()
            .into_iter()
            .map(unfiltered_rows)
            .fold(0.0, f64::max),
    }
}

/// Guesses the share of rows that pass a condition.
fn selectivity(predicate: &Expr) -> f64 {
    match predicate {
        Expr::Literal { value, .. } => f64::from(u8::from(*value == Scalar::Boolean(true))),
        Expr::Binary {
            op, left, right, ..
        } => match op {
            BinaryOp::And => selectivity(left) * selectivity(right),
            BinaryOp::Or => (selectivity(left) + selectivity(right)).min(1.0),
            BinaryOp::Eq => 0.1,
            BinaryOp::NotEq => 0.9,
            _ => 0.5,
        },
        Expr::InList { list, negated, .. } => {
            let share = (0.1 * list.len() as f64).min(0.9);
            if *negated { 1.0 - share } else { share }
        }
        Expr::Like { negated, .. } | Expr::IsNull { negated, .. } => {
            if *negated {
                0.9
            } else {
                0.1
            }
        }
        Expr::Not(e) => 1.0 - selectivity(e),
        _ => 0.5,
    }
}
