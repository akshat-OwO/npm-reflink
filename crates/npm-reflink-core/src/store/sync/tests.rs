use std::path::{Path, PathBuf};

use npm_reflink_testing::TempDir;

use super::{mark::Ground, *};
use crate::store::sys::filesystem_kind;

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
    assert_eq!(
        unconfirmed(&rebooted),
        [3],
        "a sync says nothing about contents an earlier boot lost"
    );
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

fn restore_with_tar(from: &Path, to: &Path) {
    let archive = to.with_extension("tar");
    let tar = |args: &[&std::ffi::OsStr]| {
        let status = std::process::Command::new("tar")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    tar(&[
        "-cf".as_ref(),
        archive.as_ref(),
        "-C".as_ref(),
        from.as_ref(),
        ".".as_ref(),
    ]);
    fs::create_dir(to).unwrap();
    tar(&[
        "-xpf".as_ref(),
        archive.as_ref(),
        "-C".as_ref(),
        to.as_ref(),
    ]);
}

#[test]
fn a_store_restored_from_an_archive_is_not_taken_for_one_that_lost_power() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    let elsewhere = Env::new();
    let restored = elsewhere.temp.path().join("restored");
    restore_with_tar(env.temp.path(), &restored);

    let store = Store::new(&restored).in_boot(Some(AFTER));
    assert_eq!(unconfirmed(&store), [0; 0]);
    assert!(finds(&store, 1));
    assert!(store.has_unsynced_entries());
    store.sync_new_entries().unwrap();
    assert!(!store.has_unsynced_entries());
    remove_tree_force(&restored).unwrap();
}

#[test]
fn a_mark_that_lost_its_contents_still_counts() {
    for contents in [&b""[..], &[0; 40], b"12 3"] {
        let env = Env::new();
        publish(&env.store(Some(BEFORE)), 1);
        fs::write(env.sync_dir().join(format!("boot-{BEFORE}")), contents).unwrap();
        assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1], "{contents:?}");
    }
}

#[test]
fn a_mark_copied_within_its_boot_is_made_anew_before_an_entry_relies_on_it() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    let mark = env.sync_dir().join(format!("boot-{BEFORE}"));
    fs::rename(&mark, mark.with_extension("original")).unwrap();
    fs::copy(mark.with_extension("original"), &mark).unwrap();
    fs::remove_file(mark.with_extension("original")).unwrap();
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [0; 0], "a copy");
    publish(&env.store(Some(BEFORE)), 2);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 2]);
}

#[test]
fn a_store_that_another_machine_may_use_loses_no_entry_to_a_reboot() {
    let env = Env::new();
    let on = |boot, ground| Store::new(env.temp.path()).in_boot_on(Some(boot), ground);
    let entry = publish(&on(BEFORE, Ground::MaybeShared), 1);
    let other_machine = on(AFTER, Ground::MaybeShared);
    assert!(finds(&other_machine, 1));
    let host = on("33333333-cccc", Ground::TellsReboots);
    assert!(finds(&host, 1), "the disk is in this machine");
    assert!(entry.path().is_dir(), "an install may be copying from it");
    assert_eq!(unconfirmed(&host), [0; 0]);
}

#[test]
fn a_reader_on_another_machine_is_enough_to_leave_entries_alone() {
    let env = Env::new();
    let on = |boot, ground| Store::new(env.temp.path()).in_boot_on(Some(boot), ground);
    publish(&on(BEFORE, Ground::TellsReboots), 1);
    assert!(finds(&on("33333333-cccc", Ground::MaybeShared), 1));
    assert!(finds(&on(AFTER, Ground::TellsReboots), 1));
}

#[test]
fn a_store_in_an_image_layer_keeps_its_entries_in_every_new_container() {
    let env = Env::new();
    let on = |boot, ground| Store::new(env.temp.path()).in_boot_on(Some(boot), ground);
    publish(&on(BEFORE, Ground::CannotTell), 1);
    let container = on(AFTER, Ground::CannotTell);
    assert!(finds(&container, 1));
    assert_eq!(unconfirmed(&container), [0; 0]);
}

#[test]
fn a_sync_without_a_mark_writes_nothing() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    fs::remove_dir_all(env.sync_dir()).unwrap();
    assert_eq!(store.sync_new_entries().unwrap(), SyncRound::Done);
    assert!(!env.sync_dir().exists(), "a store of an older version");

    publish(&store, 2);
    store.look_for_the_mark_again();
    publish(&store, 3);
    store.sync_new_entries().unwrap();
    let written = || {
        fs::metadata(env.sync_dir().join("confirmed"))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = written();
    store.sync_new_entries().unwrap();
    assert_eq!(written(), before);
}

#[test]
fn a_sync_that_cannot_see_every_entry_keeps_the_mark() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = Env::new();
    let store = env.store(Some(BEFORE));
    let entry = publish(&store, 1);
    let shard = entry.path().parent().unwrap();
    let set_mode = |mode| {
        fs::set_permissions(shard, fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o000);
    if fs::read_dir(shard).is_ok() {
        set_mode(0o755);
        return;
    }
    let rebooted = env.store(Some(AFTER));
    let synced = rebooted.sync_new_entries();
    set_mode(0o755);
    assert!(synced.is_err());
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
    assert_eq!(unconfirmed(&rebooted), [1]);
}

#[test]
fn an_install_in_progress_keeps_its_mark() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    let check = env.store(Some(BEFORE));
    let installing = store.read_guard().unwrap();
    assert_eq!(check.sync_new_entries().unwrap(), SyncRound::StoreInUse);
    publish(&store, 3);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 3]);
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

fn is_stored(store: &Store, seed: u8) -> bool {
    store
        .entry_path(&Integrity::from_sha512_bytes([seed; 64]))
        .is_dir()
}

fn finds(store: &Store, seed: u8) -> bool {
    store
        .lookup(&Integrity::from_sha512_bytes([seed; 64]))
        .is_some()
}

#[test]
fn an_install_after_a_reboot_replaces_only_the_unsynced_entries_it_needs() {
    let env = Env::new();
    let store = env.store(Some(BEFORE));
    publish(&store, 1);
    store.sync_new_entries().unwrap();
    publish(&store, 2);
    publish(&store, 3);

    let rebooted = env.store(Some(AFTER));
    assert!(finds(&rebooted, 1), "synced before the reboot");
    assert!(!finds(&rebooted, 2), "never synced");
    assert!(!is_stored(&rebooted, 2));
    assert!(is_stored(&rebooted, 3), "not needed, so not touched");

    let unpacked_again = publish(&rebooted, 2);
    assert!(finds(&rebooted, 2));
    let next_process = env.store(Some(AFTER));
    assert!(finds(&next_process, 2), "published in this boot");
    assert_eq!(
        next_process.lookup(unpacked_again.integrity()).unwrap(),
        unpacked_again
    );
    assert_eq!(unconfirmed(&next_process), [3]);
    assert_eq!(
        unconfirmed(&env.store(Some("33333333-cccc"))),
        [2, 3],
        "another reboot before the sync"
    );
}

#[test]
fn two_installs_that_replace_the_same_unsynced_entry_share_the_first_one() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    let first = env.store(Some(AFTER));
    let second = env.store(Some(AFTER));
    let mut published = None;
    let shared = second
        .ingest_with(&Integrity::from_sha512_bytes([1; 64]), |dst| {
            published = identity_of(publish(&first, 1).path());
            fs::create_dir(dst)?;
            fs::write(dst.join("index.js"), [1; 100])
        })
        .unwrap();
    assert!(published.is_some());
    assert_eq!(identity_of(shared.path()), published);
    assert!(finds(&first, 1) && finds(&env.store(Some(AFTER)), 1));
    assert_eq!(identity_of(shared.path()), published, "nobody set it aside");
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [0; 0]);
}

#[test]
fn an_install_goes_on_when_another_process_never_lets_go_of_the_vouched_list() {
    let env = Env::new();
    for seed in 1..=3 {
        publish(&env.store(Some(BEFORE)), seed);
    }
    let vouched = fs::File::create(env.sync_dir().join(format!("vouched-{AFTER}"))).unwrap();
    vouched.lock().unwrap();
    let store = env.store(Some(AFTER));
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let used = [1, 2, 3].map(|seed| finds(&store, seed));
        publish(&store, 4);
        done.send((used, finds(&store, 4))).unwrap();
    });
    let result = finished.recv_timeout(Duration::from_secs(10));
    assert_eq!(result, Ok(([true; 3], true)), "one wait, then as before");
    drop(vouched);
}

#[test]
fn an_unsynced_entry_with_content_hashes_is_kept_if_they_match() {
    for lost in [false, true] {
        let env = Env::new();
        let integrity = Integrity::from_sha512_bytes([7; 64]);
        let build = env
            .store(Some(BEFORE))
            .ingest_build(&integrity, |dst| {
                fs::create_dir(dst)?;
                fs::write(dst.join("built.node"), [7; 100])
            })
            .unwrap();
        if lost {
            let file = build.path().join("built.node");
            let written = fs::metadata(&file).unwrap().modified().unwrap();
            remove_tree_force(build.path()).unwrap();
            fs::create_dir(build.path()).unwrap();
            fs::write(&file, [0; 100]).unwrap();
            set_modified(&file, written);
        }
        for process in 1..=2 {
            let rebooted = env.store(Some(AFTER));
            assert_eq!(finds(&rebooted, 7), !lost, "lost={lost} process={process}");
        }
        assert_eq!(unconfirmed(&env.store(Some(AFTER))), [0; 0], "lost={lost}");
    }
}

#[test]
fn a_system_that_cannot_name_its_boot_uses_every_entry_and_clears_no_doubt() {
    let env = Env::new();
    publish(&env.store(Some(BEFORE)), 1);
    publish(&env.store(None), 2);
    let unnamed = env.store(None);
    assert!(finds(&unnamed, 1) && finds(&unnamed, 2));
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 2]);

    assert_eq!(unnamed.sync_new_entries().unwrap(), SyncRound::Done);
    assert_eq!(env.marks(), [format!("boot-{BEFORE}")]);
    assert_eq!(unconfirmed(&env.store(Some(AFTER))), [1, 2]);

    fs::remove_file(env.sync_dir().join(format!("boot-{BEFORE}"))).unwrap();
    publish(&unnamed, 3);
    assert_eq!(unnamed.sync_new_entries().unwrap(), SyncRound::Done);
    assert_eq!(env.marks(), [""; 0], "installs on this system stay cheap");
}

fn set_modified(path: &Path, at: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}

#[test]
fn the_platform_names_this_boot_and_syncs_a_folder() {
    let env = Env::new();
    let boot = this_boot().unwrap();
    assert_eq!(this_boot(), Some(boot));
    let file = env.temp.path().join("new");
    fs::write(&file, "").unwrap();
    assert!(created_at(&file).is_some());
    assert!(filesystem_kind(env.temp.path()).is_some());
    sync_filesystem_of(env.temp.path()).unwrap();
}
