use super::*;
use crate::ideal_tree::FlagGraph;

pub(super) type Packages<'a> = BTreeMap<Cow<'a, str>, LockfilePackage<'a>>;
pub(super) struct PlanContext<'a> {
    pub(super) cmd: InstallCommand,
    pub(super) effective: &'a EffectiveConfig,
    pub(super) config: &'a NpmConfig,
    pub(super) host_checks: HostChecks<'a>,
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) graph: &'a LockfileGraph<'a>,
    pub(super) optional_sets: &'a OptionalSets<'a>,
    pub(super) bundles: BundleIndex<'a>,
    pub(super) inert: &'a BTreeSet<&'a str>,
    pub(super) missing_from_bundles: &'a BTreeSet<String>,
    pub(super) shadowed: &'a BTreeSet<String>,
    pub(super) unread_bundlers: &'a BTreeSet<String>,
    pub(super) omission: &'a Omission<'a>,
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
    skips_omitted_checks: std::cell::OnceCell<bool>,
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
    known: KnownPackages<'_>,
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
        )
        .map(Some),
        || None,
    )?;

    let root_differs = || {
        root_differs_from_lockfile(
            root_lock,
            manifests,
            &workspace_paths,
            effective.legacy_peer_deps,
        )
    };
    let recalculation = FlagRecalculation::new(cmd, config, &root_differs, &workspace_paths, known);

    let all_packages = packages;
    let PrunedView {
        lockfile: pruned_lockfile,
        mut pruned_set,
        left_out,
        orphaned_extraneous,
    } = prune_lockfile(
        sink,
        config,
        &effective,
        lockfile,
        packages,
        &workspace_paths,
        &recalculation,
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

    let edge_names = EdgeNames {
        cwd,
        manifests,
        workspace_paths: &workspace_paths,
        legacy_peer_deps: effective.legacy_peer_deps,
        key_orders,
    };
    let names_in_order = |loc, entry| edge_names.of(loc, entry);
    let built_flag_graph = std::cell::OnceCell::new();
    let flag_graph = || {
        built_flag_graph.get_or_init(|| {
            FlagGraph::new(
                packages,
                &graph.raw_edges,
                &workspace_paths,
                &names_in_order,
            )
        })
    };
    let FlaggedView {
        lockfile: flagged_lockfile,
        optional_peers,
        recomputed_flags,
        calculated,
    } = lockfile_view(
        sink,
        cmd,
        config,
        &effective,
        lockfile,
        packages,
        &workspace_paths,
        &graph,
        &flag_graph,
        &UnprunedFlags::new(all_packages, &pruned_set, &edge_names),
        &recalculation,
        &left_out,
        overrides,
        resolved_by_npm,
        known,
    )?;
    let recorded_packages = packages;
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

    let kept_graph = (!optional_peers.is_empty())
        .then(|| build_lockfile_graph(packages, &workspace_paths, effective.legacy_peer_deps));
    let graph = kept_graph.as_ref().unwrap_or(&graph);
    pruned_set.extend(&optional_peers);

    let opt_os = effective.os.as_deref().unwrap_or(&platform.os);
    let opt_cpu = effective.cpu.as_deref().unwrap_or(&platform.cpu);
    let opt_libc = match effective.libc.as_deref() {
        Some(l) => Some(l),
        None if opt_os == "linux" => platform.libc.as_deref(),
        None => None,
    };

    let optional_sets = OptionalSets::new(graph, &workspace_paths, config);
    let omission = Omission::new(packages, &workspace_paths, &effective.omit, config);
    let skip_inputs = SkipInputs {
        packages,
        workspace_paths: &workspace_paths,
        optional_sets: &optional_sets,
        omission: &omission,
        host: (opt_os, opt_cpu, opt_libc),
        known: known.skips,
        effective: &effective,
        kept_tree: cwd.filter(|_| cmd == InstallCommand::Install),
        writer: LockfileWriter::new(cmd, &effective, resolved_by_npm, all_packages),
    };
    let (inert, mut unpack_skips) = skipped_packages(sink, &skip_inputs, &mut engine_eval, lookup)?;

    let host_checks = HostChecks {
        platform,
        libc: host_libc,
        engines: effective.engine_strict || effective.engine_strict_configured,
        unpacked: known.unpacked,
    };
    host_checks.report_rejected_projects(
        sink,
        packages,
        manifests,
        &workspace_paths,
        supports_dev_engines,
        &mut engine_eval,
    )?;

    let bundles = index_bundles(sink, &skip_inputs, root_lock, manifests, &inert)?;
    let context = PlanContext {
        cmd,
        effective: &effective,
        config,
        host_checks,
        packages,
        workspace_paths: &workspace_paths,
        graph,
        optional_sets: &optional_sets,
        bundles,
        inert: &inert,
        missing_from_bundles: &unpack_skips.missing_from_bundles,
        shadowed: &unpack_skips.shadowed,
        unread_bundlers: &unpack_skips.unread_bundlers,
        omission: &omission,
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
        skips_omitted_checks: std::cell::OnceCell::new(),
    };
    let deprecations = deprecations_in(packages);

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
    let (read_for_lockfile, nodes) =
        set_aside_skipped(nodes, &unpack_skips.unread_bundlers, &inert);
    unpack_skips.read_for_lockfile = read_for_lockfile;
    let unpacks_first = std::cell::OnceCell::new();
    let unpacks_before_omitting =
        || *unpacks_first.get_or_init(|| config.unpacks_before_omitting());
    let mut skipped_parent_dirs = skipped_parent_dirs(
        &skip_inputs,
        &unpacks_before_omitting,
        &inert,
        &omitted,
        &nodes,
    );
    skipped_parent_dirs.extend(unpack_skips.missing_from_bundles.iter().cloned());
    let skipped_bundlers = skipped_bundlers(&skip_inputs, &inert);
    let left_out_in_tree = if cmd == InstallCommand::Install {
        left_out_in_tree(&skip_inputs, &unpacks_before_omitting, &inert, &omitted)
    } else {
        BTreeMap::new()
    };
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

    let nodes = by_depth(nodes);

    let bins = classify_bins(
        sink,
        &context,
        &nodes,
        all_packages,
        &pruned_set,
        &orphaned_extraneous,
    )?;
    let skipped_bundles = &unpack_skips.skipped_after_unpacking;
    let loads_bundles = effective.install_strategy != InstallStrategy::Linked
        && (!skipped_bundles.is_empty() || context.bundles.has_bundlers(packages));
    let bundled = loads_bundles.then_some((&nodes[..], skipped_bundles, resolved_by_npm));
    let forgets = forgets_in_tree(cmd, config, &skip_inputs, &inert, &omitted, bundled);
    let loaded = LoadedBundles::new(&flag_graph, bundled, calculated, &recalculation, forgets)
        .with_order(known.unpacked, known.bundle_order, &lockfile.package_order);
    let mut recomputed = RecomputedFields::new(recorded_packages, recomputed_flags, loaded, config)
        .without(&optional_peers);
    if let Some(kept) = kept_graph.as_ref().filter(|_| lockfile_version == 2) {
        recomputed.undepended = undepended_packages(packages, kept);
    }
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
            recomputed,
            resolved_by_npm,
            inert,
            unpack_skips,
            deprecations,
            funding,
            supports_dev_engines,
            bin_dir_step,
            nodes,
            prefetch,
            registry_manifests,
            integrity_fetches,
            omitted,
            omission: &omission,
            skipped_parent_dirs,
            skipped_bundlers,
            left_out_in_tree,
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

mod rejected;
pub(super) use rejected::HostChecks;

mod skipped;
use skipped::*;
pub(super) use skipped::{ForgottenByHiddenLockfile, packages_inside};
pub(crate) use skipped::{KnownPackages, KnownSkips};

mod unpacking;
pub use unpacking::SkippedBundler;
use unpacking::*;
pub(crate) use unpacking::{UnpackSkips, counted_as_bundled};

mod lockfile_view;
use lockfile_view::*;

mod entry;
use entry::*;

mod tarball;

mod bins;
use bins::*;

mod assemble;
use assemble::*;
