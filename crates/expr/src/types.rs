pub use arrow::datatypes::DataType;

use crate::{BinaryOp, Error, Result};

/// Most digits a decimal can hold.
pub const MAX_PRECISION: u8 = 38;

pub fn is_supported(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Int32
            | DataType::Int64
            | DataType::Float64
            | DataType::Decimal128(..)
            | DataType::Date32
            | DataType::Utf8
            | DataType::Boolean
    )
}

pub fn is_numeric(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Int32 | DataType::Int64 | DataType::Float64 | DataType::Decimal128(..)
    )
}

pub(crate) fn type_name(ty: &DataType) -> String {
    match ty {
        DataType::Int32 => "INTEGER".into(),
        DataType::Int64 => "BIGINT".into(),
        DataType::Float64 => "DOUBLE".into(),
        DataType::Decimal128(p, s) => format!("DECIMAL({p},{s})"),
        DataType::Date32 => "DATE".into(),
        DataType::Utf8 => "VARCHAR".into(),
        DataType::Boolean => "BOOLEAN".into(),
        DataType::Null => "NULL".into(),
        other => other.to_string(),
    }
}

/// Number of decimal digits in `v`, at least one.
pub(crate) fn digits(v: i128) -> u8 {
    let count = v.unsigned_abs().checked_ilog10().map_or(1, |d| d + 1);
    count as u8
}

/// The decimal type wide enough for any value of an integer type.
fn as_decimal(ty: &DataType) -> Option<(u8, i8)> {
    match ty {
        DataType::Int32 => Some((10, 0)),
        DataType::Int64 => Some((19, 0)),
        DataType::Decimal128(p, s) => Some((*p, *s)),
        _ => None,
    }
}

/// The type both sides are converted to before they are compared or merged.
pub fn common_type(a: &DataType, b: &DataType) -> Option<DataType> {
    use DataType::*;
    Some(match (a, b) {
        (a, b) if a == b => a.clone(),
        (Null, other) | (other, Null) => other.clone(),
        (Int32, Int64) | (Int64, Int32) => Int64,
        (Float64, other) | (other, Float64) if is_numeric(other) => Float64,
        _ => {
            let ((p1, s1), (p2, s2)) = (as_decimal(a)?, as_decimal(b)?);
            let scale = s1.max(s2);
            let whole = (p1 as i8 - s1).max(p2 as i8 - s2);
            Decimal128(((whole + scale) as u8).min(MAX_PRECISION), scale)
        }
    })
}

pub(crate) fn can_cast(from: &DataType, to: &DataType) -> bool {
    matches!(from, DataType::Null) || from == to || (is_numeric(from) && is_numeric(to))
}

/// Input types and result type of an arithmetic operator.
///
/// Decimal multiply adds the scales, add and subtract use the larger scale, and
/// divide always gives a double, as DuckDB does.
pub fn arithmetic_type(
    op: BinaryOp,
    left: &DataType,
    right: &DataType,
) -> Result<(DataType, DataType, DataType)> {
    use DataType::*;
    // NULL takes the type of the other side.
    let (l, r) = match (left, right) {
        (Null, Null) => (&Int32, &Int32),
        (Null, r) => (r, r),
        (l, Null) => (l, l),
        both => both,
    };
    if !is_numeric(l) || !is_numeric(r) {
        return Err(Error::Type(format!(
            "cannot compute {} {} {}",
            type_name(left),
            op.symbol(),
            type_name(right)
        )));
    }
    if op == BinaryOp::Div || l == &Float64 || r == &Float64 {
        return Ok((Float64, Float64, Float64));
    }
    if !matches!(l, Decimal128(..)) && !matches!(r, Decimal128(..)) {
        let ty = if l == &Int32 && r == &Int32 {
            Int32
        } else {
            Int64
        };
        return Ok((ty.clone(), ty.clone(), ty));
    }
    let (Some((p1, s1)), Some((p2, s2))) = (as_decimal(l), as_decimal(r)) else {
        unreachable!("both sides are integers or decimals here")
    };
    let (precision, scale) = if op == BinaryOp::Mul {
        (p1 + p2, s1 + s2)
    } else {
        let scale = s1.max(s2);
        let whole = (p1 as i8 - s1).max(p2 as i8 - s2);
        ((whole + scale) as u8 + 1, scale)
    };
    if scale as u8 > MAX_PRECISION {
        return Err(Error::Type(format!(
            "the product needs {scale} decimal places, and the limit is {MAX_PRECISION}"
        )));
    }
    Ok((
        Decimal128(p1, s1),
        Decimal128(p2, s2),
        Decimal128(precision.min(MAX_PRECISION), scale),
    ))
}
