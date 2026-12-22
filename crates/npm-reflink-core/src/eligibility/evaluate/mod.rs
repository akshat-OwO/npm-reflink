use super::*;
use crate::fast_path::Deprecation;

pub(super) type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;
pub(super) struct PlanContext<'a> {
    pub(super) cmd: InstallCommand,
    pub(super) effective: &'a EffectiveConfig,
    pub(super) config: &'a NpmConfig,
    pub(super) platform: &'a Platform,
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) graph: &'a LockfileGraph<'a>,
    pub(super) host_libc: Option<&'a str>,
    pub(super) check_required_engines: bool,
    pub(super) skips_omitted_engines: bool,
    pub(super) bundles: BundleIndex<'a>,
    pub(super) inert: &'a BTreeSet<&'a str>,
    pub(super) manifests: &'a ProjectManifests<'a>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) lockfile_raw: Option<&'a str>,
}

pub(super) struct PlanBuilder<'a, 's, S> {
    pub(super) nodes: Vec<PlannedNode>,
    prefetch: BTreeMap<String, PrefetchSpec>,
    registry_manifests: BTreeMap<String, RegistryManifest>,
    integrity_fetches: BTreeMap<String, IntegrityFetch>,
    omitted: BTreeSet<String>,
    link_target_bins: BTreeSet<String>,
    workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    registry_urls: RegistryUrls<'a>,
    pub(super) sink: &'s mut S,
    lookup: &'s mut dyn IntegrityLookup,
    bin_dir_step: std::cell::OnceCell<Option<BinDirStep>>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "the parsed project inputs plus the reason sink and the integrity lookup"
)]
pub(super) fn evaluate_inner<S: ReasonSink>(
    command: &str,
    cli: &mut CliArgv<'_>,
    config: &NpmConfig,
    platform: &Platform,
    lockfile: &Lockfile<'_>,
    lockfile_raw: Option<&str>,
    key_orders: Option<&BTreeMap<String, crate::linked::ManifestKeyOrder>>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
    sink: &mut S,
    lookup: &mut dyn IntegrityLookup,
    resolved_by_npm: bool,
) -> Result<Plan, IneligibleReason> {
    let cmd = match InstallCommand::parse(command) {
        Some(cmd) => cmd,
        None => {
            sink.report(IneligibleReason::UnsupportedCommand {
                command: command.to_owned(),
            })?;
            InstallCommand::Ci
        }
    };

    let cli_layer = parse_cli_flags_in(
        sink,
        cli,
        config.defines_script_policy_keys(),
        config.npm_major,
    )?;

    let effective = flatten_config_in(sink, config, &cli_layer, cmd)?;

    let lockfile_version = match lockfile.lockfile_version {
        Some(v @ (2 | 3)) => v,
        other => {
            sink.report(IneligibleReason::UnsupportedLockfileVersion { version: other })?;
            other.unwrap_or_default()
        }
    };

    let packages = lockfile
        .packages
        .as_ref()
        .ok_or(IneligibleReason::MissingPackagesMap)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;

    for (loc, entry) in packages {
        if !loc.is_empty()
            && let Err(reason) = validate_contained_relpath(loc.as_ref(), loc.as_ref())
        {
            sink.report(reason)?;
        }
        if entry.link {
            match entry.resolved.as_deref() {
                Some(target) => {
                    if let Err(reason) = validate_contained_relpath(target, loc.as_ref()) {
                        sink.report(reason)?;
                    }
                }
                None => sink.report(IneligibleReason::MissingLinkTarget {
                    path: loc.to_string(),
                    target: String::new(),
                })?,
            }
        }
    }

    let workspace_paths = sink.check(
        check_manifests_in_sync(packages, root_lock, manifests),
        || fallback_workspace_paths(packages, root_lock, manifests),
    )?;

    let host_libc = if platform.os == "linux" {
        platform.libc.as_deref()
    } else {
        None
    };

    let mut engine_eval = EngineEvaluator::new(config);

    let supports_dev_engines =
        manifests.root.dev_engines.is_some() && config.supports_dev_engines();
    if let Some(dev_engines) = &manifests.root.dev_engines
        && supports_dev_engines
    {
        check_dev_engines_in(sink, dev_engines, platform, host_libc, &mut engine_eval)?;
    }

    let workspace_mode = if manifests.root.overrides.is_some() && !workspace_paths.is_empty() {
        config.workspace_override_mode()
    } else {
        crate::overrides::WorkspaceOverrideMode::Conservative
    };
    let overrides = sink.check(
        crate::overrides::verify_root_overrides(
            packages,
            &lockfile.package_order,
            &manifests.root,
            &workspace_paths,
            effective.legacy_peer_deps,
            crate::overrides::OverrideRuntime {
                conflict_mode: config.override_conflict_mode,
                matches_raw_spec: config.override_matches_raw_spec,
                workspace_mode,
            },
            resolved_by_npm,
        ),
        crate::overrides::VerifiedOverrides::default,
    )?;

    let all_packages = packages;
    let PrunedView {
        lockfile: pruned_lockfile,
        pruned_set,
        left_out,
        orphaned_extraneous,
    } = prune_lockfile(
        sink,
        cmd,
        config,
        &effective,
        lockfile,
        packages,
        &workspace_paths,
    )?;
    let (lockfile, packages, root_lock) = match pruned_lockfile.as_ref() {
        None => (lockfile, packages, root_lock),
        Some(pruned) => {
            let pruned_packages = pruned
                .packages
                .as_ref()
                .ok_or(IneligibleReason::MissingPackagesMap)?;
            let pruned_root = pruned_packages
                .get("")
                .ok_or(IneligibleReason::MissingRootEntry)?;
            (pruned, pruned_packages, pruned_root)
        }
    };

    if effective.legacy_peer_deps {
        verify_legacy_peer_deps_flags(sink, packages, &workspace_paths)?;
    }

    let graph = build_lockfile_graph(packages, &workspace_paths, effective.legacy_peer_deps);

    let FlaggedView {
        lockfile: flagged_lockfile,
        recomputed_flags,
    } = lockfile_view(
        sink,
        cmd,
        config,
        &effective,
        lockfile,
        packages,
        &workspace_paths,
        &graph,
        &left_out,
        overrides,
        resolved_by_npm,
    )?;
    let (lockfile, packages, root_lock) = match flagged_lockfile.as_ref() {
        None => (lockfile, packages, root_lock),
        Some(flagged) => {
            let flagged_packages = flagged
                .packages
                .as_ref()
                .ok_or(IneligibleReason::MissingPackagesMap)?;
            let flagged_root = flagged_packages
                .get("")
                .ok_or(IneligibleReason::MissingRootEntry)?;
            (flagged, flagged_packages, flagged_root)
        }
    };

    let opt_os = effective.os.as_deref().unwrap_or(&platform.os);
    let opt_cpu = effective.cpu.as_deref().unwrap_or(&platform.cpu);
    let opt_libc = match effective.libc.as_deref() {
        Some(l) => Some(l),
        None if opt_os == "linux" => platform.libc.as_deref(),
        None => None,
    };

    let mut inert: BTreeSet<&str> = BTreeSet::new();
    for (loc, entry) in packages {
        if loc.is_empty() || entry.link || workspace_paths.contains(loc.as_ref()) {
            continue;
        }
        if entry.optional && !inert.contains(loc.as_ref()) {
            let platform_ok = check_platform_entry(entry, opt_os, opt_cpu, opt_libc);
            let engine_ok = if platform_ok {
                match engine_eval.check(entry.engines.as_ref()) {
                    EngineCheck::Pass => true,
                    EngineCheck::Mismatch(_) => false,
                    EngineCheck::Indeterminate(detail) => {
                        sink.report(IneligibleReason::IncompatibleEngine {
                            path: loc.to_string(),
                            detail,
                        })?;
                        true
                    }
                }
            } else {
                true
            };
            if !platform_ok || !engine_ok {
                let set = compute_optional_set(loc.as_ref(), &graph, &inert, &workspace_paths);
                inert.extend(set);
            }
        }
    }

    let check_required_engines = effective.engine_strict || effective.engine_strict_configured;
    let skips_omitted_engines = if check_required_engines && !effective.omit.is_empty() {
        config.skips_omitted_engine_checks()
    } else {
        true
    };
    if check_required_engines {
        if !(supports_dev_engines && manifests.root.dev_engines.is_some()) {
            match engine_eval.check(manifests.root.engines.as_ref()) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: String::new(),
                        detail,
                    })?;
                }
            }
        }
        for ws_rel in &workspace_paths {
            let ws_engines = manifests
                .workspaces
                .get(ws_rel)
                .map(|m| m.engines.as_ref())
                .unwrap_or_else(|| {
                    packages
                        .get(ws_rel.as_str())
                        .and_then(|e| e.engines.as_ref())
                });
            match engine_eval.check(ws_engines) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    sink.report(IneligibleReason::IncompatibleEngine {
                        path: ws_rel.clone(),
                        detail,
                    })?;
                }
            }
        }
    }

    let bundles = index_bundles(
        sink,
        packages,
        root_lock,
        manifests,
        &workspace_paths,
        &inert,
        &effective,
    )?;
    let context = PlanContext {
        cmd,
        effective: &effective,
        config,
        platform,
        packages,
        workspace_paths: &workspace_paths,
        graph: &graph,
        host_libc,
        check_required_engines,
        skips_omitted_engines,
        bundles,
        inert: &inert,
        manifests,
        cwd,
        lockfile_raw,
    };
    let mut builder = PlanBuilder {
        nodes: Vec::with_capacity(packages.len()),
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        omitted: BTreeSet::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        registry_urls: RegistryUrls::new(&effective),
        sink,
        lookup,
        bin_dir_step: std::cell::OnceCell::new(),
    };
    let deprecations: BTreeMap<String, Deprecation> = packages
        .iter()
        .filter_map(|(loc, entry)| {
            let message = entry.deprecated.as_deref().filter(|m| !m.is_empty())?;
            let id = match &entry.version {
                Some(version) => {
                    let name = entry.name.as_deref();
                    let name = name.unwrap_or_else(|| location_folder_name(loc));
                    format!("{name}@{version}")
                }
                None => "undefined".to_owned(),
            };
            let message = message.to_owned();
            Some((loc.as_ref().to_owned(), Deprecation { id, message }))
        })
        .collect();

    let links = check_links(&context, &mut engine_eval, opt_os, opt_cpu, opt_libc);
    builder.plan_entries(&context, links, &mut engine_eval)?;
    let PlanBuilder {
        nodes,
        prefetch,
        registry_manifests,
        mut integrity_fetches,
        omitted,
        link_target_bins,
        workspace_link_bins,
        sink,
        bin_dir_step,
        ..
    } = builder;
    let funding = if effective.fund && effective.loglevel != "silent" && !resolved_by_npm {
        let omit_counts = effective.install_strategy == InstallStrategy::Linked;
        FundingTree {
            packages,
            workspace_paths: &workspace_paths,
            manifests,
            raw_edges: &graph.raw_edges,
            legacy_peer_deps: effective.legacy_peer_deps,
        }
        .count(|location| inert.contains(location) || (!omit_counts && omitted.contains(location)))
    } else {
        FundingCount::default()
    };
    if !integrity_fetches.is_empty()
        && nodes
            .iter()
            .any(|node| matches!(node.kind, PlannedNodeKind::Git { .. }))
    {
        for fetch in std::mem::take(&mut integrity_fetches).into_values() {
            sink.report(fetch.reason)?;
        }
    }

    let mut by_depth: Vec<(usize, PlannedNode)> = nodes
        .into_iter()
        .map(|node| (node_modules_depth(&node.path), node))
        .collect();
    by_depth.sort_by(|(a_depth, a), (b_depth, b)| {
        a_depth.cmp(b_depth).then_with(|| a.path.cmp(&b.path))
    });
    let nodes: Vec<PlannedNode> = by_depth.into_iter().map(|(_, node)| node).collect();

    let bins = classify_bins(
        sink,
        &context,
        &nodes,
        all_packages,
        &pruned_set,
        &orphaned_extraneous,
    )?;
    let audit_requested = effective.audit_requested;
    let plan = assemble(
        sink,
        Assembly {
            cmd,
            config,
            platform,
            lockfile,
            lockfile_version,
            lockfile_raw,
            key_orders,
            manifests,
            cwd,
            packages,
            workspace_paths: &workspace_paths,
            all_packages,
            pruned_set,
            orphaned_extraneous,
            recomputed_flags,
            inert,
            deprecations,
            funding,
            supports_dev_engines,
            bin_dir_step,
            nodes,
            prefetch,
            registry_manifests,
            integrity_fetches,
            omitted,
            link_target_bins,
            workspace_link_bins,
        },
        effective,
        bins,
        &mut engine_eval,
    )?;
    if audit_requested && !resolved_by_npm {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "audit".to_owned(),
            value: "true".to_owned(),
            detail: "npm has to install to run the audit this setting asks for".to_owned(),
            path: None,
        })?;
    }
    Ok(plan)
}

mod bundles;
use bundles::*;

mod lockfile_view;
use lockfile_view::*;

mod entry;

mod tarball;

mod bins;
use bins::*;

mod assemble;
use assemble::*;
