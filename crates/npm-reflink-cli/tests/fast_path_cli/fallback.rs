use super::*;

#[test]
fn fast_path_falls_back_on_unknown_runtime_overrides_and_cache_miss() {
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let out = Command::new(bin_path())
        .args(["fast-path", "--cwd"])
        .arg(fixtures_dir().join("workspace-monorepo"))
        .args(["--command", "ci"])
        .env("PATH", "")
        .env("HOME", scratch.path())
        .env("NPM_REFLINK_DIR", store.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert!(json["reason"].as_str().unwrap().contains("unknown"));
    assert_eq!(json["added"], 0);
    assert_eq!(json["scripts"], serde_json::json!([]));

    let stale = typescript_copy();
    let pkg = stale.path().join("package.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pkg).unwrap()).unwrap();
    manifest["overrides"] = serde_json::json!({ "has-flag": "3.0.0" });
    fs::write(&pkg, manifest.to_string()).unwrap();
    let out = run_fast_path_cli(
        stale.path(),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert!(json["reason"].as_str().unwrap().contains("overrides"));

    let out = fast_path_cli_cmd(
        &fixtures_dir().join("workspace-monorepo"),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--npm-major", "99", "--command", "ci"],
        false,
    )
    .env_remove("NPM_REFLINK_UNTESTED_NPM")
    .output()
    .unwrap();
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    let reason = json["reason"].as_str().unwrap();
    assert!(reason.starts_with("npm 99 is untested"), "{reason}");

    let out = run_fast_path_cli(
        &fixtures_dir().join("workspace-monorepo"),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--os", "darwin", "--cpu", "arm64"],
        true,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "fallback");
    assert_eq!(json["reason"], "cache-miss");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=fallback"),
        "expected debug phase timings on stderr, got: {stderr}"
    );

    let project = fixtures_dir().join("workspace-monorepo");
    let out = run_fast_path_cli(
        &project,
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &[
            "--command",
            "ci",
            "--os",
            "darwin",
            "--cpu",
            "arm64",
            "--prefetch",
        ],
        true,
    );
    assert!(out.status.success());
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "prefetch", "{json}");
    assert!(json["reason"].is_null());
    let requests = json["prefetch"].as_array().unwrap();
    assert!(!requests.is_empty());
    let mut integrities: Vec<&str> = requests
        .iter()
        .map(|r| r["integrity"].as_str().unwrap())
        .collect();
    let count = integrities.len();
    integrities.sort_unstable();
    integrities.dedup();
    assert_eq!(
        integrities.len(),
        count,
        "one request per integrity: {json}"
    );
    for request in requests {
        assert!(
            request["integrity"]
                .as_str()
                .unwrap()
                .starts_with("sha512-")
        );
        assert!(
            request["resolved"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );
        assert!(
            request["location"]
                .as_str()
                .unwrap()
                .contains("node_modules/")
        );
        assert!(!request["name"].as_str().unwrap().is_empty());
    }
    assert!(!project.join("node_modules").exists());
    assert!(
        !store.path().join("v2/packages").exists()
            || fs::read_dir(store.path().join("v2/packages"))
                .unwrap()
                .next()
                .is_none()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=prefetch"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn dependency_free_install_needs_no_writable_store() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{"name":"no-deps","version":"1.0.0","private":true}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "no-deps",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": { "": { "name": "no-deps", "version": "1.0.0" } }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["ci", "--no-audit"],
    );

    let set_mode = |mode| {
        fs::set_permissions(store_dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o555);
    let result = run_fast_path(&opts, &Materializer::new());
    set_mode(0o755);
    let result = result.unwrap();
    assert_eq!(result.status, FastPathStatus::Done, "{:?}", result.reason);
    assert!(!store_dir.path().join("store.lock").exists());
}

#[cfg(unix)]
#[test]
fn read_only_project_falls_back_without_internal_error() {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = fake_npm("11.11.0");
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let (lp_tgz, lp_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '1.3.0';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &lp_int, &lp_tgz);

    let project = TempDir::new().unwrap();
    write_json_file(
        &project.path().join("package.json"),
        &serde_json::json!({
            "name": "ro-project",
            "version": "1.0.0",
            "private": true,
            "dependencies": { "left-pad": "1.3.0" }
        }),
    );
    write_json_file(
        &project.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "ro-project",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ro-project",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "1.3.0" }
                },
                "node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": lp_int.to_sri()
                }
            }
        }),
    );

    let warm = run_fast_path(
        &test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--no-audit"],
        ),
        &Materializer::new(),
    )
    .unwrap();
    assert_eq!(warm.status, FastPathStatus::Done, "{:?}", warm.reason);
    npm_reflink_testing::remove_tree(&project.path().join("node_modules")).unwrap();

    let empty_project = TempDir::new().unwrap();
    write_json_file(
        &empty_project.path().join("package.json"),
        &serde_json::json!({ "name": "ro-empty", "version": "1.0.0", "private": true }),
    );
    write_json_file(
        &empty_project.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "ro-empty",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": { "": { "name": "ro-empty", "version": "1.0.0" } }
        }),
    );

    let cases: &[(&str, &Path, &[&str])] = &[
        (
            "install with warm store",
            project.path(),
            &["--command", "install", "--", "--no-audit"],
        ),
        (
            "ci with warm store",
            project.path(),
            &["--command", "ci", "--", "--no-audit"],
        ),
        (
            "empty plan",
            empty_project.path(),
            &["--command", "ci", "--", "--no-audit"],
        ),
    ];

    for (label, dir, args) in cases {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        let out = run_fast_path_cli(
            dir,
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            fake_rt,
            args,
            true,
        );
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{label}: {stderr}");
        let json = parse_single_json_stdout(&out);
        assert_eq!(json["status"], "fallback", "{label}: {json}");
        assert_eq!(
            json["reason"],
            npm_reflink_core::fast_path::UNWRITABLE_PROJECT_REASON,
            "{label}: {json}"
        );
        assert!(
            stderr
                .contains("[npm-reflink] fast-path status=fallback reason=\"unwritable-project\""),
            "{label}: {stderr}"
        );
        assert!(!stderr.contains("internal error"), "{label}: {stderr}");
        assert!(!dir.join("node_modules").exists(), "{label}");
        assert!(staged_siblings(dir).is_empty(), "{label}");
    }
}

#[test]
fn unwritable_staging_and_lock_errors_fall_back_and_clean_up() {
    use npm_reflink_core::fast_path::{FastPathError, UNWRITABLE_PROJECT_REASON};

    enum Fault {
        Staging {
            match_suffix: String,
            kind: io::ErrorKind,
        },
        Lock(io::ErrorKind),
    }

    struct Inject {
        inner: Materializer,
        fault: Fault,
    }

    impl Hooks for Inject {
        fn inner(&self) -> &Materializer {
            &self.inner
        }

        fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
            if let Fault::Staging { match_suffix, kind } = &self.fault
                && target.ends_with(match_suffix)
            {
                return Err(io::Error::new(*kind, "injected staging error"));
            }
            self.inner.create_staging(target)
        }

        fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
            if let Fault::Lock(kind) = self.fault {
                return Err(io::Error::new(kind, "injected lock error"));
            }
            self.inner.acquire_project_lock(root_target)
        }
    }

    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = fake_npm("11.11.0");
    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = '2.0.0';\n", 0o644),
    ]);
    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);

    let project = TempDir::new().unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-a")).unwrap();
    write_json_file(
        &project.path().join("package.json"),
        &serde_json::json!({
            "name": "ws-ro",
            "version": "1.0.0",
            "private": true,
            "workspaces": ["packages/*"],
            "dependencies": { "left-pad": "1.3.0" }
        }),
    );
    write_json_file(
        &project.path().join("packages/pkg-a/package.json"),
        &serde_json::json!({
            "name": "@demo/pkg-a",
            "version": "1.0.0",
            "dependencies": { "left-pad": "2.0.0" }
        }),
    );
    write_json_file(
        &project.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "ws-ro",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ws-ro",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "left-pad": "1.3.0" }
                },
                "packages/pkg-a": {
                    "name": "@demo/pkg-a",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "2.0.0" }
                },
                "node_modules/@demo/pkg-a": {
                    "resolved": "packages/pkg-a",
                    "link": true
                },
                "node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": lp1_int.to_sri()
                },
                "packages/pkg-a/node_modules/left-pad": {
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }
            }
        }),
    );

    let opts = test_fast_path_opts(
        project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["ci", "--no-audit"],
    );

    let cases = [
        (
            "root staging permission denied",
            Fault::Staging {
                match_suffix: "node_modules".to_owned(),
                kind: io::ErrorKind::PermissionDenied,
            },
            true,
        ),
        (
            "root staging read-only fs",
            Fault::Staging {
                match_suffix: "node_modules".to_owned(),
                kind: io::ErrorKind::ReadOnlyFilesystem,
            },
            true,
        ),
        (
            "workspace staging permission denied cleans root staging",
            Fault::Staging {
                match_suffix: "packages/pkg-a/node_modules".to_owned(),
                kind: io::ErrorKind::PermissionDenied,
            },
            true,
        ),
        (
            "project lock permission denied cleans staging",
            Fault::Lock(io::ErrorKind::PermissionDenied),
            true,
        ),
        (
            "project lock read-only fs cleans staging",
            Fault::Lock(io::ErrorKind::ReadOnlyFilesystem),
            true,
        ),
        (
            "unexpected staging error still returns internal error",
            Fault::Staging {
                match_suffix: "node_modules".to_owned(),
                kind: io::ErrorKind::Other,
            },
            false,
        ),
        (
            "unexpected lock error still returns internal error",
            Fault::Lock(io::ErrorKind::Other),
            false,
        ),
    ];

    for (label, fault, expect_fallback) in cases {
        let materializer = Hooked(Inject {
            inner: Materializer::new(),
            fault,
        });
        let outcome = run_fast_path(&opts, &materializer);
        if expect_fallback {
            let res = outcome.unwrap_or_else(|err| panic!("{label}: unexpected err: {err}"));
            assert_eq!(res.status, FastPathStatus::Fallback, "{label}");
            assert_eq!(
                res.reason.as_deref(),
                Some(UNWRITABLE_PROJECT_REASON),
                "{label}"
            );
        } else {
            assert!(
                matches!(outcome, Err(FastPathError::Io { .. })),
                "{label}: expected FastPathError::Io, got {outcome:?}"
            );
        }
        assert!(
            staged_siblings(project.path()).is_empty(),
            "{label}: root staging leaked"
        );
        assert!(
            staged_siblings(&project.path().join("packages/pkg-a")).is_empty(),
            "{label}: workspace staging leaked"
        );
    }

    let in_place_project = TempDir::new().unwrap();
    write_json_file(
        &in_place_project.path().join("package.json"),
        &serde_json::json!({
            "name": "in-place-ro",
            "version": "1.0.0",
            "private": true,
            "dependencies": { "left-pad": "1.3.0" }
        }),
    );
    write_json_file(
        &in_place_project.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "in-place-ro",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "in-place-ro",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "1.3.0" }
                },
                "node_modules/left-pad": {
                    "version": "1.3.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                    "integrity": lp1_int.to_sri()
                }
            }
        }),
    );
    let initial = run_fast_path(
        &test_fast_path_opts(
            in_place_project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--no-audit"],
        ),
        &Materializer::new(),
    )
    .unwrap();
    assert_eq!(initial.status, FastPathStatus::Done);

    write_json_file(
        &in_place_project.path().join("package.json"),
        &serde_json::json!({
            "name": "in-place-ro",
            "version": "1.0.0",
            "private": true,
            "dependencies": { "left-pad": "2.0.0" }
        }),
    );
    write_json_file(
        &in_place_project.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "in-place-ro",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "in-place-ro",
                    "version": "1.0.0",
                    "dependencies": { "left-pad": "2.0.0" }
                },
                "node_modules/left-pad": {
                    "version": "2.0.0",
                    "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                    "integrity": lp2_int.to_sri()
                }
            }
        }),
    );
    let in_place_opts = test_fast_path_opts(
        in_place_project.path(),
        scratch.path(),
        fake_install.path(),
        store_dir.path(),
        cache_dir.path(),
        &["install", "--no-audit"],
    );
    for kind in [
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::ReadOnlyFilesystem,
    ] {
        let materializer = Hooked(Inject {
            inner: Materializer::new(),
            fault: Fault::Staging {
                match_suffix: "node_modules".to_owned(),
                kind,
            },
        });
        let res = run_fast_path(&in_place_opts, &materializer).unwrap();
        assert_eq!(res.status, FastPathStatus::Fallback, "in-place {kind:?}");
        assert_eq!(
            res.reason.as_deref(),
            Some(UNWRITABLE_PROJECT_REASON),
            "in-place {kind:?}"
        );
        let live_pkg = fs::read_to_string(
            in_place_project
                .path()
                .join("node_modules/left-pad/package.json"),
        )
        .unwrap();
        assert!(
            live_pkg.contains("1.3.0"),
            "live tree unchanged: {live_pkg}"
        );
        assert!(staged_siblings(in_place_project.path()).is_empty());
    }
}

#[test]
fn a_resolved_tree_whose_scripts_npm_runs_is_left_to_npm_before_any_download() {
    let scratch = TempDir::new().unwrap();
    let project = scratch.path().join("project");
    fs::create_dir(&project).unwrap();
    let dependencies = serde_json::json!({ "dep": "1.0.0" });
    let integrity = build_tgz(&[("package.json", b"{}", 0o644)]).1.to_sri();
    write_json_file(
        &project.join("package.json"),
        &serde_json::json!({ "name": "app", "version": "1.0.0", "dependencies": dependencies }),
    );
    let run = |scripted: bool, integrity: &str, argv: &[&str]| {
        let mut dep = serde_json::json!({
            "version": "1.0.0",
            "resolved": "https://registry.npmjs.org/dep/-/dep-1.0.0.tgz",
            "integrity": integrity,
        });
        if scripted {
            dep["hasInstallScript"] = true.into();
        }
        let lock = serde_json::json!({
            "name": "app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "app", "version": "1.0.0", "dependencies": dependencies },
                "node_modules/dep": dep,
            },
        });
        let mut opts = test_fast_path_opts(
            &project,
            scratch.path(),
            &scratch.path().join("npm"),
            &scratch.path().join("store"),
            &scratch.path().join("cache"),
            argv,
        );
        opts.prefetch = true;
        opts.resolved_lockfile = Some(Arc::new(
            ResolvedLockfile::parse(&serde_json::to_string_pretty(&lock).unwrap()).unwrap(),
        ));
        let result = run_fast_path(&opts, &Materializer::new()).unwrap();
        (result.status, result.reason)
    };
    let left_to_npm = (
        FastPathStatus::Fallback,
        Some("post-resolve-scripts".to_owned()),
    );
    let downloads = (FastPathStatus::Prefetch, None);
    let only_sha1 = "sha1-3F5pjL0HkmW8c+A3doGk5Og/YW4=";
    for integrity in [integrity.as_str(), only_sha1] {
        assert_eq!(run(true, integrity, &["ci"]), left_to_npm);
        let ignored = run(true, integrity, &["ci", "--ignore-scripts"]);
        assert_eq!(ignored, downloads);
        assert_eq!(run(false, integrity, &["ci"]), downloads);
    }
}
