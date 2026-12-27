#!/bin/sh
# Runs the full benchmark. Expect about 15 minutes, on a computer doing nothing else.
#   scale 1:        each rule on and off, one thread and all, cold and warm
#   scale 1 sorted: lineitem in ship date order, where skipping row groups can help
#   scale 10:       every rule on, one thread and all, warm
set -eu
cd "$(dirname "$0")/.."
data=${PW_DATA:-data/tpch}
bench/generate.sh 1 "$data/sf1"
bench/generate.sh 10 "$data/sf10"
# The other tables stay the same, so the sorted folder links to them.
for file in "$data"/sf1/*.parquet; do
  name=$(basename "$file")
  [ -e "$data/sf1-sorted/$name" ] || ln -s "../sf1/$name" "$data/sf1-sorted/$name"
done
mkdir -p docs/results
cold=""
[ "$(uname)" = Linux ] && cold=--cold
target/release/bench --data "$data/sf1" --rules $cold --out docs/results/bench-sf1.json
target/release/bench --data "$data/sf1-sorted" --rules --out docs/results/bench-sf1-sorted.json
target/release/bench --data "$data/sf10" --out docs/results/bench-sf10.json
