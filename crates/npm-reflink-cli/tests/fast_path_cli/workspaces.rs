use super::*;

#[test]
fn workspace_monorepo_fast_path_links_bins_noop_extra_entries_and_npm_parity() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let fake_node = fake_install.path().join("bin/node");
    let fake_npm_dir = fake_install.path().join("lib/node_modules/npm");
    let fake_rt = Some((fake_node.as_path(), fake_npm_dir.as_path()));

    let (lp1_tgz, lp1_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"1.3.0","license":"MIT"}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '1.3.0';\n", 0o644),
    ]);
    let (lp2_tgz, lp2_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"left-pad","version":"2.0.0","license":"MIT","bin":{"lp":"bin/lp.js"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = () => '2.0.0';\n", 0o644),
        (
            "bin/lp.js",
            b"#!/usr/bin/env node\r\nconsole.log('lp2');\n",
            0o644,
        ),
    ]);
    let (native_tgz, native_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"native-addon","version":"1.0.0","license":"MIT","scripts":{"install":"echo build"}}"#,
            0o644,
        ),
        ("index.js", b"module.exports = {};\n", 0o644),
    ]);
    let (tool_tgz, tool_int) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"shared-tool","version":"1.0.0","license":"MIT","bin":{"shared-tool":"bin/shared-tool.js"}}"#,
            0o644,
        ),
        (
            "bin/shared-tool.js",
            b"#!/usr/bin/env node\nconsole.log('tool');\n",
            0o755,
        ),
    ]);

    write_cacache_blob(cache_dir.path(), &lp1_int, &lp1_tgz);
    write_cacache_blob(cache_dir.path(), &lp2_int, &lp2_tgz);
    write_cacache_blob(cache_dir.path(), &native_int, &native_tgz);
    write_cacache_blob(cache_dir.path(), &tool_int, &tool_tgz);

    fs::create_dir_all(project.path().join("packages/pkg-a/bin")).unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-b")).unwrap();
    fs::write(
        project.path().join("package.json"),
        r#"{
  "name": "monorepo-root",
  "version": "1.0.0",
  "private": true,
  "workspaces": ["packages/*"],
  "devDependencies": {
    "shared-tool": "^1.0.0"
  }
}
"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/package.json"),
        r#"{
  "name": "@demo/pkg-a",
  "version": "1.0.0",
  "bin": {
    "demo-a": "./bin/cli.js"
  },
  "dependencies": {
    "@demo/pkg-b": "^1.0.0",
    "left-pad": "^1.3.0"
  }
}
"#,
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-a/bin/cli.js"),
        "#!/usr/bin/env node\nconsole.log('demo-a');\n",
    )
    .unwrap();
    fs::write(
        project.path().join("packages/pkg-b/package.json"),
        r#"{
  "name": "@demo/pkg-b",
  "version": "1.0.0",
  "dependencies": {
    "left-pad": "^2.0.0",
    "native-addon": "^1.0.0"
  }
}
"#,
    )
    .unwrap();

    let lockfile_json = serde_json::json!({
        "name": "monorepo-root",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {
            "": {
                "name": "monorepo-root",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "devDependencies": { "shared-tool": "^1.0.0" }
            },
            "node_modules/@demo/pkg-a": {
                "resolved": "packages/pkg-a",
                "link": true
            },
            "node_modules/@demo/pkg-b": {
                "resolved": "packages/pkg-b",
                "link": true
            },
            "node_modules/left-pad": {
                "version": "1.3.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
                "integrity": lp1_int.to_sri(),
                "license": "MIT"
            },
            "node_modules/native-addon": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/native-addon/-/native-addon-1.0.0.tgz",
                "integrity": native_int.to_sri(),
                "hasInstallScript": true,
                "license": "MIT"
            },
            "node_modules/shared-tool": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/shared-tool/-/shared-tool-1.0.0.tgz",
                "integrity": tool_int.to_sri(),
                "dev": true,
                "license": "MIT",
                "bin": { "shared-tool": "bin/shared-tool.js" }
            },
            "packages/pkg-a": {
                "name": "@demo/pkg-a",
                "version": "1.0.0",
                "bin": { "demo-a": "bin/cli.js" },
                "dependencies": {
                    "@demo/pkg-b": "^1.0.0",
                    "left-pad": "^1.3.0"
                }
            },
            "packages/pkg-b": {
                "name": "@demo/pkg-b",
                "version": "1.0.0",
                "dependencies": {
                    "left-pad": "^2.0.0",
                    "native-addon": "^1.0.0"
                }
            },
            "packages/pkg-b/node_modules/left-pad": {
                "version": "2.0.0",
                "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-2.0.0.tgz",
                "integrity": lp2_int.to_sri(),
                "license": "MIT",
                "bin": { "lp": "bin/lp.js" }
            }
        }
    });
    fs::write(
        project.path().join("package-lock.json"),
        serde_json::to_string_pretty(&lockfile_json).unwrap(),
    )
    .unwrap();

    let stale_tmp = project.path().join("node_modules.npm-reflink-tmp-99999999");
    fs::create_dir_all(&stale_tmp).unwrap();
    fs::write(stale_tmp.join("junk"), "leftover").unwrap();

    let out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--npm-major", "11", "--command", "ci", "--", "--no-audit"],
        true,
    );
    assert_ok(&out, "fast-path failed");
    let res = parse_single_json_stdout(&out);
    assert_eq!(res["status"], "done");
    assert!(res["reason"].is_null());
    assert_eq!(res["added"], 6);
    assert_eq!(
        res["scripts"],
        serde_json::json!(["node_modules/native-addon"])
    );
    assert!(
        !stale_tmp.exists(),
        "crashed leftover temp dir should be swept"
    );

    assert_eq!(
        fs::read_link(project.path().join("node_modules/@demo/pkg-a")).unwrap(),
        PathBuf::from("../../packages/pkg-a")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/@demo/pkg-b")).unwrap(),
        PathBuf::from("../../packages/pkg-b")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/demo-a")).unwrap(),
        PathBuf::from("../@demo/pkg-a/bin/cli.js")
    );
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/shared-tool")).unwrap(),
        PathBuf::from("../shared-tool/bin/shared-tool.js")
    );
    assert_eq!(
        fs::read_link(project.path().join("packages/pkg-b/node_modules/.bin/lp")).unwrap(),
        PathBuf::from("../left-pad/bin/lp.js")
    );
    assert_eq!(
        fs::read(
            project
                .path()
                .join("packages/pkg-b/node_modules/left-pad/bin/lp.js")
        )
        .unwrap(),
        b"#!/usr/bin/env node\nconsole.log('lp2');\n",
        "CRLF hashbang should be converted to LF"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ws_bin_mode = fs::metadata(project.path().join("packages/pkg-a/bin/cli.js"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            ws_bin_mode,
            inherited_umask().exec_mode(),
            "workspace bin must be chmod +x"
        );
    }

    let store = Store::new(store_dir.path());
    let entry_path = store.lookup(&lp1_int).unwrap().path().to_path_buf();
    let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(&entry_path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    let noop_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--no-audit"],
        false,
    );
    assert!(noop_out.status.success());
    let noop_res = parse_single_json_stdout(&noop_out);
    assert_eq!(noop_res["status"], "noop");
    assert_eq!(noop_res["added"], 0);

    fs::create_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::write(
        project.path().join("node_modules/extra-pkg/package.json"),
        r#"{"name":"extra-pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::create_dir_all(project.path().join("node_modules/.cache")).unwrap();
    fs::write(project.path().join("node_modules/.cache/keep"), "yes").unwrap();
    fs::create_dir_all(project.path().join("packages/pkg-a/node_modules/stale")).unwrap();
    let generated = project
        .path()
        .join("node_modules/native-addon/generated.js");
    fs::write(&generated, "built").unwrap();

    let inst_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(inst_out.status.success());
    let inst_res = parse_single_json_stdout(&inst_out);
    assert_eq!(inst_res["status"], "fallback");
    assert_eq!(
        inst_res["reason"],
        "existing-tree: nothing to change, but the tree isn't up to date"
    );
    assert_eq!(inst_res["added"], 0);
    assert_eq!(inst_res["scripts"], serde_json::json!([]));
    assert!(project.path().join("node_modules/extra-pkg").exists());
    assert!(project.path().join("node_modules/.cache/keep").exists());
    assert_eq!(fs::read_to_string(&generated).unwrap(), "built");

    fs::remove_dir_all(project.path().join("node_modules/extra-pkg")).unwrap();
    fs::remove_dir_all(project.path().join("packages/pkg-a/node_modules")).unwrap();
    fs::remove_file(project.path().join("node_modules/.bin/shared-tool")).unwrap();
    let hidden_lockfile = project.path().join("node_modules/.package-lock.json");
    let set_hidden_mtime = |mtime: SystemTime| {
        fs::File::options()
            .write(true)
            .open(&hidden_lockfile)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    };

    set_hidden_mtime(SystemTime::now() - Duration::from_secs(60));
    let repair_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(repair_out.status.success());
    let repair_res = parse_single_json_stdout(&repair_out);
    assert_eq!(repair_res["status"], "fallback");
    assert_eq!(
        repair_res["reason"],
        "existing-tree: node_modules doesn't match its Hidden Lockfile"
    );
    assert!(
        !project
            .path()
            .join("node_modules/.bin/shared-tool")
            .exists(),
        "the fallback must leave node_modules unchanged"
    );

    set_hidden_mtime(SystemTime::now());
    let repair_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(repair_out.status.success());
    let repair_res = parse_single_json_stdout(&repair_out);
    assert_eq!(repair_res["status"], "done");
    assert_eq!(repair_res["added"], 0);
    assert_eq!(repair_res["changed"], 1);
    assert_eq!(
        fs::read_link(project.path().join("node_modules/.bin/shared-tool")).unwrap(),
        PathBuf::from("../shared-tool/bin/shared-tool.js")
    );
    let noop_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(noop_out.status.success());
    assert_eq!(parse_single_json_stdout(&noop_out)["status"], "noop");

    let settled = fs::metadata(&hidden_lockfile).unwrap().modified().unwrap();
    fs::write(project.path().join("packages/pkg-a/new.txt"), "new").unwrap();
    fs::File::open(project.path().join("packages/pkg-a"))
        .unwrap()
        .set_modified(settled + Duration::from_secs(1))
        .unwrap();
    let new_file_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(new_file_out.status.success());
    assert_eq!(parse_single_json_stdout(&new_file_out)["status"], "noop");
    assert!(
        fs::metadata(&hidden_lockfile).unwrap().modified().unwrap() > settled,
        "a no-op that read every installed package must mark the Hidden Lockfile as current"
    );

    let manifest_path = project.path().join("package.json");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    let tabs = serde_json::to_string_pretty(&value)
        .unwrap()
        .replace("  ", "\t");
    fs::write(&manifest_path, tabs).unwrap();
    let modified = |rel: &str| {
        fs::metadata(project.path().join(rel))
            .unwrap()
            .modified()
            .unwrap()
    };
    fs::File::open(project.path().join("packages/pkg-a"))
        .unwrap()
        .set_modified(modified("node_modules/.package-lock.json") + Duration::from_secs(1))
        .unwrap();
    let new_format_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(new_format_out.status.success());
    assert_eq!(parse_single_json_stdout(&new_format_out)["status"], "noop");
    assert!(
        fs::read_to_string(&hidden_lockfile)
            .unwrap()
            .starts_with("{\n\t\"")
    );
    assert!(
        modified("node_modules/.package-lock.json") >= modified("node_modules"),
        "a rewritten Hidden Lockfile must stay newer than node_modules"
    );
    fs::write(&manifest_path, manifest).unwrap();

    fs::remove_dir_all(project.path().join("node_modules")).unwrap();
    fs::remove_dir_all(project.path().join("packages/pkg-b/node_modules")).unwrap();
    fs::create_dir_all(project.path().join("node_modules/.cache")).unwrap();
    fs::write(project.path().join("node_modules/.cache/keep"), "yes").unwrap();

    let fresh_inst_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--command", "install", "--", "--ignore-scripts"],
        false,
    );
    assert!(fresh_inst_out.status.success());
    let fresh_inst_res = parse_single_json_stdout(&fresh_inst_out);
    assert_eq!(fresh_inst_res["status"], "done");
    assert_eq!(fresh_inst_res["scripts"], serde_json::json!([]));
    assert_eq!(
        fs::read_to_string(project.path().join("node_modules/.cache/keep")).unwrap(),
        "yes",
        "`npm install` on a fresh tree must preserve user dot-dirs like `.cache`"
    );

    let touched_mtime = fs::metadata(&entry_path).unwrap().modified().unwrap();
    assert!(
        touched_mtime > old_time,
        "Store Entry mtime should be touched for LRU GC"
    );

    let ci_out = run_fast_path_cli(
        project.path(),
        store_dir.path(),
        cache_dir.path(),
        scratch.path(),
        fake_rt,
        &["--", "ci", "--ignore-scripts"],
        false,
    );
    assert!(ci_out.status.success());
    assert_eq!(parse_single_json_stdout(&ci_out)["status"], "done");
    assert!(!project.path().join("node_modules/.cache").exists());

    if npm_version().is_some() {
        let ls_out = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["ls", "--all"])
            .output()
            .unwrap();
        assert_ok(&ls_out, "npm ls --all failed on workspace monorepo");

        let before_root = snapshot_tree(&project.path().join("node_modules"));
        let before_ws = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));

        let up_to_date = isolated_npm_cmd(project.path(), scratch.path(), cache_dir.path())
            .args(["install", "--offline", "--ignore-scripts"])
            .output()
            .unwrap();
        assert_ok(&up_to_date, "npm install failed");
        let stdout = String::from_utf8_lossy(&up_to_date.stdout);
        assert!(
            stdout.contains("up to date"),
            "expected `up to date` from npm install on workspace monorepo, got: {stdout}"
        );

        let after_root = snapshot_tree(&project.path().join("node_modules"));
        let after_ws = snapshot_tree(&project.path().join("packages/pkg-b/node_modules"));
        assert_trees_match_npm(&before_root, &after_root);
        assert_trees_match_npm(&before_ws, &after_ws);
    } else if require_npm_parity() {
        panic!("`npm` not found but NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1");
    }
}
