use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_testing::TempDir;
use sha2::{Digest as _, Sha512};

use super::{
    EntryProvenance, EntryStatus, RepairAction, VerifyOptions, repair_lock::RepairLocks,
    verify_store,
};
use crate::{
    cacache::{content_path, sha1_content_path},
    integrity_lookup::{FoundIntegrity, IntegrityMemo, MemoKey, Sha1Digest},
    store::{
        EntryKind, Integrity, Provenance, RecordState, Store, TreeCopier, ensure_dir_owner_writable,
    },
};

struct WritableCopier;

impl TreeCopier for WritableCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
        crate::store::PlainCopier.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

struct Env {
    store_dir: TempDir,
    cache_dir: TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            store_dir: TempDir::new().unwrap(),
            cache_dir: TempDir::new().unwrap(),
        }
    }

    fn store(&self) -> Store {
        Store::new(self.store_dir.path())
    }

    fn writable_store(&self) -> Store {
        Store::with_copier(self.store_dir.path(), WritableCopier)
    }

    fn cacache(&self) -> PathBuf {
        self.cache_dir.path().join("_cacache")
    }

    fn opts(&self, repair: bool) -> VerifyOptions {
        VerifyOptions {
            repair,
            cacache_dirs: vec![self.cacache()],
            on_wait: || {},
        }
    }

    fn put_tarball(&self, name: &str, version: &str, body: &str) -> Integrity {
        let pkg_json = format!(r#"{{"name":"{name}","version":"{version}"}}"#);
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            for (rel, data) in [
                ("package/package.json", pkg_json.as_bytes()),
                ("package/index.js", body.as_bytes()),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, rel, data).unwrap();
            }
            builder.finish().unwrap();
        }
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&tar_bytes).unwrap();
        let bytes = gz.finish().unwrap();
        let digest: [u8; 64] = Sha512::digest(&bytes).into();
        let integrity = Integrity::from_sha512_bytes(digest);
        let path = content_path(&self.cacache(), &integrity);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        integrity
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = ensure_dir_owner_writable(self.store_dir.path());
    }
}

fn fill_pkg(dst: &Path, name: &str, version: &str, body: &str) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    fs::write(
        dst.join("package.json"),
        format!(r#"{{"name":"{name}","version":"{version}"}}"#),
    )?;
    fs::write(dst.join("index.js"), body)
}

fn overwrite_same_size(path: &Path, contents: &str) {
    let meta = fs::metadata(path).unwrap();
    let mtime = meta.modified().unwrap();
    let _ = ensure_dir_owner_writable(path.parent().unwrap());
    let _ = fs::remove_file(path);
    fs::write(path, contents).unwrap();
    fs::File::open(path).unwrap().set_modified(mtime).unwrap();
}

#[test]
fn missing_store_reports_zero_entries() {
    let tmp = TempDir::new().unwrap();
    let report = verify_store(
        &Store::new(tmp.path().join("absent")),
        &VerifyOptions {
            repair: false,
            cacache_dirs: Vec::new(),
            on_wait: || {},
        },
    )
    .unwrap();
    assert!(!report.store_exists);
    assert_eq!(report.checked, 0);
    assert_eq!(report.damaged, 0);
}

#[test]
fn files_new_records_and_reports_no_record_separately() {
    let env = Env::new();
    let store = env.store();
    let filed = Integrity::from_sha512_bytes([0x11; 64]);
    store
        .ingest_with(&filed, |dst| fill_pkg(dst, "filed", "1.0.0", "ok\n"))
        .unwrap();
    let orphan = Integrity::from_sha512_bytes([0x22; 64]);
    let orphan_dir = store.entry_path_of(&orphan, EntryKind::ReadOnly);
    fs::create_dir_all(&orphan_dir).unwrap();
    fill_pkg(&orphan_dir, "orphan", "0.1.0", "ok\n").unwrap();

    let report = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(report.checked, 2);
    assert_eq!(report.verified, 1);
    assert_eq!(report.no_record, 1);
    assert_eq!(report.damaged, 0);
    let orphan_entry = report
        .entries
        .iter()
        .find(|e| e.package.as_deref() == Some("orphan@0.1.0"))
        .unwrap();
    assert_eq!(orphan_entry.status, EntryStatus::NoRecord);

    let repaired = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(repaired.no_record, 1);
    assert!(orphan_dir.is_dir());
}

#[test]
fn detects_same_size_same_mtime_corruption_and_repairs_from_cache_dropping_builds() {
    let env = Env::new();
    let store = env.store();
    let integrity = env.put_tarball("good-pkg", "2.0.0", "module.exports = 1;\n");
    let entry = store
        .ingest_with(&integrity, |dst| {
            fill_pkg(dst, "good-pkg", "2.0.0", "module.exports = 1;\n")
        })
        .unwrap();
    let build_id = Integrity::from_sha512_bytes([0x33; 64]);
    let build = env
        .writable_store()
        .ingest_build(&build_id, |dst| fill_pkg(dst, "built", "1.0.0", "build\n"))
        .unwrap();
    store.file_new_records().unwrap();

    overwrite_same_size(&entry.path().join("index.js"), "module.exports = 9;\n");

    let check = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(check.damaged, 1);
    assert_eq!(check.unverified, 1);
    let damaged = check
        .entries
        .iter()
        .find(|e| e.package.as_deref() == Some("good-pkg@2.0.0"))
        .unwrap();
    assert_eq!(damaged.status, EntryStatus::Damaged);

    let repair = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(repair.damaged, 1);
    assert_eq!(repair.rebuilt, 1);
    assert!(repair.builds_dropped);
    assert!(!build.path().exists());
    assert_eq!(
        fs::read_to_string(entry.path().join("index.js")).unwrap(),
        "module.exports = 1;\n"
    );
    assert_eq!(store.logged_repairs().len(), 1);
    assert!(store.take_repair_notices().is_empty());

    let after = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(after.damaged, 0);
    assert_eq!(after.verified, 1);
}

#[test]
fn unhashed_tarball_entry_verifies_with_cache_and_is_unverified_without_cache() {
    let env = Env::new();
    let store = env.store();
    let integrity = env.put_tarball("cached-pkg", "1.2.3", "hello\n");
    let entry = store
        .ingest_tarball(&integrity, |dst, _| {
            fill_pkg(dst, "cached-pkg", "1.2.3", "hello\n")
        })
        .unwrap();
    store.file_new_records().unwrap();

    let with_cache = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(with_cache.verified, 1);
    assert_eq!(with_cache.unverified, 0);
    assert_eq!(with_cache.damaged, 0);

    let no_cache = verify_store(
        &store,
        &VerifyOptions {
            repair: false,
            cacache_dirs: Vec::new(),
            on_wait: || {},
        },
    )
    .unwrap();
    assert_eq!(no_cache.verified, 0);
    assert_eq!(no_cache.unverified, 1);
    assert_eq!(no_cache.damaged, 0);

    overwrite_same_size(&entry.path().join("index.js"), "evil!\n");
    let bad = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(bad.damaged, 1);
    assert_eq!(bad.rebuilt, 1);
    assert_eq!(
        fs::read_to_string(entry.path().join("index.js")).unwrap(),
        "hello\n"
    );
}

#[test]
fn damaged_entry_without_cache_is_removed_and_drops_builds() {
    let env = Env::new();
    let store = env.store();
    let integrity = Integrity::from_sha512_bytes([0x44; 64]);
    let entry = store
        .ingest_with(&integrity, |dst| fill_pkg(dst, "gone", "1.0.0", "abcdef\n"))
        .unwrap();
    let build_id = Integrity::from_sha512_bytes([0x45; 64]);
    let build = env
        .writable_store()
        .ingest_build(&build_id, |dst| fill_pkg(dst, "b", "1.0.0", "b\n"))
        .unwrap();
    store.file_new_records().unwrap();

    overwrite_same_size(&entry.path().join("index.js"), "XXXXXX\n");
    let report = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(report.damaged, 1);
    assert_eq!(report.removed, 1);
    assert_eq!(report.rebuilt, 0);
    assert!(report.builds_dropped);
    assert!(!entry.path().exists());
    assert!(!build.path().exists());
    assert_eq!(store.logged_repairs().len(), 1);
}

#[test]
fn adopted_record_is_reported_separately() {
    let env = Env::new();
    let store = env.store();
    let integrity = Integrity::from_sha512_bytes([0x55; 64]);
    let entry = store
        .ingest_with(&integrity, |dst| fill_pkg(dst, "old", "1.0.0", "old\n"))
        .unwrap();
    store.file_new_records().unwrap();
    let RecordState::Valid(mut record) = store.entry_record(&integrity, entry.kind()) else {
        panic!("expected valid record");
    };
    record.provenance = Provenance::Adopted;
    store.write_entry_record(&record, entry.kind()).unwrap();

    let report = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(report.verified, 1);
    assert_eq!(report.adopted, 1);
    assert_eq!(report.damaged, 0);
    assert_eq!(report.entries[0].provenance, Some(EntryProvenance::Adopted));
}

#[cfg(unix)]
#[test]
fn mode_only_change_is_not_damage_and_repair_keeps_execute_bit() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = Env::new();
    let store = env.store();
    let integrity = Integrity::from_sha512_bytes([0x66; 64]);
    let entry = store
        .ingest_with(&integrity, |dst| fill_pkg(dst, "binpkg", "1.0.0", "hi\n"))
        .unwrap();
    store.file_new_records().unwrap();
    let file = entry.path().join("index.js");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();

    let check = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(check.damaged, 0);
    assert_eq!(check.verified, 1);
    assert!(check.entries[0].mode_differs);
    assert!(!check.entries[0].mode_restored);

    let repaired = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(repaired.damaged, 0);
    assert_eq!(repaired.verified, 1);
    assert!(repaired.entries[0].mode_restored);
    let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode & 0o111, 0o111);
    assert_eq!(mode & 0o222, 0);
    assert_eq!(repaired.entries[0].repair, None);
}

#[test]
fn unhashed_build_with_changed_mtime_is_damaged_and_removed_on_repair() {
    let env = Env::new();
    let store = env.writable_store();
    let build_id = Integrity::from_sha512_bytes([0x77; 64]);
    let build = store
        .ingest_build(&build_id, |dst| fill_pkg(dst, "native", "1.0.0", "ok\n"))
        .unwrap();
    let file = build.path().join("index.js");
    let shifted = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::open(&file)
        .unwrap()
        .set_modified(shifted)
        .unwrap();

    let check = verify_store(&store, &env.opts(false)).unwrap();
    assert_eq!(check.damaged, 1);
    assert_eq!(check.entries[0].provenance, Some(EntryProvenance::Built));

    let repaired = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!(repaired.damaged, 1);
    assert_eq!(repaired.removed, 1);
    assert_eq!(repaired.rebuilt, 0);
    assert_eq!(repaired.entries[0].repair, Some(RepairAction::Removed));
    assert!(!build.path().exists());
}

#[test]
fn a_background_check_that_waits_does_not_stop_a_repair() {
    let env = Env::new();
    let store = env.store();
    let integrity = env.put_tarball("fresh", "1.0.0", "ok\n");
    let entry = store
        .ingest_tarball(&integrity, |dst, _| fill_pkg(dst, "fresh", "1.0.0", "ok\n"))
        .unwrap();
    overwrite_same_size(&entry.path().join("index.js"), "no\n");

    let check_lock = store.try_check_lock().unwrap();
    let report = verify_store(&store, &env.opts(true)).unwrap();
    assert!(report.new_records_unfiled);
    assert_eq!((report.damaged, report.rebuilt), (1, 1));
    assert_eq!(
        fs::read_to_string(entry.path().join("index.js")).unwrap(),
        "ok\n"
    );
    drop(check_lock);
}

#[test]
fn a_check_gives_way_to_an_install_instead_of_locking_it_out() {
    let env = Env::new();
    let store = env.store();
    let integrity = env.put_tarball("busy", "1.0.0", "ok\n");
    store
        .ingest_tarball(&integrity, |dst, _| fill_pkg(dst, "busy", "1.0.0", "ok\n"))
        .unwrap();

    let install = store.read_guard().unwrap();
    std::thread::scope(|scope| {
        let checking = scope.spawn(|| verify_store(&env.store(), &env.opts(true)));
        while store.new_records_path().exists() && !checking.is_finished() {
            std::thread::yield_now();
        }
        assert!(!checking.is_finished());
        drop(store.read_guard().unwrap());
        drop(install);
        assert_eq!(checking.join().unwrap().unwrap().verified, 1);
        assert!(store.last_use().unwrap().elapsed().unwrap() >= Duration::from_secs(1));
    });
}

fn unpacked(env: &Env, store: &Store) -> (Integrity, PathBuf) {
    let integrity = env.put_tarball("pkg", "1.0.0", "ok\n");
    let entry = store
        .ingest_tarball(&integrity, |dst, _| fill_pkg(dst, "pkg", "1.0.0", "ok\n"))
        .unwrap();
    (integrity, entry.path().join("index.js"))
}

fn status_of(store: &Store, env: &Env, repair: bool) -> (EntryStatus, Option<RepairAction>) {
    let report = verify_store(store, &env.opts(repair)).unwrap();
    let entry = report.entries.first().unwrap();
    (entry.status, entry.repair)
}

#[test]
fn hashes_are_saved_only_after_the_sync_and_a_rebuilt_entry_is_synced_again() {
    let env = Env::new();
    let store = env.store().in_boot(Some("11111111-aaaa"));
    drop(store.read_guard().unwrap());
    let (integrity, file) = unpacked(&env, &store);
    let has_hashes = || match store.entry_record(&integrity, EntryKind::ReadOnly) {
        RecordState::Valid(record) => record.has_every_hash(),
        _ => false,
    };
    assert_eq!(status_of(&store, &env, false).0, EntryStatus::Verified);
    assert!(!has_hashes());
    store.sync_new_entries().unwrap();
    assert!(!store.has_unsynced_entries());

    overwrite_same_size(&file, "no\n");
    let repaired = env.store().in_boot(Some("11111111-aaaa"));
    assert_eq!(
        status_of(&repaired, &env, true),
        (EntryStatus::Damaged, Some(RepairAction::Rebuilt))
    );
    assert!(repaired.has_unsynced_entries());

    repaired.sync_new_entries().unwrap();
    assert_eq!(status_of(&store, &env, false).0, EntryStatus::Verified);
    assert!(has_hashes());
}

#[test]
fn damage_is_found_whatever_the_record_and_the_npm_cache_lack() {
    type Break = fn(&Env, &Store, &Integrity);
    let without_record: Break = |_, store, integrity| {
        store.file_new_records().unwrap();
        fs::remove_file(store.entry_record_path(integrity, EntryKind::ReadOnly)).unwrap();
    };
    let recorded_as_found: Break = |env, store, integrity| {
        store.file_new_records().unwrap();
        fs::remove_file(store.entry_record_path(integrity, EntryKind::ReadOnly)).unwrap();
        let used = crate::store::Use {
            project: env.cache_dir.path(),
            before: SystemTime::now(),
        };
        store
            .check_entry(integrity, EntryKind::ReadOnly, &used, &|_, _| Ok(false))
            .unwrap();
        assert!(matches!(
            store.entry_record(integrity, EntryKind::ReadOnly),
            RecordState::Valid(record) if record.provenance == Provenance::Adopted
        ));
    };
    let cached_under_sha1: Break = |env, store, integrity| {
        let sha1 = Sha1Digest([7; 20]);
        let alias = sha1_content_path(&env.cacache(), &sha1.0);
        fs::create_dir_all(alias.parent().unwrap()).unwrap();
        fs::rename(content_path(&env.cacache(), integrity), alias).unwrap();
        let found = FoundIntegrity {
            sha512: *integrity,
            sha1: Some(sha1),
        };
        IntegrityMemo::new(store.root())
            .put(&MemoKey::Sha1(sha1), found)
            .unwrap();
    };
    for (case, prepare) in [
        ("no record", without_record),
        ("recorded as found", recorded_as_found),
        ("tarball cached under its SHA-1", cached_under_sha1),
    ] {
        let env = Env::new();
        let store = env.store();
        let (integrity, file) = unpacked(&env, &store);
        overwrite_same_size(&file, "no\n");
        prepare(&env, &store, &integrity);
        assert_eq!(
            status_of(&store, &env, true),
            (EntryStatus::Damaged, Some(RepairAction::Rebuilt)),
            "{case}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "ok\n", "{case}");
    }
}

#[cfg(unix)]
#[test]
fn a_missing_file_is_damage_although_the_cached_tarball_cannot_be_read() {
    let env = Env::new();
    let store = env.store();
    let (integrity, file) = unpacked(&env, &store);
    let tarball = content_path(&env.cacache(), &integrity);
    fs::remove_file(&tarball).unwrap();
    fs::create_dir(&tarball).unwrap();
    ensure_dir_owner_writable(file.parent().unwrap()).unwrap();
    fs::remove_file(&file).unwrap();
    assert_eq!(status_of(&store, &env, false).0, EntryStatus::Damaged);
}

#[cfg(unix)]
#[test]
fn a_saved_build_without_hashes_keeps_its_place_when_only_a_mode_changed() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = Env::new();
    let store = env.writable_store();
    let build = store
        .ingest_build(&Integrity::from_sha512_bytes([0x79; 64]), |dst| {
            fill_pkg(dst, "native", "1.0.0", "ok\n")
        })
        .unwrap();
    let file = build.path().join("index.js");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(status_of(&store, &env, true).0, EntryStatus::Unverified);
    assert!(build.path().exists());
}

fn save_build(store: &Store, seed: u8) -> PathBuf {
    let _install = store.read_guard().unwrap();
    store
        .ingest_build(&Integrity::from_sha512_bytes([seed; 64]), |dst| {
            fill_pkg(dst, "built", "1.0.0", "build\n")
        })
        .unwrap()
        .path()
        .to_path_buf()
}

#[test]
fn installs_go_on_while_saved_builds_are_looked_up_and_a_build_saved_then_is_dropped_too() {
    let env = Env::new();
    let store = env.writable_store();
    let (integrity, file) = unpacked(&env, &store);
    let before = save_build(&store, 0x81);
    let installing = env.writable_store();
    let during = installing.entry_path_of(
        &Integrity::from_sha512_bytes([0x82; 64]),
        EntryKind::Writable,
    );
    let mut locks = RepairLocks::new(&store, || {});

    let mut points = 0;
    let expected = during.clone();
    let pausing = crate::pause::at_points(move || {
        points += 1;
        if points == 2 {
            assert!(!installing.is_in_use());
            assert_eq!(save_build(&installing, 0x82), expected);
        }
        Ok(())
    });
    let lock = locks
        .lock_and_drop_builds(&(EntryKind::ReadOnly, integrity))
        .unwrap();
    drop(pausing);
    assert!(locks.has_dropped_builds());
    assert!(!before.exists() && !during.exists());
    assert!(file.exists());
    assert!(env.store().is_in_use());
    let deletes = std::rc::Rc::new(std::cell::Cell::new(0));
    let deleted = std::rc::Rc::clone(&deletes);
    let other = env.store();
    let _pausing = crate::pause::at_points(move || {
        assert!(!other.is_in_use());
        deleted.set(deleted.get() + 1);
        Ok(())
    });
    drop(lock);
    assert!(deletes.get() > 0);
}

#[cfg(unix)]
#[test]
fn a_repair_that_cannot_save_the_record_leaves_the_damage_and_fails() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = Env::new();
    let store = env.store();
    let (integrity, _) = unpacked(&env, &store);
    store.file_new_records().unwrap();
    let record = store.entry_record_path(&integrity, EntryKind::ReadOnly);
    fs::write(&record, "torn").unwrap();
    let shard = record.parent().unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    let report = verify_store(&store, &env.opts(true)).unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((report.damaged, report.rebuilt), (1, 0));
    assert!(report.has_failed());
}

#[test]
fn a_build_removed_by_another_process_does_not_stop_a_repair() {
    let env = Env::new();
    let store = env.writable_store();
    let (integrity, _) = unpacked(&env, &store);
    let removed = save_build(&store, 0x81);
    let last = save_build(&store, 0x82);
    let mut locks = RepairLocks::new(&store, || {});

    let mut points = 0;
    let (from, to) = (removed.clone(), env.cache_dir.path().join("removed"));
    let pausing = crate::pause::at_points(move || {
        points += 1;
        if points == 4 {
            ensure_dir_owner_writable(&from).unwrap();
            fs::rename(&from, &to).unwrap();
        }
        Ok(())
    });
    let lock = locks.lock_and_drop_builds(&(EntryKind::ReadOnly, integrity));
    drop(pausing);
    assert!(lock.is_some());
    assert!(env.cache_dir.path().join("removed").is_dir());
    assert!(!removed.exists() && !last.exists());
    assert!(locks.into_unmovable_builds().is_empty());
}

#[cfg(unix)]
#[test]
fn a_repair_fails_and_names_the_build_it_cannot_move_but_deletes_the_others() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = Env::new();
    let store = env.writable_store();
    let (_, file) = unpacked(&env, &store);
    let moved = save_build(&store, 0x81);
    let stuck = save_build(&store, 0x82);
    let moved_too = save_build(&store, 0x83);
    store.file_new_records().unwrap();
    let sound = fs::read_to_string(&file).unwrap();
    let damaged = "x".repeat(sound.len());
    overwrite_same_size(&file, &damaged);

    let shard = stuck.parent().unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    let failed = verify_store(&store, &env.opts(true)).unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((failed.damaged, failed.rebuilt, failed.removed), (1, 0, 0));
    assert!(failed.has_failed() && failed.builds_dropped);
    assert_eq!(failed.unmovable_builds, std::slice::from_ref(&stuck));
    assert!(!moved.exists() && !moved_too.exists() && stuck.exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), damaged);
    let left_over = |build: &Path| {
        fs::read_dir(build.parent().unwrap())
            .unwrap()
            .flatten()
            .count()
    };
    assert_eq!((left_over(&moved), left_over(&moved_too)), (0, 0));

    let repaired = verify_store(&store, &env.opts(true)).unwrap();
    assert_eq!((repaired.damaged, repaired.rebuilt), (1, 1));
    assert!(!repaired.has_failed() && repaired.unmovable_builds.is_empty());
    assert!(!stuck.exists());
    assert_eq!(fs::read_to_string(&file).unwrap(), sound);
}
