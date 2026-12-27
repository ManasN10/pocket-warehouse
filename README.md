# Pocket Warehouse

**Which design choices make analytical queries fast, and how much is each worth?** This is the core of an analytical database, built from scratch in Rust to find out. It reads Parquet files, plans SQL and runs it a batch at a time. Every answer is checked against DuckDB.

<!-- begin:answer -->
**Answer:** reading less matters most. On six TPC-H derived queries at scale 1, reading only the needed columns is worth 4.2x on average. Filtering early is worth 2.1x, and loading the smaller side of a join into memory 1.7x. Skipping blocks of rows does nothing when the file is in no useful order (1.0x), and is worth 5.5x on query 6 when it is sorted by date.
<!-- end:answer -->

<!-- begin:three-numbers -->
- **5,000 of 5,000** random queries give the same answer as DuckDB, along with 24 of 24 TPC-H derived checks at scales 1 and 10.
- **4.2x** faster on average from reading only the columns a query needs.
- **1.4x** DuckDB's time on average with 4 threads, from 1.0x to 2.9x. With one thread it is 2.0x.
<!-- end:three-numbers -->

```mermaid
flowchart LR
  SQL --> P[parser] --> B[binder] --> O[optimizer rules] --> E[operators, 8,192-row batches] --> R[result]
  PQ[(Parquet)] -- columns --> E
  PQ -. min and max of each block .-> O
```

## Run it

Needs Rust and Python 3. The first build takes a few minutes.

```sh
make setup
make demo
target/release/pw --data data/tpch/sf0.01
```

The last line opens a prompt. Put `EXPLAIN ANALYZE` before a query to see where its time goes, and start `pw` with `--disable-rule column_pruning` to see what a rule is worth. `make verify` runs every quick check.

## What each choice is worth

How many times longer each query takes with one rule switched off, at scale 1 with all threads:

<!-- begin:readme-table -->
| Query | All rules, ms | predicate pushdown | row group skipping | join build side | column pruning | DuckDB, ms |
|---|---:|---:|---:|---:|---:|---:|
| q1 | 170 | 0.9x | 1.0x | 0.8x | 2.1x | 59.5 |
| q3 | 52.6 | 3.2x | 1.0x | 3.4x | 6.8x | 54.0 |
| q5 | 75.5 | 2.4x | 0.9x | 6.0x | 5.9x | 63.0 |
| q6 | 29.5 | 1.0x | 1.0x | 1.1x | 6.3x | 29.0 |
| q10 | 112 | 4.8x | 1.0x | 1.5x | 3.1x | 98.5 |
| q12 | 74.4 | 2.6x | 0.9x | 0.9x | 3.5x | 38.5 |
<!-- end:readme-table -->

<!-- begin:machine -->
Measured on Intel(R) Xeon(R) Processor @ 2.30GHz, 4 cores of a shared cloud machine, Linux, rustc 1.101.0, DuckDB v2.0.1. Medians of 10 runs, with the files already in memory.
<!-- end:machine -->

These are "TPC-H derived" queries, not official TPC-H results, which need an audit. Ranges, one-thread runs, cold runs and scale 10 are in [docs/perf.md](docs/perf.md).

- **Column pruning** helps every query, because `lineitem` has 16 columns and no query needs more than seven.
- **Pushing filters down** pays off when there is a join. A row dropped in the scan never reaches the hash table. On queries over one table the filter runs right after the scan anyway.
- **Build side** matters when the two sides differ a lot in size. It does nothing for queries 1 and 6, which have no join.
- **Row-group skipping** needs data in a helpful order. TPC-H writes rows in random date order, so every block spans every date.

## Where DuckDB is still ahead

<!-- begin:gap -->
Query 1 is the largest gap: 3.3x DuckDB's time on one thread. It puts six million rows into four groups, and **40% of the time goes to finding each row's group**, about 201 ms. DuckDB does all of its grouping, sums included, in 62 ms.
<!-- end:gap -->

This engine copies the two text columns out of Parquet, turns them into a byte string for each row, then hashes and compares that string six million times. The columns hold only three and two distinct values, and Parquet already stores them as small dictionary numbers. Grouping on those numbers would skip nearly all of that work. The [flamegraph](docs/results/q1-flamegraph.svg) and the breakdown are in [docs/perf.md](docs/perf.md).

## How sure is this?

- Six TPC-H derived queries match at scales 1 and 10, with one thread and with all of them. Decimals must match to the last digit. Averages are doubles in both engines and must agree to nine digits.
- Random queries run on random tables full of nulls, duplicates, skew and empty files. Each runs three times, with different threads, batch sizes and rules switched off.
- Files of hand-written cases cover the SQL rules for nulls and decimals. DuckDB runs them too, to check the files themselves.
- **Limits:** inner joins only, no subqueries, window functions or `DISTINCT`, and no spilling to disk. Unsupported SQL gets an error that names the clause and its position. Speeds come from one shared cloud machine, so small differences mean little.

## What went wrong

- **Two kinds of NaN.** `0.0 / 0.0` gives a NaN with its sign bit set, and it sorted below every number, not above. The fuzzer found it, shrank it to one line of SQL, and that line is now a test.
- **A blank line that was a row.** The checker reported missing rows, but a row holding one empty string is a blank line in CSV, and the reader skipped it.
- **An error that looked like an answer.** DuckDB can print column names and then fail, which read as "no rows".

All of them, with the tests that catch them now, are in [docs/INCIDENTS.md](docs/INCIDENTS.md).

## What could come next

- The other TPC-H queries
- Spilling to disk for data larger than memory
- Subqueries and window functions
- The engine in a browser, as WebAssembly
- Grouping on dictionary numbers, which the profile points to

## Sources

- [TPC-H](https://www.tpc.org/tpch/) tables, generated by [DuckDB](https://duckdb.org)'s `tpch` extension
- [Apache Arrow and Parquet for Rust](https://github.com/apache/arrow-rs) for the memory format and file reading, and [sqlparser](https://github.com/apache/datafusion-sqlparser-rs) for parsing. The planner, optimizer and operators are this project's own

How it is built is in [ARCHITECTURE.md](ARCHITECTURE.md), and what it had to meet is in [SPEC.md](SPEC.md) and [docs/RESULTS.md](docs/RESULTS.md).

## AI assistance

Built with help from Claude (Anthropic) via Claude Code; I reviewed, tested and verified the code and results.
