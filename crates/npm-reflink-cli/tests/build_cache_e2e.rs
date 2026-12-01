//! End-to-end tests of the build cache: the Fast-Path Install keeps what a dependency's install
//! scripts built and serves it on the next install instead of running the scripts again.
#![cfg(unix)]

#[cfg(test)]
mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use common::*;
use npm_reflink_core::store::Integrity;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Path the download fixture's `postinstall` fetches from the local server.
#[cfg(test)]
const BINARY_PATH: &str = "/binary/tool";
#[cfg(test)]
const BINARY_BODY: &[u8] = b"#!/bin/sh\necho fixture tool\n";

/// One package of a fixture: its tarball, integrity, and lockfile entry fields.
#[cfg(test)]
struct Pkg {
    name: &'static str,
    version: &'static str,
    tgz: Vec<u8>,
    integrity: Integrity,
    /// Extra lockfile entry fields (`hasInstallScript`, `dependencies`).
    lock: Value,
}

#[cfg(test)]
fn pkg(
    name: &'static str,
    version: &'static str,
    manifest: Value,
    files: &[(&str, &[u8], u32)],
    lock: Value,
) -> Pkg {
    let mut manifest = manifest;
    manifest["name"] = json!(name);
    manifest["version"] = json!(version);
    manifest["license"] = json!("MIT");
    let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
    let mut all: Vec<(&str, &[u8], u32)> = vec![("package.json", &manifest, 0o644)];
    all.extend_from_slice(files);
    let (tgz, integrity) = build_tgz(&all);
    Pkg {
        name,
        version,
        tgz,
        integrity,
        lock,
    }
}

#[cfg(test)]
const LOG_JS: &str = "require('node:fs').appendFileSync(process.env.FIXTURE_LOG, \
                      require('./package.json').name + '\\n');\n";

/// `fixture-header@<version>`: a header-only package whose `include` directory a native build
/// reads, as `node-addon-api` is used.
#[cfg(test)]
fn header_pkg(version: &'static str, answer: u32) -> Pkg {
    let header = format!("#define FIXTURE_ANSWER {answer}\n");
    pkg(
        "fixture-header",
        version,
        json!({ "main": "index.js" }),
        &[
            (
                "index.js",
                b"module.exports = { include: require('node:path').join(__dirname, 'include') };\n",
                0o644,
            ),
            ("include/answer.h", header.as_bytes(), 0o644),
        ],
        json!({}),
    )
}

/// `fixture-native@1.0.0`: a node-gyp addon (implicit `node-gyp rebuild`) that includes
/// `fixture-header`'s header, plus a `postinstall` that logs each run.
#[cfg(test)]
fn native_pkg() -> Pkg {
    pkg(
        "fixture-native",
        "1.0.0",
        json!({
            "main": "index.js",
            "dependencies": { "fixture-header": "^1.0.0" },
            "scripts": { "postinstall": "node log.js" }
        }),
        &[
            (
                "binding.gyp",
                br#"{"targets":[{"target_name":"addon","sources":["addon.c"],"include_dirs":["<!(node -p \"require('fixture-header').include\")"]}]}"#,
                0o644,
            ),
            (
                "addon.c",
                b"#include <node_api.h>\n#include \"answer.h\"\n\
static napi_value Answer(napi_env env, napi_callback_info info) {\n\
  napi_value v; napi_create_int32(env, FIXTURE_ANSWER, &v); return v;\n}\n\
NAPI_MODULE_INIT() {\n  napi_value fn;\n\
  napi_create_function(env, \"answer\", NAPI_AUTO_LENGTH, Answer, NULL, &fn);\n  return fn;\n}\n",
                0o644,
            ),
            (
                "index.js",
                b"module.exports = require('./build/Release/addon.node');\n",
                0o644,
            ),
            ("log.js", LOG_JS.as_bytes(), 0o644),
        ],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-header": "^1.0.0" } }),
    )
}

/// `fixture-download@1.0.0`: a `postinstall` that downloads a binary from `FIXTURE_BINARY_URL`
/// into its own folder, as prebuilt-binary installers do. It creates the binary with mode `0o777`
/// and lets the process umask clear bits, as `fs.writeFile` and a compiler do, so the mode matches
/// what npm gives an executable under any umask.
#[cfg(test)]
fn download_pkg() -> Pkg {
    let fetch = format!(
        "{LOG_JS}const fs = require('node:fs');\n\
require('node:http').get(process.env.FIXTURE_BINARY_URL, (res) => {{\n\
  const chunks = [];\n\
  res.on('data', (c) => chunks.push(c));\n\
  res.on('end', () => {{\n\
    if (res.statusCode !== 200) {{ process.exitCode = 1; return; }}\n\
    fs.mkdirSync('bin', {{ recursive: true }});\n\
    fs.writeFileSync('bin/tool', Buffer.concat(chunks), {{ mode: 0o777 }});\n\
    fs.mkdirSync('vendor/data', {{ recursive: true }});\n\
    fs.writeFileSync('vendor/data/info.txt', 'downloaded\\n');\n\
  }});\n\
}}).on('error', (err) => {{ console.error(err); process.exitCode = 1; }});\n"
    );
    pkg(
        "fixture-download",
        "1.0.0",
        json!({ "scripts": { "postinstall": "node fetch.js" } }),
        &[("fetch.js", fetch.as_bytes(), 0o644)],
        json!({ "hasInstallScript": true }),
    )
}

/// A package whose `event` script logs and writes `out/built.txt`.
#[cfg(test)]
fn simple_pkg(name: &'static str, event: &str) -> Pkg {
    pkg(
        name,
        "1.0.0",
        json!({ "scripts": { event: "node build.js" } }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}require('node:fs').mkdirSync('out');\n\
require('node:fs').writeFileSync('out/built.txt', 'built\\n');\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true }),
    )
}

/// `name@version`, depending on `deps`, whose `postinstall` logs and writes `out/built.txt`.
#[cfg(test)]
#[cfg(debug_assertions)]
fn built_pkg(name: &'static str, version: &'static str, deps: Value) -> Pkg {
    let build = format!(
        "{LOG_JS}require('node:fs').mkdirSync('out');\n\
require('node:fs').writeFileSync('out/built.txt', 'built\\n');\n"
    );
    let mut lock = json!({ "hasInstallScript": true });
    if deps.as_object().is_some_and(|deps| !deps.is_empty()) {
        lock["dependencies"] = deps.clone();
    }
    pkg(
        name,
        version,
        json!({ "dependencies": deps, "scripts": { "postinstall": "node build.js" } }),
        &[("build.js", build.as_bytes(), 0o644)],
        lock,
    )
}

/// A package declaring the bin `<bin>` at `bin/<bin>.js`, with a no-op `preinstall` and a
/// `postinstall` that logs. When `in_tarball` is false the tarball has no bin target and the
/// `postinstall` creates it, after npm's bin-link pass.
#[cfg(test)]
fn bin_pkg(name: &'static str, bin: &str, in_tarball: bool) -> Pkg {
    let target = format!("bin/{bin}.js");
    let create = format!(
        "{LOG_JS}if (!require('node:fs').existsSync('{target}')) {{\n\
  require('node:fs').mkdirSync('bin', {{ recursive: true }});\n\
  require('node:fs').writeFileSync('{target}', '#!/usr/bin/env node\\n');\n\
}}\n"
    );
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("noop.js", b"\n", 0o644),
        ("postinstall.js", create.as_bytes(), 0o644),
    ];
    let shebang = b"#!/usr/bin/env node\n";
    if in_tarball {
        files.push((&target, shebang, 0o644));
    }
    pkg(
        name,
        "1.0.0",
        json!({
            "bin": { bin: target },
            "scripts": { "preinstall": "node noop.js", "postinstall": "node postinstall.js" },
        }),
        &files,
        json!({ "hasInstallScript": true, "bin": { bin: target } }),
    )
}

/// A package whose `install` script fails with exit code 3.
#[cfg(test)]
fn failing_pkg() -> Pkg {
    pkg(
        "fixture-fail",
        "1.0.0",
        json!({ "scripts": { "install": "node -e \"process.exit(3)\"" } }),
        &[],
        json!({ "hasInstallScript": true }),
    )
}

/// Isolated npm cache, Package Store, hook, script log, and local server for one test.
#[cfg(test)]
struct Env {
    scratch: TempDir,
    cache: TempDir,
    store: TempDir,
    hook: PathBuf,
    log: PathBuf,
    server: LocalTarballRegistry,
    downloads: Arc<AtomicUsize>,
    nodedir: Option<PathBuf>,
    /// Integrities of every tarball, to tell built Store Entries apart from tarball ones.
    tarballs: BTreeSet<Integrity>,
}

#[cfg(test)]
impl Env {
    fn new(packages: &[&Pkg]) -> Self {
        let scratch = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let store = TempDir::new().unwrap();
        let hook = write_isolated_hook(scratch.path());
        let downloads = Arc::new(AtomicUsize::new(0));
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut tarballs = BTreeSet::new();
        for p in packages {
            routes.insert(tarball_path(p), p.tgz.clone());
            write_cacache_blob(cache.path(), &p.integrity, &p.tgz);
            tarballs.insert(p.integrity);
        }
        routes.insert(BINARY_PATH.to_owned(), BINARY_BODY.to_vec());
        let counter = Arc::clone(&downloads);
        let server = LocalTarballRegistry::serve(move |_| {
            move |path: &str, _head: &str| {
                if path == BINARY_PATH {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        });
        let log = scratch.path().join("scripts.log");
        Self {
            scratch,
            cache,
            store,
            hook,
            log,
            server,
            downloads,
            nodedir: native_nodedir(),
            tarballs,
        }
    }

    /// Writes `.npmrc`, `package.json`, and `package-lock.json` for a project depending on `deps`
    /// with lockfile entries for `packages` at `node_modules/<name>`.
    fn write_project(&self, dir: &Path, deps: &[&Pkg], packages: &[&Pkg], extra: Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.server.url("")),
        )
        .unwrap();
        let dependencies: serde_json::Map<String, Value> = deps
            .iter()
            .map(|p| (p.name.to_owned(), json!(format!("^{}", p.version))))
            .collect();
        let allow: serde_json::Map<String, Value> = packages
            .iter()
            .map(|p| (p.name.to_owned(), json!(true)))
            .collect();
        let mut manifest = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "dependencies": dependencies,
            "allowScripts": allow,
        });
        let mut root = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "dependencies": dependencies,
        });
        let mut lock_packages = serde_json::Map::new();
        if let Some(scripts) = extra.get("scripts") {
            manifest["scripts"] = scripts.clone();
        }
        if let Some(workspaces) = extra.get("workspaces") {
            manifest["workspaces"] = workspaces.clone();
            root["workspaces"] = workspaces.clone();
        }
        if let Some(Value::Object(entries)) = extra.get("lock") {
            lock_packages.extend(entries.clone());
        }
        lock_packages.insert(String::new(), root);
        for p in packages {
            lock_packages.insert(format!("node_modules/{}", p.name), self.lock_entry(p));
        }
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let lock = json!({
            "name": "build-cache-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": lock_packages,
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    }

    /// The lockfile entry of `p`, served by this test's server.
    fn lock_entry(&self, p: &Pkg) -> Value {
        let mut entry = json!({
            "version": p.version,
            "resolved": self.server.url(&tarball_path(p)),
            "integrity": p.integrity.to_sri(),
            "license": "MIT",
        });
        if let Value::Object(fields) = &p.lock {
            entry.as_object_mut().unwrap().extend(fields.clone());
        }
        entry
    }

    fn with_fixture_env(&self, mut cmd: Command) -> Command {
        // macOS `ld` records each object file's mtime in the debug map unless `ZERO_AR_DATE` is
        // set, so two builds of the same addon by plain npm differ byte for byte without it.
        cmd.env("FIXTURE_LOG", &self.log)
            .env("FIXTURE_BINARY_URL", self.server.url(BINARY_PATH))
            .env("ZERO_AR_DATE", "1")
            .env_remove("NPM_REFLINK_BUILD_CACHE");
        if let Some(nodedir) = &self.nodedir {
            cmd.env("npm_config_nodedir", nodedir);
        }
        cmd.args(["ci", "--no-audit", "--no-fund"]);
        cmd
    }

    fn vanilla(&self, dir: &Path) -> Output {
        let cmd = isolated_npm_cmd(dir, self.scratch.path(), self.cache.path());
        self.with_fixture_env(cmd).output().unwrap()
    }

    fn hooked_cmd(&self, dir: &Path) -> Command {
        let cmd = hooked_npm_cmd(
            dir,
            self.scratch.path(),
            self.cache.path(),
            self.store.path(),
            &self.hook,
            true,
        );
        self.with_fixture_env(cmd)
    }

    fn hooked(&self, dir: &Path) -> Output {
        self.hooked_cmd(dir).output().unwrap()
    }

    fn log_lines(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Store Entries that are not a fixture tarball: the built ones.
    fn built_entries(&self) -> usize {
        let mut built = std::collections::BTreeSet::new();
        for dir_rel in ["v2/entries", "v2/writable-entries"] {
            let Ok(shards) = fs::read_dir(self.store.path().join(dir_rel)) else {
                continue;
            };
            for shard in shards {
                let shard = shard.unwrap();
                let prefix = shard.file_name().into_string().unwrap();
                if prefix.starts_with('.') {
                    continue;
                }
                for entry in fs::read_dir(shard.path()).unwrap() {
                    let rest = entry.unwrap().file_name().into_string().unwrap();
                    if rest.starts_with('.') {
                        continue;
                    }
                    let hex = format!("{prefix}{rest}");
                    if !self.tarballs.iter().any(|i| i.hex() == hex) {
                        built.insert(hex);
                    }
                }
            }
        }
        built.len()
    }

    fn secret_exists(&self) -> bool {
        self.store.path().join("v2/git/hmac-key").exists()
    }
}

#[cfg(test)]
fn tarball_path(p: &Pkg) -> String {
    format!("/{0}/-/{0}-{1}.tgz", p.name, p.version)
}

/// The Node installation prefix whose `include/node` headers node-gyp builds against offline, when
/// it and a C toolchain are available. CI requires them.
#[cfg(test)]
fn native_nodedir() -> Option<PathBuf> {
    let out = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    let exec = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let prefix = exec.parent()?.parent()?.to_path_buf();
    let tools = ["python3", "make", "cc"].iter().all(|tool| {
        Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .is_ok_and(|out| out.status.success())
    });
    (tools && prefix.join("include/node/node_api.h").is_file()).then_some(prefix)
}

#[cfg(test)]
fn require_native(env: &Env, test: &str) -> bool {
    if env.nodedir.is_some() {
        return true;
    }
    assert!(
        !require_npm_parity(),
        "{test}: node-gyp needs python3, make, cc, and Node headers"
    );
    eprintln!("skipping {test}: no node-gyp toolchain");
    false
}

/// Whether the worker can save a node-gyp build folder under this process's umask. On macOS, gyp
/// writes `build/gyp-mac-tool` with mode `0o755` whatever the umask, and a hit gives an executable
/// `0o777` minus the umask, so the folder is saved only when that is `0o755`. On Linux gyp writes
/// no tool.
#[cfg(test)]
fn native_build_saveable() -> bool {
    !cfg!(target_os = "macos") || inherited_umask().exec_mode() == 0o755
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

#[cfg(test)]
fn assert_ok(out: &Output, what: &str) {
    assert!(
        out.status.success(),
        "{what} failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(test)]
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[cfg(test)]
fn assert_fast_path(out: &Output, what: &str) {
    assert!(
        stderr(out).contains("fast-path status=done"),
        "{what} must take the Fast-Path:\n{}",
        stderr(out)
    );
}

#[cfg(test)]
impl Env {
    /// Asserts that `dir/node_modules` matches plain npm's tree, and that no file in it that
    /// shares an inode with a Package Store file can be written.
    fn parity(&self, vanilla: &BTreeMap<String, TreeEntry>, dir: &Path) {
        let npm_major = npm_major_version().unwrap_or(11);
        let node_modules = dir.join("node_modules");
        assert_trees_match_npm(vanilla, &snapshot_tree(&node_modules), npm_major < 11);
        assert_store_links_read_only(self.store.path(), &node_modules);
        if self.store.path().join("v2/entries").is_dir()
            || self.store.path().join("v2/writable-entries").is_dir()
        {
            assert_store_entries_published(self.store.path());
        }
    }
}

/// Every file under `dir` that is the same inode as a file under `store` must be read-only, so
/// nothing an install or a script does there can change the Store Entry.
#[cfg(test)]
fn assert_store_links_read_only(store: &Path, dir: &Path) {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    fn walk(dir: &Path, out: &mut Vec<(PathBuf, fs::Metadata)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, out);
            } else if meta.is_file() {
                out.push((path, meta));
            }
        }
    }
    let mut store_files = Vec::new();
    walk(store, &mut store_files);
    let inodes: BTreeSet<(u64, u64)> = store_files
        .iter()
        .map(|(_, meta)| (meta.dev(), meta.ino()))
        .collect();
    let mut files = Vec::new();
    walk(dir, &mut files);
    for (path, meta) in files {
        if inodes.contains(&(meta.dev(), meta.ino())) {
            let mode = meta.permissions().mode() & 0o777;
            assert_eq!(
                mode & 0o222,
                0,
                "`{}` shares an inode with the Package Store and must be read-only, got {mode:#o}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
fn node_eval(dir: &Path, script: &str) -> String {
    let out = Command::new("node")
        .current_dir(dir)
        .args(["-p", script])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn native_addon_build_is_saved_and_served_with_npm_parity() {
    let test = "native_addon_build_is_saved_and_served_with_npm_parity";
    if skip(test) {
        return;
    }
    let header = header_pkg("1.0.0", 42);
    let native = native_pkg();
    let env = Env::new(&[&header, &native]);
    if !require_native(&env, test) {
        return;
    }
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&native], &[&header, &native], json!({}));

    // Plain npm, in the same directory, since node-gyp writes absolute paths into `build/`.
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");
    assert_eq!(env.log_lines(), ["fixture-native"]);
    fs::remove_dir_all(dir.join("node_modules")).unwrap();

    // Cold: the Fast-Path runs node-gyp and the postinstall, then saves the built folder.
    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    if !native_build_saveable() {
        // A hit couldn't reproduce `gyp-mac-tool`'s mode, so nothing is saved, and the next
        // install builds again, as npm does.
        assert!(
            stderr(&out).contains("build save skipped")
                && stderr(&out).contains("gyp-mac-tool` has mode 0o755"),
            "{}",
            stderr(&out)
        );
        env.parity(&vanilla, dir);
        assert_eq!(env.built_entries(), 0);
        let out = env.hooked(dir);
        assert_ok(&out, "second hooked npm ci");
        assert!(stderr(&out).contains("build miss"), "{}", stderr(&out));
        assert_eq!(env.log_lines().len(), 3);
        env.parity(&vanilla, dir);
        return;
    }
    assert!(
        stderr(&out).contains("build save saved node_modules/fixture-native"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        env.log_lines().len(),
        2,
        "the cold install runs the scripts"
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 1);

    // Warm: served from the store, no script runs, and the tree still matches npm's.
    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert_fast_path(&out, "warm hooked npm ci");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-native"),
        "{}",
        stderr(&out)
    );
    assert!(
        !stderr(&out).contains("gyp info"),
        "node-gyp must not run on a hit"
    );
    assert_eq!(env.log_lines().len(), 2, "a hit runs no install script");
    env.parity(&vanilla, dir);
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");

    // Another worktree of the same project shares the build.
    let other = TempDir::new().unwrap();
    env.write_project(other.path(), &[&native], &[&header, &native], json!({}));
    let out = env.hooked(other.path());
    assert_ok(&out, "hooked npm ci in another worktree");
    assert!(stderr(&out).contains("build hit"), "{}", stderr(&out));
    assert_eq!(env.log_lines().len(), 2);
    assert_eq!(node_eval(other.path(), "require('fixture-native')()"), "42");
}

#[test]
fn changed_dependency_graph_misses_and_rebuilds() {
    let test = "changed_dependency_graph_misses_and_rebuilds";
    if skip(test) {
        return;
    }
    let header = header_pkg("1.0.0", 42);
    let header_next = header_pkg("1.0.1", 43);
    let native = native_pkg();
    let env = Env::new(&[&header, &header_next, &native]);
    if !require_native(&env, test) {
        return;
    }
    if !native_build_saveable() {
        eprintln!("skipping {test}: node-gyp builds aren't saved under this umask on macOS");
        return;
    }
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&native], &[&header, &native], json!({}));
    assert_ok(&env.hooked(dir), "cold hooked npm ci");
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");
    assert_eq!(env.log_lines().len(), 1);

    // Only the dependency the build reads changes: the package's own integrity is the same.
    env.write_project(dir, &[&native], &[&header_next, &native], json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 2);

    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with the new header");
    assert!(stderr(&out).contains("build miss"), "{}", stderr(&out));
    assert_eq!(
        env.log_lines().len(),
        3,
        "a changed dependency graph rebuilds"
    );
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "43");
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 2);

    // Back to the first header: its build is still in the store.
    env.write_project(dir, &[&native], &[&header, &native], json!({}));
    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with the first header");
    assert!(stderr(&out).contains("build hit"), "{}", stderr(&out));
    assert_eq!(env.log_lines().len(), 3);
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");
}

#[test]
fn downloaded_binary_is_saved_served_and_keyed_on_node_version() {
    let test = "downloaded_binary_is_saved_served_and_keyed_on_node_version";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let env = Env::new(&[&download]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&download], &[&download], json!({}));

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(
        fs::read(dir.join("node_modules/fixture-download/bin/tool")).unwrap(),
        BINARY_BODY
    );

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    assert_eq!(env.downloads.load(Ordering::SeqCst), 2);
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert!(stderr(&out).contains("build hit"), "{}", stderr(&out));
    assert_eq!(
        env.downloads.load(Ordering::SeqCst),
        2,
        "a hit downloads nothing"
    );
    assert_eq!(env.log_lines().len(), 2);
    env.parity(&vanilla, dir);

    // Another Node version misses. A preload stands in for another Node binary: the key reads
    // `process.versions.node` (and npm's config its `node-version`) in npm's own process.
    let fake = env.scratch.path().join("fake-node-version.cjs");
    fs::write(
        &fake,
        "const v = { ...process.versions, node: '99.1.2' };\n\
Object.defineProperty(process, 'versions', { value: v, configurable: true, enumerable: true });\n\
Object.defineProperty(process, 'version', { value: 'v99.1.2', configurable: true, enumerable: true });\n",
    )
    .unwrap();
    let node_options = format!(
        "--require {} {}",
        fake.display(),
        node_options_for_hook(&env.hook)
    );
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NODE_OPTIONS", &node_options);
    let out = cmd.output().unwrap();
    assert_ok(&out, "hooked npm ci under another Node version");
    assert!(stderr(&out).contains("build miss"), "{}", stderr(&out));
    assert_eq!(env.downloads.load(Ordering::SeqCst), 3);
    assert_eq!(env.log_lines().len(), 3);
    env.parity(&vanilla, dir);
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NODE_OPTIONS", &node_options);
    let out = cmd.output().unwrap();
    assert_ok(&out, "warm hooked npm ci under another Node version");
    assert!(stderr(&out).contains("build hit"), "{}", stderr(&out));
    assert_eq!(env.downloads.load(Ordering::SeqCst), 3);
    assert_eq!(env.built_entries(), 2);
    let writable = assert_store_entries_published(env.store.path());
    let clone_supported = cfg!(target_os = "macos")
        && npm_reflink_fs::probe(env.store.path(), env.store.path())
            .is_ok_and(|c| c.clone_supported);
    if clone_supported {
        assert!(
            writable >= 3,
            "clonefile store should publish both regular and built Store Entries as writable (got {writable})"
        );
    } else {
        assert_eq!(writable, 0);
    }
}

#[test]
fn opt_out_runs_every_script_and_writes_nothing() {
    let test = "opt_out_runs_every_script_and_writes_nothing";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let env = Env::new(&[&download]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&download], &[&download], json!({}));

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));

    for run in 1..=2 {
        let mut cmd = env.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
        let out = cmd.output().unwrap();
        assert_ok(&out, "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert_fast_path(&out, "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert!(!stderr(&out).contains("build "), "{}", stderr(&out));
        assert_eq!(env.downloads.load(Ordering::SeqCst), 1 + run);
        env.parity(&vanilla, dir);
    }
    assert_eq!(env.log_lines().len(), 3);
    assert_eq!(env.built_entries(), 0);
    assert!(
        !env.secret_exists(),
        "the opt-out must not create the key secret"
    );

    // Turning the cache back on saves, and the next install hits.
    assert_ok(&env.hooked(dir), "hooked npm ci");
    assert_eq!(env.built_entries(), 1);
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
    let out = cmd.output().unwrap();
    assert_ok(
        &out,
        "hooked npm ci with NPM_REFLINK_BUILD_CACHE=0 after a save",
    );
    assert_eq!(
        env.log_lines().len(),
        5,
        "the opt-out runs scripts even when a build is saved"
    );
}

#[test]
fn root_and_workspace_scripts_still_run() {
    let test = "root_and_workspace_scripts_still_run";
    if skip(test) {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let env = Env::new(&[&simple]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let log_root =
        "node -e \"require('node:fs').appendFileSync(process.env.FIXTURE_LOG, 'root\\n')\"";
    env.write_project(
        dir,
        &[&simple],
        &[&simple],
        json!({
            "scripts": { "postinstall": log_root },
            "workspaces": ["packages/ws"],
            "lock": {
                "packages/ws": { "name": "ws", "version": "1.0.0" },
                "node_modules/ws": { "resolved": "packages/ws", "link": true },
            },
        }),
    );
    let ws = dir.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -e \"require('node:fs').appendFileSync(process.env.FIXTURE_LOG, 'workspace\\n')\"" }
        }))
        .unwrap(),
    )
    .unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_log = env.log_lines();
    assert_eq!(vanilla_log, ["fixture-simple", "workspace", "root"]);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    env.parity(&vanilla, dir);
    assert_eq!(env.log_lines()[3..], vanilla_log);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-simple"),
        "{}",
        stderr(&out)
    );
    env.parity(&vanilla, dir);
    assert_eq!(
        env.log_lines()[6..],
        ["workspace", "root"],
        "workspace and root scripts run on every install"
    );
    assert_eq!(
        fs::read_to_string(dir.join("node_modules/fixture-simple/out/built.txt")).unwrap(),
        "built\n"
    );
    assert_eq!(env.built_entries(), 1, "only the dependency is saved");
}

#[test]
fn failing_script_saves_nothing() {
    let test = "failing_script_saves_nothing";
    if skip(test) {
        return;
    }
    // npm runs every `install` script, in location order, before any `postinstall`, so this one
    // runs and succeeds before `fixture-fail`'s fails.
    let simple = simple_pkg("fixture-early", "install");
    let fail = failing_pkg();
    let env = Env::new(&[&simple, &fail]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&simple, &fail], &[&simple, &fail], json!({}));

    for attempt in 1..=2 {
        let out = env.hooked(dir);
        assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
        assert_fast_path(&out, "hooked npm ci with a failing script");
        assert_eq!(
            env.log_lines().len(),
            attempt,
            "every attempt runs the scripts"
        );
    }
    assert_eq!(env.built_entries(), 0);
    assert!(
        !env.secret_exists(),
        "a failed install must not create the key secret"
    );
}

/// A project with `fixture-inner@1.0.0` at the top level and `fixture-outer`, whose own
/// `fixture-inner@2.0.0` is nested in its `node_modules`: three packages with install scripts, one
/// nested inside another.
#[cfg(test)]
#[cfg(debug_assertions)]
fn nested_project(env: &Env, dir: &Path, inner: &Pkg, inner_next: &Pkg, outer: &Pkg) {
    let mut nested = env.lock_entry(inner_next);
    nested["hasInstallScript"] = json!(true);
    env.write_project(
        dir,
        &[outer, inner],
        &[inner, outer],
        json!({ "lock": { "node_modules/fixture-outer/node_modules/fixture-inner": nested } }),
    );
}

/// Byte offset of `needle` in `haystack`, failing with the whole output when it isn't there.
#[cfg(test)]
#[cfg(debug_assertions)]
fn position(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found in:\n{haystack}"))
}

// `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` works only in debug builds of the worker (see
// `test_stall` in `worker.rs`), so the tests that use it run only in debug builds too.
#[cfg(debug_assertions)]
#[test]
fn nested_hit_restores_after_its_ancestor() {
    let test = "nested_hit_restores_after_its_ancestor";
    if skip(test) {
        return;
    }
    let inner = built_pkg("fixture-inner", "1.0.0", json!({}));
    let inner_next = built_pkg("fixture-inner", "2.0.0", json!({}));
    let outer = built_pkg(
        "fixture-outer",
        "1.0.0",
        json!({ "fixture-inner": "^2.0.0" }),
    );
    let env = Env::new(&[&inner, &inner_next, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    nested_project(&env, dir, &inner, &inner_next, &outer);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 3, "{}", stderr(&out));

    // The outer restore holds its nested `node_modules` in staging for a while. The nested
    // restore must wait for it, and the disjoint top-level one must not.
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", "nested-moved:700");
    let out = cmd.output().unwrap();
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr(&out);
    for location in [
        "node_modules/fixture-inner",
        "node_modules/fixture-outer",
        "node_modules/fixture-outer/node_modules/fixture-inner",
    ] {
        assert!(err.contains(&format!("build hit {location}\n")), "{err}");
    }
    let outer_hit = position(&err, "build hit node_modules/fixture-outer\n");
    assert!(
        position(
            &err,
            "build restore start node_modules/fixture-outer/node_modules/fixture-inner"
        ) > outer_hit,
        "a nested restore starts only after its ancestor's finished:\n{err}"
    );
    assert!(
        position(&err, "build restore start node_modules/fixture-inner\n") < outer_hit,
        "restores in disjoint trees run in parallel:\n{err}"
    );
    assert_eq!(env.log_lines().len(), 6, "a hit runs no install script");
    env.parity(&vanilla, dir);
}

// `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` works only in debug builds of the worker (see
// `test_stall` in `worker.rs`), so the tests that use it run only in debug builds too.
#[cfg(debug_assertions)]
#[test]
fn interrupted_restore_puts_the_nested_tree_back() {
    let test = "interrupted_restore_puts_the_nested_tree_back";
    if skip(test) {
        return;
    }
    let inner = built_pkg("fixture-inner", "1.0.0", json!({}));
    let inner_next = built_pkg("fixture-inner", "2.0.0", json!({}));
    let outer = built_pkg(
        "fixture-outer",
        "1.0.0",
        json!({ "fixture-inner": "^2.0.0" }),
    );
    let env = Env::new(&[&inner, &inner_next, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    nested_project(&env, dir, &inner, &inner_next, &outer);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_ok(&env.hooked(dir), "cold hooked npm ci");
    assert_eq!(env.built_entries(), 3);
    assert_eq!(env.log_lines().len(), 6);

    let interrupted = |step: &str| {
        let mut cmd = env.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", step)
            .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "3000");
        cmd.output().unwrap()
    };

    // Killed after the outer package's nested `node_modules` moved into staging, before the swap:
    // the hook moves it back, and npm runs the outer and nested scripts as on a miss.
    let out = interrupted("nested-moved");
    assert_ok(&out, "hooked npm ci killed before the swap");
    let err = stderr(&out);
    assert!(
        err.contains("build restore interrupted before the swap"),
        "{err}"
    );
    assert!(
        err.contains("build hit node_modules/fixture-inner\n"),
        "{err}"
    );
    assert!(
        err.contains("build miss (worker unavailable) node_modules/fixture-outer\n"),
        "{err}"
    );
    assert_eq!(
        env.log_lines()[6..],
        ["fixture-outer", "fixture-inner"],
        "the outer and the nested package build again"
    );
    env.parity(&vanilla, dir);

    // Killed after the swap: the restore took effect, so the hook keeps it as a hit and removes
    // the folder it displaced.
    let out = interrupted("swapped");
    assert_ok(&out, "hooked npm ci killed after the swap");
    let err = stderr(&out);
    assert!(
        err.contains("build restore interrupted after the swap"),
        "{err}"
    );
    assert!(
        err.contains("build hit node_modules/fixture-outer\n"),
        "{err}"
    );
    assert_eq!(
        env.log_lines()[8..],
        ["fixture-inner"],
        "only the nested package, whose restore never started, builds again"
    );
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    assert_eq!(env.log_lines().len(), 9, "{}", stderr(&out));
    env.parity(&vanilla, dir);
}

// `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` works only in debug builds of the worker (see
// `test_stall` in `worker.rs`), so the tests that use it run only in debug builds too.
#[cfg(debug_assertions)]
#[test]
fn recovery_never_claims_another_installs_tree() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };

    let test = "recovery_never_claims_another_installs_tree";
    if skip(test) {
        return;
    }
    // `fixture-outer`, the only dependency, holds its own `fixture-inner` nested in its
    // `node_modules`, so its restore moves that tree into staging before the swap.
    let inner = built_pkg("fixture-inner", "2.0.0", json!({}));
    let outer = built_pkg(
        "fixture-outer",
        "1.0.0",
        json!({ "fixture-inner": "^2.0.0" }),
    );
    let env = Env::new(&[&inner, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let nested = env.lock_entry(&inner);
    env.write_project(
        dir,
        &[&outer],
        &[&outer],
        json!({ "lock": { "node_modules/fixture-outer/node_modules/fixture-inner": nested } }),
    );
    // npm 12 runs only the scripts `allowScripts` covers, and the nested package isn't top-level.
    let manifest_path = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["allowScripts"]["fixture-inner"] = json!(true);
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 2, "{}", stderr(&out));
    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    assert_eq!(env.built_entries(), 2, "{}", stderr(&out));
    assert_eq!(env.log_lines().len(), 4);

    // Install A stalls its outer restore after the nested `node_modules` moved into staging,
    // before the swap.
    let a_stderr = env.scratch.path().join("install-a.stderr");
    let mut cmd = env.hooked_cmd(dir);
    cmd.env("NPM_REFLINK_TEST_BUILD_EXTRACT_STALL", "nested-moved")
        .env("NPM_REFLINK_WORKER_TIMEOUT_MS", "120000")
        .stdout(Stdio::null())
        .stderr(fs::File::create(&a_stderr).unwrap());
    let mut install_a = KillOnDrop {
        child: Some(cmd.spawn().unwrap()),
        pid: None,
    };
    let staging_prefix = "fixture-outer.npm-reflink-tmp-";
    let deadline = Instant::now() + Duration::from_secs(60);
    let worker_pid = loop {
        let staged = fs::read_dir(dir.join("node_modules"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .find(|name| {
                name.starts_with(staging_prefix)
                    && dir
                        .join("node_modules")
                        .join(name)
                        .join("node_modules")
                        .is_dir()
            });
        if let Some(name) = staged {
            let tag = &name[staging_prefix.len()..];
            break tag.split_once('-').unwrap().0.parse::<u32>().unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "install A never reached the stall:\n{}",
            fs::read_to_string(&a_stderr).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut worker = KillOnDrop {
        child: None,
        pid: Some(worker_pid),
    };

    // Install B publishes its own tree at the same path, unbuilt, while A is stalled.
    let mut cmd = env.hooked_cmd(dir);
    cmd.arg("--ignore-scripts");
    let out = cmd.output().unwrap();
    assert_ok(&out, "install B");
    assert_fast_path(&out, "install B");
    assert!(
        !dir.join("node_modules/fixture-outer/out").exists(),
        "install B leaves the package unbuilt"
    );

    // A's worker dies. Its restore never swapped, and the folder at `dest` is B's, so recovery
    // must not report a hit: npm runs the scripts on B's folder, as it does whenever another
    // install publishes while this one is running scripts.
    worker.kill();
    let status = install_a.wait();
    let err = fs::read_to_string(&a_stderr).unwrap();
    assert!(status.success(), "install A failed ({status:?}):\n{err}");
    assert!(
        err.contains("build restore interrupted; another install replaced"),
        "{err}"
    );
    assert!(
        err.contains("build miss (worker unavailable) node_modules/fixture-outer\n"),
        "{err}"
    );
    assert!(
        !err.contains("build hit node_modules/fixture-outer\n"),
        "{err}"
    );
    let mut ran = env.log_lines()[4..].to_vec();
    ran.sort();
    assert_eq!(
        ran,
        ["fixture-inner", "fixture-outer"],
        "A runs the scripts B skipped"
    );
    env.parity(&vanilla, dir);
}

/// Kills a process the test started if the test ends before it exits: a child, or a process
/// known only by its pid.
#[cfg(test)]
#[cfg(debug_assertions)]
struct KillOnDrop {
    child: Option<std::process::Child>,
    pid: Option<u32>,
}

#[cfg(test)]
#[cfg(debug_assertions)]
impl KillOnDrop {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = self.pid.take() {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        self.child.take().unwrap().wait().unwrap()
    }
}

#[cfg(test)]
#[cfg(debug_assertions)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.kill();
    }
}

#[test]
fn bin_links_on_a_hit_match_npm() {
    let test = "bin_links_on_a_hit_match_npm";
    if skip(test) {
        return;
    }
    // npm links bins after `preinstall`. `fixture-late-bin`'s target appears in `postinstall`, so
    // npm never links it; `fixture-early-bin`'s is in the tarball.
    let late = bin_pkg("fixture-late-bin", "late-bin", false);
    let early = bin_pkg("fixture-early-bin", "early-bin", true);
    let env = Env::new(&[&late, &early]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&late, &early], &[&early, &late], json!({}));
    let bin = |name: &str| fs::symlink_metadata(dir.join("node_modules/.bin").join(name)).is_ok();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert!(bin("early-bin") && !bin("late-bin"));
    assert_eq!(env.log_lines().len(), 2);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    assert_fast_path(&out, "cold hooked npm ci");
    let err = stderr(&out);
    assert!(
        err.contains("build save saved node_modules/fixture-early-bin"),
        "{err}"
    );
    assert!(
        !err.contains("node_modules/fixture-late-bin"),
        "a package whose bin target a script creates is never cached:\n{err}"
    );
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr(&out);
    assert!(
        err.contains("build hit node_modules/fixture-early-bin"),
        "{err}"
    );
    assert!(!bin("late-bin"), "a hit must not link a bin npm doesn't");
    assert_eq!(
        env.log_lines()[4..],
        ["fixture-late-bin"],
        "only the uncached package runs its scripts"
    );
    env.parity(&vanilla, dir);
}
