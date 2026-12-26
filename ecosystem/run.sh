#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ecosystem_dir="$root/ecosystem"
cache_dir="$ecosystem_dir/.cache"
reports_dir="$ecosystem_dir/reports"
packages_file="$ecosystem_dir/packages.txt"
audit_corpus=""
check=false
local_only=false
tier=full
reports_out=""
timings_dir=""

usage() {
  cat <<'EOF'
Usage: ecosystem/run.sh [--check] [--local] [--manifest FILE]
                        [--ledger FILE] [--tier {fast,full}] [--reports-out DIR]
                        [--timings DIR]

  --check        Compare generated reports with committed snapshots.
  --local        Check only the locally vendored glue R/ sources; do not clone.
  --manifest F   Package manifest to use (default: ecosystem/packages.txt).
  --ledger F     Corpus ledger to reconcile against. Defaults to the manifest's
                 `# ledger:` directive, then docs/corpus/tidyverse-0.7.1.json.
  --tier T       fast = only the manifest's fast-tier (signal-dense) packages;
                 full = every package in the manifest (default).
  --reports-out D Export this successful non-local --check's fresh reports to
                  a new directory for ledger mutation tests; never a cache.
  --timings D    Write per-package wall and CPU time, peak RSS, and reports
                 to D (default: ecosystem/.cache/timings/<corpus>). D must be
                 new or an earlier timing artifact, which is replaced whole. Compare two artifacts with
                 `ecosystem/timing.py compare BASE HEAD`. Timing never enters
                 the committed reports, and it is written before the gates run.

A manifest may carry a `# ledger: <path-relative-to-repo>` directive selecting
the corpus its hermetic root reports reconcile against, and a `# === full tier`
marker separating the fast-tier packages from the rest. Ledgers coexist and are
selected explicitly by manifests (for example the strict docs/corpus/posit-0.9.0.json gate).
EOF
}

while (($#)); do
  case "$1" in
    --check) check=true ;;
    --local) local_only=true ;;
    --manifest) [[ $# -ge 2 ]] || { echo "ecosystem: --manifest requires a value" >&2; usage >&2; exit 2; }; packages_file="$2"; shift ;;
    --ledger) [[ $# -ge 2 ]] || { echo "ecosystem: --ledger requires a value" >&2; usage >&2; exit 2; }; audit_corpus="$2"; shift ;;
    --tier) [[ $# -ge 2 ]] || { echo "ecosystem: --tier requires a value" >&2; usage >&2; exit 2; }; tier="$2"; shift ;;
    --reports-out) [[ $# -ge 2 ]] || { echo "ecosystem: --reports-out requires a value" >&2; usage >&2; exit 2; }; reports_out="$2"; shift ;;
    # A trailing slash would put the sibling staging dir inside DIR; `.` and `..` cannot be renamed.
    --timings) [[ $# -ge 2 ]] || { echo "ecosystem: --timings requires a value" >&2; usage >&2; exit 2; }; timings_dir="${2%"${2##*[!/]}"}"; [[ -n "$timings_dir" && "$(basename -- "$timings_dir")" != "." && "$(basename -- "$timings_dir")" != ".." ]] || { echo "ecosystem: --timings needs a non-root directory path: $2" >&2; exit 2; }; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [[ -n "$reports_out" ]]; then
  if ! $check || $local_only || [[ -e "$reports_out" ]]; then
    echo "ecosystem: --reports-out needs a non-local --check and a new output directory" >&2
    exit 2
  fi
fi

if [[ "$tier" != "fast" && "$tier" != "full" ]]; then
  echo "ecosystem: --tier must be 'fast' or 'full' (got: $tier)" >&2
  exit 2
fi
if [[ ! -r "$packages_file" ]]; then
  echo "ecosystem: manifest not found or not readable: $packages_file" >&2
  exit 2
fi

# Reports from different manifests must coexist: several corpora contain the
# same package at different pinned commits. Only the built-in packages.txt uses
# historical unqualified names. Other manifests may declare a stable namespace;
# otherwise their content hash supplies a portable collision-safe identity.
manifest_path="$(cd "$(dirname "$packages_file")" && pwd -P)/$(basename "$packages_file")"
default_manifest="$(cd "$ecosystem_dir" && pwd -P)/packages.txt"
report_prefix=""
summary_prefix="SUMMARY"
if [[ "$manifest_path" != "$default_manifest" ]]; then
  corpus_slug="$(grep -m1 '^# namespace:[[:space:]]' "$packages_file" 2>/dev/null \
    | sed 's/^# namespace:[[:space:]]*//; s/[[:space:]]*$//' || true)"
  if [[ -z "$corpus_slug" ]]; then
    if command -v sha256sum >/dev/null 2>&1; then
      manifest_hash="$(sha256sum "$packages_file" | awk '{print $1}')"
    else
      manifest_hash="$(shasum -a 256 "$packages_file" | awk '{print $1}')"
    fi
    corpus_slug="manifest-${manifest_hash:0:12}"
  fi
  if ! [[ "$corpus_slug" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
    echo "ecosystem: invalid manifest namespace '$corpus_slug'" >&2
    exit 2
  fi
  report_prefix="$corpus_slug."
  summary_prefix="SUMMARY.$corpus_slug"
fi

# Resolve the ledger: an explicit --ledger wins; otherwise a manifest may
# declare its ledger with `# ledger: <relative-path>`; else default to the
# tidyverse ledger for backward compatibility.
if [[ -z "$audit_corpus" ]]; then
  directive="$(grep -m1 '^# ledger:[[:space:]]' "$packages_file" 2>/dev/null \
    | sed 's/^# ledger:[[:space:]]*//; s/[[:space:]]*$//' || true)"
  if [[ -n "$directive" ]]; then
    audit_corpus="$root/$directive"
  else
    audit_corpus="$root/docs/corpus/tidyverse-0.7.1.json"
  fi
fi

require_command() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "ecosystem: required command not found: $1" >&2
    exit 2
  }
}

require_command Rscript
require_command python3
if ! $local_only; then
  require_command git
fi

# Snapshots must not depend on which R packages are installed on the
# machine that generates them: disable ry's installed-library resolution.
export RY_NO_INSTALLED_LIBRARIES=1

mkdir -p "$cache_dir" "$reports_dir"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/ry-ecosystem.XXXXXX")"
trap 'rm -rf "$work_dir"' EXIT
generated_dir="$work_dir/reports"
mkdir -p "$generated_dir"

# Timing is a side artifact (#821): one unpinned run is nondeterministic, so it
# lives outside the reconciled reports and never decides an exit status.
if [[ -z "$timings_dir" ]]; then
  timings_dir="$cache_dir/timings/${corpus_slug:-tidyverse}"
  if $local_only; then timings_dir="$timings_dir-local"; fi
fi
# The artifact is replaced whole, so D must be new, empty, or an earlier
# artifact: a regular timings.tsv that starts with its `# ry:` line.
if [[ -e "$timings_dir" || -L "$timings_dir" ]] &&
  { [[ -L "$timings_dir" || ! -d "$timings_dir" || ! -r "$timings_dir" || ! -x "$timings_dir" ]] ||
    { [[ -n "$(ls -A "$timings_dir")" ]] &&
      { [[ -L "$timings_dir/timings.tsv" || ! -f "$timings_dir/timings.tsv" || ! -r "$timings_dir/timings.tsv" ]] ||
        [[ "$(head -c 6 "$timings_dir/timings.tsv")" != "# ry: " ]]; }; }; }; then
  echo "ecosystem: --timings needs a new directory or an earlier timing artifact: $timings_dir" >&2
  exit 2
fi
# Stage next to D so publishing is a rename; this also fails fast when the
# parent is not writable.
mkdir -p "$(dirname "$timings_dir")"
timings_work="$(mktemp -d "$timings_dir.tmp.XXXXXX")"
timings_old="$timings_dir.old.$$"
trap 'rm -rf "$work_dir" "$timings_work"' EXIT
mkdir -p "$timings_work/reports"
printf 'package\tsuite\twall_s\tcpu_s\tmax_rss_kib\tdiagnostics\n' > "$timings_work/timings.tsv"

if [[ -n "${RY_BINARY:-}" ]]; then
  binary="$RY_BINARY"
  if [[ ! -x "$binary" ]]; then
    echo "ecosystem: RY_BINARY is not executable: $binary" >&2
    exit 2
  fi
else
  require_command cargo
  require_command python3
  # Always ask Cargo for the current release binary. Checking only whether the
  # path exists can silently run an executable built from an older checkout,
  # then regenerate reviewed reports that disagree with clean CI. Resolve the
  # executable from Cargo's artifact stream so CARGO_TARGET_DIR, configured
  # target directories, and explicit build targets cannot redirect it behind
  # this script's back.
  binary="$(
    cargo build --release --locked -p ry-cli --bin ry \
      --manifest-path "$root/Cargo.toml" \
      --message-format=json-render-diagnostics |
      python3 -c '
import json
import sys

executable = None
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-message":
        rendered = message.get("message", {}).get("rendered")
        if rendered:
            sys.stderr.write(rendered)
    target = message.get("target", {})
    if (
        message.get("reason") == "compiler-artifact"
        and target.get("name") == "ry"
        and "bin" in target.get("kind", [])
        and message.get("executable")
    ):
        executable = message["executable"]
if executable is None:
    sys.stderr.write("ecosystem: Cargo did not report the ry executable\n")
    raise SystemExit(1)
print(executable)
'
  )"
fi

write_report() {
  local json="$1"
  local package_dir="$2"
  local stable_path="$3"
  local full_path="$4"

  python3 - "$json" "$package_dir" "$stable_path" "$full_path" <<'PY'
import json
import os
import re
import sys

json_path, package_dir, stable_path, full_path = sys.argv[1:5]
package_dir = os.path.realpath(package_dir).replace("\\", "/")
prefix_dir = package_dir + "/"

with open(json_path, "r", encoding="utf-8") as fh:
    diagnostics = json.load(fh)

stable = []
full = []
for diagnostic in diagnostics:
    raw_path = diagnostic["path"]
    try:
        absolute = os.path.realpath(raw_path).replace("\\", "/")
    except OSError:
        absolute = raw_path.replace("\\", "/")
    if absolute.startswith(prefix_dir):
        relative = absolute[len(prefix_dir):]
    else:
        relative = re.sub(r"^\./", "", raw_path)
    prefix = f"{relative}:{diagnostic['line']}:{diagnostic['column']} {diagnostic['code']}"
    stable.append(prefix)
    message = re.sub(r"[ \t\r\n\f\v]+", " ", str(diagnostic["message"]).strip(" \t\r\n\f\v"))
    full.append(f"{prefix} {message}")

def write_sorted(lines, path):
    with open(path, "wb") as fh:
        if lines:
            encoded = sorted(line.encode("utf-8") for line in lines)
            fh.write(b"\n".join(encoded) + b"\n")

write_sorted(stable, stable_path)
write_sorted(full, full_path)
PY
}

run_suite() {
  local name="$1"
  local package_dir="$2"
  local target="$3"
  local report_stem="$4"
  local suite_label="$5"
  local suite="$6"
  local json="$work_dir/$report_stem.json"
  local measured

  echo "ecosystem: checking $name ($suite_label)"
  measured="$(python3 "$ecosystem_dir/timing.py" run "$json" -- \
    "$binary" check --output-format json --exit-zero "$target")"
  write_report \
    "$json" \
    "$package_dir" \
    "$generated_dir/$report_stem.txt" \
    "$generated_dir/$report_stem.full.txt"
  processed_reports+=("$report_stem")
  cp "$generated_dir/$report_stem.txt" "$timings_work/reports/$name.$suite.txt"
  printf '%s\t%s\t%s\t%s\n' "$name" "$suite" "$measured" \
    "$(wc -l < "$generated_dir/$report_stem.txt" | tr -d ' ')" >> "$timings_work/timings.tsv"
}

processed_packages=()
processed_reports=()
root_packages=()
all_names=()
# Pre-validate the entire manifest for slug collisions, including entries
# past the full-tier marker that --tier fast would skip.
while IFS= read -r line; do
  case "$line" in *"=== full tier"*) continue ;; esac
  IFS=$'\t' read -r slug _ <<< "$line"
  [[ -z "${slug:-}" || "$slug" == \#* ]] && continue
  for seen in "${all_names[@]:0}"; do
    if [[ "$seen" == "$slug" ]]; then
      echo "ecosystem: duplicate package slug '$slug' in $packages_file; manifests must be collision-safe" >&2
      exit 1
    fi
  done
  all_names+=("$slug")
done < "$packages_file"

# Read the raw line first so we can honour the manifest's tier marker (a
# `# === full tier` comment).
while IFS= read -r raw || [[ -n "${raw:-}" ]]; do
  case "$raw" in
    *"=== full tier"*)
      # Everything after this marker is the full tier only.
      if [[ "$tier" == "fast" ]]; then
        break
      fi
      continue
      ;;
  esac
  # Inline trailing comments (tier/star notes) live in a 4th tab column.
  IFS=$'\t' read -r name url pinned_ref _ <<< "$raw"
  [[ -z "${name:-}" || "$name" == \#* ]] && continue
  if [[ -z "${url:-}" || -z "${pinned_ref:-}" ]]; then
    echo "ecosystem: manifest entry for '$name' needs a URL and a pinned ref" >&2
    exit 1
  fi
  # The corpus is a regression benchmark: a ledger reconciles diagnostic
  # identities against the exact source that produced them. A branch name
  # or tag can move upstream, which would silently re-point the benchmark
  # and make a ledger delta unattributable. Only a full commit ID pins.
  if ! [[ "$pinned_ref" =~ ^[0-9a-f]{40}$ ]]; then
    echo "ecosystem: manifest entry for '$name' pins '$pinned_ref'; a corpus entry needs a full 40-character commit ID, not a branch or tag" >&2
    exit 1
  fi
  if $local_only; then
    if [[ "$name" != "glue" ]]; then
      continue
    fi
    package_dir="$root/crates/ry-checker/testdata/vendor/glue"
  else
    package_dir="$cache_dir/$name"
    if [[ ! -d "$package_dir/.git" ]]; then
      echo "ecosystem: cloning $name"
      rm -rf "$package_dir"
      if ! git clone --filter=blob:none --no-checkout "$url" "$package_dir"; then
        rm -rf "$package_dir"
        exit 1
      fi
    fi
    # A full immutable pin already in this clone needs no refetch. Disable
    # promisor lazy fetching for the probe; checkout may still need the remote
    # for trees or blobs omitted by a partial clone.
    if [[ "$(GIT_NO_LAZY_FETCH=1 git -C "$package_dir" cat-file -t "$pinned_ref" 2>/dev/null || true)" != commit ]]; then
      echo "ecosystem: fetching $name at $pinned_ref"
      git -C "$package_dir" fetch --depth 1 origin "$pinned_ref"
    fi
    status_out=""
    if [[ "$(git -C "$package_dir" rev-parse HEAD 2>/dev/null || true)" != "$pinned_ref" ]] ||
      ! status_out="$(git -C "$package_dir" status --porcelain --untracked-files=all)" ||
      [[ -n "$status_out" ]]; then
      git -C "$package_dir" checkout --detach --force "$pinned_ref"
    fi
    git -C "$package_dir" clean -fdx
  fi

  if [[ ! -d "$package_dir/R" ]]; then
    echo "ecosystem: $name has no R/ directory at $pinned_ref" >&2
    exit 1
  fi

  run_suite "$name" "$package_dir" "$package_dir/R" "$report_prefix$name" "R/" R
  if ! $local_only; then
    run_suite "$name" "$package_dir" "$package_dir" "$report_prefix$name.root" "package root" root
    root_packages+=("$name")
  fi
  processed_packages+=("$name")
done < "$packages_file"

if ((${#processed_packages[@]} == 0)); then
  echo "ecosystem: no packages were processed" >&2
  exit 1
fi

{
  printf '# ry: %s\n' "$("$binary" --version | head -n1)"
  printf '# manifest: %s (tier %s)\n' "${corpus_slug:-tidyverse}" "$tier"
  cat "$timings_work/timings.tsv"
} > "$timings_work/timings.tsv.tmp"
mv "$timings_work/timings.tsv.tmp" "$timings_work/timings.tsv"
# Swap whole generations: readers see the old or the new artifact, never a mix.
# The old generation stays out of the EXIT trap and comes back if the swap fails.
if [[ -e "$timings_dir" ]]; then mv "$timings_dir" "$timings_old"; fi
if ! mv "$timings_work" "$timings_dir"; then
  if [[ -e "$timings_old" ]]; then mv "$timings_old" "$timings_dir"; fi
  exit 1
fi
# The new artifact is in place; a leftover old one must not fail the gates.
rm -rf "$timings_old" 2>/dev/null ||
  echo "ecosystem: warning: could not remove the previous timing artifact $timings_old" >&2
echo "ecosystem: timings written to $timings_dir/timings.tsv"

generate_summary() {
  local suffix="$1"
  local output_name="$2"
  local scope_description="$3"
  local summary_input="$work_dir/summary-input-${output_name//[^A-Za-z0-9]/-}"
  mkdir -p "$summary_input"
  if compgen -G "$reports_dir/*.txt" >/dev/null; then
    cp "$reports_dir"/*.txt "$summary_input/"
  fi
  for report_stem in "${processed_reports[@]}"; do
    cp "$generated_dir/$report_stem.txt" "$summary_input/$report_stem.txt"
  done

  Rscript - "$packages_file" "$summary_input" "$generated_dir/$output_name" "$suffix" "$scope_description" "$report_prefix" <<'RS'
args <- commandArgs(trailingOnly = TRUE)
packages_file <- args[[1]]
reports_dir <- args[[2]]
output_path <- args[[3]]
suffix <- args[[4]]
scope_description <- args[[5]]
report_prefix <- args[[6]]

raw <- readLines(packages_file, encoding = "UTF-8", warn = FALSE)
raw <- raw[nzchar(raw) & !startsWith(raw, "#")]
package_order <- vapply(strsplit(raw, "\t", fixed = TRUE), `[[`, character(1), 1L)

counts <- list()
for (package in package_order) {
  report <- file.path(reports_dir, paste0(report_prefix, package, suffix, ".txt"))
  if (!file.exists(report)) next
  entries <- readLines(report, encoding = "UTF-8", warn = FALSE)
  entries <- entries[nzchar(entries)]
  codes <- vapply(strsplit(entries, "[ \t]+"), `[[`, character(1), 2L)
  counts[[package]] <- table(codes)
}

all_codes <- unique(unlist(lapply(counts, names), use.names = FALSE))
if (length(all_codes)) all_codes <- sort(all_codes, method = "radix")
packages <- names(counts)
lines <- c(
  "# Ecosystem diagnostic summary",
  "",
  scope_description,
  "",
  "Counts are generated from the committed message-free reports.",
  "",
  paste0("| Rule | ", paste(packages, collapse = " | "), " | Total |"),
  paste0("| :--- | ", paste(rep("---:", length(packages)), collapse = " | "), " | ---: |")
)
for (code in all_codes) {
  values <- vapply(packages, function(package) {
    count <- counts[[package]][code]
    if (is.na(count)) 0L else as.integer(count)
  }, integer(1))
  lines <- c(lines, paste0(
    "| ", code, " | ", paste(values, collapse = " | "), " | ", sum(values), " |"
  ))
}
if (!length(all_codes)) {
  lines <- c(lines, "", "No diagnostics were emitted by the available package snapshots.")
}
handle <- file(output_path, open = "wb")
writeLines(lines, handle, sep = "\n", useBytes = TRUE)
close(handle)
RS
}

generate_summary "" "$summary_prefix.md" \
  "Production-source suite: each package's \`R/\` directory only."
if ! $local_only; then
  generate_summary ".root" "$summary_prefix.root.md" \
    "Package-root suite: production, tests, and other checked R sources."
fi

# Each ledger pins every diagnostic identity in the audited packages' hermetic
# root reports rather than an aggregate count, so removing one finding cannot
# be mistaken for removing another. Missing and unowned identities fail. The
# gating logic lives in ecosystem/reconcile.R, unit-tested by
# test-reconciliation.R.
if ! $local_only; then
  [[ -f "$audit_corpus" ]] || {
    echo "ecosystem: audit corpus not found: $audit_corpus" >&2
    exit 1
  }
  Rscript "$ecosystem_dir/reconcile-reports.R" \
    "$audit_corpus" "$generated_dir" "$report_prefix" "${root_packages[@]}"
fi

# The identity ledger intentionally omits prose. The companion Posit message
# ledger is regenerated from the same production JSON diagnostics and keyed by
# those reviewed identities, making message/fix drift a readable review diff.
# Compare normalized full paths: a different ledger with the same basename must
# never update or check the canonical Posit message ledger.
if ! $local_only; then
  posit_corpus="$root/docs/corpus/posit-0.9.0.json"
  audit_corpus_path="$(cd "$(dirname "$audit_corpus")" && pwd -P)/$(basename "$audit_corpus")"
  posit_corpus_path="$(cd "$(dirname "$posit_corpus")" && pwd -P)/$(basename "$posit_corpus")"
  if [[ "$audit_corpus_path" == "$posit_corpus_path" ]]; then
    require_command python3
    message_mode=update
    $check && message_mode=check
    python3 "$ecosystem_dir/posit_messages.py" "$message_mode" \
      --ledger "$audit_corpus" \
      --messages "$root/docs/corpus/posit-messages-0.9.json" \
      --json-dir "$work_dir" \
      --report-prefix "$report_prefix" \
      "${root_packages[@]}"
  fi
fi

# Parse differential (#841): GNU R's parse() and ry's RY000 must agree on
# whether each .R file of the processed packages parses. A manifest may add
# pinned source trees with `# parse-source: <name> <url> <commit> <dir>...`
# (tab-separated); only their .R files under the listed directories are
# fetched. The ledger ratchets counts and every disagreeing file.
if ! $local_only; then
  require_command python3
  parse_sources=()
  for name in "${root_packages[@]}"; do
    parse_sources+=("$name=$cache_dir/$name")
  done
  while IFS=$'\t' read -r _ name url pinned_ref dirs; do
    if ! [[ "$pinned_ref" =~ ^[0-9a-f]{40}$ ]] || [[ -z "$dirs" ]]; then
      echo "ecosystem: parse-source '$name' needs a URL, a full commit ID, and directories" >&2
      exit 1
    fi
    source_dir="$cache_dir/.parse-sources/$name"
    patterns=()
    for dir in $dirs; do
      patterns+=("/$dir/**/*.R" "/$dir/**/*.r")
    done
    if [[ "$(git -C "$source_dir" rev-parse HEAD 2>/dev/null || true)" != "$pinned_ref" ]] ||
      [[ "$(git -C "$source_dir" sparse-checkout list 2>/dev/null || true)" != "$(printf '%s\n' "${patterns[@]}")" ]]; then
      echo "ecosystem: fetching parse source $name at $pinned_ref"
      rm -rf "$source_dir"
      git init -q "$source_dir"
      git -C "$source_dir" sparse-checkout set --no-cone "${patterns[@]}"
      git -C "$source_dir" fetch -q --depth 1 --filter=blob:none "$url" "$pinned_ref"
      git -C "$source_dir" checkout -q --detach FETCH_HEAD
    fi
    parse_sources+=("$name=$source_dir")
  done < <(grep '^# parse-source:[[:space:]]' "$packages_file" || true)
  parse_mode=update
  $check && parse_mode=check
  python3 "$ecosystem_dir/parse_differential.py" "$parse_mode" \
    --binary "$binary" \
    --ledger "$root/docs/corpus/parse-differential.json" \
    --corpus "${corpus_slug:-tidyverse}" \
    "${parse_sources[@]}"
fi

summary_names=("$summary_prefix.md")
if ! $local_only; then
  summary_names+=("$summary_prefix.root.md")
fi

if ! $check; then
  for report_stem in "${processed_reports[@]}"; do
    cp "$generated_dir/$report_stem.txt" "$reports_dir/$report_stem.txt"
    cp "$generated_dir/$report_stem.full.txt" "$reports_dir/$report_stem.full.txt"
  done
  for summary_name in "${summary_names[@]}"; do
    cp "$generated_dir/$summary_name" "$reports_dir/$summary_name"
  done
  echo "ecosystem: updated reports for ${processed_packages[*]}"
  exit 0
fi

drift=0
for report_name in "${processed_reports[@]/%/.txt}" "${summary_names[@]}"; do
  expected="$reports_dir/$report_name"
  actual="$generated_dir/$report_name"
  if [[ ! -f "$expected" ]] || ! cmp -s "$expected" "$actual"; then
    echo "ecosystem: report drift for $report_name" >&2
    if [[ -f "$expected" ]]; then
      diff -u "$expected" "$actual" || true
    else
      diff -u /dev/null "$actual" || true
    fi
    drift=1
  fi
done

if ((drift)); then
  echo "ecosystem: regenerate reports with ecosystem/run.sh and commit them" >&2
  exit 1
fi
echo "ecosystem: committed reports are current"

if [[ -n "$reports_out" ]]; then
  mkdir -- "$reports_out"
  cp "$generated_dir"/*.txt "$reports_out/"
  printf '%s\n' "$report_prefix" > "$reports_out/report-prefix.txt"
  printf '%s\n' "${root_packages[@]}" > "$reports_out/packages.txt"
fi
