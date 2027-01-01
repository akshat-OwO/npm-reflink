use super::*;

type Synced = Result<Workspaces, IneligibleReason>;

pub(super) fn sync_with_manifests<'a>(
    sink: &mut impl ReasonSink,
    cmd: InstallCommand,
    effective: &EffectiveConfig,
    lockfile: &Lockfile<'a>,
    manifests: &'a ProjectManifests<'a>,
    cwd: Option<&Path>,
    resolved_by_npm: bool,
) -> Result<(Option<Lockfile<'a>>, Workspaces), IneligibleReason> {
    let mut synced = check(cmd, effective, lockfile, manifests, cwd)?;
    let is_behind = matches!(synced, Err(IneligibleReason::ManifestOutOfSync { .. }));
    let followed = (is_behind && cmd == InstallCommand::Ci && !resolved_by_npm)
        .then(|| follow_manifests(lockfile, manifests))
        .flatten();
    if let Some(followed) = &followed {
        synced = check(cmd, effective, followed, manifests, cwd)?;
    }
    let packages = packages_of(followed.as_ref().unwrap_or(lockfile))?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    let workspaces = sink.check(synced, || {
        fallback_workspaces(packages, root_lock, manifests, cwd)
    })?;
    Ok((followed, workspaces))
}

fn check(
    cmd: InstallCommand,
    effective: &EffectiveConfig,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Result<Synced, IneligibleReason> {
    let packages = packages_of(lockfile)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    Ok(
        check_manifests_in_sync(cmd, packages, root_lock, manifests, cwd).and_then(|workspaces| {
            reject_linked_workspaces(effective, manifests, &workspaces.missing)?;
            Ok(workspaces)
        }),
    )
}

fn reject_linked_workspaces(
    effective: &EffectiveConfig,
    manifests: &ProjectManifests<'_>,
    missing: &BTreeSet<String>,
) -> Result<(), IneligibleReason> {
    if effective.install_strategy != InstallStrategy::Linked {
        return Ok(());
    }
    if let Some(path) = missing.first() {
        return Err(IneligibleReason::WorkspaceOutOfSync {
            detail: format!(
                "the folder of workspace `{path}` is missing, and `install-strategy=linked` \
                 installs it differently"
            ),
        });
    }
    let unnamed = manifests
        .workspaces
        .iter()
        .find(|(_, manifest)| manifest.declared_name().is_none());
    match unnamed {
        Some((path, _)) => Err(IneligibleReason::WorkspaceOutOfSync {
            detail: format!("workspace `{path}` has no name, so npm links it differently"),
        }),
        None => Ok(()),
    }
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
