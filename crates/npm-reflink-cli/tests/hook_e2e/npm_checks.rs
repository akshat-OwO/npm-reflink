use super::*;

#[test]
fn real_npm_invalid_and_missing_edges_match_npm() {
    if !assert_npm_available() {
        return;
    }
    let pkg = |name: &str, ver: &str, extra: serde_json::Value| {
        let mut manifest = serde_json::json!({ "name": name, "version": ver });
        for (k, v) in extra.as_object().unwrap() {
            manifest[k] = v.clone();
        }
        let (tgz, int) = build_tgz(&[("package.json", manifest.to_string().as_bytes(), 0o644)]);
        (name.to_owned(), ver.to_owned(), manifest, tgz, int)
    };
    let pkgs = vec![
        pkg("peer-lib", "1.0.0", serde_json::json!({})),
        pkg("peer-lib", "2.0.0", serde_json::json!({})),
        pkg(
            "peer-host",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "^2.0.0" } }),
        ),
        pkg(
            "peer-host-ok",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "^1.0.0" } }),
        ),
        pkg(
            "mid",
            "1.0.0",
            serde_json::json!({ "dependencies": { "peer-host": "1.0.0" } }),
        ),
        pkg(
            "needs-lib",
            "1.0.0",
            serde_json::json!({ "dependencies": { "peer-lib": "1.0.0" } }),
        ),
        pkg(
            "needs-newer-lib",
            "1.0.0",
            serde_json::json!({ "dependencies": { "peer-lib": "^2.0.0" } }),
        ),
        pkg(
            "wants-lib",
            "1.0.0",
            serde_json::json!({ "optionalDependencies": { "peer-lib": "1.0.0" } }),
        ),
    ];
    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        let mut packs: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for (name, ver, manifest, tgz, int) in &pkgs {
            let path = format!("/{name}/-/{name}-{ver}.tgz");
            routes.insert(path.clone(), tgz.clone());
            let mut v = manifest.clone();
            v["dist"] = serde_json::json!({
                "tarball": format!("{base}{path}"),
                "integrity": int.to_sri(),
            });
            let pack = packs.entry(name.clone()).or_insert_with(
                || serde_json::json!({ "name": name, "versions": {}, "dist-tags": {} }),
            );
            pack["versions"][ver] = v;
            pack["dist-tags"]["latest"] = serde_json::json!(ver);
        }
        for (name, pack) in packs {
            routes.insert(format!("/{name}"), pack.to_string().into_bytes());
        }
        routes
    });
    let entry = |name: &str, ver: &str, flags: serde_json::Value| {
        let (_, _, manifest, _, int) = pkgs
            .iter()
            .find(|(n, v, ..)| n == name && v == ver)
            .unwrap();
        let mut e = serde_json::json!({
            "version": ver,
            "resolved": reg.url(&format!("/{name}/-/{name}-{ver}.tgz")),
            "integrity": int.to_sri(),
        });
        for key in [
            "dependencies",
            "optionalDependencies",
            "peerDependencies",
            "peerDependenciesMeta",
        ] {
            if let Some(v) = manifest.get(key) {
                e[key] = v.clone();
            }
        }
        for (k, v) in flags.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let root = |deps: &serde_json::Value| serde_json::json!({ "name": "peers", "version": "1.0.0", "dependencies": deps });
    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm_text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|l| !l.starts_with("[npm-reflink]") && !l.contains("_logs"))
            .map(|l| {
                let l = l.trim_end();
                match l.rfind(" in ") {
                    Some(at) if l[at + 4..].ends_with('s') => format!("{} in T", &l[..at]),
                    _ => l.to_owned(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let cases = [
        (
            "valid",
            "ci",
            serde_json::json!({ "peer-host-ok": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host-ok", "peer-lib"][..],
            false,
            "fast-path status=done",
        ),
        (
            "direct-invalid",
            "ci",
            serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host", "peer-lib"],
            false,
            "fast-path status=fallback",
        ),
        (
            "direct-invalid",
            "ci",
            serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host", "peer-lib"],
            true,
            "fast-path status=fallback",
        ),
        (
            "transitive-invalid",
            "ci",
            serde_json::json!({ "mid": "1.0.0", "peer-lib": "1.0.0" }),
            &["mid", "peer-host", "peer-lib"],
            false,
            "post-resolve fast-path: status=done",
        ),
        (
            "missing-required",
            "ci",
            serde_json::json!({ "peer-host-ok": "1.0.0" }),
            &["peer-host-ok"],
            false,
            "fast-path",
        ),
        (
            "missing-dependency",
            "ci",
            serde_json::json!({ "needs-lib": "1.0.0" }),
            &["needs-lib"],
            false,
            "fast-path status=fallback",
        ),
        (
            "missing-dependency",
            "install",
            serde_json::json!({ "needs-lib": "1.0.0" }),
            &["needs-lib"],
            false,
            "post-resolve fast-path: status=done",
        ),
        (
            "out-of-range",
            "ci",
            serde_json::json!({ "needs-newer-lib": "1.0.0" }),
            &["needs-newer-lib", "peer-lib"],
            false,
            "fast-path status=fallback",
        ),
        (
            "out-of-range",
            "install",
            serde_json::json!({ "needs-newer-lib": "1.0.0" }),
            &["needs-newer-lib", "peer-lib"],
            false,
            "post-resolve fast-path: status=done",
        ),
        (
            "missing-optional",
            "ci",
            serde_json::json!({ "wants-lib": "1.0.0" }),
            &["wants-lib"],
            false,
            "fast-path",
        ),
    ];
    for (label, command, deps, locked, existing, expect) in &cases {
        let mut packages = serde_json::json!({ "": root(deps) });
        for name in *locked {
            packages[format!("node_modules/{name}")] = entry(name, "1.0.0", serde_json::json!({}));
        }
        let lock = npm_lockfile_text(&serde_json::json!({
            "name": "peers",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        }));
        let what = format!("{label} `npm {command}` (over node_modules: {existing})");
        let mut outcome = Vec::new();
        for hooked in [false, true] {
            let dir = TempDir::new().unwrap();
            let proj = dir.path();
            fs::write(proj.join("package.json"), root(deps).to_string()).unwrap();
            fs::write(proj.join("package-lock.json"), &lock).unwrap();
            fs::write(proj.join(".npmrc"), format!("registry={}\n", reg.url(""))).unwrap();
            let nm = proj.join("node_modules");
            let before = existing.then(|| {
                write_json_file(
                    &nm.join("stale/package.json"),
                    &serde_json::json!({ "name": "stale", "version": "1.0.0" }),
                );
                snapshot_tree(&nm)
            });
            let mut cmd = if hooked {
                hooked_npm_cmd(
                    proj,
                    scratch.path(),
                    cache.path(),
                    store_dir.path(),
                    &hook_path,
                    true,
                )
            } else {
                isolated_npm_cmd(proj, scratch.path(), cache.path())
            };
            let out = cmd
                .args([command, "--ignore-scripts", "--no-audit", "--no-fund"])
                .output()
                .unwrap();
            let tree = nm.exists().then(|| snapshot_tree(&nm));
            if let Some(before) = &before
                && !out.status.success()
            {
                assert_eq!(
                    tree.as_ref(),
                    Some(before),
                    "{what} (hooked: {hooked}): tree changed"
                );
            }
            let lock_after = fs::read_to_string(proj.join("package-lock.json")).unwrap();
            outcome.push((out, tree, lock_after, dir));
        }
        let (v, h) = (&outcome[0], &outcome[1]);
        let h_stderr = stderr_str(&h.0);
        assert_eq!(
            h.0.status.code(),
            v.0.status.code(),
            "{what}: exit code\nnpm stderr:\n{}\nhook stderr:\n{h_stderr}",
            stderr_str(&v.0)
        );
        assert_eq!(
            npm_text(&h.0.stdout),
            npm_text(&v.0.stdout),
            "{what}: stdout"
        );
        assert_eq!(
            npm_text(&h.0.stderr),
            npm_text(&v.0.stderr),
            "{what}: stderr"
        );
        assert_eq!(h.2, v.2, "{what}: package-lock.json");
        match (&v.1, &h.1) {
            (Some(vt), Some(ht)) => assert_trees_match_npm(vt, ht),
            (None, None) => {}
            _ => panic!("{what}: node_modules exists for only one of npm and the hook"),
        }
        assert!(
            h_stderr.contains(expect),
            "{what}: expected `{expect}`: {h_stderr}"
        );
        match *label {
            "valid" => assert!(!h_stderr.contains("post-resolve"), "{what}: {h_stderr}"),
            "direct-invalid" => assert!(
                !v.0.status.success() && npm_text(&v.0.stderr).contains("ERESOLVE"),
                "{what}: expected npm's ERESOLVE"
            ),
            "transitive-invalid" => assert_eq!(
                npm_text(&h.0.stderr)
                    .matches("ERESOLVE overriding peer dependency")
                    .count(),
                1,
                "{what}: npm's warning once: {h_stderr}"
            ),
            "missing-dependency" if *command == "ci" => assert!(
                npm_text(&v.0.stderr).contains("Missing: peer-lib@1.0.0 from lock file"),
                "{what}: expected npm to reject the lockfile"
            ),
            "out-of-range" if *command == "ci" => assert!(
                npm_text(&v.0.stderr).contains(
                    "Invalid: lock file's peer-lib@1.0.0 does not satisfy peer-lib@2.0.0"
                ),
                "{what}: expected npm to reject the lockfile"
            ),
            "missing-dependency" | "out-of-range" => {
                assert_ne!(v.2, lock, "{what}: expected npm to repair the lockfile")
            }
            "missing-optional" => assert_eq!(
                h_stderr.contains("fast-path status=done"),
                v.0.status.success(),
                "{what}: only a lockfile npm accepts takes the Fast-Path: {h_stderr}"
            ),
            _ => {}
        }
    }
}

#[test]
fn real_npm_engine_checks_match_npm() {
    if !assert_npm_available() {
        return;
    }

    let (ok_tgz, ok_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"ok-eng","version":"1.0.0","engines":{"node":">=v12.0.0","npm":">=6.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'ok';\n", 0o644),
    ]);
    let (bad_tgz, bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"bad-eng","version":"1.0.0","engines":{"node":">=999.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'bad';\n", 0o644),
    ]);
    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    write_cacache_blob(cache.path(), &ok_int, &ok_tgz);
    write_cacache_blob(cache.path(), &bad_int, &bad_tgz);
    let reg = LocalTarballRegistry::start(BTreeMap::from([
        ("/ok-eng/-/ok-eng-1.0.0.tgz".to_owned(), ok_tgz),
        ("/bad-eng/-/bad-eng-1.0.0.tgz".to_owned(), bad_tgz),
    ]));

    let twins = |root: serde_json::Value, dep: &str, engines: serde_json::Value, rc: &str| {
        let int = if dep == "ok-eng" { &ok_int } else { &bad_int };
        let name = root["name"].clone();
        let lock = serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": name, "version": "1.0.0", "dependencies": { dep: "1.0.0" } },
                format!("node_modules/{dep}"): {
                    "version": "1.0.0",
                    "resolved": reg.url(&format!("/{dep}/-/{dep}-1.0.0.tgz")),
                    "integrity": int.to_sri(),
                    "engines": engines
                }
            }
        });
        let dirs = [TempDir::new().unwrap(), TempDir::new().unwrap()];
        for dir in &dirs {
            fs::write(dir.path().join("package.json"), root.to_string()).unwrap();
            fs::write(dir.path().join("package-lock.json"), lock.to_string()).unwrap();
            fs::write(
                dir.path().join(".npmrc"),
                format!("registry={}/\n{rc}", reg.url("")),
            )
            .unwrap();
        }
        dirs
    };
    let run_with = |dir: &Path, hooked: bool, args: &[&str], env: &[(&str, &str)]| {
        let mut cmd = if hooked {
            hooked_npm_cmd(
                dir,
                scratch.path(),
                cache.path(),
                store_dir.path(),
                &hook_path,
                true,
            )
        } else {
            isolated_npm_cmd(dir, scratch.path(), cache.path())
        };
        cmd.args(args)
            .args(["--no-audit", "--no-fund"])
            .envs(env.iter().copied())
            .output()
            .unwrap()
    };
    let run = |dir: &Path, hooked: bool, command: &str| {
        run_with(dir, hooked, &[command, "--ignore-scripts"], &[])
    };
    let ebadengine = |out: &Output| -> Vec<String> {
        stderr_str(out)
            .lines()
            .filter(|l| l.starts_with("npm warn EBADENGINE"))
            .map(str::to_owned)
            .collect()
    };
    let bad_root = |name: &str| serde_json::json!({ "name": name, "version": "1.0.0", "dependencies": { "bad-eng": "1.0.0" } });

    let [v_warn, h_warn] = twins(
        bad_root("engine-warn"),
        "bad-eng",
        serde_json::json!({ "npm": ">=1.0.0", "node": ">=999.0.0" }),
        "",
    );
    for dir in [v_warn.path(), h_warn.path()] {
        let lock = fs::read_to_string(dir.join("package-lock.json")).unwrap();
        let reordered = lock.replace(
            r#"{"node":">=999.0.0","npm":">=1.0.0"}"#,
            r#"{"npm":">=1.0.0","node":">=999.0.0"}"#,
        );
        assert_ne!(lock, reordered, "fixture must reorder `engines`");
        fs::write(dir.join("package-lock.json"), reordered).unwrap();
    }
    let v_out = run(v_warn.path(), false, "ci");
    assert!(v_out.status.success());
    let v_lines = ebadengine(&v_out);
    assert!(
        v_lines
            .iter()
            .any(|l| l.contains("required: { npm: '>=1.0.0', node: '>=999.0.0' }")),
        "vanilla npm must warn: {v_lines:?}"
    );
    for (command, status) in [("ci", "done"), ("install", "noop")] {
        let h_out = run(h_warn.path(), true, command);
        let h_stderr = stderr_str(&h_out);
        assert!(
            h_out.status.success() && h_stderr.contains(&format!("fast-path status={status}")),
            "npm {command}: expected Fast-Path {status} with engine-strict unset, got: {h_stderr}"
        );
        assert_eq!(
            ebadengine(&h_out),
            v_lines,
            "npm {command}: EBADENGINE warnings differ from plain npm"
        );
    }

    let script_ran = "postinstall ran";
    let warnings_and_script = |out: &Output| -> Vec<String> {
        stderr_str(out)
            .lines()
            .filter(|l| l.starts_with("npm warn") || *l == script_ran)
            .map(str::to_owned)
            .collect()
    };
    let mut warned_root = bad_root("dev-engines-warn");
    warned_root["scripts"] =
        serde_json::json!({ "postinstall": format!("node -e \"console.error('{script_ran}')\"") });
    warned_root["devEngines"] = serde_json::json!({
        "runtime": [
            { "name": "bun", "onFail": "error" },
            { "version": ">=999", "name": "deno", "onFail": "warn" }
        ],
        "cpu": { "name": "nonexistent-cpu", "onFail": "ignore" },
        "packageManager": [
            { "name": "bun", "onFail": "warn" },
            { "name": "npm", "version": "1.x", "onFail": "warn" }
        ],
        "os": { "name": "nonexistent-os", "onFail": "warn" }
    });
    for (label, rc, env, runs) in [
        (
            "without scripts, among npm's config warnings",
            "not-an-npm-setting=1\n",
            &[("npm_config_not_a_setting_either", "1")][..],
            &[
                (&["ci", "--ignore-scripts"][..], "done"),
                (&["install", "--ignore-scripts"], "noop"),
            ][..],
        ),
        (
            "before scripts run",
            "",
            &[][..],
            &[(&["ci"][..], "done")][..],
        ),
    ] {
        let [vanilla, hooked] = twins(
            warned_root.clone(),
            "bad-eng",
            serde_json::json!({ "node": ">=999.0.0" }),
            rc,
        );
        for (args, status) in runs {
            let v_out = run_with(vanilla.path(), false, args, env);
            let v_lines = warnings_and_script(&v_out);
            assert!(v_out.status.success(), "{label}: {}", stderr_str(&v_out));
            assert_eq!(
                v_lines.iter().any(|l| l.contains("EBADDEVENGINES")),
                active_npm_supports_dev_engines(),
                "{label}: {v_lines:?}"
            );
            assert_eq!(
                v_lines.iter().any(|l| l == script_ran),
                !args.contains(&"--ignore-scripts"),
                "{label}: {v_lines:?}"
            );
            let h_out = run_with(hooked.path(), true, args, env);
            let h_stderr = stderr_str(&h_out);
            assert!(
                h_out.status.success() && h_stderr.contains(&format!("fast-path status={status}")),
                "{label}, npm {args:?}: expected Fast-Path {status}, got: {h_stderr}"
            );
            assert_eq!(
                warnings_and_script(&h_out),
                v_lines,
                "{label}, npm {args:?}"
            );
            assert_trees_match_npm(
                &snapshot_tree(&vanilla.path().join("node_modules")),
                &snapshot_tree(&hooked.path().join("node_modules")),
            );
        }
    }

    let [v_bad, h_bad] = twins(
        bad_root("engine-strict-bad"),
        "bad-eng",
        serde_json::json!({ "node": ">=999.0.0" }),
        "engine-strict = true\n",
    );
    let [v_dev, h_dev] = twins(
        serde_json::json!({
            "name": "dev-engines-fail",
            "version": "1.0.0",
            "devEngines": { "cpu": { "name": "nonexistent-cpu", "onFail": "error" } },
            "dependencies": { "ok-eng": "1.0.0" }
        }),
        "ok-eng",
        serde_json::json!({ "node": ">=v12.0.0", "npm": ">=6.0.0" }),
        "",
    );
    let mut failing = vec![("engine-strict", v_bad, h_bad, "EBADENGINE", "bad-eng")];
    if active_npm_supports_dev_engines() {
        failing.push(("devEngines", v_dev, h_dev, "EBADDEVENGINES", "ok-eng"));
    }
    for (label, vanilla, hooked, code, dep) in failing {
        let v_out = run(vanilla.path(), false, "ci");
        let h_out = run(hooked.path(), true, "ci");
        let h_stderr = stderr_str(&h_out);
        assert!(!v_out.status.success(), "{label}: expected vanilla {code}");
        assert_eq!(
            h_out.status.code(),
            v_out.status.code(),
            "{label}: exit code\nvanilla: {}\nhooked: {h_stderr}",
            stderr_str(&v_out)
        );
        assert!(
            h_stderr.contains("fast-path status=fallback") && h_stderr.contains(code),
            "{label}: expected Fast-Path fallback + {code}, got: {h_stderr}"
        );
        assert_eq!(
            npm_error_lines(&h_stderr),
            npm_error_lines(&stderr_str(&v_out)),
            "{label}: npm errors"
        );
        assert!(
            !hooked.path().join(format!("node_modules/{dep}")).exists(),
            "{label}: node_modules must not be materialized"
        );
    }
}
