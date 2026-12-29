use super::*;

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

    fs::write(&hook_path, "// npm-reflink-hook-version: 0.0.0-stale\n").unwrap();
    let hook_path3 = write_isolated_hook(home.path());
    assert_eq!(hook_path3, hook_path);
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), content);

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

    let node_e = Command::new("node")
        .args(["-e", "0"])
        .env("NODE_OPTIONS", &node_opts)
        .env("NPM_REFLINK_BIN", &sentinel)
        .output()
        .unwrap();
    assert!(node_e.status.success());
    assert!(!marker.exists(), "node -e 0 must not spawn npm-reflink");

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

    let npx_out = Command::new("npx")
        .arg("--version")
        .env("NODE_OPTIONS", &node_opts)
        .env("NPM_REFLINK_BIN", &sentinel)
        .output()
        .unwrap();
    assert!(npx_out.status.success());
    assert!(!marker.exists(), "npx must not spawn npm-reflink");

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

#[test]
fn hook_routes_rebuild_and_uninstall_without_intercepting_prefixed_installs() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { parseNpmCommand } = require(process.argv[1]);
const command = (argv) => {
  const parsed = parseNpmCommand(argv);
  return parsed && parsed.command;
};
for (const [argv, expected] of [
  [['rebuild'], 'rebuild'],
  [['rb', 'scripted-dep'], 'rebuild'],
  [['--prefix', 'app', 'rebuild'], 'rebuild'],
  [['--prefix=app', 'rebuild', 'scripted-dep'], 'rebuild'],
  [['-C', 'app', 'rb'], 'rebuild'],
  ...['uninstall', 'un', 'unlink', 'remove', 'rm', 'r'].map(name => [[name, 'dep'], 'uninstall']),
  [['--prefix', 'app', 'rm', 'dep'], 'uninstall'],
  [['rem', 'dep'], 'uninstall'],
  [['uninst', 'dep'], 'uninstall'],
  [['re', 'dep'], null],
  [['run', 'remove'], null],
  [['install', 'rm'], 'install'],
  [['--prefix', 'app', 'ci'], null],
  [['--prefix', 'app', 'install'], null],
  [['-C', 'app', 'update'], null],
  [['ci'], 'ci'],
]) {
  assert.equal(command(argv), expected, `case ${argv.join(' ')}`);
}
"#;
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "routing table failed: {}",
        stderr_str(&out)
    );
}

#[test]
fn uninstall_after_options_uses_npms_command_position() {
    run_with_npm_dir(
        r#"
const assert = require('node:assert/strict');
const [node, bundle, npmDir] = process.argv;
const { npmParsesUninstall } = require(bundle);
for (const [args, expected] of [
  [['-w', 'app', 'remove', 'dep'], true],
  [['--cache', 'cache', 'uninstall', 'dep'], true],
  [['--workspace=app', 'rm', 'dep'], true],
  [['--workspace', 'rm', 'run', 'test'], false],
  [['--json', 'ls', 'uninstall'], false],
]) {
  process.argv = [node, npmDir + '/bin/npm-cli.js', ...args];
  assert.equal(npmParsesUninstall(npmDir, args), expected, args.join(' '));
}
"#,
    );
}
