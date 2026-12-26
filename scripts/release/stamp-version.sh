#!/usr/bin/env bash
set -euo pipefail

# Stamps a release version over the `0.0.0` placeholder that `main` carries, in Cargo.toml
# (`[workspace.package]`), Cargo.lock (the workspace crates), and npm/npm-reflink/package.json.
# Versions are never committed; the release workflow runs this in each job's checkout.
#
# Usage: scripts/release/stamp-version.sh VERSION

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
readonly PLACEHOLDER="0.0.0"

die() {
  printf 'stamp-version: %s\n' "$*" >&2
  exit 1
}

[ "$#" -eq 1 ] || die "usage: scripts/release/stamp-version.sh VERSION"
version="$1"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "'$version' is not a version"

cargo_toml="${REPO_ROOT}/Cargo.toml"
cargo_lock="${REPO_ROOT}/Cargo.lock"
package_json="${REPO_ROOT}/npm/npm-reflink/package.json"

# Refuse anything but the placeholder, so a stamped or hand-edited tree is never released under
# a version it does not carry.
replace_once() {
  local file="$1" from="$2" to="$3" count
  count="$(grep -c -x -F -- "$from" "$file" || true)"
  [ "$count" = 1 ] || die "expected exactly one line '$from' in $file, found ${count}"
  local tmp="${file}.stamp-tmp"
  awk -v from="$from" -v to="$to" '$0 == from { print to; next } { print }' "$file" >"$tmp"
  mv "$tmp" "$file"
}

# Cargo.toml: only the `[workspace.package]` version line is a bare `version = "..."` at column 0.
replace_once "$cargo_toml" "version = \"${PLACEHOLDER}\"" "version = \"${version}\""
replace_once "$package_json" "  \"version\": \"${PLACEHOLDER}\"," "  \"version\": \"${version}\","

# Cargo.lock: the version line after each workspace crate's name. `cargo build --locked` in the
# build job fails if this misses one.
tmp="${cargo_lock}.stamp-tmp"
awk -v from="version = \"${PLACEHOLDER}\"" -v to="version = \"${version}\"" '
  stamp && $0 == from { print to; stamp = 0; n++; next }
  { stamp = ($0 ~ /^name = "npm-reflink-(cli|core|fetch|fs)"$/) }
  { print }
  END { if (n != 4) { print "stamped " n " of 4 workspace crates in Cargo.lock" > "/dev/stderr"; exit 1 } }
' "$cargo_lock" >"$tmp" || { rm -f "$tmp"; die "could not stamp Cargo.lock"; }
mv "$tmp" "$cargo_lock"

printf 'Stamped %s into Cargo.toml, Cargo.lock, and npm/npm-reflink/package.json\n' "$version"
