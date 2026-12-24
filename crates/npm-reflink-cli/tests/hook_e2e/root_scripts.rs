use super::*;

#[test]
fn hook_root_lifecycle_env_matches_vanilla_npm_ci_omit_dev() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_root_lifecycle_env_matches_vanilla_npm_ci_omit_dev") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (prod_tgz, prod_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"prod-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'prod';\n", 0o644),
    ]);
    let (dev_tgz, dev_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dev-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dev';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &prod_int, &prod_tgz);
    write_cacache_blob(cache.path(), &dev_int, &dev_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/prod-pkg/-/prod-pkg-1.0.0.tgz".to_owned(), prod_tgz);
    routes.insert("/dev-pkg/-/dev-pkg-1.0.0.tgz".to_owned(), dev_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let setup_proj = |dir: &Path| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        let dump_script = "node -e \"const keys=['NODE_ENV','INIT_CWD','npm_execpath','npm_node_execpath','NODE','npm_command','npm_lifecycle_event','npm_package_name','npm_package_version','npm_package_json','npm_config_omit','npm_config_local_prefix','npm_config_global_prefix','npm_config_npm_version']; const out={}; for(const k of keys) out[k]=process.env[k]??null; require('node:fs').writeFileSync('env.json', JSON.stringify(out, null, 2));\"";
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "env-parity-fixture",
                "version": "1.2.3",
                "dependencies": { "prod-pkg": "^1.0.0" },
                "devDependencies": { "dev-pkg": "^1.0.0" },
                "scripts": { "postinstall": dump_script }
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "env-parity-fixture",
                "version": "1.2.3",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "env-parity-fixture",
                        "version": "1.2.3",
                        "dependencies": { "prod-pkg": "^1.0.0" },
                        "devDependencies": { "dev-pkg": "^1.0.0" }
                    },
                    "node_modules/prod-pkg": {
                        "version": "1.0.0",
                        "resolved": reg.url("/prod-pkg/-/prod-pkg-1.0.0.tgz"),
                        "integrity": prod_int.to_sri(),
                        "license": "MIT"
                    },
                    "node_modules/dev-pkg": {
                        "version": "1.0.0",
                        "resolved": reg.url("/dev-pkg/-/dev-pkg-1.0.0.tgz"),
                        "integrity": dev_int.to_sri(),
                        "dev": true,
                        "license": "MIT"
                    }
                }
            }),
        );
    };

    let vanilla_proj = TempDir::new().unwrap();
    let hooked_proj = TempDir::new().unwrap();
    setup_proj(vanilla_proj.path());
    setup_proj(hooked_proj.path());

    let vanilla_out = isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--omit=dev", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        vanilla_out.status.success(),
        "vanilla npm ci --omit=dev failed: {}",
        stderr_str(&vanilla_out)
    );

    let hooked_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--omit=dev", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        hooked_out.status.success(),
        "hooked npm ci --omit=dev failed: {}",
        stderr_str(&hooked_out)
    );
    assert!(
        stderr_str(&hooked_out).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {}",
        stderr_str(&hooked_out)
    );

    assert!(hooked_proj.path().join("node_modules/prod-pkg").is_dir());
    assert!(!hooked_proj.path().join("node_modules/dev-pkg").exists());

    let vanilla_env: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(vanilla_proj.path().join("env.json")).unwrap())
            .unwrap();
    let hooked_env: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(hooked_proj.path().join("env.json")).unwrap())
            .unwrap();

    assert_eq!(vanilla_env["NODE_ENV"], "production");
    assert_eq!(hooked_env["NODE_ENV"], "production");

    for key in [
        "NODE_ENV",
        "npm_execpath",
        "npm_node_execpath",
        "NODE",
        "npm_command",
        "npm_lifecycle_event",
        "npm_package_name",
        "npm_package_version",
        "npm_config_omit",
        "npm_config_global_prefix",
        "npm_config_npm_version",
    ] {
        assert_eq!(
            hooked_env[key], vanilla_env[key],
            "env var `{key}` mismatch between hooked and vanilla `npm ci --omit=dev`"
        );
        assert!(
            hooked_env[key].as_str().is_some_and(|s| !s.is_empty()),
            "env var `{key}` should be non-empty, got: {}",
            hooked_env[key]
        );
    }

    let canon_v = fs::canonicalize(vanilla_proj.path()).unwrap();
    let canon_h = fs::canonicalize(hooked_proj.path()).unwrap();
    for key in ["INIT_CWD", "npm_config_local_prefix"] {
        assert_eq!(
            fs::canonicalize(vanilla_env[key].as_str().unwrap()).unwrap(),
            canon_v
        );
        assert_eq!(
            fs::canonicalize(hooked_env[key].as_str().unwrap()).unwrap(),
            canon_h
        );
    }
    assert_eq!(
        fs::canonicalize(hooked_env["npm_package_json"].as_str().unwrap()).unwrap(),
        canon_h.join("package.json")
    );
}

#[test]
fn hook_root_preinstall_ordering_matches_vanilla_npm() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_root_preinstall_ordering_matches_vanilla_npm") {
        return;
    }

    let npm_major = npm_major_version().unwrap_or(11);
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let hook_cmd = |dir: &Path| {
        hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
    };

    let preinstall_script = "node -e \"const fs=require('node:fs'); fs.writeFileSync('preinstall-state.json', JSON.stringify({nmExists: fs.existsSync('node_modules/alpha-pkg'), cmd: process.env.npm_command || ''}));\"";
    let scripts = serde_json::json!({ "preinstall": preinstall_script });

    for cmd in ["ci", "install"] {
        let vanilla_proj = TempDir::new().unwrap();
        let hooked_proj = TempDir::new().unwrap();
        let _reg_v = create_warm_fixture(vanilla_proj.path(), cache.path(), scripts.clone());
        let _reg_h = create_warm_fixture(hooked_proj.path(), cache.path(), scripts.clone());

        let v_out = isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path())
            .args([cmd, "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            v_out.status.success(),
            "vanilla npm {cmd} failed: {}",
            stderr_str(&v_out)
        );
        let h_out = hook_cmd(hooked_proj.path())
            .args([cmd, "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            h_out.status.success(),
            "hooked npm {cmd} failed: {}",
            stderr_str(&h_out)
        );

        let v_state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(vanilla_proj.path().join("preinstall-state.json")).unwrap(),
        )
        .unwrap();
        let h_state: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(hooked_proj.path().join("preinstall-state.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            h_state, v_state,
            "preinstall pre-reify visibility mismatch on npm {npm_major} for `{cmd}`"
        );

        let h_stderr = stderr_str(&h_out);
        if npm_major >= 12 {
            assert_eq!(
                v_state["nmExists"], false,
                "npm 12+ runs root preinstall before reify for `{cmd}`"
            );
            assert!(
                h_stderr.contains("reason=\"root-preinstall\""),
                "expected root-preinstall fallback on npm 12+ for `{cmd}`, got: {h_stderr}"
            );
        } else {
            assert_eq!(
                v_state["nmExists"], true,
                "npm <12 runs root preinstall after reify for `{cmd}`"
            );
            assert!(
                h_stderr.contains("[npm-reflink] fast-path status=done"),
                "expected Fast-Path done on npm <12 for `{cmd}`, got: {h_stderr}"
            );
        }
    }

    let ign_proj = TempDir::new().unwrap();
    let _reg_ign = create_warm_fixture(ign_proj.path(), cache.path(), scripts);
    let ign_out = hook_cmd(ign_proj.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(ign_out.status.success());
    assert!(
        stderr_str(&ign_out).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done with --ignore-scripts: {}",
        stderr_str(&ign_out)
    );
    assert!(!ign_proj.path().join("preinstall-state.json").exists());
}

#[test]
fn hook_root_prepare_husky_style_rebuild_ordering_binding_gyp_and_foreground_scripts() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_root_prepare_husky_style_rebuild_ordering_binding_gyp_and_foreground_scripts",
    ) {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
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

    let log_cmd = |tag: &str| {
        format!(
            "node -e \"require('node:fs').appendFileSync(process.env.ORDER_LOG, '{tag}:' + process.env.npm_lifecycle_event + '\\n'); console.log('FG_MARKER:{tag}');\""
        )
    };

    let dep_a_pkg = serde_json::json!({
        "name": "dep_a",
        "version": "1.0.0",
        "license": "MIT",
        "dependencies": { "nested-c": "^1.0.0" },
        "scripts": {
            "preinstall": log_cmd("dep_a"),
            "install": log_cmd("dep_a"),
            "postinstall": log_cmd("dep_a")
        }
    });
    let dep_b_pkg = serde_json::json!({
        "name": "dep-b",
        "version": "1.0.0",
        "license": "MIT",
        "scripts": {
            "preinstall": log_cmd("dep-b"),
            "install": log_cmd("dep-b"),
            "postinstall": log_cmd("dep-b")
        }
    });
    let nested_c_pkg = serde_json::json!({
        "name": "nested-c",
        "version": "1.0.0",
        "license": "MIT",
        "scripts": {
            "postinstall": log_cmd("nested-c")
        }
    });
    let gyp_dep_pkg = serde_json::json!({
        "name": "gyp-dep",
        "version": "1.0.0",
        "license": "MIT"
    });
    let husky_pkg = serde_json::json!({
        "name": "fake-husky",
        "version": "1.0.0",
        "license": "MIT",
        "bin": {
            "fake-husky": "bin.js",
            "node-gyp": "fake-node-gyp.js"
        }
    });

    let husky_bin: &[u8] = b"#!/usr/bin/env node\n\
          const fs = require('node:fs');\n\
          fs.writeFileSync('.husky-installed', 'hooks:' + process.argv.slice(2).join(','));\n\
          fs.appendFileSync(process.env.ORDER_LOG, 'root:prepare:husky\\n');\n";
    let gyp_bin: &[u8] = b"#!/usr/bin/env node\n\
          const fs = require('node:fs');\n\
          const logFile = process.env.ORDER_LOG;\n\
          if (logFile) fs.appendFileSync(logFile, 'gyp-dep:install:' + process.argv.slice(2).join(' ') + '\\n');\n\
          fs.writeFileSync('gyp-built.txt', 'rebuilt');\n";
    let mut routes = BTreeMap::new();
    let mut sri = BTreeMap::new();
    for (manifest, files) in [
        (&dep_a_pkg, &[][..]),
        (&dep_b_pkg, &[][..]),
        (&nested_c_pkg, &[][..]),
        (&gyp_dep_pkg, &[("binding.gyp", &b"{}\n"[..], 0o644)][..]),
        (
            &husky_pkg,
            &[
                ("bin.js", husky_bin, 0o755),
                ("fake-node-gyp.js", gyp_bin, 0o755),
            ][..],
        ),
    ] {
        let name = manifest["name"].as_str().unwrap();
        let json = manifest.to_string();
        let mut all = vec![("package.json", json.as_bytes(), 0o644)];
        all.extend_from_slice(files);
        let (tgz, int) = build_tgz(&all);
        write_cacache_blob(cache.path(), &int, &tgz);
        routes.insert(format!("/{name}/-/{name}-1.0.0.tgz"), tgz);
        sri.insert(name, int.to_sri());
    }
    let reg = LocalTarballRegistry::start(routes);

    let setup_proj = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/ws-a")).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "ordering-husky-root",
                "version": "1.0.0",
                "private": true,
                "workspaces": ["packages/*"],
                "dependencies": {
                    "dep_a": "^1.0.0",
                    "dep-b": "^1.0.0",
                    "gyp-dep": "^1.0.0",
                    "fake-husky": "^1.0.0"
                },
                "allowScripts": {
                    "dep_a": true,
                    "dep-b": true,
                    "nested-c": true,
                    "gyp-dep": true
                },
                "scripts": {
                    "predependencies": log_cmd("root"),
                    "dependencies": log_cmd("root"),
                    "postdependencies": log_cmd("root"),
                    "install": log_cmd("root"),
                    "postinstall": log_cmd("root"),
                    "prepare": "fake-husky install"
                }
            }),
        );
        write_json_file(
            &dir.join("packages/ws-a/package.json"),
            &serde_json::json!({
                "name": "@demo/ws-a",
                "version": "1.0.0",
                "scripts": {
                    "preinstall": log_cmd("ws-a"),
                    "prepare": log_cmd("ws-a"),
                    "install": log_cmd("ws-a"),
                    "postinstall": log_cmd("ws-a"),
                    "dependencies": log_cmd("ws-a")
                }
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "ordering-husky-root",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "ordering-husky-root",
                        "version": "1.0.0",
                        "workspaces": ["packages/*"],
                        "dependencies": {
                            "dep_a": "^1.0.0",
                            "dep-b": "^1.0.0",
                            "gyp-dep": "^1.0.0",
                            "fake-husky": "^1.0.0"
                        }
                    },
                    "node_modules/@demo/ws-a": {
                        "resolved": "packages/ws-a",
                        "link": true
                    },
                    "node_modules/dep-b": {
                        "version": "1.0.0",
                        "resolved": reg.url("/dep-b/-/dep-b-1.0.0.tgz"),
                        "integrity": sri["dep-b"],
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/dep_a": {
                        "version": "1.0.0",
                        "resolved": reg.url("/dep_a/-/dep_a-1.0.0.tgz"),
                        "integrity": sri["dep_a"],
                        "hasInstallScript": true,
                        "license": "MIT",
                        "dependencies": { "nested-c": "^1.0.0" }
                    },
                    "node_modules/dep_a/node_modules/nested-c": {
                        "version": "1.0.0",
                        "resolved": reg.url("/nested-c/-/nested-c-1.0.0.tgz"),
                        "integrity": sri["nested-c"],
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/fake-husky": {
                        "version": "1.0.0",
                        "resolved": reg.url("/fake-husky/-/fake-husky-1.0.0.tgz"),
                        "integrity": sri["fake-husky"],
                        "license": "MIT",
                        "bin": {
                            "fake-husky": "bin.js",
                            "node-gyp": "fake-node-gyp.js"
                        }
                    },
                    "node_modules/gyp-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/gyp-dep/-/gyp-dep-1.0.0.tgz"),
                        "integrity": sri["gyp-dep"],
                        "license": "MIT"
                    },
                    "packages/ws-a": {
                        "name": "@demo/ws-a",
                        "version": "1.0.0"
                    }
                }
            }),
        );
    };

    let v_proj = TempDir::new().unwrap();
    let h_proj = TempDir::new().unwrap();
    setup_proj(v_proj.path());
    setup_proj(h_proj.path());
    let v_log = v_proj.path().join("order.log");
    let h_log = h_proj.path().join("order.log");

    let v_out = isolated_npm_cmd(v_proj.path(), scratch.path(), cache.path())
        .env("ORDER_LOG", &v_log)
        .args(["ci", "--foreground-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        v_out.status.success(),
        "vanilla ordering ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&v_out.stdout),
        stderr_str(&v_out)
    );

    let h_out = hook_cmd(h_proj.path(), true)
        .env("ORDER_LOG", &h_log)
        .args(["ci", "--foreground-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        h_out.status.success(),
        "hooked ordering ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&h_out.stdout),
        stderr_str(&h_out)
    );
    assert!(
        stderr_str(&h_out).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {}",
        stderr_str(&h_out)
    );

    let v_events = fs::read_to_string(&v_log).unwrap();
    let h_events = fs::read_to_string(&h_log).unwrap();
    assert_eq!(
        h_events, v_events,
        "lifecycle execution order must match vanilla npm line-for-line"
    );
    assert_eq!(
        h_events,
        concat!(
            "dep_a:preinstall\n",
            "dep-b:preinstall\n",
            "dep_a:install\n",
            "dep-b:install\n",
            "gyp-dep:install:rebuild\n",
            "dep_a:postinstall\n",
            "dep-b:postinstall\n",
            "nested-c:postinstall\n",
            "ws-a:preinstall\n",
            "ws-a:prepare\n",
            "ws-a:install\n",
            "ws-a:postinstall\n",
            "root:predependencies\n",
            "root:dependencies\n",
            "root:postdependencies\n",
            "root:install\n",
            "root:postinstall\n",
            "root:prepare:husky\n",
        )
    );

    assert_eq!(
        fs::read_to_string(h_proj.path().join(".husky-installed")).unwrap(),
        fs::read_to_string(v_proj.path().join(".husky-installed")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(h_proj.path().join("node_modules/gyp-dep/gyp-built.txt")).unwrap(),
        "rebuilt"
    );

    let hidden_lockfile =
        |dir: &Path| fs::read_to_string(dir.join("node_modules/.package-lock.json")).unwrap();
    let installed: serde_json::Value =
        serde_json::from_str(&hidden_lockfile(v_proj.path())).unwrap();
    assert_eq!(
        installed["packages"]["node_modules/gyp-dep"]["hasInstallScript"],
        serde_json::json!(true)
    );
    assert_eq!(
        hidden_lockfile(h_proj.path()),
        hidden_lockfile(v_proj.path())
    );

    assert!(
        String::from_utf8_lossy(&h_out.stdout).contains("FG_MARKER:dep_a"),
        "expected dep stdout streamed with --foreground-scripts"
    );
    assert!(
        String::from_utf8_lossy(&v_out.stdout).contains("FG_MARKER:dep_a"),
        "expected vanilla dep stdout streamed with --foreground-scripts"
    );

    fs::write(&h_log, "").unwrap();
    fs::remove_dir_all(h_proj.path().join("node_modules")).unwrap();
    let lock_path = h_proj.path().join("package-lock.json");
    let read_lock = || -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap()
    };
    let mut saved = read_lock();
    for location in ["", "node_modules/gyp-dep", "packages/ws-a"] {
        saved["packages"][location]["hasInstallScript"] = serde_json::json!(true);
    }
    let h_bg_out = hook_cmd(h_proj.path(), false)
        .env("ORDER_LOG", &h_log)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(h_bg_out.status.success());
    assert_eq!(read_lock(), saved);
    let root_events = |events: &str| -> Vec<String> {
        let of_root = events.lines().filter(|line| line.starts_with("root:"));
        of_root.map(str::to_owned).collect()
    };
    assert_eq!(
        root_events(&fs::read_to_string(&h_log).unwrap()),
        root_events(&h_events)
    );
    let bg_stdout = String::from_utf8_lossy(&h_bg_out.stdout);
    assert!(
        !bg_stdout.contains("FG_MARKER:dep_a"),
        "default (non-foreground) dep stdout must be piped/suppressed, got: {bg_stdout:?}"
    );
    assert!(
        bg_stdout.contains("FG_MARKER:root"),
        "root script stdout must remain inherited, got: {bg_stdout:?}"
    );
}

#[test]
fn a_failing_dependencies_script_ends_the_install_as_npm_does() {
    let test = "a_failing_dependencies_script_ends_the_install_as_npm_does";
    if !assert_npm_available() || skip_without_npm_lifecycle_api(test) {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let vanilla_proj = TempDir::new().unwrap();
    let hooked_proj = TempDir::new().unwrap();

    let record = "node -e \"const fs=require('node:fs'); const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>/^npm_(lifecycle|package|command)/.test(k))); fs.writeFileSync('seen.json', JSON.stringify({env, cwd: process.cwd(), installed: fs.readdirSync('node_modules').sort(), lock: JSON.parse(fs.readFileSync('package-lock.json','utf8')), hidden: JSON.parse(fs.readFileSync('node_modules/.package-lock.json','utf8'))})); fs.writeFileSync('package.json', fs.readFileSync('package.json','utf8').replace('1.0.0','9.9.9'));\"";
    let scripts = serde_json::json!({
        "predependencies": record,
        "dependencies": "node -e \"require('node:fs').writeFileSync('version.txt', process.env.npm_package_version); console.log('to stdout'); console.error('to stderr'); process.exit(7)\"",
        "postdependencies": "node -e \"require('node:fs').writeFileSync('after-failure', '')\"",
        "install": "node -e \"require('node:fs').writeFileSync('after-failure', '')\""
    });
    let _registry = create_warm_fixtures_shared_registry(
        &[
            (vanilla_proj.path(), scripts.clone()),
            (hooked_proj.path(), scripts),
        ],
        cache.path(),
    );

    let outcome = |project: &Path, mut npm: Command| {
        let out = npm
            .args(["install", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let root = fs::canonicalize(project).unwrap();
        let shown = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .replace(root.to_str().unwrap(), "<project>")
                .replace(project.to_str().unwrap(), "<project>")
                .lines()
                .filter(|line| {
                    !line.contains("[npm-reflink]")
                        && !line.starts_with("npm-reflink: copy-on-write fallback for devices")
                        && !line.contains("_logs")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let seen = fs::read_to_string(project.join("seen.json"))
            .unwrap_or_else(|_| panic!("predependencies didn't run: {}", stderr_str(&out)))
            .replace(root.to_str().unwrap(), "<project>");
        (
            out.status.code(),
            shown(&out.stdout),
            shown(&out.stderr),
            serde_json::from_str::<serde_json::Value>(&seen).unwrap(),
            fs::read_to_string(project.join("version.txt")).unwrap(),
            project.join("after-failure").exists(),
            stderr_str(&out),
        )
    };
    let vanilla = outcome(
        vanilla_proj.path(),
        isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path()),
    );
    let hooked = outcome(
        hooked_proj.path(),
        hooked_npm_cmd(
            hooked_proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        ),
    );

    assert_eq!(vanilla.0, Some(7));
    assert!(vanilla.2.contains("to stderr"), "{}", vanilla.2);
    assert_eq!(vanilla.4, "1.0.0");
    assert!(!vanilla.5);
    assert!(
        hooked.6.contains("fast-path status=done"),
        "expected Fast-Path done: {}",
        hooked.6
    );
    assert_eq!(hooked.0, vanilla.0);
    assert_eq!(hooked.1, vanilla.1);
    assert_eq!(hooked.2, vanilla.2);
    assert_eq!(hooked.3, vanilla.3);
    assert_eq!(hooked.4, vanilla.4);
    assert_eq!(hooked.5, vanilla.5);
}
