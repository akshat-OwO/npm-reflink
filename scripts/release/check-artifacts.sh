#!/usr/bin/env bash
set -euo pipefail

# Checks the artifacts the publish jobs downloaded: the npm tarball for VERSION and all six
# binary archives, each matching its `.sha256` file.
#
# Usage: scripts/release/check-artifacts.sh --version VERSION --archives DIR --npm-dist DIR

die() {
  printf 'check-artifacts: %s\n' "$*" >&2
  exit 1
}

version=""
archives=""
npm_dist=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --version) version="${2:-}"; shift 2 ;;
    --archives) archives="${2:-}"; shift 2 ;;
    --npm-dist) npm_dist="${2:-}"; shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$version" ] || die "missing --version"
[ -d "$archives" ] || die "missing or invalid --archives directory"
[ -d "$npm_dist" ] || die "missing or invalid --npm-dist directory"

tarball="${npm_dist}/npm-reflink-${version}.tgz"
[ -f "$tarball" ] || die "missing ${tarball}"

count="$(find "$archives" -name 'npm-reflink-*.tar.gz' | wc -l | tr -d ' ')"
[ "$count" -eq 6 ] || die "expected 6 binary archives in ${archives}, found ${count}"

if command -v sha256sum >/dev/null 2>&1; then
  (cd "$archives" && sha256sum -c ./*.sha256)
else
  (cd "$archives" && shasum -a 256 -c ./*.sha256)
fi
printf 'check-artifacts: OK (%s, %s archives)\n' "$tarball" "$count"
