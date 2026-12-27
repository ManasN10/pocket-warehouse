use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use arrow::array::*;
use arrow::datatypes::{DataType, Date32Type, Decimal128Type, Float64Type, Int32Type, Int64Type};
use arrow::util::display::{ArrayFormatter, FormatOptions};

use crate::{Error, Result, normalize_float};

/// One SQL value.
#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    Null,
    Boolean(bool),
    Int32(i32),
    Int64(i64),
    Float64(f64),
    /// Unscaled value, precision and scale.
    Decimal(i128, u8, i8),
    /// Days since 1970-01-01.
    Date(i32),
    Utf8(String),
}

impl Scalar {
    pub fn data_type(&self) -> DataType {
        match self {
            Scalar::Null => DataType::Null,
            Scalar::Boolean(_) => DataType::Boolean,
            Scalar::Int32(_) => DataType::Int32,
            Scalar::Int64(_) => DataType::Int64,
            Scalar::Float64(_) => DataType::Float64,
            Scalar::Decimal(_, p, s) => DataType::Decimal128(*p, *s),
            Scalar::Date(_) => DataType::Date32,
            Scalar::Utf8(_) => DataType::Utf8,
        }
    }

    /// Reads row `row` of `array`.
    pub fn from_array(array: &dyn Array, row: usize) -> Result<Self> {
        if array.data_type() == &DataType::Null || array.is_null(row) {
            return Ok(Scalar::Null);
        }
        Ok(match array.data_type() {
            DataType::Boolean => Scalar::Boolean(array.as_boolean().value(row)),
            DataType::Int32 => Scalar::Int32(array.as_primitive::<Int32Type>().value(row)),
            DataType::Int64 => Scalar::Int64(array.as_primitive::<Int64Type>().value(row)),
            DataType::Float64 => Scalar::Float64(array.as_primitive::<Float64Type>().value(row)),
            DataType::Decimal128(p, s) => {
                Scalar::Decimal(array.as_primitive::<Decimal128Type>().value(row), *p, *s)
            }
            DataType::Date32 => Scalar::Date(array.as_primitive::<Date32Type>().value(row)),
            DataType::Utf8 => Scalar::Utf8(array.as_string::<i32>().value(row).to_owned()),
            other => return Err(Error::Type(format!("{other} is not a supported type"))),
        })
    }

    /// A one-row array of type `ty`, which matters when the value is null.
    pub fn to_array(&self, ty: &DataType) -> ArrayRef {
        match self {
            Scalar::Null => new_null_array(ty, 1),
            Scalar::Boolean(v) => Arc::new(BooleanArray::from(vec![*v])),
            Scalar::Int32(v) => Arc::new(Int32Array::from(vec![*v])),
            Scalar::Int64(v) => Arc::new(Int64Array::from(vec![*v])),
            Scalar::Float64(v) => Arc::new(Float64Array::from(vec![*v])),
            Scalar::Decimal(v, ..) => {
                Arc::new(Decimal128Array::from(vec![*v]).with_data_type(ty.clone()))
            }
            Scalar::Date(v) => Arc::new(Date32Array::from(vec![*v])),
            Scalar::Utf8(v) => Arc::new(StringArray::from(vec![v.as_str()])),
        }
    }

    /// Orders two values of the same type. `None` if either is null or the types differ.
    pub fn compare(&self, other: &Scalar) -> Option<Ordering> {
        match (self, other) {
            (Scalar::Boolean(a), Scalar::Boolean(b)) => Some(a.cmp(b)),
            (Scalar::Int32(a), Scalar::Int32(b)) => Some(a.cmp(b)),
            (Scalar::Int64(a), Scalar::Int64(b)) => Some(a.cmp(b)),
            (Scalar::Float64(a), Scalar::Float64(b)) => {
                Some(normalize_float(*a).total_cmp(&normalize_float(*b)))
            }
            (Scalar::Decimal(a, _, s1), Scalar::Decimal(b, _, s2)) if s1 == s2 => Some(a.cmp(b)),
            (Scalar::Date(a), Scalar::Date(b)) => Some(a.cmp(b)),
            (Scalar::Utf8(a), Scalar::Utf8(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scalar::Null => f.write_str("NULL"),
            Scalar::Utf8(v) => write!(f, "'{v}'"),
            other => {
                let array = other.to_array(&other.data_type());
                let options = FormatOptions::default();
                let formatter =
                    ArrayFormatter::try_new(&array, &options).map_err(|_| fmt::Error)?;
                write!(f, "{}", formatter.value(0))
            }
        }
    }
}
