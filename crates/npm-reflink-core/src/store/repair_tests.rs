use std::time::Duration;

use npm_reflink_testing::TempDir;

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

pub(super) fn fill(staging: &Path) -> io::Result<()> {
    fs::create_dir_all(staging.join("lib"))?;
    fs::write(
        staging.join("package.json"),
        r#"{"name":"demo","version":"1.0.0"}"#,
    )?;
    fs::write(staging.join("lib/index.js"), "module.exports = 1;\n")
}

pub(super) fn cached(staging: &Path, _hashes: &mut ContentHashes) -> io::Result<bool> {
    fill(staging).map(|()| true)
}

fn not_cached(_staging: &Path, _hashes: &mut ContentHashes) -> io::Result<bool> {
    Ok(false)
}

fn edit(path: &Path, contents: &str) {
    let _ = fs::remove_file(path);
    fs::write(path, contents).unwrap();
}

pub(super) fn stores() -> [(&'static str, TempDir, EntryKind); 2] {
    [
        (
            "read-only store",
            TempDir::new().unwrap(),
            EntryKind::ReadOnly,
        ),
        (
            "writable store",
            TempDir::new().unwrap(),
            EntryKind::Writable,
        ),
    ]
}

pub(super) fn open(dir: &TempDir, kind: EntryKind) -> Store {
    match kind {
        EntryKind::ReadOnly => Store::new(dir.path()),
        EntryKind::Writable => Store::with_copier(dir.path(), WritableCopier),
    }
}

pub(super) fn ingest(store: &Store, integrity: &Integrity) -> StoreEntry {
    let entry = store.ingest_with(integrity, fill).unwrap();
    store.file_new_records().unwrap();
    entry
}

pub(super) fn used_now() -> Use<'static> {
    Use {
        project: Path::new("/app"),
        before: SystemTime::now(),
    }
}

fn after_check(dir: &TempDir, kind: EntryKind) -> Option<EntryKind> {
    let store = open(dir, kind);
    store.file_new_records().unwrap();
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
        let file = ingest(&open(&dir, kind), &INTEGRITY)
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
fn an_unpacked_entry_is_compared_with_its_tarball_only_when_an_mtime_differs() {
    const UNREAD: UnpackTarball<'_> = &|_, _| Err(io::ErrorKind::PermissionDenied.into());
    let edited = "`lib/index.js` changed contents";
    let unverifiable = "`lib/index.js` has a new modification time and npm's cache no longer has \
                        the tarball to verify it";
    let cases: [(&str, &str, UnpackTarball<'_>, Option<&str>); 4] = [
        ("same, cached", "module.exports = 1;\n", &cached, None),
        (
            "edited, cached",
            "module.exports = 2;\n",
            &cached,
            Some(edited),
        ),
        (
            "same, gone",
            "module.exports = 1;\n",
            &not_cached,
            Some(unverifiable),
        ),
        (
            "edited, gone",
            "module.exports = 2;\n",
            &not_cached,
            Some(unverifiable),
        ),
    ];
    for (case, contents, unpack, damage) in cases {
        for (store_case, dir, kind) in stores() {
            let case = format!("{case}, {store_case}");
            let store = open(&dir, kind);
            let entry = store
                .ingest_tarball(&INTEGRITY, |staging, _| fill(staging))
                .unwrap();
            store.file_new_records().unwrap();
            store
                .check_entry(&INTEGRITY, kind, &used_now(), UNREAD)
                .unwrap();

            let file = entry.path().join("lib/index.js");
            make_writable(&file);
            fs::write(&file, contents).unwrap();
            fs::File::open(&file)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::new(1_700_000_000, 5))
                .unwrap();
            open(&dir, kind)
                .check_entry(&INTEGRITY, kind, &used_now(), unpack)
                .unwrap();

            let store = open(&dir, kind);
            let repairs = store.logged_repairs();
            assert_eq!(
                repairs.first().map(|logged| logged.repair.damage.as_str()),
                damage,
                "{case}"
            );
            if damage == Some(unverifiable) {
                assert!(store.lookup(&INTEGRITY).is_none(), "{case}");
                continue;
            }
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                "module.exports = 1;\n",
                "{case}"
            );
            store
                .check_entry(&INTEGRITY, kind, &used_now(), UNREAD)
                .unwrap();
            assert_eq!(store.logged_repairs().len(), repairs.len(), "{case}");
        }
    }
}

#[cfg(unix)]
#[test]
fn changed_permissions_are_put_back_unless_a_project_shares_the_file() {
    use std::os::unix::fs::PermissionsExt as _;

    for (case, dir, kind) in stores() {
        let file = ingest(&open(&dir, kind), &INTEGRITY)
            .path()
            .join("lib/index.js");
        let mode = || fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        let published = mode();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(after_check(&dir, kind), Some(kind), "{case}");
        assert_eq!(mode(), published, "{case}");

        let project = TempDir::new().unwrap();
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
        ingest(&store, &INTEGRITY);
        fs::write(store.entry_record_path(&INTEGRITY, kind), "").unwrap();
        assert_eq!(after_check(&dir, kind), None, "{case}");
        let store = open(&dir, kind);
        assert_eq!(store.logged_repairs().len(), 1, "{case}");
        ingest(&store, &INTEGRITY);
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
            let entry = ingest(&store, &INTEGRITY);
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
    for (damaged, filed) in [(false, true), (false, false), (true, true), (true, false)] {
        let case = format!("damaged={damaged}, filed before the copy={filed}");
        let dir = TempDir::new().unwrap();
        let original = open(&dir, EntryKind::ReadOnly);
        let entry = original.ingest_with(&INTEGRITY, fill).unwrap();
        if filed {
            original.file_new_records().unwrap();
        }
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
            "{case}: neither the copy nor its damaged original survives"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_damaged_migrated_entry_is_rebuilt_in_place_of_the_original_it_was_copied_from() {
    let dir = TempDir::new().unwrap();
    let original = ingest(&open(&dir, EntryKind::ReadOnly), &INTEGRITY);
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
        ingest(&store, &INTEGRITY);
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
        let entry = ingest(&open(&dir, kind), &INTEGRITY);
        make_writable(&entry.path().join("lib"));
        edit(&entry.path().join("lib/index.js"), "");
        open(&dir, kind).ingest_build(&BUILD, fill).unwrap();
        ingest(&open(&dir, kind), &OTHER);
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
        let entry = ingest(&open(&dir, kind), &INTEGRITY);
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
    let dir = TempDir::new().unwrap();
    let kind = EntryKind::ReadOnly;
    let entry = ingest(&open(&dir, kind), &INTEGRITY);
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
        let entry = ingest(&open(&dir, kind), &INTEGRITY);
        let install = open(&dir, kind);
        install.note_used([&entry]);
        assert_eq!(install.take_used().len(), 1, "{case}");
        install.note_used([&entry]);
        assert!(!install.has_used(), "{case}: owed twice");
    }
}

#[cfg(unix)]
#[test]
fn new_records_are_filed_after_a_killed_check_and_behind_a_torn_one() {
    const OTHER: Integrity = Integrity::from_sha512_bytes([0x99; 64]);
    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        let log = store.new_records_path();
        let first = store.ingest_with(&INTEGRITY, fill).unwrap();
        let whole = fs::read(&log).unwrap();
        store.make_record_folders().unwrap();
        fs::rename(&log, dir.path().join("v2/records/filing")).unwrap();
        fs::write(&log, &whole[..whole.len() / 2]).unwrap();
        let second = store.ingest_with(&OTHER, fill).unwrap();
        for entry in [&first, &second] {
            make_writable(&entry.path().join("lib"));
            edit(&entry.path().join("lib/index.js"), "");
        }

        store.file_new_records().unwrap();
        for integrity in [&INTEGRITY, &OTHER] {
            store
                .check_entry(integrity, kind, &used_now(), &not_cached)
                .unwrap();
            assert!(
                store.lookup(integrity).is_none(),
                "{case}: without its record the damage would be adopted"
            );
        }
        assert!(!log.exists(), "{case}");
    }
}
