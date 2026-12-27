SF ?= 1
N ?= 5000
SEED ?= 1
PW_DATA ?= data/tpch
DUCKDB_VERSION := 2.0.1
export DUCKDB ?= $(CURDIR)/.tools/bin/duckdb

DATA := $(PW_DATA)/sf$(SF)
TINY := $(PW_DATA)/sf0.01
BIN := target/release

.PHONY: setup build verify demo data tpch-check fuzz bench profile report release-check clean-data

setup:
	rustc --version
	test -x .tools/bin/duckdb || (python3 -m venv .tools && .tools/bin/pip install --quiet duckdb-cli==$(DUCKDB_VERSION))
	$(DUCKDB) --version
	cp -n .hooks/pre-commit "$$(git rev-parse --git-path hooks)/pre-commit" 2>/dev/null || true

build:
	cargo build --release

verify: build
	cargo fmt --all --check
	cargo clippy --release --all-targets -- -D warnings
	cargo test --release --quiet
	bench/generate.sh 0.01 $(TINY)
	$(BIN)/tpch-check --data $(TINY) --rules
	$(BIN)/fuzz -n 200 --seed $(SEED)

demo: build
	bench/generate.sh 0.01 $(TINY)
	@(echo "EXPLAIN ANALYZE"; cat bench/tpch/q6.sql) > target/demo.sql
	$(BIN)/pw --data $(TINY) --file bench/tpch/q6.sql
	$(BIN)/pw --data $(TINY) --file target/demo.sql

data:
	bench/generate.sh $(SF) $(DATA)

tpch-check: build data
	mkdir -p docs/results
	$(BIN)/tpch-check --data $(DATA) --times --report docs/results/tpch-sf$(SF).json

fuzz: build
	mkdir -p docs/results
	$(BIN)/fuzz -n $(N) --seed $(SEED) --report docs/results/fuzz.json

bench: build
	bench/run.sh

profile:
	bench/profile.sh

report:
	python3 bench/report.py

release-check:
	bench/release-check.sh

clean-data:
	@du -sh $(PW_DATA)/* 2>/dev/null || echo "$(PW_DATA) is empty"
	rm -rf $(PW_DATA)
