use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use super::{
    pending::{OwedCheck, PendingChecks},
    quiet::QuietStore,
    tests::{TestEnv, append_raw_tar_entry, finish_tar_gz, make_writable_recursive},
    *,
};
use crate::{pause, store::STORE_VERSION_DIR};

const IDLE: Duration = Duration::from_millis(200);
const NEVER_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const LONG_AGO: Duration = Duration::from_secs(60 * 60);
const DEADLINE: Duration = Duration::from_secs(60);
const CONTENTS: &str = "module.exports = 1;\n";

const fn once_idle_for(idle: Duration) -> CheckWait {
    CheckWait {
        idle,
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
    }

    fn is_sound(&self) -> bool {
        fs::read_to_string(&self.file).is_ok_and(|contents| contents == CONTENTS)
    }

    fn owe(&self, project: &str, npm: Option<u32>) {
        self.used
            .owe_check(&InstallUse {
                project: Path::new(project),
                started: SystemTime::now(),
                npm,
            })
            .unwrap();
    }

    fn pending(&self) -> PendingChecks {
        PendingChecks::of(self.env.store.root())
    }

    fn pending_files(&self) -> Vec<PathBuf> {
        fs::read_dir(
            self.env
                .store
                .root()
                .join(STORE_VERSION_DIR)
                .join(PENDING_CHECKS_DIR),
        )
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
    }

    fn age_owed_check(&self, age: Duration) {
        for path in self.pending_files() {
            let text = fs::read_to_string(&path).unwrap();
            let (header, entries) = text.split_once('\n').unwrap();
            let mut owed: OwedCheck = serde_json::from_str(header).unwrap();
            owed.since = SystemTime::now() - age;
            let header = serde_json::to_string(&owed).unwrap();
            fs::write(&path, format!("{header}\n{entries}")).unwrap();
        }
    }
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
    let claimed = installed.pending().claim_oldest().unwrap().unwrap();
    drop(claimed);

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(installed.is_sound());
    assert!(installed.pending().is_empty());
}

#[test]
fn an_unreadable_owed_check_does_not_keep_the_others_from_running() {
    let installed = Installed::new();
    installed.damage();
    installed.owe("/app", None);
    let garbage = installed.pending_files()[0].with_file_name("garbage");
    fs::write(garbage, "not a check").unwrap();

    check_pending(&installed.env.store, once_idle_for(Duration::ZERO)).unwrap();
    assert!(installed.is_sound());
    assert!(installed.pending().is_empty());
}

#[test]
fn repeating_an_install_keeps_one_owed_check_that_is_as_old_as_the_first() {
    let installed = Installed::new();
    installed.owe("/app", None);
    installed.age_owed_check(LONG_AGO);
    drop(installed.pending().claim_oldest().unwrap().unwrap());

    installed.owe("/app", None);
    let owed = installed.pending().owed();
    assert_eq!(owed.len(), 2, "the claimed one and the new one");
    assert!(
        owed.iter()
            .all(|owed| owed.since.elapsed().unwrap() >= LONG_AGO)
    );
    drop(installed.pending().claim_oldest().unwrap().unwrap());
    assert_eq!(installed.pending().owed().len(), 1);
}

#[test]
fn one_process_waits_for_the_store_and_takes_over_later_checks() {
    let installed = Installed::new();
    let store = &installed.env.store;
    installed.owe("/first", None);
    std::thread::scope(|scope| {
        let (send, done) = mpsc::channel();
        scope.spawn(move || {
            check_pending(store, once_idle_for(Duration::from_secs(2))).unwrap();
            send.send(()).unwrap();
        });
        wait_until("the first check to wait", || store.has_check_lock());
        installed.damage();
        installed.owe("/second", None);

        check_pending(store, once_idle_for(NEVER_IDLE)).unwrap();
        assert!(done.try_recv().is_err(), "the first check still waits");
        done.recv_timeout(DEADLINE).unwrap();
    });
    assert!(installed.is_sound());
    assert!(installed.pending().is_empty());
}

#[test]
fn a_waiting_check_ends_when_the_store_is_deleted() {
    let installed = Installed::new();
    let store = &installed.env.store;
    installed.owe("/app", None);
    std::thread::scope(|scope| {
        let (send, done) = mpsc::channel();
        scope.spawn(move || {
            send.send(check_pending(store, once_idle_for(NEVER_IDLE)))
                .unwrap();
        });
        wait_until("the check to wait", || store.has_check_lock());
        make_writable_recursive(store.root()).unwrap();
        fs::remove_dir_all(store.root()).unwrap();
        done.recv_timeout(DEADLINE).unwrap().unwrap();
    });
    assert!(!store.root().exists(), "the check made the store again");
}

#[test]
fn a_check_waits_for_npm_and_for_installs_and_gives_way_to_new_ones() {
    static NPM_RUNS: AtomicBool = AtomicBool::new(true);

    let installed = Installed::new();
    let store = &installed.env.store;
    installed.damage();
    installed.owe("/app", Some(1));
    drop(store.try_evict_guard().unwrap());
    let install = Store::new(store.root());
    let guard = install.read_guard().unwrap();

    std::thread::scope(|scope| {
        let (send, done) = mpsc::channel();
        scope.spawn(move || {
            let wait = CheckWait {
                idle: IDLE,
                is_running: |_| NPM_RUNS.load(Ordering::Relaxed),
            };
            send.send(check_pending(store, wait)).unwrap();
        });
        drop(guard);
        assert!(done.recv_timeout(IDLE * 3).is_err(), "npm still runs");
        let guard = install.read_guard().unwrap();
        NPM_RUNS.store(false, Ordering::Relaxed);
        assert!(done.recv_timeout(IDLE * 3).is_err(), "the store is in use");
        assert!(!installed.is_sound());
        drop(guard);
        done.recv_timeout(DEADLINE).unwrap().unwrap();
    });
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
    let store = &installed.env.store;
    installed.damage();
    installed.owe("/app", None);
    installed.age_owed_check(LONG_AGO);
    std::thread::scope(|scope| {
        let (send, done) = mpsc::channel();
        scope.spawn(move || {
            send.send(check_pending(store, once_idle_for(NEVER_IDLE)))
                .unwrap();
        });
        done.recv_timeout(DEADLINE).unwrap().unwrap();
    });
    assert!(installed.is_sound());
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
