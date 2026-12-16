//! End-to-end tests for the Packument Index (ADR 0006): warm resolving installs (`npm install`
//! without a lockfile, `npm install <pkg>`, out-of-date lockfile, `--prefer-online` 304
//! revalidation, republish 200 invalidation), corruption/missing fallbacks, and cold compressed
//! packuments.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::{
    cacache::content_path,
    packument_index::{PACKUMENT_INDEX_DIR, build_from_bytes},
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

/// A request's path, `If-None-Match`, and the status it got.
#[cfg(test)]
type RequestEntry = (String, Option<String>, u16);

/// A registry that answers `If-None-Match` with `304 Not Modified` and logs every request.
#[cfg(test)]
struct CacheableRegistry {
    server: LocalTarballRegistry,
    routes: Arc<Mutex<BTreeMap<String, RouteEntry>>>,
    requests: Arc<Mutex<Vec<RequestEntry>>>,
}

#[cfg(test)]
impl CacheableRegistry {
    fn start(build: impl FnOnce(&str) -> BTreeMap<String, RouteEntry>) -> Self {
        let routes = Arc::new(Mutex::new(BTreeMap::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (routes_bg, reqs_bg) = (Arc::clone(&routes), Arc::clone(&requests));
        let server = LocalTarballRegistry::serve_http(move |base| {
            *routes_bg.lock().unwrap() = build(base);
            move |path: &str, req: &str| {
                let if_none_match = req.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("if-none-match")
                        .then(|| v.trim().to_owned())
                });
                let entry = routes_bg.lock().unwrap().get(path).cloned();
                let not_modified = entry
                    .as_ref()
                    .is_some_and(|e| if_none_match.as_deref() == Some(e.etag.as_str()));
                let status = match &entry {
                    None => 404,
                    Some(_) if not_modified => 304,
                    Some(_) => 200,
                };
                reqs_bg
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), if_none_match, status));
                let entry = entry?;
                let mut reply = if not_modified {
                    HttpReply::status("304 Not Modified")
                } else if path.ends_with(".tgz") {
                    HttpReply::ok("application/octet-stream", entry.body)
                } else {
                    HttpReply::ok("application/json", entry.body)
                };
                reply.headers = vec![
                    ("ETag", entry.etag),
                    ("Cache-Control", "public, max-age=300".to_owned()),
                ];
                Some(reply)
            }
        });
        Self {
            server,
            routes,
            requests,
        }
    }

    fn base_url(&self) -> String {
        self.server.url("")
    }

    fn take_requests(&self) -> Vec<RequestEntry> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn set_route(&self, path: impl Into<String>, entry: RouteEntry) {
        self.routes.lock().unwrap().insert(path.into(), entry);
    }
}

#[cfg(test)]
const INSTALL: &[&str] = &["install", "--no-audit", "--no-fund"];
#[cfg(test)]
const PREFER_ONLINE: &[&str] = &["install", "--prefer-online", "--no-audit", "--no-fund"];
#[cfg(test)]
const ADD_EXTRA: &[&str] = &["install", "extra", "--no-audit", "--no-fund"];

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

/// One version of a fixture package: its version, extra manifest fields, extra files, and
/// publish time.
#[cfg(test)]
type FixtureVersion<'a> = (&'a str, Value, &'a [(&'a str, &'a [u8], u32)], &'a str);

/// Adds `name`'s packument (with `pack_extra` merged in, the last version as `latest`) and each
/// version's tarball to `routes`.
#[cfg(test)]
fn add_package(
    routes: &mut BTreeMap<String, RouteEntry>,
    base: &str,
    name: &str,
    versions: &[FixtureVersion<'_>],
    pack_extra: Value,
) {
    let mut pack = json!({ "name": name, "dist-tags": {}, "versions": {}, "time": {} });
    for (ver, extra, files, time) in versions {
        let (tgz, integrity, mut mani) = make_pkg_tarball(name, ver, extra, files);
        let path = format!("/{name}/-/{name}-{ver}.tgz");
        mani["dist"] = json!({
            "tarball": format!("{base}{path}"),
            "integrity": integrity.to_sri(),
        });
        let etag = format!("\"{name}-{ver}\"");
        routes.insert(path, RouteEntry { body: tgz, etag });
        pack["versions"][*ver] = mani;
        pack["time"][*ver] = json!(time);
        pack["dist-tags"]["latest"] = json!(ver);
    }
    if let Value::Object(fields) = pack_extra {
        for (k, v) in fields {
            pack[k] = v;
        }
    }
    let body = serde_json::to_vec(&pack).unwrap();
    let etag = format!("\"{name}-v1\"");
    routes.insert(format!("/{name}"), RouteEntry { body, etag });
}

#[cfg(test)]
impl Fixture {
    fn new() -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let registry = CacheableRegistry::start(|base| {
            let mut routes = BTreeMap::new();
            let cli: &[(&str, &[u8], u32)] = &[(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('alpha');\n",
                0o755,
            )];
            // `alpha`: 1.0.0 (good), 1.1.0 (deprecated), 1.2.0 (incompatible engine). Under
            // `^1.0.0`, `npm-pick-manifest` must skip 1.2.0 and 1.1.0 and pick 1.0.0.
            add_package(
                &mut routes,
                base,
                "alpha",
                &[
                    (
                        "1.0.0",
                        json!({
                            "bin": "./cli.js",
                            "dependencies": { "beta": "^1.0.0", "old-dep": "^1.0.0" },
                            "engines": { "node": ">=12" },
                        }),
                        cli,
                        "2023-01-01T00:00:00.000Z",
                    ),
                    (
                        "1.1.0",
                        json!({
                            "deprecated": "broken release, avoid",
                            "dependencies": { "beta": "^1.0.0" },
                            "engines": { "node": ">=12" },
                        }),
                        &[],
                        "2023-06-01T00:00:00.000Z",
                    ),
                    (
                        "1.2.0",
                        json!({
                            "dependencies": { "beta": "^1.0.0" },
                            "engines": { "node": ">=999.0.0" },
                        }),
                        &[],
                        "2024-01-01T00:00:00.000Z",
                    ),
                ],
                json!({
                    "_id": "alpha",
                    "readme": "alpha package readme with \"quotes\" and { braces }",
                }),
            );
            let plain = |ver: &'static str, time: &'static str| (ver, json!({}), &[][..], time);
            add_package(
                &mut routes,
                base,
                "beta",
                &[
                    plain("1.0.0", "2022-01-01T00:00:00.000Z"),
                    plain("1.1.0", "2024-02-01T00:00:00.000Z"),
                ],
                json!({}),
            );
            // `old-dep`'s only version is deprecated: npm must print the deprecation warning.
            add_package(
                &mut routes,
                base,
                "old-dep",
                &[(
                    "1.0.0",
                    json!({ "deprecated": "use new-dep instead" }),
                    &[],
                    "2021-01-01T00:00:00.000Z",
                )],
                json!({}),
            );
            // `extra`: added via `npm install extra` or edited `package.json`.
            add_package(
                &mut routes,
                base,
                "extra",
                &[plain("1.0.0", "2024-03-01T00:00:00.000Z")],
                json!({}),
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

    fn vanilla(&self, project: &Path, cache: &Path, args: &[&str]) -> Output {
        self.vanilla_cmd(project, cache, args).output().unwrap()
    }

    fn hooked(&self, project: &Path, cache: &Path, store: &Path, args: &[&str]) -> Output {
        self.hooked_cmd(project, cache, store, args)
            .output()
            .unwrap()
    }

    /// A hooked install that leaves every packument read to npm, so a corrupt body reaches it.
    fn hooked_no_resolve_prefetch(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
    ) -> Output {
        self.hooked_cmd(project, cache, store, args)
            .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
            .output()
            .unwrap()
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

/// Asserts `node_modules`, `package-lock.json` and the Hidden Lockfile match plain npm.
#[cfg(test)]
fn assert_install_parity(vanilla: &Path, hooked: &Path, label: &str) {
    assert_project_parity(vanilla, hooked, &[], label);
    assert_eq!(
        fs::read_to_string(hooked.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        "{label}: Hidden Lockfile differs from plain npm"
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

    // Each payload is a version object whose raw bytes the Rust index hashes; one Node run
    // hashes them all with the hook's BLAKE3.
    let sizes: &[usize] = &[
        0, 1, 63, 64, 65, 1023, 1024, 1025, 2047, 2048, 2049, 3073, 10_000,
    ];
    let raw_versions: Vec<String> = sizes
        .iter()
        .map(|&n| format!("{{\"version\":\"1.0.0\",\"p\":\"{}\"}}", "a".repeat(n)))
        .collect();
    let script = format!(
        "{blake3_js}\n\
         const inputs = JSON.parse(process.argv[1]);\n\
         process.stdout.write(JSON.stringify(inputs.map((s) => blake3Base64(Buffer.from(s, 'utf8')))));\n"
    );
    let output = Command::new("node")
        .arg("-e")
        .arg(&script)
        .arg(serde_json::to_string(&raw_versions).unwrap())
        .output()
        .unwrap();
    assert_ok(&output, "node blake3 verification");
    let js_hashes: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(js_hashes.len(), sizes.len());

    for ((n, raw_version), js) in sizes.iter().zip(&raw_versions).zip(&js_hashes) {
        let pack = format!("{{\"name\":\"t\",\"versions\":{{\"1.0.0\":{raw_version}}}}}");
        let digest: [u8; 64] = Sha512::digest(pack.as_bytes()).into();
        let idx = build_from_bytes(Integrity::from_sha512_bytes(digest), pack.as_bytes()).unwrap();
        let ver = &idx.versions.unwrap()[0];
        assert_eq!(
            js, &ver.blake3_b64,
            "JS vs Rust BLAKE3 mismatch for payload size {n}"
        );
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
    let v_out1 = f.vanilla(&v_warm, &vanilla_cache, INSTALL);
    assert_ok(&v_out1, "vanilla warm");

    // 2. First hooked run (cold cache): fetches, parses normally, and queues Packument Indexes.
    let h_cold = f.project("h-cold", json!({ "alpha": "^1.0.0" }));
    let h_out1 = f.hooked(&h_cold, &hook_cache, &store, INSTALL);
    assert_ok(&h_out1, "hook cold");
    wait_for_packument_indexes(&store, 3); // alpha, beta, old-dep

    // 3. Second warm unlocked install (fresh project dir, no lockfile, warm cache + warm index).
    f.registry.take_requests();
    let v_nolock = f.project("v-nolock", json!({ "alpha": "^1.0.0" }));
    let v_out2 = f.vanilla(&v_nolock, &vanilla_cache, INSTALL);
    assert_ok(&v_out2, "vanilla warm-nolock");
    let vanilla_reqs = f.registry.take_requests();

    let h_nolock = f.project("h-nolock", json!({ "alpha": "^1.0.0" }));
    let h_out2 = f.hooked(&h_nolock, &hook_cache, &store, INSTALL);
    assert_ok(&h_out2, "hook warm-nolock");
    let hook_reqs = f.registry.take_requests();

    assert_eq!(
        hook_reqs, vanilla_reqs,
        "warm install must make same registry requests"
    );
    let h_err2 = stderr_str(&h_out2);
    let stats = parse_packument_stats(&h_err2).expect("packument index debug stats");
    assert_eq!(
        stats,
        (3, 0, 0),
        "expected 3 index hits, 0 misses, 0 fallbacks:\n{h_err2}"
    );

    // Full parity: lockfile, hidden lockfile, deprecation warning, and node_modules tree!
    assert_install_parity(&v_nolock, &h_nolock, "warm unlocked install");
    assert_eq!(
        h_err2
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        stderr_str(&v_out2)
            .lines()
            .filter(|l| l.starts_with("npm "))
            .collect::<Vec<_>>(),
        "npm stderr lines (including deprecation warnings) must match plain npm:\n{h_err2}"
    );
    assert!(
        h_err2.contains("old-dep@1.0.0: use new-dep instead"),
        "expected deprecation warning in stderr:\n{h_err2}"
    );

    // Non-debug warm unlocked run: exact stderr parity with vanilla npm!
    let h_quiet = f.project("h-quiet", json!({ "alpha": "^1.0.0" }));
    let mut quiet_cmd = f.hooked_cmd(&h_quiet, &hook_cache, &store, INSTALL);
    quiet_cmd.env_remove("NPM_REFLINK_DEBUG");
    let h_quiet_out = quiet_cmd.output().unwrap();
    assert_ok(&h_quiet_out, "hook quiet warm-nolock");
    assert_eq!(
        stderr_str(&h_quiet_out),
        stderr_str(&v_out2),
        "non-debug stderr must match plain npm byte-for-byte"
    );

    // 4. `npm install extra` on an already-installed project matches vanilla npm.
    let v_add = f.vanilla(&v_nolock, &vanilla_cache, ADD_EXTRA);
    assert_ok(&v_add, "vanilla npm install extra");
    let h_add = f.hooked(&h_nolock, &hook_cache, &store, ADD_EXTRA);
    assert_ok(&h_add, "hook npm install extra");
    assert_install_parity(&v_nolock, &h_nolock, "npm install extra");
    wait_for_packument_indexes(&store, 4); // + extra

    // 5. Out-of-date lockfile (edit package.json to add `extra` after resetting to initial lock).
    let v_upd = f.project("v-upd", json!({ "alpha": "^1.0.0" }));
    let h_upd = f.project("h-upd", json!({ "alpha": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&v_upd, &vanilla_cache, INSTALL),
        "vanilla upd init",
    );
    assert_ok(
        &f.hooked(&h_upd, &hook_cache, &store, INSTALL),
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
        &f.vanilla(&v_upd, &vanilla_cache, INSTALL),
        "vanilla out-of-date lockfile",
    );
    let h_upd_out = f.hooked(&h_upd, &hook_cache, &store, INSTALL);
    assert_ok(&h_upd_out, "hook out-of-date lockfile");
    let upd_err = stderr_str(&h_upd_out);
    let upd_stats = parse_packument_stats(&upd_err).expect("packument index stats on update");
    assert!(
        upd_stats.0 >= 1 && upd_stats.1 == 0 && upd_stats.2 == 0,
        "{upd_err}"
    );
    assert_install_parity(&v_upd, &h_upd, "out-of-date lockfile");
}

#[test]
fn revalidated_304_hits_index_and_republish_200_never_uses_old_index() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("reval");

    // Warm both caches and build Packument Indexes.
    let v_init = f.project("v-init", json!({ "beta": "^1.0.0" }));
    assert_ok(&f.vanilla(&v_init, &vanilla_cache, INSTALL), "vanilla init");
    let h_init = f.project("h-init", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked(&h_init, &hook_cache, &store, INSTALL),
        "hook init",
    );
    wait_for_packument_indexes(&store, 1);

    // 1. `--prefer-online` with unchanged ETag -> 304 Not Modified -> Packument Index HIT!
    f.registry.take_requests();
    let v_304 = f.project("v-304", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&v_304, &vanilla_cache, PREFER_ONLINE),
        "vanilla 304",
    );
    let v_reqs = f.registry.take_requests();

    let h_304 = f.project("h-304", json!({ "beta": "^1.0.0" }));
    let h_304_out = f.hooked(&h_304, &hook_cache, &store, PREFER_ONLINE);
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
    let err_304 = stderr_str(&h_304_out);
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
        &f.vanilla(&v_200, &vanilla_cache, PREFER_ONLINE),
        "vanilla 200 republish",
    );
    let h_200 = f.project("h-200", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.hooked(&h_200, &hook_cache, &store, PREFER_ONLINE),
        "hook 200 republish",
    );
    let lock_h = fs::read_to_string(h_200.join("package-lock.json")).unwrap();
    let lock_v = fs::read_to_string(v_200.join("package-lock.json")).unwrap();
    assert_eq!(lock_h, lock_v);
    assert!(lock_h.contains("\"version\": \"1.2.0\""), "{lock_h}");

    // New body's index is built alongside the old one; a follow-up warm install hits it.
    wait_for_packument_indexes(&store, 2);
    let h_after = f.project("h-after", json!({ "beta": "^1.0.0" }));
    let h_after_out = f.hooked(&h_after, &hook_cache, &store, INSTALL);
    assert_ok(&h_after_out, "hook after republish");
    assert_eq!(
        parse_packument_stats(&stderr_str(&h_after_out)),
        Some((1, 0, 0))
    );
    assert_eq!(
        fs::read_to_string(h_after.join("package-lock.json")).unwrap(),
        lock_v
    );
}

#[test]
fn fallbacks_recover_from_a_corrupt_index_and_a_corrupt_body() {
    let f = Fixture::new();
    let vanilla_cache = f.cache("vanilla");
    let hook_cache = f.cache("hook");
    let store = f.store("fallbacks");

    // Pre-populate BOTH caches using vanilla npm so `store` starts completely empty!
    let v_base = f.project("v-base", json!({ "beta": "^1.0.0" }));
    assert_ok(&f.vanilla(&v_base, &vanilla_cache, INSTALL), "vanilla base");
    let h_prewarm = f.project("h-prewarm", json!({ "beta": "^1.0.0" }));
    assert_ok(
        &f.vanilla(&h_prewarm, &hook_cache, INSTALL),
        "prewarm hook_cache with vanilla",
    );
    let expected_lock = fs::read_to_string(v_base.join("package-lock.json")).unwrap();

    // Case 1: Missing index (warm npm cache, empty Package Store).
    let h_miss = f.project("h-miss", json!({ "beta": "^1.0.0" }));
    let out_miss = f.hooked(&h_miss, &hook_cache, &store, INSTALL);
    assert_ok(&out_miss, "missing index");
    let err_miss = stderr_str(&out_miss);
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
    let out_trunc = f.hooked(&h_trunc, &hook_cache, &store, INSTALL);
    assert_ok(&out_trunc, "truncated index");
    let err_trunc = stderr_str(&out_trunc);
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

    // Case 3: Same-length corruption in the selected version slice of the `_cacache` body.
    // `stat.size` still matches `index.bodySize`, so the hook serves the indexed packument,
    // catches the slice mismatch via BLAKE3, fails SHA-512 verification with `EINTEGRITY`,
    // removes the stale index + corrupt blob + npm HTTP cache entry, and the next install
    // recovers cleanly on the first try (even without Resolution Prefetch retrying).
    let integrity = Integrity::parse(valid_json["integrity"].as_str().unwrap()).unwrap();
    let vanilla_body = content_path(&vanilla_cache.join("_cacache"), &integrity);
    let hook_body = content_path(&hook_cache.join("_cacache"), &integrity);
    assert!(vanilla_body.is_file() && hook_body.is_file());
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

    fs::write(&vanilla_body, &corrupted_body).unwrap();

    let v_corrupt = f.project("v-corrupt", json!({ "beta": "^1.0.0" }));
    let h_corrupt = f.project("h-corrupt", json!({ "beta": "^1.0.0" }));
    let v_corrupt_out = f.vanilla(&v_corrupt, &vanilla_cache, INSTALL);
    let h_corrupt_out = f.hooked_no_resolve_prefetch(&h_corrupt, &hook_cache, &store, INSTALL);
    assert_eq!(
        h_corrupt_out.status.code(),
        v_corrupt_out.status.code(),
        "same-length body corruption exit code must match plain npm\nvanilla:\n{}\nhook:\n{}",
        stderr_str(&v_corrupt_out),
        stderr_str(&h_corrupt_out),
    );
    let err_corrupt = stderr_str(&h_corrupt_out);
    assert!(
        err_corrupt.contains("EINTEGRITY"),
        "expected EINTEGRITY on same-length body corruption:\n{err_corrupt}"
    );
    assert!(!idx_path.exists(), "corrupt body must unlink stale index");
    assert!(!hook_body.exists(), "corrupt body must unlink corrupt blob");

    // Because HTTP cache invalidation ran on the first failure, the very next install succeeds
    // cleanly without failing on a stale `index-v5` entry.
    let h_corrupt_recover = f.project("h-corrupt-recover", json!({ "beta": "^1.0.0" }));
    let out_corrupt_recover =
        f.hooked_no_resolve_prefetch(&h_corrupt_recover, &hook_cache, &store, INSTALL);
    assert_ok(
        &out_corrupt_recover,
        "first-try recovery after same-length body corruption",
    );
    assert_eq!(
        fs::read_to_string(h_corrupt_recover.join("package-lock.json")).unwrap(),
        expected_lock
    );
}

/// A route of [`encoded_registry`]: its status line, `Content-Encoding`, and body.
#[cfg(test)]
type EncodedRoute = (&'static str, Option<&'static str>, Vec<u8>);

/// Serves the routes `build` returns, with an `ETag` and `Cache-Control: public, max-age=300`.
#[cfg(test)]
fn encoded_registry(
    build: impl FnOnce(&str) -> BTreeMap<String, EncodedRoute>,
) -> LocalTarballRegistry {
    LocalTarballRegistry::serve_http(|base| {
        let routes = build(base);
        move |path: &str, _req: &str| {
            let (status, encoding, body) = routes.get(path)?;
            let mut headers = vec![
                ("ETag", format!("\"{path}\"")),
                ("Cache-Control", "public, max-age=300".to_owned()),
            ];
            if let Some(encoding) = encoding {
                headers.push(("Content-Encoding", (*encoding).to_owned()));
            }
            let content_type = if path.ends_with(".tgz") {
                "application/octet-stream"
            } else {
                "application/json"
            };
            Some(HttpReply {
                status,
                content_type: Some(content_type),
                headers,
                body: body.clone(),
            })
        }
    })
}

/// The `packument-tarball` routes for `name@version` (version `1.0.0` unless `version` says
/// otherwise): its packument, sent gzipped, through `pack_body`, and its tarball.
#[cfg(test)]
fn gzipped_package(
    base: &str,
    name: &str,
    version: &str,
    fields: &Value,
    pack_body: impl FnOnce(Vec<u8>) -> Vec<u8>,
) -> [(String, EncodedRoute); 2] {
    let (tgz, integrity, mut mani) = make_pkg_tarball(name, version, fields, &[]);
    let tarball = format!("/{name}/-/{name}-{version}.tgz");
    mani["dist"] = json!({
        "tarball": format!("{base}{tarball}"),
        "integrity": integrity.to_sri(),
    });
    let pack = serde_json::to_vec(&json!({
        "_id": name,
        "name": name,
        "dist-tags": { "latest": version },
        "time": { version: "2024-01-01T00:00:00.000Z" },
        "versions": { version: mani },
    }))
    .unwrap();
    [
        (
            format!("/{name}"),
            ("200 OK", Some("gzip"), pack_body(gzip_payload(&pack))),
        ),
        (tarball, ("200 OK", None, tgz)),
    ]
}

/// A hooked `npm install` with the Packument Index and every prefetch on.
#[cfg(test)]
fn hooked_install(
    dir: &Path,
    scratch: &Path,
    cache: &Path,
    store: &Path,
    hook: &Path,
    registry: &LocalTarballRegistry,
    extra: &[&str],
) -> Output {
    hooked_npm_cmd(dir, scratch, cache, store, hook, true)
        .env_remove("NPM_REFLINK_PREFETCH")
        .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
        .env_remove("NPM_REFLINK_PACKUMENT_INDEX")
        .env("npm_config_registry", registry.url(""))
        .args(["install", "--no-audit", "--no-fund"])
        .args(extra)
        .output()
        .unwrap()
}

/// A plain `npm install` against `registry`.
#[cfg(test)]
fn vanilla_install(
    dir: &Path,
    scratch: &Path,
    cache: &Path,
    registry: &LocalTarballRegistry,
    extra: &[&str],
) -> Output {
    isolated_npm_cmd(dir, scratch, cache)
        .env("npm_config_registry", registry.url(""))
        .args(["install", "--no-audit", "--no-fund"])
        .args(extra)
        .output()
        .unwrap()
}

#[cfg(test)]
fn gzip_payload(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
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
    let registry = encoded_registry(|base| {
        let alpha_deps = json!({ "dependencies": { "beta": "^1.0.0" } });
        gzipped_package(base, "alpha", "1.0.0", &alpha_deps, |b| b)
            .into_iter()
            .chain(gzipped_package(base, "beta", "1.1.0", &json!({}), |b| b))
            .collect()
    });
    let make_proj = |label: &str| {
        let dir = tmp.path().join(label);
        write_json_file(
            &dir.join("package.json"),
            &json!({
                "name": "cold-gzip-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": { "alpha": "^1.0.0" },
            }),
        );
        dir
    };
    let h_cache = tmp.path().join("h-cache");
    let store = tmp.path().join("store");

    let v_dir = make_proj("v-cold");
    let v_out = vanilla_install(
        &v_dir,
        tmp.path(),
        &tmp.path().join("v-cache"),
        &registry,
        &[],
    );
    assert_ok(&v_out, "vanilla cold gzip");

    let h_dir = make_proj("h-cold");
    let h_out = hooked_install(&h_dir, tmp.path(), &h_cache, &store, &hook, &registry, &[]);
    assert_ok(&h_out, "hooked cold gzip");
    let h_err = stderr_str(&h_out);
    assert_eq!(
        parse_ingested_count(&h_err),
        2,
        "expected both cold gzipped packuments ingested via Rust worker:\n{h_err}"
    );
    // Indexes must already exist immediately on exit (no deferred wait needed).
    assert_eq!(packument_index_files(&store).len(), 2);
    for file in ["package-lock.json", "node_modules/.package-lock.json"] {
        assert_eq!(
            fs::read_to_string(h_dir.join(file)).unwrap(),
            fs::read_to_string(v_dir.join(file)).unwrap(),
            "{file}"
        );
    }

    // Unhooked plain `npm install --offline` succeeds against the Rust-populated `_cacache`.
    let offline_dir = make_proj("offline-plain");
    let offline_out = vanilla_install(
        &offline_dir,
        tmp.path(),
        &h_cache,
        &registry,
        &["--offline"],
    );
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
    let warm_out = hooked_install(
        &warm_dir,
        tmp.path(),
        &h_cache,
        &store,
        &hook,
        &registry,
        &[],
    );
    assert_ok(&warm_out, "hooked warm after cold gzip ingest");
    let warm_err = stderr_str(&warm_out);
    assert_eq!(
        parse_packument_stats(&warm_err),
        Some((2, 0, 0)),
        "expected 2 index hits on warm follow-up:\n{warm_err}"
    );

    // No temp files left behind in `_cacache/tmp`.
    let leftovers: Vec<_> = fs::read_dir(h_cache.join("_cacache/tmp"))
        .into_iter()
        .flatten()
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

#[test]
fn cold_packument_compressed_errors_and_truncated_gzip_match_vanilla() {
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let denied_msg = "blocked by gzip registry policy";
    let registry = encoded_registry(|base| {
        let denied = serde_json::to_vec(&json!({ "error": denied_msg })).unwrap();
        // Strip the 8-byte gzip CRC32+ISIZE trailer; minipass-fetch accepts this via
        // Z_SYNC_FLUSH while strict decoders reject it.
        let truncate = |gz: Vec<u8>| gz[..gz.len() - 8].to_vec();
        let mut routes: BTreeMap<String, EncodedRoute> =
            gzipped_package(base, "trunc-gz-pkg", "1.0.0", &json!({}), truncate).into();
        routes.insert(
            "/denied-gzip".to_owned(),
            ("403 Forbidden", Some("gzip"), gzip_payload(&denied)),
        );
        routes
    });
    let make_proj = |label: &str, dep: &str| {
        let dir = tmp.path().join(label);
        write_json_file(
            &dir.join("package.json"),
            &json!({
                "name": "cold-error-parity-fixture",
                "version": "1.0.0",
                "private": true,
                "dependencies": { dep: "^1.0.0" },
            }),
        );
        dir
    };
    let run_both = |label: &str, dep: &str| {
        let v_dir = make_proj(&format!("v-{label}"), dep);
        let h_dir = make_proj(&format!("h-{label}"), dep);
        let v_out = vanilla_install(
            &v_dir,
            tmp.path(),
            &tmp.path().join(format!("vc-{label}")),
            &registry,
            &[],
        );
        let h_out = hooked_install(
            &h_dir,
            tmp.path(),
            &tmp.path().join(format!("hc-{label}")),
            &tmp.path().join(format!("store-{label}")),
            &hook,
            &registry,
            &[],
        );
        (v_dir, v_out, h_dir, h_out)
    };

    // A compressed 403 JSON response keeps the decoded registry error message.
    let (_, v_out, _, h_out) = run_both("denied", "denied-gzip");
    assert!(!v_out.status.success(), "vanilla 403 must fail");
    assert_eq!(h_out.status.code(), v_out.status.code(), "403 exit code");
    for (who, out) in [("vanilla", &v_out), ("hooked", &h_out)] {
        let err = stderr_str(out);
        assert!(
            err.contains(denied_msg),
            "{who} stderr lost registry error {denied_msg:?}:\n{err}"
        );
    }

    // A gzipped 200 packument missing its 8-byte gzip footer is accepted by vanilla npm via
    // Z_SYNC_FLUSH; the hook must fall back to npm's decoder and match vanilla's lockfile.
    let (v_dir, v_out, h_dir, h_out) = run_both("trunc", "trunc-gz-pkg");
    assert_ok(&v_out, "vanilla truncated gzip footer");
    assert_ok(&h_out, "hooked truncated gzip footer");
    assert_eq!(
        fs::read_to_string(h_dir.join("package-lock.json")).unwrap(),
        fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
        "truncated gzip footer lockfile mismatch"
    );
}
