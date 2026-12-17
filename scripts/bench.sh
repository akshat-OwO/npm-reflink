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
# Bun's install benchmark fixture (a create-t3-app project), so results compare
# with bun.sh. It ships only package.json and bun.lock, so the harness downloads
# the files below at this commit into a local repository and generates a
# package-lock.json (see ensure_fixture_repo and ensure_npm_lockfile).
readonly T3_REPO_URL="https://github.com/oven-sh/bun.git"
readonly T3_COMMIT="1f134a132c3bd62135ca14b5f4e2ed1697615332"
readonly T3_FIXTURE_DIR="bench/install"
readonly T3_FIXTURE_FILES=(package.json next.config.js next-env.d.ts .eslintrc.js .gitignore README.md)

# Dependencies the `update` scenario adds to package.json on top of an installed
# tree, after pnpm's `updatedDependencies` scenario. pnpm's own list pins React
# 15 and Babel 6, whose peer dependencies conflict with these repos, so this is
# a set of standalone packages at exact versions instead; axios brings
# transitive ranges to resolve.
readonly UPDATE_DEPENDENCIES='{"lodash":"4.17.21","date-fns":"4.1.0","uuid":"11.1.0","chalk":"5.4.1","commander":"13.1.0","yaml":"2.7.1","axios":"1.8.4","dayjs":"1.11.13"}'

# The local registry mirror (scripts/bench-registry.mjs). Recorded packuments
# name the mirror's origin, so it always listens on the same port.
readonly DEFAULT_MIRROR_PORT=48731
readonly DEFAULT_RTT_MS=50
readonly DEFAULT_BANDWIDTH_MBIT=200
readonly UPSTREAM_REGISTRY="https://registry.npmjs.org/"
# Set while the mirror serves timed runs: its origin (`http://127.0.0.1:<port>`).
# Exported, so hyperfine's `_prepare` subprocesses rewrite lockfiles too.
NPM_REFLINK_BENCH_MIRROR="${NPM_REFLINK_BENCH_MIRROR:-}"
MIRROR_PID=""
MIRROR_DIR=""

# The npm-reflink binary under test without --build. Set in main.
NPM_REFLINK_BENCH_BIN="${NPM_REFLINK_BENCH_BIN:-}"
# The npm-reflink builds the hooked tools run with, as parallel arrays: a label,
# a binary and a commit (empty: read from the git checkout that holds the
# binary). `--build <label>=<bin>` adds one. Without --build, main adds one
# build with an empty label, NPM_REFLINK_BENCH_BIN, whose variants keep the
# plain tool names.
BUILD_LABELS=()
BUILD_BINS=()
BUILD_COMMITS=()
# Where each build's hook path is written: <dir>/<label or default>/hook-path.
# Exported for `_prepare`, which installs hooked tools in the update scenario.
NPM_REFLINK_BENCH_HOOK_DIR="${NPM_REFLINK_BENCH_HOOK_DIR:-}"
# Set to 1 once a hooked tool is selected and its hooks are written.
HOOKED_SELECTED=0
# 1 with --interleave; recorded in run-meta.json.
INTERLEAVED=0

# A shell set up by `npm-reflink enable` preloads the user's hook through
# NODE_OPTIONS, and every timed command inherits this environment. Clear it so
# the npm, pnpm and bun baselines run unhooked and npm-reflink runs load only
# the hook set below. Other NODE_OPTIONS flags go too, so every tool starts
# Node the same way.
unset NODE_OPTIONS NPM_REFLINK NPM_REFLINK_BIN NPM_REFLINK_DEBUG NPM_REFLINK_DIR
# `_prepare` runs in a hyperfine subprocess and needs the mirror origin the
# parent exported; every other entry point starts without one.
if [ "${1:-}" != "_prepare" ]; then
  NPM_REFLINK_BENCH_MIRROR=""
  NPM_REFLINK_BENCH_HOOK_DIR=""
fi

usage() {
  cat <<EOF
Usage: scripts/bench.sh [options]

Options:
  --quick                 Fast pass: defaults to the 'typescript' repo with
                          reduced hyperfine runs (cold: 1, warm-worktree: 2,
                          repeat: 2; warmup: 0). Target: < 10 minutes.
  --repo <name>           Repo to benchmark: t3, typescript, gutenberg,
                          vscode, or all (default: all; typescript when
                          --quick is set). git-deps runs the separate Git
                          dependency suite (scripts/bench-git-deps.mjs):
                          npm ci against two npm-reflink builds over the
                          mirror, scenarios cold, registry-bump and git-bump,
                          --runs rounds (default 8). It needs
                          --baseline-bin and is not part of all.
  --scenario <name>       Scenario: cold, cold-nolock, warm-worktree,
                          warm-nolock, repeat, update, or all (default:
                          all). The -nolock scenarios delete every lockfile
                          first, and update adds dependencies to an
                          installed project's package.json, so npm-ci and
                          npm-reflink (npm ci) skip all three.
  --tool <name>           Tool: npm-ci, npm-install, pnpm, bun, npm-reflink
                          (npm ci with the hook), npm-reflink-install
                          (npm install with the hook), or all (default: all).
  --registry <mode>       live: install from registry.npmjs.org (default).
                          mirror: record every response once into a local
                          mirror (scripts/bench-registry.mjs), then replay it
                          over an emulated link for the timed runs.
  --rtt-ms <n>            With --registry mirror: round-trip time per
                          request and per new connection (default:
                          ${DEFAULT_RTT_MS}; 0 turns it off).
  --bandwidth-mbit <n>    With --registry mirror: bandwidth shared by all
                          connections (default: ${DEFAULT_BANDWIDTH_MBIT}; 0
                          turns it off).
  --registry-port <n>     With --registry mirror: port the mirror listens on
                          (default: ${DEFAULT_MIRROR_PORT}).
  --work-dir <dir>        Scratch directory outside the repo for clones,
                          worktrees, and isolated caches
                          (default: ${DEFAULT_WORK_DIR}).
  --runs <n>              Override hyperfine --runs for warm-worktree,
                          warm-nolock, repeat and update.
  --cold-runs <n>         Override hyperfine --runs for cold and cold-nolock.
  --warmup <n>            Override hyperfine --warmup for warm-worktree,
                          warm-nolock, repeat and update.
  --npm-reflink-bin <path>
                          npm-reflink binary to benchmark (default:
                          \$NPM_REFLINK_BENCH_BIN, else the release build in
                          \${CARGO_TARGET_DIR:-target}/release/npm-reflink).
                          Not forwarded with --lima; the VM uses its own build.
  --build <label>=<path>  Time the hooked tools with this npm-reflink build.
                          Repeat it to time several builds in one pass: each
                          gets its own hook, Package Store and npm cache, and
                          its rows are named <tool>@<label>, for example
                          npm-reflink-install@main. Labels use letters,
                          digits, '.', '_' and '-'. Replaces
                          --npm-reflink-bin.
  --build-commit <label>=<sha>
                          The commit of a --build binary that does not sit in
                          a git checkout of it, such as a release download.
  --interleave            Time in rounds: each round runs every tool and
                          build once, in a new random order, so drift on the
                          machine hits all of them alike. The warmup runs
                          only in the first round. --runs and --cold-runs set
                          the number of rounds.
  --prune                 Free disk as the run goes: run the -nolock
                          scenarios first and delete their caches after
                          them, and delete each repo's clone, worktrees and
                          caches once it is done. The registry mirror,
                          lockfiles and results stay.
  --prepare-only          Clone each repo, generate its lockfiles and, with
                          --registry mirror, record the mirror, then stop
                          without timing anything. A later run in the same
                          --work-dir, or in a copy of it, reuses them.
  --baseline-bin <path>   With --repo git-deps: the npm-reflink build to
                          compare against, such as a release build of main.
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
    t3)         echo "$T3_REPO_URL" ;;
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
    t3)         echo "$T3_COMMIT" ;;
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

# Repos that are a directory inside a larger upstream repository. The harness
# builds a one-commit local repository from that directory's files instead of
# cloning the whole upstream.
repo_is_fixture() {
  [ "$1" = "t3" ]
}

# Downloads the fixture files at the pinned upstream commit into a fresh local
# repository and commits them with a fixed author and date, so the commit is
# the same on every machine. `.git/bench-source` records the upstream commit.
ensure_fixture_repo() {
  local repo="$1"
  local work_dir="$2"
  local repo_dir="${work_dir}/repos/${repo}"
  local sha marker
  sha="$(repo_commit "$repo")"
  marker="${repo_dir}/.git/bench-source"
  if [ -f "$marker" ] && [ "$(cat "$marker")" = "$sha" ]; then
    git -C "$repo_dir" worktree prune
    return 0
  fi
  rm -rf "$repo_dir"
  echo "==> Fetching the ${repo} fixture (oven-sh/bun ${T3_FIXTURE_DIR} @ ${sha:0:12}) into ${repo_dir}"
  mkdir -p "$repo_dir"
  git -C "$repo_dir" init -q
  local f
  for f in "${T3_FIXTURE_FILES[@]}"; do
    curl -fsSL --retry 3 -o "${repo_dir}/${f}" \
      "https://raw.githubusercontent.com/oven-sh/bun/${sha}/${T3_FIXTURE_DIR}/${f}"
  done
  git -C "$repo_dir" add -A
  GIT_AUTHOR_NAME=bench GIT_AUTHOR_EMAIL=bench@localhost GIT_AUTHOR_DATE=2000-01-01T00:00:00Z \
    GIT_COMMITTER_NAME=bench GIT_COMMITTER_EMAIL=bench@localhost \
    GIT_COMMITTER_DATE=2000-01-01T00:00:00Z \
    git -C "$repo_dir" -c commit.gpgsign=false commit -q -m "oven-sh/bun ${T3_FIXTURE_DIR} @ ${sha}"
  git -C "$repo_dir" checkout -q --detach
  printf '%s\n' "$sha" >"$marker"
}

ensure_repo_clone() {
  local repo="$1"
  local work_dir="$2"
  local repo_dir="${work_dir}/repos/${repo}"
  local url sha
  if repo_is_fixture "$repo"; then
    ensure_fixture_repo "$repo" "$work_dir"
    return 0
  fi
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
  # The checked-out pinned commit (ensure_repo_clone), or the fixture's commit.
  sha="$(git -C "$repo_dir" rev-parse HEAD)"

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
  strip_release_age_config "$wt_dir"
  rewrite_lockfile_for_mirror "$wt_dir"
}

# With --registry mirror, points the lockfile's registry.npmjs.org tarball URLs
# at the mirror, as a team that installs through a registry mirror commits
# them. Leaving them alone would make npm rewrite each URL itself
# (`replace-registry-host`), which sends npm-reflink's Fast-Path to npm, and
# bun would fetch them from registry.npmjs.org. pnpm-lock.yaml holds no
# tarball URLs for the default registry, so pnpm follows `--registry`.
rewrite_lockfile_for_mirror() {
  local wt_dir="$1"
  local lock="${wt_dir}/package-lock.json"
  [ -n "$NPM_REFLINK_BENCH_MIRROR" ] && [ -f "$lock" ] || return 0
  node -e '
    const fs = require("fs");
    const [file, from, to] = process.argv.slice(1);
    fs.writeFileSync(file, fs.readFileSync(file, "utf8").split(from).join(to));
  ' "$lock" "$UPSTREAM_REGISTRY" "${NPM_REFLINK_BENCH_MIRROR}/"
}

# Deletes every lockfile in a worktree, for the -nolock scenarios.
strip_lockfiles() {
  local wt_dir="$1"
  rm -f "${wt_dir}/package-lock.json" "${wt_dir}/npm-shrinkwrap.json" "${wt_dir}/pnpm-lock.yaml" \
    "${wt_dir}/bun.lock" "${wt_dir}/bun.lockb" "${wt_dir}/yarn.lock"
}

# Scenarios that start without a lockfile.
scenario_is_nolock() {
  case "$1" in
    cold-nolock | warm-nolock) return 0 ;;
    *) return 1 ;;
  esac
}

# Scenarios that start from an empty cache or store.
scenario_is_cold() {
  case "$1" in
    cold | cold-nolock) return 0 ;;
    *) return 1 ;;
  esac
}

# Adds UPDATE_DEPENDENCIES to a worktree's package.json.
add_update_dependencies() {
  local wt_dir="$1"
  node -e '
    const fs = require("fs");
    const [file, extra] = process.argv.slice(1);
    const p = JSON.parse(fs.readFileSync(file, "utf8"));
    p.dependencies = { ...p.dependencies, ...JSON.parse(extra) };
    fs.writeFileSync(file, JSON.stringify(p, null, 2) + "\n");
  ' "${wt_dir}/package.json" "$UPDATE_DEPENDENCIES"
}

# How a scenario's install treats the lockfile: `lock` installs it as is,
# `nolock` starts without one, and `update` starts from one that no longer
# matches package.json.
scenario_lock_mode() {
  case "$1" in
    cold-nolock | warm-nolock) echo "nolock" ;;
    update) echo "update" ;;
    *) echo "lock" ;;
  esac
}

# A variant is what one row times: a tool, or a hooked tool with a build label
# (`npm-reflink-install@main`). Caches, worktrees, results and path logs are
# named after the variant; these print its two parts.
variant_tool() {
  printf '%s\n' "${1%%@*}"
}
variant_build() {
  case "$1" in
    *@*) printf '%s\n' "${1#*@}" ;;
    *) echo "" ;;
  esac
}

# `npm ci` refuses to run without a lockfile, or with one that does not match
# package.json.
tool_needs_lockfile() {
  case "$(variant_tool "$1")" in
    npm-ci | npm-reflink) return 0 ;;
    *) return 1 ;;
  esac
}

# A tool's cache or store for a scenario. The -nolock scenarios keep their own,
# so their packuments never warm the lockfile scenarios' caches.
scenario_cache_dir() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"
  if scenario_is_nolock "$scenario"; then
    echo "${work_dir}/caches/${repo}/${tool}-nolock"
  else
    echo "${work_dir}/caches/${repo}/${tool}"
  fi
}

# Repos without a package-lock.json of their own, for which the harness
# generates one.
repo_generates_npm_lockfile() {
  case "$1" in
    vscode | t3) return 0 ;;
    *) return 1 ;;
  esac
}

# For a repo without a package-lock.json, removes its pnpm and bun files and
# copies in the generated lockfile (once ensure_npm_lockfile made it), so every
# tool installs the root package.json's tree from the same lockfile: npm and
# npm-reflink directly, pnpm via `pnpm import`, and bun by migrating it.
# VS Code's tree has peer conflicts that its pnpm settings ignore, so npm needs
# `legacy-peer-deps=true`, the setting VS Code's own `.npmrc` carried until it
# moved to pnpm.
apply_generated_npm_lockfile() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  repo_generates_npm_lockfile "$repo" || return 0
  rm -f "${wt_dir}/pnpm-lock.yaml" "${wt_dir}/pnpm-workspace.yaml" "${wt_dir}/.pnpmfile.mjs" \
    "${wt_dir}/.pnpmfile.cjs" "${wt_dir}/bun.lock" "${wt_dir}/bun.lockb"
  if [ "$repo" = "vscode" ]; then
    printf 'legacy-peer-deps=true\n' >"${wt_dir}/.npmrc"
  fi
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
  # npm 12 defaults to allow-remote=none, and with --package-lock-only it reads
  # the bundled dependencies of a registry package (such as
  # @tailwindcss/oxide-wasm32-wasi in t3) from its tarball URL, which it then
  # refuses as a "remote" spec. A full install of the same tree works. This
  # step only writes the lockfile and is not timed; every timed run keeps npm's
  # defaults. npm 11 already defaults to allow-remote=all.
  (
    cd "$gen_wt"
    npm_config_allow_remote=all npm_config_cache="${work_dir}/caches/npm-lock-gen" \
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
  case "$(variant_tool "$tool")" in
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

# Strip relative release-age cooldowns in disposable worktrees (such as
# Gutenberg's `min-release-age = 1` in `.npmrc`). Those cutoffs advance with
# wall-clock time between mirror recording and timed runs, causing split-publish
# ETARGET failures and mirror misses when a package ages past the cutoff mid-run.
strip_release_age_config() {
  local wt_dir="$1"
  if [ ! -f "${wt_dir}/.npmrc" ] && [ ! -f "${wt_dir}/pnpm-workspace.yaml" ] && [ ! -f "${wt_dir}/bunfig.toml" ]; then
    return 0
  fi
  # shellcheck disable=SC2016 # JavaScript source, not shell.
  node -e '
    const fs = require("fs");
    const path = require("path");
    const dir = process.argv[1];
    const rules = [
      [".npmrc", /^[ \t]*(?:min(?:imum)?-release-age|minimumReleaseAge)[ \t]*=/i],
      ["pnpm-workspace.yaml", /^[ \t]*minimum(?:-release-age|ReleaseAge)[ \t]*:/],
      ["bunfig.toml", /^[ \t]*minimum(?:-release-age|ReleaseAge)[ \t]*=/],
    ];
    for (const [name, re] of rules) {
      const file = path.join(dir, name);
      if (!fs.existsSync(file)) continue;
      const raw = fs.readFileSync(file, "utf8");
      const lines = raw.split(/\r?\n/);
      const filtered = lines.filter((line) => !re.test(line));
      if (filtered.length !== lines.length) {
        const eol = raw.includes("\r\n") ? "\r\n" : "\n";
        fs.writeFileSync(file, filtered.join(eol));
      }
    }
  ' "$wt_dir"
}

# Writes pnpm-workspace.yaml from package.json's `workspaces` field when the
# worktree has none. `pnpm install` does this itself, but `pnpm import` does
# not, and its lockfile then has no importer for any workspace package.
write_pnpm_workspace() {
  local wt_dir="$1"
  [ -f "${wt_dir}/pnpm-workspace.yaml" ] && return 0
  # shellcheck disable=SC2016 # JavaScript template literals, not shell.
  node -e '
    const fs = require("fs");
    const path = require("path");
    const p = JSON.parse(fs.readFileSync(path.join(process.argv[1], "package.json"), "utf8"));
    const ws = Array.isArray(p.workspaces) ? p.workspaces : (p.workspaces && p.workspaces.packages) || [];
    if (ws.length > 0) {
      const lines = ws.map((w) => `  - ${JSON.stringify(w)}`).join("\n");
      fs.writeFileSync(path.join(process.argv[1], "pnpm-workspace.yaml"), `packages:\n${lines}\n`);
    }
  ' "$wt_dir"
}

prepare_pnpm_worktree() {
  local repo="$1"
  local work_dir="$2"
  local wt_dir="$3"
  strip_package_manager_field "${wt_dir}/package.json"
  write_pnpm_workspace "$wt_dir"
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
  write_pnpm_workspace "$import_wt"
  (
    cd "$import_wt"
    npm_config_manage_package_manager_versions=false pnpm import >/dev/null
  )
  mkdir -p "$(dirname "$lock_dest")"
  cp "${import_wt}/pnpm-lock.yaml" "$lock_dest"
  remove_worktree "$repo" "$work_dir" "$import_wt"
}

# The npm subcommand a hooked tool runs: `ci` for npm-reflink and `install` for
# npm-reflink-install, with or without a build label. Prints nothing for
# unhooked tools.
hooked_npm_command() {
  case "$(variant_tool "$1")" in
    npm-reflink) echo "ci" ;;
    npm-reflink-install) echo "install" ;;
  esac
}

# The shell command that installs with a tool in a worktree, as hyperfine runs
# it. `lock` is a scenario_lock_mode; unless it is `lock`, pnpm may write its
# lockfile (`--no-frozen-lockfile`). With --registry mirror, npm and pnpm get the mirror
# as their registry and bun gets it through BUN_CONFIG_REGISTRY. bun runs with
# the isolated HOME (see isolate_tool_config).
tool_install_cmd() {
  local tool="$1"
  local wt_dir="$2"
  local cache_dir="$3"
  local lock="${4:-lock}"

  local npm_registry="" pnpm_registry="" bun_registry=""
  if [ -n "$NPM_REFLINK_BENCH_MIRROR" ]; then
    npm_registry="$(printf 'npm_config_registry=%q ' "${NPM_REFLINK_BENCH_MIRROR}/")"
    pnpm_registry="$(printf ' --registry %q' "${NPM_REFLINK_BENCH_MIRROR}/")"
    bun_registry="$(printf 'BUN_CONFIG_REGISTRY=%q ' "${NPM_REFLINK_BENCH_MIRROR}/")"
  fi
  local frozen="--frozen-lockfile"
  if [ "$lock" != "lock" ]; then
    frozen="--no-frozen-lockfile"
  fi

  case "$(variant_tool "$tool")" in
    npm-ci)
      printf 'cd %q && %snpm_config_cache=%q npm ci --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$npm_registry" "$cache_dir"
      ;;
    npm-install)
      printf 'cd %q && %snpm_config_cache=%q npm install --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$npm_registry" "$cache_dir"
      ;;
    pnpm)
      # --cache-dir holds pnpm's packument cache and lockfile verification state,
      # which otherwise live in the user's cache directory and outlast a cold reset.
      printf 'cd %q && npm_config_manage_package_manager_versions=false npm_config_cache=%q pnpm install %s --ignore-scripts --store-dir %q --cache-dir %q%s' \
        "$wt_dir" "${cache_dir}/cache" "$frozen" "${cache_dir}/store" "${cache_dir}/cache" \
        "$pnpm_registry"
      ;;
    bun)
      printf 'cd %q && HOME=%q %sBUN_INSTALL_CACHE_DIR=%q bun install --ignore-scripts' \
        "$wt_dir" "${BENCH_TOOL_HOME:-$HOME}" "$bun_registry" "$cache_dir"
      ;;
    npm-reflink | npm-reflink-install)
      printf 'cd %q && NODE_OPTIONS=%q NPM_REFLINK_DIR=%q %snpm_config_cache=%q npm %s --ignore-scripts --no-audit --no-fund' \
        "$wt_dir" "$(hook_node_options "$tool")" "${cache_dir}/store" "$npm_registry" "${cache_dir}/npm" \
        "$(hooked_npm_command "$tool")"
      ;;
    *)
      echo "ERROR: unknown tool '$tool'" >&2
      exit 1
      ;;
  esac
}

# Runs tool_install_cmd once, untimed, with the shell hyperfine uses.
run_tool_install() {
  local tool="$1"
  local wt_dir="$2"
  local cache_dir="$3"
  local lock="${4:-lock}"

  assert_same_npm "$tool" "$wt_dir"
  mkdir -p "$cache_dir"
  /bin/sh -c "$(tool_install_cmd "$tool" "$wt_dir" "$cache_dir" "$lock") >/dev/null"
}

# Puts a fresh worktree in the state a scenario starts from: pnpm gets its
# lockfile, and the -nolock scenarios lose every lockfile.
prepare_scenario_worktree() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"
  local wt_dir="$5"
  reset_worktree "$repo" "$work_dir" "$wt_dir"
  assert_same_npm "$tool" "$wt_dir"
  if scenario_is_nolock "$scenario"; then
    strip_lockfiles "$wt_dir"
  elif [ "$tool" = "pnpm" ]; then
    prepare_pnpm_worktree "$repo" "$work_dir" "$wt_dir"
  fi
}

# Internal helper invoked by hyperfine --prepare.
internal_prepare() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"

  local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
  local cache_dir
  cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$tool" "$work_dir")"

  case "$scenario" in
    cold | cold-nolock)
      remove_tree "$cache_dir"
      mkdir -p "$cache_dir"
      prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$wt_dir"
      ;;
    warm-worktree | warm-nolock)
      mkdir -p "$cache_dir"
      prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$wt_dir"
      ;;
    repeat)
      # Keep existing node_modules in place for repeat install timing.
      ;;
    update)
      # An installed project, then new dependencies in package.json.
      mkdir -p "$cache_dir"
      prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$wt_dir"
      run_tool_install "$tool" "$wt_dir" "$cache_dir" lock
      add_update_dependencies "$wt_dir"
      ;;
    *)
      echo "ERROR: unknown scenario '${scenario}'" >&2
      exit 1
      ;;
  esac
}

# Fills a tool's cache for a scenario with one untimed install. For
# warm-nolock that install runs without a lockfile too, so the cache holds the
# packuments a resolving install reads, not only tarballs.
warm_cache_for_tool() {
  local repo="$1"
  local tool="$2"
  local work_dir="$3"
  local scenario="${4:-warm-worktree}"
  local cache_dir
  cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$tool" "$work_dir")"
  local warm_wt="${work_dir}/worktrees/${repo}/warm-seed-${tool}"
  local lock="lock"
  if scenario_is_nolock "$scenario"; then
    lock="nolock"
  fi

  echo "  -> Warming ${tool} cache for ${repo} (${scenario})..."
  prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$warm_wt"
  run_tool_install "$tool" "$warm_wt" "$cache_dir" "$lock"
  remove_worktree "$repo" "$work_dir" "$warm_wt"
}

# NODE_OPTIONS value that preloads the hook of a hooked variant's build. Node
# splits NODE_OPTIONS on spaces outside double quotes and unescapes `\` and `"`
# inside them, so quote the path for a --work-dir that contains spaces.
hook_node_options() {
  local label path
  label="$(variant_build "$1")"
  path="$(cat "${NPM_REFLINK_BENCH_HOOK_DIR}/${label:-default}/hook-path")"
  path="${path//\\/\\\\}"
  path="${path//\"/\\\"}"
  printf -- '--require "%s"' "$path"
}

# Writes the hook of one build under the scratch directory, never the real
# ~/.npm-reflink, and records its path for hook_node_options.
ensure_npm_reflink_hook() {
  local label="$1"
  local bin="$2"
  local dir="${NPM_REFLINK_BENCH_HOOK_DIR}/${label:-default}"
  local hook
  mkdir -p "${dir}/home"
  hook="$(HOME="${dir}/home" "$bin" hook path)"
  if [ ! -f "$hook" ]; then
    echo "ERROR: '${bin} hook path' did not write a hook." >&2
    exit 1
  fi
  printf '%s\n' "$hook" >"${dir}/hook-path"
}

# Runs a hooked tool once more with NPM_REFLINK_DEBUG=1 and prints the hook's
# decision, so the log shows whether the timed runs take the Fast-Path Install
# (or its no-op for `npm install`) or fall back to npm with the Extract Hook,
# and why. For warm-worktree the run installs a fresh probe worktree, and for
# warm-nolock one without lockfiles, as each timed run gets. For repeat it runs
# in the seeded worktree, the same state the timed runs start from.
report_npm_reflink_path() {
  local repo="$1"
  local scenario="$2"
  local tool="$3"
  local work_dir="$4"
  local cache_dir
  cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$tool" "$work_dir")"
  local log="${work_dir}/results/${repo}-${scenario}-${tool}-path.log"
  local run_wt
  if [ "$scenario" = "repeat" ]; then
    run_wt="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
  elif [ "$scenario" = "update" ]; then
    # The state each timed run starts from: installed, then new dependencies.
    run_wt="${work_dir}/worktrees/${repo}/${scenario}-${tool}"
    internal_prepare "$repo" "$scenario" "$tool" "$work_dir"
  elif [ "$scenario" = "warm-nolock" ]; then
    run_wt="${work_dir}/worktrees/${repo}/probe-${tool}"
    prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$run_wt"
  else
    run_wt="${work_dir}/worktrees/${repo}/probe-${tool}"
    reset_worktree "$repo" "$work_dir" "$run_wt"
  fi
  mkdir -p "$(dirname "$log")"
  NPM_REFLINK_DEBUG=1 /bin/sh -c \
    "$(tool_install_cmd "$tool" "$run_wt" "$cache_dir" "$(scenario_lock_mode "$scenario")") >/dev/null 2>$(printf '%q' "$log")"
  if [ "$scenario" != "repeat" ] && [ "$scenario" != "update" ]; then
    remove_worktree "$repo" "$work_dir" "$run_wt"
  fi
  echo "  -> ${tool} path (${scenario}, ${log}):"
  grep -E 'fast-path status=|post-resolve fast-path:|extract hook: hits=' "$log" | sed 's/^/       /' || \
    echo "       (no hook output: the hook did not load)"
  # Without a lockfile, every warm install should take the post-resolve
  # Fast-Path; anything else times npm's reify instead.
  if [ "$scenario" = "warm-nolock" ] && ! grep -q 'post-resolve fast-path: status=done' "$log"; then
    echo "  WARNING: ${repo}/${scenario}/${tool} did not take the post-resolve Fast-Path; see ${log}." >&2
  fi
}

# Runs one more cold install of a variant after its timed runs, untimed and from
# the same empty cache and Package Store. With --registry mirror, the mirror
# records the install's responses into <repo>-cold-<variant>-timeline.ndjson.
# A hooked tool runs with NPM_REFLINK_DEBUG=1 into <repo>-cold-<variant>-path.log,
# which shows whether the cold runs take the Fast-Path Install, and whose
# `timeline` lines mark the hook's milestones. bench-report.mjs lines the two up
# ("Cold timeline").
report_cold_timeline() {
  local repo="$1"
  local scenario="$2"
  local v="$3"
  local work_dir="$4"
  local hooked
  hooked="$(hooked_npm_command "$v")"
  if [ -z "$NPM_REFLINK_BENCH_MIRROR" ] && [ -z "$hooked" ]; then
    return 0
  fi
  local base="${work_dir}/results/${repo}-${scenario}-${v}"
  local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${v}"
  local cache_dir log=/dev/null
  cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$v" "$work_dir")"
  if [ -n "$hooked" ]; then
    log="${base}-path.log"
  fi
  internal_prepare "$repo" "$scenario" "$v" "$work_dir"
  mkdir -p "${work_dir}/results"
  local cmd
  cmd="$(tool_install_cmd "$v" "$wt_dir" "$cache_dir" "$(scenario_lock_mode "$scenario")")"
  if [ -n "$NPM_REFLINK_BENCH_MIRROR" ]; then
    curl -fsS "${NPM_REFLINK_BENCH_MIRROR}/-/bench/timeline/start" >/dev/null
  fi
  # One timer process stamps both ends right around the install, in epoch
  # milliseconds as the mirror and the hook's `timeline` lines record them, so
  # neither end pays a process start.
  local stamps start end
  stamps="$(NPM_REFLINK_DEBUG=1 node -e '
    const { spawnSync } = require("node:child_process");
    const start = Date.now();
    const res = spawnSync("/bin/sh", ["-c", process.argv[1]], { stdio: "inherit" });
    const end = Date.now();
    console.log(`${start} ${end}`);
    process.exit(res.status === null ? 1 : res.status);
  ' "${cmd} >/dev/null 2>$(printf '%q' "$log")")"
  read -r start end <<<"$stamps"
  echo "  -> ${v} cold probe ($(( (end - start) / 1000 )) s):"
  if [ -n "$NPM_REFLINK_BENCH_MIRROR" ]; then
    printf '{"kind":"probe","start":%s,"end":%s}\n' "$start" "$end" >"${base}-timeline.ndjson"
    curl -fsS "${NPM_REFLINK_BENCH_MIRROR}/-/bench/timeline/stop" >>"${base}-timeline.ndjson"
    echo "       $(($(wc -l <"${base}-timeline.ndjson") - 1)) responses in ${base}-timeline.ndjson"
  fi
  if [ -n "$hooked" ]; then
    grep -E 'fast-path status=|extract hook: hits=' "$log" | sed 's/^/       /' || \
      echo "       (no hook output: the hook did not load)"
  fi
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
    const median = s.median != null ? s.median.toFixed(3) : "n/a";
    // hyperfine 2 records the peak resident set of the largest process it waited for.
    const mem = r.summary && r.summary.memory_peak_resident;
    const rss = mem && mem.unit === "byte" ? (mem.max / 1048576).toFixed(0) : "n/a";
    console.log([mean, stddev, min, max, median, rss].join("\t"));
  ' "$json_file"
}

# Writes one hyperfine JSON file holding every run of the given files, which
# timed the same command in separate hyperfine calls (the rounds of
# --interleave), with the summary statistics recomputed over all runs. Reads the
# schema of hyperfine 2 (`measurements` and `summary`) and of hyperfine 1
# (`times`). The standard deviation is the sample one, as hyperfine computes it.
merge_hyperfine_json() {
  local out="$1"
  shift
  node -e '
    const fs = require("fs");
    const [out, ...files] = process.argv.slice(1);
    const docs = files.map((f) => JSON.parse(fs.readFileSync(f, "utf8")));
    const stats = (xs) => {
      const n = xs.length;
      const mean = xs.reduce((a, b) => a + b, 0) / n;
      const sorted = [...xs].sort((a, b) => a - b);
      const median = n % 2 ? sorted[(n - 1) / 2] : (sorted[n / 2 - 1] + sorted[n / 2]) / 2;
      const stddev = n > 1 ? Math.sqrt(xs.reduce((a, x) => a + (x - mean) ** 2, 0) / (n - 1)) : null;
      return { count: n, mean, stddev, median, min: sorted[0], max: sorted[n - 1] };
    };
    const doc = docs[0];
    const r = doc.results[0];
    if (Array.isArray(r.measurements)) {
      r.measurements = docs.flatMap((d) => d.results[0].measurements);
      const summary = {};
      const keys = new Set(r.measurements.flatMap((m) => Object.keys(m).filter((k) => m[k] && typeof m[k] === "object")));
      for (const k of keys) {
        const xs = r.measurements.map((m) => m[k] && m[k].value).filter((v) => typeof v === "number");
        if (xs.length === 0) continue;
        const unit = r.measurements.map((m) => m[k] && m[k].unit).find(Boolean);
        summary[k] = { ...(unit ? { unit } : {}), ...stats(xs) };
      }
      r.summary = summary;
    } else {
      const all = docs.map((d) => d.results[0]);
      r.times = all.flatMap((x) => x.times || []);
      r.exit_codes = all.flatMap((x) => x.exit_codes || []);
      const s = stats(r.times);
      Object.assign(r, { mean: s.mean, stddev: s.stddev, median: s.median, min: s.min, max: s.max });
      const weighted = (key) => all.reduce((a, x) => a + (x[key] || 0) * (x.times || []).length, 0) / r.times.length;
      r.user = weighted("user");
      r.system = weighted("system");
    }
    fs.writeFileSync(out, JSON.stringify(doc, null, 2) + "\n");
  ' "$out" "$@"
}

# Prints its arguments one per line in a random order.
shuffle_lines() {
  printf '%s\n' "$@" \
    | awk -v seed="${RANDOM}${RANDOM}" 'BEGIN { srand(seed) } { printf "%.9f\t%s\n", rand(), $0 }' \
    | sort -n | cut -f2-
}

# The scratch directory holds this marker so `--clean` only ever deletes a
# directory the harness created.
readonly WORK_DIR_MARKER=".npm-reflink-bench"

# Creates the scratch directory, or reuses one the harness created before.
# Refuses an existing non-empty directory without the marker.
claim_work_dir() {
  local dir="$1" listing=""
  # A directory that can't be listed counts as not empty.
  if [ -e "$dir" ] && [ ! -f "${dir}/${WORK_DIR_MARKER}" ] \
    && { ! listing="$(ls -A "$dir" 2>/dev/null)" || [ -n "$listing" ]; }; then
    echo "ERROR: '${dir}' exists, is not empty or can't be listed, and was not created by bench.sh." >&2
    echo "       Pick a new --work-dir; bench.sh only writes to and cleans its own directory." >&2
    exit 1
  fi
  mkdir -p "$dir"
  touch "${dir}/${WORK_DIR_MARKER}"
}

# Sets PHYSICAL_DIR to the physical path of the existing directory "$1".
# `cd -P` resolves symlinks before `..`, as the kernel does; a logical `cd`
# would collapse `link/..` first and could pick a different directory. Command
# substitution strips trailing newlines, so append a sentinel and remove it
# plus `pwd`'s own newline to keep names ending in newlines intact.
physical_dir() {
  PHYSICAL_DIR="$(cd -P -- "$1" && pwd -P && printf x)"
  PHYSICAL_DIR="${PHYSICAL_DIR%x}"
  PHYSICAL_DIR="${PHYSICAL_DIR%?}"
}

# Keeps the user's npm, pnpm and bun configuration out of every run: npm and
# pnpm read an empty user and global npmrc, pnpm reads its global rc from an
# empty XDG_CONFIG_HOME, and bun runs with an empty HOME (tool_install_cmd),
# because it reads ~/.npmrc and ~/.bunfig.toml and has no setting to move them.
# npm's update check stays off, so it never queries the registry mid-run, and
# release-age cutoffs are cleared so replay does not drift with wall-clock time.
isolate_tool_config() {
  local work_dir="$1"
  local dir="${work_dir}/isolation"
  mkdir -p "${dir}/xdg" "${dir}/home"
  # Two files: npm refuses to load one file as both user and global config.
  : >"${dir}/user-npmrc"
  : >"${dir}/global-npmrc"
  unset npm_config_min_release_age NPM_CONFIG_MIN_RELEASE_AGE npm_config_before NPM_CONFIG_BEFORE \
    PNPM_CONFIG_MINIMUM_RELEASE_AGE
  npm_config_userconfig="${dir}/user-npmrc"
  npm_config_globalconfig="${dir}/global-npmrc"
  npm_config_update_notifier=false
  # pnpm 11+ applies a 24h default release-age cooldown even without project config.
  pnpm_config_minimum_release_age=0
  XDG_CONFIG_HOME="${dir}/xdg"
  BENCH_TOOL_HOME="${dir}/home"
  export npm_config_userconfig npm_config_globalconfig npm_config_update_notifier \
    pnpm_config_minimum_release_age XDG_CONFIG_HOME BENCH_TOOL_HOME
  if command -v bun >/dev/null 2>&1 && ! HOME="$BENCH_TOOL_HOME" bun --version >/dev/null 2>&1; then
    echo "WARNING: bun does not start with an empty HOME (a shim may need it); bun reads ~/.npmrc." >&2
    BENCH_TOOL_HOME="$HOME"
  fi
}

# Starts scripts/bench-registry.mjs in the background and waits until it
# listens. `mode` is `record` or `replay`.
start_mirror() {
  local mode="$1"
  local rtt_ms="$2"
  local bandwidth_mbit="$3"
  local log="${MIRROR_DIR}/server-${mode}.log"
  node "${SCRIPT_DIR}/bench-registry.mjs" --dir "$MIRROR_DIR" --port "$MIRROR_PORT" \
    --mode "$mode" --rtt-ms "$rtt_ms" --bandwidth-mbit "$bandwidth_mbit" >"$log" 2>&1 &
  MIRROR_PID=$!
  local _
  for _ in $(seq 1 100); do
    if grep -q '^ready ' "$log" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$MIRROR_PID" 2>/dev/null; then
      MIRROR_PID=""
      echo "ERROR: the registry mirror exited (${log}):" >&2
      sed 's/^/       /' "$log" >&2
      exit 1
    fi
    sleep 0.1
  done
  echo "ERROR: the registry mirror did not start within 10 s (${log})." >&2
  exit 1
}

stop_mirror() {
  [ -n "$MIRROR_PID" ] || return 0
  kill "$MIRROR_PID" 2>/dev/null || true
  wait "$MIRROR_PID" 2>/dev/null || true
  MIRROR_PID=""
}

# Records into the mirror every response the selected tools fetch for a repo:
# one cold install per tool family (npm, pnpm, bun) with the lockfile, one
# without it when a -nolock scenario runs, and one that adds the update
# scenario's dependencies when it runs. npm-reflink fetches through npm's
# pacote, so the npm installs cover its lockfile installs. Without a lockfile,
# its Resolution Prefetch may guess versions npm doesn't install, so
# npm-reflink-install records its own -nolock and update installs: a wrong
# guess then pays for its request on replay, as on a live registry, instead of
# missing the mirror. Builds guess differently, so each build records its own
# (family `npm-reflink@<label>`). A marker per repo, family and mode
# keeps later runs in the same scratch directory from recording again, so they
# replay the same packuments. Delete <work-dir>/registry to record afresh.
# The arguments after the first four are variants.
record_mirror() {
  local repo="$1"
  local work_dir="$2"
  local with_nolock="$3"
  local with_update="$4"
  shift 4
  local families=() t label
  for t in "$@"; do
    label="$(variant_build "$t")"
    case "$(variant_tool "$t")" in
      npm-ci | npm-install | npm-reflink) families+=("npm") ;;
      npm-reflink-install) families+=("npm" "npm-reflink${label:+@${label}}") ;;
      pnpm | bun) families+=("$t") ;;
    esac
  done
  local modes=("lock")
  if [ "$with_nolock" != "0" ]; then
    modes+=("nolock")
  fi
  if [ "$with_update" = "1" ]; then
    modes+=("update")
  fi

  local started=0 family mode tool marker record_warm
  local wt="${work_dir}/worktrees/${repo}/mirror-record"
  local tmp_cache="${MIRROR_DIR}/record-cache"
  mkdir -p "${MIRROR_DIR}/recorded"
  for family in $(printf '%s\n' "${families[@]}" | sort -u); do
    for mode in "${modes[@]}"; do
      # Its lockfile installs fetch what npm ci fetches.
      case "$family" in npm-reflink*) [ "$mode" = "lock" ] && continue ;; esac
      marker="${MIRROR_DIR}/recorded/${repo}-${family}-${mode}"
      record_warm=0
      # A cold-only recording from an earlier harness cannot cover warm guesses.
      if [ "$mode" = nolock ] && [[ "$family" = npm-reflink* ]] && [ "$with_nolock" = warm ]; then
        record_warm=1
        marker="${marker}-warm"
      fi
      [ -f "$marker" ] && continue
      if [ "$started" = "0" ]; then
        echo "  -> Recording registry responses for ${repo} into ${MIRROR_DIR}..."
        start_mirror record 0 0
        started=1
      fi
      tool="$family"
      case "$family" in
        npm-reflink*) tool="npm-reflink-install${family#npm-reflink}" ;;
        npm)
          if [ "$mode" = "lock" ]; then tool="npm-ci"; else tool="npm-install"; fi
          ;;
      esac
      local scenario="cold"
      if [ "$mode" = "nolock" ]; then scenario="cold-nolock"; fi
      echo "     ${tool} (${mode})"
      remove_tree "$tmp_cache"
      prepare_scenario_worktree "$repo" "$scenario" "$tool" "$work_dir" "$wt"
      if [ "$mode" = "update" ]; then
        run_tool_install "$tool" "$wt" "$tmp_cache" lock
        add_update_dependencies "$wt"
      fi
      if [ -n "$(hooked_npm_command "$tool")" ]; then
        NPM_REFLINK_RESOLVE_PREFETCH_DRAIN=1 run_tool_install "$tool" "$wt" "$tmp_cache" "$mode"
      else
        run_tool_install "$tool" "$wt" "$tmp_cache" "$mode"
      fi
      remove_worktree "$repo" "$work_dir" "$wt"
      # A populated Packument Index can change which tarballs prefetch requests.
      # Keep the seed cache, but discard node_modules and the generated lockfile.
      if [ "$record_warm" = 1 ]; then
        echo "     ${tool} (warm-nolock)"
        prepare_scenario_worktree "$repo" warm-nolock "$tool" "$work_dir" "$wt"
        NPM_REFLINK_RESOLVE_PREFETCH_DRAIN=1 run_tool_install "$tool" "$wt" "$tmp_cache" nolock
        remove_worktree "$repo" "$work_dir" "$wt"
      fi
      touch "$marker"
    done
  done
  remove_tree "$tmp_cache"
  if [ "$started" = "1" ]; then
    stop_mirror
  fi
}

# Fails, listing the requests, when a timed run asked the mirror for something
# it never recorded. The request got a 404, and npm skips a missing optional
# package and exits 0, so the run may have done less work than the others.
MIRROR_MISSES_SEEN=0
MIRROR_REJECTED=()
check_mirror_misses() {
  local label="$1"
  [ -n "$NPM_REFLINK_BENCH_MIRROR" ] || return 0
  local log="${MIRROR_DIR}/misses.log" count
  [ -f "$log" ] || return 0
  count="$(wc -l <"$log" | tr -d ' ')"
  if [ "$count" -gt "$MIRROR_MISSES_SEEN" ]; then
    echo "  ERROR: ${label}: $((count - MIRROR_MISSES_SEEN)) requests missed the mirror (${log}):" >&2
    tail -n "+$((MIRROR_MISSES_SEEN + 1))" "$log" | head -5 | sed 's/^/       /' >&2
    MIRROR_MISSES_SEEN="$count"
    return 1
  fi
}

# Prints "<commit>\t<dirty>" for build $1 (an index into BUILD_*): its
# --build-commit (or NPM_REFLINK_BENCH_COMMIT without --build) when set,
# otherwise the git checkout that holds the binary, otherwise "unknown".
build_commit_info() {
  local i="$1" commit dirty=false src
  if [ -n "${BUILD_COMMITS[$i]}" ]; then
    printf '%s\tfalse\n' "${BUILD_COMMITS[$i]}"
    return 0
  fi
  src="$(dirname "${BUILD_BINS[$i]}")"
  commit="$(git -C "$src" rev-parse HEAD 2>/dev/null || echo unknown)"
  if [ "$commit" != unknown ] && [ -n "$(git -C "$src" status --porcelain 2>/dev/null || true)" ]; then
    dirty=true
  fi
  printf '%s\t%s\n' "$commit" "$dirty"
}

# Writes results/run-meta.json: when and where the run happened and with what,
# so a results file can be compared with another one later. `builds` lists
# every npm-reflink build the hooked tools ran with; the top-level
# npmReflinkCommit and versions.npmReflink name the first. On Linux the finish
# phase adds the share of CPU time the hypervisor took (steal) during the run,
# which shows a busy host.
write_run_meta() {
  local results_dir="$1"
  local fs_type="$2"
  local registry_mode="$3"
  local rtt_ms="$4"
  local bandwidth_mbit="$5"
  local phase="$6"
  local builds_tsv="" i info version
  if [ "$HOOKED_SELECTED" = "1" ]; then
    for i in "${!BUILD_LABELS[@]}"; do
      info="$(build_commit_info "$i")"
      version="$("${BUILD_BINS[$i]}" --version 2>/dev/null || echo n/a)"
      builds_tsv="${builds_tsv}${BUILD_LABELS[$i]}	${info}	${version}
"
    done
  else
    # Without an npm-reflink tool, the harness checkout.
    info="$(git -C "${SCRIPT_DIR}/.." rev-parse HEAD 2>/dev/null || echo unknown)"
    builds_tsv="	${info}	false	n/a
"
  fi
  # shellcheck disable=SC2016 # The single-quoted program is JavaScript, not shell.
  BENCH_BUILDS_TSV="$builds_tsv" BENCH_INTERLEAVED="${INTERLEAVED:-0}" node -e '
    const fs = require("fs");
    const os = require("os");
    const path = require("path");
    const [file, phase, fsType, registry, rtt, bw, ...versions] = process.argv.slice(1);
    let meta = {};
    try { meta = JSON.parse(fs.readFileSync(file, "utf8")); } catch {}
    const now = new Date().toISOString();
    const load = os.loadavg().map((n) => Number(n.toFixed(2)));
    // [total, steal] jiffies of all CPUs since boot, or null off Linux.
    const cpuTicks = () => {
      try {
        const f = fs.readFileSync("/proc/stat", "utf8").split("\n")[0].trim().split(/\s+/).slice(1).map(Number);
        return [f.slice(0, 8).reduce((a, b) => a + b, 0), f[7] || 0];
      } catch { return null; }
    };
    if (phase === "start") {
      const [node, npm, pnpm, bun, hyperfine] = versions;
      const builds = process.env.BENCH_BUILDS_TSV.split("\n").filter(Boolean).map((l) => {
        const [label, commit, dirty, version] = l.split("\t");
        return { label, commit, treeDirty: dirty === "true", version };
      });
      let diskFreeGiB = null;
      try {
        const s = fs.statfsSync(path.dirname(file));
        diskFreeGiB = Number(((s.bavail * s.bsize) / 2 ** 30).toFixed(1));
      } catch {}
      const ci = process.env.GITHUB_ACTIONS === "true"
        ? { runnerName: process.env.RUNNER_NAME || null, image: process.env.ImageOS || null, imageVersion: process.env.ImageVersion || null }
        : null;
      meta = {
        started: now,
        host: {
          os: `${os.type()} ${os.release()}`,
          arch: os.arch(),
          cpu: (os.cpus()[0] || {}).model || "unknown",
          cores: os.cpus().length,
          memoryGiB: Number((os.totalmem() / 2 ** 30).toFixed(1)),
          filesystem: fsType,
          diskFreeGiB,
          ...(ci ? { ci } : {}),
        },
        versions: { node, npm, pnpm, bun, hyperfine, npmReflink: builds[0].version },
        npmReflinkCommit: builds[0].commit,
        npmReflinkTreeDirty: builds[0].treeDirty,
        builds: builds.filter((b) => b.version !== "n/a" || b.label),
        interleaved: process.env.BENCH_INTERLEAVED === "1",
        registry: registry === "mirror"
          ? { mode: "mirror", rttMs: Number(rtt), bandwidthMbit: Number(bw) }
          : { mode: "live" },
        loadAverageStart: load,
        cpuTicksStart: cpuTicks(),
      };
    } else {
      meta.finished = now;
      meta.loadAverageEnd = load;
      const end = cpuTicks();
      if (end && meta.cpuTicksStart && end[0] > meta.cpuTicksStart[0]) {
        meta.cpuStealPercent = Number((((end[1] - meta.cpuTicksStart[1]) / (end[0] - meta.cpuTicksStart[0])) * 100).toFixed(2));
      }
    }
    fs.writeFileSync(file, JSON.stringify(meta, null, 2) + "\n");
  ' "${results_dir}/run-meta.json" "$phase" "$fs_type" "$registry_mode" "$rtt_ms" "$bandwidth_mbit" \
    "$(node --version)" "$(npm --version 2>/dev/null || echo n/a)" \
    "$(pnpm --version 2>/dev/null || echo n/a)" "$(bun --version 2>/dev/null || echo n/a)" \
    "$(hyperfine --version | awk '{print $2}')"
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
  local registry_mode="$9"
  local rtt_ms="${10}"
  local bandwidth_mbit="${11}"
  local interleave="${12}"
  local prune="${13}"
  local prepare_only="${14}"
  INTERLEAVED="$interleave"

  require_cmd git
  require_cmd hyperfine
  require_cmd node

  claim_work_dir "$work_dir"
  # Every path under the scratch directory must be physical, including on the
  # first run, which creates it. `npm install --package-lock-only` leaves the
  # `inBundle` entries out of the lockfile when its cache path goes through a
  # symlink, such as macOS's /tmp -> /private/tmp, and later runs reuse that
  # lockfile.
  physical_dir "$work_dir"
  work_dir="$PHYSICAL_DIR"
  isolate_tool_config "$work_dir"
  if [ "$registry_mode" = "mirror" ]; then
    MIRROR_DIR="${work_dir}/registry"
    mkdir -p "$MIRROR_DIR"
    trap stop_mirror EXIT
    trap 'exit 130' INT TERM
  fi

  local fs_type
  fs_type="$(fs_type_for_path "$work_dir")"

  local repos=()
  case "$repo_filter" in
    all)
      if [ "$quick" = "1" ]; then
        repos=("typescript")
      else
        repos=("t3" "typescript" "gutenberg" "vscode")
      fi
      ;;
    t3|typescript|gutenberg|vscode)
      repos=("$repo_filter")
      ;;
    *)
      echo "ERROR: invalid --repo '${repo_filter}' (expected t3, typescript, gutenberg, vscode, or all)" >&2
      exit 1
      ;;
  esac

  local scenarios=()
  case "$scenario_filter" in
    all)
      if [ "$prune" = "1" ]; then
        # The -nolock scenarios keep caches of their own; running them first lets
        # --prune delete those before the other scenarios fill theirs.
        scenarios=("cold-nolock" "warm-nolock" "cold" "warm-worktree" "repeat" "update")
      else
        scenarios=("cold" "cold-nolock" "warm-worktree" "warm-nolock" "repeat" "update")
      fi
      ;;
    cold|cold-nolock|warm-worktree|warm-nolock|repeat|update)
      scenarios=("$scenario_filter")
      ;;
    *)
      echo "ERROR: invalid --scenario '${scenario_filter}' (expected cold, cold-nolock, warm-worktree, warm-nolock, repeat, update, or all)" >&2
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

  local t i
  for t in "${tools[@]}"; do
    case "$t" in
      npm-ci|npm-install) require_cmd npm ;;
      pnpm) require_cmd pnpm ;;
      bun)  require_cmd bun ;;
      npm-reflink|npm-reflink-install)
        require_cmd npm
        [ "$HOOKED_SELECTED" = "1" ] && continue
        NPM_REFLINK_BENCH_HOOK_DIR="${work_dir}/npm-reflink-hook"
        export NPM_REFLINK_BENCH_HOOK_DIR
        for i in "${!BUILD_LABELS[@]}"; do
          if [ ! -x "${BUILD_BINS[$i]}" ]; then
            echo "ERROR: npm-reflink binary '${BUILD_BINS[$i]}' not found." >&2
            echo "       Run 'cargo build --release -p npm-reflink-cli' or pass --npm-reflink-bin or --build." >&2
            exit 1
          fi
          ensure_npm_reflink_hook "${BUILD_LABELS[$i]}" "${BUILD_BINS[$i]}"
        done
        HOOKED_SELECTED=1
        ;;
    esac
  done

  # What each scenario times: every tool, and every hooked tool once per build.
  local variants=() label
  for t in "${tools[@]}"; do
    if [ -n "$(hooked_npm_command "$t")" ]; then
      for label in "${BUILD_LABELS[@]}"; do
        variants+=("${t}${label:+@${label}}")
      done
    else
      variants+=("$t")
    fi
  done
  local tools_display="${variants[*]}"

  echo "========================================================================"
  echo "npm-reflink benchmark harness"
  echo "  Host:      $(uname -s) $(uname -m)"
  echo "  Work dir:  ${work_dir} (fs: ${fs_type})"
  echo "  Repos:     ${repos[*]}"
  echo "  Scenarios: ${scenarios[*]}"
  echo "  Tools:     ${tools_display}"
  echo "  Runs:      cold=${cold_runs}, warm/repeat=${warm_runs} (warmup=${warmup_runs})$([ "$interleave" = "1" ] && echo ", interleaved rounds")"
  if [ "$registry_mode" = "mirror" ]; then
    echo "  Registry:  local mirror on 127.0.0.1:${MIRROR_PORT} (${MIRROR_DIR}), rtt=${rtt_ms} ms, bandwidth=${bandwidth_mbit} Mbit/s"
  else
    echo "  Registry:  live (${UPSTREAM_REGISTRY})"
  fi
  echo "  Versions:  node=$(node --version) npm=$(npm --version 2>/dev/null || echo n/a) pnpm=$(pnpm --version 2>/dev/null || echo n/a) bun=$(bun --version 2>/dev/null || echo n/a) hyperfine=$(hyperfine --version | awk '{print $2}')"
  if [ "$HOOKED_SELECTED" = "1" ]; then
    for i in "${!BUILD_LABELS[@]}"; do
      echo "  npm-reflink${BUILD_LABELS[$i]:+@${BUILD_LABELS[$i]}}: $("${BUILD_BINS[$i]}" --version) (${BUILD_BINS[$i]}), hook $(cat "${NPM_REFLINK_BENCH_HOOK_DIR}/${BUILD_LABELS[$i]:-default}/hook-path")"
    done
  fi
  echo "  Disk free: $(df -Pk "$work_dir" | awk 'NR == 2 { printf "%.1f GiB", $4 / 1048576 }')"
  echo "========================================================================"

  local results_dir="${work_dir}/results"
  if [ "$prepare_only" != "1" ]; then
    mkdir -p "$results_dir"
    write_run_meta "$results_dir" "$fs_type" "$registry_mode" "$rtt_ms" "$bandwidth_mbit" start
  fi

  local with_nolock=0 with_update=0 sc last_nolock=-1
  for i in "${!scenarios[@]}"; do
    sc="${scenarios[$i]}"
    if scenario_is_nolock "$sc"; then
      if [ "$sc" = warm-nolock ]; then
        with_nolock=warm
      elif [ "$with_nolock" = 0 ]; then
        with_nolock=cold
      fi
      last_nolock="$i"
    fi
    if [ "$sc" = "update" ]; then with_update=1; fi
  done

  local repo scenario tool v
  for repo in "${repos[@]}"; do
    ensure_repo_clone "$repo" "$work_dir"
    ensure_npm_lockfile "$repo" "$work_dir"

    for tool in "${tools[@]}"; do
      if [ "$tool" = "pnpm" ]; then
        ensure_pnpm_lockfile "$repo" "$work_dir"
      fi
    done

    # Lockfiles above come from the live registry. Timed runs then install
    # through the mirror, recorded once per scratch directory.
    if [ "$registry_mode" = "mirror" ]; then
      stop_mirror
      NPM_REFLINK_BENCH_MIRROR="http://127.0.0.1:${MIRROR_PORT}"
      export NPM_REFLINK_BENCH_MIRROR
      record_mirror "$repo" "$work_dir" "$with_nolock" "$with_update" "${variants[@]}"
      if [ "$prepare_only" != "1" ]; then
        start_mirror replay "$rtt_ms" "$bandwidth_mbit"
        if [ -f "${MIRROR_DIR}/misses.log" ]; then
          MIRROR_MISSES_SEEN="$(wc -l <"${MIRROR_DIR}/misses.log" | tr -d ' ')"
        else
          MIRROR_MISSES_SEEN=0
        fi
      fi
    fi

    if [ "$prepare_only" = "1" ]; then
      if [ "$prune" = "1" ]; then
        prune_repo "$repo" "$work_dir"
      fi
      continue
    fi

    local timing_tsv="${results_dir}/${repo}-timings.tsv"
    local disk_tsv="${results_dir}/${repo}-disk.tsv"
    : > "$timing_tsv"
    : > "$disk_tsv"

    local si
    for si in "${!scenarios[@]}"; do
      scenario="${scenarios[$si]}"
      echo ""
      echo "==> [${repo}] Scenario: ${scenario} (fs: ${fs_type})"

      local runs_n warmup_n lock
      lock="$(scenario_lock_mode "$scenario")"
      if scenario_is_cold "$scenario"; then
        runs_n="$cold_runs"
        warmup_n=0
      else
        runs_n="$warm_runs"
        warmup_n="$warmup_runs"
      fi

      local active=()
      for v in "${variants[@]}"; do
        if [ "$lock" != "lock" ] && tool_needs_lockfile "$v"; then
          echo "  -> Skipping ${v} (${scenario}): npm ci needs a lockfile that matches package.json."
          continue
        fi
        active+=("$v")
      done

      if [ "${#active[@]}" -gt 0 ]; then
        run_scenario "$repo" "$scenario" "$work_dir" "$results_dir" "$timing_tsv" \
          "$runs_n" "$warmup_n" "$interleave" "${active[@]}"
      fi

      if [ "$prune" = "1" ] && [ "$si" = "$last_nolock" ]; then
        echo "  -> Pruning the -nolock caches of ${repo}"
        for v in "${variants[@]}"; do
          remove_tree "$(scenario_cache_dir "$repo" cold-nolock "$v" "$work_dir")"
        done
      fi
    done

    echo ""
    echo "==> [${repo}] Measuring per-worktree disk usage (du vs df delta, fs: ${fs_type})"
    for v in "${variants[@]}"; do
      measure_disk_usage "$repo" "$v" "$work_dir" "$disk_tsv"
    done

    echo ""
    echo "### Summary: ${repo} (${fs_type}, $(uname -s) $(uname -m))"
    echo ""
    echo "| Scenario | Tool | Mean (s) | Stddev (s) | Median (s) | Min (s) | Max (s) | Peak RSS (MiB) |"
    echo "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
    while IFS=$'\t' read -r sc tl mean sd min max median rss; do
      printf '| %s | %s | %s | %s | %s | %s | %s | %s |\n' \
        "$sc" "$tl" "$mean" "$sd" "$median" "$min" "$max" "$rss"
    done < "$timing_tsv"

    echo ""
    echo "| Tool | node_modules \`du\` (MiB) | \`df\` delta (MiB) |"
    echo "| --- | ---: | ---: |"
    while IFS=$'\t' read -r tl du_mib df_mib _raw_kib; do
      printf '| %s | %s | %s |\n' "$tl" "$du_mib" "$df_mib"
    done < "$disk_tsv"

    if [ "$prune" = "1" ]; then
      prune_repo "$repo" "$work_dir"
    fi
  done

  stop_mirror
  if [ "$prepare_only" = "1" ]; then
    echo ""
    echo "Prepared ${work_dir}: lockfiles$([ "$registry_mode" = "mirror" ] && echo " and the registry mirror")."
    return 0
  fi
  if [ "${#MIRROR_REJECTED[@]}" -gt 0 ]; then
    echo "" >&2
    echo "ERROR: these timings were rejected because the run missed the mirror:" >&2
    printf '  %s\n' "${MIRROR_REJECTED[@]}" >&2
    echo "Delete ${MIRROR_DIR} to record the registry again." >&2
    exit 1
  fi
  write_run_meta "$results_dir" "$fs_type" "$registry_mode" "$rtt_ms" "$bandwidth_mbit" finish
  echo ""
  echo "Run metadata: ${results_dir}/run-meta.json"
}

# Deletes a repo's clone, worktrees and caches, and prints the space it freed.
# Lockfiles, the registry mirror and results stay.
prune_repo() {
  local repo="$1"
  local work_dir="$2"
  local before after
  before="$(df -Pk "$work_dir" | awk 'NR == 2 {print $4}')"
  remove_tree "${work_dir}/worktrees/${repo}"
  remove_tree "${work_dir}/caches/${repo}"
  remove_tree "${work_dir}/repos/${repo}"
  sync_fs "$work_dir"
  after="$(df -Pk "$work_dir" | awk 'NR == 2 {print $4}')"
  echo "  -> Pruned ${repo}: freed $(format_mib $((after - before))) MiB, $(format_mib "$after") MiB free"
}

# Untimed setup of one variant before a scenario's timed runs: warm its cache,
# probe the hook's path for warm-worktree, and seed node_modules for repeat.
setup_scenario_variant() {
  local repo="$1"
  local scenario="$2"
  local v="$3"
  local work_dir="$4"
  local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${v}"
  local cache_dir
  cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$v" "$work_dir")"
  local empty=0
  if [ ! -d "$cache_dir" ] || [ -z "$(ls -A "$cache_dir" 2>/dev/null || true)" ]; then
    empty=1
  fi
  case "$scenario" in
    warm-nolock | update)
      if [ "$empty" = "1" ]; then
        warm_cache_for_tool "$repo" "$v" "$work_dir" "$scenario"
      fi
      ;;
    warm-worktree)
      if [ "$empty" = "1" ]; then
        warm_cache_for_tool "$repo" "$v" "$work_dir"
      fi
      if [ -n "$(hooked_npm_command "$v")" ]; then
        report_npm_reflink_path "$repo" "$scenario" "$v" "$work_dir"
      fi
      ;;
    repeat)
      if [ "$empty" = "1" ]; then
        warm_cache_for_tool "$repo" "$v" "$work_dir"
      fi
      echo "  -> Seeding existing node_modules for ${v} repeat install..."
      reset_worktree "$repo" "$work_dir" "$wt_dir"
      if [ "$v" = "pnpm" ]; then
        prepare_pnpm_worktree "$repo" "$work_dir" "$wt_dir"
      fi
      run_tool_install "$v" "$wt_dir" "$cache_dir"
      ;;
  esac
}

# Times one scenario of one repo for the given variants and appends their rows
# to the timing TSV. Without interleaving, each variant gets one hyperfine call
# with all its runs, one variant after another. With it, each of `runs` rounds
# runs every variant once, in a new random order, and the rounds of a variant
# are merged into one hyperfine JSON file.
run_scenario() {
  local repo="$1"
  local scenario="$2"
  local work_dir="$3"
  local results_dir="$4"
  local timing_tsv="$5"
  local runs_n="$6"
  local warmup_n="$7"
  local interleave="$8"
  shift 8
  local active=("$@")
  local lock v
  lock="$(scenario_lock_mode "$scenario")"

  # A setup install that missed the mirror may have left an incomplete cache or
  # tree, such as a `repeat` seed without an optional package, that the timed
  # runs reuse without asking for the package again. Its variant is rejected
  # before it is timed, and the miss is not charged to another variant.
  local rejected=" " first_miss=$((MIRROR_MISSES_SEEN + 1))
  for v in "${active[@]}"; do
    setup_scenario_variant "$repo" "$scenario" "$v" "$work_dir"
    if ! check_mirror_misses "${repo}/${scenario}/${v} (setup)"; then
      echo "  -> Rejecting ${v} (${scenario}): its setup installed without the missed packages." >&2
      rejected="${rejected}${v} "
    fi
  done

  local rounds=1 per_round="$runs_n"
  if [ "$interleave" = "1" ]; then
    rounds="$runs_n"
    per_round=1
  fi
  local rounds_dir="${results_dir}/rounds"
  mkdir -p "$rounds_dir"
  local round order=() line warm
  for round in $(seq 1 "$rounds"); do
    order=()
    if [ "$interleave" = "1" ]; then
      while IFS= read -r line; do order+=("$line"); done < <(shuffle_lines "${active[@]}")
      echo "  -> Round ${round}/${rounds}: ${order[*]}"
    else
      order=("${active[@]}")
    fi
    warm=0
    if [ "$round" = "1" ]; then warm="$warmup_n"; fi
    for v in "${order[@]}"; do
      case "$rejected" in *" ${v} "*) continue ;; esac
      local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${v}"
      local cache_dir
      cache_dir="$(scenario_cache_dir "$repo" "$scenario" "$v" "$work_dir")"
      local hf_args=(
        --shell=/bin/sh
        --style=basic
        --warmup "$warm"
        --runs "$per_round"
        --export-json "${rounds_dir}/${repo}-${scenario}-${v}.${round}.json"
        --command-name "${repo}/${scenario}/${v}"
      )
      if [ "$scenario" != "repeat" ]; then
        hf_args+=(--prepare "$(printf '%q _prepare %q %q %q %q' "$SCRIPT_PATH" "$repo" "$scenario" "$v" "$work_dir")")
      fi
      if [ "$interleave" != "1" ]; then
        echo "  -> Benchmarking ${v} (${scenario}, runs=${per_round}, warmup=${warm})..."
      fi
      if ! hyperfine "${hf_args[@]}" "$(tool_install_cmd "$v" "$wt_dir" "$cache_dir" "$lock")"; then
        check_mirror_misses "${repo}/${scenario}/${v}" || true
        return 1
      fi
      if ! check_mirror_misses "${repo}/${scenario}/${v}"; then
        echo "  -> Rejecting ${v} (${scenario}): it installed without the missed packages." >&2
        rejected="${rejected}${v} "
      fi
    done
  done

  # A speculative request can vary even between warm installs. In CI, discard
  # the entire comparison before retrying once with a verified tarball. Never
  # fetch upstream during timing or retain a cache seeded by a missed request.
  if [ "$scenario" = warm-nolock ] && [ "$rejected" != " " ] && [ "${NPM_REFLINK_BENCH_REPAIR:-0}" = 1 ]; then
    if tail -n "+$first_miss" "$MIRROR_DIR/misses.log" | node "$SCRIPT_DIR/bench-registry.mjs" \
        --mode repair --dir "$MIRROR_DIR" --port "$MIRROR_PORT"; then
      echo "  -> Repeating ${repo}/${scenario} with the repaired mirror"
      for v in "${active[@]}"; do
        remove_worktree "$repo" "$work_dir" "$work_dir/worktrees/$repo/${scenario}-$v"
        remove_tree "$(scenario_cache_dir "$repo" "$scenario" "$v" "$work_dir")"
        rm -f "$rounds_dir/$repo-$scenario-$v".*.json
      done
      NPM_REFLINK_BENCH_REPAIR=0 run_scenario "$repo" "$scenario" "$work_dir" "$results_dir" \
        "$timing_tsv" "$runs_n" "$warmup_n" "$interleave" "${active[@]}"
      return
    fi
  fi

  local json_out stats files r
  for v in "${active[@]}"; do
    local wt_dir="${work_dir}/worktrees/${repo}/${scenario}-${v}"
    json_out="${results_dir}/${repo}-${scenario}-${v}.json"
    files=()
    for r in $(seq 1 "$rounds"); do
      if [ -f "${rounds_dir}/${repo}-${scenario}-${v}.${r}.json" ]; then
        files+=("${rounds_dir}/${repo}-${scenario}-${v}.${r}.json")
      fi
    done
    case "$rejected" in
      *" ${v} "*)
        # A variant rejected at setup has no timed runs.
        if [ "${#files[@]}" -gt 0 ]; then
          merge_hyperfine_json "${json_out%.json}.rejected.json" "${files[@]}"
          rm -f "${files[@]}"
        fi
        MIRROR_REJECTED+=("${repo}/${scenario}/${v}")
        remove_worktree "$repo" "$work_dir" "$wt_dir"
        continue
        ;;
    esac
    merge_hyperfine_json "$json_out" "${files[@]}"
    rm -f "${files[@]}"
    stats="$(parse_hyperfine_json "$json_out")"
    printf '%s\t%s\t%s\n' "$scenario" "$v" "$stats" >> "$timing_tsv"

    # Probe repeat, update and warm-nolock after the timed runs, so hooked tools
    # get no extra untimed pass (or metadata refresh) before the first sample.
    if { [ "$scenario" = "repeat" ] || [ "$scenario" = "update" ] || [ "$scenario" = "warm-nolock" ]; } \
      && [ -n "$(hooked_npm_command "$v")" ]; then
      report_npm_reflink_path "$repo" "$scenario" "$v" "$work_dir"
      # The probe is untimed, so a miss here only warns. Checking it now
      # keeps it from being charged to the next row's timing.
      if ! check_mirror_misses "${repo}/${scenario}/${v} (path probe)"; then
        echo "  WARNING: the path probe missed the mirror; its log may not match the timed runs." >&2
      fi
    fi
    # The cold probe also runs after the timed runs, and for every tool, so the
    # report can set npm-reflink's timeline beside the other tools'.
    if [ "$scenario" = "cold" ]; then
      report_cold_timeline "$repo" "$scenario" "$v" "$work_dir"
      if ! check_mirror_misses "${repo}/${scenario}/${v} (cold probe)"; then
        echo "  WARNING: the cold probe missed the mirror; its timeline may not match the timed runs." >&2
      fi
    fi

    remove_worktree "$repo" "$work_dir" "$wt_dir"
  done
  rmdir "$rounds_dir" 2>/dev/null || true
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

# The Git dependency suite: scripts/bench-git-deps.mjs in <work dir>/git-deps,
# comparing NPM_REFLINK_BENCH_BIN with the --baseline-bin build. It records
# and replays its own mirror, and writes benchmarks/benchmark_*_git-deps.*.
run_git_deps_suite() {
  local work_dir="$1"
  local baseline_bin="$2"
  local scenario="$3"
  local rounds="$4"
  local rtt_ms="$5"
  local bandwidth_mbit="$6"
  if [ -z "$baseline_bin" ]; then
    echo "ERROR: --repo git-deps needs --baseline-bin <npm-reflink binary>." >&2
    exit 1
  fi
  case "$baseline_bin" in
    /*) ;;
    *) baseline_bin="${PWD}/${baseline_bin}" ;;
  esac
  case "$scenario" in
    all | cold | registry-bump | git-bump) ;;
    *)
      echo "ERROR: --repo git-deps takes --scenario cold, registry-bump, git-bump, or all." >&2
      exit 1
      ;;
  esac
  claim_work_dir "$work_dir"
  node "${SCRIPT_DIR}/bench-git-deps.mjs" \
    --work-dir "${work_dir}/git-deps" \
    --bin "$NPM_REFLINK_BENCH_BIN" \
    --baseline-bin "$baseline_bin" \
    --rounds "$rounds" \
    --scenario "$scenario" \
    --rtt-ms "$rtt_ms" \
    --bandwidth-mbit "$bandwidth_mbit" \
    --port "$MIRROR_PORT" \
    --out "${SCRIPT_DIR}/../benchmarks"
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
  local registry_mode="live"
  local baseline_bin=""
  local rtt_ms="$DEFAULT_RTT_MS"
  local bandwidth_mbit="$DEFAULT_BANDWIDTH_MBIT"
  local interleave=0
  local prune=0
  local prepare_only=0
  local build_commit_specs=()
  MIRROR_PORT="$DEFAULT_MIRROR_PORT"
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
      --registry)
        registry_mode="${2:-}"
        forward_args+=("$1" "$registry_mode")
        shift 2
        ;;
      --rtt-ms)
        rtt_ms="${2:-}"
        forward_args+=("$1" "$rtt_ms")
        shift 2
        ;;
      --bandwidth-mbit)
        bandwidth_mbit="${2:-}"
        forward_args+=("$1" "$bandwidth_mbit")
        shift 2
        ;;
      --registry-port)
        MIRROR_PORT="${2:-}"
        forward_args+=("$1" "$MIRROR_PORT")
        shift 2
        ;;
      --npm-reflink-bin)
        NPM_REFLINK_BENCH_BIN="${2:-}"
        shift 2
        ;;
      --baseline-bin)
        baseline_bin="${2:-}"
        shift 2
        ;;
      --build)
        case "${2:-}" in
          *=*) ;;
          *)
            echo "ERROR: --build takes <label>=<path> (got '${2:-}')" >&2
            exit 1
            ;;
        esac
        BUILD_LABELS+=("${2%%=*}")
        BUILD_BINS+=("${2#*=}")
        BUILD_COMMITS+=("")
        shift 2
        ;;
      --build-commit)
        case "${2:-}" in
          *=*) build_commit_specs+=("$2") ;;
          *)
            echo "ERROR: --build-commit takes <label>=<sha> (got '${2:-}')" >&2
            exit 1
            ;;
        esac
        shift 2
        ;;
      --interleave)
        interleave=1
        forward_args+=("$1")
        shift
        ;;
      --prune)
        prune=1
        forward_args+=("$1")
        shift
        ;;
      --prepare-only)
        prepare_only=1
        forward_args+=("$1")
        shift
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

  case "$registry_mode" in
    live | mirror) ;;
    *)
      echo "ERROR: invalid --registry '${registry_mode}' (expected live or mirror)" >&2
      exit 1
      ;;
  esac
  local n
  for n in "$rtt_ms" "$bandwidth_mbit" "$MIRROR_PORT"; do
    case "$n" in
      '' | *[!0-9]*)
        echo "ERROR: --rtt-ms, --bandwidth-mbit and --registry-port take whole numbers (got '${n}')" >&2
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
  # would follow the link while `rm -rf` removed only the link itself.
  if [ -d "$work_dir" ]; then
    physical_dir "$work_dir"
    work_dir="$PHYSICAL_DIR"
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

  if [ "${#BUILD_LABELS[@]}" -gt 0 ] && [ -n "$NPM_REFLINK_BENCH_BIN" ]; then
    echo "ERROR: pass every build with --build, not with --npm-reflink-bin or NPM_REFLINK_BENCH_BIN." >&2
    exit 1
  fi
  if [ -z "$NPM_REFLINK_BENCH_BIN" ]; then
    NPM_REFLINK_BENCH_BIN="${CARGO_TARGET_DIR:-${SCRIPT_DIR}/../target}/release/npm-reflink"
  fi
  case "$NPM_REFLINK_BENCH_BIN" in
    /*) ;;
    *) NPM_REFLINK_BENCH_BIN="${PWD}/${NPM_REFLINK_BENCH_BIN}" ;;
  esac
  if [ "${#BUILD_LABELS[@]}" -eq 0 ]; then
    # One build without a label: its rows keep the plain tool names.
    BUILD_LABELS=("")
    BUILD_BINS=("$NPM_REFLINK_BENCH_BIN")
    BUILD_COMMITS=("${NPM_REFLINK_BENCH_COMMIT:-}")
  else
    local i j
    for i in "${!BUILD_LABELS[@]}"; do
      case "${BUILD_LABELS[$i]}" in
        '' | *[!A-Za-z0-9._-]*)
          echo "ERROR: --build label '${BUILD_LABELS[$i]}' must be letters, digits, '.', '_' or '-'." >&2
          exit 1
          ;;
      esac
      for j in "${!BUILD_LABELS[@]}"; do
        if [ "$j" -lt "$i" ] && [ "${BUILD_LABELS[$j]}" = "${BUILD_LABELS[$i]}" ]; then
          echo "ERROR: --build label '${BUILD_LABELS[$i]}' is given twice." >&2
          exit 1
        fi
      done
      case "${BUILD_BINS[$i]}" in
        /*) ;;
        *) BUILD_BINS[i]="${PWD}/${BUILD_BINS[$i]}" ;;
      esac
    done
  fi
  local spec found
  for spec in ${build_commit_specs[@]+"${build_commit_specs[@]}"}; do
    found=0
    for i in "${!BUILD_LABELS[@]}"; do
      if [ -n "${BUILD_LABELS[$i]}" ] && [ "${BUILD_LABELS[$i]}" = "${spec%%=*}" ]; then
        BUILD_COMMITS[i]="${spec#*=}"
        found=1
      fi
    done
    if [ "$found" = "0" ]; then
      echo "ERROR: --build-commit '${spec}' names no --build label." >&2
      exit 1
    fi
  done

  if [ "$repo_filter" = "git-deps" ]; then
    run_git_deps_suite "$work_dir" "$baseline_bin" "$scenario_filter" "${warm_runs:-8}" \
      "$rtt_ms" "$bandwidth_mbit"
    exit $?
  fi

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
    "$warmup_runs" \
    "$registry_mode" \
    "$rtt_ms" \
    "$bandwidth_mbit" \
    "$interleave" \
    "$prune" \
    "$prepare_only"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
