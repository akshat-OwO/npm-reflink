//! Partial Fast-Path Install: when some registry packages are in neither the Package Store nor
//! `_cacache`, the hook fetches only those through npm's pacote, the worker ingests each one, and
//! the Fast-Path finishes the install. Every scenario runs real npm against a local registry and
//! compares the result with plain `npm ci`.

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::{integrity_lookup::Sha1Digest, store::Integrity};
use sha1::{Digest as _, Sha1};
use tempfile::TempDir;

/// A registry package of a fixture.
#[cfg(test)]
struct Pkg {
    name: String,
    tgz: Vec<u8>,
    integrity: Integrity,
    dependencies: BTreeMap<String, String>,
    optional: bool,
    install_script: bool,
    bin: Option<(String, String)>,
    lock_integrity: LockIntegrity,
}

/// The `integrity` a fixture's lockfile records for a package.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockIntegrity {
    Sha512,
    /// Only `sha1-`, as in lockfiles written by old npm versions.
    Sha1,
    /// No `integrity`, with `resolved`.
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
            optional: false,
            install_script: false,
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

/// `alpha-pkg` (depends on `beta-pkg`), `beta-pkg`, and `@demo/tool` with a bin.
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

/// What the local registry serves for a tarball path.
#[cfg(test)]
#[derive(Clone)]
enum Serve {
    Tarball,
    NotFound,
    Corrupt,
    /// The tarball, once the flag is set (or after 60 seconds). The registry answers one request
    /// at a time, so every later request waits too.
    Held(Arc<AtomicBool>),
}

/// A request's path and its sorted, lowercased `pacote-*` header lines.
#[cfg(test)]
type PacoteHeaders = (String, Vec<String>);

#[cfg(test)]
struct Fixture {
    scratch: TempDir,
    packages: Vec<Pkg>,
    /// The root `package.json`'s `allowScripts`, which npm 11 and 12 read (npm 10 runs every
    /// script).
    allow_scripts: Option<serde_json::Value>,
    registry: LocalTarballRegistry,
    requests: Arc<Mutex<Vec<String>>>,
    /// The `pacote-*` request headers of each request, in order, lowercased.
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
            allow_scripts: None,
            registry,
            requests,
            pacote_headers,
            hook,
        }
    }

    fn pkg(&self, name: &str) -> &Pkg {
        self.packages.iter().find(|p| p.name == name).unwrap()
    }

    /// A project depending on every top-level package (those no other package depends on).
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
        let mut deps = serde_json::Map::new();
        let mut optional_deps = serde_json::Map::new();
        for p in self
            .packages
            .iter()
            .filter(|p| !nested.contains(&p.name.as_str()))
        {
            let target = if p.optional {
                &mut optional_deps
            } else {
                &mut deps
            };
            target.insert(p.name.clone(), "^1.0.0".into());
        }
        let mut root = serde_json::json!({ "name": "prefetch-fixture", "version": "1.0.0" });
        let mut lock_root = root.clone();
        if let Some(allow) = &self.allow_scripts {
            root["allowScripts"] = allow.clone();
        }
        for (key, map) in [
            ("dependencies", &deps),
            ("optionalDependencies", &optional_deps),
        ] {
            if !map.is_empty() {
                root[key] = map.clone().into();
                lock_root[key] = map.clone().into();
            }
        }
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
            if p.optional {
                entry["optional"] = true.into();
            }
            if p.install_script {
                entry["hasInstallScript"] = true.into();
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

    /// Puts the named packages' tarballs into `cache`'s `_cacache`.
    fn seed_cache(&self, cache: &Path, names: &[&str]) {
        for name in names {
            let p = self.pkg(name);
            write_cacache_blob(cache, &p.integrity, &p.tgz);
        }
    }

    /// Removes and returns the `pacote-*` headers of every request for `tarball_path`, in order.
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
fn run(cmd: &mut Command, umask: Option<&str>) -> Output {
    match umask {
        Some(umask) => under_umask(cmd, umask).output().unwrap(),
        None => cmd.output().unwrap(),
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

/// The Store Entries in `store`, read-only and writable.
#[cfg(test)]
fn store_entry_count(store: &Path) -> usize {
    ["v2/packages", "v2/writable-packages"]
        .iter()
        .filter_map(|dir| fs::read_dir(store.join(dir)).ok())
        .flatten()
        .map(|shard| shard.unwrap().path())
        .filter(|shard| {
            !shard
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with('.')
        })
        .flat_map(|shard| fs::read_dir(shard).unwrap())
        .filter(|entry| {
            !entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with('.')
        })
        .count()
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

/// A partial cache fetches only the missing package, finishes on the Fast-Path, and gives the
/// tree plain `npm ci` gives, under umask `022` and `0002`. A later install in a fresh project is
/// a plain Fast-Path Install with no request.
#[test]
fn partial_cache_prefetches_only_missing_packages() {
    if !assert_npm_available() {
        return;
    }
    for umask in ["022", "0002"] {
        let f = Fixture::new(basic_packages(), &[]);
        let vanilla = f.project("vanilla");
        let vanilla_cache = f.dir("vanilla-cache");
        assert_ok(
            &run(&mut f.npm(&vanilla, &vanilla_cache, CI), Some(umask)),
            "vanilla npm ci",
        );
        let vanilla_tree = snapshot_tree(&vanilla.join("node_modules"));
        f.take_requests();

        let cache = f.dir("cache");
        let store = f.dir("store");
        f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
        let project = f.project("hooked");
        let out = run(
            &mut f.hooked(&project, &cache, &store, CI, &[]),
            Some(umask),
        );
        assert_ok(&out, "hooked npm ci");
        let log = stderr(&out);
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

        let again = f.project("again");
        let out = run(&mut f.hooked(&again, &cache, &store, CI, &[]), Some(umask));
        assert_ok(&out, "second hooked npm ci");
        let log = stderr(&out);
        assert!(log.contains("fast-path status=done"), "{log}");
        assert!(!log.contains("status=prefetch"), "{log}");
        assert!(tarball_requests(&f.take_requests()).is_empty());
    }
}

/// With empty caches every package is prefetched, once each, and the tree matches `npm ci`.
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
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(
        log.contains(&format!("hook prefetch: {} packages in ", f.packages.len())),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    // Every package was materialized while the downloads ran, and the run after them adopted it.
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
    assert_eq!(store_entry_count(&store), f.packages.len());
}

/// A fetch that fails (a 404, or a tarball whose integrity doesn't match) sends the install to
/// npm before `node_modules` changes, and npm fails the way it fails without the hook. The
/// prefetch doesn't apply npm's `fetch-retries`: it makes one request, and pacote's own second
/// try after an integrity error.
#[test]
fn failed_prefetch_falls_back_to_npm_with_its_error() {
    if !assert_npm_available() {
        return;
    }
    // Short retry back-off for both npm runs, so npm's own retries don't take minutes.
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
        let v = run(
            f.npm(&vanilla, &vanilla_cache, CI)
                .envs(fast_retries.iter().copied()),
            None,
        );
        assert!(
            !v.status.success(),
            "vanilla npm ci should fail with {code}"
        );
        assert!(stderr(&v).contains(code), "{}", stderr(&v));
        let vanilla_requests = tarball_requests(&f.take_requests());

        let project = f.project("hooked");
        let cache = f.dir("cache");
        let store = f.dir("store");
        f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
        let h = run(
            &mut f.hooked(&project, &cache, &store, CI, fast_retries),
            None,
        );
        let log = stderr(&h);
        assert_eq!(h.status.code(), v.status.code(), "{log}");
        assert!(log.contains("fast-path status=prefetch"), "{log}");
        assert!(
            log.contains(&format!("hook fallback: prefetch failed ({code})")),
            "{log}"
        );
        assert!(log.contains(code), "{log}");
        // Only the missing package is requested. After a 404 the prefetch adds exactly one
        // request. After an integrity error npm's own number of tries varies between runs, so
        // that case only checks the prefetch ran.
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
        // The packages already stored were staged while the download ran, and the run removed
        // its staging tree before it exited.
        assert!(
            log.contains("prefetch session: discarded 2 nodes staged early"),
            "{log}"
        );
        assert_eq!(staging_trees(&project), Vec::<String>::new());
    }
}

/// The Fast-Path's staging trees in `dir`.
#[cfg(test)]
fn staging_trees(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".npm-reflink-tmp-"))
        .collect()
}

/// A package nested below another stages once its parent has: here the nested `beta-pkg` is in
/// npm's cache from the start, and `alpha-pkg`, whose directory holds it, arrives later. The run
/// after the downloads adopts both, and the tree matches npm's.
#[test]
fn a_nested_package_stages_after_the_package_around_it() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let nest = |project: &Path| {
        let lock_path = project.join("package-lock.json");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
        let packages = lock["packages"].as_object_mut().unwrap();
        let beta = packages.remove("node_modules/beta-pkg").unwrap();
        packages.insert(
            "node_modules/alpha-pkg/node_modules/beta-pkg".to_owned(),
            beta,
        );
        fs::write(&lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    };
    let vanilla = f.project("vanilla");
    nest(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );
    assert!(
        vanilla
            .join("node_modules/alpha-pkg/node_modules/beta-pkg/package.json")
            .is_file()
    );
    f.take_requests();

    let project = f.project("hooked");
    nest(&project);
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["beta-pkg"]);
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("hook prefetch: 2 packages in "), "{log}");
    assert!(
        log.contains("prefetch session: adopted 3 nodes staged early"),
        "{log}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(staging_trees(&project), Vec::<String>::new());
}

/// Ctrl-C while the prefetch downloads (SIGINT to npm's process group, as a terminal sends it)
/// ends npm by the signal, with `node_modules` unchanged. The Fast-Path run, in its own process
/// group, removes the staging tree it was filling once the hook is gone.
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
    // Wait until the run staged the stored packages and the held download started.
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

/// An `umask` edit in `.npmrc` while the prefetch downloads (`0000` to `0022`, under a process
/// umask of `0002`): the packages staged under the old mask no longer fit the plan of the run
/// after the downloads, which materializes them again. Every package gets the modes plain
/// `npm ci` gives under the mask that run reads, except for read-only hardlinks.
#[cfg(unix)]
#[test]
fn packages_staged_under_another_umask_are_not_adopted() {
    if !assert_npm_available() {
        return;
    }
    let released = Arc::new(AtomicBool::new(false));
    let f = Fixture::new(
        basic_packages(),
        &[("beta-pkg", Serve::Held(Arc::clone(&released)))],
    );
    let vanilla = f.project("vanilla");
    let npmrc = fs::read_to_string(vanilla.join(".npmrc")).unwrap();
    fs::write(vanilla.join(".npmrc"), format!("{npmrc}umask=0022\n")).unwrap();
    let vanilla_cache = f.dir("vanilla-cache");
    released.store(true, Ordering::Relaxed);
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), Some("0002")),
        "vanilla npm ci",
    );
    released.store(false, Ordering::Relaxed);

    let project = f.project("hooked");
    fs::write(project.join(".npmrc"), format!("{npmrc}umask=0000\n")).unwrap();
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let child = under_umask(&f.hooked(&project, &cache, &store, CI, &[]), "0002")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the session staged the stored packages under `umask=0000`, group-writable.
    let start = Instant::now();
    loop {
        let trees = staging_trees(&project);
        if trees
            .iter()
            .any(|tree| project.join(tree).join("alpha-pkg/package.json").is_file())
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no staging tree with alpha-pkg: {trees:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::write(project.join(".npmrc"), format!("{npmrc}umask=0022\n")).unwrap();
    released.store(true, Ordering::Relaxed);
    let out = child.wait_with_output().unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(
        log.contains("prefetch session: removed 3 staged nodes that no longer fit"),
        "{log}"
    );
    assert!(
        log.contains("prefetch session: adopted 0 nodes staged early"),
        "{log}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(staging_trees(&project), Vec::<String>::new());
}

/// A workspace with an install script, while scripts run, makes every package mutable only once
/// the run resolves the Script Policy: the hook starts no prefetch session and runs the Fast-Path
/// again after the downloads, as before early staging. The tree and the script's output match
/// plain `npm ci`.
#[test]
fn a_workspace_with_install_scripts_prefetches_without_a_session() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let add_workspace = |project: &Path| {
        let ws = project.join("packages/ws");
        fs::create_dir_all(&ws).unwrap();
        let manifest = serde_json::json!({
            "name": "ws-pkg",
            "version": "1.0.0",
            "scripts": {
                "postinstall": "node -e \"require('fs').writeFileSync('built.txt', 'ok')\"",
            },
        });
        fs::write(
            ws.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let root_path = project.join("package.json");
        let mut root: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&root_path).unwrap()).unwrap();
        root["workspaces"] = serde_json::json!(["packages/ws"]);
        fs::write(&root_path, serde_json::to_string_pretty(&root).unwrap()).unwrap();
        let lock_path = project.join("package-lock.json");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
        let packages = lock["packages"].as_object_mut().unwrap();
        packages[""]["workspaces"] = serde_json::json!(["packages/ws"]);
        packages.insert(
            "node_modules/ws-pkg".to_owned(),
            serde_json::json!({ "resolved": "packages/ws", "link": true }),
        );
        packages.insert(
            "packages/ws".to_owned(),
            serde_json::json!({ "name": "ws-pkg", "version": "1.0.0", "hasInstallScript": true }),
        );
        fs::write(&lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    };
    let ci: &[&str] = &["ci", "--no-audit", "--no-fund"];
    let vanilla = f.project("vanilla");
    add_workspace(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, ci), None),
        "vanilla npm ci",
    );
    f.take_requests();

    let project = f.project("hooked");
    add_workspace(&project);
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = run(&mut f.hooked(&project, &cache, &store, ci, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("hook prefetch: 3 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("prefetch session"), "{log}");
    assert_eq!(
        fs::read_to_string(project.join("packages/ws/built.txt")).ok(),
        fs::read_to_string(vanilla.join("packages/ws/built.txt")).ok(),
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(staging_trees(&project), Vec::<String>::new());
}

/// [`basic_packages`] plus `ws-dep`, which [`nest_in_recursive_workspace`] moves into a
/// workspace.
#[cfg(test)]
fn packages_with_workspace_dep() -> Vec<Pkg> {
    let mut packages = basic_packages();
    packages.push(Pkg::plain("ws-dep"));
    packages
}

/// Makes `project` a workspace root with `workspaces: ["packages/**"]` and the workspace
/// `packages/ws` (`ws-pkg`), which depends on `ws-dep`, locked under the workspace's own
/// `node_modules`. The prefetch session stages `ws-dep` in a staging tree beside that
/// `node_modules`, inside the recursive glob.
#[cfg(test)]
fn nest_in_recursive_workspace(project: &Path) {
    let ws = project.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    let manifest = serde_json::json!({
        "name": "ws-pkg",
        "version": "1.0.0",
        "dependencies": { "ws-dep": "^1.0.0" },
    });
    fs::write(
        ws.join("package.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let root_path = project.join("package.json");
    let mut root: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&root_path).unwrap()).unwrap();
    root["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("ws-dep")
        .unwrap();
    root["workspaces"] = serde_json::json!(["packages/**"]);
    fs::write(&root_path, serde_json::to_string_pretty(&root).unwrap()).unwrap();
    let lock_path = project.join("package-lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
    let packages = lock["packages"].as_object_mut().unwrap();
    packages[""]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("ws-dep")
        .unwrap();
    packages[""]["workspaces"] = serde_json::json!(["packages/**"]);
    let dep = packages.remove("node_modules/ws-dep").unwrap();
    packages.insert("packages/ws/node_modules/ws-dep".to_owned(), dep);
    packages.insert(
        "node_modules/ws-pkg".to_owned(),
        serde_json::json!({ "resolved": "packages/ws", "link": true }),
    );
    packages.insert("packages/ws".to_owned(), manifest);
    fs::write(&lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
}

/// The staging trees beside the root's and every workspace's `node_modules`.
#[cfg(test)]
fn workspace_staging_trees(project: &Path) -> Vec<String> {
    let mut trees = staging_trees(project);
    trees.extend(
        staging_trees(&project.join("packages/ws"))
            .into_iter()
            .map(|tree| format!("packages/ws/{tree}")),
    );
    trees
}

/// A cold `npm ci` with a recursive workspace glob (`packages/**`) and a package locked under a
/// workspace's `node_modules`: the session stages that package in a sibling of the workspace's
/// `node_modules`, inside the glob. The run after the downloads must not read it as a workspace:
/// it takes the Fast-Path, adopts every staged node, and gives the tree plain `npm ci` gives.
#[test]
fn a_recursive_workspace_glob_skips_the_sessions_staging_trees() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_with_workspace_dep(), &[]);
    let vanilla = f.project("vanilla");
    nest_in_recursive_workspace(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );
    assert!(
        vanilla
            .join("packages/ws/node_modules/ws-dep/package.json")
            .is_file()
    );
    f.take_requests();

    let project = f.project("hooked");
    nest_in_recursive_workspace(&project);
    let cache = f.dir("cache");
    let store = f.dir("store");
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("hook prefetch: 4 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    // Every package, and the workspace's link, was staged during the downloads and adopted.
    assert!(
        log.contains("prefetch session: adopted 5 nodes staged early"),
        "{log}"
    );
    for dir in ["node_modules", "packages/ws/node_modules"] {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(dir)),
            &snapshot_tree(&project.join(dir)),
            true,
        );
    }
    assert_eq!(workspace_staging_trees(&project), Vec::<String>::new());
}

/// A real workspace added inside the recursive glob while the prefetch downloads still reaches
/// the run after the downloads, which falls back before `node_modules` changes. npm then gives
/// the outcome it gives that project without the hook, and no staging tree is left.
#[test]
fn a_workspace_added_during_the_prefetch_still_falls_back() {
    if !assert_npm_available() {
        return;
    }
    let released = Arc::new(AtomicBool::new(false));
    let f = Fixture::new(
        packages_with_workspace_dep(),
        &[("beta-pkg", Serve::Held(Arc::clone(&released)))],
    );
    let add_extra = |project: &Path| {
        let extra = project.join("packages/extra");
        fs::create_dir_all(&extra).unwrap();
        fs::write(
            extra.join("package.json"),
            r#"{"name":"extra-pkg","version":"1.0.0"}"#,
        )
        .unwrap();
    };
    let vanilla = f.project("vanilla");
    nest_in_recursive_workspace(&vanilla);
    add_extra(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    released.store(true, Ordering::Relaxed);
    let v = run(&mut f.npm(&vanilla, &vanilla_cache, CI), None);
    released.store(false, Ordering::Relaxed);
    f.take_requests();

    let project = f.project("hooked");
    nest_in_recursive_workspace(&project);
    let cache = f.dir("cache");
    let store = f.dir("store");
    let child = f
        .hooked(&project, &cache, &store, CI, &[])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the session created its staging trees and the held download started.
    let beta = f.pkg("beta-pkg").tarball_path();
    let start = Instant::now();
    loop {
        let trees = workspace_staging_trees(&project);
        let requested = f.requests.lock().unwrap().contains(&beta);
        if requested && trees.len() == 2 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "staging trees: {trees:?}, beta requested: {requested}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    add_extra(&project);
    released.store(true, Ordering::Relaxed);
    let h = child.wait_with_output().unwrap();
    let log = stderr(&h);
    assert_eq!(h.status.code(), v.status.code(), "{log}\n{}", stderr(&v));
    assert!(
        log.contains("workspaces are out of sync with lockfile"),
        "{log}"
    );
    assert!(!log.contains("fast-path status=done"), "{log}");
    assert_eq!(
        project.join("node_modules").exists(),
        vanilla.join("node_modules").exists()
    );
    assert_eq!(workspace_staging_trees(&project), Vec::<String>::new());
}

/// The session outlives `NPM_REFLINK_TIMEOUT_MS` after the last download (held once it staged
/// every package, before it plans again), with a recursive workspace glob (`packages/**`) and staging
/// trees beside the root's and the workspace's `node_modules`. The hook ends it with `SIGTERM`,
/// then removes exactly the staging trees it announced before npm starts: npm, which would read a
/// leftover tree under `packages/` as a workspace and fail, gives the outcome and the trees plain
/// `npm ci` gives.
#[test]
fn a_timeout_after_the_downloads_removes_the_staging_trees_before_npm() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_with_workspace_dep(), &[]);
    let vanilla = f.project("vanilla");
    nest_in_recursive_workspace(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    let v = run(&mut f.npm(&vanilla, &vanilla_cache, CI), None);
    assert_ok(&v, "vanilla npm ci");
    f.take_requests();

    let project = f.project("hooked");
    nest_in_recursive_workspace(&project);
    // Unrelated staging-like folders: a dead process's tree beside the workspace's
    // `node_modules`, and a live one's at the root. The hook must not touch either.
    let foreign = [
        project.join("packages/ws/node_modules.npm-reflink-tmp-99999999"),
        project.join(format!(
            "node_modules.npm-reflink-tmp-{}",
            std::process::id()
        )),
    ];
    for dir in &foreign {
        fs::create_dir_all(dir).unwrap();
    }
    let cache = f.dir("cache");
    let store = f.dir("store");
    let env = [
        ("NPM_REFLINK_TIMEOUT_MS", "3000"),
        ("NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS", "8000"),
    ];
    let child = f
        .hooked(&project, &cache, &store, CI, &env)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // While the session is held, `ws-dep` is staged inside the glob, with its `package.json`.
    let start = Instant::now();
    loop {
        let trees = workspace_staging_trees(&project);
        if trees.iter().any(|tree| {
            tree.starts_with("packages/ws/")
                && project.join(tree).join("ws-dep/package.json").is_file()
        }) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no staged ws-dep: {trees:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let h = child.wait_with_output().unwrap();
    let log = stderr(&h);
    for dir in &foreign {
        assert!(dir.is_dir(), "{} was removed\n{log}", dir.display());
        fs::remove_dir(dir).unwrap();
    }
    assert_eq!(h.status.code(), v.status.code(), "{log}");
    assert!(
        log.contains("test delay: NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS=8000"),
        "{log}"
    );
    assert!(
        log.contains("hook fallback: terminated by signal SIGTERM"),
        "{log}"
    );
    assert!(
        log.contains("prefetch session: removing 2 staging trees the run left behind"),
        "{log}"
    );
    assert!(!log.contains("fast-path status=done"), "{log}");
    for dir in ["node_modules", "packages/ws/node_modules"] {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(dir)),
            &snapshot_tree(&project.join(dir)),
            false,
        );
    }
    assert_eq!(workspace_staging_trees(&project), Vec::<String>::new());
}

/// The session outlives `NPM_REFLINK_TIMEOUT_MS` while it publishes (held after the hook let it,
/// before its first swap): the hook never ends a run between its swaps, so the install finishes on
/// the Fast-Path with plain `npm ci`'s tree.
#[test]
fn a_timeout_while_the_session_publishes_lets_it_finish() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_with_workspace_dep(), &[]);
    let vanilla = f.project("vanilla");
    nest_in_recursive_workspace(&vanilla);
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );
    f.take_requests();

    let project = f.project("hooked");
    nest_in_recursive_workspace(&project);
    let cache = f.dir("cache");
    let store = f.dir("store");
    let env = [
        ("NPM_REFLINK_TIMEOUT_MS", "3000"),
        ("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS", "5000"),
    ];
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &env), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(
        log.contains("prefetch session: publication granted in "),
        "{log}"
    );
    assert!(
        log.contains("test delay: NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS=5000"),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(
        log.contains("prefetch session: adopted 5 nodes staged early"),
        "{log}"
    );
    for dir in ["node_modules", "packages/ws/node_modules"] {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(dir)),
            &snapshot_tree(&project.join(dir)),
            true,
        );
    }
    assert_eq!(workspace_staging_trees(&project), Vec::<String>::new());
}

/// A failed download while the session needs longer to clean up than `NPM_REFLINK_TIMEOUT_MS`:
/// the hook still waits for it to remove its staging tree before npm starts, instead of ending it
/// with a signal halfway through.
#[test]
fn a_failed_prefetch_waits_for_a_slow_cleanup() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries: &[(&str, &str)] = &[
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    let f = Fixture::new(basic_packages(), &[("beta-pkg", Serve::NotFound)]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    f.seed_cache(&vanilla_cache, &["alpha-pkg", "@demo/tool"]);
    let v = run(
        f.npm(&vanilla, &vanilla_cache, CI)
            .envs(fast_retries.iter().copied()),
        None,
    );
    assert!(!v.status.success(), "vanilla npm ci should fail with E404");

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let mut env = fast_retries.to_vec();
    env.extend([
        ("NPM_REFLINK_TIMEOUT_MS", "1500"),
        ("NPM_REFLINK_TEST_SESSION_CLOSE_DELAY_MS", "4000"),
    ]);
    let h = run(&mut f.hooked(&project, &cache, &store, CI, &env), None);
    let log = stderr(&h);
    assert_eq!(h.status.code(), v.status.code(), "{log}");
    assert!(
        log.contains("hook fallback: prefetch failed (E404)"),
        "{log}"
    );
    assert!(
        log.contains("prefetch session: discarded 2 nodes staged early"),
        "{log}"
    );
    assert_eq!(staging_trees(&project), Vec::<String>::new());
}

/// [`basic_packages`] plus `old-pkg`, locked with only a `sha1-` integrity, and `bare-pkg`, locked
/// without one.
#[cfg(test)]
fn packages_without_sha512() -> Vec<Pkg> {
    let mut packages = basic_packages();
    packages.push(Pkg::plain("old-pkg").with_lock_integrity(LockIntegrity::Sha1));
    packages.push(Pkg::plain("bare-pkg").with_lock_integrity(LockIntegrity::Absent));
    packages
}

/// The integrity memo's records in `store`.
#[cfg(test)]
fn memo_records(store: &Path) -> usize {
    walk_files(&store.join("v2/integrity"))
}

#[cfg(test)]
fn walk_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .map(|entry| entry.unwrap().path())
        .map(|path| if path.is_dir() { walk_files(&path) } else { 1 })
        .sum()
}

/// On a cold install, entries without a SHA-512 in the lockfile (only `sha1-`, or none) are
/// fetched into `_cacache` with the rest of the prefetch, as `npm ci` fetches them, instead of
/// sending the whole install to npm. The next run finds their SHA-512 there, finishes on the
/// Fast-Path, and records it, so a later install with an empty npm cache needs no request.
#[test]
fn cold_install_fetches_entries_without_a_sha512() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_without_sha512(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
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
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(
        log.contains(&format!("hook prefetch: {} packages in ", f.packages.len())),
        "{log}"
    );
    assert!(
        log.contains("integrity lookup: memo=0 packument=0 tarball=1 sha1=1 miss=0"),
        "{log}"
    );
    // Each is fetched with the `pacote-*` headers npm sends for it.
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
    assert_eq!(store_entry_count(&store), f.packages.len());

    let again = f.project("again");
    let empty_cache = f.dir("empty-cache");
    let out = run(&mut f.hooked(&again, &empty_cache, &store, CI, &[]), None);
    assert_ok(&out, "second hooked npm ci");
    let log = stderr(&out);
    assert!(
        log.contains("integrity lookup: memo=2 packument=0 tarball=0 sha1=0 miss=0"),
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());
}

/// Under `install-strategy=linked`, the first plan leaves out what only an entry without a SHA-512
/// depends on, since it can't place that entry yet. The hook plans again after fetching it, then
/// fetches the dependency in a second round, and the install finishes on the Fast-Path with the
/// tree `npm ci` gives and one request per tarball.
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
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());
    // npm asks for a linked store node by package name, with no integrity.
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
    let out = run(&mut f.hooked(&project, &cache, &store, CI, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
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
    // The hook's request for it carries the same `pacote-*` headers.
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

/// A tarball that doesn't match the lockfile's `sha1-` fails the prefetch, and npm then fails the
/// way it fails without the hook. Nothing is recorded for it.
#[test]
fn a_tarball_that_fails_its_sha1_falls_back_to_npm() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries: &[(&str, &str)] = &[
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    let f = Fixture::new(packages_without_sha512(), &[("old-pkg", Serve::Corrupt)]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    let v = run(
        f.npm(&vanilla, &vanilla_cache, CI)
            .envs(fast_retries.iter().copied()),
        None,
    );
    assert!(!v.status.success(), "vanilla npm ci should fail");
    assert!(stderr(&v).contains("EINTEGRITY"), "{}", stderr(&v));

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    let h = run(
        &mut f.hooked(&project, &cache, &store, CI, fast_retries),
        None,
    );
    let log = stderr(&h);
    assert_eq!(h.status.code(), v.status.code(), "{log}");
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(
        log.contains("hook fallback: prefetch failed (EINTEGRITY)"),
        "{log}"
    );
    assert!(!log.contains("fast-path status=done"), "{log}");
    assert_eq!(
        project.join("node_modules").exists(),
        vanilla.join("node_modules").exists()
    );
    // Only `bare-pkg`, which npm verified and installed, may be recorded.
    assert!(memo_records(&store) <= 1, "{}", memo_records(&store));
}

/// An entry without a SHA-512 is fetched only by a run that can prefetch, and only when npm would
/// fetch every package: `NPM_REFLINK_PREFETCH=0`, or `npm install` over an existing tree, still
/// falls back with the entry's reason, and the second fetches nothing.
#[test]
fn entries_without_a_sha512_fall_back_without_the_prefetch_or_over_a_tree() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(packages_without_sha512(), &[]);
    let project = f.project("opt-out");
    let cache = f.dir("opt-out-cache");
    let store = f.dir("opt-out-store");
    let out = run(
        &mut f.hooked(
            &project,
            &cache,
            &store,
            CI,
            &[("NPM_REFLINK_PREFETCH", "0")],
        ),
        None,
    );
    assert_ok(&out, "hooked npm ci without the prefetch");
    let log = stderr(&out);
    assert!(
        log.contains(
            "fast-path status=fallback reason=\"missing integrity for `node_modules/bare-pkg`"
        ),
        "{log}"
    );
    assert!(!log.contains("status=prefetch"), "{log}");
    f.take_requests();

    // A tree from plain npm, then a cold `npm install`: npm finds the tree up to date.
    let project = f.project("tree");
    let seed_cache = f.dir("seed-cache");
    assert_ok(
        &run(&mut f.npm(&project, &seed_cache, CI), None),
        "vanilla npm ci",
    );
    f.take_requests();
    let cache = f.dir("tree-cache");
    let store = f.dir("tree-store");
    let install = &["install", "--ignore-scripts", "--no-audit", "--no-fund"];
    let out = run(&mut f.hooked(&project, &cache, &store, install, &[]), None);
    assert_ok(&out, "hooked npm install over a tree");
    let log = stderr(&out);
    assert!(
        log.contains(
            "fast-path status=fallback reason=\"missing integrity for `node_modules/bare-pkg`"
        ),
        "{log}"
    );
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());
}

/// `NPM_REFLINK_PREFETCH=0` keeps a cache miss a fallback to npm with the Extract Hook.
#[test]
fn prefetch_opt_out_falls_back_on_cache_miss() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let out = run(
        &mut f.hooked(
            &project,
            &cache,
            &store,
            CI,
            &[("NPM_REFLINK_PREFETCH", "0")],
        ),
        None,
    );
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("reason=\"cache-miss\""), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(log.contains("extract hook: hits=2 misses=1"), "{log}");
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
}

/// A Fast-Path answer larger than the hook's output buffer, such as a prefetch list for a huge
/// lockfile, sends the install to npm with the Extract Hook, as any other Fast-Path error does.
#[cfg(unix)]
#[test]
fn oversized_fast_path_answer_falls_back_with_the_extract_hook() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, CI), None),
        "vanilla npm ci",
    );

    // Past the hook's 64 MiB limit on the `fast-path --prefetch` answer; every other call runs
    // the real binary.
    let wrapper = f.scratch.path().join("npm-reflink-oversized");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = fast-path ]; then for a in \"$@\"; do if [ \"$a\" = --prefetch ]; then \
             head -c 70000000 /dev/zero | tr '\\0' ' '; exit 0; fi; done; fi\nexec '{}' \"$@\"\n",
            bin_path().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let wrapper = wrapper.to_string_lossy().into_owned();
    let out = run(
        &mut f.hooked(
            &project,
            &cache,
            &store,
            CI,
            // Resolution Prefetch would download the cold package ahead of the Extract Hook;
            // this test counts the hook's own miss.
            &[
                ("NPM_REFLINK_BIN", wrapper.as_str()),
                ("NPM_REFLINK_RESOLVE_PREFETCH", "0"),
            ],
        ),
        None,
    );
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("ENOBUFS"), "{log}");
    assert!(!log.contains("spawn error"), "{log}");
    assert!(log.contains("extract hook: hits=2 misses=1"), "{log}");
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
}

/// Prefetched packages run their install scripts as on a full Fast-Path Install, and an optional
/// dependency whose script fails is removed, as npm does.
#[test]
fn prefetched_packages_run_scripts_and_roll_back_failed_optionals() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let mut built = Pkg::new(
        "built-pkg",
        &[
            (
                "package.json",
                br#"{"name":"built-pkg","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt','ok')\""}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = 'built';\n", 0o644),
        ],
    );
    built.install_script = true;
    let mut broken = Pkg::new(
        "opt-broken",
        &[
            (
                "package.json",
                br#"{"name":"opt-broken","version":"1.0.0","license":"MIT","scripts":{"install":"node -e \"process.exit(1)\""}}"#,
                0o644,
            ),
            ("index.js", b"module.exports = 'broken';\n", 0o644),
        ],
    );
    broken.install_script = true;
    broken.optional = true;
    let mut packages = basic_packages();
    packages.extend([built, broken]);
    let mut f = Fixture::new(packages, &[]);
    f.allow_scripts = Some(serde_json::json!({ "built-pkg": true, "opt-broken": true }));
    let args: &[&str] = &["ci", "--no-audit", "--no-fund"];
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &run(&mut f.npm(&vanilla, &vanilla_cache, args), None),
        "vanilla npm ci",
    );
    let vanilla_tree = snapshot_tree(&vanilla.join("node_modules"));

    let project = f.project("hooked");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let out = run(&mut f.hooked(&project, &cache, &store, args, &[]), None);
    assert_ok(&out, "hooked npm ci");
    let log = stderr(&out);
    assert!(log.contains("hook prefetch: 3 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_trees_match_npm(
        &vanilla_tree,
        &snapshot_tree(&project.join("node_modules")),
        true,
    );
    assert_eq!(
        fs::read_to_string(project.join("node_modules/built-pkg/built.txt")).unwrap(),
        "ok"
    );
    assert!(!project.join("node_modules/opt-broken").exists());
}
