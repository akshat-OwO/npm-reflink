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
        fs::write(
            project_dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();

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
        String::from_utf8_lossy(&vanilla_out.stderr)
    );
    let vanilla_tree = snapshot_tree(&vanilla_proj.path().join("node_modules"));
    let vanilla_scripts = fs::read_to_string(&vanilla_log).unwrap();
    assert_eq!(vanilla_scripts, "install:ci\npostinstall:ci\nprepare:ci\n");
    let vanilla_stdout = String::from_utf8_lossy(&vanilla_out.stdout);
    let vanilla_stderr = String::from_utf8_lossy(&vanilla_out.stderr);

    // 2. Hooked `npm ci` with `NODE_OPTIONS=--require <hook>`.
    let hook_ci_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        hook_ci_out.status.success(),
        "hooked npm ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&hook_ci_out.stdout),
        String::from_utf8_lossy(&hook_ci_out.stderr)
    );

    let ci_stderr = String::from_utf8_lossy(&hook_ci_out.stderr);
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
        let h_out = hooked_npm_cmd(
            hooked_proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            false,
        )
        .args(["ci", "--no-audit", "--no-fund", flag])
        .output()
        .unwrap();
        assert!(h_out.status.success());

        let v_so = String::from_utf8_lossy(&v_out.stdout);
        let v_se = String::from_utf8_lossy(&v_out.stderr);
        let h_so = String::from_utf8_lossy(&h_out.stdout);
        let h_se = String::from_utf8_lossy(&h_out.stderr);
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
    let hook_inst_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        hook_inst_out.status.success(),
        "hooked npm install noop failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&hook_inst_out.stdout),
        String::from_utf8_lossy(&hook_inst_out.stderr)
    );
    let inst_stderr = String::from_utf8_lossy(&hook_inst_out.stderr);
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
    fs::write(&pkg_path, serde_json::to_string_pretty(&pkg_val).unwrap()).unwrap();

    let fail_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_eq!(
        fail_out.status.code(),
        Some(42),
        "failing root script must propagate exit code 42; stderr: {}",
        String::from_utf8_lossy(&fail_out.stderr)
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
    let exec_out = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_BIN", &sentinel)
    .args(["exec", "--", "node", "-e", "0"])
    .output()
    .unwrap();
    assert!(
        exec_out.status.success(),
        "npm exec failed: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    assert!(
        !marker.exists(),
        "npm exec (non-install) must not spawn npm-reflink"
    );

    // 4b. `npm exec -- npm ci` skips the outer `exec` but accelerates the inner install.
    let exec_ci = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["exec", "--", "npm", "ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        exec_ci.status.success(),
        "npm exec -- npm ci failed: {}",
        String::from_utf8_lossy(&exec_ci.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&exec_ci.stderr)
            .matches("[npm-reflink] fast-path status=done")
            .count(),
        1,
        "inner npm ci under npm exec should be accelerated once: {}",
        String::from_utf8_lossy(&exec_ci.stderr)
    );

    // 5. `NPM_REFLINK=0` disables the hook completely on `npm ci`.
    let opt_out = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK", "0")
    .env("NPM_REFLINK_BIN", &sentinel)
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        opt_out.status.success(),
        "NPM_REFLINK=0 npm ci failed: {}",
        String::from_utf8_lossy(&opt_out.stderr)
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
    let active_out = hooked_npm_cmd(
        root_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .env("NPM_REFLINK_ACTIVE_DIRS", root_proj.path())
    .env("NPM_REFLINK_BIN", &sentinel)
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        active_out.status.success(),
        "active-dir npm ci failed: {}",
        String::from_utf8_lossy(&active_out.stderr)
    );
    assert!(
        !marker.exists(),
        "active dir in NPM_REFLINK_ACTIVE_DIRS must skip without spawning"
    );
    assert!(
        String::from_utf8_lossy(&active_out.stderr).contains("NPM_REFLINK_ACTIVE_DIRS"),
        "expected recursion skip debug log, got: {}",
        String::from_utf8_lossy(&active_out.stderr)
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
    let self_out = hooked_npm_cmd(
        self_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        self_out.status.success(),
        "self-recursive postinstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&self_out.stdout),
        String::from_utf8_lossy(&self_out.stderr)
    );
    let self_stderr = String::from_utf8_lossy(&self_out.stderr);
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

    let nested_out = hooked_npm_cmd(
        nested_root.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        nested_out.status.success(),
        "nested subproject postinstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&nested_out.stdout),
        String::from_utf8_lossy(&nested_out.stderr)
    );
    let nested_stderr = String::from_utf8_lossy(&nested_out.stderr);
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
fn hook_broken_binary_and_has_install_script_fallback_cleanly() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    // 1. Missing binary -> silent fallback to vanilla npm with exit 0.
    let proj1 = TempDir::new().unwrap();
    let _reg1 = create_warm_fixture(proj1.path(), cache.path(), serde_json::Value::Null);
    let out1 = hooked_npm_cmd(
        proj1.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_BIN", scratch.path().join("does-not-exist"))
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        out1.status.success(),
        "missing binary must fall back to vanilla npm: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out1.stderr).is_empty(),
        "fallback without debug must be silent on stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        proj1
            .path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );

    // 2. Crashing binary (exit 1 + stderr noise) -> silent fallback to vanilla npm with exit 0.
    let crash_bin = scratch.path().join("crash-bin");
    write_executable_script(
        &crash_bin,
        "#!/bin/sh\necho 'internal crash' >&2\necho '{bad json'\nexit 1\n",
    );
    let proj2 = TempDir::new().unwrap();
    let _reg2 = create_warm_fixture(proj2.path(), cache.path(), serde_json::Value::Null);
    let out2 = hooked_npm_cmd(
        proj2.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_BIN", &crash_bin)
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        out2.status.success(),
        "crashing binary must fall back to vanilla npm: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&out2.stderr).contains("internal crash"),
        "binary stderr must not leak when debug is off: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        proj2
            .path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );

    // 3. Corrupt JSON with exit 0 -> silent fallback to vanilla npm with exit 0.
    let corrupt_bin = scratch.path().join("corrupt-bin");
    write_executable_script(&corrupt_bin, "#!/bin/sh\necho 'not-valid-json'\nexit 0\n");
    let proj3 = TempDir::new().unwrap();
    let _reg3 = create_warm_fixture(proj3.path(), cache.path(), serde_json::Value::Null);
    let out3 = hooked_npm_cmd(
        proj3.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_BIN", &corrupt_bin)
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(out3.status.success());
    assert!(
        proj3
            .path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );

    // 3b. Hanging binary hits timeout -> silent fallback to vanilla npm with exit 0.
    let hang_bin = scratch.path().join("hang-bin");
    write_executable_script(&hang_bin, "#!/bin/sh\nsleep 5\n");
    let proj_timeout = TempDir::new().unwrap();
    let _reg_timeout =
        create_warm_fixture(proj_timeout.path(), cache.path(), serde_json::Value::Null);
    let out_timeout = hooked_npm_cmd(
        proj_timeout.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
    .env("NPM_REFLINK_BIN", &hang_bin)
    .env("NPM_REFLINK_TIMEOUT_MS", "50")
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        out_timeout.status.success(),
        "timed-out binary must fall back to vanilla npm: {}",
        String::from_utf8_lossy(&out_timeout.stderr)
    );
    assert!(
        proj_timeout
            .path()
            .join("node_modules/alpha-pkg/index.js")
            .is_file()
    );

    // 4. Dependency with `hasInstallScript: true` (approved via `allowScripts` for npm 12+):
    //    - Runs on the Fast-Path when the active npm exposes the lifecycle API, executing the
    //      dependency's install script via npm's bundled `@npmcli/run-script`.
    //    - With `--ignore-scripts`, Fast-Path accelerates it without running the script.
    let dep_proj = TempDir::new().unwrap();
    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder-dep","version":"1.0.0","license":"MIT","scripts":{"install":"node -e \"require('node:fs').writeFileSync('built.txt','ok')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'builder';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &builder_int, &builder_tgz);
    let mut routes = BTreeMap::new();
    routes.insert(
        "/builder-dep/-/builder-dep-1.0.0.tgz".to_owned(),
        builder_tgz,
    );
    let dep_reg = LocalTarballRegistry::start(routes);

    fs::write(
        dep_proj.path().join(".npmrc"),
        format!("registry={}/\n", dep_reg.url("")),
    )
    .unwrap();
    fs::write(
        dep_proj.path().join("package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "has-dep-script",
            "version": "1.0.0",
            "dependencies": { "builder-dep": "^1.0.0" },
            "allowScripts": { "builder-dep": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dep_proj.path().join("package-lock.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "has-dep-script",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "has-dep-script",
                    "version": "1.0.0",
                    "dependencies": { "builder-dep": "^1.0.0" }
                },
                "node_modules/builder-dep": {
                    "version": "1.0.0",
                    "resolved": dep_reg.url("/builder-dep/-/builder-dep-1.0.0.tgz"),
                    "integrity": builder_int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let dep_inst_out = hooked_npm_cmd(
        dep_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        dep_inst_out.status.success(),
        "hasInstallScript install failed: {}",
        String::from_utf8_lossy(&dep_inst_out.stderr)
    );
    let dep_stderr = String::from_utf8_lossy(&dep_inst_out.stderr);
    if active_npm_has_lifecycle_api() {
        assert!(
            dep_stderr.contains("[npm-reflink] fast-path status=done"),
            "expected Fast-Path done for approved dependency script, got: {dep_stderr}"
        );
    } else {
        assert!(
            dep_stderr.contains("reason=\"lifecycle-api-unavailable\""),
            "expected lifecycle-api-unavailable fallback on npm without API, got: {dep_stderr}"
        );
    }
    assert_eq!(
        fs::read_to_string(dep_proj.path().join("node_modules/builder-dep/built.txt")).unwrap(),
        "ok",
        "dependency install script must execute and produce built.txt"
    );

    // With `--ignore-scripts`, Fast-Path accelerates the same project cleanly.
    let dep_ign_out = hooked_npm_cmd(
        dep_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(dep_ign_out.status.success());
    assert!(
        String::from_utf8_lossy(&dep_ign_out.stderr)
            .contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done with --ignore-scripts"
    );
    assert!(
        !dep_proj
            .path()
            .join("node_modules/builder-dep/built.txt")
            .exists()
    );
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
    let _reg = create_warm_fixture(proj.path(), cache.path(), serde_json::Value::Null);

    // 1. `--silent`, `-s`, `--loglevel=silent`, and `npm_config_loglevel=silent` print nothing.
    for extra in [
        vec!["ci", "--no-audit", "--no-fund", "--silent"],
        vec!["ci", "--no-audit", "--no-fund", "-s"],
        vec!["ci", "--no-audit", "--no-fund", "--loglevel=silent"],
    ] {
        let out = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(&extra)
        .output()
        .unwrap();
        assert!(out.status.success(), "{extra:?} failed");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("[npm-reflink] fast-path status=done"),
            "{extra:?} should still run Fast-Path"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "{extra:?} must emit empty stdout"
        );
    }

    let env_silent = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .env("npm_config_loglevel", "silent")
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(env_silent.status.success());
    assert!(
        String::from_utf8_lossy(&env_silent.stderr).contains("[npm-reflink] fast-path status=done")
    );
    assert_eq!(String::from_utf8_lossy(&env_silent.stdout), "");

    // 2. `--quiet` on non-TTY prints normal summary line without `(npm-reflink)`.
    let quiet_out = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund", "--quiet"])
    .output()
    .unwrap();
    assert!(quiet_out.status.success());
    assert!(
        String::from_utf8_lossy(&quiet_out.stderr).contains("[npm-reflink] fast-path status=done")
    );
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
        let mut cmd = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            false,
        );
        if env_json {
            cmd.env("npm_config_json", "true");
        }
        let out = cmd.args(&args).output().unwrap();
        assert!(
            out.status.success(),
            "json mode ({args:?}, env={env_json}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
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
            let mut c = hooked_npm_cmd(
                proj.path(),
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                false,
            );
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
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "env-parity-fixture",
                "version": "1.2.3",
                "dependencies": { "prod-pkg": "^1.0.0" },
                "devDependencies": { "dev-pkg": "^1.0.0" },
                "scripts": { "postinstall": dump_script }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
            }))
            .unwrap(),
        )
        .unwrap();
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
        String::from_utf8_lossy(&vanilla_out.stderr)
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
        String::from_utf8_lossy(&hooked_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&hooked_out.stderr).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {}",
        String::from_utf8_lossy(&hooked_out.stderr)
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
            String::from_utf8_lossy(&v_out.stderr)
        );
        let h_out = hooked_npm_cmd(
            hooked_proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args([cmd, "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(
            h_out.status.success(),
            "hooked npm {cmd} failed: {}",
            String::from_utf8_lossy(&h_out.stderr)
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

        let h_stderr = String::from_utf8_lossy(&h_out.stderr);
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
    let ign_out = hooked_npm_cmd(
        ign_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(ign_out.status.success());
    assert!(
        String::from_utf8_lossy(&ign_out.stderr).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done with --ignore-scripts: {}",
        String::from_utf8_lossy(&ign_out.stderr)
    );
    assert!(!ign_proj.path().join("preinstall-state.json").exists());
}

#[test]
fn hook_workspace_lifecycle_scripts_fallback_and_ignore_scripts() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"ws-dep","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dep';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/ws-dep/-/ws-dep-1.0.0.tgz".to_owned(), dep_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let setup_ws_proj = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/pkg-a")).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "ws-prepare-root",
                "version": "1.0.0",
                "private": true,
                "workspaces": ["packages/*"],
                "dependencies": { "ws-dep": "^1.0.0" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("packages/pkg-a/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/pkg-a",
                "version": "1.0.0",
                "scripts": {
                    "prepare": "node -e \"require('node:fs').writeFileSync('prepared.txt', 'ready')\""
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "ws-prepare-root",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "ws-prepare-root",
                        "version": "1.0.0",
                        "workspaces": ["packages/*"],
                        "dependencies": { "ws-dep": "^1.0.0" }
                    },
                    "node_modules/@demo/pkg-a": {
                        "resolved": "packages/pkg-a",
                        "link": true
                    },
                    "node_modules/ws-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/ws-dep/-/ws-dep-1.0.0.tgz"),
                        "integrity": dep_int.to_sri(),
                        "license": "MIT"
                    },
                    "packages/pkg-a": {
                        "name": "@demo/pkg-a",
                        "version": "1.0.0"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    };

    let vanilla_proj = TempDir::new().unwrap();
    let hooked_proj = TempDir::new().unwrap();
    setup_ws_proj(vanilla_proj.path());
    setup_ws_proj(hooked_proj.path());

    // 1. Vanilla `npm ci` runs workspace `prepare` and creates `packages/pkg-a/prepared.txt`.
    let v_out = isolated_npm_cmd(vanilla_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        v_out.status.success(),
        "vanilla workspace npm ci failed: {}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    assert_eq!(
        fs::read_to_string(vanilla_proj.path().join("packages/pkg-a/prepared.txt")).unwrap(),
        "ready"
    );

    // 2. Hooked `npm ci` runs workspace `prepare` on the Fast-Path when lifecycle API is present
    //    (or falls back cleanly when the active npm lacks the lifecycle API).
    let h_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        h_out.status.success(),
        "hooked workspace npm ci failed: {}",
        String::from_utf8_lossy(&h_out.stderr)
    );
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
    if active_npm_has_lifecycle_api() {
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=done"),
            "expected Fast-Path done for workspace prepare, got: {h_stderr}"
        );
    } else {
        assert!(
            h_stderr.contains("reason=\"lifecycle-api-unavailable\""),
            "expected lifecycle-api-unavailable fallback, got: {h_stderr}"
        );
    }
    assert_eq!(
        fs::read_to_string(hooked_proj.path().join("packages/pkg-a/prepared.txt")).unwrap(),
        "ready",
        "hooked install must run workspace prepare script"
    );

    // 3. With `--ignore-scripts`, Fast-Path takes over without running workspace `prepare`.
    fs::remove_file(hooked_proj.path().join("packages/pkg-a/prepared.txt")).unwrap();
    let ign_out = hooked_npm_cmd(
        hooked_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        ign_out.status.success(),
        "hooked workspace npm ci --ignore-scripts failed: {}",
        String::from_utf8_lossy(&ign_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ign_out.stderr).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done with --ignore-scripts: {}",
        String::from_utf8_lossy(&ign_out.stderr)
    );
    assert!(
        hooked_proj
            .path()
            .join("node_modules/@demo/pkg-a")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !hooked_proj
            .path()
            .join("packages/pkg-a/prepared.txt")
            .exists()
    );

    // 4. Workspace with `binding.gyp` (and no explicit scripts) schedules an implicit `install`
    //    script unless `gypfile: false`.
    let gyp_proj = TempDir::new().unwrap();
    setup_ws_proj(gyp_proj.path());
    fs::write(
        gyp_proj.path().join("packages/pkg-a/package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "@demo/pkg-a",
            "version": "1.0.0"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(gyp_proj.path().join("packages/pkg-a/binding.gyp"), "{}\n").unwrap();

    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));
    let gyp_out = run_fast_path_cli(
        gyp_proj.path(),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert!(gyp_out.status.success());
    let gyp_json = parse_single_json_stdout(&gyp_out);
    assert_eq!(gyp_json["status"], "done");
    assert_eq!(
        gyp_json["scripts"],
        serde_json::json!(["node_modules/@demo/pkg-a"])
    );
    assert_eq!(gyp_json["scriptPlan"][0]["event"], "install");
    assert_eq!(gyp_json["scriptPlan"][0]["cwdRel"], "packages/pkg-a");
    assert_eq!(gyp_json["scriptPlan"][0]["isWorkspace"], true);

    // `gypfile: false` suppresses the implicit node-gyp rebuild.
    fs::write(
        gyp_proj.path().join("packages/pkg-a/package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "@demo/pkg-a",
            "version": "1.0.0",
            "gypfile": false
        }))
        .unwrap(),
    )
    .unwrap();
    let no_gyp_out = run_fast_path_cli(
        gyp_proj.path(),
        store.path(),
        cache.path(),
        scratch.path(),
        fake_rt,
        &["--command", "ci", "--", "--no-audit"],
        false,
    );
    assert!(no_gyp_out.status.success());
    let no_gyp_json = parse_single_json_stdout(&no_gyp_out);
    assert_eq!(no_gyp_json["status"], "done");
    assert_eq!(no_gyp_json["scripts"], serde_json::json!([]));
    assert!(no_gyp_json.get("scriptPlan").is_none());
}

/// On npm releases whose private lifecycle API differs (npm 10.0.0 ships
/// `lib/utils/exit-handler.js`, not `lib/cli/exit-handler.js`), a project with enabled root
/// lifecycle scripts must fall back before the Fast-Path mutates `node_modules`, and vanilla npm
/// must run the scripts. With effective `ignore-scripts` the Fast-Path still runs. Simulated by copying the active npm and renaming `lib/cli/exit-handler.js` (npm's own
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
    let proj = TempDir::new().unwrap();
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

    let log = proj.path().join("scripts.log");
    let log_str = log.to_string_lossy().replace('\\', "/");
    let _reg = create_warm_fixture(
        proj.path(),
        cache.path(),
        serde_json::json!({
            "postinstall": format!(
                "node -e \"require('node:fs').appendFileSync('{log_str}', 'postinstall:' + process.env.npm_command + '\\n')\""
            )
        }),
    );

    let run_old_npm = |args: &[&str]| {
        let npm_cmd = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        let mut cmd = Command::new("node");
        cmd.current_dir(proj.path());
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
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    // 1. Scripts enabled: Rust falls back before materialization and vanilla npm runs them.
    let stderr = run_old_npm(&["ci", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("reason=\"root-lifecycle-script\""),
        "expected root-lifecycle-script fallback before materialization, got: {stderr}"
    );
    assert!(
        !stderr.contains("[npm-reflink] fast-path status=done"),
        "Fast-Path must not publish when root scripts cannot run: {stderr}"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "postinstall:ci\n");
    assert!(proj.path().join("node_modules/alpha-pkg").is_dir());

    // 2. Effective `ignore-scripts`: no lifecycle API is needed, so the Fast-Path takes over.
    fs::remove_dir_all(proj.path().join("node_modules")).unwrap();
    let stderr = run_old_npm(&["ci", "--ignore-scripts", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path with --ignore-scripts, got: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "postinstall:ci\n",
        "--ignore-scripts must not run root scripts"
    );
    assert!(proj.path().join("node_modules/alpha-pkg").is_dir());
}

#[test]
fn hook_missing_lifecycle_api_falls_back_on_dep_scripts_and_accelerates_ignore_scripts() {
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
    let proj = TempDir::new().unwrap();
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

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep-script-only","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('ran.txt','yes')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let mut routes = BTreeMap::new();
    routes.insert(
        "/dep-script-only/-/dep-script-only-1.0.0.tgz".to_owned(),
        dep_tgz,
    );
    let reg = LocalTarballRegistry::start(routes);

    fs::write(
        proj.path().join(".npmrc"),
        format!("registry={}/\n", reg.url("")),
    )
    .unwrap();
    fs::write(
        proj.path().join("package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "dep-only-legacy-api",
            "version": "1.0.0",
            "dependencies": { "dep-script-only": "^1.0.0" },
            "allowScripts": { "dep-script-only": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        proj.path().join("package-lock.json"),
        serde_json::to_string_pretty(&serde_json::json!({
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
                    "resolved": reg.url("/dep-script-only/-/dep-script-only-1.0.0.tgz"),
                    "integrity": dep_int.to_sri(),
                    "hasInstallScript": true,
                    "license": "MIT"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let run_old_npm = |args: &[&str]| {
        let npm_cmd = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        );
        let mut cmd = Command::new("node");
        cmd.current_dir(proj.path());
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
            "old npm failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    // 1. Dependency script enabled without lifecycle API -> falls back before materializing.
    let stderr = run_old_npm(&["ci", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("reason=\"lifecycle-api-unavailable\""),
        "expected lifecycle-api-unavailable fallback, got: {stderr}"
    );
    assert!(
        !stderr.contains("[npm-reflink] fast-path status=done"),
        "Fast-Path must not publish when dep scripts cannot run: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(proj.path().join("node_modules/dep-script-only/ran.txt")).unwrap(),
        "yes"
    );

    // 2. With `--ignore-scripts`, Fast-Path accelerates even without the lifecycle API.
    fs::remove_dir_all(proj.path().join("node_modules")).unwrap();
    let stderr = run_old_npm(&["ci", "--ignore-scripts", "--no-audit", "--no-fund"]);
    assert!(
        stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done with --ignore-scripts: {stderr}"
    );
    assert!(
        !proj
            .path()
            .join("node_modules/dep-script-only/ran.txt")
            .exists()
    );
}

#[test]
fn hook_script_policy_npm12_default_skip_approved_denied_and_ignore_scripts() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_script_policy_npm12_default_skip_approved_denied_and_ignore_scripts",
    ) {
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

    let mut routes = BTreeMap::new();
    routes.insert(
        "/alpha-builder/-/alpha-builder-1.0.0.tgz".to_owned(),
        alpha_tgz,
    );
    routes.insert(
        "/beta-builder/-/beta-builder-2.1.0.tgz".to_owned(),
        beta_tgz,
    );
    let reg = LocalTarballRegistry::start(routes);

    let write_proj = |dir: &Path, allow_scripts: Option<serde_json::Value>, extra_rc: &str| {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{extra_rc}", reg.url("")),
        )
        .unwrap();
        let mut pkg = serde_json::json!({
            "name": "policy-fixture",
            "version": "1.0.0",
            "dependencies": {
                "alpha-builder": "^1.0.0",
                "beta-builder": "^2.1.0"
            }
        });
        if let Some(allow) = allow_scripts {
            pkg["allowScripts"] = allow;
        }
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "policy-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "policy-fixture",
                        "version": "1.0.0",
                        "dependencies": {
                            "alpha-builder": "^1.0.0",
                            "beta-builder": "^2.1.0"
                        }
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
            }))
            .unwrap(),
        )
        .unwrap();
    };

    let read_effects = |dir: &Path| {
        (
            fs::read_to_string(dir.join("node_modules/alpha-builder/built.txt")).ok(),
            fs::read_to_string(dir.join("node_modules/beta-builder/built.txt")).ok(),
        )
    };

    // Case 1: Default (no allowScripts).
    let v1 = TempDir::new().unwrap();
    let h1 = TempDir::new().unwrap();
    write_proj(v1.path(), None, "");
    write_proj(h1.path(), None, "");
    let v1_out = isolated_npm_cmd(v1.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(v1_out.status.success());
    let h1_out = hooked_npm_cmd(
        h1.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        h1_out.status.success(),
        "hooked default ci failed: {}",
        String::from_utf8_lossy(&h1_out.stderr)
    );
    let h1_stderr = String::from_utf8_lossy(&h1_out.stderr);
    assert!(
        h1_stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done, got: {h1_stderr}"
    );
    assert_eq!(
        read_effects(h1.path()),
        read_effects(v1.path()),
        "default script effects must match vanilla npm {npm_major}"
    );
    if npm_major >= 12 {
        assert_eq!(read_effects(h1.path()), (None, None));
        let v1_stderr = String::from_utf8_lossy(&v1_out.stderr);
        for needle in [
            "2 packages had install scripts blocked because they are not covered by allowScripts:",
            "alpha-builder@1.0.0 (postinstall:",
            "beta-builder@2.1.0 (postinstall:",
            "Run `npm install-scripts ls` to review, or `npm install-scripts approve <pkg>` to allow.",
        ] {
            assert!(
                v1_stderr.contains(needle),
                "vanilla npm 12 stderr missing {needle:?}: {v1_stderr}"
            );
            assert!(
                h1_stderr.contains(needle),
                "hooked npm 12 stderr missing {needle:?}: {h1_stderr}"
            );
        }
    } else {
        assert_eq!(
            read_effects(h1.path()),
            (
                Some("alpha-1.0.0".to_owned()),
                Some("beta-2.1.0".to_owned())
            )
        );
    }

    // Case 2: Approved via disjunction (`alpha-builder@0.9.0 || 1.0.0`: true) + explicit deny (`beta-builder@2.1.0`: false).
    let v2 = TempDir::new().unwrap();
    let h2 = TempDir::new().unwrap();
    let allow = serde_json::json!({
        "alpha-builder@0.9.0 || 1.0.0": true,
        "beta-builder@2.1.0": false
    });
    write_proj(v2.path(), Some(allow.clone()), "");
    write_proj(h2.path(), Some(allow), "");
    let v2_out = isolated_npm_cmd(v2.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(v2_out.status.success());
    let h2_out = hooked_npm_cmd(
        h2.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(h2_out.status.success());
    let h2_stderr = String::from_utf8_lossy(&h2_out.stderr);
    assert!(h2_stderr.contains("[npm-reflink] fast-path status=done"));
    assert_eq!(
        read_effects(h2.path()),
        read_effects(v2.path()),
        "approved/denied script effects must match vanilla npm {npm_major}"
    );
    if script_policy {
        assert_eq!(
            read_effects(h2.path()),
            (Some("alpha-1.0.0".to_owned()), None)
        );
        assert!(
            !h2_stderr.contains("install-scripts"),
            "explicitly denied dep must not emit unreviewed warning: {h2_stderr}"
        );
    } else {
        // Without the Script Policy (npm 10, npm 11 before 11.16), `allowScripts` is ignored and
        // the denied dependency's script runs.
        assert_eq!(
            read_effects(h2.path()),
            (
                Some("alpha-1.0.0".to_owned()),
                Some("beta-2.1.0".to_owned())
            )
        );
    }

    // Case 3: `--dangerously-allow-all-scripts` runs both on npm 11.16+/12 with no warning.
    if script_policy {
        let v3 = TempDir::new().unwrap();
        let h3 = TempDir::new().unwrap();
        write_proj(v3.path(), None, "");
        write_proj(h3.path(), None, "");
        let v3_out = isolated_npm_cmd(v3.path(), scratch.path(), cache.path())
            .args([
                "ci",
                "--dangerously-allow-all-scripts",
                "--no-audit",
                "--no-fund",
            ])
            .output()
            .unwrap();
        assert!(v3_out.status.success());
        let h3_out = hooked_npm_cmd(
            h3.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args([
            "ci",
            "--dangerously-allow-all-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
        assert!(h3_out.status.success());
        let h3_stderr = String::from_utf8_lossy(&h3_out.stderr);
        assert!(h3_stderr.contains("[npm-reflink] fast-path status=done"));
        assert!(!h3_stderr.contains("install-scripts"));
        assert_eq!(
            read_effects(h3.path()),
            read_effects(v3.path()),
            "--dangerously-allow-all-scripts must match vanilla npm {npm_major}"
        );
        assert_eq!(
            read_effects(h3.path()),
            (
                Some("alpha-1.0.0".to_owned()),
                Some("beta-2.1.0".to_owned())
            )
        );
    }

    // Case 4: `.npmrc` `allow-scripts` approves a single dep on npm 12+.
    if npm_major >= 12 {
        let v4 = TempDir::new().unwrap();
        let h4 = TempDir::new().unwrap();
        write_proj(v4.path(), None, "allow-scripts = alpha-builder\n");
        write_proj(h4.path(), None, "allow-scripts = alpha-builder\n");
        let v4_out = isolated_npm_cmd(v4.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(v4_out.status.success());
        let h4_out = hooked_npm_cmd(
            h4.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(h4_out.status.success());
        assert!(
            String::from_utf8_lossy(&h4_out.stderr).contains("[npm-reflink] fast-path status=done")
        );
        assert_eq!(read_effects(h4.path()), read_effects(v4.path()));
        assert_eq!(
            read_effects(h4.path()),
            (Some("alpha-1.0.0".to_owned()), None)
        );
    }

    // Case 5: `--ignore-scripts` skips everything on all majors with no warning.
    let v5 = TempDir::new().unwrap();
    let h5 = TempDir::new().unwrap();
    write_proj(v5.path(), None, "");
    write_proj(h5.path(), None, "");
    let v5_out = isolated_npm_cmd(v5.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(v5_out.status.success());
    let h5_out = hooked_npm_cmd(
        h5.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(h5_out.status.success());
    let h5_stderr = String::from_utf8_lossy(&h5_out.stderr);
    assert!(h5_stderr.contains("[npm-reflink] fast-path status=done"));
    assert!(!h5_stderr.contains("install-scripts"));
    assert_eq!(read_effects(h5.path()), read_effects(v5.path()));
    assert_eq!(read_effects(h5.path()), (None, None));
}

#[test]
fn hook_script_policy_strict_mode_fallback_and_covered_fast_path() {
    if !assert_npm_available() {
        return;
    }
    if skip_without_npm_lifecycle_api(
        "hook_script_policy_strict_mode_fallback_and_covered_fast_path",
    ) {
        return;
    }

    let npm_major = npm_major_version().unwrap_or(11);
    let script_policy = active_npm_has_script_policy();
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"strict-dep","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node -e \"require('node:fs').writeFileSync('built.txt','strict-ok')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/strict-dep/-/strict-dep-1.0.0.tgz".to_owned(), dep_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let write_proj = |dir: &Path, allow_scripts: Option<serde_json::Value>| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        let mut pkg = serde_json::json!({
            "name": "strict-fixture",
            "version": "1.0.0",
            "dependencies": { "strict-dep": "^1.0.0" }
        });
        if let Some(allow) = allow_scripts {
            pkg["allowScripts"] = allow;
        }
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "strict-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "strict-fixture",
                        "version": "1.0.0",
                        "dependencies": { "strict-dep": "^1.0.0" }
                    },
                    "node_modules/strict-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/strict-dep/-/strict-dep-1.0.0.tgz"),
                        "integrity": dep_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    };

    // 1. Unreviewed dep under `--strict-allow-scripts`: falls back before mutating `node_modules`.
    let v_strict = TempDir::new().unwrap();
    let h_strict = TempDir::new().unwrap();
    write_proj(v_strict.path(), None);
    write_proj(h_strict.path(), None);

    let v_out = isolated_npm_cmd(v_strict.path(), scratch.path(), cache.path())
        .args(["ci", "--strict-allow-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_out = hooked_npm_cmd(
        h_strict.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--strict-allow-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();

    assert_eq!(
        h_out.status.code(),
        v_out.status.code(),
        "strict mode exit code must match vanilla npm {npm_major}"
    );
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
    if script_policy {
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=fallback"),
            "expected Fast-Path fallback under --strict-allow-scripts, got: {h_stderr}"
        );
        assert!(!h_out.status.success());
        assert!(
            h_stderr.contains("reason=\"strict-allow-scripts\""),
            "expected strict-allow-scripts fallback reason, got: {h_stderr}"
        );
        assert!(
            h_stderr.contains("ESTRICTALLOWSCRIPTS"),
            "expected vanilla npm ESTRICTALLOWSCRIPTS error on stderr, got: {h_stderr}"
        );
        assert!(
            !h_strict.path().join("node_modules/strict-dep").exists(),
            "fallback must not materialize node_modules before strict preflight fails"
        );
    } else {
        // npm 10 and npm 11 before 11.16 don't define `strict-allow-scripts`, so they install and
        // run the script like any other install, and so does the Fast-Path.
        assert!(
            v_out.status.success(),
            "vanilla npm {npm_major} must succeed"
        );
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=done"),
            "expected the Fast-Path on npm {npm_major}, got: {h_stderr}"
        );
        for dir in [v_strict.path(), h_strict.path()] {
            assert_eq!(
                fs::read_to_string(dir.join("node_modules/strict-dep/built.txt")).unwrap(),
                "strict-ok",
                "the postinstall must run under npm {npm_major} in {}",
                dir.display()
            );
        }
    }

    // 2. Covered dep under `--strict-allow-scripts` runs on the Fast-Path on npm 11.16+/12.
    if script_policy {
        let h_cov = TempDir::new().unwrap();
        write_proj(
            h_cov.path(),
            Some(serde_json::json!({ "strict-dep": true })),
        );
        let cov_out = hooked_npm_cmd(
            h_cov.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--strict-allow-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(
            cov_out.status.success(),
            "covered strict-allow-scripts failed: {}",
            String::from_utf8_lossy(&cov_out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&cov_out.stderr)
                .contains("[npm-reflink] fast-path status=done")
        );
        assert_eq!(
            fs::read_to_string(h_cov.path().join("node_modules/strict-dep/built.txt")).unwrap(),
            "strict-ok"
        );

        // 3. `--strict-allow-scripts --ignore-scripts` succeeds on Fast-Path without running scripts.
        let h_ign = TempDir::new().unwrap();
        write_proj(h_ign.path(), None);
        let ign_out = hooked_npm_cmd(
            h_ign.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args([
            "ci",
            "--strict-allow-scripts",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
        assert!(ign_out.status.success());
        assert!(
            String::from_utf8_lossy(&ign_out.stderr)
                .contains("[npm-reflink] fast-path status=done")
        );
        assert!(
            !h_ign
                .path()
                .join("node_modules/strict-dep/built.txt")
                .exists()
        );
    }
}

/// npm 11.2 to 11.15 has no Script Policy, so it warns `Unknown <source> config "<key>"` about each
/// Script Policy key it loads, once per layer, in load order; other npm releases say nothing about
/// them. A script-free Fast-Path never starts npm, and one with scripts loads npm without running
/// its command, which is where npm 11.10+ logs the warnings. Both must print npm's warnings as plain
/// npm does: same text, order and count, and none under `--loglevel=error`.
#[test]
fn hook_ignored_script_policy_keys_keep_npm_config_warnings() {
    if !assert_npm_available() {
        return;
    }
    let npm_major = npm_major_version().unwrap_or(11);
    let script_policy = active_npm_has_script_policy();
    let warns = active_npm_warns_unknown_config() && !script_policy;
    // npm 11.16+ rejects `--allow-scripts` in a project (`EALLOWSCRIPTS`).
    let cli_flags: &[&str] = if script_policy {
        &["--no-dangerously-allow-all-scripts"]
    } else {
        &[
            "--allow-scripts=plain-dep",
            "--no-dangerously-allow-all-scripts",
        ]
    };
    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"plain-dep","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'plain';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/plain-dep/-/plain-dep-1.0.0.tgz".to_owned(), dep_tgz);
    let reg = LocalTarballRegistry::start(routes);

    // A key in every layer the Fast-Path reads, two in the project `.npmrc` and in the
    // environment, each pair out of sorted order.
    let user_rc = scratch.path().join("policy-user.npmrc");
    fs::write(&user_rc, "allow-scripts-pin=true\n").unwrap();
    let write_proj = |dir: &Path, root_script: bool| {
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\nstrict-allow-scripts=false\nallow-scripts-pending=true\n",
                reg.url("")
            ),
        )
        .unwrap();
        let mut pkg = serde_json::json!({
            "name": "policy-warnings",
            "version": "1.0.0",
            "dependencies": { "plain-dep": "1.0.0" }
        });
        if root_script {
            pkg["scripts"] = serde_json::json!({
                "postinstall": "node -e \"require('node:fs').writeFileSync('ran.txt','')\""
            });
        }
        fs::write(dir.join("package.json"), pkg.to_string()).unwrap();
        let lock = serde_json::json!({
            "name": "policy-warnings",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "policy-warnings",
                    "version": "1.0.0",
                    "dependencies": { "plain-dep": "1.0.0" }
                },
                "node_modules/plain-dep": {
                    "version": "1.0.0",
                    "resolved": reg.url("/plain-dep/-/plain-dep-1.0.0.tgz"),
                    "integrity": dep_int.to_sri(),
                    "license": "MIT"
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };
    // `Command` passes its environment sorted, so `env` appends these two in npm's reading order:
    // the reverse of their keys' sorted order.
    let env_pairs = [
        ("NPM_CONFIG_STRICT_ALLOW_SCRIPTS", "false"),
        ("npm_config_allow_scripts_pin", "true"),
    ];
    let run = |dir: &Path, hooked: bool, args: &[&str]| -> Output {
        let mut base = if hooked {
            hooked_npm_cmd(
                dir,
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                true,
            )
        } else {
            isolated_npm_cmd(dir, scratch.path(), cache.path())
        };
        base.env("npm_config_userconfig", &user_rc)
            .args(args)
            .args(cli_flags);
        let mut cmd = Command::new("env");
        cmd.current_dir(dir);
        for (key, value) in base.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            };
        }
        for (key, _) in env_pairs {
            cmd.env_remove(key)
                .env_remove(key.to_ascii_lowercase())
                .env_remove(key.to_ascii_uppercase());
        }
        cmd.args(env_pairs.iter().map(|(k, v)| format!("{k}={v}")))
            .arg(base.get_program())
            .args(base.get_args());
        cmd.output().unwrap()
    };
    let npm_text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|l| !l.starts_with("[npm-reflink]") && !l.starts_with("npm-reflink:"))
            .map(|l| match l.rfind(" in ") {
                Some(at) if l[at + 4..].ends_with('s') => format!("{} in T", &l[..at]),
                _ => l.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let hint = " See `npm help npmrc` for supported config options.";
    let expected = [
        r#"npm warn Unknown cli config "--allow-scripts"."#,
        r#"npm warn Unknown cli config "--dangerously-allow-all-scripts"."#,
        r#"npm warn Unknown env config "strict-allow-scripts"."#,
        r#"npm warn Unknown env config "allow-scripts-pin"."#,
        r#"npm warn Unknown project config "strict-allow-scripts"."#,
        r#"npm warn Unknown project config "allow-scripts-pending"."#,
        r#"npm warn Unknown user config "allow-scripts-pin"."#,
    ];

    let lifecycle_api = active_npm_has_lifecycle_api();
    // (label, root script, then each run's args and the Fast-Path status it takes where npm warns)
    type Steps<'a> = &'a [(&'a [&'a str], &'a str)];
    let cases: [(&str, bool, Steps<'_>); 3] = [
        (
            "script-free",
            false,
            &[
                (&["ci", "--no-audit", "--no-fund"], "done"),
                (&["install", "--no-audit", "--no-fund"], "noop"),
            ],
        ),
        (
            "script-free, loglevel error",
            false,
            &[(
                &["ci", "--no-audit", "--no-fund", "--loglevel=error"],
                "done",
            )],
        ),
        (
            "root postinstall",
            true,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
    ];
    for (label, root_script, steps) in cases {
        if root_script && !lifecycle_api {
            eprintln!("skipping {label}: active npm lacks the lifecycle API");
            continue;
        }
        let v = TempDir::new().unwrap();
        let h = TempDir::new().unwrap();
        write_proj(v.path(), root_script);
        write_proj(h.path(), root_script);
        for &(args, status) in steps {
            let what = format!("npm {npm_major}, {label}: npm {}", args.join(" "));
            let v_out = run(v.path(), false, args);
            let h_out = run(h.path(), true, args);
            let h_stderr = String::from_utf8_lossy(&h_out.stderr).into_owned();
            let (v_text, h_text) = (npm_text(&v_out.stderr), npm_text(&h_out.stderr));
            assert!(v_out.status.success(), "{what}: plain npm failed: {v_text}");
            assert_eq!(
                h_out.status.code(),
                v_out.status.code(),
                "{what}: exit code\n{h_stderr}"
            );
            assert_eq!(h_text, v_text, "{what}: stderr\nhook stderr:\n{h_stderr}");
            assert_eq!(
                npm_text(&h_out.stdout),
                npm_text(&v_out.stdout),
                "{what}: stdout"
            );
            assert_trees_match_npm(
                &snapshot_tree(&v.path().join("node_modules")),
                &snapshot_tree(&h.path().join("node_modules")),
                npm_major < 11,
            );
            if !warns {
                continue;
            }
            // npm 11.2 to 11.15: the Fast-Path takes it, and plain npm's warnings are the ones
            // expected, so equal output is not two empty outputs.
            assert!(
                h_stderr.contains(&format!("fast-path status={status}")),
                "{what}: expected the Fast-Path ({status}): {h_stderr}"
            );
            if args.contains(&"--loglevel=error") {
                assert_eq!(v_text, "", "{what}: plain npm stderr");
                continue;
            }
            let with_hint = v_text.contains(hint);
            let want = expected
                .iter()
                .map(|line| {
                    let line = line.replace(
                        "\".",
                        "\". This will stop working in the next major version of npm.",
                    );
                    if with_hint && !line.contains(" cli config ") {
                        format!("{line}{hint}")
                    } else {
                        line
                    }
                })
                .collect::<Vec<_>>();
            let got = v_text
                .lines()
                .filter(|l| l.starts_with("npm warn Unknown "))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(got, want, "{what}: plain npm's warnings");
        }
        if root_script {
            assert!(
                h.path().join("ran.txt").is_file(),
                "{label}: postinstall ran"
            );
        }
    }
}

/// npm 11.2+ and 12 warn about any unknown key in `.npmrc` or `npm_config_*` (with different
/// ordering, `env` wording, and `strict-npmrc` handling in npm 12), across both script-free
/// Fast-Path installs and installs where scripts load npm without running `validateCli`.
#[test]
fn hook_unknown_config_warnings_match_npm() {
    if !assert_npm_available() {
        return;
    }
    let npm_major = npm_major_version().unwrap_or(11);
    let warns = active_npm_warns_unknown_config();
    let has_validate_cli = active_npm_has_validate_cli();
    let lifecycle_api = active_npm_has_lifecycle_api();

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"plain-dep","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'plain';\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/plain-dep/-/plain-dep-1.0.0.tgz".to_owned(), dep_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let user_rc = scratch.path().join("unknown-user.npmrc");
    fs::write(&user_rc, "user-unknown-key=yes\n").unwrap();
    let empty_user_rc = scratch.path().join("empty-user.npmrc");
    fs::write(&empty_user_rc, "").unwrap();
    let write_proj = |dir: &Path, root_script: bool, npmrc_extra: &str| {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{npmrc_extra}", reg.url("")),
        )
        .unwrap();
        let mut pkg = serde_json::json!({
            "name": "unknown-warnings",
            "version": "1.0.0",
            "dependencies": { "plain-dep": "1.0.0" }
        });
        if root_script {
            pkg["scripts"] = serde_json::json!({
                "postinstall": "node -e \"require('node:fs').writeFileSync('ran.txt','')\""
            });
        }
        fs::write(dir.join("package.json"), pkg.to_string()).unwrap();
        let lock = serde_json::json!({
            "name": "unknown-warnings",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "unknown-warnings",
                    "version": "1.0.0",
                    "dependencies": { "plain-dep": "1.0.0" }
                },
                "node_modules/plain-dep": {
                    "version": "1.0.0",
                    "resolved": reg.url("/plain-dep/-/plain-dep-1.0.0.tgz"),
                    "integrity": dep_int.to_sri(),
                    "license": "MIT"
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    // Unsorted `process.env` order: `z` must come before `a` and scoped nerf-dart keys work. npm
    // collects these in a plain object, which lists the array-index key `1` first.
    let env_pairs = [
        ("npm_config_env_unknown_z", "1"),
        ("npm_config_env_unknown_a", "1"),
        ("npm_config_//registry.npmjs.org/:env_nerf", "x"),
        ("npm_config_local_prefix", "/x"),
        ("npm_config_1", "1"),
    ];
    let run = |dir: &Path,
               hooked: bool,
               userconfig: &Path,
               extra_env: &[(&str, &str)],
               args: &[&str]|
     -> Output {
        let mut base = if hooked {
            hooked_npm_cmd(
                dir,
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                true,
            )
        } else {
            isolated_npm_cmd(dir, scratch.path(), cache.path())
        };
        base.env("npm_config_userconfig", userconfig).args(args);
        let mut cmd = Command::new("env");
        cmd.current_dir(dir);
        for (key, value) in base.get_envs() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            };
        }
        let pairs = env_pairs.iter().chain(extra_env);
        for (key, _) in pairs.clone() {
            cmd.env_remove(key)
                .env_remove(key.to_ascii_lowercase())
                .env_remove(key.to_ascii_uppercase());
        }
        cmd.args(pairs.map(|(k, v)| format!("{k}={v}")))
            .arg(base.get_program())
            .args(base.get_args());
        cmd.output().unwrap()
    };
    let normalize_stderr = |bytes: &[u8], dir: &Path| {
        let dir_str = dir.to_string_lossy();
        let canonical = fs::canonicalize(dir).unwrap();
        let can_str = canonical.to_string_lossy();
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|l| {
                !l.starts_with("[npm-reflink]")
                    && !l.starts_with("npm-reflink:")
                    && !l.starts_with("npm error A complete log")
            })
            .map(|l| {
                let l = l
                    .replace(can_str.as_ref(), "<DIR>")
                    .replace(dir_str.as_ref(), "<DIR>");
                match l.rfind(" in ") {
                    Some(at) if l[at + 4..].ends_with('s') => format!("{} in T", &l[..at]),
                    _ => l,
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // `ini` moves `[dotted.section]` under a new top-level `dotted`, after `plain-section`, and
    // keeps `[escaped\.section]` as the key `escaped.section`. `[a.b.c]` nests beside the `null`
    // in `[unrelated]`, which doesn't throw. `[unrelated.custom.0]` replaces an array element,
    // and `[sparse]` leaves holes in the unknown `sparse`. Sections go last: keys after one
    // belong to it.
    let default_npmrc = if has_validate_cli {
        "some-unknown-key=1\n\
         //registry.npmjs.org/:_authToken=tok\n\
         //registry.npmjs.org/:unknown-nerf=abc\n\
         silent=true\n\
         cleared[]=a\n\
         cleared.length=null\n\
         sparse[]=a\n\
         shrinkwrap=false\n\
         [dotted.section]\n\
         x=1\n\
         [plain-section]\n\
         [escaped\\.section]\n\
         [unrelated]\n\
         x=null\n\
         custom[]=a\n\
         [a.b.c]\n\
         [unrelated.custom.0]\n\
         [sparse]\n\
         3=b\n"
    } else {
        "some-unknown-key=1\n\
         //registry.npmjs.org/:_authToken=tok\n\
         //registry.npmjs.org/:unknown-nerf=abc\n\
         silent=true\n\
         cleared[]=a\n\
         cleared.length=null\n\
         sparse[]=a\n\
         [dotted.section]\n\
         x=1\n\
         [plain-section]\n\
         [escaped\\.section]\n\
         [unrelated]\n\
         x=null\n\
         custom[]=a\n\
         [a.b.c]\n\
         [unrelated.custom.0]\n\
         [sparse]\n\
         3=b\n"
    };

    type Steps<'a> = &'a [(&'a [&'a str], &'a str)];
    type Env<'a> = &'a [(&'a str, &'a str)];
    let cases: [(&str, bool, &Path, &str, Env<'_>, bool, Steps<'_>); 8] = [
        (
            "script-free",
            false,
            &user_rc,
            default_npmrc,
            &[],
            true,
            &[
                (&["ci", "--no-audit", "--no-fund"], "done"),
                (&["install", "--no-audit", "--no-fund"], "noop"),
            ],
        ),
        (
            "script-free, loglevel error",
            false,
            &user_rc,
            default_npmrc,
            &[],
            true,
            &[(
                &["ci", "--no-audit", "--no-fund", "--loglevel=error"],
                "done",
            )],
        ),
        (
            "root postinstall",
            true,
            &user_rc,
            default_npmrc,
            &[],
            true,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
        (
            "strict-npmrc with known files and env unknown",
            false,
            &empty_user_rc,
            "strict-npmrc=true\n",
            &[],
            true,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
        (
            "strict-npmrc with unknown file key",
            false,
            &user_rc,
            "strict-npmrc=true\nsome-unknown-key=1\n",
            &[],
            !has_validate_cli,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
        // npm takes the `strict-npmrc` alias that comes last in `process.env`.
        (
            "conflicting strict-npmrc env aliases, true last",
            false,
            &user_rc,
            "some-unknown-key=1\n",
            &[
                ("npm_config_strict_npmrc", "false"),
                ("NPM_CONFIG_STRICT_NPMRC", "true"),
            ],
            !has_validate_cli,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
        (
            "conflicting strict-npmrc env aliases, false last",
            false,
            &user_rc,
            "some-unknown-key=1\n",
            &[
                ("NPM_CONFIG_STRICT_NPMRC", "true"),
                ("npm_config_strict_npmrc", "false"),
            ],
            true,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
        // `ini` replaces `ignore-scripts=true` with the section object, which npm reads as true.
        (
            "ignore-scripts replaced by a section",
            true,
            &user_rc,
            "ignore-scripts=true\n[ignore-scripts.more]\n",
            &[],
            true,
            &[(&["ci", "--no-audit", "--no-fund"], "done")],
        ),
    ];

    for (label, root_script, case_user_rc, npmrc_extra, extra_env, expect_fast_path, steps) in cases
    {
        if root_script && !lifecycle_api {
            eprintln!("skipping {label}: active npm lacks the lifecycle API");
            continue;
        }
        let v = TempDir::new().unwrap();
        let h = TempDir::new().unwrap();
        write_proj(v.path(), root_script, npmrc_extra);
        write_proj(h.path(), root_script, npmrc_extra);
        for &(args, status) in steps {
            let what = format!("npm {npm_major}, {label}: npm {}", args.join(" "));
            let v_out = run(v.path(), false, case_user_rc, extra_env, args);
            let h_out = run(h.path(), true, case_user_rc, extra_env, args);
            let h_stderr = String::from_utf8_lossy(&h_out.stderr).into_owned();
            let v_text = normalize_stderr(&v_out.stderr, v.path());
            let h_text = normalize_stderr(&h_out.stderr, h.path());
            assert_eq!(
                h_out.status.code(),
                v_out.status.code(),
                "{what}: exit code\nv stderr:\n{v_text}\nhook stderr:\n{h_stderr}"
            );
            assert_eq!(h_text, v_text, "{what}: stderr\nhook stderr:\n{h_stderr}");
            let normalize_stdout = |bytes: &[u8]| {
                String::from_utf8_lossy(bytes)
                    .lines()
                    .map(|l| match l.rfind(" in ") {
                        Some(at) if l[at + 4..].ends_with('s') => format!("{} in T", &l[..at]),
                        _ => l.to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            assert_eq!(
                normalize_stdout(&h_out.stdout),
                normalize_stdout(&v_out.stdout),
                "{what}: stdout"
            );
            assert_trees_match_npm(
                &snapshot_tree(&v.path().join("node_modules")),
                &snapshot_tree(&h.path().join("node_modules")),
                npm_major < 11,
            );
            if expect_fast_path {
                assert!(
                    h_stderr.contains(&format!("fast-path status={status}")),
                    "{what}: expected Fast-Path ({status}): {h_stderr}"
                );
            } else {
                assert!(
                    h_stderr.contains("fast-path status=fallback"),
                    "{what}: expected Fast-Path fallback: {h_stderr}"
                );
            }
            if warns
                && expect_fast_path
                && !args.contains(&"--loglevel=error")
                && npmrc_extra == default_npmrc
            {
                assert!(
                    v_text.contains("npm warn Unknown project config \"some-unknown-key\""),
                    "{what}: expected unknown project warning in plain npm: {v_text}"
                );
                assert!(
                    v_text.contains("npm warn Unknown env config \"env-unknown-z\""),
                    "{what}: expected unknown env warning in plain npm: {v_text}"
                );
                assert!(
                    v_text.contains("npm warn Unknown project config \"escaped.section\""),
                    "{what}: expected escaped section warning in plain npm: {v_text}"
                );
            }
        }
        if root_script {
            let ran = !npmrc_extra.contains("ignore-scripts");
            assert_eq!(
                v.path().join("ran.txt").is_file(),
                ran,
                "{label}: plain npm ran postinstall"
            );
            assert_eq!(
                h.path().join("ran.txt").is_file(),
                ran,
                "{label}: hook ran postinstall"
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

    let setup_opt_proj = |dir: &Path, blank_line: bool| {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        // Tabs and CRLF, which npm renders the Hidden Lockfile with, and which the prune step
        // after the optional failure must keep. With `blank_line`, a whitespace-only line after
        // the `{` puts a line break into the indent npm infers, which npm expands with the rest.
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
        let package_json = if blank_line {
            package_json.replacen("{\r\n", "{\r\n \r\n", 1)
        } else {
            package_json
        };
        fs::write(dir.join("package.json"), package_json).unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
            }))
            .unwrap(),
        )
        .unwrap();
    };

    for (blank_line, hidden_head) in [
        (false, "{\r\n\t\"name\": \"opt-fail-fixture\","),
        (true, "{\r\n \r\r\n\t\"name\": \"opt-fail-fixture\","),
    ] {
        let v_opt = TempDir::new().unwrap();
        let h_opt = TempDir::new().unwrap();
        setup_opt_proj(v_opt.path(), blank_line);
        setup_opt_proj(h_opt.path(), blank_line);

        let v_out = isolated_npm_cmd(v_opt.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            v_out.status.success(),
            "vanilla optional failure should exit 0: {}",
            String::from_utf8_lossy(&v_out.stderr)
        );

        let h_out = hooked_npm_cmd(
            h_opt.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(
            h_out.status.success(),
            "hooked optional failure must exit 0: {}",
            String::from_utf8_lossy(&h_out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&h_out.stderr).contains("[npm-reflink] fast-path status=done"),
            "expected Fast-Path done: {}",
            String::from_utf8_lossy(&h_out.stderr)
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
            "Hidden Lockfile bytes differ after the optional failure (blank line: {blank_line})"
        );
    }

    // Part B: Failing required dep exits non-zero with exact exit code and no summary line.
    let v_req = TempDir::new().unwrap();
    let h_req = TempDir::new().unwrap();
    for dir in [v_req.path(), h_req.path()] {
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "req-fail-fixture",
                "version": "1.0.0",
                "dependencies": { "required-bad": "^1.0.0" },
                "allowScripts": { "required-bad": true }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let v_req_out = isolated_npm_cmd(v_req.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_req_out = hooked_npm_cmd(
        h_req.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_eq!(v_req_out.status.code(), Some(37));
    assert_eq!(h_req_out.status.code(), Some(37));
    assert!(
        String::from_utf8_lossy(&h_req_out.stderr).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done before the failing script: {}",
        String::from_utf8_lossy(&h_req_out.stderr)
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
    let h_retry = hooked_npm_cmd(
        h_req.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert_eq!(v_retry.status.code(), Some(37));
    assert_eq!(
        h_retry.status.code(),
        Some(37),
        "hooked retry must rerun the failing script like vanilla npm: {}",
        String::from_utf8_lossy(&h_retry.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&h_retry.stderr).contains("status=noop"),
        "a retry after a failed build must not be a no-op: {}",
        String::from_utf8_lossy(&h_retry.stderr)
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
        fs::write(
            dir.join("packages/ws/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "ws",
                "version": "1.0.0",
                "bin": { "ws-tool": "ws.js" },
                "scripts": { "prepare": "node make.js" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("packages/ws/make.js"),
            "require('node:fs').writeFileSync('ws.js', \"#!/usr/bin/env node\\nconsole.log('ws')\\n\");\n",
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "gen-bin-fixture",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "gen-bin": "^1.0.0" },
                "allowScripts": { "gen-bin": true },
                "scripts": { "postinstall": "gen-tool > root-gen.txt && ws-tool > root-ws.txt" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
            }))
            .unwrap(),
        )
        .unwrap();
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
        String::from_utf8_lossy(&v_out.stderr)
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
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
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

    let (dep_a_tgz, dep_a_int) = build_tgz(&[(
        "package.json",
        serde_json::to_string(&dep_a_pkg).unwrap().as_bytes(),
        0o644,
    )]);
    let (dep_b_tgz, dep_b_int) = build_tgz(&[(
        "package.json",
        serde_json::to_string(&dep_b_pkg).unwrap().as_bytes(),
        0o644,
    )]);
    let (nested_c_tgz, nested_c_int) = build_tgz(&[(
        "package.json",
        serde_json::to_string(&nested_c_pkg).unwrap().as_bytes(),
        0o644,
    )]);
    let (gyp_dep_tgz, gyp_dep_int) = build_tgz(&[
        (
            "package.json",
            serde_json::to_string(&gyp_dep_pkg).unwrap().as_bytes(),
            0o644,
        ),
        ("binding.gyp", b"{}\n", 0o644),
    ]);
    let (husky_tgz, husky_int) = build_tgz(&[
        (
            "package.json",
            serde_json::to_string(&husky_pkg).unwrap().as_bytes(),
            0o644,
        ),
        (
            "bin.js",
            b"#!/usr/bin/env node\n\
              const fs = require('node:fs');\n\
              fs.writeFileSync('.husky-installed', 'hooks:' + process.argv.slice(2).join(','));\n\
              fs.appendFileSync(process.env.ORDER_LOG, 'root:prepare:husky\\n');\n",
            0o755,
        ),
        (
            "fake-node-gyp.js",
            b"#!/usr/bin/env node\n\
              const fs = require('node:fs');\n\
              const logFile = process.env.ORDER_LOG;\n\
              if (logFile) fs.appendFileSync(logFile, 'gyp-dep:install:' + process.argv.slice(2).join(' ') + '\\n');\n\
              fs.writeFileSync('gyp-built.txt', 'rebuilt');\n",
            0o755,
        ),
    ]);

    write_cacache_blob(cache.path(), &dep_a_int, &dep_a_tgz);
    write_cacache_blob(cache.path(), &dep_b_int, &dep_b_tgz);
    write_cacache_blob(cache.path(), &nested_c_int, &nested_c_tgz);
    write_cacache_blob(cache.path(), &gyp_dep_int, &gyp_dep_tgz);
    write_cacache_blob(cache.path(), &husky_int, &husky_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/dep_a/-/dep_a-1.0.0.tgz".to_owned(), dep_a_tgz);
    routes.insert("/dep-b/-/dep-b-1.0.0.tgz".to_owned(), dep_b_tgz);
    routes.insert("/nested-c/-/nested-c-1.0.0.tgz".to_owned(), nested_c_tgz);
    routes.insert("/gyp-dep/-/gyp-dep-1.0.0.tgz".to_owned(), gyp_dep_tgz);
    routes.insert("/fake-husky/-/fake-husky-1.0.0.tgz".to_owned(), husky_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let setup_proj = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/ws-a")).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("packages/ws-a/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/ws-a",
                "version": "1.0.0",
                "scripts": {
                    "preinstall": log_cmd("ws-a"),
                    "prepare": log_cmd("ws-a"),
                    "install": log_cmd("ws-a"),
                    "postinstall": log_cmd("ws-a")
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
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
                        "integrity": dep_b_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/dep_a": {
                        "version": "1.0.0",
                        "resolved": reg.url("/dep_a/-/dep_a-1.0.0.tgz"),
                        "integrity": dep_a_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT",
                        "dependencies": { "nested-c": "^1.0.0" }
                    },
                    "node_modules/dep_a/node_modules/nested-c": {
                        "version": "1.0.0",
                        "resolved": reg.url("/nested-c/-/nested-c-1.0.0.tgz"),
                        "integrity": nested_c_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/fake-husky": {
                        "version": "1.0.0",
                        "resolved": reg.url("/fake-husky/-/fake-husky-1.0.0.tgz"),
                        "integrity": husky_int.to_sri(),
                        "license": "MIT",
                        "bin": {
                            "fake-husky": "bin.js",
                            "node-gyp": "fake-node-gyp.js"
                        }
                    },
                    "node_modules/gyp-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/gyp-dep/-/gyp-dep-1.0.0.tgz"),
                        "integrity": gyp_dep_int.to_sri(),
                        "license": "MIT"
                    },
                    "packages/ws-a": {
                        "name": "@demo/ws-a",
                        "version": "1.0.0"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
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
        String::from_utf8_lossy(&v_out.stderr)
    );

    let h_out = hooked_npm_cmd(
        h_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .env("ORDER_LOG", &h_log)
    .args(["ci", "--foreground-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        h_out.status.success(),
        "hooked ordering ci failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&h_out.stdout),
        String::from_utf8_lossy(&h_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&h_out.stderr).contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {}",
        String::from_utf8_lossy(&h_out.stderr)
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
    let h_bg_out = hooked_npm_cmd(
        h_proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        false,
    )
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
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "overlap-fixture",
            "version": "1.0.0",
            "dependencies": { "gated-bad": "^1.0.0" },
            "allowScripts": { "gated-bad": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("package-lock.json"),
        serde_json::to_string_pretty(&serde_json::json!({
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
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. First install publishes, then blocks inside the required dependency script.
    let mut first = hooked_npm_cmd(
        dir,
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    );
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
    let second = hooked_npm_cmd(
        dir,
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let second_stderr = String::from_utf8_lossy(&second.stderr);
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
    let first_stderr = String::from_utf8_lossy(&first.stderr);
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
/// when it loads to run dependency scripts, and none below `warn`. npm prints them as extractions
/// finish, so only the set is compared.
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
        fs::write(
            dir.path().join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "depr",
                "version": "1.0.0",
                "dependencies": deps,
                "allowScripts": { "builder": true }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.path().join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "depr",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": lock_packages
            }))
            .unwrap(),
        )
        .unwrap();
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
        assert!(
            vanilla.status.success(),
            "{}",
            String::from_utf8_lossy(&vanilla.stderr)
        );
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
        let stderr = String::from_utf8_lossy(&hooked.stderr);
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
            String::from_utf8_lossy(&quiet.stderr)
        );

        // On a TTY the install UI lists them under its summary instead.
        #[cfg(unix)]
        {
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

        // On npm's path, npm prints its own warnings and summary off a TTY...
        if with_scripts {
            continue;
        }
        let npm_path = |dir: &Path| {
            let mut c = hooked_npm_cmd(
                dir,
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                false,
            );
            c.env("NO_COLOR", "1").args(["--no-audit", "--no-fund"]);
            c
        };
        let piped_dir = project(false);
        let piped = npm_path(piped_dir.path())
            .env("NPM_REFLINK_FAST_PATH", "0")
            .arg("ci")
            .output()
            .unwrap();
        assert!(piped.status.success());
        assert_eq!(deprecated_lines(&piped.stderr), expected);
        let piped_out = String::from_utf8_lossy(&piped.stdout);
        assert!(
            piped_out.contains("added 3 packages"),
            "npm's summary off a TTY: {piped_out:?}"
        );

        // ...and on a TTY the install UI replaces them, saying why npm installed.
        #[cfg(unix)]
        {
            let tty_dir = project(false);
            let mut ci = npm_path(tty_dir.path());
            ci.env("NPM_REFLINK_FAST_PATH", "0").arg("ci");
            let mut install = npm_path(tty_dir.path());
            install.arg("install");
            let Some(out) = run_in_pty(&ci) else {
                continue;
            };
            assert!(out.status.success());
            let text = String::from_utf8_lossy(&out.stdout);
            for line in [
                "npm-reflink v",
                " · via npm",
                "↳ fast path off (NPM_REFLINK_FAST_PATH=0)",
                "+ fine@1.0.0",
                "+ old-api@1.0.0",
                "3 packages installed [",
            ] {
                assert!(text.contains(line), "npm-path UI lacks {line:?}: {text:?}");
            }
            for line in &ui_lines {
                assert!(
                    text.contains(line.as_str()),
                    "npm-path UI lacks {line:?}: {text:?}"
                );
            }
            assert!(
                !text.contains("npm warn deprecated") && !text.contains("added 3 packages"),
                "the UI replaces npm's warnings and summary: {text:?}"
            );
            assert!(
                !text.contains("+ old-nested"),
                "only direct dependencies are listed: {text:?}"
            );

            // A Fast-Path that falls back says so: here `npm install` over a changed tree.
            fs::remove_dir_all(tty_dir.path().join("node_modules/fine")).unwrap();
            let out = run_in_pty(&install).expect("pty");
            assert!(out.status.success());
            let text = String::from_utf8_lossy(&out.stdout);
            for line in [
                "↳ fell back to npm: node_modules exists and needs changes",
                "+ fine@1.0.0",
                "1 package installed [",
            ] {
                assert!(text.contains(line), "fallback UI lacks {line:?}: {text:?}");
            }
            assert!(
                !text.contains("+ old-api"),
                "unchanged dependencies aren't listed: {text:?}"
            );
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
    fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "name": "ctrl-c-fixture",
            "version": "1.0.0",
            "dependencies": { "slow-build": "^1.0.0" },
            "allowScripts": { "slow-build": true }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("package-lock.json"),
        serde_json::to_string_pretty(&serde_json::json!({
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
        }))
        .unwrap(),
    )
    .unwrap();
    let started = gate.path().join("started");
    let hidden = dir.join("node_modules/.package-lock.json");

    // 1. Interrupt the install while the script runs, the way a terminal does: SIGINT to the
    //    whole foreground process group. The Build Cache is off so the script always runs.
    let mut first = hooked_npm_cmd(
        dir,
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    );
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
    let first_stderr = String::from_utf8_lossy(&first.stderr);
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
    let second = hooked_npm_cmd(
        dir,
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .env("NPM_REFLINK_TEST_GATE", gate.path())
    .env("NPM_REFLINK_BUILD_CACHE", "0")
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let second_stderr = String::from_utf8_lossy(&second.stderr);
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
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "dependencies": ranges
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "reify-ctrl-c",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages
            }))
            .unwrap(),
        )
        .unwrap();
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
    assert!(
        base.status.success(),
        "{}",
        String::from_utf8_lossy(&base.stderr)
    );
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
    let second_stderr = String::from_utf8_lossy(&second.stderr);
    assert!(second.status.success(), "{second_stderr}");
    assert_eq!(version_of("changer").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("added").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("@scope/extra").as_deref(), Some("1.0.0"));
    assert!(!nm.join("gone").exists(), "{second_stderr}");
}

/// Quotes `arg` for a POSIX shell the way `hook.cjs` `shellQuote` does.
#[cfg(unix)]
fn sh_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

// The printed command is replayed through `/bin/sh`.
#[cfg(unix)]
#[test]
fn hook_debug_fallback_lists_every_reason() {
    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let proj = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("multi-blocker"), proj.path());

    // npm itself fails on this project (`EOVERRIDE`, a Git dependency offline); only the hook's
    // lines matter. `git=false` keeps npm from reaching the network if it gets that far.
    let out = hooked_npm_cmd(
        proj.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .env("npm_config_git", "false")
    .args(["ci", "--offline", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "[npm-reflink] hook fallback: status=fallback reason=unsupported config \
             `bin-links=false`"
        ),
        "{stderr}"
    );
    // The hint names this npm and Node, so it works without npm on `PATH`.
    let (node_exec, npm_dir) = detect_active_npm_runtime().unwrap();
    let hint_start = "[npm-reflink] hook fallback: 10 reasons in all (`";
    let hint = stderr
        .split_once(hint_start)
        .and_then(|(_, rest)| rest.split_once("` lists every lockfile path):"))
        .map(|(hint, _)| hint.to_owned())
        .unwrap_or_else(|| panic!("no plan hint in {stderr}"));
    let expected = [
        "npm-reflink",
        "plan",
        "--all-reasons",
        "--json",
        "--node",
        node_exec.to_str().unwrap(),
        "--npm-dir",
        npm_dir.to_str().unwrap(),
        "--",
        "ci",
        "--offline",
        "--no-audit",
        "--no-fund",
    ]
    .map(sh_quote)
    .join(" ");
    assert_eq!(hint, expected, "{stderr}");
    assert!(
        stderr.contains(
            "[npm-reflink] hook fallback:   - missing integrity: no integrity memo, and no cached \
             packument: 7 lockfile entries: node_modules/no-meta-a, node_modules/no-meta-b, \
             node_modules/no-meta-c, node_modules/no-meta-d, node_modules/no-meta-e, and 2 more\n"
        ),
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("[npm-reflink] hook fallback:   - ").count(),
        4,
        "{stderr}"
    );

    // The printed command works as given, through a shell and without npm on `PATH`: it lists the
    // same 10 reasons. Quoted runtime paths with spaces stay one argument each.
    let args = hint.strip_prefix("npm-reflink ").unwrap();
    let plan = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(
            "exec {} {args}",
            sh_quote(bin_path().to_str().unwrap())
        ))
        .current_dir(proj.path())
        .env("PATH", "/nonexistent")
        .env("HOME", scratch.path())
        .env("npm_config_userconfig", scratch.path().join("empty.npmrc"))
        .env(
            "npm_config_globalconfig",
            scratch.path().join("empty-global.npmrc"),
        )
        .env("npm_config_cache", cache.path())
        .env("npm_config_git", "false")
        .env_remove("NODE_ENV")
        .env_remove("npm_config_omit")
        .env_remove("npm_config_include")
        .env_remove("npm_config_install_strategy")
        .output()
        .unwrap();
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(json["status"], "ineligible", "{json}");
    assert_eq!(json["reasons"].as_array().map(Vec::len), Some(10), "{json}");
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
/// modes, `.bin` links, and Hidden Lockfile) under umask `022`, umask `002`, and npm `umask`
/// config values.
#[cfg(unix)]
#[test]
fn hook_writable_entries_match_vanilla_npm_under_umasks_and_npm_umask() {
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
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let npm_major = npm_major_version().unwrap_or(11);
    let cases: &[(&str, Option<&str>)] = &[
        ("022", None),
        ("002", None),
        ("022", Some("0044")),
        ("002", Some("0022")),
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
            String::from_utf8_lossy(&v_out.stderr)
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
        let h_stderr = String::from_utf8_lossy(&h_out.stderr);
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

/// A Package Store holding both read-only and writable entries — plus entries left in states an
/// older build can produce (an unsealed read-only root `0o755`, and a writable entry whose root
/// an older build's `lookup` sealed to `0o555`) — materializes byte-for-byte like vanilla `npm ci`
/// and never hardlinks any writable entry file.
#[cfg(unix)]
#[test]
fn hook_mixed_store_and_legacy_entries_match_vanilla_npm() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use npm_reflink_core::{
        cacache::CacacheBridge,
        store::{Integrity, PlainCopier, Store, TreeCopier},
    };

    if !assert_npm_available() {
        return;
    }

    struct WritableCopier;
    impl TreeCopier for WritableCopier {
        fn copy_tree(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
            PlainCopier.copy_tree(src, dst)
        }
        fn supports_writable_entries(&self, _dir: &Path) -> bool {
            true
        }
    }

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let vanilla_022 = scratch.path().join("vanilla-022");
    let hooked_022 = scratch.path().join("hooked-022");
    let vanilla_002 = scratch.path().join("vanilla-002");
    let hooked_002 = scratch.path().join("hooked-002");
    let _registry = create_warm_fixtures_shared_registry(
        &[
            (&vanilla_022, serde_json::Value::Null),
            (&hooked_022, serde_json::Value::Null),
            (&vanilla_002, serde_json::Value::Null),
            (&hooked_002, serde_json::Value::Null),
        ],
        cache.path(),
    );

    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(vanilla_022.join("package-lock.json")).unwrap())
            .unwrap();
    let integrity_of = |pkg_path: &str| {
        Integrity::parse(lock["packages"][pkg_path]["integrity"].as_str().unwrap()).unwrap()
    };
    let alpha_int = integrity_of("node_modules/alpha-pkg");
    let beta_int = integrity_of("node_modules/beta-pkg");
    let tool_int = integrity_of("node_modules/@demo/tool");

    // Populate a mixed store before running npm:
    // 1. `alpha-pkg`: read-only entry left unsealed (0o755 root over 0o444 package.json).
    let ro_bridge = CacacheBridge::from_npm_cache(Store::new(store_dir.path()), cache.path());
    ro_bridge.ensure(&alpha_int).unwrap();
    let alpha_entry = Store::new(store_dir.path()).entry_path(&alpha_int);
    fs::set_permissions(&alpha_entry, fs::Permissions::from_mode(0o755)).unwrap();

    // 2. `beta-pkg`: writable entry in `v2/writable-packages` (0o755 root, 0o644 package.json).
    let rw_bridge = CacacheBridge::from_npm_cache(
        Store::with_copier(store_dir.path(), WritableCopier),
        cache.path(),
    );
    rw_bridge.ensure(&beta_int).unwrap();
    let beta_lookup = Store::new(store_dir.path()).lookup(&beta_int).unwrap();
    assert_eq!(
        beta_lookup.kind(),
        npm_reflink_core::store::EntryKind::Writable
    );
    let beta_entry = beta_lookup.path().to_path_buf();

    // 3. `@demo/tool`: writable entry whose root lost its `0o755` mode (0o555 root over writable
    //    contents, e.g. a restored store with altered modes).
    rw_bridge.ensure(&tool_int).unwrap();
    let tool_lookup = Store::new(store_dir.path()).lookup(&tool_int).unwrap();
    assert_eq!(
        tool_lookup.kind(),
        npm_reflink_core::store::EntryKind::Writable
    );
    let tool_entry = tool_lookup.path().to_path_buf();
    fs::set_permissions(&tool_entry, fs::Permissions::from_mode(0o555)).unwrap();

    let npm_major = npm_major_version().unwrap_or(11);
    for (umask, vanilla, hooked) in [
        ("022", &vanilla_022, &hooked_022),
        ("002", &vanilla_002, &hooked_002),
    ] {
        let v_out = npm_ci_under_umask(
            vanilla,
            scratch.path(),
            cache.path(),
            None,
            None,
            umask,
            None,
        );
        assert!(
            v_out.status.success(),
            "vanilla ({umask}): {}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        let h_out = npm_ci_under_umask(
            hooked,
            scratch.path(),
            cache.path(),
            Some(store_dir.path()),
            Some(&hook_path),
            umask,
            None,
        );
        let h_stderr = String::from_utf8_lossy(&h_out.stderr);
        assert!(h_out.status.success(), "hooked ({umask}): {h_stderr}");
        assert!(
            h_stderr.contains("fast-path status=done"),
            "expected Fast-Path ({umask}): {h_stderr}"
        );

        let v_tree = snapshot_tree(&vanilla.join("node_modules"));
        let h_tree = snapshot_tree(&hooked.join("node_modules"));
        assert_trees_match_npm(&v_tree, &h_tree, npm_major < 11);

        // Neither writable entry (`beta-pkg` nor legacy-sealed `@demo/tool`) may ever be
        // hardlinked into `node_modules`.
        assert_eq!(
            fs::symlink_metadata(beta_entry.join("package.json"))
                .unwrap()
                .nlink(),
            1
        );
        assert_eq!(
            fs::symlink_metadata(tool_entry.join("package.json"))
                .unwrap()
                .nlink(),
            1
        );
        assert_eq!(
            fs::symlink_metadata(hooked.join("node_modules/beta-pkg/package.json"))
                .unwrap()
                .nlink(),
            1
        );
        assert_eq!(
            fs::symlink_metadata(hooked.join("node_modules/@demo/tool/package.json"))
                .unwrap()
                .nlink(),
            1
        );
    }

    // Lookup re-sealed the interrupted read-only entry to 0o555 and left the writable entry at
    // 0o755. On a clonefile store, `alpha-pkg` was also lazily migrated into `v2/writable-packages`
    // while its read-only copy stayed in `v2/packages` for older builds.
    let mode_of = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode_of(&alpha_entry), 0o555);
    assert_eq!(mode_of(&beta_entry), 0o755);
    let clone_supported = cfg!(target_os = "macos")
        && npm_reflink_fs::probe(store_dir.path(), store_dir.path())
            .is_ok_and(|c| c.clone_supported);
    let alpha_writable = Store::new(store_dir.path())
        .entry_path_of(&alpha_int, npm_reflink_core::store::EntryKind::Writable);
    if clone_supported {
        assert!(
            alpha_writable.is_dir(),
            "expected lazy migration of alpha-pkg"
        );
        assert_eq!(mode_of(&alpha_writable), 0o755);
    } else {
        assert!(!alpha_writable.exists());
    }
}

/// Killing the binary partway through lazy migration (`NPM_REFLINK_TEST_FAULT=migrate-staged` or
/// `migrate-finalized`) leaves at most a staging directory in `v2/writable-packages`. Lookup keeps
/// serving the untouched read-only entry in `v2/packages`, and the next install completes migration
/// and matches vanilla npm.
#[cfg(all(target_os = "macos", debug_assertions))]
#[test]
fn fast_path_survives_kill_mid_migration() {
    use npm_reflink_core::{
        cacache::CacacheBridge,
        store::{EntryKind, Integrity, STAGING_PREFIX, Store},
    };

    if !assert_npm_available() {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    if !npm_reflink_fs::probe(store_dir.path(), store_dir.path()).is_ok_and(|c| c.clone_supported) {
        return;
    }

    let hook_path = write_isolated_hook(scratch.path());
    let vanilla = scratch.path().join("vanilla");
    let proj = scratch.path().join("proj");
    let _registry = create_warm_fixtures_shared_registry(
        &[
            (&vanilla, serde_json::Value::Null),
            (&proj, serde_json::Value::Null),
        ],
        cache.path(),
    );

    let v_out = npm_ci_under_umask(
        &vanilla,
        scratch.path(),
        cache.path(),
        None,
        None,
        "022",
        None,
    );
    assert!(
        v_out.status.success(),
        "vanilla: {}",
        String::from_utf8_lossy(&v_out.stderr)
    );

    // Pre-populate every package into `v2/packages` as read-only, as an older build would.
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(vanilla.join("package-lock.json")).unwrap())
            .unwrap();
    let ro_bridge = CacacheBridge::from_npm_cache(Store::new(store_dir.path()), cache.path());
    let mut integrities = Vec::new();
    for (k, v) in lock["packages"].as_object().unwrap() {
        if k.is_empty() {
            continue;
        }
        let int = Integrity::parse(v["integrity"].as_str().unwrap()).unwrap();
        ro_bridge.ensure(&int).unwrap();
        integrities.push(int);
    }

    let (node_exec, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");

    for fault in ["migrate-staged", "migrate-finalized"] {
        // Run `fast-path` directly with fault injection so the process exits with code 86
        // mid-migration without running destructors.
        let mut cmd = Command::new(bin_path());
        cmd.args(["fast-path", "--cwd"])
            .arg(&proj)
            .args(["--command", "ci", "--node"])
            .arg(&node_exec)
            .arg("--npm-dir")
            .arg(&npm_dir)
            .args(["--", "--ignore-scripts", "--no-audit", "--no-fund"])
            .env("HOME", scratch.path())
            .env("NPM_REFLINK_DIR", store_dir.path())
            .env("npm_config_cache", cache.path())
            .env("NPM_REFLINK_TEST_FAULT", fault);
        let killed = cmd.output().unwrap();
        assert_eq!(
            killed.status.code(),
            Some(86),
            "expected fault exit 86 for {fault}: stdout={} stderr={}",
            String::from_utf8_lossy(&killed.stdout),
            String::from_utf8_lossy(&killed.stderr)
        );
        // Every entry is still readable (either untouched in `v2/packages` or already migrated
        // before another thread hit the fault).
        let store = Store::new(store_dir.path());
        for int in &integrities {
            assert!(store.lookup(int).is_some(), "missing {int} after {fault}");
        }
        // At least one staging leftover was left in `v2/writable-packages` by the killed process.
        let staging_count: usize = fs::read_dir(store.writable_entries_dir())
            .into_iter()
            .flatten()
            .filter_map(|s| s.ok())
            .filter(|s| s.path().is_dir())
            .flat_map(|s| fs::read_dir(s.path()).into_iter().flatten())
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(STAGING_PREFIX))
            .count();
        assert!(
            staging_count > 0,
            "expected abandoned staging dir after {fault}"
        );

        // Reset `v2/writable-packages` staging/entries only? No — run the next real install
        // directly over the dirty store and prove it succeeds and completes migration.
        let h_out = npm_ci_under_umask(
            &proj,
            scratch.path(),
            cache.path(),
            Some(store_dir.path()),
            Some(&hook_path),
            "022",
            None,
        );
        let h_stderr = String::from_utf8_lossy(&h_out.stderr);
        assert!(h_out.status.success(), "recovery ({fault}): {h_stderr}");
        assert!(
            h_stderr.contains("fast-path status=done"),
            "expected Fast-Path recovery ({fault}): {h_stderr}"
        );
        let npm_major = npm_major_version().unwrap_or(11);
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join("node_modules")),
            &snapshot_tree(&proj.join("node_modules")),
            npm_major < 11,
        );
        for int in &integrities {
            let entry = store.lookup(int).unwrap();
            assert_eq!(entry.kind(), EntryKind::Writable);
            assert!(store.entry_path(int).is_dir());
        }
        // `collect_garbage` removes the abandoned staging directory (even when `migrate-staged`
        // left it with cloned `0o555` modes).
        let gc_report = npm_reflink_core::maintenance::collect_garbage(
            &store,
            &npm_reflink_core::maintenance::GcOptions {
                older_than: std::time::Duration::from_secs(30 * 86_400),
                now: std::time::SystemTime::now() + std::time::Duration::from_secs(2 * 3600),
                dry_run: false,
            },
        )
        .unwrap();
        assert!(gc_report.failures.is_empty(), "{:?}", gc_report.failures);
        assert!(
            !gc_report.stale_staging.is_empty(),
            "expected gc to remove abandoned staging dir for {fault}"
        );
        // Clean `v2/writable-packages` before testing the second fault step.
        fs::remove_dir_all(store.writable_entries_dir()).unwrap();
        fs::remove_dir_all(proj.join("node_modules")).unwrap();
    }
}

#[test]
fn real_npm_legacy_peer_deps_fast_path_and_fallback_parity() {
    if !assert_npm_available() {
        return;
    }

    let (host_tgz, host_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"peer-host","version":"1.0.0","peerDependencies":{"peer-lib":"^2.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'peer-host@1.0.0';\n", 0o644),
    ]);
    let (host_ok_tgz, host_ok_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"peer-host-ok","version":"1.0.0","peerDependencies":{"peer-lib":"^1.0.0"}}"#,
            0o644,
        ),
        (
            "index.js",
            b"module.exports = 'peer-host-ok@1.0.0';\n",
            0o644,
        ),
    ]);
    let (lib_tgz, lib_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"peer-lib","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'peer-lib@1.0.0';\n", 0o644),
    ]);

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        routes.insert(
            "/peer-host/-/peer-host-1.0.0.tgz".to_owned(),
            host_tgz.clone(),
        );
        routes.insert(
            "/peer-host-ok/-/peer-host-ok-1.0.0.tgz".to_owned(),
            host_ok_tgz.clone(),
        );
        routes.insert("/peer-lib/-/peer-lib-1.0.0.tgz".to_owned(), lib_tgz.clone());
        for (name, ver, tgz_path, int, extra) in [
            (
                "peer-host",
                "1.0.0",
                "/peer-host/-/peer-host-1.0.0.tgz",
                &host_int,
                serde_json::json!({"peerDependencies": {"peer-lib": "^2.0.0"}}),
            ),
            (
                "peer-host-ok",
                "1.0.0",
                "/peer-host-ok/-/peer-host-ok-1.0.0.tgz",
                &host_ok_int,
                serde_json::json!({"peerDependencies": {"peer-lib": "^1.0.0"}}),
            ),
            (
                "peer-lib",
                "1.0.0",
                "/peer-lib/-/peer-lib-1.0.0.tgz",
                &lib_int,
                serde_json::json!({}),
            ),
        ] {
            let mut v = serde_json::json!({
                "name": name,
                "version": ver,
                "dist": {
                    "tarball": format!("{base}{tgz_path}"),
                    "integrity": int.to_sri(),
                }
            });
            if let Some(obj) = extra.as_object() {
                for (k, val) in obj {
                    v[k] = val.clone();
                }
            }
            let pack = serde_json::json!({
                "name": name,
                "versions": { ver: v },
                "dist-tags": { "latest": ver },
            });
            routes.insert(format!("/{name}"), pack.to_string().into_bytes());
        }
        routes
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm_major = npm_major_version().unwrap_or(11);

    // 1. Project with `.npmrc` `legacy-peer-deps=true` and a transitive peer conflict takes the
    //    Fast-Path on `ci`, `install` (noop), and pre-command `--legacy-peer-deps ci`.
    let conflict_pkg = serde_json::json!({
        "name": "legacy-conflict",
        "version": "1.0.0",
        "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" }
    })
    .to_string();
    let conflict_lock = npm_lockfile_text(&serde_json::json!({
        "name": "legacy-conflict",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "legacy-conflict",
                "version": "1.0.0",
                "dependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" }
            },
            "node_modules/peer-host": {
                "version": "1.0.0",
                "resolved": reg.url("/peer-host/-/peer-host-1.0.0.tgz"),
                "integrity": host_int.to_sri(),
                "peerDependencies": { "peer-lib": "^2.0.0" }
            },
            "node_modules/peer-lib": {
                "version": "1.0.0",
                "resolved": reg.url("/peer-lib/-/peer-lib-1.0.0.tgz"),
                "integrity": lib_int.to_sri()
            }
        }
    }));

    let vanilla_a = TempDir::new().unwrap();
    let hooked_a = TempDir::new().unwrap();
    for dir in [vanilla_a.path(), hooked_a.path()] {
        fs::write(dir.join("package.json"), &conflict_pkg).unwrap();
        fs::write(dir.join("package-lock.json"), &conflict_lock).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}\nlegacy-peer-deps=true\n", reg.url("")),
        )
        .unwrap();
    }

    let v_out = isolated_npm_cmd(vanilla_a.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        v_out.status.success(),
        "vanilla ci failed: {}",
        String::from_utf8_lossy(&v_out.stderr)
    );

    let h_out = hooked_npm_cmd(
        hooked_a.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
    assert!(h_out.status.success(), "hooked ci failed: {h_stderr}");
    assert!(
        h_stderr.contains("fast-path status=done"),
        "expected Fast-Path done with legacy-peer-deps=true: {h_stderr}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla_a.path().join("node_modules")),
        &snapshot_tree(&hooked_a.path().join("node_modules")),
        npm_major < 11,
    );

    // Repeat `npm install` takes Fast-Path noop and leaves `package-lock.json` untouched.
    let noop_out = hooked_npm_cmd(
        hooked_a.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let noop_stderr = String::from_utf8_lossy(&noop_out.stderr);
    assert!(
        noop_out.status.success(),
        "hooked install noop failed: {noop_stderr}"
    );
    assert!(
        noop_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop with legacy-peer-deps=true: {noop_stderr}"
    );
    assert_eq!(
        fs::read_to_string(hooked_a.path().join("package-lock.json")).unwrap(),
        conflict_lock
    );

    // Pre-command `--legacy-peer-deps ci` without `.npmrc` setting also takes Fast-Path.
    fs::write(
        hooked_a.path().join(".npmrc"),
        format!("registry={}\n", reg.url("")),
    )
    .unwrap();
    let pre_out = hooked_npm_cmd(
        hooked_a.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "--legacy-peer-deps",
        "ci",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let pre_stderr = String::from_utf8_lossy(&pre_out.stderr);
    assert!(
        pre_out.status.success(),
        "pre-command ci failed: {pre_stderr}"
    );
    assert!(
        pre_stderr.contains("fast-path status=done"),
        "expected Fast-Path done on pre-command --legacy-peer-deps ci: {pre_stderr}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla_a.path().join("node_modules")),
        &snapshot_tree(&hooked_a.path().join("node_modules")),
        npm_major < 11,
    );

    // 2. Non-legacy lockfile containing a peer-only entry (`peer: true`) falls back under
    //    `--legacy-peer-deps` so npm's pruning/flag handling stays identical across npm 10/11/12.
    let peer_only_pkg = serde_json::json!({
        "name": "peer-only",
        "version": "1.0.0",
        "dependencies": { "peer-host-ok": "1.0.0" }
    })
    .to_string();
    let peer_only_lock = serde_json::json!({
        "name": "peer-only",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "peer-only",
                "version": "1.0.0",
                "dependencies": { "peer-host-ok": "1.0.0" }
            },
            "node_modules/peer-host-ok": {
                "version": "1.0.0",
                "resolved": reg.url("/peer-host-ok/-/peer-host-ok-1.0.0.tgz"),
                "integrity": host_ok_int.to_sri(),
                "peerDependencies": { "peer-lib": "^1.0.0" }
            },
            "node_modules/peer-lib": {
                "version": "1.0.0",
                "resolved": reg.url("/peer-lib/-/peer-lib-1.0.0.tgz"),
                "integrity": lib_int.to_sri(),
                "peer": true
            }
        }
    })
    .to_string();

    let vanilla_b = TempDir::new().unwrap();
    let hooked_b = TempDir::new().unwrap();
    for dir in [vanilla_b.path(), hooked_b.path()] {
        fs::write(dir.join("package.json"), &peer_only_pkg).unwrap();
        fs::write(dir.join("package-lock.json"), &peer_only_lock).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}\n", reg.url(""))).unwrap();
    }

    let vb_out = isolated_npm_cmd(vanilla_b.path(), scratch.path(), cache.path())
        .args([
            "ci",
            "--legacy-peer-deps",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    assert!(
        vb_out.status.success(),
        "vanilla peer-only ci failed: {}",
        String::from_utf8_lossy(&vb_out.stderr)
    );

    let hb_out = hooked_npm_cmd(
        hooked_b.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--legacy-peer-deps",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let hb_stderr = String::from_utf8_lossy(&hb_out.stderr);
    assert!(
        hb_out.status.success(),
        "hooked peer-only ci failed: {hb_stderr}"
    );
    assert!(
        hb_stderr.contains("fast-path status=fallback"),
        "expected Fast-Path fallback when legacy-peer-deps prunes peer-only package: {hb_stderr}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla_b.path().join("node_modules")),
        &snapshot_tree(&hooked_b.path().join("node_modules")),
        npm_major < 11,
    );

    // 3. Explicitly empty `--legacy-peer-deps=` before the command must fall back and match
    //    vanilla npm's exit status (non-zero usage error).
    let v_empty = isolated_npm_cmd(hooked_a.path(), scratch.path(), cache.path())
        .args([
            "--legacy-peer-deps=",
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    let h_empty = hooked_npm_cmd(
        hooked_a.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "--legacy-peer-deps=",
        "ci",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    assert_eq!(
        h_empty.status.success(),
        v_empty.status.success(),
        "empty `--legacy-peer-deps=` must match vanilla exit status"
    );
    assert!(
        !h_empty.status.success(),
        "expected `--legacy-peer-deps= ci` to exit non-zero"
    );
    assert!(
        String::from_utf8_lossy(&h_empty.stderr).contains("fast-path status=fallback"),
        "expected Fast-Path fallback on `--legacy-peer-deps= ci`: {}",
        String::from_utf8_lossy(&h_empty.stderr)
    );

    // 4. Conflicting env aliases (`npm_config_legacy_peer_deps` vs `NPM_CONFIG_LEGACY_PEER_DEPS`)
    //    in both process-environment orderings must fall back and match vanilla npm's outcome.
    #[cfg(unix)]
    {
        let root_peer_pkg = serde_json::json!({
            "name": "root-peer-missing",
            "version": "1.0.0",
            "peerDependencies": { "peer-lib": "^1.0.0" }
        })
        .to_string();
        let root_peer_lock = serde_json::json!({
            "name": "root-peer-missing",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "root-peer-missing",
                    "version": "1.0.0",
                    "peerDependencies": { "peer-lib": "^1.0.0" }
                }
            }
        })
        .to_string();
        let empty_cache = TempDir::new().unwrap();
        let proj_c = TempDir::new().unwrap();
        fs::write(proj_c.path().join("package.json"), &root_peer_pkg).unwrap();
        fs::write(proj_c.path().join("package-lock.json"), &root_peer_lock).unwrap();
        fs::write(
            proj_c.path().join(".npmrc"),
            format!("registry={}\n", reg.url("")),
        )
        .unwrap();

        let path_env = std::env::var_os("PATH").unwrap_or_default();
        let clean_env = |cmd: &mut Command| {
            cmd.arg("-i")
                .arg(format!("PATH={}", path_env.to_string_lossy()))
                .arg(format!("HOME={}", scratch.path().display()))
                .arg("PEER_MODE=")
                .arg(format!("npm_config_cache={}", empty_cache.path().display()))
                .arg(format!(
                    "npm_config_userconfig={}",
                    scratch.path().join("empty.npmrc").display()
                ))
                .arg(format!(
                    "npm_config_globalconfig={}",
                    scratch.path().join("empty-global.npmrc").display()
                ));
        };
        // npm lets the later of the two spellings win, so each case expects an outcome. A wrapper
        // in front of npm, such as a version manager's shim, may rebuild the environment and lose
        // that order. npm then sees another order than the test set, and only parity with plain
        // npm is checked.
        let order_kept = {
            let mut cmd = Command::new("/usr/bin/env");
            clean_env(&mut cmd);
            let out = cmd
                .args([
                    "npm_config_legacy_peer_deps=true",
                    "NPM_CONFIG_LEGACY_PEER_DEPS=false",
                    "npm",
                    "config",
                    "get",
                    "legacy-peer-deps",
                ])
                .current_dir(proj_c.path())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim() == "false"
        };
        if !order_kept {
            eprintln!(
                "real_npm_legacy_peer_deps_fast_path_and_fallback_parity: the `npm` on PATH \
                 doesn't see the environment in the order it was set; checking parity only"
            );
        }
        for (label, first, second, expect_ok) in [
            (
                "lowercase-then-uppercase-false",
                "npm_config_legacy_peer_deps=true",
                "NPM_CONFIG_LEGACY_PEER_DEPS=false",
                false,
            ),
            (
                "uppercase-false-then-lowercase-true",
                "NPM_CONFIG_LEGACY_PEER_DEPS=false",
                "npm_config_legacy_peer_deps=true",
                true,
            ),
            (
                "lowercase-true-then-uppercase-empty-interpolation",
                "npm_config_legacy_peer_deps=true",
                "NPM_CONFIG_LEGACY_PEER_DEPS=${PEER_MODE}",
                false,
            ),
            (
                "uppercase-empty-interpolation-then-lowercase-true",
                "NPM_CONFIG_LEGACY_PEER_DEPS=${PEER_MODE}",
                "npm_config_legacy_peer_deps=true",
                true,
            ),
        ] {
            let run_env_order = |hooked: bool| {
                let mut cmd = Command::new("/usr/bin/env");
                clean_env(&mut cmd);
                cmd.arg(first).arg(second);
                if hooked {
                    cmd.arg(format!(
                        "NODE_OPTIONS={}",
                        node_options_for_hook(&hook_path)
                    ))
                    .arg(format!("NPM_REFLINK_BIN={}", bin_path().display()))
                    .arg(format!("NPM_REFLINK_DIR={}", store_dir.path().display()))
                    .arg("NPM_REFLINK_DEBUG=1");
                }
                cmd.args([
                    "npm",
                    "ci",
                    "--offline",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                ])
                .current_dir(proj_c.path())
                .output()
                .unwrap()
            };

            let v = run_env_order(false);
            let h = run_env_order(true);
            let h_stderr = String::from_utf8_lossy(&h.stderr);
            if order_kept {
                assert_eq!(
                    v.status.success(),
                    expect_ok,
                    "vanilla ({label}) unexpected exit: {}",
                    String::from_utf8_lossy(&v.stderr)
                );
            }
            assert_eq!(
                h.status.success(),
                v.status.success(),
                "hooked ({label}) exit mismatch vs vanilla: {h_stderr}"
            );
            assert!(
                h_stderr.contains("fast-path status=fallback"),
                "expected Fast-Path fallback on conflicting env aliases ({label}): {h_stderr}"
            );
        }
    }
}

/// A lockfile with peer edges npm's `buildIdealTree` resolves again (missing, outside their range,
/// or `PEER LOCAL`) must end as plain npm ends: `ERESOLVE` and exit 1 where npm rejects it, with
/// an existing `node_modules` left as it was, npm's `ERESOLVE overriding peer dependency` warning
/// once where npm only warns, and the same tree, lockfile and output either way. Valid and absent
/// optional peers keep the Fast-Path, and an install npm accepts with a warning takes the
/// post-resolve Fast-Path. So does a peer spec npm reads loosely (`^02.0.0` is `^2.0.0` to npm),
/// which npm-reflink can't check: npm rejects it or accepts it. A peer range with an alternative
/// loose node-semver drops (`^2.0.0 || insiders`) is checked as npm reads it and keeps the
/// Fast-Path when valid; the `*` left of `* || insiders`, plain or in an `npm:` alias, still
/// rejects a prerelease. 64 npm launches: every case needs npm's own resolver output, and the
/// rejected and warned cases need a run over an existing tree.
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
        pkg("peer-lib", "2.0.0-rc.1", serde_json::json!({})),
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
            "peer-host-opt",
            "1.0.0",
            serde_json::json!({
                "peerDependencies": { "peer-lib": "^2.0.0" },
                "peerDependenciesMeta": { "peer-lib": { "optional": true } },
            }),
        ),
        pkg(
            "peer-host-loose",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "^02.0.0" } }),
        ),
        pkg(
            "peer-host-insiders",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "^2.0.0 || insiders" } }),
        ),
        pkg(
            "peer-host-star",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "* || insiders" } }),
        ),
        pkg(
            "peer-host-star-alias",
            "1.0.0",
            serde_json::json!({ "peerDependencies": { "peer-lib": "npm:peer-lib@* || insiders" } }),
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
    let none = || serde_json::json!({});
    let dev = || serde_json::json!({ "dev": true });
    let root = |deps: serde_json::Value| serde_json::json!({ "name": "peers", "version": "1.0.0", "dependencies": deps });
    let with_ws = |deps: serde_json::Value| {
        serde_json::json!({
            "name": "peers", "version": "1.0.0", "workspaces": ["w"], "dependencies": deps,
        })
    };

    struct Case {
        label: &'static str,
        package: serde_json::Value,
        packages: serde_json::Value,
        npmrc: &'static str,
        args: &'static [&'static str],
        workspace: Option<serde_json::Value>,
        /// `(command, over an existing node_modules)`.
        runs: &'static [(&'static str, bool)],
    }
    let transitive = || {
        serde_json::json!({
            "": root(serde_json::json!({ "mid": "1.0.0", "peer-lib": "1.0.0" })),
            "node_modules/mid": entry("mid", "1.0.0", none()),
            "node_modules/peer-host": entry("peer-host", "1.0.0", none()),
            "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
        })
    };
    let cases = vec![
        Case {
            label: "valid",
            package: root(serde_json::json!({ "peer-host-ok": "1.0.0", "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-ok": "1.0.0", "peer-lib": "1.0.0" })),
                "node_modules/peer-host-ok": entry("peer-host-ok", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("install", false)],
        },
        Case {
            label: "optional-absent",
            package: root(serde_json::json!({ "peer-host-opt": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-opt": "1.0.0" })),
                "node_modules/peer-host-opt": entry("peer-host-opt", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "direct-invalid",
            package: root(serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host": "1.0.0", "peer-lib": "1.0.0" })),
                "node_modules/peer-host": entry("peer-host", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[
                ("ci", false),
                ("ci", true),
                ("install", false),
                ("install", true),
            ],
        },
        Case {
            label: "direct-invalid-omit-dev",
            package: serde_json::json!({
                "name": "peers", "version": "1.0.0",
                "devDependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" },
            }),
            packages: serde_json::json!({
                "": {
                    "name": "peers", "version": "1.0.0",
                    "devDependencies": { "peer-host": "1.0.0", "peer-lib": "1.0.0" },
                },
                "node_modules/peer-host": entry("peer-host", "1.0.0", dev()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", dev()),
            }),
            npmrc: "",
            args: &["--omit=dev"],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "transitive-invalid",
            package: root(serde_json::json!({ "mid": "1.0.0", "peer-lib": "1.0.0" })),
            packages: transitive(),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("ci", true), ("install", false)],
        },
        Case {
            label: "transitive-invalid-strict",
            package: root(serde_json::json!({ "mid": "1.0.0", "peer-lib": "1.0.0" })),
            packages: transitive(),
            npmrc: "strict-peer-deps=true\n",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "transitive-peer-local",
            package: root(serde_json::json!({ "mid": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "mid": "1.0.0" })),
                "node_modules/mid": entry("mid", "1.0.0", none()),
                "node_modules/peer-host": entry("peer-host", "1.0.0", none()),
                "node_modules/peer-host/node_modules/peer-lib":
                    entry("peer-lib", "2.0.0", serde_json::json!({ "peer": true })),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("install", false)],
        },
        Case {
            label: "optional-incompatible",
            package: root(serde_json::json!({ "peer-host-opt": "1.0.0", "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-opt": "1.0.0", "peer-lib": "1.0.0" })),
                "node_modules/peer-host-opt": entry("peer-host-opt", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("install", false)],
        },
        Case {
            label: "missing-required",
            package: root(serde_json::json!({ "peer-host-ok": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-ok": "1.0.0" })),
                "node_modules/peer-host-ok": entry("peer-host-ok", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "loose-rejected",
            package: root(serde_json::json!({ "peer-host-loose": "1.0.0", "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-loose": "1.0.0", "peer-lib": "1.0.0" })),
                "node_modules/peer-host-loose": entry("peer-host-loose", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("ci", true), ("install", true)],
        },
        Case {
            label: "loose-accepted",
            package: root(serde_json::json!({ "peer-host-loose": "1.0.0", "peer-lib": "2.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-loose": "1.0.0", "peer-lib": "2.0.0" })),
                "node_modules/peer-host-loose": entry("peer-host-loose", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "2.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("install", false)],
        },
        Case {
            label: "dropped-alternative-valid",
            package: root(
                serde_json::json!({ "peer-host-insiders": "1.0.0", "peer-lib": "2.0.0" }),
            ),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-insiders": "1.0.0", "peer-lib": "2.0.0" })),
                "node_modules/peer-host-insiders": entry("peer-host-insiders", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "2.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("install", false)],
        },
        Case {
            label: "dropped-alternative-invalid",
            package: root(
                serde_json::json!({ "peer-host-insiders": "1.0.0", "peer-lib": "1.0.0" }),
            ),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-insiders": "1.0.0", "peer-lib": "1.0.0" })),
                "node_modules/peer-host-insiders": entry("peer-host-insiders", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        // `*` left by the dropped alternative is a semver range to npm, which skips prereleases;
        // only a literal `*` matches every version.
        Case {
            label: "dropped-alternative-star-valid",
            package: root(serde_json::json!({ "peer-host-star": "1.0.0", "peer-lib": "2.0.0" })),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-star": "1.0.0", "peer-lib": "2.0.0" })),
                "node_modules/peer-host-star": entry("peer-host-star", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "2.0.0", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "dropped-alternative-star-prerelease",
            package: root(
                serde_json::json!({ "peer-host-star": "1.0.0", "peer-lib": "2.0.0-rc.1" }),
            ),
            packages: serde_json::json!({
                "": root(serde_json::json!({ "peer-host-star": "1.0.0", "peer-lib": "2.0.0-rc.1" })),
                "node_modules/peer-host-star": entry("peer-host-star", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "2.0.0-rc.1", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false), ("ci", true), ("install", false)],
        },
        Case {
            label: "dropped-alternative-star-alias-prerelease",
            package: root(
                serde_json::json!({ "peer-host-star-alias": "1.0.0", "peer-lib": "2.0.0-rc.1" }),
            ),
            packages: serde_json::json!({
                "": root(
                    serde_json::json!({ "peer-host-star-alias": "1.0.0", "peer-lib": "2.0.0-rc.1" }),
                ),
                "node_modules/peer-host-star-alias":
                    entry("peer-host-star-alias", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "2.0.0-rc.1", none()),
            }),
            npmrc: "",
            args: &[],
            workspace: None,
            runs: &[("ci", false)],
        },
        Case {
            label: "workspace-only-invalid",
            package: with_ws(serde_json::json!({ "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": with_ws(serde_json::json!({ "peer-lib": "1.0.0" })),
                "node_modules/peer-host": entry("peer-host", "1.0.0", none()),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
                "node_modules/w": { "resolved": "w", "link": true },
                "w": { "version": "1.0.0", "dependencies": { "peer-host": "1.0.0" } },
            }),
            npmrc: "",
            args: &[],
            workspace: Some(serde_json::json!({
                "name": "w", "version": "1.0.0", "dependencies": { "peer-host": "1.0.0" },
            })),
            runs: &[("ci", false)],
        },
        Case {
            label: "workspace-peer-invalid",
            package: with_ws(serde_json::json!({ "peer-lib": "1.0.0" })),
            packages: serde_json::json!({
                "": with_ws(serde_json::json!({ "peer-lib": "1.0.0" })),
                "node_modules/peer-lib": entry("peer-lib", "1.0.0", none()),
                "node_modules/w": { "resolved": "w", "link": true },
                "w": { "version": "1.0.0", "peerDependencies": { "peer-lib": "^2.0.0" } },
            }),
            npmrc: "",
            args: &[],
            workspace: Some(serde_json::json!({
                "name": "w", "version": "1.0.0", "peerDependencies": { "peer-lib": "^2.0.0" },
            })),
            runs: &[("ci", false)],
        },
    ];

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm_major = npm_major_version().unwrap_or(11);
    // npm's output without what the hook adds or what differs by run: the hook's debug lines,
    // durations, and the path of npm's debug log.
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
    let mut report = Vec::new();
    for case in &cases {
        let lock = npm_lockfile_text(&serde_json::json!({
            "name": "peers",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": case.packages,
        }));
        for &(command, existing) in case.runs {
            let mut outcome = Vec::new();
            for hooked in [false, true] {
                let dir = TempDir::new().unwrap();
                let proj = dir.path();
                fs::write(proj.join("package.json"), case.package.to_string()).unwrap();
                fs::write(proj.join("package-lock.json"), &lock).unwrap();
                fs::write(
                    proj.join(".npmrc"),
                    format!("registry={}\n{}", reg.url(""), case.npmrc),
                )
                .unwrap();
                if let Some(ws) = &case.workspace {
                    fs::create_dir_all(proj.join("w")).unwrap();
                    fs::write(proj.join("w/package.json"), ws.to_string()).unwrap();
                }
                let nm = proj.join("node_modules");
                let before = existing.then(|| {
                    fs::create_dir_all(nm.join("stale")).unwrap();
                    fs::write(
                        nm.join("stale/package.json"),
                        r#"{"name":"stale","version":"1.0.0"}"#,
                    )
                    .unwrap();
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
                    .args(case.args)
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
                        "{} `npm {command}` over node_modules (hooked: {hooked}): tree changed",
                        case.label
                    );
                }
                let lock_after = fs::read_to_string(proj.join("package-lock.json")).unwrap();
                outcome.push((out, tree, lock_after, dir));
            }
            let (v, h) = (&outcome[0], &outcome[1]);
            let over = if existing { " over node_modules" } else { "" };
            let what = format!("{} `npm {command}`{over}", case.label);
            let h_stderr = String::from_utf8_lossy(&h.0.stderr).into_owned();
            let path = [
                "post-resolve fast-path: status=done",
                "fast-path status=done",
                "fast-path status=noop",
                "fast-path status=fallback",
            ]
            .into_iter()
            .find(|p| h_stderr.contains(p))
            .unwrap_or("none");
            report.push(format!(
                "{what}: npm exit {:?}, hook exit {:?}, {path}",
                v.0.status.code(),
                h.0.status.code()
            ));
            assert_eq!(
                h.0.status.code(),
                v.0.status.code(),
                "{what}: exit code\nnpm stderr:\n{}\nhook stderr:\n{h_stderr}",
                String::from_utf8_lossy(&v.0.stderr)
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
            // Peers npm accepts as they are keep the Fast-Path, and so does an invalid peer of a
            // package `buildIdealTree` never visits: one reached only through a workspace.
            if matches!(
                case.label,
                "valid"
                    | "optional-absent"
                    | "workspace-only-invalid"
                    | "dropped-alternative-valid"
                    | "dropped-alternative-star-valid"
            ) {
                assert!(
                    h_stderr.contains("fast-path status=done")
                        && !h_stderr.contains("post-resolve fast-path"),
                    "{what}: expected the Fast-Path: {h_stderr}"
                );
            }
            // npm rejects a loose peer spec the locked version fails, and accepts one it meets;
            // npm-reflink can't check either, so npm resolves both and the Fast-Path installs the
            // tree it accepted.
            if matches!(
                case.label,
                "loose-rejected"
                    | "dropped-alternative-invalid"
                    | "dropped-alternative-star-prerelease"
                    | "dropped-alternative-star-alias-prerelease"
            ) {
                assert!(
                    !v.0.status.success() && npm_text(&v.0.stderr).contains("ERESOLVE"),
                    "{what}: expected npm's ERESOLVE"
                );
            }
            if case.label == "loose-accepted" {
                assert!(v.0.status.success(), "{what}: expected npm to accept it");
                assert!(
                    h_stderr.contains("post-resolve fast-path: status=done"),
                    "{what}: expected the post-resolve Fast-Path: {h_stderr}"
                );
            }
            // A transitive peer npm only warns about: npm resolves the tree, prints its warning,
            // and the Fast-Path installs what it accepted.
            if case.label == "transitive-invalid" {
                assert!(
                    h_stderr.contains("post-resolve fast-path: status=done"),
                    "{what}: expected the post-resolve Fast-Path: {h_stderr}"
                );
                assert_eq!(
                    npm_text(&h.0.stderr)
                        .matches("ERESOLVE overriding peer dependency")
                        .count(),
                    1,
                    "{what}: npm's warning once: {h_stderr}"
                );
            }
        }
    }
    eprintln!("{}", report.join("\n"));
}

/// npm 10 and npm 11.0–11.1 give a package's edges the override set the package had when it
/// loaded. `loadVirtual` loads `peer-mid` and `peer-mid-inner` before `peer-plugin`, so the
/// nested override `peer-plugin > peer-lib` never reaches their peers. npm then warns `ERESOLVE
/// overriding peer dependency` once for each, or rejects the install under `strict-peer-deps`.
/// npm 11.2+ applies the override and prints nothing. The hook must print what plain npm prints,
/// warning by warning, and give the same exit code, tree and lockfiles. Where npm warns, the
/// post-resolve Fast-Path installs the tree npm resolved. Where the peers hold (a valid peer,
/// `legacy-peer-deps`, or npm 11.2+), the Fast-Path installs it directly. `--loglevel=error` hides
/// the warnings on both sides. The hook follows that load order through a workspace too: the same
/// peers still go to npm there, while `peer-a-plugin` and `reg-a-plugin`, which load before the
/// packages they depend on, hand them the override, so npm accepts the tree and the Fast-Path
/// installs it directly. With regular dependencies instead of peers (`reg-*`), npm 10 resolves
/// them again: `npm install` nests another `peer-lib` through the post-resolve Fast-Path, and
/// `npm ci` rejects the lockfile as plain npm does. npm writes each lockfile. 47 npm launches: 9
/// lockfiles, then plain npm and the hook for 19 runs, since only npm's own resolver shows which
/// runtimes resolve these edges again.
#[test]
fn real_npm_nested_peer_override_warnings_match_npm() {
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
    let peer = || serde_json::json!({ "peer-lib": "^1.0.0" });
    let pkgs = vec![
        pkg("peer-lib", "1.0.0", serde_json::json!({})),
        pkg("peer-lib", "2.0.0", serde_json::json!({})),
        pkg(
            "peer-mid",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "peer-mid-inner": "1.0.0" },
                "peerDependencies": peer(),
            }),
        ),
        pkg(
            "peer-mid-inner",
            "1.0.0",
            serde_json::json!({ "peerDependencies": peer() }),
        ),
        pkg(
            "peer-plugin",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "peer-mid": "1.0.0" },
                "peerDependencies": peer(),
            }),
        ),
        pkg(
            "peer-a-plugin",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "peer-mid": "1.0.0" },
                "peerDependencies": peer(),
            }),
        ),
        pkg(
            "reg-a-plugin",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "reg-mid": "1.0.0" },
                "peerDependencies": peer(),
            }),
        ),
        pkg(
            "reg-mid",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "reg-mid-inner": "1.0.0", "peer-lib": "^1.0.0" },
            }),
        ),
        pkg(
            "reg-mid-inner",
            "1.0.0",
            serde_json::json!({ "dependencies": peer() }),
        ),
        pkg(
            "reg-plugin",
            "1.0.0",
            serde_json::json!({
                "dependencies": { "reg-mid": "1.0.0" },
                "peerDependencies": peer(),
            }),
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
    let package = |plugin: &str, lib: &str, workspace: bool| {
        let mut manifest = serde_json::json!({
            "name": "nested-peer",
            "version": "1.0.0",
            "dependencies": { "peer-lib": lib, plugin: "1.0.0" },
            "overrides": { plugin: { "peer-lib": "$peer-lib" } },
        });
        if workspace {
            manifest["workspaces"] = serde_json::json!(["ws"]);
        }
        manifest
    };

    struct Case {
        label: &'static str,
        plugin: &'static str,
        lib: &'static str,
        /// Adds a dependency-free workspace.
        workspace: bool,
        /// Arguments for writing the lockfile and for every run.
        lock_args: &'static [&'static str],
        /// `.npmrc` lines for the runs only.
        npmrc: &'static str,
        /// `(command, extra arguments)`.
        runs: &'static [(&'static str, &'static [&'static str])],
    }
    type Runs = &'static [(&'static str, &'static [&'static str])];
    fn case(
        label: &'static str,
        plugin: &'static str,
        lib: &'static str,
        workspace: bool,
        lock_args: &'static [&'static str],
        npmrc: &'static str,
        runs: Runs,
    ) -> Case {
        Case {
            label,
            plugin,
            lib,
            workspace,
            lock_args,
            npmrc,
            runs,
        }
    }
    let (peer_plugin, reg_plugin) = ("peer-plugin", "reg-plugin");
    // Plugins that npm loads before the packages they depend on.
    let (peer_a_plugin, reg_a_plugin) = ("peer-a-plugin", "reg-a-plugin");
    let strict = "strict-peer-deps=true\n";
    const BOTH: Runs = &[("ci", &[]), ("install", &[])];
    let cases = [
        case(
            "invalid",
            peer_plugin,
            "2.0.0",
            false,
            &[],
            "",
            &[("ci", &[]), ("install", &[]), ("ci", &["--loglevel=error"])],
        ),
        case(
            "invalid-strict",
            peer_plugin,
            "2.0.0",
            false,
            &[],
            strict,
            BOTH,
        ),
        case(
            "invalid-legacy",
            peer_plugin,
            "2.0.0",
            false,
            &["--legacy-peer-deps"],
            "",
            BOTH,
        ),
        case("valid", peer_plugin, "1.0.0", false, &[], "", BOTH),
        case(
            "invalid-workspace",
            peer_plugin,
            "2.0.0",
            true,
            &[],
            "",
            BOTH,
        ),
        case(
            "invalid-workspace-strict",
            peer_plugin,
            "2.0.0",
            true,
            &[],
            strict,
            &[("ci", &[])],
        ),
        case(
            "valid-workspace",
            peer_plugin,
            "1.0.0",
            true,
            &[],
            "",
            &[("ci", &[])],
        ),
        case(
            "late-workspace",
            peer_a_plugin,
            "2.0.0",
            true,
            &[],
            "",
            BOTH,
        ),
        case(
            "late-workspace-regular",
            reg_a_plugin,
            "2.0.0",
            true,
            &[],
            "",
            &[("ci", &[])],
        ),
        case("invalid-regular", reg_plugin, "2.0.0", false, &[], "", BOTH),
        case(
            "valid-regular",
            reg_plugin,
            "1.0.0",
            false,
            &[],
            "",
            &[("ci", &[])],
        ),
    ];

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm_major = npm_major_version().unwrap_or(11);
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
    let warnings = |text: &str| text.matches("ERESOLVE overriding peer dependency").count();
    let mut npm_warns = None;
    let mut report = Vec::new();
    // Lockfiles by `(plugin, lib, workspace, lock_args)`: the strict cases reuse them.
    let mut locks: BTreeMap<_, String> = BTreeMap::new();
    for case in &cases {
        let write_project = |proj: &Path, npmrc: &str| {
            let manifest = package(case.plugin, case.lib, case.workspace);
            fs::write(proj.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                proj.join(".npmrc"),
                format!("registry={}\n{npmrc}", reg.url("")),
            )
            .unwrap();
            if case.workspace {
                fs::create_dir_all(proj.join("ws")).unwrap();
                fs::write(
                    proj.join("ws/package.json"),
                    r#"{"name":"unrelated","version":"1.0.0"}"#,
                )
                .unwrap();
            }
        };
        let key = (case.plugin, case.lib, case.workspace, case.lock_args);
        let lock = locks
            .entry(key)
            .or_insert_with(|| {
                let gen_dir = TempDir::new().unwrap();
                write_project(gen_dir.path(), "");
                let out = isolated_npm_cmd(gen_dir.path(), scratch.path(), cache.path())
                    .args(["install", "--package-lock-only", "--ignore-scripts"])
                    .args(case.lock_args)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}: npm could not write the lockfile: {}",
                    case.label,
                    String::from_utf8_lossy(&out.stderr)
                );
                fs::read_to_string(gen_dir.path().join("package-lock.json")).unwrap()
            })
            .clone();

        for &(command, extra) in case.runs {
            let what = format!("{} `npm {command}` {}", case.label, extra.join(" "));
            let mut outcome = Vec::new();
            for hooked in [false, true] {
                let dir = TempDir::new().unwrap();
                let proj = dir.path();
                write_project(proj, case.npmrc);
                fs::write(proj.join("package-lock.json"), &lock).unwrap();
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
                    .args(case.lock_args)
                    .args(extra)
                    .output()
                    .unwrap();
                let nm = proj.join("node_modules");
                let tree = nm.exists().then(|| snapshot_tree(&nm));
                let lock_after = fs::read_to_string(proj.join("package-lock.json")).unwrap();
                outcome.push((out, tree, lock_after, dir));
            }
            let (v, h) = (&outcome[0], &outcome[1]);
            let h_stderr = String::from_utf8_lossy(&h.0.stderr).into_owned();
            let (v_text, h_text) = (npm_text(&v.0.stderr), npm_text(&h.0.stderr));
            let path = [
                "post-resolve fast-path: status=done",
                "fast-path status=done",
                "fast-path status=fallback",
            ]
            .into_iter()
            .find(|p| h_stderr.contains(p))
            .unwrap_or("none");
            report.push(format!(
                "{what}: npm exit {:?} with {} warnings, hook exit {:?} with {}, {path}",
                v.0.status.code(),
                warnings(&v_text),
                h.0.status.code(),
                warnings(&h_text),
            ));
            assert_eq!(
                h.0.status.code(),
                v.0.status.code(),
                "{what}: exit code\nnpm stderr:\n{v_text}\nhook stderr:\n{h_stderr}"
            );
            assert_eq!(warnings(&h_text), warnings(&v_text), "{what}: {h_stderr}");
            assert_eq!(h_text, v_text, "{what}: stderr");
            assert_eq!(
                npm_text(&h.0.stdout),
                npm_text(&v.0.stdout),
                "{what}: stdout"
            );
            assert_eq!(h.2, v.2, "{what}: package-lock.json");
            match (&v.1, &h.1) {
                (Some(vt), Some(ht)) => assert_trees_match_npm(vt, ht, npm_major < 11),
                (None, None) => {}
                _ => panic!("{what}: node_modules exists for only one of npm and the hook"),
            }

            // Whether this npm warns, from its own `npm ci` with the default peer handling.
            let warns = *npm_warns.get_or_insert_with(|| {
                assert!(v.0.status.success(), "{what}: npm rejected it: {v_text}");
                warnings(&v_text) > 0
            });
            if !v.0.status.success() {
                // `strict-peer-deps` rejects the peers, and `npm ci` rejects the lockfile once
                // npm 10 nests another `peer-lib` for the regular edges.
                let code = if case.plugin == reg_plugin {
                    "EUSAGE"
                } else {
                    "ERESOLVE"
                };
                assert!(warns, "{what}: only an affected npm rejects it: {v_text}");
                assert!(v_text.contains(code), "{what}: expected {code}: {v_text}");
                continue;
            }
            if extra.contains(&"--loglevel=error") {
                assert!(!h_text.contains("npm warn"), "{what}: {h_stderr}");
            }
            // npm hands the override on before the dependents of an `a-plugin` load.
            let late = case.label.starts_with("late");
            if late {
                assert_eq!(
                    warnings(&v_text),
                    0,
                    "{what}: npm applies the override: {v_text}"
                );
            }
            let resolved = warns && !late && case.lib == "2.0.0" && case.lock_args.is_empty();
            if resolved {
                assert!(
                    h_stderr.contains("post-resolve fast-path: status=done"),
                    "{what}: expected the post-resolve Fast-Path: {h_stderr}"
                );
            } else {
                assert!(
                    h_stderr.contains("fast-path status=done")
                        && !h_stderr.contains("post-resolve fast-path"),
                    "{what}: expected the Fast-Path: {h_stderr}"
                );
            }
        }
    }
    eprintln!("{}", report.join("\n"));
}

/// A root `postinstall` script (such as `patch-package`) may edit a file inside a regular
/// dependency that has no install script of its own. Both the Fast-Path Install and the Extract
/// Hook must materialize private writable inodes so the in-place edit succeeds and never modifies
/// the shared Package Store entry. Setting `NPM_REFLINK_HARDLINKS=0` must also give private
/// writable inodes in both paths when no root script is present.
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
    let warm_out = hooked_npm_cmd(
        warm.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        warm_out.status.success(),
        "warm install failed: {}",
        String::from_utf8_lossy(&warm_out.stderr)
    );

    let store = npm_reflink_core::store::Store::new(store_dir.path());
    let store_entry = store
        .lookup(&parsed_integrity)
        .expect("plain-dep must be in the Package Store");

    // 1. Fast-Path Install with root `postinstall` patching `plain-dep/index.js` in place.
    let fp_proj = make_project(true, "");
    let fp_out = hooked_npm_cmd(
        fp_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let fp_stderr = String::from_utf8_lossy(&fp_out.stderr);
    assert!(
        fp_out.status.success(),
        "Fast-Path install with root postinstall patch failed: {fp_stderr}"
    );
    assert!(
        fp_stderr.contains("fast-path status=done"),
        "expected Fast-Path done: {fp_stderr}"
    );
    let fp_index = fp_proj.path().join("node_modules/plain-dep/index.js");
    assert_eq!(fs::read_to_string(&fp_index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&fp_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "Fast-Path root postinstall patch must never modify the Package Store"
    );

    // 2. Extract Hook (`install-strategy=nested`) with root `postinstall` patching in place.
    let eh_proj = make_project(true, "install-strategy=nested\n");
    let eh_out = hooked_npm_cmd(
        eh_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let eh_stderr = String::from_utf8_lossy(&eh_out.stderr);
    assert!(
        eh_out.status.success(),
        "Extract Hook install with root postinstall patch failed: {eh_stderr}"
    );
    assert!(
        eh_stderr.contains("fast-path status=fallback"),
        "expected Extract Hook fallback for install-strategy=nested: {eh_stderr}"
    );
    assert!(
        eh_stderr.contains("extract hit"),
        "expected Extract Hook hit for plain-dep: {eh_stderr}"
    );
    let eh_index = eh_proj.path().join("node_modules/plain-dep/index.js");
    assert_eq!(fs::read_to_string(&eh_index).unwrap(), patched_body);
    assert_eq!(fs::metadata(&eh_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "Extract Hook root postinstall patch must never modify the Package Store"
    );

    // 3. `npm ci --ignore-scripts` followed by bare `npm install` on a project with root
    //    `postinstall`: the first run may hardlink `plain-dep`, and the second run's `noop`
    //    must isolate retained hardlinks before dispatching root `postinstall`.
    let noop_proj = make_project(true, "");
    let ign_out = hooked_npm_cmd(
        noop_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let ign_stderr = String::from_utf8_lossy(&ign_out.stderr);
    assert!(
        ign_out.status.success(),
        "initial --ignore-scripts ci failed: {ign_stderr}"
    );
    assert!(
        ign_stderr.contains("fast-path status=done"),
        "expected Fast-Path done on --ignore-scripts ci: {ign_stderr}"
    );
    let bare_out = hooked_npm_cmd(
        noop_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let bare_stderr = String::from_utf8_lossy(&bare_out.stderr);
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

    // 3b. Store GC between `--ignore-scripts` CI and bare `npm install`: even after `gc`
    //     evicts the Store Entry and drops `nlink` back to 1, `noop` must restore npm's
    //     writable mode on the retained Store-backed files before running root `postinstall`.
    let gc_store = TempDir::new().unwrap();
    let gc_proj = make_project(true, "");
    let gc_ci_out = hooked_npm_cmd(
        gc_proj.path(),
        scratch.path(),
        cache.path(),
        gc_store.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        gc_ci_out.status.success(),
        "gc-sequence --ignore-scripts ci failed: {}",
        String::from_utf8_lossy(&gc_ci_out.stderr)
    );
    let gc_out = Command::new(bin_path())
        .env("NPM_REFLINK_DIR", gc_store.path())
        .args(["gc", "--older-than", "0s"])
        .output()
        .unwrap();
    assert!(
        gc_out.status.success(),
        "npm-reflink gc failed: {}",
        String::from_utf8_lossy(&gc_out.stderr)
    );
    let gc_bare_out = hooked_npm_cmd(
        gc_proj.path(),
        scratch.path(),
        cache.path(),
        gc_store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let gc_bare_stderr = String::from_utf8_lossy(&gc_bare_out.stderr);
    assert!(
        gc_bare_out.status.success(),
        "bare npm install after gc failed: {gc_bare_stderr}"
    );
    assert!(
        gc_bare_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop after gc: {gc_bare_stderr}"
    );
    assert_eq!(
        fs::read_to_string(gc_proj.path().join("node_modules/plain-dep/index.js")).unwrap(),
        patched_body
    );

    // 3c. `existing-tree` handoff when `node_modules/plain-dep` is a symlink to a sibling
    //     checkout holding a hardlinked read-only file: retained-tree isolation must never
    //     follow the symlink or replace inodes inside the sibling checkout.
    let sym_proj = make_project(true, "");
    let sibling_checkout = TempDir::new().unwrap();
    let sibling_witness = TempDir::new().unwrap();
    let witness_file = sibling_witness.path().join("witness.js");
    fs::write(&witness_file, original_body).unwrap();
    fs::set_permissions(&witness_file, fs::Permissions::from_mode(0o444)).unwrap();
    fs::write(
        sibling_checkout.path().join("package.json"),
        r#"{"name":"plain-dep","version":"1.0.0","license":"MIT","main":"index.js"}"#,
    )
    .unwrap();
    let sibling_index = sibling_checkout.path().join("index.js");
    fs::hard_link(&witness_file, &sibling_index).unwrap();
    let sibling_ino_before = fs::symlink_metadata(&sibling_index).unwrap().ino();
    // Point `node_modules/plain-dep` at the sibling checkout, with no `.package-lock.json` so
    // `npm install` takes the `existing-tree` handoff. Use a no-op root `postinstall` so npm
    // itself does not modify the linked checkout either.
    fs::write(sym_proj.path().join("patch.js"), "").unwrap();
    fs::create_dir(sym_proj.path().join("node_modules")).unwrap();
    std::os::unix::fs::symlink(
        sibling_checkout.path(),
        sym_proj.path().join("node_modules/plain-dep"),
    )
    .unwrap();
    let sym_out = hooked_npm_cmd(
        sym_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let sym_stderr = String::from_utf8_lossy(&sym_out.stderr);
    assert!(
        sym_out.status.success(),
        "existing-tree symlink install failed: {sym_stderr}"
    );
    assert!(
        sym_stderr.contains("reason=\"existing-tree\""),
        "expected existing-tree fallback: {sym_stderr}"
    );
    let sibling_meta_after = fs::symlink_metadata(&sibling_index).unwrap();
    assert_eq!(
        sibling_meta_after.ino(),
        sibling_ino_before,
        "existing-tree isolation must never replace an inode inside a symlinked checkout"
    );
    assert_eq!(sibling_meta_after.nlink(), 2);
    assert_eq!(sibling_meta_after.permissions().mode() & 0o777, 0o444);

    // 3d. Vanilla-installed package whose `package.json` and `index.js` were deliberately made
    //     read-only (`0444`): hooked `npm install` (`noop`) with a root `postinstall` must
    //     preserve both inodes and both `0444` modes because there is no Store-hardlink marker.
    let van_ro_proj = make_project(true, "");
    fs::write(van_ro_proj.path().join("patch.js"), "").unwrap();
    let van_ci_out = isolated_npm_cmd(van_ro_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        van_ci_out.status.success(),
        "vanilla ci failed: {}",
        String::from_utf8_lossy(&van_ci_out.stderr)
    );
    let van_pkg_json = van_ro_proj
        .path()
        .join("node_modules/plain-dep/package.json");
    let van_index = van_ro_proj.path().join("node_modules/plain-dep/index.js");
    fs::set_permissions(&van_pkg_json, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&van_index, fs::Permissions::from_mode(0o444)).unwrap();
    let van_pkg_ino_before = fs::symlink_metadata(&van_pkg_json).unwrap().ino();
    let van_idx_ino_before = fs::symlink_metadata(&van_index).unwrap().ino();
    let empty_store = TempDir::new().unwrap();
    let van_ro_out = hooked_npm_cmd(
        van_ro_proj.path(),
        scratch.path(),
        cache.path(),
        empty_store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let van_ro_stderr = String::from_utf8_lossy(&van_ro_out.stderr);
    assert!(
        van_ro_out.status.success(),
        "hooked noop on vanilla read-only package failed: {van_ro_stderr}"
    );
    assert!(
        van_ro_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop on vanilla read-only package: {van_ro_stderr}"
    );
    let van_pkg_after = fs::symlink_metadata(&van_pkg_json).unwrap();
    let van_idx_after = fs::symlink_metadata(&van_index).unwrap();
    assert_eq!(
        van_pkg_after.ino(),
        van_pkg_ino_before,
        "vanilla package.json inode must be preserved"
    );
    assert_eq!(
        van_idx_after.ino(),
        van_idx_ino_before,
        "vanilla index.js inode must be preserved"
    );
    assert_eq!(van_pkg_after.permissions().mode() & 0o777, 0o444);
    assert_eq!(van_idx_after.permissions().mode() & 0o777, 0o444);

    // 4. Root `predependencies`-only script (without `dependencies`) under Extract Hook
    //    (`--install-strategy=nested`) must also receive private writable dependency files.
    let predeps_proj = make_project(false, "install-strategy=nested\n");
    fs::write(predeps_proj.path().join("patch.js"), &patch_js).unwrap();
    fs::write(
        predeps_proj.path().join("package.json"),
        serde_json::json!({
            "name": "patch-consumer",
            "version": "1.0.0",
            "dependencies": { "plain-dep": "1.0.0" },
            "scripts": { "predependencies": "node patch.js" }
        })
        .to_string(),
    )
    .unwrap();
    let predeps_out = hooked_npm_cmd(
        predeps_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let predeps_stderr = String::from_utf8_lossy(&predeps_out.stderr);
    assert!(
        predeps_out.status.success(),
        "predependencies-only Extract Hook install failed: {predeps_stderr}"
    );
    assert!(
        predeps_stderr.contains("extract hit"),
        "expected Extract Hook hit for predependencies project: {predeps_stderr}"
    );
    let predeps_index = predeps_proj.path().join("node_modules/plain-dep/index.js");
    let predeps_meta = fs::metadata(&predeps_index).unwrap();
    assert_eq!(predeps_meta.nlink(), 1);
    assert_ne!(
        predeps_meta.permissions().mode() & 0o200,
        0,
        "predependencies-only project must keep owner write bit on dependency files"
    );
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "predependencies script must never modify the Package Store"
    );

    // 5. `NPM_REFLINK_HARDLINKS=0` gives private writable inodes in both Fast-Path and Extract
    //    Hook even when no root script is present.
    for (label, extra_npmrc, expect_line) in [
        ("fast-path", "", "fast-path status=done"),
        ("extract-hook", "install-strategy=nested\n", "extract hit"),
    ] {
        let opt_proj = make_project(false, extra_npmrc);
        let opt_out = hooked_npm_cmd(
            opt_proj.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .env("NPM_REFLINK_HARDLINKS", "0")
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let opt_stderr = String::from_utf8_lossy(&opt_out.stderr);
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

    // 6. Warm `npm ci --ignore-scripts` followed by `npm install --install-strategy=nested`
    //    (eligibility fallback that retains installed packages): `Arborist#reify` hook must
    //    isolate retained Store-backed files before root `postinstall` patches `plain-dep`.
    let nested_proj = make_project(true, "");
    let nested_ci_out = hooked_npm_cmd(
        nested_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        nested_ci_out.status.success(),
        "warm ci --ignore-scripts before nested fallback failed: {}",
        String::from_utf8_lossy(&nested_ci_out.stderr)
    );
    let nested_install_out = hooked_npm_cmd(
        nested_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "install",
        "--install-strategy=nested",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let nested_stderr = String::from_utf8_lossy(&nested_install_out.stderr);
    assert!(
        nested_install_out.status.success(),
        "fallback npm install --install-strategy=nested failed: {nested_stderr}"
    );
    assert!(
        nested_stderr.contains("fast-path status=fallback"),
        "expected Fast-Path fallback on --install-strategy=nested: {nested_stderr}"
    );
    let nested_index = nested_proj.path().join("node_modules/plain-dep/index.js");
    assert_eq!(fs::read_to_string(&nested_index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&nested_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "fallback --install-strategy=nested root postinstall patch must not modify Store Entry"
    );

    // 6b. Same warm `npm ci --ignore-scripts` followed by `npm install --install-strategy=nested`,
    //     but with a root `preinstall` script. On npm 12, root `preinstall` runs before
    //     `Arborist#reify`, so `@npmcli/run-script` hook must isolate retained Store hardlinks
    //     before `preinstall` writes to `plain-dep/index.js`.
    let nested_pre_proj = make_project(false, "");
    fs::write(nested_pre_proj.path().join("patch.js"), &patch_js).unwrap();
    let mut nested_pre_pkg: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(nested_pre_proj.path().join("package.json")).unwrap(),
    )
    .unwrap();
    nested_pre_pkg["scripts"] = serde_json::json!({ "preinstall": "node patch.js" });
    fs::write(
        nested_pre_proj.path().join("package.json"),
        serde_json::to_string_pretty(&nested_pre_pkg).unwrap(),
    )
    .unwrap();
    let nested_pre_ci_out = hooked_npm_cmd(
        nested_pre_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        nested_pre_ci_out.status.success(),
        "warm ci --ignore-scripts before nested preinstall fallback failed: {}",
        String::from_utf8_lossy(&nested_pre_ci_out.stderr)
    );
    let nested_pre_install_out = hooked_npm_cmd(
        nested_pre_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "install",
        "--install-strategy=nested",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let nested_pre_stderr = String::from_utf8_lossy(&nested_pre_install_out.stderr);
    assert!(
        nested_pre_install_out.status.success(),
        "fallback npm install --install-strategy=nested with root preinstall failed: {nested_pre_stderr}"
    );
    assert!(
        nested_pre_stderr.contains("fast-path status=fallback"),
        "expected Fast-Path fallback on --install-strategy=nested preinstall: {nested_pre_stderr}"
    );
    let nested_pre_index = nested_pre_proj
        .path()
        .join("node_modules/plain-dep/index.js");
    assert_eq!(fs::read_to_string(&nested_pre_index).unwrap(), patched_body);
    assert_eq!(fs::symlink_metadata(&nested_pre_index).unwrap().nlink(), 1);
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "fallback --install-strategy=nested root preinstall patch must not modify Store Entry"
    );

    // 7. Hardlinked install on a script-free project followed by `NPM_REFLINK_HARDLINKS=0 npm
    //    install` (`noop`): the opt-out must isolate retained Store-backed files into private
    //    writable inodes before returning `noop`.
    let opt_noop_proj = make_project(false, "");
    let opt_ci_out = hooked_npm_cmd(
        opt_noop_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        opt_ci_out.status.success(),
        "initial script-free ci failed: {}",
        String::from_utf8_lossy(&opt_ci_out.stderr)
    );
    let opt_noop_out = hooked_npm_cmd(
        opt_noop_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .env("NPM_REFLINK_HARDLINKS", "0")
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let opt_noop_stderr = String::from_utf8_lossy(&opt_noop_out.stderr);
    assert!(
        opt_noop_out.status.success(),
        "NPM_REFLINK_HARDLINKS=0 noop install failed: {opt_noop_stderr}"
    );
    assert!(
        opt_noop_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop with NPM_REFLINK_HARDLINKS=0: {opt_noop_stderr}"
    );
    for rel in [
        "node_modules/plain-dep/package.json",
        "node_modules/plain-dep/index.js",
    ] {
        let p = opt_noop_proj.path().join(rel);
        let meta = fs::symlink_metadata(&p).unwrap();
        assert_eq!(
            meta.nlink(),
            1,
            "NPM_REFLINK_HARDLINKS=0 noop must isolate `{rel}`"
        );
        assert_ne!(
            meta.permissions().mode() & 0o200,
            0,
            "NPM_REFLINK_HARDLINKS=0 noop must make `{rel}` owner-writable"
        );
    }
    fs::write(
        opt_noop_proj.path().join("node_modules/plain-dep/index.js"),
        patched_body,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(store_entry.path().join("index.js")).unwrap(),
        original_body,
        "editing after NPM_REFLINK_HARDLINKS=0 noop must never modify Store Entry"
    );

    // 8. Live Store hardlink whose permissions were already changed (`chmod u+w`) before opting
    //    out with `NPM_REFLINK_HARDLINKS=0 npm install --ignore-scripts`: must still detach from
    //    the Store inode so project and Store no longer share the same inode.
    let chmod_proj = make_project(false, "");
    let chmod_ci_out = hooked_npm_cmd(
        chmod_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    assert!(
        chmod_ci_out.status.success(),
        "warm ci before chmod u+w opt-out failed: {}",
        String::from_utf8_lossy(&chmod_ci_out.stderr)
    );
    let chmod_pkg_json = chmod_proj
        .path()
        .join("node_modules/plain-dep/package.json");
    let store_pkg_json = store_entry.path().join("package.json");
    let mut perms = fs::symlink_metadata(&chmod_pkg_json).unwrap().permissions();
    perms.set_mode(perms.mode() | 0o200);
    fs::set_permissions(&chmod_pkg_json, perms).unwrap();
    let store_ino = fs::symlink_metadata(&store_pkg_json).unwrap().ino();
    let chmod_opt_out = hooked_npm_cmd(
        chmod_proj.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .env("NPM_REFLINK_HARDLINKS", "0")
    .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let chmod_opt_stderr = String::from_utf8_lossy(&chmod_opt_out.stderr);
    assert!(
        chmod_opt_out.status.success(),
        "NPM_REFLINK_HARDLINKS=0 --ignore-scripts after chmod u+w failed: {chmod_opt_stderr}"
    );
    assert!(
        chmod_opt_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop after chmod u+w opt-out: {chmod_opt_stderr}"
    );
    let detached_meta = fs::symlink_metadata(&chmod_pkg_json).unwrap();
    assert_eq!(
        detached_meta.nlink(),
        1,
        "mode-changed live Store hardlink must be detached to nlink == 1 on opt-out"
    );
    assert_ne!(
        detached_meta.ino(),
        store_ino,
        "mode-changed live Store hardlink must no longer share the Store inode after opt-out"
    );

    // 9. Hardlinks created outside the Package Store inside an unmarked vanilla package (both a
    //    writable `0644` alias and an intentionally read-only `0444` alias) must keep their shared
    //    inodes and modes across both `NPM_REFLINK_HARDLINKS=0` Fast-Path `noop` and
    //    `--install-strategy=nested` fallback.
    let vanilla_link_proj = make_project(false, "");
    let vanilla_ci_out = isolated_npm_cmd(vanilla_link_proj.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        vanilla_ci_out.status.success(),
        "vanilla ci failed: {}",
        String::from_utf8_lossy(&vanilla_ci_out.stderr)
    );
    let vanilla_pkg_json = vanilla_link_proj
        .path()
        .join("node_modules/plain-dep/package.json");
    let alias_rw = vanilla_link_proj.path().join("alias-package.json");
    fs::hard_link(&vanilla_pkg_json, &alias_rw).unwrap();
    let expected_rw_ino = fs::symlink_metadata(&alias_rw).unwrap().ino();

    let vanilla_index_js = vanilla_link_proj
        .path()
        .join("node_modules/plain-dep/index.js");
    fs::set_permissions(&vanilla_index_js, fs::Permissions::from_mode(0o444)).unwrap();
    let alias_ro = vanilla_link_proj.path().join("alias-index-ro.js");
    fs::hard_link(&vanilla_index_js, &alias_ro).unwrap();
    let expected_ro_ino = fs::symlink_metadata(&alias_ro).unwrap().ino();

    for (label, extra_args) in [
        (
            "noop",
            &["install", "--ignore-scripts", "--no-audit", "--no-fund"][..],
        ),
        (
            "nested-fallback",
            &[
                "install",
                "--install-strategy=nested",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ][..],
        ),
    ] {
        let out = hooked_npm_cmd(
            vanilla_link_proj.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .env("NPM_REFLINK_HARDLINKS", "0")
        .args(extra_args)
        .output()
        .unwrap();
        assert!(
            out.status.success(),
            "NPM_REFLINK_HARDLINKS=0 ({label}) on vanilla hardlinks failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rw_meta = fs::symlink_metadata(&vanilla_pkg_json).unwrap();
        assert_eq!(
            rw_meta.ino(),
            expected_rw_ino,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must preserve external writable hardlink inode"
        );
        assert_eq!(rw_meta.nlink(), 2);
        let ro_meta = fs::symlink_metadata(&vanilla_index_js).unwrap();
        assert_eq!(
            ro_meta.ino(),
            expected_ro_ino,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must preserve external read-only hardlink inode"
        );
        assert_eq!(ro_meta.nlink(), 2);
        assert_eq!(
            ro_meta.permissions().mode() & 0o777,
            0o444,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must preserve external read-only hardlink mode"
        );
    }

    // 10. Unmarked hardlink-preserving checkout copy (`cp -lR --preserve=mode,timestamps` style,
    //     which drops directory xattrs while keeping Store inodes) followed by `chmod u+w` on
    //     `plain-dep/package.json`: `NPM_REFLINK_HARDLINKS=0` must still detach the live Store
    //     alias via `(st_dev, st_ino)` in both Fast-Path `noop` and `--install-strategy=nested`.
    fn copy_hardlink_tree_no_xattr(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let from = entry.path();
            let to = dst.join(entry.file_name());
            let meta = fs::symlink_metadata(&from).unwrap();
            if meta.file_type().is_dir() {
                copy_hardlink_tree_no_xattr(&from, &to);
            } else if meta.file_type().is_file() {
                fs::hard_link(&from, &to).unwrap();
            }
        }
    }

    for (label, extra_args) in [
        (
            "noop",
            &["install", "--ignore-scripts", "--no-audit", "--no-fund"][..],
        ),
        (
            "nested-fallback",
            &[
                "install",
                "--install-strategy=nested",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ][..],
        ),
    ] {
        let src_proj = make_project(false, "");
        let src_ci = hooked_npm_cmd(
            src_proj.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert!(src_ci.status.success());

        let cp_proj = TempDir::new().unwrap();
        copy_hardlink_tree_no_xattr(src_proj.path(), cp_proj.path());
        let cp_pkg_json = cp_proj.path().join("node_modules/plain-dep/package.json");
        let mut cp_perms = fs::symlink_metadata(&cp_pkg_json).unwrap().permissions();
        cp_perms.set_mode(cp_perms.mode() | 0o200);
        fs::set_permissions(&cp_pkg_json, cp_perms).unwrap();
        let store_pkg_ino = fs::symlink_metadata(store_entry.path().join("package.json"))
            .unwrap()
            .ino();

        let opt_out = hooked_npm_cmd(
            cp_proj.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .env("NPM_REFLINK_HARDLINKS", "0")
        .args(extra_args)
        .output()
        .unwrap();
        assert!(
            opt_out.status.success(),
            "NPM_REFLINK_HARDLINKS=0 ({label}) on unmarked cp -lR + chmod u+w failed: {}",
            String::from_utf8_lossy(&opt_out.stderr)
        );
        let detached = fs::symlink_metadata(&cp_pkg_json).unwrap();
        assert_ne!(
            detached.ino(),
            store_pkg_ino,
            "NPM_REFLINK_HARDLINKS=0 ({label}) must detach unmarked Store hardlink after chmod u+w"
        );
    }
}

#[test]
fn real_npm_unrelated_overrides_fast_path_and_fallback_parity() {
    if !assert_npm_available() {
        return;
    }

    let (pkg_a_tgz, pkg_a_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"pkg-a","version":"1.0.0","dependencies":{"shared-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'pkg-a@1.0.0';\n", 0o644),
    ]);
    let (pkg_b_tgz, pkg_b_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"pkg-b","version":"1.0.0","dependencies":{"shared-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'pkg-b@1.0.0';\n", 0o644),
    ]);
    let (shared_tgz, shared_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"shared-pkg","version":"1.0.0","dependencies":{"leaf-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'shared-pkg@1.0.0';\n", 0o644),
    ]);
    let (leaf_tgz, leaf_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"leaf-pkg","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'leaf-pkg@1.0.0';\n", 0o644),
    ]);

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        for (name, ver, tgz, int, deps) in [
            (
                "pkg-a",
                "1.0.0",
                &pkg_a_tgz,
                &pkg_a_int,
                serde_json::json!({"shared-pkg": "^1.0.0"}),
            ),
            (
                "pkg-b",
                "1.0.0",
                &pkg_b_tgz,
                &pkg_b_int,
                serde_json::json!({"shared-pkg": "^1.0.0"}),
            ),
            (
                "shared-pkg",
                "1.0.0",
                &shared_tgz,
                &shared_int,
                serde_json::json!({"leaf-pkg": "^1.0.0"}),
            ),
            (
                "leaf-pkg",
                "1.0.0",
                &leaf_tgz,
                &leaf_int,
                serde_json::json!({}),
            ),
        ] {
            let tgz_path = format!("/{name}/-/{name}-{ver}.tgz");
            routes.insert(tgz_path.clone(), tgz.clone());
            let mut v = serde_json::json!({
                "name": name,
                "version": ver,
                "dist": {
                    "tarball": format!("{base}{tgz_path}"),
                    "integrity": int.to_sri(),
                }
            });
            if !deps.as_object().unwrap().is_empty() {
                v["dependencies"] = deps;
            }
            let pack = serde_json::json!({
                "name": name,
                "versions": { ver: v },
                "dist-tags": { "latest": ver },
            });
            routes.insert(format!("/{name}"), pack.to_string().into_bytes());
        }
        routes
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let npm_major = npm_major_version().unwrap_or(11);
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ActiveOverrideMode {
        Semantic,
        Structural,
        Unsupported1163,
    }
    let active_mode = detect_active_npm_runtime()
        .map(|(_, npm_dir)| {
            let lib = npm_dir.join("node_modules/@npmcli/arborist/lib");
            if let Ok(edge_js) = fs::read_to_string(lib.join("edge.js")) {
                if !edge_js.contains("doOverrideSetsConflict") {
                    return ActiveOverrideMode::Semantic;
                }
                let Ok(override_set_js) = fs::read_to_string(lib.join("override-set.js")) else {
                    return ActiveOverrideMode::Unsupported1163;
                };
                if !override_set_js.contains("haveConflictingRules") {
                    return ActiveOverrideMode::Structural;
                }
                let guarded = edge_js.lines().any(|line| {
                    line.split_once("doOverrideSetsConflict")
                        .is_some_and(|(before, _)| before.contains("this.#to.overrides"))
                });
                return if guarded {
                    ActiveOverrideMode::Semantic
                } else {
                    ActiveOverrideMode::Unsupported1163
                };
            }
            ActiveOverrideMode::Semantic
        })
        .unwrap_or(ActiveOverrideMode::Semantic);

    // Pre-warm the npm cache with the four tarballs by integrity only (no packuments cached),
    // so `--offline` exposes any npm release that marks the shared edge `INVALID` and tries to
    // re-resolve `shared-pkg` from the registry (e.g. npm 11.6.2 failing with `ENOTCACHED`).
    for (int, tgz) in [
        (&pkg_a_int, &pkg_a_tgz),
        (&pkg_b_int, &pkg_b_tgz),
        (&shared_int, &shared_tgz),
        (&leaf_int, &leaf_tgz),
    ] {
        write_cacache_blob(cache.path(), int, tgz);
    }

    let make_lock = || {
        serde_json::json!({
            "name": "unrelated-overrides-fixture",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "unrelated-overrides-fixture",
                    "version": "1.0.0",
                    "dependencies": {
                        "pkg-a": "^1.0.0",
                        "pkg-b": "^1.0.0"
                    }
                },
                "node_modules/pkg-a": {
                    "version": "1.0.0",
                    "resolved": reg.url("/pkg-a/-/pkg-a-1.0.0.tgz"),
                    "integrity": pkg_a_int.to_sri(),
                    "dependencies": { "shared-pkg": "^1.0.0" }
                },
                "node_modules/pkg-b": {
                    "version": "1.0.0",
                    "resolved": reg.url("/pkg-b/-/pkg-b-1.0.0.tgz"),
                    "integrity": pkg_b_int.to_sri(),
                    "dependencies": { "shared-pkg": "^1.0.0" }
                },
                "node_modules/shared-pkg": {
                    "version": "1.0.0",
                    "resolved": reg.url("/shared-pkg/-/shared-pkg-1.0.0.tgz"),
                    "integrity": shared_int.to_sri(),
                    "dependencies": { "leaf-pkg": "^1.0.0" }
                },
                "node_modules/leaf-pkg": {
                    "version": "1.0.0",
                    "resolved": reg.url("/leaf-pkg/-/leaf-pkg-1.0.0.tgz"),
                    "integrity": leaf_int.to_sri()
                }
            }
        })
        .to_string()
    };

    let write_pair = |overrides: serde_json::Value| -> (TempDir, TempDir) {
        let vanilla = TempDir::new().unwrap();
        let hooked = TempDir::new().unwrap();
        let pkg = serde_json::json!({
            "name": "unrelated-overrides-fixture",
            "version": "1.0.0",
            "dependencies": {
                "pkg-a": "^1.0.0",
                "pkg-b": "^1.0.0"
            },
            "overrides": overrides
        })
        .to_string();
        let lock = make_lock();
        for dir in [vanilla.path(), hooked.path()] {
            fs::write(dir.join("package.json"), &pkg).unwrap();
            fs::write(dir.join("package-lock.json"), &lock).unwrap();
            fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        }
        (vanilla, hooked)
    };

    // 1. Non-conflicting flat and nested overrides tested with `--offline` and uncached
    //    packuments: take the Fast-Path on npm 10, 11.6.4+, and 12+, and preserve the structural
    //    fallback on early npm 11 (`11.0.0`–`11.6.3`) where vanilla `npm ci --offline` fails.
    for (label, overrides) in [
        (
            "flat unrelated overrides",
            serde_json::json!({ "pkg-a": "^1.0.0", "pkg-b": "^1.0.0" }),
        ),
        (
            "nested disjoint overrides",
            serde_json::json!({
                "pkg-a": { "leaf-pkg": "^1.0.0" },
                "pkg-b": { "other-pkg": "2.0.0" }
            }),
        ),
        (
            "nested compatible same-key overrides",
            serde_json::json!({
                "pkg-a": { "leaf-pkg": "^1.0.0" },
                "pkg-b": { "leaf-pkg": "1.0.0" }
            }),
        ),
    ] {
        let (vanilla, hooked) = write_pair(overrides);
        let v_out = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
            .args([
                "ci",
                "--offline",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ])
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            hooked.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
        let h_stderr = String::from_utf8_lossy(&h_out.stderr);
        assert_eq!(
            h_out.status.success(),
            v_out.status.success(),
            "hooked vs vanilla offline exit mismatch ({label})\nvanilla: {}\nhooked: {h_stderr}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        match active_mode {
            ActiveOverrideMode::Semantic => {
                assert!(
                    v_out.status.success(),
                    "vanilla ci --offline ({label}) failed: {}",
                    String::from_utf8_lossy(&v_out.stderr)
                );
                assert!(
                    h_stderr.contains("fast-path status=done"),
                    "expected Fast-Path done for {label}, got stderr: {h_stderr}"
                );
                assert_trees_match_npm(
                    &snapshot_tree(&vanilla.path().join("node_modules")),
                    &snapshot_tree(&hooked.path().join("node_modules")),
                    npm_major < 11,
                );
            }
            ActiveOverrideMode::Structural => {
                assert!(
                    !v_out.status.success(),
                    "expected early npm 11 vanilla ci --offline ({label}) to fail"
                );
                assert!(
                    h_stderr.contains("fast-path status=fallback"),
                    "expected Fast-Path fallback on early npm 11 for {label}, got stderr: {h_stderr}"
                );
                assert!(
                    h_stderr.contains("unrelated overrides"),
                    "expected structural fallback reason for {label}, got stderr: {h_stderr}"
                );
            }
            ActiveOverrideMode::Unsupported1163 => {
                assert!(
                    h_stderr.contains("fast-path status=fallback"),
                    "expected Fast-Path fallback on npm 11.6.3 for {label}, got stderr: {h_stderr}"
                );
                assert!(
                    h_stderr.contains("npm 11.6.3"),
                    "expected npm 11.6.3 fallback reason for {label}, got stderr: {h_stderr}"
                );
            }
        }
    }

    // 2. Conflicting unrelated nested overrides fall back to npm and match vanilla `npm ci`.
    let (vanilla_c, hooked_c) = write_pair(serde_json::json!({
        "pkg-a": { "other-pkg": "1.0.0" },
        "pkg-b": { "other-pkg": "2.0.0" }
    }));
    let v_out = isolated_npm_cmd(vanilla_c.path(), scratch.path(), cache.path())
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    let h_out = hooked_npm_cmd(
        hooked_c.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
    let expected_reason = match active_mode {
        ActiveOverrideMode::Semantic => "conflicting overrides",
        ActiveOverrideMode::Structural => "unrelated overrides",
        ActiveOverrideMode::Unsupported1163 => "npm 11.6.3",
    };
    assert!(
        h_stderr.contains(expected_reason),
        "expected `{expected_reason}` fallback in debug stderr, got: {h_stderr}"
    );
    assert_eq!(
        h_out.status.success(),
        v_out.status.success(),
        "hooked vs vanilla exit status mismatch on conflicting overrides\nvanilla: {}\nhooked: {h_stderr}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    if v_out.status.success() {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla_c.path().join("node_modules")),
            &snapshot_tree(&hooked_c.path().join("node_modules")),
            npm_major < 11,
        );
    }

    // 3. Explicit npm 11.6.2, 11.6.3, and 11.6.4 runtime regressions with faithful published
    //    `edge.js` / `override-set.js` checks on the cached offline fixture:
    //    - 11.6.2 falls back structurally on flat unrelated overrides (`unrelated overrides`)
    //    - 11.6.3 (with the real unguarded `doOverrideSetsConflict(this.overrides, this.#to.overrides)`
    //      call) falls back on both flat unrelated overrides and a single simple override
    //    - 11.6.4 (with the `this.#to.overrides &&` guard before the call) takes the Fast-Path
    let (_v_unused, fp_proj) =
        write_pair(serde_json::json!({ "pkg-a": "^1.0.0", "pkg-b": "^1.0.0" }));
    let (_v_simple_unused, fp_simple_proj) = write_pair(serde_json::json!({ "leaf-pkg": "1.0.0" }));
    let make_fake_npm = |ver: &str, edge_js: &str, override_set_js: &str| {
        let dir = TempDir::new().unwrap();
        let npm_dir = dir.path().join("lib/node_modules/npm");
        let lib = npm_dir.join("node_modules/@npmcli/arborist/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(
            npm_dir.join("package.json"),
            serde_json::json!({ "name": "npm", "version": ver }).to_string(),
        )
        .unwrap();
        fs::write(lib.join("edge.js"), edge_js).unwrap();
        fs::write(lib.join("override-set.js"), override_set_js).unwrap();
        (dir, npm_dir)
    };
    let (_npm1162_dir, npm1162_npm) = make_fake_npm(
        "11.6.2",
        "} else if (this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static doOverrideSetsConflict (first, second) { return this.findSpecificOverrideSet(first, second) === undefined }",
    );
    let (_npm1163_dir, npm1163_npm) = make_fake_npm(
        "11.6.3",
        "} else if (this.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static haveConflictingRules (first, second) { return false }",
    );
    let (_npm1164_dir, npm1164_npm) = make_fake_npm(
        "11.6.4",
        "} else if (this.overrides && this.#to.overrides && this.#to.edgesOut.size && OverrideSet.doOverrideSetsConflict(this.overrides, this.#to.overrides)) {",
        "static haveConflictingRules (first, second) { return false }",
    );
    let run_fast_path_for_npm = |proj_dir: &Path, npm_dir: &Path| {
        let out = Command::new(bin_path())
            .args([
                "fast-path",
                "--cwd",
                &proj_dir.to_string_lossy(),
                "--node",
                &scratch.path().join("bin/node").to_string_lossy(),
                "--npm-dir",
                &npm_dir.to_string_lossy(),
                "--",
                "ci",
                "--offline",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ])
            .env("NPM_REFLINK_DIR", store_dir.path())
            .env("npm_config_cache", cache.path())
            .env("npm_config_userconfig", scratch.path().join("empty.npmrc"))
            .env(
                "npm_config_globalconfig",
                scratch.path().join("empty-global.npmrc"),
            )
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "fast-path command failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };

    let res_1162 = run_fast_path_for_npm(fp_proj.path(), &npm1162_npm);
    assert_eq!(res_1162["status"], "fallback", "{res_1162}");
    assert!(
        res_1162["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("unrelated overrides"),
        "expected structural fallback on npm 11.6.2, got {res_1162}"
    );

    let res_1163_flat = run_fast_path_for_npm(fp_proj.path(), &npm1163_npm);
    assert_eq!(res_1163_flat["status"], "fallback", "{res_1163_flat}");
    assert!(
        res_1163_flat["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("npm 11.6.3"),
        "expected npm 11.6.3 fallback on flat overrides, got {res_1163_flat}"
    );

    let res_1163_simple = run_fast_path_for_npm(fp_simple_proj.path(), &npm1163_npm);
    assert_eq!(res_1163_simple["status"], "fallback", "{res_1163_simple}");
    assert!(
        res_1163_simple["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("npm 11.6.3"),
        "expected npm 11.6.3 fallback even on a single override, got {res_1163_simple}"
    );

    let res_1164 = run_fast_path_for_npm(fp_proj.path(), &npm1164_npm);
    assert_eq!(res_1164["status"], "done", "{res_1164}");
}

/// Verifies root `overrides` targeting direct and transitive workspace dependencies (matching the
/// `WordPress/gutenberg` `packages/eslint-plugin -> eslint-plugin-import -> peer eslint` shape)
/// against real npm:
/// - On npm 11.18+ and 12+ (`active_npm_forwards_workspace_overrides()`), vanilla `npm ci` accepts
///   the lockfile, hooked `npm ci` takes the Fast-Path Install (`status=done`), and the trees match.
/// - On npm 10 and earlier npm 11, hooked `npm ci` falls back (`status=fallback`) and matches
///   vanilla npm's outcome.
#[test]
fn real_npm_workspace_overrides_fast_path_and_fallback_parity() {
    if !assert_npm_available() {
        return;
    }

    let (core_tgz, core_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"core-lib","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'core-2';\n", 0o644),
    ]);
    let (plugin_tgz, plugin_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"plugin-a","version":"1.0.0","peerDependencies":{"core-lib":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'plugin-1';\n", 0o644),
    ]);
    let (direct_tgz, direct_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"direct-dep","version":"2.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'direct-2';\n", 0o644),
    ]);

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        for (name, ver, tgz, int, peers) in [
            (
                "core-lib",
                "2.0.0",
                &core_tgz,
                &core_int,
                serde_json::json!({}),
            ),
            (
                "plugin-a",
                "1.0.0",
                &plugin_tgz,
                &plugin_int,
                serde_json::json!({"core-lib": "^1.0.0"}),
            ),
            (
                "direct-dep",
                "2.0.0",
                &direct_tgz,
                &direct_int,
                serde_json::json!({}),
            ),
        ] {
            let tgz_path = format!("/{name}/-/{name}-{ver}.tgz");
            routes.insert(tgz_path.clone(), tgz.clone());
            let mut v = serde_json::json!({
                "name": name,
                "version": ver,
                "dist": {
                    "tarball": format!("{base}{tgz_path}"),
                    "integrity": int.to_sri(),
                }
            });
            if !peers.as_object().unwrap().is_empty() {
                v["peerDependencies"] = peers;
            }
            let pack = serde_json::json!({
                "name": name,
                "versions": { ver: v },
                "dist-tags": { "latest": ver },
            });
            routes.insert(format!("/{name}"), pack.to_string().into_bytes());
        }
        routes
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    write_cacache_blob(cache.path(), &core_int, &core_tgz);
    write_cacache_blob(cache.path(), &plugin_int, &plugin_tgz);
    write_cacache_blob(cache.path(), &direct_int, &direct_tgz);

    let root_pkg = serde_json::json!({
        "name": "ws-overrides-e2e",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "devDependencies": {
            "core-lib": "^2.0.0"
        },
        "overrides": {
            "direct-dep": "2.0.0",
            "plugin-a": {
                "core-lib": "^2.0.0"
            }
        }
    })
    .to_string();
    let ws_pkg = serde_json::json!({
        "name": "@demo/ws-plugin",
        "version": "1.0.0",
        "dependencies": {
            "direct-dep": "^1.0.0",
            "plugin-a": "^1.0.0"
        }
    })
    .to_string();
    let lock = serde_json::json!({
        "name": "ws-overrides-e2e",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "ws-overrides-e2e",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "devDependencies": {
                    "core-lib": "^2.0.0"
                }
            },
            "packages/ws-plugin": {
                "name": "@demo/ws-plugin",
                "version": "1.0.0",
                "dependencies": {
                    "direct-dep": "^1.0.0",
                    "plugin-a": "^1.0.0"
                }
            },
            "node_modules/@demo/ws-plugin": {
                "resolved": "packages/ws-plugin",
                "link": true
            },
            "node_modules/core-lib": {
                "version": "2.0.0",
                "resolved": reg.url("/core-lib/-/core-lib-2.0.0.tgz"),
                "integrity": core_int.to_sri(),
                "dev": true
            },
            "node_modules/direct-dep": {
                "version": "2.0.0",
                "resolved": reg.url("/direct-dep/-/direct-dep-2.0.0.tgz"),
                "integrity": direct_int.to_sri()
            },
            "node_modules/plugin-a": {
                "version": "1.0.0",
                "resolved": reg.url("/plugin-a/-/plugin-a-1.0.0.tgz"),
                "integrity": plugin_int.to_sri(),
                "peerDependencies": {
                    "core-lib": "^1.0.0"
                }
            }
        }
    })
    .to_string();

    let vanilla = TempDir::new().unwrap();
    let hooked = TempDir::new().unwrap();
    for dir in [vanilla.path(), hooked.path()] {
        fs::create_dir_all(dir.join("packages/ws-plugin")).unwrap();
        fs::write(dir.join("package.json"), &root_pkg).unwrap();
        fs::write(dir.join("packages/ws-plugin/package.json"), &ws_pkg).unwrap();
        fs::write(dir.join("package-lock.json"), &lock).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
    }

    let v_out = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    let h_out = hooked_npm_cmd(
        hooked.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();

    let npm_major = npm_major_version().unwrap_or(11);
    let h_stderr = String::from_utf8_lossy(&h_out.stderr);
    assert_eq!(
        h_out.status.success(),
        v_out.status.success(),
        "hooked vs vanilla exit mismatch on workspace overrides (npm {npm_major})\nvanilla: {}\nhooked: {h_stderr}",
        String::from_utf8_lossy(&v_out.stderr)
    );

    if common::active_npm_forwards_workspace_overrides() {
        assert!(
            v_out.status.success(),
            "vanilla npm ci failed on workspace overrides: {}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        assert!(
            h_stderr.contains("fast-path status=done"),
            "expected Fast-Path Install done on npm {npm_major}, got stderr: {h_stderr}"
        );
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.path().join("node_modules")),
            &snapshot_tree(&hooked.path().join("node_modules")),
            npm_major < 11,
        );
    } else {
        assert!(
            h_stderr.contains("fast-path status=fallback"),
            "expected Fast-Path fallback on conservative npm {npm_major}, got stderr: {h_stderr}"
        );
        if v_out.status.success() {
            assert_trees_match_npm(
                &snapshot_tree(&vanilla.path().join("node_modules")),
                &snapshot_tree(&hooked.path().join("node_modules")),
                npm_major < 11,
            );
        }
    }

    // 2. A nested override reaching a workspace through a package dependency (`caller-pkg ->
    //    ws-target -> nested-dep`) must be enforced whether the workspace link's `resolved` path
    //    is canonical (`"packages/ws-target"`) or dot-prefixed (`"./packages/ws-target"`).
    let (caller_tgz, caller_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"caller-pkg","version":"1.0.0","dependencies":{"ws-target":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'caller-1';\n", 0o644),
    ]);
    let (nested_tgz, nested_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"nested-dep","version":"2.0.5"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'nested-2.0.5';\n", 0o644),
    ]);
    let reg2 = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        for (name, ver, tgz, int, deps) in [
            (
                "caller-pkg",
                "1.0.0",
                &caller_tgz,
                &caller_int,
                serde_json::json!({"ws-target": "^1.0.0"}),
            ),
            (
                "nested-dep",
                "2.0.5",
                &nested_tgz,
                &nested_int,
                serde_json::json!({}),
            ),
            (
                "direct-dep",
                "2.0.0",
                &direct_tgz,
                &direct_int,
                serde_json::json!({}),
            ),
        ] {
            let tgz_path = format!("/{name}/-/{name}-{ver}.tgz");
            routes.insert(tgz_path.clone(), tgz.clone());
            let mut v = serde_json::json!({
                "name": name,
                "version": ver,
                "dist": {
                    "tarball": format!("{base}{tgz_path}"),
                    "integrity": int.to_sri(),
                }
            });
            if !deps.as_object().unwrap().is_empty() {
                v["dependencies"] = deps;
            }
            let pack = serde_json::json!({
                "name": name,
                "versions": { ver: v },
                "dist-tags": { "latest": ver },
            });
            routes.insert(format!("/{name}"), pack.to_string().into_bytes());
        }
        routes
    });
    write_cacache_blob(cache.path(), &caller_int, &caller_tgz);
    write_cacache_blob(cache.path(), &nested_int, &nested_tgz);

    let nested_root_pkg = serde_json::json!({
        "name": "ws-nested-link-e2e",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": {
            "caller-pkg": "1.0.0"
        },
        "overrides": {
            "caller-pkg": {
                "nested-dep": "2.0.4"
            },
            "direct-dep": "2.0.0"
        }
    })
    .to_string();
    let nested_ws_pkg = serde_json::json!({
        "name": "ws-target",
        "version": "1.0.0",
        "dependencies": {
            "nested-dep": "^2.0.0",
            "direct-dep": "^1.0.0"
        }
    })
    .to_string();

    for link_resolved in ["packages/ws-target", "./packages/ws-target"] {
        let nested_lock = serde_json::json!({
            "name": "ws-nested-link-e2e",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "ws-nested-link-e2e",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": {
                        "caller-pkg": "1.0.0"
                    }
                },
                "packages/ws-target": {
                    "name": "ws-target",
                    "version": "1.0.0",
                    "dependencies": {
                        "nested-dep": "^2.0.0",
                        "direct-dep": "^1.0.0"
                    }
                },
                "node_modules/ws-target": {
                    "resolved": link_resolved,
                    "link": true
                },
                "node_modules/caller-pkg": {
                    "version": "1.0.0",
                    "resolved": reg2.url("/caller-pkg/-/caller-pkg-1.0.0.tgz"),
                    "integrity": caller_int.to_sri(),
                    "dependencies": {
                        "ws-target": "^1.0.0"
                    }
                },
                "node_modules/nested-dep": {
                    "version": "2.0.5",
                    "resolved": reg2.url("/nested-dep/-/nested-dep-2.0.5.tgz"),
                    "integrity": nested_int.to_sri()
                },
                "node_modules/direct-dep": {
                    "version": "2.0.0",
                    "resolved": reg2.url("/direct-dep/-/direct-dep-2.0.0.tgz"),
                    "integrity": direct_int.to_sri()
                }
            }
        })
        .to_string();

        let v_dir = TempDir::new().unwrap();
        let h_dir = TempDir::new().unwrap();
        for dir in [v_dir.path(), h_dir.path()] {
            fs::create_dir_all(dir.join("packages/ws-target")).unwrap();
            fs::write(dir.join("package.json"), &nested_root_pkg).unwrap();
            fs::write(dir.join("packages/ws-target/package.json"), &nested_ws_pkg).unwrap();
            fs::write(dir.join("package-lock.json"), &nested_lock).unwrap();
            fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg2.url(""))).unwrap();
        }
        let v_nested = isolated_npm_cmd(v_dir.path(), scratch.path(), cache.path())
            .args([
                "ci",
                "--offline",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ])
            .output()
            .unwrap();
        let h_nested = hooked_npm_cmd(
            h_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
        let h_nested_stderr = String::from_utf8_lossy(&h_nested.stderr);
        assert_eq!(
            h_nested.status.success(),
            v_nested.status.success(),
            "exit mismatch for link resolved={link_resolved}\nvanilla: {}\nhooked: {h_nested_stderr}",
            String::from_utf8_lossy(&v_nested.stderr)
        );
        assert!(
            h_nested_stderr.contains("fast-path status=fallback"),
            "expected Fast-Path fallback for link resolved={link_resolved}, got stderr: {h_nested_stderr}"
        );
        if common::active_npm_forwards_workspace_overrides() {
            assert!(
                !v_nested.status.success(),
                "expected plain npm ci to reject mismatched nested override for link resolved={link_resolved}"
            );
            assert!(
                h_nested_stderr.contains("nested-dep@2.0.4"),
                "expected nested-dep@2.0.4 mismatch reason for link resolved={link_resolved}, got: {h_nested_stderr}"
            );
        }
    }
}

#[test]
fn real_npm_ci_and_install_engine_strict_dev_engines_and_optional_pruning_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };

    let (ok_tgz, ok_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"ok-eng","version":"1.0.0","engines":{"node":">=v12.0.0","npm":">=6.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'ok';\n", 0o644),
    ]);
    let (arr_tgz, arr_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"legacy-arr-eng","version":"1.0.0","engines":["node >= 999.0.0"]}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'arr';\n", 0o644),
    ]);
    let (bad_tgz, bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"bad-eng","version":"1.0.0","engines":{"node":">=999.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'bad';\n", 0o644),
    ]);
    let (opt_parent_tgz, opt_parent_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"opt-eng-parent","version":"1.0.0","engines":{"node":">=999.0.0"},"dependencies":{"opt-eng-child":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'opt-parent';\n", 0o644),
    ]);
    let (opt_child_tgz, opt_child_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"opt-eng-child","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'opt-child';\n", 0o644),
    ]);

    let reg = LocalTarballRegistry::start_with(|_base| {
        BTreeMap::from([
            ("/ok-eng/-/ok-eng-1.0.0.tgz".to_owned(), ok_tgz.clone()),
            (
                "/legacy-arr-eng/-/legacy-arr-eng-1.0.0.tgz".to_owned(),
                arr_tgz.clone(),
            ),
            ("/bad-eng/-/bad-eng-1.0.0.tgz".to_owned(), bad_tgz.clone()),
            (
                "/opt-eng-parent/-/opt-eng-parent-1.0.0.tgz".to_owned(),
                opt_parent_tgz.clone(),
            ),
            (
                "/opt-eng-child/-/opt-eng-child-1.0.0.tgz".to_owned(),
                opt_child_tgz.clone(),
            ),
        ])
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    // Pre-populate cacache so both plain npm and the Cacache Bridge / Fast-Path run offline.
    for (tgz, int) in [
        (&ok_tgz, &ok_int),
        (&arr_tgz, &arr_int),
        (&bad_tgz, &bad_int),
        (&opt_parent_tgz, &opt_parent_int),
        (&opt_child_tgz, &opt_child_int),
    ] {
        write_cacache_blob(cache.path(), int, tgz);
    }

    let registry_line = format!("registry={}/\n", reg.url(""));

    // 1. Passing `engine-strict = true` + optional package pruned by `engines.node` + legacy
    //    array-form `engines`: `npm ci` takes Fast-Path (`status=done`), repeat `npm install`
    //    reports `status=noop`, and `node_modules` matches plain npm.
    let root_ok = serde_json::json!({
        "name": "engine-strict-app",
        "version": "1.0.0",
        "engines": { "node": ">=12.0.0", "npm": ">=6.0.0" },
        "dependencies": {
            "ok-eng": "1.0.0",
            "legacy-arr-eng": "1.0.0"
        },
        "optionalDependencies": {
            "opt-eng-parent": "1.0.0"
        }
    })
    .to_string();
    let lock_ok = serde_json::json!({
        "name": "engine-strict-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "engine-strict-app",
                "version": "1.0.0",
                "engines": { "node": ">=12.0.0", "npm": ">=6.0.0" },
                "dependencies": {
                    "ok-eng": "1.0.0",
                    "legacy-arr-eng": "1.0.0"
                },
                "optionalDependencies": {
                    "opt-eng-parent": "1.0.0"
                }
            },
            "node_modules/ok-eng": {
                "version": "1.0.0",
                "resolved": reg.url("/ok-eng/-/ok-eng-1.0.0.tgz"),
                "integrity": ok_int.to_sri(),
                "engines": { "node": ">=v12.0.0", "npm": ">=6.0.0" }
            },
            "node_modules/legacy-arr-eng": {
                "version": "1.0.0",
                "resolved": reg.url("/legacy-arr-eng/-/legacy-arr-eng-1.0.0.tgz"),
                "integrity": arr_int.to_sri(),
                "engines": ["node >= 999.0.0"]
            },
            "node_modules/opt-eng-parent": {
                "version": "1.0.0",
                "optional": true,
                "resolved": reg.url("/opt-eng-parent/-/opt-eng-parent-1.0.0.tgz"),
                "integrity": opt_parent_int.to_sri(),
                "engines": { "node": ">=999.0.0" },
                "dependencies": {
                    "opt-eng-child": "^1.0.0"
                }
            },
            "node_modules/opt-eng-child": {
                "version": "1.0.0",
                "optional": true,
                "resolved": reg.url("/opt-eng-child/-/opt-eng-child-1.0.0.tgz"),
                "integrity": opt_child_int.to_sri()
            }
        }
    })
    .to_string();

    let v_ok = TempDir::new().unwrap();
    let h_ok = TempDir::new().unwrap();
    for dir in [v_ok.path(), h_ok.path()] {
        fs::write(dir.join("package.json"), &root_ok).unwrap();
        fs::write(dir.join("package-lock.json"), &lock_ok).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("{registry_line}engine-strict = true\n"),
        )
        .unwrap();
    }
    let v_ok_out = isolated_npm_cmd(v_ok.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        v_ok_out.status.success(),
        "vanilla npm ci failed: {}",
        String::from_utf8_lossy(&v_ok_out.stderr)
    );
    let h_ok_out = hooked_npm_cmd(
        h_ok.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_ok_stderr = String::from_utf8_lossy(&h_ok_out.stderr);
    assert!(
        h_ok_out.status.success(),
        "hooked npm ci failed: {h_ok_stderr}"
    );
    assert!(
        h_ok_stderr.contains("fast-path status=done"),
        "expected Fast-Path done for passing engine-strict=true, got: {h_ok_stderr}"
    );
    assert!(!h_ok.path().join("node_modules/opt-eng-parent").exists());
    assert!(!h_ok.path().join("node_modules/opt-eng-child").exists());
    assert_trees_match_npm(
        &snapshot_tree(&v_ok.path().join("node_modules")),
        &snapshot_tree(&h_ok.path().join("node_modules")),
        npm_major < 11,
    );

    // Repeat `npm install` takes the Fast-Path no-op path.
    let h_repeat = hooked_npm_cmd(
        h_ok.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "install",
        "--offline",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_repeat_stderr = String::from_utf8_lossy(&h_repeat.stderr);
    assert!(
        h_repeat.status.success(),
        "repeat install failed: {h_repeat_stderr}"
    );
    assert!(
        h_repeat_stderr.contains("fast-path status=noop"),
        "expected Fast-Path noop on repeat install with engine-strict=true, got: {h_repeat_stderr}"
    );

    // 2. Failing `engine-strict = true` falls back before touching `node_modules` and matches
    //    plain npm's `EBADENGINE` failure; `--no-engine-strict` overrides it back onto Fast-Path.
    let root_bad = serde_json::json!({
        "name": "engine-strict-bad",
        "version": "1.0.0",
        "dependencies": { "bad-eng": "1.0.0" }
    })
    .to_string();
    let lock_bad = serde_json::json!({
        "name": "engine-strict-bad",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "engine-strict-bad",
                "version": "1.0.0",
                "dependencies": { "bad-eng": "1.0.0" }
            },
            "node_modules/bad-eng": {
                "version": "1.0.0",
                "resolved": reg.url("/bad-eng/-/bad-eng-1.0.0.tgz"),
                "integrity": bad_int.to_sri(),
                "engines": { "node": ">=999.0.0" }
            }
        }
    })
    .to_string();

    let v_bad = TempDir::new().unwrap();
    let h_bad = TempDir::new().unwrap();
    for dir in [v_bad.path(), h_bad.path()] {
        fs::write(dir.join("package.json"), &root_bad).unwrap();
        fs::write(dir.join("package-lock.json"), &lock_bad).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("{registry_line}engine-strict = true\n"),
        )
        .unwrap();
    }
    let v_bad_out = isolated_npm_cmd(v_bad.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_bad_out = hooked_npm_cmd(
        h_bad.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let v_bad_stderr = String::from_utf8_lossy(&v_bad_out.stderr);
    let h_bad_stderr = String::from_utf8_lossy(&h_bad_out.stderr);
    assert!(!v_bad_out.status.success(), "expected vanilla EBADENGINE");
    assert_eq!(
        h_bad_out.status.code(),
        v_bad_out.status.code(),
        "exit code mismatch\nvanilla: {v_bad_stderr}\nhooked: {h_bad_stderr}"
    );
    assert!(
        h_bad_stderr.contains("fast-path status=fallback") && h_bad_stderr.contains("EBADENGINE"),
        "expected Fast-Path fallback + EBADENGINE, got: {h_bad_stderr}"
    );
    assert!(
        !h_bad.path().join("node_modules/bad-eng").exists(),
        "node_modules must not be materialized on EBADENGINE failure"
    );

    // `--no-engine-strict` on an incompatible package falls back so npm emits its `EBADENGINE`
    // warning (matching vanilla npm's exit 0 + warning), while `--no-engine-strict` on a
    // compatible package stays on the Fast-Path.
    let v_nostrict = isolated_npm_cmd(v_bad.path(), scratch.path(), cache.path())
        .args([
            "ci",
            "--no-engine-strict",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    let h_nostrict = hooked_npm_cmd(
        h_bad.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--no-engine-strict",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_nostrict_stderr = String::from_utf8_lossy(&h_nostrict.stderr);
    assert!(v_nostrict.status.success());
    assert!(
        h_nostrict.status.success(),
        "expected success with --no-engine-strict: {h_nostrict_stderr}"
    );
    assert!(
        h_nostrict_stderr.contains("fast-path status=fallback")
            && h_nostrict_stderr.contains("EBADENGINE"),
        "expected fallback + EBADENGINE warning with --no-engine-strict on incompatible package, got: {h_nostrict_stderr}"
    );
    let h_nostrict_ok = hooked_npm_cmd(
        h_ok.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--no-engine-strict",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_nostrict_ok_stderr = String::from_utf8_lossy(&h_nostrict_ok.stderr);
    assert!(
        h_nostrict_ok.status.success() && h_nostrict_ok_stderr.contains("fast-path status=done"),
        "expected Fast-Path done with --no-engine-strict on compatible package, got: {h_nostrict_ok_stderr}"
    );

    // 2a. With `engine-strict` unset, the incompatible package stays on the Fast-Path, which
    //     prints npm's `EBADENGINE` warning with `required` in the lockfile's key order (`npm`
    //     before `node`), on the fresh install and on the no-op repeat.
    let lock_warn = lock_bad.replace(
        r#""engines":{"node":">=999.0.0"}"#,
        r#""engines":{"npm":">=1.0.0","node":">=999.0.0"}"#,
    );
    assert_ne!(lock_warn, lock_bad, "fixture must reorder `engines`");
    let v_warn = TempDir::new().unwrap();
    let h_warn = TempDir::new().unwrap();
    for dir in [v_warn.path(), h_warn.path()] {
        fs::write(dir.join("package.json"), &root_bad).unwrap();
        fs::write(dir.join("package-lock.json"), &lock_warn).unwrap();
        fs::write(dir.join(".npmrc"), &registry_line).unwrap();
    }
    let ebadengine = |stderr: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(stderr)
            .lines()
            .filter(|l| l.starts_with("npm warn EBADENGINE"))
            .map(str::to_owned)
            .collect()
    };
    let v_warn_out = isolated_npm_cmd(v_warn.path(), scratch.path(), cache.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(v_warn_out.status.success());
    let v_warn_lines = ebadengine(&v_warn_out.stderr);
    assert!(
        v_warn_lines
            .iter()
            .any(|l| l.contains("required: { npm: '>=1.0.0', node: '>=999.0.0' }")),
        "vanilla npm must warn: {v_warn_lines:?}"
    );
    for args in [["ci"], ["install"]] {
        let h_warn_out = hooked_npm_cmd(
            h_warn.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(args)
        .args(["--offline", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let h_warn_stderr = String::from_utf8_lossy(&h_warn_out.stderr);
        let status = if args == ["ci"] { "done" } else { "noop" };
        assert!(
            h_warn_out.status.success()
                && h_warn_stderr.contains(&format!("fast-path status={status}")),
            "expected Fast-Path {status} with engine-strict unset, got: {h_warn_stderr}"
        );
        assert_eq!(
            ebadengine(&h_warn_out.stderr),
            v_warn_lines,
            "npm {args:?}: EBADENGINE warnings differ from plain npm"
        );
    }

    // 2b. `--engine-strict --omit=dev` with an incompatible devDependency: npm 10 rejects it
    //     with `EBADENGINE` (so Fast-Path must fall back), whereas npm 11+ skips omitted
    //     dependencies (so Fast-Path takes `status=done`).
    let root_omit = serde_json::json!({
        "name": "engine-strict-omit-dev",
        "version": "1.0.0",
        "dependencies": { "ok-eng": "1.0.0" },
        "devDependencies": { "bad-eng": "1.0.0" }
    })
    .to_string();
    let lock_omit = serde_json::json!({
        "name": "engine-strict-omit-dev",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "engine-strict-omit-dev",
                "version": "1.0.0",
                "dependencies": { "ok-eng": "1.0.0" },
                "devDependencies": { "bad-eng": "1.0.0" }
            },
            "node_modules/ok-eng": {
                "version": "1.0.0",
                "resolved": reg.url("/ok-eng/-/ok-eng-1.0.0.tgz"),
                "integrity": ok_int.to_sri(),
                "engines": { "node": ">=v12.0.0", "npm": ">=6.0.0" }
            },
            "node_modules/bad-eng": {
                "version": "1.0.0",
                "dev": true,
                "resolved": reg.url("/bad-eng/-/bad-eng-1.0.0.tgz"),
                "integrity": bad_int.to_sri(),
                "engines": { "node": ">=999.0.0" }
            }
        }
    })
    .to_string();
    let v_omit = TempDir::new().unwrap();
    let h_omit = TempDir::new().unwrap();
    for dir in [v_omit.path(), h_omit.path()] {
        fs::write(dir.join("package.json"), &root_omit).unwrap();
        fs::write(dir.join("package-lock.json"), &lock_omit).unwrap();
        fs::write(dir.join(".npmrc"), &registry_line).unwrap();
    }
    let v_omit_out = isolated_npm_cmd(v_omit.path(), scratch.path(), cache.path())
        .args([
            "ci",
            "--engine-strict",
            "--omit=dev",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    let h_omit_out = hooked_npm_cmd(
        h_omit.path(),
        scratch.path(),
        cache.path(),
        store_dir.path(),
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--offline",
        "--engine-strict",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .output()
    .unwrap();
    let h_omit_stderr = String::from_utf8_lossy(&h_omit_out.stderr);
    assert_eq!(
        h_omit_out.status.code(),
        v_omit_out.status.code(),
        "exit code mismatch for --engine-strict --omit=dev\nvanilla: {}\nhooked: {h_omit_stderr}",
        String::from_utf8_lossy(&v_omit_out.stderr)
    );
    let skips_omitted = common::active_npm_skips_omitted_engine_checks();
    if skips_omitted {
        assert!(
            h_omit_stderr.contains("fast-path status=done"),
            "expected Fast-Path done for --engine-strict --omit=dev on npm {npm_major}, got: {h_omit_stderr}"
        );
    } else {
        assert!(
            h_omit_stderr.contains("fast-path status=fallback"),
            "expected Fast-Path fallback for --engine-strict --omit=dev on npm {npm_major}, got: {h_omit_stderr}"
        );
    }
    if v_omit_out.status.success() {
        assert_trees_match_npm(
            &snapshot_tree(&v_omit.path().join("node_modules")),
            &snapshot_tree(&h_omit.path().join("node_modules")),
            npm_major < 11,
        );
    } else {
        assert!(
            !skips_omitted,
            "probe must stay conservative when vanilla npm rejects omitted engines"
        );
        assert!(
            h_omit_stderr.contains("EBADENGINE"),
            "expected EBADENGINE for --engine-strict --omit=dev on npm {npm_major}, got: {h_omit_stderr}"
        );
        assert!(!h_omit.path().join("node_modules/ok-eng").exists());
    }

    // 3. Root `devEngines` parity (on npm 10.9+ / 11+ / 12+ where npm enforces `devEngines`).
    if common::active_npm_supports_dev_engines() {
        // (a) Passing `devEngines` + failing root `engines` under `engine-strict = true` stays on
        //     Fast-Path (Arborist skips root `engines` when root `devEngines` is present).
        let dev_pass_dir = TempDir::new().unwrap();
        let dev_pass_pkg = serde_json::json!({
            "name": "dev-engines-pass",
            "version": "1.0.0",
            "engines": { "node": ">=999.0.0" },
            "devEngines": {
                "runtime": { "name": "node", "version": ">=12.0.0" },
                "packageManager": { "name": "npm", "version": ">=6.0.0", "onFail": "error" }
            },
            "dependencies": { "ok-eng": "1.0.0" }
        })
        .to_string();
        let dev_pass_lock = serde_json::json!({
            "name": "dev-engines-pass",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "dev-engines-pass",
                    "version": "1.0.0",
                    "engines": { "node": ">=999.0.0" },
                    "dependencies": { "ok-eng": "1.0.0" }
                },
                "node_modules/ok-eng": {
                    "version": "1.0.0",
                    "resolved": reg.url("/ok-eng/-/ok-eng-1.0.0.tgz"),
                    "integrity": ok_int.to_sri()
                }
            }
        })
        .to_string();
        fs::write(dev_pass_dir.path().join("package.json"), &dev_pass_pkg).unwrap();
        fs::write(
            dev_pass_dir.path().join("package-lock.json"),
            &dev_pass_lock,
        )
        .unwrap();
        fs::write(
            dev_pass_dir.path().join(".npmrc"),
            format!("{registry_line}engine-strict = true\n"),
        )
        .unwrap();
        let h_dev_pass = hooked_npm_cmd(
            dev_pass_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
        let h_dev_pass_stderr = String::from_utf8_lossy(&h_dev_pass.stderr);
        assert!(
            h_dev_pass.status.success(),
            "devEngines pass failed: {h_dev_pass_stderr}"
        );
        assert!(
            h_dev_pass_stderr.contains("fast-path status=done"),
            "expected Fast-Path done when devEngines passes and overrides root engines: {h_dev_pass_stderr}"
        );

        // (b) Failing `devEngines` (even without `engine-strict`) falls back cleanly to npm for
        //     exact `EBADDEVENGINES` parity.
        let v_dev_fail = TempDir::new().unwrap();
        let h_dev_fail = TempDir::new().unwrap();
        let dev_fail_pkg = serde_json::json!({
            "name": "dev-engines-fail",
            "version": "1.0.0",
            "devEngines": {
                "cpu": { "name": "nonexistent-cpu", "onFail": "error" }
            },
            "dependencies": { "ok-eng": "1.0.0" }
        })
        .to_string();
        let dev_fail_lock = serde_json::json!({
            "name": "dev-engines-fail",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "dev-engines-fail",
                    "version": "1.0.0",
                    "dependencies": { "ok-eng": "1.0.0" }
                },
                "node_modules/ok-eng": {
                    "version": "1.0.0",
                    "resolved": reg.url("/ok-eng/-/ok-eng-1.0.0.tgz"),
                    "integrity": ok_int.to_sri()
                }
            }
        })
        .to_string();
        for dir in [v_dev_fail.path(), h_dev_fail.path()] {
            fs::write(dir.join("package.json"), &dev_fail_pkg).unwrap();
            fs::write(dir.join("package-lock.json"), &dev_fail_lock).unwrap();
            fs::write(dir.join(".npmrc"), &registry_line).unwrap();
        }
        let v_df_out = isolated_npm_cmd(v_dev_fail.path(), scratch.path(), cache.path())
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let h_df_out = hooked_npm_cmd(
            h_dev_fail.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let h_df_stderr = String::from_utf8_lossy(&h_df_out.stderr);
        assert!(
            !v_df_out.status.success(),
            "expected vanilla EBADDEVENGINES"
        );
        assert_eq!(h_df_out.status.code(), v_df_out.status.code());
        assert!(
            h_df_stderr.contains("fast-path status=fallback")
                && h_df_stderr.contains("EBADDEVENGINES"),
            "expected Fast-Path fallback + EBADDEVENGINES, got: {h_df_stderr}"
        );

        // (c) Failing `devEngines` with `onFail: "ignore"` stays on Fast-Path; `onFail: "warn"`
        //     falls back so npm emits its `EBADDEVENGINES` warning.
        for (on_fail, expect_fast_path) in [("ignore", true), ("warn", false)] {
            let dir = TempDir::new().unwrap();
            let pkg = serde_json::json!({
                "name": "dev-engines-mode",
                "version": "1.0.0",
                "devEngines": {
                    "cpu": { "name": "nonexistent-cpu", "onFail": on_fail }
                },
                "dependencies": { "ok-eng": "1.0.0" }
            })
            .to_string();
            let lock = serde_json::json!({
                "name": "dev-engines-mode",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "dev-engines-mode",
                        "version": "1.0.0",
                        "dependencies": { "ok-eng": "1.0.0" }
                    },
                    "node_modules/ok-eng": {
                        "version": "1.0.0",
                        "resolved": reg.url("/ok-eng/-/ok-eng-1.0.0.tgz"),
                        "integrity": ok_int.to_sri()
                    }
                }
            })
            .to_string();
            fs::write(dir.path().join("package.json"), &pkg).unwrap();
            fs::write(dir.path().join("package-lock.json"), &lock).unwrap();
            fs::write(dir.path().join(".npmrc"), &registry_line).unwrap();
            let out = hooked_npm_cmd(
                dir.path(),
                scratch.path(),
                cache.path(),
                store_dir.path(),
                &hook_path,
                true,
            )
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "devEngines onFail={on_fail} failed: {stderr}"
            );
            if expect_fast_path {
                assert!(
                    stderr.contains("fast-path status=done"),
                    "expected Fast-Path done for onFail={on_fail}, got: {stderr}"
                );
            } else {
                assert!(
                    stderr.contains("fast-path status=fallback")
                        && stderr.contains("EBADDEVENGINES"),
                    "expected Fast-Path fallback + EBADDEVENGINES warn for onFail={on_fail}, got: {stderr}"
                );
            }
        }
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

/// Lockfile entries marked `extraneous` (one under a dependency, with a bin and an install
/// script; one under a workspace; one at the top with an entry below it): `npm ci` installs them
/// before npm 11.11.1 and prunes them since, `npm install` always prunes them and saves
/// `package-lock.json` without them, and the Fast-Path Install does the same on every npm.
#[test]
fn real_npm_ci_and_install_extraneous_lockfile_entries_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };
    let ci_prunes = common::active_npm_ci_prunes_extraneous();

    let pkg = |name: &str, extra: &str| {
        build_tgz(&[
            (
                "package.json",
                format!(r#"{{"name":"{name}","version":"1.0.0"{extra}}}"#).as_bytes(),
                0o644,
            ),
            (
                "index.js",
                format!("module.exports = '{name}';\n").as_bytes(),
                0o644,
            ),
        ])
    };
    let (dep_tgz, dep_int) = pkg("dep", "");
    let (bin_tgz, bin_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"has-bin","version":"1.0.0","bin":{"has-bin":"cli.js"},"scripts":{"install":"node -e \"require('fs').writeFileSync('built.txt','ok')\""}}"#,
            0o644,
        ),
        ("cli.js", b"#!/usr/bin/env node\nconsole.log('has-bin');\n", 0o755),
    ]);
    let (stray_tgz, stray_int) = pkg("stray", r#","dependencies":{"inner":"1.0.0"}"#);
    let (inner_tgz, inner_int) = pkg("inner", "");
    let (ws_only_tgz, ws_only_int) = pkg("ws-only", "");
    let (orphan_tgz, orphan_int) = pkg("orphan", "");
    let tarballs = [
        ("dep", &dep_tgz, &dep_int),
        ("has-bin", &bin_tgz, &bin_int),
        ("stray", &stray_tgz, &stray_int),
        ("inner", &inner_tgz, &inner_int),
        ("ws-only", &ws_only_tgz, &ws_only_int),
        ("orphan", &orphan_tgz, &orphan_int),
    ];
    let reg = LocalTarballRegistry::start_with(|_base| {
        tarballs
            .iter()
            .map(|(name, tgz, _)| (format!("/{name}/-/{name}-1.0.0.tgz"), (*tgz).clone()))
            .collect()
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    for (_, tgz, int) in &tarballs {
        write_cacache_blob(cache.path(), int, tgz);
    }

    let entry = |name: &str, int: &npm_reflink_core::store::Integrity| {
        serde_json::json!({
            "version": "1.0.0",
            "resolved": reg.url(&format!("/{name}/-/{name}-1.0.0.tgz")),
            "integrity": int.to_sri(),
        })
    };
    let extraneous = |mut e: serde_json::Value| {
        e["extraneous"] = serde_json::Value::Bool(true);
        e
    };
    let mut has_bin = extraneous(entry("has-bin", &bin_int));
    has_bin["hasInstallScript"] = serde_json::Value::Bool(true);
    has_bin["bin"] = serde_json::json!({ "has-bin": "cli.js" });
    let mut stray = extraneous(entry("stray", &stray_int));
    stray["dependencies"] = serde_json::json!({ "inner": "1.0.0" });

    let root_pkg = r#"{"name":"extraneous-app","version":"1.0.0","workspaces":["packages/w"],"dependencies":{"dep":"1.0.0"}}"#;
    let ws_pkg = r#"{"name":"w","version":"1.0.0","dependencies":{"dep":"1.0.0"}}"#;
    let lock = serde_json::json!({
        "name": "extraneous-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "extraneous-app",
                "version": "1.0.0",
                "workspaces": ["packages/w"],
                "dependencies": { "dep": "1.0.0" }
            },
            "node_modules/dep": entry("dep", &dep_int),
            "node_modules/dep/node_modules/has-bin": has_bin,
            "node_modules/stray": stray,
            "node_modules/stray/node_modules/inner": extraneous(entry("inner", &inner_int)),
            "node_modules/w": { "resolved": "packages/w", "link": true },
            "packages/w": { "version": "1.0.0", "dependencies": { "dep": "1.0.0" } },
            "packages/w/node_modules/ws-only": extraneous(entry("ws-only", &ws_only_int)),
            // Its parent folder has no entry: no npm installs it or prunes it.
            "packages/w/node_modules/@scope/gone/node_modules/orphan":
                extraneous(entry("orphan", &orphan_int))
        }
    });
    let orphan_key = r#""packages/w/node_modules/@scope/gone/node_modules/orphan""#;
    let lock_text = npm_lockfile_text(&lock);
    let npmrc = format!("registry={}/\n", reg.url(""));
    let project = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/w")).unwrap();
        fs::write(dir.join("package.json"), root_pkg).unwrap();
        fs::write(dir.join("packages/w/package.json"), ws_pkg).unwrap();
        fs::write(dir.join("package-lock.json"), &lock_text).unwrap();
        fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    };
    let extraneous_dirs = [
        "node_modules/dep/node_modules/has-bin",
        "node_modules/stray",
        "packages/w/node_modules/ws-only",
    ];
    let orphan_dir = "packages/w/node_modules/@scope";

    // Runs `args` with plain npm and with the hook in two fresh copies of the project (or in
    // `dirs` when given), and checks both end the same way.
    let compare = |args: &[&str], dirs: Option<(&Path, &Path)>, expect: &str| {
        let (v_tmp, h_tmp) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let (v_dir, h_dir) = match dirs {
            Some(dirs) => dirs,
            None => {
                project(v_tmp.path());
                project(h_tmp.path());
                (v_tmp.path(), h_tmp.path())
            }
        };
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir, scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        // The tarballs are in npm's cache: the Fast-Path Install never needs the registry.
        full.push("--offline");
        let h_out = hooked_npm_cmd(
            h_dir,
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let v_err = String::from_utf8_lossy(&v_out.stderr).into_owned();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(v_out.status.success(), "plain npm {args:?} failed: {v_err}");
        assert!(
            h_out.status.success(),
            "hooked npm {args:?} failed: {h_err}"
        );
        assert!(
            h_err.contains(&format!("fast-path status={expect}")),
            "expected fast-path status={expect} for {args:?}, got: {h_err}"
        );
        for tree in ["node_modules", "packages/w/node_modules"] {
            assert_trees_match_npm(
                &snapshot_tree(&v_dir.join(tree)),
                &snapshot_tree(&h_dir.join(tree)),
                npm_major < 11,
            );
        }
        assert_eq!(
            fs::read_to_string(h_dir.join("package-lock.json")).unwrap(),
            fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
            "package-lock.json differs after {args:?}"
        );
        (v_tmp, h_tmp)
    };

    // 1. `npm ci`: installed, with the bin linked and the script run, before npm 11.11.1;
    //    pruned since. `package-lock.json` stays as it is.
    let (_v_ci, h_ci) = compare(&["ci"], None, "done");
    for rel in extraneous_dirs {
        assert_eq!(
            h_ci.path().join(rel).is_dir(),
            !ci_prunes,
            "{rel} after npm ci (npm prunes: {ci_prunes})"
        );
    }
    assert!(!h_ci.path().join(orphan_dir).exists());
    let hidden = fs::read_to_string(h_ci.path().join("node_modules/.package-lock.json")).unwrap();
    assert!(
        hidden.contains(orphan_key),
        "npm lists the orphan: {hidden}"
    );
    assert_eq!(
        fs::read_to_string(h_ci.path().join("package-lock.json")).unwrap(),
        lock_text
    );
    if !ci_prunes {
        let nested = h_ci.path().join("node_modules/dep/node_modules");
        assert!(
            nested.join("has-bin/built.txt").is_file(),
            "install script ran"
        );
        assert!(nested.join(".bin/has-bin").exists(), "bin linked");
    }

    // 2. `npm install` on a fresh project prunes them and saves the lockfile without them.
    let (v_install, h_install) = compare(&["install"], None, "done");
    for rel in extraneous_dirs {
        assert!(
            !h_install.path().join(rel).exists(),
            "{rel} after npm install"
        );
    }
    assert!(!h_install.path().join(orphan_dir).exists());
    let saved = fs::read_to_string(h_install.path().join("package-lock.json")).unwrap();
    assert_eq!(
        saved.matches(r#""extraneous": true"#).count(),
        1,
        "only the orphan stays: {saved}"
    );
    assert!(saved.contains(orphan_key), "{saved}");

    // 3. `npm install` on that tree, with the extraneous entries back in the lockfile: nothing to
    //    install, and the lockfile is saved again.
    for dir in [v_install.path(), h_install.path()] {
        fs::write(dir.join("package-lock.json"), &lock_text).unwrap();
    }
    compare(
        &["install"],
        Some((v_install.path(), h_install.path())),
        "noop",
    );

    // 4. `--no-save` leaves the lockfile as it is.
    let (_v_ns, h_ns) = compare(&["install", "--no-save"], None, "done");
    assert_eq!(
        fs::read_to_string(h_ns.path().join("package-lock.json")).unwrap(),
        lock_text
    );

    // 5. A `lockfileVersion` 2 lockfile: `npm install` also prunes the legacy `dependencies`
    //    tree, where a workspace's entries sit under its link.
    let seed = TempDir::new().unwrap();
    project(seed.path());
    let mut clean = lock.clone();
    clean["packages"]
        .as_object_mut()
        .unwrap()
        .retain(|_, e| e["extraneous"] != serde_json::Value::Bool(true));
    fs::write(
        seed.path().join("package-lock.json"),
        npm_lockfile_text(&clean),
    )
    .unwrap();
    let seeded = isolated_npm_cmd(seed.path(), scratch.path(), cache.path())
        .args([
            "install",
            "--package-lock-only",
            "--lockfile-version=2",
            "--no-audit",
            "--no-fund",
        ])
        .output()
        .unwrap();
    assert!(
        seeded.status.success(),
        "{}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let mut v2: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(seed.path().join("package-lock.json")).unwrap())
            .unwrap();
    assert_eq!(v2["lockfileVersion"], 2);
    for (loc, value) in lock["packages"].as_object().unwrap() {
        if value["extraneous"] == serde_json::Value::Bool(true) {
            v2["packages"][loc] = value.clone();
        }
    }
    let legacy =
        |name: &str, int: &npm_reflink_core::store::Integrity| extraneous(entry(name, int));
    v2["dependencies"]["dep"]["dependencies"] =
        serde_json::json!({ "has-bin": legacy("has-bin", &bin_int) });
    let mut legacy_stray = legacy("stray", &stray_int);
    legacy_stray["requires"] = serde_json::json!({ "inner": "1.0.0" });
    legacy_stray["dependencies"] = serde_json::json!({ "inner": legacy("inner", &inner_int) });
    v2["dependencies"]["stray"] = legacy_stray;
    v2["dependencies"]["w"]["dependencies"] =
        serde_json::json!({ "ws-only": legacy("ws-only", &ws_only_int) });
    let v2_text = npm_lockfile_text(&v2);
    let (v_v2, h_v2) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    for dir in [v_v2.path(), h_v2.path()] {
        project(dir);
        fs::write(dir.join("package-lock.json"), &v2_text).unwrap();
    }
    compare(&["install"], Some((v_v2.path(), h_v2.path())), "done");
    let saved = fs::read_to_string(h_v2.path().join("package-lock.json")).unwrap();
    assert_eq!(saved.matches(r#""extraneous": true"#).count(), 1, "{saved}");

    // 6. A `license` added to the root `package.json` refreshes the root entry, which the hook
    //    writes into the pruned lockfile as npm does, and so is a `directories.bin` that npm
    //    11.6.1 and later expand into `bin` (npm 10 doesn't). Where npm also rewrites the rest of
    //    the lockfile, the hook falls back and npm saves it: `lockfile-version=2` converts the v3
    //    lockfile.
    for (npmrc_extra, root, bin_dir, expect) in [
        (
            "lockfile-version=2\n",
            root_pkg.to_owned(),
            false,
            "fallback",
        ),
        (
            "",
            root_pkg.replacen(
                r#""version":"1.0.0","#,
                r#""version":"1.0.0","license":"MIT","#,
                1,
            ),
            false,
            "done",
        ),
        (
            "",
            root_pkg.replacen(
                r#""version":"1.0.0","#,
                r#""version":"1.0.0","directories":{"bin":"bin"},"#,
                1,
            ),
            true,
            "done",
        ),
    ] {
        let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        for dir in [v_dir.path(), h_dir.path()] {
            project(dir);
            fs::write(dir.join("package.json"), &root).unwrap();
            fs::write(dir.join(".npmrc"), format!("{npmrc}{npmrc_extra}")).unwrap();
            if bin_dir {
                fs::create_dir_all(dir.join("bin")).unwrap();
                fs::write(dir.join("bin/tool.js"), "#!/usr/bin/env node\n").unwrap();
            }
        }
        compare(&["install"], Some((v_dir.path(), h_dir.path())), expect);
        if !bin_dir || npm_major >= 11 {
            assert_ne!(
                fs::read_to_string(h_dir.path().join("package-lock.json")).unwrap(),
                lock_text,
                "npm rewrote the lockfile"
            );
        }
    }

    // 7. `install-strategy=linked`: npm prunes them where it supports the modern layout, which
    //    starts after npm 11.11.1; elsewhere the hook falls back.
    if common::active_npm_supports_modern_linked_layout() {
        assert!(ci_prunes);
        let (_v_l, h_l) = compare(&["ci", "--install-strategy=linked"], None, "done");
        assert!(
            !h_l.path()
                .join("node_modules/.store")
                .read_dir()
                .unwrap()
                .any(|e| {
                    let name = e.unwrap().file_name().to_string_lossy().into_owned();
                    ["has-bin@", "stray@", "inner@", "ws-only@", "orphan@"]
                        .iter()
                        .any(|p| name.starts_with(p))
                })
        );
    } else {
        compare(&["ci", "--install-strategy=linked"], None, "fallback");
    }
}

/// What `buildIdealTree` changes in a lockfile it loads, on the active npm: it recomputes the
/// dependency flags (a workspace listing `kind` in both `dependencies` and `devDependencies` makes
/// `kind` `dev`, which the lockfile records as prod), and it resolves an invalid edge of a
/// workspace again, whose `PlaceDep` keeps the root's copy and dedupes the tree below it. The
/// Fast-Path Install takes npm's flags (`--omit=dev` too) and leaves the invalid edge to npm.
#[test]
fn real_npm_recomputed_flags_and_invalid_workspace_edge_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };
    let ci_recomputes = common::active_npm_ci_prunes_extraneous();

    let pkg = |name: &str, version: &str, extra: &str| {
        build_tgz(&[
            (
                "package.json",
                format!(r#"{{"name":"{name}","version":"{version}"{extra}}}"#).as_bytes(),
                0o644,
            ),
            (
                "index.js",
                format!("module.exports = '{name}';\n").as_bytes(),
                0o644,
            ),
        ])
    };
    let tarballs = [
        (
            "dep",
            "1.0.0",
            pkg("dep", "1.0.0", r#","dependencies":{"shared":"^1.0.0"}"#),
        ),
        ("shared", "1.0.0", pkg("shared", "1.0.0", "")),
        ("kind", "1.0.0", pkg("kind", "1.0.0", "")),
        ("inner", "1.0.0", pkg("inner", "1.0.0", "")),
        ("inner", "2.0.0", pkg("inner", "2.0.0", "")),
    ];
    let tgz_path = |name: &str, version: &str| format!("/{name}/-/{name}-{version}.tgz");
    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes: BTreeMap<String, Vec<u8>> = tarballs
            .iter()
            .map(|(name, version, (tgz, _))| (tgz_path(name, version), tgz.clone()))
            .collect();
        // `PlaceDep` asks for the manifest of the edge it resolves again.
        let mut versions = serde_json::Map::new();
        for (name, version, (_, int)) in &tarballs {
            if *name == "inner" {
                versions.insert(
                    (*version).to_owned(),
                    serde_json::json!({
                        "name": name,
                        "version": version,
                        "dist": {
                            "tarball": format!("{base}{}", tgz_path(name, version)),
                            "integrity": int.to_sri(),
                        },
                    }),
                );
            }
        }
        let packument = serde_json::json!({
            "name": "inner",
            "dist-tags": { "latest": "2.0.0" },
            "versions": versions,
        });
        routes.insert("/inner".to_owned(), packument.to_string().into_bytes());
        routes
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    for (_, _, (tgz, int)) in &tarballs {
        write_cacache_blob(cache.path(), int, tgz);
    }
    let entry = |name: &str, version: &str| {
        let (_, _, (_, int)) = tarballs
            .iter()
            .find(|(n, v, _)| *n == name && *v == version)
            .unwrap();
        serde_json::json!({
            "version": version,
            "resolved": reg.url(&tgz_path(name, version)),
            "integrity": int.to_sri(),
        })
    };
    let mut dep = entry("dep", "1.0.0");
    dep["dependencies"] = serde_json::json!({ "shared": "^1.0.0" });
    let npmrc = format!("registry={}/\n", reg.url(""));

    // `(root package.json, workspace package.json, lockfile)`.
    let flags_project = {
        let root = r#"{"name":"flags-app","version":"1.0.0","workspaces":["packages/w"],"dependencies":{"dep":"1.0.0"}}"#;
        let ws = r#"{"name":"w","version":"1.0.0","dependencies":{"kind":"1.0.0"},"devDependencies":{"kind":"1.0.0"}}"#;
        let lock = serde_json::json!({
            "name": "flags-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "flags-app",
                    "version": "1.0.0",
                    "workspaces": ["packages/w"],
                    "dependencies": { "dep": "1.0.0" }
                },
                "node_modules/dep": dep.clone(),
                "node_modules/shared": entry("shared", "1.0.0"),
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "packages/w": {
                    "version": "1.0.0",
                    "dependencies": { "kind": "1.0.0" },
                    "devDependencies": { "kind": "1.0.0" }
                },
                // npm computes `dev`: the workspace's `dev` edge replaces its prod edge.
                "packages/w/node_modules/kind": entry("kind", "1.0.0")
            }
        });
        (root, ws, npm_lockfile_text(&lock))
    };
    let dedupe_project = {
        let root = r#"{"name":"dedupe-app","version":"1.0.0","workspaces":["packages/w"],"dependencies":{"dep":"1.0.0","inner":"1.0.0","shared":"1.0.0"}}"#;
        let ws = r#"{"name":"w","version":"1.0.0","devDependencies":{"inner":"^1.0.0"}}"#;
        let mut stale = entry("inner", "2.0.0");
        stale["dev"] = serde_json::Value::Bool(true);
        let lock = serde_json::json!({
            "name": "dedupe-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "dedupe-app",
                    "version": "1.0.0",
                    "workspaces": ["packages/w"],
                    "dependencies": { "dep": "1.0.0", "inner": "1.0.0", "shared": "1.0.0" }
                },
                "node_modules/dep": dep.clone(),
                // A duplicate of the root's `shared`, which `pruneDedupable` removes.
                "node_modules/dep/node_modules/shared": entry("shared", "1.0.0"),
                "node_modules/inner": entry("inner", "1.0.0"),
                "node_modules/shared": entry("shared", "1.0.0"),
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "packages/w": { "version": "1.0.0", "devDependencies": { "inner": "^1.0.0" } },
                // `inner@2.0.0` doesn't satisfy the workspace's `^1.0.0`.
                "packages/w/node_modules/inner": stale
            }
        });
        (root, ws, npm_lockfile_text(&lock))
    };
    let write = |dir: &Path, (root, ws, lock): &(&str, &str, String)| {
        fs::create_dir_all(dir.join("packages/w")).unwrap();
        fs::write(dir.join("package.json"), root).unwrap();
        fs::write(dir.join("packages/w/package.json"), ws).unwrap();
        fs::write(dir.join("package-lock.json"), lock).unwrap();
        fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    };

    // Runs `args` with plain npm and with the hook on fresh copies of `project`, checks both end
    // the same way, and returns the hooked run's stderr and the plain project.
    let compare = |project: &(&str, &str, String), args: &[&str]| {
        let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        write(v_dir.path(), project);
        write(h_dir.path(), project);
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir.path(), scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            h_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let v_err = String::from_utf8_lossy(&v_out.stderr).into_owned();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(v_out.status.success(), "plain npm {args:?} failed: {v_err}");
        assert!(
            h_out.status.success(),
            "hooked npm {args:?} failed: {h_err}"
        );
        // The summary without its timing (`added 4 packages in 22ms`).
        let summary = |out: &std::process::Output| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find(|l| l.starts_with("added"))
                .and_then(|l| l.split(" in ").next())
                .map(str::to_owned)
        };
        assert_eq!(summary(&h_out), summary(&v_out), "{args:?} summary");
        for tree in ["node_modules", "packages/w/node_modules"] {
            assert_trees_match_npm(
                &snapshot_tree(&v_dir.path().join(tree)),
                &snapshot_tree(&h_dir.path().join(tree)),
                npm_major < 11,
            );
        }
        assert_eq!(
            fs::read_to_string(h_dir.path().join("package-lock.json")).unwrap(),
            fs::read_to_string(v_dir.path().join("package-lock.json")).unwrap(),
            "package-lock.json differs after {args:?}"
        );
        (h_err, v_dir)
    };
    let kind = "packages/w/node_modules/kind";

    // 1. `npm ci` takes the Fast-Path with npm's flags in the Hidden Lockfile.
    let (h_err, v_dir) = compare(&flags_project, &["ci"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");
    let hidden: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(v_dir.path().join("node_modules/.package-lock.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        hidden["packages"][kind]["dev"] == serde_json::Value::Bool(true),
        ci_recomputes,
        "npm records the flags it computes (recomputes: {ci_recomputes}): {hidden}"
    );

    // 2. `--omit=dev` leaves out what npm computes as `dev`.
    let (h_err, v_dir) = compare(&flags_project, &["ci", "--omit=dev"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");
    assert_eq!(v_dir.path().join(kind).exists(), !ci_recomputes);

    // 3. `npm install` saves npm's flags in `package-lock.json`: only Arborist's own tree goes to
    //    the Fast-Path.
    let (h_err, v_dir) = compare(&flags_project, &["install"]);
    assert!(
        !h_err.contains("fast-path status=done") || h_err.contains("post-resolve fast-path"),
        "{h_err}"
    );
    let saved = fs::read_to_string(v_dir.path().join("package-lock.json")).unwrap();
    assert_ne!(saved, flags_project.2, "npm saves the flags it computes");

    // 4. The invalid workspace edge: npm keeps the root's `inner` and dedupes `shared` under
    //    `dep`. The hook leaves resolving to npm, then installs the tree npm resolved.
    for args in [&["ci"][..], &["ci", "--omit=dev"][..]] {
        let (h_err, v_dir) = compare(&dedupe_project, args);
        assert!(
            !v_dir
                .path()
                .join("node_modules/dep/node_modules/shared")
                .exists(),
            "npm dedupes the tree it resolves again"
        );
        assert!(h_err.contains("fast-path status=fallback"), "{h_err}");
        assert!(
            h_err.contains("post-resolve fast-path: status=done"),
            "{args:?}: {h_err}"
        );
    }
}

/// A link target outside `node_modules` is a top node in Arborist, so its `devDependencies` count:
/// the root depends on `file:vendor/code`, whose only `devDependencies` entry links
/// `vendor/extra`. npm writes the lockfile; `npm ci` (with and without `--omit=dev`) and
/// `npm install` then take the Fast-Path and end like plain npm, Hidden Lockfile included.
#[test]
fn real_npm_link_target_dev_dependencies_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };
    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let write_sources = |dir: &Path| {
        fs::create_dir_all(dir.join("vendor/code")).unwrap();
        fs::create_dir_all(dir.join("vendor/extra")).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"name":"root","version":"1.0.0","dependencies":{"@demo/code":"file:vendor/code"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("vendor/code/package.json"),
            r#"{"name":"@demo/code","version":"0.1.0","devDependencies":{"extra":"file:../extra"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("vendor/extra/package.json"),
            r#"{"name":"extra","version":"2.0.0","bin":{"extra":"cli.js"}}"#,
        )
        .unwrap();
        fs::write(dir.join("vendor/extra/cli.js"), "#!/usr/bin/env node\n").unwrap();
    };
    let template = TempDir::new().unwrap();
    write_sources(template.path());
    let out = isolated_npm_cmd(template.path(), scratch.path(), cache.path())
        .args(["install", "--package-lock-only", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lock = fs::read_to_string(template.path().join("package-lock.json")).unwrap();
    assert!(lock.contains(r#""resolved": "vendor/extra""#), "{lock}");

    for args in [&["ci"][..], &["ci", "--omit=dev"][..], &["install"][..]] {
        let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        for dir in [v_dir.path(), h_dir.path()] {
            write_sources(dir);
            fs::write(dir.join("package-lock.json"), &lock).unwrap();
        }
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir.path(), scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            h_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let h_err = String::from_utf8_lossy(&h_out.stderr);
        assert!(
            v_out.status.success(),
            "plain npm {args:?}: {}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        assert!(h_out.status.success(), "hooked npm {args:?}: {h_err}");
        assert!(h_err.contains("fast-path status=done"), "{args:?}: {h_err}");
        // The targets too: npm makes the `bin` of a linked target executable in place.
        for tree in ["node_modules", "vendor"] {
            assert_trees_match_npm(
                &snapshot_tree(&v_dir.path().join(tree)),
                &snapshot_tree(&h_dir.path().join(tree)),
                npm_major < 11,
            );
        }
        for file in ["node_modules/.package-lock.json", "package-lock.json"] {
            assert_eq!(
                fs::read_to_string(h_dir.path().join(file)).unwrap(),
                fs::read_to_string(v_dir.path().join(file)).unwrap(),
                "{file} after {args:?}"
            );
        }
        assert_eq!(
            h_dir.path().join("node_modules/extra").exists(),
            args.len() == 1,
            "{args:?}"
        );
    }
}

/// Lockfile entries with unnormalized `bin` fields (`./vitest.mjs`, backslashes, `.`/`..`,
/// string/array `bin`, key normalization, unsorted keys, empty `{}`/`""`, and invalid `"."`
/// targets): verifies byte-for-byte parity with plain npm across `npm ci`, fresh `npm install`
/// (`hoisted`, `nested`, `linked`, `--no-save`, `--omit=dev`, `--no-rebuild-bundle`, v2,
/// `npm-shrinkwrap.json`, combined with extraneous pruning), no-op `npm install` after `npm ci`,
/// and unmodeled-shape fallbacks.
#[test]
fn real_npm_ci_and_install_unnormalized_bin_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };

    let make_bin_pkg =
        |name: &str, bin: Option<serde_json::Value>, files: &[(&str, &[u8], u32)]| {
            let mut pkg = serde_json::json!({ "name": name, "version": "1.0.0" });
            if let Some(bin) = bin {
                pkg["bin"] = bin;
            }
            let mut all = vec![("package.json", pkg.to_string().into_bytes(), 0o644)];
            let mut refs: Vec<(&str, &[u8], u32)> = Vec::new();
            for (p, b, m) in files {
                all.push((*p, b.to_vec(), *m));
            }
            for (p, b, m) in &all {
                refs.push((*p, b.as_slice(), *m));
            }
            build_tgz(&refs)
        };

    let cli_body = b"#!/usr/bin/env node\nconsole.log('ok');\n";
    let vitest_bin = serde_json::json!({ "vitest": "./vitest.mjs" });
    let paths_bin =
        serde_json::json!({ "../z-tool": "bin\\..\\dist/run.js", "a:tool": "./dist/run.js" });
    let single_bin = serde_json::json!("./cli.mjs");
    let arr_bin = serde_json::json!(["./bin/arr.js"]);
    let dot_bin = serde_json::json!({ "bad": "." });
    let empty_bin = serde_json::json!({});
    let dev_bin = serde_json::json!({ "dev-bin": "./dev.mjs" });
    let num_bin = serde_json::json!({
        "version": "./v.js",
        "10": "./ten.js",
        "2": "./two.js",
        "01": "./zero-one.js"
    });

    let (vitest_tgz, vitest_int) = make_bin_pkg(
        "vitest",
        Some(vitest_bin.clone()),
        &[("vitest.mjs", cli_body, 0o755)],
    );
    let (paths_tgz, paths_int) = make_bin_pkg(
        "paths-pkg",
        Some(paths_bin.clone()),
        &[("dist/run.js", cli_body, 0o755)],
    );
    let (single_tgz, single_int) = make_bin_pkg(
        "single-pkg",
        Some(single_bin.clone()),
        &[("cli.mjs", cli_body, 0o755)],
    );
    let (arr_tgz, arr_int) = make_bin_pkg(
        "arr-pkg",
        Some(arr_bin.clone()),
        &[("bin/arr.js", cli_body, 0o755)],
    );
    let (dot_tgz, dot_int) = make_bin_pkg(
        "dot-pkg",
        Some(dot_bin.clone()),
        &[("index.js", b"module.exports=1;\n", 0o644)],
    );
    let (empty_tgz, empty_int) = make_bin_pkg(
        "empty-pkg",
        Some(empty_bin.clone()),
        &[("index.js", b"module.exports=2;\n", 0o644)],
    );
    let (dev_tgz, dev_int) = make_bin_pkg(
        "dev-pkg",
        Some(dev_bin.clone()),
        &[("dev.mjs", cli_body, 0o755)],
    );
    let (num_tgz, num_int) = make_bin_pkg(
        "num-pkg",
        Some(num_bin.clone()),
        &[
            ("v.js", cli_body, 0o755),
            ("ten.js", cli_body, 0o755),
            ("two.js", cli_body, 0o755),
            ("zero-one.js", cli_body, 0o755),
        ],
    );
    let (stray_tgz, stray_int) = make_bin_pkg(
        "stray-pkg",
        None,
        &[("index.js", b"module.exports=3;\n", 0o644)],
    );
    let (bundler_tgz, bundler_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"bundler-pkg","version":"1.0.0","dependencies":{"inner-bin":"1.0.0"},"bundleDependencies":["inner-bin"]}"#,
            0o644,
        ),
        (
            "node_modules/inner-bin/package.json",
            br#"{"name":"inner-bin","version":"1.0.0","bin":{"inner-bin":"./inner.mjs"}}"#,
            0o644,
        ),
        ("node_modules/inner-bin/inner.mjs", cli_body, 0o755),
    ]);

    let tarballs = [
        ("vitest", &vitest_tgz, &vitest_int),
        ("paths-pkg", &paths_tgz, &paths_int),
        ("single-pkg", &single_tgz, &single_int),
        ("arr-pkg", &arr_tgz, &arr_int),
        ("dot-pkg", &dot_tgz, &dot_int),
        ("empty-pkg", &empty_tgz, &empty_int),
        ("dev-pkg", &dev_tgz, &dev_int),
        ("num-pkg", &num_tgz, &num_int),
        ("stray-pkg", &stray_tgz, &stray_int),
        ("bundler-pkg", &bundler_tgz, &bundler_int),
    ];
    let reg = LocalTarballRegistry::start_with(|_base| {
        tarballs
            .iter()
            .map(|(name, tgz, _)| (format!("/{name}/-/{name}-1.0.0.tgz"), (*tgz).clone()))
            .collect()
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    for (_, tgz, int) in &tarballs {
        write_cacache_blob(cache.path(), int, tgz);
    }

    let entry = |name: &str, int: &npm_reflink_core::store::Integrity| {
        serde_json::json!({
            "version": "1.0.0",
            "resolved": reg.url(&format!("/{name}/-/{name}-1.0.0.tgz")),
            "integrity": int.to_sri(),
        })
    };
    let with_bin = |mut e: serde_json::Value, bin: serde_json::Value| {
        e["bin"] = bin;
        e
    };

    let npmrc = format!("registry={}/\n", reg.url(""));

    // Helper: write a project and compare plain npm vs hooked npm byte-for-byte.
    let run_compare = |root_pkg: &str,
                       lock_text: &str,
                       lock_file: &str,
                       args: &[&str],
                       dirs: Option<(&Path, &Path)>,
                       expect: &str| {
        let (v_tmp, h_tmp) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let (v_dir, h_dir) = match dirs {
            Some(d) => d,
            None => {
                for dir in [v_tmp.path(), h_tmp.path()] {
                    fs::write(dir.join("package.json"), root_pkg).unwrap();
                    fs::write(dir.join(lock_file), lock_text).unwrap();
                    fs::write(dir.join(".npmrc"), &npmrc).unwrap();
                }
                (v_tmp.path(), h_tmp.path())
            }
        };
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--ignore-scripts", "--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir, scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        full.push("--offline");
        let h_out = hooked_npm_cmd(
            h_dir,
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let v_err = String::from_utf8_lossy(&v_out.stderr).into_owned();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(v_out.status.success(), "plain npm {args:?} failed: {v_err}");
        assert!(
            h_out.status.success(),
            "hooked npm {args:?} failed: {h_err}"
        );
        assert!(
            h_err.contains(&format!("fast-path status={expect}")),
            "expected fast-path status={expect} for {args:?}, got: {h_err}"
        );
        assert_trees_match_npm(
            &snapshot_tree(&v_dir.join("node_modules")),
            &snapshot_tree(&h_dir.join("node_modules")),
            npm_major < 11,
        );
        assert_eq!(
            fs::read_to_string(h_dir.join(lock_file)).unwrap(),
            fs::read_to_string(v_dir.join(lock_file)).unwrap(),
            "{lock_file} differs after {args:?}"
        );
        (v_tmp, h_tmp)
    };

    // --- Scenario 1: All unnormalized `bin` forms (hoisted) ---
    let root_all = r#"{"name":"bin-app","version":"1.0.0","dependencies":{"vitest":"1.0.0","paths-pkg":"1.0.0","single-pkg":"1.0.0","arr-pkg":"1.0.0","dot-pkg":"1.0.0","empty-pkg":"1.0.0","num-pkg":"1.0.0"},"devDependencies":{"dev-pkg":"1.0.0"}}"#;
    let mut dev_entry = with_bin(entry("dev-pkg", &dev_int), dev_bin);
    dev_entry["dev"] = serde_json::Value::Bool(true);
    let lock_all = serde_json::json!({
        "name": "bin-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "bin-app",
                "version": "1.0.0",
                "dependencies": {
                    "vitest": "1.0.0",
                    "paths-pkg": "1.0.0",
                    "single-pkg": "1.0.0",
                    "arr-pkg": "1.0.0",
                    "dot-pkg": "1.0.0",
                    "empty-pkg": "1.0.0",
                    "num-pkg": "1.0.0"
                },
                "devDependencies": { "dev-pkg": "1.0.0" }
            },
            "node_modules/arr-pkg": with_bin(entry("arr-pkg", &arr_int), arr_bin.clone()),
            "node_modules/dev-pkg": dev_entry,
            "node_modules/dot-pkg": with_bin(entry("dot-pkg", &dot_int), dot_bin.clone()),
            "node_modules/empty-pkg": with_bin(entry("empty-pkg", &empty_int), empty_bin),
            "node_modules/num-pkg": with_bin(entry("num-pkg", &num_int), num_bin),
            "node_modules/paths-pkg": with_bin(entry("paths-pkg", &paths_int), paths_bin),
            "node_modules/single-pkg": with_bin(entry("single-pkg", &single_int), single_bin),
            "node_modules/vitest": with_bin(entry("vitest", &vitest_int), vitest_bin.clone()),
        }
    });
    let lock_all_text = npm_lockfile_text(&lock_all);
    let hoisted_noop_expect = if common::active_npm_node_constructor_normalizes_bin()
        || common::active_npm_bin_paths_normalizes_bin(false)
    {
        "noop"
    } else {
        "fallback"
    };

    // 1a. `npm ci` (hoisted): normalizes Hidden Lockfile, leaves `package-lock.json` untouched.
    let (v_ci, h_ci) = run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["ci", "--install-strategy=hoisted"],
        None,
        "done",
    );
    assert_eq!(
        fs::read_to_string(h_ci.path().join("package-lock.json")).unwrap(),
        lock_all_text
    );
    let ci_hidden =
        fs::read_to_string(h_ci.path().join("node_modules/.package-lock.json")).unwrap();
    assert!(
        ci_hidden.contains(r#""vitest": "vitest.mjs""#),
        "{ci_hidden}"
    );

    // 1b. No-op `npm install` immediately after `npm ci`: stays `noop` on npm 10 and npm 11.21+/12
    //     (`bin-links` >= 6.0.3), and falls back to npm's partial rebuild on npm 11.x with
    //     `bin-links` 6.0.2 (whose raw `Object.keys` check rebuilds string/array/renamed/dropped
    //     bins while keeping path-only entries raw).
    run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        Some((v_ci.path(), h_ci.path())),
        hoisted_noop_expect,
    );

    // 1b-path-only: When bin keys are already normalized and only target paths have `./`
    // (`{"vitest": "./vitest.mjs"}`), `npm ci` -> `npm install` stays `noop` on ALL npm versions,
    // including `bin-links` 6.0.2 (npm 11.19.1).
    let root_path_only =
        r#"{"name":"path-only-bin","version":"1.0.0","dependencies":{"vitest":"1.0.0"}}"#;
    let lock_path_only = npm_lockfile_text(&serde_json::json!({
        "name": "path-only-bin",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "path-only-bin",
                "version": "1.0.0",
                "dependencies": { "vitest": "1.0.0" }
            },
            "node_modules/vitest": with_bin(entry("vitest", &vitest_int), vitest_bin.clone()),
        }
    }));
    let (v_po, h_po) = run_compare(
        root_path_only,
        &lock_path_only,
        "package-lock.json",
        &["ci", "--install-strategy=hoisted"],
        None,
        "done",
    );
    run_compare(
        root_path_only,
        &lock_path_only,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        Some((v_po.path(), h_po.path())),
        "noop",
    );

    // 1c. Fresh `npm install` (`hoisted` and `nested`): normalizes both lockfiles byte-for-byte
    //     (including numeric array-index bin keys `"2"`, `"10"` before `"version"`, `"01"`).
    let (_v_inst, h_inst) = run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        None,
        "done",
    );
    let inst_lock = fs::read_to_string(h_inst.path().join("package-lock.json")).unwrap();
    assert!(
        inst_lock.contains(r#""vitest": "vitest.mjs""#),
        "{inst_lock}"
    );
    assert!(!inst_lock.contains("./vitest.mjs"), "{inst_lock}");
    let num_bin_snippet = "\"2\": \"two.js\",\n        \"10\": \"ten.js\",\n        \"version\": \"v.js\",\n        \"01\": \"zero-one.js\"";
    assert!(inst_lock.contains(num_bin_snippet), "{inst_lock}");

    run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--install-strategy=nested"],
        None,
        "fallback",
    );

    // 1d. Fresh `npm install --no-save`: normalizes Hidden Lockfile, leaves `package-lock.json`
    //     untouched; subsequent no-op `npm install --no-save` also matches plain npm.
    let (v_ns, h_ns) = run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--no-save", "--install-strategy=hoisted"],
        None,
        "done",
    );
    assert_eq!(
        fs::read_to_string(h_ns.path().join("package-lock.json")).unwrap(),
        lock_all_text
    );
    run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--no-save", "--install-strategy=hoisted"],
        Some((v_ns.path(), h_ns.path())),
        hoisted_noop_expect,
    );

    // 1e. Fresh `npm install --omit=dev`: normalizes installed deps; omitted `dev-pkg`'s
    //     `"./dev.mjs"` stays untouched on npm 11+ and is normalized on load by npm 10.
    let (_v_omit, h_omit) = run_compare(
        root_all,
        &lock_all_text,
        "package-lock.json",
        &["install", "--omit=dev", "--install-strategy=hoisted"],
        None,
        "done",
    );
    let omit_lock = fs::read_to_string(h_omit.path().join("package-lock.json")).unwrap();
    if common::active_npm_node_constructor_normalizes_bin() {
        assert!(omit_lock.contains(r#""dev-bin": "dev.mjs""#), "{omit_lock}");
    } else {
        assert!(
            omit_lock.contains(r#""dev-bin": "./dev.mjs""#),
            "{omit_lock}"
        );
    }
    assert!(
        omit_lock.contains(r#""vitest": "vitest.mjs""#),
        "{omit_lock}"
    );

    // --- Scenario 2: `install-strategy=linked` (ci, fresh install, ci -> noop install) ---
    if common::active_npm_supports_modern_linked_layout() {
        let root_linked = r#"{"name":"linked-bin","version":"1.0.0","dependencies":{"vitest":"1.0.0","arr-pkg":"1.0.0","dot-pkg":"1.0.0"}}"#;
        let lock_linked = serde_json::json!({
            "name": "linked-bin",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "linked-bin",
                    "version": "1.0.0",
                    "dependencies": { "vitest": "1.0.0", "arr-pkg": "1.0.0", "dot-pkg": "1.0.0" }
                },
                "node_modules/arr-pkg": with_bin(entry("arr-pkg", &arr_int), serde_json::json!(["./bin/arr.js"])),
                "node_modules/dot-pkg": with_bin(entry("dot-pkg", &dot_int), serde_json::json!({ "bad": "." })),
                "node_modules/vitest": with_bin(entry("vitest", &vitest_int), serde_json::json!({ "vitest": "./vitest.mjs" })),
            }
        });
        let lock_linked_text = npm_lockfile_text(&lock_linked);

        let linked_noop_expect = if common::active_npm_node_constructor_normalizes_bin()
            || common::active_npm_bin_paths_normalizes_bin(true)
        {
            "noop"
        } else {
            "fallback"
        };
        let (v_lci, h_lci) = run_compare(
            root_linked,
            &lock_linked_text,
            "package-lock.json",
            &["ci", "--install-strategy=linked"],
            None,
            "done",
        );
        run_compare(
            root_linked,
            &lock_linked_text,
            "package-lock.json",
            &["install", "--install-strategy=linked"],
            Some((v_lci.path(), h_lci.path())),
            linked_noop_expect,
        );
        let (_v_lf, h_lf) = run_compare(
            root_linked,
            &lock_linked_text,
            "package-lock.json",
            &["install", "--install-strategy=linked"],
            None,
            "done",
        );
        assert_eq!(
            fs::read_to_string(h_lf.path().join("package-lock.json")).unwrap(),
            lock_linked_text
        );
    }

    // --- Scenario 3: Bundled dep under `--no-rebuild-bundle` (fresh + ci -> noop) ---
    // Even with `--no-rebuild-bundle`, npm's `[_loadBundlesAndUpdateTrees]` reloads bundled
    // manifests through `PackageJson.normalize`, so materialization normalizes `bin` while no-op
    // `npm install` preserves the raw lockfile `bin`.
    let root_bundle =
        r#"{"name":"bundle-bin","version":"1.0.0","dependencies":{"bundler-pkg":"1.0.0"}}"#;
    let mut bundler_entry = entry("bundler-pkg", &bundler_int);
    bundler_entry["dependencies"] = serde_json::json!({ "inner-bin": "1.0.0" });
    bundler_entry["bundleDependencies"] = serde_json::json!(["inner-bin"]);
    let lock_bundle = serde_json::json!({
        "name": "bundle-bin",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "bundle-bin", "version": "1.0.0", "dependencies": { "bundler-pkg": "1.0.0" } },
            "node_modules/bundler-pkg": bundler_entry,
            "node_modules/bundler-pkg/node_modules/inner-bin": {
                "version": "1.0.0",
                "inBundle": true,
                "bin": { "inner-bin": "./inner.mjs" }
            }
        }
    });
    let lock_bundle_text = npm_lockfile_text(&lock_bundle);
    let (_v_nrb, h_nrb) = run_compare(
        root_bundle,
        &lock_bundle_text,
        "package-lock.json",
        &[
            "install",
            "--no-rebuild-bundle",
            "--install-strategy=hoisted",
        ],
        None,
        "done",
    );
    assert!(
        fs::read_to_string(h_nrb.path().join("package-lock.json"))
            .unwrap()
            .contains(r#""inner-bin": "inner.mjs""#)
    );
    let (_v_ci_nrb, _h_ci_nrb) = run_compare(
        root_bundle,
        &lock_bundle_text,
        "package-lock.json",
        &["ci", "--no-rebuild-bundle", "--install-strategy=hoisted"],
        None,
        "done",
    );
    // Default `--rebuild-bundle`: `ci` normalizes Hidden Lockfile, and no-op `install` swaps the
    // unchanged `actual` bundled child onto `ideal` (`diff.js`), keeping both lockfiles normalized.
    let (v_ci_rb, h_ci_rb) = run_compare(
        root_bundle,
        &lock_bundle_text,
        "package-lock.json",
        &["ci", "--install-strategy=hoisted"],
        None,
        "done",
    );
    run_compare(
        root_bundle,
        &lock_bundle_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        Some((v_ci_rb.path(), h_ci_rb.path())),
        "noop",
    );
    // Fresh `--rebuild-bundle` normalizes both lockfiles and links `.bin/inner-bin`.
    let (_v_rb, h_rb) = run_compare(
        root_bundle,
        &lock_bundle_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        None,
        "done",
    );
    assert!(
        fs::read_to_string(h_rb.path().join("package-lock.json"))
            .unwrap()
            .contains(r#""inner-bin": "inner.mjs""#)
    );

    // --- Scenario 4: Combined extraneous pruning + unnormalized `bin` (v3 and v2) ---
    let root_combo = r#"{"name":"combo-bin","version":"1.0.0","dependencies":{"vitest":"1.0.0"}}"#;
    let mut stray_entry = entry("stray-pkg", &stray_int);
    stray_entry["extraneous"] = serde_json::Value::Bool(true);
    let lock_combo = serde_json::json!({
        "name": "combo-bin",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "combo-bin", "version": "1.0.0", "dependencies": { "vitest": "1.0.0" } },
            "node_modules/stray-pkg": stray_entry,
            "node_modules/vitest": with_bin(entry("vitest", &vitest_int), serde_json::json!({ "vitest": "./vitest.mjs" })),
        }
    });
    let lock_combo_text = npm_lockfile_text(&lock_combo);
    let (_v_c, h_c) = run_compare(
        root_combo,
        &lock_combo_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        None,
        "done",
    );
    let combo_saved = fs::read_to_string(h_c.path().join("package-lock.json")).unwrap();
    assert!(!combo_saved.contains("stray-pkg"), "{combo_saved}");
    assert!(
        combo_saved.contains(r#""vitest": "vitest.mjs""#),
        "{combo_saved}"
    );

    // Combined extraneous + unnormalized `bin` on `ci` -> no-op `install` (on npm >= 11.11.1 where
    // `ci` prunes extraneous): `install` prunes `stray-pkg` from `package-lock.json`, keeps
    // `"./vitest.mjs"` unnormalized in `package-lock.json`, and reverts Hidden Lockfile to raw.
    if common::active_npm_ci_prunes_extraneous() {
        let (v_ci_c, h_ci_c) = run_compare(
            root_combo,
            &lock_combo_text,
            "package-lock.json",
            &["ci", "--install-strategy=hoisted"],
            None,
            "done",
        );
        run_compare(
            root_combo,
            &lock_combo_text,
            "package-lock.json",
            &["install", "--install-strategy=hoisted"],
            Some((v_ci_c.path(), h_ci_c.path())),
            "noop",
        );
        let noop_saved = fs::read_to_string(h_ci_c.path().join("package-lock.json")).unwrap();
        assert!(!noop_saved.contains("stray-pkg"), "{noop_saved}");
        assert!(
            noop_saved.contains(r#""vitest": "./vitest.mjs""#),
            "{noop_saved}"
        );
    }

    // v2 lockfile combined with extraneous pruning + unnormalized `bin`.
    let mut lock_combo_v2 = lock_combo.clone();
    lock_combo_v2["lockfileVersion"] = serde_json::json!(2);
    lock_combo_v2["dependencies"] = serde_json::json!({
        "stray-pkg": stray_entry,
        "vitest": entry("vitest", &vitest_int),
    });
    let lock_combo_v2_text = npm_lockfile_text(&lock_combo_v2);
    run_compare(
        root_combo,
        &lock_combo_v2_text,
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        None,
        "done",
    );

    // --- Scenario 5: `npm-shrinkwrap.json` on npm 10 and 11 ---
    if npm_major < 12 {
        let root_sw = r#"{"name":"sw-bin","version":"1.0.0","dependencies":{"vitest":"1.0.0"}}"#;
        let lock_sw = serde_json::json!({
            "name": "sw-bin",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "sw-bin", "version": "1.0.0", "dependencies": { "vitest": "1.0.0" } },
                "node_modules/vitest": with_bin(entry("vitest", &vitest_int), serde_json::json!({ "vitest": "./vitest.mjs" })),
            }
        });
        let lock_sw_text = npm_lockfile_text(&lock_sw);
        run_compare(
            root_sw,
            &lock_sw_text,
            "npm-shrinkwrap.json",
            &["install", "--install-strategy=hoisted"],
            None,
            "done",
        );
    }

    // --- Scenario 6: Unmodeled `bin` falls back cleanly and matches plain npm ---
    let root_fb = r#"{"name":"fb-bin","version":"1.0.0","dependencies":{"vitest":"1.0.0"}}"#;
    let lock_dup = serde_json::json!({
        "name": "fb-bin",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "fb-bin", "version": "1.0.0", "dependencies": { "vitest": "1.0.0" } },
            "node_modules/vitest": with_bin(
                entry("vitest", &vitest_int),
                serde_json::json!({ "a/vitest": "./vitest.mjs", "b/vitest": "./vitest.mjs" }),
            ),
        }
    });
    run_compare(
        root_fb,
        &npm_lockfile_text(&lock_dup),
        "package-lock.json",
        &["install", "--install-strategy=hoisted"],
        None,
        "fallback",
    );
}

/// npm renders the Hidden Lockfile with the indent and newline of the root `package.json`, not of
/// `package-lock.json`, and the Fast-Path Install writes the same bytes, also on a warm no-op
/// `npm install` after `package.json` was reformatted. `install-strategy=linked` always writes a
/// 2-space indent and `\n`.
#[test]
fn real_npm_ci_and_install_hidden_lockfile_format_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep","version":"1.0.0","license":"MIT","bin":{"dep-cli":"cli.js"},"engines":{"node":">=8"},"dependencies":{"sub":"1.0.0"}}"#,
            0o644,
        ),
        ("cli.js", b"#!/usr/bin/env node\nconsole.log('dep');\n", 0o755),
    ]);
    let (sub_tgz, sub_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"sub","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'sub';\n", 0o644),
    ]);
    let tarballs = [("dep", &dep_tgz, &dep_int), ("sub", &sub_tgz, &sub_int)];
    let reg = LocalTarballRegistry::start_with(|_base| {
        tarballs
            .iter()
            .map(|(name, tgz, _)| (format!("/{name}/-/{name}-1.0.0.tgz"), (*tgz).clone()))
            .collect()
    });

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    for (_, tgz, int) in &tarballs {
        write_cacache_blob(cache.path(), int, tgz);
    }

    let root_pkg = serde_json::json!({
        "name": "format-app",
        "version": "1.0.0",
        "keywords": ["fixture", "format"],
        "dependencies": { "dep": "1.0.0" }
    });
    let lock = serde_json::json!({
        "name": "format-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "format-app",
                "version": "1.0.0",
                "dependencies": { "dep": "1.0.0" }
            },
            "node_modules/dep": {
                "version": "1.0.0",
                "resolved": reg.url("/dep/-/dep-1.0.0.tgz"),
                "integrity": dep_int.to_sri(),
                "license": "MIT",
                "dependencies": { "sub": "1.0.0" },
                "bin": { "dep-cli": "cli.js" },
                "engines": { "node": ">=8" }
            },
            "node_modules/sub": {
                "version": "1.0.0",
                "resolved": reg.url("/sub/-/sub-1.0.0.tgz"),
                "integrity": sub_int.to_sri(),
                "license": "MIT"
            }
        }
    });
    let npmrc = format!("registry={}/\n", reg.url(""));

    const TAB: (&str, &str) = ("\t", "\n");
    const SP2: (&str, &str) = ("  ", "\n");
    const SP4: (&str, &str) = ("    ", "\n");
    const CRLF: (&str, &str) = ("  ", "\r\n");
    const TAB_CRLF: (&str, &str) = ("\t", "\r\n");

    let write_package_json = |dir: &Path, fmt: (&str, &str)| {
        fs::write(
            dir.join("package.json"),
            npm_json_text(&root_pkg, fmt.0, fmt.1),
        )
        .unwrap();
    };

    // Runs `args` with plain npm in `v_dir` and with the hook in `h_dir`, checks both end the same
    // way (including `package-lock.json` and Hidden Lockfile byte-for-byte), and returns the
    // Hidden Lockfile the hook wrote.
    let run = |v_dir: &Path, h_dir: &Path, args: &[&str], label: &str, expect: &str| {
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir, scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        full.push("--offline");
        let h_out = hooked_npm_cmd(
            h_dir,
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let v_err = String::from_utf8_lossy(&v_out.stderr).into_owned();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(v_out.status.success(), "plain npm {label} failed: {v_err}");
        assert!(h_out.status.success(), "hooked npm {label} failed: {h_err}");
        assert!(
            h_err.contains(&format!("fast-path status={expect}")),
            "expected fast-path status={expect} for {label}, got: {h_err}"
        );
        assert_trees_match_npm(
            &snapshot_tree(&v_dir.join("node_modules")),
            &snapshot_tree(&h_dir.join("node_modules")),
            npm_major < 11,
        );
        let v_hidden = fs::read_to_string(v_dir.join("node_modules/.package-lock.json")).unwrap();
        let h_hidden = fs::read_to_string(h_dir.join("node_modules/.package-lock.json")).unwrap();
        assert_eq!(
            h_hidden, v_hidden,
            "Hidden Lockfile bytes differ for {label}"
        );
        assert_eq!(
            fs::read_to_string(h_dir.join("package-lock.json")).unwrap(),
            fs::read_to_string(v_dir.join("package-lock.json")).unwrap(),
            "package-lock.json differs for {label}"
        );
        h_hidden
    };

    // Runs `args` in fresh projects whose `package.json` and `package-lock.json` use `pkg_fmt`
    // and `lock_fmt`.
    let compare = |args: &[&str], pkg_fmt: (&str, &str), lock_fmt: (&str, &str), expect: &str| {
        let label = format!("{args:?} package.json={pkg_fmt:?} lockfile={lock_fmt:?}");
        let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let lock_text = npm_json_text(&lock, lock_fmt.0, lock_fmt.1);
        for dir in [v_dir.path(), h_dir.path()] {
            write_package_json(dir, pkg_fmt);
            fs::write(dir.join("package-lock.json"), &lock_text).unwrap();
            fs::write(dir.join(".npmrc"), &npmrc).unwrap();
        }
        let hidden = run(v_dir.path(), h_dir.path(), args, &label, expect);
        (v_dir, h_dir, hidden)
    };

    // Keep the matching-format installs for the warm rewrite checks below.
    let mut installed = BTreeMap::new();
    for command in ["ci", "install"] {
        let args = [command, "--install-strategy=hoisted"];
        for (pkg_fmt, lock_fmt) in [
            (TAB, TAB),
            (SP2, SP2),
            (SP4, SP4),
            (CRLF, CRLF),
            (SP2, TAB),
            (TAB, SP2),
            (CRLF, SP2),
        ] {
            let (v_dir, h_dir, hidden) = compare(&args, pkg_fmt, lock_fmt, "done");
            let (indent, newline) = pkg_fmt;
            assert!(
                hidden.starts_with(&format!("{{{newline}{indent}\"name\": \"format-app\",")),
                "the Hidden Lockfile follows package.json {pkg_fmt:?}: {hidden:?}"
            );
            assert!(hidden.ends_with(&format!("}}{newline}")), "{hidden:?}");
            let saved_lock = fs::read_to_string(h_dir.path().join("package-lock.json")).unwrap();
            let (lock_indent, lock_newline) = if command == "install" {
                pkg_fmt
            } else {
                lock_fmt
            };
            assert!(
                saved_lock.starts_with(&format!(
                    "{{{lock_newline}{lock_indent}\"name\": \"format-app\","
                )),
                "package-lock.json for {command} {pkg_fmt:?}/{lock_fmt:?}: {saved_lock:?}"
            );
            assert!(
                saved_lock.ends_with(&format!("}}{lock_newline}")),
                "{saved_lock:?}"
            );
            if command == "install" && pkg_fmt == lock_fmt {
                installed.insert(pkg_fmt, (v_dir, h_dir));
            }
        }
    }

    // `npm install --no-save` leaves `package-lock.json` untouched even when formats differ.
    let (_v_ns, h_ns, _hidden_ns) = compare(
        &["install", "--install-strategy=hoisted", "--no-save"],
        SP2,
        TAB,
        "done",
    );
    let ns_lock = fs::read_to_string(h_ns.path().join("package-lock.json")).unwrap();
    assert!(
        ns_lock.starts_with("{\n\t\"name\": \"format-app\","),
        "{ns_lock:?}"
    );

    // npm saves both `package-lock.json` and the Hidden Lockfile on every install, so a warm
    // `npm install` after only `package.json` was reformatted rewrites both in the new format.
    let install = ["install", "--install-strategy=hoisted"];
    for (from, to) in [(SP2, TAB), (TAB, CRLF), (SP4, SP2)] {
        let (v_dir, h_dir) = installed.remove(&from).unwrap();
        for dir in [v_dir.path(), h_dir.path()] {
            write_package_json(dir, to);
        }
        let label = format!("warm npm install, package.json {from:?} -> {to:?}");
        let hidden = run(v_dir.path(), h_dir.path(), &install, &label, "noop");
        let (indent, newline) = to;
        assert!(
            hidden.starts_with(&format!("{{{newline}{indent}\"name\": \"format-app\",")),
            "{label}: {hidden:?}"
        );
        let saved_lock = fs::read_to_string(h_dir.path().join("package-lock.json")).unwrap();
        assert!(
            saved_lock.starts_with(&format!("{{{newline}{indent}\"name\": \"format-app\",")),
            "{label} package-lock.json: {saved_lock:?}"
        );
        // Nothing changed this time: still a no-op, and still npm's bytes.
        let label = format!("warm npm install again, package.json {to:?}");
        run(v_dir.path(), h_dir.path(), &install, &label, "noop");
    }

    // `install-strategy=linked` writes a fresh Hidden Lockfile that always uses 2-space LF, while
    // `npm install` still saves `package-lock.json` in `package.json`'s format.
    let linked_ci = ["ci", "--install-strategy=linked"];
    let linked_install = ["install", "--install-strategy=linked"];
    if common::active_npm_supports_modern_linked_layout() {
        let (_v, _h, hidden) = compare(&linked_ci, TAB_CRLF, TAB_CRLF, "done");
        assert!(hidden.starts_with("{\n  \""), "{hidden:?}");
        assert!(
            !hidden.contains('\r') && !hidden.contains('\t'),
            "{hidden:?}"
        );
        let (_v, h_dir, hidden) = compare(&linked_install, TAB_CRLF, SP2, "done");
        assert!(hidden.starts_with("{\n  \""), "{hidden:?}");
        let saved_lock = fs::read_to_string(h_dir.path().join("package-lock.json")).unwrap();
        assert!(
            saved_lock.starts_with("{\r\n\t\"name\": \"format-app\","),
            "{saved_lock:?}"
        );
    } else {
        compare(&linked_ci, TAB_CRLF, TAB_CRLF, "fallback");
    }

    // Extraneous lockfile pruning with a mismatched `package.json` format re-saves in
    // `package.json`'s format (matching plain npm byte-for-byte).
    let mut lock_with_extraneous = lock.clone();
    lock_with_extraneous["packages"]["node_modules/stray"] = serde_json::json!({
        "version": "1.0.0",
        "resolved": reg.url("/sub/-/sub-1.0.0.tgz"),
        "integrity": sub_int.to_sri(),
        "extraneous": true
    });
    let (v_ext, h_ext) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let ext_lock_text = npm_json_text(&lock_with_extraneous, TAB.0, TAB.1);
    for dir in [v_ext.path(), h_ext.path()] {
        write_package_json(dir, SP2);
        fs::write(dir.join("package-lock.json"), &ext_lock_text).unwrap();
        fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    }
    run(
        v_ext.path(),
        h_ext.path(),
        &install,
        "extraneous prune with tab lockfile and 2sp package.json",
        "done",
    );
    let pruned_lock = fs::read_to_string(h_ext.path().join("package-lock.json")).unwrap();
    assert!(
        pruned_lock.starts_with("{\n  \"name\": \"format-app\","),
        "{pruned_lock:?}"
    );
    assert!(!pruned_lock.contains("stray"), "{pruned_lock:?}");

    // Mixed indentation inside a nested lockfile entry is normalized on warm `npm install`.
    let (v_mix, h_mix, _) = compare(&install, SP2, SP2, "done");
    for dir in [v_mix.path(), h_mix.path()] {
        let lock_path = dir.join("package-lock.json");
        let text = fs::read_to_string(&lock_path).unwrap();
        let mixed = text.replacen(
            "\n    \"node_modules/sub\": {",
            "\n\t\"node_modules/sub\": {",
            1,
        );
        assert_ne!(mixed, text);
        fs::write(&lock_path, mixed).unwrap();
    }
    run(
        v_mix.path(),
        h_mix.path(),
        &install,
        "warm npm install with mixed tab indentation inside packages",
        "noop",
    );
    let fixed_mix = fs::read_to_string(h_mix.path().join("package-lock.json")).unwrap();
    assert!(!fixed_mix.contains('\t'), "{fixed_mix:?}");

    // Dependencies-only `package.json` (no `name`): npm synthesizes top-level `name` from the
    // project directory. Changing only `package.json` indentation stays on the warm Fast-Path
    // `noop` and matches plain npm byte-for-byte.
    let unnamed_pkg = serde_json::json!({
        "dependencies": { "sub": "1.0.0" }
    });
    let unnamed_v_root = TempDir::new().unwrap();
    let unnamed_h_root = TempDir::new().unwrap();
    let unnamed_v = unnamed_v_root.path().join("deps-only-proj");
    let unnamed_h = unnamed_h_root.path().join("deps-only-proj");
    fs::create_dir_all(&unnamed_v).unwrap();
    fs::create_dir_all(&unnamed_h).unwrap();
    let unnamed_lock = serde_json::json!({
        "name": "deps-only-proj",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "dependencies": { "sub": "1.0.0" }
            },
            "node_modules/sub": {
                "version": "1.0.0",
                "resolved": reg.url("/sub/-/sub-1.0.0.tgz"),
                "integrity": sub_int.to_sri(),
                "license": "MIT"
            }
        }
    });
    let seeded_lock = npm_json_text(&unnamed_lock, SP2.0, SP2.1);
    for dir in [&unnamed_v, &unnamed_h] {
        fs::write(
            dir.join("package.json"),
            npm_json_text(&unnamed_pkg, SP2.0, SP2.1),
        )
        .unwrap();
        fs::write(dir.join("package-lock.json"), &seeded_lock).unwrap();
        fs::write(dir.join(".npmrc"), &npmrc).unwrap();
    }
    run(
        &unnamed_v,
        &unnamed_h,
        &install,
        "unnamed project initial install",
        "done",
    );
    // Reformat only `package.json` to tabs -> warm Fast-Path `noop` re-saves lockfile in tabs.
    for dir in [&unnamed_v, &unnamed_h] {
        fs::write(
            dir.join("package.json"),
            npm_json_text(&unnamed_pkg, TAB.0, TAB.1),
        )
        .unwrap();
    }
    run(
        &unnamed_v,
        &unnamed_h,
        &install,
        "unnamed project warm npm install after reformatting package.json to tabs",
        "noop",
    );
    let unnamed_saved = fs::read_to_string(unnamed_h.join("package-lock.json")).unwrap();
    assert!(
        unnamed_saved.starts_with("{\n\t\"name\": \"deps-only-proj\","),
        "{unnamed_saved:?}"
    );
}

/// The hook loads npm's redactor to clean deprecation messages only when a Fast-Path result lists
/// at least one, so an install without deprecations never pays for it.
#[test]
fn hook_loads_the_deprecation_cleaner_only_for_listed_deprecations() {
    const SCRIPT: &str = r#"
const { resultDeprecations } = require(process.argv[1]);
const run = (result) => {
  let calls = 0;
  const cleaner = () => {
    calls += 1;
    return (text) => `<${text}>`;
  };
  return { listed: resultDeprecations(result, cleaner), calls };
};
process.stdout.write(JSON.stringify({
  missing: run({}),
  empty: run({ deprecations: [] }),
  notArray: run({ deprecations: 'a@1.0.0' }),
  invalid: run({ deprecations: [null, { id: 'a@1.0.0' }, { id: 1, message: 'm' }] }),
  listed: run({
    deprecations: [
      { id: 'a@1.0.0', message: 'use b' },
      null,
      { id: 'c@2.0.0', message: 'use d' },
    ],
  }),
  defaultCleaner: resultDeprecations({ deprecations: [{ id: 'a@1.0.0', message: 'use b' }] }),
}));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for case in ["missing", "empty", "notArray", "invalid"] {
        assert_eq!(
            report[case],
            serde_json::json!({ "listed": [], "calls": 0 }),
            "{case}"
        );
    }
    assert_eq!(
        report["listed"],
        serde_json::json!({
            "listed": [
                { "id": "<a@1.0.0>", "message": "<use b>" },
                { "id": "<c@2.0.0>", "message": "<use d>" },
            ],
            "calls": 1,
        })
    );
    assert_eq!(
        report["defaultCleaner"],
        serde_json::json!([{ "id": "a@1.0.0", "message": "use b" }])
    );

    // A caller passes the cleaner as a thunk: `resultDeprecations(result, npmTextCleaner(..))`
    // would load the redactor before `resultDeprecations` sees an empty list.
    let source = fs::read_to_string(hook).unwrap();
    let calls: Vec<&str> = source
        .match_indices("resultDeprecations(")
        .map(|(at, _)| &source[at..])
        .filter(|call| !call.starts_with("resultDeprecations(result, cleaner"))
        .collect();
    assert!(!calls.is_empty());
    for call in calls {
        assert!(
            call.starts_with("resultDeprecations(result)")
                || call.starts_with("resultDeprecations(result, () =>"),
            "pass the cleaner as `() => ...`: {}",
            call.lines().next().unwrap_or(call)
        );
    }
}

/// The hook patches npm's `isolated-reifier.js` only for an exact `getKey` text it knows (ADR 0008).
/// The patched `getKey` computes each node's key once while nothing changes, and returns npm's own
/// key after any change to an input between calls, whatever code makes it.
#[test]
fn hook_caches_get_key_only_for_known_texts_and_until_inputs_change() {
    const SCRIPT: &str = r#"
const { patchIsolatedReifierSource: patch, GETKEY_TEXTS } = require(process.argv[1]);
const header = [
  "const { depth } = require('treeverse')",
  "const crypto = require('node:crypto')",
  '',
].join('\n');
const sourceOf = (text) => [
  header + text,
  '',
  'module.exports = class {',
  '  run (steps) {',
  '    return steps.map(step => step(n => getKey(n)))',
  '  }',
  '}',
  '',
].join('\n');

// treeverse's `depth`, counting walks.
let walks = 0;
const depth = ({ tree, getChildren, visit, leave }) => {
  walks += 1;
  const seen = new Set();
  const walk = (node) => {
    if (seen.has(node)) return;
    seen.add(node);
    visit(node);
    for (const child of getChildren(node) || []) walk(child);
    leave(node);
  };
  walk(tree);
};
const load = (source) => {
  const mod = { exports: {} };
  const req = (id) => (id === 'treeverse' ? { depth } : require(id));
  new Function('require', 'module', source)(req, mod);
  return new mod.exports();
};
const graph = () => {
  const leaf = { packageName: 'leaf', version: '1.0.0', resolved: 'r/leaf', dependencies: [] };
  const other = { packageName: 'other', version: '1.0.0', resolved: 'r/other', dependencies: [] };
  const mid = { packageName: 'mid', version: '2.0.0', resolved: 'r/mid', dependencies: [leaf] };
  const top = { packageName: 'top', version: '3.0.0', resolved: 'r/top', dependencies: [mid] };
  return { leaf, other, mid, top };
};
// Each scenario builds its steps on a fresh graph; a step calls `getKey` or changes the graph.
const scenarios = {
  repeated: (g) => [g.top, g.mid, g.top, g.leaf, g.mid, g.top, g.leaf].map((n) => (k) => k(n)),
  resolvedChanges: (g) => [
    (k) => k(g.top),
    () => { g.leaf.resolved = 'r/leaf-2'; },
    (k) => k(g.top),
    (k) => k(g.leaf),
  ],
  versionChanges: (g) => [(k) => k(g.mid), () => { g.mid.version = '2.0.1'; }, (k) => k(g.mid)],
  depPushed: (g) => [(k) => k(g.top), () => { g.leaf.dependencies.push(g.other); }, (k) => k(g.top)],
  depsReplaced: (g) => [(k) => k(g.top), () => { g.mid.dependencies = [g.other]; }, (k) => k(g.top)],
  depsReordered: (g) => [
    (k) => k(g.top),
    () => { g.mid.dependencies.push(g.other); },
    (k) => k(g.top),
    () => { g.mid.dependencies.reverse(); },
    (k) => k(g.top),
  ],
  patchAdded: (g) => [
    (k) => k(g.top),
    () => { g.leaf.patched = { integrity: 'sha512-a' }; },
    (k) => k(g.top),
    () => { g.leaf.patched.integrity = 'sha512-b'; },
    (k) => k(g.top),
  ],
  objectResolvedChanges: (g) => [
    () => { g.leaf.resolved = new URL('https://r.example/leaf'); },
    (k) => k(g.top),
    () => { g.leaf.resolved.pathname = '/leaf-2'; },
    (k) => k(g.top),
  ],
  sharedAndCyclic: (g) => [
    () => { g.leaf.dependencies.push(g.top); g.other.dependencies.push(g.leaf); },
    (k) => k(g.top),
    (k) => k(g.other),
    () => { g.top.resolved = 'r/top-2'; },
    (k) => k(g.other),
    (k) => k(g.leaf),
  ],
};
const runAll = (source) => {
  const obj = load(source);
  const out = {};
  for (const [name, build] of Object.entries(scenarios)) {
    walks = 0;
    const keys = obj.run(build(graph())).filter((k) => k !== undefined);
    out[name] = { keys, walks };
  }
  return out;
};

const out = { texts: [] };
for (const text of GETKEY_TEXTS) {
  const original = sourceOf(text);
  const patched = patch(original);
  const entry = { applies: patched !== null };
  if (patched !== null) {
    // Only the `getKey` header line changes; the cache goes after the last line.
    const lines = patched.split('\n');
    entry.sameLines = original
      .split('\n')
      .every((line, i) => line === lines[i] || line === 'const getKey = (startNode) => {');
    entry.npm = runAll(original);
    entry.hook = runAll(patched);
    entry.repatch = patch(patched);
  }
  out.texts.push(entry);
}
const text = GETKEY_TEXTS[0];
out.rejected = {
  changedBody: patch(sourceOf(text.replace("'shake256'", "'sha256'"))),
  duplicated: patch(sourceOf(`${text}\n${text}`)),
  noGetKey: patch(header),
  notString: patch(undefined),
};
process.stdout.write(JSON.stringify(out));
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let texts = report["texts"].as_array().unwrap();
    assert_eq!(texts.len(), 2);
    for entry in texts {
        assert_eq!(entry["applies"], true, "{entry}");
        assert_eq!(entry["sameLines"], true, "{entry}");
        assert_eq!(entry["repatch"], serde_json::Value::Null, "{entry}");
        let npm = entry["npm"].as_object().unwrap();
        let hook = entry["hook"].as_object().unwrap();
        for (name, expected) in npm {
            // Every key is the one npm computes at that moment.
            assert_eq!(hook[name]["keys"], expected["keys"], "{name}");
        }
        // Seven calls on three distinct nodes walk three times; npm walks seven.
        assert_eq!(npm["repeated"]["walks"], 7);
        assert_eq!(hook["repeated"]["walks"], 3);
        // A change makes the next call compute again.
        assert_eq!(hook["resolvedChanges"]["walks"], 3);
        assert_ne!(
            npm["resolvedChanges"]["keys"][0],
            npm["resolvedChanges"]["keys"][1]
        );
        // An object npm stringifies can change in place, so such a graph is never cached.
        assert_ne!(
            npm["objectResolvedChanges"]["keys"][0],
            npm["objectResolvedChanges"]["keys"][1]
        );
        assert_eq!(hook["objectResolvedChanges"]["walks"], 2);
    }
    for (case, value) in report["rejected"].as_object().unwrap() {
        assert_eq!(
            value,
            &serde_json::Value::Null,
            "{case} must not be patched"
        );
    }
}

/// A Fast-Path Prefetch keeps at most twice npm's `maxsockets` downloads in flight for each
/// origin, starts each origin's downloads in the plan's order, runs every download even after one
/// fails, and reports the outcomes in the plan's order once all have settled, as
/// `Promise.allSettled` did.
#[test]
fn prefetch_bounds_the_downloads_in_flight_for_each_origin() {
    const SCRIPT: &str = r#"
const { settleBounded, prefetchLimit, requestOrigin } = require(process.argv[1]);
const items = [];
for (let i = 0; i < 10; i++) items.push({ i, resolved: `https://a.test/p${i}.tgz` });
for (let i = 10; i < 14; i++) items.push({ i, resolved: `http://b.test:8080/p${i}.tgz` });
items.splice(3, 0, items.pop());
const inFlight = new Map();
const peak = new Map();
const started = [];
let settled = 0;
// No task finishes until both origins have filled their lanes: one origin must not wait for the
// other to drain.
let open;
const gate = new Promise((resolve) => {
  open = resolve;
});
const task = async (item) => {
  const key = requestOrigin(item.resolved);
  started.push(item.i);
  inFlight.set(key, (inFlight.get(key) || 0) + 1);
  peak.set(key, Math.max(peak.get(key) || 0, inFlight.get(key)));
  await gate;
  await new Promise((resolve) => setTimeout(resolve, (item.i * 7) % 5));
  inFlight.set(key, inFlight.get(key) - 1);
  settled += 1;
  if (item.i === 2 || item.i === 12) throw new Error(`failed ${item.i}`);
  return item.i;
};
const run = settleBounded(items, 3, (item) => requestOrigin(item.resolved), task);
let startedBeforeAnySettled;
setImmediate(() => {
  startedBeforeAnySettled = [...started];
  open();
});
run.then((outcomes) => {
  process.stdout.write(JSON.stringify({
    startedBeforeAnySettled,
    settledBeforeResolve: settled,
    peak: Object.fromEntries(peak),
    startedA: started.filter((i) => i < 10),
    startedB: started.filter((i) => i >= 10),
    outcomes: outcomes.map((o) => (o.status === 'fulfilled' ? o.value : o.reason.message)),
    statuses: outcomes.map((o) => o.status),
    limits: [{ maxSockets: 15 }, { maxSockets: 4 }, {}, { maxSockets: 0 }, { maxSockets: Infinity }, null]
      .map((opts) => String(prefetchLimit(opts))),
    origins: ['https://registry.npmjs.org/a/-/a-1.0.0.tgz', 'http://localhost:4873/b.tgz', 'not a url']
      .map(requestOrigin),
  }));
});
"#;
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT, hook])
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Both origins fill their three lanes before any task settles.
    assert_eq!(
        report["startedBeforeAnySettled"],
        serde_json::json!([0, 1, 2, 13, 10, 11]),
        "{report}"
    );
    assert_eq!(report["settledBeforeResolve"], 14, "{report}");
    assert_eq!(
        report["peak"],
        serde_json::json!({ "https://a.test": 3, "http://b.test:8080": 3 }),
        "{report}"
    );
    assert_eq!(
        report["startedA"],
        serde_json::json!([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]),
        "{report}"
    );
    // Item 13 comes fourth in the plan, before 10 to 12.
    assert_eq!(
        report["startedB"],
        serde_json::json!([13, 10, 11, 12]),
        "{report}"
    );
    assert_eq!(
        report["outcomes"],
        serde_json::json!([
            0,
            1,
            "failed 2",
            13,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            "failed 12"
        ]),
        "{report}"
    );
    assert_eq!(report["statuses"][2], "rejected", "{report}");
    assert_eq!(
        report["limits"],
        serde_json::json!(["30", "8", "30", "30", "Infinity", "30"]),
        "{report}"
    );
    assert_eq!(
        report["origins"],
        serde_json::json!(["https://registry.npmjs.org", "http://localhost:4873", ""]),
        "{report}"
    );
}

/// A prefetch download frees its lane as soon as npm's pacote is done with it, before the Package
/// Store ingests it, so slow ingestion never holds back a queued download while its socket is free.
/// The prefetch still waits for every ingestion before it resolves. A task that calls `release`
/// twice frees one lane, and a failed download frees its lane too.
#[test]
fn prefetch_frees_a_lane_once_pacote_finishes_a_download() {
    const SCRIPT: &str = r#"
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const [hookPath, npmDir] = process.argv.slice(1);
const { settleBounded, prefetchLimit, requestOrigin, downloadIntoStore } = require(hookPath);
const pacote = require(require.resolve('pacote', { paths: [npmDir] }));
const tick = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const waitFor = async (test) => {
  for (const deadline = Date.now() + 10000; !test() && Date.now() < deadline; ) await tick(10);
};

// One lane: a task that releases twice still lets only one more task start.
const releases = async () => {
  const started = [];
  const finish = [];
  let finishAll = false;
  const run = settleBounded([0, 1, 2], 1, () => '', async (i, release) => {
    started.push(i);
    if (i === 0) {
      release();
      release();
    }
    if (!finishAll) await new Promise((resolve) => (finish[i] = resolve));
  });
  await tick(20);
  const afterDoubleRelease = [...started];
  if (finish[1]) finish[1]();
  await tick(20);
  const afterSecondSettled = [...started];
  finishAll = true;
  finish.forEach((resolve) => resolve && resolve());
  await run;
  return { afterDoubleRelease, afterSecondSettled };
};

const bodies = [0, 1, 2, 3].map((i) => Buffer.from(`tarball ${i}\n`.repeat(4096)));
const sri = (bytes) => `sha512-${crypto.createHash('sha512').update(bytes).digest('base64')}`;
const requested = [];
const server = http.createServer((req, res) => {
  const i = Number(/p(\d)/.exec(req.url)[1]);
  requested.push(i);
  res.end(bodies[i]);
});
server.listen(0, '127.0.0.1', async () => {
  const lanes = await releases();
  const { port } = server.address();
  const cache = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-lanes-'));
  const opts = { cache, maxSockets: 1, retry: { retries: 0 }, allowRemote: 'all' };
  let unblock;
  const blocked = new Promise((resolve) => {
    unblock = resolve;
  });
  const ingesting = [];
  const worker = {
    request: async (msg) => {
      ingesting.push(msg.integrity);
      await blocked;
      return { ok: true, ingested: 'cacache' };
    },
  };
  // Item 1's integrity doesn't match its bytes: pacote fails it after the download.
  const items = bodies.map((bytes, i) => ({
    i,
    resolved: `http://127.0.0.1:${port}/p${i}.tgz`,
    integrity: sri(i === 1 ? Buffer.from('other') : bytes),
  }));
  let settled = false;
  const run = settleBounded(items, prefetchLimit(opts), (item) => requestOrigin(item.resolved), (item, release) =>
    downloadIntoStore({
      spawn: () => {
        throw new Error('no ingest-stream for a small tarball');
      },
      bin: 'npm-reflink',
      pacote,
      worker,
      spec: `p${item.i}@${item.resolved}`,
      opts: { ...opts, resolved: item.resolved },
      integrity: item.integrity,
      onDownloaded: release,
    }),
  ).then((outcomes) => {
    settled = true;
    return outcomes;
  });
  await waitFor(() => ingesting.length === 3);
  await tick(50);
  // pacote may ask again after an integrity error, so count which tarballs were asked for.
  const whileBlocked = { requested: [...new Set(requested)].sort(), ingesting: ingesting.length, settled };
  unblock();
  const outcomes = await run;
  server.close();
  fs.rmSync(cache, { recursive: true, force: true });
  process.stdout.write(JSON.stringify({
    lanes,
    limit: prefetchLimit(opts),
    whileBlocked,
    outcomes: outcomes.map((o) => (o.status === 'fulfilled' ? o.value : o.reason.code || o.reason.message)),
  }));
});
"#;
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        eprintln!("skipping: no active npm");
        return;
    };
    let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT, hook])
        .arg(&npm_dir)
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["lanes"],
        serde_json::json!({ "afterDoubleRelease": [0, 1], "afterSecondSettled": [0, 1, 2] }),
        "{report}"
    );
    // `maxsockets=1` gives two lanes. With every ingestion held, all four downloads still reach
    // the server, and the prefetch waits for the three that need ingesting.
    assert_eq!(report["limit"], 2, "{report}");
    assert_eq!(
        report["whileBlocked"],
        serde_json::json!({ "requested": [0, 1, 2, 3], "ingesting": 3, "settled": false }),
        "{report}"
    );
    assert_eq!(
        report["outcomes"],
        serde_json::json!(["cacache", "EINTEGRITY", "cacache", "cacache"]),
        "{report}"
    );
}

/// On a terminal, npm's spinner draws through npm-reflink's progress display: the hook patches
/// the four methods of `class Progress` in the active npm's `lib/utils/display.js`, only for
/// method texts it knows (ADR 0008, ADR 0009). While a display is open, each call goes to it;
/// otherwise npm's own code runs. Any other text is left alone, and the hook then closes its
/// display before npm loads.
#[test]
fn hook_routes_the_active_npm_spinner_through_its_progress_display() {
    const SCRIPT: &str = r#"
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const dir = path.dirname(process.argv[1]);
const main = fs.readdirSync(dir).find(name => /^hook-main-[0-9a-f]+\.cjs$/.test(name));
const { patchNpmDisplaySource: patch, fitLine, stepDuration, formatCount, createInstallProgress } =
  require(path.join(dir, main));
const file = path.join(process.argv[2], 'lib', 'utils', 'display.js');
const source = fs.readFileSync(file, 'utf8');
const patched = patch(source);
const out = { applies: patched !== null };
if (patched !== null) {
  // Every line keeps its number; the call to the display goes on each method's first line.
  const before = source.split('\n');
  const after = patched.split('\n');
  out.sameLineCount = before.length === after.length;
  out.changed = after
    .filter((line, i) => line !== before[i])
    .map((line) => line.slice(0, line.indexOf(') {') + 3).trim());
  out.repatch = patch(patched);
  out.changedText = patch(source.replace('\n    write()\n', '\n    write();\n'));
  const mod = new Module(file, null);
  mod.filename = file;
  mod.paths = Module._nodeModulePaths(path.dirname(file));
  mod._compile(patched, file);
  out.exportsDisplay = typeof mod.exports === 'function';
}
out.rejected = patch('class Display {}\nmodule.exports = Display\n');
out.fit = [fitLine('abcdef', 4), fitLine('\x1b[1mabcdef\x1b[22m', 4), fitLine('abc', 80)];
out.durations = [42, 4150, 12900, 125000].map(stepDuration);
out.counts = [0, 999, 1204, 1000000].map(formatCount);
// A Fast-Path handoff with a printed step makes the display visible immediately.
// Redraw after an npm write without waiting for a timer or a slow install.
const ui = createInstallProgress(Date.now());
ui.configure({show: true, color: false});
ui.adopt({steps: [{text: 'Reading lockfile', ms: 1}], printed: 1});
ui.start('Adding packages', {total: 2400});
ui.update({done: 1200});
ui.write(() => {});
ui.update({done: 2401});
ui.write(() => {});
ui.close();
process.stdout.write(JSON.stringify(out));
"#;
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        panic!("no active npm on PATH");
    };
    let home = TempDir::new().unwrap();
    let hook = write_isolated_hook(home.path());
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook)
        .arg(&npm_dir)
        .env_remove("NODE_OPTIONS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frames = String::from_utf8(out.stderr).unwrap();
    for expected in [
        "━━━━━━━━━━━━────────────  1,200/2,400",
        "━━━━━━━━━━━━━━━━━━━━━━━━  2,400/2,400",
    ] {
        assert!(
            frames.contains(expected),
            "missing {expected:?} in {frames:?}"
        );
    }
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["applies"], true, "{report}");
    assert_eq!(report["sameLineCount"], true, "{report}");
    assert_eq!(
        report["changed"],
        serde_json::json!([
            "load ({ enabled, unicode }) {",
            "off () {",
            "resume () {",
            "write (write) {"
        ]),
        "{report}"
    );
    assert_eq!(report["repatch"], serde_json::Value::Null);
    assert_eq!(report["changedText"], serde_json::Value::Null);
    assert_eq!(report["exportsDisplay"], true, "{report}");
    assert_eq!(report["rejected"], serde_json::Value::Null);
    assert_eq!(
        report["fit"],
        serde_json::json!(["abc\u{1b}[0m", "\u{1b}[1mabc\u{1b}[0m", "abc"])
    );
    // The same as `src/progress.rs`.
    assert_eq!(
        report["durations"],
        serde_json::json!(["42ms", "4.1s", "12s", "2m 5s"])
    );
    assert_eq!(
        report["counts"],
        serde_json::json!(["0", "999", "1,204", "1,000,000"])
    );
}

/// On npm's path, the progress display takes npm's resolved color: none with `color=false` from
/// an npmrc, the command line or the environment, even when npm installs without a Fast-Path plan. The
/// registry releases the tarball as soon as the terminal shows the progress line.
#[cfg(unix)]
#[test]
fn hook_npm_path_progress_follows_npms_color_setting() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let (tgz, integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"slow-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'slow';\n", 0o644),
    ]);
    let tarball = "/slow-pkg/-/slow-pkg-1.0.0.tgz";
    let seen = scratch.path().join("progress-seen");
    let marker = seen.clone();
    let registry = LocalTarballRegistry::serve(|_| {
        move |path: &str, _head: &str| {
            (path == tarball).then(|| {
                // Bound the wait so a broken display still returns its output for the assertion.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !marker.exists() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                RegistryReply {
                    headers: Vec::new(),
                    body: tgz.clone(),
                }
            })
        }
    });
    fs::write(
        proj.path().join("package.json"),
        r#"{"name":"color-fixture","version":"1.0.0","dependencies":{"slow-pkg":"1.0.0"}}"#,
    )
    .unwrap();
    let lock = serde_json::json!({
        "name": "color-fixture",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": { "name": "color-fixture", "version": "1.0.0", "dependencies": { "slow-pkg": "1.0.0" } },
            "node_modules/slow-pkg": {
                "version": "1.0.0",
                "resolved": registry.url(tarball),
                "integrity": integrity.to_sri(),
                "license": "MIT"
            }
        }
    });
    fs::write(
        proj.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();

    let run = |npmrc: &str, extra: &[&str], env: &[(&str, &str)]| {
        fs::write(
            proj.path().join(".npmrc"),
            format!("registry={}/\n{npmrc}", registry.url("")),
        )
        .unwrap();
        // A cold npm cache and Package Store, so npm waits on the registry.
        let cache = TempDir::new().unwrap();
        let store = TempDir::new().unwrap();
        let mut cmd = hooked_npm_cmd(
            proj.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            false,
        );
        cmd.env("NPM_REFLINK_FAST_PATH", "0")
            .env("CI", "false")
            .env_remove("NO_COLOR")
            .env_remove("FORCE_COLOR")
            .env_remove("NPM_CONFIG_PROGRESS")
            .env_remove("npm_config_color")
            .env_remove("NPM_CONFIG_COLOR")
            .env_remove("npm_config_progress")
            .env("TERM", "xterm-256color")
            .args(["ci", "--no-audit", "--no-fund"])
            .args(extra)
            .envs(env.iter().copied());
        spawn_in_pty(&cmd, None, Some(&seen)).map(|child| {
            let out = child.wait_with_output().unwrap();
            assert!(seen.exists(), "no progress frame for {extra:?}: {out:?}");
            fs::remove_file(&seen).unwrap();
            assert!(
                out.status.success(),
                "npm ci {extra:?} failed: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        })
    };
    // An SGR sequence: ESC [ digits and semicolons, then `m`.
    let has_sgr = |text: &str| {
        text.split("\u{1b}[").skip(1).any(|rest| {
            let params = rest
                .find(|c: char| !(c.is_ascii_digit() || c == ';'))
                .map_or(rest, |end| &rest[..end]);
            rest[params.len()..].starts_with('m')
        })
    };

    let Some(colored) = run("", &[], &[]) else {
        return;
    };
    assert!(
        colored.contains("Adding packages") && colored.contains("\u{1b}[38;5;132m"),
        "the display shows, colored: {colored:?}"
    );
    /// An npmrc line, extra arguments and environment variables.
    type Case<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);
    let cases: [Case; 3] = [
        ("color=false\n", &[], &[]),
        ("", &["--color=false"], &[]),
        // npm reads it but doesn't export it again as `npm_config_color`.
        ("", &[], &[("NPM_CONFIG_COLOR", "false")]),
    ];
    for (npmrc, extra, env) in cases {
        let plain = run(npmrc, extra, env).unwrap();
        assert!(
            plain.contains("Adding packages"),
            "the display shows with {npmrc:?} {extra:?} {env:?}: {plain:?}"
        );
        assert!(
            !has_sgr(&plain),
            "no color with {npmrc:?} {extra:?} {env:?}: {plain:?}"
        );
    }
}

/// The linked `loadActual` skip accepts only an unfiltered local `install-strategy=linked`
/// `reify()` on a `reify.js` whose every `actualTree` reference is an audited root-only site, and
/// falls back when a new consumer appears anywhere in the file.
#[test]
fn hook_linked_load_actual_skip_guards_and_feature_check() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const {
  reifyIgnoresLinkedActualChildren,
  canSkipLinkedLoadActual,
} = require(process.argv[1]);

// Mirrors the `actualTree` sites audited in npm 10.9.11, 11.19.1, 11.21.3 and 12.2.3 `reify.js`.
const baseReify = String.raw`'use strict'
const _loadTrees = Symbol('loadTrees')
const _diffTrees = Symbol('diffTrees')
const _loadBundlesAndUpdateTrees = Symbol.for('loadBundlesAndUpdateTrees')
const _loadShrinkwrapsAndUpdateTrees = Symbol.for('loadShrinkwrapsAndUpdateTrees')
const _rollbackCreateSparseTree = Symbol.for('rollbackCreateSparseTree')
const _saveIdealTree = Symbol.for('saveIdealTree')
// A line comment naming this.actualTree.children must not reject.
/* A block comment naming actualTree.inventory.values() must not reject. */
class Reifier {
  #linkedActualForDiff = null

  async reify (options = {}) {
    const linked = !this.options.global &&
      (options.installStrategy || this.options.installStrategy) === 'linked'
    await this[_loadTrees](options)

    const oldTree = this.idealTree
    if (linked) {
      // swap out the tree with the isolated tree
      this.idealTree = await this.createIsolatedTree()
      if (this.actualTree) {
        this.#linkedActualForDiff = this.#buildLinkedActualForDiff(
          this.idealTree, this.actualTree
        )
      }
    }
    try {
      await this[_diffTrees]()
      await this.#reifyPackages()
    } finally {
      this.#linkedActualForDiff = null
    }
    await this[_saveIdealTree](options)

    // Then we move the entire idealTree over to this.actualTree, and
    // save the hidden lockfile.
    if (this.diff && this.diff.filterSet.size && !linked) {
      for (const [loc] of this.idealTree.inventory.entries()) {
        const actual = this.actualTree.inventory.get(loc)
        if (actual) {
          actual.root = this.idealTree
        }
      }
      for (const [loc, actual] of this.actualTree.inventory.entries()) {
        actual.root = this.idealTree
      }
    }

    this.actualTree = this.idealTree
    this.idealTree = null

    if (!this.options.global && !this.options.dryRun) {
      await this.actualTree.meta.save()
      const { path, package: pkg } = this.actualTree.target
      log.info('run', pkg._id, path)
    }
    return treeCheck(this.actualTree)
  }

  [_loadTrees] (options) {
    const registry = 'https://registry.npmjs.org/'
    return this.buildIdealTree({ ...options, registry })
      .then(() => this.loadActual({ ignoreMissing: true }))
  }

  async #reifyPackages () {
    if (this.options.dryRun) {
      return
    }
    const steps = [
      [_rollbackCreateSparseTree, [
        _loadShrinkwrapsAndUpdateTrees,
        _loadBundlesAndUpdateTrees,
      ]],
    ]
    for (const [rollback, actions] of steps) {
      for (const action of actions) {
        await this[action]()
      }
    }
  }

  [_loadShrinkwrapsAndUpdateTrees] () {
    return Promise.resolve()
      .then(() => this[_diffTrees]())
      .then(() => this[_loadShrinkwrapsAndUpdateTrees]())
  }

  [_loadBundlesAndUpdateTrees] (depth = 0, bundlesByDepth) {
    if (depth > 0) {
      this[_diffTrees]()
    }
    if (depth < 2) {
      return this[_loadBundlesAndUpdateTrees](depth + 1, bundlesByDepth)
    }
  }

  [_diffTrees] () {
    const includeWorkspaces = this.options.workspacesEnabled
    const includeRootDeps = !includeWorkspaces
      || this.options.includeWorkspaceRoot && this.options.workspaces.length > 0

    const filterNodes = []
    if (this.options.global && this.explicitRequests.size) {
      const idealTree = this.idealTree.target
      const actualTree = this.actualTree.target
      for (const { name } of this.explicitRequests) {
        const actual = actualTree.children.get(name)
        if (actual) {
          filterNodes.push(actual)
        }
      }
    } else {
      if (includeWorkspaces) {
        for (const ws of this.options.workspaces) {
          // Those nodes have root===actualTree, not root===linkedActualForDiff.
          if (!this.#linkedActualForDiff) {
            const actual = this.actualTree.children.get(ws)
            if (actual) {
              filterNodes.push(actual)
            }
          }
        }
      }
      if (includeRootDeps) {
        // Skip the actual tree under the linked diff wrapper.
        const trees = this.#linkedActualForDiff ? [this.idealTree] : [this.idealTree, this.actualTree]
        for (const tree of trees) {
          for (const { type, to } of tree.edgesOut.values()) {
            if (type !== 'workspace' && to) {
              filterNodes.push(to)
            }
          }
        }
      }
    }

    this.diff = Diff.calculate({
      filterNodes,
      actual: this.#linkedActualForDiff || this.actualTree,
      ideal: this.idealTree,
    })
  }

  #storeKey (node) {
    const storeRe = /^(.*\/\.store\/.+?)\/node_modules\//
    return node.location.replace(/\\/g, '/').match(storeRe)
  }

  #buildLinkedActualForDiff (idealTree, actualTree) {
    const combined = new Map()
    for (const child of idealTree.children.values()) {
      combined.set(child.path, child)
    }
    const origGet = actualTree.children.get.bind(actualTree.children)
    combined.get = (k) => origGet(k)
    let wrapper
    /* istanbul ignore next - untested! */
    if (actualTree.isLink) {
      wrapper = new IsolatedLink(actualTree)
    } else {
      wrapper = new IsolatedNode(actualTree)
    }
    wrapper.binPaths = actualTree.binPaths
    wrapper.children = combined
    wrapper.edgesOut = actualTree.edgesOut
    // The actualTree.fsChildren comment must not reject.
    wrapper.fsChildren = new Set()
    wrapper.integrity = actualTree.integrity
    wrapper.inventory = actualTree.inventory
    return wrapper
  }

  async [_saveIdealTree] (options) {
    return options
  }
}
`;

const loadTreesCall = '    await this[_loadTrees](options)\n';
const assignIdeal = '    this.actualTree = this.idealTree\n';
const diffTreesHeader = '  [_diffTrees] () {\n';
const loadTreesHeader = '  [_loadTrees] (options) {\n';
const reset = 'this.#linkedActualForDiff = null';
const saveIdealTreeHeader = '  async [_saveIdealTree] (options) {\n';
// Adds `#helper` running `call`, invoked from `[_saveIdealTree]` after the wrapper reset.
function viaSaveIdealTreeHelper(source, call) {
  const helper = edit(source, diffTreesHeader, `  async #helper () {\n    await ${call}\n  }\n\n${diffTreesHeader}`);
  return edit(helper, saveIdealTreeHeader, `${saveIdealTreeHeader}    await this.#helper()\n`);
}
// Changes to the wrapper's lifecycle that leave the root-only `actualTree` visible to a diff, or
// that the audit doesn't know: reject on the fixture and on the active npm's `reify.js`.
function lifecycleMutations(source) {
  return [
    // Pullfrog's case: the wrapper cleared as `[_diffTrees]` starts.
    edit(source, diffTreesHeader, `${diffTreesHeader}    ${reset}\n`),
    // Cleared or diffed from another method.
    edit(source, loadTreesHeader, `${loadTreesHeader}    ${reset}\n`),
    edit(source, diffTreesHeader, `  #dropWrapper () {\n    ${reset}\n  }\n\n${diffTreesHeader}`),
    edit(source, loadTreesHeader, `${loadTreesHeader}    this[_diffTrees]()\n`),
    // The builder returning something other than the wrapper.
    edit(
      source,
      '    const combined = new Map()\n',
      '    const combined = new Map()\n    if (!idealTree.children.size) return null\n',
    ),
    // An early return in `if (linked)` before the wrapper is built.
    edit(
      source,
      '      if (this.actualTree) {\n',
      '      if (this.options.dryRun) return\n      if (this.actualTree) {\n',
    ),
    // `reify()` declared without npm's space before `(`: an unfamiliar source.
    edit(source, 'async reify (options = {}) {', 'async reify(options = {}) {'),
    // Pullfrog's case: a helper from `[_saveIdealTree]` reloading bundles after the reset, so the
    // reload's diff sees the root-only tree. Any route into `[_diffTrees]` outside the audited
    // call graph rejects, at any depth.
    viaSaveIdealTreeHelper(source, 'this[_loadBundlesAndUpdateTrees]()'),
    viaSaveIdealTreeHelper(source, 'this[_loadShrinkwrapsAndUpdateTrees]()'),
    viaSaveIdealTreeHelper(source, 'this.#reifyPackages()'),
    viaSaveIdealTreeHelper(source, 'this[_reifyPackages]()'),
    edit(source, `${reset}\n`, `${reset}\n    await this.#reifyPackages()\n`),
    edit(source, `${reset}\n`, `${reset}\n    await this[_reifyPackages]()\n`),
    // `Symbol.for` reaching a call-graph method without naming its symbol.
    viaSaveIdealTreeHelper(source, "this[Symbol.for('loadBundlesAndUpdateTrees')]()"),
    viaSaveIdealTreeHelper(source, 'this[Symbol.for("loadShrinkwrapsAndUpdateTrees")]()'),
    viaSaveIdealTreeHelper(source, "this[Symbol.for('diffTrees')]()"),
    viaSaveIdealTreeHelper(source, "this[Symbol.for('reifyPackages')]()"),
  ];
}
// Applies `from` -> `to` to `source`, failing if `from` is missing so a stale case can't pass.
function edit(source, from, to) {
  assert.ok(source.includes(from), `missing ${JSON.stringify(from)}`);
  return source.replace(from, to);
}

assert.equal(reifyIgnoresLinkedActualChildren(baseReify), true);
assert.equal(reifyIgnoresLinkedActualChildren(baseReify.replace(/\n/g, '\r\n')), true);
assert.equal(reifyIgnoresLinkedActualChildren(''), false);
assert.equal(reifyIgnoresLinkedActualChildren(null), false);
assert.equal(
  reifyIgnoresLinkedActualChildren(baseReify.replace('#buildLinkedActualForDiff', '#other')),
  false,
);

// Other shapes seen in audited releases still pass: a comment naming `actualTree` after the
// load, npm 10.9's `linked` definition and its root-deps loop behind `includeRootDeps`.
const npm109RootDeps = edit(
  baseReify,
  '        const trees = this.#linkedActualForDiff ? [this.idealTree] : [this.idealTree, this.actualTree]\n        for (const tree of trees) {\n',
  '        for (const tree of [this.idealTree, this.actualTree]) {\n',
);
// npm 10.9's `[_reifyPackages]` symbol method, called without `try`, and npm 12's call graph
// without a shrinkwrap reload.
const npm109ReifyPackages = edit(
  edit(
    edit(baseReify, 'async #reifyPackages () {', 'async [_reifyPackages] () {'),
    "const _saveIdealTree = Symbol.for('saveIdealTree')\n",
    "const _saveIdealTree = Symbol.for('saveIdealTree')\nconst _reifyPackages = Symbol.for('reifyPackages')\n",
  ),
  '    try {\n      await this[_diffTrees]()\n      await this.#reifyPackages()\n    } finally {\n      this.#linkedActualForDiff = null\n    }\n',
  '    await this[_diffTrees]()\n    await this[_reifyPackages]()\n    this.#linkedActualForDiff = null\n',
);
const npm12Reloads = edit(
  edit(
    edit(
      baseReify,
      "const _loadShrinkwrapsAndUpdateTrees = Symbol.for('loadShrinkwrapsAndUpdateTrees')\n",
      '',
    ),
    '        _loadShrinkwrapsAndUpdateTrees,\n',
    '',
  ),
  '  [_loadShrinkwrapsAndUpdateTrees] () {\n    return Promise.resolve()\n      .then(() => this[_diffTrees]())\n      .then(() => this[_loadShrinkwrapsAndUpdateTrees]())\n  }\n\n',
  '',
);
for (const ok of [
  npm109ReifyPackages,
  npm12Reloads,
  edit(baseReify, loadTreesCall, `${loadTreesCall}    /* this.actualTree.children */\n`),
  edit(
    baseReify,
    'const linked = !this.options.global &&\n      (options.installStrategy',
    'const linked = (options.installStrategy',
  ),
  npm109RootDeps,
]) {
  assert.equal(reifyIgnoresLinkedActualChildren(ok), true, ok);
}

// A consumer of `actualTree` the audit didn't cover would see only the root: reject.
for (const bad of [
  // Pullfrog's case: a read right after the trees load, outside `#buildLinkedActualForDiff`.
  edit(baseReify, loadTreesCall, `${loadTreesCall}    this.actualTree.inventory.size\n`),
  // A read in another method, or a new method.
  edit(
    baseReify,
    "    const registry = 'https://registry.npmjs.org/'\n",
    "    const registry = 'https://registry.npmjs.org/'; const kids = this.actualTree.children\n",
  ),
  edit(
    baseReify,
    '  [_diffTrees] () {\n',
    '  #countActual () {\n    return this.actualTree.inventory.size\n  }\n\n  [_diffTrees] () {\n',
  ),
  // A read before `this.actualTree = this.idealTree`.
  edit(
    baseReify,
    '      await this.#reifyPackages()\n',
    '      await this.#reifyPackages()\n      this.actualTree.children.size\n',
  ),
  edit(baseReify, assignIdeal, `    void this.actualTree.children\n${assignIdeal}`),
  // `this.actualTree` replaced again after the ideal tree, or replaced only sometimes.
  edit(baseReify, '    this.idealTree = null\n', '    this.idealTree = null\n    this.actualTree = oldTree\n'),
  edit(baseReify, assignIdeal, `    if (!linked) {\n  ${assignIdeal}    }\n`),
  // Guards dropped from the reconciliation block and the `[_diffTrees]` sites.
  edit(
    baseReify,
    'if (this.diff && this.diff.filterSet.size && !linked) {',
    'if (this.diff && this.diff.filterSet.size) {',
  ),
  edit(baseReify, 'if (!this.#linkedActualForDiff) {', 'if (true) {'),
  edit(
    baseReify,
    'this.#linkedActualForDiff ? [this.idealTree] : [this.idealTree, this.actualTree]',
    '[this.idealTree, this.actualTree]',
  ),
  edit(
    npm109RootDeps,
    '      || this.options.includeWorkspaceRoot && this.options.workspaces.length > 0\n',
    '      || this.options.workspaces.length > 0\n',
  ),
  edit(
    baseReify,
    '    const filterNodes = []\n',
    '    const filterNodes = [this.actualTree.target]\n',
  ),
  edit(
    baseReify,
    'actual: this.#linkedActualForDiff || this.actualTree,',
    'actual: this.actualTree,',
  ),
  // The wrapper built only for some linked installs, or dropped before the diff or before
  // `#reifyPackages`, whose bundle reloads diff again.
  edit(baseReify, '    if (linked) {\n', '    if (linked && this.options.audit) {\n'),
  edit(
    baseReify,
    '      await this[_diffTrees]()\n',
    '      this.#linkedActualForDiff = null\n      await this[_diffTrees]()\n',
  ),
  edit(
    baseReify,
    '      await this.#reifyPackages()\n',
    `      ${reset}\n      await this.#reifyPackages()\n`,
  ),
  edit(baseReify, '    try {\n', '    if (this.options.dryRun) return\n    try {\n'),
  edit(
    baseReify,
    '      await this[_diffTrees]()\n',
    '      if (this.options.dryRun) return\n      await this[_diffTrees]()\n',
  ),
  // A second reset, a field that starts set, a missing reset, a builder that clears its wrapper,
  // a write in `[_diffTrees]`, or a reload run after the reset.
  edit(baseReify, '    this.idealTree = null\n', `    this.idealTree = null\n    ${reset}\n`),
  edit(baseReify, '  #linkedActualForDiff = null\n', '  #linkedActualForDiff = undefined\n'),
  edit(baseReify, `    } finally {\n      ${reset}\n    }\n`, '    } finally {\n    }\n'),
  edit(baseReify, '    return wrapper\n', '    wrapper = null\n    return wrapper\n'),
  edit(
    baseReify,
    '    this.diff = Diff.calculate({\n',
    '    this.#linkedActualForDiff ||= null\n    this.diff = Diff.calculate({\n',
  ),
  edit(
    baseReify,
    '    this.idealTree = null\n',
    '    this.idealTree = null\n    this[_loadBundlesAndUpdateTrees](1)\n',
  ),
  ...lifecycleMutations(baseReify),
  ...lifecycleMutations(npm109ReifyPackages),
  ...lifecycleMutations(npm12Reloads),
  // A reload run from `#reifyPackages` other than as a `steps` entry, a second symbol, a reload
  // or `#reifyPackages` header missing, or a shrinkwrap reload named without its method.
  edit(
    baseReify,
    '    const steps = [\n',
    '    void this[_loadBundlesAndUpdateTrees]()\n    const steps = [\n',
  ),
  edit(baseReify, "const _diffTrees = Symbol('diffTrees')\n", "const _diffTrees = Symbol('diffTrees')\nconst _diffTrees2 = Symbol('diffTrees')\n"),
  edit(baseReify, '  async #reifyPackages () {\n', '  async #reifyPackagesNow () {\n'),
  edit(baseReify, '  [_loadBundlesAndUpdateTrees] (depth = 0, bundlesByDepth) {\n', '  [_loadBundlesAndUpdateTrees] (depth, bundlesByDepth) {\n'),
  edit(npm12Reloads, '        _loadBundlesAndUpdateTrees,\n', '        _loadBundlesAndUpdateTrees,\n        _loadShrinkwrapsAndUpdateTrees,\n'),
  // Comment syntax inside a comment, string, regex or template must not hide code.
  edit(baseReify, loadTreesCall, `${loadTreesCall}    // /*\n    this.actualTree.children.size\n    // */\n`),
  edit(baseReify, loadTreesCall, `${loadTreesCall}    const u = 'http://x'; this.actualTree.children.size\n`),
  edit(baseReify, loadTreesCall, `${loadTreesCall}    const re = /\\/\\//; this.actualTree.children.size\n`),
  edit(baseReify, loadTreesCall, `${loadTreesCall}    const t = \`\${'//'}\`; this.actualTree.children.size\n`),
  edit(baseReify, loadTreesCall, `${loadTreesCall}    this['actualTree'].children.size\n`),
  edit(baseReify, loadTreesCall, `${loadTreesCall}    const { actualTree } = this\n`),
  `${baseReify}/* unterminated`,
  `${baseReify}const s = 'unterminated\n`,
  // `#buildLinkedActualForDiff` reading more than the root.
  edit(baseReify, 'wrapper.fsChildren = new Set()', 'wrapper.fsChildren = actualTree.fsChildren'),
  edit(
    baseReify,
    'const combined = new Map()',
    'const combined = new Map(); for (const c of actualTree.children.values()) {}',
  ),
  edit(baseReify, 'const combined = new Map()', 'const combined = new Map(); actualTree.inventory.get("foo")'),
  edit(baseReify, 'const combined = new Map()', 'const combined = new Map(); const { fsChildren } = actualTree'),
  edit(baseReify, 'wrapper.integrity = actualTree.integrity', 'wrapper.integrity = actualTree?.integrity'),
  edit(baseReify, 'wrapper.inventory = actualTree.inventory', 'wrapper.inventory = actualTree.inventory.values()'),
  edit(baseReify, 'wrapper.edgesOut = actualTree.edgesOut', 'wrapper.edgesOut = actualTree["children"]'),
  edit(baseReify, 'new IsolatedNode(actualTree)', 'new IsolatedNode(actualTree, actualTree.fsChildren)'),
]) {
  assert.equal(reifyIgnoresLinkedActualChildren(bad), false, bad);
}

// The active npm's own `reify.js`. A hand-audited build (by LF-normalized SHA-256) must pass. Any
// build that passes must reject the same mutations; an unfamiliar build may instead fall back.
const npmDir = process.argv[2];
if (npmDir) {
  const verified = JSON.parse(process.argv[3]);
  const arboristLib = path.dirname(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  // The probe runs on the file as shipped; the LF-anchored mutations run on an LF copy, so a
  // CRLF install is tested too.
  const realReify = fs.readFileSync(path.join(arboristLib, 'arborist', 'reify.js'), 'utf8');
  const realReifyLf = realReify.replace(/\r\n/g, '\n');
  const digest = crypto.createHash('sha256').update(realReifyLf).digest('hex');
  const accepted = reifyIgnoresLinkedActualChildren(realReify);
  if (Object.hasOwn(verified, digest)) {
    assert.equal(accepted, true, `the audited reify.js of npm ${verified[digest]} must pass`);
  }
  if (accepted) {
    assert.equal(
      reifyIgnoresLinkedActualChildren(realReify.replace(/\r?\n/g, '\r\n')),
      true,
      'a CRLF copy of an accepted reify.js must pass',
    );
    for (const bad of [
      edit(realReifyLf, loadTreesCall, `${loadTreesCall}    this.actualTree.inventory.size\n`),
      edit(
        realReifyLf,
        loadTreesHeader,
        `${loadTreesHeader}    void this.actualTree?.inventory.size\n`,
      ),
      edit(realReifyLf, `\n${assignIdeal}`, `\n    void this.actualTree.children.size\n${assignIdeal}`),
      ...lifecycleMutations(realReifyLf),
    ]) {
      assert.equal(reifyIgnoresLinkedActualChildren(bad), false, `real reify.js mutated:\n${bad}`);
    }
  }
}

// Runtime eligibility guard checks.
const baseArb = {
  path: '/tmp/proj',
  options: {
    installStrategy: 'linked',
    global: false,
    packageLockOnly: false,
    workspaces: [],
    workspacesEnabled: true,
  },
};
assert.equal(canSkipLinkedLoadActual(baseArb, {}), true);
assert.equal(
  canSkipLinkedLoadActual(
    { ...baseArb, options: { ...baseArb.options, installStrategy: 'hoisted' } },
    { installStrategy: 'linked' },
  ),
  true,
);
assert.equal(
  canSkipLinkedLoadActual({ ...baseArb, options: { ...baseArb.options, installStrategy: 'hoisted' } }, {}),
  false,
);
assert.equal(
  canSkipLinkedLoadActual({ ...baseArb, options: { ...baseArb.options, global: true } }, {}),
  false,
);
assert.equal(canSkipLinkedLoadActual(baseArb, { global: true }), false);
assert.equal(
  canSkipLinkedLoadActual({ ...baseArb, options: { ...baseArb.options, packageLockOnly: true } }, {}),
  false,
);
assert.equal(canSkipLinkedLoadActual(baseArb, { packageLockOnly: true }), false);
assert.equal(
  canSkipLinkedLoadActual({ ...baseArb, options: { ...baseArb.options, workspacesEnabled: false } }, {}),
  false,
);
assert.equal(canSkipLinkedLoadActual(baseArb, { workspacesEnabled: false }), false);
assert.equal(
  canSkipLinkedLoadActual({ ...baseArb, options: { ...baseArb.options, workspaces: ['pkg-a'] } }, {}),
  false,
);
assert.equal(canSkipLinkedLoadActual(baseArb, { workspaces: ['pkg-a'] }), false);
assert.equal(canSkipLinkedLoadActual({ ...baseArb, actualTree: {} }, {}), false);
assert.equal(canSkipLinkedLoadActual({ ...baseArb, path: '' }, {}), false);
"#;

    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("hook/hook.cjs");
    let mut cmd = Command::new("node");
    cmd.args(["-e", SCRIPT]).arg(&hook);
    if let Some((_node, npm_dir)) = common::detect_active_npm_runtime() {
        let verified: serde_json::Map<String, serde_json::Value> =
            common::VERIFIED_LINKED_REIFY_SHA256
                .iter()
                .map(|(versions, sha)| ((*sha).to_owned(), (*versions).into()))
                .collect();
        cmd.arg(npm_dir)
            .arg(serde_json::Value::Object(verified).to_string());
    }
    let out = cmd.output().expect("run node");
    assert!(
        out.status.success(),
        "guard test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// The post-resolve Fast-Path Install takes over only a plain local `npm install` whose resolved
/// tree reify would install without saving `package.json`, trashing, extending, patching or
/// reading bundles first, without an optional package that failed to load, and without the
/// root's `dependencies` scripts. Its synthetic diff makes `reify-output.js` count exactly the
/// Fast-Path's added, changed and removed packages. It passes on the inert nodes, which the
/// Fast-Path's plan must leave out, and the manifest `_integrity` of the nodes Arborist resolved
/// from a packument, which a linked Hidden Lockfile records.
#[test]
fn hook_post_resolve_guards_and_diff() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const {
  postResolveOptionsDecline,
  postResolveTreeDecline,
  postResolveDiff,
  postResolveTreeFacts,
  postResolveNormalizeBins,
  handOffQuickAudit,
} = require(process.argv[1]);

const env = { npm_command: 'install' };
const arb = { path: '/p', options: { workspacesEnabled: true, workspaces: [] } };
assert.equal(postResolveOptionsDecline(arb, {}, env), null);
assert.equal(postResolveOptionsDecline(arb, { add: [] }, env), null);
// `npm ci` reifies with `save: false` once it has resolved and validated its lockfile.
assert.equal(postResolveOptionsDecline(arb, { save: false }, { npm_command: 'ci' }), null);
for (const [why, a, options, e] of [
  ['no project path', { ...arb, path: '' }, {}, env],
  ['npm update', arb, {}, { npm_command: 'update' }],
  ['npm without a command', arb, {}, {}],
  ['global install', arb, { global: true }, env],
  ['dry run', { ...arb, options: { ...arb.options, dryRun: true } }, {}, env],
  ['package-lock-only', arb, { packageLockOnly: true }, env],
  ['packages named on the command line', arb, { add: ['x'] }, env],
  ['packages removed', arb, { rm: ['x'] }, env],
  ['update', arb, { update: true }, env],
  ['workspace filter', { ...arb, options: { ...arb.options, workspaces: ['a'] } }, {}, env],
  ['workspace filter', arb, { workspacesEnabled: false }, env],
  ['json output', arb, { json: true }, env],
  ['json output', arb, {}, { ...env, npm_config_json: 'true' }],
  ['long output', arb, {}, { ...env, npm_config_long: 'true' }],
  ['actual tree already loaded', { ...arb, actualTree: {} }, {}, env],
]) {
  assert.equal(postResolveOptionsDecline(a, options, e), why);
}

const node = (location, extra = {}) => ({
  location,
  name: location.slice(location.lastIndexOf('/') + 1),
  packageName: location.slice(location.lastIndexOf('/') + 1),
  version: '1.0.0',
  children: new Map(),
  package: {},
  ...extra,
});
const makeTree = (nodes = [], pkg = {}, meta = {}) => {
  const root = node('', { isProjectRoot: true, package: pkg, path: '/p' });
  const inventory = new Map([['', root], ...nodes.map((n) => [n.location, n])]);
  root.inventory = inventory;
  root.meta = { filename: '/p/package-lock.json', ...meta };
  return root;
};
const clean = makeTree([node('node_modules/a')]);
assert.equal(postResolveTreeDecline({}, clean), null);
assert.equal(postResolveTreeDecline({}, null), 'no ideal tree');
assert.equal(postResolveTreeDecline({ explicitRequests: new Set(['a']) }, clean), 'explicit requests');
assert.equal(postResolveTreeDecline({ [Symbol.for('resolvedAdd')]: [{}] }, clean), 'resolvedAdd');
assert.equal(postResolveTreeDecline({ [Symbol.for('updateNames')]: ['a'] }, clean), 'updateNames');
assert.equal(postResolveTreeDecline({ [Symbol.for('updateAll')]: true }, clean), 'updateAll');
assert.equal(postResolveTreeDecline({ [Symbol.for('trashList')]: new Set(['/x']) }, clean), 'trash list');
assert.equal(
  postResolveTreeDecline({}, makeTree([], {}, { filename: '/p/npm-shrinkwrap.json' })),
  'lockfile /p/npm-shrinkwrap.json',
);
assert.equal(
  postResolveTreeDecline({}, makeTree([], {}, { packageExtensionsHash: 'h' })),
  'manifest extensions',
);
const scripted = makeTree([], { scripts: { dependencies: 'x' } });
assert.equal(postResolveTreeDecline({}, scripted), 'root dependencies scripts');
assert.equal(postResolveTreeDecline({}, scripted, { ignoreScripts: true }), null);
assert.equal(
  postResolveTreeDecline({}, makeTree([], { scripts: { install: 'x' } })),
  null,
  'npm runs the root install scripts itself',
);
assert.equal(
  postResolveTreeDecline({}, makeTree([node('node_modules/a', { inert: true, errors: [] })])),
  null,
  'a platform-inert optional package is the Fast-Path\'s to leave out',
);
assert.equal(
  postResolveTreeDecline({}, makeTree([node('node_modules/a', { inert: true, errors: [new Error('E404')] })])),
  'failed to load node_modules/a',
);
assert.equal(
  postResolveTreeDecline({}, makeTree([node('node_modules/a', { patched: {} })])),
  'extended node_modules/a',
);
const bundler = node('node_modules/b', { package: { bundleDependencies: ['c'] } });
assert.equal(postResolveTreeDecline({}, makeTree([bundler])), 'bundled dependencies of node_modules/b');
const inertBundler = node('node_modules/w', { inert: true, package: { bundleDependencies: ['c'] } });
assert.equal(
  postResolveTreeDecline({}, makeTree([inertBundler])),
  null,
  'reify never unpacks an inert bundler',
);
bundler.children.set('c', node('node_modules/b/node_modules/c', { inBundle: true }));
assert.equal(postResolveTreeDecline({}, makeTree([bundler])), null);

// `reify-output.js`: an ADD counts when its ideal node is in the actual tree's inventory (npm 11
// and 12 also count a store node), a CHANGE and a REMOVE always.
const a = node('node_modules/a');
const b = node('node_modules/b', { version: '2.0.0' });
const b1 = node('node_modules/x/node_modules/b', { version: '1.0.0' });
const tree = makeTree([a, b, b1]);
const count = (diff) => {
  const out = { added: 0, changed: 0, removed: 0 };
  for (const d of diff.children) {
    if (d.action === 'REMOVE') out.removed++;
    else if (d.action === 'CHANGE') out.changed++;
    else if (tree.inventory.get(d.ideal.location) === d.ideal || (d.ideal.isInStore && !d.ideal.isLink)) out.added++;
  }
  return out;
};
const diff = postResolveDiff(
  {
    diff: {
      added: ['node_modules/a', 'node_modules/.store/b@1.0.0-abc/node_modules/b', 'node_modules/.store/z@1.0.0-q/node_modules/z'],
      changed: ['node_modules/b'],
      removed: ['node_modules/gone', 'node_modules/@s/gone'],
    },
  },
  tree,
);
assert.deepEqual(count(diff), { added: 3, changed: 1, removed: 2 });
assert.equal(diff.children[0].ideal, a);
assert.equal(diff.children[1].ideal, b1, 'a store package maps to the node of its version');
assert.equal(diff.children[2].ideal.isInStore, true);
assert.equal(diff.children[3].ideal, b);
assert.equal(diff.children[3].actual.location, 'node_modules/b');
assert.deepEqual(diff.removed.map((n) => n.name), ['gone', '@s/gone']);
assert.equal(diff.ideal, tree);
assert.equal(diff.filterSet.size, 0);
assert.deepEqual(count(postResolveDiff({}, tree)), { added: 0, changed: 0, removed: 0 });

const resolved = makeTree([
  node('node_modules/fresh', { package: { _integrity: 'sha512-f' } }),
  node('node_modules/locked', { package: {} }),
  node('node_modules/ln', { isLink: true, package: { _integrity: 'sha512-l' } }),
]);
resolved.package._integrity = 'sha512-root';
resolved.inventory.get('node_modules/locked').inert = true;
assert.deepEqual(postResolveTreeFacts(resolved, { linked: true }), {
  manifestIntegrity: { 'node_modules/fresh': 'sha512-f' },
  inert: ['node_modules/locked'],
});
assert.deepEqual(postResolveTreeFacts(resolved), { inert: ['node_modules/locked'] });

// A node resolved from a packument keeps its manifest's dependency order, which npm's linked
// store keys follow; the lockfile sorts it (`Shrinkwrap.keyOrder` keys first). Only nodes whose
// order differs are passed on, with every map they have.
class Shrinkwrap {
  static get keyOrder() {
    return ['name', 'version'];
  }
}
const ordered = makeTree([
  node('node_modules/form-data', {
    package: {
      dependencies: { hasown: '^2', asynckit: '^0.4' },
      peerDependenciesMeta: { x: { optional: true } },
    },
  }),
  node('node_modules/sorted', { package: { dependencies: { a: '1', B: '1', c: '1' } } }),
  node('node_modules/pref', { package: { dependencies: { name: '1', version: '1', a: '1' } } }),
  node('node_modules/unpref', { package: { dependencies: { a: '1', name: '1' } } }),
  node('node_modules/ln', { isLink: true, package: { dependencies: { b: '1', a: '1' } } }),
  node('packages/ws', { isWorkspace: true, package: { dependencies: { b: '1', a: '1' } } }),
], {}, { constructor: Shrinkwrap });
assert.deepEqual(postResolveTreeFacts(ordered, { linked: true }), {
  manifestIntegrity: {},
  inert: [],
  depOrder: {
    'node_modules/form-data': {
      dependencies: ['hasown', 'asynckit'],
      peerDependenciesMeta: ['x'],
    },
    'node_modules/unpref': { dependencies: ['a', 'name'] },
  },
});
assert.deepEqual(postResolveTreeFacts(ordered), { inert: [] });

// A node loaded from the lockfile carries `hasInstallScript` itself; one resolved from a full
// packument has its manifest's `scripts` instead, which reify replaces with the unpacked ones.
// Only the first kind is passed on.
const installScripts = makeTree([
  node('node_modules/prebuilt', { package: { scripts: { install: 'node-gyp rebuild' } } }),
  node('node_modules/locked', { package: { hasInstallScript: true } }),
  node('node_modules/both', { package: { hasInstallScript: true, scripts: { install: 'x' } } }),
  node('node_modules/unflagged', { package: { hasInstallScript: false } }),
  node('node_modules/ln', { isLink: true, package: { hasInstallScript: true } }),
  node('packages/ws', { isWorkspace: true, package: { hasInstallScript: true } }),
]);
assert.deepEqual(postResolveTreeFacts(installScripts, { linked: true }), {
  manifestIntegrity: {},
  inert: [],
  flaggedInstallScript: ['node_modules/locked', 'node_modules/both'],
});
assert.deepEqual(postResolveTreeFacts(installScripts), { inert: [] });

// `bin-links` normalizes the `bin` of each package reify links: the added and changed ones that
// aren't links or top nodes.
const normalize = (pkg) => {
  pkg.bin = Object.fromEntries(Object.entries(pkg.bin).map(([k, v]) => [k, v.replace(/^\.\//, '')]));
  return pkg;
};
const linkedBins = makeTree([
  node('node_modules/added', { package: { bin: { a: './a.js' } } }),
  node('node_modules/changed', { package: { bin: { c: './c.js' } } }),
  node('node_modules/kept', { package: { bin: { k: './k.js' } } }),
  node('node_modules/ln', { isLink: true, package: { bin: { l: './l.js' } } }),
  node('node_modules/top', { isTop: true, package: { bin: { t: './t.js' } } }),
  node('node_modules/none', { package: {} }),
]);
const binsDiff = {
  diff: {
    added: ['node_modules/added', 'node_modules/ln', 'node_modules/top', 'node_modules/none', 'node_modules/gone'],
    changed: ['node_modules/changed'],
  },
};
// It reports whether a `bin` changed: the lockfile records them, so its text from before goes stale.
assert.equal(postResolveNormalizeBins(binsDiff, linkedBins, normalize), true);
const binOf = (loc) => linkedBins.inventory.get(loc).package.bin;
assert.deepEqual(binOf('node_modules/added'), { a: 'a.js' });
assert.deepEqual(binOf('node_modules/changed'), { c: 'c.js' });
assert.deepEqual(binOf('node_modules/kept'), { k: './k.js' });
assert.deepEqual(binOf('node_modules/ln'), { l: './l.js' });
assert.deepEqual(binOf('node_modules/top'), { t: './t.js' });
assert.equal(binOf('node_modules/none'), undefined);
assert.equal(postResolveNormalizeBins(binsDiff, linkedBins, normalize), false, 'already normal');

// A declined post-resolve run hands its quick audit to reify's next `AuditReport.load` of the same
// tree, once, instead of auditing again.
let loads = 0;
const AuditReport = { load: () => { loads++; return Promise.resolve('fresh'); } };
const original = AuditReport.load;
const pending = Promise.resolve('pending');
handOffQuickAudit(AuditReport, resolved, pending);
assert.notEqual(AuditReport.load(clean, {}), pending, 'another tree audits as before');
assert.notEqual(AuditReport.load(resolved, { filterSet: new Set() }), pending, 'a filtered audit');
assert.equal(loads, 2);
assert.equal(AuditReport.load(resolved, {}), pending);
assert.equal(loads, 2, 'no second request');
assert.equal(AuditReport.load, original, 'restored after the hand-off');
"#;

    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("hook/hook.cjs");
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(&hook)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "post-resolve helper test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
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
for (let i = 0; i < 20000; i++) {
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
        String::from_utf8_lossy(&out.stderr),
    );
}

/// The post-resolve run asks before it first changes `node_modules`, and the hook's timeout may
/// fire while that notice still waits unread on the pipe. The timeout then refuses the grant, so
/// the notice read afterwards can't grant it. A notice read first grants and clears the timer, so
/// the timeout can't end the run between its swaps. Withdrawing (as an oversized answer does)
/// refuses a run not yet granted, and leaves a granted one alone.
#[test]
fn hook_post_resolve_grant_never_races_the_timeout() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { postResolveGrant } = require(process.argv[1]);

// Timers the test fires by hand.
const fake = () => {
  const pending = new Map();
  let next = 0;
  return {
    setTimeout(fn) {
      next += 1;
      pending.set(next, fn);
      return next;
    },
    clearTimeout(id) {
      pending.delete(id);
    },
    fire() {
      for (const [id, fn] of [...pending]) {
        pending.delete(id);
        fn();
      }
    },
    get size() {
      return pending.size;
    },
  };
};
const open = () => {
  const timers = fake();
  const log = [];
  const gate = postResolveGrant({
    timeout: 1000,
    grant: () => log.push('grant'),
    refuse: () => log.push('refuse'),
    timers,
  });
  return { timers, log, gate };
};

// The timeout fires first, with the notice still unread: refused, and the notice can't grant.
{
  const { timers, log, gate } = open();
  timers.fire();
  assert.deepEqual(log, ['refuse']);
  assert.equal(gate.timedOut, true);
  assert.equal(gate.ask(), false);
  assert.equal(gate.granted, false);
  assert.deepEqual(log, ['refuse']);
}

// The notice comes first: granted once, the timer cleared, and nothing can refuse it after.
{
  const { timers, log, gate } = open();
  assert.equal(gate.ask(), true);
  assert.equal(timers.size, 0, 'the grant clears the timer');
  timers.fire();
  assert.equal(gate.ask(), true);
  assert.equal(gate.withdraw(), false);
  assert.deepEqual(log, ['grant']);
  assert.equal(gate.timedOut, false);
}

// Withdrawn before it asks: never granted, and the timeout refuses nothing more.
{
  const { timers, log, gate } = open();
  assert.equal(gate.withdraw(), true);
  assert.equal(timers.size, 0);
  assert.equal(gate.ask(), false);
  assert.deepEqual(log, []);
}
"#;

    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("hook/hook.cjs");
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args(["-e", SCRIPT])
        .arg(&hook)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "post-resolve grant test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// The linked `loadActual` skip reads the Hidden Lockfile only to prove npm's loader would not
/// throw on it: a link to a missing target (`EMISSINGTARGET`), a link to a link, an unsupported
/// `lockfileVersion` (`ELOCKFILEVERSION`), and any key or value shape npm 10.9 to 12.2 never
/// write (such as an object `resolved`, which `Shrinkwrap.add` can't turn into a string) must fall
/// back to npm's `loadActual()`, while every shape npm writes must still skip it. With an active
/// npm, every case also runs npm's real `loadActual()` on a fresh copy of the file, which must not
/// throw for any file the hook accepts.
#[test]
fn hook_hidden_lockfile_check_falls_back_where_npm_loader_throws() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { hiddenLockfileLoadsCleanly, readHiddenLockfile } = require(process.argv[1]);
const npmDir = process.argv[2];

const root = '/tmp/proj';
const check = (data) => hiddenLockfileLoadsCleanly(JSON.stringify(data), root, path.posix);
// A hoisted layout with one linked package, so every npm from 10.9 on reads it when fresh.
const T = 'vendor/a';
const base = () => ({
  name: 'proj',
  lockfileVersion: 3,
  requires: true,
  packages: {
    [T]: { name: 'a', version: '1.0.0', dependencies: { b: '^1.0.0' } },
    'node_modules/b': { version: '1.0.0' },
    'node_modules/a': { resolved: T, link: true },
  },
});
const withPackages = (extra) => {
  const data = base();
  Object.assign(data.packages, extra);
  return data;
};
const withEntry = (fields) => {
  const data = base();
  Object.assign(data.packages[T], fields);
  return data;
};
// A linked-strategy store package and its `.store/<key>` container entry.
const S = 'node_modules/.store/c@1.0.0-x/node_modules/c';
const withStore = (fields) => withPackages({
  'node_modules/.store/c@1.0.0-x': {},
  [S]: { version: '1.0.0', resolved: 'https://registry.npmjs.org/c/-/c-1.0.0.tgz', integrity: 'sha512-AAAA', ...fields },
  'node_modules/c': { resolved: S, link: true },
});
const withRoot = (fields) => withPackages({ '': { name: 'proj', version: '1.0.0', ...fields } });
// An object npm can't turn into a string: `Cannot convert object to primitive value`.
const TRAP = { toString: 1, valueOf: 1 };

// [name, Hidden Lockfile, whether the hook may skip reading it]
const cases = [
  ['valid linked lockfile', base(), true],
  ['lockfileVersion 2', { ...base(), lockfileVersion: 2 }, true],
  ['link to the root', withPackages({ 'node_modules/r': { resolved: '', link: true } }), true],
  ['acceptDependencies string', withEntry({ acceptDependencies: { b: '^1' } }), true],
  ['linked store package', withStore({}), true],
  ['rich registry entry', withStore({
    license: 'MIT', deprecated: 'use d', hasInstallScript: true, hasShrinkwrap: true,
    dev: true, optional: true, peer: true, devOptional: true, inBundle: true, extraneous: true,
    engines: { node: '>=18', npm: '>=9' }, os: ['darwin', 'linux'], cpu: ['arm64'], libc: ['glibc'],
    bin: { c: 'bin/c.js' }, funding: { type: 'github', url: 'https://github.com/sponsors/c' },
    dependencies: { b: '^1.0.0' }, optionalDependencies: { d: '^1.0.0' },
    peerDependencies: { e: '^1.0.0' }, peerDependenciesMeta: { e: { optional: true } },
    bundleDependencies: ['b'], acceptDependencies: { b: '^1' },
  }), true],
  ['funding string', withStore({ funding: 'https://example.com/fund' }), true],
  ['funding list', withStore({ funding: ['https://example.com/fund', { type: 'opencollective', url: 'https://opencollective.com/c', active: true }] }), true],
  ['peerDependenciesMeta with npm-preserved extra fields', withStore({
    peerDependencies: { peer: '^1.0.0' },
    peerDependenciesMeta: { peer: { optional: true, reason: 'Only used by the adapter', details: { minVersion: 2 } } },
  }), true],
  ['legacy engines and os', withStore({ engines: ['node >= 0.8'], os: 'darwin' }), true],
  ['license object without type', withStore({ license: { url: 'https://example.com/license' } }), true],
  ['workspace entry', withEntry({ workspaces: ['packages/*'], devDependencies: { b: '^1.0.0' } }), true],
  ['npm 12 patch and extension records', withStore({
    patched: { path: 'patches/c.patch', integrity: 'sha512-BBBB' },
    packageExtensionsApplied: { selector: 'c@1', dependencies: ['b'], peerDependenciesMeta: ['e'] },
    npmExtensionApplied: { extensionPoint: 'transformManifest', optionalDependencies: ['d'] },
  }), true],
  ['root entry', withRoot({ workspaces: { packages: ['vendor/*'], extra: 'kept' }, dependencies: { a: '^1.0.0' }, packageExtensionsHash: 'sha512-CCCC', npmExtensionHash: 'sha512-DDDD' }), true],
  ['link with dependency flags', withPackages({ 'node_modules/a': { resolved: T, link: true, dev: true, optional: false } }), true],
  ['top level without name', (({ name, ...rest }) => ({ ...rest, version: '1.0.0' }))(base()), true],
  // Pullfrog's case: without an `integrity`, `Shrinkwrap.add` matches the entry's `resolved`
  // against `/^file:/` and throws.
  ['object resolved on a store entry', withStore({ resolved: TRAP, integrity: undefined }), false],
  ['object resolved with integrity', withStore({ resolved: TRAP }), false],
  ['object resolved on a hoisted entry', withEntry({ resolved: TRAP }), false],
  ['object integrity', withStore({ integrity: TRAP }), false],
  ['object version', withStore({ version: TRAP }), false],
  ['object license', withStore({ license: TRAP }), false],
  ['object deprecated', withStore({ deprecated: TRAP }), false],
  ['object engines', withStore({ engines: TRAP }), false],
  ['numeric engine range', withStore({ engines: { node: 18 } }), false],
  ['object funding', withStore({ funding: TRAP }), false],
  ['object in funding list', withStore({ funding: ['https://example.com/fund', TRAP] }), false],
  ['object bin', withStore({ bin: TRAP }), false],
  ['numeric bin path', withStore({ bin: { c: 5 } }), false],
  ['object os', withStore({ os: TRAP }), false],
  ['numeric os item', withStore({ os: [5] }), false],
  ['object cpu', withStore({ cpu: TRAP }), false],
  ['boolean bundleDependencies', withStore({ bundleDependencies: true }), false],
  ['object peerDependenciesMeta entry', withStore({ peerDependencies: { e: '^1.0.0' }, peerDependenciesMeta: { e: TRAP } }), false],
  ['null peerDependenciesMeta entry', withStore({ peerDependencies: { e: '^1.0.0' }, peerDependenciesMeta: { e: null } }), false],
  ['non-boolean peerDependenciesMeta optional', withStore({ peerDependencies: { e: '^1.0.0' }, peerDependenciesMeta: { e: { optional: 'yes' } } }), false],
  ['trap inside peerDependenciesMeta extra field', withStore({ peerDependencies: { e: '^1.0.0' }, peerDependenciesMeta: { e: { optional: true, reason: TRAP } } }), false],
  ['object workspaces', withEntry({ workspaces: TRAP }), false],
  ['workspaces without packages', withRoot({ workspaces: { nohoist: ['**'] } }), false],
  ['string hasInstallScript', withStore({ hasInstallScript: 'yes' }), false],
  ['object patched', withStore({ patched: TRAP }), false],
  ['object extension selector', withStore({ packageExtensionsApplied: { selector: TRAP } }), false],
  ['extension hash off the root', withStore({ packageExtensionsHash: 'sha512-CCCC' }), false],
  ['unknown entry field', withStore({ foo: 'x' }), false],
  ['bundledDependencies spelling', withStore({ bundledDependencies: ['b'] }), false],
  ['object root name', withRoot({ name: TRAP }), false],
  ['object root workspaces', withRoot({ workspaces: TRAP }), false],
  ['link root entry', withPackages({ '': { resolved: T, link: true } }), false],
  ['link with an object field', withPackages({ 'node_modules/a': { resolved: T, link: true, extra: TRAP } }), false],
  ['link with a name', withPackages({ 'node_modules/a': { resolved: T, link: true, name: 'a' } }), false],
  ['link with an object flag', withPackages({ 'node_modules/a': { resolved: T, link: true, dev: TRAP } }), false],
  ['link set to 1', withPackages({ 'node_modules/a': { resolved: T, link: 1 } }), false],
  ['object top-level name', { ...base(), name: TRAP }, false],
  ['numeric top-level version', { ...base(), version: 1 }, false],
  ['string requires', { ...base(), requires: 'true' }, false],
  ['top-level dependencies', { ...base(), dependencies: {} }, false],
  ['unknown top-level field', { ...base(), resolved: 'x' }, false],
  ['missing link target', withPackages({ 'node_modules/z': { resolved: 'vendor/z', link: true } }), false],
  ['missing linked store target', withPackages({ 'node_modules/z': { resolved: 'node_modules/.store/z@1.0.0-x/node_modules/z', link: true } }), false],
  ['link to itself', withPackages({ 'node_modules/s': { resolved: 'node_modules/s', link: true } }), false],
  ['link to an earlier link', withPackages({ 'node_modules/c': { resolved: 'node_modules/a', link: true } }), false],
  ['link to a later link', { ...base(), packages: { 'node_modules/c': { resolved: 'node_modules/a', link: true }, ...base().packages } }, false],
  ['link outside the root', withPackages({ 'node_modules/o': { resolved: '..', link: true } }), false],
  ['link target named __proto__', withPackages({ 'node_modules/p': { resolved: '__proto__', link: true } }), false],
  ['link without resolved', withPackages({ 'node_modules/a': { link: true } }), false],
  ['link with numeric resolved', withPackages({ 'node_modules/a': { resolved: 5, link: true } }), false],
  ['lockfileVersion 1', { ...base(), lockfileVersion: 1 }, false],
  ['lockfileVersion 4', { ...base(), lockfileVersion: 4 }, false],
  ['lockfileVersion 5', { ...base(), lockfileVersion: 5 }, false],
  ['lockfileVersion "5"', { ...base(), lockfileVersion: '5' }, false],
  ['lockfileVersion 5 without packages', { lockfileVersion: 5 }, false],
  ['no lockfileVersion', (({ lockfileVersion, ...rest }) => rest)(base()), false],
  ['no packages', { lockfileVersion: 3 }, false],
  ['null packages', { lockfileVersion: 3, packages: null }, false],
  ['array packages', { lockfileVersion: 3, packages: [] }, false],
  ['null entry', withPackages({ 'node_modules/q': null }), false],
  ['numeric entry', withPackages({ 'node_modules/q': 5 }), false],
  ['string entry', withPackages({ 'node_modules/q': 'x' }), false],
  ['null root entry', withPackages({ '': null }), false],
  ['numeric dependency spec', withEntry({ dependencies: { b: 1 } }), false],
  ['null optional dependency spec', withEntry({ optionalDependencies: { b: null } }), false],
  ['object peer dependency spec', withEntry({ peerDependencies: { b: {} } }), false],
  ['numeric acceptDependencies', withEntry({ acceptDependencies: { b: 5 } }), false],
  ['dependency named constructor', withEntry({ dependencies: { constructor: '^1.0.0' } }), false],
  ['object name', withEntry({ name: { toString: 1, valueOf: 1 } }), false],
  ['numeric bin item', withEntry({ bin: [5] }), false],
  ['null document', null, false],
  ['array document', [], false],
];
for (const [name, data, expected] of cases) {
  assert.equal(check(data), expected, name);
}
// npm's reader: missing and empty files are ignored, unparsable text is left to npm.
assert.equal(hiddenLockfileLoadsCleanly('', root, path.posix), true, 'empty file');
assert.equal(hiddenLockfileLoadsCleanly('\ufeff' + JSON.stringify(base()), root, path.posix), true, 'BOM');
assert.equal(hiddenLockfileLoadsCleanly('{"packages":', root, path.posix), false, 'truncated JSON');
assert.equal(hiddenLockfileLoadsCleanly('<<<<<<< HEAD\n{}', root, path.posix), false, 'conflict markers');

// Link targets resolve as Arborist's `relpath(root, resolve(root, resolved))`, on POSIX and
// Windows, whether or not `resolved` is already canonical.
const relpath = (p, r, resolved) => p.relative(r, p.resolve(r, resolved)).replace(/\\/g, '/');
const A = 'node_modules/.store/a@1.0.0-x/node_modules/a';
const spellings = [
  [path.posix, '/tmp/proj', [
    A, `./${A}`, `${A}/`, `node_modules/x/../${A.slice('node_modules/'.length)}`,
    `/tmp/proj/${A}`, 'node_modules//.store/a@1.0.0-x/node_modules/a', 'node_modules\\.store\\a',
    '../proj/node_modules/a', 'node_modules/..', '.', 'a:b/c',
  ]],
  [path.win32, 'C:\\proj', [
    A, A.replace(/\//g, '\\'), `.\\${A}`, 'node_modules\\x\\..\\.store\\a@1.0.0-x\\node_modules\\a',
    `C:\\proj\\${A}`, 'C:\\other\\x', '..\\proj\\node_modules\\a', 'C:node_modules\\a', 'node_modules/..',
  ]],
];
for (const [p, r, resolveds] of spellings) {
  for (const resolved of resolveds) {
    const target = relpath(p, r, resolved);
    const linkTo = (location) => JSON.stringify({
      lockfileVersion: 3,
      packages: { [location]: { version: '1.0.0' }, 'node_modules/l': { resolved, link: true } },
    });
    if (target === '') {
      assert.equal(hiddenLockfileLoadsCleanly(linkTo('x'), r, p), true, `${resolved} is the root`);
      continue;
    }
    assert.equal(hiddenLockfileLoadsCleanly(linkTo(target), r, p), true, `${resolved} -> ${target}`);
    if (target !== resolved) {
      assert.equal(hiddenLockfileLoadsCleanly(linkTo(resolved), r, p), false, `${resolved} is not ${target}`);
    }
  }
}

(async () => {
  const tmp = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'hidden-lockfile-'));
  try {
    const project = path.join(tmp, 'read');
    fs.mkdirSync(path.join(project, 'node_modules'), { recursive: true });
    assert.equal(await readHiddenLockfile(fs, path, project), '', 'ENOENT');
    const hidden = path.join(project, 'node_modules', '.package-lock.json');
    fs.writeFileSync(hidden, '');
    assert.equal(await readHiddenLockfile(fs, path, project), '', 'empty file');
    fs.writeFileSync(hidden, '{"lockfileVersion":3}');
    assert.equal(await readHiddenLockfile(fs, path, project), '{"lockfileVersion":3}');
    fs.rmSync(hidden);
    fs.mkdirSync(hidden);
    assert.equal(await readHiddenLockfile(fs, path, project), null, 'EISDIR');

    if (!npmDir) {
      return;
    }
    // npm's real loader on each case, laid out so the Hidden Lockfile is fresh where it can be:
    // a directory per entry, a symlink per link, and a lockfile mtime after all of them.
    const Arborist = require(path.join(npmDir, 'node_modules/@npmcli/arborist'));
    const threw = new Set();
    const fresh = new Set();
    for (const [index, [name, data]] of cases.entries()) {
      const dir = path.join(tmp, String(index));
      fs.mkdirSync(path.join(dir, 'node_modules'), { recursive: true });
      fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify({ name: 'proj', version: '1.0.0', dependencies: { a: '^1.0.0' } }));
      const packages = data && typeof data.packages === 'object' && data.packages ? data.packages : {};
      const links = [];
      for (const [location, meta] of Object.entries(packages)) {
        if (!location || location.startsWith('..')) continue;
        if (meta && meta.link && typeof meta.resolved === 'string' && meta.resolved) {
          links.push([location, meta.resolved]);
        } else {
          fs.mkdirSync(path.join(dir, location), { recursive: true });
        }
      }
      for (const [location, resolved] of links) {
        const at = path.join(dir, location);
        fs.mkdirSync(path.dirname(at), { recursive: true });
        try {
          fs.symlinkSync(path.relative(path.dirname(at), path.resolve(dir, resolved)), at);
        } catch {}
      }
      const file = path.join(dir, 'node_modules', '.package-lock.json');
      const text = JSON.stringify(data);
      fs.writeFileSync(file, text);
      const later = new Date(Date.now() + 3600e3);
      fs.utimesSync(file, later, later);
      let error = null;
      try {
        const tree = await new Arborist({ path: dir }).loadActual();
        if (tree.meta && tree.meta.loadedFromDisk) {
          fresh.add(name);
        }
      } catch (err) {
        error = err;
        threw.add(name);
      }
      if (hiddenLockfileLoadsCleanly(text, dir, path)) {
        assert.equal(error, null, `${name}: npm threw ${error && (error.code || error.message)} on a lockfile the hook skips`);
      }
    }
    // Every npm from 10.9 on throws on these, so the fixtures are fresh and the check above ran.
    for (const name of ['valid linked lockfile', 'missing link target', 'link to an earlier link', 'numeric dependency spec', 'object resolved on a hoisted entry']) {
      assert.equal(threw.has(name), name !== 'valid linked lockfile', `npm loader on ${name}`);
    }
    // npm 11 and later also read the `.store` layout (npm 10.9 finds its Hidden Lockfile stale).
    if (fresh.has('linked store package')) {
      assert.ok(threw.has('object resolved on a store entry'), 'npm loader on object resolved on a store entry');
    }
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("hook/hook.cjs");
    let mut cmd = Command::new("node");
    cmd.env_remove("NODE_OPTIONS")
        .args(["-e", SCRIPT])
        .arg(&hook);
    if let Some((_node, npm_dir)) = common::detect_active_npm_runtime() {
        cmd.arg(npm_dir);
    }
    let out = cmd.output().expect("run node");
    assert!(
        out.status.success(),
        "Hidden Lockfile check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn real_npm_disjoint_nested_overrides_and_non_workspace_link_parity() {
    if !assert_npm_available() {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let scratch = tmp.path().join("scratch");
    let cache_dir = tmp.path().join("npm-cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    fs::write(scratch.join("empty.npmrc"), "").unwrap();
    fs::write(scratch.join("empty-global.npmrc"), "").unwrap();
    let hook_path = write_isolated_hook(&home);

    let (dep_a_tgz, dep_a_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep-a","version":"1.0.0","dependencies":{"sub-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'a';\n", 0o644),
    ]);
    let (dep_b_tgz, dep_b_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep-b","version":"1.0.0","dependencies":{"sub-pkg":"^2.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'b';\n", 0o644),
    ]);
    let (sub_1_tgz, sub_1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"sub-pkg","version":"1.2.0","dependencies":{"leaf-pkg":"^1.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);
    let (sub_2_tgz, sub_2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"sub-pkg","version":"2.3.0","dependencies":{"leaf-pkg":"^2.0.0"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 2;\n", 0o644),
    ]);
    let (leaf_1_tgz, leaf_1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"leaf-pkg","version":"1.1.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'leaf1';\n", 0o644),
    ]);
    let (leaf_2_tgz, leaf_2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"leaf-pkg","version":"2.2.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'leaf2';\n", 0o644),
    ]);

    for (int, bytes) in [
        (&dep_a_int, &dep_a_tgz),
        (&dep_b_int, &dep_b_tgz),
        (&sub_1_int, &sub_1_tgz),
        (&sub_2_int, &sub_2_tgz),
        (&leaf_1_int, &leaf_1_tgz),
        (&leaf_2_int, &leaf_2_tgz),
    ] {
        write_cacache_blob(&cache_dir, int, bytes);
    }

    let mut routes = BTreeMap::new();
    routes.insert("/dep-a/-/dep-a-1.0.0.tgz".to_owned(), dep_a_tgz);
    routes.insert("/dep-b/-/dep-b-1.0.0.tgz".to_owned(), dep_b_tgz);
    routes.insert("/sub-pkg/-/sub-pkg-1.2.0.tgz".to_owned(), sub_1_tgz);
    routes.insert("/sub-pkg/-/sub-pkg-2.3.0.tgz".to_owned(), sub_2_tgz);
    routes.insert("/leaf-pkg/-/leaf-pkg-1.1.0.tgz".to_owned(), leaf_1_tgz);
    routes.insert("/leaf-pkg/-/leaf-pkg-2.2.0.tgz".to_owned(), leaf_2_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let init_project = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/api")).unwrap();
        fs::create_dir_all(dir.join("vendor/code/bin")).unwrap();
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "root",
                "private": true,
                "workspaces": ["packages/*"],
                "dependencies": {
                    "dep-a": "^1.0.0",
                    "dep-b": "^1.0.0"
                },
                "overrides": {
                    "sub-pkg@1": { "leaf-pkg": "1.1.0" },
                    "sub-pkg@2": { "leaf-pkg": "2.2.0" }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("packages/api/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/api",
                "version": "1.0.0",
                "devDependencies": {
                    "@demo/code": "file:../../vendor/code"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("vendor/code/bin/cli.js"),
            "#!/usr/bin/env node\nconsole.log('ok');\n",
        )
        .unwrap();

        let lock = serde_json::json!({
            "name": "root",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "root",
                    "workspaces": ["packages/*"],
                    "dependencies": {
                        "dep-a": "^1.0.0",
                        "dep-b": "^1.0.0"
                    }
                },
                "node_modules/@demo/api": { "resolved": "packages/api", "link": true },
                "node_modules/@demo/code": { "resolved": "vendor/code", "link": true },
                "node_modules/dep-a": {
                    "version": "1.0.0",
                    "resolved": registry.url("/dep-a/-/dep-a-1.0.0.tgz"),
                    "integrity": dep_a_int.to_sri(),
                    "dependencies": { "sub-pkg": "^1.0.0" }
                },
                "node_modules/dep-a/node_modules/leaf-pkg": {
                    "version": "1.1.0",
                    "resolved": registry.url("/leaf-pkg/-/leaf-pkg-1.1.0.tgz"),
                    "integrity": leaf_1_int.to_sri()
                },
                "node_modules/dep-a/node_modules/sub-pkg": {
                    "version": "1.2.0",
                    "resolved": registry.url("/sub-pkg/-/sub-pkg-1.2.0.tgz"),
                    "integrity": sub_1_int.to_sri(),
                    "dependencies": { "leaf-pkg": "^1.0.0" }
                },
                "node_modules/dep-b": {
                    "version": "1.0.0",
                    "resolved": registry.url("/dep-b/-/dep-b-1.0.0.tgz"),
                    "integrity": dep_b_int.to_sri(),
                    "dependencies": { "sub-pkg": "^2.0.0" }
                },
                "node_modules/leaf-pkg": {
                    "version": "2.2.0",
                    "resolved": registry.url("/leaf-pkg/-/leaf-pkg-2.2.0.tgz"),
                    "integrity": leaf_2_int.to_sri()
                },
                "node_modules/sub-pkg": {
                    "version": "2.3.0",
                    "resolved": registry.url("/sub-pkg/-/sub-pkg-2.3.0.tgz"),
                    "integrity": sub_2_int.to_sri(),
                    "dependencies": { "leaf-pkg": "^2.0.0" }
                },
                "packages/api": {
                    "name": "@demo/api",
                    "version": "1.0.0",
                    "devDependencies": { "@demo/code": "file:../../vendor/code" }
                },
                "vendor/code": {
                    "name": "@demo/code",
                    "version": "0.1.0",
                    "dev": true,
                    "bin": { "vendor-cli": "bin/cli.js" }
                }
            }
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let vanilla_dir = tmp.path().join("vanilla");
    let hook_cold_dir = tmp.path().join("hook-cold");
    let hook_warm_dir = tmp.path().join("hook-warm");
    init_project(&vanilla_dir);
    init_project(&hook_cold_dir);
    init_project(&hook_warm_dir);

    let vanilla_ci = isolated_npm_cmd(&vanilla_dir, &scratch, &cache_dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    assert!(
        vanilla_ci.status.success(),
        "vanilla npm ci failed: {}",
        String::from_utf8_lossy(&vanilla_ci.stderr)
    );
    let vanilla_tree = snapshot_tree(&vanilla_dir.join("node_modules"));

    for (label, dir, expected_status) in [
        ("cold-store", &hook_cold_dir, "fast-path status=done"),
        ("warm-store", &hook_warm_dir, "fast-path status=done"),
    ] {
        let out = hooked_npm_cmd(dir, &scratch, &cache_dir, &store_dir, &hook_path, true)
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .env("npm_config_registry", registry.url(""))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{label} failed:\n{stderr}");
        assert!(
            stderr.contains(expected_status),
            "{label} expected `{expected_status}`, got:\n{stderr}"
        );
        let hook_tree = snapshot_tree(&dir.join("node_modules"));
        assert_trees_match_npm(&vanilla_tree, &hook_tree, true);
        #[cfg(unix)]
        {
            assert_eq!(
                fs::read_link(dir.join("node_modules/@demo/code")).unwrap(),
                std::path::PathBuf::from("../../vendor/code")
            );
            assert_eq!(
                fs::read_link(dir.join("node_modules/.bin/vendor-cli")).unwrap(),
                std::path::PathBuf::from("../@demo/code/bin/cli.js")
            );
        }

        let vanilla_ls = isolated_npm_cmd(&vanilla_dir, &scratch, &cache_dir)
            .args(["ls", "--all", "--json"])
            .output()
            .unwrap();
        let hook_ls = isolated_npm_cmd(dir, &scratch, &cache_dir)
            .args(["ls", "--all", "--json"])
            .output()
            .unwrap();
        assert_eq!(vanilla_ls.status.code(), hook_ls.status.code());
        let mut v_ls: serde_json::Value = serde_json::from_slice(&vanilla_ls.stdout).unwrap();
        let mut h_ls: serde_json::Value = serde_json::from_slice(&hook_ls.stdout).unwrap();
        // `npm ls --all --json` may include absolute project `path` at the root.
        v_ls.as_object_mut().unwrap().remove("path");
        h_ls.as_object_mut().unwrap().remove("path");
        assert_eq!(h_ls, v_ls, "{label} npm ls output differed");
    }

    // `npm install` over the installed tree takes Fast-Path `noop`.
    let noop_out = hooked_npm_cmd(
        &hook_warm_dir,
        &scratch,
        &cache_dir,
        &store_dir,
        &hook_path,
        true,
    )
    .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let noop_stderr = String::from_utf8_lossy(&noop_out.stderr);
    assert!(noop_out.status.success(), "noop failed:\n{noop_stderr}");
    assert!(
        noop_stderr.contains("fast-path status=noop"),
        "expected fast-path status=noop, got:\n{noop_stderr}"
    );

    // A non-workspace link target with an error falls back before touching `node_modules`
    // and matches vanilla npm's exit code and state.
    let v_miss_dir = tmp.path().join("vanilla-missing-link");
    let h_miss_dir = tmp.path().join("hook-missing-link");
    init_project(&v_miss_dir);
    init_project(&h_miss_dir);
    fs::remove_dir_all(v_miss_dir.join("vendor/code")).unwrap();
    fs::remove_dir_all(h_miss_dir.join("vendor/code")).unwrap();
    fs::create_dir_all(v_miss_dir.join("node_modules/sentinel")).unwrap();
    fs::create_dir_all(h_miss_dir.join("node_modules/sentinel")).unwrap();
    fs::write(v_miss_dir.join("node_modules/sentinel/ok.txt"), "keep").unwrap();
    fs::write(h_miss_dir.join("node_modules/sentinel/ok.txt"), "keep").unwrap();

    let v_miss = isolated_npm_cmd(&v_miss_dir, &scratch, &cache_dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_miss = hooked_npm_cmd(
        &h_miss_dir,
        &scratch,
        &cache_dir,
        &store_dir,
        &hook_path,
        true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_miss_err = String::from_utf8_lossy(&h_miss.stderr);
    assert_eq!(
        v_miss.status.code(),
        h_miss.status.code(),
        "exit code mismatch; vanilla:\n{}\nhook:\n{h_miss_err}",
        String::from_utf8_lossy(&v_miss.stderr)
    );
    assert!(
        h_miss_err.contains("fast-path status=fallback")
            && h_miss_err.contains("non-workspace link"),
        "expected non-workspace-link fallback, got:\n{h_miss_err}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&v_miss_dir.join("node_modules")),
        &snapshot_tree(&h_miss_dir.join("node_modules")),
        false,
    );

    // Dev-only link target flags (`dev: true` only on `vendor/code`) omit the symlink, `.bin`, and
    // Hidden Lockfile entries under `--omit=dev` identically to vanilla npm.
    let v_omit_dir = tmp.path().join("vanilla-omit-dev");
    let h_omit_dir = tmp.path().join("hook-omit-dev");
    init_project(&v_omit_dir);
    init_project(&h_omit_dir);
    let v_omit = isolated_npm_cmd(&v_omit_dir, &scratch, &cache_dir)
        .args([
            "ci",
            "--omit=dev",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_omit = hooked_npm_cmd(
        &h_omit_dir,
        &scratch,
        &cache_dir,
        &store_dir,
        &hook_path,
        true,
    )
    .args([
        "ci",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_omit_err = String::from_utf8_lossy(&h_omit.stderr);
    assert!(v_omit.status.success(), "vanilla omit=dev failed");
    assert!(
        h_omit.status.success(),
        "hook omit=dev failed:\n{h_omit_err}"
    );
    assert!(
        h_omit_err.contains("fast-path status=done"),
        "expected omit=dev fast-path status=done, got:\n{h_omit_err}"
    );
    assert!(!h_omit_dir.join("node_modules/@demo/code").exists());
    assert!(!h_omit_dir.join("node_modules/.bin/vendor-cli").exists());
    assert_trees_match_npm(
        &snapshot_tree(&v_omit_dir.join("node_modules")),
        &snapshot_tree(&h_omit_dir.join("node_modules")),
        true,
    );
    let v_hidden_omit =
        fs::read_to_string(v_omit_dir.join("node_modules/.package-lock.json")).unwrap();
    let h_hidden_omit =
        fs::read_to_string(h_omit_dir.join("node_modules/.package-lock.json")).unwrap();
    assert_eq!(
        h_hidden_omit, v_hidden_omit,
        "omit=dev hidden lockfile differed"
    );

    // npm reloads omitted link targets too: a new dependency on the dev-only target fails
    // `npm ci --omit=dev`, so the hook must fall back instead of skipping the omitted link.
    for d in [&v_omit_dir, &h_omit_dir] {
        fs::create_dir_all(d.join("vendor/extra")).unwrap();
        fs::write(
            d.join("vendor/extra/package.json"),
            r#"{"name":"extra-code","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            d.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "dependencies": { "extra-code": "file:../extra" },
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let omit_args = [
        "ci",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ];
    let v_omit_sync = isolated_npm_cmd(&v_omit_dir, &scratch, &cache_dir)
        .args(omit_args)
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_omit_sync = hooked_npm_cmd(
        &h_omit_dir,
        &scratch,
        &cache_dir,
        &store_dir,
        &hook_path,
        true,
    )
    .args(omit_args)
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_omit_sync_err = String::from_utf8_lossy(&h_omit_sync.stderr);
    assert!(
        !v_omit_sync.status.success(),
        "vanilla omit=dev ci with an out-of-sync dev link target should fail"
    );
    assert_eq!(
        v_omit_sync.status.code(),
        h_omit_sync.status.code(),
        "exit code mismatch; vanilla:\n{}\nhook:\n{h_omit_sync_err}",
        String::from_utf8_lossy(&v_omit_sync.stderr)
    );
    assert!(
        h_omit_sync_err.contains("fast-path status=fallback"),
        "expected fallback on out-of-sync omitted link target, got:\n{h_omit_sync_err}"
    );

    // Required target declaring an unsupported OS falls back and matches vanilla `EBADPLATFORM`.
    let v_os_dir = tmp.path().join("vanilla-bad-os");
    let h_os_dir = tmp.path().join("hook-bad-os");
    init_project(&v_os_dir);
    init_project(&h_os_dir);
    for d in [&v_os_dir, &h_os_dir] {
        // Make `@demo/code` a required dependency so `--ignore-scripts` still checks platform.
        fs::write(
            d.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "os": ["aix"],
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let v_os = isolated_npm_cmd(&v_os_dir, &scratch, &cache_dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_os = hooked_npm_cmd(
        &h_os_dir, &scratch, &cache_dir, &store_dir, &hook_path, true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_os_err = String::from_utf8_lossy(&h_os.stderr);
    assert!(!v_os.status.success(), "vanilla EBADPLATFORM should fail");
    assert_eq!(v_os.status.code(), h_os.status.code());
    assert!(
        h_os_err.contains("fast-path status=fallback") && h_os_err.contains("EBADPLATFORM"),
        "expected fallback + EBADPLATFORM, got:\n{h_os_err}"
    );

    // Editing `vendor/code/package.json` on disk to add a new required dependency forces fallback on
    // both `npm ci` (matching npm's sync error) and `npm install` (resolving the new edge).
    for d in [&v_os_dir, &h_os_dir] {
        fs::create_dir_all(d.join("vendor/extra")).unwrap();
        fs::write(
            d.join("vendor/extra/package.json"),
            r#"{"name":"extra-code","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            d.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "dependencies": { "extra-code": "file:../extra" },
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let v_sync_ci = isolated_npm_cmd(&v_os_dir, &scratch, &cache_dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_sync_ci = hooked_npm_cmd(
        &h_os_dir, &scratch, &cache_dir, &store_dir, &hook_path, true,
    )
    .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_sync_ci_err = String::from_utf8_lossy(&h_sync_ci.stderr);
    assert!(
        !v_sync_ci.status.success(),
        "vanilla modified target ci should fail"
    );
    assert_eq!(v_sync_ci.status.code(), h_sync_ci.status.code());
    assert!(
        h_sync_ci_err.contains("fast-path status=fallback"),
        "expected fallback on out-of-sync link target ci, got:\n{h_sync_ci_err}"
    );

    // On an already-installed tree, `npm install` also falls back before mutating `node_modules`
    // and resolves the newly added dependency identically to vanilla npm.
    for d in [&vanilla_dir, &hook_warm_dir] {
        fs::create_dir_all(d.join("vendor/extra")).unwrap();
        fs::write(
            d.join("vendor/extra/package.json"),
            r#"{"name":"extra-code","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            d.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "dependencies": { "extra-code": "file:../extra" },
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let v_sync_install = isolated_npm_cmd(&vanilla_dir, &scratch, &cache_dir)
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
    let h_sync_install = hooked_npm_cmd(
        &hook_warm_dir,
        &scratch,
        &cache_dir,
        &store_dir,
        &hook_path,
        true,
    )
    .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
    .env("npm_config_registry", registry.url(""))
    .output()
    .unwrap();
    let h_sync_install_err = String::from_utf8_lossy(&h_sync_install.stderr);
    assert!(
        v_sync_install.status.success(),
        "vanilla install with new dep failed: {}",
        String::from_utf8_lossy(&v_sync_install.stderr)
    );
    assert!(
        h_sync_install.status.success(),
        "hook install with new dep failed:\n{h_sync_install_err}"
    );
    assert!(
        h_sync_install_err.contains("fast-path status=fallback"),
        "expected fallback before npm install resolution, got:\n{h_sync_install_err}"
    );
    assert!(hook_warm_dir.join("node_modules/extra-code").exists());
    assert_trees_match_npm(
        &snapshot_tree(&vanilla_dir.join("node_modules")),
        &snapshot_tree(&hook_warm_dir.join("node_modules")),
        false,
    );

    // A metadata-only edit to the target (`license`, same version and dependencies) makes npm
    // write the new field into the Hidden Lockfile on `ci` and into both lockfiles on `install`.
    // The hook must leave both lockfiles, the tree and the exit code as npm does.
    let v_meta_dir = tmp.path().join("vanilla-meta");
    let h_meta_dir = tmp.path().join("hook-meta");
    for d in [&v_meta_dir, &h_meta_dir] {
        init_project(d);
        fs::write(
            d.join("vendor/code/package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "@demo/code",
                "version": "0.1.0",
                "license": "MIT",
                "bin": { "vendor-cli": "bin/cli.js" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    for command in ["ci", "install"] {
        let args = [command, "--ignore-scripts", "--no-audit", "--no-fund"];
        let v_meta = isolated_npm_cmd(&v_meta_dir, &scratch, &cache_dir)
            .args(args)
            .env("npm_config_registry", registry.url(""))
            .output()
            .unwrap();
        let h_meta = hooked_npm_cmd(
            &h_meta_dir,
            &scratch,
            &cache_dir,
            &store_dir,
            &hook_path,
            true,
        )
        .args(args)
        .env("npm_config_registry", registry.url(""))
        .output()
        .unwrap();
        let h_meta_err = String::from_utf8_lossy(&h_meta.stderr);
        assert!(
            v_meta.status.success(),
            "vanilla {command} with a license-only edit failed: {}",
            String::from_utf8_lossy(&v_meta.stderr)
        );
        assert_eq!(
            v_meta.status.code(),
            h_meta.status.code(),
            "{command} exit code mismatch:\n{h_meta_err}"
        );
        assert!(
            h_meta_err.contains("fast-path status=fallback"),
            "expected {command} to fall back on target metadata drift, got:\n{h_meta_err}"
        );
        for lockfile in ["package-lock.json", "node_modules/.package-lock.json"] {
            assert_eq!(
                fs::read_to_string(h_meta_dir.join(lockfile)).unwrap(),
                fs::read_to_string(v_meta_dir.join(lockfile)).unwrap(),
                "{command}: {lockfile} differed"
            );
        }
        assert_trees_match_npm(
            &snapshot_tree(&v_meta_dir.join("node_modules")),
            &snapshot_tree(&h_meta_dir.join("node_modules")),
            false,
        );
    }
    let hidden: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(v_meta_dir.join("node_modules/.package-lock.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        hidden["packages"]["vendor/code"]["license"], "MIT",
        "vanilla npm should record the edited license"
    );

    // `npm-package-arg` rejects a `link:` spec and a `npm:` alias of a directory. With either
    // spec on a root dependency, the hook must fall back so npm reports the error, without
    // creating `node_modules`.
    for (spec, npm_error) in [
        ("link:vendor/code", "EUNSUPPORTEDPROTOCOL"),
        (
            "npm:@demo/code@file:vendor/code",
            "aliases only work for registry deps",
        ),
    ] {
        let v_dir = tmp.path().join("vanilla-bad-spec");
        let h_dir = tmp.path().join("hook-bad-spec");
        for d in [&v_dir, &h_dir] {
            let _ = fs::remove_dir_all(d);
            init_project(d);
            let mut manifest: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(d.join("package.json")).unwrap()).unwrap();
            manifest["dependencies"]["@demo/code"] = serde_json::json!(spec);
            fs::write(
                d.join("package.json"),
                serde_json::to_string_pretty(&manifest).unwrap(),
            )
            .unwrap();
            let mut lock: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(d.join("package-lock.json")).unwrap())
                    .unwrap();
            lock["packages"][""]["dependencies"]["@demo/code"] = serde_json::json!(spec);
            lock["packages"]["vendor/code"]
                .as_object_mut()
                .unwrap()
                .remove("dev");
            fs::write(
                d.join("package-lock.json"),
                serde_json::to_string_pretty(&lock).unwrap(),
            )
            .unwrap();
        }
        let args = ["ci", "--ignore-scripts", "--no-audit", "--no-fund"];
        let v_out = isolated_npm_cmd(&v_dir, &scratch, &cache_dir)
            .args(args)
            .env("npm_config_registry", registry.url(""))
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(&h_dir, &scratch, &cache_dir, &store_dir, &hook_path, true)
            .args(args)
            .env("npm_config_registry", registry.url(""))
            .output()
            .unwrap();
        let v_err = String::from_utf8_lossy(&v_out.stderr);
        let h_err = String::from_utf8_lossy(&h_out.stderr);
        assert!(
            !v_out.status.success() && v_err.contains(npm_error),
            "vanilla npm should reject `{spec}` with `{npm_error}`:\n{v_err}"
        );
        assert_eq!(
            v_out.status.code(),
            h_out.status.code(),
            "`{spec}` exit code mismatch:\n{h_err}"
        );
        assert!(
            h_err.contains("fast-path status=fallback") && h_err.contains(npm_error),
            "expected `{spec}` to fall back with `{npm_error}`, got:\n{h_err}"
        );
        assert_eq!(
            h_dir.join("node_modules").exists(),
            v_dir.join("node_modules").exists(),
            "`{spec}`: node_modules presence differed"
        );
        assert!(
            !h_dir.join("node_modules").exists(),
            "`{spec}`: the hook created node_modules"
        );
    }
}

#[test]
fn real_npm_https_remote_tarball_parity_and_allow_remote() {
    if !assert_npm_available() {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let scratch = tmp.path().join("scratch");
    let cache_dir = tmp.path().join("npm-cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    fs::write(scratch.join("empty.npmrc"), "").unwrap();
    fs::write(scratch.join("empty-global.npmrc"), "").unwrap();
    let hook_path = write_isolated_hook(&home);

    let (remote_tgz, remote_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"remote-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'remote';\n", 0o644),
    ]);
    let (other_tgz, other_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"remote-pkg","version":"1.0.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'tampered';\n", 0o644),
    ]);
    let (mid_tgz, mid_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"mid-pkg","version":"1.0.0","dependencies":{"remote-pkg":"https://cdn.example.test/remote-pkg-1.0.0.tgz"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'mid';\n", 0o644),
    ]);

    let _ = other_int;

    let remote_url = "https://cdn.example.test/remote-pkg-1.0.0.tgz";
    let stub = tmp.path().join("remote-stub.cjs");
    fs::write(
        &stub,
        r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
let entry = '';
try { entry = fs.realpathSync(process.argv[1] || ''); } catch {}
if (entry.endsWith('/npm/bin/npm-cli.js') || entry.endsWith('/npm/lib/cli.js')) {
  const npmDir = path.dirname(path.dirname(entry));
  const pacoteMain = require.resolve('pacote', { paths: [npmDir] });
  const { RemoteFetcher } = require(pacoteMain);
  const key = Symbol.for('pacote.Fetcher._tarballFromResolved');
  const original = RemoteFetcher.prototype[key];
  RemoteFetcher.prototype[key] = function remoteStub() {
    const url = String(this.resolved);
    if (!url.startsWith('https://cdn.example.test/')) return original.call(this);
    const prev = this.resolved;
    this.resolved = url.includes('?v=2') && process.env.FAKE_REMOTE_V2_HTTP_URL
      ? process.env.FAKE_REMOTE_V2_HTTP_URL
      : process.env.FAKE_REMOTE_HTTP_URL;
    try {
      return original.call(this);
    } finally {
      this.resolved = prev;
    }
  };
}
"#,
    )
    .unwrap();

    let mut routes = BTreeMap::new();
    routes.insert("/cdn/remote-pkg-1.0.0.tgz".to_owned(), remote_tgz);
    routes.insert("/cdn/tampered-pkg.tgz".to_owned(), other_tgz);
    routes.insert("/mid-pkg/-/mid-pkg-1.0.0.tgz".to_owned(), mid_tgz);
    let registry = LocalTarballRegistry::start(routes);
    let ok_http_url = registry.url("/cdn/remote-pkg-1.0.0.tgz");
    let tampered_http_url = registry.url("/cdn/tampered-pkg.tgz");
    let missing_http_url = registry.url("/cdn/missing.tgz");

    let write_proj = |dir: &Path, integrity: Option<&str>, transitive: bool| {
        fs::create_dir_all(dir).unwrap();
        let pkg = if transitive {
            serde_json::json!({
                "name": "remote-app",
                "version": "1.0.0",
                "dependencies": { "mid-pkg": "1.0.0" }
            })
        } else {
            serde_json::json!({
                "name": "remote-app",
                "version": "1.0.0",
                "dependencies": { "remote-pkg": remote_url }
            })
        };
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&pkg).unwrap(),
        )
        .unwrap();
        let mut remote_entry = serde_json::json!({
            "version": "1.0.0",
            "resolved": remote_url
        });
        if let Some(int) = integrity {
            remote_entry["integrity"] = serde_json::json!(int);
        }
        let mut pkgs = serde_json::Map::new();
        pkgs.insert(
            String::new(),
            serde_json::json!({
                "name": "remote-app",
                "version": "1.0.0",
                "dependencies": pkg["dependencies"]
            }),
        );
        if transitive {
            pkgs.insert(
                "node_modules/mid-pkg".to_owned(),
                serde_json::json!({
                    "version": "1.0.0",
                    "resolved": registry.url("/mid-pkg/-/mid-pkg-1.0.0.tgz"),
                    "integrity": mid_int.to_sri(),
                    "dependencies": { "remote-pkg": remote_url }
                }),
            );
        }
        pkgs.insert("node_modules/remote-pkg".to_owned(), remote_entry);
        let lock = serde_json::json!({
            "name": "remote-app",
            "lockfileVersion": 3,
            "requires": true,
            "packages": pkgs
        });
        fs::write(
            dir.join("package-lock.json"),
            serde_json::to_string_pretty(&lock).unwrap(),
        )
        .unwrap();
    };

    let stub_opt = node_options_for_hook(&stub);
    let hooked_opt = format!("{} {stub_opt}", node_options_for_hook(&hook_path));

    // 1. Warm & cold Fast-Path under `allow-remote=root` (root dependency) and `allow-remote=all`.
    let v_dir = tmp.path().join("v-root");
    let h_cold_dir = tmp.path().join("h-cold-root");
    let h_warm_dir = tmp.path().join("h-warm-root");
    let remote_sri = remote_int.to_sri();
    write_proj(&v_dir, Some(&remote_sri), false);
    write_proj(&h_cold_dir, Some(&remote_sri), false);
    write_proj(&h_warm_dir, Some(&remote_sri), false);

    let v_out = isolated_npm_cmd(&v_dir, &scratch, &cache_dir)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "root")
        .env("NODE_OPTIONS", &stub_opt)
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .output()
        .unwrap();
    assert!(
        v_out.status.success(),
        "vanilla remote ci failed: {}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    let v_tree = snapshot_tree(&v_dir.join("node_modules"));

    // Cold cache (empty cache + empty store) takes prefetch -> done.
    let empty_cache = tmp.path().join("empty-cache");
    fs::create_dir_all(&empty_cache).unwrap();
    let h_prefetch = isolated_npm_cmd(&h_cold_dir, &scratch, &empty_cache)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "root")
        .env("NODE_OPTIONS", &hooked_opt)
        .env("NPM_REFLINK_DIR", &store_dir)
        .env("NPM_REFLINK_DEBUG", "1")
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .output()
        .unwrap();
    let h_prefetch_err = String::from_utf8_lossy(&h_prefetch.stderr);
    assert!(
        h_prefetch.status.success(),
        "hook prefetch remote ci failed:\n{h_prefetch_err}"
    );
    assert!(
        h_prefetch_err.contains("fast-path status=prefetch")
            && h_prefetch_err.contains("fast-path status=done"),
        "expected prefetch then done, got:\n{h_prefetch_err}"
    );
    assert_trees_match_npm(
        &v_tree,
        &snapshot_tree(&h_cold_dir.join("node_modules")),
        true,
    );

    // Warm store hits directly without touching the remote stub.
    let h_warm = isolated_npm_cmd(&h_warm_dir, &scratch, &empty_cache)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "root")
        .env("NODE_OPTIONS", &hooked_opt)
        .env("NPM_REFLINK_DIR", &store_dir)
        .env("NPM_REFLINK_DEBUG", "1")
        .env("FAKE_REMOTE_HTTP_URL", &missing_http_url)
        .output()
        .unwrap();
    let h_warm_err = String::from_utf8_lossy(&h_warm.stderr);
    assert!(h_warm.status.success(), "hook warm failed:\n{h_warm_err}");
    assert!(
        h_warm_err.contains("fast-path status=done"),
        "expected fast-path status=done, got:\n{h_warm_err}"
    );
    assert_trees_match_npm(
        &v_tree,
        &snapshot_tree(&h_warm_dir.join("node_modules")),
        true,
    );

    // 2. Tampered tarball bytes give npm's integrity error and never install unverified bytes.
    let v_tamper = tmp.path().join("v-tamper");
    let h_tamper = tmp.path().join("h-tamper");
    let tamper_store = tmp.path().join("tamper-store");
    let tamper_cache = tmp.path().join("tamper-cache");
    let h_tamper_cache = tmp.path().join("h-tamper-cache");
    fs::create_dir_all(&tamper_store).unwrap();
    fs::create_dir_all(&tamper_cache).unwrap();
    fs::create_dir_all(&h_tamper_cache).unwrap();
    write_proj(&v_tamper, Some(&remote_sri), false);
    write_proj(&h_tamper, Some(&remote_sri), false);
    let v_tamper_out = isolated_npm_cmd(&v_tamper, &scratch, &tamper_cache)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "all")
        .env("npm_config_fetch_retries", "0")
        .env("NODE_OPTIONS", &stub_opt)
        .env("FAKE_REMOTE_HTTP_URL", &tampered_http_url)
        .output()
        .unwrap();
    let h_tamper_out = isolated_npm_cmd(&h_tamper, &scratch, &h_tamper_cache)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "all")
        .env("npm_config_fetch_retries", "0")
        .env("NODE_OPTIONS", &hooked_opt)
        .env("NPM_REFLINK_DIR", &tamper_store)
        .env("NPM_REFLINK_DEBUG", "1")
        .env("FAKE_REMOTE_HTTP_URL", &tampered_http_url)
        .output()
        .unwrap();
    assert!(!v_tamper_out.status.success());
    assert_eq!(v_tamper_out.status.code(), h_tamper_out.status.code());
    assert!(
        String::from_utf8_lossy(&h_tamper_out.stderr).contains("EINTEGRITY"),
        "expected EINTEGRITY, got:\n{}",
        String::from_utf8_lossy(&h_tamper_out.stderr)
    );
    assert!(!h_tamper.join("node_modules/remote-pkg").exists());

    // 3. On npm 12+, `allow-remote=none` and transitive `allow-remote=root` fail identically.
    if npm_major_version().is_some_and(|m| m >= 12) {
        for (label, transitive, mode) in
            [("none", false, "none"), ("transitive-root", true, "root")]
        {
            let v_deny = tmp.path().join(format!("v-deny-{label}"));
            let h_deny = tmp.path().join(format!("h-deny-{label}"));
            write_proj(&v_deny, Some(&remote_sri), transitive);
            write_proj(&h_deny, Some(&remote_sri), transitive);
            let v_out = isolated_npm_cmd(&v_deny, &scratch, &cache_dir)
                .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
                .env("npm_config_allow_remote", mode)
                .env("npm_config_registry", registry.url(""))
                .env("NODE_OPTIONS", &stub_opt)
                .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
                .output()
                .unwrap();
            let h_out = isolated_npm_cmd(&h_deny, &scratch, &cache_dir)
                .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
                .env("npm_config_allow_remote", mode)
                .env("npm_config_registry", registry.url(""))
                .env("NODE_OPTIONS", &hooked_opt)
                .env("NPM_REFLINK_DIR", &store_dir)
                .env("NPM_REFLINK_DEBUG", "1")
                .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
                .output()
                .unwrap();
            assert!(!v_out.status.success(), "{label}: vanilla should fail");
            assert_eq!(
                v_out.status.code(),
                h_out.status.code(),
                "{label} exit code mismatch"
            );
            let h_err = String::from_utf8_lossy(&h_out.stderr);
            assert!(
                h_err.contains("EALLOWREMOTE"),
                "{label}: expected EALLOWREMOTE in:\n{h_err}"
            );
        }
    }

    // 4. Remote URL query string differences (`?v=2` vs `?v=1`) fall back cleanly rather than
    //    installing the cached `?v=1` tarball from the warm store.
    let q_dir = tmp.path().join("query-mismatch");
    let v_q_dir = tmp.path().join("vanilla-query-mismatch");
    for d in [&v_q_dir, &q_dir] {
        write_proj(d, Some(&remote_sri), false);
        fs::write(
            d.join("package.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "name": "remote-app",
                "version": "1.0.0",
                "dependencies": { "remote-pkg": "https://cdn.example.test/remote-pkg-1.0.0.tgz?v=2" }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let v_q = isolated_npm_cmd(&v_q_dir, &scratch, &cache_dir)
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "all")
        .env("NODE_OPTIONS", &stub_opt)
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .env("FAKE_REMOTE_V2_HTTP_URL", &tampered_http_url)
        .output()
        .unwrap();
    let h_q = isolated_npm_cmd(&q_dir, &scratch, &cache_dir)
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .env("npm_config_allow_remote", "all")
        .env("NODE_OPTIONS", &hooked_opt)
        .env("NPM_REFLINK_DIR", &store_dir)
        .env("NPM_REFLINK_DEBUG", "1")
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .env("FAKE_REMOTE_V2_HTTP_URL", &tampered_http_url)
        .output()
        .unwrap();
    let h_q_err = String::from_utf8_lossy(&h_q.stderr);
    assert!(
        v_q.status.success(),
        "vanilla query mismatch install failed: {}",
        String::from_utf8_lossy(&v_q.stderr)
    );
    assert_eq!(v_q.status.code(), h_q.status.code());
    assert!(
        h_q_err.contains("fast-path status=fallback"),
        "expected fallback on query mismatch, got:\n{h_q_err}"
    );
    assert_eq!(
        fs::read_to_string(q_dir.join("node_modules/remote-pkg/index.js")).unwrap(),
        "module.exports = 'tampered';\n",
        "must install v=2 artifact rather than warm v=1 artifact"
    );
    assert_trees_match_npm(
        &snapshot_tree(&v_q_dir.join("node_modules")),
        &snapshot_tree(&q_dir.join("node_modules")),
        false,
    );

    // 5. `npm-package-arg` rejects a `npm:` alias of a remote tarball, so with the tarball warm in
    //    the store the hook must still fall back and let npm fail without creating `node_modules`.
    let alias_spec = format!("npm:remote-pkg@{remote_url}");
    let v_alias = tmp.path().join("vanilla-remote-alias");
    let h_alias = tmp.path().join("hook-remote-alias");
    for d in [&v_alias, &h_alias] {
        write_proj(d, Some(&remote_sri), false);
        for file in ["package.json", "package-lock.json"] {
            let raw = fs::read_to_string(d.join(file)).unwrap();
            let replaced = raw.replace(
                &format!("\"remote-pkg\": \"{remote_url}\""),
                &format!("\"remote-pkg\": \"{alias_spec}\""),
            );
            assert_ne!(raw, replaced, "{file} should declare the alias");
            fs::write(d.join(file), replaced).unwrap();
        }
    }
    let alias_args = ["ci", "--ignore-scripts", "--no-audit", "--no-fund"];
    let v_alias_out = isolated_npm_cmd(&v_alias, &scratch, &cache_dir)
        .args(alias_args)
        .env("npm_config_allow_remote", "all")
        .env("NODE_OPTIONS", &stub_opt)
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .output()
        .unwrap();
    let h_alias_out = isolated_npm_cmd(&h_alias, &scratch, &cache_dir)
        .args(alias_args)
        .env("npm_config_allow_remote", "all")
        .env("NODE_OPTIONS", &hooked_opt)
        .env("NPM_REFLINK_DIR", &store_dir)
        .env("NPM_REFLINK_DEBUG", "1")
        .env("FAKE_REMOTE_HTTP_URL", &ok_http_url)
        .output()
        .unwrap();
    let v_alias_err = String::from_utf8_lossy(&v_alias_out.stderr);
    let h_alias_err = String::from_utf8_lossy(&h_alias_out.stderr);
    let alias_error = "aliases only work for registry deps";
    assert!(
        !v_alias_out.status.success() && v_alias_err.contains(alias_error),
        "vanilla npm should reject the remote alias:\n{v_alias_err}"
    );
    assert_eq!(
        v_alias_out.status.code(),
        h_alias_out.status.code(),
        "remote alias exit code mismatch:\n{h_alias_err}"
    );
    assert!(
        h_alias_err.contains("fast-path status=fallback") && h_alias_err.contains(alias_error),
        "expected the remote alias to fall back with npm's error, got:\n{h_alias_err}"
    );
    assert!(
        !v_alias.join("node_modules").exists() && !h_alias.join("node_modules").exists(),
        "a rejected remote alias must not create node_modules"
    );
}

/// `npm ci` links a workspace's bins from its lockfile entry, and only when its `package.json`
/// declares a `bin`, while the Hidden Lockfile writes the entry from `package.json`. The
/// workspaces change their `bin` after the lock: renamed as a string (`a`), removed (`b`), added
/// (`c`), renamed in a scoped workspace (`@org/d`), replaced by `directories.bin` (`e`), and
/// removed with its file (`i`). Only real npm shows which bins it links. Each `npm ci`, fresh and
/// over the tree, stays on the Fast-Path and matches plain npm's `.bin` links, bin file modes,
/// tree, both lockfiles and output. So do the `npm install` runs after them, each on the
/// Fast-Path: the first changes the links of `b` and `i`, whose lockfile bins are missing from
/// `.bin` (`diff.js` checks the path whether its target exists or not), and saves the lockfile
/// from `package.json`. The second changes the links whose new lockfile bins are missing, and the
/// third is a no-op.
#[test]
fn real_npm_ci_links_workspace_bins_from_the_lockfile() {
    if npm_major_version().is_none() {
        eprintln!("skipping: npm not available on PATH");
        return;
    }

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dep';\n", 0o644),
    ]);
    let dep_path = "/dep/-/dep-1.0.0.tgz";
    let reg = LocalTarballRegistry::start(BTreeMap::from([(dep_path.to_owned(), dep_tgz.clone())]));

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    fs::write(scratch.path().join("empty.npmrc"), "").unwrap();
    fs::write(scratch.path().join("empty-global.npmrc"), "").unwrap();

    // (folder, name, lockfile `bin`, `package.json` extra after the lock)
    let workspaces = [
        (
            "a",
            "workspace-a",
            Some(r#"{"wa":"cli.js"}"#),
            r#","bin":"./cli.js""#,
        ),
        ("b", "workspace-b", Some(r#"{"wb":"cli.js"}"#), ""),
        ("c", "workspace-c", None, r#","bin":{"wc":"cli.js"}"#),
        (
            "@org/d",
            "@org/d",
            Some(r#"{"d-old":"cli.js"}"#),
            r#","bin":{"d-new":"other.js"}"#,
        ),
        (
            "e",
            "workspace-e",
            Some(r#"{"we":"cli.js"}"#),
            r#","directories":{"bin":"bin"}"#,
        ),
        ("i", "workspace-i", Some(r#"{"wi":"cli.js"}"#), ""),
    ];
    let folders: Vec<String> = workspaces
        .iter()
        .map(|(folder, ..)| format!("packages/{folder}"))
        .collect();
    let root_json = serde_json::json!({
        "name": "bin-app",
        "version": "1.0.0",
        "workspaces": folders,
        "dependencies": { "dep": "1.0.0" }
    });
    let mut packages = serde_json::Map::new();
    packages.insert(String::new(), root_json.clone());
    packages.insert(
        "node_modules/dep".to_owned(),
        serde_json::json!({
            "version": "1.0.0",
            "resolved": reg.url(dep_path),
            "integrity": dep_int.to_sri(),
        }),
    );
    for (folder, name, lock_bin, _) in &workspaces {
        let loc = format!("packages/{folder}");
        packages.insert(
            format!("node_modules/{name}"),
            serde_json::json!({ "resolved": loc, "link": true }),
        );
        let mut entry = serde_json::json!({ "version": "1.0.0" });
        if name != folder {
            entry["name"] = serde_json::json!(name);
        }
        if let Some(bin) = lock_bin {
            entry["bin"] = serde_json::from_str(bin).unwrap();
        }
        packages.insert(loc, entry);
    }
    let lock = npm_lockfile_text(&serde_json::json!({
        "name": "bin-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": packages
    }));

    let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    for dir in [v_dir.path(), h_dir.path()] {
        fs::write(dir.join("package.json"), root_json.to_string()).unwrap();
        fs::write(dir.join("package-lock.json"), &lock).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        for (folder, name, _, extra) in &workspaces {
            let ws = dir.join("packages").join(folder);
            fs::create_dir_all(ws.join("bin")).unwrap();
            for file in ["cli.js", "other.js", "bin/tool.js"] {
                if (*folder, file) != ("i", "cli.js") {
                    fs::write(ws.join(file), "#!/usr/bin/env node\n").unwrap();
                }
            }
            fs::write(
                ws.join("package.json"),
                format!(r#"{{"name":"{name}","version":"1.0.0"{extra}}}"#),
            )
            .unwrap();
        }
    }

    let read = |dir: &Path, rel: &str| fs::read_to_string(dir.join(rel)).unwrap();
    // stdout without the time npm took (`changed 1 package in 22ms`).
    let summary = |out: &[u8]| {
        String::from_utf8_lossy(out)
            .lines()
            .map(|line| line.split(" in ").next().unwrap_or(line).to_owned())
            .collect::<Vec<_>>()
    };
    // Runs `args` with plain npm in `v_dir` and with the hook in `h_dir`, checks both end the same
    // way, and returns the hooked run's stderr.
    let compare = |args: &[&str]| {
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir.path(), scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            h_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(
            v_out.status.success(),
            "plain npm {args:?} failed: {}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        assert!(
            h_out.status.success(),
            "hooked npm {args:?} failed: {h_err}"
        );
        assert_eq!(
            summary(&h_out.stdout),
            summary(&v_out.stdout),
            "stdout differs after {args:?}"
        );
        for tree in ["node_modules", "packages"] {
            assert_trees_match_npm(
                &snapshot_tree(&v_dir.path().join(tree)),
                &snapshot_tree(&h_dir.path().join(tree)),
                true,
            );
        }
        for rel in ["package-lock.json", "node_modules/.package-lock.json"] {
            assert_eq!(
                read(h_dir.path(), rel),
                read(v_dir.path(), rel),
                "{rel} differs after {args:?}"
            );
        }
        h_err
    };
    let bins = |dir: &Path| -> BTreeMap<String, String> {
        fs::read_dir(dir.join("node_modules/.bin"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let target = fs::read_link(entry.path()).unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    target.to_string_lossy().replace('\\', "/"),
                )
            })
            .collect()
    };

    // 1. A fresh `npm ci`, then one over that tree.
    for step in ["fresh", "existing tree"] {
        let h_err = compare(&["ci"]);
        assert!(h_err.contains("fast-path status=done"), "{step}: {h_err}");
    }
    let expected: BTreeMap<String, String> = [
        ("wa", "../workspace-a/cli.js"),
        ("d-old", "../@org/d/cli.js"),
        ("we", "../workspace-e/cli.js"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(bins(v_dir.path()), expected);
    let hidden: serde_json::Value =
        serde_json::from_str(&read(v_dir.path(), "node_modules/.package-lock.json")).unwrap();
    assert_eq!(
        hidden["packages"]["packages/a"]["bin"],
        serde_json::json!({ "workspace-a": "cli.js" })
    );

    // 2. `npm install` changes the links of `b` and `i`, whose lockfile bins aren't in `.bin`,
    //    and saves the entries from `package.json`. The Fast-Path updates the tree in place.
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=done"), "install: {h_err}");
    assert_eq!(bins(v_dir.path()), expected);
    assert_ne!(read(v_dir.path(), "package-lock.json"), lock);

    // 3. The saved lockfile names the bins of each `package.json`, such as `wc`, and npm changes
    //    the links whose bins are missing from `.bin`, then links them.
    let h_err = compare(&["install"]);
    assert!(
        h_err.contains("fast-path status=done"),
        "second install: {h_err}"
    );
    assert!(bins(v_dir.path()).contains_key("wc"));

    // 4. Every lockfile bin is in `.bin` now: a no-op.
    let h_err = compare(&["install"]);
    assert!(
        h_err.contains("fast-path status=noop"),
        "third install: {h_err}"
    );

    // Steps 5 and 6 write their own symlink text, which Windows junctions don't keep.
    #[cfg(unix)]
    {
        // Replaces the workspace link `loc` with a symlink whose text is `text(dir)`, optionally
        // removes `.bin/<bin>`, and makes the Hidden Lockfile newer than the change, so npm
        // trusts it.
        let relink = |loc: &str, text: &dyn Fn(&Path) -> std::path::PathBuf, bin: Option<&str>| {
            for dir in [v_dir.path(), h_dir.path()] {
                let link = dir.join(loc);
                fs::remove_file(&link).unwrap();
                std::os::unix::fs::symlink(text(dir), &link).unwrap();
                if let Some(bin) = bin {
                    fs::remove_file(dir.join("node_modules/.bin").join(bin)).unwrap();
                }
                let hidden = fs::File::options()
                    .write(true)
                    .open(dir.join("node_modules/.package-lock.json"))
                    .unwrap();
                hidden
                    .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
                    .unwrap();
            }
        };
        let raw = |dir: &Path, loc: &str| fs::read_link(dir.join(loc)).unwrap();

        // 5. A link to the same folder through other text, with its bins in place: npm keeps it.
        relink(
            "node_modules/workspace-c",
            &|_| std::path::PathBuf::from("../packages/./c"),
            None,
        );
        let h_err = compare(&["install"]);
        assert!(
            h_err.contains("fast-path status=noop"),
            "install over a noncanonical link: {h_err}"
        );
        assert_eq!(
            raw(v_dir.path(), "node_modules/workspace-c"),
            Path::new("../packages/./c")
        );

        // 6. The same with a missing bin: npm changes the links and writes its relative path
        //    over an absolute one and over other text. The Fast-Path writes the same.
        relink(
            "node_modules/workspace-c",
            &|dir| fs::canonicalize(dir.join("packages/c")).unwrap(),
            Some("wc"),
        );
        relink(
            "node_modules/@org/d",
            &|_| std::path::PathBuf::from("../../packages/@org/./d/"),
            Some("d-new"),
        );
        let h_err = compare(&["install"]);
        assert!(
            h_err.contains("fast-path status=done"),
            "install over rewritten links: {h_err}"
        );
        for (loc, text) in [
            ("node_modules/workspace-c", "../packages/c"),
            ("node_modules/@org/d", "../../packages/@org/d"),
        ] {
            assert_eq!(raw(v_dir.path(), loc), Path::new(text), "{loc}");
            assert_eq!(raw(h_dir.path(), loc), Path::new(text), "{loc}");
        }
    }
}

/// npm writes the root and workspace lockfile entries from each `package.json` on disk, so a
/// `license`, `funding` or `engines` change with an unchanged dependency graph reaches the Hidden
/// Lockfile on `npm ci` and `npm install`, and `package-lock.json` on `npm install` only. Forms npm
/// normalizes to the lockfile's change nothing. Each step stays on the Fast-Path and matches plain
/// npm's tree and both lockfiles.
#[test]
fn real_npm_workspace_metadata_parity() {
    let Some(npm_major) = npm_major_version() else {
        eprintln!("skipping: npm not available on PATH");
        return;
    };

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dep';\n", 0o644),
    ]);
    let dep_path = "/dep/-/dep-1.0.0.tgz";
    let reg = LocalTarballRegistry::start(BTreeMap::from([(dep_path.to_owned(), dep_tgz.clone())]));

    let scratch = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    write_cacache_blob(cache.path(), &dep_int, &dep_tgz);
    fs::write(scratch.path().join("empty.npmrc"), "").unwrap();
    fs::write(scratch.path().join("empty-global.npmrc"), "").unwrap();

    let root = |extra: &str| {
        format!(
            r#"{{"name":"meta-app","version":"1.0.0"{extra},"workspaces":["packages/w"],"dependencies":{{"dep":"1.0.0"}}}}"#
        )
    };
    let ws = |extra: &str| format!(r#"{{"name":"w-pkg","version":"1.0.0"{extra}}}"#);
    let lock = npm_lockfile_text(&serde_json::json!({
        "name": "meta-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "meta-app",
                "version": "1.0.0",
                "workspaces": ["packages/w"],
                "dependencies": { "dep": "1.0.0" }
            },
            "node_modules/dep": {
                "version": "1.0.0",
                "resolved": reg.url(dep_path),
                "integrity": dep_int.to_sri(),
            },
            "node_modules/w-pkg": { "resolved": "packages/w", "link": true },
            "packages/w": {
                "name": "w-pkg",
                "version": "1.0.0",
                "license": "MIT",
                "funding": { "url": "https://f.example" }
            }
        }
    }));
    let (v_dir, h_dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let write = |root_json: &str, ws_json: &str| {
        for dir in [v_dir.path(), h_dir.path()] {
            fs::create_dir_all(dir.join("packages/w")).unwrap();
            fs::write(dir.join("package.json"), root_json).unwrap();
            fs::write(dir.join("packages/w/package.json"), ws_json).unwrap();
            fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        }
    };
    let read = |dir: &Path, rel: &str| fs::read_to_string(dir.join(rel)).unwrap();
    // Runs `args` with plain npm in `v_dir` and with the hook in `h_dir`, checks both end the same
    // way, and returns the hooked run's stderr.
    let compare = |args: &[&str]| {
        let mut full: Vec<&str> = args.to_vec();
        full.extend(["--no-audit", "--no-fund"]);
        let v_out = isolated_npm_cmd(v_dir.path(), scratch.path(), cache.path())
            .args(&full)
            .output()
            .unwrap();
        let h_out = hooked_npm_cmd(
            h_dir.path(),
            scratch.path(),
            cache.path(),
            store_dir.path(),
            &hook_path,
            true,
        )
        .args(&full)
        .output()
        .unwrap();
        let h_err = String::from_utf8_lossy(&h_out.stderr).into_owned();
        assert!(
            v_out.status.success(),
            "plain npm {args:?} failed: {}",
            String::from_utf8_lossy(&v_out.stderr)
        );
        assert!(
            h_out.status.success(),
            "hooked npm {args:?} failed: {h_err}"
        );
        assert_trees_match_npm(
            &snapshot_tree(&v_dir.path().join("node_modules")),
            &snapshot_tree(&h_dir.path().join("node_modules")),
            npm_major < 11,
        );
        for rel in ["package-lock.json", "node_modules/.package-lock.json"] {
            assert_eq!(
                read(h_dir.path(), rel),
                read(v_dir.path(), rel),
                "{rel} differs after {args:?}"
            );
        }
        h_err
    };
    let entry = |dir: &Path, rel: &str| -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&read(dir, rel)).unwrap()["packages"]
            ["packages/w"]
            .clone()
    };

    // 1. The committed state installs on the Fast-Path.
    write(
        &root(""),
        &ws(r#","license":"MIT","funding":{"url":"https://f.example"}"#),
    );
    for dir in [v_dir.path(), h_dir.path()] {
        fs::write(dir.join("package-lock.json"), &lock).unwrap();
    }
    let h_err = compare(&["ci"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");

    // 2. A changed `license`, a removed `funding`, new `engines` and a new root `license`: a
    //    no-op `npm install` writes them into both lockfiles.
    write(
        &root(r#","license":"MIT""#),
        &ws(r#","license":"ISC","engines":{"node":">=10"}"#),
    );
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    let written = serde_json::json!({
        "name": "w-pkg",
        "version": "1.0.0",
        "license": "ISC",
        "engines": { "node": ">=10" }
    });
    assert_eq!(entry(v_dir.path(), "package-lock.json"), written);
    assert_eq!(
        entry(v_dir.path(), "node_modules/.package-lock.json"),
        written
    );
    let saved = read(v_dir.path(), "package-lock.json");
    assert_ne!(saved, lock, "npm install should have saved the new entries");

    // 3. A `license` object with that `type` is the same entry: nothing changes.
    write(
        &root(r#","license":"MIT""#),
        &ws(r#","license":{"type":"ISC","url":"https://l.example"},"engines":{"node":">=10"}"#),
    );
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    assert_eq!(read(v_dir.path(), "package-lock.json"), saved);

    // The files step 5 expands, created before step 4's `npm ci` writes the Hidden Lockfile: a
    // new folder in the workspace later would make the workspace newer than the Hidden Lockfile,
    // which sends the no-op `npm install` to a full load (`assertNoNewer`).
    for dir in [v_dir.path(), h_dir.path()] {
        fs::create_dir_all(dir.join("packages/w/bin/sub")).unwrap();
        for file in ["tool.js", "sub/deep.js", "a:b", ".hidden"] {
            fs::write(
                dir.join("packages/w/bin").join(file),
                "#!/usr/bin/env node\n",
            )
            .unwrap();
        }
    }

    // 4. `npm ci` writes a changed workspace `funding` into the Hidden Lockfile only.
    write(
        &root(r#","license":"MIT""#),
        &ws(r#","license":"ISC","engines":{"node":">=10"},"funding":"https://g.example""#),
    );
    let h_err = compare(&["ci"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");
    assert_eq!(read(v_dir.path(), "package-lock.json"), saved);
    assert_eq!(
        entry(v_dir.path(), "node_modules/.package-lock.json")["funding"],
        serde_json::json!({ "url": "https://g.example" })
    );

    // 4b. With the `funding` edit reverted, `package.json` matches `package-lock.json` again, and
    //     a no-op `npm install` writes that entry over the one step 4 left in the Hidden Lockfile.
    write(
        &root(r#","license":"MIT""#),
        &ws(r#","license":"ISC","engines":{"node":">=10"}"#),
    );
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    assert_eq!(read(v_dir.path(), "package-lock.json"), saved);
    assert_eq!(
        entry(v_dir.path(), "node_modules/.package-lock.json"),
        written
    );

    // 4c. A `scripts` without install scripts is in neither lockfile: a no-op `npm install` stays
    //     on the Fast-Path.
    let ws_scripts =
        ws(r#","license":"ISC","engines":{"node":">=10"},"scripts":{"test":"node -v"}"#);
    write(&root(r#","license":"MIT""#), &ws_scripts);
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    assert_eq!(read(v_dir.path(), "package-lock.json"), saved);

    // 4d. npm drops a `scripts` it finds in the workspace's lockfile entry: `npm ci` from the
    //     Hidden Lockfile, and `npm install`, here with a changed root `license`, from both.
    let stray = saved.replacen(
        "\"packages/w\": {\n",
        "\"packages/w\": {\n      \"scripts\": {\n        \"test\": \"node -v\"\n      },\n",
        1,
    );
    assert_ne!(stray, saved);
    for dir in [v_dir.path(), h_dir.path()] {
        fs::write(dir.join("package-lock.json"), &stray).unwrap();
    }
    let h_err = compare(&["ci"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");
    assert_eq!(read(v_dir.path(), "package-lock.json"), stray);
    assert_eq!(
        entry(v_dir.path(), "node_modules/.package-lock.json"),
        written
    );
    write(&root(r#","license":"ISC""#), &ws_scripts);
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    assert_eq!(entry(v_dir.path(), "package-lock.json"), written);

    // 5. A `directories.bin` without `bin`, which npm 11.6.1 and later expand from the files on
    //    disk into both lockfiles (npm 10 writes no `bin`), on `npm install` and then `npm ci`.
    //    npm 11.6.1 and later write `a:b` as `bin/a/b` (`secureAndUnixifyPath`).
    let ws_bin = ws(r#","license":"ISC","directories":{"bin":"bin"}"#);
    write(&root(r#","license":"MIT""#), &ws_bin);
    let h_err = compare(&["install"]);
    assert!(h_err.contains("fast-path status=noop"), "{h_err}");
    let h_err = compare(&["ci"]);
    assert!(h_err.contains("fast-path status=done"), "{h_err}");
    if npm_major >= 12 {
        assert_eq!(
            entry(v_dir.path(), "package-lock.json")["bin"],
            serde_json::json!({
                "a:b": "bin/a/b",
                "deep.js": "bin/sub/deep.js",
                "sub": "bin/sub",
                "tool.js": "bin/tool.js"
            })
        );
    }
}
