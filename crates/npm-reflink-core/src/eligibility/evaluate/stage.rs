use super::*;

pub(in crate::eligibility) struct PlanContext<'a> {
    pub(in crate::eligibility) cmd: InstallCommand,
    pub(in crate::eligibility) effective: &'a EffectiveConfig,
    pub(in crate::eligibility) config: &'a NpmConfig,
    pub(in crate::eligibility) host_checks: HostChecks<'a>,
    pub(in crate::eligibility) packages: &'a Packages<'a>,
    pub(in crate::eligibility) workspace_paths: &'a BTreeSet<String>,
    pub(in crate::eligibility) graph: &'a LockfileGraph<'a>,
    pub(in crate::eligibility) optional_sets: &'a OptionalSets<'a>,
    pub(in crate::eligibility) bundles: BundleIndex<'a>,
    pub(in crate::eligibility) inert: &'a BTreeSet<&'a str>,
    pub(in crate::eligibility) missing_from_bundles: &'a BTreeSet<String>,
    pub(in crate::eligibility) shadowed: &'a BTreeSet<String>,
    pub(in crate::eligibility) unread_bundlers: &'a BTreeSet<String>,
    pub(in crate::eligibility) omission: &'a Omission<'a>,
    pub(in crate::eligibility) manifests: &'a ProjectManifests<'a>,
    pub(in crate::eligibility) cwd: Option<&'a Path>,
    pub(in crate::eligibility) lockfile_raw: Option<&'a str>,
    pub(in crate::eligibility) resolved_by_npm: bool,
    pub(in crate::eligibility) shrinkwraps: &'a Shrinkwraps<'a>,
}

pub(in crate::eligibility) struct PlanBuilder<'a, 's, S> {
    pub(in crate::eligibility) nodes: Vec<PlannedNode>,
    pub(in crate::eligibility) prefetch: BTreeMap<String, PrefetchSpec>,
    pub(in crate::eligibility) registry_manifests: BTreeMap<String, RegistryManifest>,
    pub(in crate::eligibility) integrity_fetches: BTreeMap<String, IntegrityFetch>,
    pub(in crate::eligibility) without_sha512: BTreeMap<String, IneligibleReason>,
    pub(in crate::eligibility) mixed_integrity: BTreeMap<String, String>,
    pub(in crate::eligibility) updates_hoisted_tree: std::cell::OnceCell<bool>,
    pub(in crate::eligibility) edge_names: BTreeMap<String, EdgeName>,
    pub(in crate::eligibility) script_manifests: BTreeMap<String, ScriptManifest>,
    pub(in crate::eligibility) omitted: BTreeSet<String>,
    pub(in crate::eligibility) link_target_bins: BTreeSet<String>,
    pub(in crate::eligibility) workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    pub(in crate::eligibility) registry_urls: RegistryUrls<'a>,
    pub(in crate::eligibility) sink: &'s mut S,
    pub(in crate::eligibility) lookup: &'s mut dyn IntegrityLookup,
    pub(in crate::eligibility) bin_dir_step: std::cell::OnceCell<Option<BinDirStep>>,
    pub(in crate::eligibility) skips_omitted_checks: std::cell::OnceCell<bool>,
}

pub(super) struct BuiltPlanStage {
    pub(super) nodes: Vec<PlannedNode>,
    pub(super) prefetch: BTreeMap<String, PrefetchSpec>,
    pub(super) registry_manifests: BTreeMap<String, RegistryManifest>,
    pub(super) integrity_fetches: BTreeMap<String, IntegrityFetch>,
    pub(super) without_sha512: BTreeMap<String, IneligibleReason>,
    pub(super) mixed_integrity: BTreeMap<String, String>,
    pub(super) edge_names: BTreeMap<String, EdgeName>,
    pub(super) script_manifests: BTreeMap<String, ScriptManifest>,
    pub(super) omitted: BTreeSet<String>,
    pub(super) omitted_links: OmittedLinks,
    pub(super) link_target_bins: BTreeSet<String>,
    pub(super) workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    pub(super) bin_dir_step: std::cell::OnceCell<Option<BinDirStep>>,
    pub(super) skipped_parent_dirs: BTreeSet<String>,
    pub(super) skipped_bundlers: BTreeSet<String>,
    pub(super) left_out_in_tree: BTreeMap<String, LeftOutPackage>,
    pub(super) funding: FundingCount,
    pub(super) funding_with_listed_skips: Option<FundingCount>,
    pub(super) bins: BinEdits,
    pub(super) has_bundlers: bool,
    pub(super) linked_folders: LinkedFolders,
}

#[allow(
    clippy::too_many_arguments,
    reason = "re-runs entry planning after post-bundle omission flips"
)]
pub(super) fn build_plan_stage<'a>(
    sink: &mut impl ReasonSink,
    cmd: InstallCommand,
    skip_inputs: &SkipInputs<'_, 'a>,
    config: &NpmConfig,
    host_checks: HostChecks<'_>,
    root_lock: &'a LockfilePackage<'a>,
    manifests: &ProjectManifests<'a>,
    graph: &LockfileGraph<'a>,
    inert: &BTreeSet<&'a str>,
    unpack_skips: &mut UnpackSkips,
    cwd: Option<&Path>,
    lockfile_raw: Option<&str>,
    all_packages: &'a Packages<'a>,
    pruned_set: &BTreeSet<&'a str>,
    orphaned_extraneous: &[String],
    resolved_by_npm: bool,
    engine_eval: &mut EngineEvaluator<'_>,
    lookup: &mut dyn IntegrityLookup,
) -> Result<BuiltPlanStage, IneligibleReason> {
    let packages = skip_inputs.packages;
    let workspace_paths = skip_inputs.workspace_paths;
    let effective = skip_inputs.effective;
    let bundles = index_bundles(sink, skip_inputs, root_lock, manifests, inert)?;
    let has_bundlers = bundles.has_bundlers(packages);
    let context = PlanContext {
        cmd,
        effective,
        config,
        host_checks,
        packages,
        workspace_paths,
        graph,
        optional_sets: skip_inputs.optional_sets,
        bundles,
        inert,
        missing_from_bundles: &unpack_skips.missing_from_bundles,
        shadowed: &unpack_skips.shadowed,
        unread_bundlers: &unpack_skips.unread_bundlers,
        omission: skip_inputs.omission,
        manifests,
        cwd,
        lockfile_raw,
        resolved_by_npm,
        shrinkwraps: skip_inputs.shrinkwraps,
    };
    let mut builder = PlanBuilder {
        nodes: Vec::with_capacity(packages.len()),
        prefetch: BTreeMap::new(),
        registry_manifests: BTreeMap::new(),
        integrity_fetches: BTreeMap::new(),
        without_sha512: BTreeMap::new(),
        mixed_integrity: BTreeMap::new(),
        updates_hoisted_tree: std::cell::OnceCell::new(),
        edge_names: BTreeMap::new(),
        script_manifests: BTreeMap::new(),
        omitted: BTreeSet::new(),
        link_target_bins: BTreeSet::new(),
        workspace_link_bins: BTreeMap::new(),
        registry_urls: RegistryUrls::new(effective),
        sink,
        lookup,
        bin_dir_step: std::cell::OnceCell::new(),
        skips_omitted_checks: std::cell::OnceCell::new(),
    };
    let (opt_os, opt_cpu, opt_libc) = skip_inputs.host;
    let mut links = check_links(&context, engine_eval, opt_os, opt_cpu, opt_libc);
    let mut linked_folders = std::mem::take(&mut links.folders);
    linked_folders.unlinked_workspaces = workspaces_without_a_link(&context);
    builder.plan_entries(&context, links, engine_eval)?;
    let PlanBuilder {
        nodes,
        prefetch,
        registry_manifests,
        mut integrity_fetches,
        without_sha512,
        mixed_integrity,
        edge_names,
        script_manifests,
        omitted,
        link_target_bins,
        workspace_link_bins,
        sink,
        bin_dir_step,
        ..
    } = builder;
    let (read_for_lockfile, nodes) = set_aside_skipped(nodes, &unpack_skips.unread_bundlers, inert);
    unpack_skips.read_for_lockfile = read_for_lockfile;
    let unpacks_first = std::cell::OnceCell::new();
    let unpacks_before_omitting =
        || *unpacks_first.get_or_init(|| config.unpacks_before_omitting());
    let omitted_links = if omitted.is_empty() {
        OmittedLinks::default()
    } else if unpacks_before_omitting() {
        OmittedLinks {
            nodes: omitted_links_to_rebuild(&omitted, skip_inputs.omission, inert, packages),
            unless_installed: false,
        }
    } else if config.installs_inside_omitted() {
        let mut nodes = omitted_links_to_rebuild(&omitted, skip_inputs.omission, inert, packages);
        nodes.retain(is_linked_from_the_project);
        OmittedLinks {
            nodes,
            unless_installed: true,
        }
    } else {
        OmittedLinks::default()
    };
    let mut skipped_parent_dirs = skipped_parent_dirs(
        skip_inputs,
        &unpacks_before_omitting,
        inert,
        &omitted,
        &nodes,
    );
    skipped_parent_dirs.extend(unpack_skips.missing_from_bundles.iter().cloned());
    let skipped_bundlers = skipped_bundlers(skip_inputs, inert);
    let left_out_in_tree = if cmd == InstallCommand::Install {
        left_out_in_tree(skip_inputs, &unpacks_before_omitting, inert, &omitted)
    } else {
        BTreeMap::new()
    };
    let (funding, funding_with_listed_skips) = FundingTree::evaluate(
        packages,
        workspace_paths,
        manifests,
        &graph.raw_edges,
        effective,
        resolved_by_npm,
        inert,
        &omitted,
        skip_inputs.omission,
        config,
    );
    if !integrity_fetches.is_empty()
        && effective.install_strategy == InstallStrategy::Linked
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
        pruned_set,
        orphaned_extraneous,
    )?;
    Ok(BuiltPlanStage {
        nodes,
        prefetch,
        registry_manifests,
        integrity_fetches,
        without_sha512,
        mixed_integrity,
        edge_names,
        script_manifests,
        omitted,
        omitted_links,
        link_target_bins,
        workspace_link_bins,
        bin_dir_step,
        skipped_parent_dirs,
        skipped_bundlers,
        left_out_in_tree,
        funding,
        funding_with_listed_skips,
        bins,
        has_bundlers,
        linked_folders,
    })
}

fn is_linked_from_the_project(link: &PlannedNode) -> bool {
    let is_at_the_top =
        link.path.starts_with("node_modules/") && link.path.rfind("node_modules/") == Some(0);
    let PlannedNodeKind::Link { link_target } = &link.kind else {
        return false;
    };
    is_at_the_top || !link_target.starts_with("../")
}

fn omitted_links_to_rebuild(
    omitted: &BTreeSet<String>,
    omission: &Omission<'_>,
    inert: &BTreeSet<&str>,
    packages: &Packages<'_>,
) -> Vec<PlannedNode> {
    let mut links = Vec::new();
    for loc in omitted {
        let Some(entry) = packages.get(loc.as_str()) else {
            continue;
        };
        if !entry.link || entry.in_bundle {
            continue;
        }
        let Some(target_raw) = entry.resolved.as_deref() else {
            continue;
        };
        let target = normalize_relpath(target_raw);
        if (is_inside_node_modules(&target) && omission.contains(target.as_str()))
            || inert.contains(target.as_str())
        {
            continue;
        }
        let Some(target_entry) = packages.get(target.as_str()) else {
            continue;
        };
        if target_entry.link {
            continue;
        }
        links.push(PlannedNode {
            path: loc.clone(),
            name: name_from_folder(loc).unwrap_or_default(),
            version: target_entry.version.as_deref().map(str::to_owned),
            kind: PlannedNodeKind::Link {
                link_target: target,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: target_entry.optional,
            dev: target_entry.dev,
            peer: target_entry.peer,
            dev_optional: target_entry.dev_optional,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        });
    }
    links
}
