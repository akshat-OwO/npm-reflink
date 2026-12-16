#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Output},
};

use common::*;
use tempfile::TempDir;

/// Creates one or more offline fixture projects sharing the same `LocalTarballRegistry` and a warm
/// `_cacache`.
#[cfg(test)]
fn create_warm_fixtures_shared_registry(
    projects: &[(&Path, serde_json::Value)],
    cache_dir: &Path,
) -> LocalTarballRegistry {
    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha-pkg","version":"1.0.0","license":"MIT","dependencies":{"beta-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'alpha';\n", 0o644),
    ]);
    let (beta_tgz, beta_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"beta-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'beta';\n", 0o644),
    ]);
    let (tool_tgz, tool_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"@demo/tool","version":"2.0.0","license":"MIT","bin":{"demo-tool":"bin/cli.js"}}"#,
            0o644,
        ),
        (
            "bin/cli.js",
            b"#!/usr/bin/env node\nconsole.log('demo-tool');\n",
            0o755,
        ),
    ]);

    write_cacache_blob(cache_dir, &alpha_int, &alpha_tgz);
    write_cacache_blob(cache_dir, &beta_int, &beta_tgz);
    write_cacache_blob(cache_dir, &tool_int, &tool_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/alpha-pkg/-/alpha-pkg-1.0.0.tgz".to_owned(), alpha_tgz);
    routes.insert("/beta-pkg/-/beta-pkg-1.0.0.tgz".to_owned(), beta_tgz);
    routes.insert("/@demo/tool/-/tool-2.0.0.tgz".to_owned(), tool_tgz);
    let registry = LocalTarballRegistry::start(routes);

    for (project_dir, root_scripts) in projects {
        fs::create_dir_all(project_dir).unwrap();
        fs::write(
            project_dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();

        let mut pkg = serde_json::json!({
            "name": "hook-fixture",
            "version": "1.0.0",
            "dependencies": {
                "alpha-pkg": "^1.0.0",
                "@demo/tool": "^2.0.0"
            }
        });
        if !root_scripts.is_null() {
            pkg["scripts"] = root_scripts.clone();
        }
        write_json_file(&project_dir.join("package.json"), &pkg);

        let lock = serde_json::json!({
            "name": "hook-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "hook-fixture",
                    "version": "1.0.0",
                    "dependencies": {
                        "alpha-pkg": "^1.0.0",
                        "@demo/tool": "^2.0.0"
                    }
                },
                "node_modules/@demo/tool": {
                    "version": "2.0.0",
                    "resolved": registry.url("/@demo/tool/-/tool-2.0.0.tgz"),
                    "integrity": tool_int.to_sri(),
                    "license": "MIT",
                    "bin": {
                        "demo-tool": "bin/cli.js"
                    }
                },
                "node_modules/alpha-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url("/alpha-pkg/-/alpha-pkg-1.0.0.tgz"),
                    "integrity": alpha_int.to_sri(),
                    "license": "MIT",
                    "dependencies": {
                        "beta-pkg": "^1.0.0"
                    }
                },
                "node_modules/beta-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url("/beta-pkg/-/beta-pkg-1.0.0.tgz"),
                    "integrity": beta_int.to_sri(),
                    "license": "MIT"
                }
            }
        });
        fs::write(
            project_dir.join("package-lock.json"),
            format!("{}\n", serde_json::to_string_pretty(&lock).unwrap()),
        )
        .unwrap();
    }

    registry
}

/// Creates a small offline fixture project (regular dep, scoped dep with bin, nested dep) backed
/// by a `LocalTarballRegistry` and a warm `_cacache`.
#[cfg(test)]
fn create_warm_fixture(
    project_dir: &Path,
    cache_dir: &Path,
    root_scripts: serde_json::Value,
) -> LocalTarballRegistry {
    create_warm_fixtures_shared_registry(&[(project_dir, root_scripts)], cache_dir)
}

#[cfg(test)]
#[cfg(unix)]
fn write_executable_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Returns `true` (and logs why) when the active npm lacks the lifecycle API, so the hook falls
/// back for projects with root lifecycle scripts. `hook_falls_back_when_npm_lifecycle_api_is_missing`
/// covers that path on every npm version.
fn skip_without_npm_lifecycle_api(test: &str) -> bool {
    if active_npm_has_lifecycle_api() {
        return false;
    }
    eprintln!("skipping {test}: active npm lacks the lifecycle API, so the hook falls back");
    true
}

#[test]
fn hook_path_writes_reuses_and_rewrites_on_version_mismatch() {
    let home = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(home.path());

    let content = fs::read_to_string(&hook_path).unwrap();
    assert!(content.starts_with(&format!(
        "// npm-reflink-hook-version: {}\n",
        env!("CARGO_PKG_VERSION")
    )));
    assert!(!content.contains("__NPM_REFLINK_VERSION"));
    assert!(!content.contains("__NPM_REFLINK_BIN"));

    // Move mtime into the past and verify a second invocation skips rewriting.
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    fs::File::options()
        .write(true)
        .open(&hook_path)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let mtime_before = fs::metadata(&hook_path).unwrap().modified().unwrap();

    let hook_path2 = write_isolated_hook(home.path());
    assert_eq!(hook_path2, hook_path);
    let mtime_after = fs::metadata(&hook_path).unwrap().modified().unwrap();
    assert_eq!(mtime_before, mtime_after);

    // Another version's header triggers atomic rewrite with no temp files left behind. The
    // header names a version no build carries, since `main` itself builds as `0.0.0`.
    fs::write(&hook_path, "// npm-reflink-hook-version: 0.0.0-stale\n").unwrap();
    let hook_path3 = write_isolated_hook(home.path());
    assert_eq!(hook_path3, hook_path);
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), content);

    // The loader, the main module it names, and the lock its writers take, and no temp files.
    let main = content
        .lines()
        .find_map(|line| line.strip_prefix("const MAIN_MODULE = \""))
        .and_then(|rest| rest.strip_suffix("\";"))
        .expect("the loader names its main module");
    let main_content = fs::read_to_string(home.path().join(".npm-reflink").join(main)).unwrap();
    assert!(main_content.contains("const RECORDED_BIN = "));
    assert!(!main_content.contains("__NPM_REFLINK_BIN"));
    let mut dir_entries: Vec<_> = fs::read_dir(home.path().join(".npm-reflink"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    dir_entries.sort();
    assert_eq!(
        dir_entries,
        vec![
            std::ffi::OsString::from(main),
            std::ffi::OsString::from("hook.cjs"),
            std::ffi::OsString::from("hook.lock"),
        ]
    );
}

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

    // 1. Vanilla `npm ci` baseline.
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

    // 2. Hooked `npm ci` with `NODE_OPTIONS=--require <hook>`.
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

    // Match each npm major's lifecycle banner stream:
    // - npm 12+ emits `npm notice run ...` via proc-log on stderr.
    // - npm 10/11 emit `\n> pkg@ver event\n> cmd\n` via output.standard on stdout.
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
    let ignore_empty_scope = npm_major < 11;
    assert_trees_match_npm(&vanilla_tree, &hooked_tree, ignore_empty_scope);

    let hooked_scripts = fs::read_to_string(&hooked_log).unwrap();
    assert_eq!(
        hooked_scripts, vanilla_scripts,
        "root lifecycle scripts must match vanilla npm"
    );

    // Verify loglevel parity on root lifecycle reporting (`--quiet` and `--silent`).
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

    // 3. Second run via `npm install` hits Fast-Path no-op and still runs root lifecycle scripts.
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

    // 4. Failing root lifecycle script propagates its exact exit code and omits summary line.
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

#[cfg(unix)]
#[test]
fn hook_opt_out_and_non_npm_processes_never_spawn_binary() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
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
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);

    let marker = scratch.path().join("sentinel-was-spawned");
    let sentinel = scratch.path().join("sentinel-bin");
    write_executable_script(
        &sentinel,
        &format!(
            "#!/bin/sh\necho spawned > \"{}\"\nexit 99\n",
            marker.display()
        ),
    );
    let node_opts = node_options_for_hook(&hook_path);

    // 1. `node -e 0`: zero spawns.
    let node_e = Command::new("node")
        .args(["-e", "0"])
        .env("NODE_OPTIONS", &node_opts)
        .env("NPM_REFLINK_BIN", &sentinel)
        .output()
        .unwrap();
    assert!(node_e.status.success());
    assert!(!marker.exists(), "node -e 0 must not spawn npm-reflink");

    // 2. Non-npm `node script.js`: zero spawns.
    let user_script = scratch.path().join("hello.js");
    fs::write(&user_script, "console.log('ok');\n").unwrap();
    let node_script = Command::new("node")
        .arg(&user_script)
        .env("NODE_OPTIONS", &node_opts)
        .env("NPM_REFLINK_BIN", &sentinel)
        .output()
        .unwrap();
    assert!(node_script.status.success());
    assert_eq!(String::from_utf8_lossy(&node_script.stdout), "ok\n");
    assert!(
        !marker.exists(),
        "non-npm node script must not spawn npm-reflink"
    );

    // 3. `npx --version`: zero spawns.
    let npx_out = Command::new("npx")
        .arg("--version")
        .env("NODE_OPTIONS", &node_opts)
        .env("NPM_REFLINK_BIN", &sentinel)
        .output()
        .unwrap();
    assert!(npx_out.status.success());
    assert!(!marker.exists(), "npx must not spawn npm-reflink");

    // 4. `npm exec -- node -e 0`: zero spawns.
    let exec_out = hook_cmd(proj.path(), false)
        .env("NPM_REFLINK_BIN", &sentinel)
        .args(["exec", "--", "node", "-e", "0"])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "npm exec failed: {}",
        stderr_str(&exec_out)
    );
    assert!(
        !marker.exists(),
        "npm exec (non-install) must not spawn npm-reflink"
    );

    // 4b. `npm exec -- npm ci` skips the outer `exec` but accelerates the inner install.
    let exec_ci = hook_cmd(proj.path(), true)
        .args(["exec", "--", "npm", "ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        exec_ci.status.success(),
        "npm exec -- npm ci failed: {}",
        stderr_str(&exec_ci)
    );
    assert_eq!(
        stderr_str(&exec_ci)
            .matches("[npm-reflink] fast-path status=done")
            .count(),
        1,
        "inner npm ci under npm exec should be accelerated once: {}",
        stderr_str(&exec_ci)
    );

    // 5. `NPM_REFLINK=0` disables the hook completely on `npm ci`.
    let opt_out = hook_cmd(proj.path(), false)
        .env("NPM_REFLINK", "0")
        .env("NPM_REFLINK_BIN", &sentinel)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        opt_out.status.success(),
        "NPM_REFLINK=0 npm ci failed: {}",
        stderr_str(&opt_out)
    );
    assert!(
        !marker.exists(),
        "NPM_REFLINK=0 must never spawn npm-reflink"
    );
    assert!(
        proj.path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );
}

#[cfg(unix)]
#[test]
fn hook_recursion_guard_and_nested_subproject_postinstall() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_recursion_guard_and_nested_subproject_postinstall") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let root_proj = TempDir::new().unwrap();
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

    // Part A: Explicit `NPM_REFLINK_ACTIVE_DIRS` containing cwd skips without spawning.
    let _reg_a = create_warm_fixture(root_proj.path(), cache.path(), serde_json::Value::Null);
    let marker = scratch.path().join("active-dir-spawned");
    let sentinel = scratch.path().join("active-dir-sentinel");
    write_executable_script(
        &sentinel,
        &format!(
            "#!/bin/sh\necho spawned > \"{}\"\nexit 99\n",
            marker.display()
        ),
    );
    let active_out = hook_cmd(root_proj.path())
        .env("NPM_REFLINK_ACTIVE_DIRS", root_proj.path())
        .env("NPM_REFLINK_BIN", &sentinel)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        active_out.status.success(),
        "active-dir npm ci failed: {}",
        stderr_str(&active_out)
    );
    assert!(
        !marker.exists(),
        "active dir in NPM_REFLINK_ACTIVE_DIRS must skip without spawning"
    );
    assert!(
        stderr_str(&active_out).contains("NPM_REFLINK_ACTIVE_DIRS"),
        "expected recursion skip debug log, got: {}",
        stderr_str(&active_out)
    );

    // Part B: Self-recursive postinstall in the same directory skips Fast-Path on inner run.
    let self_proj = TempDir::new().unwrap();
    let _reg_self = create_warm_fixture(
        self_proj.path(),
        cache.path(),
        serde_json::json!({
            "postinstall": "npm ci --no-audit --no-fund --ignore-scripts"
        }),
    );
    let self_out = hook_cmd(self_proj.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        self_out.status.success(),
        "self-recursive postinstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&self_out.stdout),
        stderr_str(&self_out)
    );
    let self_stderr = stderr_str(&self_out);
    assert_eq!(
        self_stderr
            .matches("[npm-reflink] fast-path status=done")
            .count(),
        1,
        "outer run should use Fast-Path once, inner same-dir run must skip: {self_stderr}"
    );
    assert!(
        self_stderr.contains("skip: cwd already in NPM_REFLINK_ACTIVE_DIRS"),
        "inner same-dir run should hit recursion guard: {self_stderr}"
    );

    // Part C: Nested `postinstall: "cd sub && npm i"` keeps NODE_OPTIONS intact and accelerates sub.
    // Share a single registry so the outer project's `npm_config_registry` exported by `npm.load()`
    // matches `sub`'s lockfile resolved URLs (just like real projects on the same registry).
    let nested_root = TempDir::new().unwrap();
    let sub_dir = nested_root.path().join("sub");
    let _reg_nested = create_warm_fixtures_shared_registry(
        &[
            (
                nested_root.path(),
                serde_json::json!({
                    "postinstall": "cd sub && npm i --no-audit --no-fund"
                }),
            ),
            (&sub_dir, serde_json::Value::Null),
        ],
        cache.path(),
    );

    let nested_out = hook_cmd(nested_root.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        nested_out.status.success(),
        "nested subproject postinstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&nested_out.stdout),
        stderr_str(&nested_out)
    );
    let nested_stderr = stderr_str(&nested_out);
    assert_eq!(
        nested_stderr
            .matches("[npm-reflink] fast-path status=done")
            .count(),
        2,
        "both root and sub should be accelerated via Fast-Path: {nested_stderr}"
    );
    assert!(
        nested_root
            .path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );
    assert!(sub_dir.join("node_modules/alpha-pkg/index.js").is_file());
    assert!(sub_dir.join("node_modules/@demo/tool/bin/cli.js").is_file());
}

#[cfg(unix)]
#[test]
fn hook_broken_binary_falls_back_cleanly() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let crash_bin = scratch.path().join("crash-bin");
    write_executable_script(
        &crash_bin,
        "#!/bin/sh\necho 'internal crash' >&2\necho '{bad json'\nexit 1\n",
    );
    let corrupt_bin = scratch.path().join("corrupt-bin");
    write_executable_script(&corrupt_bin, "#!/bin/sh\necho 'not-valid-json'\nexit 0\n");
    let hang_bin = scratch.path().join("hang-bin");
    write_executable_script(&hang_bin, "#!/bin/sh\nsleep 5\n");

    // Each broken binary must fall back to vanilla npm with exit 0, a complete tree and no
    // binary output on stderr while debug is off.
    let cases = [
        ("missing", scratch.path().join("does-not-exist"), None),
        ("crashing", crash_bin, None),
        ("corrupt JSON", corrupt_bin, None),
        ("hanging", hang_bin, Some("50")),
    ];
    for (label, bin, timeout_ms) in cases {
        let proj = TempDir::new().unwrap();
        let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);
        let mut cmd = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            false,
        );
        cmd.env("NPM_REFLINK_BIN", &bin);
        if let Some(ms) = timeout_ms {
            cmd.env("NPM_REFLINK_TIMEOUT_MS", ms);
        }
        let out = cmd
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(
            out.status.success(),
            "{label} binary must fall back to vanilla npm: {stderr}"
        );
        assert!(
            stderr.is_empty(),
            "{label} binary fallback without debug must be silent on stderr: {stderr}"
        );
        assert!(
            proj.path()
                .join("node_modules/alpha-pkg/index.js")
                .is_file(),
            "{label} binary fallback must install the tree"
        );
    }
}

#[cfg(all(test, unix))]
fn run_in_pty(cmd: &Command) -> Option<Output> {
    match spawn_in_pty(cmd, None, None)?.wait_with_output() {
        Ok(output) => Some(output),
        Err(err) => panic!("could not collect Python PTY helper output: {err}"),
    }
}

/// Starts `cmd` on a pseudo-terminal, as [`run_in_pty`] does. With `ctrl_c`, once that file
/// exists the terminal gets a `^C`, which sends SIGINT to the foreground process group, as
/// pressing Ctrl-C does. The child exits with npm's code, or `-signal` encoded the way Python's
/// `sys.exit` does (`254` for SIGINT). If requested, signal the registry through
/// `progress_seen` when the first Adding packages frame reaches the terminal.
#[cfg(unix)]
fn spawn_in_pty(
    cmd: &Command,
    ctrl_c: Option<&Path>,
    progress_seen: Option<&Path>,
) -> Option<std::process::Child> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program);
    argv.extend(args);

    // The helper keeps its own handle on the terminal: macOS discards output nobody has read yet
    // once the last process holding the terminal exits, which would drop the lines npm prints
    // just before it exits on a signal.
    let py_script = r#"
import fcntl, os, select, sys, termios

trigger, progress_seen = sys.argv[1:3]
argv = sys.argv[3:]
fd, slave = os.openpty()
pid = os.fork()
if pid == 0:
    os.close(fd)
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    for target in (0, 1, 2):
        os.dup2(slave, target)
    if slave > 2:
        os.close(slave)
    os.execvp(argv[0], argv)

chunks = []
sent = False

def read_ready(timeout):
    global progress_seen
    try:
        r, _, _ = select.select([fd], [], [], timeout)
    except InterruptedError:
        return True
    if fd not in r:
        return False
    try:
        data = os.read(fd, 4096)
    except OSError:
        return False
    if data:
        chunks.append(data)
        # One frame can span several reads.
        if progress_seen != "-" and b"Adding packages" in b"".join(chunks):
            with open(progress_seen, "w"):
                pass
            progress_seen = "-"
    return bool(data)

while True:
    if trigger != "-" and not sent and os.path.exists(trigger):
        os.write(fd, b"\x03")
        sent = True
    if read_ready(0.02):
        continue
    done_pid, status = os.waitpid(pid, os.WNOHANG)
    if done_pid == pid:
        while read_ready(0.05):
            pass
        break

os.close(slave)
os.close(fd)
sys.stdout.buffer.write(b"".join(chunks))
sys.stdout.buffer.flush()
sys.exit(os.waitstatus_to_exitcode(status))
"#;

    let mut py = Command::new("python3");
    py.arg("-c")
        .arg(py_script)
        .arg(ctrl_c.map_or_else(|| "-".into(), |p| p.as_os_str().to_owned()))
        .arg(progress_seen.map_or_else(|| "-".into(), |p| p.as_os_str().to_owned()))
        .args(&argv)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(dir) = cmd.get_current_dir() {
        py.current_dir(dir);
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(val) => {
                py.env(k, val);
            }
            None => {
                py.env_remove(k);
            }
        }
    }
    match py.spawn() {
        Ok(child) => Some(child),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound && std::env::var_os("CI").is_none() =>
        {
            None
        }
        Err(err) => panic!("could not start Python PTY helper: {err}"),
    }
}

#[test]
fn hook_output_modes_silent_quiet_json_and_tty() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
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
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);

    // 1. `--silent`, `-s`, `--loglevel=silent`, and `npm_config_loglevel=silent` print nothing.
    for extra in [
        vec!["ci", "--no-audit", "--no-fund", "--silent"],
        vec!["ci", "--no-audit", "--no-fund", "-s"],
        vec!["ci", "--no-audit", "--no-fund", "--loglevel=silent"],
    ] {
        let out = hook_cmd(proj.path(), true).args(&extra).output().unwrap();
        assert!(out.status.success(), "{extra:?} failed");
        assert!(
            stderr_str(&out).contains("[npm-reflink] fast-path status=done"),
            "{extra:?} should still run Fast-Path"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "{extra:?} must emit empty stdout"
        );
    }

    let env_silent = hook_cmd(proj.path(), true)
        .env("npm_config_loglevel", "silent")
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(env_silent.status.success());
    assert!(stderr_str(&env_silent).contains("[npm-reflink] fast-path status=done"));
    assert_eq!(String::from_utf8_lossy(&env_silent.stdout), "");

    // 2. `--quiet` on non-TTY prints normal summary line without `(npm-reflink)`.
    let quiet_out = hook_cmd(proj.path(), true)
        .args(["ci", "--no-audit", "--no-fund", "--quiet"])
        .output()
        .unwrap();
    assert!(quiet_out.status.success());
    assert!(stderr_str(&quiet_out).contains("[npm-reflink] fast-path status=done"));
    let quiet_stdout = String::from_utf8_lossy(&quiet_out.stdout);
    assert!(
        quiet_stdout.starts_with("\nadded 3 packages in "),
        "unexpected --quiet stdout: {quiet_stdout:?}"
    );
    assert!(!quiet_stdout.contains("(npm-reflink)"));

    // 3. `--json` and `npm_config_json=true` fall back to vanilla npm JSON output.
    for (args, env_json) in [
        (vec!["ci", "--no-audit", "--no-fund", "--json"], false),
        (vec!["ci", "--no-audit", "--no-fund"], true),
    ] {
        let mut cmd = hook_cmd(proj.path(), false);
        if env_json {
            cmd.env("npm_config_json", "true");
        }
        let out = cmd.args(&args).output().unwrap();
        assert!(
            out.status.success(),
            "json mode ({args:?}, env={env_json}) failed: {}",
            stderr_str(&out)
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "expected valid npm JSON output ({e}): {:?}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(parsed["added"], 3);
    }

    // 4. On a TTY, npm-reflink's install UI replaces npm's summary line: the full form by
    //    default and with `--quiet` (npm still prints its summary then), one line with
    //    `--silent` / `--loglevel=silent`, and no color under `NO_COLOR`.
    #[cfg(unix)]
    {
        let tty_cmd = |extra: &[&str], no_color: bool| {
            let mut c = hook_cmd(proj.path(), false);
            c.args(["ci", "--no-audit", "--no-fund"]).args(extra);
            c.env_remove("NO_COLOR")
                .env_remove("FORCE_COLOR")
                .env_remove("npm_config_color")
                .env_remove("NPM_CONFIG_COLOR")
                .env("TERM", "xterm-256color");
            if no_color {
                c.env("NO_COLOR", "1");
            }
            c
        };
        let strip_ansi = |text: &str| {
            let mut out = String::new();
            let mut chars = text.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch == '\u{1b}' && chars.peek() == Some(&'[') {
                    for next in chars.by_ref() {
                        if next.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else if ch != '\r' {
                    out.push(ch);
                }
            }
            out
        };
        if let Some(tty_out) = run_in_pty(&tty_cmd(&[], false)) {
            assert!(tty_out.status.success());
            let raw = String::from_utf8_lossy(&tty_out.stdout);
            let text = strip_ansi(&raw);
            for expected in [
                "⣤⣶⣿⣿⣶⣆",
                "npm-reflink v",
                " · fast path",
                "3 packages installed [",
                "· 3 from store · 0 downloaded",
            ] {
                assert!(
                    text.contains(expected),
                    "TTY UI lacks {expected:?}: {text:?}"
                );
            }
            assert!(
                text.lines().any(|l| l.starts_with("+ ") && l.contains('@')),
                "TTY UI lists direct dependencies: {text:?}"
            );
            assert!(
                !text.contains("added 3 packages"),
                "the UI replaces npm's summary line: {text:?}"
            );
            assert!(
                raw.contains("\u{1b}[38;5;132m"),
                "the mark is plum: {raw:?}"
            );

            let quiet = run_in_pty(&tty_cmd(&["--quiet"], false)).unwrap();
            assert!(quiet.status.success());
            let quiet_text = strip_ansi(&String::from_utf8_lossy(&quiet.stdout));
            assert!(
                quiet_text.contains("npm-reflink v") && quiet_text.contains("3 packages installed"),
                "TTY --quiet keeps the full UI: {quiet_text:?}"
            );

            let no_color = run_in_pty(&tty_cmd(&[], true)).unwrap();
            assert!(no_color.status.success());
            let no_color_raw = String::from_utf8_lossy(&no_color.stdout);
            assert!(
                no_color_raw.contains("npm-reflink v") && !no_color_raw.contains("\u{1b}["),
                "NO_COLOR turns color off: {no_color_raw:?}"
            );

            for silent_flag in ["--silent", "--loglevel=silent"] {
                let tty_silent = run_in_pty(&tty_cmd(&[silent_flag], false)).unwrap();
                assert!(tty_silent.status.success());
                let silent_text = strip_ansi(&String::from_utf8_lossy(&tty_silent.stdout));
                let lines: Vec<&str> = silent_text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                assert_eq!(lines.len(), 1, "TTY {silent_flag}: {silent_text:?}");
                assert!(
                    lines[0].starts_with("npm-reflink: 3 packages installed ["),
                    "TTY {silent_flag} shows the one-line form: {silent_text:?}"
                );
            }
        }
    }
}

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

    // Path-bearing env vars point to each run's respective project root.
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

    // With `--ignore-scripts`, Fast-Path accelerates even when root `preinstall` is declared.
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

/// On npm releases whose private lifecycle API differs (npm 10.0.0 ships
/// `lib/utils/exit-handler.js`, not `lib/cli/exit-handler.js`), a project with enabled root or
/// dependency lifecycle scripts must fall back before the Fast-Path mutates `node_modules`, and
/// vanilla npm must run the scripts. With effective `ignore-scripts` the Fast-Path still runs.
/// Simulated by copying the active npm and renaming `lib/cli/exit-handler.js` (npm's own
/// `lib/cli/entry.js` is patched to the new name so the copy still runs).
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

    // An npm that already lacks the API (such as npm 10.0.0) is used as is.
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

    // Root lifecycle script.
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

    // 1. Scripts enabled: Rust falls back before materialization and vanilla npm runs them.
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

    // 2. Effective `ignore-scripts`: no lifecycle API is needed, so the Fast-Path takes over.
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

    // 3. An approved dependency script without the lifecycle API falls back before
    //    materializing, and vanilla npm runs it.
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

/// The Script Policy (npm 11.16+/12) decides which dependency scripts run; on older npm
/// `allowScripts` is ignored. Each case runs vanilla npm and the hook on twin projects and
/// compares exit codes, script effects and the policy warnings, including `--strict-allow-scripts`,
/// which falls back before `node_modules` changes when a script is unreviewed.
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

    // (label, applies, allowScripts, extra .npmrc, extra args, expected effects or `None` for a
    // strict fallback that must fail before materializing)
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

#[test]
fn hook_failing_optional_dep_removes_dep_and_required_failure_exits_nonzero() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_failing_optional_dep_removes_dep_and_required_failure_exits_nonzero",
    ) {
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

    // Part A: Failing optional dep (with a `.bin` executable and an exclusively-optional child dep)
    // alongside a required dep. Both vanilla npm and Fast-Path must exit 0, keep `good-dep`, and
    // delete `optional-bad`, `optional-child`, `.bin/opt-tool`, and their Hidden Lockfile entries.
    let (good_tgz, good_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"good-dep","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('ok.txt','good')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'good';\n", 0o644),
    ]);
    let (opt_bad_tgz, opt_bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"optional-bad","version":"1.0.0","license":"MIT","bin":{"opt-tool":"cli.js"},"dependencies":{"optional-child":"^1.0.0"},"scripts":{"install":"node -e \"process.exit(1)\"","postinstall":"node -e \"require('node:fs').writeFileSync('should-not-run.txt','bad')\""}}"#,
            0o644,
        ),
        ("cli.js", b"#!/usr/bin/env node\nconsole.log('opt');\n", 0o755),
    ]);
    let (opt_child_tgz, opt_child_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"optional-child","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'child';\n", 0o644),
    ]);
    let (req_bad_tgz, req_bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"required-bad","version":"1.0.0","license":"MIT","scripts":{"install":"node -e \"process.exit(37)\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'bad';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &good_int, &good_tgz);
    write_cacache_blob(cache.path(), &opt_bad_int, &opt_bad_tgz);
    write_cacache_blob(cache.path(), &opt_child_int, &opt_child_tgz);
    write_cacache_blob(cache.path(), &req_bad_int, &req_bad_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/good-dep/-/good-dep-1.0.0.tgz".to_owned(), good_tgz);
    routes.insert(
        "/optional-bad/-/optional-bad-1.0.0.tgz".to_owned(),
        opt_bad_tgz,
    );
    routes.insert(
        "/optional-child/-/optional-child-1.0.0.tgz".to_owned(),
        opt_child_tgz,
    );
    routes.insert(
        "/required-bad/-/required-bad-1.0.0.tgz".to_owned(),
        req_bad_tgz,
    );
    let reg = LocalTarballRegistry::start(routes);

    let setup_opt_proj = |dir: &Path| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        // Tabs and CRLF, which npm renders the Hidden Lockfile with, and which the prune step
        // after the optional failure must keep.
        let package_json = npm_json_text(
            &serde_json::json!({
                "name": "opt-fail-fixture",
                "version": "1.0.0",
                "dependencies": { "good-dep": "^1.0.0" },
                "optionalDependencies": { "optional-bad": "^1.0.0" },
                "allowScripts": { "good-dep": true, "optional-bad": true }
            }),
            "\t",
            "\r\n",
        );
        fs::write(dir.join("package.json"), package_json).unwrap();
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "opt-fail-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "opt-fail-fixture",
                        "version": "1.0.0",
                        "dependencies": { "good-dep": "^1.0.0" },
                        "optionalDependencies": { "optional-bad": "^1.0.0" }
                    },
                    "node_modules/good-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/good-dep/-/good-dep-1.0.0.tgz"),
                        "integrity": good_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/optional-bad": {
                        "version": "1.0.0",
                        "resolved": reg.url("/optional-bad/-/optional-bad-1.0.0.tgz"),
                        "integrity": opt_bad_int.to_sri(),
                        "hasInstallScript": true,
                        "optional": true,
                        "license": "MIT",
                        "bin": { "opt-tool": "cli.js" },
                        "dependencies": { "optional-child": "^1.0.0" }
                    },
                    "node_modules/optional-child": {
                        "version": "1.0.0",
                        "resolved": reg.url("/optional-child/-/optional-child-1.0.0.tgz"),
                        "integrity": opt_child_int.to_sri(),
                        "optional": true,
                        "license": "MIT"
                    }
                }
            }),
        );
    };

    {
        let hidden_head = "{\r\n\t\"name\": \"opt-fail-fixture\",";
        let v_opt = TempDir::new().unwrap();
        let h_opt = TempDir::new().unwrap();
        setup_opt_proj(v_opt.path());
        setup_opt_proj(h_opt.path());

        let v_out = isolated_npm_cmd(v_opt.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            v_out.status.success(),
            "vanilla optional failure should exit 0: {}",
            stderr_str(&v_out)
        );

        let h_out = hook_cmd(h_opt.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            h_out.status.success(),
            "hooked optional failure must exit 0: {}",
            stderr_str(&h_out)
        );
        assert!(
            stderr_str(&h_out).contains("[npm-reflink] fast-path status=done"),
            "expected Fast-Path done: {}",
            stderr_str(&h_out)
        );
        assert_eq!(
            fs::read_to_string(h_opt.path().join("node_modules/good-dep/ok.txt")).unwrap(),
            "good"
        );
        assert!(!h_opt.path().join("node_modules/optional-bad").exists());
        assert!(!h_opt.path().join("node_modules/optional-child").exists());
        assert!(!h_opt.path().join("node_modules/.bin/opt-tool").exists());

        // Exact tree parity (including `.package-lock.json` keys) with vanilla npm!
        let v_tree = snapshot_tree(&v_opt.path().join("node_modules"));
        let h_tree = snapshot_tree(&h_opt.path().join("node_modules"));
        assert_trees_match_npm(&v_tree, &h_tree, npm_major < 11);
        let h_hidden =
            fs::read_to_string(h_opt.path().join("node_modules/.package-lock.json")).unwrap();
        assert!(h_hidden.starts_with(hidden_head), "{h_hidden:?}");
        assert_eq!(
            h_hidden,
            fs::read_to_string(v_opt.path().join("node_modules/.package-lock.json")).unwrap(),
            "Hidden Lockfile bytes differ after the optional failure"
        );
    }

    // Part B: Failing required dep exits non-zero with exact exit code and no summary line.
    let v_req = TempDir::new().unwrap();
    let h_req = TempDir::new().unwrap();
    for dir in [v_req.path(), h_req.path()] {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "req-fail-fixture",
                "version": "1.0.0",
                "dependencies": { "required-bad": "^1.0.0" },
                "allowScripts": { "required-bad": true }
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "req-fail-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "req-fail-fixture",
                        "version": "1.0.0",
                        "dependencies": { "required-bad": "^1.0.0" }
                    },
                    "node_modules/required-bad": {
                        "version": "1.0.0",
                        "resolved": reg.url("/required-bad/-/required-bad-1.0.0.tgz"),
                        "integrity": req_bad_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    }
                }
            }),
        );
    }

    let v_req_out = isolated_npm_cmd(v_req.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_req_out = hook_cmd(h_req.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_eq!(v_req_out.status.code(), Some(37));
    assert_eq!(h_req_out.status.code(), Some(37));
    assert!(
        stderr_str(&h_req_out).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done before the failing script: {}",
        stderr_str(&h_req_out)
    );
    assert!(
        !String::from_utf8_lossy(&h_req_out.stdout).contains("added "),
        "failing required dep must not print summary line"
    );

    // npm runs dependency builds inside reify's rollback sequence, so a failed build leaves no
    // Hidden Lockfile behind and a retry runs the script again. The hooked project must end in
    // the same state as vanilla npm, and a retried bare `npm install` must fail the same way.
    let assert_same_state = |step: &str| {
        let v_nm = v_req.path().join("node_modules");
        let h_nm = h_req.path().join("node_modules");
        assert_eq!(
            v_nm.exists(),
            h_nm.exists(),
            "{step}: node_modules existence differs from vanilla npm"
        );
        assert!(
            !h_nm.join(".package-lock.json").exists(),
            "{step}: a failed build must not leave a Hidden Lockfile"
        );
        if v_nm.exists() {
            assert_eq!(
                snapshot_tree(&v_nm),
                snapshot_tree(&h_nm),
                "{step}: node_modules differs from vanilla npm"
            );
        }
    };
    assert_same_state("after failed ci");

    // Plant a user dot-entry, which `install` preserves across its rollback.
    for dir in [v_req.path(), h_req.path()] {
        fs::create_dir_all(dir.join("node_modules/.cache")).unwrap();
        fs::write(dir.join("node_modules/.cache/keep"), "x").unwrap();
    }
    let v_retry = isolated_npm_cmd(v_req.path(), scratch.path(), cache.path())
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_retry = hook_cmd(h_req.path())
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_eq!(v_retry.status.code(), Some(37));
    assert_eq!(
        h_retry.status.code(),
        Some(37),
        "hooked retry must rerun the failing script like vanilla npm: {}",
        stderr_str(&h_retry)
    );
    assert!(
        !stderr_str(&h_retry).contains("status=noop"),
        "a retry after a failed build must not be a no-op: {}",
        stderr_str(&h_retry)
    );
    assert_same_state("after failed install retry");
    assert_eq!(
        fs::read_to_string(h_req.path().join("node_modules/.cache/keep")).unwrap(),
        "x",
        "install rollback must keep user dot-entries"
    );
}

/// A bin whose target is generated by a dependency's `preinstall` (or a workspace's `prepare`)
/// does not exist when the tree is first materialized. npm links bins after the `preinstall`
/// phase (and after workspace `prepare`) with `top: false`, so later lifecycle phases can run it.
/// The Fast-Path must link them at the same points.
#[test]
#[cfg(unix)]
fn hook_links_bins_generated_by_dep_preinstall_and_workspace_prepare() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_links_bins_generated_by_dep_preinstall_and_workspace_prepare",
    ) {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let gen_pkg = serde_json::json!({
        "name": "gen-bin",
        "version": "1.0.0",
        "license": "MIT",
        "bin": { "gen-tool": "gen.js" },
        "scripts": {
            "preinstall": "node make.js",
            "postinstall": "gen-tool > used.txt"
        }
    });
    let (gen_tgz, gen_int) = build_tgz(&[
        (
            "package.json",
            serde_json::to_string(&gen_pkg).unwrap().as_bytes(),
            0o644,
        ),
        (
            "make.js",
            b"require('node:fs').writeFileSync('gen.js', \"#!/usr/bin/env node\\nconsole.log('gen')\\n\");\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache.path(), &gen_int, &gen_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/gen-bin/-/gen-bin-1.0.0.tgz".to_owned(), gen_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let setup = |dir: &Path| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        fs::create_dir_all(dir.join("packages/ws")).unwrap();
        write_json_file(
            &dir.join("packages/ws/package.json"),
            &serde_json::json!({
                "name": "ws",
                "version": "1.0.0",
                "bin": { "ws-tool": "ws.js" },
                "scripts": { "prepare": "node make.js" }
            }),
        );
        fs::write(
            dir.join("packages/ws/make.js"),
            "require('node:fs').writeFileSync('ws.js', \"#!/usr/bin/env node\\nconsole.log('ws')\\n\");\n",
        )
        .unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "gen-bin-fixture",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "gen-bin": "^1.0.0" },
                "allowScripts": { "gen-bin": true },
                "scripts": { "postinstall": "gen-tool > root-gen.txt && ws-tool > root-ws.txt" }
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "gen-bin-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "gen-bin-fixture",
                        "version": "1.0.0",
                        "workspaces": ["packages/*"],
                        "dependencies": { "gen-bin": "^1.0.0" }
                    },
                    "node_modules/gen-bin": {
                        "version": "1.0.0",
                        "resolved": reg.url("/gen-bin/-/gen-bin-1.0.0.tgz"),
                        "integrity": gen_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT",
                        "bin": { "gen-tool": "gen.js" }
                    },
                    "node_modules/ws": { "resolved": "packages/ws", "link": true },
                    "packages/ws": {
                        "name": "ws",
                        "version": "1.0.0",
                        "bin": { "ws-tool": "ws.js" }
                    }
                }
            }),
        );
    };

    let v_proj = TempDir::new().unwrap();
    let h_proj = TempDir::new().unwrap();
    setup(v_proj.path());
    setup(h_proj.path());

    let v_out = isolated_npm_cmd(v_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        v_out.status.success(),
        "vanilla npm ci failed: {}",
        stderr_str(&v_out)
    );
    let h_out = hooked_npm_cmd(
        h_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let h_stderr = stderr_str(&h_out);
    assert!(h_out.status.success(), "hooked npm ci failed: {h_stderr}");
    assert!(
        h_stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {h_stderr}"
    );

    for rel in [
        "node_modules/gen-bin/used.txt",
        "root-gen.txt",
        "root-ws.txt",
    ] {
        assert_eq!(
            fs::read_to_string(h_proj.path().join(rel)).ok(),
            fs::read_to_string(v_proj.path().join(rel)).ok(),
            "{rel} differs from vanilla npm"
        );
    }
    assert_eq!(
        fs::read_to_string(h_proj.path().join("root-ws.txt")).unwrap(),
        "ws\n"
    );
    for bin in ["gen-tool", "ws-tool"] {
        let rel = format!("node_modules/.bin/{bin}");
        assert_eq!(
            fs::read_link(h_proj.path().join(&rel)).ok(),
            fs::read_link(v_proj.path().join(&rel)).ok(),
            "{rel} link differs from vanilla npm"
        );
    }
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

    // `dep_a` vs `dep-b` tests `en_locale_cmp` (`_` sorts before `-` in `en` collation!),
    // `nested-c` tests depth-1 before depth-2 ordering, `gyp-dep` tests implicit `binding.gyp`
    // (invoking `node-gyp` from `node_modules/.bin` provided by `fake-husky`), `fake-husky` tests
    // `.bin` availability during root `prepare`, and `@demo/ws-a` tests workspace link
    // `preinstall`/`prepare`/`install`/`postinstall` running after regular deps.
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
                    "postinstall": log_cmd("ws-a")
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

    // 1. Run with `--foreground-scripts` (guarantees sequential execution in vanilla npm too so
    //    we can assert exact line-by-line ordering parity AND foreground stdout streaming!).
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
            "root:install\n",
            "root:postinstall\n",
            "root:prepare:husky\n",
        )
    );

    // Husky-style root `prepare` and implicit `binding.gyp` artifacts match vanilla npm.
    assert_eq!(
        fs::read_to_string(h_proj.path().join(".husky-installed")).unwrap(),
        fs::read_to_string(v_proj.path().join(".husky-installed")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(h_proj.path().join("node_modules/gyp-dep/gyp-built.txt")).unwrap(),
        "rebuilt"
    );

    // `--foreground-scripts` streams dep stdout to terminal.
    assert!(
        String::from_utf8_lossy(&h_out.stdout).contains("FG_MARKER:dep_a"),
        "expected dep stdout streamed with --foreground-scripts"
    );
    assert!(
        String::from_utf8_lossy(&v_out.stdout).contains("FG_MARKER:dep_a"),
        "expected vanilla dep stdout streamed with --foreground-scripts"
    );

    // 2. Without `--foreground-scripts`, dep stdout is piped (suppressed) while root stdout prints.
    fs::write(&h_log, "").unwrap();
    let h_bg_out = hook_cmd(h_proj.path(), false)
        .env("ORDER_LOG", &h_log)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(h_bg_out.status.success());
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

/// A failed install must roll back only its own publication. Here the first install's required
/// dependency script blocks until a second `npm ci --ignore-scripts` has published a new tree on
/// the Fast-Path, then fails. The second install's tree and Hidden Lockfile must survive.
#[test]
#[cfg(unix)]
fn hook_failed_build_rollback_spares_overlapping_install() {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_failed_build_rollback_spares_overlapping_install") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let gate = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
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

    let (bad_tgz, bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"gated-bad","version":"1.0.0","license":"MIT","scripts":{"install":"node gate.js"}}"#,
            0o644,
        ),
        (
            "gate.js",
            b"const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = process.env.NPM_REFLINK_TEST_GATE;\nif (dir) {\n  fs.writeFileSync(path.join(dir, 'started'), '');\n  const end = Date.now() + 60000;\n  while (!fs.existsSync(path.join(dir, 'release')) && Date.now() < end) {\n    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);\n  }\n}\nprocess.exit(37);\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache.path(), &bad_int, &bad_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/gated-bad/-/gated-bad-1.0.0.tgz".to_owned(), bad_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let dir = proj.path();
    fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
    write_json_file(
        &dir.join("package.json"),
        &serde_json::json!({
            "name": "overlap-fixture",
            "version": "1.0.0",
            "dependencies": { "gated-bad": "^1.0.0" },
            "allowScripts": { "gated-bad": true }
        }),
    );
    write_json_file(
        &dir.join("package-lock.json"),
        &serde_json::json!({
            "name": "overlap-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "overlap-fixture",
                    "version": "1.0.0",
                    "dependencies": { "gated-bad": "^1.0.0" }
                },
                "node_modules/gated-bad": {
                    "version": "1.0.0",
                    "resolved": reg.url("/gated-bad/-/gated-bad-1.0.0.tgz"),
                    "integrity": bad_int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }),
    );

    // 1. First install publishes, then blocks inside the required dependency script.
    let mut first = hook_cmd(dir);
    first
        .env("NPM_REFLINK_TEST_GATE", gate.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let first = first.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !gate.path().join("started").exists() {
        assert!(
            Instant::now() < deadline,
            "first install never reached its script"
        );
        thread::sleep(Duration::from_millis(25));
    }

    // 2. A second install publishes a new tree on the Fast-Path while the first is blocked.
    let second = hook_cmd(dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let second_stderr = stderr_str(&second);
    assert!(
        second.status.success(),
        "second install failed: {second_stderr}"
    );
    assert!(
        second_stderr.contains("[npm-reflink] fast-path status=done"),
        "expected the second install on the Fast-Path: {second_stderr}"
    );
    let hidden = dir.join("node_modules/.package-lock.json");
    let second_hidden = fs::read_to_string(&hidden).unwrap();

    // 3. Release the first install's script, which now fails.
    fs::write(gate.path().join("release"), "").unwrap();
    let first = first.wait_with_output().unwrap();
    let first_stderr = stderr_str(&first);
    assert_eq!(
        first.status.code(),
        Some(37),
        "first install: {first_stderr}"
    );
    assert!(
        first_stderr.contains("\"reason\":\"superseded\""),
        "rollback must detect the newer publication: {first_stderr}"
    );

    assert!(
        dir.join("node_modules/gated-bad/gate.js").is_file(),
        "the second install's tree must survive the first install's rollback"
    );
    assert_eq!(
        fs::read_to_string(&hidden).ok().as_deref(),
        Some(second_hidden.as_str()),
        "the second install's Hidden Lockfile must survive the first install's rollback"
    );
}

/// A Fast-Path Install prints the `npm warn deprecated` lines vanilla `npm ci` prints, from the
/// lockfile's `deprecated` fields: written by the hook when npm doesn't load, through npm's log
/// when it loads to run dependency scripts, none below `warn`, and under the install UI's summary
/// on a terminal. npm prints them as extractions finish, so only the set is compared.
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
            pkg("old-api", r#","dependencies":{"old-nested":"^1.0.0"}"#),
            Some("Use new-api instead"),
        ),
        (
            "old-nested",
            pkg("old-nested", ""),
            // npm escapes control characters (and, from npm 11, redacts credentials) in what
            // it prints; the hook must print the same.
            Some(
                "old-nested is no longer maintained, see https://user:secret@example.com/x \u{1b}[2J",
            ),
        ),
        ("fine", pkg("fine", ""), None),
        (
            "builder",
            pkg("builder", r#","scripts":{"install":"node -e 0"}"#),
            None,
        ),
    ];
    let mut routes = BTreeMap::new();
    for (name, (tgz, int), _) in &packages {
        write_cacache_blob(cache.path(), int, tgz);
        routes.insert(format!("/{name}/-/{name}-1.0.0.tgz"), tgz.clone());
    }
    let reg = LocalTarballRegistry::start(routes);

    // `with_scripts` adds `builder`, whose install script makes the hook load npm.
    let project = |with_scripts: bool| {
        let dir = TempDir::new().unwrap();
        let mut deps = serde_json::json!({ "old-api": "^1.0.0", "fine": "^1.0.0" });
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
                entry["dependencies"] = serde_json::json!({ "old-nested": "^1.0.0" });
            }
            if *name == "builder" {
                entry["hasInstallScript"] = serde_json::json!(true);
            }
            if let Some(message) = deprecated {
                entry["deprecated"] = serde_json::json!(message);
            }
            entries.insert(format!("node_modules/{name}"), entry);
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
    let deprecated_lines = |stderr: &[u8]| {
        let mut lines: Vec<String> = String::from_utf8_lossy(stderr)
            .lines()
            .filter(|l| l.starts_with("npm warn deprecated "))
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
        let expected = deprecated_lines(&vanilla.stderr);
        assert_eq!(
            expected.len(),
            2,
            "vanilla npm (scripts: {with_scripts}): {expected:?}"
        );
        assert_eq!(
            expected[0],
            "npm warn deprecated old-api@1.0.0: Use new-api instead"
        );
        assert!(
            expected[1].starts_with("npm warn deprecated old-nested@1.0.0: old-nested is no longer maintained, see https://user:")
                && expected[1].ends_with(" ^[[2J"),
            "vanilla npm escapes the control sequence: {:?}",
            expected[1]
        );
        // The same warnings as the install UI lists them.
        let ui_lines: Vec<String> = expected
            .iter()
            .map(|line| line.replacen("npm warn deprecated ", "warn: deprecated ", 1))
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
            deprecated_lines(&hooked.stderr),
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
            deprecated_lines(&quiet.stderr).is_empty(),
            "--loglevel=error hides warnings (scripts: {with_scripts}): {}",
            stderr_str(&quiet)
        );

        // On a TTY the install UI lists them under its summary instead.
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

/// Ctrl-C while a Fast-Path Install runs a required dependency script must roll the published
/// tree back, as npm's reify does: the install ends at once, and the next install runs the
/// script again instead of trusting a Hidden Lockfile whose builds never finished.
#[test]
#[cfg(unix)]
fn hook_ctrl_c_during_dependency_script_rolls_back() {
    use std::{
        os::unix::process::{CommandExt, ExitStatusExt},
        thread,
        time::{Duration, Instant},
    };

    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api("hook_ctrl_c_during_dependency_script_rolls_back") {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let gate = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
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

    // The script records that it started, then waits for `release`, up to a minute.
    let (tgz, int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"slow-build","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node build.js"}}"#,
            0o644,
        ),
        (
            "build.js",
            b"const fs = require('node:fs');\nconst path = require('node:path');\nconst dir = process.env.NPM_REFLINK_TEST_GATE;\nfs.appendFileSync(path.join(dir, 'started'), 'x');\nconst end = Date.now() + 60000;\nwhile (!fs.existsSync(path.join(dir, 'release')) && Date.now() < end) {\n  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);\n}\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache.path(), &int, &tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/slow-build/-/slow-build-1.0.0.tgz".to_owned(), tgz);
    let reg = LocalTarballRegistry::start(routes);

    let dir = proj.path();
    fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
    write_json_file(
        &dir.join("package.json"),
        &serde_json::json!({
            "name": "ctrl-c-fixture",
            "version": "1.0.0",
            "dependencies": { "slow-build": "^1.0.0" },
            "allowScripts": { "slow-build": true }
        }),
    );
    write_json_file(
        &dir.join("package-lock.json"),
        &serde_json::json!({
            "name": "ctrl-c-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ctrl-c-fixture",
                    "version": "1.0.0",
                    "dependencies": { "slow-build": "^1.0.0" }
                },
                "node_modules/slow-build": {
                    "version": "1.0.0",
                    "resolved": reg.url("/slow-build/-/slow-build-1.0.0.tgz"),
                    "integrity": int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }),
    );
    let started = gate.path().join("started");
    let hidden = dir.join("node_modules/.package-lock.json");

    // 1. Interrupt the install while the script runs, the way a terminal does: SIGINT to the
    //    whole foreground process group. The Build Cache is off so the script always runs.
    let mut first = hook_cmd(dir);
    first
        .env("NPM_REFLINK_TEST_GATE", gate.path())
        .env("NPM_REFLINK_BUILD_CACHE", "0")
        .args(["ci", "--no-audit", "--no-fund"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let first = first.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "the install never reached its script"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        hidden.is_file(),
        "the Fast-Path published before the script"
    );
    let killed = Command::new("kill")
        .args(["-INT", "--", &format!("-{}", first.id())])
        .status()
        .unwrap();
    assert!(killed.success());
    let interrupted_at = Instant::now();
    let first = first.wait_with_output().unwrap();
    let first_stderr = stderr_str(&first);
    assert!(
        interrupted_at.elapsed() < Duration::from_secs(5),
        "the install took {:?} to stop: {first_stderr}",
        interrupted_at.elapsed()
    );
    assert!(
        first.status.signal() == Some(2) || first.status.code() == Some(130),
        "expected an exit by SIGINT, got {:?}: {first_stderr}",
        first.status
    );
    assert!(
        first_stderr.contains("interrupted by SIGINT: rolling back the published tree"),
        "{first_stderr}"
    );
    assert!(
        !hidden.exists(),
        "an interrupted build must not leave a Hidden Lockfile: {first_stderr}"
    );

    // 2. The next install runs the script again rather than reporting `up to date`.
    fs::remove_file(&started).unwrap();
    fs::write(gate.path().join("release"), "").unwrap();
    let second = hook_cmd(dir)
        .env("NPM_REFLINK_TEST_GATE", gate.path())
        .env("NPM_REFLINK_BUILD_CACHE", "0")
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let second_stderr = stderr_str(&second);
    assert!(second.status.success(), "{second_stderr}");
    assert!(
        started.exists(),
        "the next install must run the interrupted script again: {second_stderr}"
    );
    assert!(hidden.is_file(), "{second_stderr}");
}

/// Ctrl-C while npm's own reify downloads must not wait for the downloads to finish: the hook
/// undoes the reify at once, leaving the tree as it was, and the next install completes it. An
/// interrupted `npm ci` reports that npm had already emptied the tree.
#[test]
#[cfg(unix)]
fn hook_ctrl_c_during_npm_reify_downloads_restores_the_tree() {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let pkg = |name: &str, version: &str| {
        build_tgz(&[
            (
                "package.json",
                format!(r#"{{"name":"{name}","version":"{version}","license":"MIT"}}"#).as_bytes(),
                0o644,
            ),
            ("index.js", b"module.exports = 1;\n", 0o644),
        ])
    };
    // `keep` stays, `changer` goes from 1.0.0 to 2.0.0, `gone` is removed, `added` and
    // `@scope/extra` are new.
    let old = [("keep", "1.0.0"), ("changer", "1.0.0"), ("gone", "1.0.0")];
    let new = [
        ("keep", "1.0.0"),
        ("changer", "2.0.0"),
        ("added", "1.0.0"),
        ("@scope/extra", "1.0.0"),
    ];
    let route = |name: &str, version: &str| {
        let base = name.rsplit('/').next().unwrap_or(name);
        format!("/{name}/-/{base}-{version}.tgz")
    };
    let mut tarballs = BTreeMap::new();
    for (name, version) in old.iter().chain(new.iter()) {
        tarballs
            .entry(route(name, version))
            .or_insert_with(|| pkg(name, version));
    }
    // Only the old tree's tarballs are cached: the new ones come from the registry, which holds
    // them back until `release`.
    for (name, version) in old {
        let (tgz, int) = &tarballs[&route(name, version)];
        write_cacache_blob(cache.path(), int, tgz);
    }
    // A registry that holds the new tarballs until `release`, and sets `requested` when npm asks
    // for one.
    let held_registry = |requested: &Arc<AtomicBool>, release: &Arc<AtomicBool>| {
        let routes: BTreeMap<String, Vec<u8>> = tarballs
            .iter()
            .map(|(route, (tgz, _))| (route.clone(), tgz.clone()))
            .collect();
        let held: Vec<String> = [
            "/changer/-/changer-2.0.0.tgz",
            "/added/-/added-1.0.0.tgz",
            "/@scope/extra/-/extra-1.0.0.tgz",
        ]
        .map(str::to_owned)
        .to_vec();
        let (requested, release) = (Arc::clone(requested), Arc::clone(release));
        LocalTarballRegistry::serve(move |_| {
            move |path: &str, _head: &str| {
                if held.iter().any(|h| h == path) {
                    requested.store(true, Ordering::SeqCst);
                    let end = Instant::now() + Duration::from_secs(60);
                    while !release.load(Ordering::SeqCst) && Instant::now() < end {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                routes.get(path).map(|body| RegistryReply {
                    headers: Vec::new(),
                    body: body.clone(),
                })
            }
        })
    };

    let dir = proj.path();
    let requested = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let reg = held_registry(&requested, &release);

    let write_project = |reg: &LocalTarballRegistry, deps: &[(&str, &str)]| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        let ranges: serde_json::Map<String, serde_json::Value> = deps
            .iter()
            .map(|(name, version)| ((*name).to_owned(), format!("^{version}").into()))
            .collect();
        let mut packages = serde_json::Map::new();
        packages.insert(
            String::new(),
            serde_json::json!({ "name": "reify-ctrl-c", "version": "1.0.0", "dependencies": ranges }),
        );
        for (name, version) in deps {
            let route = route(name, version);
            packages.insert(
                format!("node_modules/{name}"),
                serde_json::json!({
                    "version": version,
                    "resolved": reg.url(&route),
                    "integrity": tarballs[&route].1.to_sri(),
                    "license": "MIT"
                }),
            );
        }
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "dependencies": ranges
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages
            }),
        );
    };
    let npm = || {
        let mut c = hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        c.args(["--no-audit", "--no-fund"]);
        // Ctrl-C must land in reify's downloads. Resolution Prefetch would request the tarballs
        // while Arborist still resolves, so the first request would press it too early.
        c.env("NPM_REFLINK_RESOLVE_PREFETCH", "0");
        c
    };
    let nm = dir.join("node_modules");
    let version_of = |name: &str| {
        fs::read_to_string(nm.join(name).join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
    };

    // 1. The old tree.
    write_project(&reg, &old);
    let base = npm().arg("ci").output().unwrap();
    assert!(base.status.success(), "{}", stderr_str(&base));
    assert_eq!(version_of("changer").as_deref(), Some("1.0.0"));

    // 2. `npm install` of the new tree falls back to npm (`existing-tree`), which retires
    //    `changer` and `gone`, moves the `@scope` link out of the way of `@scope/extra`, and then
    //    waits on the registry. Press Ctrl-C there, on a terminal.
    write_project(&reg, &new);
    let scope_target = TempDir::new().unwrap();
    std::os::unix::fs::symlink(scope_target.path(), nm.join("@scope")).unwrap();
    let trigger = scratch.path().join("press-ctrl-c");
    let mut first = npm();
    first.arg("install");
    let Some(first) = spawn_in_pty(&first, Some(&trigger), None) else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !requested.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "npm never requested the new tarballs"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(&trigger, "").unwrap();
    let interrupted_at = Instant::now();
    let first = first.wait_with_output().unwrap();
    let stopped_after = interrupted_at.elapsed();
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(
        stopped_after < Duration::from_secs(2),
        "the install took {stopped_after:?} to stop: {first_out}"
    );
    // `254` is how the pty helper reports an exit by SIGINT.
    assert!(
        matches!(first.status.code(), Some(254 | 130)),
        "expected an exit by SIGINT, got {:?}: {first_out}",
        first.status
    );
    for line in [
        "fallback: status=fallback reason=existing-tree",
        "interrupted by SIGINT: reify undone",
        " interrupted after ",
        " · node_modules left as it was before this install",
    ] {
        assert!(first_out.contains(line), "lacks {line:?}: {first_out}");
    }
    let first_stderr = first_out;

    // The old tree is back, and the detached cleanup leaves nothing else in `node_modules`.
    assert_eq!(version_of("changer").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("gone").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("keep").as_deref(), Some("1.0.0"));
    assert!(!nm.join("added").exists(), "{first_stderr}");
    assert!(
        fs::symlink_metadata(nm.join("@scope"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the `@scope` link Arborist moved aside is back: {first_stderr}"
    );
    let leftovers = || {
        fs::read_dir(&nm)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.') && name != ".package-lock.json" && name != ".bin")
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !leftovers().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        leftovers().is_empty(),
        "left in node_modules: {:?}",
        leftovers()
    );

    // 3. `npm ci` on npm's path empties `node_modules` before Arborist runs, so after Ctrl-C the
    //    line says so instead of claiming the old tree survived. `--no-color` drops the red mark.
    //    It gets a registry of its own, so a request left over from step 2 can't press Ctrl-C
    //    early or queue its downloads.
    release.store(true, Ordering::SeqCst);
    let ci_requested = Arc::new(AtomicBool::new(false));
    let ci_release = Arc::new(AtomicBool::new(false));
    let ci_reg = held_registry(&ci_requested, &ci_release);
    write_project(&ci_reg, &new);
    let ci_trigger = scratch.path().join("press-ctrl-c-ci");
    let mut ci = npm();
    ci.env("NPM_REFLINK_FAST_PATH", "0")
        .args(["ci", "--no-color"]);
    let Some(ci) = spawn_in_pty(&ci, Some(&ci_trigger), None) else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ci_requested.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "npm ci never requested the new tarballs"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(&ci_trigger, "").unwrap();
    let ci_at = Instant::now();
    let ci = ci.wait_with_output().unwrap();
    let ci_stopped_after = ci_at.elapsed();
    let ci_out = String::from_utf8_lossy(&ci.stdout);
    assert!(
        ci_stopped_after < Duration::from_secs(2),
        "npm ci took {ci_stopped_after:?} to stop: {ci_out}"
    );
    assert!(
        matches!(ci.status.code(), Some(254 | 130)),
        "expected an exit by SIGINT, got {:?}: {ci_out}",
        ci.status
    );
    for line in [
        "interrupted by SIGINT: reify undone",
        "\u{1b}[2K✗ interrupted after ",
        " · npm ci had emptied node_modules; run npm ci again",
    ] {
        assert!(ci_out.contains(line), "lacks {line:?}: {ci_out}");
    }
    assert!(
        !ci_out.contains("\u{1b}[38;5;167m"),
        "red under --no-color: {ci_out}"
    );
    assert_eq!(version_of("keep"), None, "{ci_out}");
    assert_eq!(version_of("changer"), None, "{ci_out}");

    // 4. The next install completes the new tree.
    ci_release.store(true, Ordering::SeqCst);
    let second = npm().arg("install").output().unwrap();
    let second_stderr = stderr_str(&second);
    assert!(second.status.success(), "{second_stderr}");
    assert_eq!(version_of("changer").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("added").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("@scope/extra").as_deref(), Some("1.0.0"));
    assert!(!nm.join("gone").exists(), "{second_stderr}");
}

#[cfg(unix)]
#[cfg(test)]
fn npm_ci_under_umask(
    cwd: &Path,
    scratch: &Path,
    cache_dir: &Path,
    store_dir: Option<&Path>,
    hook_path: Option<&Path>,
    process_umask: &str,
    npm_umask: Option<&str>,
) -> Output {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "umask \"$1\" && shift && exec npm ci --no-audit --no-fund",
        "sh",
        process_umask,
    ])
    .current_dir(cwd)
    .env("npm_config_userconfig", scratch.join("empty.npmrc"))
    .env(
        "npm_config_globalconfig",
        scratch.join("empty-global.npmrc"),
    )
    .env("npm_config_cache", cache_dir)
    .env("npm_config_update_notifier", "false")
    .env("npm_config_audit", "false")
    .env("npm_config_fund", "false")
    .env_remove("NODE_ENV")
    .env_remove("NODE_OPTIONS")
    .env_remove("NPM_REFLINK")
    .env_remove("NPM_REFLINK_BIN")
    .env_remove("NPM_REFLINK_DIR")
    .env_remove("NPM_REFLINK_DEBUG")
    .env_remove("NPM_REFLINK_ACTIVE_DIRS")
    .env_remove("NPM_REFLINK_TIMEOUT_MS")
    .env_remove("NPM_REFLINK_WORKER_TIMEOUT_MS")
    .env_remove("npm_config_umask")
    .env_remove("npm_config_omit")
    .env_remove("npm_config_include")
    .env_remove("npm_config_production")
    .env_remove("npm_config_install_strategy")
    .env_remove("npm_config_loglevel")
    .env_remove("npm_config_silent")
    .env_remove("npm_config_quiet")
    .env_remove("npm_config_json");
    if let Some(mask) = npm_umask {
        cmd.env("npm_config_umask", mask);
    }
    if let (Some(store), Some(hook)) = (store_dir, hook_path) {
        cmd.env("NODE_OPTIONS", node_options_for_hook(hook))
            .env("NPM_REFLINK_DIR", store)
            .env("NPM_REFLINK_DEBUG", "1");
    }
    cmd.output().unwrap()
}

/// Fast-Path Install from writable Store Entries matches vanilla `npm ci` byte for byte (contents,
/// modes, `.bin` links, and Hidden Lockfile) under umasks `022`, `002` and `027`, and npm `umask`
/// config values, including the modes of `node_modules` and `.package-lock.json`.
#[cfg(unix)]
#[test]
fn hook_writable_entries_match_vanilla_npm_under_umasks_and_npm_umask() {
    use std::os::unix::fs::PermissionsExt as _;

    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (alpha_tgz, alpha_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha-pkg","version":"1.0.0","license":"MIT","bin":{"alpha-bin":"bin/cli.js"}}"#,
            0o644,
        ),
        ("lib/nested/index.js", b"module.exports = 'alpha';\n", 0o644),
        (
            "bin/cli.js",
            b"#!/usr/bin/env node\nconsole.log('alpha');\n",
            0o755,
        ),
        ("scripts/owner.sh", b"#!/bin/sh\necho owner\n", 0o744),
    ]);
    write_cacache_blob(cache.path(), &alpha_int, &alpha_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/alpha-pkg/-/alpha-pkg-1.0.0.tgz".to_owned(), alpha_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let write_project = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"name":"umask-parity","version":"1.0.0","dependencies":{"alpha-pkg":"1.0.0"}}"#,
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "umask-parity",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "umask-parity",
                    "version": "1.0.0",
                    "dependencies": { "alpha-pkg": "1.0.0" }
                },
                "node_modules/alpha-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url("/alpha-pkg/-/alpha-pkg-1.0.0.tgz"),
                    "integrity": alpha_int.to_sri(),
                    "license": "MIT",
                    "bin": { "alpha-bin": "bin/cli.js" }
                }
            }
        });
        write_json_file(&dir.join("package-lock.json"), &lock);
    };

    let npm_major = npm_major_version().unwrap_or(11);
    let cases: &[(&str, Option<&str>)] = &[
        ("022", None),
        ("002", None),
        ("022", Some("0044")),
        ("002", Some("0022")),
        ("027", None),
    ];

    for (i, &(process_umask, npm_umask)) in cases.iter().enumerate() {
        let vanilla = scratch.path().join(format!("vanilla-{i}"));
        let hooked = scratch.path().join(format!("hooked-{i}"));
        write_project(&vanilla);
        write_project(&hooked);

        let v_out = npm_ci_under_umask(
            &vanilla,
            scratch.path(),
            cache.path(),
            None,
            None,
            process_umask,
            npm_umask,
        );
        assert!(
            v_out.status.success(),
            "vanilla npm ci failed ({process_umask}, {npm_umask:?}):\n{}",
            stderr_str(&v_out)
        );
        let h_out = npm_ci_under_umask(
            &hooked,
            scratch.path(),
            cache.path(),
            Some(store.path()),
            Some(&hook_path),
            process_umask,
            npm_umask,
        );
        let h_stderr = stderr_str(&h_out);
        assert!(
            h_out.status.success(),
            "hooked npm ci failed ({process_umask}, {npm_umask:?}):\n{h_stderr}"
        );
        assert!(
            h_stderr.contains("fast-path status=done"),
            "expected Fast-Path ({process_umask}, {npm_umask:?}):\n{h_stderr}"
        );

        let v_tree = snapshot_tree(&vanilla.join("node_modules"));
        let h_tree = snapshot_tree(&hooked.join("node_modules"));
        assert_trees_match_npm(&v_tree, &h_tree, npm_major < 11);
        for rel in ["node_modules", "node_modules/.package-lock.json"] {
            let mode =
                |root: &Path| fs::metadata(root.join(rel)).unwrap().permissions().mode() & 0o7777;
            assert_eq!(
                mode(&hooked),
                mode(&vanilla),
                "{rel} mode must match vanilla npm ({process_umask}, {npm_umask:?})"
            );
        }
    }

    let writable = assert_store_entries_published(store.path());
    let clone_supported = cfg!(target_os = "macos")
        && npm_reflink_fs::probe(store.path(), store.path()).is_ok_and(|c| c.clone_supported);
    if clone_supported {
        assert_eq!(
            writable, 1,
            "APFS store should publish writable Store Entry"
        );
    } else {
        assert_eq!(
            writable, 0,
            "non-APFS store must keep Store Entry read-only"
        );
    }
}

/// A lockfile with peer edges npm's `buildIdealTree` resolves again must end as plain npm ends:
/// `ERESOLVE` and exit 1 where npm rejects it, with an existing `node_modules` left as it was,
/// npm's `ERESOLVE overriding peer dependency` warning once where npm only warns (and the
/// post-resolve Fast-Path), and the same tree, lockfile and output either way. A valid peer keeps
/// the Fast-Path. The cases are representative; the peer-edge rules are unit-tested in
/// `eligibility.rs`.
#[test]
fn real_npm_invalid_peer_edges_match_npm() {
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
    // The lockfile entry npm writes for `name@ver`.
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
        for key in ["dependencies", "peerDependencies", "peerDependenciesMeta"] {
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
    let npm_major = npm_major_version().unwrap_or(11);
    // npm's output without the hook's debug lines, durations, and npm's debug log path.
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

    // (label, root dependencies, locked `(name, version)` at the top, over an existing
    // node_modules, what the hook must print)
    let cases: [(&str, serde_json::Value, &[&str], bool, &str); 5] = [
        (
            "valid",
            serde_json::json!({ "peer-host-ok": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host-ok", "peer-lib"],
            false,
            "fast-path status=done",
        ),
        (
            "direct-invalid",
            serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host", "peer-lib"],
            false,
            "fast-path status=fallback",
        ),
        (
            "direct-invalid",
            serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" }),
            &["peer-host", "peer-lib"],
            true,
            "fast-path status=fallback",
        ),
        (
            "transitive-invalid",
            serde_json::json!({ "mid": "1.0.0", "peer-lib": "1.0.0" }),
            &["mid", "peer-host", "peer-lib"],
            false,
            "post-resolve fast-path: status=done",
        ),
        (
            "missing-required",
            serde_json::json!({ "peer-host-ok": "1.0.0" }),
            &["peer-host-ok"],
            false,
            "fast-path",
        ),
    ];
    for (label, deps, locked, existing, expect) in &cases {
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
        let what = format!("{label} `npm ci` (over node_modules: {existing})");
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
                .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
                .output()
                .unwrap();
            let tree = nm.exists().then(|| snapshot_tree(&nm));
            // npm rejects the lockfile before it changes `node_modules`.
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
            (Some(vt), Some(ht)) => assert_trees_match_npm(vt, ht, npm_major < 11),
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
            // npm resolves the tree, prints its warning once, and the Fast-Path installs it.
            "transitive-invalid" => assert_eq!(
                npm_text(&h.0.stderr)
                    .matches("ERESOLVE overriding peer dependency")
                    .count(),
                1,
                "{what}: npm's warning once: {h_stderr}"
            ),
            _ => {}
        }
    }
}

/// A root `postinstall` script (such as `patch-package`) may edit a file inside a regular
/// dependency that has no install script of its own. Both the Fast-Path Install and the Extract
/// Hook must materialize private writable inodes so the in-place edit succeeds and never modifies
/// the shared Package Store entry, including a `noop` `npm install` after `npm ci --ignore-scripts`.
/// Setting `NPM_REFLINK_HARDLINKS=0` must also give private writable inodes in both paths when no
/// root script is present. The isolation rules for edge cases are unit-tested in
/// `fast_path.rs` (`isolate_hardlinked_packages_*`).
#[cfg(unix)]
#[test]
fn hook_root_postinstall_patches_regular_dep_and_hardlinks_opt_out() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    if skip_without_npm_lifecycle_api(
        "hook_root_postinstall_patches_regular_dep_and_hardlinks_opt_out",
    ) {
        return;
    }

    let original_body = "module.exports = 'original';\n";
    let patched_body = "module.exports = 'patched-by-root-postinstall';\n";

    let (tgz, parsed_integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"plain-dep","version":"1.0.0","license":"MIT","main":"index.js"}"#
                .as_slice(),
            0o644,
        ),
        ("index.js", original_body.as_bytes(), 0o644),
    ]);
    let integrity = parsed_integrity.to_sri();

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        routes.insert("/plain-dep/-/plain-dep-1.0.0.tgz".to_owned(), tgz.clone());
        let pack = serde_json::json!({
            "name": "plain-dep",
            "versions": {
                "1.0.0": {
                    "name": "plain-dep",
                    "version": "1.0.0",
                    "dist": {
                        "tarball": format!("{base}/plain-dep/-/plain-dep-1.0.0.tgz"),
                        "integrity": integrity,
                    }
                }
            },
            "dist-tags": { "latest": "1.0.0" },
        });
        routes.insert("/plain-dep".to_owned(), pack.to_string().into_bytes());
        routes
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let hook_cmd = |dir: &Path| {
        hooked_npm_cmd(
            dir,
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
    };

    let patch_js = format!(
        "const fs = require('node:fs');\nfs.writeFileSync('node_modules/plain-dep/index.js', {});\n",
        serde_json::to_string(patched_body).unwrap()
    );

    let make_project = |with_postinstall: bool, extra_npmrc: &str| {
        let dir = TempDir::new().unwrap();
        let mut pkg = serde_json::json!({
            "name": "patch-consumer",
            "version": "1.0.0",
            "dependencies": { "plain-dep": "1.0.0" }
        });
        if with_postinstall {
            fs::write(dir.path().join("patch.js"), &patch_js).unwrap();
            pkg["scripts"] = serde_json::json!({ "postinstall": "node patch.js" });
        }
        fs::write(dir.path().join("package.json"), pkg.to_string()).unwrap();
        fs::write(
            dir.path().join("package-lock.json"),
            npm_lockfile_text(&serde_json::json!({
                "name": "patch-consumer",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "patch-consumer",
                        "version": "1.0.0",
                        "dependencies": { "plain-dep": "1.0.0" }
                    },
                    "node_modules/plain-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/plain-dep/-/plain-dep-1.0.0.tgz"),
                        "integrity": integrity
                    }
                }
            })),
        )
        .unwrap();
        fs::write(
            dir.path().join(".npmrc"),
            format!("registry={}\n{extra_npmrc}", reg.url("")),
        )
        .unwrap();
        dir
    };

    // Warm npm's cache and the Package Store with a clean install first.
    let warm = make_project(false, "");
    let warm_out = hook_cmd(warm.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        warm_out.status.success(),
        "warm install failed: {}",
        stderr_str(&warm_out)
    );

    let store = npm_reflink_core::store::Store::new(store_dir.path());
    let store_entry = store
        .lookup(&parsed_integrity)
        .expect("plain-dep must be in the Package Store");

    // 1-2. Fast-Path Install, and Extract Hook (`install-strategy=nested`), with a root
    //      `postinstall` patching `plain-dep/index.js` in place.
    for (label, extra_npmrc, expect_lines) in [
        ("Fast-Path", "", &["fast-path status=done"][..]),
        (
            "Extract Hook",
            "install-strategy=nested\n",
            &["fast-path status=fallback", "extract hit"][..],
        ),
    ] {
        let proj = make_project(true, extra_npmrc);
        let out = hook_cmd(proj.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(
            out.status.success(),
            "{label} install with root postinstall patch failed: {stderr}"
        );
        for line in expect_lines {
            assert!(
                stderr.contains(line),
                "{label}: expected `{line}`: {stderr}"
            );
        }
        let index = proj.path().join("node_modules/plain-dep/index.js");
        assert_eq!(fs::read_to_string(&index).unwrap(), patched_body);
        assert_eq!(fs::symlink_metadata(&index).unwrap().nlink(), 1);
        assert_eq!(
            fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
            original_body,
            "{label} root postinstall patch must never modify the Package Store"
        );
    }

    // 3. `npm ci --ignore-scripts` followed by bare `npm install` on a project with root
    //    `postinstall`: the first run may hardlink `plain-dep`, and the second run's `noop`
    //    must isolate retained hardlinks before dispatching root `postinstall`.
    let noop_proj = make_project(true, "");
    let ign_out = hook_cmd(noop_proj.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let ign_stderr = stderr_str(&ign_out);
    assert!(
        ign_out.status.success(),
        "initial --ignore-scripts ci failed: {ign_stderr}"
    );
    assert!(
        ign_stderr.contains("fast-path status=done"),
        "expected Fast-Path done on --ignore-scripts ci: {ign_stderr}"
    );
    let bare_out = hook_cmd(noop_proj.path())
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let bare_stderr = stderr_str(&bare_out);
    assert!(
        bare_out.status.success(),
        "bare npm install after --ignore-scripts ci failed: {bare_stderr}"
    );
    assert!(
        bare_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop on bare npm install: {bare_stderr}"
    );
    let noop_index = noop_proj.path().join("node_modules/plain-dep/index.js");
    assert_eq!(fs::read_to_string(&noop_index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&noop_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "bare npm install root postinstall patch must never modify the Package Store"
    );

    // 5. `NPM_REFLINK_HARDLINKS=0` gives private writable inodes in both Fast-Path and Extract
    //    Hook even when no root script is present.
    for (label, extra_npmrc, expect_line) in [
        ("fast-path", "", "fast-path status=done"),
        ("extract-hook", "install-strategy=nested\n", "extract hit"),
    ] {
        let opt_proj = make_project(false, extra_npmrc);
        let opt_out = hook_cmd(opt_proj.path())
            .env("NPM_REFLINK_HARDLINKS", "0")
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let opt_stderr = stderr_str(&opt_out);
        assert!(
            opt_out.status.success(),
            "NPM_REFLINK_HARDLINKS=0 ({label}) failed: {opt_stderr}"
        );
        assert!(
            opt_stderr.contains(expect_line),
            "expected `{expect_line}` for {label}: {opt_stderr}"
        );
        let idx = opt_proj.path().join("node_modules/plain-dep/index.js");
        let meta = fs::metadata(&idx).unwrap();
        assert_eq!(
            meta.nlink(),
            1,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must produce private inodes"
        );
        assert_ne!(
            meta.permissions().mode() & 0o200,
            0,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must keep owner write bit"
        );
        fs::write(&idx, patched_body).unwrap();
        assert_eq!(
            fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
            original_body,
            "post-install edit with NPM_REFLINK_HARDLINKS=0 ({label}) must not modify Store Entry"
        );
    }
}

/// Engine checks match plain npm: with `engine-strict` unset, an incompatible package stays on the
/// Fast-Path, which prints npm's `EBADENGINE` warning (with `required` in the lockfile's key
/// order) on the fresh install and on the no-op repeat; a failing `engine-strict = true` and a
/// failing root `devEngines` fall back before touching `node_modules` and fail as npm fails. The
/// other engine rules are unit-tested in `eligibility.rs` and `engine_warnings.rs`.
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

    // Writes twin vanilla and hooked projects depending on one locked package.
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
    let run = |dir: &Path, hooked: bool, command: &str| {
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
        cmd.args([command, "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap()
    };
    let ebadengine = |out: &Output| -> Vec<String> {
        stderr_str(out)
            .lines()
            .filter(|l| l.starts_with("npm warn EBADENGINE"))
            .map(str::to_owned)
            .collect()
    };
    let bad_root = |name: &str| serde_json::json!({ "name": name, "version": "1.0.0", "dependencies": { "bad-eng": "1.0.0" } });

    // 1. `engine-strict` unset: the Fast-Path prints npm's `EBADENGINE` warning.
    let [v_warn, h_warn] = twins(
        bad_root("engine-warn"),
        "bad-eng",
        serde_json::json!({ "npm": ">=1.0.0", "node": ">=999.0.0" }),
        "",
    );
    // `serde_json` sorts keys; npm keeps the lockfile's order, so put `npm` first.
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

    // 2. Failing `engine-strict = true` falls back and fails as npm fails, before `node_modules`
    //    changes.
    let [v_bad, h_bad] = twins(
        bad_root("engine-strict-bad"),
        "bad-eng",
        serde_json::json!({ "node": ">=999.0.0" }),
        "engine-strict = true\n",
    );
    // 3. A failing root `devEngines` (even without `engine-strict`) falls back to npm for exact
    //    `EBADDEVENGINES` parity, where npm enforces `devEngines`.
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

#[cfg(test)]
/// Serializes `value` the way npm writes a lockfile (`json-stringify-nice` with Arborist's
/// `swKeyOrder`, 2-space indent): scalars and arrays before objects, preferred keys first, then
/// the rest by name.
fn npm_lockfile_text(value: &serde_json::Value) -> String {
    npm_json_text(value, "  ", "\n")
}

#[cfg(test)]
/// [`npm_lockfile_text`] with `indent` for each level and `newline` for every line break, as
/// `Shrinkwrap#toString` renders a lockfile in the format of the root `package.json`.
fn npm_json_text(value: &serde_json::Value, indent: &str, newline: &str) -> String {
    const PREFERRED: [&str; 8] = [
        "name",
        "version",
        "lockfileVersion",
        "resolved",
        "integrity",
        "requires",
        "packages",
        "dependencies",
    ];
    fn write(value: &serde_json::Value, indent: &str, depth: usize, out: &mut String) {
        let close = |out: &mut String, end: char| {
            out.push('\n');
            out.push_str(&indent.repeat(depth));
            out.push(end);
        };
        match value {
            serde_json::Value::Array(items) if !items.is_empty() => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    out.push_str(if i == 0 { "\n" } else { ",\n" });
                    out.push_str(&indent.repeat(depth + 1));
                    write(item, indent, depth + 1, out);
                }
                close(out, ']');
            }
            serde_json::Value::Object(obj) if !obj.is_empty() => {
                let mut keys: Vec<&String> = obj.keys().collect();
                keys.sort_by(|a, b| {
                    let (ao, bo) = (obj[*a].is_object(), obj[*b].is_object());
                    let rank = |k: &str| PREFERRED.iter().position(|p| *p == k);
                    ao.cmp(&bo).then_with(|| match (rank(a), rank(b)) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => a.cmp(b),
                    })
                });
                out.push('{');
                for (i, key) in keys.iter().enumerate() {
                    out.push_str(if i == 0 { "\n" } else { ",\n" });
                    out.push_str(&indent.repeat(depth + 1));
                    out.push_str(&serde_json::to_string(key).unwrap());
                    out.push_str(": ");
                    write(&obj[*key], indent, depth + 1, out);
                }
                close(out, '}');
            }
            _ => out.push_str(&serde_json::to_string(value).unwrap()),
        }
    }
    let mut out = String::new();
    write(value, indent, 0, &mut out);
    out.push('\n');
    out.replace('\n', newline)
}

/// The resolution wrappers return what npm's own `hosted-git-info` `fromUrl`, semver
/// `satisfies`, `npm-pick-manifest` and `Shrinkwrap#save` return, and throw what they throw. Each
/// runs against the copy npm loads, over fixed and random inputs, each call made twice so the
/// cached answer is checked too.
#[test]
fn hook_resolution_wrappers_match_npm() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  wrapHostedGitFromUrl,
  wrapSemverSatisfies,
  cachePicks,
  saveLockfileText,
} = require(process.argv[1]);
const npmDir = process.argv[2];
const dirOf = (name, base) =>
  path.dirname(require.resolve(`${name}/package.json`, { paths: [base] }));
const npaDir = dirOf('npm-package-arg', npmDir);
const pickDir = dirOf('npm-pick-manifest', dirOf('pacote', npmDir));
const hosted = require(require.resolve('hosted-git-info', { paths: [npaDir] }));
const semver = require(require.resolve('semver', { paths: [pickDir] }));
const pick = require(require.resolve('npm-pick-manifest', { paths: [dirOf('pacote', npmDir)] }));

// A seeded generator, so a failure reproduces. `Math.imul` keeps the product exact, and the high
// bits pick the value, since an LCG's low bits cycle quickly.
let seed = 165;
const rand = (n) => {
  seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
  return Math.floor((seed * n) / 2147483648);
};
const attempt = (fn) => {
  try {
    return { value: fn() };
  } catch (err) {
    return { error: { name: err.name, message: err.message, code: err.code } };
  }
};
const sameOutcome = (a, b, what) => {
  assert.deepEqual(b.error, a.error, what);
  if (!a.error) {
    assert.deepEqual(b.value && { ...b.value }, a.value && { ...a.value }, what);
  }
};

// `fromUrl`: registry specs, Git URLs and shorthands, paths, and random strings.
const fromUrl = wrapHostedGitFromUrl(hosted.fromUrl);
const specs = [
  '^4.17.21', '1.2.3', 'v1.2.3', '~1.2', '>=1 <2', '1.x || >=2.5.0', '*', '', 'latest', 'next',
  'user/repo', 'user/repo#semver:^1.0.0', 'user/repo#v1', 'github:user/repo', 'gitlab:a/b#c',
  'bitbucket:a/b', 'gist:abc', 'git@github.com:a/b.git', 'git+ssh://git@github.com/a/b.git',
  'git+https://github.com/a/b.git', 'https://github.com/a/b', 'git://gitlab.com/a/b.git#v1',
  'a@b', 'user@host:a/b', 'npm:foo@^1', 'file:../a', './a', '../a', '/abs', 'C:\\a', 'a b',
  '#x', 'x#y', '@scope/pkg', 'foo@1', 'é', '\t1.0.0\n', 'www.github.com/a/b',
];
const fixed = specs.length;
const alphabet = 'abcXYZ0129 .-_^~<>=|*#!$%&\'()+,;?[]\\{}\t\né:/@';
for (let i = 0; i < 2000; i++) {
  let s = '';
  for (let n = rand(24); n > 0; n--) {
    // Mostly without `:`, `/` or `@`, which the wrapper answers without `fromUrl`.
    s += alphabet[rand(i % 4 === 0 ? alphabet.length : alphabet.length - 3)];
  }
  specs.push(s);
}
const cyclic = {};
cyclic.self = cyclic;
// Options `fromUrl` can't key its cache by throw, here as in `fromUrl` (slowly: only the fixed specs).
specs.forEach((spec, i) => {
  for (const opts of [undefined, { noGitPlus: true, noCommittish: true }, {}, ...(i < fixed ? [cyclic] : [])]) {
    const a = attempt(() => hosted.fromUrl(spec, opts));
    for (let i = 0; i < 2; i++) {
      sameOutcome(a, attempt(() => fromUrl.call(hosted, spec, opts)), `fromUrl ${JSON.stringify(spec)}`);
    }
  }
});
assert.equal(fromUrl.call(hosted, 'user/repo').user, 'user');
assert.equal(fromUrl.call(hosted, 'github:user/repo').project, 'repo');

// `satisfies`: versions, ranges and every kind of options semver tells apart.
const satisfies = wrapSemverSatisfies(semver.satisfies, semver.Range);
const versions = [
  '1.2.3', '1.2.3-beta.1', 'v1.2.3', '=1.2.3', ' 1.2.3 ', '01.2.3', '1.2', 'x', '', null, undefined,
  '2.0.0', '0.0.1', new semver.SemVer('1.2.3'), new semver.SemVer('1.2.3-a', { loose: true }), 7,
];
const ranges = [
  '^1', '>=1.2.3-0', '*', '', '~1.2', 'blah', '1.x || 2.x', '  ^1  ', '>1.2.3 <2', '1.2.3 - 2',
  '=1.2.3', 'v1', '^0.0.1', '<=1.2.3-beta.2', null, undefined, 3,
  new semver.Range('^1'), new semver.Range('^1', { includePrerelease: true }),
  new semver.Comparator('>=1.2.0'),
];
const tokens = ['^', '~', '>=', '<', '1', '2.3', '.x', '*', ' || ', ' ', ' - ', '1.2.3-beta.1', 'v', '=', 'a'];
for (let i = 0; i < 400; i++) {
  let r = '';
  for (let n = 1 + rand(5); n > 0; n--) {
    r += tokens[rand(tokens.length)];
  }
  ranges.push(r);
}
const semverOptions = [
  undefined, null, false, true, 1, 'x', {}, { loose: true }, { includePrerelease: true },
  { loose: 1, includePrerelease: 'yes' }, { loose: false, includePrerelease: 0 },
];
for (const v of versions) {
  for (const r of ranges) {
    for (const o of semverOptions) {
      const a = attempt(() => semver.satisfies(v, r, o));
      for (let i = 0; i < 2; i++) {
        assert.deepEqual(
          attempt(() => satisfies(v, r, o)),
          a,
          `satisfies(${String(v)}, ${String(r)}, ${JSON.stringify(o)})`,
        );
      }
    }
  }
}

// `npm-pick-manifest`: tags, versions and ranges against packuments with valid, unparseable and
// missing publish times, staged and restricted versions, and every option it reads. `reached`
// counts the picks that reach npm's function.
const packument = (variant) => {
  const v = (version, extra = {}) => ({ name: 'p', version, ...extra });
  const pk = {
    name: 'p',
    'dist-tags': { latest: '1.2.0', next: '2.0.0-rc.1', old: '0.9.0', gone: '9.9.9' },
    versions: {
      '0.9.0': v('0.9.0'),
      '1.0.0': v('1.0.0', { bin: './cli.js' }),
      '1.1.0': v('1.1.0', { deprecated: 'use 1.2' }),
      '1.2.0': v('1.2.0', { engines: { node: '>=999' } }),
      '1.3.0': v('1.3.0'),
      '2.0.0-rc.1': v('2.0.0-rc.1'),
      '2.0.0': v('2.0.0', { bin: ['a/b.js'] }),
    },
    time: {
      created: '2019-01-01T00:00:00.000Z',
      modified: '2023-01-01T00:00:00.000Z',
      '0.9.0': '2019-06-01T00:00:00.000Z',
      '1.0.0': '2020-01-01T00:00:00.000Z',
      '1.1.0': '2020-06-01T00:00:00.000Z',
      '1.2.0': '2021-01-01T00:00:00.000Z',
      '1.3.0': '2021-06-01T00:00:00.000Z',
      '2.0.0-rc.1': '2022-01-01T00:00:00.000Z',
      '2.0.0': '2022-06-01T00:00:00.000Z',
    },
    stagedVersions: { versions: { '3.0.0': v('3.0.0') } },
    policyRestrictions: { message: 'blocked', versions: { '1.0.1': v('1.0.1') } },
  };
  if (variant === 'unparseable') {
    pk.time['1.3.0'] = 'not a date';
  } else if (variant === 'untimed') {
    delete pk.time;
  } else if (variant === 'inherited') {
    // `time` has no `constructor` entry, so `isBefore` reads `Object.prototype.constructor`.
    pk.versions.constructor = v('constructor');
    pk['dist-tags'].odd = 'toString';
  } else if (variant === 'partial') {
    delete pk.time['1.1.0'];
    pk.time['1.2.0'] = '';
  }
  return pk;
};
const wanteds = [
  '^1', '1.1.0', '1.3.0', 'latest', 'next', 'old', 'gone', 'odd', '*', '', undefined, null, 'constructor',
  '>=2.0.0-0', '<=1.1.0', '^3', 'nope', 'npm:x@1', '1.x || 2', '^1.0.1', 'v1.0.0',
];
const pickOptions = [
  {}, { before: '2021-03-01' }, { before: new Date('2020-03-01') }, { before: Date.parse('2022-03-01') },
  { before: 'garbage' }, { before: null }, { defaultTag: 'next' }, { defaultTag: 'gone' },
  { includeStaged: true }, { nodeVersion: 'v1000.0.0' }, { npmVersion: '99.0.0' },
  { avoid: '1.2.0' }, { avoid: '^1', avoidStrict: true }, { avoid: '>=0', avoidStrict: true },
  // After `includeStaged: true` picked `3.0.0` for `^3`, which only a staged version satisfies.
  { includeStaged: 0 },
];
for (const variant of ['timed', 'unparseable', 'untimed', 'inherited', 'partial']) {
  const pk = packument(variant);
  let reached = 0;
  const wrapped = cachePicks((p, w, o) => {
    reached += 1;
    return pick(p, w, o);
  });
  for (const wanted of wanteds) {
    for (const opts of pickOptions) {
      const what = `${variant} ${String(wanted)} ${JSON.stringify(opts)}`;
      const a = attempt(() => pick(pk, wanted, opts));
      const b = attempt(() => wrapped(pk, wanted, opts));
      reached = 0;
      const c = attempt(() => wrapped(pk, wanted, opts));
      for (const got of [b, c]) {
        assert.deepEqual(got.error, a.error, what);
        if (!a.error && !opts.avoid) {
          // npm returns the packument's own manifest, normalized in place, and so does the cache.
          assert.equal(got.value, a.value, what);
        } else if (!a.error) {
          assert.deepEqual(got.value, a.value, what);
        }
      }
      // A pick that returned is reused, unless `avoid` makes npm return a copy.
      assert.equal(reached, a.error || opts.avoid ? 1 : 0, what);
    }
  }
}

// `saveLockfileText` hands `Shrinkwrap#save` the text, and leaves the rest of `save` to it.
(async () => {
  const arboristLib = path.join(dirOf('@npmcli/arborist', npmDir), 'lib');
  const Shrinkwrap = require(path.join(arboristLib, 'shrinkwrap.js'));
  const project = () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-lock-'));
    fs.writeFileSync(path.join(dir, 'package.json'), '{"name":"p","version":"1.0.0"}\n');
    return dir;
  };
  const lockOf = (dir) => fs.readFileSync(path.join(dir, 'package-lock.json'), 'utf8');
  const options = { format: '  ' };

  const plain = project();
  const plainMeta = await Shrinkwrap.load({ path: plain });
  await plainMeta.save(options);

  const reused = project();
  const meta = await Shrinkwrap.load({ path: reused });
  await saveLockfileText(meta, options, meta.toString(options));
  assert.equal(lockOf(reused), lockOf(plain).replaceAll(plain, reused));
  assert.equal(
    fs.statSync(path.join(reused, 'package-lock.json')).mode,
    fs.statSync(path.join(plain, 'package-lock.json')).mode,
  );
  assert.equal(Object.hasOwn(meta, 'toString'), false);

  await saveLockfileText(meta, options, 'given text');
  assert.equal(lockOf(reused), 'given text', 'save wrote the text it was given');
  assert.equal(Object.hasOwn(meta, 'toString'), false);
  await saveLockfileText(meta, options, null);
  assert.equal(lockOf(reused), lockOf(plain).replaceAll(plain, reused), 'no text: save serializes');
  for (const dir of [plain, reused]) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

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
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(&hook)
        .arg(&npm_dir)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "resolution wrapper test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}
