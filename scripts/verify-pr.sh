#!/usr/bin/env bash
set -euo pipefail

# Unified local PR verifier for npm-reflink.
#
# Runs the Rust formatting/lint/clippy gate and tests under an isolated symlinked TMPDIR
# (reproducing macOS /var/folders -> /private/var symlink canonicalization on Linux and macOS),
# provisions/reuses a shared locked npm prefix cache, checks non-CoW behavior on Linux /dev/shm
# when available, exercises NPM_REFLINK_HARDLINKS=0 with NPM_REFLINK_TEST_SANDBOX=1, verifies
# zero temp-directory leaks, and cleans up scratch directories safely.
#
# Compatible with macOS system Bash 3.2 and GNU Bash 5.x.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT

# shellcheck source=scripts/remove-tree.sh
source "${SCRIPT_DIR}/remove-tree.sh"

readonly CLEAN_SCRATCH="${SCRIPT_DIR}/clean-scratch.sh"
readonly INSTALL_NPM="${SCRIPT_DIR}/e2e/install-npm.sh"
readonly PARITY_SCRIPT="${SCRIPT_DIR}/e2e/parity.sh"
readonly RUSTFMT_TOOLCHAIN="${RUSTFMT_TOOLCHAIN:-nightly-2026-11-20}"
readonly DEFAULT_NPM_CACHE_ROOT="${HOME}/.cache/npm-reflink-dev/npm"

usage() {
  cat <<'EOF'
Usage: scripts/verify-pr.sh [options]

One-command local PR verification for npm-reflink.

Modes:
  (default)             Rust gate + workspace tests under symlinked TMPDIR +
                        Linux /dev/shm non-CoW check + NPM_REFLINK_HARDLINKS=0 check.
  --quick               Rust gate + workspace tests (or --test filter) under symlinked
                        TMPDIR with one npm (skips /dev/shm, HARDLINKS=0, and parity).
  --full                Rust gate + workspace tests across npm 10,11,latest + Linux /dev/shm
                        check + NPM_REFLINK_HARDLINKS=0 + scripts/e2e/parity.sh with
                        --profile e2e binary under default and HARDLINKS=0.

Options:
  --npm <list>          Comma-separated npm versions to test (e.g. 10,11,latest or current).
                        Cached under ${NPM_REFLINK_NPM_CACHE:-$HOME/.cache/npm-reflink-dev/npm}.
  --test <filter>       Test name filter passed to cargo test / cargo nextest run.
  --parity              Build --profile e2e binary and run scripts/e2e/parity.sh (default
                        and NPM_REFLINK_HARDLINKS=0).
  --skip-gate           Skip fmt, clippy, and repo-lint.
  --skip-tmpfs          Skip Linux /dev/shm non-CoW verification.
  --skip-hardlinks-off  Skip the NPM_REFLINK_HARDLINKS=0 verification pass.
  --clean-prefixes      Delete the shared npm prefix cache safely and exit.
  --print-plan          Create symlinked TMPDIR, print planned steps and environment,
                        verify cleanup/leaks, and exit without running cargo.
  -h, --help            Show this help text.
EOF
}

log() {
  printf '==> [verify-pr] %s\n' "$*" >&2
}

die() {
  printf 'verify-pr: ERROR: %s\n' "$*" >&2
  exit 1
}

MODE="standard"
NPM_LIST=""
TEST_FILTER=""
RUN_PARITY=0
SKIP_GATE=0
SKIP_TMPFS=0
SKIP_HARDLINKS_OFF=0
CLEAN_PREFIXES=0
PRINT_PLAN=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --quick) MODE="quick"; shift ;;
    --full) MODE="full"; shift ;;
    --npm) NPM_LIST="${2:?--npm requires a value}"; shift 2 ;;
    --test) TEST_FILTER="${2:?--test requires a value}"; shift 2 ;;
    --parity) RUN_PARITY=1; shift ;;
    --skip-gate) SKIP_GATE=1; shift ;;
    --skip-tmpfs) SKIP_TMPFS=1; shift ;;
    --skip-hardlinks-off) SKIP_HARDLINKS_OFF=1; shift ;;
    --clean-prefixes) CLEAN_PREFIXES=1; shift ;;
    --print-plan) PRINT_PLAN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown option '$1'" ;;
  esac
done

NPM_CACHE_ROOT="${NPM_REFLINK_NPM_CACHE:-${DEFAULT_NPM_CACHE_ROOT}}"

if [ "$CLEAN_PREFIXES" -eq 1 ]; then
  if [ -e "$NPM_CACHE_ROOT" ]; then
    log "Cleaning shared npm prefix cache at ${NPM_CACHE_ROOT}"
    "$CLEAN_SCRATCH" "$NPM_CACHE_ROOT"
  else
    log "Shared npm prefix cache already absent: ${NPM_CACHE_ROOT}"
  fi
  exit 0
fi

if [ "$MODE" = "quick" ]; then
  SKIP_TMPFS=1
  SKIP_HARDLINKS_OFF=1
elif [ "$MODE" = "full" ]; then
  RUN_PARITY=1
  if [ -z "$NPM_LIST" ]; then
    NPM_LIST="10,11,latest"
  fi
fi

if [ -z "$NPM_LIST" ]; then
  NPM_LIST="current"
fi

# Split comma-separated NPM_LIST into array (Bash 3.2 safe).
NPM_SPECS=()
IFS=',' read -r -a NPM_SPECS <<< "$NPM_LIST"
for spec in "${NPM_SPECS[@]}"; do
  [ -n "$spec" ] || die "empty entry in --npm list '${NPM_LIST}'"
  case "$spec" in
    current) ;;
    *[!A-Za-z0-9._-]*) die "invalid npm spec '${spec}'" ;;
  esac
done

ORIG_PATH="$PATH"
WORK_BASE=""
REAL_TMP=""
LINK_TMP=""
SHM_WORK=""
ACTIVE_LOCK_DIR=""
ACTIVE_STAGING_DIR=""

cleanup() {
  if [ -n "$ACTIVE_STAGING_DIR" ] && [ -e "$ACTIVE_STAGING_DIR" ]; then
    remove_tree "$ACTIVE_STAGING_DIR" 2>/dev/null || true
  fi
  if [ -n "$ACTIVE_LOCK_DIR" ] && [ -d "$ACTIVE_LOCK_DIR" ]; then
    rm -rf "$ACTIVE_LOCK_DIR" 2>/dev/null || true
  fi
  if [ -n "$SHM_WORK" ] && [ -e "$SHM_WORK" ]; then
    remove_tree "$SHM_WORK" 2>/dev/null || true
  fi
  if [ -n "$WORK_BASE" ] && [ -e "$WORK_BASE" ]; then
    remove_tree "$WORK_BASE" 2>/dev/null || true
  fi
}
trap cleanup EXIT

setup_symlinked_tmpdir() {
  local base_tmp="${TMPDIR:-/tmp}"
  mkdir -p "$base_tmp"
  WORK_BASE="$(mktemp -d "${base_tmp%/}/npm-reflink-verify.XXXXXX")"
  REAL_TMP="${WORK_BASE}/real-tmp/tests"
  mkdir -p "$REAL_TMP" "${WORK_BASE}/node-compile-probe"
  ln -s "${WORK_BASE}/real-tmp" "${WORK_BASE}/link-tmp"
  LINK_TMP="${WORK_BASE}/link-tmp/tests"
  export TMPDIR="$LINK_TMP"
  export NODE_COMPILE_CACHE="${WORK_BASE}/node-compile-probe"
}

check_tmpdir_leaks() {
  local dir="$1" label="$2" left
  [ -d "$dir" ] || return 0
  left="$(find "$dir" -mindepth 1 ! -name 'xcrun_db*' 2>/dev/null || true)"
  if [ -n "$left" ]; then
    printf 'verify-pr: ERROR: tests leaked files into %s (%s):\n%s\n' "$label" "$dir" "$left" >&2
    return 1
  fi
}

acquire_lock() {
  local lock_dir="$1" waited=0 owner_pid=""
  while ! mkdir "$lock_dir" 2>/dev/null; do
    if [ "$waited" -ge 4 ] && [ -f "${lock_dir}/pid" ]; then
      owner_pid="$(cat "${lock_dir}/pid" 2>/dev/null || true)"
      if [ -n "$owner_pid" ] && ! kill -0 "$owner_pid" 2>/dev/null; then
        log "Reclaiming stale prefix lock ${lock_dir} (dead pid ${owner_pid})"
        rm -rf "$lock_dir" 2>/dev/null || true
        continue
      fi
    fi
    if [ "$waited" -ge 600 ]; then
      die "timed out waiting for npm prefix lock '${lock_dir}'"
    fi
    sleep 0.5
    waited=$((waited + 1))
  done
  ACTIVE_LOCK_DIR="$lock_dir"
  printf '%s\n' "$$" > "${lock_dir}/pid"
}

release_lock() {
  local lock_dir="$1"
  rm -rf "$lock_dir" 2>/dev/null || true
  ACTIVE_LOCK_DIR=""
}

PROVISIONED_NPM_BIN=""

ensure_npm_prefix() {
  local spec="$1"
  PROVISIONED_NPM_BIN=""
  if [ "$spec" = "current" ]; then
    return 0
  fi
  local prefix="${NPM_CACHE_ROOT}/npm-${spec}"
  if [ -f "${prefix}/.ready" ] && [ -x "${prefix}/bin/npm" ]; then
    log "Reusing cached npm@${spec} prefix ($(cat "${prefix}/.ready")) at ${prefix}"
    PROVISIONED_NPM_BIN="${prefix}/bin"
    return 0
  fi

  mkdir -p "$NPM_CACHE_ROOT"
  local lock_dir="${NPM_CACHE_ROOT}/.lock-npm-${spec}"
  acquire_lock "$lock_dir"

  if [ -f "${prefix}/.ready" ] && [ -x "${prefix}/bin/npm" ]; then
    log "Reusing cached npm@${spec} prefix ($(cat "${prefix}/.ready")) at ${prefix}"
    release_lock "$lock_dir"
    PROVISIONED_NPM_BIN="${prefix}/bin"
    return 0
  fi

  local staging="${NPM_CACHE_ROOT}/.staging-npm-${spec}.$$"
  ACTIVE_STAGING_DIR="$staging"
  log "Provisioning npm@${spec} into shared cache ${prefix}"
  remove_tree "$staging" 2>/dev/null || true
  "$INSTALL_NPM" "$spec" "$staging" >/dev/null
  local resolved_ver
  resolved_ver="$("${staging}/bin/npm" --version)"
  [ -n "$resolved_ver" ] || die "installed npm@${spec} produced empty --version"

  if [ -e "$prefix" ]; then
    remove_tree "$prefix"
  fi
  mv "$staging" "$prefix"
  ACTIVE_STAGING_DIR=""
  printf '%s\n' "$resolved_ver" > "${prefix}/.ready.tmp.$$"
  mv "${prefix}/.ready.tmp.$$" "${prefix}/.ready"

  release_lock "$lock_dir"
  log "Cached npm@${spec} (${resolved_ver}) at ${prefix}"
  PROVISIONED_NPM_BIN="${prefix}/bin"
}

USE_NEXTEST=0
if cargo nextest --version >/dev/null 2>&1; then
  USE_NEXTEST=1
fi

run_cargo_tests() {
  if [ "$USE_NEXTEST" -eq 1 ]; then
    cargo nextest run --no-fail-fast "$@"
  else
    cargo test --no-fail-fast "$@"
  fi
}

can_run_tmpfs_check() {
  [ "$SKIP_TMPFS" -eq 0 ] || return 1
  [ "$(uname -s)" = "Linux" ] || return 1
  [ -d /dev/shm ] && [ -w /dev/shm ] || return 1
  local fstype
  fstype="$(df -T /dev/shm 2>/dev/null | awk 'NR == 2 { print $2 }' || true)"
  case "$fstype" in
    btrfs|xfs) return 1 ;;
    *) return 0 ;;
  esac
}

setup_symlinked_tmpdir
export NPM_REFLINK_TEST_SANDBOX=1

if [ "$PRINT_PLAN" -eq 1 ]; then
  printf 'mode=%s\n' "$MODE"
  printf 'npm_specs=%s\n' "$NPM_LIST"
  printf 'npm_cache_root=%s\n' "$NPM_CACHE_ROOT"
  printf 'tmpdir=%s\n' "$TMPDIR"
  printf 'real_tmp=%s\n' "$REAL_TMP"
  printf 'test_sandbox=%s\n' "$NPM_REFLINK_TEST_SANDBOX"
  printf 'test_filter=%s\n' "$TEST_FILTER"
  printf 'skip_gate=%s\n' "$SKIP_GATE"
  printf 'skip_tmpfs=%s\n' "$SKIP_TMPFS"
  printf 'skip_hardlinks_off=%s\n' "$SKIP_HARDLINKS_OFF"
  printf 'run_parity=%s\n' "$RUN_PARITY"
  printf 'use_nextest=%s\n' "$USE_NEXTEST"
  printf 'rustc_wrapper=%s\n' "${RUSTC_WRAPPER:-none}"
  check_tmpdir_leaks "$REAL_TMP" "TMPDIR"
  exit 0
fi

cd "$REPO_ROOT"

if [ -n "${RUSTC_WRAPPER:-}" ]; then
  log "Using RUSTC_WRAPPER=${RUSTC_WRAPPER}"
fi

if [ "$SKIP_GATE" -eq 0 ]; then
  log "Running Rust gate (fmt, clippy, repo-lint)"
  cargo "+${RUSTFMT_TOOLCHAIN}" fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo repo-lint
  cargo repo-lint docs
fi

log "Using symlinked TMPDIR=${TMPDIR} (backing dir: ${REAL_TMP})"

FIRST_NPM_BIN=""
for spec in "${NPM_SPECS[@]}"; do
  ensure_npm_prefix "$spec"
  npm_bin="$PROVISIONED_NPM_BIN"
  if [ -z "$FIRST_NPM_BIN" ]; then
    FIRST_NPM_BIN="$npm_bin"
  fi
  if [ -n "$npm_bin" ]; then
    run_path="${npm_bin}:${ORIG_PATH}"
  else
    run_path="$ORIG_PATH"
  fi
  npm_ver="$(PATH="$run_path" npm --version)"
  npm_major="${npm_ver%%.*}"
  compile_cache="${WORK_BASE}/node-compile-${npm_ver}"
  mkdir -p "$compile_cache"

  log "Running workspace tests with npm ${npm_ver} (spec: ${spec}, TMPDIR=${TMPDIR})"
  if [ "$npm_major" -ge 11 ]; then
    require_parity="1"
  else
    require_parity="0"
  fi

  if [ -n "$TEST_FILTER" ]; then
    PATH="$run_path" \
      NODE_COMPILE_CACHE="$compile_cache" \
      NPM_REFLINK_TEST_NPM_VERSION="$npm_ver" \
      NPM_REFLINK_REQUIRE_NPM_PATH_PARITY="$require_parity" \
      NPM_REFLINK_TEST_SANDBOX=1 \
      run_cargo_tests --workspace "$TEST_FILTER"
  else
    PATH="$run_path" \
      NODE_COMPILE_CACHE="$compile_cache" \
      NPM_REFLINK_TEST_NPM_VERSION="$npm_ver" \
      NPM_REFLINK_REQUIRE_NPM_PATH_PARITY="$require_parity" \
      NPM_REFLINK_TEST_SANDBOX=1 \
      run_cargo_tests --workspace
  fi
  check_tmpdir_leaks "$REAL_TMP" "TMPDIR after npm ${npm_ver}"
done

if can_run_tmpfs_check; then
  SHM_WORK="$(mktemp -d /dev/shm/npm-reflink-verify.XXXXXX)"
  mkdir -p "${SHM_WORK}/fs" "${SHM_WORK}/e2e-tmp"
  log "Running non-CoW tmpfs verification on ${SHM_WORK} (emulating ext4/hardlink)"
  NPM_REFLINK_TEST_ROOT="${SHM_WORK}/fs" \
    NPM_REFLINK_TEST_EXPECT="hardlink" \
    NPM_REFLINK_TEST_SANDBOX=1 \
    cargo test -p npm-reflink-fs -- --nocapture

  if [ -n "$FIRST_NPM_BIN" ]; then
    shm_path="${FIRST_NPM_BIN}:${ORIG_PATH}"
  else
    shm_path="$ORIG_PATH"
  fi
  shm_npm_ver="$(PATH="$shm_path" npm --version)"
  PATH="$shm_path" \
    TMPDIR="${SHM_WORK}/e2e-tmp" \
    NODE_COMPILE_CACHE="${WORK_BASE}/node-compile-${shm_npm_ver}" \
    NPM_REFLINK_TEST_NPM_VERSION="$shm_npm_ver" \
    NPM_REFLINK_TEST_SANDBOX=1 \
    run_cargo_tests -p npm-reflink-cli --test fast_path_cli
  check_tmpdir_leaks "${SHM_WORK}/e2e-tmp" "/dev/shm tmpfs TMPDIR"
elif [ "$SKIP_TMPFS" -eq 0 ]; then
  log "Skipping /dev/shm tmpfs check (not on Linux with writable non-CoW /dev/shm)"
fi

if [ "$SKIP_HARDLINKS_OFF" -eq 0 ]; then
  if [ -n "$FIRST_NPM_BIN" ]; then
    hl_path="${FIRST_NPM_BIN}:${ORIG_PATH}"
  else
    hl_path="$ORIG_PATH"
  fi
  hl_npm_ver="$(PATH="$hl_path" npm --version)"
  hl_compile_cache="${WORK_BASE}/node-compile-${hl_npm_ver}"
  mkdir -p "$hl_compile_cache"
  log "Running NPM_REFLINK_HARDLINKS=0 verification with npm ${hl_npm_ver}"
  if [ -n "$TEST_FILTER" ]; then
    PATH="$hl_path" \
      NODE_COMPILE_CACHE="$hl_compile_cache" \
      NPM_REFLINK_TEST_NPM_VERSION="$hl_npm_ver" \
      NPM_REFLINK_HARDLINKS=0 \
      NPM_REFLINK_TEST_SANDBOX=1 \
      run_cargo_tests --workspace "$TEST_FILTER"
  else
    PATH="$hl_path" \
      NODE_COMPILE_CACHE="$hl_compile_cache" \
      NPM_REFLINK_TEST_NPM_VERSION="$hl_npm_ver" \
      NPM_REFLINK_HARDLINKS=0 \
      NPM_REFLINK_TEST_SANDBOX=1 \
      run_cargo_tests -p npm-reflink-cli --test fast_path_cli
    PATH="$hl_path" \
      NODE_COMPILE_CACHE="$hl_compile_cache" \
      NPM_REFLINK_TEST_NPM_VERSION="$hl_npm_ver" \
      NPM_REFLINK_HARDLINKS=0 \
      NPM_REFLINK_TEST_SANDBOX=1 \
      run_cargo_tests -p npm-reflink-cli --test hook_e2e \
      hook_root_postinstall_patches_regular_dep_and_hardlinks_opt_out
  fi
  check_tmpdir_leaks "$REAL_TMP" "TMPDIR after NPM_REFLINK_HARDLINKS=0"
fi

if [ "$RUN_PARITY" -eq 1 ]; then
  log "Building npm-reflink with --profile e2e"
  cargo build --profile e2e -p npm-reflink-cli
  e2e_bin="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/e2e/npm-reflink"
  [ -x "$e2e_bin" ] || die "expected e2e binary at '${e2e_bin}'"

  parity_npm_args=()
  if [ -n "$FIRST_NPM_BIN" ]; then
    parity_npm_args=(--npm-bin "$FIRST_NPM_BIN")
  fi
  parity_fixture_args=()
  if [ "$MODE" != "full" ]; then
    parity_fixture_args=(--fixture hoisted)
  fi

  log "Running parity.sh (default hardlinks) with ${e2e_bin}"
  NPM_REFLINK_TEST_SANDBOX=1 \
    "$PARITY_SCRIPT" --bin "$e2e_bin" \
    ${parity_npm_args[@]+"${parity_npm_args[@]}"} \
    ${parity_fixture_args[@]+"${parity_fixture_args[@]}"} \
    --work-dir "${WORK_BASE}/parity-default"

  log "Running parity.sh (NPM_REFLINK_HARDLINKS=0) with ${e2e_bin}"
  NPM_REFLINK_HARDLINKS=0 NPM_REFLINK_TEST_SANDBOX=1 \
    "$PARITY_SCRIPT" --bin "$e2e_bin" \
    ${parity_npm_args[@]+"${parity_npm_args[@]}"} \
    ${parity_fixture_args[@]+"${parity_fixture_args[@]}"} \
    --work-dir "${WORK_BASE}/parity-no-hardlinks"
fi

check_tmpdir_leaks "$REAL_TMP" "TMPDIR at end of run"
target_dir="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
if [ -d "$target_dir" ]; then
  target_size="$(du -sh "$target_dir" 2>/dev/null | awk '{ print $1 }' || true)"
  if [ -n "$target_size" ]; then
    log "Worktree target/ disk usage: ${target_size} (${target_dir}; run 'cargo clean' before handback if no longer needed)"
  fi
fi
log "All verification checks passed"
