use std::{fs, os::unix::fs::PermissionsExt as _, panic, path::PathBuf, sync::mpsc, thread};

use super::*;

fn tree_with_sealed_dirs() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let entry = root.join("store/entry");
    fs::create_dir_all(entry.join("lib")).unwrap();
    fs::write(entry.join("lib/index.js"), "").unwrap();
    for (dir, mode) in [("lib", 0o555), ("", 0o111)] {
        fs::set_permissions(entry.join(dir), fs::Permissions::from_mode(mode)).unwrap();
    }
    (tmp, root)
}

#[test]
fn sealed_dirs_are_deleted_when_a_test_passes_or_panics() {
    let (tmp, root) = tree_with_sealed_dirs();
    drop(tmp);
    assert!(!root.exists(), "passing test");

    let (tmp, root) = tree_with_sealed_dirs();
    let panicked = panic::catch_unwind(move || {
        let _tmp = tmp;
        panic!("expected by this test");
    });
    assert!(panicked.is_err());
    assert!(!root.exists(), "failing test");
}

#[test]
fn deletion_never_changes_what_a_symlink_points_to() {
    let outside = TempDir::new().unwrap();
    let sealed = outside.path().join("sealed");
    fs::create_dir(&sealed).unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o555)).unwrap();

    let tmp = TempDir::new().unwrap();
    std::os::unix::fs::symlink(&sealed, tmp.path().join("link")).unwrap();
    drop(tmp);

    let mode = fs::metadata(&sealed).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o555);
}

#[test]
fn deletion_is_retried_while_files_are_still_being_added() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let (started, wait) = mpsc::channel();
    let dir = root.clone();
    let writer = thread::spawn(move || {
        for n in 0..500 {
            let _ = fs::write(dir.join(n.to_string()), "");
            if n == 0 {
                started.send(()).unwrap();
            }
        }
    });
    wait.recv().unwrap();
    drop(tmp);
    writer.join().unwrap();
    assert!(!root.exists());
}
