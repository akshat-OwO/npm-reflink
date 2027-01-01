use super::*;
use crate::{
    ideal_tree::{DepFlags, FlagGraph, LazyFlagGraph},
    lifecycle::ScriptManifest,
    policy::EdgeName,
};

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
    pub(super) resolved_by_npm: bool,
}

pub(super) struct PlanBuilder<'a, 's, S> {
    pub(super) nodes: Vec<PlannedNode>,
    prefetch: BTreeMap<String, PrefetchSpec>,
    registry_manifests: BTreeMap<String, RegistryManifest>,
    integrity_fetches: BTreeMap<String, IntegrityFetch>,
    without_sha512: BTreeMap<String, IneligibleReason>,
    mixed_integrity: BTreeMap<String, String>,
    updates_hoisted_tree: std::cell::OnceCell<bool>,
    edge_names: BTreeMap<String, EdgeName>,
    script_manifests: BTreeMap<String, ScriptManifest>,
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

    let effective = flatten_config_in(sink, config, &cli_layer, cmd, resolved_by_npm)?;

    let lockfile_version = match lockfile.lockfile_version {
        Some(v @ (2 | 3)) => v,
        other => {
            sink.report(IneligibleReason::UnsupportedLockfileVersion { version: other })?;
            other.unwrap_or_default()
        }
    };

    let packages = packages_of(lockfile)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;
    let unflagged_lockfile = (!resolved_by_npm)
        .then(|| without_root_flags(lockfile, packages, root_lock))
        .flatten();
    let lockfile = unflagged_lockfile.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;

    let outside = check_locations(sink, packages)?;
    let opaque =
        (!outside.is_empty()).then(|| without_dependencies_of(lockfile, packages, &outside));
    let lockfile = opaque.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;

    let (followed_lockfile, workspace_paths) =
        sync_with_manifests(sink, cmd, &effective, lockfile, manifests, resolved_by_npm)?;
    let lockfile = followed_lockfile.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;

    let host_libc = platform.libc.as_deref().filter(|_| platform.os == "linux");
    let mut engine_eval = EngineEvaluator::new(config);

    let supports_dev_engines =
        manifests.root.dev_engines.is_some() && config.supports_dev_engines();
    let warns_dev_engines = match &manifests.root.dev_engines {
        Some(dev_engines) if supports_dev_engines => {
            check_dev_engines_in(sink, dev_engines, platform, host_libc, &mut engine_eval)?
        }
        _ => false,
    };

    let forwards_overrides = manifests.root.overrides.is_some() && !workspace_paths.is_empty();
    let verified = crate::overrides::verify_root_overrides(
        packages,
        &lockfile.package_order,
        &manifests.root,
        &workspace_paths,
        effective.legacy_peer_deps,
        config.override_runtime(forwards_overrides),
        resolved_by_npm,
    );
    let mut overrides = match verified {
        Err(reason) if resolved_by_npm && reason.leaves_overrides_to_npm() => None,
        verified => sink.check(verified.map(Some), || None)?,
    };
    let sources = overrides
        .as_mut()
        .map(|verified| std::mem::take(&mut verified.sources))
        .unwrap_or_default();

    let root_differs = || {
        root_differs_from_lockfile(
            root_lock,
            manifests,
            &workspace_paths,
            effective.legacy_peer_deps,
            followed_lockfile.is_some(),
        )
    };
    let recalculation = FlagRecalculation::new(cmd, config, &root_differs, &workspace_paths, known);

    let all_packages = packages;
    let PrunedView {
        lockfile: pruned_lockfile,
        mut pruned_set,
        orphaned_extraneous,
        unread_copies,
    } = prune_lockfile(
        sink,
        config,
        &effective,
        lockfile,
        &workspace_paths,
        &recalculation,
        resolved_by_npm,
        cwd.filter(|_| cmd == InstallCommand::Install),
        lockfile_raw,
        lookup,
    )?;
    let lockfile = pruned_lockfile.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;
    check_unlinked_folders(sink, packages)?;

    let graph = build_lockfile_graph(packages, &workspace_paths, effective.legacy_peer_deps)
        .with_overridden_sources(packages, &sources, effective.allow_directory);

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
        unneeded,
        mut recomputed_flags,
        calculated,
    } = lockfile_view(
        sink,
        cmd,
        config,
        &effective,
        packages,
        &workspace_paths,
        &graph,
        &flag_graph,
        &UnprunedFlags::new(all_packages, &pruned_set, &edge_names),
        &recalculation,
        overrides,
        resolved_by_npm,
        known,
    )?;
    let kept_lockfile =
        (!unneeded.is_empty()).then(|| without_entries(lockfile, packages, &unneeded));
    let lockfile = kept_lockfile.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;
    let recorded_packages = packages;
    let flagged_lockfile = (!recomputed_flags.is_empty())
        .then(|| with_dep_flags(lockfile, packages, &recomputed_flags));
    let lockfile = flagged_lockfile.as_ref().unwrap_or(lockfile);
    let packages = packages_of(lockfile)?;
    let root_lock = packages.get("").ok_or(IneligibleReason::MissingRootEntry)?;

    let kept_graph = (!unneeded.is_empty()).then(|| {
        build_lockfile_graph(
            recorded_packages,
            &workspace_paths,
            effective.legacy_peer_deps,
        )
        .with_overridden_sources(recorded_packages, &sources, effective.allow_directory)
    });
    let built_kept_flag_graph = std::cell::OnceCell::new();
    let kept_flag_graph = || {
        built_kept_flag_graph.get_or_init(|| {
            FlagGraph::new(
                recorded_packages,
                kept_graph
                    .as_ref()
                    .map_or(&[][..], |graph| &graph.raw_edges),
                &workspace_paths,
                &names_in_order,
            )
        })
    };
    let kept_or_whole_flag_graph: &LazyFlagGraph<'_, '_> = if unneeded.is_empty() {
        &flag_graph
    } else {
        &kept_flag_graph
    };
    let graph = kept_graph.as_ref().unwrap_or(&graph);
    pruned_set.extend(&unneeded);

    let opt_os = effective.os.as_deref().unwrap_or(&platform.os);
    let opt_cpu = effective.cpu.as_deref().unwrap_or(&platform.cpu);
    let opt_libc = match effective.libc.as_deref() {
        Some(l) => Some(l),
        None if opt_os == "linux" => platform.libc.as_deref(),
        None => None,
    };

    let optional_sets = OptionalSets::new(graph, &workspace_paths, config);
    let omitted_root_links = sink.check(
        omitted_root_links(
            &effective,
            &recalculation,
            &manifests.root,
            cwd,
            packages,
            kept_or_whole_flag_graph,
        ),
        BTreeSet::new,
    )?;
    let omission = Omission::new(
        packages,
        &workspace_paths,
        &effective.omit,
        &omitted_root_links,
        config,
    );
    let make_skip_inputs = |omission| SkipInputs {
        packages,
        workspace_paths: &workspace_paths,
        optional_sets: &optional_sets,
        omission,
        host: (opt_os, opt_cpu, opt_libc),
        known: known.skips,
        effective: &effective,
        kept_tree: cwd.filter(|_| cmd == InstallCommand::Install),
        writer: LockfileWriter::new(cmd, &effective, resolved_by_npm, all_packages),
    };
    let skip_inputs = make_skip_inputs(&omission);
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

    let deprecations = deprecations_in(packages, &manifests.root);
    let mut built = build_plan_stage(
        sink,
        cmd,
        &skip_inputs,
        config,
        host_checks,
        root_lock,
        manifests,
        graph,
        &inert,
        &mut unpack_skips,
        cwd,
        lockfile_raw,
        all_packages,
        &pruned_set,
        &orphaned_extraneous,
        resolved_by_npm,
        &mut engine_eval,
        lookup,
    )?;
    let skipped_bundles = &unpack_skips.skipped_after_unpacking;
    let loads_bundles = effective.install_strategy != InstallStrategy::Linked
        && (!skipped_bundles.is_empty() || built.has_bundlers);
    let bundled = loads_bundles.then_some((&built.nodes[..], skipped_bundles, resolved_by_npm));
    let forgets = forgets_in_tree(cmd, config, &skip_inputs, &inert, &built.omitted, bundled);
    let loaded = LoadedBundles::new(
        kept_or_whole_flag_graph,
        bundled,
        calculated,
        &recalculation,
        forgets,
    )
    .with_order(known, &lockfile.package_order, key_orders);
    if unflagged_lockfile.is_some() {
        recomputed_flags
            .entry(String::new())
            .or_insert(DepFlags::NONE);
    }
    let mut recomputed = RecomputedFields::new(recorded_packages, recomputed_flags, loaded, config)
        .without(&unneeded);
    let post_omission = (resolved_by_npm && effective.install_strategy != InstallStrategy::Linked)
        .then(|| {
            omission.after_bundles(
                packages,
                &workspace_paths,
                &effective.omit,
                config,
                &recomputed.flags,
            )
        })
        .flatten();
    let omission = if let Some(post_omission) = post_omission {
        let post_skip_inputs = make_skip_inputs(&post_omission);
        built = build_plan_stage(
            sink,
            cmd,
            &post_skip_inputs,
            config,
            host_checks,
            root_lock,
            manifests,
            graph,
            &inert,
            &mut unpack_skips,
            cwd,
            lockfile_raw,
            all_packages,
            &pruned_set,
            &orphaned_extraneous,
            resolved_by_npm,
            &mut engine_eval,
            lookup,
        )?;
        post_omission
    } else {
        omission
    };
    if let Some(kept) = kept_graph.as_ref().filter(|_| lockfile_version == 2) {
        recomputed.undepended = undepended_packages(packages, kept);
    }
    unpack_skips.read_bundlers_of(unread_copies);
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
            funding: built.funding,
            funding_with_listed_skips: built.funding_with_listed_skips,
            supports_dev_engines,
            warns_dev_engines,
            bin_dir_step: built.bin_dir_step,
            nodes: built.nodes,
            prefetch: built.prefetch,
            registry_manifests: built.registry_manifests,
            integrity_fetches: built.integrity_fetches,
            without_sha512: built.without_sha512,
            mixed_integrity: built.mixed_integrity,
            edge_names: built.edge_names,
            script_manifests: built.script_manifests,
            omitted: built.omitted,
            omission: &omission,
            skipped_parent_dirs: built.skipped_parent_dirs,
            skipped_bundlers: built.skipped_bundlers,
            left_out_in_tree: built.left_out_in_tree,
            link_target_bins: built.link_target_bins,
            workspace_link_bins: built.workspace_link_bins,
            linked_folders: built.linked_folders,
        },
        effective,
        built.bins,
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
pub(crate) use unpacking::{
    UnpackSkips, counted_as_bundled, mark_bundles_as_planned, marks_changed_by_left_out,
};

mod shipped_copies;
use shipped_copies::*;

mod lockfile_view;
pub(super) use lockfile_view::*;

mod entry;
use entry::*;

mod stage;
use stage::*;

mod dependent_names;
mod tarball;
mod without_sha512;

mod local_tarball;
pub(crate) use local_tarball::local_tarball_path;

mod bins;
use bins::*;

mod assemble;
use assemble::*;
