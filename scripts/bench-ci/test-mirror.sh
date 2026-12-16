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
