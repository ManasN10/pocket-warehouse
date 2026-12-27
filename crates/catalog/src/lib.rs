//! Tables: where their files are, their schemas and the statistics that Parquet
//! keeps for each row group.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, UInt64Array};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use parquet::arrow::arrow_reader::statistics::StatisticsConverter;
use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};
use pw_expr::{Scalar, is_supported};

pub type Result<T> = std::result::Result<T, Error>;

/// A file that cannot be used as a table.
#[derive(Debug)]
pub struct Error {
    pub path: PathBuf,
    pub message: String,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for Error {}

/// What Parquet recorded about one column in one row group.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnStats {
    /// `Null` when the file has no usable value.
    pub min: Scalar,
    pub max: Scalar,
    pub null_count: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RowGroupStats {
    pub rows: usize,
    /// Compressed bytes per column.
    pub bytes: Vec<u64>,
    pub columns: Vec<ColumnStats>,
}

#[derive(Debug)]
pub struct Table {
    pub name: String,
    pub path: PathBuf,
    pub schema: SchemaRef,
    pub row_groups: Vec<RowGroupStats>,
    pub metadata: ArrowReaderMetadata,
}

impl Table {
    pub fn open(name: impl Into<String>, path: &Path) -> Result<Self> {
        let fail = |message: String| Error {
            path: path.to_owned(),
            message,
        };
        let file = File::open(path).map_err(|e| fail(e.to_string()))?;
        // The schema that an Arrow writer embeds may name types this engine does
        // not have, such as dictionaries, for plain Parquet columns. Ignore it.
        let options = ArrowReaderOptions::new().with_skip_arrow_metadata(true);
        let found = ArrowReaderMetadata::load(&file, options)
            .map_err(|e| fail(format!("not a readable Parquet file: {e}")))?;
        let mut fields = Vec::new();
        for field in found.schema().fields() {
            let ty = match field.data_type() {
                DataType::Decimal32(p, s) | DataType::Decimal64(p, s) => {
                    DataType::Decimal128(*p, *s)
                }
                ty if is_supported(ty) => ty.clone(),
                other => {
                    return Err(fail(format!(
                        "column '{}' has type {other}, which is not supported",
                        field.name()
                    )));
                }
            };
            fields.push(Field::new(field.name(), ty, field.is_nullable()));
        }
        let schema = Arc::new(Schema::new(fields));
        let options = ArrowReaderOptions::new()
            .with_skip_arrow_metadata(true)
            .with_schema(Arc::clone(&schema));
        let metadata = ArrowReaderMetadata::try_new(Arc::clone(found.metadata()), options)
            .map_err(|e| fail(e.to_string()))?;
        let row_groups = read_statistics(&metadata, &schema);
        Ok(Table {
            name: name.into(),
            path: path.to_owned(),
            schema,
            row_groups,
            metadata,
        })
    }

    pub fn rows(&self) -> usize {
        self.row_groups.iter().map(|g| g.rows).sum()
    }
}

fn read_statistics(metadata: &ArrowReaderMetadata, schema: &Schema) -> Vec<RowGroupStats> {
    let file = metadata.metadata();
    let groups = file.row_groups();
    let mut result: Vec<RowGroupStats> = groups
        .iter()
        .map(|g| RowGroupStats {
            rows: g.num_rows() as usize,
            bytes: g
                .columns()
                .iter()
                .map(|c| c.compressed_size() as u64)
                .collect(),
            columns: Vec::with_capacity(schema.fields().len()),
        })
        .collect();
    for field in schema.fields() {
        // Statistics are optional. Anything missing becomes null, which the
        // optimizer reads as "keep this row group".
        let converter =
            StatisticsConverter::try_new(field.name(), schema, file.file_metadata().schema_descr())
                .ok();
        let mins: Option<ArrayRef> = converter
            .as_ref()
            .and_then(|c| c.row_group_mins(groups).ok());
        let maxes: Option<ArrayRef> = converter
            .as_ref()
            .and_then(|c| c.row_group_maxes(groups).ok());
        let nulls: Option<UInt64Array> = converter
            .as_ref()
            .and_then(|c| c.row_group_null_counts(groups).ok());
        for (i, group) in result.iter_mut().enumerate() {
            let value = |a: &Option<ArrayRef>| {
                a.as_ref()
                    .and_then(|a| Scalar::from_array(a.as_ref(), i).ok())
                    .unwrap_or(Scalar::Null)
            };
            group.columns.push(ColumnStats {
                min: value(&mins),
                max: value(&maxes),
                null_count: nulls.as_ref().filter(|n| n.is_valid(i)).map(|n| n.value(i)),
            });
        }
    }
    result
}

/// Every table a query can name.
#[derive(Debug, Default, Clone)]
pub struct Catalog {
    tables: BTreeMap<String, Arc<Table>>,
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, table: Table) {
        self.tables
            .insert(table.name.to_lowercase(), Arc::new(table));
    }

    /// Adds every `.parquet` file in a folder, named after the file.
    pub fn register_dir(&mut self, dir: &Path) -> Result<usize> {
        let fail = |e: std::io::Error| Error {
            path: dir.to_owned(),
            message: e.to_string(),
        };
        let mut added = 0;
        for entry in std::fs::read_dir(dir).map_err(fail)? {
            let path = entry.map_err(fail)?.path();
            if path.extension().is_some_and(|e| e == "parquet")
                && let Some(name) = path.file_stem().and_then(|s| s.to_str())
            {
                self.register(Table::open(name, &path)?);
                added += 1;
            }
        }
        Ok(added)
    }

    pub fn get(&self, name: &str) -> Option<Arc<Table>> {
        self.tables.get(&name.to_lowercase()).cloned()
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.tables.values()
    }
}
