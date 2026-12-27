//! Compares random queries on random tables with DuckDB.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use clap::Parser;
use pw_engine::{Session, Settings, rule_names};
use pw_fuzz::compare::{Row, compare, from_batches, from_csv};
use pw_fuzz::generate::random_query;
use pw_fuzz::shrink::{Case, shrink};
use pw_fuzz::tables::random_table;
use pw_fuzz::{Result, duckdb};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

#[derive(Parser)]
struct Args {
    /// Queries to run.
    #[arg(short, default_value_t = 5000)]
    n: usize,
    /// First seed. Each seed makes one set of tables and the queries on them.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Queries for each set of tables.
    #[arg(long, default_value_t = 25)]
    per_seed: usize,
    /// Where the smallest form of a failing query is saved.
    #[arg(long, default_value = "tests/slt/fuzz")]
    save: PathBuf,
    /// Also write a JSON summary here.
    #[arg(long)]
    report: Option<PathBuf>,
}

/// Settings that must not change an answer.
fn variants(rng: &mut impl Rng) -> Vec<Settings> {
    let rules = rule_names();
    let off = |rng: &mut dyn rand::RngCore| {
        rules
            .iter()
            .filter(|_| rng.random_bool(0.4))
            .cloned()
            .collect::<Vec<_>>()
    };
    let base = Settings::default();
    vec![
        Settings {
            threads: 1,
            ..base.clone()
        },
        Settings {
            threads: base.threads.max(2),
            ..base.clone()
        },
        Settings {
            threads: rng.random_range(1..=8),
            batch_size: rng.random_range(1..200),
            disabled_rules: off(rng),
            ..base
        },
    ]
}

enum Verdict {
    Same,
    /// Both engines reported an error.
    BothFailed,
    Different(String),
}

fn judge(
    session: &mut Session,
    case: &Case,
    sql: &str,
    answer: Option<&str>,
    settings: &[Settings],
) -> Verdict {
    for s in settings {
        session.settings = s.clone();
        let label = format!(
            "threads={} batch={} off={:?}",
            s.threads, s.batch_size, s.disabled_rules
        );
        let ours = session.query(sql);
        let problem = match (ours, answer) {
            (Err(_), None) => return Verdict::BothFailed,
            (Err(e), Some(_)) => Some(format!("error here: {e}")),
            (Ok(_), None) => Some("DuckDB reported an error and this engine did not".into()),
            (Ok(r), Some(text)) => {
                let check = || -> Result<Option<String>> {
                    let ours: Vec<Row> = from_batches(&r.batches)?;
                    let theirs = from_csv(text, &r.schema)?;
                    Ok(compare(&ours, &theirs, &case.query.order()).err())
                };
                check().unwrap_or_else(|e| Some(e.to_string()))
            }
        };
        if let Some(problem) = problem {
            return Verdict::Different(format!("{label}: {problem}"));
        }
    }
    Verdict::Same
}

fn open(dir: &Path, case: &Case) -> Result<Session> {
    for table in &case.tables {
        table.write(dir)?;
    }
    let mut session = Session::new(Settings::default());
    session.register_dir(dir)?;
    Ok(session)
}

/// Runs one case from scratch, for the shrinker.
fn still_fails(case: &Case, settings: &[Settings]) -> bool {
    let run = || -> Result<bool> {
        let dir = tempfile::tempdir()?;
        let mut session = open(dir.path(), case)?;
        let sql = case.query.sql();
        let answers = duckdb::answers(&duckdb::views(dir.path())?, std::slice::from_ref(&sql))?;
        // A cut that DuckDB rejects made the query invalid, not smaller.
        let Some(answer) = answers[0].as_deref() else {
            return Ok(false);
        };
        let verdict = judge(&mut session, case, &sql, Some(answer), settings);
        Ok(matches!(verdict, Verdict::Different(_)))
    };
    run().unwrap_or(false)
}

/// Saves a case as a `.slt` file, with DuckDB's answer as the expected one.
fn save(case: &Case, name: &str, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut case = case.clone();
    let used: Vec<String> = case.query.from.iter().map(|(_, t)| t.clone()).collect();
    case.tables.retain(|t| used.contains(&t.name));
    for table in &mut case.tables {
        let file = format!("{name}_{}", table.name);
        for (_, t) in case.query.from.iter_mut().filter(|(_, t)| *t == table.name) {
            *t = format!("'{}'", dir.join(format!("{file}.parquet")).display());
        }
        table.name = file;
        table.write(dir)?;
    }
    let sql = case.query.sql();
    let answers = duckdb::answers("", std::slice::from_ref(&sql))?;
    let answer = answers[0].as_deref().unwrap_or_default();
    let mut rows = Vec::new();
    for record in csv::Reader::from_reader(answer.as_bytes()).records() {
        let cells: Vec<String> = record?
            .iter()
            .map(|c| match c {
                pw_fuzz::compare::NULL => "NULL".into(),
                "" => "(empty)".into(),
                c => c.to_owned(),
            })
            .collect();
        rows.push(cells.join(" "));
    }
    let columns = "?".repeat(case.query.select.len());
    let sort = if case.query.order.is_empty() {
        " rowsort"
    } else {
        ""
    };
    if !sort.is_empty() {
        rows.sort();
    }
    let path = dir.join(format!("{name}.slt"));
    let text = format!(
        "# Found by the fuzzer and shrunk. The expected rows are DuckDB's.\nquery {columns}{sort}\n{sql}\n----\n{}\n",
        rows.join("\n")
    );
    std::fs::write(&path, text)?;
    Ok(path)
}

#[derive(Default)]
struct Totals {
    queries: usize,
    same: usize,
    errors: usize,
    /// Queries whose answer has at least one row.
    returned_rows: usize,
    failures: Vec<String>,
}

/// Makes the tables and queries of one seed, and checks them.
fn run_seed(args: &Args, seed: u64, count: usize) -> Result<Totals> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let tables = ["t0", "t1", "t2"]
        .iter()
        .map(|n| random_table(n, &mut rng))
        .collect::<Result<Vec<_>>>()?;
    let names: Vec<(String, usize)> = tables
        .iter()
        .map(|t| (t.name.clone(), t.rows.num_rows()))
        .collect();
    let cases: Vec<Case> = (0..count)
        .map(|_| Case {
            query: random_query(&names, &mut rng),
            tables: tables.clone(),
        })
        .collect();
    let dir = tempfile::tempdir()?;
    let mut session = open(dir.path(), &cases[0])?;
    let sql: Vec<String> = cases.iter().map(|c| c.query.sql()).collect();
    let answers = duckdb::answers(&duckdb::views(dir.path())?, &sql)?;
    let mut totals = Totals::default();
    for (i, (case, answer)) in cases.iter().zip(&answers).enumerate() {
        let settings = variants(&mut rng);
        totals.queries += 1;
        totals.returned_rows += usize::from(answer.as_ref().is_some_and(|a| a.lines().count() > 1));
        match judge(&mut session, case, &sql[i], answer.as_deref(), &settings) {
            Verdict::Same => totals.same += 1,
            Verdict::BothFailed => totals.errors += 1,
            Verdict::Different(why) => {
                let small = shrink(case.clone(), &mut |c| still_fails(c, &settings));
                let saved = match save(&small, &format!("seed{seed}_{i}"), &args.save) {
                    Ok(path) => format!("saved {}", path.display()),
                    Err(e) => format!("not saved: {e}"),
                };
                println!(
                    "\nFAIL seed={seed} query={i}\n  {}\n  {why}\n  smallest: {}\n  {saved}",
                    sql[i],
                    small.query.sql()
                );
                totals.failures.push(format!("seed={seed} query={i}"));
            }
        }
    }
    Ok(totals)
}

fn run(args: &Args) -> Result<bool> {
    let start = Instant::now();
    let seeds = args.n.div_ceil(args.per_seed);
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let jobs = Settings::default().threads;
    let work = || -> Result<Vec<Totals>> {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, Relaxed);
            if i >= seeds || failed.load(Relaxed) >= 10 {
                return Ok(done);
            }
            let count = args.per_seed.min(args.n - i * args.per_seed);
            let totals = run_seed(args, args.seed + i as u64, count)?;
            failed.fetch_add(totals.failures.len(), Relaxed);
            done.push(totals);
        }
    };
    let results: Vec<Result<Vec<Totals>>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..jobs).map(|_| s.spawn(work)).collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("a check panicked".into())))
            .collect()
    });
    let mut all = Totals::default();
    for result in results {
        for t in result? {
            all.queries += t.queries;
            all.same += t.same;
            all.errors += t.errors;
            all.returned_rows += t.returned_rows;
            all.failures.extend(t.failures);
        }
    }
    let last_seed = args.seed + seeds as u64 - 1;
    println!(
        "{} random queries, seeds {} to {last_seed}: {} match DuckDB, {} fail in both, {} differ. \
         {} returned rows. {:.0} s",
        all.queries,
        args.seed,
        all.same,
        all.errors,
        all.failures.len(),
        all.returned_rows,
        start.elapsed().as_secs_f64()
    );
    if let Some(path) = &args.report {
        let report = serde_json::json!({
            "queries": all.queries, "first_seed": args.seed, "last_seed": last_seed,
            "match": all.same, "error_in_both": all.errors, "differ": all.failures,
            "returned_rows": all.returned_rows, "settings_per_query": 3,
            "duckdb": duckdb::version()?, "seconds": start.elapsed().as_secs(),
        });
        std::fs::write(path, serde_json::to_string_pretty(&report)? + "\n")?;
    }
    Ok(all.failures.is_empty() && all.queries == args.n)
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
