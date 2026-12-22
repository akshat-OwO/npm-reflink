use std::{
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::Path,
    process::Command,
};

use npm_reflink_testing::TempDir;

use super::{
    compare::{Comparison, Install, Kind, compare},
    npm_failure::without_verdict,
    tree::Tree,
};
use crate::admin::{interrupts::Interrupts, scratch::Exit};

const FOLDERS: [&str; 3] = ["node_modules/.bin", "node_modules/a", "packages"];

fn write(path: &Path, contents: &str, mode: u32) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn install(root: &Path) -> Install {
    Install {
        exit: Exit::Code(0),
        tree: Tree::read(root, &Interrupts::none()).unwrap(),
    }
}

fn found(comparison: &Comparison) -> Vec<(Kind, String)> {
    comparison
        .differences
        .iter()
        .map(|difference| {
            let path = difference.path.as_ref().unwrap().display();
            (difference.kind, format!("{path}: {}", difference.detail))
        })
        .collect()
}

fn node(script: &str, args: &[&Path]) -> String {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/e2e");
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .arg(scripts.join(script))
        .args(args)
        .output()
        .unwrap();
    assert!(out.stderr.is_empty(), "{script}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn verdicts_match_the_script_ci_compares_trees_with() {
    let tmp = TempDir::new().unwrap();
    let (npm, reflink) = (tmp.path().join("npm"), tmp.path().join("reflink"));
    let store = tmp.path().join("store");
    for folder in FOLDERS {
        for root in [&npm, &reflink, &store] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
    }
    let package = Path::new("node_modules/a");
    for (name, npm_file, reflink_file) in [
        ("same", ("x", 0o644), ("x", 0o644)),
        ("edited", ("one", 0o644), ("two", 0o644)),
        ("emptied", ("one", 0o644), ("", 0o644)),
        ("mode", ("x", 0o755), ("x", 0o644)),
        ("edited-and-mode", ("one", 0o755), ("two", 0o644)),
        ("read-only-copy", ("x", 0o644), ("x", 0o444)),
    ] {
        write(&npm.join(package).join(name), npm_file.0, npm_file.1);
        write(
            &reflink.join(package).join(name),
            reflink_file.0,
            reflink_file.1,
        );
    }
    for (name, npm_mode, store_mode) in [
        ("hardlink", 0o644, 0o444),
        ("hardlink-executable", 0o755, 0o555),
        ("hardlink-lost-execute", 0o755, 0o444),
    ] {
        write(&npm.join(package).join(name), "x", npm_mode);
        write(&store.join(package).join(name), "x", store_mode);
        fs::hard_link(
            store.join(package).join(name),
            reflink.join(package).join(name),
        )
        .unwrap();
    }
    write(&npm.join(package).join("missing"), "x", 0o644);
    write(&npm.join(package).join("replaced"), "x", 0o644);
    fs::create_dir(reflink.join(package).join("replaced")).unwrap();
    write(&reflink.join("packages/extra"), "x", 0o644);
    symlink("../a/one", npm.join("node_modules/.bin/a")).unwrap();
    symlink("../a/two", reflink.join("node_modules/.bin/a")).unwrap();
    symlink("../a/same", npm.join("node_modules/.bin/slash")).unwrap();
    symlink("../a/same/", reflink.join("node_modules/.bin/slash")).unwrap();
    fs::set_permissions(reflink.join("packages"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(npm.join("packages"), fs::Permissions::from_mode(0o755)).unwrap();

    let comparison = compare(&install(&npm), &install(&reflink));
    assert_eq!(
        found(&comparison),
        [
            (
                Kind::BinLinks,
                "node_modules/.bin/a: symlink target: npm ../a/one, npm-reflink ../a/two"
            ),
            (
                Kind::BinLinks,
                "node_modules/.bin/slash: symlink target: npm ../a/same, npm-reflink ../a/same/"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/edited: contents differ, 3 bytes in both"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/edited-and-mode: contents differ, 3 bytes in both"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/edited-and-mode: mode: npm 0755, npm-reflink 0644"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/emptied: contents: npm 3 bytes, npm-reflink 0 bytes"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/hardlink-lost-execute: mode: npm 0755, npm-reflink 0444"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/missing: only npm has it (a file of 1 bytes)"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/mode: mode: npm 0755, npm-reflink 0644"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/read-only-copy: mode: npm 0644, npm-reflink 0444"
            ),
            (
                Kind::NodeModules,
                "node_modules/a/replaced: npm: a file of 1 bytes, npm-reflink: a folder"
            ),
            (
                Kind::ProjectFiles,
                "packages: mode: npm 0755, npm-reflink 0700"
            ),
            (
                Kind::ProjectFiles,
                "packages/extra: only npm-reflink has it (a file of 1 bytes)"
            ),
        ]
        .map(|(kind, text)| (kind, text.to_owned()))
    );

    let manifest = |root: &Path| {
        let file = root.with_extension("tree");
        fs::write(&file, node("tree-manifest.cjs", &[root])).unwrap();
        file
    };
    let verdict = node("compare-trees.cjs", &[&manifest(&npm), &manifest(&reflink)]);
    assert_eq!(
        verdict.lines().last().unwrap(),
        format!(
            "summary: entries={} differences={} hardlink-readonly={}",
            comparison.paths,
            comparison.differences.len(),
            comparison.read_only_hardlinks
        ),
        "{verdict}"
    );
}

#[test]
fn a_lockfile_value_npm_changes_itself_hides_no_other_value() {
    let tmp = TempDir::new().unwrap();
    let with_lockfiles = |name: &str, hidden: &str, lockfile: &str| {
        let root = tmp.path().join(name);
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules/.package-lock.json"), hidden).unwrap();
        fs::write(root.join("package-lock.json"), lockfile).unwrap();
        install(&root)
    };
    let npm = with_lockfiles("npm", r#"{"p":{"a":1,"b":1,"d":1}}"#, r#"{"a":1}"#);
    let again = with_lockfiles("again", r#"{"p":{"a":2,"b":1,"d":2}}"#, r#"{"a":1}"#);
    let reflink = with_lockfiles("reflink", r#"{"p":{"a":3,"c":1}}"#, r#"{ "a": 1 }"#);

    let mut comparison = compare(&npm, &reflink);
    assert_eq!(comparison.differences.len(), 5);
    assert_eq!(
        comparison.discard_shared_with(&compare(&npm, &again)),
        1,
        "only the value npm changed itself"
    );
    let hidden = "node_modules/.package-lock.json";
    assert_eq!(
        found(&comparison),
        [
            (
                Kind::HiddenLockfile,
                format!(r#"{hidden}: ["p"]["b"]: npm 1, npm-reflink has none"#)
            ),
            (
                Kind::HiddenLockfile,
                format!(r#"{hidden}: ["p"]["c"]: npm has none, npm-reflink 1"#)
            ),
            (
                Kind::HiddenLockfile,
                format!(r#"{hidden}: ["p"]["d"]: npm 1, npm-reflink has none"#)
            ),
            (
                Kind::ProjectLockfile,
                "package-lock.json: same JSON, with other key order or formatting".to_owned()
            ),
        ]
    );
}

#[test]
fn only_registry_and_network_failures_leave_no_verdict() {
    for (stderr, expected) in [
        (
            "npm error code ECONNRESET\nnpm error network",
            Some("ECONNRESET"),
        ),
        ("npm ERR! code E503", Some("E503")),
        (
            "fatal: Could not resolve host: github.com",
            Some("Could not resolve host"),
        ),
        ("npm error code EUSAGE\nnpm error can only install", None),
        ("npm error code E404", None),
        ("npm error code ERESOLVE", None),
        ("npm warn code E503", None),
    ] {
        assert_eq!(without_verdict(stderr), expected, "{stderr}");
    }
}
