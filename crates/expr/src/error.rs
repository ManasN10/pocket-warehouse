use arrow::error::ArrowError;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The query mixes types in a way SQL does not allow.
    #[error("type error: {0}")]
    Type(String),
    /// A value did not fit in its type.
    #[error("overflow: {0}")]
    Overflow(String),
    #[error("{0}")]
    Arrow(ArrowError),
}

impl From<ArrowError> for Error {
    fn from(e: ArrowError) -> Self {
        match e {
            ArrowError::ArithmeticOverflow(m) => Error::Overflow(m),
            other => Error::Arrow(other),
        }
    }
}
