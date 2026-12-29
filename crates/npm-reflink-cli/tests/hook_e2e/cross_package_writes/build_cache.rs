use super::*;

#[test]
fn warm_build_cache_hit_keeps_direct_dependency_hardlinked() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api("warm_build_cache_hit_keeps_direct_dependency_hardlinked")
    {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    let hook = write_isolated_hook(&home);

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dep';\n", 0o644),
    ]);
    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder","version":"1.0.0","dependencies":{"dep":"1.0.0"},"scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt','ok')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'builder';\n", 0o644),
    ]);
    write_cacache_blob(&cache, &dep_int, &dep_tgz);
    write_cacache_blob(&cache, &builder_int, &builder_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/dep/-/dep-1.0.0.tgz".to_owned(), dep_tgz);
    routes.insert("/builder/-/builder-1.0.0.tgz".to_owned(), builder_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let write_project = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "warm-build-app",
                "version": "1.0.0",
                "allowScripts": { "builder": true },
                "dependencies": { "builder": "1.0.0" }
            }),
        );
        let lock = serde_json::json!({
            "name": "warm-build-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "warm-build-app",
                    "version": "1.0.0",
                    "dependencies": { "builder": "1.0.0" }
                },
                "node_modules/builder": {
                    "version": "1.0.0",
                    "resolved": registry.url("/builder/-/builder-1.0.0.tgz"),
                    "integrity": builder_int.to_sri(),
                    "hasInstallScript": true,
                    "dependencies": { "dep": "1.0.0" }
                },
                "node_modules/dep": {
                    "version": "1.0.0",
                    "resolved": registry.url("/dep/-/dep-1.0.0.tgz"),
                    "integrity": dep_int.to_sri()
                }
            }
        });
        fs::write(dir.join("package-lock.json"), npm_lockfile_text(&lock)).unwrap();
    };

    let hook_cmd = |cwd: &Path| {
        let mut cmd = hooked_npm_cmd(cwd, &home, &cache, &store_dir, &hook, true);
        cmd.env("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1");
        cmd
    };

    let warm = tmp.path().join("warm");
    write_project(&warm);
    let warm_out = hook_cmd(&warm)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        warm_out.status.success(),
        "warm build failed: {}",
        stderr_str(&warm_out)
    );
    assert_eq!(
        fs::read_to_string(warm.join("node_modules/builder/built.txt")).unwrap(),
        "ok"
    );

    for (case, fast_path) in [("Fast-Path hit", true), ("Extract Hook hit", false)] {
        let proj = tmp.path().join(case.replace(' ', "-"));
        write_project(&proj);
        let mut cmd = hook_cmd(&proj);
        if !fast_path {
            cmd.env("NPM_REFLINK_FAST_PATH", "0");
        }
        let out = cmd
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{case} failed: {stderr}");
        assert!(
            stderr.contains("build hit node_modules/builder"),
            "{case}: expected Build Cache hit: {stderr}"
        );
        assert_eq!(
            fs::read_to_string(proj.join("node_modules/builder/built.txt")).unwrap(),
            "ok"
        );
        if cfg!(target_os = "linux") {
            assert!(
                fs::symlink_metadata(proj.join("node_modules/dep/index.js"))
                    .unwrap()
                    .nlink()
                    > 1,
                "{case}: warm Build Cache hit must leave direct dependency hardlinked"
            );
        }
    }
}

#[test]
fn private_dependency_edits_are_not_cached_across_clean_installs() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "private_dependency_edits_are_not_cached_across_clean_installs",
        )
    {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    for d in [&home, &cache, &store_dir] {
        fs::create_dir_all(d).unwrap();
    }
    let hook = write_isolated_hook(&home);

    let (native_tgz, native_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"native","version":"1.0.0"}"#,
            0o644,
        ),
        ("data.txt", b"foo", 0o644),
    ]);
    let (unrelated_tgz, unrelated_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"unrelated","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(&cache, &native_int, &native_tgz);
    write_cacache_blob(&cache, &unrelated_int, &unrelated_tgz);

    for (case, script_body, expected_body, expected_mode) in [
        (
            "same-size-write",
            "fs.writeFileSync(p, 'bar');",
            "bar",
            None,
        ),
        ("chmod-only", "fs.chmodSync(p, 0o600);", "foo", Some(0o600)),
    ] {
        let patch = format!(
            "const fs = require('fs');\n\
             const p = require('path').resolve(__dirname, '../native/data.txt');\n\
             {script_body}\n"
        );
        let (writer_tgz, writer_int) = build_tgz(&[
            (
                "package.json",
                br#"{"name":"writer","version":"1.0.0","dependencies":{"native":"1.0.0"},"scripts":{"postinstall":"node patch.cjs"}}"#,
                0o644,
            ),
            ("patch.cjs", patch.as_bytes(), 0o644),
        ]);
        write_cacache_blob(&cache, &writer_int, &writer_tgz);

        let mut routes = BTreeMap::new();
        routes.insert("/native/-/native-1.0.0.tgz".to_owned(), native_tgz.clone());
        routes.insert("/writer/-/writer-1.0.0.tgz".to_owned(), writer_tgz);
        routes.insert(
            "/unrelated/-/unrelated-1.0.0.tgz".to_owned(),
            unrelated_tgz.clone(),
        );
        let registry = LocalTarballRegistry::start(routes);

        for name in ["first-clean", "second-clean"] {
            let proj = tmp.path().join(format!("{case}-{name}"));
            write_cross_pkg_project(
                &proj,
                &registry,
                &native_int.to_sri(),
                &writer_int.to_sri(),
                &unrelated_int.to_sri(),
                true,
            );
            let mut cmd = hooked_npm_cmd(&proj, &home, &cache, &store_dir, &hook, true);
            cmd.env("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1");
            let out = cmd
                .args(["ci", "--no-audit", "--no-fund"])
                .output()
                .unwrap();
            let stderr = stderr_str(&out);
            assert!(out.status.success(), "{case} {name} failed: {stderr}");
            assert!(
                stderr.contains("fast-path status=done"),
                "{case} {name}: {stderr}"
            );
            let data = proj.join("node_modules/native/data.txt");
            assert_eq!(
                fs::read_to_string(&data).unwrap(),
                expected_body,
                "{case} {name}: {stderr}"
            );
            if let Some(mode) = expected_mode {
                let meta = fs::symlink_metadata(&data).unwrap();
                assert_eq!(meta.nlink(), 1, "{case} {name} must stay private: {stderr}");
                assert_eq!(
                    meta.permissions().mode() & 0o777,
                    mode,
                    "{case} {name}: {stderr}"
                );
            }
        }
    }
    let store_data = Store::new(&store_dir)
        .entry_path(&native_int)
        .join("data.txt");
    if cfg!(target_os = "linux") {
        assert_eq!(fs::read_to_string(&store_data).unwrap(), "foo");
        assert_eq!(
            fs::symlink_metadata(&store_data)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }
}
