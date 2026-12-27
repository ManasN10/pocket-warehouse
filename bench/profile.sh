#!/bin/sh
# Samples query 1, the largest gap with DuckDB, and draws a flamegraph. Linux only.
# Needs perf. A software clock is enough, so it works in a virtual machine.
set -eu
cd "$(dirname "$0")/.."
data=${PW_DATA:-data/tpch}/sf1
perf=${PERF:-$(ls /usr/lib/linux-tools-*/perf 2>/dev/null | head -1)}
perf=${perf:-perf}
tools=.tools/cargo/bin
[ -x "$tools/inferno-flamegraph" ] || cargo install --quiet --root .tools/cargo inferno rustfilt
bench/generate.sh 1 "$data"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Frame pointers let perf see who called what.
RUSTFLAGS="-C force-frame-pointers=yes" cargo build --release --target-dir target/profile --bin pw
query=$(cat bench/tpch/q1.sql)
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do echo "$query"; done > "$work/q1.sql"
"$perf" record --quiet -e cpu-clock -F 997 -g -o "$work/perf.data" \
  target/profile/release/pw --data "$data" --threads 1 --file "$work/q1.sql" > /dev/null
"$perf" script -i "$work/perf.data" 2>/dev/null | "$tools/rustfilt" |
  "$tools/inferno-collapse-perf" > "$work/stacks" 2>/dev/null
mkdir -p docs/results
"$tools/inferno-flamegraph" --title "TPC-H derived query 1, scale 1, one thread" \
  --width 1200 --minwidth 0.3 "$work/stacks" > docs/results/q1-flamegraph.svg

# DuckDB's own account of the same query, for comparison.
{
  echo "SET threads = 1; CREATE VIEW lineitem AS FROM '$data/lineitem.parquet';"
  echo "$query"
  echo ".output $work/duckdb.json"
  echo "EXPLAIN (ANALYZE, FORMAT json) $query"
} | "${DUCKDB:-.tools/bin/duckdb}" > /dev/null
target/profile/release/pw --data "$data" --threads 1 --command "EXPLAIN ANALYZE $query" > docs/results/q1-explain.txt
python3 bench/profile_parts.py "$work/stacks" "$work/duckdb.json" docs/results/q1-profile.json
