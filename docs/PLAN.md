# Plan and progress

To resume: continue at the first unchecked item. `make setup`, then `make verify`.

| Milestone | Estimate for the whole build | Started (UTC) | Finished (UTC) |
|---|---|---|---|
| M0 to M7 | 1.75 to 2.25 hours building, 1 to 2 hours unattended | 2026-12-27 17:59 | 2026-12-27 20:40, apart from the owner's check and the tag |

Waiting: 18:17 to 19:42 on 2026-12-27, paused by a usage limit.

## M0: end to end
- [x] Workspace, toolchain, TPC-H generator
- [x] All layers: catalog, expr, planner, exec, engine, cli
- [x] First ten rows of a Parquet file match DuckDB, decimals included

## M1: expressions
- [x] Null and decimal tables
- [x] `.slt` files, checked in DuckDB too

## M2: aggregation
- [x] Queries 1 and 6 match

## M3: joins
- [x] Queries 3, 5, 10 and 12 match at scale 1

## M4: optimizer
- [x] AC1 (scales 1 and 10), AC3, AC5, AC6

## M5: parallel
- [x] AC2 (5,000 random queries), AC4

## M6: explain the gap
- [x] AC7

## M7: publish
- [x] README, results and performance write-up
- [x] `make release-check` on a fresh clone, passed at 69a5151 in 3.5 minutes
- [ ] The owner confirms the AI assistance note, then tag `v1.0.0`
