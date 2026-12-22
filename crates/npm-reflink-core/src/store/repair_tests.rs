use std::time::Duration;

use super::{entry_check::UnpackTarball, *};

const INTEGRITY: Integrity = Integrity::from_sha512_bytes([0x42; 64]);

struct WritableCopier;

impl TreeCopier for WritableCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PlainCopier.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, _dir: &Path) -> bool {
        true
    }
}

fn fill(staging: &Path) -> io::Result<()> {
    fs::create_dir_all(staging.join("lib"))?;
    fs::write(
        staging.join("package.json"),
        r#"{"name":"demo","version":"1.0.0"}"#,
    )?;
    fs::write(staging.join("lib/index.js"), "module.exports = 1;\n")
}

fn cached(staging: &Path, _hashes: &mut ContentHashes) -> io::Result<bool> {
    fill(staging).map(|()| true)
}

fn not_cached(_staging: &Path, _hashes: &mut ContentHashes) -> io::Result<bool> {
    Ok(false)
}

fn edit(path: &Path, contents: &str) {
    let _ = fs::remove_file(path);
    fs::write(path, contents).unwrap();
}

fn stores() -> [(&'static str, tempfile::TempDir, EntryKind); 2] {
    [
        (
            "read-only store",
            tempfile::tempdir().unwrap(),
            EntryKind::ReadOnly,
        ),
        (
            "writable store",
            tempfile::tempdir().unwrap(),
            EntryKind::Writable,
        ),
    ]
}

fn open(dir: &tempfile::TempDir, kind: EntryKind) -> Store {
    match kind {
        EntryKind::ReadOnly => Store::new(dir.path()),
        EntryKind::Writable => Store::with_copier(dir.path(), WritableCopier),
    }
}

fn used_now() -> Use<'static> {
    Use {
        project: Path::new("/app"),
        before: SystemTime::now(),
    }
}

fn after_check(dir: &tempfile::TempDir, kind: EntryKind) -> Option<EntryKind> {
    let store = open(dir, kind);
    store
        .check_entry(&INTEGRITY, kind, &used_now(), &not_cached)
        .unwrap();
    store.lookup(&INTEGRITY).map(|entry| entry.kind())
}

fn lib_mtime(store: &Store, kind: EntryKind) -> Mtime {
    let RecordState::Valid(record) = store.entry_record(&INTEGRITY, kind) else {
        panic!("the entry has no valid record");
    };
    record
        .paths
        .iter()
        .find_map(|recorded| match &recorded.node {
            RecordedNode::File { mtime, .. } if recorded.path == Path::new("lib/index.js") => {
                Some(*mtime)
            }
            _ => None,
        })
        .unwrap()
}

#[cfg(unix)]
fn make_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = fs::symlink_metadata(path).unwrap().permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200)).unwrap();
}

#[cfg(unix)]
#[test]
fn new_mtimes_over_the_same_contents_refresh_the_record_and_new_contents_do_not() {
    for (case, dir, kind) in stores() {
        let file = open(&dir, kind)
            .ingest_with(&INTEGRITY, fill)
            .unwrap()
            .path()
            .join("lib/index.js");
        let recorded = lib_mtime(&open(&dir, kind), kind);
        let restored = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 5);
        fs::File::open(&file)
            .unwrap()
            .set_modified(restored)
            .unwrap();

        assert_eq!(after_check(&dir, kind), Some(kind), "{case}");
        let store = open(&dir, kind);
        assert!(store.logged_repairs().is_empty(), "{case}");
        let refreshed = lib_mtime(&store, kind);
        assert_ne!(refreshed, recorded, "{case}");
        assert_eq!(
            refreshed,
            Mtime {
                secs: 1_700_000_000,
                nanos: 5
            },
            "{case}"
        );

        make_writable(&file);
        fs::write(&file, "module.exports = 2;\n").unwrap();
        assert_eq!(after_check(&dir, kind), None, "{case}");
        let repairs = open(&dir, kind).logged_repairs();
        assert_eq!(repairs.len(), 1, "{case}");
        let repair = &repairs[0].repair;
        assert_eq!(repair.package.as_deref(), Some("demo@1.0.0"), "{case}");
        assert_eq!(repair.damage, "`lib/index.js` changed contents", "{case}");
    }
}

#[cfg(unix)]
#[test]
fn changed_permissions_are_put_back_unless_a_project_shares_the_file() {
    use std::os::unix::fs::PermissionsExt as _;

    for (case, dir, kind) in stores() {
        let file = open(&dir, kind)
            .ingest_with(&INTEGRITY, fill)
            .unwrap()
            .path()
            .join("lib/index.js");
        let mode = || fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        let published = mode();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(after_check(&dir, kind), Some(kind), "{case}");
        assert_eq!(mode(), published, "{case}");

        let project = tempfile::tempdir().unwrap();
        let linked = project.path().join("index.js");
        fs::hard_link(&file, &linked).unwrap();
        fs::set_permissions(&linked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(after_check(&dir, kind), None, "{case}");
        assert_eq!(
            fs::metadata(&linked).unwrap().permissions().mode() & 0o777,
            0o755,
            "{case}: the project keeps its file as it is"
        );
    }
}

#[test]
fn an_entry_whose_record_is_torn_is_not_trusted() {
    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        store.ingest_with(&INTEGRITY, fill).unwrap();
        fs::write(store.entry_record_path(&INTEGRITY, kind), "").unwrap();
        assert_eq!(after_check(&dir, kind), None, "{case}");
        let store = open(&dir, kind);
        assert_eq!(store.logged_repairs().len(), 1, "{case}");
        store.ingest_with(&INTEGRITY, fill).unwrap();
        assert_eq!(after_check(&dir, kind), Some(kind), "{case}");
    }
}

#[cfg(unix)]
#[test]
fn an_unrecorded_entry_gets_a_record_or_is_replaced_when_its_tarball_proves_it_wrong() {
    #[derive(Clone, Copy, PartialEq)]
    enum Tarball {
        Cached,
        Gone,
    }
    let cases = [
        ("sound, cached", false, Tarball::Cached),
        ("sound, not cached", false, Tarball::Gone),
        ("damaged, cached", true, Tarball::Cached),
        ("damaged, not cached", true, Tarball::Gone),
    ];
    for (case, damaged, tarball) in cases {
        for (store_case, dir, kind) in stores() {
            let case = format!("{case}, {store_case}");
            let store = open(&dir, kind);
            let entry = store.ingest_with(&INTEGRITY, fill).unwrap();
            let file = entry.path().join("lib/index.js");
            fs::remove_file(store.entry_record_path(&INTEGRITY, kind)).unwrap();
            if damaged {
                make_writable(&entry.path().join("lib"));
                edit(&file, "");
            }

            let store = open(&dir, kind);
            let unpack: UnpackTarball<'_> = match tarball {
                Tarball::Cached => &cached,
                Tarball::Gone => &not_cached,
            };
            store
                .check_entry(&INTEGRITY, kind, &used_now(), unpack)
                .unwrap();

            assert_eq!(after_check(&dir, kind), Some(kind), "{case}");
            let store = open(&dir, kind);
            let RecordState::Valid(record) = store.entry_record(&INTEGRITY, kind) else {
                panic!("{case}: the check writes a record");
            };
            let (provenance, contents) = match tarball {
                Tarball::Cached => (Provenance::Ingested, "module.exports = 1;\n"),
                Tarball::Gone if damaged => (Provenance::Adopted, ""),
                Tarball::Gone => (Provenance::Adopted, "module.exports = 1;\n"),
            };
            assert_eq!(record.provenance, provenance, "{case}");
            assert_eq!(fs::read_to_string(&file).unwrap(), contents, "{case}");
            assert_eq!(
                store.logged_repairs().len(),
                usize::from(damaged && tarball == Tarball::Cached),
                "{case}"
            );
        }
    }
}

#[test]
fn migrating_an_entry_carries_its_record_over_damage_included() {
    for damaged in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let entry = open(&dir, EntryKind::ReadOnly)
            .ingest_with(&INTEGRITY, fill)
            .unwrap();
        #[cfg(unix)]
        if damaged {
            make_writable(&entry.path().join("lib"));
            edit(&entry.path().join("lib/index.js"), "");
        }
        let migrated = open(&dir, EntryKind::Writable).migrate(&entry).unwrap();
        assert_eq!(migrated.kind(), EntryKind::Writable);
        let sound = (!damaged || cfg!(not(unix))).then_some(EntryKind::Writable);
        assert_eq!(
            after_check(&dir, EntryKind::Writable),
            sound,
            "damaged={damaged}: neither the copy nor its damaged original survives"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_damaged_migrated_entry_is_rebuilt_in_place_of_the_original_it_was_copied_from() {
    let dir = tempfile::tempdir().unwrap();
    let original = open(&dir, EntryKind::ReadOnly)
        .ingest_with(&INTEGRITY, fill)
        .unwrap();
    make_writable(&original.path().join("lib"));
    edit(&original.path().join("lib/index.js"), "");
    let store = open(&dir, EntryKind::Writable);
    store.migrate(&original).unwrap();
    store
        .check_entry(&INTEGRITY, EntryKind::Writable, &used_now(), &cached)
        .unwrap();
    let entry = store.lookup(&INTEGRITY).unwrap();
    assert_eq!(entry.kind(), EntryKind::Writable);
    assert_eq!(
        fs::read_to_string(entry.path().join("lib/index.js")).unwrap(),
        "module.exports = 1;\n"
    );
}

#[test]
fn an_unrecorded_entry_is_not_adopted_while_its_tarball_cannot_be_read() {
    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        store.ingest_with(&INTEGRITY, fill).unwrap();
        fs::remove_file(store.entry_record_path(&INTEGRITY, kind)).unwrap();
        for unreadable in [
            (&|_: &Path, _: &mut ContentHashes| Err(io::ErrorKind::PermissionDenied.into()))
                as UnpackTarball<'_>,
            &|staging, _| {
                fill(staging)?;
                Err(io::ErrorKind::StorageFull.into())
            },
        ] {
            assert!(
                store
                    .check_entry(&INTEGRITY, kind, &used_now(), unreadable)
                    .is_err(),
                "{case}"
            );
            assert_eq!(
                store.entry_record(&INTEGRITY, kind),
                RecordState::Absent,
                "{case}"
            );
            assert!(store.lookup(&INTEGRITY).is_some(), "{case}");
        }
    }
}

#[cfg(unix)]
#[test]
fn builds_are_dropped_when_an_entry_the_install_used_turns_out_damaged() {
    const BUILD: Integrity = Integrity::from_sha512_bytes([0x24; 64]);
    const OTHER: Integrity = Integrity::from_sha512_bytes([0x99; 64]);
    for (case, dir, kind) in stores() {
        let started = SystemTime::now();
        let entry = open(&dir, kind).ingest_with(&INTEGRITY, fill).unwrap();
        make_writable(&entry.path().join("lib"));
        edit(&entry.path().join("lib/index.js"), "");
        open(&dir, kind).ingest_build(&BUILD, fill).unwrap();
        open(&dir, kind).ingest_with(&OTHER, fill).unwrap();
        assert_eq!(after_check(&dir, kind), None, "{case}");
        let store = open(&dir, kind);
        assert!(
            store.lookup(&BUILD).is_none(),
            "{case}: a check killed after its repair must not leave the build"
        );

        store.ingest_build(&BUILD, fill).unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        store.drop_builds_if_used_entry_was_repaired([&(kind, OTHER)], started);
        store.drop_builds_if_used_entry_was_repaired([&(kind, INTEGRITY)], later);
        assert!(store.lookup(&BUILD).is_some(), "{case}: unrelated installs");
        store.drop_builds_if_used_entry_was_repaired([&(kind, INTEGRITY)], started);
        assert!(
            store.lookup(&BUILD).is_none(),
            "{case}: saved by an install that ran while another check repaired the entry"
        );
        assert!(store.lookup(&OTHER).is_some(), "{case}");
    }
}

#[cfg(unix)]
#[test]
fn a_check_reads_no_contents_when_an_archive_cut_mtimes_to_whole_seconds() {
    for (case, dir, kind) in stores() {
        let entry = open(&dir, kind).ingest_with(&INTEGRITY, fill).unwrap();
        let file = entry.path().join("lib/index.js");
        let recorded = lib_mtime(&open(&dir, kind), kind);
        make_writable(&file);
        fs::write(&file, "module.exports = 2;\n").unwrap();
        fs::File::open(&file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(recorded.secs.try_into().unwrap()))
            .unwrap();
        assert_eq!(
            after_check(&dir, kind),
            Some(kind),
            "{case}: only reading the file could have shown the edit"
        );
    }
}

#[cfg(unix)]
#[test]
fn an_entry_checked_after_an_install_used_it_is_not_checked_again_for_that_install() {
    let dir = tempfile::tempdir().unwrap();
    let kind = EntryKind::ReadOnly;
    let entry = open(&dir, kind).ingest_with(&INTEGRITY, fill).unwrap();
    let earlier = used_now();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(after_check(&dir, kind), Some(kind));
    make_writable(&entry.path().join("lib"));
    edit(&entry.path().join("lib/index.js"), "");

    let store = open(&dir, kind);
    store
        .check_entry(&INTEGRITY, kind, &earlier, &not_cached)
        .unwrap();
    assert!(store.lookup(&INTEGRITY).is_some());
    std::thread::sleep(Duration::from_millis(20));
    store
        .check_entry(&INTEGRITY, kind, &used_now(), &not_cached)
        .unwrap();
    assert!(store.lookup(&INTEGRITY).is_none());
}

#[test]
fn an_entry_an_install_uses_is_handed_to_its_check_once() {
    for (case, dir, kind) in stores() {
        let entry = open(&dir, kind).ingest_with(&INTEGRITY, fill).unwrap();
        let install = open(&dir, kind);
        install.note_used([&entry]);
        assert_eq!(install.take_used().len(), 1, "{case}");
        install.note_used([&entry]);
        assert!(!install.has_used(), "{case}: owed twice");
    }
}
