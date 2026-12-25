use std::{io::Write as _, sync::Mutex};

use super::{
    record::ensure_folder,
    repair::locked,
    sys::{boot_id, created_at, sync_filesystem_of},
    *,
};
use crate::{fault, pause, store_lock::EvictLock};

pub const SYNC_DIR: &str = "sync";

pub const SKIP_SYNC_ENV: &str = "NPM_REFLINK_TEST_SKIP_SYNC";

const BOOT_ID_ENV: &str = "NPM_REFLINK_TEST_BOOT_ID";

const CONFIRMED_FILE: &str = "confirmed";
const CHECKSUM_PREFIX: &str = "blake3-";
const UNKNOWN_TIME: &str = "-";

mod doubt;
use doubt::Doubt;

mod mark;
use mark::{Ground, Mark, Origin};

#[cfg(unix)]
#[cfg(test)]
mod tests;

#[derive(Debug, Default)]
pub(super) struct SyncState {
    boot: OnceLock<Option<String>>,
    ground: OnceLock<Ground>,
    pub(super) is_marked: Mutex<bool>,
    doubt: OnceLock<Option<Mutex<Doubt>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncRound {
    Done,
    StoreInUse,
    CannotLock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct EntryIdentity {
    inode: u64,
    created: Option<Duration>,
}

type Confirmed = BTreeMap<EntryKey, EntryIdentity>;
type Trusted = BTreeSet<(EntryKey, EntryIdentity)>;
type Present = BTreeMap<EntryKey, Option<EntryIdentity>>;

#[derive(Debug)]
pub(crate) struct SyncedEntries(Confirmed);

impl SyncedEntries {
    pub(crate) fn include(&self, key: &EntryKey, entry: &Path) -> bool {
        let confirmed = self.0.get(key);
        confirmed.is_some() && confirmed == identity_of(entry).as_ref()
    }
}

#[cfg(unix)]
fn identity_of(entry: &Path) -> Option<EntryIdentity> {
    use std::os::unix::fs::MetadataExt as _;

    Some(EntryIdentity {
        inode: fs::symlink_metadata(entry).ok()?.ino(),
        created: created_at(entry).and_then(|at| at.duration_since(UNIX_EPOCH).ok()),
    })
}

#[cfg(not(unix))]
fn identity_of(_entry: &Path) -> Option<EntryIdentity> {
    None
}

fn is_boot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn injected_boot() -> Option<String> {
    cfg!(debug_assertions)
        .then(|| std::env::var(BOOT_ID_ENV).ok())
        .flatten()
}

fn this_boot() -> Option<String> {
    injected_boot().or_else(boot_id).filter(|id| is_boot_id(id))
}

fn skips_the_disk() -> bool {
    cfg!(test) || cfg!(debug_assertions) && std::env::var_os(SKIP_SYNC_ENV).is_some()
}

fn render_time(at: Option<Duration>) -> String {
    at.map_or_else(|| UNKNOWN_TIME.to_owned(), |at| at.as_nanos().to_string())
}

fn line_of((kind, integrity): &EntryKey, identity: &EntryIdentity) -> String {
    format!(
        "{} {} {} {}\n",
        kind.dir_name(),
        integrity.to_sri(),
        identity.inode,
        render_time(identity.created)
    )
}

fn parse_line(line: &str) -> Option<(EntryKey, EntryIdentity)> {
    let mut fields = line.split(' ');
    let dir = fields.next()?;
    let kind = [EntryKind::ReadOnly, EntryKind::Writable]
        .into_iter()
        .find(|kind| kind.dir_name() == dir)?;
    let integrity = Integrity::parse(fields.next()?).ok()?;
    let inode = fields.next()?.parse().ok()?;
    let created = match fields.next()? {
        UNKNOWN_TIME => None,
        nanos => {
            let nanos: u128 = nanos.parse().ok()?;
            Some(Duration::new(
                u64::try_from(nanos / 1_000_000_000).ok()?,
                u32::try_from(nanos % 1_000_000_000).ok()?,
            ))
        }
    };
    Some(((kind, integrity), EntryIdentity { inode, created }))
}

fn render(confirmed: &Confirmed) -> String {
    let mut out: String = confirmed
        .iter()
        .map(|(key, identity)| line_of(key, identity))
        .collect();
    let checksum = blake3::hash(out.as_bytes()).to_hex();
    out.push_str(&format!("{CHECKSUM_PREFIX}{checksum}\n"));
    out
}

fn parse(text: &str) -> Option<Confirmed> {
    let (lines, checksum) = text.rsplit_once(CHECKSUM_PREFIX)?;
    if checksum.strip_suffix('\n')? != blake3::hash(lines.as_bytes()).to_hex().as_str() {
        return None;
    }
    lines.lines().map(parse_line).collect()
}

pub(super) fn folders_in(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let found = match fs::read_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        found => found?,
    };
    let mut folders = Vec::new();
    for entry in found {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            folders.push(entry.path());
        }
    }
    Ok(folders)
}

pub(super) fn integrity_at(entry: &Path) -> Option<Integrity> {
    let rest = entry.file_name()?.to_str()?;
    let shard = entry.parent()?.file_name()?.to_str()?;
    Integrity::from_hex(shard, rest)
}

#[cfg(unix)]
fn filesystem_of(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;

    fs::metadata(dir).ok().map(|meta| meta.dev())
}

#[cfg(not(unix))]
fn filesystem_of(dir: &Path) -> Option<u64> {
    dir.exists().then_some(0)
}

impl Store {
    #[cfg(test)]
    pub(crate) fn in_boot(self, boot: Option<&str>) -> Self {
        self.in_boot_on(boot, Ground::TellsReboots)
    }

    #[cfg(test)]
    fn in_boot_on(mut self, boot: Option<&str>, ground: Ground) -> Self {
        let state = SyncState::default();
        let _ = state.boot.set(boot.map(str::to_owned));
        let _ = state.ground.set(ground);
        self.sync = Arc::new(state);
        self
    }

    fn boot(&self) -> Option<&str> {
        self.sync.boot.get_or_init(this_boot).as_deref()
    }

    pub(super) fn sync_dir(&self) -> PathBuf {
        self.root.join(STORE_VERSION_DIR).join(SYNC_DIR)
    }

    pub(crate) fn has_unsynced_entries(&self) -> bool {
        self.marks()
            .is_ok_and(|marks| marks.iter().any(|mark| mark.origin != Origin::LostBoot))
    }

    fn confirmed(&self) -> Confirmed {
        fs::read_to_string(self.sync_dir().join(CONFIRMED_FILE))
            .ok()
            .as_deref()
            .and_then(parse)
            .unwrap_or_default()
    }

    pub(crate) fn synced_entries(&self) -> SyncedEntries {
        SyncedEntries(self.confirmed())
    }

    fn present(&self) -> io::Result<Present> {
        let mut present = Present::new();
        for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
            for shard in folders_in(&self.entries_dir_of(kind))? {
                pause::point()?;
                for entry in folders_in(&shard)? {
                    if let Some(integrity) = integrity_at(&entry) {
                        present.insert((kind, integrity), identity_of(&entry));
                    }
                }
            }
        }
        Ok(present)
    }

    fn unconfirmed_among(&self, present: &Present, marks: &[Mark]) -> BTreeSet<EntryKey> {
        if marks.iter().all(|mark| mark.origin != Origin::LostBoot) {
            return BTreeSet::new();
        }
        let mut trusted: Trusted = self.confirmed().into_iter().collect();
        trusted.extend(self.vouched_for());
        present
            .iter()
            .filter(|(key, identity)| {
                identity.is_none_or(|identity| !trusted.contains(&(**key, identity)))
            })
            .map(|(key, _)| *key)
            .collect()
    }

    pub(super) fn unconfirmed_entries(&self) -> io::Result<BTreeSet<EntryKey>> {
        let marks = self.marks()?;
        if marks.iter().all(|mark| mark.origin != Origin::LostBoot) {
            return Ok(BTreeSet::new());
        }
        Ok(self.unconfirmed_among(&self.present()?, &marks))
    }

    fn claim_marks(&self) -> io::Result<EvictLock> {
        self.ensure_not_being_deleted()?;
        if !self.lock_path().exists() {
            return Ok(EvictLock::NoStore);
        }
        self.rename_own_mark_to_syncing()?;
        fault::point("sync-claimed");
        self.try_evict_guard().map_err(io::Error::other)
    }

    fn sync_filesystems(&self) -> io::Result<()> {
        if skips_the_disk() {
            return Ok(());
        }
        let mut synced = BTreeSet::new();
        for dir in [
            self.sync_dir(),
            self.entries_dir_of(EntryKind::ReadOnly),
            self.entries_dir_of(EntryKind::Writable),
        ] {
            if let Some(filesystem) = filesystem_of(&dir)
                && synced.insert(filesystem)
            {
                sync_filesystem_of(&dir)?;
            }
        }
        Ok(())
    }

    fn confirm(&self, synced: &Confirmed) -> io::Result<()> {
        self.ensure_not_being_deleted()?;
        let staged = self
            .sync_dir()
            .join(format!("{STAGING_PREFIX}{}", std::process::id()));
        self.note_added(&staged);
        let written = fs::File::create(&staged)
            .and_then(|mut file| {
                file.write_all(render(synced).as_bytes())?;
                file.sync_data()
            })
            .and_then(|()| fs::rename(&staged, self.sync_dir().join(CONFIRMED_FILE)));
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written
    }

    pub(crate) fn sync_new_entries(&self) -> io::Result<SyncRound> {
        if self.marks()?.is_empty() {
            return Ok(SyncRound::Done);
        }
        let can_lock = match self.claim_marks()? {
            EvictLock::Acquired(_) => true,
            EvictLock::Unsupported | EvictLock::NoStore => false,
            EvictLock::Busy => return Ok(SyncRound::StoreInUse),
        };
        let marks = self.marks()?;
        let present = self.present()?;
        let unconfirmed = self.unconfirmed_among(&present, &marks);
        let synced = present
            .into_iter()
            .filter(|(key, _)| !unconfirmed.contains(key))
            .filter_map(|(key, identity)| Some((key, identity?)))
            .filter(|(_, identity)| identity.created.is_some())
            .collect();
        pause::point()?;
        self.sync_filesystems()?;
        self.confirm(&synced)?;
        fault::point("sync-confirmed");
        if !can_lock {
            return Ok(SyncRound::CannotLock);
        }
        let own = self.own_mark();
        for mark in marks {
            let is_settled = mark.origin != Origin::LostBoot || unconfirmed.is_empty();
            if is_settled && mark.path != own {
                self.ensure_not_being_deleted()?;
                fs::remove_file(&mark.path)?;
            }
        }
        if unconfirmed.is_empty() {
            self.forget_vouched_for();
        }
        Ok(SyncRound::Done)
    }
}
