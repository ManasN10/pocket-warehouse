//! Typed expressions and the null and decimal rules they follow.
//!
//! An [`Expr`] refers to its input by column position, so it can be evaluated
//! against any [`RecordBatch`](arrow::record_batch::RecordBatch) with a matching schema.

mod error;
mod eval;
mod like;
mod scalar;
mod types;

pub use error::{Error, Result};
pub use eval::{
    Columnar, evaluate, evaluate_predicate, normalize_float, normalize_floats, parse_date,
};
pub use like::LikePattern;
pub use scalar::Scalar;
pub use types::{DataType, MAX_PRECISION, arithmetic_type, common_type, is_numeric, is_supported};

use std::collections::BTreeSet;
use std::fmt;

/// Comparison, arithmetic and logical operators that take two inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
}

impl BinaryOp {
    pub fn is_comparison(self) -> bool {
        use BinaryOp::*;
        matches!(self, Eq | NotEq | Lt | LtEq | Gt | GtEq)
    }

    pub fn is_logical(self) -> bool {
        matches!(self, BinaryOp::And | BinaryOp::Or)
    }

    /// The operator that gives the same answer with its inputs swapped.
    pub fn flip(self) -> Self {
        use BinaryOp::*;
        match self {
            Lt => Gt,
            LtEq => GtEq,
            Gt => Lt,
            GtEq => LtEq,
            other => other,
        }
    }

    fn symbol(self) -> &'static str {
        use BinaryOp::*;
        match self {
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Eq => "=",
            NotEq => "<>",
            Lt => "<",
            LtEq => "<=",
            Gt => ">",
            GtEq => ">=",
            And => "AND",
            Or => "OR",
        }
    }
}

/// A typed expression. Build these with the constructors, which check types and
/// insert the casts that the evaluator relies on.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Column {
        index: usize,
        name: String,
        ty: DataType,
    },
    Literal {
        value: Scalar,
        ty: DataType,
    },
    Cast {
        expr: Box<Expr>,
        to: DataType,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
        ty: DataType,
    },
    Not(Box<Expr>),
    Negate(Box<Expr>),
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    Case {
        branches: Vec<(Expr, Expr)>,
        otherwise: Box<Expr>,
        ty: DataType,
    },
    InList {
        expr: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    Like {
        expr: Box<Expr>,
        pattern: LikePattern,
        negated: bool,
    },
    AddInterval {
        expr: Box<Expr>,
        months: i32,
        days: i32,
    },
}

impl Expr {
    pub fn column(index: usize, name: impl Into<String>, ty: DataType) -> Self {
        Expr::Column {
            index,
            name: name.into(),
            ty,
        }
    }

    pub fn literal(value: Scalar) -> Self {
        let ty = value.data_type();
        Expr::Literal { value, ty }
    }

    pub fn data_type(&self) -> DataType {
        match self {
            Expr::Column { ty, .. }
            | Expr::Literal { ty, .. }
            | Expr::Cast { to: ty, .. }
            | Expr::Binary { ty, .. }
            | Expr::Case { ty, .. } => ty.clone(),
            Expr::Not(_) | Expr::IsNull { .. } | Expr::InList { .. } | Expr::Like { .. } => {
                DataType::Boolean
            }
            Expr::Negate(e) => e.data_type(),
            Expr::AddInterval { .. } => DataType::Date32,
        }
    }

    /// Converts to `to`, folding literals now so that no cast runs per batch.
    pub fn cast(self, to: &DataType) -> Result<Self> {
        if &self.data_type() == to {
            return Ok(self);
        }
        if !types::can_cast(&self.data_type(), to) {
            return Err(Error::Type(format!(
                "cannot use {} where {} is needed",
                types::type_name(&self.data_type()),
                types::type_name(to)
            )));
        }
        Expr::Cast {
            expr: Box::new(self),
            to: to.clone(),
        }
        .fold()
    }

    /// Builds a binary expression, converting both sides to the types the operator needs.
    pub fn binary(op: BinaryOp, left: Expr, right: Expr) -> Result<Self> {
        let (lt, rt) = (left.data_type(), right.data_type());
        let (left, right, ty) = if op.is_logical() {
            (
                left.cast(&DataType::Boolean)?,
                right.cast(&DataType::Boolean)?,
                DataType::Boolean,
            )
        } else if op.is_comparison() {
            let common = common_type(&lt, &rt).ok_or_else(|| {
                Error::Type(format!(
                    "cannot compare {} with {}",
                    types::type_name(&lt),
                    types::type_name(&rt)
                ))
            })?;
            (left.cast(&common)?, right.cast(&common)?, DataType::Boolean)
        } else {
            let (l, r, ty) = arithmetic_type(op, &lt, &rt)?;
            // An integer literal needs only as many digits as it has, which keeps
            // the result type of expressions such as `1 - discount` narrow.
            let (left, l) = left.cast_operand(l)?;
            let (right, r) = right.cast_operand(r)?;
            let ty = match (&l, &r) {
                (DataType::Decimal128(..), DataType::Decimal128(..)) => {
                    arithmetic_type(op, &l, &r)?.2
                }
                _ => ty,
            };
            (left, right, ty)
        };
        Expr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
            ty,
        }
        .fold()
    }

    fn cast_operand(self, to: DataType) -> Result<(Self, DataType)> {
        if let (DataType::Decimal128(_, 0), Expr::Literal { value, .. }) = (&to, &self) {
            let digits = match value {
                Scalar::Int32(v) => Some(types::digits(i128::from(*v))),
                Scalar::Int64(v) => Some(types::digits(i128::from(*v))),
                _ => None,
            };
            if let Some(d) = digits {
                let narrow = DataType::Decimal128(d, 0);
                return Ok((self.cast(&narrow)?, narrow));
            }
        }
        Ok((self.cast(&to)?, to))
    }

    pub fn and(left: Expr, right: Expr) -> Result<Self> {
        Self::binary(BinaryOp::And, left, right)
    }

    /// Joins conditions with `AND`. Returns `None` for an empty list.
    pub fn conjunction(parts: impl IntoIterator<Item = Expr>) -> Option<Expr> {
        parts.into_iter().reduce(|l, r| Expr::Binary {
            op: BinaryOp::And,
            left: Box::new(l),
            right: Box::new(r),
            ty: DataType::Boolean,
        })
    }

    /// Splits `a AND b AND c` into its parts.
    pub fn split_conjunction(self) -> Vec<Expr> {
        match self {
            Expr::Binary {
                op: BinaryOp::And,
                left,
                right,
                ..
            } => {
                let mut parts = left.split_conjunction();
                parts.extend(right.split_conjunction());
                parts
            }
            other => vec![other],
        }
    }

    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Column { .. } | Expr::Literal { .. } => vec![],
            Expr::Cast { expr, .. }
            | Expr::Not(expr)
            | Expr::Negate(expr)
            | Expr::IsNull { expr, .. }
            | Expr::Like { expr, .. }
            | Expr::AddInterval { expr, .. } => vec![expr],
            Expr::Binary { left, right, .. } => vec![left, right],
            Expr::Case {
                branches,
                otherwise,
                ..
            } => branches
                .iter()
                .flat_map(|(w, t)| [w, t])
                .chain([otherwise.as_ref()])
                .collect(),
            Expr::InList { expr, list, .. } => {
                std::iter::once(expr.as_ref()).chain(list.iter()).collect()
            }
        }
    }

    /// Rebuilds the node with each input passed through `f`.
    pub fn map_children<E>(
        self,
        f: &mut impl FnMut(Expr) -> std::result::Result<Expr, E>,
    ) -> std::result::Result<Expr, E> {
        let mut bx = |e: Box<Expr>| f(*e).map(Box::new);
        Ok(match self {
            leaf @ (Expr::Column { .. } | Expr::Literal { .. }) => leaf,
            Expr::Cast { expr, to } => Expr::Cast {
                expr: bx(expr)?,
                to,
            },
            Expr::Not(expr) => Expr::Not(bx(expr)?),
            Expr::Negate(expr) => Expr::Negate(bx(expr)?),
            Expr::IsNull { expr, negated } => Expr::IsNull {
                expr: bx(expr)?,
                negated,
            },
            Expr::Like {
                expr,
                pattern,
                negated,
            } => Expr::Like {
                expr: bx(expr)?,
                pattern,
                negated,
            },
            Expr::AddInterval { expr, months, days } => Expr::AddInterval {
                expr: bx(expr)?,
                months,
                days,
            },
            Expr::Binary {
                op,
                left,
                right,
                ty,
            } => Expr::Binary {
                op,
                left: bx(left)?,
                right: bx(right)?,
                ty,
            },
            Expr::Case {
                branches,
                otherwise,
                ty,
            } => Expr::Case {
                branches: branches
                    .into_iter()
                    .map(|(w, t)| Ok((f(w)?, f(t)?)))
                    .collect::<std::result::Result<_, E>>()?,
                otherwise: Box::new(f(*otherwise)?),
                ty,
            },
            Expr::InList {
                expr,
                list,
                negated,
            } => Expr::InList {
                expr: bx(expr)?,
                list: list
                    .into_iter()
                    .map(f)
                    .collect::<std::result::Result<_, E>>()?,
                negated,
            },
        })
    }

    /// Replaces nodes from the top down. Where `f` returns an expression, that
    /// expression is used and the search does not go below it.
    pub fn replace<E>(
        self,
        f: &mut impl FnMut(&Expr) -> std::result::Result<Option<Expr>, E>,
    ) -> std::result::Result<Expr, E> {
        match f(&self)? {
            Some(new) => Ok(new),
            None => self.map_children(&mut |c| c.replace(f)),
        }
    }

    fn replace_columns(self, f: &impl Fn(usize, String, DataType) -> Expr) -> Expr {
        let result: std::result::Result<Expr, std::convert::Infallible> = self.replace(&mut |e| {
            Ok(match e {
                Expr::Column { index, name, ty } => Some(f(*index, name.clone(), ty.clone())),
                _ => None,
            })
        });
        match result {
            Ok(e) => e,
        }
    }

    /// Positions of every input column the expression reads.
    pub fn columns(&self) -> BTreeSet<usize> {
        fn walk(e: &Expr, out: &mut BTreeSet<usize>) {
            if let Expr::Column { index, .. } = e {
                out.insert(*index);
            }
            e.children().into_iter().for_each(|c| walk(c, out));
        }
        let mut out = BTreeSet::new();
        walk(self, &mut out);
        out
    }

    /// Points each column at a new position.
    pub fn remap(self, map: &impl Fn(usize) -> usize) -> Expr {
        self.replace_columns(&|index, name, ty| Expr::column(map(index), name, ty))
    }

    /// Replaces each column with the expression at its position.
    pub fn substitute(self, exprs: &[Expr]) -> Expr {
        self.replace_columns(&|index, _, _| exprs[index].clone())
    }

    /// Evaluates the node now when every input is a literal. A failure, such as an
    /// overflow, is left in place so that it is reported only if a row needs it.
    pub fn fold(self) -> Result<Self> {
        let constant = !matches!(self, Expr::Column { .. } | Expr::Literal { .. })
            && self
                .children()
                .iter()
                .all(|c| matches!(c, Expr::Literal { .. }));
        if !constant {
            return Ok(self);
        }
        let ty = self.data_type();
        match eval::evaluate_constant(&self) {
            Ok(value) => Ok(Expr::Literal { value, ty }),
            Err(_) => Ok(self),
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let not = |n: &bool| if *n { "NOT " } else { "" };
        match self {
            Expr::Column { name, .. } => write!(f, "{name}"),
            Expr::Literal { value, .. } => write!(f, "{value}"),
            Expr::Cast { expr, to } => write!(f, "CAST({expr} AS {})", types::type_name(to)),
            Expr::Binary {
                op, left, right, ..
            } if op.is_logical() || op.is_comparison() => {
                let wrap = |e: &Expr| {
                    matches!(
                        e,
                        Expr::Binary {
                            op: BinaryOp::Or,
                            ..
                        }
                    )
                };
                match (op, wrap(left), wrap(right)) {
                    (BinaryOp::And, l, r) => {
                        if l {
                            write!(f, "({left})")?;
                        } else {
                            write!(f, "{left}")?;
                        }
                        write!(f, " AND ")?;
                        if r {
                            write!(f, "({right})")
                        } else {
                            write!(f, "{right}")
                        }
                    }
                    _ => write!(f, "{left} {} {right}", op.symbol()),
                }
            }
            Expr::Binary {
                op, left, right, ..
            } => write!(f, "({left} {} {right})", op.symbol()),
            Expr::Not(e) => write!(f, "NOT ({e})"),
            Expr::Negate(e) => write!(f, "-({e})"),
            Expr::IsNull { expr, negated } => write!(f, "{expr} IS {}NULL", not(negated)),
            Expr::Case {
                branches,
                otherwise,
                ..
            } => {
                write!(f, "CASE")?;
                for (w, t) in branches {
                    write!(f, " WHEN {w} THEN {t}")?;
                }
                write!(f, " ELSE {otherwise} END")
            }
            Expr::InList {
                expr,
                list,
                negated,
            } => {
                let items: Vec<String> = list.iter().map(ToString::to_string).collect();
                write!(f, "{expr} {}IN ({})", not(negated), items.join(", "))
            }
            Expr::Like {
                expr,
                pattern,
                negated,
            } => write!(f, "{expr} {}LIKE '{pattern}'", not(negated)),
            Expr::AddInterval { expr, months, days } => {
                write!(f, "({expr} + {months} months {days} days)")
            }
        }
    }
}
