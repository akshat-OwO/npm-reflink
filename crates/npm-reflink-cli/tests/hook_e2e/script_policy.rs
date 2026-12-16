use super::*;

#[test]
fn hook_falls_back_when_npm_lifecycle_api_is_missing() {
    if !assert_npm_available() {
        return;
    }
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        assert!(
            !require_npm_parity(),
            "could not resolve the active npm directory"
        );
        return;
    };

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let root_proj = TempDir::new().unwrap();
    let dep_proj = TempDir::new().unwrap();
    let npm_copy_root = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let old_npm = if npm_dir.join("lib/cli/exit-handler.js").is_file() {
        let copy = npm_copy_root.path().join("npm");
        copy_dir_recursive(&npm_dir, &copy);
        fs::rename(
            copy.join("lib/cli/exit-handler.js"),
            copy.join("lib/cli/exit-handler-legacy.js"),
        )
        .unwrap();
        let entry = copy.join("lib/cli/entry.js");
        let entry_src = fs::read_to_string(&entry).unwrap();
        assert!(entry_src.contains("require('./exit-handler.js')"));
        fs::write(
            &entry,
            entry_src.replace(
                "require('./exit-handler.js')",
                "require('./exit-handler-legacy.js')",
            ),
        )
        .unwrap();
        copy
    } else {
        npm_dir
    };

    let run_old_npm = |proj: &Path, args: &[&str]| {
        let npm_cmd = hooked_npm_cmd(
            proj,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        let mut cmd = Command::new("node");
        cmd.current_dir(proj);
        for (key, val) in npm_cmd.get_envs() {
            match val {
                Some(val) => cmd.env(key, val),
                None => cmd.env_remove(key),
            };
        }
        let out = cmd
            .arg(old_npm.join("bin/npm-cli.js"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "npm with a missing lifecycle API must still install:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            stderr_str(&out)
        );
        stderr_str(&out)
    };

    let log = root_proj.path().join("scripts.log");
    let log_str = log.to_string_lossy().replace('\\', "/");
    let _reg = create_warm_fixture(
        root_proj.path(),
        cache.path(),
        serde_json::json!({
            "postinstall": format!(
                "node -e \"require('node:fs').appendFileSync('{log_str}', 'postinstall:' + process.env.npm_command + '\\n')\""
            )
        }),
    );

    let stderr = run_old_npm(root_proj.path(), &["ci", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("reason=\"root-lifecycle-script\""),
        "expected root-lifecycle-script fallback before materialization, got: {stderr}"
    );
    assert!(
        !stderr.contains("[npm-reflink] fast-path status=done"),
        "Fast-Path must not publish when root scripts cannot run: {stderr}"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "postinstall:ci\n");
    assert!(root_proj.path().join("node_modules/alpha-pkg").is_dir());

    fs::remove_dir_all(root_proj.path().join("node_modules")).unwrap();
    let stderr = run_old_npm(
        root_proj.path(),
        &["ci", "--ignore-scripts", "--no-audit", "--no-fund"],
    );
    assert!(
        stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path with --ignore-scripts, got: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "postinstall:ci\n",
        "--ignore-scripts must not run root scripts"
    );
    assert!(root_proj.path().join("node_modules/alpha-pkg").is_dir());

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep-script-only","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('ran.txt','yes')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let dep_reg = LocalTarballRegistry::start(BTreeMap::from([(
        "/dep-script-only/-/dep-script-only-1.0.0.tgz".to_owned(),
        dep_tgz,
    )]));
    fs::write(
        dep_proj.path().join(".npmrc"),
        format!("registry={}/\n", dep_reg.url("")),
    )
    .unwrap();
    write_json_file(
        &dep_proj.path().join("package.json"),
        &serde_json::json!({
            "name": "dep-only-legacy-api",
            "version": "1.0.0",
            "dependencies": { "dep-script-only": "^1.0.0" },
            "allowScripts": { "dep-script-only": true }
        }),
    );
    write_json_file(
        &dep_proj.path().join("package-lock.json"),
        &serde_json::json!({
            "name": "dep-only-legacy-api",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "dep-only-legacy-api",
                    "version": "1.0.0",
                    "dependencies": { "dep-script-only": "^1.0.0" }
                },
                "node_modules/dep-script-only": {
                    "version": "1.0.0",
                    "resolved": dep_reg.url("/dep-script-only/-/dep-script-only-1.0.0.tgz"),
                    "integrity": dep_int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }),
    );
    let ran = dep_proj.path().join("node_modules/dep-script-only/ran.txt");
    let stderr = run_old_npm(dep_proj.path(), &["ci", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("reason=\"lifecycle-api-unavailable\""),
        "expected lifecycle-api-unavailable fallback, got: {stderr}"
    );
    assert!(
        !stderr.contains("[npm-reflink] fast-path status=done"),
        "Fast-Path must not publish when dep scripts cannot run: {stderr}"
    );
    assert_eq!(fs::read_to_string(&ran).unwrap(), "yes");
}

#[test]
fn hook_script_policy_matches_npm() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_script_policy_matches_npm") {
        return;
    }

    let npm_major = npm_major_version().unwrap_or(11);
    let script_policy = active_npm_has_script_policy();
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha-builder","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('built.txt','alpha-1.0.0')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'alpha';\n", 0o644),
    ]);
    let (beta_tgz, beta_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"beta-builder","version":"2.1.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('built.txt','beta-2.1.0')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'beta';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &alpha_int, &alpha_tgz);
    write_cacache_blob(cache.path(), &beta_int, &beta_tgz);
    let reg = LocalTarballRegistry::start(BTreeMap::from([
        (
            "/alpha-builder/-/alpha-builder-1.0.0.tgz".to_owned(),
            alpha_tgz,
        ),
        (
            "/beta-builder/-/beta-builder-2.1.0.tgz".to_owned(),
            beta_tgz,
        ),
    ]));

    let write_proj = |dir: &Path, allow_scripts: &serde_json::Value, extra_rc: &str| {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{extra_rc}", reg.url("")),
        )
        .unwrap();
        let mut pkg = serde_json::json!({
            "name": "policy-fixture",
            "version": "1.0.0",
            "dependencies": { "alpha-builder": "^1.0.0", "beta-builder": "^2.1.0" }
        });
        if !allow_scripts.is_null() {
            pkg["allowScripts"] = allow_scripts.clone();
        }
        write_json_file(&dir.join("package.json"), &pkg);
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "policy-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "policy-fixture",
                        "version": "1.0.0",
                        "dependencies": { "alpha-builder": "^1.0.0", "beta-builder": "^2.1.0" }
                    },
                    "node_modules/alpha-builder": {
                        "version": "1.0.0",
                        "resolved": reg.url("/alpha-builder/-/alpha-builder-1.0.0.tgz"),
                        "integrity": alpha_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/beta-builder": {
                        "version": "2.1.0",
                        "resolved": reg.url("/beta-builder/-/beta-builder-2.1.0.tgz"),
                        "integrity": beta_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    }
                }
            }),
        );
    };
    let read_effects = |dir: &Path| {
        (
            fs::read_to_string(dir.join("node_modules/alpha-builder/built.txt")).ok(),
            fs::read_to_string(dir.join("node_modules/beta-builder/built.txt")).ok(),
        )
    };

    let alpha = || Some("alpha-1.0.0".to_owned());
    let beta = || Some("beta-2.1.0".to_owned());
    let both = || (alpha(), beta());
    let none = || (None, None);
    let null = serde_json::Value::Null;
    let alpha_only_policy = serde_json::json!({
        "alpha-builder@0.9.0 || 1.0.0": true,
        "beta-builder@2.1.0": false
    });
    let both_policy = serde_json::json!({ "alpha-builder": true, "beta-builder": true });

    type Effects = (Option<String>, Option<String>);
    type Case<'a> = (
        &'a str,
        bool,
        &'a serde_json::Value,
        &'a str,
        &'a [&'a str],
        Option<Effects>,
    );
    let cases: Vec<Case<'_>> = vec![
        (
            "default",
            true,
            &null,
            "",
            &[],
            Some(if npm_major >= 12 { none() } else { both() }),
        ),
        (
            "approved disjunction + explicit deny",
            true,
            &alpha_only_policy,
            "",
            &[],
            Some(if script_policy {
                (alpha(), None)
            } else {
                both()
            }),
        ),
        (
            "--dangerously-allow-all-scripts",
            script_policy,
            &null,
            "",
            &["--dangerously-allow-all-scripts"],
            Some(both()),
        ),
        (
            ".npmrc allow-scripts",
            npm_major >= 12,
            &null,
            "allow-scripts = alpha-builder\n",
            &[],
            Some((alpha(), None)),
        ),
        (
            "--ignore-scripts",
            true,
            &null,
            "",
            &["--ignore-scripts"],
            Some(none()),
        ),
        (
            "--strict-allow-scripts unreviewed",
            true,
            &null,
            "",
            &["--strict-allow-scripts"],
            if script_policy { None } else { Some(both()) },
        ),
        (
            "--strict-allow-scripts covered",
            script_policy,
            &both_policy,
            "",
            &["--strict-allow-scripts"],
            Some(both()),
        ),
        (
            "--strict-allow-scripts --ignore-scripts",
            script_policy,
            &null,
            "",
            &["--strict-allow-scripts", "--ignore-scripts"],
            Some(none()),
        ),
    ];

    for (label, applies, allow, extra_rc, extra_args, expected) in cases {
        if !applies {
            continue;
        }
        let vanilla = TempDir::new().unwrap();
        let hooked = TempDir::new().unwrap();
        write_proj(vanilla.path(), allow, extra_rc);
        write_proj(hooked.path(), allow, extra_rc);
        let mut args = vec!["ci", "--no-audit", "--no-fund"];
        args.extend_from_slice(extra_args);
        let v_out = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
            .args(&args)
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            hooked.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(&args)
        .output()
        .unwrap();
        let v_stderr = stderr_str(&v_out);
        let h_stderr = stderr_str(&h_out);
        assert_eq!(
            h_out.status.code(),
            v_out.status.code(),
            "{label}: exit code must match vanilla npm {npm_major}\nvanilla: {v_stderr}\nhooked: {h_stderr}"
        );
        assert_eq!(
            read_effects(hooked.path()),
            read_effects(vanilla.path()),
            "{label}: script effects must match vanilla npm {npm_major}"
        );

        let Some(expected) = expected else {
            assert!(!h_out.status.success(), "{label}: must fail: {h_stderr}");
            assert!(
                h_stderr.contains("[npm-reflink] fast-path status=fallback")
                    && h_stderr.contains("reason=\"strict-allow-scripts\"")
                    && h_stderr.contains("ESTRICTALLOWSCRIPTS"),
                "{label}: expected strict-allow-scripts fallback and npm's error, got: {h_stderr}"
            );
            assert!(
                !hooked.path().join("node_modules/alpha-builder").exists(),
                "{label}: fallback must not materialize node_modules before strict preflight fails"
            );
            continue;
        };
        assert!(
            h_out.status.success(),
            "{label}: hooked ci failed: {h_stderr}"
        );
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=done"),
            "{label}: expected Fast-Path done, got: {h_stderr}"
        );
        assert_eq!(read_effects(hooked.path()), expected, "{label}: effects");

        if label == "default" {
            if npm_major < 12 {
                continue;
            }
            for needle in [
                "2 packages had install scripts blocked because they are not covered by allowScripts:",
                "alpha-builder@1.0.0 (postinstall:",
                "beta-builder@2.1.0 (postinstall:",
                "Run `npm install-scripts ls` to review, or `npm install-scripts approve <pkg>` to allow.",
            ] {
                assert!(
                    v_stderr.contains(needle) && h_stderr.contains(needle),
                    "{label}: npm 12 stderr missing {needle:?}\nvanilla: {v_stderr}\nhooked: {h_stderr}"
                );
            }
        } else if script_policy
            && matches!(
                label,
                "approved disjunction + explicit deny"
                    | "--dangerously-allow-all-scripts"
                    | "--ignore-scripts"
            )
        {
            assert!(
                !h_stderr.contains("install-scripts"),
                "{label}: must not emit the unreviewed-scripts warning: {h_stderr}"
            );
        }
    }
}
