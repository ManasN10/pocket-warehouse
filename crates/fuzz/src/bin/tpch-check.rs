//! Compares the six TPC-H queries with DuckDB, at one thread and at all threads,
//! and checks that the times of `EXPLAIN ANALYZE` add up.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pw_engine::{Session, Settings, rule_names};
use pw_fuzz::compare::{Order, compare, from_batches, from_csv};
use pw_fuzz::{Result, duckdb};

/// Each query with the output columns it sorts by, and whether it has a limit.
const QUERIES: [(&str, &[usize], bool); 6] = [
    ("q1", &[0, 1], false),
    ("q3", &[1, 2], true),
    ("q5", &[1], false),
    ("q6", &[], false),
    ("q10", &[2], true),
    ("q12", &[0], false),
];

/// The most that the parts of a profile may differ from the whole.
const TOLERANCE: f64 = 0.05;

#[derive(Parser)]
struct Args {
    /// Folder of TPC-H Parquet files.
    #[arg(long)]
    data: PathBuf,
    #[arg(long, default_value = "bench/tpch")]
    queries: PathBuf,
    /// Also run every query with each optimizer rule off. Slow above scale 0.1.
    #[arg(long)]
    rules: bool,
    /// Also check that operator times add up. Needs queries that take a few
    /// milliseconds, so scale 0.1 or more.
    #[arg(long)]
    times: bool,
    #[arg(long)]
    report: Option<PathBuf>,
}

fn run(args: &Args) -> Result<bool> {
    let base = Settings::default();
    let mut session = Session::new(base.clone());
    session.register_dir(&args.data)?;
    let mut configs = vec![
        (
            "1 thread".to_owned(),
            Settings {
                threads: 1,
                ..base.clone()
            },
        ),
        (format!("{} threads", base.threads), base.clone()),
    ];
    if args.rules {
        for rule in rule_names() {
            let disabled_rules = vec![rule.clone()];
            configs.push((
                format!("without {rule}"),
                Settings {
                    disabled_rules,
                    ..base.clone()
                },
            ));
        }
    }
    let views = duckdb::views(&args.data)?;
    let mut good = true;
    let mut report = Vec::new();
    for (name, keys, limited) in QUERIES {
        let sql = std::fs::read_to_string(args.queries.join(format!("{name}.sql")))?;
        let order = Order {
            keys: keys.to_vec(),
            limited,
            skipped: false,
        };
        let answer = duckdb::answers(&views, std::slice::from_ref(&sql))?;
        let answer = answer[0]
            .as_deref()
            .ok_or("DuckDB could not run the query")?;
        for (label, settings) in &configs {
            session.settings = settings.clone();
            let mut line = serde_json::json!({ "query": name, "config": label });
            let result = match session.query(&sql) {
                Ok(r) => r,
                Err(e) => {
                    println!("{name:>4}  {label:<28} FAILED: {e}");
                    line["error"] = e.to_string().into();
                    report.push(line);
                    good = false;
                    continue;
                }
            };
            let ours = from_batches(&result.batches)?;
            let theirs = from_csv(answer, &result.schema)?;
            let verdict = compare(&ours, &theirs, &order);
            let parts = (result.planning + result.profile.total()).as_secs_f64();
            let share = parts / result.total.as_secs_f64();
            line["rows"] = ours.len().into();
            line["match"] = verdict.is_ok().into();
            line["profile_share_of_total"] = share.into();
            line["ms"] = (result.total.as_secs_f64() * 1e3).into();
            line["peak_mb"] = (result.profile.peak_memory >> 20).into();
            let times_ok = !args.times || (share - 1.0).abs() <= TOLERANCE;
            good &= verdict.is_ok() && times_ok && !ours.is_empty();
            println!(
                "{name:>4}  {label:<28} {} {} rows, operator times add up to {:.1}%{}",
                match &verdict {
                    Ok(()) => "match".to_owned(),
                    Err(why) => format!("DIFFERENT: {why}"),
                },
                ours.len(),
                share * 100.0,
                if times_ok { "" } else { "  OUTSIDE 5%" },
            );
            report.push(line);
        }
    }
    if let Some(path) = &args.report {
        let report = serde_json::json!({
            "data": args.data, "duckdb": duckdb::version()?, "results": report,
        });
        std::fs::write(path, serde_json::to_string_pretty(&report)? + "\n")?;
    }
    Ok(good)
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}
