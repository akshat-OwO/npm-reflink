use std::{os::unix::fs::symlink, path::PathBuf};

use npm_reflink_core::fast_path::{Recovery, RecoveryScope};

use super::*;

fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    child.id()
}

fn write(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "kept\n").unwrap();
    path
}

fn recover(project: &Path, nested: &[&str], keep_user_entries: bool) -> Recovery {
    let scope = || {
        Some(RecoveryScope {
            nested_trees: nested.iter().map(|tree| project.join(tree)).collect(),
            keep_user_entries,
        })
    };
    recover_interrupted(&project.join("node_modules"), TEST_UMASK, &scope).unwrap()
}

#[test]
fn recovery_never_follows_a_symlink_out_of_the_project() {
    let pid = dead_pid();
    let stale = format!(".npm-reflink-stage.npm-reflink-old-{pid}-1");
    for (label, link, inside, nested) in [
        ("root", "node_modules", "", vec![]),
        (
            "workspace",
            "packages/ws",
            "node_modules",
            vec!["packages/ws/node_modules"],
        ),
        (
            "workspace parent",
            "packages",
            "ws/node_modules",
            vec!["packages/ws/node_modules"],
        ),
        (
            "workspace tree",
            "packages/ws/node_modules",
            "",
            vec!["packages/ws/node_modules"],
        ),
        ("package tree", "node_modules/pkg/node_modules", "", vec![]),
        ("package", "node_modules/pkg", "node_modules", vec![]),
        ("store", "node_modules/.store", "pkg@1/node_modules", vec![]),
        ("scope", "node_modules/@scope", "", vec![]),
    ] {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("project");
        let outside = tmp.path().join("outside");
        let external = outside.join(inside);
        let entries = [
            write(external.join(&stale).join("file")),
            write(external.with_file_name(format!("node_modules.npm-reflink-old-{pid}-1/file"))),
        ];
        fs::create_dir_all(outside.join("@empty")).unwrap();
        let link = project.join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&outside, &link).unwrap();
        write(project.join(format!("node_modules{LOCK_MARKER}")));
        let aside = project.join(format!("node_modules.npm-reflink-old-{pid}-2"));
        let cache = write(aside.join(".cache/data"));
        let before = fs::metadata(&external).unwrap().modified().unwrap();

        recover(&project, &nested, true);

        for entry in &entries {
            assert!(entry.exists(), "{label}: {} is gone", entry.display());
        }
        assert!(outside.join("@empty").exists(), "{label}");
        assert!(
            !outside.join(".cache").exists(),
            "{label}: the user's entries left the project"
        );
        let restored = project.join("node_modules/.cache/data");
        assert!(
            cache.exists() || (label != "root" && restored.exists()),
            "{label}: the user's entries are gone"
        );
        assert_eq!(
            fs::metadata(&external).unwrap().modified().unwrap(),
            before,
            "{label}: the external folder was touched"
        );
    }
}

#[test]
fn recovery_leaves_packages_and_live_trees_alone() {
    let pid = dead_pid();
    let tmp = TempDir::new().unwrap();
    let nm = tmp.path().join("node_modules");
    let kept = [
        write(nm.join(format!("foo.npm-reflink-tmp-{pid}-release/index.js"))),
        write(nm.join(format!("@scope/foo.npm-reflink-old-{pid}-1/index.js"))),
        write(nm.join(format!(
            ".npm-reflink-stage.npm-reflink-old-{}-1/index.js",
            std::process::id()
        ))),
        write(nm.join(".cache/data")),
    ];
    let stale = [
        format!("@scope/.npm-reflink-stage.npm-reflink-tmp-{pid}-1/index.js"),
        format!("pkg/node_modules/.npm-reflink-stage.npm-reflink-tmp-{pid}-b8-dep/index.js"),
    ]
    .map(|path| write(nm.join(path)));
    assert!(recover(tmp.path(), &[], true).cleaned);
    for path in stale {
        assert!(!path.exists(), "{}", path.display());
    }
    for path in kept {
        assert!(path.exists(), "{}", path.display());
    }
}

#[test]
fn recovery_keeps_a_user_entry_that_was_created_again() {
    for keep in [true, false] {
        let tmp = TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        write(nm.join(".package-lock.json"));
        let recreated = write(nm.join(".cache/data"));
        fs::write(&recreated, "new\n").unwrap();
        let sibling = tmp
            .path()
            .join(format!("node_modules.npm-reflink-old-{}-1", dead_pid()));
        let original = write(sibling.join(".cache/data"));
        write(sibling.join(".vite/data"));
        write(sibling.join("pkg/index.js"));

        let first = recover(tmp.path(), &[], keep);
        assert!(first.cleaned);
        assert_eq!(fs::read_to_string(&recreated).unwrap(), "new\n");
        assert!(nm.join(".vite/data").exists());
        assert_eq!(
            original.exists(),
            keep,
            "npm ci drops user entries, npm install doesn't"
        );
        if keep {
            assert_eq!(first.kept, std::slice::from_ref(&sibling));
            assert!(
                !sibling.join("pkg").exists(),
                "only the user's entries stay"
            );
            assert!(!recover(tmp.path(), &[], keep).cleaned);
        }
    }
}
