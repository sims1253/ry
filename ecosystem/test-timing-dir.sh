#!/usr/bin/env bash
# Regression (#821): run.sh replaces a --timings artifact whole and never
# touches a directory it does not own.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
run_sh="$root/ecosystem/run.sh"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/ry-timing-dir.XXXXXX")"
trap 'rm -rf "$work_dir"' EXIT

expect_rejected() {
  local dir="$1" before after status=0
  before="$(ls -lAR "$dir")"
  "$run_sh" --local --check --timings "$dir" > "$work_dir/out" 2>&1 || status=$?
  after="$(ls -lAR "$dir")"
  if ((status != 2)) || ! grep -q -- "--timings needs a new directory" "$work_dir/out" ||
    [[ "$before" != "$after" ]]; then
    echo "FAIL: --timings $dir was not rejected untouched (exit $status)" >&2
    cat "$work_dir/out" >&2
    exit 1
  fi
}

# Empty, root, or dot --timings must fail instead of falling back or failing in mv.
for bad in "" "/" "." "./" ".." "$work_dir/."; do
  status=0
  "$run_sh" --local --check --timings "$bad" > "$work_dir/out" 2>&1 || status=$?
  if ((status != 2)) || ! grep -q -- "--timings needs a non-root directory path" "$work_dir/out"; then
    echo "FAIL: --timings '$bad' was not rejected (exit $status)" >&2
    cat "$work_dir/out" >&2
    exit 1
  fi
done

# Unrelated non-empty directory.
mkdir -p "$work_dir/foreign/reports" && echo keep > "$work_dir/foreign/reports/x.txt"
expect_rejected "$work_dir/foreign"
# timings.tsv without the artifact header.
mkdir -p "$work_dir/header" && echo x > "$work_dir/header/timings.tsv"
expect_rejected "$work_dir/header"
# Linked timings.tsv, even to a real artifact header.
mkdir -p "$work_dir/linked" && printf '# ry: x\n' > "$work_dir/real.tsv"
ln -s "$work_dir/real.tsv" "$work_dir/linked/timings.tsv"
expect_rejected "$work_dir/linked"
# Unreadable timings.tsv must exit 2 cleanly without invoking head.
if (( EUID != 0 )); then
  mkdir -p "$work_dir/unreadable" && printf '# ry: x\n' > "$work_dir/unreadable/timings.tsv"
  chmod 000 "$work_dir/unreadable/timings.tsv"
  expect_rejected "$work_dir/unreadable"
  if grep -qi "permission denied" "$work_dir/out"; then
    echo "FAIL: unreadable timings.tsv leaked head Permission denied" >&2
    cat "$work_dir/out" >&2
    exit 1
  fi
  chmod 600 "$work_dir/unreadable/timings.tsv"
fi

# A genuine artifact is replaced whole, with no staging leftovers.
artifact="$work_dir/artifact"
"$run_sh" --local --check --timings "$artifact" > /dev/null
touch "$artifact/stale"
# Shell completion appends a slash; it must name the same artifact.
"$run_sh" --local --check --timings "$artifact/" > /dev/null
if [[ -e "$artifact/stale" ]] || [[ "$(head -c 6 "$artifact/timings.tsv")" != "# ry: " ]] ||
  [[ ! -f "$artifact/reports/glue.R.txt" ]] || [[ "$(ls -A "$work_dir" | grep -c '^artifact')" != 1 ]]; then
  echo "FAIL: genuine artifact was not replaced cleanly" >&2
  ls -lAR "$work_dir" >&2
  exit 1
fi
echo "PASS: --timings rejects foreign directories and replaces its own artifact whole"
