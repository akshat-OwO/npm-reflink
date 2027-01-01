use std::ops::Bound;

use super::*;
use crate::fast_path::npm_prepares_links_anyway;

const LINK_OUTSIDE_NODE_MODULES: &str = "the link is outside `node_modules`";
const LINKED_STRATEGY: &str = "`install-strategy=linked` installs it differently";
const UNREADABLE_FOLDER: &str = "its folder or `package.json` can't be read";
const NO_MANIFEST: &str = "its folder has no `package.json`";
const MISSING_FOLDER: &str = "its folder is missing";
const LEADS_OUTSIDE: &str = "its folder leads outside the project";
const OPTIONAL_WITH_SCRIPTS: &str = "it is optional and its folder has install scripts";
const NO_FOLDER_SPEC: &str = "no dependency names its folder";
const UNACCEPTED_VERSION: &str = "a dependency doesn't accept its version";
const BIN_OUT_OF_SYNC: &str = "`bin` in its `package.json` differs from the lockfile";

pub(super) fn rejected_link(loc: &str, target: &str, detail: &str) -> IneligibleReason {
    IneligibleReason::NonWorkspaceLink {
        path: loc.to_owned(),
        target: target.to_owned(),
        detail: detail.to_owned(),
    }
}

pub(super) struct ValidNonWsLink {
    pub(super) bins: BTreeMap<String, String>,
    pub(super) has_manifest_bin: bool,
    pub(super) has_no_commands_on_disk: bool,
}

pub(super) fn resolved_link_target<'a>(
    entry: &LockfilePackage<'_>,
    packages: &'a BTreeMap<Cow<'a, str>, LockfilePackage<'a>>,
) -> Option<&'a LockfilePackage<'a>> {
    if !entry.link {
        return None;
    }
    let target = normalize_relpath(entry.resolved.as_deref()?);
    packages.get(target.as_str())
}

pub(crate) fn linked_folder_name(cwd: &Path, target: &str) -> Option<String> {
    crate::extraneous::name_from_folder(&real_folder(cwd, target)?)
}

pub(crate) fn resolve_relpath_from(from: &str, spec_rel: &str) -> Option<String> {
    if spec_rel.starts_with('/') || spec_rel.contains('\\') {
        return None;
    }
    if spec_rel.as_bytes().get(1).is_some_and(|b| *b == b':')
        && spec_rel.as_bytes()[0].is_ascii_alphabetic()
    {
        return None;
    }
    let mut segs: Vec<&str> = if from.is_empty() {
        Vec::new()
    } else {
        from.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in spec_rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            other => segs.push(other),
        }
    }
    Some(segs.join("/"))
}

fn has_nested_packages(packages: &Packages<'_>, folder: &str) -> bool {
    let nested = format!("{folder}/node_modules/");
    packages
        .range::<str, _>((Bound::Included(nested.as_str()), Bound::Unbounded))
        .next()
        .is_some_and(|(loc, _)| loc.starts_with(&nested))
}

fn is_at_its_path(cwd: &Path, folder: &str, reached: &Path) -> bool {
    fs::canonicalize(cwd).is_ok_and(|root| root.join(folder) == reached)
}

fn policy_runs_links(effective: &EffectiveConfig) -> bool {
    !effective.ignore_scripts
        && (effective.dangerously_allow_all_scripts
            || effective.npm_major.is_none_or(|major| major < 12))
}

fn npm_runs_folder_scripts(
    effective: &EffectiveConfig,
    manifest: &Manifest<'_>,
    folder: &Path,
) -> bool {
    let only_prepares = effective
        .npm_major
        .is_some_and(|major| npm_prepares_links_anyway(effective.ignore_scripts, major));
    (only_prepares || policy_runs_links(effective))
        && manifest
            .resolve_install_scripts(folder, true)
            .iter()
            .any(|(event, _)| !only_prepares || *event == "prepare")
}

fn check_directory_allowed(
    loc_str: &str,
    target: &str,
    effective: &EffectiveConfig,
    graph: &LockfileGraph<'_>,
    workspace_paths: &BTreeSet<String>,
) -> Result<(), IneligibleReason> {
    if let Some(mode @ (AllowSourceMode::None | AllowSourceMode::Root)) = effective.allow_directory
    {
        let root_allowed = match mode {
            AllowSourceMode::None => false,
            AllowSourceMode::Root => {
                let edges = graph.edges_in.get(target);
                let specs = graph.incoming_specs.get(target);
                let has_root_edge = edges.is_some_and(|list| {
                    list.iter()
                        .any(|(from, _)| from.is_empty() || workspace_paths.contains(*from))
                });
                let non_root_dir_edge = edges.zip(specs).is_some_and(|(e_list, s_list)| {
                    e_list.iter().zip(s_list).any(|((from, _), spec)| {
                        folder_spec_path(spec).is_some()
                            && !from.is_empty()
                            && !workspace_paths.contains(*from)
                    })
                });
                has_root_edge && !non_root_dir_edge
            }
            AllowSourceMode::All => true,
        };
        if !root_allowed {
            return Err(IneligibleReason::UnsupportedConfigOption {
                key: "allow-directory".to_owned(),
                value: mode.as_str().to_owned(),
                detail: format!("npm refuses the directory link `{loc_str}` -> `{target}`"),
                path: Some(loc_str.to_owned()),
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_non_workspace_link<'e>(
    loc_str: &str,
    target: &str,
    target_entry: &LockfilePackage<'_>,
    packages: &Packages<'_>,
    workspace_paths: &BTreeSet<String>,
    inert: &BTreeSet<&str>,
    config: &NpmConfig,
    effective: &EffectiveConfig,
    graph: &LockfileGraph<'_>,
    platform: &Platform,
    host_libc: Option<&str>,
    opt_os: &str,
    opt_cpu: &str,
    opt_libc: Option<&str>,
    check_required_engines: bool,
    engine_eval: &mut EngineEvaluator<'e>,
    cwd: Option<&Path>,
) -> Result<ValidNonWsLink, IneligibleReason> {
    let reject = |detail: &str| rejected_link(loc_str, target, detail);

    if !is_inside_node_modules(loc_str) {
        return Err(reject(LINK_OUTSIDE_NODE_MODULES));
    }
    if effective.install_strategy == InstallStrategy::Linked {
        return Err(reject(LINKED_STRATEGY));
    }
    if target_entry.link {
        return Err(reject("its folder is itself a link"));
    }
    if target_entry.extraneous {
        return Err(reject("its folder is marked extraneous"));
    }
    if inert.contains(target) {
        return Err(reject("npm skips the package in its folder"));
    }

    check_directory_allowed(loc_str, target, effective, graph, workspace_paths)?;

    let Some(cwd) = cwd else {
        return Err(reject(UNREADABLE_FOLDER));
    };
    let folder = cwd.join(target);
    let is_outside = is_outside_the_project(target);
    let found = if is_outside {
        outside::read_manifest(cwd, target)
    } else {
        read_local_manifest(cwd, target)
    };
    let unread = UnreadFolder::of(found.as_ref().err().copied());
    let (manifest_path, raw_manifest) = match found {
        Err(_) if unread.is_some() => <_>::default(),
        found => found.map_err(reject)?,
    };
    let canon_target = reached_folder(cwd, target, unread).map_err(reject)?;
    if has_nested_packages(packages, target)
        && (is_inside_node_modules(target) || !is_at_its_path(cwd, target, &canon_target))
    {
        return Err(reject(
            "its folder has its own packages inside `node_modules` or behind a symlink",
        ));
    }
    let target_manifest = match unread {
        Some(_) => locked_manifest(config, effective, &folder, target_entry).map_err(reject)?,
        None => Manifest::parse_with_path(&raw_manifest, &manifest_path)
            .map_err(|_| reject(UNREADABLE_FOLDER))?,
    };

    if !target_entry.optional {
        if !check_platform_fields(
            target_manifest.os.as_ref(),
            target_manifest.cpu.as_ref(),
            target_manifest.libc.as_ref(),
            &platform.os,
            &platform.cpu,
            host_libc,
        ) {
            return Err(IneligibleReason::IncompatiblePlatform {
                path: target.to_owned(),
                detail: format!(
                    "host (os={}, cpu={}, libc={:?}) does not satisfy package constraints (os={:?}, cpu={:?}, libc={:?})",
                    platform.os,
                    platform.cpu,
                    host_libc,
                    target_manifest.os,
                    target_manifest.cpu,
                    target_manifest.libc,
                ),
            });
        }
        if check_required_engines {
            match engine_eval.check(target_manifest.engines.as_ref()) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    return Err(IneligibleReason::IncompatibleEngine {
                        path: target.to_owned(),
                        detail,
                    });
                }
            }
        }
    } else {
        let platform_ok = check_platform_fields(
            target_manifest.os.as_ref(),
            target_manifest.cpu.as_ref(),
            target_manifest.libc.as_ref(),
            opt_os,
            opt_cpu,
            opt_libc,
        );
        let engine_ok = if platform_ok {
            matches!(
                engine_eval.check(target_manifest.engines.as_ref()),
                EngineCheck::Pass
            )
        } else {
            true
        };
        if !platform_ok || !engine_ok {
            return Err(reject("npm skips the package in its folder"));
        }
    }

    let (Some(edges), Some(specs)) = (graph.edges_in.get(target), graph.incoming_specs.get(target))
    else {
        return Err(reject(NO_FOLDER_SPEC));
    };
    let mut has_dir_edge = graph.folders_from_overrides.contains(target);
    for (&(from, _), &spec) in edges.iter().zip(specs.iter()) {
        if let Some(dir_rel) = folder_spec_path(spec) {
            let named = if is_outside {
                Some(normalize_relpath(&format!("{from}/{dir_rel}")))
            } else {
                resolve_relpath_from(from, dir_rel)
            };
            let leads_to_the_folder = named.as_deref() == Some(target)
                && folder_reached_from(cwd, from, dir_rel, unread)
                    .is_some_and(|reached| reached == canon_target);
            if !leads_to_the_folder {
                return Err(reject("a dependency asks for another folder"));
            }
            has_dir_edge = true;
        } else if !version_satisfies(target_manifest.version.as_deref(), spec) {
            return Err(reject(UNACCEPTED_VERSION));
        }
    }
    if !has_dir_edge && (unread.is_none() || target_manifest.version.is_none()) {
        return Err(reject(NO_FOLDER_SPEC));
    }

    match unread {
        Some(_) => {}
        None if is_outside => outside::check_npm_leaves_it_alone(
            &target_manifest,
            &raw_manifest,
            target_entry,
            &folder,
        )
        .map_err(reject)?,
        None => check_link_target_lock_sync(target, &target_manifest, target_entry)?,
    }
    check_saved_name(cwd, target, &target_manifest, target_entry).map_err(reject)?;
    if target_manifest.has_bundle_dependencies() || target_entry.has_bundle_dependencies() {
        return Err(IneligibleReason::BundledDependency {
            path: target.to_owned(),
            detail: "non-workspace link `bundleDependencies` is not eligible".to_owned(),
        });
    }

    if target_entry.optional && npm_runs_folder_scripts(effective, &target_manifest, &folder) {
        return Err(reject(OPTIONAL_WITH_SCRIPTS));
    }

    let pkg_name = target_manifest
        .name
        .as_deref()
        .map(str::to_owned)
        .or_else(|| target_entry.name.as_deref().map(str::to_owned))
        .or_else(|| name_from_folder(target))
        .unwrap_or_else(|| name_from_folder(loc_str).unwrap_or_default());
    let lock_bins = target_entry.normalized_bins(Some(&pkg_name));
    let manifest_bins = target_manifest
        .bin
        .as_ref()
        .map(|b| crate::lockfile::normalize_bin_field(b, Some(&pkg_name)));
    if manifest_bins.as_ref().unwrap_or(&BTreeMap::new()) != &lock_bins {
        return Err(reject(BIN_OUT_OF_SYNC));
    }

    Ok(ValidNonWsLink {
        bins: lock_bins,
        has_manifest_bin: unread.is_none() && target_manifest.bin.is_some(),
        has_no_commands_on_disk: unread.is_some(),
    })
}

pub(super) struct LinkChecks<'a> {
    pub(super) non_ws_link_outcomes: BTreeMap<&'a str, Result<ValidNonWsLink, IneligibleReason>>,
    pub(super) handled_non_ws_link_targets: BTreeSet<&'a str>,
    pub(super) omitted_link_errors: BTreeMap<&'a str, IneligibleReason>,
    pub(super) folders: LinkedFolders,
}

#[derive(Debug, Default)]
pub(in crate::eligibility) struct LinkedFolders {
    pub(in crate::eligibility) built_with_gyp: BTreeSet<String>,
    pub(in crate::eligibility) changed_entries: BTreeSet<String>,
    pub(in crate::eligibility) unlinked_workspaces: BTreeSet<String>,
}

pub(super) fn check_links<'a>(
    ctx: &PlanContext<'a>,
    engine_eval: &mut EngineEvaluator<'_>,
    opt_os: &str,
    opt_cpu: &str,
    opt_libc: Option<&str>,
) -> LinkChecks<'a> {
    let PlanContext {
        packages,
        workspace_paths,
        inert,
        omission,
        config,
        effective,
        graph,
        host_checks:
            HostChecks {
                platform,
                libc: host_libc,
                engines: check_required_engines,
                ..
            },
        cwd,
        lockfile_raw,
        ..
    } = *ctx;
    let unsupported_bundled = &ctx.bundles.unsupported_bundled;
    let mut non_ws_link_outcomes: BTreeMap<&str, Result<ValidNonWsLink, IneligibleReason>> =
        BTreeMap::new();
    let mut handled_non_ws_link_targets: BTreeSet<&str> = BTreeSet::new();
    let mut omitted_link_errors: BTreeMap<&str, IneligibleReason> = BTreeMap::new();
    let mut meta_checks: Vec<(&str, String, bool)> = Vec::new();
    let mut folders = LinkedFolders::default();
    for (loc, entry) in packages {
        let loc_str = loc.as_ref();
        if !entry.link
            || loc_str.is_empty()
            || workspace_paths.contains(loc_str)
            || inert.contains(loc_str)
            || unsupported_bundled.contains_key(loc_str)
        {
            continue;
        }
        let Some(target_raw) = entry.resolved.as_deref() else {
            continue;
        };
        if !is_outside_the_project(target_raw) && validate_link_target(target_raw, loc_str).is_err()
        {
            continue;
        }
        let target = normalize_relpath(target_raw);
        if workspace_paths.contains(target.as_str()) {
            continue;
        }
        let Some((target_key, target_entry)) = packages.get_key_value(target.as_str()) else {
            continue;
        };
        if is_project_root(&target) {
            if !omission.contains(loc_str) {
                non_ws_link_outcomes.insert(loc_str, validate_root_link(ctx, loc_str));
            }
            continue;
        }
        if omission.contains(loc_str) {
            match check_omitted_link_target_sync(loc_str, &target, target_entry, cwd) {
                Ok(()) => meta_checks.push((loc_str, target, true)),
                Err(reason) => {
                    omitted_link_errors.insert(loc_str, reason);
                }
            }
            continue;
        }
        handled_non_ws_link_targets.insert(target_key.as_ref());
        let outcome = validate_non_workspace_link(
            loc_str,
            &target,
            target_entry,
            packages,
            workspace_paths,
            inert,
            config,
            effective,
            graph,
            platform,
            host_libc,
            opt_os,
            opt_cpu,
            opt_libc,
            check_required_engines,
            engine_eval,
            cwd,
        );
        if outcome.is_ok() {
            meta_checks.push((loc_str, target.clone(), false));
        }
        non_ws_link_outcomes.insert(loc_str, outcome);
    }
    if !meta_checks.is_empty() {
        let wanted: BTreeSet<&str> = meta_checks.iter().map(|(_, t, _)| t.as_str()).collect();
        let lock_entries = lockfile_raw.and_then(|raw| raw_lockfile_entries(raw, &wanted));
        for (loc_str, target, omitted) in meta_checks {
            let lock_entry = lock_entries.as_ref().and_then(|m| m.get(target.as_str()));
            match check_link_target_lock_meta(ctx, loc_str, &target, lock_entry, omitted) {
                Ok(EntryCheck {
                    built_with_gyp,
                    changed,
                }) => {
                    if changed {
                        folders.changed_entries.insert(target.clone());
                    }
                    if built_with_gyp {
                        folders.built_with_gyp.insert(target);
                    }
                }
                Err(reason) if omitted => {
                    omitted_link_errors.insert(loc_str, reason);
                }
                Err(reason) => {
                    non_ws_link_outcomes.insert(loc_str, Err(reason));
                }
            }
        }
    }
    LinkChecks {
        non_ws_link_outcomes,
        handled_non_ws_link_targets,
        omitted_link_errors,
        folders,
    }
}

mod outside;
mod unread;
use unread::{UnreadFolder, folder_reached_from, locked_manifest, reached_folder};
mod root;
pub(super) use root::omitted_root_links;
use root::{validate_root_link, version_satisfies};

mod target_sync;
pub(super) use target_sync::*;
