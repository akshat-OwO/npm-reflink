use super::*;

type Synced = Result<BTreeSet<String>, IneligibleReason>;

pub(super) fn sync_with_manifests<'a>(
    cmd: InstallCommand,
    lockfile: &Lockfile<'a>,
    manifests: &'a ProjectManifests<'a>,
    resolved_by_npm: bool,
) -> Result<(Option<Lockfile<'a>>, Synced), IneligibleReason> {
    let synced = check(cmd, lockfile, manifests)?;
    let is_behind = matches!(synced, Err(IneligibleReason::ManifestOutOfSync { .. }));
    if !is_behind || cmd != InstallCommand::Ci || resolved_by_npm {
        return Ok((None, synced));
    }
    let Some(followed) = follow_manifests(lockfile, manifests) else {
        return Ok((None, synced));
    };
    let synced = check(cmd, &followed, manifests)?;
    Ok((Some(followed), synced))
}

fn check(
    cmd: InstallCommand,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
) -> Result<Synced, IneligibleReason> {
    let packages = packages_of(lockfile)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    Ok(check_manifests_in_sync(cmd, packages, root_lock, manifests))
}

fn follow_manifests<'a>(
    lockfile: &Lockfile<'a>,
    manifests: &'a ProjectManifests<'a>,
) -> Option<Lockfile<'a>> {
    let mut followed = lockfile.clone();
    let packages = followed.packages.as_mut()?;
    let mut changes = false;
    if let Some(root) = packages.get_mut("") {
        changes |= follow_dependencies(root, &manifests.root);
    }
    for (path, manifest) in &manifests.workspaces {
        let Some(entry) = packages.get_mut(normalize_relpath(path).as_str()) else {
            continue;
        };
        if entry.link {
            continue;
        }
        changes |= follow_dependencies(entry, manifest);
        if entry.version != manifest.version {
            entry.version.clone_from(&manifest.version);
            changes = true;
        }
    }
    changes.then_some(followed)
}

fn follow_dependencies<'a>(entry: &mut LockfilePackage<'a>, manifest: &'a Manifest<'a>) -> bool {
    let is_same = entry.dependencies == manifest.dependencies
        && entry.dev_dependencies == manifest.dev_dependencies
        && entry.optional_dependencies == manifest.optional_dependencies
        && entry.peer_dependencies == manifest.peer_dependencies
        && *entry.peer_dependencies_meta == manifest.peer_dependencies_meta;
    if is_same || !can_check_new_specs(entry, manifest) {
        return false;
    }
    entry.dependencies = manifest.dependencies.clone();
    entry.dev_dependencies = manifest.dev_dependencies.clone();
    entry.optional_dependencies = manifest.optional_dependencies.clone();
    entry.peer_dependencies = manifest.peer_dependencies.clone();
    entry.peer_dependencies_meta = manifest.peer_dependencies_meta.clone().into();
    true
}

fn can_check_new_specs(entry: &LockfilePackage<'_>, manifest: &Manifest<'_>) -> bool {
    let locked = [
        &entry.dependencies,
        &entry.dev_dependencies,
        &entry.optional_dependencies,
        &entry.peer_dependencies,
    ];
    [
        &manifest.dependencies,
        &manifest.dev_dependencies,
        &manifest.optional_dependencies,
        &manifest.peer_dependencies,
    ]
    .into_iter()
    .flatten()
    .all(|(name, spec)| {
        locked
            .iter()
            .any(|section| section.get(name.as_ref()) == Some(spec))
            || npm_semver::Range::parse(spec).is_some()
    })
}

pub(super) fn root_edges_differ(
    root_lock: &LockfilePackage<'_>,
    manifests: &ProjectManifests<'_>,
    workspace_paths: &BTreeSet<String>,
    legacy_peer_deps: bool,
) -> bool {
    let mut declared =
        DeclaredDependencies::of_manifest(&manifests.root, legacy_peer_deps).typed_edges();
    for workspace in workspace_names_in_npm_order(manifests, workspace_paths) {
        declared.remove(workspace);
    }
    declared != DeclaredDependencies::of_entry(root_lock, true, false).typed_edges()
}
