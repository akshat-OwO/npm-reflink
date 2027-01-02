use super::*;

fn unreviewed_warning_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("npm warn install-scripts"))
        .collect()
}

#[cfg(unix)]
#[test]
fn gypfile_false_matches_npm_for_locked_unlocked_and_folders() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "gypfile_false_matches_npm_for_locked_unlocked_and_folders",
        )
    {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());
    let shell = scratch.path().join("record-shell.sh");
    write_executable_script(
        &shell,
        "#!/bin/sh\necho \"$npm_package_name:$npm_lifecycle_event:$2\" >> \"$INIT_CWD/scripts.log\"\n",
    );

    let (post_tgz, post_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"gyp-false-post","version":"1.0.0","license":"MIT","gypfile":false,"scripts":{"postinstall":"echo POST"}}"#,
            0o644,
        ),
        ("binding.gyp", b"{}\n", 0o644),
    ]);
    let (no_scripts_tgz, no_scripts_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"gyp-false-noscripts","version":"1.0.0","license":"MIT","gypfile":false}"#,
            0o644,
        ),
        ("binding.gyp", b"{}\n", 0o644),
    ]);
    let (registry_tgz, registry_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"gyp-false-registry","version":"1.0.0","license":"MIT","scripts":{"postinstall":"echo POST"}}"#,
            0o644,
        ),
        ("binding.gyp", b"{}\n", 0o644),
    ]);
    write_cacache_blob(cache.path(), &registry_int, &registry_tgz);
    write_cacache_blob(cache.path(), &post_int, &post_tgz);
    write_cacache_blob(cache.path(), &no_scripts_int, &no_scripts_tgz);

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        for (name, tgz, integrity, has_post) in [
            ("gyp-false-post", post_tgz, post_int, true),
            ("gyp-false-noscripts", no_scripts_tgz, no_scripts_int, false),
            ("gyp-false-registry", registry_tgz, registry_int, true),
        ] {
            let tgz_path = format!("/{name}/-/{name}-1.0.0.tgz");
            let mut ver = serde_json::json!({
                "name": name,
                "version": "1.0.0",
                "license": "MIT",
                "gypfile": false,
                "_id": format!("{name}@1.0.0"),
                "dist": {
                    "tarball": format!("{base}{tgz_path}"),
                    "integrity": integrity.to_sri(),
                },
            });
            if has_post {
                ver["scripts"] = serde_json::json!({"postinstall": "echo POST"});
                ver["hasInstallScript"] = serde_json::json!(true);
            }
            let pack = serde_json::json!({
                "name": name,
                "dist-tags": {"latest": "1.0.0"},
                "versions": {"1.0.0": ver},
            });
            routes.insert(format!("/{name}"), serde_json::to_vec(&pack).unwrap());
            routes.insert(tgz_path, tgz);
        }
        routes
    });

    let write_proj = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/ws")).unwrap();
        fs::create_dir_all(dir.join("file-gyp-false")).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\nscript-shell={}\n",
                reg.url(""),
                shell.display()
            ),
        )
        .unwrap();
        write_json_file(
            &dir.join("packages/ws/package.json"),
            &serde_json::json!({
                "name": "ws-gyp-false",
                "version": "1.0.0",
                "gypfile": false,
                "scripts": {"postinstall": "echo WS_POST"}
            }),
        );
        fs::write(dir.join("packages/ws/binding.gyp"), "{}\n").unwrap();
        write_json_file(
            &dir.join("file-gyp-false/package.json"),
            &serde_json::json!({
                "name": "file-gyp-false",
                "version": "1.0.0",
                "gypfile": false,
                "scripts": {"postinstall": "echo FILE_POST"}
            }),
        );
        fs::write(dir.join("file-gyp-false/binding.gyp"), "{}\n").unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "gypfile-false-fixture",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": {
                    "gyp-false-post": "1.0.0",
                    "gyp-false-noscripts": "1.0.0",
                    "gyp-false-registry": "1.0.0",
                    "file-gyp-false": "file:file-gyp-false"
                }
            }),
        );
    };

    let read_log = |dir: &Path| {
        let mut lines: Vec<String> = fs::read_to_string(dir.join("scripts.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };

    let policy = active_npm_has_script_policy();
    let allow_args: &[&str] = if policy {
        &["--dangerously-allow-all-scripts", "--no-audit", "--no-fund"]
    } else {
        &["--no-audit", "--no-fund"]
    };

    let vanilla = TempDir::new().unwrap();
    let hooked = TempDir::new().unwrap();
    write_proj(vanilla.path());
    write_proj(hooked.path());

    let v_nolock = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
        .arg("install")
        .args(allow_args)
        .output()
        .unwrap();
    let h_nolock = hooked_npm_cmd(
        hooked.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .arg("install")
    .args(allow_args)
    .output()
    .unwrap();
    assert!(v_nolock.status.success(), "{}", stderr_str(&v_nolock));
    assert!(h_nolock.status.success(), "{}", stderr_str(&h_nolock));
    assert_eq!(
        read_log(hooked.path()),
        read_log(vanilla.path()),
        "unlocked install scripts must match npm"
    );
    assert!(
        !read_log(vanilla.path())
            .iter()
            .any(|line| line.contains("node-gyp rebuild")),
        "unlocked install with packument gypfile:false must not run node-gyp rebuild: {:?}",
        read_log(vanilla.path())
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.path().join("node_modules")),
        &snapshot_tree(&hooked.path().join("node_modules")),
    );

    let [plain_unbuilt, fast_unbuilt] = [(); 2].map(|()| {
        let dir = TempDir::new().unwrap();
        write_proj(dir.path());
        write_json_file(
            &dir.path().join("package.json"),
            &serde_json::json!({
                "name": "unbuilt-fixture",
                "version": "1.0.0",
                "dependencies": { "gyp-false-noscripts": "1.0.0" }
            }),
        );
        dir
    });
    let v_unbuilt = isolated_npm_cmd(plain_unbuilt.path(), scratch.path(), cache.path())
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let h_unbuilt = hooked_npm_cmd(
        fast_unbuilt.path(),
        scratch.path(),
        cache.path(),
        store.path(),
        &hook_path,
        true,
    )
    .args(["install", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let h_stderr = stderr_str(&h_unbuilt);
    assert!(v_unbuilt.status.success(), "{}", stderr_str(&v_unbuilt));
    assert!(
        h_unbuilt.status.success() && h_stderr.contains("fast-path status=done"),
        "a package npm doesn't build must stay on the Fast-Path: {h_stderr}"
    );
    assert_eq!(read_log(plain_unbuilt.path()), Vec::<String>::new());
    assert_eq!(read_log(fast_unbuilt.path()), Vec::<String>::new());
    assert_eq!(
        unreviewed_warning_lines(&h_stderr),
        unreviewed_warning_lines(&stderr_str(&v_unbuilt)),
        "unlocked unreviewed warning"
    );

    for (label, native_env, use_shared_store) in
        [("ci-native", "1", true), ("ci-npm-runner", "0", false)]
    {
        let iter_store = TempDir::new().unwrap();
        let active_store = if use_shared_store {
            store.path()
        } else {
            iter_store.path()
        };
        for dir in [vanilla.path(), hooked.path()] {
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
            let _ = fs::remove_file(dir.join("scripts.log"));
        }
        let v_ci = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
            .arg("ci")
            .args(allow_args)
            .output()
            .unwrap();
        let h_ci = hooked_npm_cmd(
            hooked.path(),
            scratch.path(),
            cache.path(),
            active_store,
            &hook_path,
            true,
        )
        .env("NPM_REFLINK_NATIVE_SCRIPTS", native_env)
        .arg("ci")
        .args(allow_args)
        .output()
        .unwrap();
        let h_stderr = stderr_str(&h_ci);
        assert!(v_ci.status.success(), "{label}: {}", stderr_str(&v_ci));
        assert!(h_ci.status.success(), "{label}: {h_stderr}");
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=done"),
            "{label}: expected Fast-Path done: {h_stderr}"
        );
        let v_ran = read_log(vanilla.path());
        let h_ran = read_log(hooked.path());
        assert_eq!(h_ran, v_ran, "{label}: locked ci scripts must match npm");
        assert!(
            h_ran
                .iter()
                .any(|l| l == "gyp-false-post:install:node-gyp rebuild")
                && h_ran
                    .iter()
                    .any(|l| l == "gyp-false-noscripts:install:node-gyp rebuild")
                && h_ran
                    .iter()
                    .any(|l| l == "gyp-false-registry:install:node-gyp rebuild")
                && !h_ran.iter().any(|l| l.starts_with("ws-gyp-false:install:"))
                && !h_ran
                    .iter()
                    .any(|l| l.starts_with("file-gyp-false:install:")),
            "{label}: unexpected script set: {h_ran:?}"
        );
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.path().join("node_modules")),
            &snapshot_tree(&hooked.path().join("node_modules")),
        );
    }

    if policy {
        for dir in [vanilla.path(), hooked.path()] {
            fs::remove_dir_all(dir.join("node_modules")).unwrap();
            let _ = fs::remove_file(dir.join("scripts.log"));
        }
        let v_warn = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let h_warn = hooked_npm_cmd(
            hooked.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook_path,
            true,
        )
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let v_stderr = stderr_str(&v_warn);
        let h_stderr = stderr_str(&h_warn);
        assert!(v_warn.status.success(), "{v_stderr}");
        assert!(h_warn.status.success(), "{h_stderr}");
        assert!(
            h_stderr.contains("[npm-reflink] fast-path status=done"),
            "expected Fast-Path done: {h_stderr}"
        );
        assert_eq!(
            unreviewed_warning_lines(&h_stderr),
            unreviewed_warning_lines(&v_stderr),
            "unreviewed warning for locked gypfile:false must match npm"
        );
    }
}

#[test]
fn unreviewed_file_folders_match_npms_warning_order() {
    if !assert_npm_available()
        || !active_npm_has_script_policy()
        || skip_without_npm_lifecycle_api("unreviewed_file_folders_match_npms_warning_order")
    {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (dep_tgz, dep_int) = build_tgz(&[(
        "package.json",
        br#"{"name":"dep","version":"1.0.0","license":"MIT","scripts":{"postinstall":"echo dep"}}"#,
        0o644,
    )]);
    let (parent_tgz, parent_int) = build_tgz(&[(
        "package.json",
        br#"{"name":"a-parent","version":"1.0.0","license":"MIT","dependencies":{"nested-child":"2.0.0"}}"#,
        0o644,
    )]);
    let (nc1_tgz, nc1_int) = build_tgz(&[(
        "package.json",
        br#"{"name":"nested-child","version":"1.0.0","license":"MIT","scripts":{"postinstall":"echo nc1"}}"#,
        0o644,
    )]);
    let (nc2_tgz, nc2_int) = build_tgz(&[(
        "package.json",
        br#"{"name":"nested-child","version":"2.0.0","license":"MIT","scripts":{"postinstall":"echo nc2"}}"#,
        0o644,
    )]);
    for (int, tgz) in [
        (&dep_int, &dep_tgz),
        (&parent_int, &parent_tgz),
        (&nc1_int, &nc1_tgz),
        (&nc2_int, &nc2_tgz),
    ] {
        write_cacache_blob(cache.path(), int, tgz);
    }
    let mut routes = BTreeMap::new();
    routes.insert("/dep/-/dep-1.0.0.tgz".to_owned(), dep_tgz);
    routes.insert("/a-parent/-/a-parent-1.0.0.tgz".to_owned(), parent_tgz);
    routes.insert("/nested-child/-/nested-child-1.0.0.tgz".to_owned(), nc1_tgz);
    routes.insert("/nested-child/-/nested-child-2.0.0.tgz".to_owned(), nc2_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let write_proj = |dir: &Path| {
        for (folder, name) in [
            ("local-a", "local-a"),
            ("packages/a", "a"),
            ("packages/b", "b"),
        ] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            write_json_file(
                &dir.join(folder).join("package.json"),
                &serde_json::json!({
                    "name": name,
                    "version": "1.0.0",
                    "scripts": {"postinstall": format!("echo {name}")}
                }),
            );
        }
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        let deps = serde_json::json!({
            "a-parent": "1.0.0",
            "nested-child": "1.0.0",
            "dep": "1.0.0",
            "local-a": "file:local-a",
            "a": "file:packages/a",
            "b": "file:packages/b"
        });
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "file-order-fixture",
                "version": "1.0.0",
                "dependencies": deps
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "file-order-fixture",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "file-order-fixture",
                        "version": "1.0.0",
                        "dependencies": deps
                    },
                    "local-a": {
                        "version": "1.0.0",
                        "hasInstallScript": true
                    },
                    "node_modules/a": {
                        "resolved": "packages/a",
                        "link": true
                    },
                    "node_modules/a-parent": {
                        "version": "1.0.0",
                        "resolved": reg.url("/a-parent/-/a-parent-1.0.0.tgz"),
                        "integrity": parent_int.to_sri(),
                        "license": "MIT",
                        "dependencies": {"nested-child": "2.0.0"}
                    },
                    "node_modules/a-parent/node_modules/nested-child": {
                        "version": "2.0.0",
                        "resolved": reg.url("/nested-child/-/nested-child-2.0.0.tgz"),
                        "integrity": nc2_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/b": {
                        "resolved": "packages/b",
                        "link": true
                    },
                    "node_modules/dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/dep/-/dep-1.0.0.tgz"),
                        "integrity": dep_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "node_modules/local-a": {
                        "resolved": "local-a",
                        "link": true
                    },
                    "node_modules/nested-child": {
                        "version": "1.0.0",
                        "resolved": reg.url("/nested-child/-/nested-child-1.0.0.tgz"),
                        "integrity": nc1_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "packages/a": {
                        "version": "1.0.0",
                        "hasInstallScript": true
                    },
                    "packages/b": {
                        "version": "1.0.0",
                        "hasInstallScript": true
                    }
                }
            }),
        );
    };

    let vanilla = TempDir::new().unwrap();
    let hooked = TempDir::new().unwrap();
    write_proj(vanilla.path());
    write_proj(hooked.path());

    for (cmd, expected_path) in [("ci", "done"), ("install", "noop")] {
        let v_out = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
            .args([cmd, "--no-audit", "--no-fund"])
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
        .args([cmd, "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        let v_stderr = stderr_str(&v_out);
        let h_stderr = stderr_str(&h_out);
        assert!(v_out.status.success(), "{cmd}: {v_stderr}");
        assert!(h_out.status.success(), "{cmd}: {h_stderr}");
        assert!(
            h_stderr.contains(&format!("[npm-reflink] fast-path status={expected_path}")),
            "{cmd}: expected {expected_path}: {h_stderr}"
        );
        let v_lines = unreviewed_warning_lines(&v_stderr);
        let h_lines = unreviewed_warning_lines(&h_stderr);
        assert!(
            !v_lines.is_empty(),
            "{cmd}: expected unreviewed warning in vanilla npm: {v_stderr}"
        );
        assert_eq!(
            h_lines, v_lines,
            "{cmd}: unreviewed script warning order must match npm"
        );
    }
}

#[cfg(unix)]
#[test]
fn commands_a_dependency_script_writes_for_workspaces_and_folders_are_linked() {
    use std::os::unix::fs::PermissionsExt as _;

    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "commands_a_dependency_script_writes_for_workspaces_and_folders_are_linked",
        )
    {
        return;
    }

    let scratch = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let hook_path = write_isolated_hook(scratch.path());

    let (maker_tgz, maker_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"maker","version":"1.0.0","license":"MIT","scripts":{"postinstall":"node make.js"}}"#,
            0o644,
        ),
        (
            "make.js",
            b"const fs = require('node:fs');\nconst path = require('node:path');\nconst root = process.env.INIT_CWD;\nfor (const rel of ['packages/b/cli.js', 'packages/b/old.js', 'local-c/c.js']) {\n  const file = path.join(root, rel);\n  fs.rmSync(file, { force: true });\n  fs.writeFileSync(file, '#!/usr/bin/env node\\nconsole.log(1);\\n', { mode: 0o644 });\n}\n",
            0o644,
        ),
    ]);
    write_cacache_blob(cache.path(), &maker_int, &maker_tgz);
    let mut routes = BTreeMap::new();
    routes.insert("/maker/-/maker-1.0.0.tgz".to_owned(), maker_tgz);
    let reg = LocalTarballRegistry::start(routes);

    let write_proj = |dir: &Path| {
        fs::create_dir_all(dir.join("packages/b")).unwrap();
        fs::create_dir_all(dir.join("local-c")).unwrap();
        fs::write(dir.join(".npmrc"), format!("registry={}/\n", reg.url(""))).unwrap();
        write_json_file(
            &dir.join("packages/b/package.json"),
            &serde_json::json!({
                "name": "b",
                "version": "1.0.0",
                "bin": {"b": "cli.js", "old": "old.js"}
            }),
        );
        fs::write(dir.join("packages/b/old.js"), "#!/usr/bin/env node\n").unwrap();
        write_json_file(
            &dir.join("local-c/package.json"),
            &serde_json::json!({
                "name": "c",
                "version": "1.0.0",
                "bin": "c.js"
            }),
        );
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "dep-makes-ws-bin",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": {
                    "maker": "1.0.0",
                    "c": "file:local-c"
                },
                "allowScripts": {
                    "maker": true
                }
            }),
        );
        write_json_file(
            &dir.join("package-lock.json"),
            &serde_json::json!({
                "name": "dep-makes-ws-bin",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "dep-makes-ws-bin",
                        "version": "1.0.0",
                        "workspaces": ["packages/*"],
                        "dependencies": {
                            "maker": "1.0.0",
                            "c": "file:local-c"
                        }
                    },
                    "local-c": {
                        "name": "c",
                        "version": "1.0.0",
                        "bin": {"c": "c.js"}
                    },
                    "node_modules/b": {
                        "resolved": "packages/b",
                        "link": true
                    },
                    "node_modules/c": {
                        "resolved": "local-c",
                        "link": true
                    },
                    "node_modules/maker": {
                        "version": "1.0.0",
                        "resolved": reg.url("/maker/-/maker-1.0.0.tgz"),
                        "integrity": maker_int.to_sri(),
                        "hasInstallScript": true,
                        "license": "MIT"
                    },
                    "packages/b": {
                        "version": "1.0.0",
                        "bin": {"b": "cli.js", "old": "old.js"}
                    }
                }
            }),
        );
    };

    let vanilla = TempDir::new().unwrap();
    let hooked = TempDir::new().unwrap();
    write_proj(vanilla.path());
    write_proj(hooked.path());

    let v_out = isolated_npm_cmd(vanilla.path(), scratch.path(), cache.path())
        .args(["ci", "--no-audit", "--no-fund"])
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
    .args(["ci", "--no-audit", "--no-fund"])
    .output()
    .unwrap();
    let h_stderr = stderr_str(&h_out);
    assert!(v_out.status.success(), "vanilla: {}", stderr_str(&v_out));
    assert!(h_out.status.success(), "hooked: {h_stderr}");
    assert!(
        h_stderr.contains("[npm-reflink] fast-path status=done"),
        "expected Fast-Path done: {h_stderr}"
    );
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.path().join("node_modules")),
        &snapshot_tree(&hooked.path().join("node_modules")),
    );
    for (bin_rel, target, file_rel) in [
        ("node_modules/.bin/b", "../b/cli.js", "packages/b/cli.js"),
        ("node_modules/.bin/old", "../b/old.js", "packages/b/old.js"),
        ("node_modules/.bin/c", "../c/c.js", "local-c/c.js"),
    ] {
        assert_eq!(
            fs::read_link(hooked.path().join(bin_rel)).unwrap(),
            Path::new(target),
            "{bin_rel}"
        );
        let h_mode = fs::metadata(hooked.path().join(file_rel))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let v_mode = fs::metadata(vanilla.path().join(file_rel))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(h_mode, v_mode, "{file_rel} mode");
        assert_eq!(h_mode & 0o111, 0o111, "{file_rel} must be executable");
    }
}
