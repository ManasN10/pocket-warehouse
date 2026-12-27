#!/bin/sh
# What must hold before a release, checked on a fresh clone of the last commit.
set -eu
cd "$(dirname "$0")/.."
[ -z "$(git status --porcelain)" ] || { echo "Commit your changes first." >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git clone --quiet . "$work/repo"
cd "$work/repo"
unset DUCKDB PW_DATA

echo "== README numbers match the result files"
python3 bench/report.py --check
grep -q '<!-- begin:\([a-z-]*\) -->$' README.md
echo "== The README ends with the AI assistance note"
[ "$(grep -v '^[[:space:]]*$' README.md | tail -2 | head -1)" = "## AI assistance" ]
echo "== No secrets, private paths or large files"
if git log -p --all | grep -E '^\+' | grep -E 'BEGIN [A-Z ]*PRIVATE KEY|AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36}|sk-[A-Za-z0-9-]{20}|/(home|Users)/[a-z]'; then
  echo "Found text that looks private, above." >&2
  exit 1
fi
[ -z "$(git ls-files -z | xargs -0 -I{} find {} -size +10M)" ]
echo "== make setup, verify and demo"
make setup
make verify
make demo
echo "Release check passed for $(git rev-parse --short HEAD)"
