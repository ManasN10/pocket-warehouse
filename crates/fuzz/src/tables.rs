//! Random tables, built to hold what breaks engines: nulls, duplicates, skew,
//! empty files and row groups with odd edges.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use arrow::array::*;
use arrow::datatypes::{DataType, Field, Schema};
use parquet::arrow::ArrowWriter;
use parquet::file::properties::{EnabledStatistics, WriterProperties};
use rand::Rng;
use rand::seq::IndexedRandom;

use crate::Result;

#[derive(Debug, Clone)]
pub struct RandomTable {
    pub name: String,
    pub rows: RecordBatch,
    pub row_group_size: usize,
    pub statistics: bool,
}

/// Columns every random table has, and their types.
pub fn columns() -> Vec<(&'static str, DataType)> {
    vec![
        ("k", DataType::Int32),
        ("b", DataType::Int64),
        ("d", DataType::Decimal128(12, 2)),
        ("e", DataType::Decimal128(20, 4)),
        ("f", DataType::Float64),
        ("s", DataType::Utf8),
        ("t", DataType::Date32),
        ("o", DataType::Boolean),
    ]
}

const WORDS: [&str; 10] = [
    "",
    "a",
    "b",
    "ab",
    "abc",
    "Abc",
    "zebra",
    "a longer string than one block of the encoder",
    "é",
    "50%",
];

/// How the values of one column are spread.
struct Shape {
    null_share: f64,
    distinct: i64,
    skewed: bool,
}

impl Shape {
    fn new(rng: &mut impl Rng) -> Self {
        Shape {
            null_share: *[0.0, 0.0, 0.0, 0.1, 0.1, 0.1, 0.5, 0.5, 1.0]
                .choose(rng)
                .unwrap_or(&0.0),
            distinct: *[1, 3, 10, 100, 5000].choose(rng).unwrap_or(&10),
            skewed: rng.random_bool(0.3),
        }
    }

    fn values(&self, rows: usize, rng: &mut impl Rng) -> Vec<Option<i64>> {
        (0..rows)
            .map(|_| {
                if rng.random_bool(self.null_share) {
                    None
                } else if self.skewed && rng.random_bool(0.8) {
                    Some(0)
                } else {
                    Some(rng.random_range(-self.distinct / 2..=self.distinct / 2))
                }
            })
            .collect()
    }
}

pub fn random_table(name: &str, rng: &mut impl Rng) -> Result<RandomTable> {
    let rows = *[0, 1, 2, 10, 50, 50, 200, 200, 200, 1000, 1000, 3000]
        .choose(rng)
        .unwrap_or(&10);
    let mut arrays: Vec<ArrayRef> = Vec::new();
    // Sorting one column gives its row groups narrow ranges, so skipping happens.
    let ordered = rng.random_range(0..columns().len() * 2);
    for (i, (_, ty)) in columns().iter().enumerate() {
        let mut shape = Shape::new(rng);
        if i == 0 && shape.null_share == 1.0 && rng.random_bool(0.8) {
            shape.null_share = 0.1;
        }
        let mut values = shape.values(rows, rng);
        if i == ordered {
            values.sort();
        }
        arrays.push(to_array(ty, &values, rng)?);
    }
    let fields: Vec<Field> = columns()
        .into_iter()
        .map(|(n, ty)| Field::new(n, ty, true))
        .collect();
    let row_group_size = *[1, 7, 64, 500, 100_000].choose(rng).unwrap_or(&64);
    Ok(RandomTable {
        name: name.to_owned(),
        rows: RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)?,
        // Opening thousands of row groups per query would test only patience.
        row_group_size: row_group_size.max(rows / 60).max(1),
        statistics: rng.random_bool(0.85),
    })
}

fn to_array(ty: &DataType, values: &[Option<i64>], rng: &mut impl Rng) -> Result<ArrayRef> {
    let ints = values.iter().copied();
    Ok(match ty {
        DataType::Int32 => Arc::new(ints.map(|v| v.map(|v| v as i32)).collect::<Int32Array>()),
        DataType::Int64 => Arc::new(ints.collect::<Int64Array>()),
        DataType::Decimal128(p, s) => Arc::new(
            ints.map(|v| v.map(|v| i128::from(v) * 37))
                .collect::<Decimal128Array>()
                .with_precision_and_scale(*p, *s)?,
        ),
        DataType::Float64 => {
            let odd = rng.random_bool(0.2);
            // Quarters add up exactly, so the order of a sum cannot change it.
            Arc::new(
                ints.map(|v| {
                    v.map(|v| match v {
                        1 if odd => f64::NAN,
                        2 if odd => -0.0,
                        3 if odd => f64::INFINITY,
                        v => v as f64 * 0.25,
                    })
                })
                .collect::<Float64Array>(),
            )
        }
        DataType::Utf8 => Arc::new(
            ints.map(|v| {
                v.map(|v| match WORDS.get(v.unsigned_abs() as usize) {
                    Some(word) => (*word).to_owned(),
                    None => format!("w{v}"),
                })
            })
            .collect::<StringArray>(),
        ),
        DataType::Date32 => Arc::new(
            ints.map(|v| v.map(|v| 9000 + v as i32))
                .collect::<Date32Array>(),
        ),
        _ => Arc::new(
            ints.map(|v| v.map(|v| v % 2 == 0))
                .collect::<BooleanArray>(),
        ),
    })
}

impl RandomTable {
    pub fn write(&self, dir: &Path) -> Result<()> {
        let statistics = if self.statistics {
            EnabledStatistics::Page
        } else {
            EnabledStatistics::None
        };
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(self.row_group_size))
            .set_statistics_enabled(statistics)
            .build();
        let file = File::create(dir.join(format!("{}.parquet", self.name)))?;
        let mut writer = ArrowWriter::try_new(file, self.rows.schema(), Some(properties))?;
        writer.write(&self.rows)?;
        writer.close()?;
        Ok(())
    }
}
