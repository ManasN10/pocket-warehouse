#!/bin/sh
# Generates the TPC-H tables with DuckDB and writes them as Parquet.
# Usage: bench/generate.sh SCALE FOLDER
# FOLDER gets the eight tables. FOLDER-sorted gets lineitem sorted by ship date,
# which shows what row-group skipping can do when the order of rows helps it.
set -eu
scale=$1
out=$2
duckdb=${DUCKDB:-duckdb}
if [ -f "$out/.complete" ]; then
  echo "$out is already there"
  exit 0
fi
mkdir -p "$out" "$out-sorted"
work=$(mktemp -d "$out/tmp.XXXXXX")
trap 'rm -rf "$work"' EXIT
{
  echo "INSTALL tpch; LOAD tpch; CALL dbgen(sf = $scale);"
  for table in region nation supplier customer part partsupp orders lineitem; do
    echo "COPY $table TO '$out/$table.parquet' (FORMAT parquet, ROW_GROUP_SIZE 122880);"
  done
  echo "COPY (FROM lineitem ORDER BY l_shipdate) TO '$out-sorted/lineitem.parquet' (FORMAT parquet, ROW_GROUP_SIZE 122880);"
} | env -u AI_AGENT "$duckdb" "$work/tpch.duckdb" > /dev/null
touch "$out/.complete"
