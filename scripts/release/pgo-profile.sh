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

# The instrumented binary segfaults on exit on the macos-15 runners,
# even for `ry --version`, with and without strip and LTO (#854).
if [[ $target == *-apple-darwin ]]; then
  echo "Skipping PGO for $target: the instrumented binary crashes on macOS" >&2
  exit 0
fi
# A runner of another architecture cannot run the instrumented binary
# (dist cross-compiles aarch64-pc-windows-msvc and armv7 on x64 runners).
if [[ ${target%%-*} != "${host%%-*}" ]]; then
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
dist_flags=
case "$target" in
  *-windows-msvc) dist_flags="-Ctarget-feature=+crt-static " ;;
  *-musl) dist_flags="-Ctarget-feature=+crt-static -Clink-self-contained=yes " ;;
esac

RUSTFLAGS="$dist_flags-Cprofile-generate=$work/raw" CARGO_TARGET_DIR="$work/target" \
  cargo build --profile dist --locked -p ry-cli --target "$target"
ry=$work/target/$target/dist/ry$exe

# One run per package, so each is checked with its DESCRIPTION and
# NAMESPACE; then the loose scripts. --exit-zero: findings are expected,
# a crash is not. A run takes seconds; `timeout` stops a hung one from
# holding the release (dist 0.32 drops a setup step's timeout-minutes).
train() { timeout 600 "$ry" check --exit-zero --output-format concise "$@" > /dev/null; }
testdata=crates/ry-checker/testdata
for pkg in "$testdata"/vendor/*/; do
  train "$pkg"
done
(cd "$testdata" && train ./*.R)

"$profdata" merge -o "$work/ry.profdata" "$work/raw"
rm -rf "$work/target"

flags="-Cprofile-use=$work/ry.profdata"
if [[ -n ${GITHUB_ENV:-} ]]; then
  echo "RUSTFLAGS=$flags" >> "$GITHUB_ENV"
  echo "Release build for $target uses $flags"
else
  echo "export RUSTFLAGS='$flags'"
fi
