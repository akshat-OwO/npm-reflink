use super::*;
use crate::store::sys::{FilesystemKind, filesystem_kind, snapshot_id};

const MARK_PREFIX: &str = "boot-";
const UNKNOWN_BOOT: &str = "unknown";
const SYNCING_SUFFIX: &str = ".syncing";
const MAYBE_SHARED_FILE: &str = "maybe-shared";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ground {
    TellsReboots,
    CannotTell,
    MaybeShared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    ThisBoot,
    LostBoot,
    Irrelevant,
}

#[derive(Debug)]
pub(super) struct Mark {
    pub(super) path: PathBuf,
    pub(super) origin: Origin,
}

fn ground_of(dir: &Path) -> Ground {
    let has_creation_time = created_at(dir).is_some();
    match filesystem_kind(dir) {
        Some(FilesystemKind::Local) if has_creation_time => Ground::TellsReboots,
        Some(FilesystemKind::Local) | None => Ground::CannotTell,
        Some(FilesystemKind::Other) => Ground::MaybeShared,
    }
}

fn whereabouts(file: &Path) -> Option<String> {
    let identity = identity_of(file)?;
    Some(format!(
        "{} {} {}\n",
        identity.inode,
        render_time(identity.created),
        snapshot_id(file)
    ))
}

fn is_whole(whereabouts: &str) -> bool {
    whereabouts.strip_suffix('\n').is_some_and(|fields| {
        fields.split(' ').count() == 3
            && fields
                .split(' ')
                .all(|field| field == UNKNOWN_TIME || field.parse::<u128>().is_ok())
    })
}

pub(super) fn is_copy(file: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|written| {
        is_whole(&written) && whereabouts(file).is_some_and(|now| now != written)
    })
}

fn create_with_whereabouts(file: &Path) -> io::Result<()> {
    let mut created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)?;
    if let Some(whereabouts) = whereabouts(file) {
        let _ = created.write_all(whereabouts.as_bytes());
    }
    Ok(())
}

impl Store {
    fn boot_or_unknown(&self) -> &str {
        self.boot().unwrap_or(UNKNOWN_BOOT)
    }

    pub(super) fn own_mark(&self) -> PathBuf {
        self.sync_dir()
            .join(format!("{MARK_PREFIX}{}", self.boot_or_unknown()))
    }

    fn ground(&self) -> Ground {
        *self.sync.ground.get_or_init(|| {
            if injected_boot().is_some() {
                return Ground::TellsReboots;
            }
            self.sync_dir()
                .ancestors()
                .find(|dir| dir.exists())
                .map_or(Ground::CannotTell, ground_of)
        })
    }

    fn maybe_shared_path(&self) -> PathBuf {
        self.sync_dir().join(MAYBE_SHARED_FILE)
    }

    fn is_noted_as_maybe_shared(&self) -> bool {
        self.maybe_shared_path().exists()
    }

    pub(super) fn note_if_maybe_shared(&self) -> io::Result<()> {
        let is_this_machine_alone = self.boot().is_some() && self.ground() != Ground::MaybeShared;
        if is_this_machine_alone || self.is_noted_as_maybe_shared() {
            return Ok(());
        }
        self.create_in_sync_dir(&self.maybe_shared_path())
    }

    fn can_tell_reboots(&self) -> bool {
        self.ground() == Ground::TellsReboots && !self.is_noted_as_maybe_shared()
    }

    fn create_in_sync_dir(&self, file: &Path) -> io::Result<()> {
        let created = match create_with_whereabouts(file) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                ensure_folder(&self.sync_dir())?;
                create_with_whereabouts(file)
            }
            created => created,
        };
        match created {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if is_copy(file) {
                    fs::remove_file(file)?;
                    create_with_whereabouts(file)?;
                }
                Ok(())
            }
            created => created,
        }
    }

    pub(super) fn mark_unsynced(&self) -> io::Result<()> {
        let mut is_marked = locked(&self.sync.is_marked);
        if *is_marked {
            return Ok(());
        }
        self.note_if_maybe_shared()?;
        self.create_in_sync_dir(&self.own_mark())?;
        *is_marked = true;
        Ok(())
    }

    pub(crate) fn look_for_the_mark_again(&self) {
        *locked(&self.sync.is_marked) = false;
    }

    pub(super) fn marks(&self) -> io::Result<Vec<Mark>> {
        let found = match fs::read_dir(self.sync_dir()) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            found => found?,
        };
        let own = self.boot_or_unknown();
        let mut marks = Vec::new();
        for file in found {
            let file = file?;
            let name = file.file_name();
            let Some(boot) = name
                .to_str()
                .and_then(|name| name.strip_prefix(MARK_PREFIX))
            else {
                continue;
            };
            let boot = boot.strip_suffix(SYNCING_SUFFIX).unwrap_or(boot);
            let path = file.path();
            let origin = if own == boot {
                Origin::ThisBoot
            } else if is_copy(&path) || !self.can_tell_reboots() {
                Origin::Irrelevant
            } else {
                Origin::LostBoot
            };
            marks.push(Mark { path, origin });
        }
        Ok(marks)
    }

    pub(super) fn rename_own_mark_to_syncing(&self) -> io::Result<()> {
        let mark = self.own_mark();
        let mut syncing = mark.clone().into_os_string();
        syncing.push(SYNCING_SUFFIX);
        match fs::rename(&mark, syncing) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        self.look_for_the_mark_again();
        Ok(())
    }
}
