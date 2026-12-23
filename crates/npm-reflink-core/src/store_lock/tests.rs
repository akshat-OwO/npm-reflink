use std::time::{Duration, Instant};

use npm_reflink_testing::TempDir;

use super::{EvictLock, StoreEvictGuard};
use crate::store::Store;

pub(crate) const RELEASE_DEADLINE: Duration = Duration::from_secs(10);

pub(crate) fn evict_guard_once_idle(store: &Store) -> StoreEvictGuard {
    let start = Instant::now();
    loop {
        match store.try_evict_guard().unwrap() {
            EvictLock::Acquired(guard) => return guard,
            EvictLock::Busy if start.elapsed() < RELEASE_DEADLINE => {
                std::thread::sleep(Duration::from_millis(1));
            }
            other => panic!("expected the exclusive lock once every holder dropped: {other:?}"),
        }
    }
}

#[test]
fn overlapping_readers_share_one_lock_and_release_it_when_idle() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    let clone = store.clone();

    let first = store.read_guard().unwrap();
    let second = clone.read_guard().unwrap();
    let (Some(a), Some(b)) = (&first.file, &second.file) else {
        panic!("expected both guards to hold the OS lock");
    };
    assert!(
        std::sync::Arc::ptr_eq(a, b),
        "overlapping readers reopened the lock"
    );
    drop(first);
    assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    drop(second);

    assert!(
        store.held_read_lock.lock().unwrap().upgrade().is_none(),
        "the last reader kept the lock open"
    );
    drop(evict_guard_once_idle(&store));

    let third = store.read_guard().unwrap();
    assert!(third.is_locked());
    assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
}

#[cfg(unix)]
#[test]
fn readers_of_restricted_stores_still_exclude_the_evictor() {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    fs::create_dir_all(store.root().join("v2/packages")).unwrap();
    let chmod = |path: &std::path::Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    chmod(store.root(), 0o555);
    let privileged = fs::write(store.root().join("probe"), b"").is_ok();
    chmod(store.root(), 0o755);
    if privileged {
        return;
    }

    chmod(store.root(), 0o555);
    let guard = store.read_guard().unwrap();
    chmod(store.root(), 0o755);
    assert!(guard.is_locked());
    assert!(!store.lock_path().exists());
    assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    drop(guard);
    assert!(store.lock_path().is_file(), "the collector created it");

    chmod(&store.lock_path(), 0o444);
    chmod(store.root(), 0o111);
    let guard = store.read_guard().unwrap();
    chmod(store.root(), 0o755);
    chmod(&store.lock_path(), 0o644);
    assert!(guard.is_locked());
    assert!(matches!(store.try_evict_guard().unwrap(), EvictLock::Busy));
    drop(guard);

    std::fs::remove_file(store.lock_path()).unwrap();
    chmod(store.root(), 0o111);
    let result = store.read_guard();
    chmod(store.root(), 0o755);
    assert!(result.is_err(), "{result:?}");
}

#[test]
fn an_install_marks_the_store_as_used_once_a_second() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path().join("store"));
    let set_last_use = |at| {
        std::fs::File::options()
            .write(true)
            .open(store.lock_path())
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    drop(store.read_guard().unwrap());
    set_last_use(long_ago);
    let install = Store::new(store.root());
    drop(install.read_guard().unwrap());
    assert!(store.last_use().unwrap().elapsed().unwrap() < Duration::from_secs(1800));

    *install.marked_in_use.lock().unwrap() = Some(Instant::now() + Duration::from_secs(3600));
    set_last_use(long_ago);
    drop(install.read_guard().unwrap());
    assert_eq!(store.last_use(), Some(long_ago), "marked twice in a second");
}
