use super::*;

#[cfg(unix)]
pub fn assert_store_entries_published(store: &Path) -> usize {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    fn walk(dir: &Path, writable: bool, links: &mut BTreeMap<u64, (u64, u64)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_symlink() {
                continue;
            }
            let mode = meta.permissions().mode() & 0o7777;
            if !writable {
                assert_eq!(
                    mode & 0o222,
                    0,
                    "store path `{}` is writable",
                    path.display()
                );
            } else if meta.is_dir() {
                assert_eq!(mode, 0o755, "writable entry dir `{}`", path.display());
            } else {
                assert_eq!(
                    mode & !0o111,
                    0o644,
                    "writable entry file `{}`",
                    path.display()
                );
                links.entry(meta.ino()).or_insert((meta.nlink(), 0)).1 += 1;
            }
            if meta.is_dir() {
                walk(&path, writable, links);
            }
        }
    }

    let mut writable_entries = 0;
    for (dir_rel, writable) in [("v2/packages", false), ("v2/writable-packages", true)] {
        let Ok(shards) = fs::read_dir(store.join(dir_rel)) else {
            continue;
        };
        for shard in shards {
            let shard_path = shard.unwrap().path();
            if shard_path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            for entry in fs::read_dir(&shard_path).unwrap() {
                let entry = entry.unwrap().path();
                if entry
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                {
                    continue;
                }
                let root_mode = fs::symlink_metadata(&entry).unwrap().permissions().mode() & 0o7777;
                if writable {
                    writable_entries += 1;
                    assert_eq!(
                        root_mode,
                        0o755,
                        "writable Store Entry `{}`",
                        entry.display()
                    );
                } else {
                    assert_eq!(
                        root_mode & 0o222,
                        0,
                        "Store Entry `{}` is writable",
                        entry.display()
                    );
                }
                let mut links = BTreeMap::new();
                walk(&entry, writable, &mut links);
                for (inode, (nlink, seen)) in links {
                    assert_eq!(
                        nlink,
                        seen,
                        "writable Store Entry `{}` shares inode {inode} with a path outside it",
                        entry.display()
                    );
                }
            }
        }
    }
    writable_entries
}

pub fn find_reflink_leftovers(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".npm-reflink"))
        })
        .collect()
}

pub fn store_entry_dirs(store: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rel in ["v2/packages", "v2/writable-packages"] {
        let Ok(shards) = fs::read_dir(store.join(rel)) else {
            continue;
        };
        for shard in shards.filter_map(Result::ok) {
            let sp = shard.path();
            if sp
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                || !sp.is_dir()
            {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&sp) {
                for entry in entries.filter_map(Result::ok) {
                    let ep = entry.path();
                    if !ep
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    {
                        out.push(ep);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

pub fn integrity_memo_files(store: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(shards) = fs::read_dir(store.join("v2/integrity")) else {
        return out;
    };
    for shard in shards.filter_map(Result::ok) {
        let sp = shard.path();
        if !sp.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&sp) {
            for entry in entries.filter_map(Result::ok) {
                let ep = entry.path();
                if !ep
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                {
                    out.push(ep);
                }
            }
        }
    }
    out.sort();
    out
}

pub fn forget_entry_records(store: &Path) {
    fs::remove_file(store.join("v2/new-records")).unwrap();
    let _ = fs::remove_dir_all(store.join("v2/records"));
}

pub fn entry_records(store: &Path) -> Vec<PathBuf> {
    let children = |dir: PathBuf| {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
    };
    children(store.join("v2/records"))
        .flat_map(children)
        .flat_map(children)
        .collect()
}

#[cfg(unix)]
pub fn empty_stored_file(store: &Path, package: &str, rel: &str) -> usize {
    use std::os::unix::fs::PermissionsExt as _;

    let mut emptied = 0;
    for entry in store_entry_dirs(store) {
        let manifest = fs::read_to_string(entry.join("package.json")).unwrap_or_default();
        let named = serde_json::from_str::<serde_json::Value>(&manifest)
            .is_ok_and(|manifest| manifest["name"] == package);
        let file = entry.join(rel);
        if !named || !file.is_file() {
            continue;
        }
        let dir = file.parent().unwrap();
        let modes = [dir, &file].map(|path| fs::metadata(path).unwrap().permissions());
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, "").unwrap();
        for (path, mode) in [dir, &file].into_iter().zip(modes) {
            fs::set_permissions(path, mode).unwrap();
        }
        emptied += 1;
    }
    emptied
}

pub fn holds_a_fill_task(compile_cache: &Path) -> bool {
    fs::read_dir(compile_cache).is_ok_and(|entries| {
        entries.map(|entry| entry.unwrap().path()).any(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
    })
}
