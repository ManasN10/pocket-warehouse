# Decisions

| Decision | Why | How to undo |
|---|---|---|
| Every worker runs a full copy of the operator tree, and copies meet at a `Stage` when they need all input | One pull model covers one thread and many, with no separate parallel plan | Replace `Stage` in `crates/exec/src/sync.rs` |
| Equality conditions between tables become join keys while binding, not in an optimizer rule | Without this, switching pushdown off would mean a cross join, which cannot finish at scale 1 | Move `as_key` from the binder into a rule |
| Joins follow the order in `FROM`, taking a connected table first | Join reordering is not in the spec | Add a rule before `join_build_side` |
| `join_build_side` is a rule of its own; without it the right side is loaded | AC3 wants every optimization measured | Set `build` in the binder |
| Integer sums are `DECIMAL(38,0)` | DuckDB uses HUGEINT, and this type holds almost the same range and prints the same | Add an integer type |
| `DATE + INTERVAL` stays a date | Only days, weeks, months and years are supported, so there is never a time of day. DuckDB returns a timestamp, which prints differently but compares the same | Add a timestamp type |
| A plan with `LIMIT` over a plain scan runs on one thread | The first rows come back in file order, as people expect | `wants_file_order` in `crates/exec/src/node.rs` |
| Row groups are never skipped by the maximum of a double column | Parquet leaves NaN out of its statistics, and NaN sorts above everything | `may_compare` in `row_group_skipping.rs` |
| DuckDB comes from PyPI (`duckdb-cli`) in `.tools/` | The same install works on macOS, Linux and CI, and needs no admin rights | Set `DUCKDB` to another binary |
| Doubles match within 1e-9, everything else to the last digit | `AVG` returns a double in both engines and adds in a different order | `same_cell` in `crates/fuzz/src/compare.rs` |
| Tests run in release mode | One build serves tests, checks and benchmarks | Drop `--release` in the Makefile |
| No criterion micro-benchmarks | Whole queries, with each rule on and off, answer the question this project asks | Add a `benches/` folder |
| Profiles come from Linux `perf`, drawn with `inferno` | An in-process profiler credited samples to the wrong functions | Change `bench/profile.sh` |
| Link-time optimization is off | Release builds are much quicker, and one build serves tests and benchmarks | Set `lto` in `Cargo.toml` |
| Operator times are checked at scale 0.1 and up | Below that, starting threads is a visible share of a few milliseconds | `--times` in the Makefile |
