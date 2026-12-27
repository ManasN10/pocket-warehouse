//! Times the six TPC-H queries here and in DuckDB, and with each optimizer rule off.
//! Every run is written to a JSON file, which `bench/report.py` turns into tables.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use clap::Parser;
use pw_engine::{Session, Settings, rule_names};
use pw_fuzz::{Result, duckdb};
use serde_json::{Value, json};

const QUERIES: [&str; 6] = ["q1", "q3", "q5", "q6", "q10", "q12"];

#[derive(Parser)]
struct Args {
    #[arg(long)]
    data: PathBuf,
    #[arg(long, default_value = "bench/tpch")]
    queries: PathBuf,
    /// Runs of each combination that count. One more runs first and does not.
    #[arg(long, default_value_t = 10)]
    runs: usize,
    /// Also time each optimizer rule switched off.
    #[arg(long)]
    rules: bool,
    /// Also time runs that start with nothing in the file cache. Linux only.
    #[arg(long)]
    cold: bool,
    /// Only these queries.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Skip DuckDB.
    #[arg(long)]
    no_duckdb: bool,
    #[arg(long)]
    out: PathBuf,
}

/// Asks Linux to forget the cached pages of every file in a folder.
fn evict(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let status = Command::new("dd")
            .arg(format!("if={}", entry?.path().display()))
            .args(["iflag=nocache", "count=0"])
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err("cannot clear the file cache with dd".into());
        }
    }
    Ok(())
}

struct Bench<'a> {
    args: &'a Args,
    session: Session,
    results: Vec<Value>,
}

impl Bench<'_> {
    fn record(
        &mut self,
        engine: &str,
        query: &str,
        config: &str,
        threads: usize,
        cold: bool,
        ms: &[f64],
    ) {
        let mut sorted = ms.to_vec();
        sorted.sort_by(f64::total_cmp);
        let middle = sorted.len() / 2;
        let median = if sorted.len() % 2 == 1 {
            sorted[middle]
        } else {
            f64::midpoint(sorted[middle - 1], sorted[middle])
        };
        let cache = if cold { "cold" } else { "warm" };
        eprintln!(
            "{engine:<7} {query:<4} {config:<28} {threads} thread(s) {cache} {median:9.1} ms"
        );
        self.results.push(json!({
            "engine": engine, "query": query, "config": config, "threads": threads,
            "cache": cache, "median_ms": median, "min_ms": sorted[0],
            "max_ms": sorted[sorted.len() - 1], "runs_ms": ms,
        }));
    }

    fn ours(
        &mut self,
        query: &str,
        sql: &str,
        disabled: &[String],
        threads: usize,
        cold: bool,
    ) -> Result<()> {
        self.session.settings = Settings {
            threads,
            disabled_rules: disabled.to_vec(),
            ..Settings::default()
        };
        let mut ms = Vec::new();
        for run in 0..=self.args.runs {
            if cold {
                evict(&self.args.data)?;
            }
            let result = self.session.query(sql)?;
            if run > 0 {
                ms.push(result.total.as_secs_f64() * 1e3);
            }
        }
        let config = match disabled {
            [] => "all rules".to_owned(),
            rules => format!("without {}", rules.join(", ")),
        };
        self.record("ours", query, &config, threads, cold, &ms);
        Ok(())
    }

    fn duckdb(&mut self, query: &str, sql: &str, threads: usize, cold: bool) -> Result<()> {
        let sql = sql.trim().trim_end_matches(';');
        // Our session reads each file's footer once, so let DuckDB keep it too.
        let setup = format!(
            "{}SET threads = {threads};\nSET parquet_metadata_cache = true;\n",
            duckdb::views(&self.args.data)?
        );
        let once = format!("{sql};\n");
        let mut ms = Vec::new();
        if cold {
            for _ in 0..self.args.runs {
                evict(&self.args.data)?;
                ms.extend(timings(&format!("{setup}.timer on\n{once}"))?);
            }
        } else {
            let script = format!("{setup}{once}.timer on\n{}", once.repeat(self.args.runs));
            ms = timings(&script)?;
        }
        if ms.len() != self.args.runs {
            return Err(
                format!("DuckDB reported {} times, not {}", ms.len(), self.args.runs).into(),
            );
        }
        self.record("duckdb", query, "default", threads, cold, &ms);
        Ok(())
    }
}

/// Reads `Run Time (s): real 0.012 ...` lines.
fn timings(script: &str) -> Result<Vec<f64>> {
    let (out, err) = duckdb::script(script)?;
    out.lines()
        .chain(err.lines())
        .filter_map(|l| l.split("real ").nth(1).filter(|_| l.contains("Run Time")))
        .map(|rest| {
            let seconds: f64 = rest.split_whitespace().next().ok_or("no time")?.parse()?;
            Ok(seconds * 1e3)
        })
        .collect()
}

fn run(args: &Args) -> Result<()> {
    let start = Instant::now();
    let mut session = Session::new(Settings::default());
    session.register_dir(&args.data)?;
    let cores = session.settings.threads;
    let mut bench = Bench {
        args,
        session,
        results: vec![],
    };
    for query in QUERIES {
        if !args.only.is_empty() && !args.only.iter().any(|q| q == query) {
            continue;
        }
        let sql = std::fs::read_to_string(args.queries.join(format!("{query}.sql")))?;
        for threads in [1, cores] {
            bench.ours(query, &sql, &[], threads, false)?;
            if !args.no_duckdb {
                bench.duckdb(query, &sql, threads, false)?;
            }
            if args.rules {
                for rule in rule_names() {
                    bench.ours(query, &sql, &[rule], threads, false)?;
                }
            }
            if args.cold {
                bench.ours(query, &sql, &[], threads, true)?;
                if !args.no_duckdb {
                    bench.duckdb(query, &sql, threads, true)?;
                }
            }
        }
    }
    let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let cpu = cpu
        .lines()
        .find_map(|l| l.strip_prefix("model name"))
        .map_or("unknown", |l| l.trim_start_matches([' ', '\t', ':']));
    let rust = Command::new("rustc").arg("--version").output()?;
    let report = json!({
        "data": args.data, "runs": args.runs, "cpu": cpu, "cores": cores,
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "duckdb": duckdb::version()?, "rust": String::from_utf8(rust.stdout)?.trim(),
        "seconds": start.elapsed().as_secs(), "results": bench.results,
    });
    std::fs::write(&args.out, serde_json::to_string_pretty(&report)? + "\n")?;
    Ok(())
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}
