# Performance

Results are "TPC-H derived". They are not official TPC-H results. `make bench` and `make profile` measure everything here, and `make report` fills in the numbers.

## Setup

<!-- begin:perf-setup -->
- Computer: Intel(R) Xeon(R) Processor @ 2.30GHz, 4 cores of a shared cloud machine, Linux, rustc 1.101.0, DuckDB v2.0.1.
- 10 runs of each combination after one that does not count. Tables show the median, then the fastest and slowest.
- Both engines read the same Parquet files with the same number of threads. Both had already read the files' footers.
- Warm runs find the files in memory. Before each cold run, Linux was asked to drop them.
- The computer is shared with other cloud customers, so differences under about 20% mean little.
<!-- end:perf-setup -->

## Each rule switched off

Each cell is milliseconds, then how many times longer that is than with all rules.

Scale 1, all threads:

<!-- begin:perf-rules-all -->
| Query | All rules | Without predicate_pushdown | Without row_group_skipping | Without join_build_side | Without column_pruning |
|---|---:|---:|---:|---:|---:|
| q1 | 170 (137 to 199) | 158 (138 to 201), 0.9x | 174 (137 to 199), 1.0x | 136 (132 to 160), 0.8x | 360 (292 to 392), 2.1x |
| q3 | 52.6 (52.4 to 53.8) | 170 (136 to 198), 3.2x | 53.3 (53.0 to 55.1), 1.0x | 180 (163 to 199), 3.4x | 356 (338 to 406), 6.8x |
| q5 | 75.5 (66.0 to 84.3) | 179 (165 to 188), 2.4x | 67.1 (65.2 to 75.2), 0.9x | 451 (425 to 550), 6.0x | 444 (378 to 503), 5.9x |
| q6 | 29.5 (29.0 to 33.9) | 29.7 (29.5 to 34.3), 1.0x | 29.3 (29.0 to 35.4), 1.0x | 33.7 (29.1 to 38.1), 1.1x | 185 (182 to 238), 6.3x |
| q10 | 112 (104 to 122) | 536 (503 to 571), 4.8x | 114 (104 to 130), 1.0x | 172 (147 to 223), 1.5x | 352 (334 to 390), 3.1x |
| q12 | 74.4 (64.0 to 83.6) | 194 (178 to 243), 2.6x | 66.3 (63.5 to 84.1), 0.9x | 66.4 (63.4 to 72.9), 0.9x | 264 (253 to 279), 3.5x |
<!-- end:perf-rules-all -->

Scale 1, one thread:

<!-- begin:perf-rules-one -->
| Query | All rules | Without predicate_pushdown | Without row_group_skipping | Without join_build_side | Without column_pruning |
|---|---:|---:|---:|---:|---:|
| q1 | 510 (494 to 526) | 514 (511 to 527), 1.0x | 525 (511 to 543), 1.0x | 518 (514 to 534), 1.0x | 1,152 (1,096 to 1,185), 2.3x |
| q3 | 215 (211 to 221) | 556 (538 to 582), 2.6x | 199 (197 to 203), 0.9x | 368 (356 to 396), 1.7x | 1,208 (1,132 to 1,580), 5.6x |
| q5 | 397 (251 to 417) | 550 (542 to 567), 1.4x | 243 (240 to 259), 0.6x | 650 (587 to 935), 1.6x | 1,375 (1,350 to 1,450), 3.5x |
| q6 | 111 (110 to 112) | 111 (110 to 112), 1.0x | 110 (109 to 110), 1.0x | 110 (110 to 111), 1.0x | 675 (668 to 734), 6.1x |
| q10 | 321 (315 to 349) | 1,416 (1,391 to 1,486), 4.4x | 324 (321 to 371), 1.0x | 368 (351 to 390), 1.1x | 1,187 (1,170 to 1,218), 3.7x |
| q12 | 235 (234 to 237) | 590 (566 to 652), 2.5x | 236 (235 to 237), 1.0x | 237 (234 to 238), 1.0x | 966 (953 to 993), 4.1x |
<!-- end:perf-rules-one -->

**Row-group skipping** needs filters in the scan, and row groups whose ranges differ. TPC-H rows are in random date order, so each row group covers every date and none can be skipped. Here is the same data with `lineitem` sorted by ship date, all threads:

<!-- begin:perf-sorted -->
| Query | All rules | Without predicate_pushdown | Without row_group_skipping | Without join_build_side | Without column_pruning |
|---|---:|---:|---:|---:|---:|
| q1 | 124 (120 to 150) | 121 (119 to 151), 1.0x | 122 (119 to 150), 1.0x | 121 (119 to 127), 1.0x | 283 (269 to 303), 2.3x |
| q3 | 42.0 (40.0 to 42.4) | 299 (291 to 352), 7.1x | 53.6 (52.4 to 56.2), 1.3x | 205 (197 to 222), 4.9x | 234 (217 to 259), 5.6x |
| q5 | 75.6 (73.8 to 88.4) | 257 (240 to 266), 3.4x | 79.1 (74.8 to 91.2), 1.0x | 484 (474 to 496), 6.4x | 463 (444 to 505), 6.1x |
| q6 | 4.7 (4.6 to 7.6) | 25.6 (25.3 to 25.9), 5.5x | 25.4 (25.2 to 25.6), 5.5x | 4.6 (4.6 to 4.7), 1.0x | 30.7 (29.5 to 32.3), 6.6x |
| q10 | 135 (108 to 152) | 896 (836 to 1,030), 6.6x | 110 (106 to 123), 0.8x | 141 (123 to 157), 1.0x | 406 (379 to 422), 3.0x |
| q12 | 24.1 (24.1 to 24.3) | 263 (240 to 316), 10.9x | 63.3 (62.7 to 78.8), 2.6x | 24.3 (24.0 to 27.1), 1.0x | 98.7 (96.6 to 102), 4.1x |
<!-- end:perf-sorted -->

With predicate pushdown off, skipping is off too in effect, because the filters it reads are no longer in the scan. That is why pushdown is worth so much more on query 6 here than above.

## Against DuckDB

Scale 1, files in memory:

<!-- begin:perf-warm -->
| Query | Ours, 1 thread | DuckDB, 1 thread | Ratio | Ours, 4 threads | DuckDB, 4 threads | Ratio |
|---|---:|---:|---:|---:|---:|---:|
| q1 | 510 (494 to 526) | 153 (152 to 159) | 3.3x | 170 (137 to 199) | 59.5 (49.0 to 73.0) | 2.9x |
| q3 | 215 (211 to 221) | 146 (142 to 186) | 1.5x | 52.6 (52.4 to 53.8) | 54.0 (50.0 to 59.0) | 1.0x |
| q5 | 397 (251 to 417) | 154 (152 to 157) | 2.6x | 75.5 (66.0 to 84.3) | 63.0 (59.0 to 69.0) | 1.2x |
| q6 | 111 (110 to 112) | 76.5 (73.0 to 82.0) | 1.4x | 29.5 (29.0 to 33.9) | 29.0 (26.0 to 33.0) | 1.0x |
| q10 | 321 (315 to 349) | 194 (190 to 201) | 1.7x | 112 (104 to 122) | 98.5 (96.0 to 104) | 1.1x |
| q12 | 235 (234 to 237) | 107 (105 to 109) | 2.2x | 74.4 (64.0 to 83.6) | 38.5 (36.0 to 45.0) | 1.9x |
<!-- end:perf-warm -->

Scale 1, files not in memory:

<!-- begin:perf-cold -->
| Query | Ours, 1 thread | DuckDB, 1 thread | Ratio | Ours, 4 threads | DuckDB, 4 threads | Ratio |
|---|---:|---:|---:|---:|---:|---:|
| q1 | 627 (583 to 762) | 164 (162 to 172) | 3.8x | 219 (208 to 230) | 93.0 (87.0 to 112) | 2.4x |
| q3 | 335 (329 to 347) | 196 (162 to 215) | 1.7x | 196 (191 to 213) | 190 (165 to 206) | 1.0x |
| q5 | 462 (438 to 534) | 187 (182 to 224) | 2.5x | 185 (178 to 222) | 176 (149 to 189) | 1.1x |
| q6 | 203 (194 to 209) | 85.0 (81.0 to 95.0) | 2.4x | 104 (102 to 109) | 93.0 (84.0 to 105) | 1.1x |
| q10 | 464 (456 to 485) | 258 (244 to 279) | 1.8x | 231 (224 to 242) | 234 (228 to 252) | 1.0x |
| q12 | 365 (354 to 413) | 134 (123 to 140) | 2.7x | 140 (129 to 148) | 113 (82.0 to 192) | 1.2x |
<!-- end:perf-cold -->

Scale 10, files in memory:

<!-- begin:perf-sf10 -->
| Query | Ours, 1 thread | DuckDB, 1 thread | Ratio | Ours, 4 threads | DuckDB, 4 threads | Ratio |
|---|---:|---:|---:|---:|---:|---:|
| q1 | 5,375 (4,892 to 5,427) | 1,504 (1,484 to 1,669) | 3.6x | 1,307 (1,273 to 1,402) | 425 (419 to 515) | 3.1x |
| q3 | 2,622 (2,410 to 2,660) | 1,910 (1,856 to 2,158) | 1.4x | 596 (587 to 642) | 542 (535 to 570) | 1.1x |
| q5 | 3,512 (3,429 to 4,252) | 1,738 (1,714 to 1,827) | 2.0x | 936 (908 to 1,205) | 544 (529 to 586) | 1.7x |
| q6 | 1,064 (1,055 to 1,277) | 682 (651 to 728) | 1.6x | 264 (261 to 270) | 206 (204 to 219) | 1.3x |
| q10 | 3,534 (3,473 to 4,141) | 1,939 (1,902 to 2,005) | 1.8x | 1,176 (1,031 to 1,375) | 656 (601 to 782) | 1.8x |
| q12 | 2,404 (2,381 to 2,663) | 1,061 (1,048 to 1,077) | 2.3x | 602 (594 to 703) | 344 (324 to 374) | 1.7x |
<!-- end:perf-sf10 -->

## The largest gap: query 1

<!-- begin:gap -->
Query 1 is the largest gap: 3.3x DuckDB's time on one thread. It puts six million rows into four groups, and **40% of the time goes to finding each row's group**, about 201 ms. DuckDB does all of its grouping, sums included, in 62 ms.
<!-- end:gap -->

<!-- begin:perf-gap-operators -->
| Operator | Ours, ms | DuckDB, ms |
|---|---:|---:|
| Scan and filter | 189 | 75.6 |
| Group and add up, with the arithmetic | 312 | 70.8 |
<!-- end:perf-gap-operators -->

DuckDB's times are from its own `EXPLAIN ANALYZE`, and ours from ours.

<!-- begin:perf-gap -->
| Part of query 1, one thread | Share of samples |
|---|---:|
| Finding each row's group | 40% |
| Reading Parquet | 32% |
| Adding to running totals | 12% |
| Decimal arithmetic | 8% |
| Filtering | 7% |
<!-- end:perf-gap -->

[Flamegraph](results/q1-flamegraph.svg), sampled with `perf` while the query ran 20 times on one thread.

**Finding each row's group.** The group keys are two text columns with three and two distinct values. For each batch the engine encodes both columns into one byte string per row, hashes it, looks it up and compares the bytes. That is right for any key, and wasteful for this one. DuckDB has a dictionary form for columns in memory, which would let it work on a small number per row. That is the likely reason it is so much faster here, but its source was not profiled to confirm it.

**Reading Parquet.** The same two columns are also copied out as full text before anything else happens, which is part of the scan's extra time.

**Adding up** takes a smaller share. Sums use 128-bit integers with an overflow check on every row, which keeps money exact.

The fix would be to keep dictionary numbers from the reader and group on those. It is listed in the README under what could come next.
