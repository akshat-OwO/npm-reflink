use std::{
    collections::BTreeSet,
    io::Write as _,
    sync::{Barrier, atomic::AtomicUsize},
    thread,
};

use tempfile::TempDir;

use super::{integrity::SHA512_DIGEST_LEN, *};

struct TestStore {
    _temp: TempDir,
    store: Store,
}

impl TestStore {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let store = Store::new(temp.path());
        Self { _temp: temp, store }
    }

    fn with_copier(copier: impl TreeCopier + 'static) -> Self {
        let temp = TempDir::new().unwrap();
        let store = Store::with_copier(temp.path(), copier);
        Self { _temp: temp, store }
    }
}

impl Drop for TestStore {
    fn drop(&mut self) {
        let _ = remove_tree_force(self._temp.path());
    }
}

fn staging_leftovers(store: &Store) -> Vec<PathBuf> {
    [store.entries_dir(), store.writable_entries_dir()]
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flat_map(|shard| fs::read_dir(shard.unwrap().path()).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(STAGING_PREFIX))
        })
        .collect()
}

fn sample_digest(seed: u8) -> [u8; SHA512_DIGEST_LEN] {
    let mut bytes = [0u8; SHA512_DIGEST_LEN];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = seed.wrapping_add(i as u8);
    }
    bytes
}

fn sample_integrity(seed: u8) -> Integrity {
    Integrity::from_sha512_bytes(sample_digest(seed))
}

fn create_sample_package(root: &Path, name: &str) {
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("package.json"),
        format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
    )
    .unwrap();
    fs::write(root.join("lib/index.js"), "module.exports = 42;\n").unwrap();
    let bin_path = root.join("bin/cli.js");
    fs::write(&bin_path, "#!/usr/bin/env node\nconsole.log('hi');\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("../lib/index.js", root.join("bin/link-index.js")).unwrap();
    }
}

#[test]
fn concurrent_ingest_produces_one_entry_and_no_leftover_tmp() {
    struct BarrierCopier {
        barrier: Arc<Barrier>,
        calls: Arc<AtomicUsize>,
    }

    impl TreeCopier for BarrierCopier {
        fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.barrier.wait();
            PlainCopier.copy_tree(src, dst)
        }
    }

    let barrier = Arc::new(Barrier::new(2));
    let calls = Arc::new(AtomicUsize::new(0));
    let test_store = TestStore::with_copier(BarrierCopier {
        barrier,
        calls: Arc::clone(&calls),
    });

    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "concurrent-pkg");
    let integrity = sample_integrity(0x7f);

    let store_a = test_store.store.clone();
    let store_b = test_store.store.clone();
    let src_a = src_dir.path().to_path_buf();
    let src_b = src_dir.path().to_path_buf();

    let t1 = thread::spawn(move || store_a.ingest_dir(&integrity, &src_a));
    let t2 = thread::spawn(move || store_b.ingest_dir(&integrity, &src_b));

    let entry_a = t1.join().unwrap().unwrap();
    let entry_b = t2.join().unwrap().unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(entry_a, entry_b);

    let shard_dir = entry_a.path().parent().unwrap();
    let entries = fs::read_dir(shard_dir)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().is_dir());
    assert_eq!(entries.count(), 1);

    assert!(staging_leftovers(&test_store.store).is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::symlink_metadata(entry_a.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o555);
    }
}

#[test]
fn ingest_rejects_non_directory_and_escaping_symlinks_without_leftovers() {
    let test_store = TestStore::new();
    let temp = TempDir::new().unwrap();
    let file_path = temp.path().join("not-a-dir");
    fs::write(&file_path, "nope").unwrap();

    let integrity = sample_integrity(0xb0);
    let err = test_store
        .store
        .ingest_dir(&integrity, &file_path)
        .unwrap_err();
    assert!(matches!(err, StoreError::SourceNotDirectory { .. }));

    #[cfg(unix)]
    {
        let bad_rel = temp.path().join("bad-rel");
        fs::create_dir_all(bad_rel.join("sub")).unwrap();
        std::os::unix::fs::symlink("../../outside", bad_rel.join("sub/escape")).unwrap();
        let err = test_store
            .store
            .ingest_dir(&integrity, &bad_rel)
            .unwrap_err();
        assert!(matches!(err, StoreError::UnsafeSymlink { .. }));
        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());

        let bad_abs = temp.path().join("bad-abs");
        fs::create_dir_all(&bad_abs).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", bad_abs.join("abs")).unwrap();
        let err = test_store
            .store
            .ingest_dir(&integrity, &bad_abs)
            .unwrap_err();
        assert!(matches!(err, StoreError::UnsafeSymlink { .. }));
        assert!(staging_leftovers(&test_store.store).is_empty());
    }
}

#[cfg(unix)]
#[test]
fn ingest_rejects_chained_and_dangling_symlinks() {
    let test_store = TestStore::new();
    let temp = TempDir::new().unwrap();
    let integrity = sample_integrity(0xb1);

    let chained = temp.path().join("chained");
    fs::create_dir_all(chained.join("sub")).unwrap();
    std::os::unix::fs::symlink("..", chained.join("sub/back")).unwrap();
    std::os::unix::fs::symlink("sub/back/..", chained.join("escape")).unwrap();
    let err = test_store
        .store
        .ingest_dir(&integrity, &chained)
        .unwrap_err();
    assert!(
        matches!(err, StoreError::UnsafeSymlink { ref link, .. } if link.ends_with("escape")),
        "{err}"
    );

    let dangling = temp.path().join("dangling");
    fs::create_dir_all(&dangling).unwrap();
    std::os::unix::fs::symlink("missing.js", dangling.join("link")).unwrap();
    let err = test_store
        .store
        .ingest_dir(&integrity, &dangling)
        .unwrap_err();
    assert!(matches!(err, StoreError::UnsafeSymlink { .. }), "{err}");

    assert!(test_store.store.lookup(&integrity).is_none());
    assert!(staging_leftovers(&test_store.store).is_empty());
}

#[test]
fn lookup_reseals_interrupted_writable_entry_root() {
    let test_store = TestStore::new();
    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "interrupted-publish");
    let integrity = sample_integrity(0xb3);
    let entry = test_store
        .store
        .ingest_dir(&integrity, src_dir.path())
        .unwrap();

    ensure_dir_owner_writable(entry.path()).unwrap();
    let before = fs::symlink_metadata(entry.path()).unwrap();
    assert!(
        !is_dir_read_only(&before),
        "entry root should start unsealed for the recovery test"
    );

    let recovered = test_store
        .store
        .lookup(&integrity)
        .expect("lookup should recover and seal an interrupted writable entry root");
    assert_eq!(recovered, entry);

    let after = fs::symlink_metadata(recovered.path()).unwrap();
    assert!(
        is_dir_read_only(&after),
        "lookup must seal the entry root before returning a cache hit"
    );
}

#[cfg(unix)]
struct WritableCopier;

#[cfg(unix)]
impl TreeCopier for WritableCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PlainCopier.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
fn demote_to_legacy(store: &Store) {
    for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
        if store.entries_dir_of(kind).exists() {
            fs::rename(
                store.entries_dir_of(kind),
                store.legacy_entries_dir_of(kind),
            )
            .unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn lookup_adopts_legacy_entries_without_execute_bits_and_keeps_legacy_for_active_readers() {
    use std::os::unix::fs::PermissionsExt as _;

    for writable in [false, true] {
        let test_store = if writable {
            TestStore::with_copier(WritableCopier)
        } else {
            TestStore::new()
        };
        let store = &test_store.store;
        let src_dir = TempDir::new().unwrap();
        create_sample_package(src_dir.path(), "plain");
        let bin = src_dir.path().join("bin/cli.js");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).unwrap();
        let integrity = sample_integrity(0x71);
        let entry = store.ingest_dir(&integrity, src_dir.path()).unwrap();
        let kind = entry.kind();
        assert_eq!(kind == EntryKind::Writable, writable);
        demote_to_legacy(store);
        let legacy = store
            .legacy_entries_dir_of(kind)
            .join(&integrity.hex()[..2])
            .join(&integrity.hex()[2..]);

        let _reader_guard = store.read_guard().unwrap();
        let adopted = store.lookup(&integrity).expect("adopted");
        assert_eq!(adopted.kind(), kind);
        assert_eq!(adopted.path(), store.entry_path_of(&integrity, kind));
        assert!(
            legacy.is_dir(),
            "legacy entry must stay available to active older readers until gc"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("lib/index.js")).unwrap(),
            fs::read_to_string(adopted.path().join("lib/index.js")).unwrap()
        );
        assert_eq!(
            mode_of(adopted.path()),
            if writable { 0o755 } else { 0o555 }
        );
        assert_eq!(
            mode_of(&adopted.path().join("bin/cli.js")),
            if writable { 0o644 } else { 0o444 }
        );
        assert_eq!(store.lookup(&integrity), Some(adopted));
    }
}

#[cfg(unix)]
#[test]
fn lookup_ignores_legacy_entries_with_execute_bits_unless_the_git_memo_names_them() {
    let test_store = TestStore::new();
    let store = &test_store.store;
    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "exe");
    let (bin, git) = (sample_integrity(0x72), sample_integrity(0x73));
    store.ingest_dir(&bin, src_dir.path()).unwrap();
    store.ingest_dir(&git, src_dir.path()).unwrap();
    demote_to_legacy(store);
    crate::integrity_lookup::write_record(
        &store.root().join(STORE_VERSION_DIR).join("git"),
        "git-key",
        &git.to_sri(),
    )
    .unwrap();

    assert!(store.lookup(&bin).is_none());
    assert!(store.legacy_entry_path(&bin).is_dir(), "left for gc");
    let fresh = store.ingest_dir(&bin, src_dir.path()).unwrap();
    assert_eq!(fresh.path(), store.entry_path(&bin));
    assert!(store.legacy_entry_path(&bin).is_dir());

    let adopted = store.lookup(&git).expect("adopted");
    assert_eq!(adopted.path(), store.entry_path(&git));
    assert_eq!(mode_of(&adopted.path().join("bin/cli.js")), 0o555);
    assert!(
        store.legacy_entry_path(&git).is_dir(),
        "legacy entry stays for active older readers until gc"
    );
}

#[cfg(unix)]
#[test]
fn lookup_never_adopts_through_a_symlinked_legacy_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let test_store = TestStore::new();
    let store = &test_store.store;
    let outside = TempDir::new().unwrap();
    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "outside");
    fs::set_permissions(
        src_dir.path().join("bin/cli.js"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let integrity = sample_integrity(0x74);
    let hex = integrity.hex();
    let target = outside.path().join(&hex[..2]).join(&hex[2..]);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    PlainCopier.copy_tree(src_dir.path(), &target).unwrap();
    fs::create_dir_all(store.root().join(STORE_VERSION_DIR)).unwrap();
    std::os::unix::fs::symlink(
        outside.path(),
        store.legacy_entries_dir_of(EntryKind::ReadOnly),
    )
    .unwrap();

    assert!(store.lookup(&integrity).is_none());
    assert!(target.is_dir());
}

#[cfg(unix)]
#[test]
fn ingest_rejects_special_files() {
    for writable in [false, true] {
        let test_store = if writable {
            TestStore::with_copier(WritableCopier)
        } else {
            TestStore::new()
        };
        let integrity = sample_integrity(0xc5);
        let err = test_store
            .store
            .ingest_with(&integrity, |dst| {
                create_sample_package(dst, "special");
                let status = std::process::Command::new("mkfifo")
                    .arg(dst.join("lib/fifo"))
                    .status()?;
                assert!(status.success(), "mkfifo failed: {status}");
                Ok(())
            })
            .unwrap_err();
        assert!(
            matches!(err, StoreError::UnsupportedFileType { ref path, .. } if path.ends_with("lib/fifo")),
            "{err}"
        );
        assert!(test_store.store.lookup(&integrity).is_none());
        assert!(staging_leftovers(&test_store.store).is_empty());
    }
}

#[cfg(unix)]
#[test]
fn lookup_and_publication_reject_symlinked_layout_directories() {
    let outside = TempDir::new().unwrap();
    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "outside");
    let integrity = sample_integrity(0xc6);
    let hex = integrity.hex();
    let shard = &hex[..2];
    let rest = &hex[2..];

    let outside_shard = outside.path().join("shard-target");
    fs::create_dir_all(outside_shard.join(rest)).unwrap();
    PlainCopier
        .copy_tree(src_dir.path(), &outside_shard.join(rest).join("inner"))
        .unwrap();
    let store1 = TestStore::with_copier(WritableCopier);
    fs::create_dir_all(store1.store.writable_entries_dir()).unwrap();
    std::os::unix::fs::symlink(
        &outside_shard,
        store1.store.writable_entries_dir().join(shard),
    )
    .unwrap();
    assert!(store1.store.lookup(&integrity).is_none());
    let err = store1
        .store
        .ingest_dir(&integrity, src_dir.path())
        .unwrap_err();
    assert!(matches!(err, StoreError::CreateDir { .. }), "{err}");

    let outside_ns = outside.path().join("ns-target");
    fs::create_dir_all(outside_ns.join(shard)).unwrap();
    PlainCopier
        .copy_tree(src_dir.path(), &outside_ns.join(shard).join(rest))
        .unwrap();
    let store2 = TestStore::with_copier(WritableCopier);
    fs::create_dir_all(store2.store.root().join(STORE_VERSION_DIR)).unwrap();
    std::os::unix::fs::symlink(&outside_ns, store2.store.writable_entries_dir()).unwrap();
    assert!(store2.store.lookup(&integrity).is_none());
    assert!(!store2.store.publishes_writable_entries());

    let outside_v2 = outside.path().join("v2-target");
    fs::create_dir_all(outside_v2.join(WRITABLE_ENTRIES_DIR).join(shard)).unwrap();
    PlainCopier
        .copy_tree(
            src_dir.path(),
            &outside_v2.join(WRITABLE_ENTRIES_DIR).join(shard).join(rest),
        )
        .unwrap();
    let store3 = TestStore::with_copier(WritableCopier);
    std::os::unix::fs::symlink(&outside_v2, store3.store.root().join(STORE_VERSION_DIR)).unwrap();
    assert!(store3.store.lookup(&integrity).is_none());
    assert!(!store3.store.publishes_writable_entries());
    let err = store3
        .store
        .ingest_dir(&integrity, src_dir.path())
        .unwrap_err();
    assert!(matches!(err, StoreError::CreateDir { .. }), "{err}");
}

#[cfg(unix)]
struct BarrierMigrator {
    barrier: Arc<Barrier>,
}

#[cfg(unix)]
impl TreeCopier for BarrierMigrator {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PlainCopier.copy_tree(src, dst)
    }

    fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PlainCopier.copy_tree(src, dst)?;
        self.barrier.wait();
        Ok(())
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

#[cfg(unix)]
#[test]
fn concurrent_migrations_publish_one_writable_entry() {
    const THREADS: usize = 4;
    let temp = TempDir::new().unwrap();
    let src_dir = TempDir::new().unwrap();
    create_sample_package(src_dir.path(), "race");
    let integrity = sample_integrity(0xd3);
    let read_only = Store::new(temp.path())
        .ingest_dir(&integrity, src_dir.path())
        .unwrap();
    let barrier = Arc::new(Barrier::new(THREADS));
    let results: Vec<StoreEntry> = thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let store = Store::with_copier(
                    temp.path(),
                    BarrierMigrator {
                        barrier: Arc::clone(&barrier),
                    },
                );
                let read_only = read_only.clone();
                scope.spawn(move || store.migrate(&read_only).unwrap())
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let store = Store::new(temp.path());
    let published = store.lookup(&integrity).unwrap();
    assert_eq!(published.kind(), EntryKind::Writable);
    assert!(results.iter().all(|entry| *entry == published));
    assert!(staging_leftovers(&store).is_empty());
    assert!(read_only.path().is_dir());
    let _ = remove_tree_force(temp.path());
}

#[test]
fn park_for_deletion_and_remove_trash_entry_reject_unsafe_inputs() {
    let test_store = TestStore::new();
    let parent = test_store._temp.path();
    let file = parent.join("not-a-dir");
    fs::write(&file, "hello").unwrap();
    assert_eq!(
        test_store
            .store
            .park_for_deletion(&file)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    let trash_dir = test_store.store.trash_dir();
    fs::create_dir_all(&trash_dir).unwrap();
    let outside = parent.join("keep-me");
    fs::create_dir_all(&outside).unwrap();

    for bad in [
        "../keep-me",
        ".tmp-del-ok/../keep-me",
        ".tmp-del-ok/child",
        ".tmp-del-ok\\child",
        "not-prefixed",
        ".",
        "..",
    ] {
        let err = test_store
            .store
            .remove_trash_entry(OsStr::new(bad))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}");
    }
    assert!(outside.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let link_entry = trash_dir.join(".tmp-del-symlink");
        symlink(&outside, &link_entry).unwrap();
        let err = test_store
            .store
            .remove_trash_entry(OsStr::new(".tmp-del-symlink"))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(outside.is_dir());
        fs::remove_file(&link_entry).unwrap();

        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&trash_dir, fs::Permissions::from_mode(0o755)).unwrap();
            let private_displaced = parent.join("private-displaced");
            fs::create_dir_all(&private_displaced).unwrap();
            assert_eq!(
                test_store
                    .store
                    .park_for_deletion(&private_displaced)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
            assert!(private_displaced.is_dir());
        }

        fs::remove_dir(&trash_dir).unwrap();
        symlink(&outside, &trash_dir).unwrap();
        let displaced = parent.join("displaced-2");
        fs::create_dir_all(&displaced).unwrap();
        assert_eq!(
            test_store
                .store
                .park_for_deletion(&displaced)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(displaced.is_dir());
        assert_eq!(
            test_store
                .store
                .remove_trash_entry(OsStr::new(".tmp-del-anything"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(outside.is_dir());
    }
}

#[cfg(unix)]
#[test]
fn remove_trash_entry_succeeds_when_the_final_pass_removes_what_children_could_not() {
    use std::os::unix::fs::PermissionsExt as _;

    let test_store = TestStore::new();
    let displaced = test_store._temp.path().join("displaced");
    fs::create_dir_all(displaced.join("pkg")).unwrap();
    fs::write(displaced.join("pkg/index.js"), "x").unwrap();
    let name = test_store.store.park_for_deletion(&displaced).unwrap();
    let parked = test_store.store.trash_dir().join(&name);
    fs::set_permissions(&parked, fs::Permissions::from_mode(0o600)).unwrap();

    test_store.store.remove_trash_entry(&name).unwrap();
    assert!(!parked.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn park_for_deletion_rejects_macos_acl_on_new_and_existing_trash_dir() {
    use std::process::Command;

    let inherited = TestStore::new();
    let v2 = inherited.store.root().join(STORE_VERSION_DIR);
    fs::create_dir_all(&v2).unwrap();
    let status = Command::new("chmod")
        .args(["+a", "everyone allow search,directory_inherit"])
        .arg(&v2)
        .status()
        .unwrap();
    assert!(status.success(), "chmod +a failed on v2");
    let displaced = inherited._temp.path().join("private-1");
    fs::create_dir_all(&displaced).unwrap();
    assert_eq!(
        inherited
            .store
            .park_for_deletion(&displaced)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(displaced.is_dir());

    let explicit = TestStore::new();
    let displaced2 = explicit._temp.path().join("private-2");
    fs::create_dir_all(&displaced2).unwrap();
    let name = explicit.store.park_for_deletion(&displaced2).unwrap();
    explicit.store.remove_trash_entry(&name).unwrap();

    let status = Command::new("chmod")
        .args(["+a", "everyone allow search"])
        .arg(explicit.store.trash_dir())
        .status()
        .unwrap();
    assert!(status.success(), "chmod +a failed on v2/trash");
    let displaced3 = explicit._temp.path().join("private-3");
    fs::create_dir_all(&displaced3).unwrap();
    assert_eq!(
        explicit
            .store
            .park_for_deletion(&displaced3)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(displaced3.is_dir());
}

#[test]
fn install_script_record_keeps_whole_records_only() {
    let ts = TestStore::new();
    let store = &ts.store;
    let with_script = sample_integrity(1);
    let without_script = sample_integrity(2);
    let zero_filled = sample_integrity(3);
    let torn = sample_integrity(4);
    let after_torn = sample_integrity(5);
    let unwanted = sample_integrity(6);
    let wanted: BTreeSet<Integrity> = [with_script, without_script, zero_filled, torn, after_torn]
        .into_iter()
        .collect();

    store
        .record_install_scripts(&[(with_script, true)])
        .unwrap();
    assert!(
        !store.install_script_record_path().exists(),
        "a store without a layout directory gets no record"
    );

    fs::create_dir_all(store.root().join(STORE_VERSION_DIR)).unwrap();
    store
        .record_install_scripts(&[
            (with_script, true),
            (without_script, false),
            (unwanted, true),
        ])
        .unwrap();
    let mut tail = zero_filled.hex().into_bytes();
    tail.extend_from_slice(b"\0\n");
    tail.extend_from_slice(&torn.hex().as_bytes()[..10]);
    fs::OpenOptions::new()
        .append(true)
        .open(store.install_script_record_path())
        .unwrap()
        .write_all(&tail)
        .unwrap();
    store.record_install_scripts(&[(after_torn, true)]).unwrap();

    let record = store.read_install_script_record(&wanted).unwrap();
    assert_eq!(record.get(&with_script), Some(true));
    assert_eq!(record.get(&without_script), Some(false));
    assert_eq!(record.get(&zero_filled), None, "zero-filled flag");
    assert_eq!(record.get(&torn), None, "torn record");
    assert_eq!(
        record.get(&after_torn),
        Some(true),
        "a record appended after a torn tail"
    );
    assert_eq!(
        record.get(&unwanted),
        None,
        "an entry the install doesn't need"
    );
    assert_eq!(record.len(), 3);
    assert_eq!(
        store.read_install_script_record(&BTreeSet::new()),
        None,
        "a record far larger than the install needs is not read"
    );
}

#[cfg(unix)]
#[test]
fn install_script_record_never_follows_a_symlink() {
    let ts = TestStore::new();
    let store = &ts.store;
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("unrelated");
    fs::write(&target, b"keep").unwrap();
    fs::create_dir_all(store.root().join(STORE_VERSION_DIR)).unwrap();
    std::os::unix::fs::symlink(&target, store.install_script_record_path()).unwrap();
    let integrity = sample_integrity(1);

    assert!(store.record_install_scripts(&[(integrity, true)]).is_err());
    assert!(
        store
            .read_install_script_record(&BTreeSet::from([integrity]))
            .is_some_and(|record| record.is_empty())
    );
    assert!(store.retain_install_scripts(&BTreeSet::new()).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"keep");
}
