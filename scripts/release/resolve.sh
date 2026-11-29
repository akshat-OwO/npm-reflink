#!/usr/bin/env bash
set -euo pipefail

# Resolves a release version into the values the release workflow needs, and refuses versions
# that must not be published. Used by the `preflight` job of .github/workflows/release.yml;
# tested by scripts/release/resolve.test.sh.
#
# Usage: scripts/release/resolve.sh [--package NAME] [--remote REMOTE] [--sha SHA]
#                                   [--allow-published] VERSION
#
# --allow-published skips the "already on npm" refusal. The publish job uses it to recheck
# ordering on a rerun, after an earlier attempt may have published. A version that is already on
# npm but no longer the newest stable resolves with make_latest=false, so the rerun can finish
# its tag and GitHub Release without taking "latest" from the newer release.
#
# Prints `key=value` lines (version, tag, dist_tag, is_prerelease, make_latest, name,
# notes_start_tag) on stdout, and appends them to $GITHUB_OUTPUT when it is set.
#
# It queries npm (`npm view`) and the git remote (`git ls-remote --tags`), so it needs network
# access. The tests replace both commands with stubs on PATH.

usage() {
  sed -n '4,18p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  printf 'resolve: %s\n' "$*" >&2
  exit 1
}

package="npm-reflink"
remote="origin"
sha=""
allow_published=false
version=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --package) [ "$#" -ge 2 ] || die "--package needs a value"; package="$2"; shift 2 ;;
    --remote) [ "$#" -ge 2 ] || die "--remote needs a value"; remote="$2"; shift 2 ;;
    --sha) [ "$#" -ge 2 ] || die "--sha needs a value"; sha="$2"; shift 2 ;;
    --allow-published) allow_published=true; shift ;;
    -h | --help) usage; exit 0 ;;
    -*) die "unknown option: $1" ;;
    *)
      [ -z "$version" ] || die "expected one version, got '$version' and '$1'"
      version="$1"
      shift
      ;;
  esac
done

[ -n "$version" ] || die "missing VERSION (for example 0.1.0 or 0.2.0-alpha.1)"

# A leading `v` is a common slip when the tag name is at hand; accept it once.
version="${version#v}"

# Semantic Versioning 2.0.0 (https://semver.org), without build metadata. npm drops `+build` on
# publish, so `1.0.0+a` and `1.0.0+b` would claim the same registry version.
num='(0|[1-9][0-9]*)'
ident='(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
semver_re="^${num}\\.${num}\\.${num}(-${ident}(\\.${ident})*)?\$"
if [[ "$version" == *+* ]]; then
  die "'$version' has build metadata; npm ignores it, so release a distinct version instead"
fi
if ! [[ "$version" =~ $semver_re ]]; then
  die "'$version' is not a semantic version (MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-PRERELEASE)"
fi

core="${version%%-*}"
tag="v${version}"
name="npm-reflink v${version}"

if [ "$core" = "$version" ]; then
  is_prerelease=false
  dist_tag=latest
else
  is_prerelease=true
  prerelease="${version#*-}"
  # The prerelease identifier names the dist-tag, so `0.2.0-alpha.1` goes to `alpha` and a new
  # channel needs no configuration. npm rejects a dist-tag that parses as a semver range (`1`,
  # `x`, `v2`), and `latest` would make a prerelease the default install.
  dist_tag="${prerelease%%.*}"
  if ! [[ "$dist_tag" =~ ^[a-z][a-z0-9-]*$ ]] || [[ "$dist_tag" =~ ^(x|v[0-9].*)$ ]]; then
    die "prerelease '$prerelease' must start with a lowercase name such as alpha, beta, or rc; '$dist_tag' cannot be an npm dist-tag"
  fi
  if [ "$dist_tag" = latest ]; then
    die "prerelease '$prerelease' would publish to the 'latest' dist-tag"
  fi
fi

# npm versions are immutable: a published version can never be replaced, even after unpublish.
# `npm view` prints the version when it exists, prints nothing when the package exists without
# it, and fails with E404 when the package does not exist. Any other failure (network, auth)
# stops the release instead of being read as "unpublished".
set +e
view_out="$(npm view "${package}@${version}" version 2>&1)"
view_status=$?
set -e
if [ "$view_status" -ne 0 ]; then
  if [[ "$view_out" == *E404* ]]; then
    view_out=""
  else
    printf '%s\n' "$view_out" >&2
    die "could not query npm for ${package}@${version}"
  fi
fi
published=false
if [ -n "$view_out" ]; then
  [ "$allow_published" = true ] || die "${package}@${version} is already on npm; versions are immutable, release a new one"
  published=true
fi

# Tags come from the remote, not the checkout: Actions checks out a single commit without tags.
if ! tags_out="$(git ls-remote --tags --refs "$remote" 'refs/tags/v*')"; then
  die "could not list tags on '$remote'"
fi

existing_tag_sha=""
prev_stable=""
prev_core=""
newer_stable=""
stable_re="^${num}\\.${num}\\.${num}\$"

# Prints 0 when $1 < $2, 1 when equal, 2 when greater, for MAJOR.MINOR.PATCH strings. Semver
# forbids leading zeros, so no part is read as octal.
compare_core() {
  local -a a b
  local i
  IFS=. read -ra a <<<"$1"
  IFS=. read -ra b <<<"$2"
  for i in 0 1 2; do
    if ((a[i] < b[i])); then echo 0; return; fi
    if ((a[i] > b[i])); then echo 2; return; fi
  done
  echo 1
}

while read -r ref_sha ref; do
  [ -n "${ref:-}" ] || continue
  t="${ref#refs/tags/}"
  if [ "$t" = "$tag" ]; then
    existing_tag_sha="$ref_sha"
    continue
  fi
  v="${t#v}"
  [[ "$v" =~ $stable_re ]] || continue
  case "$(compare_core "$v" "$core")" in
    0)
      if [ -z "$prev_core" ] || [ "$(compare_core "$v" "$prev_core")" = 2 ]; then
        prev_core="$v"
        prev_stable="$t"
      fi
      ;;
    *)
      # Equal cores here mean this is a prerelease of an already released stable version.
      if [ -z "$newer_stable" ] || [ "$(compare_core "$v" "${newer_stable#v}")" = 2 ]; then
        newer_stable="$t"
      fi
      ;;
  esac
done <<<"$tags_out"

# The publish job creates the tag only when it is missing. A tag that already points at another
# commit would release binaries built from one commit under a tag naming another.
if [ -n "$existing_tag_sha" ] && [ -n "$sha" ] && [ "$existing_tag_sha" != "$sha" ]; then
  die "tag $tag already exists at $existing_tag_sha, not at the dispatched commit $sha"
fi

if [ "$is_prerelease" = false ]; then
  # Publishing with `--tag latest` moves npm's `latest` to this version even when it is lower,
  # which would downgrade every `npm i -g npm-reflink`.
  newer=""
  if [ -n "$newer_stable" ]; then
    newer="stable release $newer_stable is newer than $version"
  fi
  # npm can be ahead of the tags: a release that published and then failed to push its tag
  # leaves no `v*` tag behind, so ask npm for its current `latest` as well.
  set +e
  latest_out="$(npm view "$package" dist-tags.latest 2>&1)"
  latest_status=$?
  set -e
  if [ "$latest_status" -ne 0 ]; then
    if [[ "$latest_out" == *E404* ]]; then
      latest_out=""
    else
      printf '%s\n' "$latest_out" >&2
      die "could not query npm for the 'latest' dist-tag of ${package}"
    fi
  fi
  if [ -z "$newer" ] && [[ "$latest_out" =~ $stable_re ]] \
    && [ "$(compare_core "$latest_out" "$core")" = 2 ]; then
    newer="npm's 'latest' is ${latest_out}, newer than $version"
  fi
  make_latest=true
  if [ -n "$newer" ]; then
    # An earlier attempt already published this version, so npm's `latest` cannot move: the
    # publish step skips an identical tarball. Finish the release without marking it latest.
    [ "$published" = true ] || die "${newer}; publishing would move npm's 'latest' backwards"
    printf 'resolve: %s; %s is already on npm, so its release will not be marked latest\n' \
      "$newer" "$version" >&2
    make_latest=false
  fi
  notes_start_tag="$prev_stable"
else
  make_latest=false
  notes_start_tag=""
fi

out="version=${version}
tag=${tag}
dist_tag=${dist_tag}
is_prerelease=${is_prerelease}
make_latest=${make_latest}
name=${name}
notes_start_tag=${notes_start_tag}"

printf '%s\n' "$out"
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  printf '%s\n' "$out" >>"$GITHUB_OUTPUT"
fi
