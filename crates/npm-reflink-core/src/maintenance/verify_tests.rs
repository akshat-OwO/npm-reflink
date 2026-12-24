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
    EntryProvenance, EntryStatus, MaintenanceError, RepairAction, VerifyOptions, verify_store,
};
use crate::{
    cacache::content_path,
    store::{
        EntryKind, Integrity, Provenance, RecordState, Store, TreeCopier,
        ensure_dir_owner_writable, remove_tree_force,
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
fn store_lock_and_check_lock_contention_are_reported() {
    let env = Env::new();
    let store = env.store();
    let integrity = Integrity::from_sha512_bytes([0x88; 64]);
    store
        .ingest_with(&integrity, |dst| fill_pkg(dst, "locked", "1.0.0", "ok\n"))
        .unwrap();

    let read_guard = store.read_guard().unwrap();
    assert!(matches!(
        verify_store(&store, &env.opts(false)),
        Err(MaintenanceError::Busy { .. })
    ));
    drop(read_guard);

    let check_lock = store.try_check_lock().unwrap();
    let read_only = verify_store(&store, &env.opts(false)).unwrap();
    assert!(read_only.new_records_unfiled);
    assert_eq!(read_only.no_record, 1);
    assert!(matches!(
        verify_store(&store, &env.opts(true)),
        Err(MaintenanceError::CheckBusy { .. })
    ));
    drop(check_lock);

    let _ = remove_tree_force(env.store_dir.path());
}
