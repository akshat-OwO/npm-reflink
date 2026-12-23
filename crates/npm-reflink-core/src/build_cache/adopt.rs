use super::{
    links::{leave_out_links, package_files, same_bytes},
    *,
};

pub(super) fn holds_a_lost_link(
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

pub(super) fn adopt(store: &Store, entry: &StoreEntry, id: &Integrity) -> Result<(), StoreError> {
    if entry.kind() == EntryKind::ReadOnly && store.publishes_writable_entries() {
        return Ok(());
    }
    store
        .ingest_with(id, |staging| {
            share_tree(entry.path(), staging)?;
            leave_out_links(staging, &[])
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
            fs::hard_link(entry.path(), &target)?;
        }
    }
    Ok(())
}
