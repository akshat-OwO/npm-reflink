use super::*;

pub const LRU_TOUCH_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct StoreEntry {
    pub(super) integrity: Integrity,
    pub(super) path: PathBuf,
    pub(super) kind: EntryKind,
    pub(super) last_used: Option<SystemTime>,
}

impl PartialEq for StoreEntry {
    fn eq(&self, other: &Self) -> bool {
        self.integrity == other.integrity && self.path == other.path && self.kind == other.kind
    }
}

impl Eq for StoreEntry {}

impl StoreEntry {
    pub fn integrity(&self) -> &Integrity {
        &self.integrity
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub(crate) fn with_last_used_from_disk(mut self) -> Self {
        if self.last_used.is_none() {
            self.last_used = fs::symlink_metadata(&self.path)
                .and_then(|meta| meta.modified())
                .ok();
        }
        self
    }
}

pub trait TreeCopier: Send + Sync {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()>;

    fn copy_entry(&self, src: &Path, dst: &Path) -> io::Result<()> {
        self.copy_tree(src, dst)
    }

    fn supports_writable_entries(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PlainCopier;

impl TreeCopier for PlainCopier {
    fn copy_tree(&self, src: &Path, dst: &Path) -> io::Result<()> {
        fs::create_dir(dst)?;
        copy_dir_contents(src, dst)
    }
}

fn copy_dir_contents(src: &Path, dst: &Path) -> io::Result<()> {
    let mut entries: Vec<(OsString, fs::DirEntry)> = Vec::new();
    for entry_res in fs::read_dir(src)? {
        let entry = entry_res?;
        entries.push((entry.file_name(), entry));
    }
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));

    for (name, entry) in entries {
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            fs::create_dir(&dst_path)?;
            copy_dir_contents(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            create_symlink(&fs::read_link(&src_path)?, &dst_path)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unsupported special file type at `{}` during Ingestion",
                    src_path.display()
                ),
            ));
        }
    }

    Ok(())
}

impl Store {
    pub fn touch(&self, entry: &StoreEntry) -> Result<bool, StoreError> {
        self.touch_at(entry, SystemTime::now())
    }

    pub(crate) fn touch_at(&self, entry: &StoreEntry, now: SystemTime) -> Result<bool, StoreError> {
        if !lru_touch_due(entry.last_used, now) {
            return Ok(false);
        }
        let path = entry.path();
        let touch_err = |source| StoreError::Touch {
            integrity: *entry.integrity(),
            path: path.to_path_buf(),
            source,
        };
        open_for_set_times(path)
            .and_then(|file| file.set_modified(now))
            .map_err(touch_err)?;
        Ok(true)
    }
}

fn lru_touch_due(last_used: Option<SystemTime>, now: SystemTime) -> bool {
    last_used
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_none_or(|age| age >= LRU_TOUCH_INTERVAL)
}

#[cfg(not(windows))]
pub(super) fn open_for_set_times(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

#[cfg(windows)]
pub(super) fn open_for_set_times(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}
