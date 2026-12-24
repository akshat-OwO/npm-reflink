use std::time::{Duration, Instant, SystemTime};

use npm_reflink_testing::TempDir;

use super::{gc::retire_entry, *};
use crate::{
    store::{LRU_TOUCH_INTERVAL, StoreEntry},
    store_lock::tests::RELEASE_DEADLINE,
};

fn collect_garbage(store: &Store, opts: &GcOptions) -> Result<GcReport, MaintenanceError> {
    let start = Instant::now();
    loop {
        match super::collect_garbage(store, opts) {
            Err(MaintenanceError::Busy { .. }) if start.elapsed() < RELEASE_DEADLINE => {
                std::thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}

fn integrity(seed: u8) -> Integrity {
    let mut digest = [0u8; 64];
    for (i, b) in digest.iter_mut().enumerate() {
        *b = seed.wrapping_add(i as u8);
    }
    Integrity::from_sha512_bytes(digest)
}

fn ingest(store: &Store, seed: u8, name: &str) -> StoreEntry {
    store
        .ingest_with(&integrity(seed), |dst| {
            fs::create_dir_all(dst.join("lib"))?;
            fs::write(
                dst.join("package.json"),
                format!(r#"{{"name":"{name}","version":"1.0.{seed}"}}"#),
            )?;
            fs::write(dst.join("lib/index.js"), vec![b'x'; 1000])
        })
        .unwrap()
}

fn set_mtime(path: &Path, when: SystemTime) {
    fs::File::open(path).unwrap().set_modified(when).unwrap();
}

fn days(n: u64) -> Duration {
    Duration::from_secs(n * 86_400)
}

#[test]
fn gc_older_than_reads_the_throttled_last_use() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path());
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let now = UNIX_EPOCH + Duration::from_secs(secs);
    let mins = |n: u64| Duration::from_secs(n * 60);
    let throttled = ingest(&store, 1, "throttled");
    let rewritten = ingest(&store, 2, "rewritten");
    set_mtime(throttled.path(), now - mins(30));
    set_mtime(rewritten.path(), now - mins(40));

    let install_at = now - mins(21);
    assert!(mins(9) < LRU_TOUCH_INTERVAL);
    let dry_run = |older_than| {
        let opts = GcOptions {
            older_than,
            now,
            dry_run: true,
        };
        let report = collect_garbage(&store, &opts).unwrap();
        report
            .removed
            .iter()
            .map(|e| e.integrity)
            .collect::<Vec<_>>()
    };
    for (seed, written) in [(1, false), (2, true)] {
        let entry = store.lookup(&integrity(seed)).unwrap();
        assert_eq!(store.touch_at(&entry, install_at).unwrap(), written);
    }

    assert_eq!(dry_run(mins(21)), Vec::<Integrity>::new());
    assert_eq!(dry_run(mins(20)), Vec::<Integrity>::new());
    assert_eq!(
        dry_run(mins(20) - Duration::from_secs(1)),
        vec![integrity(1)]
    );
    assert_eq!(
        dry_run(mins(11) - Duration::from_secs(1)),
        vec![integrity(1), integrity(2)]
    );
    assert_eq!(dry_run(Duration::ZERO), vec![integrity(1), integrity(2)]);

    let record = |seed| store.entry_record_path(&integrity(seed), EntryKind::ReadOnly);
    store.file_new_records().unwrap();
    fs::create_dir_all(record(9).parent().unwrap()).unwrap();
    fs::copy(record(1), record(9)).unwrap();
    ingest(&store, 5, "just installed");
    assert!(!record(5).exists());
    let report = collect_garbage(
        &store,
        &GcOptions {
            older_than: mins(20) - Duration::from_secs(1),
            now,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.removed.len(), 1);
    assert!(!throttled.path().exists());
    assert!(rewritten.path().is_dir());
    assert!(!record(1).exists(), "an evicted entry leaves no record");
    assert!(record(2).is_file());
    assert!(!record(9).exists(), "a record without an entry goes too");
    assert!(record(5).is_file(), "gc files the records installs logged");
    assert!(!store.root().join("v2/new-records").exists());
}

#[test]
fn gc_keeps_recent_staging_even_with_an_old_mtime() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path());
    let now = SystemTime::now();
    let entry = ingest(&store, 3, "pkg");
    let staging = entry
        .path()
        .parent()
        .unwrap()
        .join(format!("{STAGING_PREFIX}in-progress"));
    fs::create_dir(&staging).unwrap();
    set_mtime(&staging, now - days(3));

    let report = collect_garbage(
        &store,
        &GcOptions {
            older_than: days(30),
            now,
            dry_run: false,
        },
    )
    .unwrap();
    if cfg!(unix) {
        assert!(report.stale_staging.is_empty());
        assert!(staging.is_dir());
    }
    assert!(entry.path().is_dir());
}

#[test]
fn gc_deletes_compile_caches_that_gained_nothing_within_the_age() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path());
    ingest(&store, 4, "pkg");
    let now = SystemTime::now();
    let caches = tmp.path().join(STORE_VERSION_DIR).join(COMPILE_CACHE_DIR);
    let [old_node, node] = ["v22.0.0-x64-1-1000", "v26.0.0-x64-2-1000"].map(|name| {
        let cache = caches.join(name);
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("0a1b2c3d"), [b'x'; 100]).unwrap();
        cache
    });
    set_mtime(&old_node, now - days(31));
    let task = caches.join("4d5e6f70.json");
    fs::write(&task, "{}").unwrap();

    for dry_run in [true, false] {
        let opts = GcOptions {
            older_than: days(30),
            now,
            dry_run,
        };
        let report = collect_garbage(&store, &opts).unwrap();
        assert_eq!(
            report.removed_compile_caches,
            std::slice::from_ref(&old_node)
        );
        assert_eq!(report.removed_bytes, 100);
        assert_eq!(old_node.exists(), dry_run);
        assert!(node.join("0a1b2c3d").exists() && task.exists());
    }
}

#[cfg(unix)]
#[test]
fn gc_never_follows_symlinks_out_of_the_store() {
    let tmp = TempDir::new().unwrap();
    let outside = tmp.path().join("outside");
    fs::create_dir_all(outside.join("keep")).unwrap();
    fs::write(outside.join("keep/file"), "precious").unwrap();

    let store = Store::new(tmp.path().join("store"));
    let entry = ingest(&store, 4, "pkg");
    let shard = entry.path().parent().unwrap().to_path_buf();
    let now = SystemTime::now();
    set_mtime(entry.path(), now - days(90));

    let fake_entry = shard.join("f".repeat(126));
    std::os::unix::fs::symlink(&outside, &fake_entry).unwrap();
    std::os::unix::fs::symlink(&outside, shard.join(format!("{STAGING_PREFIX}link"))).unwrap();
    std::os::unix::fs::symlink(&outside, store.entries_dir().join("ff")).unwrap();
    let staging = shard.join(format!("{STAGING_PREFIX}old"));
    fs::create_dir(&staging).unwrap();
    std::os::unix::fs::symlink(&outside, staging.join("escape")).unwrap();

    let report = collect_garbage(
        &store,
        &GcOptions {
            older_than: days(30),
            now: now + Duration::from_secs(2 * 3600),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.stale_staging, vec![staging.clone()]);
    assert_eq!(
        fs::read_to_string(outside.join("keep/file")).unwrap(),
        "precious"
    );
    assert!(fs::symlink_metadata(&fake_entry).unwrap().is_symlink());
}

struct WritableCopier;

impl crate::store::TreeCopier for WritableCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        crate::store::PlainCopier.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

#[test]
fn retire_entry_restores_touched_entry_and_reseals_it() {
    let read_only_tmp = TempDir::new().unwrap();
    let writable_tmp = TempDir::new().unwrap();
    let stores = [
        (Store::new(read_only_tmp.path()), 0o555),
        (
            Store::with_copier(writable_tmp.path(), WritableCopier),
            0o755,
        ),
    ];
    for (store, sealed_mode) in stores {
        let now = SystemTime::now();
        let entry = ingest(&store, 0x52, "touched-in-flight");
        assert_eq!(entry.kind() == EntryKind::Writable, sealed_mode == 0o755);
        let old_time = now - days(40);
        let touched_time = now - days(1);
        set_mtime(entry.path(), touched_time);

        let info = EntryInfo {
            integrity: *entry.integrity(),
            path: entry.path().to_path_buf(),
            kind: entry.kind(),
            legacy: false,
            last_used: old_time,
        };
        let cutoff = now - days(30);
        let retired = retire_entry(&info, cutoff).unwrap();
        assert!(retired.is_none(), "touched entry must be restored");
        assert!(entry.path().is_dir());

        let mtime_after = fs::symlink_metadata(entry.path())
            .unwrap()
            .modified()
            .unwrap();
        assert!(
            mtime_after >= cutoff,
            "chmod and rename round-trip must preserve the recent mtime"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::symlink_metadata(entry.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, sealed_mode,
                "restored Store Entry must get its published root mode back"
            );
        }

        let shard = entry.path().parent().unwrap();
        assert_eq!(sorted_real_dirs(shard).unwrap().len(), 1);

        set_mtime(entry.path(), old_time);
        let tombstone = retire_entry(&info, cutoff).unwrap().unwrap();
        remove_tree_force(&tombstone).unwrap();
        assert!(store.lookup(entry.integrity()).is_none());
    }
}

#[test]
fn gc_collects_expired_read_only_and_writable_entries_in_mixed_store() {
    let tmp = TempDir::new().unwrap();
    let ro_store = Store::new(tmp.path());
    let rw_store = Store::with_copier(tmp.path(), WritableCopier);
    let now = SystemTime::now();

    let ro_old = ingest(&ro_store, 0x61, "ro-old");
    let ro_fresh = ingest(&ro_store, 0x62, "ro-fresh");
    let rw_old = ingest(&rw_store, 0x63, "rw-old");
    let rw_fresh = ingest(&rw_store, 0x64, "rw-fresh");
    assert_eq!(ro_old.kind(), EntryKind::ReadOnly);
    assert_eq!(ro_fresh.kind(), EntryKind::ReadOnly);
    assert_eq!(rw_old.kind(), EntryKind::Writable);
    assert_eq!(rw_fresh.kind(), EntryKind::Writable);

    let migrated_ro = ingest(&ro_store, 0x65, "migrated");
    let migrated_rw = rw_store.migrate(&migrated_ro).unwrap();
    assert_eq!(migrated_rw.kind(), EntryKind::Writable);

    set_mtime(ro_old.path(), now - days(40));
    set_mtime(rw_old.path(), now - days(35));
    set_mtime(ro_fresh.path(), now - days(2));
    set_mtime(rw_fresh.path(), now - days(1));
    set_mtime(migrated_ro.path(), now - days(45));
    set_mtime(migrated_rw.path(), now - days(1));

    let stale = [
        ro_store.entries_dir().join("61").join(".tmp-killed-ingest"),
        rw_store
            .writable_entries_dir()
            .join("63")
            .join(".tmp-killed-migration"),
        rw_store.writable_entries_dir().join(".tmp-probe-killed"),
        ro_store.trash_dir().join(".tmp-del-reaper-killed"),
    ];
    for dir in &stale {
        fs::create_dir_all(dir.join("0").join("lib")).unwrap();
        set_mtime(dir, now - days(1));
    }

    let recorded = [&ro_old, &ro_fresh, &rw_old, &rw_fresh, &migrated_ro].map(|entry| {
        (
            *entry.integrity(),
            entry.integrity() == ro_fresh.integrity(),
        )
    });
    ro_store.record_install_scripts(&recorded).unwrap();

    let usage_before = usage(&ro_store).unwrap();
    assert_eq!(usage_before.entries, 6);
    assert_eq!(usage_before.writable_entries, 3);
    assert_eq!(usage_before.staging_dirs, 4);

    let report = collect_garbage(
        &ro_store,
        &GcOptions {
            older_than: days(30),
            now: now + Duration::from_secs(2 * 3600),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!(report.removed.len(), 3);
    assert_eq!(report.kept, 3);
    assert!(!ro_old.path().exists());
    assert!(!rw_old.path().exists());
    assert!(!migrated_ro.path().exists());
    assert!(ro_fresh.path().is_dir());
    assert!(rw_fresh.path().is_dir());
    assert_eq!(
        ro_store.lookup(migrated_rw.integrity()).unwrap(),
        migrated_rw
    );
    let record = ro_store
        .read_install_script_record(&recorded.iter().map(|(integrity, _)| *integrity).collect())
        .unwrap();
    assert_eq!(record.len(), 3, "gc drops the records of removed entries");
    assert_eq!(record.get(ro_fresh.integrity()), Some(true));
    assert_eq!(record.get(rw_fresh.integrity()), Some(false));
    assert_eq!(
        record.get(migrated_rw.integrity()),
        Some(false),
        "a removed read-only copy keeps the record of its surviving writable copy"
    );
    let mut stale_removed = report.stale_staging.clone();
    stale_removed.sort();
    let mut stale_expected = stale.to_vec();
    stale_expected.sort();
    assert_eq!(stale_removed, stale_expected);
    assert!(stale.iter().all(|dir| !dir.exists()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(ro_fresh.path()), 0o555);
        assert_eq!(mode(rw_fresh.path()), 0o755);
    }
}

#[test]
fn gc_removes_what_a_killed_worker_left_in_the_git_memo() {
    let tmp = TempDir::new().unwrap();
    let store = Store::new(tmp.path());
    let memo = store.root().join(STORE_VERSION_DIR).join(GIT_MEMO_DIR_NAME);
    fs::create_dir_all(memo.join("ab")).unwrap();
    let kept = [memo.join("hmac-key"), memo.join("ab/record")];
    let left = [
        memo.join(format!("{STAGING_PREFIX}1-0-hmac-key")),
        memo.join(format!("ab/{STAGING_PREFIX}1-0-record")),
    ];
    for file in kept.iter().chain(&left) {
        fs::write(file, "").unwrap();
    }
    let run = |now| {
        let options = GcOptions {
            older_than: days(30),
            now,
            dry_run: false,
        };
        let mut removed = collect_garbage(&store, &options).unwrap().stale_staging;
        removed.sort();
        removed
    };
    let now = SystemTime::now();
    assert!(run(now).is_empty());
    assert_eq!(run(now + STALE_STAGING_AGE * 2), left);
    assert!(kept.iter().all(|file| file.exists()));
    assert!(left.iter().all(|file| !file.exists()));
}
