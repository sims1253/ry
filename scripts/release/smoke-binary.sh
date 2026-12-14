#!/usr/bin/env bash
# Start one cargo-dist release binary before upload: `ry --version` must
# name the workspace version, and `ry check` must report RY040 with exit
# code 1 on the release runbook's manual smoke fixture.
# Usage: smoke-binary.sh <target> <artifacts-dir>
set -euo pipefail

target=$1
artifacts=$2

case "$target" in
  # dist cross-compiles these on a runner of another architecture (x64
  # windows-2022 and ubuntu-22.04), which cannot start them.
  aarch64-pc-windows-msvc | armv7-unknown-linux-gnueabihf)
    echo "Skipping $target: cross-compiled, cannot run on this runner"
    exit 0
    ;;
esac

# Extract a Windows .zip archive without assuming `unzip` is on PATH (newer
# GitHub Actions windows-2022 images omit `unzip` from Git Bash).
extract_zip() {
  local archive=$1
  local dest=$2
  local ps=
  if command -v unzip > /dev/null 2>&1; then
    unzip -q "$archive" -d "$dest"
    return
  fi
  if command -v powershell.exe > /dev/null 2>&1; then
    ps=powershell.exe
  elif command -v pwsh > /dev/null 2>&1; then
    ps=pwsh
  fi
  if [[ -n $ps ]]; then
    local win_archive=$archive
    local win_dest=$dest
    if command -v cygpath > /dev/null 2>&1; then
      win_archive=$(cygpath -aw "$archive")
      win_dest=$(cygpath -aw "$dest")
    fi
    # shellcheck disable=SC2016
    RY_SMOKE_ARCHIVE=$win_archive RY_SMOKE_DEST=$win_dest \
      "$ps" -NoProfile -NonInteractive -Command \
      '$ErrorActionPreference = "Stop"; Expand-Archive -LiteralPath $env:RY_SMOKE_ARCHIVE -DestinationPath $env:RY_SMOKE_DEST -Force'
  elif command -v python3 > /dev/null 2>&1; then
    python3 -m zipfile -e "$archive" "$dest"
  elif command -v python > /dev/null 2>&1; then
    python -m zipfile -e "$archive" "$dest"
  else
    echo "::error::$target: no zip extractor found (tried unzip, powershell.exe, pwsh, python3, python)"
    exit 1
  fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [[ $target == *-windows-* ]]; then
  extract_zip "$artifacts/ry-cli-$target.zip" "$work"
  ry=$work/ry.exe
else
  tar -xzf "$artifacts/ry-cli-$target.tar.gz" -C "$work"
  ry=$work/ry-cli-$target/ry
fi

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
status=0
actual=$("$ry" --version) || status=$?
echo "$actual"
if [[ $status != 0 ]]; then
  echo "::error::$target: the binary failed to start (--version exited with code $status)"
  exit 1
fi
if [[ $actual != "ry $version" ]]; then
  echo "::error::$target: expected 'ry $version' from --version, got '$actual'"
  exit 1
fi

# A fresh folder, so no ry.toml or DESCRIPTION above it changes the result.
mkdir "$work/smoke"
printf 'x <- "hello"\nx + 1L\n' > "$work/smoke/smoke.R"
status=0
output=$(cd "$work/smoke" && "$ry" check smoke.R 2>&1) || status=$?
echo "$output"
if [[ $status != 1 || $output != *"smoke.R:2:1: error: [RY040]"* ]]; then
  echo "::error::$target: expected RY040 at smoke.R:2:1 and exit code 1, got exit code $status"
  exit 1
fi
echo "$target: smoke check passed"
