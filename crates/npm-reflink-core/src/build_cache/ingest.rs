use super::{
    links::{RecordedLink, find_links, record_links},
    secret::secret_or_create,
    unchanged::check_dependencies_unchanged,
    *,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildIngestOutcome {
    Saved,
    Present,
    Skipped(String),
}

#[derive(Debug, Clone, Copy)]
pub struct BuildSave<'a> {
    pub key: &'a PreparedBuildKey,
    pub src: &'a Path,
    pub node_modules: &'a [String],
    pub dependencies: &'a [InstalledDependency],
    pub kept_dependencies: &'a [InstalledDependency],
    pub npm_umask: Umask,
}

pub fn ingest_built(
    store: &Store,
    materializer: &dyn PackageMaterializer,
    save: &BuildSave<'_>,
    project_is_read: &dyn Fn(),
) -> Result<BuildIngestOutcome, BuildCacheError> {
    let BuildSave {
        key,
        src,
        node_modules,
        dependencies,
        kept_dependencies,
        npm_umask,
    } = *save;
    let umask = materializer.umask().union(npm_umask);
    let checked = check_dependencies_unchanged(store, dependencies, kept_dependencies, umask)
        .and_then(|()| find_links(store, src, dependencies))
        .and_then(|links| {
            check_built_folder(src, node_modules, &links, umask)?;
            Ok(links)
        });
    let links = match checked {
        Ok(links) => links,
        Err(reason) => return Ok(BuildIngestOutcome::Skipped(reason)),
    };
    let secret =
        secret_or_create(store).map_err(io_err("create the key secret of", store.root()))?;
    let id = if dependencies.is_empty() {
        key.entry_integrity(&secret)
    } else {
        key.linkable_entry_integrity(&secret)
    };
    let _store_guard = store.read_guard()?;
    if let Some(entry) = store.lookup(&id) {
        let _ = store.touch(&entry);
        return Ok(BuildIngestOutcome::Present);
    }
    let linked = links.iter().map(|link| link.path.clone()).collect();
    store.ingest_build(&id, |dst| {
        materializer.copy_for_ingestion_emptying(src, dst, &linked)?;
        project_is_read();
        let nested = dst.join("node_modules");
        if fs::symlink_metadata(&nested).is_ok() {
            fs::remove_dir_all(&nested)?;
        }
        if !dependencies.is_empty() {
            record_links(dst, &links)?;
        }
        Ok(())
    })?;
    Ok(BuildIngestOutcome::Saved)
}

pub(super) fn check_built_folder(
    src: &Path,
    node_modules: &[String],
    links: &[RecordedLink],
    umask: Umask,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|err| format!("cannot read the folder: {err}"))?;
    if !meta.is_dir() {
        return Err("not a directory".to_owned());
    }
    check_mode(src, &meta, umask)?;
    let expected: BTreeSet<&str> = node_modules.iter().map(String::as_str).collect();
    let actual = node_modules_entries(&src.join("node_modules"))?;
    if actual.iter().map(String::as_str).collect::<BTreeSet<_>>() != expected {
        return Err("its node_modules changed".to_owned());
    }
    check_tree(src, Path::new(""), links, umask)
}

fn node_modules_entries(dir: &Path) -> Result<BTreeSet<String>, String> {
    let read = |dir: &Path| -> Result<Vec<(String, bool)>, String> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(|err| format!("cannot list node_modules: {err}"))? {
            let entry = entry.map_err(|err| format!("cannot list node_modules: {err}"))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "node_modules holds a name that is not UTF-8".to_owned())?;
            let is_dir = entry.file_type().is_ok_and(|ty| ty.is_dir());
            out.push((name, is_dir));
        }
        Ok(out)
    };
    let mut entries = BTreeSet::new();
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(entries),
        Err(err) => return Err(format!("cannot read node_modules: {err}")),
        Ok(_) => {}
    }
    for (name, is_dir) in read(dir)? {
        if name.starts_with('@') && is_dir {
            let children = read(&dir.join(&name))?;
            if children.is_empty() {
                entries.insert(format!("{name}/"));
            }
            for (child, _) in children {
                entries.insert(format!("{name}/{child}"));
            }
        } else {
            entries.insert(name);
        }
    }
    Ok(entries)
}

fn check_tree(dir: &Path, rel: &Path, links: &[RecordedLink], umask: Umask) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|err| format!("cannot list `{}`: {err}", rel.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("cannot list `{}`: {err}", rel.display()))?;
        let name = entry.file_name();
        if rel.as_os_str().is_empty() && name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let child_rel = rel.join(&name);
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("cannot read `{}`: {err}", child_rel.display()))?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            check_mode(&path, &meta, umask)?;
            check_tree(&path, &child_rel, links, umask)?;
        } else if file_type.is_file() {
            if !links.iter().any(|link| link.allows_mode(&child_rel, &meta)) {
                check_mode(&path, &meta, umask)?;
            }
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)
                .map_err(|err| format!("cannot read `{}`: {err}", child_rel.display()))?;
            lexical_target_within_root(rel, &target)
                .map_err(|why| format!("symlink `{}`: {why}", child_rel.display()))?;
            if fs::metadata(&path).is_err() {
                return Err(format!("symlink `{}` is dangling", child_rel.display()));
            }
        } else {
            return Err(format!(
                "`{}` is not a file, directory, or symlink",
                child_rel.display()
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn check_mode(path: &Path, meta: &fs::Metadata, umask: Umask) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = meta.permissions().mode() & 0o777;
    let expected = if meta.is_dir() {
        umask.dir_mode()
    } else {
        umask.file_mode(mode & 0o111)
    };
    if mode == expected {
        Ok(())
    } else {
        Err(format!(
            "`{}` has mode {mode:#o}, not {expected:#o}",
            path.display()
        ))
    }
}

#[cfg(not(unix))]
fn check_mode(_path: &Path, _meta: &fs::Metadata, _umask: Umask) -> Result<(), String> {
    Ok(())
}
