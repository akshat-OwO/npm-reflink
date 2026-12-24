use super::*;

const LINK_RECORD: &str = ".npm-reflink-links.json";
const CARRIAGE_RETURN_NPM_REMOVES: u64 = 1;
const HASHBANG_PREFIX_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledDependency {
    pub name: String,
    pub dir: PathBuf,
    pub integrity: Integrity,
    pub bundle_path: PathBuf,
    pub linked_bins: BTreeSet<PathBuf>,
    pub kept: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RecordedLink {
    pub(super) path: PathBuf,
    dependency: String,
    dependency_path: PathBuf,
    size: u64,
    mode: u32,
}

impl RecordedLink {
    pub(super) fn allows_mode(&self, path: &Path, meta: &fs::Metadata) -> bool {
        self.path == path && is_store_read_only(meta)
    }

    fn source(&self, dependencies: &[InstalledDependency]) -> Option<PathBuf> {
        let dependency = dependencies.iter().find(|d| d.name == self.dependency)?;
        let source = dependency.dir.join(&self.dependency_path);
        let meta = fs::symlink_metadata(&source).ok()?;
        (stays_inside(&self.path)
            && stays_inside(&self.dependency_path)
            && meta.is_file()
            && meta.len() == self.size
            && is_executable(&meta) == is_executable_mode(self.mode))
        .then_some(source)
    }
}

fn stays_inside(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
}

pub(super) fn check_dependencies_unchanged(
    store: &Store,
    dependencies: &[InstalledDependency],
    kept_dependencies: &[InstalledDependency],
) -> Result<(), String> {
    for dependency in dependencies.iter().chain(kept_dependencies) {
        check_dependency_unchanged(store, dependency)?;
    }
    Ok(())
}

pub(super) fn check_kept_dependencies(
    store: &Store,
    dependencies: &[InstalledDependency],
    kept_dependencies: &[InstalledDependency],
) -> Result<(), String> {
    for dependency in dependencies
        .iter()
        .chain(kept_dependencies)
        .filter(|dependency| dependency.kept)
    {
        check_dependency_unchanged(store, dependency)?;
    }
    Ok(())
}

fn check_dependency_unchanged(
    store: &Store,
    dependency: &InstalledDependency,
) -> Result<(), String> {
    let Some(entry) = store.lookup(&dependency.integrity) else {
        return if dependency.kept {
            Err(format!(
                "cannot check kept dependency {} without a Store Entry",
                dependency.name
            ))
        } else {
            Ok(())
        };
    };
    let published_root = entry.path().join(&dependency.bundle_path);
    let published = package_entries(&published_root)?;
    let installed = package_entries(&dependency.dir)?;
    if published.len() != installed.len() {
        return Err(format!("the files of {} changed", dependency.name));
    }
    for ((pub_path, pub_entry), (inst_path, inst_entry)) in published.iter().zip(&installed) {
        if pub_path.as_os_str() != inst_path.as_os_str() {
            return Err(format!("the files of {} changed", dependency.name));
        }
        match (pub_entry, inst_entry) {
            (PackageEntry::Symlink(from), PackageEntry::Symlink(to)) if from == to => {}
            (PackageEntry::File(from), PackageEntry::File(meta)) => {
                let is_linked_bin = dependency.linked_bins.contains(inst_path);
                if is_executable(meta) != (is_linked_bin || is_executable(from)) {
                    return Err(format!(
                        "`{}` of {} has another execute bit",
                        inst_path.display(),
                        dependency.name
                    ));
                }
                let matches = if from.len() == meta.len() {
                    !dependency.kept
                        || shared_file_id(from).is_some_and(|id| Some(id) == shared_file_id(meta))
                        || same_bytes(
                            &published_root.join(pub_path),
                            &dependency.dir.join(inst_path),
                        )
                        .unwrap_or(false)
                } else if is_linked_bin
                    && from.len().checked_sub(meta.len()) == Some(CARRIAGE_RETURN_NPM_REMOVES)
                {
                    is_dos2unix_hashbang(
                        &published_root.join(pub_path),
                        &dependency.dir.join(inst_path),
                    )
                    .unwrap_or(false)
                } else {
                    false
                };
                if !matches {
                    return Err(format!("the files of {} changed", dependency.name));
                }
            }
            _ => return Err(format!("the files of {} changed", dependency.name)),
        }
    }
    Ok(())
}

fn list_files(dir: &Path) -> Result<Vec<(PathBuf, fs::Metadata)>, String> {
    package_files(dir).map_err(|err| format!("cannot list `{}`: {err}", dir.display()))
}

pub(super) fn find_links(
    store: &Store,
    src: &Path,
    dependencies: &[InstalledDependency],
) -> Result<Vec<RecordedLink>, String> {
    if dependencies.is_empty() {
        return Ok(Vec::new());
    }
    let shared: Vec<_> = list_files(src)?
        .into_iter()
        .filter_map(|(path, meta)| Some((path, shared_file_id(&meta)?)))
        .collect();
    if shared.is_empty() {
        return Ok(Vec::new());
    }
    let mut owners: BTreeMap<(u64, u64), (&InstalledDependency, PathBuf, fs::Metadata)> =
        BTreeMap::new();
    for dependency in dependencies {
        for (path, meta) in list_files(&dependency.dir)? {
            if let Some(id) = shared_file_id(&meta) {
                owners.entry(id).or_insert((dependency, path, meta));
            }
        }
    }
    let mut links = Vec::new();
    for (path, id) in shared {
        let Some((dependency, dependency_path, meta)) = owners.get(&id) else {
            continue;
        };
        if !may_hold_published_bytes(store, dependency, dependency_path, meta) {
            return Err(format!(
                "`{}` is linked to a file of {} that isn't as published",
                path.display(),
                dependency.name
            ));
        }
        links.push(RecordedLink {
            path,
            dependency: dependency.name.clone(),
            dependency_path: dependency_path.clone(),
            size: meta.len(),
            mode: if is_executable(meta) { 0o755 } else { 0o644 },
        });
    }
    Ok(links)
}

fn may_hold_published_bytes(
    store: &Store,
    dependency: &InstalledDependency,
    path: &Path,
    installed: &fs::Metadata,
) -> bool {
    let Some(entry) = store.lookup(&dependency.integrity) else {
        return true;
    };
    let published = entry.path().join(&dependency.bundle_path).join(path);
    let Ok(meta) = fs::symlink_metadata(&published) else {
        return false;
    };
    meta.is_file()
        && (shared_file_id(&meta).is_some_and(|id| Some(id) == shared_file_id(installed))
            || (meta.len() == installed.len()
                && same_bytes(&published, &dependency.dir.join(path)).unwrap_or(false)))
}

pub(super) fn record_links(entry: &Path, links: &[RecordedLink]) -> io::Result<()> {
    for link in links {
        let placeholder = entry.join(&link.path);
        fs::remove_file(&placeholder)?;
        fs::write(placeholder, "")?;
    }
    let dir = entry.join("node_modules");
    fs::create_dir(&dir)?;
    fs::write(dir.join(LINK_RECORD), serde_json::to_vec(links)?)
}

pub(super) struct PlannedLinks(Vec<(PathBuf, PathBuf)>);

impl PlannedLinks {
    pub(super) fn read(entry: &Path, dependencies: &[InstalledDependency]) -> Option<Self> {
        let raw = fs::read(entry.join("node_modules").join(LINK_RECORD)).ok()?;
        let links: Vec<RecordedLink> = serde_json::from_slice(&raw).ok()?;
        links
            .into_iter()
            .map(|link| Some((link.source(dependencies)?, link.path)))
            .collect::<Option<_>>()
            .map(Self)
    }

    pub(super) fn source(&self, path: &Path) -> Option<&Path> {
        self.0
            .iter()
            .find(|(_, linked)| linked == path)
            .map(|(source, _)| source.as_path())
    }

    pub(super) fn apply(&self, staging: &Path) -> io::Result<()> {
        fs::remove_dir_all(staging.join("node_modules"))?;
        for (source, path) in &self.0 {
            let placeholder = staging.join(path);
            fs::remove_file(&placeholder)?;
            fs::hard_link(source, placeholder)?;
        }
        Ok(())
    }
}

pub(super) fn package_files(dir: &Path) -> io::Result<Vec<(PathBuf, fs::Metadata)>> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        for entry in fs::read_dir(dir.join(&rel))? {
            let entry = entry?;
            let name = entry.file_name();
            if rel.as_os_str().is_empty() && name == "node_modules" {
                continue;
            }
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(rel.join(name));
            } else if file_type.is_file() {
                files.push((rel.join(name), entry.metadata()?));
            }
        }
    }
    files.sort_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));
    Ok(files)
}

enum PackageEntry {
    File(fs::Metadata),
    Symlink(PathBuf),
}

fn package_entries(dir: &Path) -> Result<Vec<(PathBuf, PackageEntry)>, String> {
    let mut entries = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        let read = fs::read_dir(dir.join(&rel))
            .map_err(|err| format!("cannot list `{}`: {err}", dir.display()))?;
        for entry in read {
            let entry = entry.map_err(|err| format!("cannot list `{}`: {err}", dir.display()))?;
            let name = entry.file_name();
            if rel.as_os_str().is_empty() && name == "node_modules" {
                continue;
            }
            let path = rel.join(name);
            let file_type = entry
                .file_type()
                .map_err(|err| format!("cannot read `{}`: {err}", path.display()))?;
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() {
                let meta = entry
                    .metadata()
                    .map_err(|err| format!("cannot read `{}`: {err}", path.display()))?;
                entries.push((path, PackageEntry::File(meta)));
            } else if file_type.is_symlink() {
                let target = fs::read_link(entry.path())
                    .map_err(|err| format!("cannot read `{}`: {err}", path.display()))?;
                entries.push((path, PackageEntry::Symlink(target)));
            } else {
                return Err(format!(
                    "`{}` is not a file, directory, or symlink",
                    path.display()
                ));
            }
        }
    }
    entries.sort_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));
    Ok(entries)
}

pub(super) fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = io::BufReader::with_capacity(64 * 1024, fs::File::open(a)?);
    let mut b = io::BufReader::with_capacity(64 * 1024, fs::File::open(b)?);
    same_bytes_reader(&mut a, &mut b)
}

fn same_bytes_reader<R: io::BufRead, S: io::BufRead>(a: &mut R, b: &mut S) -> io::Result<bool> {
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let len = left.len().min(right.len());
        if len == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..len] != right[..len] {
            return Ok(false);
        }
        a.consume(len);
        b.consume(len);
    }
}

fn is_dos2unix_hashbang(published: &Path, installed: &Path) -> io::Result<bool> {
    use std::io::Read as _;

    let mut from = io::BufReader::with_capacity(64 * 1024, fs::File::open(published)?);
    let mut head = [0u8; HASHBANG_PREFIX_LEN];
    let mut head_len = 0;
    while head_len < head.len() {
        let n = from.read(&mut head[head_len..])?;
        if n == 0 {
            break;
        }
        head_len += n;
    }
    let prefix = &head[..head_len];
    if prefix.len() < 4 || prefix[0] != b'#' || prefix[1] != b'!' {
        return Ok(false);
    }
    let Some(nl_pos) = prefix.iter().position(|&b| b == b'\n') else {
        return Ok(false);
    };
    if nl_pos < 3 || prefix[nl_pos - 1] != b'\r' {
        return Ok(false);
    }
    let mut to = io::BufReader::with_capacity(64 * 1024, fs::File::open(installed)?);
    let mut expected = [0u8; HASHBANG_PREFIX_LEN];
    let expected_len = head_len - 1;
    let mut got = 0;
    while got < expected_len {
        let n = to.read(&mut expected[got..expected_len])?;
        if n == 0 {
            return Ok(false);
        }
        got += n;
    }
    let cr_pos = nl_pos - 1;
    if expected[..cr_pos] != prefix[..cr_pos] || expected[cr_pos..expected_len] != prefix[nl_pos..]
    {
        return Ok(false);
    }
    same_bytes_reader(&mut from, &mut to)
}

fn is_executable_mode(mode: u32) -> bool {
    mode & 0o100 != 0
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    is_executable_mode(meta.permissions().mode())
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn is_store_read_only(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    matches!(meta.permissions().mode() & 0o7777, 0o444 | 0o555)
}

#[cfg(not(unix))]
fn is_store_read_only(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn shared_file_id(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;

    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn shared_file_id(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}
