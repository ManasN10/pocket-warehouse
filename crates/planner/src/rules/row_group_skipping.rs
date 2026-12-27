use std::cmp::Ordering;

use pw_catalog::{Catalog, RowGroupStats};
use pw_expr::{BinaryOp, Expr, Scalar};

use super::OptimizerRule;
use crate::{LogicalPlan, Result};

/// Drops a row group when its statistics prove that no row can pass the scan's
/// conditions. It needs those conditions in the scan, so it has little to do
/// when predicate pushdown is off.
pub struct RowGroupSkipping;

impl OptimizerRule for RowGroupSkipping {
    fn name(&self) -> &str {
        "row_group_skipping"
    }

    fn apply(&self, plan: LogicalPlan, catalog: &Catalog) -> Result<LogicalPlan> {
        match plan {
            LogicalPlan::Scan(mut scan) => {
                if !scan.filters.is_empty() {
                    let keep = scan
                        .table
                        .row_groups
                        .iter()
                        .enumerate()
                        .filter(|(_, g)| scan.filters.iter().all(|f| may_match(f, g)))
                        .map(|(i, _)| i)
                        .collect();
                    scan.row_groups = Some(keep);
                }
                Ok(LogicalPlan::Scan(scan))
            }
            other => other.map_children(&mut |c| self.apply(c, catalog)),
        }
    }
}

/// Whether any row of the group could make `filter` true. The answer is yes
/// unless the statistics rule it out, so a missing statistic keeps the group.
fn may_match(filter: &Expr, group: &RowGroupStats) -> bool {
    match filter {
        Expr::Literal { value, .. } => !matches!(value, Scalar::Boolean(false) | Scalar::Null),
        Expr::Binary {
            op, left, right, ..
        } => match op {
            BinaryOp::And => may_match(left, group) && may_match(right, group),
            BinaryOp::Or => may_match(left, group) || may_match(right, group),
            op if op.is_comparison() => match (left.as_ref(), right.as_ref()) {
                (Expr::Column { index, .. }, Expr::Literal { value, .. }) => {
                    may_compare(*op, *index, value, group)
                }
                (Expr::Literal { value, .. }, Expr::Column { index, .. }) => {
                    may_compare(op.flip(), *index, value, group)
                }
                _ => true,
            },
            _ => true,
        },
        Expr::InList {
            expr,
            list,
            negated: false,
        } => match expr.as_ref() {
            Expr::Column { index, .. } => list.iter().any(|item| match item {
                Expr::Literal { value, .. } => may_compare(BinaryOp::Eq, *index, value, group),
                _ => true,
            }),
            _ => true,
        },
        Expr::IsNull {
            expr,
            negated: false,
        } => match expr.as_ref() {
            Expr::Column { index, .. } => group.columns[*index].null_count != Some(0),
            _ => true,
        },
        _ => true,
    }
}

fn may_compare(op: BinaryOp, column: usize, value: &Scalar, group: &RowGroupStats) -> bool {
    if *value == Scalar::Null {
        return false;
    }
    let stats = &group.columns[column];
    if stats.null_count == Some(group.rows as u64) {
        return false;
    }
    let min = stats.min.compare(value);
    // Parquet leaves NaN out of its statistics, and NaN sorts above every other
    // value. So the maximum of a float column proves nothing.
    let max = match value {
        Scalar::Float64(_) => None,
        _ => stats.max.compare(value),
    };
    match op {
        BinaryOp::Eq => min != Some(Ordering::Greater) && max != Some(Ordering::Less),
        BinaryOp::Lt => !matches!(min, Some(Ordering::Greater | Ordering::Equal)),
        BinaryOp::LtEq => min != Some(Ordering::Greater),
        BinaryOp::Gt => !matches!(max, Some(Ordering::Less | Ordering::Equal)),
        BinaryOp::GtEq => max != Some(Ordering::Less),
        BinaryOp::NotEq => !(min == Some(Ordering::Equal) && max == Some(Ordering::Equal)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_catalog::ColumnStats;
    use pw_expr::DataType;

    fn group(min: Scalar, max: Scalar, null_count: Option<u64>) -> RowGroupStats {
        RowGroupStats {
            rows: 100,
            bytes: vec![0],
            columns: vec![ColumnStats {
                min,
                max,
                null_count,
            }],
        }
    }

    fn check(op: BinaryOp, value: i32, g: &RowGroupStats) -> bool {
        let column = Expr::column(0, "x", DataType::Int32);
        let e = Expr::binary(op, column, Expr::literal(Scalar::Int32(value))).unwrap();
        may_match(&e, g)
    }

    #[test]
    fn keeps_a_group_only_when_a_row_could_match() {
        use BinaryOp::*;
        let g = group(Scalar::Int32(10), Scalar::Int32(20), Some(0));
        for (op, value, expected) in [
            (Eq, 9, false),
            (Eq, 10, true),
            (Eq, 21, false),
            (Lt, 10, false),
            (Lt, 11, true),
            (LtEq, 10, true),
            (LtEq, 9, false),
            (Gt, 20, false),
            (Gt, 19, true),
            (GtEq, 20, true),
            (GtEq, 21, false),
            (NotEq, 10, true),
        ] {
            assert_eq!(check(op, value, &g), expected, "{op:?} {value}");
        }
        let constant = group(Scalar::Int32(5), Scalar::Int32(5), Some(0));
        assert!(!check(NotEq, 5, &constant));
    }

    #[test]
    fn missing_statistics_keep_the_group() {
        let g = group(Scalar::Null, Scalar::Null, None);
        assert!(check(BinaryOp::Eq, 1, &g));
        assert!(check(BinaryOp::Gt, 1, &g));
        let all_null = group(Scalar::Null, Scalar::Null, Some(100));
        assert!(!check(BinaryOp::Eq, 1, &all_null));
    }

    #[test]
    fn float_maximum_is_not_trusted() {
        let g = group(Scalar::Float64(1.0), Scalar::Float64(2.0), Some(0));
        let column = || Expr::column(0, "x", DataType::Float64);
        let five = || Expr::literal(Scalar::Float64(5.0));
        let gt = Expr::binary(BinaryOp::Gt, column(), five()).unwrap();
        assert!(may_match(&gt, &g), "a NaN row would match");
        let zero = Expr::literal(Scalar::Float64(0.0));
        let lt = Expr::binary(BinaryOp::Lt, column(), zero).unwrap();
        assert!(!may_match(&lt, &g));
    }
}
