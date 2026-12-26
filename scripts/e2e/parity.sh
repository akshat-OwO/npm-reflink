#!/usr/bin/env bash
set -euo pipefail

# Vanilla-vs-hook parity check. For each fixture project under scripts/e2e/fixtures, installs
# once with plain npm and several times with the npm-reflink hook loaded through NODE_OPTIONS,
# then compares the project trees (paths, content hashes, modes, symlink targets) and
# `npm ls --all --json`. Exits non-zero on any difference.
#
# Every npm process runs with an isolated HOME, npm cache, npm user/global config, and
# NPM_REFLINK_DIR under --work-dir. NODE_OPTIONS is set only on the hooked npm commands.
#
# Compatible with macOS system Bash 3.2 and GNU Bash 5.x.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
readonly SCRIPT_DIR REPO_ROOT
# shellcheck source=scripts/remove-tree.sh
source "${REPO_ROOT}/scripts/remove-tree.sh"
readonly FIXTURES_DIR="${SCRIPT_DIR}/fixtures"
readonly MANIFEST="${SCRIPT_DIR}/tree-manifest.cjs"
readonly COMPARE="${SCRIPT_DIR}/compare-trees.cjs"
readonly EVICT="${SCRIPT_DIR}/evict-package.cjs"
readonly ALL_FIXTURES="hoisted workspaces scripts nested linked missing-integrity non-workspace-link"
# Package added by the `add` steps to exercise the Extract Hook (`npm install <pkg>`).
readonly ADD_SPEC="is-odd@3.0.1"

usage() {
  cat <<EOF
Usage: scripts/e2e/parity.sh [options]

Options:
  --bin <path>        npm-reflink binary to test
                      (default: \$CARGO_TARGET_DIR or target, then release/npm-reflink).
  --npm-bin <dir>     Directory holding the npm to test; prepended to PATH
                      (default: npm already on PATH).
  --fixture <name>    Fixture to run; repeatable. One of: ${ALL_FIXTURES}
                      (default: all).
  --work-dir <dir>    Scratch directory on the filesystem under test. Must not exist
                      or be empty (default: a new mktemp directory under \$TMPDIR).
  --evidence <dir>    Where to write manifests, diffs, npm ls output, hook debug logs,
                      and results.tsv (default: <work-dir>/evidence).
  --keep              Keep the work directory (default: delete it, except --evidence
                      when that lives inside it).
  -h, --help          Show this help text.

Trees are compared by scripts/e2e/compare-trees.cjs (exact match except hardlinked files that
keep the Package Store's read-only mode). The npm processes inherit the caller's umask, which
npm and Materialization both apply; CI runs every cell under umask 022 and 0002.

Steps per fixture (each hooked step is compared with the matching vanilla tree):
  ci-cold-store   npm ci with a warm npm cache and an empty Package Store.
  ci-warm-store   npm ci on a fresh copy with the Package Store already filled.
  ci-partial      npm ci on a fresh copy after one package was removed from both the Package
                  Store and the npm cache (partial Fast-Path: the hook fetches only that one).
  ci-cold         npm ci on a fresh copy with an empty npm cache and Package Store (the hook
                  fetches every package). Skipped for missing-integrity, whose entries need
                  a SHA-512 from a local source.
  install-noop    npm install on the installed trees (no changes expected).
  add             npm install ${ADD_SPEC} (hoisted only; Extract Hook).
  add-fresh       npm install ${ADD_SPEC} on a fresh copy (hoisted only).
EOF
}

log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'; }

# Used KiB on the filesystem holding $1.
df_used_kb() {
  sync
  df -Pk "$1" | awk 'NR == 2 { print $3 }'
}

BIN=""
NPM_BIN_DIR=""
FIXTURES=""
WORK_DIR=""
EVIDENCE_DIR=""
KEEP=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) BIN="${2:?--bin needs a value}"; shift 2 ;;
    --npm-bin) NPM_BIN_DIR="${2:?--npm-bin needs a value}"; shift 2 ;;
    --fixture) FIXTURES="${FIXTURES} ${2:?--fixture needs a value}"; shift 2 ;;
    --work-dir) WORK_DIR="${2:?--work-dir needs a value}"; shift 2 ;;
    --evidence) EVIDENCE_DIR="${2:?--evidence needs a value}"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown option '$1'" ;;
  esac
done

[ -n "$FIXTURES" ] || FIXTURES="$ALL_FIXTURES"
for f in $FIXTURES; do
  [ -f "${FIXTURES_DIR}/${f}/package.json" ] || die "unknown fixture '${f}' (expected one of: ${ALL_FIXTURES})"
done

if [ -z "$BIN" ]; then
  BIN="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/release/npm-reflink"
fi
[ -x "$BIN" ] || die "npm-reflink binary not found at '${BIN}'; run 'cargo build --release -p npm-reflink-cli' or pass --bin"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"

if [ -n "$NPM_BIN_DIR" ]; then
  [ -x "${NPM_BIN_DIR}/npm" ] || die "no npm executable in '${NPM_BIN_DIR}'"
  NPM_BIN_DIR="$(cd "$NPM_BIN_DIR" && pwd)"
  PATH="${NPM_BIN_DIR}:${PATH}"
  export PATH
fi
command -v node >/dev/null 2>&1 || die "node is required on PATH"
command -v npm >/dev/null 2>&1 || die "npm is required on PATH"

if [ -z "$WORK_DIR" ]; then
  WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-parity.XXXXXX")"
else
  if [ -e "$WORK_DIR" ] && [ -n "$(ls -A "$WORK_DIR" 2>/dev/null)" ]; then
    die "--work-dir '${WORK_DIR}' exists and is not empty"
  fi
  mkdir -p "$WORK_DIR"
fi
WORK_DIR="$(cd "$WORK_DIR" && pwd -P)"
[ -n "$EVIDENCE_DIR" ] || EVIDENCE_DIR="${WORK_DIR}/evidence"
mkdir -p "$EVIDENCE_DIR"
EVIDENCE_DIR="$(cd "$EVIDENCE_DIR" && pwd -P)"
# Cleanup keeps only a direct child of the work directory, so reject layouts it would delete.
case "$EVIDENCE_DIR" in
  "$WORK_DIR") die "--evidence must not be the work directory itself" ;;
  "$WORK_DIR"/*/*) die "--evidence inside --work-dir must be a direct child of it, not '${EVIDENCE_DIR}'" ;;
esac

cleanup() {
  if [ "$KEEP" = "1" ]; then
    log "Keeping work directory ${WORK_DIR}"
    return
  fi
  local child
  case "$EVIDENCE_DIR" in
    "$WORK_DIR"/*)
      # Keep the evidence; remove everything else the run created.
      find "$WORK_DIR" -mindepth 1 -maxdepth 1 ! -path "$EVIDENCE_DIR" | while IFS= read -r child; do
        remove_tree "$child" 2>/dev/null || true
      done
      ;;
    *)
      remove_tree "$WORK_DIR"
      ;;
  esac
}
trap cleanup EXIT

# Isolated environment shared by every npm process this script starts.
ISO_HOME="${WORK_DIR}/home"
ISO_CACHE="${WORK_DIR}/npm-cache"
ISO_STORE="${WORK_DIR}/store"
ISO_USERCONFIG="${WORK_DIR}/npmrc-user"
ISO_GLOBALCONFIG="${WORK_DIR}/npmrc-global"
PROJECTS="${WORK_DIR}/projects"
mkdir -p "$ISO_HOME" "$ISO_CACHE" "$ISO_STORE" "$PROJECTS"
: > "$ISO_USERCONFIG"
: > "$ISO_GLOBALCONFIG"

run_env() {
  env -u NODE_OPTIONS -u NPM_REFLINK -u NPM_REFLINK_BIN -u NPM_REFLINK_ACTIVE_DIRS \
    -u NPM_REFLINK_NATIVE_FETCH \
    HOME="$ISO_HOME" \
    npm_config_cache="$ISO_CACHE" \
    npm_config_userconfig="$ISO_USERCONFIG" \
    npm_config_globalconfig="$ISO_GLOBALCONFIG" \
    npm_config_update_notifier=false \
    NPM_REFLINK_DIR="$ISO_STORE" \
    "$@"
}

HOOK="$(run_env "$BIN" hook path)"
[ -f "$HOOK" ] || die "npm-reflink hook path did not write a hook (got '${HOOK}')"
case "$HOOK" in
  "$ISO_HOME"/*) ;;
  *) die "hook '${HOOK}' is outside the isolated HOME '${ISO_HOME}'" ;;
esac

NPM_VERSION="$(run_env npm --version)"
NPM_MAJOR="${NPM_VERSION%%.*}"
NPM_ROOT_G="$(run_env npm root -g 2>/dev/null || true)"
NPM_SUPPORTS_MODERN_LINKED="$(run_env node -e '
  const fs = require("fs");
  const path = require("path");
  const candidates = [];
  if (process.argv[1]) {
    try {
      const npmReal = fs.realpathSync(process.argv[1]);
      candidates.push(path.resolve(path.dirname(npmReal), ".."));
    } catch {}
  }
  if (process.argv[2]) {
    candidates.push(path.join(process.argv[2], "npm"));
  }
  let ok = false;
  const isNpmPkg = (dir) => {
    try {
      return JSON.parse(fs.readFileSync(path.join(dir, "package.json"), "utf8")).name === "npm";
    } catch {
      return false;
    }
  };
  for (const npmDir of candidates) {
    if (!isNpmPkg(npmDir)) continue;
    const arb = path.join(npmDir, "node_modules/@npmcli/arborist/lib/arborist");
    try {
      const reify = fs.readFileSync(path.join(arb, "reify.js"), "utf8");
      const iso = fs.readFileSync(path.join(arb, "isolated-reifier.js"), "utf8");
      const rebuild = fs.readFileSync(path.join(arb, "rebuild.js"), "utf8");
      ok =
        reify.includes("#saveLinkedHiddenLockfile") &&
        iso.includes("isUndeclaredWorkspaceLink") &&
        iso.includes("peerDependenciesMeta") &&
        rebuild.includes("NODE_PATH");
    } catch {}
    break;
  }
  process.stdout.write(ok ? "1" : "0");
' "$(command -v npm)" "$NPM_ROOT_G")"
NODE_VERSION="$(node --version)"
RESULTS="${EVIDENCE_DIR}/results.tsv"
printf 'fixture\tstep\tmode\tms\tdu_kb\tdf_delta_kb\thook\tparity\n' > "$RESULTS"
{
  printf 'npm=%s\nnode=%s\nbin=%s\nversion=%s\nplatform=%s\n' \
    "$NPM_VERSION" "$NODE_VERSION" "$BIN" "$("$BIN" --version)" "$(uname -sm)"
  printf 'work_dir=%s\numask=%s\n' "$WORK_DIR" "$(umask)"
  df -Pk "$WORK_DIR" | awk 'NR == 2 { print "filesystem_device=" $1 }'
  if command -v findmnt >/dev/null 2>&1; then
    printf 'filesystem_type=%s\n' "$(findmnt -no FSTYPE -T "$WORK_DIR" 2>/dev/null || echo unknown)"
  elif [ "$(uname -s)" = "Darwin" ]; then
    printf 'filesystem_type=%s\n' "$(diskutil info "$(df -P "$WORK_DIR" | awk 'NR == 2 { print $1 }')" 2>/dev/null | awk -F: '/Type \(Bundle\)/ { gsub(/ /, "", $2); print $2 }')"
  fi
} > "${EVIDENCE_DIR}/env.txt"
log "npm ${NPM_VERSION}, node ${NODE_VERSION}, umask $(umask), work dir ${WORK_DIR}"

FAILURES=0

# run_npm <mode> <dir> <evidence-prefix> <npm args...>
# mode is `vanilla` or `hook`. Records timing, du, df delta, and the hook's debug summary.
LAST_MS=0
LAST_DU=0
LAST_DF=0
LAST_HOOK="-"
run_npm() {
  local mode="$1" dir="$2" prefix="$3"
  shift 3
  local before after start end status=0
  before="$(df_used_kb "$WORK_DIR")"
  start="$(now_ms)"
  if [ "$mode" = "hook" ]; then
    (cd "$dir" && run_env NODE_OPTIONS="--require ${HOOK}" NPM_REFLINK_DEBUG=1 npm "$@") \
      > "${prefix}.stdout" 2> "${prefix}.stderr" || status=$?
  else
    (cd "$dir" && run_env npm "$@") > "${prefix}.stdout" 2> "${prefix}.stderr" || status=$?
  fi
  end="$(now_ms)"
  after="$(df_used_kb "$WORK_DIR")"
  LAST_MS=$((end - start))
  LAST_DF=$((after - before))
  LAST_DU="$( { du -sk "${dir}/node_modules" 2>/dev/null || true; } | awk '{ print $1 }')"
  [ -n "$LAST_DU" ] || LAST_DU=0
  LAST_HOOK="-"
  if [ "$mode" = "hook" ]; then
    if ! grep -q '\[npm-reflink\]' "${prefix}.stderr"; then
      log "FAIL: hook did not load for '$*' in ${dir} (no [npm-reflink] debug output)"
      LAST_HOOK="not-loaded"
      FAILURES=$((FAILURES + 1))
    else
      LAST_HOOK="$(hook_summary "${prefix}.stderr")"
    fi
  fi
  if [ "$status" -ne 0 ]; then
    log "FAIL: ${mode} 'npm $*' exited ${status} in ${dir}; see ${prefix}.stderr"
    tail -n 30 "${prefix}.stderr" >&2 || true
    FAILURES=$((FAILURES + 1))
    return 1
  fi
}

# check_path <fixture> <step> <hook-stderr>: prints nothing when the hook took the expected path,
# otherwise what differed. Eligible steps must reach the Fast-Path (`done`, or `noop` for a no-op
# install). Documented fallbacks must report their reason from the Fast-Path itself, and installs
# that fall back must be served by the Extract Hook. A hook that never reached the binary (for
# example a spawn error) prints no `fast-path status` line and fails.
check_path() {
  local fixture="$1" step="$2" file="$3" status last reason hits
  local want_status want_reason="" want_hits=0
  status="$(sed -n 's/.*fast-path status=\([a-z_]*\).*/\1/p' "$file" | head -n 1)"
  last="$(sed -n 's/.*fast-path status=\([a-z_]*\).*/\1/p' "$file" | tail -n 1)"
  reason="$(sed -n 's/.*fast-path status=fallback reason="\([^"]*\)".*/\1/p' "$file" | head -n 1)"
  hits="$(sed -n 's/.*extract hook: hits=\([0-9]*\).*/\1/p' "$file" | tail -n 1)"
  case "$step" in
    add | add-fresh)
      want_status=fallback
      want_reason="positional package arguments"
      want_hits=1
      ;;
    *)
      if [ "$fixture" = linked ] && [ "$NPM_SUPPORTS_MODERN_LINKED" != "1" ]; then
        want_status=fallback
        want_reason="unsupported install-strategy"
      elif [ "$fixture" = scripts ] && [ "$NPM_MAJOR" -ge 12 ]; then
        want_status=fallback
        want_reason="root-preinstall"
      elif [ "$step" = install-noop ]; then
        want_status=noop
      else
        want_status="done"
      fi
      # With an empty Package Store, a fallback has nothing to serve.
      if [ "$want_status" = fallback ] && [ "$step" != install-noop ] && [ "$step" != ci-cold ]; then
        want_hits=1
      fi
      ;;
  esac
  # A partial or empty cache takes the partial Fast-Path: `prefetch`, then `done`.
  if [ "$want_status" = "done" ] && { [ "$step" = ci-partial ] || [ "$step" = ci-cold ]; }; then
    if [ "$status" != prefetch ] || [ "$last" != "done" ]; then
      printf 'expected fast-path=prefetch then done, got %s then %s' "${status:-none}" "${last:-none}"
    fi
    return
  fi
  if [ "$status" != "$want_status" ]; then
    printf 'expected fast-path=%s, got %s' "$want_status" "${status:-none}"
    return
  fi
  case "$reason" in
    "$want_reason"*) ;;
    *)
      printf 'expected fallback reason "%s...", got "%s"' "$want_reason" "$reason"
      return
      ;;
  esac
  if [ "${hits:-0}" -lt "$want_hits" ]; then
    printf 'expected Extract Hook hits, got %s' "${hits:-none}"
  fi
}

# Short summary of what the hook did, from its NPM_REFLINK_DEBUG output: the Fast-Path status,
# the root/dependency script count it ran, and the Extract Hook hit/miss counts.
hook_summary() {
  local file="$1" fast scripts extract out=""
  fast="$(sed -n 's/.*fast-path status=\([a-z_]*\).*/\1/p' "$file" | head -n 1)"
  scripts="$(sed -n 's/.*hook dispatch .* scripts=\([0-9]*\).*/\1/p' "$file" | head -n 1)"
  extract="$(sed -n 's/.*extract hook: hits=\([0-9]*\) misses=\([0-9]*\) bypassed=\([0-9]*\).*/hits:\1,misses:\2,bypassed:\3/p' "$file" | tail -n 1)"
  [ -n "$fast" ] && out="fast-path=${fast}"
  [ -n "$scripts" ] && out="${out:+${out};}scripts=${scripts}"
  [ -n "$extract" ] && out="${out:+${out};}extract=${extract}"
  [ -n "$out" ] || out="loaded"
  printf '%s\n' "$out"
}

# snapshot <project-dir> <evidence-prefix>: tree manifest and `npm ls --all --json` for the root
# and every immediate subdirectory that has its own package-lock.json.
snapshot() {
  local dir="$1" prefix="$2" sub status
  node "$MANIFEST" "$dir" > "${prefix}.tree"
  : > "${prefix}.ls.json"
  for sub in . $(cd "$dir" && find . -mindepth 2 -maxdepth 2 -name package-lock.json -not -path './node_modules/*' | sed 's|/package-lock.json$||' | sort); do
    status=0
    printf '### npm ls --all --json (%s)\n' "$sub" >> "${prefix}.ls.json"
    (cd "${dir}/${sub}" && run_env npm ls --all --json) >> "${prefix}.ls.json" 2>/dev/null || status=$?
    printf '### exit %s\n' "$status" >> "${prefix}.ls.json"
  done
}

# compare <fixture> <step> <vanilla-prefix> <hook-prefix>
# Tree rules live in compare-trees.cjs; `npm ls --all --json` output must match byte for byte.
compare() {
  local fixture="$1" step="$2" a="$3" b="$4" result="" summary readonly_count path_issue
  path_issue="$(check_path "$fixture" "$step" "${b}.stderr")"
  if [ -n "$path_issue" ]; then
    result="unexpected-path"
    log "FAIL: ${fixture}/${step}: ${path_issue}; see ${b}.stderr"
  fi
  if ! node "$COMPARE" "${a}.tree" "${b}.tree" > "${b}.tree.diff"; then
    result="tree-differs"
  fi
  summary="$(tail -n 1 "${b}.tree.diff")"
  readonly_count="$(printf '%s\n' "$summary" | sed -n 's/.*hardlink-readonly=\([0-9]*\).*/\1/p')"
  if ! diff -u "${a}.ls.json" "${b}.ls.json" > "${b}.ls.diff"; then
    result="${result:+${result},}ls-differs"
  fi
  [ -s "${b}.ls.diff" ] || rm -f "${b}.ls.diff"
  if [ -n "$result" ]; then
    log "FAIL: ${fixture}/${step}: ${result} (${summary})"
    head -n 40 "${b}.tree.diff" >&2
    [ -f "${b}.ls.diff" ] && head -n 40 "${b}.ls.diff" >&2
    FAILURES=$((FAILURES + 1))
  else
    result="identical"
    if [ -n "$readonly_count" ] && [ "$readonly_count" != "0" ]; then
      result="identical(hardlink-readonly=${readonly_count})"
    fi
    log "ok: ${fixture}/${step}: ${result}"
  fi
  LAST_PARITY="$result"
}

record() {
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$LAST_MS" "$LAST_DU" "$LAST_DF" "$LAST_HOOK" "$4" >> "$RESULTS"
}

fresh_copy() {
  local fixture="$1" dest="$2"
  rm -rf "$dest"
  mkdir -p "$(dirname "$dest")"
  cp -R "${FIXTURES_DIR}/${fixture}" "$dest"
}

# Cache-miss steps. They run last because evicting a Store Entry would detach it from the
# hook-warm tree that install-noop and add reuse.
run_cache_miss_steps() {
  local fixture="$1" base="$2" ev="$3"

  # Hooked `npm ci` with one package in neither the Package Store nor the npm cache.
  local evicted
  if evicted="$(node "$EVICT" "${FIXTURES_DIR}/${fixture}/package-lock.json" "$ISO_STORE" "$ISO_CACHE")"; then
    log "${fixture}/ci-partial: removed ${evicted} from the Package Store and the npm cache"
    fresh_copy "$fixture" "${base}/hook-partial"
    if run_npm hook "${base}/hook-partial" "${ev}/hook-ci-partial" ci --no-audit --no-fund; then
      snapshot "${base}/hook-partial" "${ev}/hook-ci-partial"
      compare "$fixture" ci-partial "${ev}/vanilla-ci" "${ev}/hook-ci-partial"
      record "$fixture" ci-partial hook "$LAST_PARITY"
    else
      record "$fixture" ci-partial hook failed
    fi
  else
    log "FAIL: ${fixture}/ci-partial: no package to remove"
    FAILURES=$((FAILURES + 1))
    record "$fixture" ci-partial hook failed
  fi

  # Hooked `npm ci` with an empty npm cache and Package Store. The warm ones are put back after.
  if [ "$fixture" != missing-integrity ]; then
    mv "$ISO_CACHE" "${ISO_CACHE}.warm"
    mv "$ISO_STORE" "${ISO_STORE}.warm"
    mkdir -p "$ISO_CACHE" "$ISO_STORE"
    fresh_copy "$fixture" "${base}/hook-cold-cache"
    if run_npm hook "${base}/hook-cold-cache" "${ev}/hook-ci-cold" ci --no-audit --no-fund; then
      snapshot "${base}/hook-cold-cache" "${ev}/hook-ci-cold"
      compare "$fixture" ci-cold "${ev}/vanilla-ci" "${ev}/hook-ci-cold"
      record "$fixture" ci-cold hook "$LAST_PARITY"
    else
      record "$fixture" ci-cold hook failed
    fi
    remove_tree "$ISO_CACHE"
    remove_tree "$ISO_STORE"
    mv "${ISO_CACHE}.warm" "$ISO_CACHE"
    mv "${ISO_STORE}.warm" "$ISO_STORE"
  fi
}

run_fixture() {
  local fixture="$1"
  local ev="${EVIDENCE_DIR}/${fixture}"
  local base="${PROJECTS}/${fixture}"
  mkdir -p "$ev"
  log "Fixture ${fixture}"

  # Vanilla reference. Fills the shared isolated npm cache for the hooked runs.
  fresh_copy "$fixture" "${base}/vanilla"
  run_npm vanilla "${base}/vanilla" "${ev}/vanilla-ci" ci --no-audit --no-fund || { record "$fixture" ci vanilla failed; return; }
  record "$fixture" ci vanilla -
  snapshot "${base}/vanilla" "${ev}/vanilla-ci"

  # Hooked `npm ci` with an empty Package Store (Cacache Bridge ingestion).
  fresh_copy "$fixture" "${base}/hook-cold"
  if run_npm hook "${base}/hook-cold" "${ev}/hook-ci-cold-store" ci --no-audit --no-fund; then
    snapshot "${base}/hook-cold" "${ev}/hook-ci-cold-store"
    compare "$fixture" ci-cold-store "${ev}/vanilla-ci" "${ev}/hook-ci-cold-store"
    record "$fixture" ci-cold-store hook "$LAST_PARITY"
  else
    record "$fixture" ci-cold-store hook failed
  fi

  # Hooked `npm ci` on a fresh copy with the store already filled.
  fresh_copy "$fixture" "${base}/hook-warm"
  if run_npm hook "${base}/hook-warm" "${ev}/hook-ci-warm-store" ci --no-audit --no-fund; then
    snapshot "${base}/hook-warm" "${ev}/hook-ci-warm-store"
    compare "$fixture" ci-warm-store "${ev}/vanilla-ci" "${ev}/hook-ci-warm-store"
    record "$fixture" ci-warm-store hook "$LAST_PARITY"
  else
    record "$fixture" ci-warm-store hook failed
    return
  fi

  # `npm install` on already-installed trees.
  run_npm vanilla "${base}/vanilla" "${ev}/vanilla-install-noop" install --no-audit --no-fund || { record "$fixture" install-noop vanilla failed; return; }
  record "$fixture" install-noop vanilla -
  snapshot "${base}/vanilla" "${ev}/vanilla-install-noop"
  if run_npm hook "${base}/hook-warm" "${ev}/hook-install-noop" install --no-audit --no-fund; then
    snapshot "${base}/hook-warm" "${ev}/hook-install-noop"
    compare "$fixture" install-noop "${ev}/vanilla-install-noop" "${ev}/hook-install-noop"
    record "$fixture" install-noop hook "$LAST_PARITY"
  else
    record "$fixture" install-noop hook failed
  fi

  if [ "$fixture" = "hoisted" ]; then
    # Extract Hook: `npm install <pkg>` runs full Arborist.
    run_npm vanilla "${base}/vanilla" "${ev}/vanilla-add" install --no-audit --no-fund "$ADD_SPEC" || { record "$fixture" add vanilla failed; return; }
    record "$fixture" add vanilla -
    snapshot "${base}/vanilla" "${ev}/vanilla-add"
    if run_npm hook "${base}/hook-warm" "${ev}/hook-add" install --no-audit --no-fund "$ADD_SPEC"; then
      snapshot "${base}/hook-warm" "${ev}/hook-add"
      compare "$fixture" add "${ev}/vanilla-add" "${ev}/hook-add"
      record "$fixture" add hook "$LAST_PARITY"
    else
      record "$fixture" add hook failed
    fi
    # Same command on a fresh copy: every package goes through the Extract Hook.
    fresh_copy "$fixture" "${base}/hook-add-fresh"
    if run_npm hook "${base}/hook-add-fresh" "${ev}/hook-add-fresh" install --no-audit --no-fund "$ADD_SPEC"; then
      snapshot "${base}/hook-add-fresh" "${ev}/hook-add-fresh"
      compare "$fixture" add-fresh "${ev}/vanilla-add" "${ev}/hook-add-fresh"
      record "$fixture" add-fresh hook "$LAST_PARITY"
    else
      record "$fixture" add-fresh hook failed
    fi
  fi
  run_cache_miss_steps "$fixture" "$base" "$ev"
}

LAST_PARITY="-"
for fixture in $FIXTURES; do
  run_fixture "$fixture"
done

log "Results (${RESULTS}):"
column -t -s "$(printf '\t')" "$RESULTS" >&2 2>/dev/null || cat "$RESULTS" >&2

if [ "$FAILURES" -gt 0 ]; then
  log "${FAILURES} parity failure(s); evidence in ${EVIDENCE_DIR}"
  exit 1
fi
log "All parity checks passed (npm ${NPM_VERSION}); evidence in ${EVIDENCE_DIR}"
