use std::{collections::VecDeque, sync::Mutex, thread, time::Instant};

use super::{record::scan_tree, repair::locked, *};

const CHECK_LOCK_FILE: &str = "check.lock";
const JUST_UNSEALED: Duration = Duration::from_secs(60);
const PUBLISHING_TAKES: Duration = Duration::from_millis(20);
const JUST_ADDED: Duration = Duration::from_secs(1);
const DELETING_SHOWS_WITHIN: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
pub(super) struct DeletionWatch(Mutex<Option<Watched>>);

#[derive(Debug)]
struct Watched {
    locks: [SeenFile; 2],
    folders: Vec<WatchedFolder>,
    sealed_entry: Option<PathBuf>,
    added: VecDeque<(PathBuf, Instant)>,
    is_going: bool,
}

#[derive(Debug)]
struct SeenFile {
    path: PathBuf,
    was_there: bool,
}

impl SeenFile {
    fn is_gone(&mut self) -> bool {
        let is_there = self.path.is_file();
        let is_gone = self.was_there && !is_there;
        self.was_there |= is_there;
        is_gone
    }
}

#[derive(Debug)]
struct WatchedFolder {
    path: PathBuf,
    changed: Option<SystemTime>,
    subfolders: BTreeSet<OsString>,
}

impl WatchedFolder {
    fn new(path: PathBuf) -> Self {
        let changed = changed_at(&path);
        let subfolders = subfolders_of(&path);
        Self {
            path,
            changed,
            subfolders,
        }
    }

    fn lost_a_folder(&mut self) -> bool {
        let changed = changed_at(&self.path);
        if changed == self.changed {
            return false;
        }
        let is_gone = changed.is_none();
        let subfolders = subfolders_of(&self.path);
        let lost = is_gone || !self.subfolders.is_subset(&subfolders);
        self.changed = changed;
        self.subfolders = subfolders;
        lost
    }
}

fn changed_at(folder: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(folder)
        .and_then(|meta| meta.modified())
        .ok()
}

fn subfolders_of(folder: &Path) -> BTreeSet<OsString> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name())
        .filter(|name| {
            !name
                .as_encoded_bytes()
                .starts_with(STAGING_PREFIX.as_bytes())
        })
        .collect()
}

#[cfg(unix)]
fn is_just_unsealed(entry: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    fs::symlink_metadata(entry).is_ok_and(|meta| {
        let since = u64::try_from(meta.ctime())
            .ok()
            .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
        meta.is_dir()
            && !is_dir_read_only(&meta)
            && since.is_some_and(|at| at.elapsed().is_ok_and(|age| age < JUST_UNSEALED))
    })
}

#[cfg(not(unix))]
fn is_just_unsealed(_entry: &Path) -> bool {
    false
}

impl Watched {
    fn is_going(&mut self) -> bool {
        if self.is_going {
            return true;
        }
        let was_unsealed = || {
            self.sealed_entry.as_deref().is_some_and(|entry| {
                is_just_unsealed(entry) && {
                    thread::sleep(PUBLISHING_TAKES);
                    is_just_unsealed(entry)
                }
            })
        };
        if was_unsealed() {
            self.end_on_a_suspicion();
        } else if self.lost_a_path() {
            self.is_going = true;
            self.take_back_what_was_just_added();
        }
        self.is_going
    }

    fn lost_a_path(&mut self) -> bool {
        self.locks.iter_mut().any(SeenFile::is_gone)
            || self.folders.iter_mut().any(WatchedFolder::lost_a_folder)
    }

    fn end_on_a_suspicion(&mut self) {
        self.is_going = true;
        loop {
            if self.lost_a_path() {
                self.take_back_what_was_just_added();
                return;
            }
            self.forget_what_was_added_earlier();
            if self.added.is_empty() {
                return;
            }
            thread::sleep(PUBLISHING_TAKES);
        }
    }

    fn forget_what_was_added_earlier(&mut self) {
        while self
            .added
            .front()
            .is_some_and(|(_, at)| at.elapsed() >= JUST_ADDED)
        {
            self.added.pop_front();
        }
    }

    fn take_back_what_was_just_added(&mut self) {
        self.forget_what_was_added_earlier();
        for (path, _) in self.added.drain(..).rev() {
            if fs::remove_dir(&path).is_err() && fs::remove_file(&path).is_ok() {
                let _ = path.parent().map(fs::remove_dir);
            }
        }
    }
}

#[must_use = "the store is watched until this is dropped"]
pub(crate) struct WatchingForDeletion(Store);

impl Drop for WatchingForDeletion {
    fn drop(&mut self) {
        *locked(&self.0.deletion.0) = None;
    }
}

impl Store {
    pub(crate) fn check_lock_path(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(CHECK_LOCK_FILE)
    }

    pub(crate) fn watch_for_deletion(&self) -> WatchingForDeletion {
        let kinds = [EntryKind::ReadOnly, EntryKind::Writable];
        let folders = std::iter::once(self.root.join(STORE_VERSION_DIR))
            .chain(kinds.map(|kind| self.entries_dir_of(kind)))
            .chain(kinds.map(|kind| self.records_dir_of(kind)));
        let mut watched = Watched {
            locks: [
                SeenFile {
                    path: self.check_lock_path(),
                    was_there: true,
                },
                SeenFile {
                    path: self.lock_path(),
                    was_there: false,
                },
            ],
            folders: folders.map(WatchedFolder::new).collect(),
            sealed_entry: None,
            added: VecDeque::new(),
            is_going: false,
        };
        watched.is_going();
        *locked(&self.deletion.0) = Some(watched);
        WatchingForDeletion(self.clone())
    }

    pub(super) fn is_watched_for_deletion(&self) -> bool {
        locked(&self.deletion.0).is_some()
    }

    pub(crate) fn is_being_deleted(&self) -> bool {
        locked(&self.deletion.0)
            .as_mut()
            .is_some_and(Watched::is_going)
    }

    pub(crate) fn ensure_not_being_deleted(&self) -> io::Result<()> {
        if self.is_being_deleted() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the store is being deleted",
            ));
        }
        Ok(())
    }

    pub(super) fn note_added(&self, path: &Path) {
        if let Some(watched) = locked(&self.deletion.0).as_mut() {
            watched.forget_what_was_added_earlier();
            watched
                .added
                .push_back((path.to_path_buf(), Instant::now()));
        }
    }

    pub(super) fn turn_to(&self, (kind, integrity): &EntryKey) -> io::Result<()> {
        if let Some(watched) = locked(&self.deletion.0).as_mut() {
            watched.sealed_entry =
                (*kind == EntryKind::ReadOnly).then(|| self.entry_path_of(integrity, *kind));
        }
        self.ensure_not_being_deleted()
    }

    pub(super) fn ensure_damage_is_no_deletion(&self, entry: &StoreEntry) -> io::Result<()> {
        let paths = || -> Result<Vec<PathBuf>, io::ErrorKind> {
            let found = scan_tree(&entry.path).map_err(|err| err.kind())?;
            Ok(found.into_iter().map(|found| found.path).collect())
        };
        let before = paths();
        thread::sleep(DELETING_SHOWS_WITHIN);
        let after = paths();
        let is_settled = before == after && after != Err(io::ErrorKind::NotFound);
        let was_moved_away = !is_real_dir(&entry.path);
        if !is_settled
            && !was_moved_away
            && let Some(watched) = locked(&self.deletion.0).as_mut()
        {
            watched.end_on_a_suspicion();
        }
        self.ensure_not_being_deleted()
    }
}
