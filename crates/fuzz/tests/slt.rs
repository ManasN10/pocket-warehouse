//! Runs every `.slt` file on this engine, and on DuckDB to check the files themselves.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::*;
use arrow::datatypes::{DataType, Field, Schema};
use pw_engine::{Session, Settings};
use pw_fuzz::compare::{Cell, NULL, from_batches};
use pw_fuzz::duckdb;
use pw_fuzz::tables::RandomTable;
use sqllogictest::{DB, DBOutput, DefaultColumnType, Runner};

#[derive(Debug)]
struct Failure(String);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

type Output = Result<DBOutput<DefaultColumnType>, Failure>;

fn output(width: usize, rows: Vec<Vec<String>>) -> Output {
    Ok(DBOutput::Rows {
        types: vec![DefaultColumnType::Any; width],
        rows,
    })
}

fn show(text: &str) -> String {
    match text {
        "" => "(empty)".into(),
        text => text.into(),
    }
}

struct Engine(Session);

impl DB for Engine {
    type Error = Failure;
    type ColumnType = DefaultColumnType;

    fn run(&mut self, sql: &str) -> Output {
        let result = self.0.query(sql).map_err(|e| Failure(e.to_string()))?;
        let rows = from_batches(&result.batches).map_err(|e| Failure(e.to_string()))?;
        let rows = rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|cell| match cell {
                        Cell::Null => "NULL".into(),
                        Cell::Float(v) => v.to_string(),
                        Cell::Exact(s) => show(&s),
                    })
                    .collect()
            })
            .collect();
        output(result.schema.fields().len(), rows)
    }
}

/// Holds the SQL that creates a view for each table.
struct DuckDb(String);

impl DB for DuckDb {
    type Error = Failure;
    type ColumnType = DefaultColumnType;

    fn run(&mut self, sql: &str) -> Output {
        let answers =
            duckdb::answers(&self.0, &[sql.to_owned()]).map_err(|e| Failure(e.to_string()))?;
        // DuckDB prints the reason elsewhere. Every error here is an overflow.
        let answer = answers[0]
            .as_deref()
            .ok_or_else(|| Failure("DuckDB error: out of range".into()))?;
        let mut lines = answer.lines();
        let width = lines.next().unwrap_or_default().split(',').count();
        let rows = lines
            .map(|line| {
                line.split(',')
                    .map(|cell| match cell {
                        NULL => "NULL".into(),
                        cell => show(cell.trim_matches('"')),
                    })
                    .collect()
            })
            .collect();
        output(width, rows)
    }
}

fn decimals(values: Vec<Option<i128>>, precision: u8, scale: i8) -> ArrayRef {
    Arc::new(
        Decimal128Array::from(values)
            .with_precision_and_scale(precision, scale)
            .unwrap(),
    )
}

fn dates(values: &[Option<&str>]) -> ArrayRef {
    Arc::new(
        values
            .iter()
            .map(|v| v.and_then(pw_expr::parse_date))
            .collect::<Date32Array>(),
    )
}

/// The tables described at the top of the `.slt` files.
fn write_tables(dir: &Path) {
    let ints = |v: Vec<Option<i32>>| -> ArrayRef { Arc::new(Int32Array::from(v)) };
    let text = |v: Vec<&str>| -> ArrayRef { Arc::new(StringArray::from(v)) };
    let bools = |v: Vec<Option<bool>>| -> ArrayRef { Arc::new(BooleanArray::from(v)) };
    let (t, f) = (Some(true), Some(false));
    let skew = (0..9000).map(|_| Some(0)).chain((1..=1000).map(Some));
    let tables: Vec<(&str, Vec<(&str, ArrayRef)>)> = vec![
        (
            "n",
            vec![
                ("id", ints((1..=5).map(Some).collect())),
                ("a", ints(vec![Some(1), Some(2), None, None, Some(5)])),
                ("b", ints(vec![Some(10), None, Some(30), None, Some(50)])),
                ("p", bools(vec![t, t, t, f, None])),
                ("q", bools(vec![t, f, None, None, None])),
                (
                    "s",
                    Arc::new(StringArray::from(vec![
                        Some("apple"),
                        None,
                        Some(""),
                        Some("apple"),
                        Some("pear"),
                    ])),
                ),
                (
                    "x",
                    Arc::new(Float64Array::from(vec![
                        Some(1.5),
                        None,
                        Some(-0.0),
                        Some(0.0),
                        Some(f64::NAN),
                    ])),
                ),
                (
                    "d",
                    decimals(vec![Some(110), None, Some(0), Some(-250), Some(110)], 5, 2),
                ),
                (
                    "t",
                    dates(&[
                        Some("1994-01-31"),
                        Some("1994-02-28"),
                        None,
                        Some("1996-01-31"),
                        Some("1994-01-31"),
                    ]),
                ),
            ],
        ),
        (
            "m",
            vec![
                (
                    "price",
                    decimals(vec![Some(1_234_567), Some(1), Some(-555)], 15, 2),
                ),
                ("disc", decimals(vec![Some(7), Some(10), Some(0)], 15, 2)),
                ("tax", decimals(vec![Some(8), Some(0), Some(2)], 15, 2)),
            ],
        ),
        ("tenths", vec![("tenth", decimals(vec![Some(1); 10], 3, 1))]),
        (
            "wide",
            vec![(
                "v",
                decimals(vec![Some(10_i128.pow(38) - 1), Some(1)], 38, 0),
            )],
        ),
        (
            "l",
            vec![
                ("k", ints(vec![Some(1), Some(1), Some(2), None])),
                ("v", text(vec!["a", "b", "c", "d"])),
            ],
        ),
        (
            "r",
            vec![
                ("k", ints(vec![Some(1), Some(1), Some(3), None])),
                ("w", text(vec!["x", "y", "z", "q"])),
            ],
        ),
        ("empty", vec![("k", ints(vec![])), ("v", text(vec![]))]),
        ("one", vec![("k", ints(vec![Some(7)]))]),
        ("all_null", vec![("k", ints(vec![None; 3]))]),
        ("skew", vec![("k", ints(skew.collect()))]),
    ];
    for (name, columns) in tables {
        let fields: Vec<Field> = columns
            .iter()
            .map(|(n, a): &(&str, ArrayRef)| {
                let ty: &DataType = a.data_type();
                Field::new(*n, ty.clone(), true)
            })
            .collect();
        let arrays = columns.into_iter().map(|(_, a)| a).collect();
        RandomTable {
            name: name.into(),
            rows: RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap(),
            row_group_size: 1000,
            statistics: true,
        }
        .write(dir)
        .unwrap();
    }
}

fn slt_files() -> Vec<PathBuf> {
    // The files saved by the fuzzer name their data relative to the repository.
    std::env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    let mut files = Vec::new();
    for dir in ["tests/slt", "tests/slt/fuzz"] {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "slt") {
                files.push(path);
            }
        }
    }
    files.sort();
    assert!(files.len() >= 4, "found only {files:?}");
    files
}

#[test]
fn engine_gives_the_expected_rows() {
    let dir = tempfile::tempdir().unwrap();
    write_tables(dir.path());
    // One row per batch exposes mistakes at batch edges.
    for (threads, batch_size) in [(1, 8192), (4, 8192), (3, 1)] {
        for file in slt_files() {
            let mut runner = Runner::new(|| async {
                let mut session = Session::new(Settings {
                    threads,
                    batch_size,
                    ..Settings::default()
                });
                session.register_dir(dir.path()).unwrap();
                Ok(Engine(session))
            });
            if let Err(e) = runner.run_file(&file) {
                panic!("{threads} threads, batches of {batch_size}: {e}");
            }
        }
    }
}

#[test]
fn duckdb_agrees_with_the_expected_rows() {
    let dir = tempfile::tempdir().unwrap();
    write_tables(dir.path());
    let views = duckdb::views(dir.path()).unwrap();
    for file in slt_files() {
        if file.ends_with("unsupported.slt") {
            continue;
        }
        let mut runner = Runner::new(|| async { Ok(DuckDb(views.clone())) });
        if let Err(e) = runner.run_file(&file) {
            panic!("DuckDB: {e}");
        }
    }
}
