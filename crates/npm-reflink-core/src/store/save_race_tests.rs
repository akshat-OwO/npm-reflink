use std::time::{Duration, Instant};

use npm_reflink_testing::TempDir;

use super::{
    repair_tests::{fill, lib_mtime, open, stores, used_now},
    *,
};
use crate::store_lock::tests::RELEASE_DEADLINE;

const INTEGRITY: Integrity = Integrity::from_sha512_bytes([0x42; 64]);
const FIRST: Duration = Duration::new(1_700_000_000, 5);
const SECOND: Duration = Duration::new(1_700_000_000, 9);

fn fill_at(staging: &Path, since_epoch: Duration) -> io::Result<()> {
    fill(staging)?;
    for file in ["package.json", "lib/index.js"] {
        fs::File::options()
            .write(true)
            .open(staging.join(file))?
            .set_modified(UNIX_EPOCH + since_epoch)?;
    }
    Ok(())
}

fn assert_kept_with_the_record_of_the_first(case: &str, dir: &TempDir, kind: EntryKind) {
    let store = open(dir, kind);
    store.file_new_records().unwrap();
    let recorded = lib_mtime(&store, kind);
    assert_eq!(
        (recorded.secs, recorded.nanos),
        (1_700_000_000, 5),
        "{case}"
    );
    store
        .check_entry(&INTEGRITY, kind, &used_now(), &|_, _| Ok(false))
        .unwrap();
    let repairs = store.logged_repairs();
    assert!(repairs.is_empty(), "{case}: {repairs:?}");
    assert!(store.lookup(&INTEGRITY).is_some(), "{case}");
}

#[test]
fn an_entry_saved_twice_at_once_keeps_the_record_of_the_save_that_stayed() {
    type Save = fn(&Store, &mut dyn FnMut(&Path) -> io::Result<()>) -> StoreEntry;
    let build: Save = |store, fill| store.ingest_build(&INTEGRITY, fill).unwrap();
    let tarball: Save = |store, fill| {
        store
            .ingest_tarball(&INTEGRITY, |staging, _: &mut ContentHashes| fill(staging))
            .unwrap()
    };
    let cases = [
        ("build", build, false),
        ("tarball", tarball, false),
        ("tarball, first record already filed", tarball, true),
    ];
    for (case, save, files_the_first) in cases {
        for (store_case, dir, kind) in stores() {
            save(&open(&dir, kind), &mut |staging| {
                let first = open(&dir, kind);
                save(&first, &mut |staging| fill_at(staging, FIRST));
                if files_the_first {
                    first.file_new_records()?;
                }
                fill_at(staging, SECOND)
            });
            assert_kept_with_the_record_of_the_first(&format!("{case}, {store_case}"), &dir, kind);
        }
    }
}

#[cfg(unix)]
#[test]
fn no_other_save_gets_between_the_record_of_a_build_and_its_rename() {
    let cases = [false, true]
        .into_iter()
        .flat_map(|gives_up| stores().map(|store| (gives_up, store)));
    for (gives_up, (case, dir, kind)) in cases {
        let case = &format!("{case}, second gives up={gives_up}");
        let first = open(&dir, kind);
        let before_the_rename = first.sync.is_marked.lock().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| first.ingest_build(&INTEGRITY, |staging| fill_at(staging, FIRST)));
            let started = Instant::now();
            while first.entry_record(&INTEGRITY, kind) == RecordState::Absent {
                assert!(started.elapsed() < RELEASE_DEADLINE, "{case}: no record");
                std::thread::yield_now();
            }
            let shard = fs::File::open(first.shard_dir(&INTEGRITY, kind)).unwrap();
            assert!(
                matches!(shard.try_lock(), Err(fs::TryLockError::WouldBlock)),
                "{case}"
            );
            let (staged, is_staged) = std::sync::mpsc::channel();
            let second = open(&dir, kind);
            let second = scope.spawn(move || {
                second.ingest_build(&INTEGRITY, |staging| {
                    fill_at(staging, SECOND)?;
                    staged.send(()).map_err(io::Error::other)
                })
            });
            is_staged.recv().unwrap();
            if gives_up {
                let saved = second.join().unwrap();
                assert!(matches!(saved, Err(StoreError::Lock { .. })), "{case}");
                drop(before_the_rename);
            } else {
                drop(before_the_rename);
                assert!(second.join().unwrap().is_ok(), "{case}");
            }
        });
        assert_kept_with_the_record_of_the_first(case, &dir, kind);
    }
}

#[cfg(unix)]
#[test]
fn the_shard_is_free_while_a_save_deletes_its_losing_copy() {
    const FILES: usize = 2000;
    let kind = EntryKind::ReadOnly;
    let was_free_while_deleting = || {
        let dir = TempDir::new().unwrap();
        let (staged, is_staged) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let losing = open(&dir, kind).ingest_build(&INTEGRITY, |staging| {
                    open(&dir, kind).ingest_build(&INTEGRITY, fill).unwrap();
                    fill(staging)?;
                    for file in 0..FILES {
                        fs::write(staging.join("lib").join(file.to_string()), "")?;
                    }
                    staged.send(staging.join("lib")).map_err(io::Error::other)
                });
                losing.unwrap();
            });
            let losing = is_staged.recv().unwrap();
            let shard = losing.ancestors().nth(2).unwrap();
            let shard = fs::File::open(shard).unwrap();
            while let Ok(left) = fs::read_dir(&losing) {
                if left.count() < FILES && shard.try_lock().is_ok() {
                    return losing.exists();
                }
            }
            false
        })
    };
    let started = Instant::now();
    while !was_free_while_deleting() {
        assert!(
            started.elapsed() < RELEASE_DEADLINE,
            "the lock was never free before the copy was gone"
        );
    }
}
