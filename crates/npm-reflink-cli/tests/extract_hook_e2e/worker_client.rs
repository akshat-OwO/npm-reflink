use super::*;

#[cfg(test)]
const WORKER_CLIENT_SCRIPT: &str = r#"
const childProcess = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { createWorkerClient } = require(process.argv[1]);
const scenario = process.argv[2];
// Answers each request after its `delay` ms; `die` exits instead. A request with `wait: true`
// stays held until a `release` request arrives, then answers after `release`'s `delay` ms.
const FAKE = `
process.stdout.on('error', () => {});
let buf = '';
const held = [];
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\\n')) !== -1) {
    const req = JSON.parse(buf.slice(0, i));
    buf = buf.slice(i + 1);
    if (req.wait) {
      held.push(req);
      continue;
    }
    if (req.op === 'release') {
      const toSend = held.splice(0, held.length);
      setTimeout(() => {
        for (const h of toSend) {
          process.stdout.write(JSON.stringify({ id: h.id, ok: true, op: h.op }) + '\\n');
        }
        process.stdout.write(JSON.stringify({ id: req.id, ok: true, op: req.op }) + '\\n');
      }, req.delay);
      continue;
    }
    setTimeout(() => {
      if (req.op === 'die') process.exit(1);
      const { id, op, checksEntries } = req;
      process.stdout.write(JSON.stringify({ id, ok: true, op, checksEntries }) + '\\n');
    }, req.delay);
  }
});
`;
const spawn = (_bin, _args, opts) => childProcess.spawn(process.execPath, ['-e', FAKE], opts);
const client = createWorkerClient({ spawn, fs, path, bin: 'unused', cacheDir: null });
const log = (line) => process.stdout.write(`${line}\n`);
const ok = (res) => (res ? res.op : 'null');
const bg = { background: true };

(async () => {
  // An answered request leaves the worker idle and unref'd before each scenario.
  log(`warm ${ok(await client.request({ op: 'extract', delay: 0 }))}`);
  switch (scenario) {
    case 'foreground': {
      // `git-ingest` once counted as background by its name, even when awaited.
      log(`answered ${ok(await client.request({ op: 'git-ingest', delay: 30 }))}`);
      break;
    }
    case 'background': {
      client.request({ op: 'bridge', delay: 500 }, bg).then((res) => log(`answered ${ok(res)}`));
      log('started');
      break;
    }
    case 'hold-in-flight': {
      const started = [30, 60, 90].map((delay) => client.request({ op: 'bridge', delay }, bg));
      const all = await client.hold(() => Promise.all(started));
      log(`held ${all.map(ok).join(',')}`);
      break;
    }
    case 'hold-new': {
      const res = await client.hold(() => client.request({ op: 'bridge', delay: 30 }, bg));
      log(`held ${ok(res)}`);
      break;
    }
    case 'hold-released': {
      try {
        await client.hold(async () => {
          await client.request({ op: 'bridge', delay: 30 }, bg);
          throw new Error('work failed');
        });
      } catch (err) {
        log(`rejected ${err.message}`);
      }
      // The hold is over, so this request must not keep the process alive.
      client.request({ op: 'bridge', delay: 500 }, bg).then((res) => log(`answered ${ok(res)}`));
      break;
    }
    case 'hold-worker-dies': {
      const watchdog = setTimeout(() => {
        log('hung');
        process.exit(2);
      }, 10_000);
      const all = await client.hold(() =>
        Promise.all([
          client.request({ op: 'die', delay: 30 }, bg),
          client.request({ op: 'bridge', delay: 1000 }, bg),
        ]),
      );
      clearTimeout(watchdog);
      log(`held ${all.map(ok).join(',')}`);
      break;
    }
    case 'foreground-behind-background': {
      // Queue background work first (a slow request that must not keep the process alive after
      // the foreground request settles, plus a fast one that finishes in its own chunk), then a
      // held foreground request behind them. Only after the parent observes the fast background
      // reply does it send a background `release` so the worker answers the foreground request
      // later: this guarantees `onData` checks liveness between replies and exits once the
      // foreground request resolves without waiting for the slow background reply.
      client.request({ op: 'bridge', delay: 5000 }, bg).then((res) => log(`slow ${ok(res)}`));
      const fastBg = client.request({ op: 'bridge', delay: 20 }, bg);
      const fg = client.request({ op: 'extract', wait: true });
      await fastBg;
      client.request({ op: 'release', delay: 30 }, bg);
      log(`answered ${ok(await fg)}`);
      break;
    }
    case 'foreground-worker-dies': {
      const watchdog = setTimeout(() => {
        log('hung');
        process.exit(2);
      }, 10_000);
      const all = await Promise.all([
        client.request({ op: 'die', delay: 30 }),
        client.request({ op: 'git-ingest', delay: 1000 }),
      ]);
      clearTimeout(watchdog);
      log(`settled ${all.map(ok).join(',')}`);
      break;
    }
    case 'starts-entry-check': {
      const starts = [client.startsEntryCheck()];
      await client.request({ op: 'extract', delay: 0, checksEntries: true });
      starts.push(client.startsEntryCheck());
      await client.request({ op: 'die', delay: 0 });
      starts.push(client.startsEntryCheck());
      log(`starts ${starts.join(',')}`);
      break;
    }
    default:
      throw new Error(`unknown scenario ${scenario}`);
  }
})();
"#;

#[test]
fn worker_client_keeps_npm_alive_only_while_a_request_is_awaited() {
    if !assert_npm_available() {
        return;
    }
    let hook = hook_bundle_path();
    let cases: &[(&str, &[&str])] = &[
        ("foreground", &["warm extract", "answered git-ingest"]),
        ("background", &["warm extract", "started"]),
        (
            "hold-in-flight",
            &["warm extract", "held bridge,bridge,bridge"],
        ),
        ("hold-new", &["warm extract", "held bridge"]),
        ("hold-released", &["warm extract", "rejected work failed"]),
        ("hold-worker-dies", &["warm extract", "held null,null"]),
        (
            "foreground-behind-background",
            &["warm extract", "answered extract"],
        ),
        (
            "foreground-worker-dies",
            &["warm extract", "settled null,null"],
        ),
        (
            "starts-entry-check",
            &["warm extract", "starts false,true,false"],
        ),
    ];
    for (scenario, want) in cases {
        let out = std::process::Command::new("node")
            .args(["-e", WORKER_CLIENT_SCRIPT, hook, scenario])
            .env_remove("NODE_OPTIONS")
            .env_remove("NPM_REFLINK_DEBUG")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{scenario}: exited with {}\nstdout:\n{stdout}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout.lines().collect::<Vec<_>>(), *want, "{scenario}");
    }
}
