use super::*;

#[derive(Debug, Default)]
pub(super) struct Workspaces {
    pub(super) on_disk: BTreeSet<String>,
    pub(super) missing: BTreeSet<String>,
}

#[derive(Default)]
struct LockedWorkspaces {
    by_name: BTreeMap<String, String>,
    missing: BTreeSet<String>,
}

pub(super) fn check_manifests_in_sync<'a>(
    cmd: InstallCommand,
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Result<Workspaces, IneligibleReason> {
    let manifest_patterns = manifests.root.workspaces.iter().flat_map(|w| w.patterns());
    let lock_patterns = root_lock.workspaces.iter().flat_map(|w| w.patterns());
    if let Some(pattern) = manifest_patterns
        .chain(lock_patterns)
        .find(|p| !workspace_pattern_supported(p))
    {
        return Err(IneligibleReason::UnsupportedWorkspacePattern {
            pattern: pattern.to_string(),
        });
    }

    if cmd == InstallCommand::Install {
        check_name_and_version(
            "",
            manifests.root.name.as_deref(),
            manifests.root.version.as_deref(),
            root_lock.name.as_deref(),
            root_lock.version.as_deref(),
            None,
        )?;
    }

    let disk_ws_by_name = workspace_map_from_manifests(&manifests.workspaces)?;
    let LockedWorkspaces {
        by_name: lock_ws_by_name,
        missing,
    } = workspaces_from_lockfile(packages, root_lock, manifests, cwd)?;

    if disk_ws_by_name != lock_ws_by_name {
        return Err(IneligibleReason::WorkspaceOutOfSync {
            detail: format!(
                "workspace set mismatch: disk={disk_ws_by_name:?}, lockfile={lock_ws_by_name:?}"
            ),
        });
    }

    compare_manifest_dep_maps(
        "",
        &manifests.root.dependencies,
        &manifests.root.dev_dependencies,
        &manifests.root.optional_dependencies,
        &manifests.root.peer_dependencies,
        &manifests.root.peer_dependencies_meta,
        &root_lock.dependencies,
        &root_lock.dev_dependencies,
        &root_lock.optional_dependencies,
        &root_lock.peer_dependencies,
        &root_lock.peer_dependencies_meta,
    )?;
    compare_bundle_deps("", &manifests.root, root_lock)?;

    let mut workspace_paths = BTreeSet::new();
    for (ws_name, ws_rel_path) in &disk_ws_by_name {
        let Some(ws_manifest) = manifests.workspaces.get(ws_rel_path) else {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("missing manifest for workspace `{ws_name}` at `{ws_rel_path}`"),
            });
        };
        let Some(ws_lock) = packages.get(ws_rel_path.as_str()) else {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("workspace `{ws_rel_path}` missing from lockfile `packages`"),
            });
        };
        if ws_lock.link {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!(
                    "workspace target `{ws_rel_path}` unexpectedly marked `link: true`"
                ),
            });
        }

        let expected_link_loc = format!("node_modules/{ws_name}");
        let link_ok = packages.get(expected_link_loc.as_str()).is_some_and(|l| {
            l.link
                && l.resolved
                    .as_deref()
                    .is_some_and(|r| normalize_relpath(r) == *ws_rel_path)
        });
        if !link_ok {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!(
                    "missing or mismatched workspace link `{expected_link_loc}` -> `{ws_rel_path}`"
                ),
            });
        }

        let fallback_name = name_from_folder(ws_rel_path);
        check_name_and_version(
            ws_rel_path,
            ws_manifest.declared_name(),
            ws_manifest.version.as_deref(),
            ws_lock.name.as_deref(),
            ws_lock.version.as_deref(),
            fallback_name.as_deref(),
        )?;

        compare_manifest_dep_maps(
            ws_rel_path,
            &ws_manifest.dependencies,
            &ws_manifest.dev_dependencies,
            &ws_manifest.optional_dependencies,
            &ws_manifest.peer_dependencies,
            &ws_manifest.peer_dependencies_meta,
            &ws_lock.dependencies,
            &ws_lock.dev_dependencies,
            &ws_lock.optional_dependencies,
            &ws_lock.peer_dependencies,
            &ws_lock.peer_dependencies_meta,
        )?;
        compare_bundle_deps(ws_rel_path, ws_manifest, ws_lock)?;

        workspace_paths.insert(ws_rel_path.clone());
    }

    Ok(Workspaces {
        on_disk: workspace_paths,
        missing,
    })
}

pub(super) fn fallback_workspaces<'a>(
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Workspaces {
    let mut on_disk: BTreeSet<String> = manifests
        .workspaces
        .keys()
        .map(|p| normalize_relpath(p))
        .collect();
    let LockedWorkspaces { by_name, missing } =
        workspaces_from_lockfile(packages, root_lock, manifests, cwd).unwrap_or_default();
    on_disk.extend(by_name.into_values());
    Workspaces { on_disk, missing }
}

fn has_no_manifest(cwd: Option<&Path>, folder: &str) -> bool {
    cwd.is_some_and(|cwd| {
        fs::symlink_metadata(cwd.join(folder).join("package.json"))
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
    })
}

pub(super) fn check_name_and_version(
    path: &str,
    manifest_name: Option<&str>,
    manifest_version: Option<&str>,
    lock_name: Option<&str>,
    lock_version: Option<&str>,
    fallback_name: Option<&str>,
) -> Result<(), IneligibleReason> {
    let m_name = manifest_name.or(fallback_name).unwrap_or("");
    let l_name = lock_name.or(fallback_name).unwrap_or("");
    if m_name != l_name {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!("name mismatch: package.json has `{m_name}`, lockfile has `{l_name}`"),
        });
    }

    let m_ver = manifest_version.unwrap_or("");
    let l_ver = lock_version.unwrap_or("");
    if m_ver != l_ver {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!("version mismatch: package.json has `{m_ver}`, lockfile has `{l_ver}`"),
        });
    }
    Ok(())
}

fn workspace_map_from_manifests(
    workspaces: &BTreeMap<String, Manifest<'_>>,
) -> Result<BTreeMap<String, String>, IneligibleReason> {
    let mut by_name = BTreeMap::new();
    for (rel_path, manifest) in workspaces {
        let norm = normalize_relpath(rel_path);
        let name = manifest
            .declared_name()
            .map(str::to_owned)
            .or_else(|| name_from_folder(&norm))
            .ok_or_else(|| IneligibleReason::WorkspaceOutOfSync {
                detail: format!("cannot determine workspace name for `{norm}`"),
            })?;
        if let Some(prev) = by_name.insert(name.clone(), norm.clone()) {
            return Err(IneligibleReason::WorkspaceOutOfSync {
                detail: format!("duplicate workspace `{name}` at `{prev}` and `{norm}`"),
            });
        }
    }
    Ok(by_name)
}

fn workspaces_from_lockfile<'a>(
    packages: &BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
    root_lock: &LockfilePackage<'a>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Result<LockedWorkspaces, IneligibleReason> {
    let mut locked = LockedWorkspaces::default();
    let Some(ws_field) = &root_lock.workspaces else {
        return Ok(locked);
    };
    let raw_patterns: Vec<&str> = ws_field.patterns().iter().map(Cow::as_ref).collect();
    let patterns = parse_workspace_patterns(&raw_patterns);
    if patterns.patterns.is_empty() {
        return Ok(locked);
    }

    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if loc_str.is_empty() || entry.link {
            continue;
        }
        let norm = normalize_relpath(loc_str);
        if !matches_workspace_patterns(&patterns, &norm) {
            continue;
        }
        if !manifests.workspaces.contains_key(&norm) && has_no_manifest(cwd, &norm) {
            locked.missing.insert(norm);
            continue;
        }
        let name = entry
            .name
            .as_deref()
            .map(str::to_owned)
            .or_else(|| name_from_folder(&norm))
            .ok_or_else(|| IneligibleReason::WorkspaceOutOfSync {
                detail: format!("cannot determine lockfile workspace name for `{norm}`"),
            })?;
        locked.by_name.insert(name, norm);
    }
    Ok(locked)
}

#[allow(
    clippy::too_many_arguments,
    reason = "compares the five dependency sections of manifest vs lockfile directly"
)]
pub(super) fn compare_manifest_dep_maps(
    path: &str,
    m_deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_dev: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_opt: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_peer: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    m_peer_meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
    l_deps: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_dev: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_opt: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_peer: &BTreeMap<Cow<'_, str>, Cow<'_, str>>,
    l_peer_meta: &BTreeMap<Cow<'_, str>, crate::lockfile::PeerDependencyMeta>,
) -> Result<(), IneligibleReason> {
    let m_prod: BTreeMap<&str, &str> = m_deps
        .iter()
        .filter(|(k, _)| !m_opt.contains_key(k.as_ref()))
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_prod: BTreeMap<&str, &str> = l_deps
        .iter()
        .filter(|(k, _)| !l_opt.contains_key(k.as_ref()))
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "dependencies", &m_prod, &l_prod)?;

    let m_dev_map: BTreeMap<&str, &str> = m_dev
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_dev_map: BTreeMap<&str, &str> = l_dev
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "devDependencies", &m_dev_map, &l_dev_map)?;

    let m_opt_map: BTreeMap<&str, &str> = m_opt
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    let l_opt_map: BTreeMap<&str, &str> = l_opt
        .iter()
        .map(|(k, v)| (k.as_ref(), v.as_ref()))
        .collect();
    compare_dep_section(path, "optionalDependencies", &m_opt_map, &l_opt_map)?;

    let (m_peer_req, m_peer_opt) = split_peer_deps(m_peer, m_peer_meta);
    let (l_peer_req, l_peer_opt) = split_peer_deps(l_peer, l_peer_meta);
    compare_dep_section(path, "peerDependencies", &m_peer_req, &l_peer_req)?;
    compare_dep_section(
        path,
        "peerDependencies (optional)",
        &m_peer_opt,
        &l_peer_opt,
    )?;

    Ok(())
}

fn split_peer_deps<'a>(
    peers: &'a BTreeMap<Cow<'a, str>, Cow<'a, str>>,
    meta: &'a BTreeMap<Cow<'a, str>, crate::lockfile::PeerDependencyMeta>,
) -> (BTreeMap<&'a str, &'a str>, BTreeMap<&'a str, &'a str>) {
    let mut required = BTreeMap::new();
    let mut optional = BTreeMap::new();
    for (name, spec) in peers {
        if meta.get(name.as_ref()).is_some_and(|m| m.optional) {
            optional.insert(name.as_ref(), spec.as_ref());
        } else {
            required.insert(name.as_ref(), spec.as_ref());
        }
    }
    (required, optional)
}

fn compare_dep_section(
    path: &str,
    section: &str,
    manifest_map: &BTreeMap<&str, &str>,
    lock_map: &BTreeMap<&str, &str>,
) -> Result<(), IneligibleReason> {
    for (&name, &m_spec) in manifest_map {
        match lock_map.get(name) {
            None => {
                return Err(IneligibleReason::ManifestOutOfSync {
                    path: path.to_owned(),
                    detail: format!("{section} entry `{name}` (`{m_spec}`) missing from lockfile"),
                });
            }
            Some(&l_spec) if l_spec != m_spec => {
                return Err(IneligibleReason::ManifestOutOfSync {
                    path: path.to_owned(),
                    detail: format!(
                        "{section} entry `{name}` mismatch: package.json has `{m_spec}`, lockfile has `{l_spec}`"
                    ),
                });
            }
            Some(_) => {}
        }
    }
    for (&name, &l_spec) in lock_map {
        if !manifest_map.contains_key(name) {
            return Err(IneligibleReason::ManifestOutOfSync {
                path: path.to_owned(),
                detail: format!(
                    "lockfile {section} entry `{name}` (`{l_spec}`) removed from package.json"
                ),
            });
        }
    }
    Ok(())
}

pub(super) fn compare_bundle_deps(
    path: &str,
    manifest: &Manifest<'_>,
    lock_entry: &LockfilePackage<'_>,
) -> Result<(), IneligibleReason> {
    let m_bd = manifest.normalized_bundle_dependencies();
    let l_bd = lock_entry.normalized_bundle_dependencies();
    if m_bd != l_bd {
        return Err(IneligibleReason::ManifestOutOfSync {
            path: path.to_owned(),
            detail: format!(
                "bundleDependencies mismatch: package.json has {m_bd:?}, lockfile has {l_bd:?}"
            ),
        });
    }
    Ok(())
}
