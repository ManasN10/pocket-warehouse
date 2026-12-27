"""Adds up a profile by what the engine was doing.

Usage: profile_parts.py COLLAPSED_STACKS DUCKDB_JSON OUT_JSON

Each line of the stacks file is `outer;...;inner count`. Going from the inner
call outwards, the first name found in PARTS decides where the samples go.
"""

import json
import sys

GROUPING = "finding each row's group"
PARTS = [
    ("arrow_row", GROUPING),
    ("find_or_add", GROUPING),
    ("hash_bytes", GROUPING),
    ("state::State", "adding to running totals"),
    ("arrow_arith", "decimal arithmetic"),
    ("validate_decimal", "decimal arithmetic"),
    ("arrow_cast", "decimal arithmetic"),
    ("pw_expr", "decimal arithmetic"),
    ("arrow_select", "filtering"),
    ("arrow_ord", "filtering"),
    ("parquet", "reading Parquet"),
    ("scan::Scan", "reading Parquet"),
    # What is left inside the operator is its loop over the encoded keys.
    ("aggregate", GROUPING),
]


def part_of(stack):
    # Only the function counts, and not the types in its generic arguments.
    for frame in reversed(stack):
        for key, part in PARTS:
            if key in frame.split("<core::iter")[0]:
                return part
    return "other"


def duckdb_times(node, out):
    out.append({"operator": node["name"].strip(), "ms": node["timing"] * 1000})
    for child in node.get("children", []):
        duckdb_times(child, out)
    return out


def main(stacks, duckdb, out):
    totals, count = {}, 0  # perf counts nanoseconds for this clock
    with open(stacks) as lines:
        for line in lines:
            stack, n = line.rsplit(" ", 1)
            frames = stack.split(";")
            if not any("pw_exec" in f for f in frames):
                continue  # start-up and printing
            part = part_of(frames)
            totals[part] = totals.get(part, 0) + int(n)
            count += int(n)
    with open(duckdb) as f:
        operators = duckdb_times({"name": "", "timing": 0, "children": json.load(f)["operator"]}, [])
    shares = dict(sorted(totals.items(), key=lambda kv: -kv[1]))
    result = {
        "query": "q1",
        "threads": 1,
        "cpu_seconds_sampled": round(count / 1e9, 2),
        "share": {k: round(v / count, 4) for k, v in shares.items()},
        "duckdb_operators": [o for o in operators if o["ms"] >= 0.5],
    }
    with open(out, "w") as f:
        f.write(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))


main(*sys.argv[1:])
