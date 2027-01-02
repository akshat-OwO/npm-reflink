use super::*;
use crate::{fast_path::Deprecation, hidden_lockfile::RootHeader, json_format::TextMismatch};

pub(super) struct Assembly<'a> {
    pub(super) cmd: InstallCommand,
    pub(super) config: &'a NpmConfig,
    pub(super) platform: &'a Platform,
    pub(super) lockfile: &'a Lockfile<'a>,
    pub(super) lockfile_version: u32,
    pub(super) lockfile_raw: Option<&'a str>,
    pub(super) key_orders: Option<&'a BTreeMap<String, crate::linked::ManifestKeyOrder>>,
    pub(super) manifests: &'a ProjectManifests<'a>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) packages: &'a Packages<'a>,
    pub(super) workspace_paths: &'a BTreeSet<String>,
    pub(super) all_packages: &'a Packages<'a>,
    pub(super) pruned_set: BTreeSet<&'a str>,
    pub(super) orphaned_extraneous: Vec<String>,
    pub(super) recomputed: RecomputedFields,
    pub(super) resolved_by_npm: bool,
    pub(super) inert: BTreeSet<&'a str>,
    pub(super) unpack_skips: UnpackSkips,
    pub(super) deprecations: BTreeMap<String, Deprecation>,
    pub(super) funding: FundingCount,
    pub(super) funding_with_listed_skips: Option<FundingCount>,
    pub(super) supports_dev_engines: bool,
    pub(super) warns_dev_engines: bool,
    pub(super) bin_dir_step: std::cell::OnceCell<Option<BinDirStep>>,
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
    pub(super) omission: &'a Omission<'a>,
    pub(super) shrinkwraps: &'a Shrinkwraps<'a>,
    pub(super) skipped_parent_dirs: BTreeSet<String>,
    pub(super) skipped_bundlers: BTreeSet<String>,
    pub(super) left_out_in_tree: BTreeMap<String, LeftOutPackage>,
    pub(super) link_target_bins: BTreeSet<String>,
    pub(super) workspace_link_bins: BTreeMap<String, WorkspaceLinkBins>,
    pub(super) linked_folders: LinkedFolders,
}

pub(super) fn assemble(
    sink: &mut impl ReasonSink,
    inputs: Assembly<'_>,
    effective: EffectiveConfig,
    bins: BinEdits,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Result<Plan, IneligibleReason> {
    let Assembly {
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
        workspace_paths,
        all_packages,
        mut pruned_set,
        orphaned_extraneous,
        mut recomputed,
        resolved_by_npm,
        inert,
        mut unpack_skips,
        deprecations,
        funding,
        funding_with_listed_skips,
        supports_dev_engines,
        warns_dev_engines,
        bin_dir_step,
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
        omission,
        shrinkwraps,
        skipped_parent_dirs,
        skipped_bundlers,
        left_out_in_tree,
        link_target_bins,
        workspace_link_bins,
        linked_folders,
    } = inputs;
    let BinEdits {
        fresh_bin_edits,
        always_bin_edits,
        has_unnormalized_bins,
        cached_node_norm_bin,
        raw_bin_diff_checks,
        linked_raw_bin_nodes,
    } = bins;
    let engine_warnings = if effective.engine_strict {
        Vec::new()
    } else {
        collect_engine_warnings(
            &EngineWarningScan {
                order: &lockfile.package_order,
                packages,
                workspace_paths,
                manifests,
                omission,
                shrinkwraps,
                root_has_dev_engines: supports_dev_engines,
                lockfile_raw,
                cwd,
            },
            config,
            engine_eval,
        )
    };

    pruned_set.retain(|loc| !unpack_skips.reads_back(loc));
    let has_extraneous_prune = !pruned_set.is_empty();
    let saves_lockfile = cmd == InstallCommand::Install && effective.save != Some(false);
    let lockfile_format = effective.lockfile_format(&manifests.root_format);
    let mismatch = lockfile_raw
        .filter(|_| saves_lockfile)
        .and_then(|raw| lockfile_format.mismatch(raw));
    let needs_format = mismatch.is_some();
    let bin_dir_step = || *bin_dir_step.get_or_init(|| config.top_bin_dir_step());
    let mut top_folders = cwd.map(|cwd| TopFolders {
        cwd,
        manifests,
        workspaces: workspace_paths,
        linked: linked_folders,
        built: folders_npm_builds(&nodes, &effective),
        resolved_by_npm,
        bin_dir_step: &bin_dir_step,
    });
    let built_with_gyp = top_folders
        .as_mut()
        .map(|folders| folders.built_with_gyp(lockfile))
        .unwrap_or_default();
    let rewrites = top_folders.map_or_else(
        || Ok(TopEntryRewrites::default()),
        |folders| folders.rewrites(lockfile, &built_with_gyp, saves_lockfile),
    );
    let TopEntryRewrites {
        rewritten: mut top_entries,
        unmodeled,
    } = sink.check(rewrites, TopEntryRewrites::default)?;
    recomputed.locked_root = Some(RootHeader::of(lockfile));
    if saves_lockfile && !resolved_by_npm {
        recomputed.skipped_registry_bundle = recomputed.bundle_walk.is_some()
            && !inert.is_empty()
            && !config.optional_set_rule().skips_while_unpacking()
            && inert.iter().any(|loc| {
                packages.get(*loc).is_some_and(|entry| {
                    entry.in_bundle
                        && entry.has_tarball_fields()
                        && packages
                            .get(parent_resolve_dir(loc))
                            .is_some_and(|parent| parent.in_bundle)
                })
            });
        recomputed.root_name = rewritten_root_name(lockfile, manifests, cwd);
        recomputed.root_version = rewritten_root_version(lockfile, manifests);
    }
    let recomputes = saves_lockfile && !resolved_by_npm && !recomputed.is_empty();
    let entry_edits = if saves_lockfile {
        top_entries.clone()
    } else {
        BTreeMap::new()
    };
    if let Some(version) = &effective.refused_lockfile_version {
        sink.report(IneligibleReason::LockfileFormatMismatch {
            detail: format!("npm doesn't accept `lockfile-version={version}`"),
        })?;
    }
    let outdated_format = if mismatch == Some(TextMismatch::OrderAmongUnusualKeys) {
        Some(OutdatedFormat::LeftToNpm(
            "sorts keys that aren't plain ASCII".to_owned(),
        ))
    } else if saves_lockfile && !resolved_by_npm {
        outdated_format(
            lockfile,
            lockfile_version,
            effective.lockfile_version.as_deref(),
            all_packages,
            &pruned_set,
        )
    } else {
        None
    };
    let save_inputs = || SaveInputs {
        raw: lockfile_raw,
        cwd,
        lockfile_format: &lockfile_format,
        needs_format,
        recomputes,
        lockfile_version,
        outdated_format: outdated_format.as_ref(),
        entry_edits: &entry_edits,
        unmodeled: &unmodeled,
    };
    let mut saves = if cmd == InstallCommand::Install
        && (has_extraneous_prune
            || !fresh_bin_edits.is_empty()
            || !always_bin_edits.is_empty()
            || (saves_lockfile && !top_entries.is_empty())
            || needs_format
            || recomputes
            || outdated_format.is_some())
    {
        saved_lockfile_pair(
            sink,
            save_inputs(),
            &pruned_set,
            &fresh_bin_edits,
            &always_bin_edits,
            all_packages,
            &effective,
        )?
    } else {
        LockfileSaves::default()
    };

    top_entries.remove("");
    let mut workspace_entry_text = EntryTexts::default();
    if cmd == InstallCommand::Install {
        let linked_folders = built_with_gyp
            .iter()
            .filter(|loc| !is_project_root(loc) && !workspace_paths.contains(*loc));
        for loc in workspace_paths.iter().chain(linked_folders) {
            if let Some(text) = lockfile.top_entry_text.get(loc.as_str())
                && !top_entries.contains_key(loc.as_str())
            {
                workspace_entry_text.push(loc, text);
            }
        }
    }
    let materialize_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> =
        if saves.fresh.is_some() {
            fresh_bin_edits
                .into_iter()
                .filter(|(loc, edit)| always_bin_edits.get(loc) != Some(edit))
                .collect()
        } else {
            BTreeMap::new()
        };

    if recomputes {
        save_recomputed(&mut saves, &save_inputs(), &recomputed, &effective);
    }

    unpack_skips.lists_unsupported = resolved_by_npm
        && cmd == InstallCommand::Install
        && effective.install_strategy != InstallStrategy::Linked
        && !inert.is_empty()
        && config.marks_skipped_packages()
        && inert.iter().all(|loc| {
            unpack_skips.unsupported.contains(*loc)
                && !omission.contains(loc)
                && !unpack_skips.bundled.contains(*loc)
        });
    unpack_skips.project_bundles = project_bundles(packages);
    let plan = Plan {
        command: cmd,
        lockfile_version,
        install_strategy: effective.install_strategy,
        ignore_scripts: effective.ignore_scripts,
        rebuild_bundle: effective.rebuild_bundle,
        foreground_scripts: effective.foreground_scripts,
        strict_allow_scripts: effective.strict_allow_scripts,
        dangerously_allow_all_scripts: effective.dangerously_allow_all_scripts,
        color: effective.color,
        loglevel: effective.loglevel,
        progress: effective.progress,
        timing: effective.timing,
        script_shell: effective.script_shell,
        npm_umask: effective.npm_umask.bits(),
        legacy_peer_deps: effective.legacy_peer_deps,
        omit: effective.omit,
        platform: platform.clone(),
        nodes,
        linked: None,
        prefetch,
        registry_manifests,
        integrity_fetches,
        without_sha512,
        mixed_integrity,
        edge_names,
        script_manifests,
        omitted,
        omitted_links,
        unlisted: omission
            .unlisted
            .iter()
            .copied()
            .chain(taken_out_with_skipped(packages, &inert, config))
            .map(str::to_owned)
            .collect(),
        skipped_link_targets: skipped_link_targets(packages, &inert)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        skipped_parent_dirs,
        missing_from_bundles: std::mem::take(&mut unpack_skips.missing_from_bundles),
        skipped_bundlers,
        left_out_in_tree,
        inert: inert.iter().map(|loc| (*loc).to_owned()).collect(),
        listed_skips: if config.marks_skipped_packages() {
            inert
                .iter()
                .filter(|loc| !omission.contains(loc))
                .map(|loc| (*loc).to_owned())
                .collect()
        } else {
            BTreeSet::new()
        },
        marks_bundled_skips: config.marks_bundled_skips(),
        unpack_skips,
        deprecations,
        funding,
        funding_with_listed_skips,
        engine_warnings: crate::engine_warnings::EngineWarnings {
            dev_engines: warns_dev_engines,
            packages: engine_warnings,
        },
        config_warnings: effective.config_warnings,
        lockfile_save: saves.fresh,
        saves_lockfile: saves_lockfile && !resolved_by_npm && effective.save == Some(true),
        format_package_lock: effective.format_package_lock,
        noop_lockfile_save: saves.noop,
        resolved_here: None,
        has_unnormalized_bins,
        node_constructor_normalizes_bin: cached_node_norm_bin.flatten() == Some(true),
        raw_bin_diff_checks: raw_bin_diff_checks.into_boxed_slice(),
        orphaned_extraneous,
        materialize_bin_edits,
        link_target_bins,
        workspace_link_bins,
        recomputed,
        top_entries,
        workspace_entry_text,
        built_with_gyp,
        gypfile_false: BTreeSet::new(),
    };
    if plan.install_strategy == InstallStrategy::Linked && config.supports_modern_linked_layout() {
        match crate::linked::build_linked_plan(
            plan,
            lockfile_raw,
            key_orders,
            lockfile,
            manifests,
            cwd,
        ) {
            Ok(mut linked_plan) => {
                linked_plan.workspace_link_bins.clear();
                if !linked_raw_bin_nodes.is_empty()
                    && let Some(linked_meta) = linked_plan.linked.as_ref()
                {
                    let mut checks = Vec::new();
                    for (store_path, source_hoisted) in &linked_meta.source_lockfile_paths {
                        let Some(raw_keys) = linked_raw_bin_nodes.get(source_hoisted) else {
                            continue;
                        };
                        let Some(link_paths) = linked_meta.store_package_link_paths.get(store_path)
                        else {
                            continue;
                        };
                        for link_path in link_paths {
                            let Some((nm_dir, _)) =
                                crate::hidden_lockfile::split_nm_dir_and_entry(link_path)
                            else {
                                continue;
                            };
                            let bin_dir = format!("{nm_dir}/.bin");
                            for key in raw_keys {
                                checks.push((bin_dir.clone(), key.clone()));
                            }
                        }
                    }
                    linked_plan.raw_bin_diff_checks = checks.into_boxed_slice();
                }
                Ok(linked_plan)
            }
            Err(reason) => {
                sink.report(reason.clone())?;
                Err(reason)
            }
        }
    } else {
        Ok(plan)
    }
}

fn folders_npm_builds<'n>(
    nodes: &'n [PlannedNode],
    effective: &EffectiveConfig,
) -> BTreeSet<&'n str> {
    let builds_the_root = effective.install_strategy == InstallStrategy::Linked;
    let links = nodes.iter().filter_map(|node| match &node.kind {
        PlannedNodeKind::Link { link_target } => Some(link_target.as_str()),
        _ => None,
    });
    links.chain(builds_the_root.then_some("")).collect()
}

fn rewritten_root_name(
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
    cwd: Option<&Path>,
) -> Option<String> {
    let declared = manifests.root.name.as_deref().filter(|n| !n.is_empty());
    let name = match declared {
        Some(name) => Cow::Borrowed(name),
        None => Cow::Owned(crate::extraneous::name_from_folder(cwd?)?),
    };
    (lockfile.name.as_deref() != Some(name.as_ref())).then(|| name.into_owned())
}

fn rewritten_root_version(
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
) -> Option<String> {
    let declared = manifests
        .root
        .version
        .as_deref()
        .filter(|v| !v.is_empty())?;
    (lockfile.version.as_deref() != Some(declared)).then(|| declared.to_owned())
}

pub(super) fn by_depth(nodes: Vec<PlannedNode>) -> Vec<PlannedNode> {
    let mut by_depth: Vec<(usize, PlannedNode)> = nodes
        .into_iter()
        .map(|node| (node_modules_depth(&node.path), node))
        .collect();
    by_depth.sort_by(|(a_depth, a), (b_depth, b)| {
        a_depth.cmp(b_depth).then_with(|| a.path.cmp(&b.path))
    });
    by_depth.into_iter().map(|(_, node)| node).collect()
}

pub(super) fn report_audit<S: ReasonSink>(sink: &mut S) -> Result<(), IneligibleReason> {
    sink.report(IneligibleReason::UnsupportedConfigOption {
        key: "audit".to_owned(),
        value: "true".to_owned(),
        detail: "npm has to install to run the audit this setting asks for".to_owned(),
        path: None,
    })
}
