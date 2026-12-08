//! End-to-end tests for the Packument Index (ADR 0006): warm resolving installs (`npm install`
//! without a lockfile, `npm install <pkg>`, out-of-date lockfile, `--prefer-online` 304
//! revalidation, republish 200 invalidation), corruption/missing fallbacks, and the off switch.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{Read as _, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::{
    cacache::content_path,
    packument_index::{PACKUMENT_INDEX_DIR, PackumentIndexStore, build_from_bytes},
    store::{Integrity, STORE_VERSION_DIR},
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha512};
use tempfile::TempDir;

#[cfg(test)]
#[derive(Clone)]
struct RouteEntry {
    body: Vec<u8>,
    etag: String,
}

#[cfg(test)]
type RequestEntry = (String, Option<String>, u16);

#[cfg(test)]
struct CacheableRegistry {
    base_url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    routes: Arc<Mutex<BTreeMap<String, RouteEntry>>>,
    requests: Arc<Mutex<Vec<RequestEntry>>>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(test)]
impl CacheableRegistry {
    fn start(build: impl FnOnce(&str) -> BTreeMap<String, RouteEntry>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let routes = Arc::new(Mutex::new(build(&base_url)));
        let requests: Arc<Mutex<Vec<RequestEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let routes_bg = Arc::clone(&routes);
        let reqs_bg = Arc::clone(&requests);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let if_none_match = req.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.eq_ignore_ascii_case("if-none-match") {
                        Some(v.trim().to_owned())
                    } else {
                        None
                    }
                });

                let entry = routes_bg.lock().unwrap().get(&path).cloned();
                match entry {
                    Some(entry) if if_none_match.as_deref() == Some(entry.etag.as_str()) => {
                        reqs_bg.lock().unwrap().push((path, if_none_match, 304));
                        let header = format!(
                            "HTTP/1.1 304 Not Modified\r\nETag: {}\r\nCache-Control: public, max-age=300\r\nConnection: close\r\n\r\n",
                            entry.etag
                        );
                        let _ = stream.write_all(header.as_bytes());
                    }
                    Some(entry) => {
                        reqs_bg
                            .lock()
                            .unwrap()
                            .push((path.clone(), if_none_match, 200));
                        let content_type = if path.ends_with(".tgz") {
                            "application/octet-stream"
                        } else {
                            "application/json"
                        };
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nETag: {}\r\nCache-Control: public, max-age=300\r\nConnection: close\r\n\r\n",
                            entry.body.len(),
                            entry.etag
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&entry.body);
                    }
                    None => {
                        reqs_bg.lock().unwrap().push((path, if_none_match, 404));
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            }
        });

        Self {
            base_url,
            addr,
            stop,
            routes,
            requests,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn take_requests(&self) -> Vec<(String, Option<String>, u16)> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn set_route(&self, path: impl Into<String>, entry: RouteEntry) {
        self.routes.lock().unwrap().insert(path.into(), entry);
    }
}

impl Drop for CacheableRegistry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
struct Fixture {
    scratch: TempDir,
    registry: CacheableRegistry,
    hook: PathBuf,
}

#[cfg(test)]
fn make_pkg_tarball(
    name: &str,
    version: &str,
    extra_pkg_fields: &Value,
    extra_files: &[(&str, &[u8], u32)],
) -> (Vec<u8>, Integrity, Value) {
    let mut pkg = json!({
        "name": name,
        "version": version,
        "license": "MIT",
        "funding": { "type": "opencollective", "url": "https://example.test/fund" },
    });
    if let Value::Object(fields) = extra_pkg_fields {
        for (k, v) in fields {
            pkg[k] = v.clone();
        }
    }
    let pkg_text = serde_json::to_string(&pkg).unwrap();
    let index_js = format!("module.exports = '{name}@{version}';\n");
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("package.json", pkg_text.as_bytes(), 0o644),
        ("index.js", index_js.as_bytes(), 0o644),
    ];
    files.extend_from_slice(extra_files);
    let (tgz, integrity) = build_tgz(&files);
    (tgz, integrity, pkg)
}

#[cfg(test)]
impl Fixture {
    fn new() -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let registry = CacheableRegistry::start(|base| {
            let mut routes = BTreeMap::new();

            // `alpha`: 1.0.0 (good), 1.1.0 (deprecated), 1.2.0 (incompatible engine >=999.0.0)
            // Under `^1.0.0`, `npm-pick-manifest` must skip 1.2.0 (engine) and 1.1.0 (deprecated)
            // and pick 1.0.0!
            let mut alpha_versions = serde_json::Map::new();
            for (ver, extra, files) in [
                (
                    "1.0.0",
                    json!({
                        "bin": "./cli.js",
                        "dependencies": { "beta": "^1.0.0", "old-dep": "^1.0.0" },
                        "engines": { "node": ">=12" },
                    }),
                    vec![(
                        "cli.js",
                        b"#!/usr/bin/env node\nconsole.log('alpha');\n".as_slice(),
                        0o755,
                    )],
                ),
                (
                    "1.1.0",
                    json!({
                        "deprecated": "broken release, avoid",
                        "dependencies": { "beta": "^1.0.0" },
                        "engines": { "node": ">=12" },
                    }),
                    vec![],
                ),
                (
                    "1.2.0",
                    json!({
                        "dependencies": { "beta": "^1.0.0" },
                        "engines": { "node": ">=999.0.0" },
                    }),
                    vec![],
                ),
            ] {
                let (tgz, integrity, mut mani) = make_pkg_tarball("alpha", ver, &extra, &files);
                let path = format!("/alpha/-/alpha-{ver}.tgz");
                mani["dist"] = json!({
                    "tarball": format!("{base}{path}"),
                    "integrity": integrity.to_sri(),
                });
                routes.insert(
                    path,
                    RouteEntry {
                        body: tgz,
                        etag: format!("\"alpha-{ver}\""),
                    },
                );
                alpha_versions.insert(ver.to_owned(), mani);
            }
            let alpha_pack = json!({
                "_id": "alpha",
                "name": "alpha",
                "dist-tags": { "latest": "1.2.0" },
                "versions": alpha_versions,
                "time": {
                    "1.0.0": "2023-01-01T00:00:00.000Z",
                    "1.1.0": "2023-06-01T00:00:00.000Z",
                    "1.2.0": "2024-01-01T00:00:00.000Z",
                },
                "readme": "alpha package readme with \"quotes\" and { braces }",
            });
            routes.insert(
                "/alpha".to_owned(),
                RouteEntry {
                    body: serde_json::to_vec(&alpha_pack).unwrap(),
                    etag: "\"alpha-v1\"".to_owned(),
                },
            );

            // `beta`: 1.0.0 and 1.1.0 (fresh)
            let mut beta_versions = serde_json::Map::new();
            for ver in ["1.0.0", "1.1.0"] {
                let (tgz, integrity, mut mani) = make_pkg_tarball("beta", ver, &json!({}), &[]);
                let path = format!("/beta/-/beta-{ver}.tgz");
                mani["dist"] = json!({
                    "tarball": format!("{base}{path}"),
                    "integrity": integrity.to_sri(),
                });
                routes.insert(
                    path,
                    RouteEntry {
                        body: tgz,
                        etag: format!("\"beta-{ver}\""),
                    },
                );
                beta_versions.insert(ver.to_owned(), mani);
            }
            let beta_pack = json!({
                "name": "beta",
                "dist-tags": { "latest": "1.1.0" },
                "versions": beta_versions,
                "time": {
                    "1.0.0": "2022-01-01T00:00:00.000Z",
                    "1.1.0": "2024-02-01T00:00:00.000Z",
                },
            });
            routes.insert(
                "/beta".to_owned(),
                RouteEntry {
                    body: serde_json::to_vec(&beta_pack).unwrap(),
                    etag: "\"beta-v1\"".to_owned(),
                },
            );

            // `old-dep`: only version 1.0.0, which IS deprecated (must emit deprecation warning!).
            let (tgz, integrity, mut old_mani) = make_pkg_tarball(
                "old-dep",
                "1.0.0",
                &json!({ "deprecated": "use new-dep instead" }),
                &[],
            );
            let old_path = "/old-dep/-/old-dep-1.0.0.tgz";
            old_mani["dist"] = json!({
                "tarball": format!("{base}{old_path}"),
                "integrity": integrity.to_sri(),
            });
            routes.insert(
                old_path.to_owned(),
                RouteEntry {
                    body: tgz,
                    etag: "\"old-dep-1.0.0\"".to_owned(),
                },
            );
            let old_pack = json!({
                "name": "old-dep",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": old_mani },
                "time": { "1.0.0": "2021-01-01T00:00:00.000Z" },
            });
            routes.insert(
                "/old-dep".to_owned(),
                RouteEntry {
                    body: serde_json::to_vec(&old_pack).unwrap(),
                    etag: "\"old-dep-v1\"".to_owned(),
                },
            );

            // `extra`: added via `npm install extra` or edited `package.json`.
            let (tgz, integrity, mut extra_mani) =
                make_pkg_tarball("extra", "1.0.0", &json!({}), &[]);
            let extra_path = "/extra/-/extra-1.0.0.tgz";
            extra_mani["dist"] = json!({
                "tarball": format!("{base}{extra_path}"),
                "integrity": integrity.to_sri(),
            });
            routes.insert(
                extra_path.to_owned(),
                RouteEntry {
                    body: tgz,
                    etag: "\"extra-1.0.0\"".to_owned(),
                },
            );
            let extra_pack = json!({
                "name": "extra",
                "dist-tags": { "latest": "1.0.0" },
                "versions": { "1.0.0": extra_mani },
                "time": { "1.0.0": "2024-03-01T00:00:00.000Z" },
            });
            routes.insert(
                "/extra".to_owned(),
                RouteEntry {
                    body: serde_json::to_vec(&extra_pack).unwrap(),
                    etag: "\"extra-v1\"".to_owned(),
                },
            );

            routes
        });
        Self {
            scratch,
            registry,
            hook,
        }
    }

    fn project(&self, label: &str, deps: Value) -> PathBuf {
        let dir = self.scratch.path().join("projects").join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.registry.base_url()),
        )
        .unwrap();
        let pkg = json!({
            "name": "packument-index-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
        dir
    }

    fn cache(&self, label: &str) -> PathBuf {
        self.scratch.path().join("caches").join(label)
    }

    fn store(&self, label: &str) -> PathBuf {
        self.scratch.path().join("stores").join(label)
    }

    fn vanilla_cmd(&self, project: &Path, cache: &Path, args: &[&str]) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.scratch.path(), cache);
        cmd.args(args);
        cmd
    }

    fn hooked_cmd(&self, project: &Path, cache: &Path, store: &Path, args: &[&str]) -> Command {
        let mut cmd = hooked_npm_cmd(project, self.scratch.path(), cache, store, &self.hook, true);
        cmd.env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
            .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
            .args(args);
        cmd
    }
}

#[cfg(test)]
fn packument_index_files(store: &Path) -> Vec<PathBuf> {
    let dir = store.join(STORE_VERSION_DIR).join(PACKUMENT_INDEX_DIR);
    let Ok(shards) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for shard in shards.flatten() {
        if shard.file_type().is_ok_and(|t| t.is_dir())
            && let Ok(entries) = fs::read_dir(shard.path())
        {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file())
                    && !entry.file_name().to_string_lossy().starts_with(".tmp-")
                {
                    files.push(entry.path());
                }
            }
        }
    }
    files.sort();
    files
}

#[cfg(test)]
fn wait_for_packument_indexes(store: &Path, expected_min: usize) -> Vec<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let files = packument_index_files(store);
        if files.len() >= expected_min {
            return files;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected_min} Packument Index files in {}; found {}",
            store.display(),
            files.len()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
fn parse_packument_stats(stderr: &str) -> Option<(usize, usize, usize)> {
    let line = stderr
        .lines()
        .find(|l| l.contains("packument index: hits="))?;
    let num = |after: &str| -> usize {
        line.split(after)
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    Some((num("hits="), num("misses="), num("fallbacks=")))
}

#[cfg(test)]
fn assert_ok(out: &Output, label: &str) {
    assert!(
        out.status.success(),
        "{label} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn js_blake3_in_hook_matches_rust_blake3_across_chunk_boundaries() {
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(&scratch.path().join("home"));
    // `hook.cjs` loads the main module it names, next to it.
    let loader = fs::read_to_string(&hook).unwrap();
    let main = loader
        .lines()
        .find_map(|line| line.strip_prefix("const MAIN_MODULE = \""))
        .and_then(|rest| rest.strip_suffix("\";"))
        .expect("the loader names its main module");
    let hook_src = fs::read_to_string(hook.with_file_name(main)).unwrap();
    // Extract the BLAKE3 block from hook.cjs and run it in Node against multiple payload sizes.
    let start = hook_src
        .find("const BLAKE3_IV =")
        .expect("BLAKE3_IV in hook.cjs");
    let end = hook_src[start..]
        .find("// Decodes a `sha512-<base64>`")
        .expect("end of blake3Base64 in hook.cjs")
        + start;
    let blake3_js = &hook_src[start..end];

    let sizes: &[usize] = &[
        0, 1, 63, 64, 65, 1023, 1024, 1025, 2047, 2048, 2049, 3073, 10_000,
    ];
    let sizes_json = serde_json::to_string(sizes).unwrap();
    let script = format!(
        "{blake3_js}\n\
         const out = {{}};\n\
         for (const n of {sizes_json}) {{\n\
           const b = Buffer.allocUnsafe(n);\n\
           for (let i = 0; i < n; i++) b[i] = (i % 251);\n\
           out[n] = blake3Base64(b);\n\
         }}\n\
         process.stdout.write(JSON.stringify(out));\n"
    );
    let output = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .unwrap();
    assert_ok(&output, "node blake3 verification");
    let js_hashes: BTreeMap<String, String> = serde_json::from_slice(&output.stdout).unwrap();

    for &n in sizes {
        let payload: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        // Wrap payload in a JSON string inside a packument's `other` field? Even simpler:
        // build a minimal packument where `other["blob"]` IS a JSON string of exact length, or
        // check a version object whose raw bytes are exact.
        let raw_version = format!("{{\"version\":\"1.0.0\",\"p\":\"{}\"}}", "a".repeat(n));
        let pack = format!("{{\"name\":\"t\",\"versions\":{{\"1.0.0\":{raw_version}}}}}");
        let digest: [u8; 64] = Sha512::digest(pack.as_bytes()).into();
        let idx = build_from_bytes(Integrity::from_sha512_bytes(digest), pack.as_bytes()).unwrap();
        let ver = &idx.versions.unwrap()[0];
        // Also verify the JS blake3 on the exact `raw_version` bytes!
        let check_script = format!(
            "{blake3_js}\nprocess.stdout.write(blake3Base64(Buffer.from({:?}, 'utf8')));\n",
            raw_version
        );
        let check_out = Command::new("node")
            .arg("-e")
            .arg(&check_script)
            .output()
            .unwrap();
        assert_ok(&check_out, "node blake3 raw_version");
        assert_eq!(
            String::from_utf8_lossy(&check_out.stdout),
            ver.blake3_b64,
            "JS vs Rust BLAKE3 mismatch for payload size {n}"
        );
        // Sanity check that the sequential `i % 251` vector also produced a 44-char base64 digest.
        assert_eq!(js_hashes[&n.to_string()].len(), 44);
        let _ = payload;
    }
}

#[test]
fn warm_unlocked_install_add_and_update_use_packument_index_and_match_vanilla() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("main");

    // 1. Warm vanilla cache and capture baseline unlocked install.
    let v_warm = f.project("v-warm", json!({ "alpha": "^1.0.0" }));
    let v_out1 = f
        .vanilla_cmd(
            &v_warm,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&v_out1, "vanilla warm");

    // 2. First hooked run (cold cache): fetches, parses normally, and queues Packument Indexes.
    let h_cold = f.project("h-cold", json!({ "alpha": "^1.0.0" }));
    let h_out1 = f
        .hooked_cmd(
            &h_cold,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_out1, "hook cold");
    wait_for_packument_indexes(&store, 3); // alpha, beta, old-dep

    // 3. Second warm unlocked install (fresh project dir, no lockfile, warm cache + warm index).
    f.registry.take_requests();
    let v_nolock = f.project("v-nolock", json!({ "alpha": "^1.0.0" }));
    let v_out2 = f
        .vanilla_cmd(
            &v_nolock,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&v_out2, "vanilla warm-nolock");
    let vanilla_reqs = f.registry.take_requests();

    let h_nolock = f.project("h-nolock", json!({ "alpha": "^1.0.0" }));
    let h_out2 = f
        .hooked_cmd(
            &h_nolock,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_out2, "hook warm-nolock");
    let hook_reqs = f.registry.take_requests();

    assert_eq!(
        hook_reqs, vanilla_reqs,
        "warm install must make same registry requests"
    );
    let h_err2 = String::from_utf8_lossy(&h_out2.stderr);
    let stats = parse_packument_stats(&h_err2).expect("packument index debug stats");
    assert_eq!(
        stats,
        (3, 0, 0),
        "expected 3 index hits, 0 misses, 0 fallbacks:\n{h_err2}"
    );

    // Full parity: lockfile, hidden lockfile, deprecation warning, and node_modules tree!
    assert_eq!(
        fs::read_to_string(h_nolock.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_nolock.join("package-lock.json")).unwrap(),
        "package-lock.json must match plain npm"
    );
    assert_eq!(
        fs::read_to_string(h_nolock.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(v_nolock.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile must match plain npm"
    );
    assert_eq!(
        h_err2
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        String::from_utf8_lossy(&v_out2.stderr)
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        "npm stderr lines (including deprecation warnings) must match plain npm:\n{h_err2}"
    );
    assert!(
        h_err2.contains("old-dep@1.0.0: use new-dep instead"),
        "expected deprecation warning in stderr:\n{h_err2}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&v_nolock.join("node_modules")),
        &snapshot_tree(&h_nolock.join("node_modules")),
        false,
    );

    // Non-debug warm unlocked run: exact stderr parity with vanilla npm!
    let h_quiet = f.project("h-quiet", json!({ "alpha": "^1.0.0" }));
    let mut quiet_cmd = f.hooked_cmd(
        &h_quiet,
        &hook_cache,
        &store,
        &["install", "--no-audit", "--no-fund"],
    );
    quiet_cmd.env_remove("NPM_REFLINK_DEBUG");
    let h_quiet_out = quiet_cmd.output().unwrap();
    assert_ok(&h_quiet_out, "hook quiet warm-nolock");
    assert_eq!(
        String::from_utf8_lossy(&h_quiet_out.stderr),
        String::from_utf8_lossy(&v_out2.stderr),
        "non-debug stderr must match plain npm byte-for-byte"
    );

    // 4. `npm install extra` on an already-installed project matches vanilla npm.
    let v_add = f
        .vanilla_cmd(
            &v_nolock,
            &vanilla_cache,
            &["install", "extra", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&v_add, "vanilla npm install extra");
    let h_add = f
        .hooked_cmd(
            &h_nolock,
            &hook_cache,
            &store,
            &["install", "extra", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_add, "hook npm install extra");
    assert_eq!(
        fs::read_to_string(h_nolock.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_nolock.join("package-lock.json")).unwrap(),
        "package-lock.json after add must match plain npm"
    );
    assert_eq!(
        fs::read_to_string(h_nolock.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(v_nolock.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile after add must match plain npm"
    );
    assert_trees_match_npm(
        &snapshot_tree(&v_nolock.join("node_modules")),
        &snapshot_tree(&h_nolock.join("node_modules")),
        false,
    );
    wait_for_packument_indexes(&store, 4); // + extra

    // 5. Out-of-date lockfile (edit package.json to add `extra` after resetting to initial lock).
    let v_upd = f.project("v-upd", json!({ "alpha": "^1.0.0" }));
    let h_upd = f.project("h-upd", json!({ "alpha": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_upd,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla upd init",
    );
    assert_ok(
        &f.hooked_cmd(
            &h_upd,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "hook upd init",
    );
    for dir in [&v_upd, &h_upd] {
        let mut pkg: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
        pkg["dependencies"]["extra"] = json!("^1.0.0");
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
    }
    assert_ok(
        &f.vanilla_cmd(
            &v_upd,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla out-of-date lockfile",
    );
    let h_upd_out = f
        .hooked_cmd(
            &h_upd,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_upd_out, "hook out-of-date lockfile");
    let upd_err = String::from_utf8_lossy(&h_upd_out.stderr);
    let upd_stats = parse_packument_stats(&upd_err).expect("packument index stats on update");
    assert!(
        upd_stats.0 >= 1 && upd_stats.1 == 0 && upd_stats.2 == 0,
        "{upd_err}"
    );
    assert_eq!(
        fs::read_to_string(h_upd.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_upd.join("package-lock.json")).unwrap(),
        "package-lock.json after update must match plain npm"
    );
    assert_eq!(
        fs::read_to_string(h_upd.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(v_upd.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile after update must match plain npm"
    );
    assert_trees_match_npm(
        &snapshot_tree(&v_upd.join("node_modules")),
        &snapshot_tree(&h_upd.join("node_modules")),
        false,
    );
}

#[test]
fn revalidated_304_hits_index_and_republish_200_never_uses_old_index() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("reval");

    // Warm both caches and build Packument Indexes.
    let v_init = f.project("v-init", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_init,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla init",
    );
    let h_init = f.project("h-init", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked_cmd(
            &h_init,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "hook init",
    );
    wait_for_packument_indexes(&store, 1);

    // 1. `--prefer-online` with unchanged ETag -> 304 Not Modified -> Packument Index HIT!
    f.registry.take_requests();
    let v_304 = f.project("v-304", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_304,
            &vanilla_cache,
            &["install", "--prefer-online", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla 304",
    );
    let v_reqs = f.registry.take_requests();

    let h_304 = f.project("h-304", json!({ "beta": "^1.0.0" }));
    let h_304_out = f
        .hooked_cmd(
            &h_304,
            &hook_cache,
            &store,
            &["install", "--prefer-online", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_304_out, "hook 304");
    let h_reqs = f.registry.take_requests();
    let packument_reqs = |reqs: &[(String, Option<String>, u16)]| {
        reqs.iter()
            .filter(|(p, _, _)| !p.ends_with(".tgz"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        packument_reqs(&h_reqs),
        packument_reqs(&v_reqs),
        "304 packument revalidation requests must match vanilla"
    );
    assert!(
        h_reqs
            .iter()
            .any(|(p, _, status)| p == "/beta" && *status == 304),
        "expected 304 for /beta, got {h_reqs:?}"
    );
    let err_304 = String::from_utf8_lossy(&h_304_out.stderr);
    assert_eq!(
        parse_packument_stats(&err_304),
        Some((1, 0, 0)),
        "{err_304}"
    );

    // 2. Publish `beta@1.2.0` with a new ETag -> `--prefer-online` gets 200 OK -> MUST install
    // 1.2.0 (never use old 1.1.0 index) and index the new body!
    let (tgz, integrity, mut mani_120) = make_pkg_tarball("beta", "1.2.0", &json!({}), &[]);
    let path_120 = "/beta/-/beta-1.2.0.tgz";
    mani_120["dist"] = json!({
        "tarball": format!("{}{path_120}", f.registry.base_url()),
        "integrity": integrity.to_sri(),
    });
    f.registry.set_route(
        path_120,
        RouteEntry {
            body: tgz,
            etag: "\"beta-1.2.0\"".to_owned(),
        },
    );
    let old_pack: Value =
        serde_json::from_slice(&f.registry.routes.lock().unwrap().get("/beta").unwrap().body)
            .unwrap();
    let mut new_pack = old_pack;
    new_pack["versions"]["1.2.0"] = mani_120;
    new_pack["dist-tags"]["latest"] = json!("1.2.0");
    new_pack["time"]["1.2.0"] = json!("2025-01-01T00:00:00.000Z");
    f.registry.set_route(
        "/beta",
        RouteEntry {
            body: serde_json::to_vec(&new_pack).unwrap(),
            etag: "\"beta-v2\"".to_owned(),
        },
    );

    let v_200 = f.project("v-200", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_200,
            &vanilla_cache,
            &["install", "--prefer-online", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla 200 republish",
    );
    let h_200 = f.project("h-200", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked_cmd(
            &h_200,
            &hook_cache,
            &store,
            &["install", "--prefer-online", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "hook 200 republish",
    );
    let lock_h = fs::read_to_string(h_200.join("package-lock.json")).unwrap();
    let lock_v = fs::read_to_string(v_200.join("package-lock.json")).unwrap();
    assert_eq!(lock_h, lock_v);
    assert!(lock_h.contains("\"version\": \"1.2.0\""), "{lock_h}");

    // New body's index is built alongside the old one; a follow-up warm install hits it.
    wait_for_packument_indexes(&store, 2);
    let h_after = f.project("h-after", json!({ "beta": "^1.0.0" }));
    let h_after_out = f
        .hooked_cmd(
            &h_after,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&h_after_out, "hook after republish");
    assert_eq!(
        parse_packument_stats(&String::from_utf8_lossy(&h_after_out.stderr)),
        Some((1, 0, 0))
    );
    assert_eq!(
        fs::read_to_string(h_after.join("package-lock.json")).unwrap(),
        lock_v
    );
}

#[test]
fn fallbacks_recover_from_missing_corrupt_index_bad_blake3_and_deleted_body() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("fallbacks");

    // Pre-populate BOTH caches using vanilla npm so `store` starts completely empty!
    let v_base = f.project("v-base", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_base,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla base",
    );
    let h_prewarm = f.project("h-prewarm", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &h_prewarm,
            &hook_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "prewarm hook_cache with vanilla",
    );
    let expected_lock = fs::read_to_string(v_base.join("package-lock.json")).unwrap();

    // Case 1: Missing index (warm npm cache, empty Package Store).
    let h_miss = f.project("h-miss", json!({ "beta": "^1.0.0" }));
    let out_miss = f
        .hooked_cmd(
            &h_miss,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&out_miss, "missing index");
    let err_miss = String::from_utf8_lossy(&out_miss.stderr);
    assert_eq!(
        parse_packument_stats(&err_miss),
        Some((0, 1, 0)),
        "{err_miss}"
    );
    assert_eq!(
        fs::read_to_string(h_miss.join("package-lock.json")).unwrap(),
        expected_lock
    );
    let index_files = wait_for_packument_indexes(&store, 1);
    let idx_path = index_files[0].clone();

    // Case 2: Truncated / corrupted index JSON.
    fs::write(&idx_path, b"{\"v\":1,\"truncated").unwrap();
    let h_trunc = f.project("h-trunc", json!({ "beta": "^1.0.0" }));
    let out_trunc = f
        .hooked_cmd(
            &h_trunc,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&out_trunc, "truncated index");
    let err_trunc = String::from_utf8_lossy(&out_trunc.stderr);
    assert_eq!(
        parse_packument_stats(&err_trunc),
        Some((0, 0, 1)),
        "{err_trunc}"
    );
    assert_eq!(
        fs::read_to_string(h_trunc.join("package-lock.json")).unwrap(),
        expected_lock
    );

    // Wait for background rebuild to overwrite the truncated index with valid JSON.
    let deadline = Instant::now() + Duration::from_secs(10);
    let valid_json: Value = loop {
        if let Ok(raw) = fs::read(&idx_path)
            && let Ok(v) = serde_json::from_slice::<Value>(&raw)
        {
            break v;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for rebuilt index"
        );
        thread::sleep(Duration::from_millis(20));
    };

    // Case 2b: Valid JSON index with malformed version tuple (`versions: [null]`) — must fail
    // validation, fall back to npm's full read without throwing TypeError, and rebuild.
    let mut bad_tuple = valid_json.clone();
    bad_tuple["versions"] = json!([null]);
    fs::write(&idx_path, serde_json::to_vec(&bad_tuple).unwrap()).unwrap();
    let h_bad_tuple = f.project("h-bad-tuple", json!({ "beta": "^1.0.0" }));
    let out_bad_tuple = f
        .hooked_cmd(
            &h_bad_tuple,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&out_bad_tuple, "malformed versions tuple");
    let err_bad_tuple = String::from_utf8_lossy(&out_bad_tuple.stderr);
    assert_eq!(
        parse_packument_stats(&err_bad_tuple),
        Some((0, 0, 1)),
        "{err_bad_tuple}"
    );
    assert_eq!(
        fs::read_to_string(h_bad_tuple.join("package-lock.json")).unwrap(),
        expected_lock
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(raw) = fs::read(&idx_path)
            && let Ok(v) = serde_json::from_slice::<Value>(&raw)
            && v["versions"]
                .as_array()
                .is_some_and(|a| a.first().is_some_and(Value::is_array))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for rebuild after malformed tuple"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Case 3: Corrupted BLAKE3 hash for the picked version inside the index file.
    let mut bad_blake = valid_json.clone();
    let versions = bad_blake["versions"].as_array_mut().unwrap();
    for entry in versions.iter_mut() {
        entry[3] = json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
    }
    fs::write(&idx_path, serde_json::to_vec(&bad_blake).unwrap()).unwrap();

    let h_bad_hash = f.project("h-bad-hash", json!({ "beta": "^1.0.0" }));
    let out_bad_hash = f
        .hooked_cmd(
            &h_bad_hash,
            &hook_cache,
            &store,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    assert_ok(&out_bad_hash, "bad blake3 fallback");
    let err_bad_hash = String::from_utf8_lossy(&out_bad_hash.stderr);
    let (hits, misses, fallbacks) =
        parse_packument_stats(&err_bad_hash).expect("stats on bad blake3");
    assert_eq!((hits, misses, fallbacks), (1, 0, 1), "{err_bad_hash}");
    assert_eq!(
        fs::read_to_string(h_bad_hash.join("package-lock.json")).unwrap(),
        expected_lock
    );

    // Wait for the rebuilt index before testing deleted `_cacache` body.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(raw) = fs::read(&idx_path)
            && let Ok(v) = serde_json::from_slice::<Value>(&raw)
            && v["versions"][0][3] != "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for blake3 rebuild"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Case 4: Deleted `_cacache` body — falls back to npm's own read (`fallbacks=1`), matching
    // plain npm's `ENOENT` + cache invalidation when Resolution Prefetch isn't retrying it, and
    // recovering cleanly on the next run.
    let integrity = Integrity::parse(valid_json["integrity"].as_str().unwrap()).unwrap();
    let vanilla_body = content_path(&vanilla_cache.join("_cacache"), &integrity);
    let hook_body = content_path(&hook_cache.join("_cacache"), &integrity);
    assert!(vanilla_body.is_file() && hook_body.is_file());
    fs::remove_file(&vanilla_body).unwrap();
    fs::remove_file(&hook_body).unwrap();

    let v_del = f.project("v-del", json!({ "beta": "^1.0.0" }));
    let h_del = f.project("h-del", json!({ "beta": "^1.0.0" }));
    let v_del_out = f
        .vanilla_cmd(
            &v_del,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    let mut h_del_cmd = f.hooked_cmd(
        &h_del,
        &hook_cache,
        &store,
        &["install", "--no-audit", "--no-fund"],
    );
    h_del_cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
    let h_del_out = h_del_cmd.output().unwrap();
    assert_eq!(
        h_del_out.status.code(),
        v_del_out.status.code(),
        "deleted _cacache body exit code must match plain npm\nvanilla:\n{}\nhook:\n{}",
        String::from_utf8_lossy(&v_del_out.stderr),
        String::from_utf8_lossy(&h_del_out.stderr),
    );
    let err_del = String::from_utf8_lossy(&h_del_out.stderr);
    assert_eq!(
        parse_packument_stats(&err_del),
        Some((0, 0, 1)),
        "{err_del}"
    );

    // Because fallback ran make-fetch-happen's invalidation, the next install refetches cleanly.
    let h_recover = f.project("h-recover", json!({ "beta": "^1.0.0" }));
    let mut recover_cmd = f.hooked_cmd(
        &h_recover,
        &hook_cache,
        &store,
        &["install", "--no-audit", "--no-fund"],
    );
    recover_cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
    let out_recover = recover_cmd.output().unwrap();
    assert_ok(&out_recover, "recover after deleted _cacache body");
    assert_eq!(
        fs::read_to_string(h_recover.join("package-lock.json")).unwrap(),
        expected_lock
    );
    wait_for_packument_indexes(&store, 1);

    // Case 5: Same-length corruption in the selected version slice of the `_cacache` body.
    // `stat.size` still matches `index.bodySize`, so the hook serves the indexed packument,
    // catches the slice mismatch via BLAKE3, fails SHA-512 verification with `EINTEGRITY`,
    // removes the stale index + corrupt blob + npm HTTP cache entry, and the next install
    // recovers cleanly on the first try (even without Resolution Prefetch retrying).
    let raw_body = fs::read(&hook_body).unwrap();
    let idx_rebuilt: Value = serde_json::from_slice(&fs::read(&idx_path).unwrap()).unwrap();
    let last_entry = idx_rebuilt["versions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_array()
        .unwrap();
    let slice_start = usize::try_from(last_entry[1].as_u64().unwrap()).unwrap();
    let mut corrupted_body = raw_body.clone();
    // Flip a byte inside the picked version slice while keeping the exact file length.
    corrupted_body[slice_start + 1] ^= 0x01;
    assert_eq!(corrupted_body.len(), raw_body.len());
    fs::write(&hook_body, &corrupted_body).unwrap();

    // Warm vanilla cache back first so we can compare the same corruption against plain npm.
    let v_rewarm = f.project("v-rewarm", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla_cmd(
            &v_rewarm,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap(),
        "vanilla rewarm",
    );
    fs::write(&vanilla_body, &corrupted_body).unwrap();

    let v_corrupt = f.project("v-corrupt", json!({ "beta": "^1.0.0" }));
    let h_corrupt = f.project("h-corrupt", json!({ "beta": "^1.0.0" }));
    let v_corrupt_out = f
        .vanilla_cmd(
            &v_corrupt,
            &vanilla_cache,
            &["install", "--no-audit", "--no-fund"],
        )
        .output()
        .unwrap();
    let mut h_corrupt_cmd = f.hooked_cmd(
        &h_corrupt,
        &hook_cache,
        &store,
        &["install", "--no-audit", "--no-fund"],
    );
    h_corrupt_cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
    let h_corrupt_out = h_corrupt_cmd.output().unwrap();
    assert_eq!(
        h_corrupt_out.status.code(),
        v_corrupt_out.status.code(),
        "same-length body corruption exit code must match plain npm\nvanilla:\n{}\nhook:\n{}",
        String::from_utf8_lossy(&v_corrupt_out.stderr),
        String::from_utf8_lossy(&h_corrupt_out.stderr),
    );
    let err_corrupt = String::from_utf8_lossy(&h_corrupt_out.stderr);
    assert!(
        err_corrupt.contains("EINTEGRITY"),
        "expected EINTEGRITY on same-length body corruption:\n{err_corrupt}"
    );
    assert!(!idx_path.exists(), "corrupt body must unlink stale index");
    assert!(!hook_body.exists(), "corrupt body must unlink corrupt blob");

    // Because HTTP cache invalidation ran on the first failure, the very next install succeeds
    // cleanly without failing on a stale `index-v5` entry.
    let h_corrupt_recover = f.project("h-corrupt-recover", json!({ "beta": "^1.0.0" }));
    let mut corrupt_recover_cmd = f.hooked_cmd(
        &h_corrupt_recover,
        &hook_cache,
        &store,
        &["install", "--no-audit", "--no-fund"],
    );
    corrupt_recover_cmd.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
    let out_corrupt_recover = corrupt_recover_cmd.output().unwrap();
    assert_ok(
        &out_corrupt_recover,
        "first-try recovery after same-length body corruption",
    );
    assert_eq!(
        fs::read_to_string(h_corrupt_recover.join("package-lock.json")).unwrap(),
        expected_lock
    );
}

#[cfg(unix)]
#[test]
fn package_lock_only_preserves_cache_confidentiality_under_umask_022() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    let cache = f.cache("private-cache");
    let store = f.store("traversable-store");

    // Owner-only npm cache, traversable Package Store under umask 022.
    fs::create_dir_all(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();

    let project = f.project("lock-only", json!({ "beta": "^1.0.0" }));
    let cmd = f.hooked_cmd(
        &project,
        &cache,
        &store,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );
    let out = under_umask(&cmd, "022").output().unwrap();
    assert_ok(&out, "package-lock-only under umask 022");

    let index_files = wait_for_packument_indexes(&store, 1);
    let index_store = PackumentIndexStore::new(&store);
    let packument_dir = index_store.dir();
    assert_eq!(
        fs::symlink_metadata(packument_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "v2/packument must be owner-only (0700)"
    );
    for file in index_files {
        let shard = file.parent().unwrap();
        assert_eq!(
            fs::symlink_metadata(shard).unwrap().permissions().mode() & 0o777,
            0o700,
            "packument shard directory `{}` must be owner-only (0700)",
            shard.display()
        );
        assert_eq!(
            fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600,
            "packument index file `{}` must be owner-only (0600)",
            file.display()
        );
    }
}

#[test]
fn off_switch_disables_packument_index() {
    let f = Fixture::new();
    let cache = f.cache("off");
    let store = f.store("off");

    let p1 = f.project("off-1", json!({ "beta": "^1.0.0" }));
    let mut cmd1 = f.hooked_cmd(&p1, &cache, &store, &["install", "--no-audit", "--no-fund"]);
    cmd1.env("NPM_REFLINK_PACKUMENT_INDEX", "0");
    let out1 = cmd1.output().unwrap();
    assert_ok(&out1, "off run 1");

    let p2 = f.project("off-2", json!({ "beta": "^1.0.0" }));
    let mut cmd2 = f.hooked_cmd(&p2, &cache, &store, &["install", "--no-audit", "--no-fund"]);
    cmd2.env("NPM_REFLINK_PACKUMENT_INDEX", "0");
    let out2 = cmd2.output().unwrap();
    assert_ok(&out2, "off run 2");

    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        parse_packument_stats(&err2).is_none(),
        "off switch must not activate Packument Index:\n{err2}"
    );
    assert!(
        packument_index_files(&store).is_empty(),
        "off switch must not create Packument Index files"
    );
    assert!(
        !PackumentIndexStore::new(&store).dir().exists(),
        "off switch must not create v2/packument"
    );
}

#[cfg(test)]
#[derive(Clone)]
struct EncodedRoute {
    status_line: &'static str,
    body: Vec<u8>,
    etag: String,
    content_type: &'static str,
    content_encoding: Option<&'static str>,
    cache_control: &'static str,
}

#[cfg(test)]
impl EncodedRoute {
    fn ok(
        body: Vec<u8>,
        etag: impl Into<String>,
        content_type: &'static str,
        content_encoding: Option<&'static str>,
        cache_control: &'static str,
    ) -> Self {
        Self {
            status_line: "200 OK",
            body,
            etag: etag.into(),
            content_type,
            content_encoding,
            cache_control,
        }
    }
}

#[cfg(test)]
struct EncodedRegistry {
    base_url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(test)]
impl EncodedRegistry {
    fn start(build: impl FnOnce(&str) -> BTreeMap<String, EncodedRoute>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let routes = Arc::new(build(&base_url));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let routes_bg = Arc::clone(&routes);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let accept_encoding = req
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("accept-encoding") {
                            Some(v.trim().to_ascii_lowercase())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();

                match routes_bg.get(&path) {
                    Some(entry) => {
                        let mut header = format!(
                            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nETag: {}\r\nCache-Control: {}\r\n",
                            entry.status_line,
                            entry.content_type,
                            entry.body.len(),
                            entry.etag,
                            entry.cache_control,
                        );
                        if let Some(enc) = entry.content_encoding {
                            // Sanity check: client requested compressed transfer for gzip/deflate.
                            if enc == "gzip"
                                || enc == "x-gzip"
                                || enc == "deflate"
                                || enc == "x-deflate"
                            {
                                assert!(
                                    accept_encoding.contains("gzip")
                                        || accept_encoding.contains("deflate"),
                                    "client omitted Accept-Encoding on {path}: {accept_encoding:?}"
                                );
                            }
                            header.push_str(&format!("Content-Encoding: {enc}\r\n"));
                        }
                        header.push_str("Connection: close\r\n\r\n");
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&entry.body);
                    }
                    None => {
                        let msg = b"{\"error\":\"not found\"}";
                        let header = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            msg.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(msg);
                    }
                }
            }
        });

        Self {
            base_url,
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

#[cfg(test)]
impl Drop for EncodedRegistry {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
fn gzip_payload(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

#[cfg(test)]
fn deflate_payload(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::ZlibEncoder};
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

#[cfg(test)]
fn parse_ingested_count(stderr: &str) -> usize {
    stderr
        .lines()
        .find(|l| l.contains("packument index: hits="))
        .and_then(|line| line.split("ingested=").nth(1))
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

#[test]
fn cold_gzipped_packuments_ingest_through_worker_match_vanilla_and_feed_offline_npm() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));

    let registry = EncodedRegistry::start(|base| {
        let (beta_tgz, beta_int, mut beta_mani) = make_pkg_tarball(
            "beta",
            "1.1.0",
            &json!({}),
            &[("index.js", b"module.exports = 'beta-1.1.0';\n", 0o644)],
        );
        beta_mani["dist"] = json!({
            "tarball": format!("{base}/beta/-/beta-1.1.0.tgz"),
            "integrity": beta_int.to_sri(),
        });
        let (alpha_tgz, alpha_int, mut alpha_mani) = make_pkg_tarball(
            "alpha",
            "1.0.0",
            &json!({ "dependencies": { "beta": "^1.0.0" } }),
            &[("index.js", b"module.exports = require('beta');\n", 0o644)],
        );
        alpha_mani["dist"] = json!({
            "tarball": format!("{base}/alpha/-/alpha-1.0.0.tgz"),
            "integrity": alpha_int.to_sri(),
        });

        let alpha_pack = serde_json::to_vec(&json!({
            "_id": "alpha",
            "name": "alpha",
            "dist-tags": { "latest": "1.0.0" },
            "time": { "1.0.0": "2024-01-01T00:00:00.000Z" },
            "versions": { "1.0.0": alpha_mani },
        }))
        .unwrap();
        let beta_pack = serde_json::to_vec(&json!({
            "_id": "beta",
            "name": "beta",
            "dist-tags": { "latest": "1.1.0" },
            "time": { "1.1.0": "2024-01-01T00:00:00.000Z" },
            "versions": { "1.1.0": beta_mani },
        }))
        .unwrap();

        let mut routes = BTreeMap::new();
        routes.insert(
            "/alpha".to_owned(),
            EncodedRoute::ok(
                gzip_payload(&alpha_pack),
                "\"alpha-gz\"",
                "application/json",
                Some("gzip"),
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/beta".to_owned(),
            EncodedRoute::ok(
                gzip_payload(&beta_pack),
                "\"beta-gz\"",
                "application/json",
                Some("gzip"),
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/alpha/-/alpha-1.0.0.tgz".to_owned(),
            EncodedRoute::ok(
                alpha_tgz,
                "\"alpha-tgz\"",
                "application/octet-stream",
                None,
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/beta/-/beta-1.1.0.tgz".to_owned(),
            EncodedRoute::ok(
                beta_tgz,
                "\"beta-tgz\"",
                "application/octet-stream",
                None,
                "public, max-age=300",
            ),
        );
        routes
    });

    let make_proj = |label: &str| {
        let dir = tmp.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "cold-gzip-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": { "alpha": "^1.0.0" },
            }))
            .unwrap(),
        )
        .unwrap();
        dir
    };

    let v_cache = tmp.path().join("v-cache");
    let h_cache = tmp.path().join("h-cache");
    let store = tmp.path().join("store");

    let v_dir = make_proj("v-cold");
    let v_out = isolated_npm_cmd(&v_dir, tmp.path(), &v_cache)
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&v_out, "vanilla cold gzip");

    let h_dir = make_proj("h-cold");
    let h_out = hooked_npm_cmd(&h_dir, tmp.path(), &h_cache, &store, &hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&h_out, "hooked cold gzip");

    let h_err = String::from_utf8_lossy(&h_out.stderr);
    assert_eq!(
        parse_ingested_count(&h_err),
        2,
        "expected both cold gzipped packuments ingested via Rust worker:\n{h_err}"
    );
    // Indexes must already exist immediately on exit (no deferred wait needed).
    assert_eq!(packument_index_files(&store).len(), 2);

    // Byte-for-byte lockfile, Hidden Lockfile, and tree parity.
    assert_eq!(
        fs::read_to_string(h_dir.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
    );
    assert_eq!(
        fs::read_to_string(h_dir.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("node_modules/.package-lock.json")).unwrap(),
    );

    // Unhooked plain `npm install --offline` succeeds against the Rust-populated `_cacache`.
    let offline_dir = make_proj("offline-plain");
    let offline_out = isolated_npm_cmd(&offline_dir, tmp.path(), &h_cache)
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--offline", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(
        &offline_out,
        "offline plain npm with rust-populated cacache",
    );
    assert_eq!(
        fs::read_to_string(offline_dir.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
    );

    // Follow-up hooked warm unlocked install hits 2/2 Packument Indexes immediately.
    let warm_dir = make_proj("h-warm");
    let warm_out = hooked_npm_cmd(&warm_dir, tmp.path(), &h_cache, &store, &hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&warm_out, "hooked warm after cold gzip ingest");
    let warm_err = String::from_utf8_lossy(&warm_out.stderr);
    assert_eq!(
        parse_packument_stats(&warm_err),
        Some((2, 0, 0)),
        "expected 2 index hits on warm follow-up:\n{warm_err}"
    );

    // No temp files left behind in `_cacache/tmp`.
    let tmp_dir = h_cache.join("_cacache").join("tmp");
    if tmp_dir.is_dir() {
        let leftovers: Vec<_> = fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("npm-reflink-pk-")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover packument tmp files: {leftovers:?}"
        );
    }
}

#[test]
fn cold_packument_fallbacks_handle_nostore_deflate_invalid_json_and_corrupt_gzip() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));

    let registry = EncodedRegistry::start(|base| {
        let (ns_tgz, ns_int, mut ns_mani) = make_pkg_tarball(
            "nostore-pkg",
            "1.0.0",
            &json!({}),
            &[("index.js", b"module.exports = 'ns';\n", 0o644)],
        );
        ns_mani["dist"] = json!({
            "tarball": format!("{base}/nostore-pkg/-/nostore-pkg-1.0.0.tgz"),
            "integrity": ns_int.to_sri(),
        });
        let ns_pack = serde_json::to_vec(&json!({
            "_id": "nostore-pkg",
            "name": "nostore-pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": ns_mani },
        }))
        .unwrap();

        let (def_tgz, def_int, mut def_mani) = make_pkg_tarball(
            "deflate-pkg",
            "1.0.0",
            &json!({}),
            &[("index.js", b"module.exports = 'def';\n", 0o644)],
        );
        def_mani["dist"] = json!({
            "tarball": format!("{base}/deflate-pkg/-/deflate-pkg-1.0.0.tgz"),
            "integrity": def_int.to_sri(),
        });
        let def_pack = serde_json::to_vec(&json!({
            "_id": "deflate-pkg",
            "name": "deflate-pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": def_mani },
        }))
        .unwrap();

        let mut routes = BTreeMap::new();
        routes.insert(
            "/nostore-pkg".to_owned(),
            EncodedRoute::ok(
                gzip_payload(&ns_pack),
                "\"ns\"",
                "application/json",
                Some("gzip"),
                "no-store",
            ),
        );
        routes.insert(
            "/nostore-pkg/-/nostore-pkg-1.0.0.tgz".to_owned(),
            EncodedRoute::ok(
                ns_tgz,
                "\"ns-tgz\"",
                "application/octet-stream",
                None,
                "no-store",
            ),
        );
        routes.insert(
            "/deflate-pkg".to_owned(),
            EncodedRoute::ok(
                deflate_payload(&def_pack),
                "\"def\"",
                "application/json",
                Some("deflate"),
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/deflate-pkg/-/deflate-pkg-1.0.0.tgz".to_owned(),
            EncodedRoute::ok(
                def_tgz,
                "\"def-tgz\"",
                "application/octet-stream",
                None,
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/bad-json".to_owned(),
            EncodedRoute::ok(
                gzip_payload(b"<html>not json</html>"),
                "\"bad-json\"",
                "application/json",
                Some("gzip"),
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/corrupt-gz".to_owned(),
            EncodedRoute::ok(
                b"\x1f\x8b\x08\x00corrupt-payload".to_vec(),
                "\"corrupt-gz\"",
                "application/json",
                Some("gzip"),
                "public, max-age=300",
            ),
        );
        routes
    });

    let make_proj = |label: &str, deps: Value| {
        let dir = tmp.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "cold-fallback-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": deps,
            }))
            .unwrap(),
        )
        .unwrap();
        dir
    };

    // 1. `Cache-Control: no-store` gzipped packument succeeds with lockfile parity and 0 indexes.
    let v_ns = make_proj("v-ns", json!({ "nostore-pkg": "^1.0.0" }));
    let h_ns = make_proj("h-ns", json!({ "nostore-pkg": "^1.0.0" }));
    let store_ns = tmp.path().join("store-ns");
    let v_ns_out = isolated_npm_cmd(&v_ns, tmp.path(), &tmp.path().join("vc-ns"))
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&v_ns_out, "vanilla no-store");
    let h_ns_out = hooked_npm_cmd(
        &h_ns,
        tmp.path(),
        &tmp.path().join("hc-ns"),
        &store_ns,
        &hook,
        true,
    )
    .env_remove("NPM_REFLINK_PREFETCH")
    .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
    .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
    .env("npm_config_registry", &registry.base_url)
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_ok(&h_ns_out, "hooked no-store");
    assert_eq!(
        fs::read_to_string(h_ns.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_ns.join("package-lock.json")).unwrap(),
    );
    assert_eq!(
        parse_ingested_count(&String::from_utf8_lossy(&h_ns_out.stderr)),
        0
    );
    assert!(packument_index_files(&store_ns).is_empty());

    // 2. `Content-Encoding: deflate` packument falls back cleanly and matches vanilla.
    let v_def = make_proj("v-def", json!({ "deflate-pkg": "^1.0.0" }));
    let h_def = make_proj("h-def", json!({ "deflate-pkg": "^1.0.0" }));
    let v_def_out = isolated_npm_cmd(&v_def, tmp.path(), &tmp.path().join("vc-def"))
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&v_def_out, "vanilla deflate");
    let h_def_out = hooked_npm_cmd(
        &h_def,
        tmp.path(),
        &tmp.path().join("hc-def"),
        &tmp.path().join("store-def"),
        &hook,
        true,
    )
    .env_remove("NPM_REFLINK_PREFETCH")
    .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
    .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
    .env("npm_config_registry", &registry.base_url)
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_ok(&h_def_out, "hooked deflate");
    assert_eq!(
        fs::read_to_string(h_def.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_def.join("package-lock.json")).unwrap(),
    );

    // 3. Invalid JSON 200 OK fails with non-zero exit and invalid-json error, matching vanilla.
    let v_bad = make_proj("v-bad-json", json!({ "bad-json": "^1.0.0" }));
    let h_bad = make_proj("h-bad-json", json!({ "bad-json": "^1.0.0" }));
    let store_bad = tmp.path().join("store-bad-json");
    let cache_bad = tmp.path().join("hc-bad-json");
    let v_bad_out = isolated_npm_cmd(&v_bad, tmp.path(), &tmp.path().join("vc-bad-json"))
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(!v_bad_out.status.success(), "vanilla bad-json must fail");
    let h_bad_out = hooked_npm_cmd(&h_bad, tmp.path(), &cache_bad, &store_bad, &hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(!h_bad_out.status.success(), "hooked bad-json must fail");
    let h_bad_err = String::from_utf8_lossy(&h_bad_out.stderr);
    assert!(
        h_bad_err.to_ascii_lowercase().contains("invalid json") || h_bad_err.contains("EJSONPARSE"),
        "expected invalid-json error:\n{h_bad_err}"
    );
    assert!(packument_index_files(&store_bad).is_empty());

    // 4. Corrupt gzip 200 OK fails cleanly like vanilla, leaving no index or tmp files.
    let h_gz = make_proj("h-corrupt-gz", json!({ "corrupt-gz": "^1.0.0" }));
    let store_gz = tmp.path().join("store-corrupt-gz");
    let cache_gz = tmp.path().join("hc-corrupt-gz");
    let h_gz_out = hooked_npm_cmd(&h_gz, tmp.path(), &cache_gz, &store_gz, &hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(!h_gz_out.status.success(), "hooked corrupt-gz must fail");
    assert!(packument_index_files(&store_gz).is_empty());
    let tmp_dir = cache_gz.join("_cacache").join("tmp");
    if tmp_dir.is_dir() {
        let leftovers: Vec<_> = fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("npm-reflink-pk-")
            })
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    }
}

#[cfg(test)]
fn brotli_payload(bytes: &[u8]) -> Vec<u8> {
    let mut child = Command::new("node")
        .args([
            "-e",
            "const fs=require('fs'),z=require('zlib');process.stdout.write(z.brotliCompressSync(fs.readFileSync(0)));",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "node brotliCompressSync failed");
    out.stdout
}

#[test]
fn cold_packument_compressed_errors_and_truncated_gzip_match_vanilla() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));

    let gzip_403_msg = "blocked by gzip registry policy";
    let deflate_403_msg = "blocked by deflate registry policy";
    let br_403_msg = "blocked by brotli registry policy";

    let registry = EncodedRegistry::start(|base| {
        let (trunc_tgz, trunc_int, mut trunc_mani) = make_pkg_tarball(
            "trunc-gz-pkg",
            "1.0.0",
            &json!({}),
            &[("index.js", b"module.exports = 'trunc';\n", 0o644)],
        );
        trunc_mani["dist"] = json!({
            "tarball": format!("{base}/trunc-gz-pkg/-/trunc-gz-pkg-1.0.0.tgz"),
            "integrity": trunc_int.to_sri(),
        });
        let trunc_pack = serde_json::to_vec(&json!({
            "_id": "trunc-gz-pkg",
            "name": "trunc-gz-pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": trunc_mani },
        }))
        .unwrap();
        let full_gz = gzip_payload(&trunc_pack);
        // Strip the 8-byte gzip CRC32+ISIZE trailer; minipass-fetch accepts
        // this via Z_SYNC_FLUSH while strict decoders reject it.
        let truncated_gz = full_gz[..full_gz.len() - 8].to_vec();

        let mut routes = BTreeMap::new();
        routes.insert(
            "/denied-gzip".to_owned(),
            EncodedRoute {
                status_line: "403 Forbidden",
                body: gzip_payload(&serde_json::to_vec(&json!({ "error": gzip_403_msg })).unwrap()),
                etag: "\"denied-gzip\"".to_owned(),
                content_type: "application/json",
                content_encoding: Some("gzip"),
                cache_control: "no-store",
            },
        );
        routes.insert(
            "/denied-deflate".to_owned(),
            EncodedRoute {
                status_line: "403 Forbidden",
                body: deflate_payload(
                    &serde_json::to_vec(&json!({ "error": deflate_403_msg })).unwrap(),
                ),
                etag: "\"denied-deflate\"".to_owned(),
                content_type: "application/json",
                content_encoding: Some("deflate"),
                cache_control: "no-store",
            },
        );
        routes.insert(
            "/denied-br".to_owned(),
            EncodedRoute {
                status_line: "403 Forbidden",
                body: brotli_payload(&serde_json::to_vec(&json!({ "error": br_403_msg })).unwrap()),
                etag: "\"denied-br\"".to_owned(),
                content_type: "application/json",
                content_encoding: Some("br"),
                cache_control: "no-store",
            },
        );
        routes.insert(
            "/empty-204".to_owned(),
            EncodedRoute {
                status_line: "204 No Content",
                body: Vec::new(),
                etag: "\"empty-204\"".to_owned(),
                content_type: "application/json",
                content_encoding: Some("gzip"),
                cache_control: "no-store",
            },
        );
        routes.insert(
            "/trunc-gz-pkg".to_owned(),
            EncodedRoute::ok(
                truncated_gz,
                "\"trunc-gz\"",
                "application/json",
                Some("gzip"),
                "public, max-age=300",
            ),
        );
        routes.insert(
            "/trunc-gz-pkg/-/trunc-gz-pkg-1.0.0.tgz".to_owned(),
            EncodedRoute::ok(
                trunc_tgz,
                "\"trunc-tgz\"",
                "application/octet-stream",
                None,
                "public, max-age=300",
            ),
        );
        routes
    });

    let make_proj = |label: &str, deps: Value| {
        let dir = tmp.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "cold-error-parity-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": deps,
            }))
            .unwrap(),
        )
        .unwrap();
        dir
    };

    // 1. Compressed 403 JSON responses (gzip, deflate, br) preserve the decoded
    //    registry error message in both vanilla and hooked npm.
    for (pkg, expected_msg) in [
        ("denied-gzip", gzip_403_msg),
        ("denied-deflate", deflate_403_msg),
        ("denied-br", br_403_msg),
    ] {
        let v_dir = make_proj(&format!("v-{pkg}"), json!({ pkg: "^1.0.0" }));
        let h_dir = make_proj(&format!("h-{pkg}"), json!({ pkg: "^1.0.0" }));
        let v_out = isolated_npm_cmd(&v_dir, tmp.path(), &tmp.path().join(format!("vc-{pkg}")))
            .env("npm_config_registry", &registry.base_url)
            .args(["install", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(!v_out.status.success(), "vanilla {pkg} must fail");
        let v_err = String::from_utf8_lossy(&v_out.stderr);
        assert!(
            v_err.contains(expected_msg),
            "vanilla {pkg} stderr missing registry error {expected_msg:?}:\n{v_err}"
        );

        let h_out = hooked_npm_cmd(
            &h_dir,
            tmp.path(),
            &tmp.path().join(format!("hc-{pkg}")),
            &tmp.path().join(format!("store-{pkg}")),
            &hook,
            true,
        )
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(!h_out.status.success(), "hooked {pkg} must fail");
        assert_eq!(
            h_out.status.code(),
            v_out.status.code(),
            "exit code mismatch on {pkg}"
        );
        let h_err = String::from_utf8_lossy(&h_out.stderr);
        assert!(
            h_err.contains(expected_msg),
            "hooked {pkg} stderr lost registry error {expected_msg:?}:\n{h_err}"
        );
    }

    // 2. 204 No Content with Content-Encoding: gzip does not try to decompress
    //    the empty body and fails with the same exit code as vanilla npm.
    let v_204 = make_proj("v-204", json!({ "empty-204": "^1.0.0" }));
    let h_204 = make_proj("h-204", json!({ "empty-204": "^1.0.0" }));
    let v_204_out = isolated_npm_cmd(&v_204, tmp.path(), &tmp.path().join("vc-204"))
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_204_out = hooked_npm_cmd(
        &h_204,
        tmp.path(),
        &tmp.path().join("hc-204"),
        &tmp.path().join("store-204"),
        &hook,
        true,
    )
    .env_remove("NPM_REFLINK_PREFETCH")
    .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
    .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
    .env("npm_config_registry", &registry.base_url)
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(!v_204_out.status.success(), "vanilla 204 must fail");
    assert_eq!(
        h_204_out.status.code(),
        v_204_out.status.code(),
        "204 exit code mismatch:\nvanilla: {}\nhooked: {}",
        String::from_utf8_lossy(&v_204_out.stderr),
        String::from_utf8_lossy(&h_204_out.stderr),
    );

    // 3. A gzipped 200 packument missing its 8-byte gzip footer is accepted by
    //    vanilla npm via Z_SYNC_FLUSH; the hook must fall back to npm's decoder
    //    and match vanilla's install output and lockfile byte-for-byte.
    let v_trunc = make_proj("v-trunc", json!({ "trunc-gz-pkg": "^1.0.0" }));
    let h_trunc = make_proj("h-trunc", json!({ "trunc-gz-pkg": "^1.0.0" }));
    let v_trunc_out = isolated_npm_cmd(&v_trunc, tmp.path(), &tmp.path().join("vc-trunc"))
        .env("npm_config_registry", &registry.base_url)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&v_trunc_out, "vanilla truncated gzip footer");

    let h_trunc_out = hooked_npm_cmd(
        &h_trunc,
        tmp.path(),
        &tmp.path().join("hc-trunc"),
        &tmp.path().join("store-trunc"),
        &hook,
        true,
    )
    .env_remove("NPM_REFLINK_PREFETCH")
    .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
    .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
    .env("npm_config_registry", &registry.base_url)
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_ok(&h_trunc_out, "hooked truncated gzip footer");
    assert_eq!(
        fs::read_to_string(h_trunc.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_trunc.join("package-lock.json")).unwrap(),
        "truncated gzip footer lockfile mismatch"
    );
}
