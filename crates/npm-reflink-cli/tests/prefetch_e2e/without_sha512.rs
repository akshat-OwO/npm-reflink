use super::{other_registry::allow_remote_tarballs, *};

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

#[cfg(test)]
fn bin_that_declines_worker_requests(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let wrapper = dir.join("npm-reflink-declines");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = worker ]; then
  while read -r request; do
    id="${{request#*\"id\":}}"
    printf '{{"id":%s,"ok":false,"error":"declined"}}\n' "${{id%%,*}}"
  done
  exit 0
fi
exec '{}' "$@"
"#,
        bin_path().display()
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[test]
fn entries_without_a_sha512_are_unpacked_while_others_still_download() {
    if !assert_npm_available() {
        return;
    }
    let released = Arc::new(AtomicBool::new(false));
    let packages = vec![
        Pkg::plain("old-pkg").with_lock_integrity(LockIntegrity::Sha1),
        Pkg::plain("bare-pkg").with_lock_integrity(LockIntegrity::Absent),
        Pkg::plain("only-version")
            .with_lock_integrity(LockIntegrity::Absent)
            .with_lock_resolved(LockResolved::Absent),
        Pkg::plain("slow-pkg").with_lock_integrity(LockIntegrity::Sha1),
    ];
    let f = Fixture::new(packages, &[]);
    let (slow, release) = (f.pkg("slow-pkg").tgz.clone(), Arc::clone(&released));
    let slow_host = LocalTarballRegistry::serve_http(move |_| {
        move |_: &str, _: &str| {
            let start = Instant::now();
            while !release.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(10));
            }
            Some(HttpReply::ok("application/octet-stream", slow.clone()))
        }
    });
    let project_at = |label: &str| {
        let dir = project_with(&f, label, allow_remote_tarballs());
        let lockfile = dir.join("package-lock.json");
        let lock = fs::read_to_string(&lockfile).unwrap();
        let path = f.pkg("slow-pkg").tarball_path();
        let moved = lock.replace(&f.registry.url(&path), &slow_host.url(&path));
        assert_ne!(moved, lock);
        fs::write(&lockfile, moved).unwrap();
        dir
    };
    let project = project_at("hooked");
    let store = f.dir("store");
    let stderr = f.scratch.path().join("stderr");
    let mut child = f
        .hooked(&project, &f.dir("cache"), &store, CI, &[])
        .stdout(std::process::Stdio::null())
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mut unpacked = 0;
    while unpacked < 3 && start.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(20));
        unpacked = store_entry_dirs(&store).len();
    }
    released.store(true, Ordering::Relaxed);
    let status = child.wait().unwrap();
    let log = fs::read_to_string(&stderr).unwrap();
    assert_eq!(unpacked, 3, "{log}");
    assert!(status.success(), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(store_entry_dirs(&store).len(), 4, "{log}");
    let hooked_requests = sorted_requests(&f);

    let vanilla = project_at("vanilla");
    let out = f.npm(&vanilla, &f.dir("vanilla-cache"), CI).output();
    assert_ok(&out.unwrap(), "vanilla npm ci");
    assert_eq!(hooked_requests, sorted_requests(&f), "{log}");
    assert_same_install(&vanilla, &project);

    let declined = project_at("declined");
    let store = f.dir("other-store");
    let bin = bin_that_declines_worker_requests(f.scratch.path());
    let out = f
        .hooked(
            &declined,
            &f.dir("other-cache"),
            &store,
            CI,
            &[("NPM_REFLINK_BIN", bin.to_str().unwrap())],
        )
        .output()
        .unwrap();
    assert_ok(&out, "npm ci when the worker unpacks nothing");
    let log = stderr_str(&out);
    assert_eq!(
        log.matches("not unpacked yet (declined)").count(),
        4,
        "{log}"
    );
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert_eq!(sorted_requests(&f), hooked_requests, "{log}");
    assert_eq!(store_entry_dirs(&store).len(), 4, "{log}");
    assert_same_install(&vanilla, &declined);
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
    packages.push(Pkg::plain("only-dep").with_lock_resolved(LockResolved::Absent));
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
    let mut expected_requests = f.take_requests();
    expected_requests.sort();
    assert_eq!(expected_requests.len(), f.packages.len() + 1);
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
    let mut requests = f.take_requests();
    requests.sort();
    assert_eq!(requests, expected_requests);
    assert_eq!(f.take_pacote_headers(&old_path), npm_headers);
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&project.join("node_modules")),
    );
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );
}

fn packages_without_resolved() -> Vec<Pkg> {
    let absent = |name: &str, lock_integrity| {
        Pkg::plain(name)
            .with_lock_integrity(lock_integrity)
            .with_lock_resolved(LockResolved::Absent)
    };
    let mut shasum_only = absent("shasum-only", LockIntegrity::Absent);
    shasum_only.publishes_sha512 = false;
    let mut tool = Pkg::new(
        "@demo/bare-tool",
        &[
            (
                "package.json",
                br#"{"name":"@demo/bare-tool","version":"1.0.0","license":"MIT","bin":{"bare-tool":"cli.js"}}"#,
                0o644,
            ),
            ("cli.js", b"#!/usr/bin/env node\n", 0o644),
        ],
    )
    .with_lock_integrity(LockIntegrity::Absent)
    .with_lock_resolved(LockResolved::Absent);
    tool.bin = Some(("bare-tool".to_owned(), "cli.js".to_owned()));
    let mut neither = absent("neither", LockIntegrity::Absent);
    neither.readme_bytes = 1_100_000;
    let mut packages = basic_packages();
    packages.extend([
        neither,
        absent("sha1-only", LockIntegrity::Sha1),
        absent("sha512-only", LockIntegrity::Sha512),
        shasum_only,
        tool,
        Pkg::plain("over-https").with_lock_resolved(LockResolved::OverHttps),
        Pkg::plain("old-over-https")
            .with_lock_integrity(LockIntegrity::Sha1)
            .with_lock_resolved(LockResolved::OverHttps),
    ]);
    packages
}

pub(super) fn project_with(f: &Fixture, label: &str, npmrc: &str) -> PathBuf {
    let dir = f.project(label);
    let listed = fs::read_to_string(dir.join(".npmrc")).unwrap();
    fs::write(dir.join(".npmrc"), listed + npmrc).unwrap();
    dir
}

pub(super) fn sorted_requests(f: &Fixture) -> Vec<(String, Vec<String>)> {
    f.take_requests();
    let mut requests = std::mem::take(&mut *f.pacote_headers.lock().unwrap());
    requests.sort();
    requests
}

pub(super) fn assert_same_install(vanilla: &Path, hooked: &Path) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
    );
    for file in ["package-lock.json", "node_modules/.package-lock.json"] {
        assert_eq!(
            fs::read_to_string(hooked.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file}"
        );
    }
}

#[test]
fn cold_install_asks_for_the_packuments_npm_asks_for() {
    if !assert_npm_available() {
        return;
    }
    const REWRITES: &str = "replace-registry-host=always\n";
    const INSTALL: &[&str] = &["install", "--ignore-scripts", "--no-audit", "--no-fund"];
    let revalidated = Serve::With(&[("Cache-Control", "no-cache")]);
    let f = Fixture::new(packages_without_resolved(), &[("/neither", revalidated)]);
    let without_resolved = 5;
    for (command, args) in [("ci", CI), ("install", INSTALL)] {
        let vanilla = project_with(&f, &format!("{command}-vanilla"), REWRITES);
        let vanilla_cache = f.dir(&format!("{command}-vanilla-cache"));
        let vanilla_out = f.npm(&vanilla, &vanilla_cache, args).output().unwrap();
        assert_ok(&vanilla_out, command);
        let expected_requests = sorted_requests(&f);
        assert_eq!(
            expected_requests.len(),
            f.packages.len() + without_resolved,
            "{expected_requests:?}"
        );

        let project = project_with(&f, &format!("{command}-hooked"), REWRITES);
        let cache = f.dir(&format!("{command}-cache"));
        let store = f.dir(&format!("{command}-store"));
        let out = f
            .hooked(&project, &cache, &store, args, &[])
            .output()
            .unwrap();
        assert_ok(&out, command);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{command}: {log}");
        assert!(!log.contains("hook fallback"), "{command}: {log}");
        assert_eq!(sorted_requests(&f), expected_requests, "{command}: {log}");
        assert_same_install(&vanilla, &project);
    }

    let again = project_with(&f, "again", REWRITES);
    let out = f
        .hooked(&again, &f.dir("empty-cache"), &f.dir("ci-store"), CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "npm ci with only the Package Store");
    let log = stderr_str(&out);
    assert!(log.contains("integrity lookup: memo=5 "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert_eq!(sorted_requests(&f), [], "{log}");
}

#[test]
fn entries_without_resolved_the_fast_path_cannot_vouch_for_are_left_to_npm() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries: &[(&str, &str)] = &[
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    let cacheable = Serve::With(&[("Cache-Control", "public, max-age=31557600")]);
    for (case, target, serve, lock_integrity, npm_error, why) in [
        (
            "no packument",
            "/bare-pkg",
            Serve::NotFound,
            LockIntegrity::Absent,
            Some("E404"),
            "prefetch failed (E404)",
        ),
        (
            "contents the packument doesn't describe",
            "bare-pkg",
            Serve::Corrupt,
            LockIntegrity::Absent,
            Some("EINTEGRITY"),
            "prefetch failed (EINTEGRITY)",
        ),
        (
            "a sha1 npm doesn't compare with the packument's SHA-512",
            "bare-pkg",
            cacheable.clone(),
            LockIntegrity::OtherSha1,
            None,
            "prefetch failed (node_modules/bare-pkg: the lockfile's sha1 belongs to other contents)",
        ),
        (
            "a packument npm's cache may not keep",
            "/bare-pkg",
            Serve::With(&[("Cache-Control", "no-store")]),
            LockIntegrity::Absent,
            None,
            "prefetch: node_modules/bare-pkg is still missing after fetching it",
        ),
    ] {
        let mut packages = basic_packages();
        packages.push(
            Pkg::plain("bare-pkg")
                .with_lock_integrity(lock_integrity)
                .with_lock_resolved(LockResolved::Absent),
        );
        let f = Fixture::new(
            packages,
            &[("bare-pkg", cacheable.clone()), (target, serve)],
        );
        let vanilla = f.project("vanilla");
        let v = f
            .npm(&vanilla, &f.dir("vanilla-cache"), CI)
            .envs(fast_retries.iter().copied())
            .output()
            .unwrap();
        assert_eq!(v.status.success(), npm_error.is_none(), "{case}");
        let expected_requests = sorted_requests(&f);

        let project = f.project("hooked");
        let h = f
            .hooked(&project, &f.dir("cache"), &f.dir("store"), CI, fast_retries)
            .output()
            .unwrap();
        let log = stderr_str(&h);
        assert_eq!(h.status.code(), v.status.code(), "{case}: {log}");
        assert!(
            log.contains(&format!("hook fallback: {why}")),
            "{case}: {log}"
        );
        assert!(!log.contains("fast-path status=done"), "{case}: {log}");
        assert_eq!(staging_trees(&project), Vec::<String>::new(), "{case}");
        match npm_error {
            Some(code) => {
                let line = format!("npm error code {code}");
                assert!(stderr_str(&v).contains(&line), "{case}: {}", stderr_str(&v));
                assert!(log.contains(&line), "{case}: {log}");
                assert_eq!(
                    project.join("node_modules").exists(),
                    vanilla.join("node_modules").exists(),
                    "{case}"
                );
            }
            None => {
                assert_eq!(sorted_requests(&f), expected_requests, "{case}: {log}");
                assert_same_install(&vanilla, &project);
            }
        }
    }
}

#[test]
fn a_sha1_npm_ignores_is_rejected_before_the_other_downloads_finish() {
    if !assert_npm_available() {
        return;
    }
    let released = Arc::new(AtomicBool::new(true));
    let mut packages: Vec<Pkg> = (0..30)
        .map(|n| Pkg::plain(&format!("pkg-{n:02}")))
        .collect();
    packages.push(
        Pkg::plain("wrong-sha1")
            .with_lock_integrity(LockIntegrity::OtherSha1)
            .with_lock_resolved(LockResolved::Absent),
    );
    let held = Serve::Held(Arc::clone(&released));
    let cacheable = Serve::With(&[("Cache-Control", "public, max-age=31557600")]);
    let f = Fixture::new(packages, &[("pkg-00", held), ("wrong-sha1", cacheable)]);
    let held_path = f.pkg("pkg-00").tarball_path();
    let linked = ("linked", "install-strategy=linked\n");
    let strategies = [("hoisted", "")]
        .into_iter()
        .chain(active_npm_supports_modern_linked_layout().then_some(linked));
    for (case, npmrc) in strategies {
        let vanilla = project_with(&f, &format!("{case}-vanilla"), npmrc);
        let plain = f
            .npm(&vanilla, &f.dir(&format!("{case}-npm")), CI)
            .output()
            .unwrap();
        assert_ok(&plain, case);
        let expected_requests = tarball_requests(&f.take_requests());

        released.store(false, Ordering::Relaxed);
        let project = project_with(&f, &format!("{case}-hooked"), npmrc);
        let [cache, store] = ["cache", "store"].map(|kind| f.dir(&format!("{case}-{kind}")));
        let few_sockets = [("npm_config_maxsockets", "3")];
        let started = Instant::now();
        let mut install = f
            .hooked(&project, &cache, &store, CI, &few_sockets)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = String::new();
        let mut installs_while_held = false;
        for line in BufReader::new(install.stderr.take().unwrap()).lines() {
            let line = line.unwrap();
            if line.contains("hook extract hit") && !released.load(Ordering::Relaxed) {
                let is_held = f.requests.lock().unwrap().contains(&held_path);
                installs_while_held = is_held
                    && started.elapsed() < HELD_AT_MOST
                    && log.contains("hook fallback: prefetch failed");
                released.store(true, Ordering::Relaxed);
            }
            log.push_str(&line);
            log.push('\n');
        }
        assert!(install.wait().unwrap().success(), "{log}");
        assert!(installs_while_held, "{case}: {log}");
        assert!(
            log.contains("the lockfile's sha1 belongs to other contents"),
            "{log}"
        );
        assert_eq!(
            tarball_requests(&f.take_requests()),
            expected_requests,
            "{log}"
        );
        assert_same_install(&vanilla, &project);
    }
}
