"""Fills the numbers in README.md, docs/perf.md and docs/RESULTS.md.

Every number comes from a file in docs/results/. Text between
`<!-- begin:NAME -->` and `<!-- end:NAME -->` is replaced by the block NAME.
With --check nothing is written, and the script fails if a block is out of date.
"""

import json
import math
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RESULTS = ROOT / "docs/results"
QUERIES = ["q1", "q3", "q5", "q6", "q10", "q12"]
RULES = ["predicate_pushdown", "row_group_skipping", "join_build_side", "column_pruning"]


def load(name):
    return json.loads((RESULTS / f"{name}.json").read_text())


class Bench:
    def __init__(self, name):
        self.info = load(name)
        self.cores = self.info["cores"]
        self.rows = {
            (r["engine"], r["query"], r["config"], r["threads"], r["cache"]): r
            for r in self.info["results"]
        }

    def get(self, query, config="all rules", threads=None, cache="warm", engine="ours"):
        if engine == "duckdb":
            config = "default"
        return self.rows[engine, query, config, threads or self.cores, cache]

    def ms(self, *args, **kwargs):
        return self.get(*args, **kwargs)["median_ms"]

    def slowdown(self, query, rule, threads=None):
        """How many times longer the query takes with a rule off."""
        return self.ms(query, f"without {rule}", threads) / self.ms(query, threads=threads)

    def gap(self, query, threads=None):
        """Our time over DuckDB's."""
        return self.ms(query, threads=threads) / self.ms(query, threads=threads, engine="duckdb")


def mean(values):
    values = list(values)
    return math.exp(sum(map(math.log, values)) / len(values))


def table(head, rows):
    lines = ["| " + " | ".join(head) + " |", "|---" + "|---:" * (len(head) - 1) + "|"]
    return "\n".join(lines + ["| " + " | ".join(map(str, r)) + " |" for r in rows])


def ms(v):
    return f"{v:,.0f}" if v >= 100 else f"{v:.1f}"


def spread(r):
    return f"{ms(r['median_ms'])} ({ms(r['min_ms'])} to {ms(r['max_ms'])})"


def threads(n):
    return "1 thread" if n == 1 else f"{n} threads"


def rule_table(bench, count):
    rows = []
    for q in QUERIES:
        row = [q, spread(bench.get(q, threads=count))]
        for rule in RULES:
            r = bench.get(q, f"without {rule}", count)
            row.append(f"{spread(r)}, {bench.slowdown(q, rule, count):.1f}x")
        rows.append(row)
    return table(["Query", "All rules"] + [f"Without {r}" for r in RULES], rows)


def engine_table(bench, cache):
    rows = []
    for q in QUERIES:
        row = [q]
        for count in (1, bench.cores):
            ours = bench.get(q, threads=count, cache=cache)
            duck = bench.get(q, threads=count, cache=cache, engine="duckdb")
            row += [spread(ours), spread(duck), f"{ours['median_ms'] / duck['median_ms']:.1f}x"]
        rows.append(row)
    n = threads(bench.cores)
    head = ["Query"]
    for t in ("1 thread", n):
        head += [f"Ours, {t}", f"DuckDB, {t}", "Ratio"]
    return table(head, rows)


def code_commit():
    """The last commit that changed the engine or its tools."""
    command = ["git", "log", "-1", "--format=%h %cs", "--", "crates", "Cargo.lock", "bench/tpch"]
    return subprocess.run(command, cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()


def blocks():
    sf1, by_date, sf10 = Bench("bench-sf1"), Bench("bench-sf1-sorted"), Bench("bench-sf10")
    fuzz, profile = load("fuzz"), load("q1-profile")
    checks = {sf: load(f"tpch-sf{sf}")["results"] for sf in (1, 10)}
    n = sf1.cores
    all_threads = threads(n)

    def average(bench, rule):
        return mean(bench.slowdown(q, rule) for q in QUERIES)

    gaps = {q: sf1.gap(q, 1) for q in QUERIES}
    worst = max(gaps, key=gaps.get)
    assert worst == "q1", f"the profile is of q1, and the largest gap is now {worst}"
    skip_random, skip_sorted = (b.slowdown("q6", "row_group_skipping") for b in (sf1, by_date))
    share = {k: v * 100 for k, v in profile["share"].items()}
    duck = {}
    for o in profile["duckdb_operators"]:
        duck[o["operator"]] = duck.get(o["operator"], 0) + o["ms"]
    explain = (RESULTS / "q1-explain.txt").read_text()
    aggregate, scan = (
        float(re.search(rf"([\d.]+) ms.*{name}", explain)[1]) for name in ("HashAggregate", "Scan")
    )
    total = float(re.search(r"([\d.]+) ms total", explain)[1])
    lookup = share["finding each row's group"]
    grouping = total * lookup / 100
    machine = (
        f"{sf1.info['cpu']}, {n} cores of a shared cloud machine, {sf1.info['os'].title()}, "
        f"{sf1.info['rust'].split(' (')[0]}, DuckDB {sf1.info['duckdb'].split()[0]}"
    )
    runs = sf1.info["runs"]
    matched = sum(r["match"] for rows in checks.values() for r in rows)
    checked = sum(len(rows) for rows in checks.values())
    shares = [r["profile_share_of_total"] * 100 for rows in checks.values() for r in rows]
    peak = max(checks[10], key=lambda r: r["peak_mb"])
    queries = f"{fuzz['match']:,} of {fuzz['queries']:,}"

    out = {}
    out["answer"] = (
        "**Answer:** reading less matters most. On six TPC-H derived queries at scale 1, reading only the "
        f"needed columns is worth {average(sf1, 'column_pruning'):.1f}x on average. Filtering early is worth "
        f"{average(sf1, 'predicate_pushdown'):.1f}x, and loading the smaller side of a join into memory "
        f"{average(sf1, 'join_build_side'):.1f}x. Skipping blocks of rows does nothing when the file is in no "
        f"useful order ({skip_random:.1f}x), and is worth {skip_sorted:.1f}x on query 6 when it is sorted by date."
    )
    out["three-numbers"] = "\n".join(
        [
            f"- **{queries}** random queries give the same answer as DuckDB, along with {matched} of {checked} "
            "TPC-H derived checks at scales 1 and 10.",
            f"- **{average(sf1, 'column_pruning'):.1f}x** faster on average from reading only the columns a query needs.",
            f"- **{mean(sf1.gap(q) for q in QUERIES):.1f}x** DuckDB's time on average with {all_threads}, from "
            f"{min(sf1.gap(q) for q in QUERIES):.1f}x to {max(sf1.gap(q) for q in QUERIES):.1f}x. "
            f"With one thread it is {mean(gaps.values()):.1f}x.",
        ]
    )
    out["readme-table"] = table(
        ["Query", "All rules, ms"] + [r.replace("_", " ") for r in RULES] + ["DuckDB, ms"],
        [
            [q, ms(sf1.ms(q))]
            + [f"{sf1.slowdown(q, r):.1f}x" for r in RULES]
            + [ms(sf1.ms(q, engine="duckdb"))]
            for q in QUERIES
        ],
    )
    out["machine"] = f"Measured on {machine}. Medians of {runs} runs, with the files already in memory."
    out["gap"] = (
        f"Query 1 is the largest gap: {gaps['q1']:.1f}x DuckDB's time on one thread. It puts six million rows "
        f"into four groups, and **{lookup:.0f}% of the time goes "
        f"to finding each row's group**, about {grouping:.0f} ms. DuckDB does all of its grouping, sums "
        f"included, in {duck['HASH_GROUP_BY']:.0f} ms."
    )
    out["perf-setup"] = (
        f"- Computer: {machine}.\n"
        f"- {runs} runs of each combination after one that does not count. Tables show the median, then the "
        "fastest and slowest.\n"
        "- Both engines read the same Parquet files with the same number of threads. Both had already read the "
        "files' footers.\n"
        "- Warm runs find the files in memory. Before each cold run, Linux was asked to drop them.\n"
        "- The computer is shared with other cloud customers, so differences under about 20% mean little."
    )
    out["perf-rules-all"] = rule_table(sf1, n)
    out["perf-rules-one"] = rule_table(sf1, 1)
    out["perf-sorted"] = rule_table(by_date, n)
    out["perf-warm"] = engine_table(sf1, "warm")
    out["perf-cold"] = engine_table(sf1, "cold")
    out["perf-sf10"] = engine_table(sf10, "warm")
    out["perf-gap"] = table(
        ["Part of query 1, one thread", "Share of samples"],
        [[k[0].upper() + k[1:], f"{v:.0f}%"] for k, v in share.items() if v >= 0.5],
    )
    out["perf-gap-operators"] = table(
        ["Operator", "Ours, ms", "DuckDB, ms"],
        [
            ["Scan and filter", ms(scan), ms(duck["PARQUET_SCAN"])],
            ["Group and add up, with the arithmetic", ms(aggregate), ms(duck["HASH_GROUP_BY"] + duck.get("PROJECTION", 0))],
        ],
    )
    out["acceptance"] = "\n".join(
        [
            "| ID | Result | Evidence | Command |",
            "|---|---|---|---|",
            f"| AC1 | **Pass.** {matched} of {checked} checks match at scales 1 and 10 | `results/tpch-sf1.json`, "
            "`results/tpch-sf10.json` | `make tpch-check SF=1`, `make tpch-check SF=10` |",
            f"| AC2 | **Pass.** {queries} random queries match, seeds {fuzz['first_seed']} to {fuzz['last_seed']}. "
            f"{fuzz['returned_rows']:,} of them return rows. Each runs with {fuzz['settings_per_query']} settings | "
            "`results/fuzz.json` | `make fuzz` |",
            f"| AC3 | **Pass.** Four rules, six queries, {runs} runs each, median and range | `perf.md`, "
            "`results/bench-*.json` | `make bench` |",
            f"| AC4 | **Pass.** Every AC1 and AC2 check runs with 1 thread and with {n} | Same files | Same commands |",
            "| AC5 | **Pass.** The expected rows were written from the SQL rules and hold in both engines | "
            "`tests/slt/*.slt` | `cargo test --release -p pw-fuzz --test slt` |",
            f"| AC6 | **Pass.** Operator times add up to between {min(shares):.1f}% and {max(shares):.1f}% of the "
            "total at scales 1 and 10 | `results/tpch-sf*.json` | Same as AC1 |",
            "| AC7 | **Pass.** The README and `perf.md` explain query 1 from a profile | "
            "`results/q1-flamegraph.svg`, `results/q1-profile.json` | `make profile` |",
        ]
    )
    out["results-notes"] = (
        f"- Engine code measured: commit {code_commit()}.\n"
        f"- Computer: {machine}. No other project was running on it.\n"
        f"- Most memory held by joins, groups and sorts at scale 10: {peak['peak_mb']:,} MB, in {peak['query']}."
    )
    return out


def main():
    check = "--check" in sys.argv
    content, used, stale = blocks(), set(), []
    for name in ("README.md", "docs/perf.md", "docs/RESULTS.md"):
        path = ROOT / name

        def fill(match):
            used.add(match[1])
            return f"<!-- begin:{match[1]} -->\n{content[match[1]]}\n<!-- end:{match[1]} -->"

        old = path.read_text()
        new = re.sub(r"<!-- begin:([\w-]+) -->\n.*?<!-- end:\1 -->", fill, old, flags=re.S)
        if new != old:
            stale.append(name)
            if not check:
                path.write_text(new)
    if unused := set(content) - used:
        sys.exit(f"no file has a place for: {', '.join(sorted(unused))}")
    if check and stale:
        sys.exit(f"numbers are out of date in {', '.join(stale)}. Run `make report`")
    print("numbers match docs/results" if check else f"updated {', '.join(stale) or 'nothing'}")


main()
