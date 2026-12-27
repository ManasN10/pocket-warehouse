use std::sync::Arc;

use arrow::array::*;
use arrow::compute::kernels::{boolean, cmp, numeric, zip::zip};
use arrow::compute::{CastOptions, cast_with_options, filter_record_batch, take};
use arrow::datatypes::{DataType, Date32Type, Float64Type, Schema};
use arrow::record_batch::{RecordBatch, RecordBatchOptions};
use chrono::Months;

use crate::{BinaryOp, Error, Expr, MAX_PRECISION, Result, Scalar as Value};

/// The result of an expression: one value per row, or one value for all rows.
#[derive(Debug, Clone)]
pub enum Columnar {
    Array(ArrayRef),
    /// A one-row array that stands for every row.
    Constant(ArrayRef),
}

impl Columnar {
    pub fn into_array(self, rows: usize) -> Result<ArrayRef> {
        match self {
            Columnar::Array(a) => Ok(a),
            Columnar::Constant(a) => Ok(take(&a, &UInt32Array::from(vec![0; rows]), None)?),
        }
    }

    fn datum(&self) -> Box<dyn Datum> {
        match self {
            Columnar::Array(a) => Box::new(Arc::clone(a)),
            Columnar::Constant(a) => Box::new(Scalar::new(Arc::clone(a))),
        }
    }

    /// Applies `f` to the underlying array and keeps the shape.
    fn map(self, f: impl FnOnce(ArrayRef) -> Result<ArrayRef>) -> Result<Self> {
        Ok(match self {
            Columnar::Array(a) => Columnar::Array(f(a)?),
            Columnar::Constant(a) => Columnar::Constant(f(a)?),
        })
    }
}

/// Evaluates `expr` for every row of `batch`.
pub fn evaluate(expr: &Expr, batch: &RecordBatch) -> Result<ArrayRef> {
    eval(expr, batch)?.into_array(batch.num_rows())
}

/// Evaluates a condition. Rows where it is null come back as false, because
/// `WHERE` keeps only rows that are true.
pub fn evaluate_predicate(expr: &Expr, batch: &RecordBatch) -> Result<BooleanArray> {
    let array = evaluate(expr, batch)?;
    let mask = array.as_boolean();
    Ok(match mask.nulls() {
        Some(nulls) => BooleanArray::new(mask.values() & nulls.inner(), None),
        None => mask.clone(),
    })
}

pub(crate) fn evaluate_constant(expr: &Expr) -> Result<Value> {
    let options = RecordBatchOptions::new().with_row_count(Some(1));
    let one_row = RecordBatch::try_new_with_options(Arc::new(Schema::empty()), vec![], &options)?;
    Value::from_array(evaluate(expr, &one_row)?.as_ref(), 0)
}

/// Gives each double one form per value, so that equal values also compare, group
/// and join as equal: -0.0 becomes 0.0, and every NaN becomes the same NaN.
///
/// The second part matters because 0.0 / 0.0 gives a NaN with its sign bit set on
/// x86, and a bitwise comparison would sort that below every number, not above.
pub fn normalize_float(value: f64) -> f64 {
    if value.is_nan() {
        f64::NAN
    } else {
        value + 0.0
    }
}

/// Applies [`normalize_float`] to an array of doubles. Other arrays come back as they are.
pub fn normalize_floats(array: ArrayRef) -> ArrayRef {
    let odd = |v: &f64| v.is_nan() || (*v == 0.0 && v.is_sign_negative());
    match array.as_primitive_opt::<Float64Type>() {
        Some(floats) if floats.values().iter().any(odd) => {
            Arc::new(floats.unary::<_, Float64Type>(normalize_float))
        }
        _ => array,
    }
}

fn eval(expr: &Expr, batch: &RecordBatch) -> Result<Columnar> {
    match expr {
        Expr::Column { index, .. } => Ok(Columnar::Array(Arc::clone(batch.column(*index)))),
        Expr::Literal { value, ty } => Ok(Columnar::Constant(value.to_array(ty))),
        Expr::Cast { expr, to } => eval(expr, batch)?.map(|a| cast(&a, to)),
        Expr::Binary {
            op,
            left,
            right,
            ty,
        } => {
            let (l, r) = (eval(left, batch)?, eval(right, batch)?);
            if op.is_logical() {
                logical(*op, l, r, batch.num_rows())
            } else if op.is_comparison() {
                compare(*op, l, r)
            } else {
                arithmetic(*op, &l, &r, ty)
            }
        }
        Expr::Not(e) => eval(e, batch)?.map(|a| Ok(Arc::new(boolean::not(a.as_boolean())?))),
        Expr::Negate(e) => eval(e, batch)?.map(|a| Ok(numeric::neg(&a)?)),
        Expr::IsNull { expr, negated } => eval(expr, batch)?.map(|a| {
            Ok(Arc::new(if *negated {
                boolean::is_not_null(&a)?
            } else {
                boolean::is_null(&a)?
            }))
        }),
        Expr::Case {
            branches,
            otherwise,
            ..
        } => case(branches, otherwise, batch),
        Expr::InList {
            expr,
            list,
            negated,
        } => in_list(eval(expr, batch)?, list, *negated, batch),
        Expr::Like {
            expr,
            pattern,
            negated,
        } => eval(expr, batch)?.map(|a| {
            let strings = a.as_string::<i32>();
            let values = (0..strings.len())
                .map(|i| strings.is_valid(i) && pattern.matches(strings.value(i)) != *negated)
                .collect();
            Ok(Arc::new(BooleanArray::new(
                values,
                strings.nulls().cloned(),
            )))
        }),
        Expr::AddInterval { expr, months, days } => {
            eval(expr, batch)?.map(|a| add_interval(&a, *months, *days))
        }
    }
}

fn cast(array: &ArrayRef, to: &DataType) -> Result<ArrayRef> {
    let options = CastOptions {
        safe: false,
        ..Default::default()
    };
    Ok(cast_with_options(array, to, &options)?)
}

/// `AND` and `OR` with three-valued logic.
fn logical(op: BinaryOp, l: Columnar, r: Columnar, rows: usize) -> Result<Columnar> {
    let both_constant = matches!((&l, &r), (Columnar::Constant(_), Columnar::Constant(_)));
    let rows = if both_constant { 1 } else { rows };
    let (l, r) = (l.into_array(rows)?, r.into_array(rows)?);
    let (l, r) = (l.as_boolean(), r.as_boolean());
    let result: ArrayRef = Arc::new(match op {
        BinaryOp::And => boolean::and_kleene(l, r)?,
        _ => boolean::or_kleene(l, r)?,
    });
    Ok(if both_constant {
        Columnar::Constant(result)
    } else {
        Columnar::Array(result)
    })
}

fn wrap(l: &Columnar, r: &Columnar, result: ArrayRef) -> Columnar {
    match (l, r) {
        (Columnar::Constant(_), Columnar::Constant(_)) => Columnar::Constant(result),
        _ => Columnar::Array(result),
    }
}

fn compare(op: BinaryOp, l: Columnar, r: Columnar) -> Result<Columnar> {
    let l = l.map(|a| Ok(normalize_floats(a)))?;
    let r = r.map(|a| Ok(normalize_floats(a)))?;
    let (ld, rd) = (l.datum(), r.datum());
    let (ld, rd) = (ld.as_ref(), rd.as_ref());
    let result = match op {
        BinaryOp::Eq => cmp::eq(ld, rd)?,
        BinaryOp::NotEq => cmp::neq(ld, rd)?,
        BinaryOp::Lt => cmp::lt(ld, rd)?,
        BinaryOp::LtEq => cmp::lt_eq(ld, rd)?,
        BinaryOp::Gt => cmp::gt(ld, rd)?,
        BinaryOp::GtEq => cmp::gt_eq(ld, rd)?,
        _ => unreachable!("not a comparison: {op:?}"),
    };
    Ok(wrap(&l, &r, Arc::new(result)))
}

fn arithmetic(op: BinaryOp, l: &Columnar, r: &Columnar, ty: &DataType) -> Result<Columnar> {
    let (ld, rd) = (l.datum(), r.datum());
    let (ld, rd) = (ld.as_ref(), rd.as_ref());
    let result = match op {
        BinaryOp::Add => numeric::add(ld, rd)?,
        BinaryOp::Sub => numeric::sub(ld, rd)?,
        BinaryOp::Mul => numeric::mul(ld, rd)?,
        BinaryOp::Div => numeric::div(ld, rd)?,
        _ => unreachable!("not arithmetic: {op:?}"),
    };
    let result = match ty {
        DataType::Decimal128(precision, scale) => {
            let decimals = result.as_primitive::<arrow::datatypes::Decimal128Type>();
            // Below the limit the type is wide enough for any result. At the
            // limit a value can fit in 128 bits and still have too many digits.
            if *precision == MAX_PRECISION {
                decimals
                    .validate_decimal_precision(MAX_PRECISION)
                    .map_err(|_| {
                        Error::Overflow(format!("result has more than {MAX_PRECISION} digits"))
                    })?;
            }
            Arc::new(
                decimals
                    .clone()
                    .with_precision_and_scale(*precision, *scale)?,
            ) as ArrayRef
        }
        _ => result,
    };
    Ok(wrap(l, r, result))
}

/// `x IN (a, b)` means `x = a OR x = b`, so a null in the list can turn false into null.
fn in_list(value: Columnar, list: &[Expr], negated: bool, batch: &RecordBatch) -> Result<Columnar> {
    let mut found: Option<Columnar> = None;
    for item in list {
        let hit = compare(BinaryOp::Eq, value.clone(), eval(item, batch)?)?;
        found = Some(match found {
            Some(f) => logical(BinaryOp::Or, f, hit, batch.num_rows())?,
            None => hit,
        });
    }
    let found = found.ok_or_else(|| Error::Type("IN needs at least one value".into()))?;
    if negated {
        found.map(|a| Ok(Arc::new(boolean::not(a.as_boolean())?)))
    } else {
        Ok(found)
    }
}

/// Each branch runs only on the rows that reach it, so `CASE` can guard an
/// expression that would fail on the other rows.
fn case(branches: &[(Expr, Expr)], otherwise: &Expr, batch: &RecordBatch) -> Result<Columnar> {
    let rows = batch.num_rows();
    let mut remaining = BooleanArray::from(vec![true; rows]);
    let mut taken = Vec::with_capacity(branches.len());
    for (when, then) in branches {
        let hit = match eval_on(when, batch, &remaining)? {
            Columnar::Constant(a) => Columnar::Constant(a).into_array(rows)?,
            Columnar::Array(a) => a,
        };
        let hit = hit.as_boolean();
        let hit = match hit.nulls() {
            Some(n) => BooleanArray::new(hit.values() & n.inner(), None),
            None => hit.clone(),
        };
        let hit = boolean::and(&hit, &remaining)?;
        remaining = boolean::and_not(&remaining, &hit)?;
        taken.push((eval_on(then, batch, &hit)?, hit));
    }
    let mut result = eval_on(otherwise, batch, &remaining)?;
    for (value, mask) in taken.iter().rev() {
        result = Columnar::Array(zip(mask, value.datum().as_ref(), result.datum().as_ref())?);
    }
    Ok(result)
}

/// Evaluates `expr` on the rows where `mask` is true. Other rows come back as null.
fn eval_on(expr: &Expr, batch: &RecordBatch, mask: &BooleanArray) -> Result<Columnar> {
    let selected = mask.true_count();
    if selected == mask.len() || matches!(expr, Expr::Column { .. } | Expr::Literal { .. }) {
        return eval(expr, batch);
    }
    match eval(expr, &filter_record_batch(batch, mask)?)? {
        Columnar::Constant(a) => Ok(Columnar::Constant(a)),
        Columnar::Array(a) => {
            let mut next = 0u32;
            let positions: UInt32Array = mask
                .values()
                .iter()
                .map(|on| {
                    on.then(|| {
                        next += 1;
                        next - 1
                    })
                })
                .collect();
            Ok(Columnar::Array(take(&a, &positions, None)?))
        }
    }
}

fn add_interval(array: &ArrayRef, months: i32, days: i32) -> Result<ArrayRef> {
    let dates = array.as_primitive::<Date32Type>();
    let shifted = dates.try_unary::<_, Date32Type, Error>(|day| {
        shift_date(day, months, days)
            .ok_or_else(|| Error::Overflow("date is out of range".to_string()))
    })?;
    Ok(Arc::new(shifted))
}

/// Adds months first, clamping to the end of a shorter month, then days.
fn shift_date(day: i32, months: i32, days: i32) -> Option<i32> {
    let date = Date32Type::to_naive_date_opt(day)?;
    let step = Months::new(months.unsigned_abs());
    let date = if months < 0 {
        date.checked_sub_months(step)?
    } else {
        date.checked_add_months(step)?
    };
    Date32Type::from_naive_date(date).checked_add(days)
}

/// Days since 1970-01-01 for a date written as YYYY-MM-DD.
pub fn parse_date(text: &str) -> Option<i32> {
    let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    Some(Date32Type::from_naive_date(date))
}

#[cfg(test)]
mod tests;
