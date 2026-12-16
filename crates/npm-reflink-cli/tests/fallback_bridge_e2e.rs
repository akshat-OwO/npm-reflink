//! End-to-end tests of bridging on npm's path: when the Fast-Path falls back, packages whose
//! lockfile entry has no SHA-512 (no integrity, or only `sha1-`) still reach the Package Store,
//! the integrity memo, and the build cache, so the next Fast-Path Install serves them all.
#![cfg(unix)]

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use common::*;
use npm_reflink_core::{integrity_lookup::Sha1Digest, store::Integrity};
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use tempfile::TempDir;

/// Appends the running package's name to `$FIXTURE_LOG`, then writes `out/built.txt`.
#[cfg(test)]
const BUILD_JS: &str = "require('node:fs').appendFileSync(process.env.FIXTURE_LOG, \
                        require('./package.json').name + '\\n');\n\
                        require('node:fs').mkdirSync('out');\n\
                        require('node:fs').writeFileSync('out/built.txt', 'built\\n');\n";

/// How a package's lockfile entry records where it came from.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    /// `resolved` and a SHA-512 `integrity`, as npm writes today.
    Sha512,
    /// `resolved` and no `integrity`.
    Resolved,
    /// Neither: npm asks the packument, which has `dist.integrity`.
    Bare,
    /// Neither, and the packument has only `dist.shasum`, as for packages published long ago.
    BareShasum,
    /// `resolved` and a `sha1-` `integrity`, as npm 5 and older wrote.
    Sha1,
    /// A `sha1-` `integrity` and no `resolved`.
    Sha1Bare,
}

#[cfg(test)]
struct Pkg {
    name: &'static str,
    tgz: Vec<u8>,
    sha512: Integrity,
    sha1: Sha1Digest,
    manifest: Value,
    lock: Lock,
}

#[cfg(test)]
impl Pkg {
    fn new(name: &'static str, lock: Lock, scripted: bool, deps: Value) -> Self {
        let mut manifest = json!({ "name": name, "version": "1.0.0", "license": "MIT" });
        if deps.as_object().is_some_and(|d| !d.is_empty()) {
            manifest["dependencies"] = deps;
        }
        if scripted {
            manifest["scripts"] = json!({ "postinstall": "node build.js" });
        }
        let package_json = serde_json::to_vec_pretty(&manifest).unwrap();
        let index = format!("module.exports = '{name}';\n");
        let mut files: Vec<(&str, &[u8], u32)> = vec![
            ("package.json", &package_json, 0o644),
            ("index.js", index.as_bytes(), 0o644),
        ];
        if scripted {
            files.push(("build.js", BUILD_JS.as_bytes(), 0o644));
        }
        let (tgz, sha512) = build_tgz(&files);
        let sha1 = Sha1Digest(Sha1::digest(&tgz).into());
        Self {
            name,
            tgz,
            sha512,
            sha1,
            manifest,
            lock,
        }
    }

    fn scripted(&self) -> bool {
        self.manifest.get("scripts").is_some()
    }

    fn tarball_path(&self) -> String {
        format!("/{0}/-/{0}-1.0.0.tgz", self.name)
    }
}

/// The fixture: one package per lockfile shape, the build candidates among them, and a SHA-512
/// package with install scripts whose dependency has no integrity, so its build key covers it.
#[cfg(test)]
fn fixture() -> Vec<Pkg> {
    let none = json!({});
    vec![
        Pkg::new("nr-resolved", Lock::Resolved, false, none.clone()),
        Pkg::new("nr-bare", Lock::Bare, false, none.clone()),
        Pkg::new("nr-bare-shasum", Lock::BareShasum, false, none.clone()),
        Pkg::new("nr-sha1-bare", Lock::Sha1Bare, false, none.clone()),
        Pkg::new("nr-resolved-built", Lock::Resolved, true, none.clone()),
        Pkg::new("nr-sha1-built", Lock::Sha1, true, none.clone()),
        Pkg::new("nr-shasum-built", Lock::BareShasum, true, none),
        Pkg::new(
            "nr-parent-built",
            Lock::Sha512,
            true,
            json!({ "nr-resolved": "^1.0.0" }),
        ),
    ]
}

/// Serves each package's packument and tarball.
#[cfg(test)]
fn start_registry(pkgs: &[Pkg]) -> LocalTarballRegistry {
    let pkgs: Vec<(String, Value, Vec<u8>, Integrity, Sha1Digest, Lock)> = pkgs
        .iter()
        .map(|p| {
            (
                p.tarball_path(),
                p.manifest.clone(),
                p.tgz.clone(),
                p.sha512,
                p.sha1,
                p.lock,
            )
        })
        .collect();
    LocalTarballRegistry::start_with(move |base| {
        let mut routes = BTreeMap::new();
        for (tarball_path, manifest, tgz, sha512, sha1, lock) in pkgs {
            let name = manifest["name"].as_str().unwrap().to_owned();
            let shasum: String = sha1.0.iter().map(|b| format!("{b:02x}")).collect();
            let mut version = manifest.clone();
            version["dist"] = if lock == Lock::BareShasum {
                json!({ "tarball": format!("{base}{tarball_path}"), "shasum": shasum })
            } else {
                json!({
                    "tarball": format!("{base}{tarball_path}"),
                    "integrity": sha512.to_sri(),
                    "shasum": shasum,
                })
            };
            if manifest.get("scripts").is_some() {
                version["hasInstallScript"] = json!(true);
            }
            let packument = json!({
                "name": name,
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": version },
            });
            routes.insert(format!("/{name}"), serde_json::to_vec(&packument).unwrap());
            routes.insert(tarball_path, tgz);
        }
        routes
    })
}

/// Isolated scratch space, Package Store, hook, script log, and registry for one test.
#[cfg(test)]
struct Env {
    root: TempDir,
    store: PathBuf,
    hook: PathBuf,
    log: PathBuf,
    registry: LocalTarballRegistry,
    pkgs: Vec<Pkg>,
}

#[cfg(test)]
impl Env {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let hook = write_isolated_hook(&root.path().join("home"));
        let pkgs = fixture();
        let registry = start_registry(&pkgs);
        Self {
            store: root.path().join("store"),
            log: root.path().join("scripts.log"),
            hook,
            registry,
            pkgs,
            root,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Writes a project depending on every fixture package, with its lockfile.
    fn project(&self, name: &str, npmrc: &str) -> PathBuf {
        let dir = self.path(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{npmrc}", self.registry.url("")),
        )
        .unwrap();
        let top = self.pkgs.iter().filter(|p| p.name != "nr-resolved");
        let deps: serde_json::Map<String, Value> =
            top.map(|p| (p.name.to_owned(), json!("^1.0.0"))).collect();
        let allow: serde_json::Map<String, Value> = self
            .pkgs
            .iter()
            .filter(|p| p.scripted())
            .map(|p| (p.name.to_owned(), json!(true)))
            .collect();
        let manifest = json!({
            "name": "bridge-fixture",
            "version": "1.0.0",
            "dependencies": deps,
            "allowScripts": allow,
        });
        let mut packages = serde_json::Map::new();
        packages.insert(
            String::new(),
            json!({ "name": "bridge-fixture", "version": "1.0.0", "dependencies": deps }),
        );
        for p in &self.pkgs {
            let mut entry = json!({ "version": "1.0.0", "license": "MIT" });
            match p.lock {
                Lock::Sha512 => {
                    entry["resolved"] = json!(self.registry.url(&p.tarball_path()));
                    entry["integrity"] = json!(p.sha512.to_sri());
                }
                Lock::Resolved => {
                    entry["resolved"] = json!(self.registry.url(&p.tarball_path()));
                }
                Lock::Bare | Lock::BareShasum => {}
                Lock::Sha1 => {
                    entry["resolved"] = json!(self.registry.url(&p.tarball_path()));
                    entry["integrity"] = json!(p.sha1.to_sri());
                }
                Lock::Sha1Bare => {
                    entry["integrity"] = json!(p.sha1.to_sri());
                }
            }
            if let Some(deps) = p.manifest.get("dependencies") {
                entry["dependencies"] = deps.clone();
            }
            if p.scripted() {
                entry["hasInstallScript"] = json!(true);
            }
            packages.insert(format!("node_modules/{}", p.name), entry);
        }
        let lock = json!({
            "name": "bridge-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap() + "\n",
        )
        .unwrap();
        dir
    }

    fn with_env(&self, mut cmd: Command, args: &[&str]) -> Command {
        // The gyp in node-gyp 11.0 (npm 11.0 and 11.1) writes the `Makefile` regeneration
        // dependencies in Python set order, so two builds match only with a fixed hash seed.
        cmd.env("FIXTURE_LOG", &self.log)
            .env("PYTHONHASHSEED", "0")
            .env_remove("NPM_REFLINK_BUILD_CACHE")
            .args(["ci", "--no-audit", "--no-fund"])
            .args(args);
        cmd
    }

    fn vanilla(&self, dir: &Path, cache: &str) -> Output {
        let cmd = isolated_npm_cmd(dir, self.root.path(), &self.path(cache));
        self.with_env(cmd, &[]).output().unwrap()
    }

    /// A hooked `npm ci` with an empty npm cache. The cache path stays the same, since npm's
    /// configuration is part of a build key.
    fn hooked(&self, dir: &Path, args: &[&str]) -> Output {
        let cache = self.path("npm-cache");
        if cache.exists() {
            fs::remove_dir_all(&cache).unwrap();
        }
        let cmd = hooked_npm_cmd(dir, self.root.path(), &cache, &self.store, &self.hook, true);
        self.with_env(cmd, args).output().unwrap()
    }

    fn script_runs(&self) -> Vec<String> {
        let mut runs: Vec<String> = fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        runs.sort();
        runs
    }

    fn scripted_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .pkgs
            .iter()
            .filter(|p| p.scripted())
            .map(|p| p.name.to_owned())
            .collect();
        names.sort();
        names
    }

    /// The hex names of the Package Store's Store Entries.
    fn store_entries(&self) -> Vec<String> {
        let mut entries = Vec::new();
        for dir_rel in ["v2/packages", "v2/writable-packages"] {
            let Ok(shards) = fs::read_dir(self.store.join(dir_rel)) else {
                continue;
            };
            for shard in shards {
                let shard = shard.unwrap();
                let prefix = shard.file_name().to_string_lossy().into_owned();
                if prefix.starts_with('.') {
                    continue;
                }
                for entry in fs::read_dir(shard.path()).unwrap() {
                    let rest = entry.unwrap().file_name().to_string_lossy().into_owned();
                    if !rest.starts_with('.') {
                        entries.push(format!("{prefix}{rest}"));
                    }
                }
            }
        }
        entries
    }

    /// The keys of the integrity memo's records.
    fn memo_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        let Ok(shards) = fs::read_dir(self.store.join("v2/integrity")) else {
            return keys;
        };
        for shard in shards {
            let shard = shard.unwrap().path();
            if !shard.is_dir() {
                continue;
            }
            for record in fs::read_dir(shard).unwrap() {
                let text = fs::read_to_string(record.unwrap().path()).unwrap_or_default();
                keys.extend(text.lines().next().map(str::to_owned));
            }
        }
        keys.sort();
        keys
    }
}

#[cfg(test)]
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[cfg(test)]
fn assert_ok(out: &Output, what: &str) {
    assert!(
        out.status.success(),
        "{what} failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        stderr(out)
    );
}

#[cfg(test)]
fn skip(test: &str) -> bool {
    if !assert_npm_available() {
        return true;
    }
    if !active_npm_has_lifecycle_api() {
        eprintln!("skipping {test}: active npm lacks the lifecycle API, so the hook falls back");
        return true;
    }
    false
}

/// A cold install that falls back to npm's path puts every package without a SHA-512 in its
/// lockfile entry into the Package Store and integrity memo (finishing after npm exits), and saves the
/// builds of those with install scripts (and of a package depending on one) under the keys the
/// Fast-Path computes. The next Fast-Path Install, even with an empty npm cache, then serves every
/// package from the Package Store and every build from the build cache, as plain npm would install.
#[test]
fn fallback_install_bridges_packages_without_a_sha512_for_the_next_fast_path() {
    let test = "fallback_install_bridges_packages_without_a_sha512_for_the_next_fast_path";
    if skip(test) {
        return;
    }
    let env = Env::new();

    let vanilla_dir = env.project("vanilla", "");
    let out = env.vanilla(&vanilla_dir, "vanilla-cache");
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&vanilla_dir.join("node_modules"));
    assert_eq!(env.script_runs(), env.scripted_names());
    fs::remove_file(&env.log).unwrap();

    // 1. Cold: nothing is cached, so the Fast-Path can't learn the missing digests and falls
    //    back. npm downloads and extracts every package, and the worker bridges each one without
    //    a SHA-512 from npm's fresh `_cacache`.
    let cold = env.project("cold", "");
    let out = env.hooked(&cold, &[]);
    assert_ok(&out, "cold hooked npm ci");
    let err = stderr(&out);
    assert!(err.contains("fast-path status=fallback"), "{err}");
    assert!(err.contains("memos=7 bridged=7"), "{err}");
    assert!(!err.contains("bridge failed"), "{err}");
    assert!(
        err.contains("build cache: hits=0 misses=4 saved=4"),
        "{err}"
    );
    for p in env.pkgs.iter().filter(|p| p.scripted()) {
        assert!(
            err.contains(&format!("build save saved node_modules/{}\n", p.name)),
            "{test}: {} must be saved:\n{err}",
            p.name
        );
    }
    assert_eq!(env.script_runs(), env.scripted_names());
    let packument =
        |name: &str| format!("packument:{}#1.0.0", env.registry.url(&format!("/{name}")));
    let tarball = |name: &str| {
        let p = env.pkgs.iter().find(|p| p.name == name).unwrap();
        format!("tarball:{}", env.registry.url(&p.tarball_path()))
    };
    let sha1 = |name: &str| {
        let p = env.pkgs.iter().find(|p| p.name == name).unwrap();
        format!("sha1:{}", p.sha1.to_sri())
    };
    let mut want = vec![
        tarball("nr-resolved"),
        tarball("nr-resolved-built"),
        packument("nr-bare"),
        packument("nr-bare-shasum"),
        packument("nr-shasum-built"),
        sha1("nr-sha1-bare"),
        sha1("nr-sha1-built"),
    ];
    want.sort();
    // npm doesn't wait for bridging: the worker finishes it after npm exits.
    let bridged = || {
        let entries = env.store_entries();
        env.pkgs.iter().all(|p| entries.contains(&p.sha512.hex())) && env.memo_keys() == want
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !bridged() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let entries = env.store_entries();
    for p in &env.pkgs {
        assert!(
            entries.contains(&p.sha512.hex()),
            "{test}: {} must be in the Package Store",
            p.name
        );
    }
    assert_eq!(env.memo_keys(), want);
    assert_trees_match_npm(
        &vanilla,
        &snapshot_tree(&cold.join("node_modules")),
        npm_major_version().unwrap_or(11) < 11,
    );
    fs::remove_file(&env.log).unwrap();

    // 2. Warm, with another empty npm cache: the memo supplies every digest, the Package Store
    //    every package, and the build cache every build, so nothing is downloaded or rebuilt.
    let warm = env.project("warm", "");
    let out = env.hooked(&warm, &[]);
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr(&out);
    assert!(err.contains("fast-path status=done"), "{err}");
    assert!(
        err.contains("integrity lookup: memo=7 packument=0 tarball=0 sha1=0 miss=0"),
        "{err}"
    );
    for p in env.pkgs.iter().filter(|p| p.scripted()) {
        assert!(
            err.contains(&format!("build hit node_modules/{}\n", p.name)),
            "{test}: {} must hit:\n{err}",
            p.name
        );
    }
    assert!(env.script_runs().is_empty(), "{:?}", env.script_runs());
    assert!(
        !env.path("npm-cache").join("_cacache").exists(),
        "the warm install must not fetch anything"
    );
    assert_trees_match_npm(
        &vanilla,
        &snapshot_tree(&warm.join("node_modules")),
        npm_major_version().unwrap_or(11) < 11,
    );
}

/// Arborist's rebuild waits for the `bridge` answers that give packages with only a SHA-1 their
/// SHA-512. When the worker answers after npm has nothing else in flight, the wait still keeps
/// npm alive, so the install ends as plain npm's does instead of with `Exit handler never called!`.
#[test]
fn rebuild_keeps_npm_alive_for_late_bridge_answers() {
    let test = "rebuild_keeps_npm_alive_for_late_bridge_answers";
    if skip(test) {
        return;
    }
    let env = Env::new();

    let vanilla_dir = env.project("vanilla", "");
    assert_ok(
        &env.vanilla(&vanilla_dir, "vanilla-cache"),
        "vanilla npm ci",
    );
    let vanilla = snapshot_tree(&vanilla_dir.join("node_modules"));
    let expected = env.script_runs();
    fs::remove_file(&env.log).unwrap();

    let cold = env.project("cold", "");
    let cmd = hooked_npm_cmd(
        &cold,
        env.root.path(),
        &env.path("npm-cache"),
        &env.store,
        &env.hook,
        true,
    );
    // Sleeping in every worker thread can starve the last extract. By the time it
    // finishes, every bridge may already have replied. Gate only the bridge writes
    // in this isolated hook. The requests are pending, but the worker is free to
    // finish extracts. The unref'ed timer cannot keep npm alive in place of hold().
    let main = fs::read_dir(env.hook.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("hook-main-")
                && p.extension().is_some_and(|ext| ext == "cjs")
        })
        .unwrap();
    let hook = fs::read_to_string(&main).unwrap();
    let send = r"child.stdin.write(`${JSON.stringify({ id, ...msg })}\n`);";
    assert_eq!(hook.matches(send).count(), 1, "worker transport changed");
    let gated = r"
        const send = () => child.stdin.write(`${JSON.stringify({ id, ...msg })}\n`);
        if (msg.op === 'bridge') {
          const gate = setInterval(() => {
            if (!holds) return;
            clearInterval(gate);
            send();
          }, 10);
          gate.unref();
        } else {
          send();
        }";
    fs::write(main, hook.replace(send, gated)).unwrap();
    let out = env.with_env(cmd, &[]).output().unwrap();
    assert_ok(&out, "cold hooked npm ci with late bridge answers");
    let err = stderr(&out);
    assert!(err.contains("fast-path status=fallback"), "{err}");
    assert!(err.contains("build cache waited"), "{err}");
    assert!(!err.contains("bridge failed"), "{err}");
    assert_eq!(env.script_runs(), expected);
    assert_trees_match_npm(
        &vanilla,
        &snapshot_tree(&cold.join("node_modules")),
        npm_major_version().unwrap_or(11) < 11,
    );
}

/// `install-strategy=linked` always takes npm's path, whose `.store` nodes carry no integrity.
/// Those without a SHA-512 in the lockfile take the one bridging learned, so the builds npm runs
/// are saved on the first linked install and served on the next.
#[test]
fn linked_install_keys_builds_of_packages_without_a_sha512() {
    let test = "linked_install_keys_builds_of_packages_without_a_sha512";
    if skip(test) {
        return;
    }
    let env = Env::new();
    let linked = "install-strategy=linked\n";

    // npm 12 allows a registry package's scripts by the name and version in its `resolved` URL.
    // A linked store node of a lockfile entry without `resolved` has none, so npm 12 skips
    // `nr-shasum-built`'s script. Plain npm decides which scripts the hooked installs must run.
    let vanilla = env.project("vanilla", linked);
    let out = env.vanilla(&vanilla, "vanilla-cache");
    if !out.status.success() && !active_npm_supports_modern_linked_layout() {
        // npm 11.1's `linked` reifier runs a store package's script a second time in its store
        // folder, and that run fails. The hook leaves the install to npm, which must fail the
        // same way and leave the same files.
        let first = env.project("first", linked);
        let hooked = env.hooked(&first, &[]);
        assert!(
            !stderr(&hooked).contains("fast-path status=done"),
            "{test}: must leave the install to npm:\n{}",
            stderr(&hooked)
        );
        assert_eq!(hooked.status.code(), out.status.code(), "{test}: exit code");
        let scripted = env.scripted_names();
        let scripted: Vec<&str> = scripted.iter().map(String::as_str).collect();
        assert_eq!(
            linked_rerun_failure(&stderr(&hooked), &first, &scripted),
            linked_rerun_failure(&stderr(&out), &vanilla, &scripted),
            "{test}: errors"
        );
        let node_modules = |dir: &Path| {
            let path = dir.join("node_modules");
            path.exists().then(|| snapshot_tree(&path))
        };
        assert_eq!(
            node_modules(&first),
            node_modules(&vanilla),
            "{test}: node_modules"
        );
        assert_eq!(
            fs::read(first.join("package-lock.json")).ok(),
            fs::read(vanilla.join("package-lock.json")).ok(),
            "{test}: package-lock.json"
        );
        return;
    }
    assert_ok(&out, "vanilla linked npm ci");
    let expected = env.script_runs();
    if npm_major_version().unwrap_or(11) < 12 {
        assert_eq!(expected, env.scripted_names());
    }
    for name in ["nr-resolved-built", "nr-sha1-built"] {
        assert!(
            expected.iter().any(|b| b == name),
            "{name} must build: {expected:?}"
        );
    }
    fs::remove_file(&env.log).unwrap();

    let first = env.project("first", linked);
    let out = env.hooked(&first, &[]);
    assert_ok(&out, "first linked npm ci");
    let err = stderr(&out);
    assert_eq!(env.script_runs(), expected);
    let n = expected.len();
    assert!(
        err.contains(&format!("build cache: hits=0 misses={n} saved={n}")),
        "{err}"
    );
    fs::remove_file(&env.log).unwrap();

    let second = env.project("second", linked);
    let out = env.hooked(&second, &[]);
    assert_ok(&out, "second linked npm ci");
    let err = stderr(&out);
    assert!(
        err.contains(&format!("build cache: hits={n} misses=0")),
        "{err}"
    );
    assert!(env.script_runs().is_empty(), "{:?}", env.script_runs());
}
