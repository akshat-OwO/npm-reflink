use super::*;

pub fn usage(store: &Store) -> Result<StoreUsage, MaintenanceError> {
    let layout = scan(store)?;
    let mut out = StoreUsage {
        entries: layout.entries.len() as u64,
        writable_entries: layout
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Writable)
            .count() as u64,
        legacy_entries: layout.entries.iter().filter(|entry| entry.legacy).count() as u64,
        staging_dirs: layout.staging.len() as u64,
        ..StoreUsage::default()
    };
    let mut sizes = TreeSizes::default();
    for entry in &layout.entries {
        match sizes.add_tree(&entry.path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(MaintenanceError::Read {
                    path: entry.path.clone(),
                    source,
                });
            }
        }
    }
    out.logical_bytes = sizes.logical;
    out.allocated_bytes = sizes.allocated();
    out.oldest = layout.entries.iter().min_by_key(|e| e.last_used).cloned();
    out.newest = layout.entries.iter().max_by_key(|e| e.last_used).cloned();
    Ok(out)
}

#[derive(Default)]
pub(super) struct TreeSizes {
    pub(super) logical: u64,
    #[cfg(unix)]
    allocated: u64,
    #[cfg(unix)]
    seen: std::collections::BTreeSet<(u64, u64)>,
}

impl TreeSizes {
    pub(super) fn add_tree(&mut self, root: &Path) -> io::Result<()> {
        let meta = fs::symlink_metadata(root)?;
        self.add_allocated(&meta);
        if !meta.is_dir() {
            if meta.is_file() {
                self.logical += meta.len();
            }
            return Ok(());
        }
        for child in fs::read_dir(root)? {
            self.add_tree(&child?.path())?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn add_allocated(&mut self, meta: &fs::Metadata) {
        use std::os::unix::fs::MetadataExt as _;
        if self.seen.insert((meta.dev(), meta.ino())) {
            self.allocated += meta.blocks() * 512;
        }
    }

    #[cfg(not(unix))]
    fn add_allocated(&mut self, _meta: &fs::Metadata) {}

    #[cfg(unix)]
    fn allocated(&self) -> Option<u64> {
        Some(self.allocated)
    }

    #[cfg(not(unix))]
    fn allocated(&self) -> Option<u64> {
        None
    }
}
