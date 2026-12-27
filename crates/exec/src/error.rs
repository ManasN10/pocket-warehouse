use arrow::error::ArrowError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Expr(#[from] pw_expr::Error),
    #[error("{0}")]
    Arrow(#[from] ArrowError),
    #[error("cannot read {file}, row group {row_group}: {message}")]
    Read {
        file: String,
        row_group: usize,
        message: String,
    },
    #[error(
        "out of memory: {operator} needs {needed_mb} MB and the limit is {limit_mb} MB. \
         Raise --memory-limit-mb, or read less data"
    )]
    Memory {
        operator: &'static str,
        needed_mb: usize,
        limit_mb: usize,
    },
    #[error("too many rows: {0}")]
    TooManyRows(String),
    /// Another worker failed first. Its error is the one to report.
    #[error("the query was stopped")]
    Cancelled,
    #[error("internal error: {0}")]
    Internal(String),
}
