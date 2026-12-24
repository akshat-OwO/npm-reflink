use super::{
    links::{package_files, record_links, same_bytes},
    *,
};

const LOST_LINK_NOTE: &str = "lost-link";

pub(super) fn lost_a_link(
    store: &Store,
    entry: &StoreEntry,
    key: &PreparedBuildKey,
    secret: &KeySecret,
    dependencies: &[InstalledDependency],
) -> bool {
    let note = key.lost_link_note_integrity(secret);
    if let Some(noted) = store.lookup(&note) {
        let _ = store.touch(&noted);
        return true;
    }
    match holds_a_lost_link(store, entry.path(), key.package(), dependencies) {
        Ok(false) => false,
        Ok(true) => {
            let _ = store.ingest_with(&note, |staging| {
                fs::create_dir(staging)?;
                fs::write(staging.join(LOST_LINK_NOTE), "")
            });
            true
        }
        Err(_) => true,
    }
}

fn holds_a_lost_link(
    store: &Store,
    entry: &Path,
    package: &Integrity,
    dependencies: &[InstalledDependency],
) -> io::Result<bool> {
    let mut by_size: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for dependency in dependencies {
        for (path, meta) in package_files(&dependency.dir)? {
            if meta.len() > 0 {
                by_size
                    .entry(meta.len())
                    .or_default()
                    .push(dependency.dir.join(path));
            }
        }
    }
    let published = store.lookup(package);
    for (path, meta) in package_files(entry)? {
        let Some(sources) = by_size.get(&meta.len()) else {
            continue;
        };
        let built = entry.join(&path);
        let unchanged = published
            .as_ref()
            .is_some_and(|from| same_bytes(&built, &from.path().join(&path)).unwrap_or(false));
        if unchanged {
            continue;
        }
        for source in sources {
            if same_bytes(&built, source)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn adopt(store: &Store, entry: &StoreEntry, id: &Integrity) -> Result<(), StoreError> {
    if entry.kind() == EntryKind::ReadOnly && store.publishes_writable_entries() {
        return Ok(());
    }
    store
        .ingest_build(id, |staging| {
            share_tree(entry.path(), staging)?;
            record_links(staging, &[])
        })
        .map(|_| ())
}

fn share_tree(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            share_tree(&entry.path(), &target)?;
        } else if file_type.is_symlink() {
            create_symlink(&fs::read_link(entry.path())?, &target)?;
        } else {
            fs::hard_link(entry.path(), &target)
                .or_else(|_| fs::copy(entry.path(), &target).map(drop))?;
        }
    }
    Ok(())
}
