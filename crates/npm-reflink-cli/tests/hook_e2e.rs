#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use common::*;
use tempfile::TempDir;

/// Ensures `~/.npm-reflink/hook.cjs` is materialized via `npm-reflink hook path` inside an
/// isolated `HOME` directory and returns the hook path.
#[cfg(test)]
fn write_isolated_hook(home: &Path) -> PathBuf {
    let out = Command::new(bin_path())
        .args(["hook", "path"])
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "npm-reflink hook path failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let path = PathBuf::from(&printed);
    assert_eq!(path, home.join(".npm-reflink/hook.cjs"));
    assert!(path.is_file(), "hook file should exist at {printed}");
    path
}

/// Formats `NODE_OPTIONS` with `--require <hook>`, quoting the path if it contains whitespace.
fn node_options_for_hook(hook_path: &Path) -> String {
    let s = hook_path.to_string_lossy();
    if s.chars().any(char::is_whitespace) {
        format!("--require \"{s}\"")
    } else {
        format!("--require {s}")
    }
}

/// Builds an isolated `npm` command with `NODE_OPTIONS=--require <hook>`, isolated store, and
/// isolated cache/config.
fn hooked_npm_cmd(
    cwd: &Path,
    scratch: &Path,
    cache_dir: &Path,
    store_dir: &Path,
    hook_path: &Path,
    debug: bool,
) -> Command {
    let mut cmd = isolated_npm_cmd(cwd, scratch, cache_dir);
    cmd.env("NODE_OPTIONS", node_options_for_hook(hook_path))
        .env("NPM_REFLINK_DIR", store_dir);
    if debug {
        cmd.env("NPM_REFLINK_DEBUG", "1");
    }
    cmd
}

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
            serde_json::to_string_pretty(&lock).unwrap(),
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

fn assert_npm_available() -> bool {
    if npm_version().is_some() {
        return true;
    }
    assert!(
        !require_npm_parity(),
        "npm not found on PATH while NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
    );
    false
}

#[test]
fn hook_path_writes_reuses_and_rewrites_on_version_mismatch() {
    let home = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(home.path());

    let content = fs::read_to_string(&hook_path).unwrap();
    assert!(content.contains(env!("CARGO_PKG_VERSION")));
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

    // Older version header triggers atomic rewrite with no temp files left behind.
    fs::write(&hook_path, "// npm-reflink-hook-version: 0.0.0\n").unwrap();
    let hook_path3 = write_isolated_hook(home.path());
    assert_eq!(hook_path3, hook_path);
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), content);

    let dir_entries: Vec<_> = fs::read_dir(home.path().join(".npm-reflink"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(dir_entries, vec![std::ffi::OsString::from("hook.cjs")]);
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

#[cfg(unix)]
fn run_in_pty(cmd: &Command) -> Option<Output> {
    if Command::new("python3")
        .arg("--version")
        .output()
        .is_err_and(|_| true)
    {
        return None;
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program);
    argv.extend(args);

    let py_script = r#"
import errno, os, pty, select, sys

argv = sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.execvp(argv[0], argv)

chunks = []
while True:
    try:
        r, _, _ = select.select([fd], [], [], 0.2)
    except InterruptedError:
        continue
    if fd in r:
        try:
            data = os.read(fd, 4096)
        except OSError as e:
            if e.errno == errno.EIO:
                break
            raise
        if not data:
            break
        chunks.append(data)
    else:
        done_pid, status = os.waitpid(pid, os.WNOHANG)
        if done_pid == pid:
            while True:
                try:
                    data = os.read(fd, 4096)
                    if not data:
                        break
                    chunks.append(data)
                except OSError:
                    break
            os.close(fd)
            sys.stdout.buffer.write(b"".join(chunks))
            sys.stdout.buffer.flush()
            sys.exit(os.waitstatus_to_exitcode(status))

_, status = os.waitpid(pid, 0)
os.close(fd)
sys.stdout.buffer.write(b"".join(chunks))
sys.stdout.buffer.flush()
sys.exit(os.waitstatus_to_exitcode(status))
"#;

    let mut py = Command::new("python3");
    py.arg("-c").arg(py_script).args(&argv);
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
    py.output().ok()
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

    // 4. Interactive TTY adds ` (npm-reflink)` suffix, while `--quiet` / `--silent` /
    //    `--loglevel=silent` / `--json` omit it even on a TTY.
    #[cfg(unix)]
    {
        let tty_normal_cmd = {
            let mut c = hooked_npm_cmd(
                proj.path(),
                scratch.path(),
                cache.path(),
                store.path(),
                &hook_path,
                false,
            );
            c.args(["ci", "--no-audit", "--no-fund"]);
            c
        };
        if let Some(tty_out) = run_in_pty(&tty_normal_cmd) {
            assert!(tty_out.status.success());
            let text = String::from_utf8_lossy(&tty_out.stdout);
            assert!(
                text.contains("added 3 packages in ") && text.contains(" (npm-reflink)"),
                "expected TTY summary with (npm-reflink) suffix, got: {text:?}"
            );

            let tty_quiet_cmd = {
                let mut c = hooked_npm_cmd(
                    proj.path(),
                    scratch.path(),
                    cache.path(),
                    store.path(),
                    &hook_path,
                    false,
                );
                c.args(["ci", "--no-audit", "--no-fund", "--quiet"]);
                c
            };
            let tty_quiet = run_in_pty(&tty_quiet_cmd).unwrap();
            assert!(tty_quiet.status.success());
            let quiet_text = String::from_utf8_lossy(&tty_quiet.stdout);
            assert!(
                quiet_text.contains("added 3 packages in "),
                "expected summary on TTY --quiet, got: {quiet_text:?}"
            );
            assert!(
                !quiet_text.contains("(npm-reflink)"),
                "TTY --quiet must omit (npm-reflink) suffix, got: {quiet_text:?}"
            );

            for silent_flag in ["--silent", "--loglevel=silent"] {
                let tty_silent_cmd = {
                    let mut c = hooked_npm_cmd(
                        proj.path(),
                        scratch.path(),
                        cache.path(),
                        store.path(),
                        &hook_path,
                        false,
                    );
                    c.args(["ci", "--no-audit", "--no-fund", silent_flag]);
                    c
                };
                let tty_silent = run_in_pty(&tty_silent_cmd).unwrap();
                assert!(tty_silent.status.success());
                let silent_text = String::from_utf8_lossy(&tty_silent.stdout);
                assert_eq!(
                    silent_text.trim(),
                    "",
                    "TTY {silent_flag} must be silent, got: {silent_text:?}"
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
