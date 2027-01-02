use super::*;
use crate::fast_path::Deprecation;

pub(super) fn deprecations_in(
    packages: &Packages<'_>,
    root: &Manifest<'_>,
) -> BTreeMap<String, Deprecation> {
    let locked = packages
        .iter()
        .filter(|(loc, _)| !is_project_root(loc))
        .filter_map(|(loc, entry)| {
            let message = entry.deprecated.message()?.to_owned();
            let name = entry.name.as_deref();
            let deprecation = Deprecation {
                id: package_id(
                    Some(name.unwrap_or_else(|| location_folder_name(loc))),
                    entry.version.as_deref(),
                ),
                message,
                bundle_depth: entry.has_bundle_dependencies().then_some(0),
            };
            Some((loc.as_ref().to_owned(), deprecation))
        });
    let project = root.deprecated.message().map(|message| {
        let deprecation = Deprecation {
            id: package_id(root.name.as_deref(), root.version.as_deref()),
            message: message.to_owned(),
            bundle_depth: root.has_bundle_dependencies().then_some(0),
        };
        (String::new(), deprecation)
    });
    locked.chain(project).collect()
}

fn package_id(name: Option<&str>, version: Option<&str>) -> String {
    match (name, version) {
        (Some(name), Some(version)) => format!("{name}@{version}"),
        _ => "undefined".to_owned(),
    }
}

impl<'a, S: ReasonSink> PlanBuilder<'a, '_, S> {
    fn report_rejections_of_absent(
        &mut self,
        ctx: &PlanContext<'a>,
        loc: &str,
        entry: &LockfilePackage<'_>,
        engine_eval: &mut EngineEvaluator<'_>,
    ) -> Result<(), IneligibleReason> {
        let rejections = ctx.host_checks.rejections(loc, entry, engine_eval);
        if rejections.is_empty()
            || (ctx.omission.exempts_from_engine_checks(loc)
                && *self
                    .skips_omitted_checks
                    .get_or_init(|| ctx.config.skips_omitted_engine_checks()))
        {
            return Ok(());
        }
        for reason in rejections {
            self.sink.report(reason)?;
        }
        Ok(())
    }

    pub(super) fn plan_entries(
        &mut self,
        ctx: &PlanContext<'a>,
        links: LinkChecks<'_>,
        engine_eval: &mut EngineEvaluator<'_>,
    ) -> Result<(), IneligibleReason> {
        let PlanContext {
            packages,
            workspace_paths,
            inert,
            missing_from_bundles,
            shadowed,
            unread_bundlers,
            shrinkwraps,
            omission,
            cwd,
            manifests,
            config,
            ..
        } = *ctx;
        let BundleIndex {
            dep_bundler_of,
            bundled_children_of,
            unsupported_bundled,
        } = &ctx.bundles;
        let LinkChecks {
            non_ws_link_outcomes,
            handled_non_ws_link_targets,
            mut omitted_link_errors,
            ..
        } = links;
        for (loc, entry) in packages {
            let loc_str = loc.as_ref();
            if loc_str.is_empty() || workspace_paths.contains(loc_str) {
                continue;
            }

            if inert.contains(loc_str) {
                if let Some(target) = replaced_link_target(ctx, loc_str, entry) {
                    self.sink.report(IneligibleReason::NonWorkspaceLink {
                        path: loc_str.to_owned(),
                        target,
                        detail: "npm skips the package in its folder".to_owned(),
                    })?;
                }
                self.report_rejections_of_absent(ctx, loc_str, entry, engine_eval)?;
                if !unread_bundlers.contains(loc_str) {
                    continue;
                }
            }
            if missing_from_bundles.contains(loc_str) || shadowed.contains(loc_str) {
                continue;
            }

            if omission.contains(loc_str) {
                if let Some(reason) = omitted_link_errors.remove(loc_str) {
                    self.sink.report(reason)?;
                    continue;
                }
                self.report_rejections_of_absent(ctx, loc_str, entry, engine_eval)?;
                self.omitted.insert(loc_str.to_owned());
                continue;
            }

            if entry.link {
                if let Some(detail) = unsupported_bundled.get(loc_str) {
                    self.sink.report(IneligibleReason::BundledDependency {
                        path: loc_str.to_owned(),
                        detail: detail.clone(),
                    })?;
                    continue;
                }
                let Some(target_raw) = entry.resolved.as_deref() else {
                    self.sink.report(IneligibleReason::MissingLinkTarget {
                        path: loc_str.to_owned(),
                        target: String::new(),
                    })?;
                    continue;
                };
                let target = normalize_relpath(target_raw);

                let Some(target_entry) = packages.get(target.as_str()) else {
                    self.sink.report(IneligibleReason::MissingLinkTarget {
                        path: loc_str.to_owned(),
                        target,
                    })?;
                    continue;
                };

                if !workspace_paths.contains(target.as_str()) {
                    match non_ws_link_outcomes.get(loc_str) {
                        Some(Ok(valid)) => {
                            if valid.has_manifest_bin {
                                self.link_target_bins.insert(target.clone());
                            }
                            let mut bins = valid.bins.clone();
                            if valid.has_no_commands_on_disk && !bins.is_empty() {
                                let unlinked = WorkspaceLinkBins {
                                    bins: std::mem::take(&mut bins),
                                    linked: false,
                                };
                                self.workspace_link_bins
                                    .insert(loc_str.to_owned(), unlinked);
                            }
                            let derived_name = name_from_folder(loc_str).unwrap_or_default();
                            self.nodes.push(PlannedNode {
                                path: loc_str.to_owned(),
                                name: derived_name,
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
                                bins,
                            });
                        }
                        Some(Err(reason)) => {
                            self.sink.report(reason.clone())?;
                        }
                        None => {
                            self.sink.report(IneligibleReason::NonWorkspaceLink {
                                path: loc_str.to_owned(),
                                target,
                                detail: "its lockfile entry isn't valid".to_owned(),
                            })?;
                        }
                    }
                    continue;
                }

                let derived_name = name_from_folder(loc_str).unwrap_or_default();
                let ws_name = target_entry
                    .name
                    .as_deref()
                    .map(str::to_owned)
                    .or_else(|| name_from_folder(&target))
                    .unwrap_or_else(|| derived_name.clone());

                let manifest = manifests.workspaces.get(&target);
                let bin_name = manifest.map_or(Some(ws_name.as_str()), |m| m.name.as_deref());
                let lock_bins = target_entry.normalized_bins(bin_name);
                let bins = manifest
                    .and_then(|m| {
                        m.bin
                            .as_ref()
                            .map(|b| crate::lockfile::normalize_bin_field(b, bin_name))
                    })
                    .unwrap_or_else(|| lock_bins.clone());
                if let Some(manifest) = manifest {
                    let declares =
                        workspace_declares_bin_at(manifest, manifests, cwd, &target, &|| {
                            *self.bin_dir_step.get_or_init(|| config.top_bin_dir_step())
                        });
                    let Some(linked) = declares else {
                        self.sink.report(IneligibleReason::TopEntryRewrite {
                            path: target.clone(),
                            detail: "the active npm's load of its `directories.bin` isn't modeled"
                                .to_owned(),
                        })?;
                        continue;
                    };
                    if !(lock_bins == bins && (linked || bins.is_empty())) {
                        self.workspace_link_bins.insert(
                            loc_str.to_owned(),
                            WorkspaceLinkBins {
                                bins: lock_bins,
                                linked,
                            },
                        );
                    }
                }

                self.nodes.push(PlannedNode {
                    path: loc_str.to_owned(),
                    name: derived_name,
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
                    bins,
                });
                continue;
            }

            if !is_inside_node_modules(loc_str) {
                if handled_non_ws_link_targets.contains(loc_str) {
                    continue;
                }
                self.sink.report(IneligibleReason::InvalidLocation {
                    path: loc_str.to_owned(),
                    detail: "non-workspace package entry is outside `node_modules`".to_owned(),
                })?;
                continue;
            }

            let mut blocked = false;
            if entry.loads_shrinkwrap(ctx.effective.npm_major)
                && !shrinkwraps.loads(loc_str)
                && !(entry.optional && unread_bundlers.contains(loc_str))
            {
                self.sink.report(IneligibleReason::NestedShrinkwrap {
                    path: loc_str.to_owned(),
                })?;
                blocked = true;
            }

            let rejections = if shrinkwraps.skips_host_checks(loc_str) {
                Vec::new()
            } else {
                ctx.host_checks.rejections(loc_str, entry, engine_eval)
            };
            for reason in rejections {
                self.sink.report(reason)?;
                blocked = true;
            }

            let folder_name = name_from_folder(loc_str).unwrap_or_default();

            if let Some(&bundler_loc) = dep_bundler_of.get(loc_str) {
                if blocked {
                    if entry.has_install_script {
                        self.sink.unplanned_script_entry(|| UnplannedScriptEntry {
                            path: loc_str.to_owned(),
                            name: folder_name,
                            version: entry.version.as_deref().map(str::to_owned),
                            resolved: entry.resolved.as_deref().map(str::to_owned),
                            in_bundle: true,
                        });
                    }
                    continue;
                }
                let bins = entry.normalized_bins(Some(&folder_name));
                let optional_set = if entry.optional {
                    self.collect_optional_set(ctx, loc_str)
                } else {
                    Vec::new()
                };
                self.nodes.push(PlannedNode {
                    path: loc_str.to_owned(),
                    name: folder_name,
                    version: entry.version.as_deref().map(str::to_owned),
                    kind: PlannedNodeKind::Bundled {
                        bundler: bundler_loc.to_owned(),
                    },
                    mutable: entry.has_install_script,
                    in_bundle: true,
                    has_bundle_dependencies: entry.has_bundle_dependencies(),
                    optional: entry.optional,
                    dev: entry.dev,
                    peer: entry.peer,
                    dev_optional: entry.dev_optional,
                    optional_set,
                    bins,
                });
                continue;
            }

            if let Some(detail) = unsupported_bundled.get(loc_str) {
                self.sink.report(IneligibleReason::BundledDependency {
                    path: loc_str.to_owned(),
                    detail: detail.clone(),
                })?;
                if entry.has_install_script {
                    self.sink.unplanned_script_entry(|| UnplannedScriptEntry {
                        path: loc_str.to_owned(),
                        name: folder_name,
                        version: entry.version.as_deref().map(str::to_owned),
                        resolved: entry.resolved.as_deref().map(str::to_owned),
                        in_bundle: true,
                    });
                }
                continue;
            }

            let has_bundle_dependencies =
                entry.has_bundle_dependencies() || bundled_children_of.contains_key(loc_str);

            if entry.has_install_script {
                let normalizes_bin = || config.node_constructor_normalizes_bin() != Some(false);
                self.script_manifests.insert(
                    loc_str.to_owned(),
                    ScriptManifest::of_entry(&folder_name, entry, normalizes_bin),
                );
            }
            if let Some(resolved) = entry.resolved.as_deref().filter(|r| is_git_resolved(r)) {
                self.plan_git(
                    ctx,
                    loc_str,
                    entry,
                    folder_name,
                    resolved,
                    blocked,
                    has_bundle_dependencies,
                )?;
            } else {
                self.plan_tarball(
                    ctx,
                    loc_str,
                    entry,
                    folder_name,
                    blocked,
                    has_bundle_dependencies,
                )?;
            }
        }
        Ok(())
    }
}

fn replaced_link_target(
    ctx: &PlanContext<'_>,
    loc: &str,
    entry: &LockfilePackage<'_>,
) -> Option<String> {
    if !entry.link
        || !ctx.optional_sets.rule().skips_while_unpacking()
        || !in_dependency_bundle(ctx.packages, parent_resolve_dir(loc))
    {
        return None;
    }
    let target = normalize_relpath(entry.resolved.as_deref()?);
    (is_inside_node_modules(&target) && ctx.inert.contains(target.as_str())).then_some(target)
}
