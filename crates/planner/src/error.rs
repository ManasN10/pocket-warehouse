use std::fmt::Display;

use sqlparser::ast::Spanned;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Parse(String),
    /// Valid SQL that this engine does not run.
    #[error("not supported: {what}{position}: {clause}")]
    Unsupported {
        what: String,
        position: String,
        clause: String,
    },
    /// A name or type that does not make sense for these tables.
    #[error("{0}")]
    Bind(String),
    #[error("{0}")]
    Expr(#[from] pw_expr::Error),
    #[error("{0}")]
    Catalog(#[from] pw_catalog::Error),
}

pub(crate) fn position(node: &impl Spanned) -> String {
    let start = node.span().start;
    if start.line == 0 {
        String::new()
    } else {
        format!(" at line {}, column {}", start.line, start.column)
    }
}

pub(crate) fn unsupported(what: &str, node: &(impl Display + Spanned)) -> Error {
    Error::Unsupported {
        what: what.into(),
        position: position(node),
        clause: node.to_string(),
    }
}
