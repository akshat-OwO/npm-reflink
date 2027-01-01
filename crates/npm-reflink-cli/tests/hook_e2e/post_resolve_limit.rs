use super::*;

const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { runPostResolve } = require(process.argv[1]);

const TIMEOUT = 300;
const KEYS = '{"nodes":{}}';

const run = async ({ replyAfter, answers }) => {
  const child = new EventEmitter();
  child.stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.kill = () => child.emit('close', null, 'SIGTERM');
  const print = (line) => child.stdout.emit('data', `${JSON.stringify(line)}\n`);
  const written = [];
  const receive = (text) => {
    written.push(text);
    if (text === `${KEYS}\n` && answers) {
      print({ notice: 'publishing' });
    }
  };
  child.stdin = Object.assign(new EventEmitter(), {
    write: receive,
    end(text) {
      if (text) {
        receive(text);
        print({ status: 'done' });
        child.emit('close', 0, null);
      } else {
        child.emit('close', 1, null);
      }
    },
    destroy() {},
  });
  const git = {
    asks: (question) => question.status === 'git_probe',
    reply: () =>
      new Promise((resolve) => setTimeout(resolve, replyAfter, { keys: JSON.parse(KEYS) })),
  };
  const x = {
    postResolve: { args: ['fast-path'], timeout: TIMEOUT, cwd: '/p' },
    spawn: (bin, args) => {
      assert.ok(args.includes('--git-session'));
      setImmediate(print, { status: 'git_probe' });
      return child;
    },
    bin: 'npm-reflink',
    path: require('node:path'),
    fs: require('node:fs'),
    resolvePrefetched: new Set(),
  };
  return { answer: await runPostResolve(x, {}, 'lock', null, git), written };
};

const download = async (finishAfter) => {
  const child = new EventEmitter();
  child.stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.kill = () => child.emit('close', null, 'SIGTERM');
  const print = (line) => child.stdout.emit('data', `${JSON.stringify(line)}\n`);
  child.stdin = Object.assign(new EventEmitter(), {
    write(text) {
      if (text === '{"fetched":true}\n') {
        print({ notice: 'publishing' });
      }
    },
    end(text) {
      if (text) {
        print({ status: 'done' });
      }
      child.emit('close', text ? 0 : 1, null);
    },
    destroy() {},
  });
  const x = {
    postResolve: { args: ['fast-path'], timeout: TIMEOUT, cwd: '/p' },
    spawn: () => {
      setImmediate(print, { status: 'prefetch', earlyStaging: true, prefetch: [] });
      return child;
    },
    path: require('node:path'),
    fs: require('node:fs'),
  };
  const downloads = {
    follows: () => true,
    count: () => 1,
    start: () => null,
    stored: () => new Promise((resolve) => setTimeout(resolve, finishAfter, null)),
  };
  return runPostResolve(x, {}, 'lock', downloads);
};

process.exitCode = 1;
(async () => {
  assert.deepEqual(await download(TIMEOUT * 2), { result: { status: 'done' } }, 'a download');

  const slow = await run({ replyAfter: TIMEOUT * 2, answers: true });
  assert.deepEqual(slow.answer, { result: { status: 'done' } }, 'a slow host');
  assert.equal(slow.written.at(-1), '{"publish":true}\n', 'a slow host');

  const stuck = await run({ replyAfter: 0, answers: false });
  assert.match(stuck.answer.error, /timed out/, 'a run that hangs after the reply');
  process.exitCode = 0;
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

const LEFT_TO_NPM: &str = r#"
const assert = require('node:assert/strict');
const { postResolveDownloads } = require(process.argv[1]);

const HOST = 'https://registry.example.test';
const request = (name, fields) => ({
  name,
  location: `node_modules/${name}`,
  resolved: `${HOST}/${name}.tgz`,
  integrity: `sha512-${Buffer.alloc(64, name).toString('base64')}`,
  ...fields,
});
const onlySha1 = request('only-sha1', { integrity: 'sha1-AAAA', cacheOnly: true });

const leave = async (requests, failed) => {
  const started = [];
  const release = [];
  const stream = (spec) => {
    const name = spec.split('@')[0];
    started.push(name);
    return new Promise((resolve, reject) => {
      if (name.startsWith('broken')) {
        reject(new Error('404'));
      } else {
        release.push(resolve);
      }
    });
  };
  const x = {
    resolveInflight: new Map(),
    resolvePrefetched: new Set(),
    ensureClient: () => ({}),
    pacote: { tarball: { stream } },
    getFetcher: (spec) => ({ tarballStream: () => stream(spec) }),
  };
  const downloads = postResolveDownloads(x, { options: { maxSockets: 1 } }, new Map(), true);
  assert.equal(downloads.start(requests), null);
  assert.equal(await downloads.stored([failed]), `${failed.location} failed to download`);
  let left = false;
  const leaving = downloads.leaveToNpm().then(() => {
    left = true;
  });
  await new Promise((resolve) => setTimeout(resolve, 50));
  return { started, release, leaving, left: () => left };
};

process.exitCode = 1;
(async () => {
  const broken = request('broken');
  const held = ['held-a', 'held-b'].map((name) => request(name));
  const queued = await leave([broken, ...held, onlySha1], broken);
  assert.ok(queued.left(), 'npm waits for a download that never started');
  assert.deepEqual(queued.started, ['broken', 'held-a', 'held-b']);

  const alsoBroken = request('broken-too');
  const running = await leave([onlySha1, alsoBroken], alsoBroken);
  assert.ok(!running.left(), 'npm would request a tarball that is still downloading');
  running.release.forEach((finish) => finish());
  await running.leaving;
  process.exitCode = 0;
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

const UNPACKED_EARLY: &str = r#"
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { postResolveDownloads } = require(process.argv[1]);

const SHA512 = `sha512-${Buffer.alloc(64, 1).toString('base64')}`;
const SHA1 = `sha1-${Buffer.alloc(20, 1).toString('base64')}`;
const verified = { bare: SHA512, old: SHA1, slow: SHA512 };
const logged = [];
process.env.NPM_REFLINK_DEBUG = '1';
process.stderr.write = (text) => logged.push(String(text));
const requests = Object.keys(verified).map((name) => ({
  name,
  location: `node_modules/${name}`,
  resolved: `https://registry.example.test/${name}.tgz?token=sample`,
  cacheOnly: true,
}));
const turn = () => new Promise((resolve) => setTimeout(resolve, 20));

const start = (answer) => {
  const asked = [];
  let finishSlow;
  const getFetcher = (spec) => ({
    integrity: null,
    async tarballStream(handler) {
      const name = spec.split('@')[0];
      if (name === 'slow') {
        await new Promise((resolve) => {
          finishSlow = resolve;
        });
      }
      const tarball = Object.assign(new EventEmitter(), { resume() {} });
      const handled = handler(tarball);
      this.integrity = verified[name];
      tarball.emit('end');
      return handled;
    },
  });
  const request = (msg) => {
    asked.push(msg);
    return answer();
  };
  const x = {
    resolveInflight: new Map(),
    resolvePrefetched: new Set(),
    ensureClient: () => ({ request }),
    getFetcher,
  };
  const downloads = postResolveDownloads(x, { options: {} }, new Map(), true);
  assert.equal(downloads.start(requests), null);
  return { asked, downloads, finishSlow: () => finishSlow() };
};

process.exitCode = 1;
(async () => {
  const early = [
    { op: 'ingest-cached', integrity: SHA512 },
    { op: 'bridge', integrity: SHA1 },
  ];
  const failing = start(async () => null);
  await turn();
  assert.deepEqual(failing.asked, early, 'nothing is unpacked before the last download');
  failing.finishSlow();
  assert.equal(await failing.downloads.stored(requests), null, 'a failed unpack fails a download');
  for (const { location } of requests) {
    assert.ok(logged.join('').includes(`${location} not unpacked yet`), logged.join(''));
  }

  const stuck = start(() => new Promise(() => {}));
  await turn();
  const leaving = stuck.downloads.leaveToNpm();
  stuck.finishSlow();
  await leaving;
  assert.deepEqual(stuck.asked, early, 'a tarball left to npm is unpacked');
  assert.ok(!logged.join('').includes('sample'), `a URL is logged: ${logged.join('')}`);
  process.exitCode = 0;
})().catch((err) => {
  console.log(err);
  process.exit(1);
});
"#;

const HELD_PACKUMENT: &str = r#"
const assert = require('node:assert/strict');
const { askOncePerPackument, expectPackuments } = require(process.argv[1]);

const URL = 'https://registry.example.test/pkg';
let asked = [];
class RegistryFetcher {
  constructor(spec, opts) {
    this.spec = { type: 'version', fetchSpec: spec.split('@')[1] };
    this.packumentUrl = URL;
    this.fullMetadata = Boolean(opts.fullMetadata);
  }
  async packument() {
    const form = this.fullMetadata ? 'full' : 'short';
    asked.push(form);
    this.fullMetadata = true;
    return { form, versions: { '1.0.0': {} } };
  }
}
const form = async (opts) => (await new RegistryFetcher('pkg@1.0.0', opts).packument()).form;

process.exitCode = 1;
(async () => {
  const getFetcher = (spec, opts) => new RegistryFetcher(spec, opts);
  const ctx = { pacote: { RegistryFetcher }, getFetcher, opts: {} };
  const req = { name: 'pkg', spec: 'pkg@1.0.0', packument: URL };
  expectPackuments(ctx, {}, [req]);
  await askOncePerPackument(ctx, req);
  assert.deepEqual(asked, ['short']);
  assert.equal(await form({}), 'short');
  assert.deepEqual(asked, ['short'], 'the held packument was requested again');
  assert.equal(await form({ fullMetadata: true }), 'full');
  assert.deepEqual(asked, ['short', 'full']);
  process.exitCode = 0;
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

#[cfg(test)]
fn run_script(script: &str) {
    let out = Command::new("node")
        .args(["-e", script])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}

#[test]
fn waiting_for_the_network_does_not_use_up_the_time_limit() {
    run_script(SCRIPT);
}

#[test]
fn an_install_left_to_npm_waits_only_for_downloads_that_started() {
    run_script(LEFT_TO_NPM);
}

#[test]
fn a_tarball_without_a_sha512_is_unpacked_while_others_still_download() {
    run_script(UNPACKED_EARLY);
}

#[test]
fn a_held_packument_never_answers_a_request_for_full_metadata() {
    run_script(HELD_PACKUMENT);
}
