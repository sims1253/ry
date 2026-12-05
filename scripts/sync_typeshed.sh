#!/usr/bin/env bash
set -euo pipefail

checkout=${1:-../r-typeshed}
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
vendor="$repo_root/crates/ry-typeshed/vendor"
# The audited release of each stub (#811). It lives beside vendor/, which
# holds only stubs and their provenance.
versions="$checkout/upstream-versions.json"
if [[ ! -f $versions ]]; then
  echo "sync_typeshed: $versions is missing" >&2
  exit 1
fi
# Fail fast on a malformed versions file before staging and compiling.
python3 - "$versions" <<'PY'
import json, pathlib, sys
versions_path = pathlib.Path(sys.argv[1])
try:
    data = json.loads(versions_path.read_text(encoding="utf-8"))
except (OSError, ValueError) as exc:
    sys.exit(f"sync_typeshed: {versions_path} is not valid JSON: {exc}")
if not isinstance(data, dict) or not all(
    isinstance(k, str) and isinstance(v, str) and v for k, v in data.items()
):
    sys.exit(f"sync_typeshed: {versions_path} must be a JSON object of non-empty string versions")
PY
commit=$(git -C "$checkout" rev-parse --verify HEAD 2>/dev/null) || commit=UNAVAILABLE
tree_state=clean
if [[ -n $(git -C "$checkout" status --porcelain 2>/dev/null) ]]; then
  tree_state=dirty
fi
stubs_sha256=$(
  cd "$checkout/stubs"
  find . -type f -print0 \
    | LC_ALL=C sort -z \
    | xargs -0 sha256sum \
    | sha256sum \
    | cut -d' ' -f1
)

# Validate a staged copy before replacing the snapshot. vendor/ is tracked,
# so `git checkout crates/ry-typeshed/vendor crates/ry-typeshed/upstream-versions.json`
# recovers an interrupted sync.
staged=$(mktemp -d "${vendor}.XXXXXX")
trap 'rm -rf "$staged"' EXIT
cp -R "$checkout/stubs/." "$staged/"
cat > "$staged/SOURCE" <<EOF
repository: https://github.com/sims1253/r-typeshed
commit: $commit
tree-state: $tree_state
stubs-sha256: $stubs_sha256
EOF

cargo run --manifest-path "$repo_root/Cargo.toml" -p ry-cli -- \
  typeshed validate "$staged"

python3 - "$versions" "$staged" <<'PY'
import json, pathlib, sys
versions_path = pathlib.Path(sys.argv[1])
staged_dir = pathlib.Path(sys.argv[2])
data = json.loads(versions_path.read_text(encoding="utf-8"))
missing = []
for stub in sorted(staged_dir.glob("*/*.json")):
    pkg = json.loads(stub.read_text(encoding="utf-8")).get("package")
    if pkg and pkg not in data:
        missing.append(pkg)
if missing:
    sys.exit(f"sync_typeshed: {versions_path} is missing staged package(s): {', '.join(missing)}")
PY

# Validation may compile ry-typeshed against the old vendor after staging.
# Cargo checks include_str! inputs by mtime; refresh the shared embedded
# provenance file so the next build cannot reuse that older snapshot.
touch "$staged/SOURCE"

rm -rf "$vendor"
mv "$staged" "$vendor"
cp "$versions" "$repo_root/crates/ry-typeshed/upstream-versions.json"
