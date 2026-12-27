//! Turns SQL text into a logical plan and improves it.

mod binder;
mod error;
mod estimate;
mod plan;
pub mod rules;

pub use binder::bind;
pub use error::{Error, Result};
pub use estimate::estimated_rows;
pub use plan::{
    Aggregate, AggregateFunction, BuildSide, Join, LogicalPlan, Scan, SortKey, aggregate_type,
};
pub use rules::{OptimizerRule, default_rules, optimize};

use sqlparser::ast::Statement as SqlStatement;
use sqlparser::dialect::DuckDbDialect;
use sqlparser::parser::Parser;

/// What a statement asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Run,
    Explain,
    ExplainAnalyze,
}

/// A parsed statement, ready to bind.
#[derive(Debug, Clone)]
pub struct Statement {
    pub mode: Mode,
    pub query: Box<sqlparser::ast::Query>,
}

/// Parses SQL text that may hold several statements.
pub fn parse(sql: &str) -> Result<Vec<Statement>> {
    Parser::parse_sql(&DuckDbDialect {}, sql)
        .map_err(|e| Error::Parse(e.to_string()))?
        .into_iter()
        .map(|statement| match statement {
            SqlStatement::Query(query) => Ok(Statement {
                mode: Mode::Run,
                query,
            }),
            SqlStatement::Explain {
                analyze, statement, ..
            } => match *statement {
                SqlStatement::Query(query) => Ok(Statement {
                    mode: if analyze {
                        Mode::ExplainAnalyze
                    } else {
                        Mode::Explain
                    },
                    query,
                }),
                other => Err(error::unsupported("EXPLAIN of this statement", &other)),
            },
            other => Err(error::unsupported("this statement", &other)),
        })
        .collect()
}
