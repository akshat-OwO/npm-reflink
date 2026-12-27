use super::*;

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
    .env_remove("NPM_REFLINK_NATIVE_FETCH")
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
        assert_trees_match_npm(&v_tree, &h_tree);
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

#[cfg(unix)]
#[test]
fn hook_ignored_install_script_dep_is_hardlinked_and_npm_rebuild_isolates_it() {
    use std::os::unix::fs::MetadataExt as _;

    if skip_without_npm_lifecycle_api(
        "hook_ignored_install_script_dep_is_hardlinked_and_npm_rebuild_isolates_it",
    ) {
        return;
    }

    let original_body = "module.exports = 'original';\n";
    let built_body = "module.exports = 'original';\n// built\n";
    let build_js = "\
const fs = require('node:fs');
fs.appendFileSync('index.js', '// built\\n');
fs.appendFileSync('vendor/node_modules/inner/index.js', '// built\\n');
";
    let (tgz, parsed_integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"scripted-dep","version":"1.0.0","license":"MIT","main":"index.js","scripts":{"install":"node build.js"}}"#
                .as_slice(),
            0o644,
        ),
        ("index.js", original_body.as_bytes(), 0o644),
        (
            "vendor/node_modules/inner/index.js",
            original_body.as_bytes(),
            0o644,
        ),
        ("build.js", build_js.as_bytes(), 0o644),
    ]);
    let integrity = parsed_integrity.to_sri();

    let reg = LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        routes.insert(
            "/scripted-dep/-/scripted-dep-1.0.0.tgz".to_owned(),
            tgz.clone(),
        );
        let pack = serde_json::json!({
            "name": "scripted-dep",
            "versions": {
                "1.0.0": {
                    "name": "scripted-dep",
                    "version": "1.0.0",
                    "scripts": { "install": "node build.js" },
                    "dist": {
                        "tarball": format!("{base}/scripted-dep/-/scripted-dep-1.0.0.tgz"),
                        "integrity": integrity,
                    }
                }
            },
            "dist-tags": { "latest": "1.0.0" },
        });
        routes.insert("/scripted-dep".to_owned(), pack.to_string().into_bytes());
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
    let make_project = |extra_npmrc: &str, allow_scripts: Option<bool>| {
        let dir = TempDir::new().unwrap();
        let mut pkg = serde_json::json!({
            "name": "scripted-consumer",
            "version": "1.0.0",
            "dependencies": { "scripted-dep": "1.0.0" }
        });
        if let Some(allowed) = allow_scripts {
            pkg["allowScripts"] = serde_json::json!({ "scripted-dep": allowed });
        }
        fs::write(dir.path().join("package.json"), pkg.to_string()).unwrap();
        fs::write(
            dir.path().join("package-lock.json"),
            npm_lockfile_text(&serde_json::json!({
                "name": "scripted-consumer",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "scripted-consumer",
                        "version": "1.0.0",
                        "dependencies": { "scripted-dep": "1.0.0" }
                    },
                    "node_modules/scripted-dep": {
                        "version": "1.0.0",
                        "resolved": reg.url("/scripted-dep/-/scripted-dep-1.0.0.tgz"),
                        "integrity": integrity,
                        "hasInstallScript": true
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

    let warm = make_project("", Some(true));
    let warm_out = hook_cmd(warm.path())
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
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
        .expect("scripted-dep must be in the Package Store");
    let store_index = store_entry.path().join("index.js");
    let store_vendor_index = store_entry
        .path()
        .join("vendor/node_modules/inner/index.js");

    for (case, extra_npmrc, expect_line) in [
        ("Fast-Path", "", "fast-path status=done"),
        ("Extract Hook", "install-strategy=nested\n", "extract hit"),
    ] {
        let proj = make_project(extra_npmrc, Some(true));
        let out = hook_cmd(proj.path())
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(
            out.status.success(),
            "{case}: --ignore-scripts ci failed: {stderr}"
        );
        assert!(
            stderr.contains(expect_line),
            "{case}: expected `{expect_line}`: {stderr}"
        );
        let index = proj.path().join("node_modules/scripted-dep/index.js");
        let vendor_index = proj
            .path()
            .join("node_modules/scripted-dep/vendor/node_modules/inner/index.js");
        assert_eq!(fs::read_to_string(&index).unwrap(), original_body, "{case}");
        assert_eq!(
            fs::read_to_string(&vendor_index).unwrap(),
            original_body,
            "{case}"
        );
        if cfg!(target_os = "linux") {
            assert!(
                fs::symlink_metadata(&index).unwrap().nlink() > 1,
                "{case}: a dependency whose install script is ignored must be hardlinked"
            );
            assert!(
                fs::symlink_metadata(&vendor_index).unwrap().nlink() > 1,
                "{case}: shipped nested node_modules file must start hardlinked"
            );
        }

        let rebuild = hook_cmd(proj.path())
            .args(["rebuild", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let rebuild_stderr = stderr_str(&rebuild);
        assert!(
            rebuild.status.success(),
            "{case}: npm rebuild must run the install script against private files: {rebuild_stderr}"
        );
        assert_eq!(fs::read_to_string(&index).unwrap(), built_body, "{case}");
        assert_eq!(
            fs::read_to_string(&vendor_index).unwrap(),
            built_body,
            "{case}"
        );
        assert_eq!(
            fs::symlink_metadata(&index).unwrap().nlink(),
            1,
            "{case}: npm rebuild must leave the package private"
        );
        assert_eq!(
            fs::symlink_metadata(&vendor_index).unwrap().nlink(),
            1,
            "{case}: npm rebuild must leave shipped nested node_modules private"
        );
        if cfg!(target_os = "linux") {
            assert!(
                rebuild_stderr.contains("isolated hardlinked package before its scripts"),
                "{case}: expected the isolation line: {rebuild_stderr}"
            );
        }
        assert_eq!(
            fs::read_to_string(&store_index).unwrap(),
            original_body,
            "{case}: npm rebuild must never modify the Package Store"
        );
        assert_eq!(
            fs::read_to_string(&store_vendor_index).unwrap(),
            original_body,
            "{case}: npm rebuild must never modify shipped nested node_modules in the Package Store"
        );
    }

    for (case, extra_npmrc, allow_scripts, expect_line) in [
        ("unreviewed, Fast-Path", "", None, "fast-path status=done"),
        (
            "denied, Extract Hook",
            "install-strategy=nested\n",
            Some(false),
            "extract hit",
        ),
    ] {
        let proj = make_project(extra_npmrc, allow_scripts);
        let out = hook_cmd(proj.path())
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{case}: ci failed: {stderr}");
        assert!(
            stderr.contains(expect_line),
            "{case}: expected `{expect_line}`: {stderr}"
        );
        let index = proj.path().join("node_modules/scripted-dep/index.js");
        let body = fs::read_to_string(&index).unwrap();
        let script_ran = body == built_body;
        assert!(
            script_ran || body == original_body,
            "{case}: unexpected {body:?}"
        );
        if cfg!(target_os = "linux") {
            assert_eq!(
                fs::symlink_metadata(&index).unwrap().nlink() == 1,
                script_ran,
                "{case}: a dependency gets private files exactly when the Script Policy runs its install script"
            );
        }
        assert_eq!(
            fs::read_to_string(&store_index).unwrap(),
            original_body,
            "{case}: the install must never modify the Package Store"
        );
    }
}

#[cfg(unix)]
#[test]
fn hook_detaches_shared_files_when_the_worker_cannot_isolate() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { detachSharedFiles } = require(process.argv[1]);
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'detach-shared-'));
try {
  const store = path.join(scratch, 'store');
  const pkg = path.join(scratch, 'node_modules', 'dep');
  fs.mkdirSync(path.join(store, 'bin'), { recursive: true });
  fs.mkdirSync(path.join(store, 'vendor', 'node_modules', 'inner'), { recursive: true });
  fs.mkdirSync(path.join(pkg, 'bin'), { recursive: true });
  fs.mkdirSync(path.join(pkg, 'vendor', 'node_modules', 'inner'), { recursive: true });
  fs.mkdirSync(path.join(pkg, 'node_modules', 'nested'), { recursive: true });
  fs.writeFileSync(path.join(store, 'index.js'), 'original');
  fs.writeFileSync(path.join(store, 'bin', 'cli.js'), '#!/usr/bin/env node');
  fs.writeFileSync(path.join(store, 'vendor', 'node_modules', 'inner', 'index.js'), 'vendor');
  fs.chmodSync(path.join(store, 'index.js'), 0o444);
  fs.chmodSync(path.join(store, 'bin', 'cli.js'), 0o555);
  fs.chmodSync(path.join(store, 'vendor', 'node_modules', 'inner', 'index.js'), 0o444);
  fs.linkSync(path.join(store, 'index.js'), path.join(pkg, 'index.js'));
  fs.linkSync(path.join(store, 'bin', 'cli.js'), path.join(pkg, 'bin', 'cli.js'));
  fs.linkSync(
    path.join(store, 'vendor', 'node_modules', 'inner', 'index.js'),
    path.join(pkg, 'vendor', 'node_modules', 'inner', 'index.js'),
  );
  fs.linkSync(path.join(store, 'index.js'), path.join(pkg, 'node_modules', 'nested', 'kept.js'));
  fs.writeFileSync(path.join(pkg, 'private.js'), 'private');
  const squatters = [pkg, path.join(pkg, 'bin')].flatMap((dir) =>
    [0, 1, 2, 3].map((attempt) => path.join(dir, `.npm-reflink-iso-${process.pid}-${attempt}`)),
  );
  for (const squatter of squatters) {
    fs.writeFileSync(squatter, 'package file');
  }

  assert.equal(detachSharedFiles(fs, path, pkg, 0o022), 3, 'detached count');
  for (const [rel, mode] of [
    ['index.js', 0o644],
    ['bin/cli.js', 0o755],
    ['vendor/node_modules/inner/index.js', 0o644],
  ]) {
    const stat = fs.statSync(path.join(pkg, rel));
    assert.equal(stat.nlink, 1, `${rel} nlink`);
    assert.equal(stat.mode & 0o777, mode, `${rel} mode`);
  }
  assert.equal(fs.statSync(path.join(pkg, 'node_modules', 'nested', 'kept.js')).nlink, 2, 'nested node_modules untouched');
  fs.appendFileSync(path.join(pkg, 'index.js'), ' changed');
  fs.appendFileSync(path.join(pkg, 'vendor', 'node_modules', 'inner', 'index.js'), ' changed');
  assert.equal(fs.readFileSync(path.join(store, 'index.js'), 'utf8'), 'original', 'store unchanged');
  assert.equal(
    fs.readFileSync(path.join(store, 'vendor', 'node_modules', 'inner', 'index.js'), 'utf8'),
    'vendor',
    'store vendor unchanged',
  );
  for (const squatter of squatters) {
    assert.equal(fs.readFileSync(squatter, 'utf8'), 'package file', `${squatter} kept`);
  }
  const names = (dir) => fs.readdirSync(dir).filter((name) => !name.startsWith('.npm-reflink-iso-'));
  assert.deepEqual(names(pkg).sort(), ['bin', 'index.js', 'node_modules', 'private.js', 'vendor'], 'no temp files left');
  assert.equal(fs.readdirSync(pkg).length + fs.readdirSync(path.join(pkg, 'bin')).length, 6 + squatters.length, 'only squatters besides the package files');
} finally {
  fs.chmodSync(path.join(scratch, 'store', 'index.js'), 0o644);
  fs.chmodSync(path.join(scratch, 'store', 'vendor', 'node_modules', 'inner', 'index.js'), 0o644);
  fs.rmSync(scratch, { recursive: true, force: true });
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
        "detach fallback failed: {}",
        stderr_str(&out)
    );
}
