mod build_cache;

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use npm_reflink_core::store::Store;

use super::*;

const ORIGINAL_TOOL: &str = "original-tool\n";
const PATCHED_TOOL: &str = "patched-tool\n";

#[cfg(target_os = "linux")]
fn runner_has_cap_dac_override() -> bool {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(raw) = line.strip_prefix("CapEff:")
                && let Ok(mask) = u64::from_str_radix(raw.trim(), 16)
            {
                return (mask & (1 << 1)) != 0;
            }
        }
    }
    false
}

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
    #[cfg(target_os = "linux")]
    {
        assert_eq!(fs::read_to_string(&store_tool).unwrap(), ORIGINAL_TOOL);
        assert_eq!(
            fs::symlink_metadata(&store_tool)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        let unrelated_links = fs::symlink_metadata(fp_proj.join("node_modules/unrelated/index.js"))
            .unwrap()
            .nlink();
        if runner_has_cap_dac_override() {
            assert_eq!(
                unrelated_links, 1,
                "CAP_DAC_OVERRIDE must isolate unrelated siblings too"
            );
        } else {
            assert!(
                unrelated_links > 1,
                "unrelated sibling must stay hardlinked for an ordinary user"
            );
        }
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

    #[cfg(target_os = "linux")]
    if !runner_has_cap_dac_override() {
        assert!(
            fs::symlink_metadata(rb_proj.join("node_modules/unrelated/index.js"))
                .unwrap()
                .nlink()
                > 1,
            "unrelated sibling must remain hardlinked after normal npm rebuild: {rb_stderr}"
        );
    }

    let rb_hl0_out = hook_cmd(&rb_proj)
        .env("NPM_REFLINK_HARDLINKS", "0")
        .args(["rebuild", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    let rb_hl0_stderr = stderr_str(&rb_hl0_out);
    assert!(
        rb_hl0_out.status.success(),
        "NPM_REFLINK_HARDLINKS=0 npm rebuild failed: {rb_hl0_stderr}"
    );
    assert_eq!(
        fs::symlink_metadata(rb_proj.join("node_modules/unrelated/index.js"))
            .unwrap()
            .nlink(),
        1,
        "NPM_REFLINK_HARDLINKS=0 npm rebuild must isolate the whole tree: {rb_hl0_stderr}"
    );
}

#[test]
fn detach_script_targets_fallback_isolates_direct_dependencies_without_worker() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { detachScriptTargets, attachOwnFiles } = require(process.argv[1]);
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'detach-targets-'));
(async () => {
  try {
    const store = path.join(scratch, 'store');
    const cwd = path.join(scratch, 'proj');
    const writer = path.join(cwd, 'node_modules', 'writer');
    const dep = path.join(cwd, 'node_modules', 'native');
    const sibling = path.join(cwd, 'node_modules', 'unrelated');
    for (const d of [store, writer, path.join(dep, 'bin'), sibling]) {
      fs.mkdirSync(d, { recursive: true });
    }
    for (const [f, body] of [['writer.js', 'w'], ['tool', 'orig'], ['sib.js', 's']]) {
      fs.writeFileSync(path.join(store, f), body);
      fs.chmodSync(path.join(store, f), 0o444);
    }
    fs.writeFileSync(
      path.join(writer, 'package.json'),
      JSON.stringify({ name: 'writer', optionalDependencies: { native: '1.0.0' } }),
    );
    fs.linkSync(path.join(store, 'writer.js'), path.join(writer, 'index.js'));
    fs.linkSync(path.join(store, 'tool'), path.join(dep, 'bin', 'tool'));
    fs.linkSync(path.join(store, 'sib.js'), path.join(sibling, 'index.js'));

    const res = detachScriptTargets(fs, path, cwd, [writer], 0o022);
    assert.equal(res.dirs, 2);
    assert.equal(res.files, 2);
    assert.equal(fs.lstatSync(path.join(writer, 'index.js')).nlink, 1);
    assert.equal(fs.lstatSync(path.join(dep, 'bin', 'tool')).nlink, 1);
    assert.equal(fs.lstatSync(path.join(sibling, 'index.js')).nlink, 2);

    process.env.NPM_REFLINK_HARDLINKS = '0';
    const ops = [];
    const x = {
      fs,
      path,
      ensureClient: () => ({
        dead: false,
        async request(req) {
          ops.push(req.step ? `${req.op}:${req.step}` : req.op);
          if (req.op === 'own-files' && req.step === 'check') {
            return { ok: true, done: false, shared: 1, trees: ['node_modules'] };
          }
          return { ok: false, error: 'copy failed' };
        },
      }),
    };
    attachOwnFiles(x);
    assert.equal(await x.giveOwnFilesOnce(cwd, {}), null);
    await assert.rejects(() => x.isolateForScripts(cwd, [writer], {}), /copy failed/);
    assert.deepEqual(ops, ['own-files:check', 'own-files:give', 'isolate-for-scripts']);
  } finally {
    for (const f of ['writer.js', 'tool', 'sib.js']) {
      try { fs.chmodSync(path.join(scratch, 'store', f), 0o644); } catch {}
    }
    fs.rmSync(scratch, { recursive: true, force: true });
  }
})().catch((err) => { console.error(err); process.exit(1); });
"#;
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "detachScriptTargets fallback failed: {}",
        stderr_str(&out)
    );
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

#[test]
fn missing_worker_blocks_project_scripts_only_when_they_run() {
    if !assert_npm_available() {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let store_dir = tmp.path().join("store");
    let proj = tmp.path().join("proj");
    let ws = proj.join("packages/ws-a");
    let dep = proj.join("node_modules/shared-dep");
    for dir in [&home, &cache, &store_dir, &ws, &dep] {
        fs::create_dir_all(dir).unwrap();
    }

    let hook = write_isolated_hook(&home);
    let store_file = store_dir.join("index.js");
    let dep_file = dep.join("index.js");
    fs::write(&store_file, ORIGINAL_TOOL).unwrap();
    fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(&store_file, &dep_file).unwrap();

    write_json_file(
        &dep.join("package.json"),
        &serde_json::json!({
            "name": "shared-dep",
            "version": "1.0.0",
        }),
    );
    let run = |command: &str| {
        hooked_npm_cmd(&proj, &home, &cache, &store_dir, &hook, true)
            .env("NPM_REFLINK_BIN", tmp.path().join("missing-npm-reflink"))
            .env_remove("NPM_REFLINK_FAST_PATH")
            .args([command, "--offline"])
            .output()
            .unwrap()
    };
    let assert_blocked = |out: &std::process::Output, marker: &Path| {
        let stderr = stderr_str(out);
        assert!(!out.status.success(), "{stderr}");
        assert!(
            !marker.exists(),
            "unexpected script at {}: {stderr}",
            marker.display()
        );
        assert!(
            stderr.contains("npm-reflink could not make")
                && stderr.contains("before its scripts: the npm-reflink worker stopped"),
            "{stderr}"
        );
        assert_eq!(fs::read_to_string(&store_file).unwrap(), ORIGINAL_TOOL);
        assert_eq!(fs::symlink_metadata(&dep_file).unwrap().nlink(), 2);
    };
    let mut root = serde_json::json!({
        "name": "worker-unavailable",
        "version": "1.0.0",
        "private": true,
        "dependencies": { "shared-dep": "1.0.0" },
    });
    write_json_file(
        &proj.join("package-lock.json"),
        &serde_json::json!({
            "lockfileVersion": 3,
            "packages": {
                "": root,
                "node_modules/shared-dep": { "version": "1.0.0" },
            },
        }),
    );
    let root_marker = proj.join("prepared.txt");
    let edit = "echo ran > prepared.txt && chmod u+w node_modules/shared-dep/index.js && echo changed >> node_modules/shared-dep/index.js";
    root["scripts"] = serde_json::json!({ "dependencies": edit });
    write_json_file(&proj.join("package.json"), &root);
    let unchanged = run("install");
    let log = stderr_str(&unchanged);
    assert!(unchanged.status.success(), "{log}");
    assert!(log.contains("extract worker unavailable"), "{log}");
    assert!(!root_marker.exists(), "{log}");

    root["scripts"] = serde_json::json!({ "prepare": edit });
    write_json_file(&proj.join("package.json"), &root);
    assert_blocked(&run("install"), &root_marker);

    root["scripts"] = serde_json::json!({});
    write_json_file(&proj.join("package.json"), &root);
    let binding = proj.join("binding.gyp");
    fs::write(&binding, "{}").unwrap();
    assert_blocked(&run("install"), &root_marker);
    fs::remove_file(binding).unwrap();

    root["workspaces"] = serde_json::json!(["packages/*"]);
    write_json_file(&proj.join("package.json"), &root);
    let marker = ws.join("prepared.txt");
    write_json_file(
        &ws.join("package.json"),
        &serde_json::json!({
            "name": "ws-a",
            "version": "1.0.0",
            "scripts": {
                "prepare": "echo ran > prepared.txt && chmod u+w ../../node_modules/shared-dep/index.js && echo changed >> ../../node_modules/shared-dep/index.js",
            },
        }),
    );
    std::os::unix::fs::symlink("../packages/ws-a", proj.join("node_modules/ws-a")).unwrap();

    assert_blocked(&run("rebuild"), &marker);

    fs::remove_file(proj.join("node_modules/ws-a")).unwrap();
    let lib_dir = proj.join("tools/node_modules/lib");
    fs::create_dir_all(&lib_dir).unwrap();
    let lib_marker = lib_dir.join("ran.txt");
    write_json_file(
        &lib_dir.join("package.json"),
        &serde_json::json!({
            "name": "lib",
            "version": "1.0.0",
            "scripts": {
                "postinstall": "echo ran > ran.txt && chmod u+w ../../../node_modules/shared-dep/index.js && echo changed >> ../../../node_modules/shared-dep/index.js",
            },
        }),
    );
    std::os::unix::fs::symlink("../tools/node_modules/lib", proj.join("node_modules/lib")).unwrap();
    root.as_object_mut().unwrap().remove("workspaces");
    root["dependencies"]["lib"] = serde_json::json!("file:tools/node_modules/lib");
    root["allowScripts"] = serde_json::json!({ "file:tools/node_modules/lib": true });
    write_json_file(&proj.join("package.json"), &root);

    assert_blocked(&run("rebuild"), &lib_marker);
}

#[test]
fn uninstall_isolates_shared_files_before_workspace_scripts() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let root = scratch.path();
    let hook = write_isolated_hook(root);
    let project = root.join("project");
    let modules = project.join("node_modules");
    let workspace = project.join("packages/a");
    fs::create_dir_all(&project).unwrap();
    let manifest = serde_json::json!({
        "name": "p", "version": "1.0.0", "workspaces": ["packages/*"],
        "dependencies": { "keep": "1.0.0", "drop": "1.0.0" }
    });
    fs::write(
        project.join("package.json"),
        format!("\u{feff}{manifest}\n"),
    )
    .unwrap();
    write_json_file(
        &workspace.join("package.json"),
        &serde_json::json!({
            "name": "a", "version": "1.0.0",
            "scripts": {
                "postinstall": "cd ../.. && chmod u+w node_modules/keep/index.js && echo edited >> node_modules/keep/index.js"
            }
        }),
    );
    for name in ["keep", "drop"] {
        write_json_file(
            &modules.join(name).join("package.json"),
            &serde_json::json!({ "name": name, "version": "1.0.0" }),
        );
    }
    std::os::unix::fs::symlink("../packages/a", modules.join("a")).unwrap();
    let shared = root.join("shared.js");
    let installed = modules.join("keep/index.js");
    fs::write(&shared, "original\n").unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o444)).unwrap();
    fs::hard_link(&shared, &installed).unwrap();

    let out = hooked_npm_cmd(
        root,
        root,
        &root.join("cache"),
        &root.join("store"),
        &hook,
        true,
    )
    .args(["--prefix", "project", "uninstall", "drop", "--offline"])
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    assert!(!modules.join("drop").exists());
    assert_eq!(fs::read_to_string(installed).unwrap(), "original\nedited\n");
    assert_eq!(fs::read_to_string(shared).unwrap(), "original\n");
}

#[test]
fn link_script_isolation_follows_bundle_replacements() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const path = require('node:path');
const { attachOwnFiles } = require(process.argv[1]);
const link = (name) => ({
  isLink: true,
  target: { path: path.resolve(name), package: { scripts: { prepare: 'build' } } },
});
const old = link('old');
const inventory = new Map([['dependency', old]]);
const arb = { options: {}, diff: {}, idealTree: { inventory } };
const x = { path, npmVersion: '10.9.11', activeArborist: arb };
attachOwnFiles(x);
const prepares = (name) => x.isScriptOfLink({ event: 'prepare', path: name }, true);
assert.equal(x.runsLinkScripts(true), true);
assert.equal(prepares('old'), true);

old.target = null;
assert.equal(prepares('old'), false);
assert.equal(x.runsLinkScripts(false), false);
inventory.delete('dependency');
arb.diff = {};
assert.equal(x.runsLinkScripts(true), false);
assert.equal(prepares('old'), false);

inventory.set('dependency', link('new'));
arb.diff = {};
assert.equal(x.runsLinkScripts(true), true);
assert.equal(prepares('new'), true);
assert.equal(prepares('old'), false);
"#;
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(out.status.success(), "{}", stderr_str(&out));
}
