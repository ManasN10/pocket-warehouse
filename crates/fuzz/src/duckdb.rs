//! Runs the DuckDB command line, which is the answer key.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::Result;
use crate::compare::NULL;

/// `$DUCKDB`, or the copy that `make setup` installs, or one on the path.
pub fn binary() -> PathBuf {
    if let Some(path) = std::env::var_os("DUCKDB") {
        return path.into();
    }
    let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tools/bin/duckdb");
    if local.exists() {
        local
    } else {
        "duckdb".into()
    }
}

pub fn version() -> Result<String> {
    let output = command().arg("--version").output()?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn command() -> Command {
    let mut command = Command::new(binary());
    // DuckDB changes its output format when it thinks a program is driving it.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.contains("AGENT") || text.ends_with("CODE") {
            command.env_remove(&name);
        }
    }
    command
}

/// Runs a script and returns what it wrote to standard output and to standard error.
pub fn script(text: &str) -> Result<(String, String)> {
    let mut child = command()
        .args(["-init", "/dev/null", "-batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "cannot run DuckDB ({}): {e}. Run `make setup`",
                binary().display()
            )
        })?;
    let mut input = child.stdin.take().ok_or("DuckDB has no input")?;
    let output = std::thread::scope(|s| {
        s.spawn(move || {
            // A failed write shows up as missing answers below.
            let _ = input.write_all(text.as_bytes());
        });
        child.wait_with_output()
    })?;
    Ok((
        String::from_utf8(output.stdout)?,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// SQL that makes each Parquet file of a folder a view.
pub fn views(dir: &Path) -> Result<String> {
    let mut sql = String::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "parquet") {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("bad file name")?;
            sql += &format!("CREATE VIEW \"{name}\" AS FROM '{}';\n", path.display());
        }
    }
    Ok(sql)
}

/// Answers several queries in one process. An answer is CSV text, or `None` when
/// DuckDB reported an error.
///
/// Each answer is stored in a table before it is printed. DuckDB can print the
/// header first and fail later, which would look like an answer with no rows.
pub fn answers(setup: &str, queries: &[String]) -> Result<Vec<Option<String>>> {
    let mut text = format!("{setup}\n.mode csv\n.headers on\n.nullvalue {NULL}\n");
    for (i, query) in queries.iter().enumerate() {
        let query = query.trim().trim_end_matches(';');
        text += &format!(
            "DROP TABLE IF EXISTS answer;\nCREATE TEMP TABLE answer AS {query};\n\
             .print <<<{i}>>>\nFROM answer;\n"
        );
    }
    text += ".print <<<end>>>\n";
    let (out, err) = script(&text)?;
    if !out.contains("<<<end>>>") {
        return Err(format!("DuckDB stopped early: {err}").into());
    }
    let mut answers = Vec::new();
    for i in 0..queries.len() {
        let start = format!("<<<{i}>>>");
        let from = out.find(&start).ok_or("DuckDB skipped a query")? + start.len();
        let to = from + out[from..].find("<<<").ok_or("DuckDB skipped a query")?;
        let answer = out[from..to].trim_start_matches(['\r', '\n']);
        answers.push((!answer.is_empty()).then(|| answer.replace("\r\n", "\n")));
    }
    Ok(answers)
}
