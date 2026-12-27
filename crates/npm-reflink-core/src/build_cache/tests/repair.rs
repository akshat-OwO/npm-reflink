use std::{os::unix::fs::PermissionsExt as _, time::SystemTime};

use npm_reflink_testing::TempDir;

use super::*;
use crate::store::Use;

fn fill(dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    fs::write(dst.join("package.json"), b"{}")
}

fn damage(store: &Store, entry: &StoreEntry) {
    store.file_new_records().unwrap();
    let file = entry.path().join("package.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, b"damaged").unwrap();
}

#[test]
fn a_damaged_build_that_cannot_move_invalidates_itself() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let memo = GitMemo::new(dir.path());
    let git = memo.secret_or_create().unwrap();
    let key = inputs().prepare().unwrap();
    let build = key.entry_integrity(&git);
    let entry = store.ingest_build(&build, fill).unwrap();
    damage(&store, &entry);
    let shard = entry.path().parent().unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    let used = Use {
        project: dir.path(),
        before: SystemTime::now(),
    };
    let result = store.check_entry(&build, entry.kind(), &used, &|_, _| Ok(false));
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    result.unwrap();
    assert!(entry.path().exists());
    let current = memo.build_secret().unwrap().unwrap();
    assert!(store.lookup(&key.entry_integrity(&current)).is_none());
    assert_eq!(memo.secret().unwrap(), Some(git));
}

#[test]
fn a_build_that_cannot_be_moved_is_a_miss_after_background_repair() {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let memo = GitMemo::new(dir.path());
    let git = memo.secret_or_create().unwrap();
    let key = inputs().prepare().unwrap();
    let build = key.entry_integrity(&git);

    let stuck = store.ingest_build(&build, fill).unwrap();
    let package = Integrity::from_sha512_bytes([!build.as_bytes()[0]; 64]);
    let entry = store.ingest_with(&package, fill).unwrap();
    damage(&store, &entry);
    let shard = stuck.path().parent().unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    let used = Use {
        project: dir.path(),
        before: SystemTime::now(),
    };
    let keys = dir.path().join("v2/git");
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o555)).unwrap();
    let blocked = store.check_entry(&package, entry.kind(), &used, &|_, _| Ok(false));
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(blocked, Err(StoreError::InvalidateBuilds { .. })));
    assert!(entry.path().exists());
    assert!(store.logged_repairs().is_empty());
    let checked = store.check_entry(&package, entry.kind(), &used, &|_, _| Ok(false));
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    checked.unwrap();
    assert!(!entry.path().exists());
    assert!(stuck.path().exists());
    assert_eq!(memo.secret().unwrap(), Some(git.clone()));
    let reopened = Store::new(dir.path());
    let current = secret::secret_or_create(&reopened).unwrap();
    assert_eq!(memo.build_secret().unwrap(), Some(current.clone()));
    assert_ne!(
        key.linkable_entry_integrity(&git),
        key.linkable_entry_integrity(&current)
    );
    let fresh = key.entry_integrity(&current);
    assert!(reopened.lookup(&fresh).is_none());
    reopened.ingest_build(&fresh, fill).unwrap();
    assert!(reopened.lookup(&fresh).is_some());
    reopened.file_new_records().unwrap();
    let late = reopened.lookup(&fresh).unwrap();
    let shard = late.path().parent().unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    let result =
        reopened.drop_builds_if_used_entry_was_repaired([&(entry.kind(), package)], used.before);
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    result.unwrap();
    assert!(late.path().exists());
    let next = memo.build_secret().unwrap().unwrap();
    assert_ne!(next, current);
    assert_ne!(next, git);
    assert_eq!(memo.secret().unwrap(), Some(git));
}
