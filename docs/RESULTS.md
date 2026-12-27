# Results

Every number is filled in by `bench/report.py` from the files in `docs/results/`.

<!-- begin:acceptance -->
| ID | Result | Evidence | Command |
|---|---|---|---|
| AC1 | **Pass.** 24 of 24 checks match at scales 1 and 10 | `results/tpch-sf1.json`, `results/tpch-sf10.json` | `make tpch-check SF=1`, `make tpch-check SF=10` |
| AC2 | **Pass.** 5,000 of 5,000 random queries match, seeds 1 to 200. 2,279 of them return rows. Each runs with 3 settings | `results/fuzz.json` | `make fuzz` |
| AC3 | **Pass.** Four rules, six queries, 10 runs each, median and range | `perf.md`, `results/bench-*.json` | `make bench` |
| AC4 | **Pass.** Every AC1 and AC2 check runs with 1 thread and with 4 | Same files | Same commands |
| AC5 | **Pass.** The expected rows were written from the SQL rules and hold in both engines | `tests/slt/*.slt` | `cargo test --release -p pw-fuzz --test slt` |
| AC6 | **Pass.** Operator times add up to between 97.9% and 100.0% of the total at scales 1 and 10 | `results/tpch-sf*.json` | Same as AC1 |
| AC7 | **Pass.** The README and `perf.md` explain query 1 from a profile | `results/q1-flamegraph.svg`, `results/q1-profile.json` | `make profile` |
<!-- end:acceptance -->

<!-- begin:results-notes -->
- Engine code measured: commit 6eb0f28 2026-12-27.
- Computer: Intel(R) Xeon(R) Processor @ 2.30GHz, 4 cores of a shared cloud machine, Linux, rustc 1.101.0, DuckDB v2.0.1. No other project was running on it.
- Most memory held by joins, groups and sorts at scale 10: 599 MB, in q10.
<!-- end:results-notes -->
