#!/usr/bin/env bash
# Exercise the real recorder with a fixture that requests a tarball only on a warm store.
set -euo pipefail
source "$(dirname "$0")/../bench.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
MIRROR_DIR="$work/registry"
start_mirror() { :; }
stop_mirror() { :; }
prepare_scenario_worktree() { mkdir -p "$5"; }
remove_worktree() { rm -rf "$3"; }
run_tool_install() {
  mkdir -p "$3"
  if [ "$4" = nolock ]; then
    [ ! -e "$2/package-lock.json" ]
    if [ -e "$3/seed" ]; then
      [ "$NPM_REFLINK_RESOLVE_PREFETCH_DRAIN" = 1 ]
      [ "$(cat "$3/seed")" = "$1" ]
      echo "$1" >> "$work/warm"
    fi
    echo "$1" > "$3/seed"
    touch "$2/package-lock.json"
  fi
}
for pass in 1 2; do
  record_mirror fixture "$work" warm 0 npm-reflink-install@main npm-reflink-install@release
done
diff -u <(printf '%s\n' npm-reflink-install@main npm-reflink-install@release) "$work/warm"

# Use a local upstream and the real mirror to exercise a miss after recording.
node --input-type=module - "$work" "$SCRIPT_DIR" <<'JS'
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
const [work, scripts] = process.argv.slice(2);
const path = '/js-tokens/-/js-tokens-10.0.3.tgz';
const scoped = '/@scope/pkg/-/pkg-10.0.3.tgz';
const body = 'fixture tarball';
const integrity = 'sha512-' + createHash('sha512').update(body).digest('base64');
let corrupt = true;
let requests = 0;
const upstream = createServer((req, res) => {
  requests++;
  if (req.url === '/@scope%2fpkg') {
    const dist = { tarball: base + scoped, integrity };
    res.end(JSON.stringify({ versions: { '10.0.3': { dist } } }));
  } else if (req.url === scoped) res.end(body);
  else if (req.url === '/js-tokens') {
    const dist = { tarball: base + path, integrity };
    res.end(JSON.stringify({ versions: { '10.0.3': { dist } } }));
  } else if (req.url === path) res.end(corrupt ? 'wrong' : body);
  else res.writeHead(404).end();
});
upstream.listen(0, '127.0.0.1');
await once(upstream, 'listening');
const base = 'http://127.0.0.1:' + upstream.address().port;
const probe = createServer().listen(0, '127.0.0.1');
await once(probe, 'listening');
const port = probe.address().port;
probe.close();
const origin = 'http://127.0.0.1:' + port;
function mirror(mode) {
  return spawn(process.execPath, [scripts + '/bench-registry.mjs', '--dir', work + '/registry',
    '--port', String(port), '--mode', mode, '--upstream', base]);
}
async function serve(mode, fn) {
  const child = mirror(mode);
  const exit = once(child, 'exit');
  try {
    await Promise.race([once(child.stdout, 'data'), exit.then(() => { throw Error('mirror exited'); })]);
    await fn();
  } finally {
    child.kill();
    await exit;
  }
}
async function repair(input, error) {
  const child = mirror('repair');
  let stderr = '';
  child.stderr.on('data', data => { stderr += data; });
  child.stdin.end(input);
  const [code] = await once(child, 'exit');
  assert.equal(code, error ? 1 : 0, stderr);
  if (error) assert.match(stderr, error);
}
try {
  await serve('record', async () => {
    assert.equal((await (await fetch(origin + '/js-tokens')).json()).versions['10.0.3'].dist.tarball, origin + path);
  });
  await serve('replay', async () => {
    const get = () => fetch(origin + path);
    assert.equal((await get()).status, 404);
    const miss = readFileSync(work + '/registry/misses.log', 'utf8');
    await repair('GET full /unknown', /Cannot repair/);
    await repair('GET tarball /js-tokens/-/unknown.tgz', /No recorded SHA-512/);
    assert.equal(requests, 1);
    await repair(miss, /Integrity mismatch/);
    assert.equal((await get()).status, 404);
    corrupt = false;
    await repair(miss + miss);
    assert.equal(await (await get()).text(), body);
    assert.equal(requests, 3);
  });
  await serve('record', async () => {
    const doc = await (await fetch(origin + '/@scope%2Fpkg')).json();
    assert.equal(doc.versions['10.0.3'].dist.tarball, origin + scoped);
  });
  await serve('replay', async () => {
    assert.equal((await fetch(origin + scoped)).status, 404);
    const miss = readFileSync(work + '/registry/misses.log', 'utf8').trimEnd().split('\n').at(-1);
    assert.equal(miss, 'GET tarball /@scope%2fpkg/-/pkg-10.0.3.tgz');
    await repair(miss);
    assert.equal(await (await fetch(origin + scoped)).text(), body);
    assert.equal(await (await fetch(origin + scoped.replace('scope/', 'scope%2F'))).text(), body);
    assert.equal(requests, 5);
  });
} finally {
  upstream.close();
}
JS

# A successful repair must replace every sample, including unaffected tools.
# Fake the timer and repair here so the comparison has deterministic durations.
NPM_REFLINK_BENCH_MIRROR=http://127.0.0.1
MIRROR_PORT=12345
NPM_REFLINK_BENCH_REPAIR=1
MIRROR_MISSES_SEEN="$(wc -l < "$MIRROR_DIR/misses.log")"
node() {
  if [ "$1" = "$SCRIPT_DIR/bench-registry.mjs" ]; then
    diff -u <(echo 'GET tarball /pkg/-/pkg.tgz') -
    touch "$work/repaired"
  else
    command node "$@"
  fi
}
setup_scenario_variant() {
  local cache
  cache="$(scenario_cache_dir "$1" "$2" "$3" "$4")"
  [ ! -d "$cache" ]
  mkdir -p "$cache"
}
tool_install_cmd() { echo "$1"; }
hyperfine() {
  while [ "$1" != --export-json ]; do shift; done
  local time=99
  if [ -f "$work/repaired" ]; then
    time=2
  elif [ "${!#}" = npm-install ]; then
    echo 'GET tarball /pkg/-/pkg.tgz' >> "$MIRROR_DIR/misses.log"
  fi
  echo '{"results":[{"times":['"$time"']}]}' > "$2"
}
run_scenario fixture warm-nolock "$work" "$work/results" "$work/times" 2 0 1 npm-install bun
[ "$(wc -l < "$work/times")" -eq 2 ]
awk '$3 != 2 {exit 1}' "$work/times"

# A failing hyperfine run must still surface any mirror misses it triggered.
hyperfine() {
  echo 'GET tarball /pkg/-/missing.tgz' >> "$MIRROR_DIR/misses.log"
  return 1
}
fail_stderr="$(run_scenario fixture cold-nolock "$work" "$work/results" "$work/times-fail" 1 0 1 npm-install 2>&1 || true)"
printf '%s\n' "$fail_stderr" | grep -q 'GET tarball /pkg/-/missing.tgz'

# Release-age stripping and config isolation must keep npm, pnpm and bun from
# skipping newly published versions against a frozen mirror.
rel_wt="$work/release-age-wt"
mkdir -p "$rel_wt"
cat > "$rel_wt/.npmrc" <<'EOF'
install-strategy = "linked"
# min-release-age = 1
min-release-age = 1
minimum-release-age=1440
strict-peer-deps = true
EOF
cat > "$rel_wt/pnpm-workspace.yaml" <<'EOF'
packages:
  - packages/*
minimumReleaseAge: 1440
minimumReleaseAgeExclude:
  - foo
EOF
cat > "$rel_wt/bunfig.toml" <<'EOF'
[install]
minimumReleaseAge = 86400
exact = true
EOF
strip_release_age_config "$rel_wt"
diff -u - "$rel_wt/.npmrc" <<'EOF'
install-strategy = "linked"
# min-release-age = 1
strict-peer-deps = true
EOF
diff -u - "$rel_wt/pnpm-workspace.yaml" <<'EOF'
packages:
  - packages/*
minimumReleaseAgeExclude:
  - foo
EOF
diff -u - "$rel_wt/bunfig.toml" <<'EOF'
[install]
exact = true
EOF

export npm_config_min_release_age=7 npm_config_before=2020-01-01
isolate_tool_config "$work"
[ -z "${npm_config_min_release_age:-}" ]
[ -z "${npm_config_before:-}" ]
[ "${pnpm_config_minimum_release_age:-}" = 0 ]

command node --input-type=module - "$work" <<'JS'
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);
const [work] = process.argv.slice(2);
const now = new Date().toISOString();
const old = '2025-01-01T00:00:00.000Z';
const srv = createServer((req, res) => {
  if (req.url === '/demo') {
    const base = `http://127.0.0.1:${srv.address().port}`;
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({
      name: 'demo',
      'dist-tags': { latest: '1.0.1' },
      time: { created: old, modified: now, '1.0.0': old, '1.0.1': now },
      versions: {
        '1.0.0': { name: 'demo', version: '1.0.0', dist: { tarball: `${base}/demo/-/demo-1.0.0.tgz`, integrity: 'sha512-AAAA' } },
        '1.0.1': { name: 'demo', version: '1.0.1', dist: { tarball: `${base}/demo/-/demo-1.0.1.tgz`, integrity: 'sha512-BBBB' } },
      },
    }));
  } else {
    res.writeHead(404).end();
  }
});
srv.listen(0, '127.0.0.1');
await once(srv, 'listening');
const reg = `http://127.0.0.1:${srv.address().port}/`;
try {
  const pkg = JSON.stringify({ name: 't', dependencies: { demo: '^1.0.0' } });
  const npmDir = join(work, 'rel-npm');
  mkdirSync(npmDir, { recursive: true });
  writeFileSync(join(npmDir, 'package.json'), pkg);
  writeFileSync(join(npmDir, '.npmrc'), readFileSync(join(work, 'release-age-wt', '.npmrc')));
  await run('npm', ['install', '--package-lock-only', '--ignore-scripts', '--no-audit', '--no-fund'], {
    cwd: npmDir,
    env: { ...process.env, npm_config_registry: reg, npm_config_cache: join(work, 'rel-npm-cache') },
  });
  const npmLock = JSON.parse(readFileSync(join(npmDir, 'package-lock.json'), 'utf8'));
  assert.equal(npmLock.packages['node_modules/demo'].version, '1.0.1');

  const pnpmDir = join(work, 'rel-pnpm');
  mkdirSync(pnpmDir, { recursive: true });
  writeFileSync(join(pnpmDir, 'package.json'), pkg);
  await run('pnpm', ['install', '--lockfile-only', '--ignore-scripts', '--store-dir', join(work, 'rel-pnpm-store'), '--cache-dir', join(work, 'rel-pnpm-cache'), '--registry', reg], {
    cwd: pnpmDir,
    env: { ...process.env, npm_config_manage_package_manager_versions: 'false' },
  });
  const pnpmLock = readFileSync(join(pnpmDir, 'pnpm-lock.yaml'), 'utf8');
  assert.match(pnpmLock, /version:\s*1\.0\.1\b/);

  const bunDir = join(work, 'rel-bun');
  mkdirSync(bunDir, { recursive: true });
  writeFileSync(join(bunDir, 'package.json'), pkg);
  writeFileSync(join(bunDir, 'bunfig.toml'), readFileSync(join(work, 'release-age-wt', 'bunfig.toml')));
  await run('bun', ['install', '--lockfile-only', '--ignore-scripts'], {
    cwd: bunDir,
    env: {
      ...process.env,
      HOME: process.env.BENCH_TOOL_HOME || process.env.HOME,
      BUN_CONFIG_REGISTRY: reg,
      BUN_INSTALL_CACHE_DIR: join(work, 'rel-bun-cache'),
    },
  });
  const bunLock = readFileSync(join(bunDir, 'bun.lock'), 'utf8');
  assert.match(bunLock, /demo@1\.0\.1/);
} finally {
  srv.closeAllConnections();
  srv.close();
}
JS
