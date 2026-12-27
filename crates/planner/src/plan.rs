use std::fmt;
use std::sync::Arc;

use pw_catalog::Table;
use pw_expr::{DataType, Error, Expr, MAX_PRECISION, Result, is_numeric};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateFunction {
    /// Counts rows, nulls included.
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

impl AggregateFunction {
    fn name(self) -> &'static str {
        match self {
            AggregateFunction::CountStar | AggregateFunction::Count => "count",
            AggregateFunction::Sum => "sum",
            AggregateFunction::Avg => "avg",
            AggregateFunction::Min => "min",
            AggregateFunction::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub function: AggregateFunction,
    /// `None` only for `COUNT(*)`.
    pub input: Option<Expr>,
    pub ty: DataType,
}

impl Aggregate {
    pub fn new(function: AggregateFunction, input: Option<Expr>) -> Result<Self> {
        let ty = aggregate_type(function, input.as_ref().map(Expr::data_type).as_ref())?;
        Ok(Aggregate {
            function,
            input,
            ty,
        })
    }
}

impl fmt::Display for Aggregate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.input {
            Some(e) => write!(f, "{}({e})", self.function.name()),
            None => write!(f, "count(*)"),
        }
    }
}

/// Result type of an aggregate. Integer sums use a 38-digit decimal, which plays
/// the part of DuckDB's HUGEINT.
pub fn aggregate_type(function: AggregateFunction, input: Option<&DataType>) -> Result<DataType> {
    use AggregateFunction::*;
    let input = input.unwrap_or(&DataType::Null);
    match function {
        CountStar | Count => Ok(DataType::Int64),
        Min | Max => Ok(input.clone()),
        Sum | Avg if !is_numeric(input) => Err(Error::Type(format!(
            "{} needs a number, not {input}",
            function.name()
        ))),
        Avg => Ok(DataType::Float64),
        Sum => Ok(match input {
            DataType::Float64 => DataType::Float64,
            DataType::Decimal128(_, s) => DataType::Decimal128(MAX_PRECISION, *s),
            _ => DataType::Decimal128(MAX_PRECISION, 0),
        }),
    }
}

/// Which input of a join is loaded into the hash table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildSide {
    Left,
    Right,
}

#[derive(Debug, Clone)]
pub struct Scan {
    pub table: Arc<Table>,
    /// The name the query uses for the table.
    pub alias: String,
    /// Table columns the scan returns, in order.
    pub columns: Vec<usize>,
    /// Conditions checked inside the scan. Positions are table columns.
    pub filters: Vec<Expr>,
    /// Row groups to read. `None` means all of them.
    pub row_groups: Option<Vec<usize>>,
}

/// An inner join on equal keys. With no keys it returns every pair of rows.
#[derive(Debug, Clone)]
pub struct Join {
    pub left: Box<LogicalPlan>,
    pub right: Box<LogicalPlan>,
    /// Pairs of keys, each over its own side.
    pub on: Vec<(Expr, Expr)>,
    pub build: BuildSide,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    pub expr: Expr,
    pub descending: bool,
    pub nulls_first: bool,
}

/// A relational plan. Expressions refer to the columns of the node's input by position.
#[derive(Debug, Clone)]
pub enum LogicalPlan {
    Scan(Scan),
    Filter {
        input: Box<LogicalPlan>,
        predicate: Expr,
    },
    Project {
        input: Box<LogicalPlan>,
        exprs: Vec<(Expr, String)>,
    },
    /// Returns the group keys, then the aggregates.
    Aggregate {
        input: Box<LogicalPlan>,
        groups: Vec<Expr>,
        aggregates: Vec<Aggregate>,
    },
    Join(Join),
    Sort {
        input: Box<LogicalPlan>,
        keys: Vec<SortKey>,
        /// Rows that will be used, when a limit follows.
        fetch: Option<usize>,
    },
    Limit {
        input: Box<LogicalPlan>,
        offset: usize,
        fetch: Option<usize>,
    },
}

impl LogicalPlan {
    /// Name and type of each output column.
    pub fn columns(&self) -> Vec<(String, DataType)> {
        match self {
            LogicalPlan::Scan(s) => s
                .columns
                .iter()
                .map(|&i| {
                    let field = s.table.schema.field(i);
                    (field.name().clone(), field.data_type().clone())
                })
                .collect(),
            LogicalPlan::Filter { input, .. }
            | LogicalPlan::Sort { input, .. }
            | LogicalPlan::Limit { input, .. } => input.columns(),
            LogicalPlan::Project { exprs, .. } => exprs
                .iter()
                .map(|(e, name)| (name.clone(), e.data_type()))
                .collect(),
            LogicalPlan::Aggregate {
                groups, aggregates, ..
            } => groups
                .iter()
                .map(|e| (e.to_string(), e.data_type()))
                .chain(aggregates.iter().map(|a| (a.to_string(), a.ty.clone())))
                .collect(),
            LogicalPlan::Join(j) => {
                let mut columns = j.left.columns();
                columns.extend(j.right.columns());
                columns
            }
        }
    }

    pub fn width(&self) -> usize {
        match self {
            LogicalPlan::Scan(s) => s.columns.len(),
            LogicalPlan::Filter { input, .. }
            | LogicalPlan::Sort { input, .. }
            | LogicalPlan::Limit { input, .. } => input.width(),
            LogicalPlan::Project { exprs, .. } => exprs.len(),
            LogicalPlan::Aggregate {
                groups, aggregates, ..
            } => groups.len() + aggregates.len(),
            LogicalPlan::Join(j) => j.left.width() + j.right.width(),
        }
    }

    pub fn children(&self) -> Vec<&LogicalPlan> {
        match self {
            LogicalPlan::Scan(_) => vec![],
            LogicalPlan::Filter { input, .. }
            | LogicalPlan::Project { input, .. }
            | LogicalPlan::Aggregate { input, .. }
            | LogicalPlan::Sort { input, .. }
            | LogicalPlan::Limit { input, .. } => vec![input],
            LogicalPlan::Join(j) => vec![&j.left, &j.right],
        }
    }

    /// Rebuilds the node with each child passed through `f`.
    pub fn map_children<E>(
        self,
        f: &mut impl FnMut(LogicalPlan) -> std::result::Result<LogicalPlan, E>,
    ) -> std::result::Result<LogicalPlan, E> {
        let mut bx = |p: Box<LogicalPlan>| f(*p).map(Box::new);
        Ok(match self {
            LogicalPlan::Scan(s) => LogicalPlan::Scan(s),
            LogicalPlan::Filter { input, predicate } => LogicalPlan::Filter {
                input: bx(input)?,
                predicate,
            },
            LogicalPlan::Project { input, exprs } => LogicalPlan::Project {
                input: bx(input)?,
                exprs,
            },
            LogicalPlan::Aggregate {
                input,
                groups,
                aggregates,
            } => LogicalPlan::Aggregate {
                input: bx(input)?,
                groups,
                aggregates,
            },
            LogicalPlan::Join(j) => LogicalPlan::Join(Join {
                left: bx(j.left)?,
                right: bx(j.right)?,
                on: j.on,
                build: j.build,
            }),
            LogicalPlan::Sort { input, keys, fetch } => LogicalPlan::Sort {
                input: bx(input)?,
                keys,
                fetch,
            },
            LogicalPlan::Limit {
                input,
                offset,
                fetch,
            } => LogicalPlan::Limit {
                input: bx(input)?,
                offset,
                fetch,
            },
        })
    }

    /// One line that describes this node, without its inputs.
    pub fn describe(&self) -> String {
        let join = |parts: Vec<String>| parts.join(", ");
        match self {
            LogicalPlan::Scan(s) => {
                let mut line = format!("Scan {}", s.table.name);
                if !s.alias.eq_ignore_ascii_case(&s.table.name) {
                    line += &format!(" AS {}", s.alias);
                }
                line += &format!(
                    " columns={}/{}",
                    s.columns.len(),
                    s.table.schema.fields().len()
                );
                if !s.filters.is_empty() {
                    let filters = s
                        .filters
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>();
                    line += &format!(" filter=[{}]", filters.join(" AND "));
                }
                let total = s.table.row_groups.len();
                let read = s.row_groups.as_ref().map_or(total, Vec::len);
                line + &format!(" row_groups={read}/{total}")
            }
            LogicalPlan::Filter { predicate, .. } => format!("Filter [{predicate}]"),
            LogicalPlan::Project { exprs, .. } => format!(
                "Project [{}]",
                join(
                    exprs
                        .iter()
                        .map(|(e, name)| {
                            let text = e.to_string();
                            if &text == name {
                                text
                            } else {
                                format!("{text} AS {name}")
                            }
                        })
                        .collect()
                )
            ),
            LogicalPlan::Aggregate {
                groups, aggregates, ..
            } => format!(
                "HashAggregate groups=[{}] aggregates=[{}]",
                join(groups.iter().map(ToString::to_string).collect()),
                join(aggregates.iter().map(ToString::to_string).collect())
            ),
            LogicalPlan::Join(j) => format!(
                "HashJoin on=[{}] build={}",
                join(j.on.iter().map(|(l, r)| format!("{l} = {r}")).collect()),
                match j.build {
                    BuildSide::Left => "left",
                    BuildSide::Right => "right",
                }
            ),
            LogicalPlan::Sort { keys, fetch, .. } => {
                let keys = keys
                    .iter()
                    .map(|k| format!("{}{}", k.expr, if k.descending { " DESC" } else { "" }))
                    .collect();
                let fetch = fetch.map_or(String::new(), |n| format!(" top={n}"));
                format!("Sort [{}]{fetch}", join(keys))
            }
            LogicalPlan::Limit { offset, fetch, .. } => {
                let fetch = fetch.map_or("all".to_string(), |n| n.to_string());
                format!("Limit {fetch} offset={offset}")
            }
        }
    }
}

impl fmt::Display for LogicalPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn walk(p: &LogicalPlan, depth: usize, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            writeln!(f, "{}{}", "  ".repeat(depth), p.describe())?;
            p.children()
                .into_iter()
                .try_for_each(|c| walk(c, depth + 1, f))
        }
        walk(self, 0, f)
    }
}
