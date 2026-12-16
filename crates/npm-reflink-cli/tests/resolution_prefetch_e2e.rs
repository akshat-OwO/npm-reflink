//! Resolution Prefetch: when npm resolves (no lockfile, `npm install <pkg>`, `--package-lock-only`),
//! the hook fetches every packument the resolution needs at once, shares them with Arborist in
//! memory, and downloads the tarballs it expects npm to install into the Package Store. Every
//! scenario runs real npm against a local registry that logs each request, and compares the
//! lockfile with plain npm's.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
};

use common::*;
use serde_json::{Value, json};
use tempfile::TempDir;

/// One published version of a registry package.
#[cfg(test)]
struct Version {
    name: &'static str,
    version: &'static str,
    /// Extra `package.json` fields (dependencies, `os`, ...).
    fields: Value,
}

#[cfg(test)]
fn version(name: &'static str, version: &'static str, fields: Value) -> Version {
    Version {
        name,
        version,
        fields,
    }
}

/// `len` bytes gzip can't shrink (a xorshift sequence), for a tarball over 1 MiB.
#[cfg(test)]
fn incompressible(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[cfg(test)]
fn tarball_path(name: &str, version: &str) -> String {
    format!("/{name}/-/{name}-{version}.tgz")
}

/// The registry's packages:
/// - `app-a` depends on `shared@^1` and `pinned@^1`, optionally on `plat-only` (which no
///   platform installs, nor `plat-helper`, which only it depends on), and on the peer `peer-x`.
/// - `shared` has 1.0.0, 1.1.0 and 2.0.0; the root also aliases `npm:shared@^2`.
/// - `pinned` has 1.0.0 and 1.2.0; the root overrides it to 1.0.0.
/// - `dev-tool` is a root devDependency, `extra` is only ever added with `npm install extra`.
/// - `big-blob`'s tarball is over 1 MiB, so the hook unpacks it into the Package Store as it
///   downloads.
#[cfg(test)]
fn versions() -> Vec<Version> {
    vec![
        version(
            "app-a",
            "1.0.0",
            json!({
                "dependencies": { "shared": "^1.0.0", "pinned": "^1.0.0", "big-blob": "^1.0.0" },
                "optionalDependencies": { "plat-only": "^1.0.0" },
                "peerDependencies": { "peer-x": "^1.0.0" },
            }),
        ),
        version("shared", "1.0.0", json!({})),
        version("big-blob", "1.0.0", json!({})),
        version("shared", "1.1.0", json!({})),
        version("shared", "2.0.0", json!({})),
        version("pinned", "1.0.0", json!({})),
        version("pinned", "1.2.0", json!({})),
        version(
            "plat-only",
            "1.0.0",
            json!({
                "os": ["npm-reflink-nowhere"],
                "dependencies": { "plat-helper": "^1.0.0" },
            }),
        ),
        version("plat-helper", "1.0.0", json!({})),
        version("peer-x", "1.0.0", json!({})),
        version("dev-tool", "1.0.0", json!({})),
        version(
            "extra",
            "1.0.0",
            json!({ "dependencies": { "shared": "^1.0.0" } }),
        ),
    ]
}

#[cfg(test)]
struct Fixture {
    scratch: TempDir,
    registry: LocalTarballRegistry,
    requests: Arc<Mutex<Vec<String>>>,
    hook: PathBuf,
}

#[cfg(test)]
impl Fixture {
    fn new() -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let registry = LocalTarballRegistry::serve(move |base| {
            let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
            for v in versions() {
                let mut manifest = json!({
                    "name": v.name,
                    "version": v.version,
                    "license": "MIT",
                });
                if let Value::Object(fields) = &v.fields {
                    for (key, value) in fields {
                        manifest[key] = value.clone();
                    }
                }
                let index = format!("module.exports = '{}@{}';\n", v.name, v.version);
                let manifest_text = serde_json::to_string(&manifest).unwrap();
                let blob = if v.name == "big-blob" {
                    incompressible(3 * 512 * 1024)
                } else {
                    Vec::new()
                };
                let mut files = vec![
                    ("package.json", manifest_text.as_bytes(), 0o644),
                    ("index.js", index.as_bytes(), 0o644),
                ];
                if !blob.is_empty() {
                    files.push(("blob.bin", blob.as_slice(), 0o644));
                }
                let (tgz, integrity) = build_tgz(&files);
                let path = tarball_path(v.name, v.version);
                manifest["dist"] = json!({
                    "tarball": format!("{base}{path}"),
                    "integrity": integrity.to_sri(),
                });
                routes.insert(path, tgz);
                let packument = packuments
                    .entry(v.name)
                    .or_insert_with(|| json!({ "name": v.name, "dist-tags": {}, "versions": {} }));
                packument["versions"][v.version] = manifest;
                packument["dist-tags"]["latest"] = json!(v.version);
            }
            for (name, packument) in packuments {
                routes.insert(format!("/{name}"), serde_json::to_vec(&packument).unwrap());
            }
            move |path: &str, _head: &str| {
                seen.lock().unwrap().push(path.to_owned());
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        });
        Self {
            scratch,
            registry,
            requests,
            hook,
        }
    }

    /// A project without a lockfile: `app-a`, the `npm:shared@^2` alias, the dev tool, and an
    /// override pinning `pinned` to 1.0.0.
    fn project(&self, label: &str) -> PathBuf {
        self.project_with(label, &json!({}))
    }

    /// [`Fixture::project`] with `extra` added to its dependencies.
    fn project_with(&self, label: &str, extra: &Value) -> PathBuf {
        let dir = self.scratch.path().join("projects").join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.registry.url("")),
        )
        .unwrap();
        let mut root = json!({
            "name": "resolution-prefetch-fixture",
            "version": "1.0.0",
            "dependencies": { "app-a": "^1.0.0", "aliased": "npm:shared@^2.0.0" },
            "devDependencies": { "dev-tool": "^1.0.0" },
            "overrides": { "pinned": "1.0.0" },
        });
        if let Value::Object(extra) = extra {
            for (name, spec) in extra {
                root["dependencies"][name] = spec.clone();
            }
        }
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&root).unwrap(),
        )
        .unwrap();
        dir
    }

    fn cache(&self, label: &str) -> PathBuf {
        self.scratch.path().join("caches").join(label)
    }

    fn store(&self) -> PathBuf {
        self.scratch.path().join("store")
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let out = isolated_npm_cmd(project, self.scratch.path(), &self.cache("vanilla"))
            .args(args)
            .output()
            .unwrap();
        assert_ok(&out, "vanilla npm");
        out
    }

    fn hooked_cmd(&self, project: &Path, cache: &Path, args: &[&str]) -> Command {
        let mut cmd = hooked_npm_cmd(
            project,
            self.scratch.path(),
            cache,
            &self.store(),
            &self.hook,
            true,
        );
        cmd.env_remove("NPM_REFLINK_PREFETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH")
            .env_remove("NPM_REFLINK_RESOLVE_PREFETCH_DRAIN")
            .args(args);
        cmd
    }

    fn hooked(&self, project: &Path, cache: &Path, args: &[&str]) -> Output {
        let out = self.hooked_cmd(project, cache, args).output().unwrap();
        assert_ok(&out, "hooked npm");
        out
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
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        stderr(out)
    );
}

#[cfg(test)]
fn lockfile(project: &Path) -> String {
    fs::read_to_string(project.join("package-lock.json")).unwrap()
}

/// How many times each path was requested.
#[cfg(test)]
fn counts(requests: &[String]) -> BTreeMap<&str, usize> {
    let mut out = BTreeMap::new();
    for path in requests {
        *out.entry(path.as_str()).or_insert(0) += 1;
    }
    out
}

/// The Extract Hook's `hits=N (M prefetched) misses=K` counts from a debug run.
#[cfg(test)]
fn extract_counts(err: &str) -> (usize, usize, usize) {
    let line = err
        .lines()
        .find(|l| l.contains("extract hook: hits="))
        .unwrap_or_else(|| panic!("no extract hook summary:\n{err}"));
    let number = |after: &str| -> usize {
        line.split(after)
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    (number("hits="), number(" ("), number("misses="))
}

/// `plat-helper` is needed only by `plat-only`, which this platform excludes. npm 11.6.2 and later
/// leave both out (Arborist's inert optional set), and so does the prefetch. npm 10 and earlier
/// npm 11 releases still extract `plat-helper` before they roll back the failed optional, so there
/// npm downloads it itself: one Extract Hook miss, and no request from the prefetch. Returns the
/// misses it accounts for.
fn assert_plat_helper(requests: &[String], err: &str) -> usize {
    let helper = tarball_path("plat-helper", "1.0.0");
    let fetched = requests.iter().filter(|path| **path == helper).count();
    if !active_npm_marks_inert_optionals() {
        assert!(fetched <= 1, "{requests:?}\n{err}");
        fetched
    } else {
        assert_eq!(fetched, 0, "{requests:?}\n{err}");
        0
    }
}

#[test]
fn resolution_prefetch_matches_npm_on_cold_warm_and_add_installs() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let vanilla_requests = fx.take_requests();

    let hooked = fx.project("hooked");
    let out = fx.hooked(
        &hooked,
        &fx.cache("hooked"),
        &["install", "--no-audit", "--no-fund"],
    );
    let err = stderr(&out);
    let requests = fx.take_requests();

    assert_eq!(
        lockfile(&vanilla),
        lockfile(&hooked),
        "lockfile differs\n{err}"
    );
    assert!(err.contains("resolution prefetch: started"), "{err}");
    // The resolution wrappers are in place on this npm. A `hosted-git-info` or semver major they
    // weren't checked against fails here instead of silently costing the speedup.
    let wrapped = err
        .lines()
        .find_map(|line| line.split("resolution wrappers: ").nth(1))
        .unwrap_or_else(|| panic!("no resolution wrappers line:\n{err}"));
    for module in ["hosted-git-info", "semver"] {
        let count: usize = wrapped
            .split_whitespace()
            .find_map(|field| field.strip_prefix(&format!("{module}=")))
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        assert!(count > 0, "{module} not wrapped: {wrapped}\n{err}");
    }

    // Every packument and tarball once: Arborist read the prefetched packuments, and reify's
    // extractions were Store hits on what the prefetch downloaded.
    for (path, n) in counts(&requests) {
        assert_eq!(n, 1, "{path} requested {n} times: {requests:?}\n{err}");
    }
    // The override, the platform filter, and the resolved ranges left nothing to guess wrong:
    // the hooked install made exactly the requests plain npm made.
    let mut expected: Vec<&String> = vanilla_requests.iter().collect();
    let mut actual: Vec<&String> = requests.iter().collect();
    expected.sort();
    expected.dedup();
    actual.sort();
    assert_eq!(actual, expected, "{err}");
    assert!(!requests.contains(&tarball_path("pinned", "1.2.0")));
    assert!(!requests.contains(&tarball_path("plat-only", "1.0.0")));
    let helper_misses = assert_plat_helper(&requests, &err);

    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!(misses, helper_misses, "{err}");
    assert!(hits > 0 && prefetched == hits, "{err}");
    assert!(
        err.contains("(1 streamed)"),
        "big-blob wasn't streamed:\n{err}"
    );

    // Another project and an empty npm cache: only the Package Store has the tarballs.
    let second = fx.project("second");
    let out = fx.hooked(
        &second,
        &fx.cache("second"),
        &["install", "--no-audit", "--no-fund"],
    );
    let err = stderr(&out);
    let requests = fx.take_requests();
    assert!(
        requests.iter().all(|p| !p.ends_with(".tgz")),
        "{requests:?}\n{err}"
    );
    assert_eq!(lockfile(&hooked), lockfile(&second));
    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!((prefetched, misses), (0, 0), "{err}");
    // The post-resolve Fast-Path Install builds the tree Arborist resolved from the Package
    // Store; otherwise the Extract Hook serves each tarball from it.
    assert!(
        hits > 0 || err.contains("post-resolve fast-path: status=done"),
        "{err}"
    );

    // Add to the original locked projects. The warm check used a separate project and cache.
    fx.vanilla(&vanilla, &["install", "extra", "--no-audit", "--no-fund"]);
    fx.take_requests();
    // A fresh npm cache: whatever the hook fetches shows in the log.
    let out = fx.hooked(
        &hooked,
        &fx.cache("hooked-add"),
        &["install", "extra", "--no-audit", "--no-fund"],
    );
    let err = stderr(&out);
    let requests = fx.take_requests();
    assert_eq!(lockfile(&vanilla), lockfile(&hooked), "{err}");
    // `extra`'s own `shared@^1` is already locked at the root: the walk stops there.
    assert!(requests.contains(&"/extra".to_owned()), "{requests:?}");
    assert!(
        !requests
            .iter()
            .any(|p| p.starts_with("/app-a") || p.starts_with("/dev-tool")),
        "locked packages were prefetched: {requests:?}\n{err}"
    );
}

#[test]
fn package_lock_only_fetches_packuments_but_no_tarball() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &["install", "--package-lock-only"]);
    fx.take_requests();

    let hooked = fx.project("hooked");
    let out = fx.hooked(
        &hooked,
        &fx.cache("hooked"),
        &["install", "--package-lock-only"],
    );
    let err = stderr(&out);
    let requests = fx.take_requests();
    assert!(
        err.contains("resolution prefetch: started (packuments only)"),
        "{err}"
    );
    assert!(
        requests.iter().all(|p| !p.ends_with(".tgz")),
        "{requests:?}\n{err}"
    );
    for (path, n) in counts(&requests) {
        assert_eq!(n, 1, "{path} requested {n} times\n{err}");
    }
    assert_eq!(lockfile(&vanilla), lockfile(&hooked));
}

#[test]
fn switches_turn_resolution_prefetch_off() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    for (key, label) in [
        ("NPM_REFLINK_RESOLVE_PREFETCH", "resolve-off"),
        ("NPM_REFLINK_PREFETCH", "all-off"),
    ] {
        let project = fx.project(label);
        let out = fx
            .hooked_cmd(
                &project,
                &fx.cache(label),
                &["install", "--no-audit", "--no-fund"],
            )
            .env(key, "0")
            .output()
            .unwrap();
        assert_ok(&out, label);
        let err = stderr(&out);
        assert!(
            err.contains(&format!("resolution prefetch off: {key}=0")),
            "{err}"
        );
        assert!(!err.contains("resolution prefetch: started"), "{err}");
        let (_, prefetched, _) = extract_counts(&err);
        assert_eq!(prefetched, 0, "{err}");
        assert_eq!(lockfile(&vanilla), lockfile(&project));
    }
}

/// A cold install from a lockfile on npm's path (here `npm ci` with the Fast-Path off, as for an
/// `install-strategy=linked` project) downloads every tarball the lockfile pins while Arborist
/// resolves, and reify's extractions are all Store hits on those downloads.
#[test]
fn a_locked_install_on_npms_path_prefetches_every_pinned_tarball() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let hooked = fx.project("hooked");
    fs::copy(
        vanilla.join("package-lock.json"),
        hooked.join("package-lock.json"),
    )
    .unwrap();
    fx.take_requests();

    let out = fx
        .hooked_cmd(
            &hooked,
            &fx.cache("hooked"),
            &["ci", "--no-audit", "--no-fund"],
        )
        .env("NPM_REFLINK_FAST_PATH", "0")
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let err = stderr(&out);
    let requests = fx.take_requests();
    assert_eq!(lockfile(&vanilla), lockfile(&hooked), "{err}");
    // A lockfile install fetches no packument, and each tarball once.
    assert!(
        requests.iter().all(|p| p.ends_with(".tgz")),
        "{requests:?}\n{err}"
    );
    for (path, n) in counts(&requests) {
        assert_eq!(n, 1, "{path} requested {n} times\n{err}");
    }
    assert!(!requests.contains(&tarball_path("plat-only", "1.0.0")));
    let helper_misses = assert_plat_helper(&requests, &err);
    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!(misses, helper_misses, "{err}");
    assert!(hits > 0 && prefetched == hits, "{err}");
    assert!(
        err.contains("(1 streamed)"),
        "big-blob wasn't streamed:\n{err}"
    );
}

/// A cold Fast-Path Install fetches what the Package Store lacks first: a tarball over 1 MiB is
/// unpacked into the Package Store as it downloads, and the install matches plain `npm ci`.
#[test]
fn a_cold_fast_path_install_streams_large_tarballs_into_the_store() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    fs::remove_dir_all(vanilla.join("node_modules")).unwrap();
    fx.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    let hooked = fx.project("hooked");
    fs::copy(
        vanilla.join("package-lock.json"),
        hooked.join("package-lock.json"),
    )
    .unwrap();
    fx.take_requests();

    let out = fx.hooked(
        &hooked,
        &fx.cache("hooked"),
        &["ci", "--no-audit", "--no-fund"],
    );
    let err = stderr(&out);
    assert!(err.contains("fast-path status=done"), "{err}");
    assert!(err.contains("(1 streamed)"), "{err}");
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
        false,
    );
}

/// Runs `cmd` to completion, or panics after `secs` seconds instead of hanging the suite.
#[cfg(test)]
fn output_within(cmd: &mut Command, secs: u64) -> Output {
    use std::{
        io::Read as _,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out = thread::spawn(move || {
        let mut buf = Vec::new();
        out_pipe.read_to_end(&mut buf).unwrap();
        buf
    });
    let err = thread::spawn(move || {
        let mut buf = Vec::new();
        err_pipe.read_to_end(&mut buf).unwrap();
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!(
                "still running after {secs}s:\n{}",
                String::from_utf8_lossy(&err.join().unwrap())
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

#[test]
fn a_streaming_ingestion_that_exits_early_falls_back_to_npms_cache() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    // `ingest-stream` exits without reading a byte, so writes back up and the pipe closes while
    // the download is paused. Every other call runs the real binary.
    let wrapper = fx.scratch.path().join("npm-reflink-early-exit");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = ingest-stream ]; then exit 0; fi\nexec '{}' \"$@\"\n",
            bin_path().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let hooked = fx.project("hooked");
    let out = output_within(
        fx.hooked_cmd(
            &hooked,
            &fx.cache("hooked"),
            &["install", "--no-audit", "--no-fund"],
        )
        .env("NPM_REFLINK_BIN", &wrapper),
        120,
    );
    assert_ok(&out, "hooked npm install");
    let err = stderr(&out);
    let requests = fx.take_requests();
    // The download finished through pacote, and the Package Store took `big-blob` from
    // `_cacache`: reify served it from the store without a request of its own.
    assert_eq!(
        counts(&requests)
            .get(tarball_path("big-blob", "1.0.0").as_str())
            .copied(),
        Some(1),
        "{requests:?}\n{err}"
    );
    assert!(err.contains("tarballs finally"), "{err}");
    assert!(err.contains("(0 streamed)"), "{err}");
    let helper_misses = assert_plat_helper(&requests, &err);
    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!(misses, helper_misses, "{err}");
    assert!(hits > 0 && prefetched == hits, "{err}");
}

#[test]
fn omit_peer_downloads_no_peer_only_tarball() {
    if !assert_npm_available() {
        return;
    }
    let fx = Fixture::new();
    let args = ["install", "--omit=peer", "--no-audit", "--no-fund"];
    let vanilla = fx.project("vanilla");
    fx.vanilla(&vanilla, &args);
    let vanilla_requests = fx.take_requests();
    assert!(!vanilla_requests.contains(&tarball_path("peer-x", "1.0.0")));

    let hooked = fx.project("hooked");
    let out = fx.hooked(&hooked, &fx.cache("hooked"), &args);
    let err = stderr(&out);
    let requests = fx.take_requests();
    assert_eq!(lockfile(&vanilla), lockfile(&hooked), "{err}");
    assert!(
        !requests.contains(&tarball_path("peer-x", "1.0.0")),
        "{requests:?}\n{err}"
    );
    let mut expected: Vec<&String> = vanilla_requests.iter().collect();
    let mut actual: Vec<&String> = requests.iter().collect();
    expected.sort();
    expected.dedup();
    actual.sort();
    assert_eq!(actual, expected, "{err}");
}

/// npm 11 and later gate URL dependencies with `allow-remote`. Arborist exempts a tarball only
/// when every edge to it is a registry spec and its URL is on that package's registry, and so does
/// the prefetch: under `allow-remote=none` it still downloads every registry package, but never a
/// URL dependency npm refuses, even one whose URL is on the registry.
#[test]
fn allow_remote_none_prefetches_only_what_npm_may_fetch() {
    if !assert_npm_available() || npm_major_version().is_some_and(|major| major <= 10) {
        return;
    }
    let fx = Fixture::new();
    let remote = format!("{}{}", fx.registry.url(""), tarball_path("extra", "1.0.0"));
    let remote_deps = json!({ "remote-dep": remote });
    let ci = |project: &Path, label: &str| {
        fx.hooked_cmd(
            project,
            &fx.cache(label),
            &["ci", "--allow-remote=none", "--no-audit", "--no-fund"],
        )
        .env("NPM_REFLINK_FAST_PATH", "0")
        .output()
        .unwrap()
    };

    // Registry packages only: every tarball is prefetched, and npm extracts each from the store.
    let locked = fx.project("locked");
    fx.vanilla(
        &locked,
        &["install", "--allow-remote=all", "--no-audit", "--no-fund"],
    );
    fx.take_requests();
    let out = ci(&locked, "registry-only");
    assert_ok(&out, "hooked npm ci --allow-remote=none");
    let err = stderr(&out);
    let requests = fx.take_requests();
    let helper_misses = assert_plat_helper(&requests, &err);
    let (hits, prefetched, misses) = extract_counts(&err);
    assert_eq!(misses, helper_misses, "{err}");
    assert!(hits > 0 && prefetched == hits, "{err}");

    // A URL dependency on the registry's own host: npm refuses it, and the prefetch never
    // requests it either. An npm without the setting fetches it.
    if !active_npm_defines_allow_remote() {
        return;
    }
    let with_remote = fx.project_with("with-remote", &remote_deps);
    fx.vanilla(
        &with_remote,
        &["install", "--allow-remote=all", "--no-audit", "--no-fund"],
    );
    fx.take_requests();
    let vanilla_ci = isolated_npm_cmd(&with_remote, fx.scratch.path(), &fx.cache("vanilla-ci"))
        .args(["ci", "--allow-remote=none", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        !vanilla_ci.status.success(),
        "vanilla npm ci should refuse the URL dependency"
    );
    assert!(
        stderr(&vanilla_ci).contains("EALLOWREMOTE"),
        "{}",
        stderr(&vanilla_ci)
    );
    assert!(!fx.take_requests().contains(&tarball_path("extra", "1.0.0")));

    let hooked = fx.project_with("hooked-remote", &remote_deps);
    fs::copy(
        with_remote.join("package-lock.json"),
        hooked.join("package-lock.json"),
    )
    .unwrap();
    let out = ci(&hooked, "with-remote");
    let err = stderr(&out);
    assert_eq!(out.status.code(), vanilla_ci.status.code(), "{err}");
    assert!(err.contains("EALLOWREMOTE"), "{err}");
    let requests = fx.take_requests();
    assert!(
        !requests.contains(&tarball_path("extra", "1.0.0")),
        "{requests:?}\n{err}"
    );
}

/// The `allow-remote` exemption follows Arborist's `#isRegistryResolvedTarball`, on the URL npm
/// actually fetches: a URL that `replace-registry-host` moves, for example a scoped tarball that
/// `always` sends to the default registry, gets none.
#[test]
fn allow_remote_exemption_matches_arborist_after_registry_rewrites() {
    if !assert_npm_available() {
        return;
    }
    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    const SCRIPT: &str = r#"
const { registryExemption } = require(process.argv[1]);
const { pickRegistry } = require(require.resolve('npm-registry-fetch', { paths: [process.argv[2]] }));
const r1 = 'https://r1.example/';
const r2 = 'https://r2.example/scoped/';
const scoped = 'https://r2.example/scoped/@s/x/-/x-1.0.0.tgz';
const cases = {
  defaultRegistry: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  nonRegistryEdge: ['foo', 'https://r1.example/foo/-/foo-1.0.0.tgz', false, { registry: r1 }],
  scopedRegistry: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2 }],
  scopedRewrittenAlways: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'always' }],
  scopedRewrittenByUrl: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'https://r2.example/scoped' }],
  scopedNever: ['@s/x', scoped, true, { registry: r1, '@s:registry': r2, replaceRegistryHost: 'never' }],
  npmjsPinBehindMirror: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1 }],
  npmjsPinNever: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: r1, replaceRegistryHost: 'never' }],
  npmjsDefault: ['foo', 'https://registry.npmjs.org/foo/-/foo-1.0.0.tgz', true, { registry: 'https://registry.npmjs.org/' }],
  outsideRegistryPath: ['foo', 'https://r1.example/other/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/' }],
  insideRegistryPath: ['foo', 'https://r1.example/npm/foo/-/foo-1.0.0.tgz', true, { registry: 'https://r1.example/npm/', replaceRegistryHost: 'never' }],
};
const out = {};
for (const [label, [name, resolved, edges, opts]] of Object.entries(cases)) {
  out[label] = registryExemption(name, resolved, edges, opts, pickRegistry);
}
process.stdout.write(JSON.stringify(out));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = Command::new(node)
        .args(["-e", SCRIPT, hook])
        .arg(&npm_dir)
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report,
        json!({
            "defaultRegistry": true,
            "nonRegistryEdge": false,
            "scopedRegistry": true,
            "scopedRewrittenAlways": false,
            "scopedRewrittenByUrl": false,
            "scopedNever": true,
            "npmjsPinBehindMirror": false,
            "npmjsPinNever": false,
            "npmjsDefault": true,
            "outsideRegistryPath": false,
            "insideRegistryPath": true,
        })
    );
}
