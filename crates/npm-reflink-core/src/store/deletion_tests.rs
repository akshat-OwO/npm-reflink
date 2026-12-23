use std::cell::Cell;

use npm_reflink_testing::TempDir;

use super::{
    repair_tests::{cached, fill, ingest, open, stores, used_now},
    *,
};
use crate::pause;

const LOGGED: Integrity = Integrity::from_sha512_bytes([0x11; 64]);
const UNRECORDED: Integrity = Integrity::from_sha512_bytes([0x22; 64]);
const RECORDED: Integrity = Integrity::from_sha512_bytes([0x33; 64]);
const GONE: Integrity = Integrity::from_sha512_bytes([0x44; 64]);

fn paths_below(dir: &Path) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            paths.extend(paths_below(&entry.path()));
        }
        paths.insert(entry.path());
    }
    paths
}

fn delete(path: &Path) {
    if path.is_file() {
        fs::remove_file(path).unwrap();
    } else {
        npm_reflink_testing::remove_tree(path).unwrap();
    }
}

fn delete_from(sealed: &Path, name: &str) {
    ensure_dir_owner_writable(sealed).unwrap();
    fs::remove_file(sealed.join(name)).unwrap();
}

#[test]
fn a_check_adds_nothing_to_a_store_that_is_being_deleted() {
    let shard_of = |store: &Store, kind| store.shard_dir(&GONE, kind);
    let entries = |store: &Store, kind| store.entries_dir_of(kind);
    let records = |store: &Store, _| store.root().join("v2/records");
    let check_lock = |store: &Store, _| store.check_lock_path();
    let store_lock = |store: &Store, _| store.lock_path();
    let version = |store: &Store, _| store.root().join("v2");
    type Deleted = fn(&Store, EntryKind) -> PathBuf;
    let cases: [(&str, Deleted); 6] = [
        ("one shard", shard_of),
        ("every entry", entries),
        ("the records", records),
        ("the check lock", check_lock),
        ("the store lock", store_lock),
        ("the whole store", version),
    ];
    for (deleted, path) in cases {
        for (case, dir, kind) in stores() {
            let store = open(&dir, kind);
            for integrity in [&UNRECORDED, &RECORDED, &GONE] {
                ingest(&store, integrity);
            }
            fs::remove_file(store.entry_record_path(&UNRECORDED, kind)).unwrap();
            let entry = store.lookup(&RECORDED).unwrap();
            delete_from(&entry.path().join("lib"), "index.js");
            store.ingest_with(&LOGGED, fill).unwrap();
            drop(store.read_guard().unwrap());
            let _lock = store.try_check_lock().unwrap();
            let _watching = store.watch_for_deletion();

            delete(&path(&store, kind));
            let left = paths_below(dir.path());
            let _ = store.file_new_records();
            assert!(!store.is_in_use(), "{case}, {deleted}");
            for integrity in [&UNRECORDED, &RECORDED] {
                let _ = store.check_entry(integrity, kind, &used_now(), &cached);
            }
            assert!(store.is_being_deleted(), "{case}, {deleted}");
            let added: Vec<PathBuf> = paths_below(dir.path()).difference(&left).cloned().collect();
            assert_eq!(added, Vec::<PathBuf>::new(), "{case}, {deleted}");
        }
    }
}

#[test]
fn a_check_takes_back_what_it_added_just_before_the_deletion_showed() {
    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        for integrity in [&LOGGED, &GONE] {
            store.ingest_with(integrity, fill).unwrap();
        }
        let _lock = store.try_check_lock().unwrap();
        let before = paths_below(dir.path());
        let _watching = store.watch_for_deletion();
        store.file_new_records().unwrap();
        assert!(store.entry_record_path(&LOGGED, kind).exists(), "{case}");

        delete(&store.shard_dir(&GONE, kind));
        assert!(store.is_being_deleted(), "{case}");
        let added: Vec<PathBuf> = paths_below(dir.path())
            .difference(&before)
            .cloned()
            .collect();
        assert_eq!(added, Vec::<PathBuf>::new(), "{case}");
    }
}

#[test]
fn an_entry_whose_files_are_going_is_not_repaired() {
    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        let fill_many = |staging: &Path| {
            fill(staging)?;
            (0..100).try_for_each(|at| fs::write(staging.join(format!("lib/{at}.js")), ""))
        };
        let entry = store.ingest_with(&RECORDED, fill_many).unwrap();
        store.file_new_records().unwrap();
        let _lock = store.try_check_lock().unwrap();
        let _watching = store.watch_for_deletion();

        let lib = entry.path().join("lib");
        delete_from(&lib, "0.js");
        let next = Cell::new(1);
        let deleting = pause::at_points(move || {
            let _ = fs::remove_file(lib.join(format!("{}.js", next.replace(next.get() + 1))));
            Ok(())
        });
        let checked = store.check_entry(&RECORDED, kind, &used_now(), &cached);
        drop(deleting);
        assert!(checked.is_err(), "{case}");
        assert!(store.is_being_deleted(), "{case}");
        assert_eq!(store.logged_repairs(), [], "{case}");
        assert!(!entry.path().join("lib/0.js").exists(), "{case}: rebuilt");
    }
}

#[test]
fn a_check_leaves_an_entry_writable_that_was_just_made_deletable() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, EntryKind::ReadOnly);
    let entry = ingest(&store, &RECORDED);
    let _lock = store.try_check_lock().unwrap();
    let watching = store.watch_for_deletion();
    let check = || store.check_entry(&RECORDED, EntryKind::ReadOnly, &used_now(), &cached);
    let is_sealed = || is_dir_read_only(&fs::symlink_metadata(entry.path()).unwrap());

    check().unwrap();
    assert!(is_sealed());
    ensure_dir_owner_writable(entry.path()).unwrap();
    assert!(check().is_err());
    assert!(!is_sealed(), "`rm` can't delete a sealed entry");

    drop(watching);
    store.lookup(&RECORDED).unwrap();
    let _watching = store.watch_for_deletion();
    check().unwrap();
}

#[test]
fn a_check_does_not_seal_folders_that_become_deletable_while_it_compares_them() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, EntryKind::ReadOnly);
    let entry = ingest(&store, &RECORDED);
    let _lock = store.try_check_lock().unwrap();
    let _watching = store.watch_for_deletion();

    let lib = entry.path().join("lib");
    let chmod_ran = Cell::new(false);
    let folders = [entry.path().to_path_buf(), lib.clone()];
    let chmod = pause::at_points(move || {
        if !chmod_ran.replace(true) {
            folders
                .iter()
                .try_for_each(|folder| ensure_dir_owner_writable(folder))?;
        }
        Ok(())
    });
    let checked = store.check_entry(&RECORDED, EntryKind::ReadOnly, &used_now(), &cached);
    drop(chmod);
    assert!(checked.is_err());
    for folder in [entry.path(), &lib] {
        assert!(
            !is_dir_read_only(&fs::symlink_metadata(folder).unwrap()),
            "`rm` can't empty `{}`",
            folder.display()
        );
    }
}

#[test]
fn an_unreadable_folder_in_one_entry_does_not_stop_the_check_of_others() {
    use std::os::unix::fs::PermissionsExt as _;

    for (case, dir, kind) in stores() {
        let store = open(&dir, kind);
        let entry = ingest(&store, &RECORDED);
        ingest(&store, &UNRECORDED);
        fs::remove_file(store.entry_record_path(&UNRECORDED, kind)).unwrap();
        let lib = entry.path().join("lib");
        let readable = fs::metadata(&lib).unwrap().permissions();
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&lib).is_ok() {
            fs::set_permissions(&lib, readable).unwrap();
            continue;
        }
        let _lock = store.try_check_lock().unwrap();
        let _watching = store.watch_for_deletion();

        let check = |integrity| store.check_entry(integrity, kind, &used_now(), &cached);
        let unreadable = check(&RECORDED);
        fs::set_permissions(&lib, readable).unwrap();
        assert!(unreadable.is_err(), "{case}");
        check(&UNRECORDED).unwrap();
        assert!(!store.is_being_deleted(), "{case}");
        assert!(
            store.entry_record_path(&UNRECORDED, kind).exists(),
            "{case}"
        );
    }
}

#[test]
fn an_entry_made_writable_while_records_are_filed_costs_no_record() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, EntryKind::ReadOnly);
    let [_, unsealed] =
        [&LOGGED, &RECORDED].map(|integrity| store.ingest_with(integrity, fill).unwrap());
    ensure_dir_owner_writable(unsealed.path()).unwrap();
    let _lock = store.try_check_lock().unwrap();
    let watching = store.watch_for_deletion();
    assert!(store.file_new_records().is_err());
    assert!(store.is_being_deleted());
    drop(watching);

    store.lookup(&RECORDED).unwrap();
    let _watching = store.watch_for_deletion();
    store.file_new_records().unwrap();
    for integrity in [&LOGGED, &RECORDED] {
        assert!(matches!(
            store.entry_record(integrity, EntryKind::ReadOnly),
            RecordState::Valid(_)
        ));
    }
}

#[test]
fn a_check_that_suspects_a_deletion_takes_back_what_it_added_once_a_folder_goes() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, EntryKind::ReadOnly);
    let [_, unsealed, _] =
        [&LOGGED, &RECORDED, &GONE].map(|integrity| store.ingest_with(integrity, fill).unwrap());
    ensure_dir_owner_writable(unsealed.path()).unwrap();
    let _lock = store.try_check_lock().unwrap();
    let before = paths_below(dir.path());
    let _watching = store.watch_for_deletion();

    let filed = store.entry_record_path(&LOGGED, EntryKind::ReadOnly);
    let shard = store.shard_dir(&GONE, EntryKind::ReadOnly);
    let deleting = std::thread::spawn(move || {
        while !filed.exists() {
            std::thread::yield_now();
        }
        delete(&shard);
    });
    assert!(store.file_new_records().is_err());
    deleting.join().unwrap();
    let added: Vec<PathBuf> = paths_below(dir.path())
        .difference(&before)
        .cloned()
        .collect();
    assert_eq!(added, Vec::<PathBuf>::new());
}
