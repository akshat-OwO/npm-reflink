#!/usr/bin/env bash
set -euo pipefail

# Packs one release binary as `npm-reflink-<target>.tar.gz` (the binary and LICENSE at the
# archive root) plus `npm-reflink-<target>.tar.gz.sha256` in `sha256sum` format. These are the
# GitHub Release assets that install.sh, the Homebrew formula, and the npm package read.
#
# Usage: scripts/release/archive.sh TARGET BINARY OUT_DIR

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

die() {
  printf 'archive: %s\n' "$*" >&2
  exit 1
}

[ "$#" -eq 3 ] || die "usage: scripts/release/archive.sh TARGET BINARY OUT_DIR"
target="$1"
binary="$2"
out_dir="$3"
[ -f "$binary" ] || die "binary not found: $binary"

mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"
archive="npm-reflink-${target}.tar.gz"

stage="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-archive.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
cp "$binary" "$stage/npm-reflink"
chmod 0755 "$stage/npm-reflink"
cp "${REPO_ROOT}/LICENSE" "$stage/LICENSE"
chmod 0644 "$stage/LICENSE"

# COPYFILE_DISABLE keeps macOS tar from adding `._*` AppleDouble entries.
COPYFILE_DISABLE=1 tar -C "$stage" -czf "${out_dir}/${archive}" npm-reflink LICENSE

(
  cd "$out_dir"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$archive" >"${archive}.sha256"
  else
    shasum -a 256 "$archive" >"${archive}.sha256"
  fi
)
printf '%s\n' "${out_dir}/${archive}"
