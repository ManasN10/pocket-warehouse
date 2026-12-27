//! Decides whether two answers are the same.

use arrow::array::RecordBatch;
use arrow::datatypes::{DataType, Schema};
use arrow::util::display::{ArrayFormatter, FormatOptions};

use crate::Result;

/// How DuckDB is told to write a null.
pub const NULL: &str = "<null>";

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Float(f64),
    /// Everything that must match to the last digit, decimals included.
    Exact(String),
}

pub type Row = Vec<Cell>;

/// What the query's `ORDER BY` and `LIMIT` promise about its rows.
#[derive(Debug, Clone, Default)]
pub struct Order {
    /// Output columns the rows are sorted by.
    pub keys: Vec<usize>,
    pub limited: bool,
    /// Whether an `OFFSET` skips rows.
    pub skipped: bool,
}

pub fn from_batches(batches: &[RecordBatch]) -> Result<Vec<Row>> {
    let options = FormatOptions::default();
    let mut rows = Vec::new();
    for batch in batches {
        let columns = batch
            .columns()
            .iter()
            .map(|c| ArrayFormatter::try_new(c, &options))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for i in 0..batch.num_rows() {
            let row = batch
                .columns()
                .iter()
                .zip(&columns)
                .map(|(array, text)| {
                    if array.is_null(i) {
                        Ok(Cell::Null)
                    } else if array.data_type() == &DataType::Float64 {
                        Ok(Cell::Float(text.value(i).to_string().parse()?))
                    } else {
                        Ok(Cell::Exact(text.value(i).to_string()))
                    }
                })
                .collect::<Result<Row>>()?;
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Reads DuckDB's CSV. Columns that the engine calls doubles are read as numbers.
pub fn from_csv(text: &str, schema: &Schema) -> Result<Vec<Row>> {
    // An empty string alone on a line looks like a blank line, which CSV readers skip.
    let text: String = text
        .lines()
        .map(|l| {
            if l.is_empty() {
                "\"\"\n".into()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let width = reader.headers()?.len();
    if width != schema.fields().len() {
        return Err(format!(
            "DuckDB returned {width} columns, not {}",
            schema.fields().len()
        )
        .into());
    }
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record?;
        let row = record
            .iter()
            .zip(schema.fields())
            .map(|(text, field)| {
                if text == NULL {
                    Ok(Cell::Null)
                } else if field.data_type() == &DataType::Float64 {
                    let v = text
                        .parse()
                        .map_err(|_| format!("'{text}' is not a double"))?;
                    Ok(Cell::Float(v))
                } else {
                    Ok(Cell::Exact(text.to_owned()))
                }
            })
            .collect::<Result<Row>>()?;
        rows.push(row);
    }
    Ok(rows)
}

fn same_cell(a: &Cell, b: &Cell) -> bool {
    match (a, b) {
        (Cell::Float(a), Cell::Float(b)) => {
            a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(b.abs())
        }
        _ => a == b,
    }
}

fn same_row(a: &Row, b: &Row) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_cell(a, b))
}

/// Sorts rows so that equal sets line up. Exact cells go first, because two
/// doubles that count as equal can still sort differently.
fn sorted(rows: &[Row]) -> Vec<Row> {
    fn compare(a: &Row, b: &Row) -> std::cmp::Ordering {
        let exact = |r: &Row| -> Vec<Option<String>> {
            r.iter()
                .map(|c| match c {
                    Cell::Exact(s) => Some(s.clone()),
                    Cell::Null => None,
                    Cell::Float(_) => Some(String::new()),
                })
                .collect()
        };
        let floats = |r: &Row| -> Vec<f64> {
            r.iter()
                .filter_map(|c| match c {
                    Cell::Float(v) if v.is_nan() => Some(f64::NAN),
                    Cell::Float(v) => Some(v + 0.0),
                    _ => None,
                })
                .collect()
        };
        exact(a).cmp(&exact(b)).then_with(|| {
            let (a, b) = (floats(a), floats(b));
            a.iter()
                .zip(&b)
                .map(|(x, y)| x.total_cmp(y))
                .find(|o| o.is_ne())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }
    let mut rows = rows.to_vec();
    rows.sort_by(compare);
    rows
}

/// `Err` describes the first difference.
pub fn compare(ours: &[Row], theirs: &[Row], order: &Order) -> std::result::Result<(), String> {
    if ours.len() != theirs.len() {
        return Err(format!(
            "{} rows here, {} in DuckDB",
            ours.len(),
            theirs.len()
        ));
    }
    let key = |r: &Row| -> Row { order.keys.iter().map(|&k| r[k].clone()).collect() };
    for (i, (a, b)) in ours.iter().zip(theirs).enumerate() {
        if !same_row(&key(a), &key(b)) {
            return Err(format!(
                "sort keys of row {i} differ: {:?} here, {:?} in DuckDB",
                key(a),
                key(b)
            ));
        }
    }
    // Rows can tie where a limit or an offset cuts. Either engine may then keep
    // any of them, so those rows are judged by their sort key alone.
    let cut_at = [
        theirs.last().filter(|_| order.limited),
        theirs.first().filter(|_| order.skipped),
    ];
    let settled = |rows: &[Row]| -> Vec<Row> {
        rows.iter()
            .filter(|r| {
                let cut = |edge: &&Row| same_row(&key(r), &key(edge));
                !cut_at.iter().flatten().any(cut)
            })
            .cloned()
            .collect()
    };
    let (ours, theirs) = (settled(ours), settled(theirs));
    for (a, b) in sorted(&ours).iter().zip(&sorted(&theirs)) {
        if !same_row(a, b) {
            return Err(format!("{a:?} here, {b:?} in DuckDB"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, other: &str) -> Row {
        vec![Cell::Exact(key.into()), Cell::Exact(other.into())]
    }

    #[test]
    fn row_order_matters_only_for_sort_keys() {
        let a = [row("1", "x"), row("1", "y"), row("2", "z")];
        let b = [row("1", "y"), row("1", "x"), row("2", "z")];
        let by_key = Order {
            keys: vec![0],
            ..Order::default()
        };
        assert!(compare(&a, &b, &Order::default()).is_ok());
        assert!(compare(&a, &b, &by_key).is_ok());
        let c = [row("2", "z"), row("1", "x"), row("1", "y")];
        assert!(compare(&a, &c, &Order::default()).is_ok());
        assert!(compare(&a, &c, &by_key).is_err());
    }

    #[test]
    fn ties_at_a_limit_may_differ_but_other_rows_may_not() {
        let limited = Order {
            keys: vec![0],
            limited: true,
            skipped: false,
        };
        let a = [row("1", "x"), row("2", "y")];
        assert!(compare(&a, &[row("1", "x"), row("2", "other")], &limited).is_ok());
        assert!(compare(&a, &[row("1", "other"), row("2", "y")], &limited).is_err());
    }

    #[test]
    fn ties_at_an_offset_may_differ() {
        let skipped = Order {
            keys: vec![0],
            limited: true,
            skipped: true,
        };
        let a = [row("1", "x"), row("2", "y"), row("3", "z")];
        let b = [row("1", "other"), row("2", "y"), row("3", "z")];
        assert!(compare(&a, &b, &skipped).is_ok());
        let c = [row("1", "x"), row("2", "other"), row("3", "z")];
        assert!(compare(&a, &c, &skipped).is_err());
    }

    #[test]
    fn decimals_are_exact_and_doubles_have_a_tolerance() {
        let exact = |s: &str| vec![vec![Cell::Exact(s.into())]];
        assert!(compare(&exact("1.50"), &exact("1.5"), &Order::default()).is_err());
        let float = |v: f64| vec![vec![Cell::Float(v)]];
        assert!(compare(&float(1.0), &float(1.0 + 1e-10), &Order::default()).is_ok());
        assert!(compare(&float(1.0), &float(1.0 + 1e-8), &Order::default()).is_err());
        assert!(compare(&float(f64::NAN), &float(f64::NAN), &Order::default()).is_ok());
    }
}
