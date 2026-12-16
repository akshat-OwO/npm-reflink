use super::*;

#[test]
fn reap_trash_cli_removes_parked_dir_and_rejects_escape_paths() {
    let dir = TempDir::new().unwrap();
    let store_root = dir.path().join("store");
    let store = Store::new(&store_root);

    let displaced = dir.path().join("old-nm");
    fs::create_dir_all(displaced.join("pkg")).unwrap();
    fs::write(displaced.join("pkg/index.js"), "module.exports = 1;\n").unwrap();

    let name = store.park_for_deletion(&displaced).unwrap();
    let parked = store.trash_dir().join(&name);
    assert!(parked.is_dir());

    let out = Command::new(bin_path())
        .args(["reap-trash", "--store-dir"])
        .arg(&store_root)
        .arg("--")
        .arg(&name)
        .output()
        .unwrap();
    assert_ok(&out, "reap-trash failed");
    assert!(!parked.exists());

    let outside = dir.path().join("keep");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("sentinel"), "ok").unwrap();

    let bad = Command::new(bin_path())
        .args(["reap-trash", "--store-dir"])
        .arg(&store_root)
        .args(["--", "../keep"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(outside.join("sentinel").is_file());
}

#[test]
fn detached_delete_parks_and_reaps_large_tree_and_honors_sync_env() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let count = 20usize;
    let mut deps = serde_json::Map::new();
    let mut lock_pkgs = serde_json::Map::new();
    for i in 0..count {
        let pkg_name = format!("dep-{i:02}");
        let pkg_json = format!(r#"{{"name":"{pkg_name}","version":"1.0.0","license":"MIT"}}"#);
        let (tgz, integrity) = build_tgz(&[
            ("package.json", pkg_json.as_bytes(), 0o644),
            (
                "index.js",
                format!("module.exports = {i};\n").as_bytes(),
                0o644,
            ),
        ]);
        let url = format!("https://registry.npmjs.org/{pkg_name}/-/{pkg_name}-1.0.0.tgz");
        write_cacache_blob(cache_dir.path(), &integrity, &tgz);
        deps.insert(pkg_name.clone(), serde_json::json!("1.0.0"));
        lock_pkgs.insert(
            format!("node_modules/{pkg_name}"),
            serde_json::json!({
                "version": "1.0.0",
                "resolved": url,
                "integrity": integrity.to_sri(),
                "license": "MIT",
            }),
        );
    }
    lock_pkgs.insert(
        String::new(),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        }),
    );

    fs::write(
        project.path().join("package.json"),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "dependencies": deps,
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::json!({
            "name": "detached-delete-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": lock_pkgs,
        })
        .to_string(),
    )
    .unwrap();

    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    assert_eq!(json["added"], count);

    let store = Store::new(store_dir.path());
    let opts = FastPathOptions {
        defer_delete: true,
        ..test_fast_path_opts(
            project.path(),
            scratch.path(),
            fake_install.path(),
            store_dir.path(),
            cache_dir.path(),
            &["ci", "--no-audit"],
        )
    };
    let lib_res = run_fast_path(&opts, &Materializer::new()).unwrap();
    assert_eq!(lib_res.status, FastPathStatus::Done);
    let trash = lib_res
        .deferred_trash
        .expect("large displaced node_modules should be parked in v2/trash");
    assert_eq!(trash.entries.len(), 1);
    assert!(store.trash_dir().join(&trash.entries[0]).is_dir());
    let siblings = find_reflink_leftovers(project.path());
    assert!(siblings.is_empty(), "unexpected siblings: {siblings:?}");
    store.remove_trash_entry(&trash.entries[0]).unwrap();
    assert!(!store.trash_dir().join(&trash.entries[0]).exists());

    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    let siblings = find_reflink_leftovers(project.path());
    assert!(siblings.is_empty(), "unexpected siblings: {siblings:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while store.trash_dir().exists() && fs::read_dir(store.trash_dir()).unwrap().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "detached reap-trash did not drain v2/trash within 10s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    fs::remove_dir(store.trash_dir()).unwrap();
    let out = fast_path_cli_cmd(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    )
    .env("NPM_REFLINK_SYNC_DELETE", "1")
    .output()
    .unwrap();
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    assert!(
        !store.trash_dir().exists(),
        "NPM_REFLINK_SYNC_DELETE=1 must not park displaced trees in v2/trash"
    );
    for i in 0..count {
        assert!(
            project
                .path()
                .join(format!("node_modules/dep-{i:02}/index.js"))
                .is_file()
        );
    }

    let rel_store_name = "local-store";
    let rel_store_abs = project.path().join(rel_store_name);
    let out = fast_path_cli_cmd(
        project.path(),
        std::path::Path::new(rel_store_name),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    )
    .current_dir(project.path())
    .output()
    .unwrap();
    assert_ok(&out, "fast-path run");
    let json = parse_single_json_stdout(&out);
    assert_eq!(json["status"], "done");
    let rel_trash = Store::new(&rel_store_abs).trash_dir();
    assert!(
        rel_trash.is_dir(),
        "expected relative store trash dir `{}` to be created",
        rel_trash.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::symlink_metadata(&rel_trash)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "v2/trash must be owner-only (0700)");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_dir(&rel_trash).unwrap().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "detached reap-trash with relative NPM_REFLINK_DIR did not drain v2/trash within 10s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
