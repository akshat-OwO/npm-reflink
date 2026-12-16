#!/usr/bin/env node
// Local npm registry mirror for scripts/bench.sh, with an emulated network link.
//
//   node scripts/bench-registry.mjs --dir <mirror dir> --port <port> --mode record|replay
//     [--upstream https://registry.npmjs.org] [--rtt-ms 50] [--bandwidth-mbit 200]
//
// `record` forwards each request to the upstream registry, stores the response under --dir, and
// serves it. `replay` serves only stored responses, so timed runs never touch the internet and
// every run sees the same packuments. A request replay can't answer gets a 404 and a line in
// <dir>/misses.log, which bench.sh checks after each scenario. Every request goes to
// <dir>/access.log.
//
// Packuments are stored per Accept kind (npm 11 asks for full documents, pnpm and bun for
// abbreviated ones), gzip-compressed as the registry sends them. Tarball URLs inside packuments
// are rewritten to this server. If-None-Match gets a 304 when the stored ETag matches.
//
// The link emulation, after pnpm's benchmark registry: every response waits one round trip before
// its first byte, the first response on a new connection waits one more (the TCP handshake), and
// all response bodies share one token bucket, so opening more connections buys no extra
// bandwidth. Plain HTTP on loopback has no TLS handshake, which a real
// registry adds.
//
// Timeline: `GET /-/bench/timeline/start` starts recording one line per response, and
// `GET /-/bench/timeline/stop` stops and returns them as NDJSON. Each line has the request's
// `kind`, `status` and body `bytes`, its `socket` (a number per connection), and three epoch
// milliseconds: `arrived` (the request arrived), `sent` (the first body byte left, after the
// emulated round trips and the bandwidth wait; absent without a body) and `done` (the response
// ended). 304s and replay misses are recorded too, with no bytes. bench.sh records the cold path
// probe this way (see bench-report.mjs, "Cold timeline"). Outside a recording nothing is kept.
//
// In --mode repair, reads misses from stdin and exits without listening.
// Prints `ready <port>` on stdout once listening. Stops on SIGINT or SIGTERM.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync, appendFileSync, renameSync, existsSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { gunzipSync, gzipSync } from 'node:zlib';

function parseArgs(argv) {
  const out = {
    dir: '',
    port: 0,
    mode: 'replay',
    upstream: 'https://registry.npmjs.org',
    rttMs: 0,
    bandwidthMbit: 0,
  };
  for (let i = 0; i < argv.length; i += 2) {
    const [flag, value] = [argv[i], argv[i + 1]];
    if (value === undefined) throw new Error(`missing value for ${flag}`);
    switch (flag) {
      case '--dir': out.dir = value; break;
      case '--port': out.port = Number(value); break;
      case '--mode': out.mode = value; break;
      case '--upstream': out.upstream = value.replace(/\/+$/, ''); break;
      case '--rtt-ms': out.rttMs = Number(value); break;
      case '--bandwidth-mbit': out.bandwidthMbit = Number(value); break;
      default: throw new Error(`unknown option ${flag}`);
    }
  }
  if (!out.dir) throw new Error('--dir is required');
  if (!(out.port > 0)) throw new Error('--port is required: stored packuments name its origin');
  if (!['record', 'replay', 'repair'].includes(out.mode)) throw new Error('unknown mirror mode');
  return out;
}

const opts = parseArgs(process.argv.slice(2));
const entriesDir = join(opts.dir, 'entries');
mkdirSync(entriesDir, { recursive: true });
// Stored packuments point their tarball URLs at the origin they were recorded on, so a mirror
// only replays on that port.
const origin = `http://127.0.0.1:${opts.port}`;
const originFile = join(opts.dir, 'origin');
if (existsSync(originFile)) {
  const recorded = readFileSync(originFile, 'utf8').trim();
  if (recorded !== origin) {
    throw new Error(`mirror in ${opts.dir} was recorded for ${recorded}, not ${origin}`);
  }
} else {
  writeFileSync(originFile, `${origin}\n`);
}
const missLog = join(opts.dir, 'misses.log');
// Every request, so a run that bypassed the mirror shows up as missing lines.
const accessLog = join(opts.dir, 'access.log');

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// One token bucket for every response body: bytes leave at most at --bandwidth-mbit in total.
const bytesPerMs = opts.bandwidthMbit > 0 ? (opts.bandwidthMbit * 1e6) / 8 / 1000 : 0;
let bucketFreeAt = 0;
function reserve(bytes) {
  const now = performance.now();
  const start = Math.max(now, bucketFreeAt);
  bucketFreeAt = start + bytes / bytesPerMs;
  return bucketFreeAt - now;
}

// `line` is the response's timeline line, if one is being recorded: it gets `sent` when the first
// body chunk leaves, after the bandwidth wait.
async function sendThrottled(res, body, line) {
  const chunk = 16 * 1024;
  for (let off = 0; off < body.length; off += chunk) {
    const part = body.subarray(off, off + chunk);
    if (bytesPerMs > 0) {
      const wait = reserve(part.length);
      if (wait > 1) await sleep(wait);
    }
    if (line && off === 0) line.sent = epochNow();
    if (!res.write(part)) await new Promise((resolve) => res.once('drain', resolve));
  }
  res.end();
}

// Abbreviated ("corgi") and full packuments are different documents at the same URL.
function acceptKind(req, path) {
  if (path.includes('/-/')) return 'tarball';
  const accept = req.headers.accept || '';
  return accept.includes('application/vnd.npm.install-v1+json') ? 'corgi' : 'full';
}

function entryPath(kind, path) {
  const key = createHash('sha256').update(`${kind}\n${path}`).digest('hex');
  return join(entriesDir, key.slice(0, 2), key);
}

function load(file) {
  if (!existsSync(`${file}.json`)) return null;
  const meta = JSON.parse(readFileSync(`${file}.json`, 'utf8'));
  return { meta, body: readFileSync(file) };
}

function store(file, meta, body) {
  mkdirSync(join(file, '..'), { recursive: true });
  const tmp = `${file}.tmp-${process.pid}-${Math.random().toString(36).slice(2)}`;
  writeFileSync(tmp, body);
  renameSync(tmp, file);
  writeFileSync(`${tmp}.json`, JSON.stringify(meta));
  renameSync(`${tmp}.json`, `${file}.json`);
}

const KEEP_HEADERS = ['content-type', 'cache-control', 'etag', 'last-modified'];
const inflight = new Map();
const seenSockets = new WeakSet();

// The timeline being recorded, or null (see the header).
let timeline = null;
const socketIds = new WeakMap();
let nextSocketId = 1;
// Wall-clock time, like the probe's and the hook's `Date.now()` stamps it is compared with.
// `performance.timeOrigin + performance.now()` follows the monotonic clock, which drifts from
// the wall clock over a long-lived mirror (about 0.2 s on macOS runners).
const epochNow = () => Date.now();

function socketId(socket) {
  let id = socketIds.get(socket);
  if (id === undefined) {
    id = nextSocketId++;
    socketIds.set(socket, id);
  }
  return id;
}

// Answers a timeline control request; false for any other path.
function timelineControl(path, res) {
  if (path === '/-/bench/timeline/start') {
    timeline = [];
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('recording\n');
    return true;
  }
  if (path === '/-/bench/timeline/stop') {
    const lines = (timeline || []).map((line) => `${JSON.stringify(line)}\n`).join('');
    timeline = null;
    res.writeHead(200, { 'content-type': 'application/x-ndjson' });
    res.end(lines);
    return true;
  }
  return false;
}

// Adds a response to the timeline once its last byte has left, and returns its line (null when
// nothing is being recorded). `sent` stays absent for a response without a body.
function recordResponse(req, res, kind, status, arrived) {
  if (!timeline) return null;
  const recording = timeline;
  const line = { kind, status, bytes: 0, socket: socketId(req.socket), arrived };
  res.once('finish', () => {
    line.done = epochNow();
    recording.push(line);
  });
  return line;
}

async function record(kind, path, file) {
  const headers = { 'accept-encoding': 'gzip', 'user-agent': 'npm-reflink-bench-registry' };
  if (kind === 'corgi') {
    headers.accept = 'application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8, */*';
  } else if (kind === 'full') {
    headers.accept = 'application/json';
  }
  const res = await fetch(`${opts.upstream}${path}`, { headers, redirect: 'follow' });
  const raw = Buffer.from(await res.arrayBuffer());
  // fetch decodes gzip, so `raw` is the plain body.
  const meta = { status: res.status, headers: {} };
  for (const h of KEEP_HEADERS) {
    const v = res.headers.get(h);
    if (v) meta.headers[h] = v;
  }
  let body = raw;
  if (kind !== 'tarball' && res.status === 200) {
    // Point tarball URLs at this mirror. Clients replace the host of `resolved` URLs in
    // lockfiles themselves (npm's `replace-registry-host`), but packuments are used as served.
    body = Buffer.from(raw.toString('utf8').split(`${opts.upstream}/`).join(`${origin}/`));
  }
  if (kind !== 'tarball') {
    body = gzipSync(body);
    meta.headers['content-encoding'] = 'gzip';
  }
  if (res.status === 200 || res.status === 404) store(file, meta, body);
  return { meta, body };
}

function mirrorPath(url) {
  // Scoped names arrive as `@scope%2fname` or `@scope/name`; store both under one key.
  return decodeURIComponent(url.pathname).replace(/^\/(@[^/]+)\//, '/$1%2f');
}

// One-shot CI repair between runs. Only a tarball pinned by a recorded
// packument is eligible. Never refresh metadata or follow a URL from the log.
async function repair(line) {
  const match = /^GET tarball (\/(?:@[^/]+%2f)?[^/]+)\/-\/[^/]+\.tgz$/.exec(line);
  if (!match) throw new Error(`Cannot repair mirror miss: ${line}`);
  const path = line.slice('GET tarball '.length);
  const file = entryPath('tarball', path);
  if (load(file)) return;
  let integrity, tarballPath;
  for (const kind of ['full', 'corgi']) {
    const entry = load(entryPath(kind, match[1]));
    if (entry?.meta.status !== 200) continue;
    const doc = JSON.parse(gunzipSync(entry.body));
    for (const { dist } of Object.values(doc.versions || {})) {
      if (!dist?.tarball?.startsWith(origin + '/') || !dist.integrity?.startsWith('sha512-')) continue;
      const url = new URL(dist.tarball);
      if (url.origin !== origin || url.search || url.hash || mirrorPath(url) !== path) continue;
      // Use the recorded spelling upstream. Only the mirror key encodes the scope separator.
      tarballPath = url.pathname;
      if (integrity && integrity !== dist.integrity) throw new Error(`Conflicting integrity for ${path}`);
      integrity = dist.integrity;
    }
  }
  if (!integrity) throw new Error(`No recorded SHA-512 for ${path}`);
  const res = await fetch(opts.upstream + tarballPath, { redirect: 'error', signal: AbortSignal.timeout(30000) });
  if (res.status !== 200) throw new Error(`HTTP ${res.status} for ${path}`);
  const body = Buffer.from(await res.arrayBuffer());
  if ('sha512-' + createHash('sha512').update(body).digest('base64') !== integrity) {
    throw new Error(`Integrity mismatch for ${path}`);
  }
  const headers = {};
  for (const h of KEEP_HEADERS) {
    if (res.headers.has(h)) headers[h] = res.headers.get(h);
  }
  store(file, { status: 200, headers }, body);
  console.log(`Restored ${path} from recorded integrity`);
}

const server = createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://localhost');
    const path = mirrorPath(url);
    if (timelineControl(path, res)) return;
    const arrived = epochNow();
    const kind = acceptKind(req, path);
    appendFileSync(accessLog, `${req.method} ${kind} ${path}\n`);
    const file = entryPath(kind, path);
    if (opts.rttMs > 0) {
      // One round trip for the request, and one more for the handshake on a new connection.
      const fresh = !seenSockets.has(req.socket);
      seenSockets.add(req.socket);
      await sleep(fresh ? 2 * opts.rttMs : opts.rttMs);
    }

    let entry = load(file);
    if (!entry && opts.mode === 'record') {
      const key = `${kind}\n${path}`;
      if (!inflight.has(key)) {
        inflight.set(key, record(kind, path, file).finally(() => inflight.delete(key)));
      }
      entry = await inflight.get(key);
    }
    if (!entry) {
      appendFileSync(missLog, `${req.method} ${kind} ${path}\n`);
      recordResponse(req, res, kind, 404, arrived);
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end('{"error":"not in bench mirror"}');
      return;
    }

    const { meta, body } = entry;
    const etag = meta.headers.etag;
    if (etag && req.headers['if-none-match'] === etag) {
      recordResponse(req, res, kind, 304, arrived);
      res.writeHead(304, { etag, 'cache-control': meta.headers['cache-control'] || '' });
      res.end();
      return;
    }
    let out = body;
    const headers = { ...meta.headers };
    if (headers['content-encoding'] === 'gzip' && !/\bgzip\b/.test(req.headers['accept-encoding'] || '')) {
      out = gunzipSync(body);
      delete headers['content-encoding'];
    }
    headers['content-length'] = String(out.length);
    const line = recordResponse(req, res, kind, meta.status, arrived);
    if (line && req.method !== 'HEAD') line.bytes = out.length;
    res.writeHead(meta.status, headers);
    if (req.method === 'HEAD') {
      res.end();
      return;
    }
    await sendThrottled(res, out, line);
  } catch (err) {
    if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' });
    res.end(String(err && err.message));
  }
});

if (opts.mode === 'repair') {
  let input = '';
  for await (const chunk of process.stdin.setEncoding('utf8')) input += chunk;
  const lines = new Set(input.trimEnd().split('\n'));
  for (const line of lines) await repair(line);
} else {
  server.keepAliveTimeout = 60_000;

  server.listen(opts.port, '127.0.0.1', () => {
    process.stdout.write(`ready ${server.address().port}\n`);
  });
  for (const sig of ['SIGINT', 'SIGTERM']) {
    process.on(sig, () => server.close(() => process.exit(0)));
  }
}
