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
