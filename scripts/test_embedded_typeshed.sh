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
embedded_dir="$fixture_dir/embedded"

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

# Run both check diagnostics and dump-types for a fixture suite. Every fixture
# is staged in a scratch directory outside tests/ so path-based test
# suppressions (such as RY124 top-level-network) do not mask diagnostics.
run_suite() {
  local label="$1"
  local prefix="$2"
  local suite_dir="$3"
  local stage_dir="$4"
  local expectations="$suite_dir/expectations.json"
  local dump_expectations="$suite_dir/dump-expectations.json"

  if [[ ! -d "$suite_dir" || ! -f "$expectations" || ! -f "$dump_expectations" ]]; then
    echo "embedded-typeshed: missing $label fixtures under $suite_dir" >&2
    exit 1
  fi

  local check_dir="$stage_dir/check"
  local dump_dir="$stage_dir/dump"
  mkdir -p "$check_dir" "$dump_dir"

  local suite_checked=0

  for fixture in "$suite_dir"/*-clean.R "$suite_dir"/*-diag.R; do
    [ -e "$fixture" ] || continue
    local stem
    stem=$(basename "$fixture" .R)
    checked=$((checked + 1))
    suite_checked=$((suite_checked + 1))
    cp "$fixture" "$check_dir/$stem.R"
    if ! actual=$("$RY_BIN" check --exit-zero --color never --output-format json "$check_dir/$stem.R" 2>/dev/null \
      | python3 -c 'import json,sys; print(json.dumps(sorted(
          [(d["code"], d["severity"], d["line"], d["column"])
           for d in json.load(sys.stdin)])))'); then
      fail "${prefix}check $stem: ry/python3 pipeline failed"
      continue
    fi
    if ! expected=$(python3 -c 'import json,sys; print(json.dumps(sorted(
        [(d["code"], d["severity"], d["line"], d["column"])
         for d in json.load(open(sys.argv[1]))[sys.argv[2]]])))' \
      "$expectations" "$stem"); then
      fail "${prefix}check $stem: missing or invalid expectation in $expectations"
      continue
    fi
    if [ "$actual" = "$expected" ]; then
      pass "${prefix}check $stem"
    else
      fail "${prefix}check $stem: expected $expected, got $actual"
    fi
  done

  for fixture in "$suite_dir"/dump-*.R; do
    [ -e "$fixture" ] || continue
    local stem
    stem=$(basename "$fixture" .R)
    stem="${stem#dump-}"
    checked=$((checked + 1))
    suite_checked=$((suite_checked + 1))
    cp "$fixture" "$dump_dir/$stem.R"
    if ! actual=$(cd "$dump_dir" && "$RY_BIN" dump-types --format json "$stem.R" 2>/dev/null \
      | python3 -c 'import json,sys; print(json.dumps(
          {b["name"]: b["type"]
           for b in json.load(sys.stdin)["files"][0]["scopes"][0]["bindings"]},
          sort_keys=True))'); then
      fail "${prefix}dump $stem: ry/python3 pipeline failed"
      continue
    fi
    if ! expected=$(python3 -c 'import json,sys; print(json.dumps(
        json.load(open(sys.argv[1]))[sys.argv[2]]["bindings"], sort_keys=True))' \
      "$dump_expectations" "$stem"); then
      fail "${prefix}dump $stem: missing or invalid expectation in $dump_expectations"
      continue
    fi
    if [ "$actual" = "$expected" ]; then
      pass "${prefix}dump $stem"
    else
      fail "${prefix}dump $stem: expected $expected, got $actual"
    fi
  done

  if [ "$suite_checked" -eq 0 ]; then
    echo "embedded-typeshed: no $label fixtures found under $suite_dir" >&2
    exit 1
  fi
}

# --- step 1: top-level tests/inference suite (no --typeshed) -----------------
run_suite "tests/inference" "" "$fixture_dir" "$scratch/top"

# --- step 2: embedded-only tests/inference/embedded suite (no --typeshed) ----
run_suite "tests/inference/embedded" "embedded " "$embedded_dir" "$scratch/embedded"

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
