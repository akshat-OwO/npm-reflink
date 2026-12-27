use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use npm_reflink_core::store::Store;

use super::*;

const ORIGINAL_TOOL: &str = "original-tool\n";
const PATCHED_TOOL: &str = "patched-tool\n";

fn write_cross_pkg_project(
    dir: &Path,
    registry: &LocalTarballRegistry,
    native_int: &str,
    writer_int: &str,
    unrelated_int: &str,
    writer_declares_native: bool,
) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join(".npmrc"),
        format!("registry={}/\n", registry.url("")),
    )
    .unwrap();
    let root_pkg = serde_json::json!({
        "name": "cross-pkg-app",
        "version": "1.0.0",
        "allowScripts": { "writer": true },
        "dependencies": {
            "native": "1.0.0",
            "writer": "1.0.0",
            "unrelated": "1.0.0",
        }
    });
    write_json_file(&dir.join("package.json"), &root_pkg);
    let mut writer_entry = serde_json::json!({
        "version": "1.0.0",
        "resolved": registry.url("/writer/-/writer-1.0.0.tgz"),
        "integrity": writer_int,
        "hasInstallScript": true,
    });
    if writer_declares_native {
        writer_entry["dependencies"] = serde_json::json!({ "native": "1.0.0" });
    }
    let lock = serde_json::json!({
        "name": "cross-pkg-app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "cross-pkg-app",
                "version": "1.0.0",
                "dependencies": {
                    "native": "1.0.0",
                    "writer": "1.0.0",
                    "unrelated": "1.0.0",
                }
            },
            "node_modules/native": {
                "version": "1.0.0",
                "resolved": registry.url("/native/-/native-1.0.0.tgz"),
                "integrity": native_int,
            },
            "node_modules/writer": writer_entry,
            "node_modules/unrelated": {
                "version": "1.0.0",
                "resolved": registry.url("/unrelated/-/unrelated-1.0.0.tgz"),
                "integrity": unrelated_int,
            }
        }
    });
    fs::write(dir.join("package-lock.json"), npm_lockfile_text(&lock)).unwrap();
}

#[test]
fn dependency_postinstall_editing_direct_dependency_keeps_store_and_siblings_intact() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "dependency_postinstall_editing_direct_dependency_keeps_store_and_siblings_intact",
        )
    {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    let hook = write_isolated_hook(&home);

    let (native_tgz, native_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"native","version":"1.0.0"}"#,
            0o644,
        ),
        ("bin/tool", ORIGINAL_TOOL.as_bytes(), 0o644),
    ]);
    let (writer_tgz, writer_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"writer","version":"1.0.0","dependencies":{"native":"1.0.0"},"scripts":{"postinstall":"node patch.cjs"}}"#,
            0o644,
        ),
        (
            "patch.cjs",
            format!(
                "const fs = require('fs');\n\
                 const p = require('path').resolve(__dirname, '../native/bin/tool');\n\
                 fs.writeFileSync(p, {PATCHED_TOOL:?});\n\
                 fs.chmodSync(p, 0o755);\n"
            )
            .as_bytes(),
            0o644,
        ),
    ]);
    let (unrelated_tgz, unrelated_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"unrelated","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);

    write_cacache_blob(&cache, &native_int, &native_tgz);
    write_cacache_blob(&cache, &writer_int, &writer_tgz);
    write_cacache_blob(&cache, &unrelated_int, &unrelated_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/native/-/native-1.0.0.tgz".to_owned(), native_tgz);
    routes.insert("/writer/-/writer-1.0.0.tgz".to_owned(), writer_tgz);
    routes.insert("/unrelated/-/unrelated-1.0.0.tgz".to_owned(), unrelated_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let hook_cmd = |cwd: &Path| {
        let mut cmd = hooked_npm_cmd(cwd, &home, &cache, &store_dir, &hook, true);
        cmd.env("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1");
        cmd
    };

    let store = Store::new(&store_dir);
    let store_tool = store.entry_path(&native_int).join("bin/tool");

    let fp_proj = tmp.path().join("fast-path");
    write_cross_pkg_project(
        &fp_proj,
        &registry,
        &native_int.to_sri(),
        &writer_int.to_sri(),
        &unrelated_int.to_sri(),
        true,
    );
    let fp_out = hook_cmd(&fp_proj)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let fp_stderr = stderr_str(&fp_out);
    assert!(fp_out.status.success(), "Fast-Path ci failed: {fp_stderr}");
    assert!(
        fp_stderr.contains("fast-path status=done"),
        "expected Fast-Path: {fp_stderr}"
    );
    let fp_tool = fp_proj.join("node_modules/native/bin/tool");
    assert_eq!(fs::read_to_string(&fp_tool).unwrap(), PATCHED_TOOL);
    assert_eq!(fs::symlink_metadata(&fp_tool).unwrap().nlink(), 1);
    assert_eq!(
        fs::symlink_metadata(&fp_tool).unwrap().permissions().mode() & 0o777,
        0o755
    );
    if cfg!(target_os = "linux") {
        assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
        assert_eq!(
            fs::symlink_metadata(&store_tool)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        assert!(
            fs::symlink_metadata(fp_proj.join("node_modules/unrelated/index.js"))
                .unwrap()
                .nlink()
                > 1,
            "unrelated sibling must stay hardlinked for an ordinary user"
        );
    }

    let nocache_proj = tmp.path().join("fast-path-no-build-cache");
    write_cross_pkg_project(
        &nocache_proj,
        &registry,
        &native_int.to_sri(),
        &writer_int.to_sri(),
        &unrelated_int.to_sri(),
        true,
    );
    let nocache_out = hook_cmd(&nocache_proj)
        .env("NPM_REFLINK_BUILD_CACHE", "0")
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let nocache_stderr = stderr_str(&nocache_out);
    assert!(
        nocache_out.status.success(),
        "Fast-Path ci without Build Cache failed: {nocache_stderr}"
    );
    assert!(
        nocache_stderr.contains("fast-path status=done"),
        "expected Fast-Path: {nocache_stderr}"
    );
    let nocache_tool = nocache_proj.join("node_modules/native/bin/tool");
    assert_eq!(fs::read_to_string(&nocache_tool).unwrap(), PATCHED_TOOL);
    assert_eq!(fs::symlink_metadata(&nocache_tool).unwrap().nlink(), 1);
    if cfg!(target_os = "linux") {
        assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
        assert_eq!(
            fs::symlink_metadata(&store_tool)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }

    let eh_proj = tmp.path().join("extract-hook");
    write_cross_pkg_project(
        &eh_proj,
        &registry,
        &native_int.to_sri(),
        &writer_int.to_sri(),
        &unrelated_int.to_sri(),
        true,
    );
    let eh_out = hook_cmd(&eh_proj)
        .env("NPM_REFLINK_FAST_PATH", "0")
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let eh_stderr = stderr_str(&eh_out);
    assert!(
        eh_out.status.success(),
        "Extract Hook ci failed: {eh_stderr}"
    );
    let eh_tool = eh_proj.join("node_modules/native/bin/tool");
    assert_eq!(fs::read_to_string(&eh_tool).unwrap(), PATCHED_TOOL);
    assert_eq!(fs::symlink_metadata(&eh_tool).unwrap().nlink(), 1);
    if cfg!(target_os = "linux") {
        assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
        assert_eq!(
            fs::symlink_metadata(&store_tool)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }

    let rb_proj = tmp.path().join("rebuild");
    write_cross_pkg_project(
        &rb_proj,
        &registry,
        &native_int.to_sri(),
        &writer_int.to_sri(),
        &unrelated_int.to_sri(),
        true,
    );
    let ignored_out = hook_cmd(&rb_proj)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        ignored_out.status.success(),
        "ci --ignore-scripts failed: {}",
        stderr_str(&ignored_out)
    );
    let rb_tool = rb_proj.join("node_modules/native/bin/tool");
    assert_eq!(fs::read_to_string(&rb_tool).unwrap(), ORIGINAL_TOOL);
    if cfg!(target_os = "linux") {
        assert!(fs::symlink_metadata(&rb_tool).unwrap().nlink() > 1);
    }

    let rb_out = hook_cmd(&rb_proj)
        .args(["rebuild", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let rb_stderr = stderr_str(&rb_out);
    assert!(rb_out.status.success(), "npm rebuild failed: {rb_stderr}");
    assert_eq!(fs::read_to_string(&rb_tool).unwrap(), PATCHED_TOOL);
    assert_eq!(fs::symlink_metadata(&rb_tool).unwrap().nlink(), 1);
    if cfg!(target_os = "linux") {
        assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
        assert_eq!(
            fs::symlink_metadata(&store_tool)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }
}

#[test]
fn warm_build_cache_hit_keeps_direct_dependency_hardlinked() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api("warm_build_cache_hit_keeps_direct_dependency_hardlinked")
    {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    let hook = write_isolated_hook(&home);

    let (dep_tgz, dep_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"dep","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'dep';\n", 0o644),
    ]);
    let (builder_tgz, builder_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"builder","version":"1.0.0","dependencies":{"dep":"1.0.0"},"scripts":{"postinstall":"node -e \"require('fs').writeFileSync('built.txt','ok')\""}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 'builder';\n", 0o644),
    ]);
    write_cacache_blob(&cache, &dep_int, &dep_tgz);
    write_cacache_blob(&cache, &builder_int, &builder_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/dep/-/dep-1.0.0.tgz".to_owned(), dep_tgz);
    routes.insert("/builder/-/builder-1.0.0.tgz".to_owned(), builder_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let write_project = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();
        write_json_file(
            &dir.join("package.json"),
            &serde_json::json!({
                "name": "warm-build-app",
                "version": "1.0.0",
                "allowScripts": { "builder": true },
                "dependencies": { "builder": "1.0.0" }
            }),
        );
        let lock = serde_json::json!({
            "name": "warm-build-app",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": {
                    "name": "warm-build-app",
                    "version": "1.0.0",
                    "dependencies": { "builder": "1.0.0" }
                },
                "node_modules/builder": {
                    "version": "1.0.0",
                    "resolved": registry.url("/builder/-/builder-1.0.0.tgz"),
                    "integrity": builder_int.to_sri(),
                    "hasInstallScript": true,
                    "dependencies": { "dep": "1.0.0" }
                },
                "node_modules/dep": {
                    "version": "1.0.0",
                    "resolved": registry.url("/dep/-/dep-1.0.0.tgz"),
                    "integrity": dep_int.to_sri()
                }
            }
        });
        fs::write(dir.join("package-lock.json"), npm_lockfile_text(&lock)).unwrap();
    };

    let hook_cmd = |cwd: &Path| {
        let mut cmd = hooked_npm_cmd(cwd, &home, &cache, &store_dir, &hook, true);
        cmd.env("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1");
        cmd
    };

    let warm = tmp.path().join("warm");
    write_project(&warm);
    let warm_out = hook_cmd(&warm)
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert!(
        warm_out.status.success(),
        "warm build failed: {}",
        stderr_str(&warm_out)
    );
    assert_eq!(
        fs::read_to_string(warm.join("node_modules/builder/built.txt")).unwrap(),
        "ok"
    );

    for (case, fast_path) in [("Fast-Path hit", true), ("Extract Hook hit", false)] {
        let proj = tmp.path().join(case.replace(' ', "-"));
        write_project(&proj);
        let mut cmd = hook_cmd(&proj);
        if !fast_path {
            cmd.env("NPM_REFLINK_FAST_PATH", "0");
        }
        let out = cmd
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{case} failed: {stderr}");
        assert!(
            stderr.contains("build hit node_modules/builder"),
            "{case}: expected Build Cache hit: {stderr}"
        );
        assert_eq!(
            fs::read_to_string(proj.join("node_modules/builder/built.txt")).unwrap(),
            "ok"
        );
        if cfg!(target_os = "linux") {
            assert!(
                fs::symlink_metadata(proj.join("node_modules/dep/index.js"))
                    .unwrap()
                    .nlink()
                    > 1,
                "{case}: warm Build Cache hit must leave direct dependency hardlinked"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn cap_dac_override_isolates_undeclared_sibling_before_dependency_scripts() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "cap_dac_override_isolates_undeclared_sibling_before_dependency_scripts",
        )
    {
        return;
    }
    let probe = Command::new("unshare")
        .args(["-Ur", "sh", "-c", "id -u"])
        .output();
    if !probe
        .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "0")
    {
        eprintln!("skipping cap_dac_override test: unshare -Ur unavailable in this environment");
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&store_dir).unwrap();
    let hook = write_isolated_hook(&home);

    let (native_tgz, native_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"native","version":"1.0.0"}"#,
            0o644,
        ),
        ("bin/tool", ORIGINAL_TOOL.as_bytes(), 0o644),
    ]);
    let (writer_tgz, writer_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"writer","version":"1.0.0","scripts":{"postinstall":"node patch.cjs"}}"#,
            0o644,
        ),
        (
            "patch.cjs",
            format!(
                "const fs = require('fs');\n\
                 const p = require('path').resolve(__dirname, '../native/bin/tool');\n\
                 fs.writeFileSync(p, {PATCHED_TOOL:?});\n"
            )
            .as_bytes(),
            0o644,
        ),
    ]);
    let (unrelated_tgz, unrelated_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"unrelated","version":"1.0.0"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = 1;\n", 0o644),
    ]);

    write_cacache_blob(&cache, &native_int, &native_tgz);
    write_cacache_blob(&cache, &writer_int, &writer_tgz);
    write_cacache_blob(&cache, &unrelated_int, &unrelated_tgz);

    let mut routes = BTreeMap::new();
    routes.insert("/native/-/native-1.0.0.tgz".to_owned(), native_tgz);
    routes.insert("/writer/-/writer-1.0.0.tgz".to_owned(), writer_tgz);
    routes.insert("/unrelated/-/unrelated-1.0.0.tgz".to_owned(), unrelated_tgz);
    let registry = LocalTarballRegistry::start(routes);

    let proj = tmp.path().join("root-fast-path");
    write_cross_pkg_project(
        &proj,
        &registry,
        &native_int.to_sri(),
        &writer_int.to_sri(),
        &unrelated_int.to_sri(),
        false,
    );

    let npm_cmd = hooked_npm_cmd(&proj, &home, &cache, &store_dir, &hook, true);
    let npm_program = npm_cmd.get_program().to_os_string();
    let mut cmd = Command::new("unshare");
    cmd.args(["-Ur"])
        .arg(npm_program)
        .args(["ci", "--no-audit", "--no-fund"])
        .current_dir(&proj);
    for (k, v) in npm_cmd.get_envs() {
        match v {
            Some(v) => {
                cmd.env(k, v);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    cmd.env("NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK", "1");
    let out = cmd.output().unwrap();
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "root ci failed: {stderr}");
    assert!(
        stderr.contains("fast-path status=done"),
        "expected Fast-Path: {stderr}"
    );
    let tool = proj.join("node_modules/native/bin/tool");
    let store_tool = Store::new(&store_dir)
        .entry_path(&native_int)
        .join("bin/tool");
    assert_eq!(fs::read_to_string(&tool).unwrap(), PATCHED_TOOL);
    assert_eq!(fs::symlink_metadata(&tool).unwrap().nlink(), 1);
    assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
    assert_eq!(
        fs::symlink_metadata(&store_tool)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o444
    );
}
