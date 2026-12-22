use std::time::Duration;

use super::*;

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

fn unpack(staging: &Path, _hashes: &mut ContentHashes) -> io::Result<()> {
    fill(staging)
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

        let store = open(&dir, kind);
        assert!(store.lookup_sound(&INTEGRITY).is_some(), "{case}");
        assert!(store.take_repairs(Path::new("/app")).is_empty(), "{case}");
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
        let store = open(&dir, kind);
        assert!(store.lookup_sound(&INTEGRITY).is_none(), "{case}");
        let repairs = store.take_repairs(Path::new("/app"));
        assert_eq!(repairs.len(), 1, "{case}");
        assert_eq!(repairs[0].package.as_deref(), Some("demo@1.0.0"), "{case}");
        assert_eq!(
            repairs[0].damage, "`lib/index.js` changed contents",
            "{case}"
        );
        assert_eq!(
            open(&dir, kind)
                .logged_repairs()
                .into_iter()
                .map(|logged| logged.repair)
                .collect::<Vec<_>>(),
            repairs,
            "{case}"
        );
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
        assert!(
            open(&dir, kind).lookup_sound(&INTEGRITY).is_some(),
            "{case}"
        );
        assert_eq!(mode(), published, "{case}");

        let project = tempfile::tempdir().unwrap();
        let linked = project.path().join("index.js");
        fs::hard_link(&file, &linked).unwrap();
        fs::set_permissions(&linked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            open(&dir, kind).lookup_sound(&INTEGRITY).is_none(),
            "{case}"
        );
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
        let store = open(&dir, kind);
        assert!(store.lookup_sound(&INTEGRITY).is_none(), "{case}");
        assert_eq!(store.take_repairs(Path::new("/app")).len(), 1, "{case}");
        assert!(store.ingest_with(&INTEGRITY, fill).is_ok(), "{case}");
        assert!(
            open(&dir, kind).lookup_sound(&INTEGRITY).is_some(),
            "{case}"
        );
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
            assert!(store.lookup_sound(&INTEGRITY).is_some(), "{case}");
            assert_eq!(
                store.take_used(),
                BTreeSet::from([(kind, INTEGRITY)]),
                "{case}"
            );
            store
                .check_entry(&INTEGRITY, kind, || {
                    (tarball == Tarball::Cached).then_some(unpack)
                })
                .unwrap();

            let store = open(&dir, kind);
            assert!(store.lookup_sound(&INTEGRITY).is_some(), "{case}");
            assert!(store.take_used().is_empty(), "{case}");
            assert!(store.take_repairs(Path::new("/app")).is_empty(), "{case}");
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
fn migrating_an_entry_carries_its_record_over() {
    let dir = tempfile::tempdir().unwrap();
    open(&dir, EntryKind::ReadOnly)
        .ingest_with(&INTEGRITY, fill)
        .unwrap();
    let store = open(&dir, EntryKind::Writable);
    let entry = store.lookup_sound(&INTEGRITY).unwrap();
    assert_eq!(entry.kind(), EntryKind::ReadOnly);
    assert_eq!(store.migrate(&entry).unwrap().kind(), EntryKind::Writable);

    edit(
        &store
            .entry_path_of(&INTEGRITY, EntryKind::Writable)
            .join("lib/index.js"),
        "",
    );
    let store = open(&dir, EntryKind::Writable);
    assert_eq!(
        store.lookup_sound(&INTEGRITY).unwrap().kind(),
        EntryKind::ReadOnly,
        "the damaged writable copy is set aside and the read-only one serves"
    );
    assert_eq!(store.take_repairs(Path::new("/app")).len(), 1);
}

#[cfg(unix)]
#[test]
fn migrating_a_damaged_entry_does_not_launder_it() {
    let dir = tempfile::tempdir().unwrap();
    let entry = open(&dir, EntryKind::ReadOnly)
        .ingest_with(&INTEGRITY, fill)
        .unwrap();
    make_writable(&entry.path().join("lib"));
    edit(&entry.path().join("lib/index.js"), "");

    let store = open(&dir, EntryKind::Writable);
    let entry = store.lookup(&INTEGRITY).unwrap();
    assert_eq!(store.migrate(&entry).unwrap().kind(), EntryKind::Writable);
    assert!(
        open(&dir, EntryKind::Writable)
            .lookup_sound(&INTEGRITY)
            .is_none()
    );
}
