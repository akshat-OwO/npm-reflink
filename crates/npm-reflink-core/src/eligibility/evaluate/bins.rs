use super::*;

fn raw_bin_object_keys(bin: &BinField<'_>) -> Vec<String> {
    match bin {
        BinField::Single(s) => (0..s.encode_utf16().count())
            .map(|i| i.to_string())
            .collect(),
        BinField::Array(items) => (0..items.len()).map(|i| i.to_string()).collect(),
        BinField::Map(entries) => entries.iter().map(|(k, _)| k.as_ref().to_owned()).collect(),
        BinField::Other => Vec::new(),
    }
}

pub(super) struct BinEdits {
    pub(super) fresh_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>>,
    pub(super) always_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>>,
    pub(super) has_unnormalized_bins: bool,
    pub(super) cached_node_norm_bin: Option<Option<bool>>,
    pub(super) raw_bin_diff_checks: Vec<(String, String)>,
    pub(super) linked_raw_bin_nodes: BTreeMap<String, Vec<String>>,
}

pub(super) fn classify_bins(
    sink: &mut impl ReasonSink,
    ctx: &PlanContext<'_>,
    nodes: &[PlannedNode],
    all_packages: &Packages<'_>,
    pruned_set: &BTreeSet<&str>,
    orphaned_extraneous: &[String],
) -> Result<BinEdits, IneligibleReason> {
    let PlanContext {
        config,
        cmd,
        packages,
        effective,
        workspace_paths,
        manifests,
        ..
    } = *ctx;
    let mut fresh_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    let mut always_bin_edits: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    let mut has_unnormalized_bins = false;
    let mut planned_linked_bin_paths: BTreeSet<&str> = BTreeSet::new();
    let mut planned_all_paths: BTreeSet<&str> = BTreeSet::new();
    let mut cached_node_norm_bin: Option<Option<bool>> = None;
    let mut resolve_node_norm_bin = || -> Option<bool> {
        *cached_node_norm_bin.get_or_insert_with(|| config.node_constructor_normalizes_bin())
    };
    let is_linked_strategy = effective.install_strategy == InstallStrategy::Linked;
    let mut cached_bin_paths_norm: Option<Option<bool>> = None;
    let mut resolve_bin_paths_norm = || -> Option<bool> {
        *cached_bin_paths_norm
            .get_or_insert_with(|| config.bin_paths_normalizes_bin(is_linked_strategy))
    };
    let mut raw_bin_diff_checks: Vec<(String, String)> = Vec::new();
    let mut linked_raw_bin_nodes: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for node in nodes {
        planned_all_paths.insert(node.path.as_str());
        if !normalizes_bin_on_materialize(node) {
            continue;
        }
        planned_linked_bin_paths.insert(node.path.as_str());
        let Some(entry) = packages.get(node.path.as_str()) else {
            continue;
        };
        if entry.bin.is_none() {
            continue;
        }
        match entry.classify_bin(Some(&node.name)) {
            BinNormalization::Normalized => {}
            BinNormalization::AlwaysStripped => {
                always_bin_edits.insert(node.path.clone(), None);
                fresh_bin_edits.insert(node.path.clone(), None);
            }
            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted,
            } => {
                if effective.install_strategy == InstallStrategy::Linked
                    && matches!(entry.bin, Some(BinField::Single(_)))
                {
                    sink.report(IneligibleReason::UnnormalizedBin {
                        path: node.path.clone(),
                        detail: "string `bin` under `install-strategy=linked` is not linked by \
                                 npm's isolated reifier"
                            .to_owned(),
                    })?;
                    continue;
                }
                let is_bundled = matches!(node.kind, PlannedNodeKind::Bundled { .. });
                let eager_norm = if cmd == InstallCommand::Install {
                    match resolve_node_norm_bin() {
                        Some(v) => v,
                        None => {
                            sink.report(IneligibleReason::UnnormalizedBin {
                                path: node.path.clone(),
                                detail: "npm's version is unknown: npm 10 normalizes lockfile \
                                         `bin` entries on load while npm 11+ normalizes them only \
                                         when linking bins"
                                    .to_owned(),
                            })?;
                            continue;
                        }
                    }
                } else {
                    false
                };
                let always_norm = eager_norm || is_bundled;
                if !always_norm && raw_map_unsorted.as_ref() != Some(&normalized) {
                    has_unnormalized_bins = true;
                }
                if cmd == InstallCommand::Install
                    && !always_norm
                    && resolve_bin_paths_norm() != Some(true)
                    && let Some(raw_bin) = entry.bin.as_ref()
                {
                    let raw_keys = raw_bin_object_keys(raw_bin);
                    if !raw_keys.is_empty() {
                        if is_linked_strategy {
                            linked_raw_bin_nodes.insert(node.path.clone(), raw_keys);
                        } else if let Some((nm_dir, _)) =
                            crate::hidden_lockfile::split_nm_dir_and_entry(&node.path)
                        {
                            let bin_dir = format!("{nm_dir}/.bin");
                            for key in raw_keys {
                                raw_bin_diff_checks.push((bin_dir.clone(), key));
                            }
                        }
                    }
                }
                if effective.install_strategy != InstallStrategy::Linked {
                    let target = if normalized.is_empty() {
                        None
                    } else {
                        Some(normalized)
                    };
                    if always_norm {
                        always_bin_edits.insert(node.path.clone(), target.clone());
                    }
                    fresh_bin_edits.insert(node.path.clone(), target);
                }
                if let Some(sorted_raw) = raw_map_unsorted {
                    if effective.install_strategy == InstallStrategy::Linked {
                        fresh_bin_edits.insert(node.path.clone(), Some(sorted_raw.clone()));
                    }
                    if !always_norm {
                        always_bin_edits.insert(node.path.clone(), Some(sorted_raw));
                    }
                }
            }
            BinNormalization::Unmodeled { detail } => {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: node.path.clone(),
                    detail,
                })?;
            }
        }
    }

    let orphaned_set: BTreeSet<&str> = orphaned_extraneous.iter().map(String::as_str).collect();
    for (loc, entry) in all_packages {
        if entry.bin.is_none()
            || loc.is_empty()
            || entry.link
            || workspace_paths.contains(loc.as_ref())
            || pruned_set.contains(loc.as_ref())
            || planned_linked_bin_paths.contains(loc.as_ref())
        {
            continue;
        }
        let in_hidden =
            planned_all_paths.contains(loc.as_ref()) || orphaned_set.contains(loc.as_ref());
        if cmd == InstallCommand::Ci && !in_hidden {
            continue;
        }
        let folder_name = name_from_folder(loc.as_ref());
        match entry.classify_bin(folder_name.as_deref()) {
            BinNormalization::Normalized => {}
            BinNormalization::AlwaysStripped => {
                always_bin_edits.insert(loc.as_ref().to_owned(), None);
                fresh_bin_edits.insert(loc.as_ref().to_owned(), None);
            }
            BinNormalization::NeedsNormalization {
                normalized,
                raw_map_unsorted,
            } => {
                let eager_norm = match resolve_node_norm_bin() {
                    Some(v) => v,
                    None => {
                        sink.report(IneligibleReason::UnnormalizedBin {
                            path: loc.as_ref().to_owned(),
                            detail: "npm's version is unknown: npm 10 normalizes lockfile `bin` \
                                     entries on load while npm 11+ leaves unlinked entries raw"
                                .to_owned(),
                        })?;
                        continue;
                    }
                };
                if eager_norm {
                    if cmd == InstallCommand::Install {
                        let target = if normalized.is_empty() {
                            None
                        } else {
                            Some(normalized)
                        };
                        always_bin_edits.insert(loc.as_ref().to_owned(), target.clone());
                        fresh_bin_edits.insert(loc.as_ref().to_owned(), target);
                    }
                } else if cmd == InstallCommand::Install
                    && let Some(sorted_raw) = raw_map_unsorted
                {
                    always_bin_edits.insert(loc.as_ref().to_owned(), Some(sorted_raw.clone()));
                    fresh_bin_edits.insert(loc.as_ref().to_owned(), Some(sorted_raw));
                }
            }
            BinNormalization::Unmodeled { detail } => {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: loc.as_ref().to_owned(),
                    detail,
                })?;
            }
        }
    }

    if cmd == InstallCommand::Install && effective.save != Some(false) {
        let top_locs = std::iter::once("").chain(workspace_paths.iter().map(String::as_str));
        for loc in top_locs {
            let Some(entry) = all_packages.get(loc) else {
                continue;
            };
            if entry.bin.is_none() {
                continue;
            }
            let fallback_name = if loc.is_empty() {
                manifests.root.name.as_deref()
            } else {
                manifests
                    .workspaces
                    .get(loc)
                    .and_then(|m| m.name.as_deref())
                    .or_else(|| loc.rsplit('/').next())
            };
            if !matches!(
                entry.classify_bin(fallback_name),
                BinNormalization::Normalized
            ) {
                sink.report(IneligibleReason::UnnormalizedBin {
                    path: loc.to_owned(),
                    detail: "`npm install` normalizes this root/workspace `bin` entry from \
                             `package.json`"
                        .to_owned(),
                })?;
            }
        }
    }

    Ok(BinEdits {
        fresh_bin_edits,
        always_bin_edits,
        has_unnormalized_bins,
        cached_node_norm_bin,
        raw_bin_diff_checks,
        linked_raw_bin_nodes,
    })
}
