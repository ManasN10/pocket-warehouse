//! Checks the engine against DuckDB: fixed queries, random queries and timings.

pub mod compare;
pub mod duckdb;
pub mod generate;
pub mod shrink;
pub mod tables;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
