//! Running totals for aggregates, stored as one column per aggregate with one
//! entry per group. Every aggregate but `COUNT(*)` skips nulls.

use std::sync::Arc;

use arrow::array::*;
use arrow::datatypes::{
    ArrowPrimitiveType, DataType, Date32Type, Decimal128Type, Float64Type, Int32Type, Int64Type,
};
use pw_expr::{MAX_PRECISION, normalize_float};
use pw_planner::{Aggregate, AggregateFunction};

use crate::{Error, Result};

/// The largest value with 38 digits.
const LARGEST_DECIMAL: i128 = 10_i128.pow(MAX_PRECISION as u32) - 1;

pub(crate) enum State {
    Count(Vec<i64>),
    /// Sum and count of the values that were not null. Integers and decimals are
    /// added up unscaled, so the total is exact.
    Exact {
        sums: Vec<i128>,
        counts: Vec<i64>,
        scale: i8,
        average: bool,
    },
    Float {
        sums: Vec<f64>,
        counts: Vec<i64>,
        average: bool,
    },
    Extreme {
        best: Best,
        max: bool,
        ty: DataType,
    },
}

/// Smallest or largest value so far. `None` until a group has one.
pub(crate) enum Best {
    Boolean(Vec<Option<bool>>),
    Int32(Vec<Option<i32>>),
    Int64(Vec<Option<i64>>),
    Float64(Vec<Option<f64>>),
    Decimal(Vec<Option<i128>>),
    Text(Vec<Option<Box<str>>>),
}

fn overflow() -> Error {
    pw_expr::Error::Overflow(format!("a sum has more than {MAX_PRECISION} digits")).into()
}

impl State {
    pub fn new(aggregate: &Aggregate) -> Result<Self> {
        let input = aggregate
            .input
            .as_ref()
            .map_or(DataType::Int64, |e| e.data_type());
        let average = aggregate.function == AggregateFunction::Avg;
        Ok(match aggregate.function {
            AggregateFunction::CountStar | AggregateFunction::Count => State::Count(vec![]),
            AggregateFunction::Sum | AggregateFunction::Avg => match input {
                DataType::Float64 => State::Float {
                    sums: vec![],
                    counts: vec![],
                    average,
                },
                DataType::Decimal128(_, scale) => State::Exact {
                    sums: vec![],
                    counts: vec![],
                    scale,
                    average,
                },
                _ => State::Exact {
                    sums: vec![],
                    counts: vec![],
                    scale: 0,
                    average,
                },
            },
            AggregateFunction::Min | AggregateFunction::Max => State::Extreme {
                best: match input {
                    DataType::Boolean => Best::Boolean(vec![]),
                    DataType::Int32 | DataType::Date32 => Best::Int32(vec![]),
                    DataType::Int64 => Best::Int64(vec![]),
                    DataType::Float64 => Best::Float64(vec![]),
                    DataType::Decimal128(..) => Best::Decimal(vec![]),
                    DataType::Utf8 => Best::Text(vec![]),
                    ref other => {
                        return Err(Error::Internal(format!("cannot order {other}")));
                    }
                },
                max: aggregate.function == AggregateFunction::Max,
                ty: input,
            },
        })
    }

    /// Makes room for `groups` groups.
    pub fn resize(&mut self, groups: usize) {
        match self {
            State::Count(counts) => counts.resize(groups, 0),
            State::Exact { sums, counts, .. } => {
                sums.resize(groups, 0);
                counts.resize(groups, 0);
            }
            State::Float { sums, counts, .. } => {
                sums.resize(groups, 0.0);
                counts.resize(groups, 0);
            }
            State::Extreme { best, .. } => match best {
                Best::Boolean(v) => v.resize(groups, None),
                Best::Int32(v) => v.resize(groups, None),
                Best::Int64(v) => v.resize(groups, None),
                Best::Float64(v) => v.resize(groups, None),
                Best::Decimal(v) => v.resize(groups, None),
                Best::Text(v) => v.resize(groups, None),
            },
        }
    }

    /// Bytes per group, roughly.
    pub fn width(&self) -> usize {
        match self {
            State::Count(_) => 8,
            State::Exact { .. } => 24,
            State::Float { .. } => 16,
            State::Extreme { .. } => 32,
        }
    }

    /// Adds row `i` of `values` to group `groups[i]`. `values` is `None` for `COUNT(*)`.
    pub fn update(&mut self, groups: &[u32], values: Option<&ArrayRef>) -> Result<()> {
        match (self, values) {
            (State::Count(counts), None) => {
                groups.iter().for_each(|&g| counts[g as usize] += 1);
            }
            (State::Count(counts), Some(values)) => match values.logical_nulls() {
                None => groups.iter().for_each(|&g| counts[g as usize] += 1),
                Some(nulls) => {
                    for (&g, valid) in groups.iter().zip(&nulls) {
                        counts[g as usize] += i64::from(valid);
                    }
                }
            },
            (State::Exact { sums, counts, .. }, Some(values)) => match values.data_type() {
                DataType::Int32 => {
                    add_exact(sums, counts, groups, values.as_primitive::<Int32Type>())
                }
                DataType::Int64 => {
                    add_exact(sums, counts, groups, values.as_primitive::<Int64Type>())
                }
                _ => add_exact(
                    sums,
                    counts,
                    groups,
                    values.as_primitive::<Decimal128Type>(),
                ),
            }?,
            (State::Float { sums, counts, .. }, Some(values)) => {
                for_each_valid(groups, values.as_primitive::<Float64Type>(), |g, v| {
                    sums[g] += v;
                    counts[g] += 1;
                });
            }
            (State::Extreme { best, max, ty }, Some(values)) => {
                let max = *max;
                match best {
                    Best::Boolean(best) => {
                        for (&g, v) in groups.iter().zip(values.as_boolean()) {
                            if let Some(v) = v {
                                keep(&mut best[g as usize], v, |b| {
                                    if max { v & !*b } else { !v & *b }
                                });
                            }
                        }
                    }
                    Best::Int32(best) if *ty == DataType::Date32 => {
                        extreme(best, groups, values.as_primitive::<Date32Type>(), max);
                    }
                    Best::Int32(best) => {
                        extreme(best, groups, values.as_primitive::<Int32Type>(), max);
                    }
                    Best::Int64(best) => {
                        extreme(best, groups, values.as_primitive::<Int64Type>(), max);
                    }
                    Best::Decimal(best) => {
                        extreme(best, groups, values.as_primitive::<Decimal128Type>(), max);
                    }
                    Best::Float64(best) => {
                        for_each_valid(groups, values.as_primitive::<Float64Type>(), |g, v| {
                            keep(&mut best[g], v, |b| better_float(v, *b, max));
                        });
                    }
                    Best::Text(best) => {
                        let strings = values.as_string::<i32>();
                        for (&g, v) in groups.iter().zip(strings) {
                            if let Some(v) = v {
                                let slot = &mut best[g as usize];
                                let better = slot
                                    .as_deref()
                                    .is_none_or(|b| if max { v > b } else { v < b });
                                if better {
                                    *slot = Some(v.into());
                                }
                            }
                        }
                    }
                }
            }
            (_, None) => return Err(Error::Internal("an aggregate has no input".into())),
        }
        Ok(())
    }

    /// Adds group `from[i]` of `other` to group `to[i]`.
    pub fn merge(&mut self, other: &State, from: &[u32], to: &[u32]) -> Result<()> {
        let pairs = || from.iter().zip(to).map(|(&f, &t)| (f as usize, t as usize));
        match (self, other) {
            (State::Count(a), State::Count(b)) => {
                pairs().for_each(|(f, t)| a[t] += b[f]);
            }
            (
                State::Exact { sums, counts, .. },
                State::Exact {
                    sums: other_sums,
                    counts: other_counts,
                    ..
                },
            ) => {
                for (f, t) in pairs() {
                    sums[t] = sums[t].checked_add(other_sums[f]).ok_or_else(overflow)?;
                    counts[t] += other_counts[f];
                }
            }
            (
                State::Float { sums, counts, .. },
                State::Float {
                    sums: other_sums,
                    counts: other_counts,
                    ..
                },
            ) => {
                for (f, t) in pairs() {
                    sums[t] += other_sums[f];
                    counts[t] += other_counts[f];
                }
            }
            (State::Extreme { best: a, max, .. }, State::Extreme { best: b, .. }) => {
                let max = *max;
                macro_rules! merge {
                    ($a:expr, $b:expr, $better:expr) => {
                        for (f, t) in pairs() {
                            if let Some(v) = &$b[f] {
                                if $a[t].as_ref().is_none_or(|x| $better(v, x)) {
                                    $a[t] = Some(v.clone());
                                }
                            }
                        }
                    };
                }
                match (a, b) {
                    (Best::Boolean(a), Best::Boolean(b)) => {
                        merge!(a, b, |v, x| if max { v > x } else { v < x });
                    }
                    (Best::Int32(a), Best::Int32(b)) => {
                        merge!(a, b, |v, x| if max { v > x } else { v < x });
                    }
                    (Best::Int64(a), Best::Int64(b)) => {
                        merge!(a, b, |v, x| if max { v > x } else { v < x });
                    }
                    (Best::Decimal(a), Best::Decimal(b)) => {
                        merge!(a, b, |v, x| if max { v > x } else { v < x });
                    }
                    (Best::Text(a), Best::Text(b)) => {
                        merge!(a, b, |v, x| if max { v > x } else { v < x });
                    }
                    (Best::Float64(a), Best::Float64(b)) => {
                        merge!(a, b, |v: &f64, x: &f64| better_float(*v, *x, max));
                    }
                    _ => return Err(Error::Internal("aggregate types differ".into())),
                }
            }
            _ => return Err(Error::Internal("aggregate states differ".into())),
        }
        Ok(())
    }

    /// The final value of each group in `range`.
    pub fn finish(&self, range: std::ops::Range<usize>) -> Result<ArrayRef> {
        Ok(match self {
            State::Count(counts) => Arc::new(Int64Array::from(counts[range].to_vec())),
            State::Exact {
                sums,
                counts,
                scale,
                average: false,
            } => {
                let values = range
                    .map(|g| match (counts[g], sums[g]) {
                        (0, _) => Ok(None),
                        (_, s) if s.abs() > LARGEST_DECIMAL => Err(overflow()),
                        (_, s) => Ok(Some(s)),
                    })
                    .collect::<Result<Decimal128Array>>()?;
                Arc::new(values.with_precision_and_scale(MAX_PRECISION, *scale)?)
            }
            State::Exact {
                sums,
                counts,
                scale,
                ..
            } => {
                let unit = 10_f64.powi(i32::from(*scale));
                Arc::new(
                    range
                        .map(|g| {
                            (counts[g] > 0).then(|| sums[g] as f64 / (counts[g] as f64 * unit))
                        })
                        .collect::<Float64Array>(),
                )
            }
            State::Float {
                sums,
                counts,
                average,
            } => Arc::new(
                range
                    .map(|g| {
                        let n = if *average { counts[g] as f64 } else { 1.0 };
                        (counts[g] > 0).then(|| sums[g] / n)
                    })
                    .collect::<Float64Array>(),
            ),
            State::Extreme { best, ty, .. } => match best {
                Best::Boolean(v) => Arc::new(BooleanArray::from(v[range].to_vec())),
                Best::Int32(v) if *ty == DataType::Date32 => {
                    Arc::new(Date32Array::from(v[range].to_vec()))
                }
                Best::Int32(v) => Arc::new(Int32Array::from(v[range].to_vec())),
                Best::Int64(v) => Arc::new(Int64Array::from(v[range].to_vec())),
                Best::Float64(v) => Arc::new(Float64Array::from(v[range].to_vec())),
                Best::Decimal(v) => {
                    Arc::new(Decimal128Array::from(v[range].to_vec()).with_data_type(ty.clone()))
                }
                Best::Text(v) => Arc::new(
                    v[range]
                        .iter()
                        .map(Option::as_deref)
                        .collect::<StringArray>(),
                ),
            },
        })
    }
}

fn for_each_valid<T: ArrowPrimitiveType>(
    groups: &[u32],
    values: &PrimitiveArray<T>,
    mut f: impl FnMut(usize, T::Native),
) {
    let rows = groups.iter().zip(values.values());
    match values.nulls() {
        None => rows.for_each(|(&g, &v)| f(g as usize, v)),
        Some(nulls) => rows
            .zip(nulls)
            .filter(|(_, valid)| *valid)
            .for_each(|((&g, &v), _)| f(g as usize, v)),
    }
}

fn add_exact<T: ArrowPrimitiveType>(
    sums: &mut [i128],
    counts: &mut [i64],
    groups: &[u32],
    values: &PrimitiveArray<T>,
) -> Result<()>
where
    T::Native: Into<i128>,
{
    let mut wrapped = false;
    for_each_valid(groups, values, |g, v| {
        let (sum, over) = sums[g].overflowing_add(v.into());
        sums[g] = sum;
        counts[g] += 1;
        wrapped |= over;
    });
    if wrapped { Err(overflow()) } else { Ok(()) }
}

fn keep<T>(slot: &mut Option<T>, value: T, better: impl FnOnce(&T) -> bool) {
    if slot.as_ref().is_none_or(better) {
        *slot = Some(value);
    }
}

fn extreme<T: ArrowPrimitiveType>(
    best: &mut [Option<T::Native>],
    groups: &[u32],
    values: &PrimitiveArray<T>,
    max: bool,
) where
    T::Native: PartialOrd,
{
    for_each_valid(groups, values, |g, v| {
        keep(&mut best[g], v, |b| if max { v > *b } else { v < *b });
    });
}

/// NaN counts as larger than every other number.
fn better_float(v: f64, best: f64, max: bool) -> bool {
    let order = normalize_float(v).total_cmp(&normalize_float(best));
    if max { order.is_gt() } else { order.is_lt() }
}
