//! Extract Hook end-to-end tests: real npm with `hook.cjs`, a local packument registry, and an
//! isolated Package Store.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::*;
use serde_json::{Value, json};

#[cfg(test)]
struct FixturePkg {
    name: &'static str,
    version: &'static str,
    manifest: Value,
    /// Fields that differ in the registry's version metadata (for example, a `bin` map the
    /// registry expanded from `directories.bin` at publish time).
    registry_overrides: Value,
    files: Vec<(&'static str, &'static [u8], u32)>,
}

#[cfg(test)]
fn fixture_packages() -> Vec<FixturePkg> {
    vec![
        FixturePkg {
            name: "fresh-dep",
            version: "1.0.0",
            manifest: json!({"bin": {"fresh-dep": "bin/cli.js"}}),
            // Not executable in the tarball: npm's `bin-links` `chmod`s it after extraction.
            registry_overrides: json!({}),
            files: vec![
                ("index.js", b"module.exports = 'dep';\n", 0o644),
                (
                    "bin/cli.js",
                    b"#!/usr/bin/env node\nconsole.log('dep');\n",
                    0o644,
                ),
            ],
        },
        FixturePkg {
            name: "fresh-pkg",
            version: "1.0.0",
            manifest: json!({"dependencies": {"fresh-dep": "^1.0.0"}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'v1.0';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-pkg",
            version: "1.1.0",
            manifest: json!({"dependencies": {"fresh-dep": "^1.0.0"}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'v1.1';\n", 0o644)],
        },
        FixturePkg {
            name: "@fresh/scoped",
            version: "1.0.0",
            manifest: json!({}),
            registry_overrides: json!({}),
            files: vec![("lib/index.js", b"module.exports = 'scoped';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-scripted",
            version: "1.0.0",
            manifest: json!({"scripts": {"postinstall": "node -e \"require('fs').writeFileSync('built.txt', 'ok')\""}}),
            registry_overrides: json!({}),
            files: vec![("index.js", b"module.exports = 'scripted';\n", 0o644)],
        },
        FixturePkg {
            name: "fresh-arraybin",
            version: "1.0.0",
            // npm normalizes array-form bins to `{ basename: target }` and `chmod`s the target.
            manifest: json!({"bin": ["./bin/array-cli.js"]}),
            registry_overrides: json!({}),
            files: vec![(
                "bin/array-cli.js",
                b"#!/usr/bin/env node\nconsole.log('array');\n",
                0o644,
            )],
        },
        FixturePkg {
            name: "fresh-bindir",
            version: "1.0.0",
            // A falsy `bin` still lets npm expand `directories.bin` and `chmod` its files.
            manifest: json!({"bin": null, "directories": {"bin": "./tools"}}),
            registry_overrides: json!({"bin": {"bindir-tool": "tools/bindir-tool"}}),
            files: vec![(
                "tools/bindir-tool",
                b"#!/usr/bin/env node\nconsole.log('bindir');\n",
                0o644,
            )],
        },
        FixturePkg {
            name: "fresh-modes",
            version: "1.0.0",
            manifest: json!({}),
            registry_overrides: json!({}),
            files: vec![
                ("lib/index.js", b"module.exports = 'modes';\n", 0o644),
                ("scripts/run.sh", b"#!/bin/sh\necho run\n", 0o755),
                // Not a bin, executable only by its owner: npm keeps each class's execute bit.
                ("scripts/owner.sh", b"#!/bin/sh\necho owner\n", 0o744),
            ],
        },
        FixturePkg {
            name: "fresh-bundled",
            version: "1.0.0",
            // Arborist rebuilds the bundled package too, `chmod`ing its bin in place.
            manifest: json!({
                "dependencies": {"inner-cli": "1.0.0"},
                "bundleDependencies": ["inner-cli"],
            }),
            registry_overrides: json!({}),
            files: vec![
                ("index.js", b"module.exports = 'bundled';\n", 0o644),
                (
                    "node_modules/inner-cli/package.json",
                    br#"{"name":"inner-cli","version":"1.0.0","bin":{"inner-cli":"cli.js"}}"#,
                    0o644,
                ),
                (
                    "node_modules/inner-cli/cli.js",
                    b"#!/usr/bin/env node\nconsole.log('inner');\n",
                    0o644,
                ),
            ],
        },
    ]
}

/// Serves packuments and tarballs for [`fixture_packages`], so npm resolves new packages itself.
/// The manifest, tarball, and integrity the fixture registry serves for `pkg`.
#[cfg(test)]
fn fixture_tarball(pkg: &FixturePkg) -> (Value, Vec<u8>, npm_reflink_core::store::Integrity) {
    let mut manifest = pkg.manifest.clone();
    manifest["name"] = json!(pkg.name);
    manifest["version"] = json!(pkg.version);
    manifest["license"] = json!("MIT");
    let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
    let mut files: Vec<(&str, &[u8], u32)> = vec![("package.json", &package_json, 0o644)];
    files.extend(pkg.files.iter().copied());
    let (tgz, integrity) = build_tgz(&files);
    (manifest, tgz, integrity)
}

/// Whether the Store Entry `entry`, named by the hex digest `hex`, is a Built Store Entry: its
/// `package.json` names a fixture registry package whose tarball has another digest.
#[cfg(test)]
fn is_built_entry(entry: &Path, hex: &str) -> bool {
    let Some(pkg) = fs::read(entry.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    else {
        return false;
    };
    fixture_packages().iter().any(|fixture| {
        pkg["name"] == fixture.name
            && pkg["version"] == fixture.version
            && fixture_tarball(fixture).2.hex() != hex
    })
}

/// The Store Entries of `store` as `(hex name, path)`.
#[cfg(test)]
fn store_entries(store: &Path) -> Vec<(String, PathBuf)> {
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    store_entry_dirs(store)
        .into_iter()
        .map(|entry| (name(entry.parent().unwrap()) + &name(&entry), entry))
        .collect()
}

#[cfg(test)]
fn start_packument_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
        for pkg in fixture_packages() {
            let (mut manifest, tgz, integrity) = fixture_tarball(&pkg);

            let basename = pkg.name.rsplit('/').next().unwrap();
            let tarball_path = format!("/{}/-/{basename}-{}.tgz", pkg.name, pkg.version);
            manifest["dist"] = json!({
                "tarball": format!("{base}{tarball_path}"),
                "integrity": integrity.to_sri(),
            });
            if manifest.get("scripts").is_some() {
                manifest["hasInstallScript"] = json!(true);
            }
            routes.insert(tarball_path, tgz);
            if let Value::Object(overrides) = &pkg.registry_overrides {
                for (key, value) in overrides {
                    manifest[key] = value.clone();
                }
            }

            let packument = packuments
                .entry(pkg.name)
                .or_insert_with(|| json!({"name": pkg.name, "dist-tags": {}, "versions": {}}));
            packument["versions"][pkg.version] = manifest;
            packument["dist-tags"]["latest"] = json!(pkg.version);
        }
        for (name, packument) in packuments {
            routes.insert(
                format!("/{}", name.replace('/', "%2f")),
                serde_json::to_vec(&packument).unwrap(),
            );
        }
        routes
    })
}

#[cfg(test)]
struct Harness {
    tmp: tempfile::TempDir,
    registry: LocalTarballRegistry,
    hook: PathBuf,
    store: PathBuf,
}

#[cfg(test)]
impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let registry = start_packument_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let store = tmp.path().join("store");
        Self {
            tmp,
            registry,
            hook,
            store,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    /// Creates an empty project pointing at the fixture registry.
    fn project(&self, name: &str, npmrc_extra: &str) -> PathBuf {
        let dir = self.path(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{npmrc_extra}", self.registry.url("")),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            "{\n  \"name\": \"extract-fixture\",\n  \"version\": \"1.0.0\"\n}\n",
        )
        .unwrap();
        dir
    }

    /// Runs hooked npm with debug logging and its own npm cache, so hits can only come from the
    /// Package Store.
    fn hooked(&self, project: &Path, args: &[&str]) -> Output {
        self.hooked_with(project, args, &[])
    }

    fn hooked_with(&self, project: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let cache = project.with_extension("cache");
        let mut cmd = hooked_npm_cmd(
            project,
            self.tmp.path(),
            &cache,
            &self.store,
            &self.hook,
            true,
        );
        // These tests cover the Extract Hook's own misses and Ingestion; Resolution Prefetch,
        // which would download the tarballs first, has `resolution_prefetch_e2e`.
        cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0").args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        let out = cmd.output().unwrap();
        assert_ok(&out, &format!("{} {:?}", "hooked npm", args));
        out
    }

    fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let cache = project.with_extension("cache");
        let out = isolated_npm_cmd(project, self.tmp.path(), &cache)
            .args(args)
            .output()
            .unwrap();
        assert_ok(&out, &format!("{} {:?}", "vanilla npm", args));
        out
    }

    /// Store Entries other than Built Store Entries, each counted once.
    fn store_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| !is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    /// Built Store Entries, each counted once.
    fn built_entry_count(&self) -> usize {
        store_entries(&self.store)
            .into_iter()
            .filter(|(hex, path)| is_built_entry(path, hex))
            .map(|(hex, _)| hex)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }
}

#[cfg(test)]
fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// Asserts `actual` matches the vanilla project: the same `node_modules` tree and
/// byte-identical `package.json` and `package-lock.json`.
#[cfg(test)]
fn assert_project_matches(vanilla: &Path, actual: &Path) {
    assert_project_parity(vanilla, actual, &[], &actual.display().to_string());
    assert_eq!(
        fs::read_to_string(actual.join("package.json")).unwrap(),
        fs::read_to_string(vanilla.join("package.json")).unwrap(),
        "package.json differs from vanilla npm in `{}`",
        actual.display()
    );
}

/// Asserts Store Entries keep their published modes and stay pristine: no lifecycle script
/// output was ingested. Built Store Entries hold what scripts built, so only their modes count.
#[cfg(test)]
fn assert_store_pristine(store: &Path) {
    fn walk(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(
                path.file_name().unwrap(),
                "built.txt",
                "lifecycle script output leaked into the store: `{}`",
                path.display()
            );
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                walk(&path);
            }
        }
    }
    #[cfg(unix)]
    {
        let writable = assert_store_entries_published(store);
        let clone_supported = cfg!(target_os = "macos")
            && npm_reflink_fs::probe(store, store).is_ok_and(|c| c.clone_supported);
        assert_eq!(
            writable > 0,
            clone_supported,
            "only a clonefile store publishes writable Store Entries"
        );
    }
    for (hex, path) in store_entries(store) {
        if !is_built_entry(&path, &hex) {
            walk(&path);
        }
    }
}

#[cfg(test)]
const INSTALL_ARGS: &[&str] = &[
    "install",
    "fresh-pkg@1.0.0",
    "@fresh/scoped",
    "fresh-scripted",
    "fresh-arraybin",
    "fresh-bindir",
    "fresh-bundled",
];

#[test]
fn extract_hook_ingests_new_packages_then_serves_them_and_matches_vanilla_install_and_update() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let first = h.project("first", "");
    let second = h.project("second", "");
    let vanilla = h.project("vanilla", "");

    // `npm install <new-pkg>` falls back from the Fast-Path; the Extract Hook ingests each
    // package from the tarball npm just cached.
    let out = h.hooked(&first, INSTALL_ARGS);
    let log = stderr_str(&out);
    assert!(log.contains("hook extract hook installed"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 7, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 7, "{log}");
    assert_eq!(h.store_entry_count(), 7);
    // The build cache works on npm's path too: it saves what `fresh-scripted`'s script built,
    // when npm runs it. npm 12 doesn't: the project's `allowScripts` doesn't list it.
    let builds = npm_major_version().is_some_and(|major| major < 12);
    assert_eq!(
        log.contains("hook build save saved node_modules/fresh-scripted\n"),
        builds,
        "{log}"
    );
    assert_eq!(h.built_entry_count(), usize::from(builds));

    // A second project with an empty npm cache is served entirely from the Package Store.
    let out = h.hooked(&second, INSTALL_ARGS);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "hook extract hit (store"), 7, "{log}");
    // Its npm cache is another directory, and npm's config is part of a build's key.
    assert!(!log.contains("hook build hit"), "{log}");
    assert_eq!(count(&log, "hook extract miss"), 0, "{log}");
    assert!(
        log.contains("hook extract hook: hits=7 misses=0 bypassed=0"),
        "{log}"
    );
    // npm's bin linking and rebuild after a warm hit must not reach Store Entry inodes.
    assert_store_pristine(&h.store);

    h.vanilla(&vanilla, INSTALL_ARGS);
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    // `npm update` never reaches the Fast-Path but still goes through the Extract Hook.
    let log = stderr_str(&h.hooked(&first, &["update"]));
    assert!(!log.contains("fast-path"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 1, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 1, "{log}");
    let log = stderr_str(&h.hooked(&second, &["update"]));
    assert_eq!(count(&log, "hook extract hit (store"), 1, "{log}");
    h.vanilla(&vanilla, &["update"]);
    assert!(
        fs::read_to_string(vanilla.join("node_modules/fresh-pkg/index.js"))
            .unwrap()
            .contains("v1.1")
    );
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    assert_eq!(h.store_entry_count(), 8);
    assert_store_pristine(&h.store);
}

/// The worker either crashes (SIGKILL after answering its first request) or hangs (stages a
/// partial package and never answers). Both installs must complete through npm's own extract,
/// leave no staging directories behind, and kill a hung worker.
#[cfg(unix)]
#[test]
fn extract_hook_falls_back_when_the_worker_crashes_or_hangs() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let warm = h.project("warm", "");
    h.hooked(&warm, INSTALL_ARGS);

    let fake = h.path("fake-worker.cjs");
    fs::write(&fake, FAKE_WORKER).unwrap();
    let vanilla = h.project("vanilla", "");
    h.vanilla(&vanilla, INSTALL_ARGS);

    const HANG_TIMEOUT_MS: &str = "1500";

    for mode in ["crash", "hang"] {
        let wrapper = h.path(&format!("npm-reflink-{mode}"));
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = worker ]; then unset NODE_OPTIONS; exec node '{}' {mode} '{}' \"$@\"; fi\nexec '{}' \"$@\"\n",
            fake.display(),
            bin_path().display(),
            bin_path().display()
        );
        fs::write(&wrapper, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake_log = h.path(&format!("{mode}.log"));
        let project = h.project(mode, "");
        let out = {
            let cache = project.with_extension("cache");
            let mut cmd = hooked_npm_cmd(&project, h.tmp.path(), &cache, &h.store, &h.hook, true);
            cmd.args(INSTALL_ARGS)
                .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
                .env("NPM_REFLINK_PACKUMENT_INDEX", "0")
                .env("NPM_REFLINK_BIN", &wrapper)
                .env("FAKE_WORKER_LOG", &fake_log);
            // Only `hang` tests the worker timeout; `crash` keeps the default timeout so CPU
            // contention while spawning Node and the real worker cannot kill it before it crashes.
            if mode == "hang" {
                cmd.env("NPM_REFLINK_WORKER_TIMEOUT_MS", HANG_TIMEOUT_MS);
            }
            cmd.output().unwrap()
        };
        assert_ok(&out, &format!("{} {:?}", mode, INSTALL_ARGS));
        let log = stderr_str(&out);
        let fake_events = fs::read_to_string(&fake_log).unwrap_or_else(|err| {
            panic!(
                "{mode}: failed to read fake worker log `{}`: {err}\nstdout:\n{}\nstderr:\n{log}",
                fake_log.display(),
                String::from_utf8_lossy(&out.stdout),
            );
        });
        assert!(log.contains("extract worker unavailable"), "{mode}: {log}");
        match mode {
            "crash" => {
                assert!(
                    fake_events.contains("served 1"),
                    "{mode}: missing `served 1` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    fake_events.contains("crash"),
                    "{mode}: missing `crash` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                // The hook notices the crash through whichever comes first: the exit event, or
                // EPIPE when writing the next request to the dead worker.
                assert!(
                    log.contains("worker exited with SIGKILL") || log.contains("stdin EPIPE"),
                    "{mode}: {log}"
                );
            }
            _ => {
                assert!(
                    fake_events.contains("staged"),
                    "{mode}: missing `staged` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    log.contains(&format!("timed out after {HANG_TIMEOUT_MS}ms")),
                    "{mode}: {log}"
                );
            }
        }
        assert_project_matches(&vanilla, &project);

        let pid: i32 = fake_events
            .lines()
            .find_map(|l| l.strip_prefix("start pid="))
            .unwrap_or_else(|| {
                panic!("{mode}: missing `start pid=` in fake log:\n{fake_events}\nstderr:\n{log}")
            })
            .parse()
            .unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "{mode}: fake worker {pid} still running after npm exited"
        );
    }
    assert_store_pristine(&h.store);
}

/// Fake `npm-reflink worker` for [`extract_hook_falls_back_when_the_worker_crashes_or_hangs`].
#[cfg(test)]
const FAKE_WORKER: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const [mode, real, ...args] = process.argv.slice(2);
const note = (msg) => fs.appendFileSync(process.env.FAKE_WORKER_LOG, `${msg}\n`);
note(`start pid=${process.pid}`);
let buf = '';
const lines = (chunk, onLine) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\n')) !== -1) {
    const line = buf.slice(0, i + 1);
    buf = buf.slice(i + 1);
    onLine(line);
  }
};
if (mode === 'hang') {
  // Stage a partial package exactly where the real worker would, then never answer.
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    const req = JSON.parse(line);
    if (req.op !== 'extract') return;
    const staging = path.join(path.dirname(req.dest), `.npm-reflink-x-${process.pid}-${req.id}-${path.basename(req.dest)}`);
    fs.mkdirSync(staging, { recursive: true });
    fs.writeFileSync(path.join(staging, 'partial'), '');
    note(`staged ${staging}`);
  }));
  setInterval(() => {}, 1000);
} else {
  // Let the real worker answer the first request, then die by SIGKILL on the next one.
  const child = spawn(real, args, { stdio: ['pipe', 'pipe', 'inherit'] });
  let forwarded = false;
  let served = false;
  let wantCrash = false;
  const crash = () => {
    note('crash');
    child.kill('SIGKILL');
    process.kill(process.pid, 'SIGKILL');
  };
  child.stdout.on('data', (chunk) => {
    process.stdout.write(chunk, () => {
      served = true;
      note('served 1');
      if (wantCrash) crash();
    });
  });
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    if (!forwarded) {
      forwarded = true;
      child.stdin.write(line);
    } else if (served) {
      crash();
    } else {
      wantCrash = true;
    }
  }));
}
"#;

/// Drives `createWorkerClient` against a fake worker in its own Node process, which exits once
/// nothing keeps its event loop alive. Prints one line per settled step.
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
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, op: req.op }) + '\\n');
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
    default:
      throw new Error(`unknown scenario ${scenario}`);
  }
})();
"#;

/// The worker client keeps the hook's process alive while a caller awaits a request, and only
/// then: a foreground request always does, a background one only inside `hold()`, which also
/// covers requests already in flight and settles when the worker dies.
#[test]
fn worker_client_keeps_npm_alive_only_while_a_request_is_awaited() {
    if !assert_npm_available() {
        return;
    }
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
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

/// On npm's path the hook plans the build cache from Arborist's tree. It must pick the same
/// candidates and compute the same dependency graph digest as `plan_build_candidates` does from
/// the lockfile, so both paths share built Store Entries: the base graph here digests to the value
/// `build_cache.rs`'s `subtree_digest_follows_the_resolved_graph` pins.
#[test]
fn hook_build_plan_matches_the_fast_path_digest() {
    if !assert_npm_available() {
        return;
    }
    const SCRIPT: &str = r#"
const { planExtractHookBuild } = require(process.argv[1]);
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const ROOT = path.join(require('node:os').tmpdir(), 'npm-reflink-no-such-project');
const sri = (n) => 'sha512-' + Buffer.alloc(64, n).toString('base64');
// A tree of Arborist-like nodes from `{ location: spec }`.
function tree(spec) {
  const root = { isRoot: true, isProjectRoot: true, path: ROOT, location: '', children: new Map(), package: {} };
  root.root = root;
  const nodes = new Map([['', root]]);
  for (const loc of Object.keys(spec).sort((a, b) => a.length - b.length)) {
    const s = spec[loc];
    const parent = nodes.get(loc.replace(/\/?node_modules\/(@[^/]+\/)?[^/]+$/, ''));
    const name = loc.slice(loc.lastIndexOf('node_modules/') + 'node_modules/'.length);
    const deps = (names) => Object.fromEntries((names || []).map((n) => [n, '*']));
    const node = {
      name, location: loc, path: path.join(ROOT, loc), parent, root, children: new Map(),
      integrity: s.integrity, resolved: s.resolved, inBundle: Boolean(s.inBundle),
      isLink: Boolean(s.isLink), inert: Boolean(s.inert), optional: false, dev: false,
      peer: false, devOptional: false,
      package: {
        name, dependencies: deps(s.deps), peerDependencies: deps(s.peers),
        scripts: s.scripts || {}, bundleDependencies: s.bundleDependencies, bin: s.bin,
      },
      get hasInstallScript() {
        const sc = this.package.scripts;
        return Boolean(sc.preinstall || sc.install || sc.postinstall);
      },
    };
    parent.children.set(name, node);
    nodes.set(loc, node);
  }
  return nodes;
}
const run = { install: 'node build.js' };
const ctx = (gate = () => true) => ({
  fs, path, crypto, config: () => ({ cli: {} }), scriptGate: () => gate, normalizeBin: null,
  toolchain: () => ({ npmVersion: '0.0.0' }),
});
// `kept`: locations an earlier install left in place, so this `rebuild` doesn't build them.
const plan = (nodes, { options = {}, trash = [], gate, kept = [] } = {}) => {
  const arb = { options };
  arb[Symbol.for('trashList')] = new Set(trash.map((loc) => path.join(ROOT, loc)));
  const building = [...nodes.values()].filter((n) => !kept.includes(n.location));
  return planExtractHookBuild(arb, building, ctx(gate)) || [];
};
const digest = (spec, loc = 'node_modules/p', opts) => {
  const found = plan(tree(spec), opts).find((c) => c.location === loc);
  return found ? found.key.subtree : null;
};
const base = {
  'node_modules/p': { integrity: sri(1), deps: ['d'], peers: ['missing-peer'], scripts: run },
  'node_modules/d': { integrity: sri(2), deps: ['e'] },
  'node_modules/e': { integrity: sri(3) },
};
const [candidate] = plan(tree(base));
const out = {
  base: digest(base),
  key: candidate && candidate.key,
  events: candidate && candidate.events,
  candidates: plan(tree(base)).map((c) => c.location),
  nested: digest({
    'node_modules/x': { integrity: sri(9) },
    'node_modules/x/node_modules/p': base['node_modules/p'],
    'node_modules/x/node_modules/d': base['node_modules/d'],
    'node_modules/e': base['node_modules/e'],
  }, 'node_modules/x/node_modules/p'),
  inertPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5), inert: true } }),
  installedPeer: digest({ ...base, 'node_modules/missing-peer': { integrity: sri(5) } }),
  depRuns: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } }),
  depDenied: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { gate: (node) => node.location !== 'node_modules/d' },
  ),
  keptPlainDep: digest(base, 'node_modules/p', { kept: ['node_modules/d', 'node_modules/e'] }),
  keptBuiltDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'] },
  ),
  keptDeniedDep: digest(
    { ...base, 'node_modules/d': { ...base['node_modules/d'], scripts: run } },
    'node_modules/p',
    { kept: ['node_modules/d'], gate: (node) => node.location !== 'node_modules/d' },
  ),
  linkDep: digest({ ...base, 'node_modules/d': { isLink: true } }),
  gitDep: digest({ ...base, 'node_modules/d': { ...base['node_modules/d'], resolved: 'git+ssh://git@example.com/o/r.git#0123456789012345678901234567890123456789' } }),
  noIntegrity: digest({ ...base, 'node_modules/e': {} }),
  trashed: digest(base, 'node_modules/p', { trash: ['node_modules/p'] }),
  denied: digest(base, 'node_modules/p', { gate: () => false }),
  ignoreScripts: digest(base, 'node_modules/p', { options: { ignoreScripts: true } }),
  missingBin: digest({ ...base, 'node_modules/p': { ...base['node_modules/p'], bin: { p: 'cli.js' } } }),
  noScripts: plan(tree({ 'node_modules/e': { integrity: sri(3) } })).length,
  bundled: plan(tree({
    'node_modules/p': { integrity: sri(1), deps: ['b'], scripts: run },
    'node_modules/b': { integrity: sri(7), deps: ['c'], bundleDependencies: ['c'], scripts: run },
    'node_modules/b/node_modules/c': { inBundle: true, scripts: run },
  })).map((c) => c.location),
};
process.stdout.write(JSON.stringify(out));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = std::process::Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .env_remove("NPM_REFLINK_DEBUG")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let base = "bd45670e45bf859d877a1899c1bc509098daaeaf2d1382adddc0ce81bf834004";
    assert_eq!(r["base"], base, "{r}");
    assert_eq!(r["candidates"], json!(["node_modules/p"]));
    assert_eq!(r["events"], json!(["install"]));
    let sri1 = format!("sha512-{}", "AQEB".repeat(21) + "AQ==");
    assert_eq!(r["key"]["integrity"], sri1.as_str());
    assert_eq!(r["key"]["lockfileIntegrity"], sri1.as_str());
    assert_eq!(r["key"]["npmVersion"], "0.0.0");
    assert_eq!(r["key"]["config"], json!({ "cli": {} }));
    // The same graph placed elsewhere, or with a package npm doesn't install, digests the same.
    assert_eq!(r["nested"], base);
    assert_eq!(r["inertPeer"], base);
    assert_eq!(r["depDenied"], base, "a dependency whose scripts npm skips");
    assert_eq!(
        r["keptPlainDep"], base,
        "a kept dependency without install scripts"
    );
    // A changed graph digests differently.
    for name in ["installedPeer", "depRuns"] {
        assert!(r[name].is_string() && r[name] != base, "{name}: {r}");
    }
    // No candidate.
    // A kept dependency with install scripts: an earlier install may or may not have run them,
    // whatever the Script Policy says now.
    for name in [
        "keptBuiltDep",
        "keptDeniedDep",
        "linkDep",
        "gitDep",
        "noIntegrity",
        "trashed",
        "denied",
        "ignoreScripts",
        "missingBin",
    ] {
        assert!(r[name].is_null(), "{name}: {r}");
    }
    assert_eq!(r["noScripts"], 0);
    assert_eq!(
        r["bundled"],
        json!(["node_modules/p"]),
        "a bundler and its bundled children are never candidates"
    );
}
