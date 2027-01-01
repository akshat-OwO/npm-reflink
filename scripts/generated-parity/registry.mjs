// A local npm registry for the packages of one generated case. It has no upstream: what the case
// doesn't define is a 404.
//
// Packuments name tarballs on this server, or with `publicTarballs` on registry.npmjs.org, as behind a
// mirror of it. npm then asks the configured registry anyway (`replace-registry-host`).

import { createHash } from 'node:crypto';
import http from 'node:http';

const PUBLIC_REGISTRY = 'https://registry.npmjs.org';
// What the registry leaves out of a packument when npm asks for the abbreviated one.
const FULL_ONLY = ['description', 'scripts'];
// As registry.npmjs.org.
const CACHE_CONTROL = 'public, max-age=300';
const INSTALL_SCRIPTS = ['preinstall', 'install', 'postinstall'];

function octal(value, width) {
  return `${value.toString(8).padStart(width - 1, '0')}\0`;
}

function tarEntry(name, content, mode) {
  if (Buffer.byteLength(name) > 100) throw new Error(`tar path '${name}' is too long`);
  const header = Buffer.alloc(512);
  header.write(name, 0);
  header.write(octal(mode, 8), 100);
  header.write(octal(0, 8), 108);
  header.write(octal(0, 8), 116);
  header.write(octal(content.length, 12), 124);
  header.write(octal(499162500, 12), 136);
  header.write('        ', 148);
  header.write('0', 156);
  header.write('ustar\0' + '00', 257);
  header.write(`${octal(header.reduce((sum, byte) => sum + byte, 0), 7)} `, 148);
  return Buffer.concat([header, content, Buffer.alloc((512 - (content.length % 512)) % 512)]);
}

function crc32(bytes) {
  let crc = ~0;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
  }
  return ~crc >>> 0;
}

/** gzip without compression: zlib's output, and so the integrity, differs between Node versions. */
function gzip(bytes) {
  const parts = [Buffer.from([0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255])];
  for (let at = 0; at < bytes.length; at += 65_535) {
    const block = bytes.subarray(at, at + 65_535);
    const head = Buffer.alloc(5);
    head[0] = at + block.length === bytes.length ? 1 : 0;
    head.writeUInt16LE(block.length, 1);
    head.writeUInt16LE(~block.length & 0xffff, 3);
    parts.push(head, block);
  }
  const tail = Buffer.alloc(8);
  tail.writeUInt32LE(crc32(bytes), 0);
  tail.writeUInt32LE(bytes.length, 4);
  return Buffer.concat([...parts, tail]);
}

/** Splits a case's package version into its package.json and the parts only the tarball shows. */
function manifestOf(name, version, definition) {
  const {
    $bindingGyp = false, $bundled = {}, $markBundled = false,
    $binMode = 0o755, $stale = false, $omitBins = false, $files = [], ...fields
  } = definition;
  return {
    manifest: { name, version, ...fields },
    bindingGyp: $bindingGyp, bundled: $bundled, markBundled: $markBundled,
    binMode: $binMode, stale: $stale, omitBins: $omitBins, extraFiles: $files,
  };
}

const manifestText = (manifest) => `${JSON.stringify(manifest, null, 2)}\n`;

/** The published version of `name` whose `package.json` has this SHA-256, with what it says. */
export function publishedManifest(packages, name, sha256) {
  return Object.entries(packages[name] ?? {})
    .map(([version, definition]) => manifestOf(name, version, definition).manifest)
    .find((manifest) => createHash('sha256').update(manifestText(manifest)).digest('hex') === sha256);
}

function addFiles(files, folder, packages, name, version, marked = false) {
  const { manifest, bindingGyp, bundled, binMode, markBundled, omitBins, extraFiles } =
    manifestOf(name, version, packages[name][version]);
  if (bindingGyp) files.push([`${folder}/binding.gyp`, '{}\n', 0o644]);
  if (marked) manifest.license = 'MIT';
  files.push([`${folder}/package.json`, manifestText(manifest), 0o644]);
  files.push([`${folder}/index.js`, `module.exports = '${name}@${version}${marked ? ' bundled' : ''}';\n`, 0o644]);
  if (!omitBins) {
    const bins = typeof manifest.bin === 'string' ? [manifest.bin] : Object.values(manifest.bin ?? {});
    for (const bin of new Set(bins)) {
      const content = `#!/usr/bin/env node\nconsole.log('${name}@${version} ${bin}');\n`;
      files.push([`${folder}/${bin}`, content, binMode]);
    }
  }
  for (const file of extraFiles) {
    files.push([`${folder}/${file}`, `#!/usr/bin/env node\nconsole.log('${name}@${version} ${file}');\n`, 0o644]);
  }
  // `$bundled` is flat: it already lists what the bundled packages need.
  if (folder !== 'package') return;
  for (const [child, childVersion] of Object.entries(bundled)) {
    if (packages[child]?.[childVersion]) {
      addFiles(files, `${folder}/node_modules/${child}`, packages, child, childVersion, markBundled);
    }
  }
}

export function tarball(packages, name, version) {
  const files = [];
  addFiles(files, 'package', packages, name, version);
  const entries = files.map(([file, content, mode]) => tarEntry(file, Buffer.from(content), mode));
  return gzip(Buffer.concat([...entries, Buffer.alloc(1024)]));
}

function compareVersions(a, b) {
  const parts = (version) => version.split(/[.-]/).map(Number);
  const [left, right] = [parts(a), parts(b)];
  for (let i = 0; i < 3; i += 1) if (left[i] !== right[i]) return left[i] - right[i];
  return a.includes('-') === b.includes('-') ? 0 : a.includes('-') ? -1 : 1;
}

function packument(packages, name, { full, base, tarballs }) {
  const versions = {};
  for (const version of Object.keys(packages[name]).sort(compareVersions)) {
    const { manifest } = manifestOf(name, version, packages[name][version]);
    const bytes = tarball(packages, name, version);
    const file = `/${name}/-/${name.split('/').at(-1)}-${version}.tgz`;
    tarballs.set(file, bytes);
    const digest = (algorithm, encoding) => createHash(algorithm).update(bytes).digest(encoding);
    const entry = {
      ...manifest,
      // The registry stores a string `bin` as an object.
      ...(typeof manifest.bin === 'string' && {
        bin: { [name.split('/').at(-1)]: manifest.bin },
      }),
      dist: {
        integrity: `sha512-${digest('sha512', 'base64')}`,
        shasum: digest('sha1', 'hex'),
        tarball: `${base}${file}`,
      },
    };
    if (!full) {
      if (INSTALL_SCRIPTS.some((script) => manifest.scripts?.[script])) entry.hasInstallScript = true;
      for (const field of FULL_ONLY) delete entry[field];
    }
    versions[version] = entry;
  }
  const all = Object.keys(versions);
  const latest = all.filter((version) => !version.includes('-')).at(-1) ?? all.at(-1);
  const document = { name, 'dist-tags': { latest }, versions };
  if (full) {
    const times = all.map((version, i) => [version, new Date(Date.UTC(2020, 0, 10 + i)).toISOString()]);
    document.time = { created: times[0][1], modified: times.at(-1)[1], ...Object.fromEntries(times) };
  } else {
    document.modified = '2020-02-01T00:00:00.000Z';
  }
  return Buffer.from(JSON.stringify(document));
}

/** The responses for a case's packages, by request path. `base` is where its tarballs are. */
export function routesOf(packages, base, unpublished = []) {
  const documents = new Map();
  const tarballs = new Map();
  for (const name of Object.keys(packages)) {
    if (unpublished.includes(name) || Object.keys(packages[name]).length === 0) continue;
    documents.set(`/${name}`, {
      // npm asks the registry about such a packument in every install.
      stale: Object.entries(packages[name]).some(([version, definition]) => manifestOf(name, version, definition).stale),
      full: packument(packages, name, { full: true, base, tarballs }),
      abbreviated: packument(packages, name, { full: false, base, tarballs }),
    });
  }
  return { documents, tarballs };
}

export class Registry {
  #routes = routesOf({}, '');
  #cacheControl = CACHE_CONTROL;
  #server = http.createServer((request, response) => this.#answer(request, response));

  async start() {
    this.#server.keepAliveTimeout = 1000;
    await new Promise((resolve) => this.#server.listen(0, '127.0.0.1', resolve));
    this.url = `http://127.0.0.1:${this.#server.address().port}/`;
    return this;
  }

  serve({ packages, publicTarballs, unpublished, cacheControl = CACHE_CONTROL }) {
    this.#cacheControl = cacheControl;
    this.#routes = routesOf(packages, publicTarballs ? PUBLIC_REGISTRY : this.url.replace(/\/$/, ''), unpublished);
  }

  stop() {
    this.#server.closeAllConnections();
    return new Promise((resolve) => this.#server.close(resolve));
  }

  #answer(request, response) {
    const send = (status, type, body, headers = {}) => {
      response.writeHead(status, { 'content-type': type, 'content-length': body.length, ...headers });
      response.end(request.method === 'HEAD' ? undefined : body);
    };
    const route = decodeURIComponent(new URL(request.url, this.url).pathname);
    request.resume();
    if (request.method === 'POST') {
      // npm's audit. No generated package has an advisory.
      return send(200, 'application/json', Buffer.from('{}'));
    }
    const bytes = this.#routes.tarballs.get(route);
    if (bytes) return send(200, 'application/octet-stream', bytes);
    const document = this.#routes.documents.get(route);
    if (!document) return send(404, 'application/json', Buffer.from('{"error":"Not found"}'));
    const abbreviated = (request.headers.accept ?? '').includes('application/vnd.npm.install-v1+json');
    const body = abbreviated ? document.abbreviated : document.full;
    const etag = `"${createHash('sha1').update(body).digest('hex')}"`;
    const headers = { etag, 'cache-control': document.stale ? 'public, max-age=0' : this.#cacheControl, vary: 'accept' };
    if (request.headers['if-none-match'] === etag) return send(304, 'application/json', Buffer.alloc(0), headers);
    const type = abbreviated ? 'application/vnd.npm.install-v1+json' : 'application/json';
    return send(200, type, body, headers);
  }
}
