#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::{cacache::content_path, integrity_lookup::Sha1Digest, store::Integrity};
use sha1::{Digest as _, Sha1};
use tempfile::TempDir;

#[cfg(test)]
struct Pkg {
    name: String,
    tgz: Vec<u8>,
    integrity: Integrity,
    dependencies: BTreeMap<String, String>,
    bin: Option<(String, String)>,
    lock_integrity: LockIntegrity,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockIntegrity {
    Sha512,
    Sha1,
    Absent,
}

#[cfg(test)]
impl Pkg {
    fn new(name: &str, files: &[(&str, &[u8], u32)]) -> Self {
        let (tgz, integrity) = build_tgz(files);
        Self {
            name: name.to_owned(),
            tgz,
            integrity,
            dependencies: BTreeMap::new(),
            bin: None,
            lock_integrity: LockIntegrity::Sha512,
        }
    }

    fn with_lock_integrity(mut self, lock_integrity: LockIntegrity) -> Self {
        self.lock_integrity = lock_integrity;
        self
    }

    fn plain(name: &str) -> Self {
        let manifest = format!(r#"{{"name":"{name}","version":"1.0.0","license":"MIT"}}"#);
        let index = format!("module.exports = '{name}';\n");
        Self::new(
            name,
            &[
                ("package.json", manifest.as_bytes(), 0o644),
                ("index.js", index.as_bytes(), 0o644),
            ],
        )
    }

    fn tarball_path(&self) -> String {
        let base = self.name.rsplit('/').next().unwrap_or(&self.name);
        format!("/{}/-/{base}-1.0.0.tgz", self.name)
    }
}

#[cfg(test)]
fn basic_packages() -> Vec<Pkg> {
    let mut alpha = Pkg::new(
        "alpha-pkg",
        &[
            (
                "package.json",
                br#"{"name":"alpha-pkg","version":"1.0.0","license":"MIT","dependencies":{"beta-pkg":"^1.0.0"}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = 'alpha';\n", 0o644),
        ],
    );
    alpha
        .dependencies
        .insert("beta-pkg".to_owned(), "^1.0.0".to_owned());
    let mut tool = Pkg::new(
        "@demo/tool",
        &[
            (
                "package.json",
                br#"{"name":"@demo/tool","version":"1.0.0","license":"MIT","bin":{"demo-tool":"bin/cli.js"}}"#,
                0o644,
            ),
            (
                "bin/cli.js",
                b"#!/usr/bin/env node\nconsole.log('demo-tool');\n",
                0o755,
            ),
        ],
    );
    tool.bin = Some(("demo-tool".to_owned(), "bin/cli.js".to_owned()));
    vec![alpha, Pkg::plain("beta-pkg"), tool]
}

#[cfg(test)]
#[derive(Clone)]
enum Serve {
    Tarball,
    NotFound,
    Corrupt,
    Held(Arc<AtomicBool>),
}

#[cfg(test)]
type PacoteHeaders = (String, Vec<String>);

#[cfg(test)]
struct Fixture {
    scratch: TempDir,
    packages: Vec<Pkg>,
    registry: LocalTarballRegistry,
    requests: Arc<Mutex<Vec<String>>>,
    pacote_headers: Arc<Mutex<Vec<PacoteHeaders>>>,
    hook: PathBuf,
}

#[cfg(test)]
impl Fixture {
    fn new(packages: Vec<Pkg>, overrides: &[(&str, Serve)]) -> Self {
        let scratch = TempDir::new().unwrap();
        let hook = write_isolated_hook(&scratch.path().join("home"));
        let mut routes: BTreeMap<String, (Serve, Vec<u8>)> = packages
            .iter()
            .map(|p| (p.tarball_path(), (Serve::Tarball, p.tgz.clone())))
            .collect();
        for (name, serve) in overrides {
            let pkg = packages.iter().find(|p| p.name == *name).unwrap();
            routes.get_mut(&pkg.tarball_path()).unwrap().0 = serve.clone();
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let pacote_headers = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let seen_headers = Arc::clone(&pacote_headers);
        let registry = LocalTarballRegistry::serve(move |_| {
            move |path: &str, head: &str| {
                seen.lock().unwrap().push(path.to_owned());
                let mut pacote: Vec<String> = head
                    .lines()
                    .map(|line| line.trim().to_ascii_lowercase())
                    .filter(|line| line.starts_with("pacote-"))
                    .collect();
                pacote.sort();
                seen_headers.lock().unwrap().push((path.to_owned(), pacote));
                match routes.get(path)? {
                    (Serve::Tarball, body) => Some(body.clone()),
                    (Serve::NotFound, _) => None,
                    (Serve::Corrupt, body) => {
                        let mut corrupt = body.clone();
                        corrupt.reverse();
                        Some(corrupt)
                    }
                    (Serve::Held(released), body) => {
                        let start = Instant::now();
                        while !released.load(Ordering::Relaxed)
                            && start.elapsed() < Duration::from_secs(60)
                        {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Some(body.clone())
                    }
                }
                .map(|body| RegistryReply {
                    headers: Vec::new(),
                    body,
                })
            }
        });
        Self {
            scratch,
            packages,
            registry,
            requests,
            pacote_headers,
            hook,
        }
    }

    fn pkg(&self, name: &str) -> &Pkg {
        self.packages.iter().find(|p| p.name == name).unwrap()
    }

    fn project(&self, label: &str) -> PathBuf {
        let dir = self.scratch.path().join("projects").join(label);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", self.registry.url("")),
        )
        .unwrap();
        let nested: Vec<&str> = self
            .packages
            .iter()
            .flat_map(|p| p.dependencies.keys().map(String::as_str))
            .collect();
        let deps: serde_json::Map<String, serde_json::Value> = self
            .packages
            .iter()
            .filter(|p| !nested.contains(&p.name.as_str()))
            .map(|p| (p.name.clone(), "^1.0.0".into()))
            .collect();
        let root = serde_json::json!({
            "name": "prefetch-fixture", "version": "1.0.0", "dependencies": deps,
        });
        let lock_root = root.clone();
        let mut packages = serde_json::Map::new();
        packages.insert(String::new(), lock_root);
        for p in &self.packages {
            let mut entry = serde_json::json!({
                "version": "1.0.0",
                "resolved": self.registry.url(&p.tarball_path()),
                "license": "MIT",
            });
            match p.lock_integrity {
                LockIntegrity::Sha512 => entry["integrity"] = p.integrity.to_sri().into(),
                LockIntegrity::Sha1 => {
                    entry["integrity"] = Sha1Digest(Sha1::digest(&p.tgz).into()).to_sri().into();
                }
                LockIntegrity::Absent => {}
            }
            if !p.dependencies.is_empty() {
                entry["dependencies"] = serde_json::to_value(&p.dependencies).unwrap();
            }
            if let Some((name, target)) = &p.bin {
                entry["bin"] = serde_json::json!({ name: target });
            }
            packages.insert(format!("node_modules/{}", p.name), entry);
        }
        let lock = serde_json::json!({
            "name": "prefetch-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&root).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
        dir
    }

    fn dir(&self, label: &str) -> PathBuf {
        let dir = self.scratch.path().join(label);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_cache(&self, cache: &Path, names: &[&str]) {
        for name in names {
            let p = self.pkg(name);
            write_cacache_blob(cache, &p.integrity, &p.tgz);
        }
    }

    fn take_pacote_headers(&self, tarball_path: &str) -> Vec<Vec<String>> {
        let mut all = self.pacote_headers.lock().unwrap();
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *all)
            .into_iter()
            .partition(|(path, _)| path == tarball_path);
        *all = kept;
        taken.into_iter().map(|(_, headers)| headers).collect()
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn npm(&self, project: &Path, cache: &Path, args: &[&str]) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.scratch.path(), cache);
        cmd.args(args);
        cmd
    }

    fn hooked(
        &self,
        project: &Path,
        cache: &Path,
        store: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Command {
        let mut cmd = hooked_npm_cmd(project, self.scratch.path(), cache, store, &self.hook, true);
        cmd.env_remove("NPM_REFLINK_PREFETCH").args(args);
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd
    }
}

#[cfg(test)]
fn tarball_requests(requests: &[String]) -> Vec<String> {
    let mut tarballs: Vec<String> = requests
        .iter()
        .filter(|path| path.ends_with(".tgz"))
        .cloned()
        .collect();
    tarballs.sort();
    tarballs
}

const CI: &[&str] = &["ci", "--ignore-scripts", "--no-audit", "--no-fund"];

#[test]
fn partial_cache_prefetches_only_missing_packages() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let vanilla_tree = snapshot_tree(&vanilla.join("node_modules"));
    f.take_requests();

    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let project = f.project("hooked");
    let wait_for_check = [("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1")];
    let out = f
        .hooked(&project, &cache, &store, CI, &wait_for_check)
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(log.contains("hook prefetch: 1 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert!(
        !log.contains("extract hook:"),
        "npm's install never ran: {log}"
    );
    assert_eq!(
        tarball_requests(&f.take_requests()),
        vec![f.pkg("beta-pkg").tarball_path()],
        "only the missing package is fetched, once"
    );
    assert_trees_match_npm(
        &vanilla_tree,
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );

    #[cfg(all(unix, debug_assertions))]
    {
        assert_eq!(empty_stored_file(&store, "alpha-pkg", "index.js"), 1);
        assert_eq!(empty_stored_file(&store, "beta-pkg", "index.js"), 1);
        let beta_blob = content_path(&cache.join("_cacache"), &f.pkg("beta-pkg").integrity);
        fs::remove_file(beta_blob).unwrap();
    }
    let again = f.project("again");
    let out = f
        .hooked(&again, &cache, &store, CI, &wait_for_check)
        .output()
        .unwrap();
    assert_ok(&out, "second hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());

    #[cfg(all(unix, debug_assertions))]
    {
        let repaired = f.project("repaired");
        let out = f
            .hooked(&repaired, &cache, &store, CI, &[])
            .output()
            .unwrap();
        assert_ok(&out, "hooked npm ci after one that used damaged entries");
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{log}");
        assert!(!log.contains("hook fallback"), "{log}");
        for package in ["alpha-pkg@1.0.0", "beta-pkg@1.0.0"] {
            let warning = format!(
                "npm warn npm-reflink discarded a damaged Package Store copy of {package}: \
                 `index.js` changed size. The last install in {} used it, so run `npm ci` there\n",
                again.display()
            );
            assert_eq!(log.matches(&warning).count(), 1, "{log}");
        }
        assert_eq!(
            tarball_requests(&f.take_requests()),
            vec![f.pkg("beta-pkg").tarball_path()],
            "only the damaged package npm's cache lost is fetched"
        );
        assert_trees_match_npm(
            &vanilla_tree,
            &snapshot_tree(&repaired.join("node_modules")),
            true,
        );
    }
}

#[test]
fn cold_install_prefetches_every_package() {
    if !assert_npm_available() {
        return;
    }
    let mut packages = basic_packages();
    packages.extend((0..24).map(|i| Pkg::plain(&format!("leaf-{i:02}"))));
    let f = Fixture::new(packages, &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(
        log.contains(&format!("hook prefetch: {} packages in ", f.packages.len())),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(
        log.contains(&format!(
            "prefetch session: adopted {} nodes staged early",
            f.packages.len()
        )),
        "{log}"
    );
    assert_eq!(tarball_requests(&f.take_requests()), expected_requests);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_store_entries_published(&store);
    assert_eq!(store_entry_dirs(&store).len(), f.packages.len());
}

#[test]
fn failed_prefetch_falls_back_to_npm_with_its_error() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries: &[(&str, &str)] = &[
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    for (serve, code, prefetch_requests) in [
        (Serve::NotFound, "E404", Some(1)),
        (Serve::Corrupt, "EINTEGRITY", None),
    ] {
        let f = Fixture::new(basic_packages(), &[("beta-pkg", serve)]);
        let vanilla = f.project("vanilla");
        let vanilla_cache = f.dir("vanilla-cache");
        f.seed_cache(&vanilla_cache, &["alpha-pkg", "@demo/tool"]);
        let v = f
            .npm(&vanilla, &vanilla_cache, CI)
            .envs(fast_retries.iter().copied())
            .output()
            .unwrap();
        assert!(
            !v.status.success(),
            "vanilla npm ci should fail with {code}"
        );
        assert!(stderr_str(&v).contains(code), "{}", stderr_str(&v));
        let vanilla_requests = tarball_requests(&f.take_requests());

        let project = f.project("hooked");
        let cache = f.dir("cache");
        let store = f.dir("store");
        f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
        let h = f
            .hooked(&project, &cache, &store, CI, fast_retries)
            .output()
            .unwrap();
        let log = stderr_str(&h);
        assert_eq!(h.status.code(), v.status.code(), "{log}");
        assert!(log.contains("fast-path status=prefetch"), "{log}");
        assert!(
            log.contains(&format!("hook fallback: prefetch failed ({code})")),
            "{log}"
        );
        assert!(log.contains(code), "{log}");
        let hooked_requests = tarball_requests(&f.take_requests());
        let beta = f.pkg("beta-pkg").tarball_path();
        assert!(
            hooked_requests.iter().all(|path| *path == beta),
            "{hooked_requests:?}"
        );
        assert!(
            vanilla_requests.iter().all(|path| *path == beta),
            "{vanilla_requests:?}"
        );
        match prefetch_requests {
            Some(n) => assert_eq!(
                hooked_requests.len(),
                vanilla_requests.len() + n,
                "{code}: requests with the hook vs without"
            ),
            None => assert!(hooked_requests.len() > 1, "{hooked_requests:?}"),
        }
        assert_eq!(
            project.join("node_modules").exists(),
            vanilla.join("node_modules").exists()
        );
        assert!(
            log.contains("prefetch session: discarded 2 nodes staged early"),
            "{log}"
        );
        assert_eq!(staging_trees(&project), Vec::<String>::new());
    }
}

#[cfg(test)]
fn staging_trees(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".npm-reflink-tmp-"))
        .collect()
}

#[cfg(unix)]
#[test]
fn an_interrupted_prefetch_removes_its_staging_tree() {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

    if !assert_npm_available() {
        return;
    }
    let released = Arc::new(AtomicBool::new(false));
    let f = Fixture::new(
        basic_packages(),
        &[("beta-pkg", Serve::Held(Arc::clone(&released)))],
    );
    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let mut child = f
        .hooked(&project, &cache, &store, CI, &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let beta = f.pkg("beta-pkg").tarball_path();
    let start = Instant::now();
    let staged = loop {
        let trees = staging_trees(&project);
        let requested = f.requests.lock().unwrap().contains(&beta);
        if requested
            && let Some(tree) = trees.first()
            && project.join(tree).join("alpha-pkg/package.json").is_file()
        {
            break tree.clone();
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no staging tree with alpha-pkg: {trees:?}, beta requested: {requested}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", child.id())])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = child.wait().unwrap();
    released.store(true, Ordering::Relaxed);
    assert_eq!(exit.signal(), Some(2), "{exit:?}");
    assert!(!project.join("node_modules").exists());
    let start = Instant::now();
    while project.join(&staged).exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{staged} is still there"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
fn packages_without_sha512() -> Vec<Pkg> {
    let mut packages = basic_packages();
    packages.push(Pkg::plain("old-pkg").with_lock_integrity(LockIntegrity::Sha1));
    packages.push(Pkg::plain("bare-pkg").with_lock_integrity(LockIntegrity::Absent));
    packages
}

#[test]
fn cold_install_fetches_entries_without_a_sha512() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_without_sha512(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());
    let shapes = ["old-pkg", "bare-pkg"].map(|name| {
        let path = f.pkg(name).tarball_path();
        let headers = f.take_pacote_headers(&path);
        assert_eq!(headers.len(), 1, "{name}: {headers:?}");
        (path, headers)
    });

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(
        log.contains(&format!("hook prefetch: {} packages in ", f.packages.len())),
        "{log}"
    );
    assert!(
        log.contains("integrity lookup: memo=0 packument=0 tarball=1 sha1=1 miss=0"),
        "{log}"
    );
    for (path, headers) in &shapes {
        assert_eq!(&f.take_pacote_headers(path), headers, "{path}");
    }
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(tarball_requests(&f.take_requests()), expected_requests);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );
    assert_eq!(store_entry_dirs(&store).len(), f.packages.len());

    let again = f.project("again");
    let empty_cache = f.dir("empty-cache");
    let out = f
        .hooked(&again, &empty_cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "second hooked npm ci");
    let log = stderr_str(&out);
    assert!(
        log.contains("integrity lookup: memo=2 packument=0 tarball=0 sha1=0 miss=0"),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());
}

#[test]
fn linked_install_fetches_what_only_an_entry_without_a_sha512_depends_on() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    let mut old = Pkg::new(
        "old-pkg",
        &[
            (
                "package.json",
                br#"{"name":"old-pkg","version":"1.0.0","license":"MIT","dependencies":{"only-dep":"^1.0.0"}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = require('only-dep');\n", 0o644),
        ],
    )
    .with_lock_integrity(LockIntegrity::Sha1);
    old.dependencies
        .insert("only-dep".to_owned(), "^1.0.0".to_owned());
    let mut packages = basic_packages();
    packages.push(old);
    packages.push(Pkg::plain("only-dep"));
    let f = Fixture::new(packages, &[]);
    let linked = |label: &str| {
        let dir = f.project(label);
        let npmrc = fs::read_to_string(dir.join(".npmrc")).unwrap();
        fs::write(dir.join(".npmrc"), npmrc + "install-strategy=linked\n").unwrap();
        dir
    };

    let vanilla = linked("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());
    let old_path = f.pkg("old-pkg").tarball_path();
    let npm_headers = f.take_pacote_headers(&old_path);
    assert_eq!(npm_headers.len(), 1, "{npm_headers:?}");
    assert!(
        !npm_headers[0]
            .iter()
            .any(|h| h.starts_with("pacote-integrity")),
        "{npm_headers:?}"
    );

    let project = linked("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(
        log.contains(&format!(
            "hook prefetch: {} packages in ",
            f.packages.len() - 1
        )),
        "{log}"
    );
    assert!(log.contains("hook prefetch: 1 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(tarball_requests(&f.take_requests()), expected_requests);
    assert_eq!(f.take_pacote_headers(&old_path), npm_headers);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );
}
