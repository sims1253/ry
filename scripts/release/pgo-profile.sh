#!/usr/bin/env bash
# Train a profile-guided optimization (PGO) profile for one release target.
# Usage: pgo-profile.sh <target>
#
# The release workflow runs this before `dist build` on each
# build-local-artifacts runner (.github/build-setup.yml). It builds an
# instrumented `ry` with the dist profile, runs `ry check` on the in-repo
# corpus (crates/ry-checker/testdata: the vendored packages and the
# top-level *.R files), and merges the profile. Under GitHub Actions it
# then sets RUSTFLAGS=-Cprofile-use=... for the following steps, and dist
# keeps that and adds its own flags. Elsewhere it prints the RUSTFLAGS
# line to export before `dist build`.
#
# Builds always pass --target, so RUSTFLAGS reach neither build scripts
# (ry-typeshed's build.rs) nor proc macros.
#
# llvm-profdata comes from rustup's llvm-tools component, which matches
# rustc's LLVM. PACKAGES_INSTALL, if set, is dist's per-target install
# command (musl-tools for the musl targets, which compile C code).
set -euo pipefail

# RUSTFLAGS goes to the whole job, so a job that builds several targets
# would hand one target's profile to all of them.
if [[ $# -ne 1 || $1 == *[[:space:]]* ]]; then
  echo "pgo-profile.sh: expected one target, got '$*'" >&2
  exit 2
fi
target=$1
host=$(rustc -vV | sed -n 's/^host: //p')

# A runner of another architecture cannot run the instrumented binary
# (dist cross-compiles aarch64-pc-windows-msvc and armv7 on x64 runners),
# except x86_64-apple-darwin on arm64 macOS via Rosetta.
if [[ ${target%%-*} != "${host%%-*}" && ! ($target == x86_64-apple-darwin && $host == aarch64-apple-darwin) ]]; then
  echo "Skipping PGO for $target: cross-compiled on $host, cannot run here" >&2
  exit 0
fi

cd "$(dirname "$0")/../.."
work=${RUNNER_TEMP:-$PWD/target}/ry-pgo
exe=
if [[ $target == *-windows-* ]]; then
  # rustc and llvm-profdata take Windows paths, not Git Bash's /d/a/...
  work=$(cygpath -m "$work")
  exe=.exe
fi
rm -rf "$work"
mkdir -p "$work/raw"

if [[ -n ${PACKAGES_INSTALL:-} ]]; then
  bash -c "$PACKAGES_INSTALL"
fi
rustup component add llvm-tools
rustup target add "$target"
profdata=$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata$exe

# The flags cargo-dist 0.32 adds for these targets (src/build/cargo.rs),
# so the instrumented build compiles the same code as the release build.
# This mirrors dist-workspace.toml as it stands: msvc-crt-static at its
# default (true) and one `cargo build -p ry-cli` per target
# (precise-builds = true). Re-check both when cargo-dist-version or those
# settings change; nothing else would notice the drift.
dist_flags=()
case "$target" in
  *-windows-msvc) dist_flags=(-Ctarget-feature=+crt-static) ;;
  *-musl) dist_flags=(-Ctarget-feature=+crt-static -Clink-self-contained=yes) ;;
esac

join_encoded_flags() {
  local IFS=$'\x1f'
  printf '%s' "$*"
}

shell_quote_single() {
  printf "'%s'" "${1//\'/\'\\\'\'}"
}

raw_base_flags=()
if [[ -n ${CARGO_ENCODED_RUSTFLAGS+x} ]]; then
  if [[ -n $CARGO_ENCODED_RUSTFLAGS ]]; then
    IFS=$'\x1f' read -r -d '' -a raw_base_flags < <(printf '%s\0' "$CARGO_ENCODED_RUSTFLAGS") || true
  fi
elif [[ -n ${RUSTFLAGS:-} ]]; then
  IFS=$' \t\n' read -r -d '' -a raw_flags < <(printf '%s\0' "$RUSTFLAGS") || true
  for flag in ${raw_flags[@]+"${raw_flags[@]}"}; do
    flag="${flag#"${flag%%[![:space:]]*}"}"
    flag="${flag%"${flag##*[![:space:]]}"}"
    [[ -n $flag ]] && raw_base_flags+=("$flag")
  done
fi

# Drop stale profile flags so re-running this script after eval'ing its export
# does not pass a deleted -Cprofile-use= path into the training build.
base_flags=()
for flag in ${raw_base_flags[@]+"${raw_base_flags[@]}"}; do
  if [[ $flag == -Cprofile-use=* || $flag == -Cprofile-generate=* ]]; then
    continue
  fi
  if (( ${#base_flags[@]} > 0 )) && [[ ${base_flags[${#base_flags[@]}-1]} == -C && ( $flag == profile-use=* || $flag == profile-generate=* ) ]]; then
    unset 'base_flags[${#base_flags[@]}-1]'
    continue
  fi
  base_flags+=("$flag")
done

gen_flags=(${base_flags[@]+"${base_flags[@]}"} ${dist_flags[@]+"${dist_flags[@]}"} "-Cprofile-generate=$work/raw")
# The instrumented binary is only used to collect edge counts and is deleted
# right after merging the profile. Thin LTO + parallel codegen cuts the
# training build by ~3x while keeping full fat LTO + codegen-units=1 on the
# final shipped `dist build` binary.
CARGO_ENCODED_RUSTFLAGS="$(join_encoded_flags "${gen_flags[@]}")" \
  CARGO_TARGET_DIR="$work/target" \
  CARGO_PROFILE_DIST_LTO=thin \
  CARGO_PROFILE_DIST_CODEGEN_UNITS=16 \
  cargo build --profile dist --locked -p ry-cli --target "$target"
ry=$work/target/$target/dist/ry$exe

# macOS runners do not ship GNU `timeout`; fall back to `gtimeout` or Python.
run_with_timeout() {
  local secs=$1
  shift
  if command -v timeout > /dev/null 2>&1; then
    timeout "$secs" "$@"
  elif command -v gtimeout > /dev/null 2>&1; then
    gtimeout "$secs" "$@"
  else
    python3 -c 'import subprocess, sys
try:
    r = subprocess.run(sys.argv[2:], timeout=int(sys.argv[1])).returncode
except subprocess.TimeoutExpired:
    sys.stderr.write(f"pgo-profile.sh: command timed out after {sys.argv[1]}s\n")
    sys.exit(124)
sys.exit(128 - r if r < 0 else r)' "$secs" "$@"
  fi
}

# One run per package, so each is checked with its DESCRIPTION and
# NAMESPACE; then the loose scripts. --exit-zero: findings are expected,
# a crash is not. A run takes seconds; a timeout stops a hung one from
# holding the release (dist 0.32 drops a setup step's timeout-minutes).
train() {
  RY_NO_INSTALLED_LIBRARIES=1 run_with_timeout 600 "$ry" check --exit-zero --output-format concise "$@" > /dev/null
}
testdata=crates/ry-checker/testdata
for pkg in "$testdata"/vendor/*/; do
  train "$pkg"
done
# Batch loose test scripts to stay well below Win32's 32,767-char CreateProcess limit.
(
  cd "$testdata"
  shopt -s nullglob
  batch=()
  batch_chars=0
  for file in ./*.R; do
    if (( ${#batch[@]} > 0 && batch_chars + ${#file} + 1 > 8000 )); then
      train "${batch[@]}"
      batch=()
      batch_chars=0
    fi
    batch+=("$file")
    batch_chars=$((batch_chars + ${#file} + 1))
  done
  if (( ${#batch[@]} > 0 )); then
    train "${batch[@]}"
  fi
)

"$profdata" merge -o "$work/ry.profdata" "$work/raw"
rm -rf "$work/target" "$work/raw"

if [[ -n ${CARGO_ENCODED_RUSTFLAGS+x} || $work == *[[:space:]]* ]]; then
  # Cargo splits RUSTFLAGS on whitespace and ignores it when CARGO_ENCODED_RUSTFLAGS
  # is set, so include dist_flags alongside the profile path.
  use_flags=(${base_flags[@]+"${base_flags[@]}"} ${dist_flags[@]+"${dist_flags[@]}"} "-Cprofile-use=$work/ry.profdata")
  out_var=CARGO_ENCODED_RUSTFLAGS
  out_val=$(join_encoded_flags "${use_flags[@]}")
else
  # Deliberately omit dist_flags here: with plain RUSTFLAGS, dist appends its
  # own target flags and cargo honors both (encoded flags override plain RUSTFLAGS).
  use_flags=(${base_flags[@]+"${base_flags[@]}"} "-Cprofile-use=$work/ry.profdata")
  out_var=RUSTFLAGS
  out_val=$(IFS=' '; printf '%s' "${use_flags[*]}")
fi
if [[ -n ${GITHUB_ENV:-} ]]; then
  if [[ $out_val == *$'\n'* ]]; then
    eof="RY_PGO_EOF_$$"
    while [[ $out_val == *"$eof"* ]]; do eof="${eof}_X"; done
    printf '%s<<%s\n%s\n%s\n' "$out_var" "$eof" "$out_val" "$eof" >> "$GITHUB_ENV"
  else
    printf '%s=%s\n' "$out_var" "$out_val" >> "$GITHUB_ENV"
  fi
  echo "Release build for $target uses -Cprofile-use=$work/ry.profdata ($out_var: ${use_flags[*]})"
else
  printf 'export %s=%s\n' "$out_var" "$(shell_quote_single "$out_val")"
fi
