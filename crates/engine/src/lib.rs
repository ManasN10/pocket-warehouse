//! Ties the layers together: a [`Session`] holds tables and settings, and runs SQL.

use std::path::Path;
use std::time::{Duration, Instant};

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use pw_catalog::Catalog;
use pw_planner::{Mode, Statement};

pub use arrow;
pub use pw_catalog::Table;
pub use pw_exec::Profile;
pub use pw_planner::LogicalPlan;

mod report;

pub use report::render_profile;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Plan(#[from] pw_planner::Error),
    #[error("{0}")]
    Catalog(#[from] pw_catalog::Error),
    #[error("{0}")]
    Exec(#[from] pw_exec::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct Settings {
    pub threads: usize,
    pub batch_size: usize,
    pub memory_limit: usize,
    /// Names of optimizer rules to switch off.
    pub disabled_rules: Vec<String>,
}

impl Default for Settings {
    /// All cores, batches of 8,192 rows and 80% of the computer's memory.
    fn default() -> Self {
        Settings {
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            batch_size: 8192,
            memory_limit: physical_memory().unwrap_or(8 << 30) / 10 * 8,
            disabled_rules: vec![],
        }
    }
}

/// Bytes of memory in this computer, where Linux or macOS can tell.
fn physical_memory() -> Option<usize> {
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kb: usize = line.split_whitespace().nth(1)?.parse().ok()?;
        return Some(kb * 1024);
    }
    let output = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

/// Names of the optimizer rules, in the order they run.
pub fn rule_names() -> Vec<String> {
    pw_planner::default_rules()
        .iter()
        .map(|r| r.name().to_owned())
        .collect()
}

/// The answer to one statement.
#[derive(Debug)]
pub enum Response {
    Rows(QueryResult),
    /// `EXPLAIN`.
    Plan(LogicalPlan),
    /// `EXPLAIN ANALYZE`. The rows were computed, and are here for tests.
    Analysis(QueryResult),
}

#[derive(Debug)]
pub struct QueryResult {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    pub plan: LogicalPlan,
    pub profile: Profile,
    /// Binding and optimizing.
    pub planning: Duration,
    /// Everything from binding to the last row, measured on its own clock.
    pub total: Duration,
}

impl QueryResult {
    pub fn rows(&self) -> usize {
        self.batches.iter().map(RecordBatch::num_rows).sum()
    }
}

#[derive(Debug, Default)]
pub struct Session {
    catalog: Catalog,
    pub settings: Settings,
}

impl Session {
    pub fn new(settings: Settings) -> Self {
        Session {
            catalog: Catalog::new(),
            settings,
        }
    }

    /// Adds every Parquet file in a folder as a table. Returns how many.
    pub fn register_dir(&mut self, dir: &Path) -> Result<usize> {
        Ok(self.catalog.register_dir(dir)?)
    }

    pub fn register(&mut self, name: &str, path: &Path) -> Result<()> {
        self.catalog.register(Table::open(name, path)?);
        Ok(())
    }

    pub fn tables(&self) -> impl Iterator<Item = &Table> {
        self.catalog.tables().map(AsRef::as_ref)
    }

    /// Runs one or more statements, stopping at the first error.
    pub fn run(&self, sql: &str) -> Result<Vec<Response>> {
        pw_planner::parse(sql)?
            .iter()
            .map(|s| self.run_statement(s))
            .collect()
    }

    /// Runs a single `SELECT`.
    pub fn query(&self, sql: &str) -> Result<QueryResult> {
        match self.run(sql)?.pop() {
            Some(Response::Rows(r) | Response::Analysis(r)) => Ok(r),
            _ => Err(pw_planner::Error::Bind("expected a SELECT".into()).into()),
        }
    }

    fn run_statement(&self, statement: &Statement) -> Result<Response> {
        let start = Instant::now();
        let plan = pw_planner::bind(&statement.query, &self.catalog)?;
        let plan = pw_planner::optimize(plan, &self.catalog, &self.settings.disabled_rules)?;
        if statement.mode == Mode::Explain {
            return Ok(Response::Plan(plan));
        }
        let planning = start.elapsed();
        let options = pw_exec::Options {
            threads: self.settings.threads,
            batch_size: self.settings.batch_size,
            memory_limit: self.settings.memory_limit,
        };
        let output = pw_exec::execute(&plan, &options)?;
        let result = QueryResult {
            total: start.elapsed(),
            schema: output.schema,
            batches: output.batches,
            profile: output.profile,
            planning,
            plan,
        };
        Ok(match statement.mode {
            Mode::ExplainAnalyze => Response::Analysis(result),
            _ => Response::Rows(result),
        })
    }
}
