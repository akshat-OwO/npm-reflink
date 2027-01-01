use super::*;

const MEET_JS: &str = r#"const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const [self, other] = process.argv.slice(2);
const dir = process.env.INIT_CWD || process.cwd();
fs.writeFileSync(path.join(dir, `.meet-${self}`), '');
let met = os.availableParallelism() > 2 ? 'alone' : 'serial';
const end = Date.now() + 15000;
while (met === 'alone' && Date.now() < end) {
  if (fs.existsSync(path.join(dir, `.meet-${other}`))) {
    met = 'met';
  } else {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);
  }
}
fs.writeFileSync('meet.txt', met);
"#;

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

    let meet = |name: &str, other: &str| {
        let manifest = serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "license": "MIT",
            "scripts": { "postinstall": format!("node meet.js {name} {other}") }
        });
        build_tgz(&[
            ("package.json", manifest.to_string().as_bytes(), 0o644),
            ("meet.js", MEET_JS.as_bytes(), 0o644),
        ])
    };
    let (good_tgz, good_int) = meet("good-dep", "pair-dep");
    let (pair_tgz, pair_int) = meet("pair-dep", "good-dep");
    let (opt_bad_tgz, opt_bad_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"@sc/optional-bad","version":"1.0.0","license":"MIT","bin":{"opt-tool":"cli.js"},"dependencies":{"optional-child":"^1.0.0"},"scripts":{"install":"node -e \"process.exit(1)\"","postinstall":"node -e \"require('node:fs').writeFileSync('should-not-run.txt','bad')\""}}"#,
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
    write_cacache_blob(cache.path(), &pair_int, &pair_tgz);
    write_cacache_blob(cache.path(), &opt_bad_int, &opt_bad_tgz);
    write_cacache_blob(cache.path(), &opt_child_int, &opt_child_tgz);
    write_cacache_blob(cache.path(), &req_bad_int, &req_bad_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/good-dep/-/good-dep-1.0.0.tgz".to_owned(), good_tgz);
    routes.insert("/pair-dep/-/pair-dep-1.0.0.tgz".to_owned(), pair_tgz);
    routes.insert(
        "/@sc/optional-bad/-/optional-bad-1.0.0.tgz".to_owned(),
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
        let package_json = npm_json_text(
            &serde_json::json!({
                "name": "opt-fail-fixture",
                "version": "1.0.0",
                "dependencies": { "good-dep": "^1.0.0", "pair-dep": "^1.0.0" },
                "optionalDependencies": { "@sc/optional-bad": "^1.0.0" },
                "allowScripts": { "good-dep": true, "pair-dep": true, "@sc/optional-bad": true }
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
                        "dependencies": { "good-dep": "^1.0.0", "pair-dep": "^1.0.0" },
                        "optionalDependencies": { "@sc/optional-bad": "^1.0.0" }
                    },
                    "node_modules/good-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/good-dep/-/good-dep-1.0.0.tgz"),
                        "integrity": good_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT",
                        "funding": { "url": "https://example.com/good" }
                    },
                    "node_modules/pair-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/pair-dep/-/pair-dep-1.0.0.tgz"),
                        "integrity": pair_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/@sc/optional-bad": {
                        "version": "1.0.0",
                        "resolved": reg.url("/@sc/optional-bad/-/optional-bad-1.0.0.tgz"),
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
                        "license": "MIT",
                        "funding": { "url": "https://example.com/child" }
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
            .args(["ci", "--no-audit", "--fund"])
            .output()
            .unwrap();
        assert!(
            v_out.status.success(),
            "vanilla optional failure should exit 0: {}",
            stderr_str(&v_out)
        );

        let h_out = hook_cmd(h_opt.path())
            .args(["ci", "--no-audit", "--fund"])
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
        let summary = |out: &std::process::Output| {
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let (counts, rest) = stdout.split_once(" in ").unwrap();
            let (_, after_time) = rest.split_once('\n').unwrap();
            format!("{counts}\n{after_time}")
        };
        assert_eq!(
            summary(&v_out),
            "\nadded 2 packages\n\n1 package is looking for funding\n  run `npm fund` for details\n",
            "npm counts the packages left after the optional failure"
        );
        assert_eq!(summary(&h_out), summary(&v_out));
        for name in ["good-dep", "pair-dep"] {
            let rel = format!("node_modules/{name}/meet.txt");
            let vanilla_meet = fs::read_to_string(v_opt.path().join(&rel)).unwrap();
            let hooked_meet = fs::read_to_string(h_opt.path().join(&rel)).unwrap();
            assert_ne!(
                vanilla_meet, "alone",
                "{name}: npm itself ran the pair apart"
            );
            assert_eq!(
                hooked_meet, vanilla_meet,
                "{name}: scripts of one phase must run concurrently, as npm runs them"
            );
        }
        assert!(!h_opt.path().join("node_modules/@sc/optional-bad").exists());
        assert!(v_opt.path().join("node_modules/@sc").is_dir());
        assert!(h_opt.path().join("node_modules/@sc").is_dir());
        assert!(!h_opt.path().join("node_modules/optional-child").exists());
        assert!(!h_opt.path().join("node_modules/.bin/opt-tool").exists());

        let v_tree = snapshot_tree(&v_opt.path().join("node_modules"));
        let h_tree = snapshot_tree(&h_opt.path().join("node_modules"));
        assert_trees_match_npm(&v_tree, &h_tree);
        let h_hidden =
            fs::read_to_string(h_opt.path().join("node_modules/.package-lock.json")).unwrap();
        assert!(h_hidden.starts_with(hidden_head), "{h_hidden:?}");
        assert_hidden_lockfiles_match_npm(
            &fs::read(v_opt.path().join("node_modules/.package-lock.json")).unwrap(),
            h_hidden.as_bytes(),
            "after the optional failure",
        );
    }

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
        "bin": { "gen-tool": "gen.js", "kept-tool": "kept.js" },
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
            b"const fs = require('node:fs');\nfs.writeFileSync('gen.js', \"#!/usr/bin/env node\\nconsole.log('gen')\\n\");\nfs.rmSync('kept.js');\nfs.writeFileSync('kept.js', '#!/usr/bin/env node\\n');\n",
            0o644,
        ),
        ("kept.js", b"#!/usr/bin/env node\n", 0o755),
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
                "bin": { "ws-tool": "ws.js", "ws-kept": "kept.js" },
                "scripts": { "prepare": "node make.js" }
            }),
        );
        fs::write(
            dir.join("packages/ws/make.js"),
            "const fs = require('node:fs');\nfs.writeFileSync('ws.js', \"#!/usr/bin/env node\\nconsole.log('ws')\\n\");\nfs.rmSync('kept.js');\nfs.writeFileSync('kept.js', '#!/usr/bin/env node\\n');\nfs.writeFileSync('../other/made.js', '#!/usr/bin/env node\\n');\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("packages/other")).unwrap();
        write_json_file(
            &dir.join("packages/other/package.json"),
            &serde_json::json!({ "name": "other", "version": "1.0.0", "bin": { "other-tool": "made.js" } }),
        );
        fs::write(dir.join("packages/ws/kept.js"), "#!/usr/bin/env node\n").unwrap();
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
                        "bin": { "gen-tool": "gen.js", "kept-tool": "kept.js" }
                    },
                    "node_modules/other": { "resolved": "packages/other", "link": true },
                    "node_modules/ws": { "resolved": "packages/ws", "link": true },
                    "packages/other": {
                        "name": "other",
                        "version": "1.0.0",
                        "bin": { "other-tool": "made.js" }
                    },
                    "packages/ws": {
                        "name": "ws",
                        "version": "1.0.0",
                        "bin": { "ws-tool": "ws.js", "ws-kept": "kept.js" }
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
    for bin in ["gen-tool", "kept-tool", "ws-tool", "ws-kept", "other-tool"] {
        let rel = format!("node_modules/.bin/{bin}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = |dir: &Path| fs::metadata(dir.join(&rel)).unwrap().permissions().mode();
            let executable = inherited_umask().exec_mode();
            assert_eq!(
                mode(v_proj.path()) & 0o777,
                executable,
                "{rel} with vanilla npm"
            );
            assert_eq!(mode(h_proj.path()), mode(v_proj.path()), "{rel}");
        }
        assert_eq!(
            fs::read_link(h_proj.path().join(&rel)).ok(),
            fs::read_link(v_proj.path().join(&rel)).ok(),
            "{rel} link differs from vanilla npm"
        );
    }
}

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
