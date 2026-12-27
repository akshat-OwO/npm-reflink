use super::*;

#[test]
fn hook_e2e_npm_ci_and_install_match_vanilla_npm_tree_and_run_root_scripts() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_e2e_npm_ci_and_install_match_vanilla_npm_tree_and_run_root_scripts",
    ) {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let vanilla_proj = TempDir::new().unwrap();
    let hooked_proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let hook_cmd = |dir: &Path, debug: bool| {
        hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            debug,
        )
    };

    let vanilla_log = vanilla_proj.path().join("scripts.log");
    let hooked_log = hooked_proj.path().join("scripts.log");
    let make_scripts = |log_path: &Path| {
        let p = log_path.to_string_lossy().replace('\\', "/");
        let cmd = |tag: &str| {
            format!(
                "node -e \"require('node:fs').appendFileSync('{p}', '{tag}:' + (process.env.npm_command || '') + '\\n')\""
            )
        };
        serde_json::json!({
            "install": cmd("install"),
            "postinstall": cmd("postinstall"),
            "prepare": cmd("prepare")
        })
    };

    let _reg_vanilla = create_warm_fixture(
        vanilla_proj.path(),
        cache.path(),
        make_scripts(&vanilla_log),
    );
    let _reg_hooked =
        create_warm_fixture(hooked_proj.path(), cache.path(), make_scripts(&hooked_log));

    let npm_major = npm_major_version().unwrap_or(11);

    let vanilla_out = isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        vanilla_out.status.success(),
        "vanilla npm ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&vanilla_out.stdout),
        stderr_str(&vanilla_out)
    );
    let vanilla_tree = snapshot_tree(&vanilla_proj.path().join("node_modules"));
    let vanilla_scripts = fs::read_to_string(&vanilla_log).unwrap();
    assert_eq!(vanilla_scripts, "install:ci\npostinstall:ci\nprepare:ci\n");
    let vanilla_stdout = String::from_utf8_lossy(&vanilla_out.stdout);
    let vanilla_stderr = stderr_str(&vanilla_out);

    let hook_ci_out = hook_cmd(hooked_proj.path(), true)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        hook_ci_out.status.success(),
        "hooked npm ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&hook_ci_out.stdout),
        stderr_str(&hook_ci_out)
    );

    let ci_stderr = stderr_str(&hook_ci_out);
    assert!(
        ci_stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done debug log, got: {ci_stderr}"
    );
    assert!(
        ci_stderr.contains("[npm-reflink] hook dispatch"),
        "expected hook dispatch debug log, got: {ci_stderr}"
    );

    let ci_stdout = String::from_utf8_lossy(&hook_ci_out.stdout);
    assert!(
        ci_stdout.contains("\nadded 3 packages in "),
        "expected npm summary line on stdout, got: {ci_stdout:?}"
    );
    assert!(
        !ci_stdout.contains("(npm-reflink)"),
        "non-TTY stdout must stay byte-identical without suffix: {ci_stdout:?}"
    );

    let v12_banner = "npm notice run hook-fixture@1.0.0 postinstall";
    let legacy_banner = "> hook-fixture@1.0.0 postinstall";
    if npm_major >= 12 {
        assert!(
            vanilla_stderr.contains(v12_banner),
            "expected vanilla npm 12+ notice banner on stderr, got: {vanilla_stderr:?}"
        );
        assert!(
            !vanilla_stdout.contains(legacy_banner),
            "vanilla npm 12+ must not print legacy stdout banner: {vanilla_stdout:?}"
        );
        assert!(
            ci_stderr.contains(v12_banner),
            "expected hooked npm 12+ notice banner on stderr, got: {ci_stderr:?}"
        );
        assert!(
            ci_stderr.contains("npm notice run node -e"),
            "expected hooked npm 12+ command notice on stderr, got: {ci_stderr:?}"
        );
        assert!(
            !ci_stdout.contains(legacy_banner),
            "hooked npm 12+ must not print legacy stdout banner: {ci_stdout:?}"
        );
    } else {
        assert!(
            vanilla_stdout.contains(legacy_banner),
            "expected vanilla npm <12 banner on stdout, got: {vanilla_stdout:?}"
        );
        assert!(
            !vanilla_stderr.contains(v12_banner),
            "vanilla npm <12 must not print v12 stderr notice: {vanilla_stderr:?}"
        );
        assert!(
            ci_stdout.contains(legacy_banner),
            "expected hooked npm <12 banner on stdout, got: {ci_stdout:?}"
        );
        assert!(
            !ci_stderr.contains(v12_banner),
            "hooked npm <12 must not print v12 stderr notice: {ci_stderr:?}"
        );
    }

    let hooked_tree = snapshot_tree(&hooked_proj.path().join("node_modules"));
    assert_trees_match_npm(&vanilla_tree, &hooked_tree);

    let hooked_scripts = fs::read_to_string(&hooked_log).unwrap();
    assert_eq!(
        hooked_scripts, vanilla_scripts,
        "root lifecycle scripts must match vanilla npm"
    );

    for flag in ["--quiet", "--silent"] {
        let v_out = isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund", flag])
            .output()
            .unwrap();
        assert!(v_out.status.success());
        let h_out = hook_cmd(hooked_proj.path(), false)
            .args(["ci", "--no-audit", "--no-fund", flag])
            .output()
            .unwrap();
        assert!(h_out.status.success());

        let v_so = String::from_utf8_lossy(&v_out.stdout);
        let v_se = stderr_str(&v_out);
        let h_so = String::from_utf8_lossy(&h_out.stdout);
        let h_se = stderr_str(&h_out);
        assert_eq!(
            h_so.contains(legacy_banner),
            v_so.contains(legacy_banner),
            "stdout banner parity mismatch under {flag}: vanilla={v_so:?}, hooked={h_so:?}"
        );
        assert_eq!(
            h_se.contains(v12_banner),
            v_se.contains(v12_banner),
            "stderr notice parity mismatch under {flag}: vanilla={v_se:?}, hooked={h_se:?}"
        );
        if flag == "--silent" {
            assert_eq!(h_so, "", "--silent must suppress stdout");
            assert_eq!(h_se, "", "--silent must suppress stderr");
        }
    }

    fs::write(&hooked_log, "").unwrap();
    let hook_inst_out = hook_cmd(hooked_proj.path(), true)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        hook_inst_out.status.success(),
        "hooked npm install noop failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&hook_inst_out.stdout),
        stderr_str(&hook_inst_out)
    );
    let inst_stderr = stderr_str(&hook_inst_out);
    assert!(
        inst_stderr.contains("[npm-reflink] fast-path status=noop"),
        "expected Fast-Path noop debug log, got: {inst_stderr}"
    );
    let inst_stdout = String::from_utf8_lossy(&hook_inst_out.stdout);
    assert!(
        inst_stdout.contains("\nup to date in "),
        "expected up to date summary line on noop, got: {inst_stdout:?}"
    );
    assert!(!inst_stdout.contains("(npm-reflink)"));
    assert_eq!(
        fs::read_to_string(&hooked_log).unwrap(),
        "install:install\npostinstall:install\nprepare:install\n"
    );

    let pkg_path = hooked_proj.path().join("package.json");
    let mut pkg_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pkg_path).unwrap()).unwrap();
    pkg_val["scripts"] = serde_json::json!({ "postinstall": "node -e \"process.exit(42)\"" });
    write_json_file(&pkg_path, &pkg_val);

    let fail_out = hook_cmd(hooked_proj.path(), true)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_eq!(
        fail_out.status.code(),
        Some(42),
        "failing root script must propagate exit code 42; stderr: {}",
        stderr_str(&fail_out)
    );
    let fail_stdout = String::from_utf8_lossy(&fail_out.stdout);
    assert!(
        !fail_stdout.contains("added 3 packages"),
        "failing root script must not print summary line: {fail_stdout:?}"
    );
}

#[test]
fn hook_fast_path_prints_deprecation_warnings_like_npm() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_fast_path_prints_deprecation_warnings_like_npm") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let pkg = |name: &str, extra: &str| {
        build_tgz(&[(
            "package.json",
            format!(r#"{{"name":"{name}","version":"1.0.0","license":"MIT"{extra}}}"#).as_bytes(),
            0o644,
        )])
    };
    let packages = [
        (
            "old-api",
            pkg(
                "old-api",
                r#","dependencies":{"nested-alias":"npm:old-nested@^1.0.0"}"#,
            ),
            serde_json::json!(
                "Use new-api instead\n\n(See the migration guide)\r\n  npm i new-api"
            ),
        ),
        (
            "old-nested",
            pkg("old-nested", ""),
            serde_json::json!(
                "old-nested is no longer maintained, see https://user:secret@example.com/x \u{1b}[2J"
            ),
        ),
        ("no-reason", pkg("no-reason", ""), serde_json::json!([])),
        (
            "builder",
            pkg("builder", r#","scripts":{"install":"node -e 0"}"#),
            serde_json::Value::Null,
        ),
    ];
    let mut routes = BTreeMap::new();
    for (name, (tgz, int), _) in &packages {
        write_cacache_blob(cache.path(), int, tgz);
        routes.insert(format!("/{name}/-/{name}-1.0.0.tgz"), tgz.clone());
    }
    let reg = LocalTarballRegistry::start(routes);

    let project = |with_scripts: bool| {
        let dir = TempDir::new().unwrap();
        let mut deps = serde_json::json!({ "old-api": "^1.0.0", "no-reason": "^1.0.0" });
        let mut entries = serde_json::Map::new();
        for (name, (_, int), deprecated) in &packages {
            if *name == "builder" && !with_scripts {
                continue;
            }
            let mut entry = serde_json::json!({
                "version": "1.0.0",
                "resolved": reg.url(&format!("/{name}/-/{name}-1.0.0.tgz")),
                "integrity": int.to_sri(),
                "license": "MIT"
            });
            if *name == "old-api" {
                entry["dependencies"] =
                    serde_json::json!({ "nested-alias": "npm:old-nested@^1.0.0" });
            }
            if *name == "builder" {
                entry["hasInstallScript"] = serde_json::json!(true);
            }
            if !deprecated.is_null() {
                entry["deprecated"] = deprecated.clone();
            }
            let folder = if *name == "old-nested" {
                entry["name"] = serde_json::json!(name);
                "nested-alias"
            } else {
                name
            };
            entries.insert(format!("node_modules/{folder}"), entry);
        }
        if with_scripts {
            deps["builder"] = serde_json::json!("^1.0.0");
        }
        let mut lock_packages = serde_json::Map::new();
        lock_packages.insert(
            String::new(),
            serde_json::json!({ "name": "depr", "version": "1.0.0", "dependencies": deps }),
        );
        lock_packages.extend(entries);
        fs::write(
            dir.path().join(".npmrc"),
            format!("registry={}/\n", reg.url("")),
        )
        .unwrap();
        write_json_file(
            &dir.path().join("package.json"),
            &serde_json::json!({
                "name": "depr",
                "version": "1.0.0",
                "dependencies": deps,
                "allowScripts": { "builder": true }
            }),
        );
        write_json_file(
            &dir.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "depr",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": lock_packages
            }),
        );
        dir
    };
    let warning_lines = |stderr: &[u8]| {
        let mut lines: Vec<String> = String::from_utf8_lossy(stderr)
            .lines()
            .filter(|l| !l.starts_with("[npm-reflink]") && !l.starts_with("npm-reflink: "))
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };

    for with_scripts in [false, true] {
        let vanilla_dir = project(with_scripts);
        let vanilla = isolated_npm_cmd(vanilla_dir.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(vanilla.status.success(), "{}", stderr_str(&vanilla));
        let expected = warning_lines(&vanilla.stderr);
        let old_api = [
            "npm warn deprecated",
            "npm warn deprecated   npm i new-api",
            "npm warn deprecated (See the migration guide)",
            "npm warn deprecated no-reason@1.0.0: ",
            "npm warn deprecated old-api@1.0.0: Use new-api instead",
        ];
        assert_eq!(
            expected[..expected.len() - 1],
            old_api,
            "vanilla npm (scripts: {with_scripts})"
        );
        let old_nested = &expected[old_api.len()];
        assert!(
            old_nested.starts_with("npm warn deprecated old-nested@1.0.0: old-nested is no longer maintained, see https://user:")
                && old_nested.ends_with(" ^[[2J"),
            "vanilla npm escapes the control sequence: {old_nested:?}"
        );
        let ui_lines: Vec<String> = expected
            .iter()
            .map(|line| line.replacen("npm warn deprecated", "\nwarn: deprecated", 1) + "\r\n")
            .collect();

        let store = TempDir::new().unwrap();
        let hooked_dir = project(with_scripts);
        let hooked = hooked_npm_cmd(
            hooked_dir.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let stderr = stderr_str(&hooked);
        assert!(hooked.status.success(), "{stderr}");
        assert!(
            stderr.contains("[npm-reflink] fast-path status=done"),
            "expected the Fast-Path (scripts: {with_scripts}): {stderr}"
        );
        assert_eq!(
            warning_lines(&hooked.stderr),
            expected,
            "scripts: {with_scripts}: {stderr}"
        );

        let quiet = hooked_npm_cmd(
            hooked_dir.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            false,
        )
        .args(["ci", "--no-audit", "--no-fund", "--loglevel=error"])
        .output()
        .unwrap();
        assert!(quiet.status.success());
        assert!(
            warning_lines(&quiet.stderr).is_empty(),
            "--loglevel=error hides warnings (scripts: {with_scripts}): {}",
            stderr_str(&quiet)
        );

        #[cfg(unix)]
        if !with_scripts {
            let mut tty = hooked_npm_cmd(
                hooked_dir.path(),
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                false,
            );
            tty.env("NO_COLOR", "1")
                .args(["ci", "--no-audit", "--no-fund"]);
            if let Some(out) = run_in_pty(&tty) {
                assert!(out.status.success());
                let text = String::from_utf8_lossy(&out.stdout);
                for line in &ui_lines {
                    assert!(
                        text.contains(line.as_str()),
                        "TTY UI lacks {line:?}: {text:?}"
                    );
                }
                assert!(!text.contains("\u{1b}[2J"), "{text:?}");
                assert!(
                    !text.contains("npm warn deprecated"),
                    "the UI replaces npm's warning lines: {text:?}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn replacing_node_modules_symlink_warns_like_npm() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let dir = project.path();
    let hook = write_isolated_hook(scratch.path());
    let _registry = create_warm_fixture(dir, cache.path(), serde_json::json!({}));
    let lock_path = dir.join("package-lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_slice(&fs::read(&lock_path).unwrap()).unwrap();
    lock["packages"]["node_modules/alpha-pkg"]["engines"] = serde_json::json!({"node": ">=999"});
    write_json_file(&lock_path, &lock);
    let modules = dir.join("node_modules");
    fs::create_dir(dir.join("real_nm")).unwrap();
    let install = |mut cmd: std::process::Command| {
        std::os::unix::fs::symlink("real_nm", &modules).unwrap();
        let out = cmd
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{stderr}");
        assert!(fs::symlink_metadata(&modules).unwrap().is_dir());
        (stderr, snapshot_tree(&modules))
    };
    let (plain, expected) = install(isolated_npm_cmd(dir, scratch.path(), cache.path()));
    assert!(plain.contains("Removing non-directory"), "{plain}");
    assert!(plain.contains("EBADENGINE"), "{plain}");
    fs::rename(&modules, dir.join("plain")).unwrap();
    let (hooked, actual) = install(hooked_npm_cmd(
        dir,
        scratch.path(),
        cache.path(),
        store.path(),
        &hook,
        true,
    ));
    assert!(hooked.contains("fast-path status=done"), "{hooked}");
    assert_trees_match_npm(&expected, &actual);
    let warnings = |log: &str| {
        log.lines()
            .filter(|line| line.starts_with("npm warn "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(warnings(&hooked), warnings(&plain));
}
