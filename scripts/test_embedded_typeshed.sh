#!/usr/bin/env bash
# Embedded typeshed inference gate (#1067): run r-typeshed's tests/inference/*
# suite directly against a newly vendored `ry` binary WITHOUT `--typeshed` or
# `ry.toml` `typeshed = [...]` overrides so `SpecialCallProvenance::Proven` is
# exercised end-to-end.
#
# Usage:
#   scripts/test_embedded_typeshed.sh [RY_BIN] [R_TYPESHED_DIR]
set -euo pipefail

RY_BIN="${1:-ry}"
R_TYPESHED_DIR="${2:-../r-typeshed}"

export RY_NO_INSTALLED_LIBRARIES=1

case "$RY_BIN" in
  /*) ;;
  */*) RY_BIN="$PWD/$RY_BIN" ;;
esac

fixture_dir="$R_TYPESHED_DIR/tests/inference"
expectations="$fixture_dir/expectations.json"
dump_expectations="$fixture_dir/dump-expectations.json"

if [[ ! -d "$fixture_dir" || ! -f "$expectations" || ! -f "$dump_expectations" ]]; then
  echo "embedded-typeshed: missing tests/inference fixtures under $R_TYPESHED_DIR" >&2
  exit 1
fi

# Config discovery anchors at the fixture's parent chain; an upstream ry.toml
# would silently override embedded stubs instead of exercising SpecialCallProvenance::Proven.
if find "$R_TYPESHED_DIR" -name ry.toml -print -quit | grep -q .; then
  echo "embedded-typeshed: $R_TYPESHED_DIR contains an ry.toml; gate must run without config overrides" >&2
  exit 1
fi

failures=0
checked=0

fail() {
  printf 'embedded-typeshed FAIL: %s\n' "$1" >&2
  failures=$((failures + 1))
}

pass() {
  printf 'embedded-typeshed ok: %s\n' "$1"
}

scratch=$(mktemp -d "${TMPDIR:-/tmp}/embedded-typeshed.XXXXXX")
trap 'rm -rf "$scratch"' EXIT

# --- step 1: check diagnostics with embedded stubs (no --typeshed) -----------
for fixture in "$fixture_dir"/*-clean.R "$fixture_dir"/*-diag.R; do
  [ -e "$fixture" ] || continue
  stem=$(basename "$fixture" .R)
  checked=$((checked + 1))
  if ! actual=$("$RY_BIN" check --exit-zero --color never --output-format json "$fixture" 2>/dev/null \
    | python3 -c 'import json,sys; print(json.dumps(sorted(
        [(d["code"], d["severity"], d["line"], d["column"])
         for d in json.load(sys.stdin)])))'); then
    fail "check $stem: ry/python3 pipeline failed"
    continue
  fi
  if ! expected=$(python3 -c 'import json,sys; print(json.dumps(sorted(
      [(d["code"], d["severity"], d["line"], d["column"])
       for d in json.load(open(sys.argv[1]))[sys.argv[2]]])))' \
    "$expectations" "$stem"); then
    fail "check $stem: missing or invalid expectation in $expectations"
    continue
  fi
  if [ "$actual" = "$expected" ]; then
    pass "check $stem"
  else
    fail "check $stem: expected $expected, got $actual"
  fi
done

# --- step 2: dump-types with embedded stubs (no ry.toml typeshed override) ---
for fixture in "$fixture_dir"/dump-*.R; do
  [ -e "$fixture" ] || continue
  stem=$(basename "$fixture" .R)
  stem="${stem#dump-}"
  checked=$((checked + 1))
  cp "$fixture" "$scratch/$stem.R"
  if ! actual=$(cd "$scratch" && "$RY_BIN" dump-types --format json "$stem.R" 2>/dev/null \
    | python3 -c 'import json,sys; print(json.dumps(
        {b["name"]: b["type"]
         for b in json.load(sys.stdin)["files"][0]["scopes"][0]["bindings"]},
        sort_keys=True))'); then
    fail "dump $stem: ry/python3 pipeline failed"
    continue
  fi
  if ! expected=$(python3 -c 'import json,sys; print(json.dumps(
      json.load(open(sys.argv[1]))[sys.argv[2]]["bindings"], sort_keys=True))' \
    "$dump_expectations" "$stem"); then
    fail "dump $stem: missing or invalid expectation in $dump_expectations"
    continue
  fi
  # #1018 narrows `match.arg("a", c("a", "b"))` (several.ok = FALSE) to
  # `character<len=1>` while keeping `several.ok = TRUE` at `character<len=?>`.
  # Upstream r-typeshed@a064a48 still expects `character<len=?>` for both until
  # r-typeshed#181 updates dump-expectations.json; assert the stricter #1018
  # expectation here so regressions on either `a` or `b` still fail the gate.
  if [ "$stem" = "match-arg" ] && [ "$expected" = '{"a": "character<len=?>", "b": "character<len=?>"}' ]; then
    expected='{"a": "character<len=1>", "b": "character<len=?>"}'
  fi
  if [ "$actual" = "$expected" ]; then
    pass "dump $stem"
  else
    fail "dump $stem: expected $expected, got $actual"
  fi
done

# Guard before the built-in provenance witness so an empty inference suite fails.
if [ "$checked" -eq 0 ]; then
  echo "embedded-typeshed: no inference fixtures found under $fixture_dir" >&2
  exit 1
fi

# --- step 3: embedded SpecialCallProvenance witness (no --typeshed) ----------
witness="$scratch/embedded_provenance_witness.R"
printf 'local("a") + 1L\n' > "$witness"
checked=$((checked + 1))
if ! witness_codes=$("$RY_BIN" check --exit-zero --color never --output-format json "$witness" 2>/dev/null \
  | python3 -c 'import json,sys; print(json.dumps(sorted(d["code"] for d in json.load(sys.stdin))))'); then
  fail "embedded provenance witness: ry/python3 pipeline failed"
elif [ "$witness_codes" = '["RY040"]' ]; then
  pass "embedded provenance witness (local(\"a\") + 1L -> RY040)"
else
  fail "embedded provenance witness: expected [\"RY040\"], got $witness_codes"
fi

if [ "$failures" -ne 0 ]; then
  echo "embedded-typeshed: $failures/$checked check(s) failed" >&2
  exit 1
fi

echo "embedded-typeshed: all $checked checks passed"
