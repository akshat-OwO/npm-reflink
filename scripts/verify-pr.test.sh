#!/usr/bin/env bash
set -euo pipefail

# Fast smoke and safety tests for scripts/verify-pr.sh and scripts/clean-scratch.sh.
# Requires no network and no Cargo build.
#
# Usage: scripts/verify-pr.test.sh

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT
readonly VERIFY_PR="${SCRIPT_DIR}/verify-pr.sh"
readonly CLEAN_SCRATCH="${SCRIPT_DIR}/clean-scratch.sh"
readonly VERIFY_SKILL="${REPO_ROOT}/.agents/skills/verify-npm-reflink/scripts/verify.sh"

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/npm-reflink-verify-script-test.XXXXXX")"
trap 'find "$TMP_ROOT" -type d ! -perm -200 -exec chmod u+w {} + 2>/dev/null || true; rm -rf "$TMP_ROOT"' EXIT

pass=0
fail=0

ok() {
  pass=$((pass + 1))
  printf 'ok   %s\n' "$1"
}

not_ok() {
  fail=$((fail + 1))
  printf 'FAIL %s\n' "$1"
  printf '     %s\n' "${@:2}"
}

# --- Syntax & shellcheck -----------------------------------------------------------------------

syntax_ok=1
for script in "$VERIFY_PR" "$CLEAN_SCRATCH" "${SCRIPT_DIR}/verify-pr.test.sh" "$VERIFY_SKILL"; do
  if ! bash -n "$script"; then
    syntax_ok=0
  fi
done
if [ "$syntax_ok" -eq 1 ]; then
  ok "bash -n passes for verify-pr.sh, clean-scratch.sh, verify-pr.test.sh, and verify.sh"
else
  not_ok "bash -n failed"
fi

if command -v shellcheck >/dev/null 2>&1; then
  if (cd "$REPO_ROOT" && shellcheck -x scripts/verify-pr.sh scripts/clean-scratch.sh scripts/verify-pr.test.sh .agents/skills/verify-npm-reflink/scripts/verify.sh); then
    ok "shellcheck passes"
  else
    not_ok "shellcheck reported warnings"
  fi
else
  ok "shellcheck not installed (skipped)"
fi

# --- verify-pr.sh --help & --print-plan --------------------------------------------------------

help_out="$("$VERIFY_PR" --help)"
if grep -q -- "--quick" <<<"$help_out" \
  && grep -q -- "--full" <<<"$help_out" \
  && grep -q -- "--npm" <<<"$help_out" \
  && grep -q -- "--test" <<<"$help_out" \
  && grep -q -- "--clean-prefixes" <<<"$help_out"; then
  ok "verify-pr.sh --help lists all expected flags"
else
  not_ok "verify-pr.sh --help missing expected flags" "$help_out"
fi

plan_tmp="${TMP_ROOT}/plan-base"
mkdir -p "$plan_tmp"
plan_out="$(TMPDIR="$plan_tmp" NPM_REFLINK_NPM_CACHE="${TMP_ROOT}/npm-cache" \
  RUSTC_WRAPPER="" "$VERIFY_PR" --full --test foo_bar --print-plan)"

tmpdir_val="$(awk -F= '$1 == "tmpdir" { print $2 }' <<<"$plan_out")"
real_tmp_val="$(awk -F= '$1 == "real_tmp" { print $2 }' <<<"$plan_out")"
sandbox_val="$(awk -F= '$1 == "test_sandbox" { print $2 }' <<<"$plan_out")"
npm_specs_val="$(awk -F= '$1 == "npm_specs" { print $2 }' <<<"$plan_out")"
wrapper_none="$(awk -F= '$1 == "rustc_wrapper" { print $2 }' <<<"$plan_out")"

if [ -n "$tmpdir_val" ] && [ -n "$real_tmp_val" ] \
  && [ "$tmpdir_val" != "$real_tmp_val" ] \
  && [[ "$tmpdir_val" == *"/link-tmp/tests" ]] \
  && [[ "$real_tmp_val" == *"/real-tmp/tests" ]] \
  && [ "$sandbox_val" = "1" ] \
  && [ "$npm_specs_val" = "10,11,latest" ] \
  && [ "$wrapper_none" = "none" ]; then
  ok "verify-pr.sh --print-plan configures symlinked TMPDIR, sandbox=1, and full npm defaults"
else
  not_ok "verify-pr.sh --print-plan unexpected output" "$plan_out"
fi

plan_sccache="$(TMPDIR="$plan_tmp" NPM_REFLINK_NPM_CACHE="${TMP_ROOT}/npm-cache" \
  RUSTC_WRAPPER=sccache "$VERIFY_PR" --quick --print-plan)"
wrapper_sccache="$(awk -F= '$1 == "rustc_wrapper" { print $2 }' <<<"$plan_sccache")"
if [ "$wrapper_sccache" = "sccache" ]; then
  ok "verify-pr.sh --print-plan respects optional RUSTC_WRAPPER=sccache"
else
  not_ok "verify-pr.sh --print-plan did not report RUSTC_WRAPPER=sccache" "$plan_sccache"
fi

leftover="$(find "$plan_tmp" -mindepth 1)"
if [ -z "$leftover" ]; then
  ok "verify-pr.sh cleans up its symlinked TMPDIR work directory on exit"
else
  not_ok "verify-pr.sh left temp files behind" "$leftover"
fi

# Verify --clean-prefixes removes the shared cache safely.
fake_cache="${TMP_ROOT}/clean-cache"
mkdir -p "${fake_cache}/npm-10/readonly-dir"
printf 'x\n' > "${fake_cache}/npm-10/readonly-dir/file.txt"
chmod 0444 "${fake_cache}/npm-10/readonly-dir/file.txt"
chmod 0555 "${fake_cache}/npm-10/readonly-dir"
NPM_REFLINK_NPM_CACHE="$fake_cache" "$VERIFY_PR" --clean-prefixes >/dev/null 2>&1
if [ ! -e "$fake_cache" ]; then
  ok "verify-pr.sh --clean-prefixes removes read-only cache directories"
else
  not_ok "verify-pr.sh --clean-prefixes left cache directory behind"
fi

# Verify failed npm provisioning cleans up its lock and staging directory.
stub_bin="${TMP_ROOT}/failing-npm-bin"
fail_cache="${TMP_ROOT}/fail-cache"
mkdir -p "$stub_bin" "$fail_cache"
cat > "${stub_bin}/npm" <<'EOF'
#!/usr/bin/env bash
echo "simulated npm install failure" >&2
exit 1
EOF
chmod +x "${stub_bin}/npm"
set +e
PATH="${stub_bin}:${PATH}" NPM_REFLINK_NPM_CACHE="$fail_cache" \
  "$VERIFY_PR" --skip-gate --skip-tmpfs --skip-hardlinks-off --npm 99 >/dev/null 2>&1
prov_rc=$?
set -e
fail_leftovers="$(find "$fail_cache" -mindepth 1 2>/dev/null || true)"
if [ "$prov_rc" -ne 0 ] && [ -z "$fail_leftovers" ]; then
  ok "verify-pr.sh cleans up lock and staging dir when npm provisioning fails"
else
  not_ok "verify-pr.sh left lock/staging behind after provisioning failure" \
    "rc=${prov_rc}" "leftovers=${fail_leftovers}"
fi

# --- clean-scratch.sh safety & read-only removal -----------------------------------------------

if "$CLEAN_SCRATCH" --help | grep -q -- "--dry-run"; then
  ok "clean-scratch.sh --help works"
else
  not_ok "clean-scratch.sh --help failed"
fi

fake_home="${TMP_ROOT}/fake-home"
mkdir -p "${fake_home}/.npm-reflink/v2/packages" "${fake_home}/child"
home_link="${TMP_ROOT}/link-to-home"
ln -s "$fake_home" "$home_link"
work_dir="${TMP_ROOT}/work"
mkdir -p "$work_dir"
ln -s "${fake_home}/child" "${work_dir}/link"

for dangerous in "/" "/tmp" "$fake_home" "${fake_home}/.npm-reflink" "${fake_home}/.npm-reflink/v2" "$REPO_ROOT" "$home_link" "${work_dir}/link/../.npm-reflink" "." ".."; do
  set +e
  err="$(HOME="$fake_home" "$CLEAN_SCRATCH" "$dangerous" 2>&1)"
  rc=$?
  set -e
  if [ "$rc" -ne 0 ] && [[ "$err" == *"refusing"* ]]; then
    ok "clean-scratch.sh refuses dangerous path '${dangerous}'"
  else
    not_ok "clean-scratch.sh did not refuse '${dangerous}'" "rc=${rc}" "err=${err}"
  fi
done

if [ -d "${fake_home}/.npm-reflink/v2/packages" ]; then
  ok "clean-scratch.sh left protected directories untouched after refusals"
else
  not_ok "clean-scratch.sh modified protected directory"
fi

# Test relocated ~/.npm-reflink symlink protection.
reloc_home="${TMP_ROOT}/reloc-home"
reloc_store="${TMP_ROOT}/reloc-volume/store"
mkdir -p "$reloc_home" "${reloc_store}/v2"
ln -s "$reloc_store" "${reloc_home}/.npm-reflink"
for dangerous in "${reloc_home}/.npm-reflink" "$reloc_store" "${reloc_store}/v2"; do
  set +e
  err="$(HOME="$reloc_home" "$CLEAN_SCRATCH" "$dangerous" 2>&1)"
  rc=$?
  set -e
  if [ "$rc" -ne 0 ] && [[ "$err" == *"refusing"* ]]; then
    ok "clean-scratch.sh refuses relocated store path '${dangerous}'"
  else
    not_ok "clean-scratch.sh did not refuse relocated store '${dangerous}'" "rc=${rc}" "err=${err}"
  fi
done
if [ -d "${reloc_store}/v2" ]; then
  ok "clean-scratch.sh left relocated store untouched"
else
  not_ok "clean-scratch.sh modified relocated store"
fi

# Test read-only Store Entry cleanup WITHOUT mutating hardlinked external files.
external_store="${TMP_ROOT}/external-store"
scratch_target="${TMP_ROOT}/scratch-work"
mkdir -p "$external_store" "${scratch_target}/store/v2/packages/ab/cd" "${scratch_target}/project"
printf 'immutable\n' > "${external_store}/pkg.js"
chmod 0444 "${external_store}/pkg.js"
ln "${external_store}/pkg.js" "${scratch_target}/project/pkg.js"
printf 'entry\n' > "${scratch_target}/store/v2/packages/ab/cd/index.js"
chmod 0444 "${scratch_target}/store/v2/packages/ab/cd/index.js"
chmod 0555 "${scratch_target}/store/v2/packages/ab/cd"
chmod 0555 "${scratch_target}/store/v2/packages/ab"

HOME="$fake_home" "$CLEAN_SCRATCH" "$scratch_target"
if [ ! -e "$scratch_target" ]; then
  ok "clean-scratch.sh removes read-only 0555/0444 store trees"
else
  not_ok "clean-scratch.sh failed to remove '${scratch_target}'"
fi

ext_perm="$(perl -e 'printf "%04o\n", (stat($ARGV[0]))[2] & 0777' "${external_store}/pkg.js")"
if [ "$ext_perm" = "0444" ]; then
  ok "clean-scratch.sh preserves read-only mode of external hardlinked file (${ext_perm})"
else
  not_ok "clean-scratch.sh mutated mode of external hardlinked file" "got: ${ext_perm}"
fi

# Dry-run must not delete.
dry_dir="${TMP_ROOT}/dry-target"
mkdir -p "$dry_dir"
dry_out="$(HOME="$fake_home" "$CLEAN_SCRATCH" --dry-run "$dry_dir")"
if [ -d "$dry_dir" ] && [[ "$dry_out" == *"would remove"* ]]; then
  ok "clean-scratch.sh --dry-run leaves target in place"
else
  not_ok "clean-scratch.sh --dry-run unexpected behavior" "$dry_out"
fi

# Leading ./ on named relative targets is allowed (while standalone ./ and protected targets stay blocked).
rel_base="${TMP_ROOT}/rel-base"
mkdir -p "${rel_base}/cache-test/sub"
printf 'ok\n' > "${rel_base}/cache-test/sub/a"
(cd "$rel_base" && HOME="$fake_home" "$CLEAN_SCRATCH" ./cache-test)
if [ ! -e "${rel_base}/cache-test" ]; then
  ok "clean-scratch.sh removes leading ./ relative targets"
else
  not_ok "clean-scratch.sh failed to remove ./cache-test"
fi
set +e
rel_dot_err="$(cd "$rel_base" && HOME="$fake_home" "$CLEAN_SCRATCH" ./ 2>&1)"
rel_dot_rc=$?
set -e
if [ "$rel_dot_rc" -ne 0 ] && [[ "$rel_dot_err" == *"refusing"* ]]; then
  ok "clean-scratch.sh still refuses ./"
else
  not_ok "clean-scratch.sh did not refuse ./" "rc=${rel_dot_rc}" "err=${rel_dot_err}"
fi
set +e
rel_store_err="$(cd "$fake_home" && HOME="$fake_home" "$CLEAN_SCRATCH" ./.npm-reflink 2>&1)"
rel_store_rc=$?
set -e
if [ "$rel_store_rc" -ne 0 ] && [[ "$rel_store_err" == *"refusing"* ]]; then
  ok "clean-scratch.sh still refuses ./.npm-reflink in HOME"
else
  not_ok "clean-scratch.sh did not refuse ./.npm-reflink" "rc=${rel_store_rc}" "err=${rel_store_err}"
fi

# --- verify-npm-reflink skill helper (--profile & safe cleanup) --------------------------------

if "$VERIFY_SKILL" --help | grep -q -- "--profile"; then
  ok "verify.sh --help lists --profile"
else
  not_ok "verify.sh --help missing --profile"
fi

set +e
bad_prof_err="$("$VERIFY_SKILL" launch --profile bogus --no-build 2>&1)"
bad_prof_rc=$?
set -e
if [ "$bad_prof_rc" -ne 0 ] && [[ "$bad_prof_err" == *"unknown --profile"* ]]; then
  ok "verify.sh launch rejects invalid --profile values"
else
  not_ok "verify.sh launch did not reject invalid --profile" "rc=${bad_prof_rc}" "err=${bad_prof_err}"
fi

skill_target="${TMP_ROOT}/skill-target"
skill_npm="${TMP_ROOT}/skill-npm-bin"
mkdir -p "${skill_target}/release" "${skill_target}/e2e" "$skill_npm"
for prof in release e2e; do
  cat > "${skill_target}/${prof}/npm-reflink" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "--version" ]; then
  printf 'npm-reflink 0.0.0\n'
elif [ "${1:-}" = "hook" ] && [ "${2:-}" = "path" ]; then
  mkdir -p "${HOME}/.npm-reflink"
  printf '%s/.npm-reflink/hook.cjs\n' "$HOME"
fi
EOF
  chmod +x "${skill_target}/${prof}/npm-reflink"
done
cat > "${skill_npm}/npm" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "--version" ]; then
  printf '11.0.0\n'
fi
EOF
chmod +x "${skill_npm}/npm"

skill_e2e_run="${TMP_ROOT}/skill-e2e-run"
skill_e2e_ev="${TMP_ROOT}/skill-e2e-ev"
e2e_ready="$(CARGO_TARGET_DIR="$skill_target" "$VERIFY_SKILL" launch \
  --profile e2e --no-build --run-dir "$skill_e2e_run" --evidence "$skill_e2e_ev" --npm-bin "$skill_npm")"
if [[ "$e2e_ready" == READY* ]] \
  && grep -Fxq "profile=e2e" "${skill_e2e_ev}/launch.txt" \
  && grep -q "/e2e/npm-reflink$" "${skill_e2e_ev}/launch.txt"; then
  ok "verify.sh launch --profile e2e --no-build uses e2e binary and records profile"
else
  not_ok "verify.sh launch --profile e2e unexpected output" "$e2e_ready" "$(cat "${skill_e2e_ev}/launch.txt" 2>/dev/null || true)"
fi

skill_ext="${TMP_ROOT}/skill-ext-store"
mkdir -p "$skill_ext" "${skill_e2e_run}/store/v2/entries/aa"
printf 'keep-ro\n' > "${skill_ext}/linked.js"
chmod 0444 "${skill_ext}/linked.js"
ln "${skill_ext}/linked.js" "${skill_e2e_run}/projects/linked.js"
printf 'entry\n' > "${skill_e2e_run}/store/v2/entries/aa/index.js"
chmod 0444 "${skill_e2e_run}/store/v2/entries/aa/index.js"
chmod 0555 "${skill_e2e_run}/store/v2/entries/aa"
"$VERIFY_SKILL" cleanup "$skill_e2e_run" >/dev/null 2>&1
skill_ext_perm="$(perl -e 'printf "%04o\n", (stat($ARGV[0]))[2] & 0777' "${skill_ext}/linked.js")"
if [ ! -e "$skill_e2e_run" ] && [ -f "${skill_e2e_ev}/launch.txt" ] && [ "$skill_ext_perm" = "0444" ]; then
  ok "verify.sh cleanup removes read-only store via clean-scratch.sh and preserves external hardlink mode"
else
  not_ok "verify.sh cleanup failed or mutated external hardlink" "perm=${skill_ext_perm}"
fi

skill_rel_run="${TMP_ROOT}/skill-rel-run"
skill_rel_ev="${TMP_ROOT}/skill-rel-ev"
rel_ready="$(CARGO_TARGET_DIR="$skill_target" "$VERIFY_SKILL" launch \
  --no-build --run-dir "$skill_rel_run" --evidence "$skill_rel_ev" --npm-bin "$skill_npm")"
if [[ "$rel_ready" == READY* ]] \
  && grep -Fxq "profile=release" "${skill_rel_ev}/launch.txt" \
  && grep -q "/release/npm-reflink$" "${skill_rel_ev}/launch.txt"; then
  ok "verify.sh launch defaults to release profile for backwards compatibility"
else
  not_ok "verify.sh launch default profile failed" "$rel_ready"
fi
"$VERIFY_SKILL" cleanup "$skill_rel_run" >/dev/null 2>&1

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
