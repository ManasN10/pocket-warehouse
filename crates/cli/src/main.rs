//! `pw`: runs SQL on Parquet files, from the command line or a prompt.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use pw_engine::arrow::csv::WriterBuilder;
use pw_engine::arrow::util::pretty::pretty_format_batches_with_schema;
use pw_engine::{QueryResult, Response, Session, Settings, render_profile, rule_names};

/// Rows printed as a table before the rest are left out.
const MAX_ROWS: usize = 100;

/// Pocket Warehouse: a small analytical database for Parquet files.
#[derive(Parser)]
#[command(name = "pw", version)]
struct Args {
    /// SQL to run. Without this or --file, a prompt opens.
    #[arg(short, long)]
    command: Option<String>,
    /// File of SQL to run.
    #[arg(short, long, conflicts_with = "command")]
    file: Option<PathBuf>,
    /// Folder whose .parquet files become tables.
    #[arg(short, long, env = "PW_DATA")]
    data: Option<PathBuf>,
    /// Worker threads. Defaults to all cores.
    #[arg(short, long, env = "PW_THREADS")]
    threads: Option<usize>,
    /// Rows per batch.
    #[arg(long, env = "PW_BATCH_SIZE")]
    batch_size: Option<usize>,
    /// Most memory for joins, groups and sorts. Defaults to 80% of this computer's.
    #[arg(long)]
    memory_limit_mb: Option<usize>,
    /// Optimizer rule to switch off. Repeat for more than one.
    #[arg(long = "disable-rule", value_name = "RULE")]
    disable_rules: Vec<String>,
    #[arg(long, value_enum, default_value = "table")]
    format: Format,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Table,
    Csv,
}

type Failure = Box<dyn std::error::Error>;

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), Failure> {
    let defaults = Settings::default();
    let settings = Settings {
        threads: args.threads.unwrap_or(defaults.threads),
        batch_size: args.batch_size.unwrap_or(defaults.batch_size),
        memory_limit: args
            .memory_limit_mb
            .map_or(defaults.memory_limit, |m| m << 20),
        disabled_rules: args.disable_rules.clone(),
    };
    let mut session = Session::new(settings);
    if let Some(dir) = &args.data {
        session.register_dir(dir)?;
    }
    if let Some(sql) = &args.command {
        return execute(&session, sql, args.format);
    }
    if let Some(path) = &args.file {
        let sql = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return execute(&session, &sql, args.format);
    }
    prompt(&session, args.format)
}

fn execute(session: &Session, sql: &str, format: Format) -> Result<(), Failure> {
    for response in session.run(sql)? {
        match response {
            Response::Plan(plan) => print!("{plan}"),
            Response::Analysis(result) => print!("{}", render_profile(&result)),
            Response::Rows(result) => print_rows(&result, format)?,
        }
    }
    Ok(())
}

fn print_rows(result: &QueryResult, format: Format) -> Result<(), Failure> {
    match format {
        Format::Csv => {
            let mut writer = WriterBuilder::new()
                .with_header(true)
                .with_null("NULL".into())
                .build(std::io::stdout().lock());
            if result.batches.is_empty() {
                let empty = pw_engine::arrow::array::RecordBatch::new_empty(result.schema.clone());
                writer.write(&empty)?;
            }
            for batch in &result.batches {
                writer.write(batch)?;
            }
        }
        Format::Table => {
            let mut left = MAX_ROWS;
            let mut shown = Vec::new();
            for batch in &result.batches {
                let count = left.min(batch.num_rows());
                shown.push(batch.slice(0, count));
                left -= count;
            }
            println!(
                "{}",
                pretty_format_batches_with_schema(result.schema.clone(), &shown)?
            );
            let rows = result.rows();
            let note = if rows > MAX_ROWS {
                format!(", first {MAX_ROWS} shown")
            } else {
                String::new()
            };
            println!(
                "{rows} row(s){note} in {:.1} ms",
                result.total.as_secs_f64() * 1e3
            );
        }
    }
    Ok(())
}

const HELP: &str = "\
End a statement with ; to run it. EXPLAIN shows its plan, EXPLAIN ANALYZE its times.
  .tables   list tables and columns
  .rules    list optimizer rules
  .help     show this
  .quit     leave";

fn prompt(session: &Session, format: Format) -> Result<(), Failure> {
    let interactive = std::io::stdin().is_terminal();
    let show = |text: &str| {
        if interactive {
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
    };
    if interactive {
        println!(
            "Pocket Warehouse {}. Type .help for help.",
            env!("CARGO_PKG_VERSION")
        );
    }
    show("pw> ");
    let mut sql = String::new();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        match line.trim() {
            ".quit" | ".exit" if sql.is_empty() => return Ok(()),
            ".help" if sql.is_empty() => println!("{HELP}"),
            ".rules" if sql.is_empty() => println!("{}", rule_names().join("\n")),
            ".tables" if sql.is_empty() => {
                for table in session.tables() {
                    println!("{} ({} rows)", table.name, table.rows());
                    for field in table.schema.fields() {
                        println!("  {} {}", field.name(), field.data_type());
                    }
                }
            }
            _ => {
                sql += &line;
                sql.push('\n');
            }
        }
        if sql.trim().is_empty() {
            sql.clear();
        } else if line.trim_end().ends_with(';') {
            if let Err(e) = execute(session, &sql, format) {
                eprintln!("Error: {e}");
            }
            sql.clear();
        }
        show(if sql.is_empty() { "pw> " } else { "  > " });
    }
    if sql.trim().is_empty() {
        Ok(())
    } else {
        execute(session, &sql, format)
    }
}
