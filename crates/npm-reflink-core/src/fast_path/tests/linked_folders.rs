use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::Path,
};

use npm_reflink_testing::TempDir;
use serde_json::json;

use crate::{
    eligibility::{Eligibility, NpmRuntime, Platform, evaluate_dir},
    fast_path::{linked_folders::LinkedFolders, materialize::collect_top_nm_roots},
    lockfile::ProjectManifests,
    umask::Umask,
};

const UMASK: Umask = Umask::new(0o022);

fn write_project(dir: &Path) {
    let root = json!({
        "name": "app", "version": "1.0.0",
        "dependencies": { "forms": "file:forms", "ms": "2.1.3" },
    });
    let forms = json!({
        "name": "forms", "version": "1.0.0",
        "dependencies": { "ms": "2.0.0", "outer": "1.0.0" },
    });
    let package = |name: &str, version: &str| {
        json!({
            "version": version,
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        })
    };
    let mut ms = package("ms", "2.0.0");
    ms["bin"] = json!({ "ms": "cli.js" });
    let lockfile = json!({
        "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "forms": { "version": "1.0.0", "dependencies": forms["dependencies"] },
            "forms/node_modules/ms": ms,
            "forms/node_modules/outer": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/outer/-/outer-1.0.0.tgz",
                "integrity": format!("sha512-{}==", "A".repeat(86)),
                "dependencies": { "ms": "2.0.1" },
            },
            "forms/node_modules/outer/node_modules/ms": package("ms", "2.0.1"),
            "node_modules/forms": { "resolved": "forms", "link": true },
            "node_modules/ms": package("ms", "2.1.3"),
        },
    });
    let npm = json!({ "name": "npm", "version": "11.21.3" });
    for folder in ["forms", "npm"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
    }
    for (file, contents) in [
        ("package.json", &root),
        ("forms/package.json", &forms),
        ("package-lock.json", &lockfile),
        ("npm/package.json", &npm),
    ] {
        fs::write(dir.join(file), contents.to_string()).unwrap();
    }
}

fn install_folder_tree(dir: &Path) {
    for path in [
        "node_modules/ms",
        "node_modules/.bin",
        "node_modules/outer/node_modules/ms",
    ] {
        fs::create_dir_all(dir.join("forms").join(path)).unwrap();
    }
    let tree = dir.join("forms/node_modules");
    symlink("../ms/cli.js", tree.join(".bin/ms")).unwrap();
    for path in [
        "",
        "ms",
        ".bin",
        "outer",
        "outer/node_modules",
        "outer/node_modules/ms",
    ] {
        set_mode(&tree.join(path), 0o755);
    }
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

type Edit = fn(&Path);

#[test]
fn a_folder_tree_is_replaced_only_when_npm_would_keep_nothing_of_it() {
    let cases: [(&str, Edit, bool, bool); 14] = [
        ("as installed", |_| {}, false, false),
        (
            "file in a package",
            |tree| fs::write(tree.join("ms/mine.js"), "").unwrap(),
            false,
            false,
        ),
        (
            "package missing",
            |tree| fs::remove_dir(tree.join("ms")).unwrap(),
            false,
            true,
        ),
        (
            "command missing",
            |tree| fs::remove_file(tree.join(".bin/ms")).unwrap(),
            false,
            true,
        ),
        (
            "other package",
            |tree| fs::create_dir(tree.join("stray")).unwrap(),
            true,
            false,
        ),
        (
            "other file",
            |tree| fs::write(tree.join("notes.txt"), "").unwrap(),
            true,
            false,
        ),
        (
            "empty scope",
            |tree| fs::create_dir(tree.join("@empty")).unwrap(),
            true,
            false,
        ),
        (
            "other command",
            |tree| symlink("../ms/cli.js", tree.join(".bin/mine")).unwrap(),
            true,
            false,
        ),
        (
            "command of something else",
            |tree| {
                fs::remove_file(tree.join(".bin/ms")).unwrap();
                symlink("../outer/cli.js", tree.join(".bin/ms")).unwrap();
            },
            true,
            false,
        ),
        (
            "package that is a link",
            |tree| {
                fs::remove_dir(tree.join("ms")).unwrap();
                symlink("outer", tree.join("ms")).unwrap();
            },
            true,
            false,
        ),
        ("private tree", |tree| set_mode(tree, 0o700), true, false),
        (
            "private package",
            |tree| set_mode(&tree.join("ms"), 0o700),
            true,
            false,
        ),
        (
            "private nested tree",
            |tree| set_mode(&tree.join("outer/node_modules"), 0o700),
            true,
            false,
        ),
        (
            "packages nobody planned",
            |tree| fs::create_dir_all(tree.join("ms/node_modules/stray")).unwrap(),
            true,
            false,
        ),
    ];
    for (case, edit, keeps, lacks) in cases {
        let tmp = TempDir::new().unwrap();
        write_project(tmp.path());
        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            Platform::new("linux", "x64", Some("glibc")),
            &BTreeMap::new(),
            None,
            Some(&NpmRuntime {
                node_exec_path: tmp.path().join("node"),
                npm_dir: tmp.path().join("npm"),
                node_version: Some("v22.0.0".to_owned()),
            }),
        );
        let Eligibility::Eligible(plan) = decision else {
            panic!("{case}: {decision:?}")
        };
        let manifests = ProjectManifests::load_from_dir(tmp.path()).unwrap();
        let roots: BTreeSet<String> = collect_top_nm_roots(&plan);
        let folders = || LinkedFolders::with_trees(tmp.path(), &plan, &manifests, &roots);
        assert!(!folders().hold_what_npm_keeps(UMASK), "{case}: no tree yet");
        assert!(!folders().lack_planned_entries(), "{case}: no tree yet");

        install_folder_tree(tmp.path());
        edit(&tmp.path().join("forms/node_modules"));
        assert_eq!(folders().hold_what_npm_keeps(UMASK), keeps, "{case}");
        assert_eq!(folders().lack_planned_entries(), lacks, "{case}");
    }
}
