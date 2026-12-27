use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use rayon::prelude::*;

use crate::{
    bin_links::{relative_posix_path, resolve_in_staged},
    eligibility::{Plan, PlannedNode, PlannedNodeKind, node_modules_depth},
    fast_path::{
        git::unresolved_git_node,
        in_place::CreatedDirs,
        materializer::PackageMaterializer,
        metadata_ops,
        options::MaterializeTimings,
        publish::{create_dir_symlink, set_dir_mode},
        result::FastPathError,
    },
    fault, progress,
    store::{EntryKind, Integrity, Store, StoreEntry, remove_tree_force},
    umask::Umask,
};

pub(crate) fn collect_top_nm_roots(plan: &Plan) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    roots.insert("node_modules".to_owned());
    let skipped = plan.skipped_parent_dirs.iter().map(|dir| format!("{dir}/"));
    for path in plan
        .nodes
        .iter()
        .map(|node| Cow::from(node.path.as_str()))
        .chain(skipped.map(Cow::from))
    {
        if let Some(idx) = path.find("/node_modules/") {
            let prefix = &path[..idx];
            if !has_node_modules_component(prefix) {
                roots.insert(format!("{prefix}/node_modules"));
            }
        }
    }
    roots
}

pub(crate) fn create_skipped_parent_dirs(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    umask: Umask,
) -> Result<(), FastPathError> {
    let mut created = CreatedDirs::kept();
    for dir in &plan.skipped_parent_dirs {
        created.ensure(
            &resolve_planned_in_staged(cwd, staged_nm_roots, dir)?,
            umask,
        )?;
    }
    Ok(())
}

pub(crate) fn root_first(nm_roots: &BTreeSet<String>) -> impl Iterator<Item = &String> {
    let (root, nested): (Vec<_>, Vec<_>) = nm_roots
        .iter()
        .partition(|nm_rel| *nm_rel == "node_modules");
    root.into_iter().chain(nested)
}

pub(crate) fn root_last(mut staged: BTreeMap<String, PathBuf>) -> impl Iterator<Item = PathBuf> {
    let root = staged.remove("node_modules");
    staged.into_values().chain(root)
}

fn has_node_modules_component(rel_path: &str) -> bool {
    rel_path.split('/').any(|seg| seg == "node_modules")
}

pub(crate) fn resolve_planned_in_staged(
    cwd: &Path,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    logical_rel: &str,
) -> Result<PathBuf, FastPathError> {
    resolve_in_staged(staged_nm_roots, logical_rel).ok_or_else(|| FastPathError::Io {
        operation: "resolve_in_staged",
        path: cwd.join(logical_rel),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no staged node_modules root covers `{logical_rel}`"),
        ),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Materialization reuses the run's resolved Store Entries alongside the store itself"
)]
pub(crate) fn materialize_plan_nodes(
    cwd: &Path,
    plan: &Plan,
    mut entries: BTreeMap<Integrity, StoreEntry>,
    store: &Store,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    mutable_paths: &BTreeSet<String>,
    all_mutable: bool,
    staged_early: &BTreeSet<String>,
    materializer: &dyn PackageMaterializer,
    mut timings: Option<&mut MaterializeTimings>,
) -> Result<BTreeMap<Integrity, StoreEntry>, FastPathError> {
    let has_read_only = entries
        .values()
        .any(|entry| entry.kind() == EntryKind::ReadOnly);
    let migrate_slots: BTreeMap<Integrity, std::sync::OnceLock<StoreEntry>> =
        if has_read_only && store.publishes_writable_entries() {
            entries
                .iter()
                .filter(|(_, entry)| entry.kind() == EntryKind::ReadOnly)
                .map(|(integrity, _)| (*integrity, std::sync::OnceLock::new()))
                .collect()
        } else {
            BTreeMap::new()
        };

    if let Some(sample_entry) = entries
        .values()
        .find(|entry| entry.path().join("package.json").is_file())
        .or_else(|| entries.values().next())
    {
        let contents_mask = materializer.umask().union(Umask::new(plan.npm_umask));
        let needs_clone = all_mutable
            || contents_mask.hides_from_group_or_other()
            || entries.values().any(|e| e.kind() == EntryKind::Writable)
            || plan.nodes.iter().any(|n| {
                matches!(n.kind, PlannedNodeKind::Package { .. }) && mutable_paths.contains(&n.path)
            });
        for staged_root in staged_nm_roots.values() {
            materializer.prepare_pair(sample_entry.path(), staged_root, needs_clone);
        }
    }

    let mut by_depth: BTreeMap<usize, Vec<&PlannedNode>> = BTreeMap::new();
    progress::start(
        "Linking",
        plan.nodes
            .iter()
            .filter(|node| {
                !matches!(node.kind, PlannedNodeKind::Bundled { .. })
                    && !staged_early.contains(&node.path)
            })
            .count(),
    );
    for node in &plan.nodes {
        if matches!(node.kind, PlannedNodeKind::Bundled { .. }) || staged_early.contains(&node.path)
        {
            continue;
        }
        by_depth
            .entry(node_modules_depth(&node.path))
            .or_default()
            .push(node);
    }

    let entry_workers = staged_nm_roots
        .values()
        .map(|root| materializer.directory_entry_workers(root))
        .min()
        .unwrap_or(1);
    for (_depth, level_nodes) in by_depth {
        let mut parent_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for node in &level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            if let Some(parent) = dst.parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
        let start = timings.as_ref().map(|_| Instant::now());
        let parent_dirs: Vec<PathBuf> = parent_dirs.into_iter().collect();
        metadata_ops::for_each_entry(
            &parent_dirs,
            entry_workers,
            PathBuf::as_path,
            |parent| -> Result<(), FastPathError> {
                fs::create_dir_all(parent).map_err(|source| FastPathError::Io {
                    operation: "create_dir_all",
                    path: parent.clone(),
                    source,
                })?;
                set_dir_mode(parent, materializer.umask())
            },
        )?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.parents += start.elapsed();
        }

        let mut pkg_tasks: Vec<(&PlannedNode, &StoreEntry, PathBuf)> =
            Vec::with_capacity(level_nodes.len());
        let mut link_tasks: Vec<(&PlannedNode, PathBuf, String)> = Vec::new();

        for node in level_nodes {
            let dst = resolve_planned_in_staged(cwd, staged_nm_roots, &node.path)?;
            match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => {
                    let parsed = Integrity::parse(integrity)?;
                    let entry =
                        entries
                            .get(&parsed)
                            .ok_or_else(|| FastPathError::MissingStoreEntry {
                                integrity: integrity.clone(),
                                path: store.entry_path(&parsed),
                            })?;
                    pkg_tasks.push((node, entry, dst));
                }
                PlannedNodeKind::Git { .. } => return Err(unresolved_git_node(&node.path)),
                PlannedNodeKind::Bundled { .. } => continue,
                PlannedNodeKind::Link { link_target } => {
                    let parent_posix = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                    let rel_target = relative_posix_path(parent_posix, link_target);
                    link_tasks.push((node, dst, rel_target));
                }
            }
        }

        let start = timings.as_ref().map(|_| Instant::now());
        pkg_tasks
            .par_iter()
            .try_for_each(|(node, entry, dst)| -> Result<(), FastPathError> {
                let entry = match migrate_slots.get(entry.integrity()) {
                    Some(slot) => slot
                        .get_or_init(|| store.migrate(entry).unwrap_or_else(|_| (*entry).clone())),
                    None => *entry,
                };
                let mutable = all_mutable || mutable_paths.contains(&node.path);
                fault::step("package-materialized", || {
                    materializer.materialize_package(
                        entry,
                        dst,
                        mutable,
                        Umask::new(plan.npm_umask),
                    )
                })
                .map_err(|source| FastPathError::Materialize {
                    package: node.path.clone(),
                    src: entry.path().to_path_buf(),
                    dst: dst.clone(),
                    source,
                })?;
                progress::advance(1);
                Ok(())
            })?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.packages += start.elapsed();
        }

        let start = timings.as_ref().map(|_| Instant::now());
        metadata_ops::for_each_entry(
            &link_tasks,
            entry_workers,
            |(_node, dst, _rel_target)| dst.as_path(),
            |(_node, dst, rel_target)| -> Result<(), FastPathError> {
                create_dir_symlink(Path::new(rel_target), dst)?;
                progress::advance(1);
                Ok(())
            },
        )?;
        if let (Some(t), Some(start)) = (timings.as_mut(), start) {
            t.symlinks += start.elapsed();
        }
    }

    for (location, integrity) in &plan.unpack_skips.registry_copies {
        let dst = resolve_planned_in_staged(cwd, staged_nm_roots, location)?;
        let entry = entries
            .get(integrity)
            .ok_or_else(|| FastPathError::MissingStoreEntry {
                integrity: integrity.to_sri(),
                path: store.entry_path(integrity),
            })?;
        remove_tree_force(&dst).map_err(|source| FastPathError::Io {
            operation: "remove_bundled_copy",
            path: dst.clone(),
            source,
        })?;
        materializer
            .materialize_package(entry, &dst, true, Umask::new(plan.npm_umask))
            .map_err(|source| FastPathError::Materialize {
                package: location.clone(),
                src: entry.path().to_path_buf(),
                dst,
                source,
            })?;
    }
    let staged_copies = plan
        .unpack_skips
        .bundled
        .iter()
        .filter_map(|skipped| resolve_in_staged(staged_nm_roots, skipped));
    for copy in staged_copies {
        if fs::symlink_metadata(&copy).is_ok() {
            remove_tree_force(&copy).map_err(|source| FastPathError::Io {
                operation: "remove_skipped_copy",
                path: copy.clone(),
                source,
            })?;
        }
    }

    for (integrity, slot) in migrate_slots {
        if let Some(migrated) = slot.into_inner() {
            entries.insert(integrity, migrated);
        }
    }
    Ok(entries)
}
