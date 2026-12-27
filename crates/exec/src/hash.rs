//! Hashing and comparing join keys, a column at a time.

use arrow::array::*;
use arrow::datatypes::{DataType, Date32Type, Decimal128Type, Float64Type, Int32Type, Int64Type};

use pw_expr::normalize_float;

use crate::{Error, Result};

const MULTIPLIER: u64 = 0x9E37_79B9_7F4A_7C15;

#[inline]
fn mix(hash: u64, value: u64) -> u64 {
    let product = u128::from(hash ^ value ^ MULTIPLIER) * u128::from(MULTIPLIER);
    (product as u64) ^ ((product >> 64) as u64)
}

fn mix_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    let (chunks, rest) = bytes.as_chunks::<8>();
    for chunk in chunks {
        hash = mix(hash, u64::from_le_bytes(*chunk));
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    // The length keeps "a" apart from "a\0".
    mix(mix(hash, u64::from_le_bytes(last)), bytes.len() as u64)
}

pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    mix_bytes(0, bytes)
}

/// Hashes each row of the key columns, which must hold no nulls.
pub(crate) fn hash_rows(keys: &[ArrayRef], rows: usize) -> Result<Vec<u64>> {
    let mut hashes = vec![0; rows];
    for key in keys {
        macro_rules! primitive {
            ($ty:ty, $to_bits:expr) => {
                for (h, v) in hashes.iter_mut().zip(key.as_primitive::<$ty>().values()) {
                    *h = mix(*h, $to_bits(*v));
                }
            };
        }
        match key.data_type() {
            DataType::Int32 => primitive!(Int32Type, |v| v as u64),
            DataType::Int64 => primitive!(Int64Type, |v| v as u64),
            DataType::Date32 => primitive!(Date32Type, |v| v as u64),
            DataType::Float64 => primitive!(Float64Type, |v: f64| normalize_float(v).to_bits()),
            DataType::Decimal128(..) => {
                primitive!(Decimal128Type, |v: i128| v as u64 ^ (v >> 64) as u64)
            }
            DataType::Utf8 => {
                let strings = key.as_string::<i32>();
                for (i, h) in hashes.iter_mut().enumerate() {
                    *h = mix_bytes(*h, strings.value(i).as_bytes());
                }
            }
            DataType::Boolean => {
                for (h, v) in hashes.iter_mut().zip(key.as_boolean().values()) {
                    *h = mix(*h, u64::from(v));
                }
            }
            other => return Err(Error::Internal(format!("cannot join on {other}"))),
        }
    }
    Ok(hashes)
}

/// Clears `keep[i]` when row `a[i]` of `left` differs from row `b[i]` of `right`.
pub(crate) fn match_rows(
    left: &ArrayRef,
    a: &[u32],
    right: &ArrayRef,
    b: &[u32],
    keep: &mut [bool],
) -> Result<()> {
    let pairs = keep.iter_mut().zip(a.iter().zip(b));
    macro_rules! primitive {
        ($ty:ty, $eq:expr) => {{
            let l = left.as_primitive::<$ty>().values();
            let r = right.as_primitive::<$ty>().values();
            for (k, (&i, &j)) in pairs {
                *k &= $eq(l[i as usize], r[j as usize]);
            }
        }};
    }
    match left.data_type() {
        DataType::Int32 => primitive!(Int32Type, |x, y| x == y),
        DataType::Int64 => primitive!(Int64Type, |x, y| x == y),
        DataType::Date32 => primitive!(Date32Type, |x, y| x == y),
        DataType::Decimal128(..) => primitive!(Decimal128Type, |x, y| x == y),
        // Two NaN values join, as they compare equal in DuckDB.
        DataType::Float64 => {
            primitive!(Float64Type, |x: f64, y: f64| x == y
                || (x.is_nan() && y.is_nan()))
        }
        DataType::Utf8 => {
            let (l, r) = (left.as_string::<i32>(), right.as_string::<i32>());
            for (k, (&i, &j)) in pairs {
                *k = *k && l.value(i as usize) == r.value(j as usize);
            }
        }
        DataType::Boolean => {
            let (l, r) = (left.as_boolean(), right.as_boolean());
            for (k, (&i, &j)) in pairs {
                *k &= l.value(i as usize) == r.value(j as usize);
            }
        }
        other => return Err(Error::Internal(format!("cannot join on {other}"))),
    }
    Ok(())
}
