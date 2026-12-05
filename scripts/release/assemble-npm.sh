#!/usr/bin/env bash
set -euo pipefail

# Assembles the `npm-reflink` npm package from npm/npm-reflink/ and the release archives made by
# scripts/release/archive.sh, then packs it with `npm pack`. The last stdout line is the tarball
# path.
#
# Usage: scripts/release/assemble-npm.sh --version VERSION --archives DIR --out DIR [--targets "T..."]
#
#   --archives  directory holding npm-reflink-<target>.tar.gz and .sha256 for every target
#   --out       new or empty directory; receives package/ (the staged package) and the tarball
#   --targets   space-separated Rust targets to vendor. Defaults to every target the launcher
#               maps (npm/npm-reflink/bin/npm-reflink.js). The release workflow uses the default;
#               a subset is for local checks with only the host's binary.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
readonly PACKAGE_SRC="${REPO_ROOT}/npm/npm-reflink"
readonly RAW_BASE="https://raw.githubusercontent.com/akshat-OwO/npm-reflink/main/"
readonly BLOB_BASE="https://github.com/akshat-OwO/npm-reflink/blob/main/"

die() {
  printf 'assemble-npm: %s\n' "$*" >&2
  exit 1
}

version=""
archives=""
out=""
targets=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --version) version="${2:-}"; shift 2 ;;
    --archives) archives="${2:-}"; shift 2 ;;
    --out) out="${2:-}"; shift 2 ;;
    --targets) targets="${2:-}"; shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$version" ] || die "missing --version"
[ -d "$archives" ] || die "missing or invalid --archives directory"
[ -n "$out" ] || die "missing --out"

if [ -z "$targets" ]; then
  targets="$(node -p "Object.values(require(process.argv[1]).TARGETS).join(' ')" \
    "${PACKAGE_SRC}/bin/npm-reflink.js")"
fi

mkdir -p "$out"
out="$(cd "$out" && pwd)"
[ -z "$(ls -A "$out")" ] || die "--out must be new or empty: $out"
archives="$(cd "$archives" && pwd)"
stage="${out}/package"

mkdir -p "${stage}/bin"
cp "${PACKAGE_SRC}/package.json" "${stage}/package.json"
cp "${PACKAGE_SRC}/bin/npm-reflink.js" "${stage}/bin/npm-reflink.js"
chmod 0755 "${stage}/bin/npm-reflink.js"
cp "${REPO_ROOT}/LICENSE" "${stage}/LICENSE"
# npm renders the README outside the repository, so repository-relative image paths and links
# would break.
sed -E \
  -e "s#src=\"assets/#src=\"${RAW_BASE}assets/#g" \
  -e "s#(!\[[^]]*\]\()(benchmarks/)#\1${RAW_BASE}\2#g" \
  -e "s#\]\((docs/|benchmarks/|GLOSSARY\.md|LICENSE)#](${BLOB_BASE}\1#g" \
  "${REPO_ROOT}/README.md" >"${stage}/README.md"

# Stamp the staged manifest only; the checkout keeps its placeholder.
# shellcheck disable=SC2016 # The single-quoted program is JavaScript, not shell.
node -e '
  const fs = require("node:fs");
  const [file, version] = process.argv.slice(1);
  const pkg = JSON.parse(fs.readFileSync(file, "utf8"));
  if (pkg.version !== "0.0.0" && pkg.version !== version) {
    throw new Error(`package.json carries ${pkg.version}, expected the 0.0.0 placeholder`);
  }
  pkg.version = version;
  fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + "\n");
' "${stage}/package.json" "$version"

sha256_check() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$1"
  else
    shasum -a 256 -c "$1"
  fi
}

for target in $targets; do
  archive="npm-reflink-${target}.tar.gz"
  [ -f "${archives}/${archive}" ] || die "missing ${archive} in ${archives}"
  [ -f "${archives}/${archive}.sha256" ] || die "missing ${archive}.sha256 in ${archives}"
  (cd "$archives" && sha256_check "${archive}.sha256" >/dev/null) || die "checksum mismatch for ${archive}"
  dest="${stage}/vendor/${target}"
  mkdir -p "$dest"
  tar -xzf "${archives}/${archive}" -C "$dest" npm-reflink
  chmod 0755 "${dest}/npm-reflink"
  printf 'vendored %s\n' "$target" >&2
done

(cd "$stage" && npm pack --silent --pack-destination "$out" >/dev/null)
tarball="${out}/npm-reflink-${version}.tgz"
[ -f "$tarball" ] || die "npm pack did not produce ${tarball}"
printf '%s\n' "$tarball"
