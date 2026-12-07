#!/usr/bin/env bash
# Prints the app version and fails if Packager.toml does not match `[workspace.package] version` in
# Cargo.toml. With an argument (a tag such as v1.2.3, or 1.2.3) it must match that too.
# Usage (repo root): scripts/check-version.sh [vX.Y.Z]
set -euo pipefail
cd "$(dirname "$0")/.."

workspace=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)
packager=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Packager.toml | head -1)
tag="${1:-}"
tag="${tag#v}"

echo "Cargo.toml workspace=$workspace Packager.toml=$packager${tag:+ tag=$tag}" >&2
if [ -z "$workspace" ] || [ "$workspace" != "$packager" ] || { [ -n "$tag" ] && [ "$tag" != "$workspace" ]; }; then
  echo "error: version mismatch (see above)" >&2
  exit 1
fi
echo "$workspace"
