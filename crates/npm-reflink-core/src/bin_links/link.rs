use super::*;
use crate::fast_path::metadata_ops::for_each_entry;

pub fn materialize_bin_links(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    workspaces: &[&str],
    umask: Umask,
    workers: usize,
) -> Result<(), BinLinksError> {
    let bins = plan_bin_links(plan)?;
    stage_bin_links(cwd, bins, staged_nm_roots, workspaces, umask, workers)
}

pub(crate) fn stage_bin_links(
    cwd: &Path,
    bins: Vec<PlannedBinLink>,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    workspaces: &[&str],
    umask: Umask,
    workers: usize,
) -> Result<(), BinLinksError> {
    let (local_links, packages): (Vec<_>, Vec<_>) = bins
        .into_iter()
        .partition(|bin| bin.workspace_target.is_some());
    let mut targets = TargetCache::before_swap(Staging {
        cwd,
        staged_nm_roots,
        workspaces,
    });
    let mut fixed: BTreeSet<PathBuf> = BTreeSet::new();
    for bins in [packages, local_links] {
        link_staged_bins(
            cwd,
            &bins,
            staged_nm_roots,
            &mut targets,
            &mut fixed,
            umask,
            workers,
        )?;
    }
    Ok(())
}

fn link_staged_bins(
    cwd: &Path,
    bins: &[PlannedBinLink],
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    targets: &mut TargetCache<'_>,
    fixed: &mut BTreeSet<PathBuf>,
    umask: Umask,
    workers: usize,
) -> Result<(), BinLinksError> {
    let mut bin_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut links: Vec<(PathBuf, &str)> = Vec::with_capacity(bins.len());
    let mut fix_targets: Vec<PathBuf> = Vec::new();

    for bin in bins {
        let staged_link = resolve_in_staged(staged_nm_roots, &bin.link_rel_path)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.link_rel_path))?;
        let staged_bin_dir = resolve_in_staged(staged_nm_roots, &bin.bin_dir_rel)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.bin_dir_rel))?;

        let pkg_root = match &bin.workspace_target {
            Some(ws_rel) => join_posix(cwd, ws_rel),
            None => resolve_in_staged(staged_nm_roots, bin.package_rel())
                .ok_or_else(|| missing_staged_root_err(cwd, bin.package_rel()))?,
        };
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);

        let Some(canonical_target) = targets.existing_bin_target(&pkg_root, &target_abs, bin)?
        else {
            continue;
        };

        bin_dirs.insert(staged_bin_dir);
        links.push((staged_link, bin.symlink_target.as_str()));
        if fixed.insert(canonical_target.clone()) {
            fix_targets.push(canonical_target);
        }
    }

    let bin_dirs: Vec<PathBuf> = bin_dirs.into_iter().collect();
    for_each_entry(&bin_dirs, workers, PathBuf::as_path, |dir| {
        fs::create_dir_all(dir).map_err(|source| BinLinksError::Io {
            operation: "create_dir_all",
            path: dir.clone(),
            source,
        })?;
        set_dir_mode(dir, umask)
    })?;
    for_each_entry(
        &links,
        workers,
        |(link, _)| link.as_path(),
        |(link, target)| create_file_symlink(Path::new(target), link),
    )?;
    for_each_entry(&fix_targets, workers, PathBuf::as_path, |target| {
        fix_bin_target(target, umask)
    })
}

pub fn mark_manifest_bins_executable(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    manifest_bins: &BTreeMap<String, BTreeSet<String>>,
    umask: Umask,
) -> Result<(), BinLinksError> {
    for node in &plan.nodes {
        let PlannedNodeKind::Package { resolved: None, .. } = &node.kind else {
            continue;
        };
        let Some(targets) = manifest_bins.get(&node.path).filter(|t| !t.is_empty()) else {
            continue;
        };
        let pkg_root = resolve_in_staged(staged_nm_roots, &node.path)
            .ok_or_else(|| missing_staged_root_err(cwd, &node.path))?;
        for target_rel in targets {
            if let Some(target_abs) = regular_file_in_package(&pkg_root, target_rel) {
                ensure_executable_without_mutating_store(&target_abs, umask)?;
            }
        }
    }
    Ok(())
}

pub fn relink_bins(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<usize, BinLinksError> {
    let mut relinked = 0;
    let mut targets = TargetCache::default();
    for bin in bins {
        let Some(canonical_target) = needs_relink(cwd, bin, &mut targets)? else {
            continue;
        };
        let link_abs = join_posix(cwd, &bin.link_rel_path);
        let bin_dir = join_posix(cwd, &bin.bin_dir_rel);
        if fs::symlink_metadata(&bin_dir).is_err() {
            fs::create_dir_all(&bin_dir).map_err(|source| BinLinksError::Io {
                operation: "create_dir_all",
                path: bin_dir.clone(),
                source,
            })?;
            set_dir_mode(&bin_dir, umask)?;
        }
        let seq = BIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = bin_dir.join(format!(".npm-reflink-bin-{}-{seq}", std::process::id()));
        create_file_symlink(Path::new(&bin.symlink_target), &tmp)?;
        crate::fault::point("bin-link-staged");
        if let Err(err) = fs::rename(&tmp, &link_abs) {
            let replaced = fs::remove_dir_all(&link_abs).and_then(|()| fs::rename(&tmp, &link_abs));
            if replaced.is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(BinLinksError::Io {
                    operation: "rename",
                    path: link_abs,
                    source: err,
                });
            }
        }
        targets.fix_bin_target_once(&canonical_target, umask)?;
        relinked += 1;
    }
    Ok(relinked)
}

pub fn relink_replaced_bins(
    cwd: &Path,
    mut bins: Vec<PlannedBinLink>,
    fixes_modes_of: Option<u32>,
    umask: Umask,
) -> Result<usize, BinLinksError> {
    bins.retain(|bin| {
        let target = bin.target_path(cwd);
        fs::symlink_metadata(&target).is_ok()
            && (!bin.is_in_place(cwd)
                || fixes_modes_of.is_some_and(|major| needs_bin_fix(&target, major, umask)))
    });
    if bins.is_empty() {
        return Ok(0);
    }
    fix_replaced_bins(cwd, &bins, umask)?;
    relink_bins(cwd, &bins, umask)
}

pub fn fix_replaced_bins(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<(), BinLinksError> {
    let mut targets = TargetCache::default();
    for bin in bins {
        validate_relink(bin)?;
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
        if let Some(canonical_target) = targets.existing_bin_target(&pkg_root, &target_abs, bin)? {
            fix_replaced_bin_target(&canonical_target, umask)?;
        }
    }
    Ok(())
}

pub fn bins_to_relink<'a>(
    cwd: &Path,
    bins: &'a [PlannedBinLink],
) -> Result<Vec<&'a PlannedBinLink>, BinLinksError> {
    let mut pending = Vec::new();
    let mut targets = TargetCache::default();
    for bin in bins {
        if needs_relink(cwd, bin, &mut targets)?.is_some() {
            pending.push(bin);
        }
    }
    Ok(pending)
}

fn needs_relink(
    cwd: &Path,
    bin: &PlannedBinLink,
    targets: &mut TargetCache<'_>,
) -> Result<Option<PathBuf>, BinLinksError> {
    validate_relink(bin)?;
    let pkg_root = join_posix(cwd, bin.package_rel());
    let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
    let Some(canonical_target) = targets.existing_bin_target(&pkg_root, &target_abs, bin)? else {
        return Ok(None);
    };
    if bin.is_in_place(cwd) {
        return Ok(None);
    }
    Ok(Some(canonical_target))
}

pub fn fix_bin_targets(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<(), BinLinksError> {
    let mut targets = TargetCache::default();
    for bin in bins {
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
        if let Some(canonical_target) = targets.existing_bin_target(&pkg_root, &target_abs, bin)? {
            targets.fix_bin_target_once(&canonical_target, umask)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_dir_mode(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(umask.dir_mode())).map_err(|source| {
        BinLinksError::Io {
            operation: "set_permissions",
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path, _umask: Umask) -> Result<(), BinLinksError> {
    Ok(())
}

#[cfg(unix)]
fn create_file_symlink(target: &Path, dst: &Path) -> Result<(), BinLinksError> {
    crate::fault::step("bin-linked", || std::os::unix::fs::symlink(target, dst)).map_err(|source| {
        BinLinksError::Io {
            operation: "symlink",
            path: dst.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn create_file_symlink(_target: &Path, dst: &Path) -> Result<(), BinLinksError> {
    Err(BinLinksError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::Unsupported,
            "bin symlinks are not supported on this platform",
        ),
    })
}
