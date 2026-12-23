use std::path::{Path, PathBuf};

use npm_reflink_testing::TempDir;

use super::{sync::SyncRound, *};

const BEFORE: &str = "11111111-aaaa";
const AFTER: &str = "22222222-bbbb";

struct Env {
    temp: TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            temp: TempDir::new().unwrap(),
        }
    }

    fn store(&self, boot: Option<&str>) -> Store {
        Store::new(self.temp.path()).in_boot(boot)
    }

    fn marks(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.sync_dir())
            .into_iter()
            .flatten()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("boot-"))
            .collect();
        names.sort();
        names
    }

    fn sync_dir(&self) -> PathBuf {
        self.temp.path().join(STORE_VERSION_DIR).join(SYNC_DIR)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = remove_tree_force(&self.temp.path().join(STORE_VERSION_DIR));
    }
}

fn publish(store: &Store, seed: u8) -> StoreEntry {
    let _guard = store.read_guard().unwrap();
    store
        .ingest_with(&Integrity::from_sha512_bytes([seed; 64]), |dst| {
            fs::create_dir(dst)?;
            fs::write(dst.join("index.js"), [seed; 100])
        })
        .unwrap()
}

fn unconfirmed(store: &Store) -> Vec<u8> {
    store
        .unconfirmed_entries()
        .unwrap()
        .iter()
        .map(|(_, integrity)| integrity.as_bytes()[0])
        .collect()
}

#[test]
fn only_the_first_entry_of_a_boot_is_announced_and_only_until_it_is_synced() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    assert!(!store.has_unsynced_entries());
    publish(&store, 1);
    let mark = env.sync_dir().join(format!("boot-{BEFORE}"));
    let announced = fs::metadata(&mark).unwrap().modified().unwrap();
    publish(&store, 2);
    publish(&env.store(Some(BEFORE)), 3);
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
    assert_eq!(fs::metadata(&mark).unwrap().modified().unwrap(), announced);
    assert!(store.has_unsynced_entries());

    assert_eq!(store.sync_new_entries().unwrap(), SyncRound::Done);
    assert_eq!(env.marks(), [""; 0]);
    assert!(!store.has_unsynced_entries());

    publish(&store, 1);
    assert_eq!(env.marks(), [""; 0], "nothing was published");
    publish(&store, 4);
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
}

#[test]
fn after_a_reboot_only_entries_that_were_never_synced_are_unconfirmed() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    publish(&store, 2);
    store.sync_new_entries().unwrap();
    publish(&store, 3);
    assert_eq!(unconfirmed(&env.store(Some(BEFORE))), [0; 0], "same boot");

    let rebooted = env.store(Some(AFTER));
    assert_eq!(unconfirmed(&rebooted), [3]);

    publish(&rebooted, 4);
    assert_eq!(rebooted.sync_new_entries().unwrap(), SyncRound::Done);
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
    assert!(
        unconfirmed(&rebooted).contains(&3),
        "a sync says nothing about contents an earlier boot lost"
    );
}

#[test]
fn a_boot_nobody_can_name_is_never_taken_for_this_one() {
    let env = Env::new();
    publish(&env.store(None), 1);
    assert_eq!(unconfirmed(&env.store(None)), [1]);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1]);
}

#[test]
fn an_entry_published_again_is_unconfirmed_although_its_predecessor_was_synced() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    let entry = publish(&store, 1);
    store.sync_new_entries().unwrap();
    remove_tree_force(entry.path()).unwrap();
    publish(&store, 1);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1]);
}

#[test]
fn a_list_of_synced_entries_that_lost_contents_confirms_nothing() {
    for damage in [Vec::new(), b"packages sha512-".to_vec(), vec![0; 400]] {
        let env = Env::new();
        let store = env.store(Some(BEFORE));
        publish(&store, 1);
        store.sync_new_entries().unwrap();
        publish(&store, 2);
        fs::write(env.sync_dir().join("confirmed"), damage).unwrap();
        assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 2]);
    }
}

#[test]
fn a_store_copied_with_its_times_is_not_taken_for_one_that_lost_power() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    let mark = env.sync_dir().join(format!("boot-{BEFORE}"));
    let long_ago = SystemTime::now() - Duration::from_secs(60);
    set_modified(&mark, long_ago);

    let elsewhere = env.store(Some(AFTER));
    assert_eq!(unconfirmed(&elsewhere), [0; 0]);
    assert!(elsewhere.has_unsynced_entries());
    elsewhere.sync_new_entries().unwrap();
    assert_eq!(env.marks(), [""; 0]);
}

#[test]
fn a_mark_copied_within_its_boot_is_made_anew_before_an_entry_relies_on_it() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    let mark = env.sync_dir().join(format!("boot-{BEFORE}"));
    set_modified(&mark, SystemTime::now() - Duration::from_secs(60));
    publish(&env.store(Some(BEFORE)), 2);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 2]);
}

#[test]
fn an_install_in_progress_keeps_its_mark() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    let check = env.store(Some(BEFORE));
    let installing = store.read_guard().unwrap();
    assert_eq!(check.sync_new_entries().unwrap(), SyncRound::StoreInUse);
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
    drop(installing);

    assert_eq!(check.sync_new_entries().unwrap(), SyncRound::Done);
    publish(&store, 2);
    assert_eq!(
        env.marks(),
        [format!("boot-{BEFORE}")],
        "the same install process publishes again after the mark was removed"
    );
}

#[test]
fn an_interrupted_sync_leaves_its_entries_unconfirmed() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    let mark = env.sync_dir().join(format!("boot-{BEFORE}"));
    fs::rename(&mark, mark.with_extension("syncing")).unwrap();
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1]);
    assert!(store.has_unsynced_entries());
    store.sync_new_entries().unwrap();
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [0; 0]);
}

fn set_modified(path: &Path, at: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}
