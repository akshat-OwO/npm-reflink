use super::*;

pub(crate) fn regular_file_in_package(pkg_root: &Path, target_rel: &str) -> Option<PathBuf> {
    let mut cur = pkg_root.to_path_buf();
    let mut parts = target_rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        cur.push(part);
        let meta = fs::symlink_metadata(&cur).ok()?;
        let wanted = if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if !wanted {
            return None;
        }
    }
    Some(cur)
}

pub(super) fn validate_relink(bin: &PlannedBinLink) -> Result<(), BinLinksError> {
    let bin_name = bin
        .link_rel_path
        .strip_prefix(&bin.bin_dir_rel)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or_default();
    validate_bin_name(&bin.node_path, bin_name, &bin.target_rel_in_pkg)?;
    validate_bin_rel_target(&bin.node_path, bin_name, &bin.target_rel_in_pkg)?;
    let inside_cwd = |rel: &str| {
        !rel.is_empty()
            && Path::new(rel)
                .components()
                .all(|comp| matches!(comp, Component::Normal(_)))
    };
    let expected_target = relative_posix_path(
        &bin.bin_dir_rel,
        &format!("{}/{}", bin.node_path, bin.target_rel_in_pkg),
    );
    if !inside_cwd(&bin.bin_dir_rel)
        || !inside_cwd(&bin.node_path)
        || !inside_cwd(bin.package_rel())
        || bin.symlink_target != expected_target
    {
        return Err(BinLinksError::UnsafeTarget {
            package: bin.node_path.clone(),
            bin_name: bin_name.to_owned(),
            target: bin.target_rel_in_pkg.clone(),
            reason: format!(
                "`{}` -> `{}` is not a planned bin link",
                bin.link_rel_path, bin.symlink_target
            ),
        });
    }
    Ok(())
}

type TreesAfterSwap = BTreeMap<PathBuf, Option<PathBuf>>;

#[derive(Clone, Copy)]
pub(super) struct Staging<'a> {
    pub(super) cwd: &'a Path,
    pub(super) plan: &'a Plan,
    pub(super) staged_nm_roots: &'a BTreeMap<String, PathBuf>,
}

impl Staging<'_> {
    fn trees_after_swap(&self) -> io::Result<TreesAfterSwap> {
        let mut trees = BTreeMap::new();
        let removed = self.plan.nodes.iter().filter_map(|node| match &node.kind {
            PlannedNodeKind::Link { link_target } if !self.plan.is_store_link(&node.path) => {
                Some((format!("{link_target}/node_modules"), None))
            }
            _ => None,
        });
        let staged = self
            .staged_nm_roots
            .iter()
            .map(|(nm_rel, staged)| (nm_rel.clone(), Some(staged.clone())));
        for (nm_rel, staged) in removed.chain(staged) {
            let live = join_posix(self.cwd, &nm_rel);
            let (Some(parent), Some(name)) = (live.parent(), live.file_name()) else {
                continue;
            };
            if let Some(parent) = found(fs::canonicalize(parent))? {
                trees.insert(parent.join(name), staged);
            }
        }
        Ok(trees)
    }
}

#[derive(Default)]
pub(super) struct TargetCache<'a> {
    staging: Option<Staging<'a>>,
    after_swap: Option<TreesAfterSwap>,
    resolved_targets: BTreeMap<PathBuf, Option<PathBuf>>,
    canonical_roots: BTreeMap<PathBuf, PathBuf>,
    fixed_targets: BTreeSet<PathBuf>,
}

impl<'a> TargetCache<'a> {
    pub(super) fn before_swap(staging: Staging<'a>) -> Self {
        Self {
            staging: Some(staging),
            ..Self::default()
        }
    }

    pub(super) fn existing_bin_target(
        &mut self,
        pkg_root: &Path,
        target_abs: &Path,
        bin: &PlannedBinLink,
    ) -> Result<Option<PathBuf>, BinLinksError> {
        if bin.workspace_target.is_some() {
            return self.local_link_target(pkg_root, target_abs, bin);
        }
        let Some(canonical_target) = self.resolved_target(target_abs)? else {
            return Ok(None);
        };
        let canonical_pkg = self.canonical_root(pkg_root)?;
        if !canonical_target.starts_with(&canonical_pkg) {
            return Err(unsafe_target(
                bin,
                format!(
                    "resolved target `{}` escapes package root `{}`",
                    canonical_target.display(),
                    canonical_pkg.display()
                ),
            ));
        }
        Ok(Some(canonical_target))
    }

    pub(super) fn fix_bin_target_once(
        &mut self,
        target_abs: &Path,
        umask: Umask,
    ) -> Result<(), BinLinksError> {
        if self.fixed_targets.contains(target_abs) {
            return Ok(());
        }
        fix_bin_target(target_abs, umask)?;
        self.fixed_targets.insert(target_abs.to_path_buf());
        Ok(())
    }

    fn local_link_target(
        &mut self,
        pkg_root: &Path,
        target_abs: &Path,
        bin: &PlannedBinLink,
    ) -> Result<Option<PathBuf>, BinLinksError> {
        let resolved = self.resolved_target(target_abs)?;
        let Some(staging) = self.staging else {
            return Ok(resolved);
        };
        if let Some(canonical_target) = &resolved
            && !is_inside_node_modules(&bin.target_rel_in_pkg)
            && *canonical_target
                == join_posix(&self.canonical_root(pkg_root)?, &bin.target_rel_in_pkg)
        {
            return Ok(resolved);
        }
        let io_error = |source| BinLinksError::Io {
            operation: "resolve_after_swap",
            path: target_abs.to_path_buf(),
            source,
        };
        let trees = match self.after_swap.take() {
            Some(trees) => trees,
            None => staging.trees_after_swap().map_err(io_error)?,
        };
        let target =
            resolve_after_swap(self.after_swap.insert(trees), target_abs).map_err(io_error)?;
        if target.is_none()
            && found(fs::symlink_metadata(target_abs))
                .map_err(io_error)?
                .is_some_and(|meta| meta.is_symlink())
        {
            return Err(unsafe_target(
                bin,
                "the link leads to a file that the install does not have".to_owned(),
            ));
        }
        Ok(target)
    }

    fn resolved_target(&mut self, target_abs: &Path) -> Result<Option<PathBuf>, BinLinksError> {
        if let Some(resolved) = self.resolved_targets.get(target_abs) {
            return Ok(resolved.clone());
        }
        let resolved = resolve_existing_target(target_abs)?;
        self.resolved_targets
            .insert(target_abs.to_path_buf(), resolved.clone());
        Ok(resolved)
    }

    fn canonical_root(&mut self, pkg_root: &Path) -> Result<PathBuf, BinLinksError> {
        if let Some(canonical) = self.canonical_roots.get(pkg_root) {
            return Ok(canonical.clone());
        }
        let canonical = fs::canonicalize(pkg_root).map_err(|source| BinLinksError::Io {
            operation: "canonicalize",
            path: pkg_root.to_path_buf(),
            source,
        })?;
        self.canonical_roots
            .insert(pkg_root.to_path_buf(), canonical.clone());
        Ok(canonical)
    }
}

fn resolve_existing_target(target_abs: &Path) -> Result<Option<PathBuf>, BinLinksError> {
    match fs::symlink_metadata(target_abs) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(BinLinksError::Io {
                operation: "symlink_metadata",
                path: target_abs.to_path_buf(),
                source,
            });
        }
    }
    match fs::canonicalize(target_abs) {
        Ok(path) => Ok(Some(path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(BinLinksError::Io {
            operation: "canonicalize",
            path: target_abs.to_path_buf(),
            source,
        }),
    }
}

fn resolve_after_swap(
    after_swap: &TreesAfterSwap,
    target_abs: &Path,
) -> io::Result<Option<PathBuf>> {
    const MAX_SYMLINKS: usize = 40;

    let parts_of = |path: &Path| -> Vec<OsString> {
        path.components()
            .rev()
            .map(|part| part.as_os_str().to_owned())
            .collect()
    };
    let mut pending = parts_of(target_abs);
    let mut resolved = PathBuf::new();
    let mut followed = 0;
    while let Some(part) = pending.pop() {
        if part == ".." {
            resolved.pop();
            continue;
        }
        resolved.push(part);
        if let Some(staged_root) = after_swap.get(&resolved) {
            let Some(staged_root) = staged_root else {
                return Ok(None);
            };
            resolved.clone_from(staged_root);
            continue;
        }
        let Some(meta) = found(fs::symlink_metadata(&resolved))? else {
            return Ok(None);
        };
        if meta.is_symlink() {
            followed += 1;
            if followed > MAX_SYMLINKS {
                return Err(io::Error::other("too many symlinks"));
            }
            pending.extend(parts_of(&fs::read_link(&resolved)?));
            resolved.pop();
        }
    }
    found(fs::canonicalize(&resolved))
}

fn unsafe_target(bin: &PlannedBinLink, reason: String) -> BinLinksError {
    BinLinksError::UnsafeTarget {
        package: bin.node_path.clone(),
        bin_name: bin
            .link_rel_path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned(),
        target: bin.target_rel_in_pkg.clone(),
        reason,
    }
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) fn resolve_in_staged(
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    logical_rel: &str,
) -> Option<PathBuf> {
    for (nm_rel, staged_root) in staged_nm_roots {
        if logical_rel == nm_rel {
            return Some(staged_root.clone());
        }
        if let Some(rest) = logical_rel
            .strip_prefix(nm_rel.as_str())
            .and_then(|s| s.strip_prefix('/'))
        {
            return Some(join_posix(staged_root, rest));
        }
    }
    None
}

pub(super) fn missing_staged_root_err(cwd: &Path, logical_rel: &str) -> BinLinksError {
    BinLinksError::Io {
        operation: "resolve_in_staged",
        path: join_posix(cwd, logical_rel),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no staged node_modules root covers `{logical_rel}`"),
        ),
    }
}

pub(super) fn validate_bin_name(
    package: &str,
    bin_name: &str,
    target: &str,
) -> Result<(), BinLinksError> {
    if bin_name.is_empty()
        || bin_name == "."
        || bin_name == ".."
        || bin_name.contains(['/', '\\', '\0'])
    {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin name must be a single safe path segment".to_owned(),
        });
    }
    Ok(())
}

pub(super) fn validate_bin_rel_target(
    package: &str,
    bin_name: &str,
    target: &str,
) -> Result<(), BinLinksError> {
    if target.is_empty() || target.contains('\0') {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin target is empty or contains NUL".to_owned(),
        });
    }
    let path = Path::new(target);
    let mut depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth = depth.saturating_add(1),
            Component::ParentDir => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| BinLinksError::UnsafeTarget {
                        package: package.to_owned(),
                        bin_name: bin_name.to_owned(),
                        target: target.to_owned(),
                        reason: "bin target climbs above package root".to_owned(),
                    })?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(BinLinksError::UnsafeTarget {
                    package: package.to_owned(),
                    bin_name: bin_name.to_owned(),
                    target: target.to_owned(),
                    reason: "bin target must be relative".to_owned(),
                });
            }
        }
    }
    if depth == 0 {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin target resolves to package root".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn relative_posix_path(from_dir: &str, to_path: &str) -> String {
    let from_segs: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_segs: Vec<&str> = to_path.split('/').filter(|s| !s.is_empty()).collect();

    let common = from_segs
        .iter()
        .zip(to_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut out: Vec<&str> =
        Vec::with_capacity((from_segs.len() - common) + (to_segs.len() - common));
    out.extend(std::iter::repeat_n("..", from_segs.len() - common));
    out.extend_from_slice(&to_segs[common..]);
    out.join("/")
}
