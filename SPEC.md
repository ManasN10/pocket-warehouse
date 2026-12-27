# Pocket Warehouse: spec

> The core of an analytical database in Rust: reads Parquet, plans SQL, and runs it a batch at a time.

**Project 14 of 30** · Systems · Repo: `pocket-warehouse` · Spec version 3, December 27, 2026

This file is the single source of truth for what to build and what "done" means. How it's built is in `ARCHITECTURE.md`.

## 1. Overview

DuckDB and Snowflake feel like magic. Under the hood they read only the columns they need, work on thousands of values at once, and skip data that can't match. This project builds that core from scratch, checks every answer against DuckDB, and explains the remaining speed gap with evidence.

**The question:** which design choices make analytical queries fast, and how much is each worth?

**Output:** a working engine that runs six TPC-H queries exactly, with a measured gain for each optimization.

**Audience:** database, data platform and systems recruiters.

## 2. Goals

- **G1.** Run real SQL on real Parquet files, end to end.
- **G2.** Return exactly the same answers as DuckDB on six TPC-H queries.
- **G3.** Turn each optimization on and off, so every gain has a number.
- **G4.** Explain the largest remaining gap with a profile.
- **G5.** Keep the code readable: one crate per layer.

## 3. Non-goals

- Writes, transactions, indexes or a server.
- The full SQL standard. Unsupported syntax gets a clear error.
- Spilling to disk.
- Beating DuckDB.
- Using DataFusion or any other query engine.

## 4. Deliverables

1. Command-line engine with a REPL and `EXPLAIN ANALYZE`.
2. Correctness suite and a random query generator.
3. Benchmark report: each rule on and off, one thread and all threads, cold and warm.
4. Flamegraph-backed explanation of the biggest gap.

## 5. Acceptance criteria

The project is done when every row is true, with evidence in `docs/RESULTS.md`. Thresholds are targets to test against, not results. If one is missed, publish the measured value and the reason.

| ID | Must be true | How it is checked | Type |
|---|---|---|---|
| AC1 | TPC-H queries 1, 3, 5, 6, 10 and 12 match DuckDB exactly at scale factors 1 and 10 | `make tpch-check` | Build |
| AC2 | 5,000 random small queries match DuckDB | `make fuzz`, with the seed printed for any failure | Build |
| AC3 | Each optimizer rule has a measured effect | Benchmark table, 10 runs each, median and range | Build |
| AC4 | Results are identical with 1 thread and all threads | Same check, both settings | Build |
| AC5 | SQL null rules are correct for every operator | `sqllogictest` files | Build |
| AC6 | `EXPLAIN ANALYZE` times add up to within 5% of total query time | Test on six queries | Build |
| AC7 | The README explains the largest gap with DuckDB using a profile | Flamegraph and text | Build |

## 6. Build plan

**Build this as fast as quality allows.** There's no deadline and no padding. It's ready when the rows in section 5 are met, whether that takes 30 minutes or two days, and nothing in section 5 gets cut to save time.

| Part | Estimate |
|---|---|
| Building, including tests and fixes | 1.75 to 2.25 hours |
| Runs unattended | 1 to 2 hours: random queries and benchmarks |
| Owner's time | 10 minutes: reading the results |
| Ready to publish | Same day |

These are estimates made before building. They leave out pauses for usage limits. Building and unattended runs overlap. Actual times go in `docs/PLAN.md`.

**Fastest order:** get one query through every layer, then add operators one by one. Keep the random-query comparison running in the background from the first join onward.

| ID | Milestone | Work | Done when |
|---|---|---|---|
| M0 | End to end | `SELECT * FROM 'file.parquet' LIMIT 10`, through every layer | The first ten rows match DuckDB |
| M1 | Expressions | Filter, projection, three-valued logic, decimals | Null and decimal tests pass |
| M2 | Aggregation | Hash aggregate, sort, limit | Queries 1 and 6 match |
| M3 | Joins | Hash join, build side choice | Queries 3, 5, 10 and 12 match at scale 1 |
| M4 | Optimizer | Pushdown, column pruning, row-group skipping, `EXPLAIN ANALYZE` | AC1, AC3, AC5 and AC6 pass |
| M5 | Parallel | Threads by row group, fuzzing | AC2 and AC4 pass |
| M6 | Explain the gap | Profiles, report | AC7 passes |
| M7 | **Publish** | README, final check from a fresh clone, tag `v1.0.0` | Every Build row has evidence, `make release-check` passes, and the owner makes the repo public |

**M0 is a gate.** M0 must include a decimal column. If reading `DECIMAL(15,2)` and printing it exactly isn't working by the end, solve that before adding operators, since every TPC-H sum depends on it.

## 7. Rules for data and claims

- Results are "TPC-H derived". Official TPC-H results need an audit, so don't call them official.
- Compare with DuckDB at equal thread counts and on the same files.
- State hardware, versions and whether the file cache was warm.

## 8. Changes from the original plan

| Plan said | Now | Why |
|---|---|---|
| Six queries at both scales | Same, with a memory check first | Scale 10 needs several GB for joins without spilling |
| `cargo flamegraph` | Works on macOS and Linux; use a Linux VM for `perf` counters | Hardware counters aren't available to `perf` on macOS |
| Random query generator | Generates tables too, with nulls, duplicates and empty groups | Most engine bugs live in the data, not the SQL |

## 9. Decisions open to the owner

None blocking.

## 10. Later versions

The project is complete without these. Each can be added at any time, in any order. `ARCHITECTURE.md` section 13 shows where each kind of change goes.

| Feature | What it adds | Where it plugs in |
|---|---|---|
| More queries | The other TPC-H queries | New `.sql` files; may need new expressions |
| Bigger data | Spilling to disk | Memory tracker already exists |
| SQL features | Subqueries, window functions | Binder first, then a new operator |
| Browser demo | The engine compiled to WebAssembly | New crate that wraps `engine` |
