use std::os::unix::fs::symlink;

use serde_json::{Value, json};

use super::*;

const LEFT_TO_NPM: &str =
    "existing-tree: node_modules holds files or links that npm keeps when a script fails";
const DOWNLOADS: &str = "cache-miss";

#[derive(Clone, Copy, PartialEq)]
enum Runs {
    Nothing,
    Dependency,
    Shrinkwrapped,
    Workspace,
}

fn write_project(dir: &Path, linked: bool, old: &str, runs: Runs) {
    let scripts = match runs {
        Runs::Workspace => json!({ "postinstall": "echo ran" }),
        _ => json!({}),
    };
    let root = json!({
        "name": "old",
        "version": "1.0.0",
        "workspaces": ["packages/w"],
        "dependencies": { "dep": "1" },
    });
    let locked = |has_script: bool| {
        let mut entry = json!({ "version": "1.0.0" });
        if has_script {
            entry["hasInstallScript"] = json!(true);
        }
        entry
    };
    let mut dep = locked(matches!(runs, Runs::Dependency | Runs::Shrinkwrapped));
    dep["resolved"] = json!("https://registry.npmjs.org/dep/-/dep-1.0.0.tgz");
    dep["integrity"] = json!(build_tgz(&[]).1.to_sri());
    if runs == Runs::Shrinkwrapped {
        dep["hasShrinkwrap"] = json!(true);
    }
    fs::create_dir_all(dir.join("packages/w")).unwrap();
    fs::create_dir(dir.join("node_modules")).unwrap();
    write_json_file(&dir.join("package.json"), &root);
    write_json_file(
        &dir.join("packages/w/package.json"),
        &json!({ "name": "w", "version": "1.0.0", "scripts": scripts }),
    );
    write_json_file(
        &dir.join("package-lock.json"),
        &json!({
            "name": "old",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": root,
                "node_modules/dep": dep,
                "node_modules/w": { "resolved": "packages/w", "link": true },
                "packages/w": locked(runs == Runs::Workspace),
            },
        }),
    );
    if linked {
        fs::write(dir.join(".npmrc"), "install-strategy=linked\n").unwrap();
    }
    let old_entry = dir.join("node_modules").join(old);
    if old.ends_with("link") || old == "dep" {
        symlink("../elsewhere", old_entry).unwrap();
    } else {
        fs::write(old_entry, "mine").unwrap();
    }
}

#[test]
fn only_entries_scripts_could_lose_go_to_npm_and_before_any_download() {
    let npm = fake_npm("11.21.3");
    let node = npm.path().join("bin/node");
    let npm_dir = npm.path().join("lib/node_modules/npm");
    let arborist = npm_dir.join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arborist).unwrap();
    for (file, marks_of_linked_support) in [
        ("reify.js", "#saveLinkedHiddenLockfile"),
        (
            "isolated-reifier.js",
            "isUndeclaredWorkspaceLink peerDependenciesMeta",
        ),
        ("rebuild.js", "NODE_PATH"),
    ] {
        fs::write(arborist.join(file), marks_of_linked_support).unwrap();
    }
    for (linked, old, runs, flags, expected) in [
        (false, "file", Runs::Dependency, "", LEFT_TO_NPM),
        (false, "file", Runs::Workspace, "", LEFT_TO_NPM),
        (false, "file", Runs::Shrinkwrapped, "", LEFT_TO_NPM),
        (true, "link", Runs::Dependency, "", LEFT_TO_NPM),
        (true, "link", Runs::Workspace, "", LEFT_TO_NPM),
        (false, "file", Runs::Nothing, "", DOWNLOADS),
        (true, "link", Runs::Nothing, "", DOWNLOADS),
        (
            false,
            "file",
            Runs::Workspace,
            "--ignore-scripts",
            DOWNLOADS,
        ),
        (true, "link", Runs::Workspace, "--ignore-scripts", DOWNLOADS),
        (false, ".file", Runs::Dependency, "", DOWNLOADS),
        (false, ".file", Runs::Shrinkwrapped, "", DOWNLOADS),
        (false, "link", Runs::Dependency, "", DOWNLOADS),
        (true, "file", Runs::Dependency, "", DOWNLOADS),
        (true, "dep", Runs::Dependency, "", DOWNLOADS),
    ] {
        let [project, scratch, store, cache] = std::array::from_fn(|_| TempDir::new().unwrap());
        write_project(project.path(), linked, old, runs);
        let args = ["--command", "install", "--", "--no-audit", flags];
        let out = run_fast_path_cli(
            project.path(),
            store.path(),
            cache.path(),
            scratch.path(),
            Some((&node, &npm_dir)),
            &args[..args.len() - usize::from(flags.is_empty())],
            false,
        );
        let result: Value = parse_single_json_stdout(&out);
        assert_eq!(
            result["reason"], expected,
            "{linked} {old} {flags}: {result}"
        );
    }
}
