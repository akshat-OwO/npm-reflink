use super::*;

pub fn materialize_bin_links(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    umask: Umask,
) -> Result<(), BinLinksError> {
    let planned = plan_bin_links(plan)?;
    let mut created_bin_dirs: BTreeSet<PathBuf> = BTreeSet::new();

    for bin in planned {
        let staged_link = resolve_in_staged(staged_nm_roots, &bin.link_rel_path)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.link_rel_path))?;
        let staged_bin_dir = resolve_in_staged(staged_nm_roots, &bin.bin_dir_rel)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.bin_dir_rel))?;

        let (pkg_root, target_abs) = match (&bin.workspace_target, &bin.store_target) {
            (Some(ws_rel), _) => {
                let root = join_posix(cwd, ws_rel);
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
            (None, Some(store_rel)) => {
                let root = resolve_in_staged(staged_nm_roots, store_rel)
                    .ok_or_else(|| missing_staged_root_err(cwd, store_rel))?;
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
            (None, None) => {
                let root = resolve_in_staged(staged_nm_roots, &bin.node_path)
                    .ok_or_else(|| missing_staged_root_err(cwd, &bin.node_path))?;
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
        };

        if !bin_target_exists(&pkg_root, &target_abs, &bin)? {
            continue;
        }

        if created_bin_dirs.insert(staged_bin_dir.clone()) {
            fs::create_dir_all(&staged_bin_dir).map_err(|source| BinLinksError::Io {
                operation: "create_dir_all",
                path: staged_bin_dir.clone(),
                source,
            })?;
            set_dir_mode(&staged_bin_dir, umask)?;
        }

        create_file_symlink(Path::new(&bin.symlink_target), &staged_link)?;
        fix_bin_target(&target_abs, umask)?;
    }

    Ok(())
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
    for bin in bins {
        if !needs_relink(cwd, bin)? {
            continue;
        }
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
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
        fix_bin_target(&target_abs, umask)?;
        relinked += 1;
    }
    Ok(relinked)
}

pub fn bins_to_relink<'a>(
    cwd: &Path,
    bins: &'a [PlannedBinLink],
) -> Result<Vec<&'a PlannedBinLink>, BinLinksError> {
    let mut pending = Vec::new();
    for bin in bins {
        if needs_relink(cwd, bin)? {
            pending.push(bin);
        }
    }
    Ok(pending)
}

fn needs_relink(cwd: &Path, bin: &PlannedBinLink) -> Result<bool, BinLinksError> {
    validate_relink(bin)?;
    let pkg_root = join_posix(cwd, bin.package_rel());
    let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
    Ok(bin_target_exists(&pkg_root, &target_abs, bin)? && !bin.is_in_place(cwd))
}

pub fn fix_bin_targets(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<(), BinLinksError> {
    for bin in bins {
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
        if bin_target_exists(&pkg_root, &target_abs, bin)? {
            fix_bin_target(&target_abs, umask)?;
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
    std::os::unix::fs::symlink(target, dst).map_err(|source| BinLinksError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source,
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
