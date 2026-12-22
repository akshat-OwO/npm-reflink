use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
};

use npm_reflink_testing::TempDir;

use super::{Halt, HookPath, Purpose, copy::ProjectFiles, folder::remove_tree, npm_run::Exit};
use crate::admin::{AdminEnv, interrupts::Interrupts, scratch::NpmRun};

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn project(root: &Path, packages: &str) -> AdminEnv {
    write(&root.join("package.json"), r#"{"name":"root"}"#);
    write(
        &root.join("package-lock.json"),
        &format!(r#"{{"lockfileVersion":3,"packages":{packages}}}"#),
    );
    AdminEnv::for_test(BTreeMap::new(), root, root, false)
}

fn listing(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(root.join(dir))
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = dir.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            listing(root, &path, out);
        } else {
            out.push(path.display().to_string());
        }
    }
}

#[test]
fn copy_holds_what_npm_reads_and_no_link_out_of_it() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap().join("project");
    let env = project(
        &root,
        r#"{
            "": {},
            "packages/a": {},
            "node_modules/a": { "resolved": "packages/a", "link": true },
            "node_modules/tgz": { "resolved": "file:vendor/tgz.tgz" },
            "node_modules/registry": { "resolved": "https://registry.npmjs.org/r.tgz" }
        }"#,
    );
    for file in [
        ".npmrc",
        "LICENSE",
        "data/unrelated.bin",
        "tools/real.js",
        "tools/unused.js",
        "vendor/tgz.tgz",
        "vendor/other.tgz",
        "packages/a/package.json",
        "packages/a/bin/cli.js",
        "packages/a/node_modules/old/index.js",
        "packages/a/.git/config",
        "packages/not-in-lockfile/package.json",
        "packages/not-in-lockfile/index.js",
        "node_modules/registry/package.json",
        ".npm-reflink-parity-1/project/package.json",
    ] {
        write(&root.join(file), file);
    }
    let sibling = root.parent().unwrap().join("sibling");
    write(&sibling.join("secret.js"), "secret");
    symlink("../sibling", root.join("shared")).unwrap();
    symlink("node_modules/registry", root.join("dependency")).unwrap();
    let package = root.join("packages/a");
    for (name, target) in [
        ("license", "../../LICENSE"),
        ("cli", "bin/cli.js"),
        ("absolute", package.join("bin/cli.js").to_str().unwrap()),
        ("above", "../../../sibling/secret.js"),
        ("around", "../../../project/LICENSE"),
        ("vendor", "../../vendor"),
        ("climb", "vendor/../../LICENSE"),
        ("tool", "../../tools/current.js"),
        ("installed", "../../node_modules/registry"),
        ("root", "../.."),
        ("loop", "loop"),
        ("through-sibling", "../../shared/secret.js"),
        ("through-dependency", "../../dependency/package.json"),
        ("up-from-installed", "../../node_modules/../../LICENSE"),
        ("up-from-dependency", "../../dependency/../../../LICENSE"),
        ("up-from-missing", "../../missing/../../LICENSE"),
    ] {
        symlink(target, package.join(name)).unwrap();
    }
    symlink("real.js", root.join("tools/current.js")).unwrap();

    let files = ProjectFiles::inspect(&env, Purpose::Parity).unwrap();
    let copy = root.join(".npm-reflink-copy");
    let left_out = files.copy_to(&copy, &Interrupts::none()).unwrap();

    let mut copied = Vec::new();
    listing(&copy, Path::new(""), &mut copied);
    assert_eq!(
        copied,
        [
            ".npmrc",
            "LICENSE",
            "dependency",
            "package-lock.json",
            "package.json",
            "packages/a/bin/cli.js",
            "packages/a/cli",
            "packages/a/installed",
            "packages/a/license",
            "packages/a/loop",
            "packages/a/package.json",
            "packages/a/root",
            "packages/a/through-dependency",
            "packages/a/tool",
            "packages/a/vendor",
            "packages/not-in-lockfile/package.json",
            "tools/current.js",
            "tools/real.js",
            "vendor/other.tgz",
            "vendor/tgz.tgz",
        ]
    );
    assert_eq!(
        left_out,
        [
            "packages/a/above",
            "packages/a/absolute",
            "packages/a/around",
            "packages/a/climb",
            "packages/a/through-sibling",
            "packages/a/up-from-dependency",
            "packages/a/up-from-installed",
            "packages/a/up-from-missing",
            "shared",
        ]
        .map(PathBuf::from)
    );
}

#[test]
fn copy_keeps_workspaces_the_lockfile_misses() {
    let tmp = TempDir::new().unwrap();
    let env = project(tmp.path(), r#"{"":{}}"#);
    write(
        &tmp.path().join("package.json"),
        r#"{"workspaces":["packages/*"]}"#,
    );
    write(&tmp.path().join("packages/new/package.json"), "{}");
    let files = ProjectFiles::inspect(&env, Purpose::Parity).unwrap();
    let copy = tmp.path().join(".npm-reflink-copy");
    files.copy_to(&copy, &Interrupts::none()).unwrap();
    assert!(copy.join("packages/new/package.json").is_file());
}

#[test]
fn projects_a_copy_cannot_reproduce_are_refused() {
    for (case, packages, purpose, expected) in [
        (
            "link outside",
            r#"{"node_modules/x":{"resolved":"../x","link":true}}"#,
            Purpose::Parity,
            "local package `../x` outside this folder",
        ),
        (
            "workspace outside",
            r#"{"packages/../../x":{}}"#,
            Purpose::Parity,
            "outside this folder",
        ),
        (
            "dependency outside",
            r#"{"node_modules/../../x":{}}"#,
            Purpose::Parity,
            "outside this folder",
        ),
        (
            "absolute tarball",
            r#"{"node_modules/x":{"resolved":"file:/tmp/x.tgz"}}"#,
            Purpose::Parity,
            "outside this folder",
        ),
        (
            "symlinked package",
            r#"{"linked/pkg":{}}"#,
            Purpose::Parity,
            "behind a symlink",
        ),
        (
            "missing package",
            r#"{"packages/gone":{}}"#,
            Purpose::Parity,
            "cannot read the local package `packages/gone`",
        ),
        (
            "lockfile version 1",
            "null",
            Purpose::Parity,
            "no `packages` section",
        ),
        (
            "benchmark of a workspace",
            r#"{"real/pkg":{}}"#,
            Purpose::Benchmark,
            "are not supported",
        ),
    ] {
        let tmp = TempDir::new().unwrap();
        let env = project(tmp.path(), packages);
        write(&tmp.path().join("real/pkg/package.json"), "{}");
        symlink("real", tmp.path().join("linked")).unwrap();
        match ProjectFiles::inspect(&env, purpose).err() {
            Some(Halt::Refused { reason, .. }) => {
                assert!(reason.contains(expected), "{case}: {reason}");
            }
            other => panic!("{case}: {other:?}"),
        }
    }
}

#[test]
fn removal_opens_read_only_folders_but_keeps_hardlinked_modes() {
    let tmp = TempDir::new().unwrap();
    let store_file = tmp.path().join("store-file");
    fs::write(&store_file, "").unwrap();
    fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();
    let scratch = tmp.path().join("scratch");
    let locked = scratch.join("a/locked");
    fs::create_dir_all(&locked).unwrap();
    fs::hard_link(&store_file, locked.join("file")).unwrap();
    for dir in [&locked, &scratch.join("a")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
    }

    remove_tree(&scratch).unwrap();
    assert!(!scratch.exists());
    let mode = fs::metadata(&store_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o444);
}

#[test]
fn hook_path_comes_from_the_last_fast_path_answer() {
    let fallback = |reason: &str| HookPath::Fallback(reason.to_owned());
    let unused = |reason: &str| HookPath::Unused(reason.to_owned());
    for (stderr, expected) in [
        (
            "[npm-reflink] fast-path status=noop plan=1ms",
            HookPath::FastPath,
        ),
        (
            "[npm-reflink] fast-path status=prefetch plan=1ms\nnpm warn x\n\
             [npm-reflink] hook timeline fast-path start=1 end=2 status=done\n\
             [npm-reflink] fast-path status=done plan=1ms",
            HookPath::FastPath,
        ),
        (
            "[npm-reflink] fast-path status=fallback reason=\"config \\\"x\\\" is set\" plan=1ms\n\
             [npm-reflink] hook fallback: other wording",
            fallback("config \"x\" is set"),
        ),
        (
            "[npm-reflink] hook fallback: NPM_REFLINK_FAST_PATH=0",
            fallback("NPM_REFLINK_FAST_PATH=0"),
        ),
        (
            "[npm-reflink] hook timeline process=1\n\
             [npm-reflink] hook skip: npm 99.0.0 is untested",
            unused("npm 99.0.0 is untested"),
        ),
        ("npm warn x", unused("the hook did not load")),
    ] {
        let run = NpmRun {
            exit: Exit::Code(0),
            stdout: String::new(),
            stderr: stderr.to_owned(),
        };
        assert_eq!(run.hook_path(), expected, "{stderr}");
    }
}
