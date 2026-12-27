use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use super::{
    pending::{NpmProcess, OwedList, PendingChecks},
    quiet::QuietStore,
    tests::{TestEnv, append_raw_tar_entry, finish_tar_gz, make_writable_recursive},
    *,
};
use crate::{
    integrity_lookup::Sha1Digest,
    pause,
    store::{STORE_VERSION_DIR, SYNC_DIR},
};

const IDLE: Duration = Duration::from_millis(200);
const NEVER_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const LONG_AGO: Duration = Duration::from_secs(60 * 60);
const DEADLINE: Duration = Duration::from_secs(60);
const CONTENTS: &str = "module.exports = 1;\n";

const fn once_idle_for(idle: Duration) -> CheckWait {
    CheckWait {
        idle,
        idle_before_sync: idle,
        is_running: |_| false,
    }
}

struct Installed {
    env: TestEnv,
    used: UsedEntries,
    file: PathBuf,
}

impl Installed {
    fn new() -> Self {
        let env = TestEnv::new();
        let mut tar = Vec::new();
        append_raw_tar_entry(
            &mut tar,
            "package/index.js",
            EntryType::Regular,
            0o644,
            None,
            CONTENTS.as_bytes(),
        );
        let integrity = env.put_blob(&finish_tar_gz(tar));
        env.bridge.ensure(&integrity).unwrap();
        let entry = env.store.lookup(&integrity).unwrap();
        let used = UsedEntries {
            store_root: env.store.root().to_path_buf(),
            cacache_dir: env.bridge.cacache_dir().to_path_buf(),
            entries: BTreeMap::from([((entry.kind(), integrity), None)]),
        };
        let file = entry.path().join("index.js");
        Self { env, used, file }
    }

    fn damage(&self) {
        make_writable_recursive(self.file.parent().unwrap()).unwrap();
        fs::remove_file(&self.file).unwrap();
        self.seal_as_an_install_does();
    }

    fn seal_as_an_install_does(&self) {
        for (_, integrity) in self.used.entries.keys() {
            self.env.store.lookup(integrity).unwrap();
        }
    }

    fn is_sound(&self) -> bool {
        fs::read_to_string(&self.file).is_ok_and(|contents| contents == CONTENTS)
    }

    fn owe(&self, project: &str, npm: Option<&NpmProcess>) {
        self.used
            .owe_check(&InstallUse {
                project: Path::new(project),
                started: SystemTime::now(),
                npm,
            })
            .unwrap();
    }

    fn owe_after_only_adding_entries(&self) {
        let added_only = UsedEntries {
            entries: BTreeMap::new(),
            ..self.used.clone()
        };
        added_only
            .owe_check(&InstallUse {
                project: Path::new("/app"),
                started: SystemTime::now(),
                npm: None,
            })
            .unwrap();
    }

    fn pending(&self) -> PendingChecks {
        PendingChecks::of(self.env.store.root())
    }

    fn pending_dir(&self) -> PathBuf {
        self.env
            .store
            .root()
            .join(STORE_VERSION_DIR)
            .join(PENDING_CHECKS_DIR)
    }

    fn pending_files(&self) -> Vec<PathBuf> {
        fs::read_dir(self.pending_dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn merge(&self) {
        self.pending()
            .merge(|key| self.env.store.has_entry(key), |_| false, false)
            .unwrap();
    }

    fn age_owed_checks(&self, age: Duration) {
        for path in self.pending_files() {
            let mut list = OwedList::parse(&fs::read_to_string(&path).unwrap()).unwrap();
            for install in &mut list.installs {
                install.since = SystemTime::now() - age;
            }
            fs::write(&path, list.render().unwrap()).unwrap();
        }
    }
}

fn in_background<T: Send + 'static>(
    work: impl FnOnce(&mpsc::Sender<T>) + Send + 'static,
) -> mpsc::Receiver<T> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || work(&send));
    receive
}

fn check_in_background(store: &Store, wait: CheckWait) -> mpsc::Receiver<bool> {
    let store = store.clone();
    in_background(move |done| done.send(check_pending(&store, wait).is_ok()).unwrap())
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_check_that_was_killed_is_finished_by_the_next_one() {
    let installed = Installed::new();
    installed.damage();
    installed.owe("/app", None);
    installed.merge();
    assert!(installed.pending().claim_merged().unwrap().is_some());

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(installed.is_sound());
    assert_eq!(installed.pending_files(), Vec::<PathBuf>::new());
}

#[test]
fn a_tarball_npm_keeps_under_its_sha1_proves_an_entry_wrong() {
    let mut installed = Installed::new();
    let (&(kind, integrity), _) = installed.used.entries.first_key_value().unwrap();
    let cacache = installed.env.bridge.cacache_dir();
    let blob = content_path(cacache, &integrity);
    let sha1: [u8; 20] = Sha1::digest(fs::read(&blob).unwrap()).into();
    let alias = sha1_content_path(cacache, &sha1);
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    fs::rename(&blob, &alias).unwrap();
    installed.env.store.file_new_records().unwrap();
    fs::remove_file(installed.env.store.entry_record_path(&integrity, kind)).unwrap();
    installed.damage();
    installed.used.entries = BTreeMap::from([((kind, integrity), Some(Sha1Digest(sha1)))]);
    installed.owe("/app", None);

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();

    assert!(installed.is_sound());
}

#[test]
fn the_tarball_is_found_in_any_cache_an_owing_install_used() {
    let mut installed = Installed::new();
    let (&(kind, integrity), _) = installed.used.entries.first_key_value().unwrap();
    installed.env.store.file_new_records().unwrap();
    fs::remove_file(installed.env.store.entry_record_path(&integrity, kind)).unwrap();
    installed.damage();
    installed.owe("/cached", None);
    let caches = npm_reflink_testing::TempDir::new().unwrap();
    for project in ["empty", "unreadable"] {
        installed.used.cacache_dir = caches.path().join(project);
        installed.owe(project, None);
        installed.merge();
    }
    let blob = content_path(&caches.path().join("unreadable"), &integrity);
    fs::create_dir_all(blob).unwrap();

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();

    assert!(installed.is_sound());
}

#[test]
fn unreadable_lists_are_deleted_and_do_not_stop_the_others() {
    let installed = Installed::new();
    installed.damage();
    installed.owe("/app", None);
    for (name, contents) in [
        ("empty", &b""[..]),
        ("text", b"not a list\nat all\n"),
        ("binary", b"\xff\xfe\x00\n"),
        ("no-entries", b"[]\n"),
    ] {
        fs::write(installed.pending_dir().join(name), contents).unwrap();
    }
    installed.owe("/app", None);

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(installed.is_sound());
    assert_eq!(installed.pending_files(), Vec::<PathBuf>::new());
}

#[test]
fn owed_checks_merge_into_one_list_without_repeats_or_removed_entries() {
    let installed = Installed::new();
    installed.owe("/first", None);
    installed.age_owed_checks(LONG_AGO);
    installed.owe("/last", None);
    let mut removed = installed.used.clone();
    removed.entries = BTreeMap::from([(
        (
            crate::store::EntryKind::ReadOnly,
            Integrity::from_sha512_bytes([9; 64]),
        ),
        None,
    )]);
    removed
        .owe_check(&InstallUse {
            project: Path::new("/removed"),
            started: SystemTime::now(),
            npm: None,
        })
        .unwrap();
    assert_eq!(installed.pending_files().len(), 3);

    installed.merge();
    assert_eq!(installed.pending_files().len(), 1);
    let list = installed.pending().claim_merged().unwrap().unwrap();
    assert_eq!(list.entries.len(), 1);
    let [install] = &list.installs[..] else {
        panic!("one install still owes a check: {:?}", list.installs);
    };
    assert_eq!(install.project, "/last");
    assert!(
        install.since.elapsed().unwrap() >= LONG_AGO,
        "the entry was owed since the first install"
    );
}

#[test]
fn lists_do_not_pile_up_where_no_check_ever_runs() {
    let installed = Installed::new();
    for at in 0..250 {
        installed.owe(&format!("/app-{at}"), None);
        assert!(installed.pending_files().len() <= 100);
    }
    installed.merge();
    let list = installed.pending().claim_merged().unwrap().unwrap();
    assert_eq!(list.installs[0].project, "/app-249", "the newest is kept");
}

#[test]
fn one_process_waits_for_the_store_and_takes_over_later_checks() {
    let installed = Installed::new();
    let store = &installed.env.store;
    installed.owe("/first", None);
    assert!(!installed.used.is_awaited_by_a_check(), "none ran yet");
    fs::write(store.check_lock_path(), "").unwrap();
    assert!(!installed.used.is_awaited_by_a_check(), "it was killed");
    let first = check_in_background(store, once_idle_for(Duration::from_secs(2)));
    wait_until("the first check to wait", || {
        installed.used.is_awaited_by_a_check()
    });
    installed.damage();
    installed.owe("/second", None);

    let second = check_in_background(store, once_idle_for(NEVER_IDLE));
    assert!(second.recv_timeout(DEADLINE).unwrap());
    assert!(first.try_recv().is_err(), "the first check still waits");
    assert!(first.recv_timeout(DEADLINE).unwrap());
    assert!(installed.is_sound());
    assert_eq!(installed.pending_files(), Vec::<PathBuf>::new());
}

#[test]
fn a_check_an_install_leaves_to_a_process_that_is_about_to_end_is_done() {
    let installed = Rc::new(Installed::new());
    let store = &installed.env.store;
    drop(store.read_guard().unwrap());
    check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
    installed.owe_after_only_adding_entries();
    let late = Rc::clone(&installed);
    let has_left = Rc::new(Cell::new(false));
    let left = Rc::clone(&has_left);
    let _about_to_end = pause::at_points(move || {
        if !left.get() && late.pending_files().is_empty() {
            late.owe_after_only_adding_entries();
            left.set(late.used.is_awaited_by_a_check());
        }
        Ok(())
    });

    check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(has_left.get(), "the install found the lock held");
    assert_eq!(installed.pending_files(), Vec::<PathBuf>::new());
}

#[test]
fn a_waiting_check_ends_when_the_store_is_deleted() {
    static WAITS: AtomicBool = AtomicBool::new(false);

    let installed = Installed::new();
    let store = &installed.env.store;
    let npm = NpmProcess {
        pid: 1,
        namespace: None,
    };
    installed.owe("/app", Some(&npm));
    let wait = CheckWait {
        is_running: |_| {
            WAITS.store(true, Ordering::Relaxed);
            true
        },
        ..once_idle_for(NEVER_IDLE)
    };
    let check = check_in_background(store, wait);
    wait_until("the check to wait", || WAITS.load(Ordering::Relaxed));
    make_writable_recursive(store.root()).unwrap();
    fs::remove_dir_all(store.root()).unwrap();
    assert!(check.recv_timeout(DEADLINE).unwrap());
    assert!(!store.root().exists(), "the check made the store again");
}

#[test]
fn a_check_waits_for_npm_and_for_installs_and_gives_way_to_new_ones() {
    static NPM_RUNS: AtomicBool = AtomicBool::new(true);
    static WAITS: AtomicBool = AtomicBool::new(false);

    let installed = Installed::new();
    let store = &installed.env.store;
    installed.damage();
    let npm = NpmProcess {
        pid: 1,
        namespace: None,
    };
    installed.owe("/app", Some(&npm));
    let owed = installed.pending_files();
    drop(store.try_evict_guard().unwrap());
    let install = Store::new(store.root());
    let guard = install.read_guard().unwrap();

    let wait = CheckWait {
        idle: IDLE,
        idle_before_sync: IDLE,
        is_running: |_| {
            WAITS.store(true, Ordering::Relaxed);
            NPM_RUNS.load(Ordering::Relaxed)
        },
    };
    let check = check_in_background(store, wait);
    drop(guard);
    wait_until("the check to wait", || WAITS.load(Ordering::Relaxed));
    assert!(check.recv_timeout(IDLE * 3).is_err(), "npm still runs");
    assert_eq!(
        installed.pending_files(),
        owed,
        "the check worked through the list while npm still ran"
    );
    let guard = install.read_guard().unwrap();
    NPM_RUNS.store(false, Ordering::Relaxed);
    assert!(check.recv_timeout(IDLE * 3).is_err(), "the store is in use");
    assert!(!installed.is_sound());
    drop(guard);
    assert!(check.recv_timeout(DEADLINE).unwrap());
    assert!(installed.is_sound());

    let mut quiet = QuietStore::new(store, once_idle_for(IDLE));
    quiet.wait().unwrap();
    drop(Store::new(store.root()).read_guard().unwrap());
    let used = store.last_use().unwrap();
    std::thread::sleep(Duration::from_millis(10));
    quiet.give_way().unwrap();
    assert!(
        used.elapsed().unwrap() >= IDLE,
        "an install began meanwhile"
    );
}

#[test]
fn a_check_that_is_long_overdue_does_not_wait_for_a_quiet_store() {
    let installed = Installed::new();
    installed.damage();
    installed.owe("/app", None);
    installed.age_owed_checks(LONG_AGO);
    let wait = CheckWait {
        idle_before_sync: Duration::ZERO,
        ..once_idle_for(NEVER_IDLE)
    };
    let check = check_in_background(&installed.env.store, wait);
    assert!(check.recv_timeout(DEADLINE).unwrap());
    assert!(installed.is_sound());
}

#[test]
fn an_overdue_check_does_one_short_slice_between_two_installs() {
    let installed = Installed::new();
    let store = &installed.env.store;
    drop(store.read_guard().unwrap());
    installed.owe("/app", None);
    installed.age_owed_checks(LONG_AGO);
    let _lock = store.try_check_lock().unwrap();
    let checked = store.clone();
    let slices = in_background(move |sliced| {
        let mut quiet = QuietStore::new(&checked, once_idle_for(NEVER_IDLE));
        quiet.wait().unwrap();
        loop {
            std::thread::sleep(Duration::from_millis(60));
            if sliced.send(()).is_err() {
                return;
            }
            if quiet.give_way().is_err() {
                return;
            }
        }
    });
    for _ in 0..3 {
        slices.recv_timeout(DEADLINE).unwrap();
        assert!(
            slices.recv_timeout(Duration::from_millis(500)).is_err(),
            "a second slice without another install"
        );
        drop(Store::new(store.root()).read_guard().unwrap());
    }
}

#[test]
fn entries_checked_longest_ago_are_checked_first() {
    let installed = Installed::new();
    let store = &installed.env.store;
    let mut tar = Vec::new();
    append_raw_tar_entry(
        &mut tar,
        "package/other.js",
        EntryType::Regular,
        0o644,
        None,
        b"",
    );
    let other = installed.env.put_blob(&finish_tar_gz(tar));
    installed.env.bridge.ensure(&other).unwrap();
    store.file_new_records().unwrap();
    let kind = store.lookup(&other).unwrap().kind();
    let first = *installed.used.entries.keys().next().unwrap();
    let mut used = installed.used.clone();
    used.entries.insert((kind, other), None);
    for (key, others) in [(first, (kind, other)), ((kind, other), first)] {
        for (key, age) in [(key, LONG_AGO * 2), (others, LONG_AGO)] {
            fs::File::options()
                .write(true)
                .open(store.entry_record_path(&key.1, key.0))
                .unwrap()
                .set_modified(SystemTime::now() - age)
                .unwrap();
        }
        used.owe_check(&InstallUse {
            project: Path::new("/app"),
            started: SystemTime::now(),
            npm: None,
        })
        .unwrap();
        check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
        assert!(store.last_checked(&key) <= store.last_checked(&others));
    }
}

#[test]
fn a_check_can_give_way_inside_a_large_file() {
    const LARGE: usize = 4 * 1024 * 1024;

    let env = TestEnv::new();
    let contents: Vec<u8> = (0..LARGE).map(|at| (at % 251) as u8).collect();
    let mut tar = Vec::new();
    append_raw_tar_entry(
        &mut tar,
        "package/large.bin",
        EntryType::Regular,
        0o644,
        None,
        &contents,
    );
    let integrity = env.put_blob(&finish_tar_gz(tar));
    env.bridge.ensure(&integrity).unwrap();
    env.store.file_new_records().unwrap();
    let entry = env.store.lookup(&integrity).unwrap();
    let check = |remove_record: bool| {
        let record = env.store.entry_record_path(&integrity, entry.kind());
        if remove_record {
            fs::remove_file(record).unwrap();
        } else {
            let file = entry.path().join("large.bin");
            make_writable_recursive(entry.path()).unwrap();
            fs::File::open(file)
                .unwrap()
                .set_modified(SystemTime::now() - LONG_AGO)
                .unwrap();
        }
        let pauses = Rc::new(Cell::new(0));
        let counted = Rc::clone(&pauses);
        let used = crate::store::Use {
            project: Path::new("/app"),
            before: SystemTime::now(),
        };
        let pausing = pause::at_points(move || {
            counted.set(counted.get() + 1);
            Ok(())
        });
        env.store
            .check_entry(&integrity, entry.kind(), &used, &|staging, hashes| {
                let blob = VerifiedBlob::open(integrity, &env.bridge.content_path(&integrity))
                    .unwrap()
                    .unwrap();
                blob.unpack(staging, integrity, hashes).unwrap();
                Ok(true)
            })
            .unwrap();
        drop(pausing);
        pauses.get()
    };
    let chunks = LARGE / (64 * 1024);
    assert!(check(false) >= chunks, "hashing a file whose mtime changed");
    assert!(
        check(true) >= chunks * 2,
        "unpacking and hashing an old entry"
    );
}

#[test]
fn a_check_after_installs_that_added_nothing_syncs_nothing() {
    let installed = Installed::new();
    let store = &installed.env.store;
    let sync_dir = store.root().join(STORE_VERSION_DIR).join(SYNC_DIR);
    let check = || {
        installed.owe("/app", None);
        check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
    };
    fs::remove_dir_all(&sync_dir).unwrap();
    check();
    assert!(!sync_dir.exists(), "a store of an older version");

    fs::create_dir(&sync_dir).unwrap();
    let confirmed = sync_dir.join("confirmed");
    fs::write(&confirmed, "untouched").unwrap();
    check();
    assert_eq!(fs::read_to_string(&confirmed).unwrap(), "untouched");
}

#[test]
fn a_sync_leaves_new_records_to_the_first_check_of_their_entries() {
    let installed = Installed::new();
    let store = &installed.env.store;
    let new_records = store.root().join(STORE_VERSION_DIR).join("new-records");
    let logged = fs::read(&new_records).unwrap();
    drop(store.read_guard().unwrap());
    installed.owe_after_only_adding_entries();
    check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(!store.has_unsynced_entries());
    assert_eq!(fs::read(&new_records).unwrap(), logged);

    installed.owe("/app", None);
    check_pending(store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(!new_records.exists());
}

#[test]
fn a_check_an_install_waits_for_does_not_wait_for_that_install() {
    let installed = Installed::new();
    let store = &installed.env.store;
    installed.owe("/app", None);
    let installing = store.read_guard().unwrap();
    let check = check_in_background(&Store::new(store.root()), once_idle_for(Duration::ZERO));
    assert_eq!(check.recv_timeout(Duration::from_secs(10)), Ok(true));
    assert!(store.has_unsynced_entries(), "left to the next check");
    drop(installing);
}

#[test]
fn a_sync_waits_for_a_longer_quiet_time_than_the_check_and_starts_over_after_an_install() {
    const IDLE_BEFORE_SYNC: Duration = Duration::from_millis(1500);
    let installed = Installed::new();
    let store = &installed.env.store;
    let sync_dir = store.root().join(STORE_VERSION_DIR).join(SYNC_DIR);
    installed.damage();
    installed.owe("/app", None);
    let (repaired_tx, repaired_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let bg_store = store.clone();
    let check = in_background(move |done| {
        let mut gated = false;
        let _gate = pause::at_points(move || {
            if !gated {
                gated = true;
                let _ = repaired_tx.send(());
                let _ = proceed_rx.recv();
            }
            Ok(())
        });
        let wait = CheckWait {
            idle_before_sync: IDLE_BEFORE_SYNC,
            ..once_idle_for(IDLE)
        };
        done.send(check_pending(&bg_store, wait).is_ok()).unwrap();
    });
    let has_synced = || sync_dir.join("confirmed").exists();
    repaired_rx.recv_timeout(DEADLINE).unwrap();
    assert!(installed.is_sound());
    assert!(!has_synced());

    std::thread::sleep(IDLE * 2);
    drop(Store::new(store.root()).read_guard().unwrap());
    let used = store.last_use().unwrap();
    proceed_tx.send(()).unwrap();
    assert!(check.recv_timeout(DEADLINE).unwrap());
    assert!(has_synced());
    assert!(used.elapsed().unwrap() >= IDLE_BEFORE_SYNC);
}

#[test]
fn a_check_after_a_reboot_settles_the_unsynced_entries_no_install_needed() {
    for (case, lost, has_tarball) in [
        ("sound", false, true),
        ("contents lost", true, true),
        ("sound, but nothing to compare it with", false, false),
    ] {
        let installed = Installed::new();
        let ((kind, integrity), _) = installed.used.entries.first_key_value().unwrap();
        let entry = installed.file.parent().unwrap();
        if lost {
            let written = fs::metadata(&installed.file).unwrap().modified().unwrap();
            make_writable_recursive(entry).unwrap();
            fs::write(&installed.file, vec![0; CONTENTS.len()]).unwrap();
            fs::File::open(&installed.file)
                .unwrap()
                .set_modified(written)
                .unwrap();
            installed.seal_as_an_install_does();
        }
        if !has_tarball {
            fs::remove_file(installed.env.bridge.content_path(integrity)).unwrap();
        }
        let rebooted = installed.env.store.clone().in_boot(Some("another-boot"));
        drop(rebooted.read_guard().unwrap());
        installed.owe_after_only_adding_entries();
        check_pending(&rebooted, once_idle_for(Duration::ZERO)).unwrap();

        assert_eq!(installed.is_sound(), has_tarball, "{case}");
        let next = installed.env.store.clone().in_boot(Some("a-third-boot"));
        assert_eq!(
            next.lookup(integrity).map(|entry| entry.kind()),
            has_tarball.then_some(*kind),
            "{case}: confirmed and synced"
        );
        assert!(!next.is_in_doubt(), "{case}");
        assert!(next.take_repair_notices().is_empty(), "{case}");
        let left_over = fs::read_dir(rebooted.trash_dir())
            .into_iter()
            .flatten()
            .count();
        assert_eq!(left_over, 0, "{case}");
    }
}

#[cfg(unix)]
#[test]
fn a_failed_overlap_cleanup_is_retried_after_permissions_recover() {
    use std::os::unix::fs::PermissionsExt as _;
    let installed = Installed::new();
    let store = &installed.env.store;
    let wait = once_idle_for(Duration::ZERO);
    let started = SystemTime::now();
    installed.damage();
    installed.owe("/first", None);
    check_pending(store, wait).unwrap();
    assert!(installed.is_sound());
    assert_eq!(store.logged_repairs().len(), 1);

    let memo = crate::git_cache::GitMemo::new(store.root());
    let git = memo.secret_or_create().unwrap();
    let build = store
        .ingest_build(&Integrity::from_sha512_bytes([0x23; 64]), |dir| {
            fs::create_dir_all(dir)?;
            fs::write(dir.join("result"), b"stale")
        })
        .unwrap();
    installed
        .used
        .owe_check(&InstallUse {
            project: Path::new("/overlap"),
            started,
            npm: None,
        })
        .unwrap();
    let shard = build.path().parent().unwrap();
    let keys = store.root().join(STORE_VERSION_DIR).join("git");
    fs::set_permissions(shard, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o555)).unwrap();
    let result = check_pending(store, wait);
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(shard, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("invalidate saved builds")
    );
    assert!(build.path().exists());
    assert_eq!(installed.pending().len(), 1);
    let source = installed.file.parent().unwrap();
    make_writable_recursive(source).unwrap();
    fs::remove_dir_all(source).unwrap();
    check_pending(&Store::new(store.root()), wait).unwrap();
    assert!(!build.path().exists());
    assert_eq!(installed.pending().len(), 0);
    assert_eq!(memo.build_secret().unwrap(), Some(git));
}
