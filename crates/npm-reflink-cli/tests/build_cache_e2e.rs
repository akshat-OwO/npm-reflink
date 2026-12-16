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

    fn fixture_env(&self, mut cmd: Command) -> Command {
        // macOS `ld` records each object file's mtime in the debug map unless `ZERO_AR_DATE` is
        // set, so two builds of the same addon by plain npm differ byte for byte without it. The
        // gyp in node-gyp 11.0 (npm 11.0 and 11.1) writes the `Makefile` regeneration
        // dependencies in Python set order, which `PYTHONHASHSEED` fixes.
        cmd.env("FIXTURE_LOG", &self.log)
            .env("FIXTURE_BINARY_URL", self.server.url(BINARY_PATH))
            .env("ZERO_AR_DATE", "1")
            .env("PYTHONHASHSEED", "0")
            .env_remove("NPM_REFLINK_BUILD_CACHE");
        if let Some(nodedir) = &self.nodedir {
            cmd.env("npm_config_nodedir", nodedir);
        }
        cmd
    }

    fn with_fixture_env(&self, cmd: Command) -> Command {
        let mut cmd = self.fixture_env(cmd);
        cmd.args(["ci", "--no-audit", "--no-fund"]);
        cmd
    }

    fn vanilla(&self, dir: &Path) -> Output {
        self.vanilla_with(dir, &[])
    }

    fn vanilla_with(&self, dir: &Path, args: &[&str]) -> Output {
        let cmd = isolated_npm_cmd(dir, self.scratch.path(), self.cache.path());
        self.with_fixture_env(cmd).args(args).output().unwrap()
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
        for dir_rel in ["v2/packages", "v2/writable-packages"] {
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

/// What a failed npm run left: `dir/node_modules` and npm's `npm error` lines without the debug
/// log path, which names each run's log file, and without the lines that name a path in `dir`:
/// npm runs install scripts concurrently, so which package's script fails first varies.
#[cfg(test)]
fn node_modules_and_errors(
    dir: &Path,
    out: &Output,
) -> (Option<BTreeMap<String, TreeEntry>>, Vec<String>) {
    let node_modules = dir.join("node_modules");
    let project = dir.display().to_string();
    let errors: Vec<String> = stderr(out)
        .lines()
        .filter(|line| {
            line.starts_with("npm error")
                && !line.contains("complete log")
                && !line.contains(&project)
        })
        .map(str::to_owned)
        .collect();
    (
        node_modules.exists().then(|| snapshot_tree(&node_modules)),
        errors,
    )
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
        let node_modules = dir.join("node_modules");
        assert_trees_match_npm(
            vanilla,
            &snapshot_tree(&node_modules),
            npm_leaves_empty_scope_dirs(),
        );
        assert_store_links_read_only(self.store.path(), &node_modules);
        if self.store.path().join("v2/packages").is_dir()
            || self.store.path().join("v2/writable-packages").is_dir()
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
    let err = stderr(&out);
    assert!(
        err.contains("build hit node_modules/fixture-simple"),
        "{err}"
    );
    assert!(
        !err.contains("hook npm load"),
        "root and workspace scripts need npm, so it loads up front:\n{err}"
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
fn position(haystack: &str, needle: &str) -> usize {
    haystack
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found in:\n{haystack}"))
}

// `NPM_REFLINK_TEST_BUILD_EXTRACT_STALL` works only in debug builds of the worker (see
// `test_stall` in `worker.rs`), so the tests that use it run only in debug builds too.
#[cfg(debug_assertions)]
#[test]
fn nested_restore_orders_hits_and_recovers_from_interrupted_swaps() {
    let test = "nested_restore_orders_hits_and_recovers_from_interrupted_swaps";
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

    // The warm hit ran no scripts. Interrupt the same restores on either side of the swap.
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

// The build cache on npm's own path: an install the Fast-Path leaves to npm serves and saves
// built Store Entries through the Extract Hook, with the same keys.

#[cfg(test)]
impl Env {
    /// An install that takes npm's path, with the Extract Hook.
    fn npm_path_cmd(&self, dir: &Path) -> Command {
        let mut cmd = self.hooked_cmd(dir);
        cmd.env("NPM_REFLINK_FAST_PATH", "0");
        cmd
    }

    fn npm_path(&self, dir: &Path) -> Output {
        self.npm_path_cmd(dir).output().unwrap()
    }
}

#[cfg(test)]
fn assert_npm_path(out: &Output, what: &str) {
    let err = stderr(out);
    assert!(
        err.contains("extract hook installed") && !err.contains("fast-path status=done"),
        "{what} must take npm's path:\n{err}"
    );
}

/// Adds `names` to the project's `allowScripts`, so npm 12 runs their scripts too.
#[cfg(test)]
fn allow_scripts(dir: &Path, names: &[&str]) {
    let p = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    for name in names {
        manifest["allowScripts"][*name] = json!(true);
    }
    fs::write(&p, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

/// The Hidden Lockfile npm wrote, parsed.
#[cfg(test)]
fn hidden_lockfile(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("node_modules/.package-lock.json")).unwrap()).unwrap()
}

#[test]
fn npm_path_saves_and_serves_builds_with_npm_parity() {
    let test = "npm_path_saves_and_serves_builds_with_npm_parity";
    if !assert_npm_available() {
        return;
    }
    let download = download_pkg();
    let simple = simple_pkg("fixture-simple", "postinstall");
    let late = bin_pkg("fixture-late-bin", "late-bin", false);
    let early = bin_pkg("fixture-early-bin", "early-bin", true);
    let all = [&download, &simple, &late, &early];
    let env = Env::new(&all);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &all, &all, json!({}));
    let bin = |name: &str| fs::symlink_metadata(dir.join("node_modules/.bin").join(name)).is_ok();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let vanilla_stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(env.log_lines().len(), 4);
    assert!(bin("early-bin") && !bin("late-bin"));

    // Cold: npm runs every script, and the worker saves what they built.
    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path install");
    assert_npm_path(&out, "cold npm-path install");
    let err = stderr(&out);
    for saved in ["fixture-download", "fixture-simple", "fixture-early-bin"] {
        assert!(
            err.contains(&format!("build save saved node_modules/{saved}\n")),
            "{test}: {saved} must be saved:\n{err}"
        );
    }
    assert!(
        !err.contains("build save saved node_modules/fixture-late-bin"),
        "a package whose bin target a script creates is never cached:\n{err}"
    );
    assert_eq!(
        env.log_lines().len(),
        8,
        "the cold install runs every script"
    );
    assert_eq!(env.downloads.load(Ordering::SeqCst), 2);
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(env.built_entries(), 3);

    // Warm: served from the store, and only the uncached package runs its scripts.
    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path install");
    assert_npm_path(&out, "warm npm-path install");
    let err = stderr(&out);
    for hit in ["fixture-download", "fixture-simple", "fixture-early-bin"] {
        assert!(
            err.contains(&format!("build hit node_modules/{hit}\n")),
            "{test}: {hit} must hit:\n{err}"
        );
    }
    assert!(!err.contains("without its scripts"), "{err}");
    assert_eq!(env.log_lines()[8..], ["fixture-late-bin"]);
    assert_eq!(
        env.downloads.load(Ordering::SeqCst),
        2,
        "a hit downloads nothing"
    );
    assert!(bin("early-bin") && !bin("late-bin"));
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    // npm prints its own summary, with the same count.
    let added = |s: &str| {
        s.lines()
            .find(|l| l.starts_with("added "))
            .map(|l| l.split(" in ").next().unwrap().to_owned())
    };
    assert_eq!(
        added(&String::from_utf8_lossy(&out.stdout)),
        added(&vanilla_stdout)
    );

    // Another worktree shares the builds.
    let other = TempDir::new().unwrap();
    env.write_project(other.path(), &all, &all, json!({}));
    let out = env.npm_path(other.path());
    assert_ok(&out, "npm-path install in another worktree");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-download"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.log_lines()[9..], ["fixture-late-bin"]);
    assert_eq!(
        fs::read(other.path().join("node_modules/fixture-download/bin/tool")).unwrap(),
        BINARY_BODY
    );
}

#[test]
fn fast_path_and_npm_path_share_builds() {
    let test = "fast_path_and_npm_path_share_builds";
    if skip(test) {
        return;
    }
    let download = download_pkg();
    let simple = simple_pkg("fixture-simple", "postinstall");
    let all = [&download, &simple];

    // The Fast-Path saves, and npm's path serves.
    let env = Env::new(&all);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &all, &all, json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path npm ci");
    assert_fast_path(&out, "Fast-Path npm ci");
    assert!(
        stderr(&out).contains("hook npm load: 2 of 2 scripts still run"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.built_entries(), 2, "{}", stderr(&out));
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path npm ci");
    assert_npm_path(&out, "npm-path npm ci");
    let err = stderr(&out);
    for hit in ["fixture-download", "fixture-simple"] {
        assert!(
            err.contains(&format!("build hit node_modules/{hit}\n")),
            "{err}"
        );
    }
    assert_eq!(env.log_lines().len(), 4, "a hit runs no install script");
    assert_eq!(env.downloads.load(Ordering::SeqCst), 2);
    assert_eq!(env.built_entries(), 2, "npm's path saves no other key");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);

    // npm's path saves, and the Fast-Path serves.
    let env = Env::new(&all);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &all, &all, json!({}));
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path npm ci");
    assert_npm_path(&out, "npm-path npm ci");
    assert_eq!(env.built_entries(), 2, "{}", stderr(&out));
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path npm ci");
    assert_fast_path(&out, "Fast-Path npm ci");
    let err = stderr(&out);
    for hit in ["fixture-download", "fixture-simple"] {
        assert!(
            err.contains(&format!("build hit node_modules/{hit}\n")),
            "{err}"
        );
    }
    if !npm_reports_unreviewed_scripts() {
        assert!(
            err.contains("hook npm load skipped: the build cache served every script"),
            "{err}"
        );
    }
    assert_eq!(env.log_lines().len(), 2);
    assert_eq!(env.downloads.load(Ordering::SeqCst), 1);
    env.parity(&vanilla, dir);
}

/// `load-virtual.js` initializes `node.devOptional = !!(sw.devOptional || sw.dev || sw.optional)`,
/// while `rebuild.js` sets `npm_package_dev_optional = boolEnv(devOptional && !dev && !optional)`
/// and `shrinkwrap.js` omits `devOptional` from `package-lock.json` when `dev || optional` holds.
/// Both the Extract Hook fallback path and the Fast-Path must normalize `devOptional` identically
/// so `devDependencies`, `optionalDependencies`, and true `devOptional` packages share builds
/// across paths in both directions (including across different worktrees and with root scripts).
#[test]
fn fast_path_and_npm_path_share_dev_and_optional_builds() {
    let test = "fast_path_and_npm_path_share_dev_and_optional_builds";
    if skip(test) {
        return;
    }
    let dev_pkg = simple_pkg("fixture-dev-build", "postinstall");
    let opt_pkg = simple_pkg("fixture-opt-build", "postinstall");
    let dev_opt_leaf = simple_pkg("fixture-dev-opt-leaf", "postinstall");
    // True `devOptional` is the overlap of separate `dev` and `optional` trees (`dev: false,
    // optional: false, devOptional: true`).
    let dev_parent = pkg(
        "fixture-dev-parent",
        "1.0.0",
        json!({ "dependencies": { "fixture-dev-opt-leaf": "^1.0.0" } }),
        &[],
        json!({ "dependencies": { "fixture-dev-opt-leaf": "^1.0.0" } }),
    );
    let opt_parent = pkg(
        "fixture-opt-parent",
        "1.0.0",
        json!({ "dependencies": { "fixture-dev-opt-leaf": "^1.0.0" } }),
        &[],
        json!({ "dependencies": { "fixture-dev-opt-leaf": "^1.0.0" } }),
    );
    let all = [&dev_pkg, &opt_pkg, &dev_opt_leaf, &dev_parent, &opt_parent];
    let env = Env::new(&all);

    let write_dev_opt_project = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", env.server.url("")),
        )
        .unwrap();
        let manifest = json!({
            "name": "dev-opt-build-cache-fixture",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -e \"\"" },
            "devDependencies": {
                "fixture-dev-build": "^1.0.0",
                "fixture-dev-parent": "^1.0.0"
            },
            "optionalDependencies": {
                "fixture-opt-build": "^1.0.0",
                "fixture-opt-parent": "^1.0.0"
            },
            "allowScripts": {
                "fixture-dev-build": true,
                "fixture-opt-build": true,
                "fixture-dev-opt-leaf": true
            }
        });
        let mut dev_entry = env.lock_entry(&dev_pkg);
        dev_entry["dev"] = json!(true);
        let mut opt_entry = env.lock_entry(&opt_pkg);
        opt_entry["optional"] = json!(true);
        let mut dev_parent_entry = env.lock_entry(&dev_parent);
        dev_parent_entry["dev"] = json!(true);
        let mut opt_parent_entry = env.lock_entry(&opt_parent);
        opt_parent_entry["optional"] = json!(true);
        let mut leaf_entry = env.lock_entry(&dev_opt_leaf);
        leaf_entry["devOptional"] = json!(true);
        let lock = json!({
            "name": "dev-opt-build-cache-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "dev-opt-build-cache-fixture",
                    "version": "1.0.0",
                    "devDependencies": {
                        "fixture-dev-build": "^1.0.0",
                        "fixture-dev-parent": "^1.0.0"
                    },
                    "optionalDependencies": {
                        "fixture-opt-build": "^1.0.0",
                        "fixture-opt-parent": "^1.0.0"
                    }
                },
                "node_modules/fixture-dev-build": dev_entry,
                "node_modules/fixture-dev-opt-leaf": leaf_entry,
                "node_modules/fixture-dev-parent": dev_parent_entry,
                "node_modules/fixture-opt-build": opt_entry,
                "node_modules/fixture-opt-parent": opt_parent_entry
            }
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    // Baseline with vanilla npm.
    let vanilla_dir = TempDir::new().unwrap();
    write_dev_opt_project(vanilla_dir.path());
    let out = env.vanilla(vanilla_dir.path());
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&vanilla_dir.path().join("node_modules"));
    let vanilla_lock = hidden_lockfile(vanilla_dir.path());
    assert_eq!(env.log_lines().len(), 3);

    // 1. Cold Extract Hook fallback saves all 3 builds in worktree 1.
    let wt1 = TempDir::new().unwrap();
    write_dev_opt_project(wt1.path());
    let out = env.npm_path(wt1.path());
    assert_ok(&out, "cold npm-path install");
    assert_npm_path(&out, "cold npm-path install");
    let err = stderr(&out);
    for pkg in [
        "fixture-dev-build",
        "fixture-opt-build",
        "fixture-dev-opt-leaf",
    ] {
        assert!(
            err.contains(&format!("build save saved node_modules/{pkg}\n")),
            "{test}: {pkg} must be saved on npm path:\n{err}"
        );
    }
    assert_eq!(env.built_entries(), 3, "{err}");
    assert_eq!(env.log_lines().len(), 6);
    env.parity(&vanilla, wt1.path());
    assert_eq!(hidden_lockfile(wt1.path()), vanilla_lock);

    // 2. First warm Fast-Path install in a fresh worktree 2 hits all 3 builds saved on npm's path!
    let wt2 = TempDir::new().unwrap();
    write_dev_opt_project(wt2.path());
    let out = env.hooked(wt2.path());
    assert_ok(&out, "warm Fast-Path install after npm-path cold");
    assert_fast_path(&out, "warm Fast-Path install after npm-path cold");
    let err = stderr(&out);
    for pkg in [
        "fixture-dev-build",
        "fixture-opt-build",
        "fixture-dev-opt-leaf",
    ] {
        assert!(
            err.contains(&format!("build hit node_modules/{pkg}\n")),
            "{test}: {pkg} must hit on Fast-Path after npm-path save:\n{err}"
        );
    }
    assert_eq!(env.built_entries(), 3, "no duplicate keys saved:\n{err}");
    assert_eq!(
        env.log_lines().len(),
        6,
        "hits must not rerun install scripts"
    );
    env.parity(&vanilla, wt2.path());
    assert_eq!(hidden_lockfile(wt2.path()), vanilla_lock);

    // 3. Reverse direction: fresh store seeded on Fast-Path, then served on npm's path.
    let env2 = Env::new(&all);
    let write_dev_opt_project2 = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", env2.server.url("")),
        )
        .unwrap();
        fs::copy(wt1.path().join("package.json"), dir.join("package.json")).unwrap();
        let raw_lock = fs::read_to_string(wt1.path().join("package-lock.json")).unwrap();
        let rewritten = raw_lock.replace(&env.server.url(""), &env2.server.url(""));
        fs::write(dir.join("package-lock.json"), rewritten).unwrap();
    };
    let wt3 = TempDir::new().unwrap();
    write_dev_opt_project2(wt3.path());
    let out = env2.hooked(wt3.path());
    assert_ok(&out, "Fast-Path seed");
    assert_fast_path(&out, "Fast-Path seed");
    assert_eq!(env2.built_entries(), 3, "{}", stderr(&out));
    assert_eq!(env2.log_lines().len(), 3);

    let wt4 = TempDir::new().unwrap();
    write_dev_opt_project2(wt4.path());
    let out = env2.npm_path(wt4.path());
    assert_ok(&out, "npm-path serve after Fast-Path seed");
    assert_npm_path(&out, "npm-path serve after Fast-Path seed");
    let err = stderr(&out);
    for pkg in [
        "fixture-dev-build",
        "fixture-opt-build",
        "fixture-dev-opt-leaf",
    ] {
        assert!(
            err.contains(&format!("build hit node_modules/{pkg}\n")),
            "{test}: {pkg} must hit on npm-path after Fast-Path save:\n{err}"
        );
    }
    assert_eq!(env2.built_entries(), 3, "no duplicate keys saved:\n{err}");
    assert_eq!(
        env2.log_lines().len(),
        3,
        "hits must not rerun install scripts"
    );
    env2.parity(&vanilla, wt4.path());
    assert_eq!(hidden_lockfile(wt4.path()), hidden_lockfile(wt3.path()));
}

/// npm's summary line without its duration.
#[cfg(test)]
fn summary(out: &Output) -> Option<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|line| line.starts_with("added ") || line.starts_with("up to date"))
        .and_then(|line| line.split(" in ").next())
        .map(str::to_owned)
}

/// Whether the active npm reports unreviewed install scripts (npm 11.20+ and 12).
#[cfg(test)]
fn npm_reports_unreviewed_scripts() -> bool {
    npm_major_version().unwrap_or(0) >= 12
        || detect_active_npm_runtime()
            .is_some_and(|(_, npm_dir)| npm_dir.join("lib/utils/check-allow-scripts.js").is_file())
}

/// When every script the Fast-Path planned is a dependency's that the build cache may serve,
/// the hook serves the build cache before npm loads, with npm's config loaded the way npm loads
/// it, and loads npm only for the scripts that missed. An install that hits every build never
/// loads npm, and still matches plain npm: `node_modules`, the Hidden Lockfile, the summary line,
/// the exit code, and a later `npm install` that finds nothing to do.
#[test]
fn fast_path_loads_npm_only_when_a_build_misses() {
    let test = "fast_path_loads_npm_only_when_a_build_misses";
    if skip(test) {
        return;
    }
    let first = simple_pkg("fixture-first", "postinstall");
    let second = simple_pkg("fixture-second", "install");
    let both = [&first, &second];
    let env = Env::new(&both);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &both, &both, json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    let vanilla_summary = summary(&out);
    assert_eq!(env.log_lines().len(), 2);

    // Only the first package: its build misses, so npm loads and runs it, and it is saved.
    let single = TempDir::new().unwrap();
    env.write_project(single.path(), &[&first], &[&first], json!({}));
    let out = env.hooked(single.path());
    assert_ok(&out, "hooked npm ci of the first package");
    assert_fast_path(&out, "hooked npm ci of the first package");
    let err = stderr(&out);
    assert!(
        err.contains("hook npm load: 1 of 1 scripts still run"),
        "{err}"
    );
    assert!(
        err.contains("build save saved node_modules/fixture-first"),
        "{err}"
    );
    assert_eq!(env.log_lines()[2..], ["fixture-first"]);

    // Both: the first hits before npm loads, and npm runs only the second.
    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with one hit and one miss");
    assert_fast_path(&out, "hooked npm ci with one hit and one miss");
    let err = stderr(&out);
    assert!(
        err.contains("build hit node_modules/fixture-first"),
        "{err}"
    );
    assert!(
        err.contains("build miss (not-recorded) node_modules/fixture-second"),
        "{err}"
    );
    assert!(
        err.contains("hook npm load: 1 of 2 scripts still run"),
        "{err}"
    );
    assert!(
        err.contains("build save saved node_modules/fixture-second"),
        "{err}"
    );
    assert!(!err.contains("npm loaded another config"), "{err}");
    assert_eq!(env.log_lines()[3..], ["fixture-second"]);
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(summary(&out), vanilla_summary);
    assert_eq!(env.built_entries(), 2);

    // Every build hits: npm never loads, and no script runs.
    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with every build a hit");
    assert_fast_path(&out, "hooked npm ci with every build a hit");
    let err = stderr(&out);
    assert!(
        err.contains("hook npm load skipped: the build cache served every script"),
        "{err}"
    );
    assert!(
        err.contains("build cache: hits=2 misses=0 saved=0 skipped=0"),
        "{err}"
    );
    assert_eq!(env.log_lines().len(), 4, "a hit runs no script");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(summary(&out), vanilla_summary);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(dir.join("node_modules/fixture-second/out/built.txt")).unwrap(),
        "built\n"
    );

    // `timing` asks npm to write its timing file as it finishes, so npm still loads when every
    // build hits. It is config, so the first install with it misses and saves.
    let timing_files = || {
        fs::read_dir(env.cache.path().join("_logs"))
            .map(|dir| {
                dir.filter(|e| {
                    e.as_ref()
                        .is_ok_and(|e| e.file_name().to_string_lossy().ends_with("-timing.json"))
                })
                .count()
            })
            .unwrap_or(0)
    };
    let npmrc = fs::read_to_string(dir.join(".npmrc")).unwrap();
    fs::write(dir.join(".npmrc"), format!("{npmrc}timing=true\n")).unwrap();
    let out = env.hooked(dir);
    assert_ok(&out, "hooked npm ci with timing=true");
    assert!(
        stderr(&out).contains("hook npm load: 2 of 2 scripts still run (timing)"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.log_lines().len(), 6);
    let before = timing_files();
    let out = env.hooked(dir);
    fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    assert_ok(&out, "hooked npm ci with timing=true and every build a hit");
    assert_fast_path(&out, "hooked npm ci with timing=true and every build a hit");
    let err = stderr(&out);
    assert!(
        err.contains("hook npm load: 0 of 2 scripts still run (timing)"),
        "{err}"
    );
    assert!(
        err.contains("build cache: hits=2 misses=0 saved=0 skipped=0"),
        "{err}"
    );
    assert_eq!(timing_files(), before + 1, "{err}");
    assert_eq!(env.log_lines().len(), 6, "a hit runs no script");
    env.parity(&vanilla, dir);
    assert_eq!(summary(&out), vanilla_summary);
    assert_eq!(out.status.code(), Some(0));

    // The Hidden Lockfile stays newer than every restored folder, so `npm install` has nothing
    // to do.
    let install = hooked_npm_cmd(
        dir,
        env.scratch.path(),
        env.cache.path(),
        env.store.path(),
        &env.hook,
        true,
    );
    let out = env
        .fixture_env(install)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm install after the hits");
    assert!(
        stderr(&out).contains("fast-path status=noop"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.log_lines().len(), 6);

    // npm 11.20+ and 12 report unreviewed scripts through npm's own log, so npm loads.
    if npm_reports_unreviewed_scripts() {
        let p = dir.join("package.json");
        let mut manifest: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("allowScripts");
        fs::write(&p, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        let vanilla_out = env.vanilla(dir);
        assert_ok(&vanilla_out, "vanilla npm ci without allowScripts");
        let vanilla = snapshot_tree(&dir.join("node_modules"));
        let out = env.hooked(dir);
        assert_ok(&out, "hooked npm ci without allowScripts");
        assert_fast_path(&out, "hooked npm ci without allowScripts");
        let err = stderr(&out);
        assert!(!err.contains("hook npm load"), "{err}");
        // npm logs its unknown-config warnings when it runs a command, which the Fast-Path never
        // does with or without this change, so only the script warnings are compared.
        let warnings = |out: &Output| -> Vec<String> {
            stderr(out)
                .lines()
                .filter(|line| line.starts_with("npm warn install-scripts"))
                .map(str::to_owned)
                .collect()
        };
        assert!(!warnings(&vanilla_out).is_empty());
        assert_eq!(warnings(&out), warnings(&vanilla_out));
        env.parity(&vanilla, dir);
    }
}

/// The hook builds a build cache key before npm loads from npm's config loaded with npm's own
/// `@npmcli/config` (`loadNpmConfig`). For every config source (defaults, command-line flags,
/// environment variables, `.npmrc` files at each level, `${VAR}` references, a `scope` without
/// its `@`, `omit=dev` setting `NODE_ENV`), the key's inputs must be byte for byte the ones
/// `npm.load()` gives, whether the hook loaded first in the same process or not, and so must a Git
/// dependency's key config. Otherwise a build saved on one path would miss on another.
#[test]
fn build_cache_config_loaded_before_npm_matches_npm_load() {
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let script = tmp.path().join("keys.cjs");
    fs::write(&script, CONFIG_KEYS_JS).unwrap();
    let scenarios: &[ConfigScenario] = &[
        ("defaults", &["ci"], &[], &[]),
        (
            "flags",
            &[
                "ci",
                "--foreground-scripts",
                "--loglevel=warn",
                "--omit=dev",
                "--fetch-retries=7",
                "--scope=fixture",
            ],
            &[],
            &[],
        ),
        (
            "env",
            &["install", "--include=dev", "--omit=optional"],
            &[
                ("npm_config_fetch_retries", "5"),
                ("NPM_CONFIG_PROGRESS", "false"),
                ("npm_config_empty", ""),
                ("npm_config_not_a_definition", "x"),
                ("NODE_ENV", "production"),
            ],
            &[],
        ),
        (
            "npmrc",
            &["ci"],
            &[("FIXTURE_TOKEN", "token-value")],
            &[
                (
                    "project/.npmrc",
                    "scope=fixture\n@fixture:registry=https://registry.example/\n\
                     //registry.example/:_authToken=${FIXTURE_TOKEN}\nsave-exact=true\n\
                     quoted=\"a value\"\nbefore=2020-01-01\n",
                ),
                ("user.npmrc", "scope=other\nprogress=false\nunicode=false\n"),
                ("global.npmrc", "audit=false\ncolor=false\n"),
            ],
        ),
    ];
    for (name, args, vars, files) in scenarios {
        let root = tmp.path().join(name);
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join("package.json"),
            r#"{"name":"p","version":"1.0.0"}"#,
        )
        .unwrap();
        for file in ["user.npmrc", "global.npmrc"] {
            fs::write(root.join(file), "").unwrap();
        }
        for (rel, content) in *files {
            fs::write(root.join(rel), content).unwrap();
        }
        let run = |mode: &str| {
            let mut cmd = isolated_npm_cmd(&project, &root, &root.join("cache"));
            cmd.env("HOME", &root)
                .env("npm_config_userconfig", root.join("user.npmrc"))
                .env("npm_config_globalconfig", root.join("global.npmrc"));
            for (key, value) in *vars {
                cmd.env(key, value);
            }
            let mut node = Command::new("node");
            node.arg(&script)
                .arg(&hook)
                .arg(&npm_dir)
                .arg(mode)
                .arg("--")
                .args(*args)
                .current_dir(&project);
            for (key, value) in cmd.get_envs() {
                match value {
                    Some(value) => node.env(key, value),
                    None => node.env_remove(key),
                };
            }
            let out = node.output().unwrap();
            assert_ok(&out, &format!("{name} ({mode})"));
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let npm = run("npm");
        let hook_first = run("both");
        let alone = run("hook");
        assert!(npm["npm"]["config"].is_object(), "{name}: {npm}");
        assert_eq!(
            alone["hook"], npm["npm"],
            "{name}: hook alone vs npm.load()"
        );
        assert_eq!(
            hook_first["hook"], npm["npm"],
            "{name}: hook before npm.load() vs npm.load()"
        );
        assert_eq!(
            hook_first["npm"], npm["npm"],
            "{name}: npm.load() after the hook vs npm.load()"
        );
    }
}

/// A name, npm's arguments, environment variables, and files to write, relative to the scenario's
/// folder.
#[cfg(test)]
type ConfigScenario<'a> = (
    &'a str,
    &'a [&'a str],
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'a str)],
);

/// Prints `{ hook, npm }`: the build cache key inputs (config, toolchain, `where`, `umask`,
/// `cache`) and a Git dependency's key config, from `loadNpmConfig` (`hook`), from `npm.load()`
/// (`npm`), or both in that order in one process (`both`).
#[cfg(test)]
const CONFIG_KEYS_JS: &str = r#"'use strict';
const path = require('node:path');
const [hookPath, npmDir, mode] = process.argv.slice(2, 5);
const npmArgs = process.argv.slice(process.argv.indexOf('--') + 1);
process.argv = [process.execPath, path.join(npmDir, 'bin/npm-cli.js'), ...npmArgs];
const hook = require(hookPath);
const npmVersion = require(path.join(npmDir, 'package.json')).version;
const configDir = path.dirname(require.resolve('@npmcli/config', { paths: [npmDir] }));
const parser = {
  parseField: require(path.join(configDir, 'parse-field.js')),
  envReplace: require(path.join(configDir, 'env-replace.js')),
};
const fetcher = {
  resolved: 'git+ssh://git@github.com/o/r.git#0123456789abcdef0123456789abcdef01234567',
  npmInstallCmd: ['install', '--force'],
  npmCliConfig: ['--cache=/fixture-cache', '--prefer-offline=false'],
};
const inputs = (config, flat, env, where) => ({
  config: hook.buildCacheConfig(config, env),
  toolchain: hook.keyToolchain(npmVersion, env),
  where,
  umask: flat.umask,
  cache: flat.cache,
  git: hook.gitChildConfig({ config, ...parser }, fetcher, env),
});
const viaHook = async () => {
  const loaded = await hook.loadNpmConfig({ path, npmDir, npmVersion, command: npmArgs[0] });
  const { config } = loaded.captured;
  return inputs(config, loaded.flat, loaded.env, config.localPrefix);
};
const viaNpm = async () => {
  const Npm = require(path.join(npmDir, 'lib/npm.js'));
  const npm = new Npm();
  await npm.load();
  return inputs(npm.config, npm.flatOptions, process.env, npm.prefix);
};
(async () => {
  const out = {};
  if (mode !== 'npm') {
    out.hook = JSON.parse(hook.canonicalJson(await viaHook()));
  }
  if (mode !== 'hook') {
    out.npm = JSON.parse(hook.canonicalJson(await viaNpm()));
  }
  process.stdout.write(JSON.stringify(out));
  process.exit(0);
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

#[test]
fn npm_path_opt_out_and_ignore_scripts_write_nothing() {
    let test = "npm_path_opt_out_and_ignore_scripts_write_nothing";
    if !assert_npm_available() {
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
        let mut cmd = env.npm_path_cmd(dir);
        cmd.env("NPM_REFLINK_BUILD_CACHE", "0");
        let out = cmd.output().unwrap();
        assert_ok(&out, "npm-path npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert_npm_path(&out, "npm-path npm ci with NPM_REFLINK_BUILD_CACHE=0");
        assert!(
            !stderr(&out).contains("build "),
            "{test}:\n{}",
            stderr(&out)
        );
        assert_eq!(env.downloads.load(Ordering::SeqCst), 1 + run);
        env.parity(&vanilla, dir);
    }
    assert_eq!(env.built_entries(), 0);
    assert!(
        !env.secret_exists(),
        "the opt-out must not create the key secret"
    );

    // `--ignore-scripts`: npm runs no script, so there is nothing to serve or save.
    let out = env.vanilla_with(dir, &["--ignore-scripts"]);
    assert_ok(&out, "vanilla npm ci --ignore-scripts");
    let vanilla_ignored = snapshot_tree(&dir.join("node_modules"));
    for _ in 1..=2 {
        let mut cmd = env.npm_path_cmd(dir);
        cmd.arg("--ignore-scripts");
        let out = cmd.output().unwrap();
        assert_ok(&out, "npm-path npm ci --ignore-scripts");
        assert!(
            !stderr(&out).contains("build "),
            "{test}:\n{}",
            stderr(&out)
        );
        env.parity(&vanilla_ignored, dir);
    }
    assert_eq!(env.downloads.load(Ordering::SeqCst), 3);
    assert_eq!(env.built_entries(), 0);
    assert!(!env.secret_exists());
}

#[test]
fn npm_path_follows_the_script_policy() {
    let test = "npm_path_follows_the_script_policy";
    if !assert_npm_available() {
        return;
    }
    let allowed = simple_pkg("fixture-allowed", "postinstall");
    let denied = simple_pkg("fixture-denied", "postinstall");
    let env = Env::new(&[&allowed, &denied]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&allowed, &denied], &[&allowed, &denied], json!({}));
    let manifest_path = dir.join("package.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["allowScripts"] = json!({ "fixture-allowed": true, "fixture-denied": false });
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // npm 10 runs both; npm 11 and 12 skip the denied one.
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let ran = env.log_lines();
    assert!(ran.contains(&"fixture-allowed".to_owned()), "{ran:?}");

    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path npm ci");
    let err = stderr(&out);
    for name in ["fixture-allowed", "fixture-denied"] {
        assert_eq!(
            err.contains(&format!("build save saved node_modules/{name}\n")),
            ran.contains(&name.to_owned()),
            "{test}: only a package whose scripts npm runs is saved:\n{err}"
        );
    }
    // npm runs the scripts of one phase concurrently, so their order varies.
    let mut cold = env.log_lines()[ran.len()..].to_vec();
    let mut expected = ran.clone();
    cold.sort();
    expected.sort();
    assert_eq!(cold, expected);
    env.parity(&vanilla, dir);

    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path npm ci");
    let err = stderr(&out);
    assert!(
        err.contains("build hit node_modules/fixture-allowed\n"),
        "{err}"
    );
    assert_eq!(
        err.contains("build hit node_modules/fixture-denied\n"),
        ran.contains(&"fixture-denied".to_owned()),
        "{err}"
    );
    assert!(!err.contains("without its scripts"), "{err}");
    assert_eq!(
        env.log_lines().len(),
        2 * ran.len(),
        "every script npm runs hits"
    );
    env.parity(&vanilla, dir);
}

#[test]
fn npm_path_saves_nothing_for_a_failed_optional_dependency() {
    let test = "npm_path_saves_nothing_for_a_failed_optional_dependency";
    if !assert_npm_available() {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let fail = failing_pkg();
    let env = Env::new(&[&simple, &fail]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let mut optional = env.lock_entry(&fail);
    optional["optional"] = json!(true);
    env.write_project(
        dir,
        &[&simple],
        &[&simple],
        json!({ "lock": { "node_modules/fixture-fail": optional } }),
    );
    for (file, root) in [("package.json", None), ("package-lock.json", Some(""))] {
        let p = dir.join(file);
        let mut doc: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        let target = match root {
            Some(key) => &mut doc["packages"][key],
            None => &mut doc,
        };
        target["optionalDependencies"] = json!({ "fixture-fail": "^1.0.0" });
        fs::write(&p, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    }
    allow_scripts(dir, &["fixture-fail"]);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    assert!(!dir.join("node_modules/fixture-fail").exists());

    for run in ["cold", "warm"] {
        let out = env.npm_path(dir);
        assert_ok(&out, &format!("{run} npm-path npm ci"));
        let err = stderr(&out);
        for line in [
            "build save saved node_modules/fixture-fail",
            "build hit node_modules/fixture-fail",
        ] {
            assert!(!err.contains(line), "{test}: {run}:\n{err}");
        }
        env.parity(&vanilla, dir);
        assert_eq!(hidden_lockfile(dir), vanilla_lock);
    }
    assert_eq!(
        env.built_entries(),
        1,
        "only the dependency that built is saved"
    );
    assert_eq!(env.log_lines(), ["fixture-simple", "fixture-simple"]);
}

#[test]
fn npm_path_saves_before_workspace_and_root_scripts() {
    let test = "npm_path_saves_before_workspace_and_root_scripts";
    if !assert_npm_available() {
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
    // The workspace script changes the dependency's build output. A save after it would keep the
    // change, and the next install would apply it twice.
    let ws = dir.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -e \"const fs = require('node:fs'); fs.appendFileSync('../../node_modules/fixture-simple/out/built.txt', 'workspace\\n'); fs.appendFileSync(process.env.FIXTURE_LOG, 'workspace\\n')\"" }
        }))
        .unwrap(),
    )
    .unwrap();
    let built =
        || fs::read_to_string(dir.join("node_modules/fixture-simple/out/built.txt")).unwrap();

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_log = env.log_lines();
    assert_eq!(vanilla_log, ["fixture-simple", "workspace", "root"]);
    assert_eq!(built(), "built\nworkspace\n");

    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path npm ci");
    assert!(
        stderr(&out).contains("build save saved node_modules/fixture-simple\n"),
        "{test}:\n{}",
        stderr(&out)
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.log_lines()[3..], vanilla_log);

    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path npm ci");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-simple\n"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.log_lines()[6..], ["workspace", "root"]);
    assert_eq!(
        built(),
        "built\nworkspace\n",
        "the save came before the workspace script"
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 1, "only the dependency is saved");
}

/// A project whose `postinstall` installs another one (`cd app && npm ci`), as monorepos without
/// workspaces do. The nested npm inherits the outer one's settings as `npm_config_*` and reads them
/// into its `env` layer, so builds share a key only if the key holds what each setting resolved to,
/// not which layer set it. Both directions: the nested install serves what the outer one saved, and
/// an `npm ci` run from a shell in `app` serves what the nested one saved.
#[test]
fn an_install_a_lifecycle_script_runs_shares_builds() {
    let test = "an_install_a_lifecycle_script_runs_shares_builds";
    if skip(test) {
        return;
    }
    let simple = simple_pkg("fixture-simple", "postinstall");
    let other = simple_pkg("fixture-other", "postinstall");
    for npm_path in [false, true] {
        let env = Env::new(&[&simple, &other]);
        let project = TempDir::new().unwrap();
        let dir = project.path();
        let app = dir.join("app");
        // `npm_execpath` keeps the nested install on the npm under test, whatever `PATH` holds.
        env.write_project(
            dir,
            &[&simple],
            &[&simple],
            json!({ "scripts": {
                "postinstall": "cd app && \"$npm_node_execpath\" \"$npm_execpath\" ci --no-audit --no-fund"
            } }),
        );
        env.write_project(&app, &[&simple, &other], &[&simple, &other], json!({}));
        let run = |dir: &Path| {
            if npm_path {
                env.npm_path(dir)
            } else {
                env.hooked(dir)
            }
        };
        let what = |step: &str| {
            format!(
                "{test} ({}): {step}",
                if npm_path { "npm's path" } else { "Fast-Path" }
            )
        };

        let out = run(dir);
        assert_ok(&out, &what("outer install"));
        assert_eq!(
            env.log_lines(),
            ["fixture-simple", "fixture-other"],
            "{}: the nested install serves the outer one's build:\n{}",
            what("outer install"),
            stderr(&out)
        );
        for built in [
            "node_modules/fixture-simple",
            "app/node_modules/fixture-simple",
        ] {
            assert_eq!(
                fs::read_to_string(dir.join(built).join("out/built.txt")).unwrap(),
                "built\n",
                "{}: {built}",
                what("outer install")
            );
        }
        assert_eq!(env.built_entries(), 2, "{}", what("outer install"));

        fs::remove_dir_all(app.join("node_modules")).unwrap();
        let out = run(&app);
        assert_ok(&out, &what("install in app from a shell"));
        assert!(
            stderr(&out).contains("build hit node_modules/fixture-other"),
            "{}: serves the nested install's build:\n{}",
            what("install in app from a shell"),
            stderr(&out)
        );
        assert_eq!(
            env.log_lines().len(),
            2,
            "{}",
            what("install in app from a shell")
        );
        assert_eq!(
            env.built_entries(),
            2,
            "{}",
            what("install in app from a shell")
        );
    }
}

/// `install-strategy=nested` is outside the Fast-Path, so npm installs, and nests every
/// dependency under the package that needs it.
#[test]
fn nested_install_strategy_uses_the_build_cache() {
    let test = "nested_install_strategy_uses_the_build_cache";
    if !assert_npm_available() {
        return;
    }
    let inner = simple_pkg("fixture-inner", "postinstall");
    let outer = outer_pkg();
    let env = Env::new(&[&inner, &outer]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&outer], &[&outer], json!({}));
    let mut nested = env.lock_entry(&inner);
    nested["hasInstallScript"] = json!(true);
    let lock_path = dir.join("package-lock.json");
    let mut lock: Value = serde_json::from_slice(&fs::read(&lock_path).unwrap()).unwrap();
    lock["packages"]["node_modules/fixture-outer/node_modules/fixture-inner"] = nested;
    fs::write(&lock_path, serde_json::to_vec_pretty(&lock).unwrap()).unwrap();
    fs::write(
        dir.join(".npmrc"),
        format!(
            "registry={}/\ninstall-strategy=nested\n",
            env.server.url("")
        ),
    )
    .unwrap();
    allow_scripts(dir, &["fixture-inner"]);

    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    assert_eq!(env.log_lines().len(), 2);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    let err = stderr(&out);
    assert!(
        err.contains("install-strategy"),
        "{test}: must fall back:\n{err}"
    );
    for saved in ["fixture-outer", "fixture-outer/node_modules/fixture-inner"] {
        assert!(
            err.contains(&format!("build save saved node_modules/{saved}\n")),
            "{err}"
        );
    }
    env.parity(&vanilla, dir);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr(&out);
    let outer_hit = position(&err, "build hit node_modules/fixture-outer\n");
    assert!(
        position(
            &err,
            "build restore start node_modules/fixture-outer/node_modules/fixture-inner"
        ) > outer_hit,
        "a nested restore starts only after its ancestor's finished:\n{err}"
    );
    assert!(
        err.contains("build hit node_modules/fixture-outer/node_modules/fixture-inner\n"),
        "{err}"
    );
    assert_eq!(env.log_lines().len(), 4, "a hit runs no install script");
    env.parity(&vanilla, dir);
}

/// `fixture-outer@1.0.0`, depending on `fixture-inner`, whose `install` script logs and writes
/// `outer.txt`.
#[cfg(test)]
fn outer_pkg() -> Pkg {
    pkg(
        "fixture-outer",
        "1.0.0",
        json!({
            "dependencies": { "fixture-inner": "^1.0.0" },
            "scripts": { "install": "node build.js" },
        }),
        &[(
            "build.js",
            format!("{LOG_JS}require('node:fs').writeFileSync('outer.txt', 'outer\\n');\n")
                .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-inner": "^1.0.0" } }),
    )
}

/// `install-strategy=linked` puts each package in `node_modules/.store` and links its dependencies
/// next to it. On modern npm 11 and 12+, the Fast-Path Install handles it directly and shares
/// Built Store Entries with the Extract Hook (`NPM_REFLINK_FAST_PATH=0`). On npm 10, it falls back
/// to npm + Extract Hook and still saves and serves Built Store Entries.
#[test]
fn linked_install_strategy_uses_the_build_cache() {
    let test = "linked_install_strategy_uses_the_build_cache";
    if !assert_npm_available() {
        return;
    }
    let modern_linked = common::active_npm_supports_modern_linked_layout();
    let inner = simple_pkg("fixture-inner", "postinstall");
    let outer = outer_pkg();
    let early = bin_pkg("fixture-early-bin", "early-bin", true);
    let env = Env::new(&[&inner, &outer, &early]);
    let linked = |dir: &Path| {
        env.write_project(dir, &[&outer, &early], &[&outer, &inner, &early], json!({}));
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\ninstall-strategy=linked\n",
                env.server.url("")
            ),
        )
        .unwrap();
    };
    let project = TempDir::new().unwrap();
    let dir = project.path();
    linked(dir);
    let saved = |err: &str| err.matches("build save saved ").count();
    let hits = |err: &str| err.matches("build hit ").count();

    let out = env.vanilla(dir);
    if !out.status.success() && !modern_linked {
        // npm 11.1's `linked` reifier runs a store package's script twice in its store
        // folder, and a second run fails. The hook leaves the install to npm, which fails
        // the same way from the same project.
        let first = node_modules_and_errors(dir, &out);
        if dir.join("node_modules").exists() {
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
        }
        let hooked = env.hooked(dir);
        assert!(
            stderr(&hooked).contains("install-strategy")
                && !stderr(&hooked).contains("fast-path status=done"),
            "{test}: must fall back on npm without modern linked layout:\n{}",
            stderr(&hooked)
        );
        assert_eq!(hooked.status.code(), out.status.code(), "{test}: exit code");
        assert_eq!(node_modules_and_errors(dir, &hooked), first, "{test}");
        return;
    }
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let vanilla_lock = hidden_lockfile(dir);
    assert_eq!(env.log_lines().len(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "cold hooked npm ci");
    let err = stderr(&out);
    if modern_linked {
        assert!(
            err.contains("fast-path status=done"),
            "{test}: expected Fast-Path Install on modern linked npm:\n{err}"
        );
    } else {
        assert!(
            err.contains("install-strategy"),
            "{test}: must fall back on npm without modern linked layout:\n{err}"
        );
    }
    assert_eq!(saved(&err), 3, "{test}: every build is saved:\n{err}");
    assert_eq!(
        env.log_lines().len(),
        6,
        "the cold install runs every script"
    );
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);
    assert_eq!(env.built_entries(), 3);

    let out = env.hooked(dir);
    assert_ok(&out, "warm hooked npm ci");
    let err = stderr(&out);
    if modern_linked {
        assert!(
            err.contains("fast-path status=done"),
            "{test}: expected Fast-Path Install on warm linked npm ci:\n{err}"
        );
    }
    assert_eq!(hits(&err), 3, "{test}: every build hits:\n{err}");
    assert!(!err.contains("without its scripts"), "{err}");
    assert_eq!(env.log_lines().len(), 6, "a hit runs no install script");
    env.parity(&vanilla, dir);
    assert_eq!(hidden_lockfile(dir), vanilla_lock);

    // Another worktree shares the builds.
    let other = TempDir::new().unwrap();
    linked(other.path());
    let out = env.hooked(other.path());
    assert_ok(&out, "hooked npm ci in another worktree");
    assert_eq!(hits(&stderr(&out)), 3, "{}", stderr(&out));
    assert_eq!(env.log_lines().len(), 6);
    env.parity(&vanilla, other.path());

    // Extract Hook (`NPM_REFLINK_FAST_PATH=0`) shares the exact same Built Store Entries saved by
    // the Fast-Path Install.
    if modern_linked {
        let extract_only = TempDir::new().unwrap();
        linked(extract_only.path());
        let out = env
            .hooked_cmd(extract_only.path())
            .env("NPM_REFLINK_FAST_PATH", "0")
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert_ok(&out, "extract-hook linked npm ci sharing fast-path builds");
        let err = stderr(&out);
        assert_eq!(
            hits(&err),
            3,
            "{test}: Extract Hook must hit all 3 Built Store Entries saved by Fast-Path:\n{err}"
        );
        assert_eq!(env.log_lines().len(), 6, "shared build hits run no scripts");
        env.parity(&vanilla, extract_only.path());
        assert_eq!(hidden_lockfile(extract_only.path()), vanilla_lock);
    }
}

/// Under `install-strategy=linked`, Arborist links an optional peer declared only in
/// `peerDependenciesMeta` when the tree provides it, so a build warmed without the peer must miss
/// once the peer is installed, on both install paths, while builds with the same peer graph share.
#[test]
fn linked_metadata_only_optional_peer_keys_the_build() {
    let test = "linked_metadata_only_optional_peer_keys_the_build";
    if !assert_npm_available() || !common::active_npm_supports_modern_linked_layout() {
        return;
    }
    let meta = json!({ "fixture-meta-peer": { "optional": true } });
    let consumer = pkg(
        "fixture-peer-consumer",
        "1.0.0",
        json!({
            "peerDependenciesMeta": meta,
            "scripts": { "postinstall": "node build.js" },
        }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}let seen = 'absent';\n\
try {{ require.resolve('fixture-meta-peer'); seen = 'present'; }} catch {{}}\n\
require('node:fs').writeFileSync('peer.txt', seen + '\\n');\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "peerDependenciesMeta": meta }),
    );
    let peer = pkg(
        "fixture-meta-peer",
        "1.0.0",
        json!({}),
        &[("index.js", b"module.exports = 'peer';\n", 0o644)],
        json!({}),
    );
    let peer_txt = |dir: &Path| {
        let store = dir.join("node_modules/.store");
        let container = fs::read_dir(&store)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .find(|name| name.starts_with("fixture-peer-consumer@"))
            .unwrap();
        fs::read_to_string(
            store
                .join(container)
                .join("node_modules/fixture-peer-consumer/peer.txt"),
        )
        .unwrap()
    };
    let hits = |out: &Output| stderr(out).matches("build hit ").count();

    for npm_path in [false, true] {
        let mode = if npm_path { "npm path" } else { "Fast-Path" };
        let env = Env::new(&[&consumer, &peer]);
        let project = |with_peer: bool| {
            let dir = TempDir::new().unwrap();
            let deps: Vec<&Pkg> = if with_peer {
                vec![&consumer, &peer]
            } else {
                vec![&consumer]
            };
            env.write_project(dir.path(), &deps, &deps, json!({}));
            fs::write(
                dir.path().join(".npmrc"),
                format!(
                    "registry={}/\ninstall-strategy=linked\n",
                    env.server.url("")
                ),
            )
            .unwrap();
            dir
        };
        let install = |dir: &Path| {
            let out = if npm_path {
                env.npm_path(dir)
            } else {
                env.hooked(dir)
            };
            assert_ok(&out, &format!("{test}: hooked npm ci ({mode})"));
            if npm_path {
                assert_npm_path(&out, test);
            } else {
                assert_fast_path(&out, test);
            }
            out
        };

        let vanilla_present = project(true);
        assert_ok(&env.vanilla(vanilla_present.path()), "vanilla npm ci");
        assert_eq!(peer_txt(vanilla_present.path()), "present\n");
        let vanilla = snapshot_tree(&vanilla_present.path().join("node_modules"));

        // Warm the Build Cache without the peer.
        let absent = project(false);
        install(absent.path());
        assert_eq!(peer_txt(absent.path()), "absent\n", "{test} ({mode})");

        // With the peer installed, the build misses and runs again, as plain npm does.
        let present = project(true);
        let out = install(present.path());
        assert_eq!(
            hits(&out),
            0,
            "{test} ({mode}): must miss:\n{}",
            stderr(&out)
        );
        assert_eq!(peer_txt(present.path()), "present\n", "{test} ({mode})");
        env.parity(&vanilla, present.path());

        // The same peer graph shares the build, from either install path.
        let again = project(true);
        let out = install(again.path());
        assert_eq!(
            hits(&out),
            1,
            "{test} ({mode}): must hit:\n{}",
            stderr(&out)
        );
        env.parity(&vanilla, again.path());
        let other = project(true);
        let out = if npm_path {
            env.hooked(other.path())
        } else {
            env.npm_path(other.path())
        };
        assert_ok(&out, &format!("{test}: other install path ({mode})"));
        assert_eq!(
            hits(&out),
            1,
            "{test} ({mode}): other path must hit:\n{}",
            stderr(&out)
        );
        env.parity(&vanilla, other.path());
    }
}

/// A dependency kept from an earlier install was never built by this one, and may never have
/// been: `--ignore-scripts` installed it. Its `install` script runs before the dependent's
/// `postinstall`, so a clean install always sees its build. A package that reads what it builds misses, as plain npm
/// runs its script against the unbuilt dependency.
#[test]
fn npm_path_never_serves_over_a_kept_unbuilt_dependency() {
    let test = "npm_path_never_serves_over_a_kept_unbuilt_dependency";
    if !assert_npm_available() {
        return;
    }
    let dep = simple_pkg("fixture-dep", "install");
    let user = pkg(
        "fixture-user",
        "1.0.0",
        json!({
            "dependencies": { "fixture-dep": "^1.0.0" },
            "scripts": { "postinstall": "node build.js" },
        }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}const fs = require('node:fs');\n\
const path = require('node:path');\n\
const dep = path.dirname(require.resolve('fixture-dep/package.json'));\n\
fs.mkdirSync('out');\n\
fs.writeFileSync('out/seen.txt', fs.existsSync(path.join(dep, 'out/built.txt')) ? 'built\\n' : 'missing\\n');\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-dep": "^1.0.0" } }),
    );
    let env = Env::new(&[&dep, &user]);
    let seen = |dir: &Path| {
        fs::read_to_string(dir.join("node_modules/fixture-user/out/seen.txt")).unwrap()
    };
    let install = |dir: &Path, hooked: bool| {
        let cmd = if hooked {
            let mut cmd = hooked_npm_cmd(
                dir,
                env.scratch.path(),
                env.cache.path(),
                env.store.path(),
                &env.hook,
                true,
            );
            cmd.env("NPM_REFLINK_FAST_PATH", "0");
            cmd
        } else {
            isolated_npm_cmd(dir, env.scratch.path(), env.cache.path())
        };
        env.fixture_env(cmd)
            .args(["install", "--no-audit", "--no-fund"])
            .output()
            .unwrap()
    };

    // Seed the cache with clean builds of both.
    let seed = TempDir::new().unwrap();
    env.write_project(seed.path(), &[&user], &[&user, &dep], json!({}));
    let out = env.npm_path(seed.path());
    assert_ok(&out, "seeding npm-path install");
    assert_eq!(
        stderr(&out).matches("build save saved ").count(),
        2,
        "{}",
        stderr(&out)
    );
    assert_eq!(seen(seed.path()), "built\n");

    // Install both without scripts, then add `fixture-user` back with scripts on.
    let vanilla_dir = TempDir::new().unwrap();
    let hooked_dir = TempDir::new().unwrap();
    for (dir, hooked) in [(vanilla_dir.path(), false), (hooked_dir.path(), true)] {
        env.write_project(dir, &[&user], &[&user, &dep], json!({}));
        let out = if hooked {
            env.npm_path_cmd(dir)
                .arg("--ignore-scripts")
                .output()
                .unwrap()
        } else {
            env.vanilla_with(dir, &["--ignore-scripts"])
        };
        assert_ok(&out, "npm ci --ignore-scripts");
        fs::remove_dir_all(dir.join("node_modules/fixture-user")).unwrap();
        let out = install(dir, hooked);
        assert_ok(&out, "npm install");
        assert_eq!(
            seen(dir),
            "missing\n",
            "{test}: hooked={hooked}:\n{}",
            stderr(&out)
        );
        if hooked {
            let err = stderr(&out);
            assert!(
                !err.contains("build hit node_modules/fixture-user"),
                "{test}:\n{err}"
            );
            assert!(
                !err.contains("build save saved node_modules/fixture-user"),
                "{test}:\n{err}"
            );
        }
    }
    env.parity(
        &snapshot_tree(&vanilla_dir.path().join("node_modules")),
        hooked_dir.path(),
    );
}

/// npm makes a bin target executable between `preinstall` and `install`, and a script that later
/// changes that mode leaves a folder whose final mode a hit would show to scripts that, with
/// npm, see the executable one. Neither path saves it, so a dependent that runs the bin from its
/// `install` script works as with npm.
#[test]
fn a_bin_whose_mode_a_script_changes_is_never_saved() {
    let test = "a_bin_whose_mode_a_script_changes_is_never_saved";
    if !assert_npm_available() {
        return;
    }
    let tool = pkg(
        "fixture-chmod-bin",
        "1.0.0",
        json!({
            "bin": { "chmod-bin": "bin/chmod-bin.js" },
            "scripts": { "postinstall": "node build.js" },
        }),
        &[
            (
                "bin/chmod-bin.js",
                b"#!/usr/bin/env node\nconsole.log('tool ran');\n",
                0o755,
            ),
            (
                "build.js",
                format!(
                    "{LOG_JS}require('node:fs').chmodSync('bin/chmod-bin.js', 0o666 & ~process.umask());\n"
                )
                .as_bytes(),
                0o644,
            ),
        ],
        json!({ "hasInstallScript": true, "bin": { "chmod-bin": "bin/chmod-bin.js" } }),
    );
    let user = pkg(
        "fixture-bin-user",
        "1.0.0",
        json!({
            "dependencies": { "fixture-chmod-bin": "^1.0.0" },
            "scripts": { "install": "node build.js" },
        }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}const out = require('node:child_process')\n\
  .execFileSync(require.resolve('fixture-chmod-bin/bin/chmod-bin.js'));\n\
require('node:fs').writeFileSync('ran.txt', out);\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-chmod-bin": "^1.0.0" } }),
    );
    let env = Env::new(&[&tool, &user]);
    let skipped = "build save skipped (a script changed bin target ";

    // The tool alone, on npm's path and on the Fast-Path.
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&tool], &[&tool], json!({}));
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));
    let out = env.npm_path(dir);
    assert_ok(&out, "npm-path install");
    assert!(stderr(&out).contains(skipped), "{test}:\n{}", stderr(&out));
    env.parity(&vanilla, dir);
    let out = env.hooked(dir);
    assert_ok(&out, "Fast-Path install");
    assert_fast_path(&out, "Fast-Path install");
    assert!(stderr(&out).contains(skipped), "{test}:\n{}", stderr(&out));
    env.parity(&vanilla, dir);
    assert_eq!(env.built_entries(), 0);

    // A new dependent runs the tool from its `install` script, before the tool's `postinstall`.
    let with_user =
        |dir: &Path| env.write_project(dir, &[&tool, &user], &[&tool, &user], json!({}));
    let vanilla_dir = TempDir::new().unwrap();
    with_user(vanilla_dir.path());
    let out = env.vanilla(vanilla_dir.path());
    assert_ok(&out, "vanilla npm ci with a dependent");
    let vanilla = snapshot_tree(&vanilla_dir.path().join("node_modules"));
    let hooked = TempDir::new().unwrap();
    with_user(hooked.path());
    let out = env.npm_path(hooked.path());
    assert_ok(&out, "npm-path install with a dependent");
    assert_eq!(
        fs::read_to_string(hooked.path().join("node_modules/fixture-bin-user/ran.txt")).unwrap(),
        "tool ran\n"
    );
    env.parity(&vanilla, hooked.path());
}

#[test]
fn npm_path_saves_and_serves_a_native_addon() {
    let test = "npm_path_saves_and_serves_a_native_addon";
    if skip(test) {
        return;
    }
    let header = header_pkg("1.0.0", 42);
    let native = native_pkg();
    let env = Env::new(&[&header, &native]);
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
    let out = env.vanilla(dir);
    assert_ok(&out, "vanilla npm ci");
    let vanilla = snapshot_tree(&dir.join("node_modules"));

    // npm runs node-gyp's implicit `install` and the `postinstall`; the worker saves the result.
    let out = env.npm_path(dir);
    assert_ok(&out, "cold npm-path npm ci");
    assert!(
        stderr(&out).contains("build save saved node_modules/fixture-native\n"),
        "{}",
        stderr(&out)
    );
    env.parity(&vanilla, dir);
    assert_eq!(env.log_lines().len(), 2);

    // The Fast-Path serves it in another worktree, and npm's path serves it here.
    let other = TempDir::new().unwrap();
    env.write_project(other.path(), &[&native], &[&header, &native], json!({}));
    let out = env.hooked(other.path());
    assert_ok(&out, "Fast-Path npm ci in another worktree");
    assert_fast_path(&out, "Fast-Path npm ci in another worktree");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-native\n"),
        "{}",
        stderr(&out)
    );
    assert_eq!(node_eval(other.path(), "require('fixture-native')()"), "42");
    let out = env.npm_path(dir);
    assert_ok(&out, "warm npm-path npm ci");
    assert!(
        stderr(&out).contains("build hit node_modules/fixture-native\n"),
        "{}",
        stderr(&out)
    );
    assert!(
        !stderr(&out).contains("gyp info"),
        "node-gyp must not run on a hit"
    );
    assert_eq!(env.log_lines().len(), 2, "a hit runs no install script");
    assert_eq!(node_eval(dir, "require('fixture-native')()"), "42");
    env.parity(&vanilla, dir);
}
