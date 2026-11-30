#!/usr/bin/env bash
set -euo pipefail

# Benchmark harness for npm-reflink comparing npm ci, npm install, pnpm, bun,
# and npm-reflink (`npm ci` and `npm install` with the hook loaded) across
# pinned commits of microsoft/TypeScript, WordPress/gutenberg, and
# microsoft/vscode.
#
# Runs natively on macOS or Linux, or inside the npm-reflink-dev Lima VM across
# /mnt/btrfs, /mnt/xfs, and /mnt/ext4 via --lima.
#
# Compatible with macOS system Bash 3.2 as well as GNU Bash 5.x.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT_PATH="${SCRIPT_DIR}/$(basename "${BASH_SOURCE[0]}")"
readonly SCRIPT_DIR SCRIPT_PATH

readonly DEFAULT_WORK_DIR="${NPM_REFLINK_BENCH_DIR:-/tmp/npm-reflink-bench}"
readonly LIMA_MOUNTS=("/mnt/btrfs" "/mnt/xfs" "/mnt/ext4")

# Pinned commits matching crates/npm-reflink-core/tests/fixtures/README.md.
readonly TS_REPO_URL="https://github.com/microsoft/TypeScript.git"
readonly TS_COMMIT="050880ce59e30b356b686bd3144efe24f875ebc8"
readonly GUTENBERG_REPO_URL="https://github.com/WordPress/gutenberg.git"
readonly GUTENBERG_COMMIT="b57a0d1f92ff5e7de75be1d371f0870da903b3a2"
# `1.148.0`. VS Code moved to pnpm in `1.146.0` and ships no `package-lock.json`,
# so the harness generates one (see ensure_npm_lockfile).
readonly VSCODE_REPO_URL="https://github.com/microsoft/vscode.git"
readonly VSCODE_COMMIT="661626d0e72f97806550790a98fb87116c9db825"

# The npm-reflink binary under test, and the hook it writes into the scratch
# directory. Set in main and run_benchmark_suite.
NPM_REFLINK_BENCH_BIN="${NPM_REFLINK_BENCH_BIN:-}"
NPM_REFLINK_HOOK=""

# A shell set up by `npm-reflink enable` preloads the user's hook through
# NODE_OPTIONS, and every timed command inherits this environment. Clear it so
# the npm, pnpm and bun baselines run unhooked and npm-reflink runs load only
# the hook set below. Other NODE_OPTIONS flags go too, so every tool starts
# Node the same way.
unset NODE_OPTIONS NPM_REFLINK NPM_REFLINK_BIN NPM_REFLINK_DEBUG NPM_REFLINK_DIR

usage() {
  cat <<EOF
Usage: scripts/bench.sh [options]

Options:
  --quick                 Fast pass: defaults to the 'typescript' repo with
                          reduced hyperfine runs (cold: 1, warm-worktree: 2,
                          repeat: 2; warmup: 0). Target: < 10 minutes.
  --repo <name>           Repo to benchmark: typescript, gutenberg, vscode,
                          or all (default: all; typescript when --quick is set).
  --scenario <name>       Scenario: cold, warm-worktree, repeat, or all
                          (default: all).
  --tool <name>           Tool: npm-ci, npm-install, pnpm, bun, npm-reflink
                          (npm ci with the hook), npm-reflink-install
                          (npm install with the hook), or all (default: all).
  --work-dir <dir>        Scratch directory outside the repo for clones,
                          worktrees, and isolated caches
                          (default: ${DEFAULT_WORK_DIR}).
  --runs <n>              Override hyperfine --runs for warm-worktree & repeat.
  --cold-runs <n>         Override hyperfine --runs for cold scenario.
  --warmup <n>            Override hyperfine --warmup for warm-worktree & repeat.
  --npm-reflink-bin <path>
                          npm-reflink binary to benchmark (default:
                          \$NPM_REFLINK_BENCH_BIN, else the release build in
                          \${CARGO_TARGET_DIR:-target}/release/npm-reflink).
                          Not forwarded with --lima; the VM uses its own build.
  --lima                  Run inside the npm-reflink-dev Lima VM on /mnt/btrfs,
                          /mnt/xfs, and /mnt/ext4 (or --mount <path>).
  --mount <path>          With --lima, run only on a specific mount point.
  --clean                 Delete the scratch directory (--work-dir, or all
                          /mnt/*/npm-reflink-bench dirs with --lima) and exit.
                          Only deletes directories bench.sh created (they
                          hold a .npm-reflink-bench marker).
  -h, --help              Show this help text.
EOF
}

repo_url() {
  case "$1" in
    typescript) echo "$TS_REPO_URL" ;;
    gutenberg)  echo "$GUTENBERG_REPO_URL" ;;
    vscode)     echo "$VSCODE_REPO_URL" ;;
    *)
      echo "ERROR: unknown repo '$1'" >&2
      exit 1
      ;;
  esac
}

repo_commit() {
  case "$1" in
    typescript) echo "$TS_COMMIT" ;;
    gutenberg)  echo "$GUTENBERG_COMMIT" ;;
    vscode)     echo "$VSCODE_COMMIT" ;;
    *)
      echo "ERROR: unknown repo '$1'" >&2
      exit 1
      ;;
  esac
}

# Deletes a directory tree the harness created. npm-reflink Store Entries are
# read-only, so restore owner write permission first. `chmod -R` does not
# follow symlinks met during the walk, so nothing outside the tree changes.
remove_tree() {
  local dir="$1"
  [ -e "$dir" ] || return 0
  chmod -R u+w "$dir" 2>/dev/null || true
  rm -rf "$dir"
}

require_cmd() {
  local cmd="$1"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "ERROR: required command '${cmd}' not found on PATH." >&2
    exit 1
  fi
}

fs_type_for_path() {
  local target="$1"
  case "$(uname -s)" in
    Darwin)
      local dev
      dev="$(df -P "$target" | awk 'NR == 2 {print $1}')"
      diskutil info "$dev" 2>/dev/null | awk -F': *' '/File System Personality|Type \(Bundle\)/ {print $2; exit}' || echo "apfs"
      ;;
    Linux)
      if command -v findmnt >/dev/null 2>&1; then
        findmnt -no FSTYPE --target "$target" 2>/dev/null || df -T "$target" | awk 'NR == 2 {print $2}'
      else
        df -T "$target" | awk 'NR == 2 {print $2}'
      fi
      ;;
    *)
      echo "unknown"
      ;;
  esac
}

sync_fs() {
  local target="$1"
  sync
  if [ "$(uname -s)" = "Linux" ] && command -v btrfs >/dev/null 2>&1; then
    if [ "$(fs_type_for_path "$target")" = "btrfs" ]; then
      btrfs filesystem sync "$target" >/dev/null 2>&1 || true
    fi
  fi
}

df_used_kib() {
  local target="$1"
  df -Pk "$target" | awk 'NR == 2 {print $3}'
}

du_kib() {
  local target="$1"
  if [ -d "$target" ]; then
    du -sk "$target" | awk '{print $1}'
  else
    echo 0
  fi
}

format_mib() {
  local kib="$1"
  awk -v k="$kib" 'BEGIN { printf "%.1f", k / 1024.0 }'
}

ensure_repo_clone() {
  local repo="$1"
  local work_dir="$2"
  local repo_dir="${work_dir}/repos/${repo}"
  local url sha
  url="$(repo_url "$repo")"
  sha="$(repo_commit "$repo")"

  if [ -d "${repo_dir}/.git" ]; then
    local current_head
    current_head="$(git -C "$repo_dir" rev-parse HEAD 2>/dev/null || true)"
    if [ "$current_head" = "$sha" ]; then
      git -C "$repo_dir" worktree prune
      return 0
    fi
    rm -rf "$repo_dir"
  fi

  echo "==> Cloning ${repo} @ ${sha:0:12} into ${repo_dir}"
  mkdir -p "$repo_dir"
  git -C "$repo_dir" init -q
  git -C "$repo_dir" remote add origin "$url"
  git -C "$repo_dir" fetch --depth 1 origin "$sha"
  git -C "$repo_dir" checkout -q --detach FETCH_HEAD
}

reset_worktree() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  local repo_dir="${work_dir}/repos/${repo}"
  local sha
  sha="$(repo_commit "$repo")"

  if [ -e "$wt_dir" ]; then
    git -C "$repo_dir" worktree remove --force "$wt_dir" >/dev/null 2>&1 || remove_tree "$wt_dir"
  fi
  git -C "$repo_dir" worktree prune
  mkdir -p "$(dirname "$wt_dir")"
  git -C "$repo_dir" worktree add --quiet --force --detach "$wt_dir" "$sha"
  # Every tool installs from the same package.json, without a `packageManager`
  # pin that shims (corepack, vp, volta) would follow to a different npm.
  strip_package_manager_field "${wt_dir}/package.json"
  # Node version pins make the same shims switch Node, and with it npm.
  rm -f "${wt_dir}/.nvmrc" "${wt_dir}/.node-version"
  apply_generated_npm_lockfile "$repo" "$work_dir" "$wt_dir"
}

# Repos without a package-lock.json of their own, for which the harness
# generates one.
repo_generates_npm_lockfile() {
  [ "$1" = "vscode" ]
}

# For a repo without a package-lock.json, removes its pnpm files and copies in
# the generated lockfile (once ensure_npm_lockfile made it), so every tool
# installs the root package.json's tree from the same lockfile: npm and
# npm-reflink directly, pnpm via `pnpm import`, and bun by migrating it.
# The tree has peer conflicts that the repo's pnpm settings ignore, so npm
# needs `legacy-peer-deps=true`, the setting VS Code's own `.npmrc` carried
# until it moved to pnpm. npm-reflink's Fast-Path does not support it, so
# npm-reflink installs through npm with the Extract Hook here.
apply_generated_npm_lockfile() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  repo_generates_npm_lockfile "$repo" || return 0
  rm -f "${wt_dir}/pnpm-lock.yaml" "${wt_dir}/pnpm-workspace.yaml" "${wt_dir}/.pnpmfile.mjs" \
    "${wt_dir}/.pnpmfile.cjs"
  printf 'legacy-peer-deps=true\n' >"${wt_dir}/.npmrc"
  local lock="${work_dir}/npm-locks/${repo}/package-lock.json"
  if [ -f "$lock" ]; then
    cp "$lock" "${wt_dir}/package-lock.json"
  fi
}

# Generates package-lock.json once per scratch directory with
# `npm install --package-lock-only`, under the `.npmrc` that
# apply_generated_npm_lockfile writes. It records npm's resolution of the root
# package.json on the day it ran. pnpm-only settings in pnpm-workspace.yaml
# (overrides, patches, packageExtensions) do not apply. Delete
# npm-locks/<repo>/ under the scratch directory to regenerate it.
ensure_npm_lockfile() {
  local repo="$1"
  local work_dir="$2"
  repo_generates_npm_lockfile "$repo" || return 0
  local lock_dest="${work_dir}/npm-locks/${repo}/package-lock.json"
  if [ -f "$lock_dest" ]; then
    return 0
  fi

  local gen_wt="${work_dir}/worktrees/${repo}/npm-lock-gen"
  echo "==> Generating package-lock.json for ${repo} via 'npm install --package-lock-only'"
  reset_worktree "$repo" "$work_dir" "$gen_wt"
  (
    cd "$gen_wt"
    npm_config_cache="${work_dir}/caches/npm-lock-gen" \
      npm install --package-lock-only --ignore-scripts --no-audit --no-fund >/dev/null
  )
  mkdir -p "$(dirname "$lock_dest")"
  cp "${gen_wt}/package-lock.json" "$lock_dest"
  remove_worktree "$repo" "$work_dir" "$gen_wt"
  rm -rf "${work_dir}/caches/npm-lock-gen"
  # shellcheck disable=SC2016 # The single-quoted program is JavaScript, not shell.
  node -e '
    const l = require(process.argv[1]);
    const n = Object.keys(l.packages).filter((k) => k).length;
    console.log(`    lockfileVersion ${l.lockfileVersion}, ${n} packages`);
  ' "$lock_dest"
}

# For the npm tools, fails when `npm` inside a worktree is not the npm the
# harness reports, e.g. because a shim switched versions based on project files.
assert_same_npm() {
  local tool="$1"
  local wt_dir="$2"
  case "$tool" in
    npm-ci | npm-install | npm-reflink | npm-reflink-install) ;;
    *) return 0 ;;
  esac
  local outside inside
  outside="$(npm --version 2>/dev/null || echo n/a)"
  inside="$(cd "$wt_dir" && npm --version 2>/dev/null || echo n/a)"
  if [ "$outside" != "$inside" ]; then
    echo "ERROR: npm in ${wt_dir} is ${inside}, but npm outside it is ${outside}." >&2
    echo "       A toolchain shim is switching npm versions; benchmark results would be wrong." >&2
    exit 1
  fi
}

remove_worktree() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  local repo_dir="${work_dir}/repos/${repo}"

  if [ -e "$wt_dir" ]; then
    git -C "$repo_dir" worktree remove --force "$wt_dir" >/dev/null 2>&1 || remove_tree "$wt_dir"
  fi
  git -C "$repo_dir" worktree prune
}

# Strip packageManager / volta / devEngines.packageManager in disposable worktrees so
# toolchain shims (corepack, vp) run the npm under test and pnpm does not reject
# a repo pinned to npm.
strip_package_manager_field() {
  local pkg_json="$1"
  if [ -f "$pkg_json" ]; then
    node -e '
      const fs = require("fs");
      const p = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
      let changed = false;
      if (Object.prototype.hasOwnProperty.call(p, "packageManager")) {
        delete p.packageManager;
        changed = true;
      }
      if (Object.prototype.hasOwnProperty.call(p, "volta")) {
        delete p.volta;
        changed = true;
      }
      if (p.devEngines && Object.prototype.hasOwnProperty.call(p.devEngines, "packageManager")) {
        delete p.devEngines.packageManager;
        changed = true;
      }
      if (changed) {
        fs.writeFileSync(process.argv[1], JSON.stringify(p, null, 2) + "\n");
      }
    ' "$pkg_json"
  fi
}

prepare_pnpm_worktree() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  strip_package_manager_field "${wt_dir}/package.json"
  cp "${work_dir}/pnpm-locks/${repo}/pnpm-lock.yaml" "${wt_dir}/pnpm-lock.yaml"
}

ensure_pnpm_lockfile() {
  local repo="$1"
  local work_dir="$2"
  local lock_dest="${work_dir}/pnpm-locks/${repo}/pnpm-lock.yaml"

  if [ -f "$lock_dest" ]; then
    return 0
  fi

  local import_wt="${work_dir}/worktrees/${repo}/pnpm-import"
  echo "==> Generating pnpm-lock.yaml for ${repo} via 'pnpm import'"
  reset_worktree "$repo" "$work_dir" "$import_wt"
  strip_package_manager_field "${import_wt}/package.json"
  (
    cd "$import_wt"
    npm_config_manage_package_manager_versions=false pnpm import >/dev/null
  )
  mkdir -p "$(dirname "$lock_dest")"
  cp "${import_wt}/pnpm-lock.yaml" "$lock_dest"
  remove_worktree "$repo" "$work_dir" "$import_wt"
}

# The npm subcommand a hooked tool runs: `ci` for npm-reflink and `install` for
# npm-reflink-install. Prints nothing for unhooked tools.
hooked_npm_command() {
  case "$1" in
    npm-reflink) echo "ci" ;;
    npm-reflink-install) echo "install" ;;
  esac
}

tool_install_cmd() {
  local tool="$1"
  local wt_dir="$2"
  local cache_dir="$3"

  case "$tool" in
    npm-ci)
      printf 'cd %q && npm_config_cache=%q npm ci --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$cache_dir"
      ;;
    npm-install)
      printf 'cd %q && npm_config_cache=%q npm install --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$cache_dir"
      ;;
    pnpm)
      printf 'cd %q && npm_config_manage_package_manager_versions=false npm_config_cache=%q pnpm install --frozen-lockfile --ignore-scripts --store-dir %q' \
        "$wt_dir" "${cache_dir}/cache" "${cache_dir}/store"
      ;;
    bun)
      printf 'cd %q && BUN_INSTALL_CACHE_DIR=%q bun install --ignore-scripts' \
        "$wt_dir" "$cache_dir"
      ;;
    npm-reflink | npm-reflink-install)
      printf 'cd %q && NODE_OPTIONS=%q NPM_REFLINK_DIR=%q npm_config_cache=%q npm %s --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$(hook_node_options)" "${cache_dir}/store" "${cache_dir}/npm" "$(hooked_npm_command "$tool")"
      ;;
    *)
      echo "ERROR: unknown tool '$tool'" >&2
      exit 1
      ;;
  esac
}

run_tool_install() {
  local tool="$1"
  local wt_dir="$2"
  local cache_dir="$3"

  assert_same_npm "$tool" "$wt_dir"
  mkdir -p "$cache_dir"
  case "$tool" in
    npm-ci)
      (cd "$wt_dir" && npm_config_cache="$cache_dir" npm ci --ignore-scripts --no-audit --no-fund >/dev/null)
      ;;
    npm-install)
      (cd "$wt_dir" && npm_config_cache="$cache_dir" npm install --ignore-scripts --no-audit --no-fund >/dev/null)
      ;;
    pnpm)
      (cd "$wt_dir" && npm_config_manage_package_manager_versions=false npm_config_cache="${cache_dir}/cache" \
        pnpm install --frozen-lockfile --ignore-scripts --store-dir "${cache_dir}/store" >/dev/null)
      ;;
    bun)
      (cd "$wt_dir" && BUN_INSTALL_CACHE_DIR="$cache_dir" bun install --ignore-scripts >/dev/null)
      ;;
    npm-reflink | npm-reflink-install)
      (cd "$wt_dir" && NODE_OPTIONS="$(hook_node_options)" NPM_REFLINK_DIR="${cache_dir}/store" \
        npm_config_cache="${cache_dir}/npm" npm "$(hooked_npm_command "$tool")" \
        --ignore-scripts --no-audit --no-fund >/dev/null)
      ;;
    *)
      echo "ERROR: unknown tool '$tool'" >&2
      exit 1
      ;;
  esac
}

# Internal helper invoked by hyperfine --prepare.
internal_prepare() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"

  local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
  local cache_dir="${work_dir}/caches/${repo}/${tool}"

  case "$scenario" in
    cold)
      remove_tree "$cache_dir"
      mkdir -p "$cache_dir"
      reset_worktree "$repo" "$work_dir" "$wt_dir"
      assert_same_npm "$tool" "$wt_dir"
      if [ "$tool" = "pnpm" ]; then
        prepare_pnpm_worktree "$repo" "$work_dir" "$wt_dir"
      fi
      ;;
    warm-worktree)
      mkdir -p "$cache_dir"
      reset_worktree "$repo" "$work_dir" "$wt_dir"
      assert_same_npm "$tool" "$wt_dir"
      if [ "$tool" = "pnpm" ]; then
        prepare_pnpm_worktree "$repo" "$work_dir" "$wt_dir"
      fi
      ;;
    repeat)
      # Keep existing node_modules in place for repeat install timing.
      ;;
    *)
      echo "ERROR: unknown scenario '${scenario}'" >&2
      exit 1
      ;;
  esac
}

warm_cache_for_tool() {
  local repo="$1"
  local tool="$2"
  local work_dir="$3"
  local cache_dir="${work_dir}/caches/${repo}/${tool}"
  local warm_wt="${work_dir}/worktrees/${repo}/warm-seed-${tool}"

  echo "  -> Warming ${tool} cache for ${repo}..."
  reset_worktree "$repo" "$work_dir" "$warm_wt"
  if [ "$tool" = "pnpm" ]; then
    prepare_pnpm_worktree "$repo" "$work_dir" "$warm_wt"
  fi
  run_tool_install "$tool" "$warm_wt" "$cache_dir"
  remove_worktree "$repo" "$work_dir" "$warm_wt"
}

# NODE_OPTIONS value that preloads the hook. Node splits NODE_OPTIONS on spaces
# outside double quotes and unescapes `\` and `"` inside them, so quote the
# path for a --work-dir that contains spaces.
hook_node_options() {
  local path="$NPM_REFLINK_HOOK"
  path="${path//\\/\\\\}"
  path="${path//\"/\\\"}"
  printf -- '--require "%s"' "$path"
}

# Writes the hook for NPM_REFLINK_BENCH_BIN under the scratch directory, never
# the real ~/.npm-reflink, and sets NPM_REFLINK_HOOK to its path.
ensure_npm_reflink_hook() {
  local work_dir="$1"
  local hook_home="${work_dir}/npm-reflink-hook/home"
  mkdir -p "$hook_home"
  NPM_REFLINK_HOOK="$(HOME="$hook_home" "$NPM_REFLINK_BENCH_BIN" hook path)"
  if [ ! -f "$NPM_REFLINK_HOOK" ]; then
    echo "ERROR: '${NPM_REFLINK_BENCH_BIN} hook path' did not write a hook." >&2
    exit 1
  fi
}

# Runs a hooked tool once more with NPM_REFLINK_DEBUG=1 and prints the hook's
# decision, so the log shows whether the timed runs take the Fast-Path Install
# (or its no-op for `npm install`) or fall back to npm with the Extract Hook,
# and why. For warm-worktree the run installs a fresh probe worktree. For repeat
# it runs in the seeded worktree, the same state the timed runs start from.
report_npm_reflink_path() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"
  local cache_dir="${work_dir}/caches/${repo}/${tool}"
  local log="${work_dir}/results/${repo}-${scenario}-${tool}-path.log"
  local run_wt
  if [ "$scenario" = "repeat" ]; then
    run_wt="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
  else
    run_wt="${work_dir}/worktrees/${repo}/probe-${tool}"
    reset_worktree "$repo" "$work_dir" "$run_wt"
  fi
  mkdir -p "$(dirname "$log")"
  (cd "$run_wt" && NPM_REFLINK_DEBUG=1 \
    NODE_OPTIONS="$(hook_node_options)" NPM_REFLINK_DIR="${cache_dir}/store" \
    npm_config_cache="${cache_dir}/npm" npm "$(hooked_npm_command "$tool")" \
    --ignore-scripts --no-audit --no-fund >/dev/null 2>"$log")
  if [ "$scenario" != "repeat" ]; then
    remove_worktree "$repo" "$work_dir" "$run_wt"
  fi
  echo "  -> ${tool} path (${scenario}, ${log}):"
  grep -E 'fast-path status=|extract hook: hits=' "$log" | sed 's/^/       /' || \
    echo "       (no hook output: the hook did not load)"
}

measure_disk_usage() {
  local repo="$1"
  local tool="$2"
  local work_dir="$3"
  local disk_report="$4"

  local cache_dir="${work_dir}/caches/${repo}/${tool}"
  local disk_wt="${work_dir}/worktrees/${repo}/disk-${tool}"

  # Ensure cache is warm before measuring incremental per-worktree disk usage.
  if [ ! -d "$cache_dir" ] || [ -z "$(ls -A "$cache_dir" 2>/dev/null || true)" ]; then
    warm_cache_for_tool "$repo" "$tool" "$work_dir"
  fi

  reset_worktree "$repo" "$work_dir" "$disk_wt"
  if [ "$tool" = "pnpm" ]; then
    prepare_pnpm_worktree "$repo" "$work_dir" "$disk_wt"
  fi

  sync_fs "$work_dir"
  local used_before used_after df_delta du_nm
  used_before="$(df_used_kib "$work_dir")"

  run_tool_install "$tool" "$disk_wt" "$cache_dir"

  sync_fs "$work_dir"
  used_after="$(df_used_kib "$work_dir")"
  df_delta=$((used_after - used_before))
  du_nm="$(du_kib "${disk_wt}/node_modules")"

  remove_worktree "$repo" "$work_dir" "$disk_wt"

  printf '%s\t%s\t%s\t%s\n' \
    "$tool" \
    "$(format_mib "$du_nm")" \
    "$(format_mib "$df_delta")" \
    "$df_delta" >> "$disk_report"
}

parse_hyperfine_json() {
  local json_file="$1"
  node -e '
    const fs = require("fs");
    const data = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
    const r = data.results[0];
    const s = (r.summary && r.summary.time_wall_clock) ? r.summary.time_wall_clock : r;
    const mean = s.mean.toFixed(3);
    const stddev = s.stddev != null ? s.stddev.toFixed(3) : "n/a";
    const min = s.min.toFixed(3);
    const max = s.max.toFixed(3);
    console.log([mean, stddev, min, max].join("\t"));
  ' "$json_file"
}

# The scratch directory holds this marker so `--clean` only ever deletes a
# directory the harness created.
readonly WORK_DIR_MARKER=".npm-reflink-bench"

# Creates the scratch directory, or reuses one the harness created before.
# Refuses an existing non-empty directory without the marker.
claim_work_dir() {
  local dir="$1"
  if [ -e "$dir" ] && [ ! -f "${dir}/${WORK_DIR_MARKER}" ] \
    && [ -n "$(ls -A "$dir" 2>/dev/null || true)" ]; then
    echo "ERROR: '${dir}' exists, is not empty, and was not created by bench.sh." >&2
    echo "       Pick a new --work-dir; bench.sh only writes to and cleans its own directory." >&2
    exit 1
  fi
  mkdir -p "$dir"
  touch "${dir}/${WORK_DIR_MARKER}"
}

run_benchmark_suite() {
  local work_dir="$1"
  local quick="$2"
  local repo_filter="$3"
  local scenario_filter="$4"
  local tool_filter="$5"
  local warm_runs="$6"
  local cold_runs="$7"
  local warmup_runs="$8"

  require_cmd git
  require_cmd hyperfine
  require_cmd node

  claim_work_dir "$work_dir"

  local fs_type
  fs_type="$(fs_type_for_path "$work_dir")"

  local repos=()
  case "$repo_filter" in
    all)
      if [ "$quick" = "1" ]; then
        repos=("typescript")
      else
        repos=("typescript" "gutenberg" "vscode")
      fi
      ;;
    typescript|gutenberg|vscode)
      repos=("$repo_filter")
      ;;
    *)
      echo "ERROR: invalid --repo '${repo_filter}' (expected typescript, gutenberg, vscode, or all)" >&2
      exit 1
      ;;
  esac

  local scenarios=()
  case "$scenario_filter" in
    all)
      scenarios=("cold" "warm-worktree" "repeat")
      ;;
    cold|warm-worktree|repeat)
      scenarios=("$scenario_filter")
      ;;
    *)
      echo "ERROR: invalid --scenario '${scenario_filter}' (expected cold, warm-worktree, repeat, or all)" >&2
      exit 1
      ;;
  esac

  local tools=()
  case "$tool_filter" in
    all)
      tools=("npm-ci" "npm-install" "pnpm" "bun" "npm-reflink" "npm-reflink-install")
      ;;
    npm-ci|npm-install|pnpm|bun|npm-reflink|npm-reflink-install)
      tools=("$tool_filter")
      ;;
    *)
      echo "ERROR: invalid --tool '${tool_filter}' (expected npm-ci, npm-install, pnpm, bun, npm-reflink, npm-reflink-install, or all)" >&2
      exit 1
      ;;
  esac

  local t
  if [ "${#tools[@]}" -gt 0 ]; then
    for t in "${tools[@]}"; do
      case "$t" in
        npm-ci|npm-install) require_cmd npm ;;
        pnpm) require_cmd pnpm ;;
        bun)  require_cmd bun ;;
        npm-reflink|npm-reflink-install)
          require_cmd npm
          if [ ! -x "$NPM_REFLINK_BENCH_BIN" ]; then
            echo "ERROR: npm-reflink binary '${NPM_REFLINK_BENCH_BIN}' not found." >&2
            echo "       Run 'cargo build --release -p npm-reflink-cli' or pass --npm-reflink-bin." >&2
            exit 1
          fi
          ensure_npm_reflink_hook "$work_dir"
          ;;
      esac
    done
  fi

  local tools_display="(none)"
  if [ "${#tools[@]}" -gt 0 ]; then
    tools_display="${tools[*]}"
  fi

  echo "========================================================================"
  echo "npm-reflink benchmark harness"
  echo "  Host:      $(uname -s) $(uname -m)"
  echo "  Work dir:  ${work_dir} (fs: ${fs_type})"
  echo "  Repos:     ${repos[*]}"
  echo "  Scenarios: ${scenarios[*]}"
  echo "  Tools:     ${tools_display}"
  echo "  Runs:      cold=${cold_runs}, warm/repeat=${warm_runs} (warmup=${warmup_runs})"
  echo "  Versions:  node=$(node --version) npm=$(npm --version 2>/dev/null || echo n/a) pnpm=$(pnpm --version 2>/dev/null || echo n/a) bun=$(bun --version 2>/dev/null || echo n/a) hyperfine=$(hyperfine --version | awk '{print $2}')"
  if [ -n "$NPM_REFLINK_HOOK" ]; then
    echo "  npm-reflink: $("$NPM_REFLINK_BENCH_BIN" --version) (${NPM_REFLINK_BENCH_BIN}), hook ${NPM_REFLINK_HOOK}"
  fi
  echo "========================================================================"

  if [ "${#tools[@]}" -eq 0 ]; then
    return 0
  fi

  local results_dir="${work_dir}/results"
  mkdir -p "$results_dir"

  local repo scenario tool
  for repo in "${repos[@]}"; do
    ensure_repo_clone "$repo" "$work_dir"
    ensure_npm_lockfile "$repo" "$work_dir"

    for tool in "${tools[@]}"; do
      if [ "$tool" = "pnpm" ]; then
        ensure_pnpm_lockfile "$repo" "$work_dir"
      fi
    done

    local timing_tsv="${results_dir}/${repo}-timings.tsv"
    local disk_tsv="${results_dir}/${repo}-disk.tsv"
    : > "$timing_tsv"
    : > "$disk_tsv"

    for scenario in "${scenarios[@]}"; do
      echo ""
      echo "==> [${repo}] Scenario: ${scenario} (fs: ${fs_type})"

      local runs_n warmup_n
      if [ "$scenario" = "cold" ]; then
        runs_n="$cold_runs"
        warmup_n=0
      else
        runs_n="$warm_runs"
        warmup_n="$warmup_runs"
      fi

      for tool in "${tools[@]}"; do
        local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
        local cache_dir="${work_dir}/caches/${repo}/${tool}"
        local json_out="${results_dir}/${repo}-${scenario}-${tool}.json"

        case "$scenario" in
          warm-worktree)
            if [ ! -d "$cache_dir" ] || [ -z "$(ls -A "$cache_dir" 2>/dev/null || true)" ]; then
              warm_cache_for_tool "$repo" "$tool" "$work_dir"
            fi
            if [ -n "$(hooked_npm_command "$tool")" ]; then
              report_npm_reflink_path "$repo" "$scenario" "$tool" "$work_dir"
            fi
            ;;
          repeat)
            if [ ! -d "$cache_dir" ] || [ -z "$(ls -A "$cache_dir" 2>/dev/null || true)" ]; then
              warm_cache_for_tool "$repo" "$tool" "$work_dir"
            fi
            echo "  -> Seeding existing node_modules for ${tool} repeat install..."
            reset_worktree "$repo" "$work_dir" "$wt_dir"
            if [ "$tool" = "pnpm" ]; then
              prepare_pnpm_worktree "$repo" "$work_dir" "$wt_dir"
            fi
            run_tool_install "$tool" "$wt_dir" "$cache_dir"
            ;;
        esac

        local prep_cmd install_cmd
        prep_cmd="$(printf '%q _prepare %q %q %q %q' "$SCRIPT_PATH" "$repo" "$scenario" "$tool" "$work_dir")"
        install_cmd="$(tool_install_cmd "$tool" "$wt_dir" "$cache_dir")"

        echo "  -> Benchmarking ${tool} (${scenario}, runs=${runs_n}, warmup=${warmup_n})..."
        local hf_args=(
          --shell=/bin/sh
          --style=basic
          --warmup "$warmup_n"
          --runs "$runs_n"
          --export-json "$json_out"
          --command-name "${repo}/${scenario}/${tool}"
        )
        if [ "$scenario" != "repeat" ]; then
          hf_args+=(--prepare "$prep_cmd")
        fi

        hyperfine "${hf_args[@]}" "$install_cmd"

        local stats
        stats="$(parse_hyperfine_json "$json_out")"
        printf '%s\t%s\t%s\n' "$scenario" "$tool" "$stats" >> "$timing_tsv"

        # Probe repeat after the timed runs, so hooked tools get no extra untimed pass.
        if [ "$scenario" = "repeat" ] && [ -n "$(hooked_npm_command "$tool")" ]; then
          report_npm_reflink_path "$repo" "$scenario" "$tool" "$work_dir"
        fi

        remove_worktree "$repo" "$work_dir" "$wt_dir"
      done
    done

    echo ""
    echo "==> [${repo}] Measuring per-worktree disk usage (du vs df delta, fs: ${fs_type})"
    for tool in "${tools[@]}"; do
      measure_disk_usage "$repo" "$tool" "$work_dir" "$disk_tsv"
    done

    echo ""
    echo "### Summary: ${repo} (${fs_type}, $(uname -s) $(uname -m))"
    echo ""
    echo "| Scenario | Tool | Mean (s) | Stddev (s) | Min (s) | Max (s) |"
    echo "| --- | --- | ---: | ---: | ---: | ---: |"
    while IFS=$'\t' read -r sc tl mean sd min max; do
      printf '| %s | %s | %s | %s | %s | %s |\n' "$sc" "$tl" "$mean" "$sd" "$min" "$max"
    done < "$timing_tsv"

    echo ""
    echo "| Tool | node_modules \`du\` (MiB) | \`df\` delta (MiB) |"
    echo "| --- | ---: | ---: |"
    while IFS=$'\t' read -r tl du_mib df_mib _raw_kib; do
      printf '| %s | %s | %s |\n' "$tl" "$du_mib" "$df_mib"
    done < "$disk_tsv"
  done
}

run_in_lima() {
  local clean_mode="$1"
  local mount_filter="$2"
  shift 2

  local sandbox_sh="${SCRIPT_DIR}/sandbox.sh"
  local mounts=()
  if [ -n "$mount_filter" ]; then
    mounts=("$mount_filter")
  else
    mounts=("${LIMA_MOUNTS[@]}")
  fi

  local m
  for m in "${mounts[@]}"; do
    local vm_work_dir="${m}/npm-reflink-bench"
    if [ "$clean_mode" = "1" ]; then
      echo "==> Cleaning ${vm_work_dir} inside Lima VM..."
      "$sandbox_sh" shell -- /workspace/scripts/bench.sh --clean --work-dir "$vm_work_dir"
    else
      echo ""
      echo "########################################################################"
      echo "Running benchmark inside Lima VM on mount: ${m}"
      echo "########################################################################"
      if [ "$#" -gt 0 ]; then
        "$sandbox_sh" shell -- /workspace/scripts/bench.sh --work-dir "$vm_work_dir" "$@"
      else
        "$sandbox_sh" shell -- /workspace/scripts/bench.sh --work-dir "$vm_work_dir"
      fi
    fi
  done
}

main() {
  if [ "${1:-}" = "_prepare" ]; then
    shift
    internal_prepare "$@"
    exit 0
  fi

  local quick=0
  local clean_mode=0
  local lima_mode=0
  local mount_filter=""
  local repo_filter="all"
  local scenario_filter="all"
  local tool_filter="all"
  local work_dir="$DEFAULT_WORK_DIR"
  local warm_runs=""
  local cold_runs=""
  local warmup_runs=""
  local forward_args=()

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --quick)
        quick=1
        forward_args+=("$1")
        shift
        ;;
      --repo)
        repo_filter="${2:-}"
        forward_args+=("$1" "$repo_filter")
        shift 2
        ;;
      --scenario)
        scenario_filter="${2:-}"
        forward_args+=("$1" "$scenario_filter")
        shift 2
        ;;
      --tool)
        tool_filter="${2:-}"
        forward_args+=("$1" "$tool_filter")
        shift 2
        ;;
      --work-dir)
        work_dir="${2:-}"
        shift 2
        ;;
      --runs)
        warm_runs="${2:-}"
        forward_args+=("$1" "$warm_runs")
        shift 2
        ;;
      --cold-runs)
        cold_runs="${2:-}"
        forward_args+=("$1" "$cold_runs")
        shift 2
        ;;
      --warmup)
        warmup_runs="${2:-}"
        forward_args+=("$1" "$warmup_runs")
        shift 2
        ;;
      --npm-reflink-bin)
        NPM_REFLINK_BENCH_BIN="${2:-}"
        shift 2
        ;;
      --lima)
        lima_mode=1
        shift
        ;;
      --mount)
        mount_filter="${2:-}"
        shift 2
        ;;
      --clean)
        clean_mode=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        echo "ERROR: unknown option '$1'" >&2
        usage >&2
        exit 1
        ;;
    esac
  done

  if [ "$lima_mode" = "1" ]; then
    if [ "${#forward_args[@]}" -gt 0 ]; then
      run_in_lima "$clean_mode" "$mount_filter" "${forward_args[@]}"
    else
      run_in_lima "$clean_mode" "$mount_filter"
    fi
    exit 0
  fi

  # `git -C <clone> worktree add` resolves relative paths against the clone,
  # so every path built from the scratch directory must be absolute.
  case "$work_dir" in
    /*) ;;
    "") ;;
    *) work_dir="${PWD}/${work_dir}" ;;
  esac
  # Work on the real directory: with a symlinked --work-dir, the marker check
  # would follow the link while `rm -rf` removed only the link itself. `cd -P`
  # resolves symlinks before `..`, as the kernel does; a logical `cd` would
  # collapse `link/..` first and could pick a different directory.
  # Command substitution strips trailing newlines, so append a sentinel and
  # remove it plus `pwd`'s own newline to keep names ending in newlines intact.
  if [ -d "$work_dir" ]; then
    work_dir="$(cd -P -- "$work_dir" && pwd -P && printf x)"
    work_dir="${work_dir%x}"
    work_dir="${work_dir%?}"
  fi

  if [ "$clean_mode" = "1" ]; then
    if [ -z "$work_dir" ] || [ "$work_dir" = "/" ]; then
      echo "ERROR: refusing to clean unsafe path '${work_dir}'" >&2
      exit 1
    fi
    if [ -e "$work_dir" ] && [ ! -f "${work_dir}/${WORK_DIR_MARKER}" ]; then
      echo "ERROR: refusing to clean '${work_dir}': it has no ${WORK_DIR_MARKER} marker, so bench.sh did not create it." >&2
      exit 1
    fi
    if [ -d "$work_dir" ]; then
      echo "Removing benchmark scratch directory '${work_dir}'..."
      remove_tree "$work_dir"
    else
      echo "Benchmark scratch directory '${work_dir}' does not exist."
    fi
    exit 0
  fi

  if [ -z "$NPM_REFLINK_BENCH_BIN" ]; then
    NPM_REFLINK_BENCH_BIN="${CARGO_TARGET_DIR:-${SCRIPT_DIR}/../target}/release/npm-reflink"
  fi
  case "$NPM_REFLINK_BENCH_BIN" in
    /*) ;;
    *) NPM_REFLINK_BENCH_BIN="${PWD}/${NPM_REFLINK_BENCH_BIN}" ;;
  esac

  if [ -z "$warm_runs" ]; then
    if [ "$quick" = "1" ]; then warm_runs=2; else warm_runs=5; fi
  fi
  if [ -z "$cold_runs" ]; then
    if [ "$quick" = "1" ]; then cold_runs=1; else cold_runs=3; fi
  fi
  if [ -z "$warmup_runs" ]; then
    if [ "$quick" = "1" ]; then warmup_runs=0; else warmup_runs=1; fi
  fi

  run_benchmark_suite \
    "$work_dir" \
    "$quick" \
    "$repo_filter" \
    "$scenario_filter" \
    "$tool_filter" \
    "$warm_runs" \
    "$cold_runs" \
    "$warmup_runs"
}

main "$@"
