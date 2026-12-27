# Incidents

Real failures, and the test that now catches each one.

| What happened | Cause | Caught now by |
|---|---|---|
| `x <= x / x` returned 14 rows where DuckDB returned 24 | `0.0 / 0.0` gives a NaN with its sign bit set on x86. The comparison was bitwise, so that NaN sorted below every number and not above | `tests/slt/fuzz/seed40_18.slt`, found and shrunk by the fuzzer, and `every_nan_is_the_same_and_sorts_last` |
| The fuzzer reported missing rows that were not missing | A row holding one empty string is a blank line in CSV, and the reader skips blank lines. The mistake was in the checker | `GROUP BY s` in `tests/slt/nulls.slt`, and the fuzzer's own queries |
| A query that fails in DuckDB looked like one with no rows | DuckDB prints the header before it finds an overflow | The `statement error` cases in `tests/slt/decimals.slt`, which run on DuckDB too |
| The fuzzer called two correct answers different | Rows that tie where `OFFSET` cuts may differ between engines, just as at `LIMIT` | `ties_at_an_offset_may_differ` |
| The first profile of query 1 showed no time at all in running totals | The in-process profiler credited samples to the wrong functions. `perf` replaced it | No test. `make profile` prints the share it could not place, 0.03% in the saved profile |
