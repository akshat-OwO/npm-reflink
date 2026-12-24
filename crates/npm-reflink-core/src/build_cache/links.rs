use super::*;

const LINK_RECORD: &str = ".npm-reflink-links.json";
const CARRIAGE_RETURN_NPM_REMOVES: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledDependency {
    pub name: String,
    pub dir: PathBuf,
    pub integrity: Integrity,
    pub bundle_path: PathBuf,
    pub linked_bins: BTreeSet<PathBuf>,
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
) -> Result<(), String> {
    for dependency in dependencies {
        let Some(entry) = store.lookup(&dependency.integrity) else {
            continue;
        };
        let published = list_files(&entry.path().join(&dependency.bundle_path))?;
        let installed = list_files(&dependency.dir)?;
        let unchanged = published.len() == installed.len()
            && published
                .iter()
                .zip(&installed)
                .all(|((published, from), (installed, meta))| {
                    let removed = from.len().checked_sub(meta.len());
                    published.as_os_str() == installed.as_os_str()
                        && removed.is_some_and(|bytes| bytes <= CARRIAGE_RETURN_NPM_REMOVES)
                });
        if !unchanged {
            return Err(format!("the files of {} changed", dependency.name));
        }
        let changed_by_a_script =
            published
                .iter()
                .zip(&installed)
                .find(|((_, from), (path, meta))| {
                    let made_executable_by_npm = dependency.linked_bins.contains(path);
                    is_executable(meta) != (made_executable_by_npm || is_executable(from))
                });
        if let Some((_, (path, _))) = changed_by_a_script {
            return Err(format!(
                "`{}` of {} has another execute bit",
                path.display(),
                dependency.name
            ));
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

pub(super) fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = io::BufReader::with_capacity(64 * 1024, fs::File::open(a)?);
    let mut b = io::BufReader::with_capacity(64 * 1024, fs::File::open(b)?);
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
