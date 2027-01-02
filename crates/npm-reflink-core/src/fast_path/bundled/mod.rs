use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    bundle_synthesis::{Synthesis, synthesize_omitted_bundles, without_bundle_marks},
    eligibility::{
        NpmConfig, Plan, PlannedNode, PlannedNodeKind, evaluate_lockfile_raw, node_modules_depth,
    },
    fast_path::{
        BUNDLED_MISMATCH_REASON,
        options::{FastPathOptions, debug_log},
        result::FastPathError,
    },
    lockfile::ProjectManifests,
    store::{Integrity, StoreEntry},
};

pub(super) mod unshipped;
pub(super) mod verify;

pub(crate) enum BundlePlan {
    Ready { replaces_locked: bool },
    Fetch(Vec<String>),
    Fallback(String),
}

#[allow(
    clippy::too_many_arguments,
    reason = "planning again needs the loaded project inputs and the resolved Store Entries"
)]
pub(crate) fn synthesize_omitted_bundles_into_plan(
    opts: &FastPathOptions,
    plan: &mut Plan,
    lockfile_raw: &mut String,
    entries: &BTreeMap<Integrity, StoreEntry>,
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
    argv: &[&str],
    cached: impl Fn(&str) -> Option<Integrity>,
) -> Result<BundlePlan, FastPathError> {
    if plan.is_linked() {
        return Ok(BundlePlan::Ready {
            replaces_locked: false,
        });
    }
    let listed: BTreeSet<&str> = plan
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            PlannedNodeKind::Bundled { bundler, .. } => Some(bundler.as_str()),
            _ => None,
        })
        .collect();
    let mut bundler_dirs: BTreeMap<&str, &Path> = BTreeMap::new();
    for node in &plan.nodes {
        if node.has_bundle_dependencies
            && !listed.contains(node.path.as_str())
            && let PlannedNodeKind::Package { integrity, .. } = &node.kind
            && let Some(entry) = entries.get(&Integrity::parse(integrity)?)
        {
            bundler_dirs.insert(node.path.as_str(), entry.path());
        }
    }
    if bundler_dirs.is_empty() {
        return Ok(BundlePlan::Ready {
            replaces_locked: false,
        });
    }
    let (synthesized, uncounted, unpacked, missing, replaced) = match synthesize_omitted_bundles(
        plan,
        lockfile_raw,
        &bundler_dirs,
        opts.post_resolve() || plan.is_resolved_here(),
        config,
    ) {
        Synthesis::Unchanged => {
            return Ok(BundlePlan::Ready {
                replaces_locked: false,
            });
        }
        Synthesis::Fallback(reason) => return Ok(BundlePlan::Fallback(reason)),
        Synthesis::Lockfile {
            raw,
            uncounted,
            unpacked,
            missing_from_bundles,
            replaced,
        } => (raw, uncounted, unpacked, missing_from_bundles, replaced),
    };
    let skipped = plan.skipped_while_unpacking(config);
    let mut replanned = match evaluate_lockfile_raw(
        &opts.cwd,
        "ci",
        argv,
        config,
        manifests,
        &synthesized,
        &opts.env,
        opts.home.as_deref(),
        &opts.integrity_dirs(),
        skipped.as_ref(),
        &unpacked,
        plan.resolved_here
            .as_ref()
            .map(|resolved| &resolved.extraneous),
    ) {
        Ok(replanned) => replanned,
        Err(reason) => {
            return Ok(BundlePlan::Fallback(format!(
                "{BUNDLED_MISMATCH_REASON}: lockfile with the omitted bundled packages is \
                 ineligible: {reason}"
            )));
        }
    };
    if !uncounted.is_empty() {
        let mut needed = BTreeSet::new();
        for node in &mut replanned.nodes {
            let Some(spec) = uncounted.get(&node.path) else {
                continue;
            };
            let Some(integrity) = opts
                .resolved_lockfile
                .as_ref()
                .and_then(|r| r.bundle_integrities.get(spec))
                .map(|sri| Integrity::parse(sri))
                .transpose()?
                .or_else(|| plan.is_resolved_here().then(|| cached(spec)).flatten())
            else {
                needed.insert(spec.clone());
                continue;
            };
            if let PlannedNodeKind::Bundled { bundler } = &node.kind
                && let Some(source) = bundler_dirs.get(bundler.as_str())
            {
                plan.unpack_skips
                    .bundle_sources
                    .insert(bundler.clone(), source.to_path_buf());
            }
            node.in_bundle = false;
            plan.unpack_skips
                .registry_copies
                .insert(node.path.clone(), integrity);
        }
        if !needed.is_empty() {
            return Ok(BundlePlan::Fetch(needed.into_iter().collect()));
        }
    }
    let replaces_locked = !replaced.is_empty();
    plan.leave_out_replaced(replaced);
    let index: BTreeMap<String, usize> = plan
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, node)| (node.path.clone(), idx))
        .collect();
    let mut bundled: Vec<PlannedNode> = Vec::new();
    plan.recomputed.add_bundled(replanned.recomputed);
    plan.funding = replanned.funding;
    plan.funding_with_listed_skips = replanned.funding_with_listed_skips;
    for node in replanned.nodes {
        if let Some(existing) = index
            .get(&node.path)
            .and_then(|&idx| plan.nodes.get_mut(idx))
        {
            existing.optional_set = node.optional_set;
        } else if matches!(node.kind, PlannedNodeKind::Bundled { .. }) {
            bundled.push(node);
        }
    }
    if opts.debug {
        debug_log(format_args!(
            "[npm-reflink] bundled packages missing from the lockfile: added {} from Store \
             Entries",
            bundled.len()
        ));
    }
    let (left_out, installed): (Vec<_>, Vec<_>) = std::mem::take(&mut plan.nodes)
        .into_iter()
        .partition(|node| missing.contains(&node.path) && !node.has_bundle_dependencies);
    let bundlers = installed
        .iter()
        .filter(|node| missing.contains(&node.path))
        .map(|node| node.path.clone());
    plan.unpack_skips.missing_bundlers.extend(bundlers);
    let left_out: Vec<String> = left_out.into_iter().map(|node| node.path).collect();
    plan.nodes = installed;
    plan.skipped_parent_dirs.extend(left_out.iter().cloned());
    plan.missing_from_bundles.extend(left_out);
    plan.nodes.extend(bundled);
    plan.nodes.sort_by(|a, b| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    let marked_as_npm_does = if uncounted.is_empty() {
        Some(synthesized)
    } else {
        without_bundle_marks(&synthesized, &uncounted)
    };
    let Some(to_save) = marked_as_npm_does else {
        return Ok(BundlePlan::Fallback(format!(
            "{BUNDLED_MISMATCH_REASON}: the lockfile can't be marked as npm does"
        )));
    };
    let format = plan.lockfile_format(manifests);
    if let Err(why) = plan.save_with_bundles(&to_save, &format) {
        return Ok(BundlePlan::Fallback(format!(
            "{BUNDLED_MISMATCH_REASON}: {why}"
        )));
    }
    *lockfile_raw = to_save;
    Ok(BundlePlan::Ready { replaces_locked })
}

pub(crate) struct DiskBundledPkg {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) bins: BTreeMap<String, String>,
    pub(crate) has_install_script: bool,
    pub(crate) meta: BTreeMap<&'static str, serde_json::Value>,
}

const BUNDLED_META_KEYS: &[&str] = &[
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "bundleDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "deprecated",
    "workspaces",
];

pub(crate) fn is_truthy_meta_value(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64() != Some(0.0),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(arr) => !arr.is_empty(),
        serde_json::Value::Object(map) => !map.is_empty(),
    }
}

pub(crate) fn extract_shrinkwrap_pkg_meta(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<&'static str, serde_json::Value> {
    let mut out = BTreeMap::new();

    let raw_bundle = obj
        .get("bundleDependencies")
        .or_else(|| obj.get("bundledDependencies"));
    if let Some(bd) = raw_bundle {
        let mut names: Vec<String> = match bd {
            serde_json::Value::Bool(true) => obj
                .get("dependencies")
                .and_then(serde_json::Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default(),
            serde_json::Value::Array(arr) => arr
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect(),
            serde_json::Value::Object(map) => map.keys().cloned().collect(),
            _ => Vec::new(),
        };
        names.sort();
        names.dedup();
        if !names.is_empty() {
            out.insert(
                "bundleDependencies",
                serde_json::Value::Array(
                    names.into_iter().map(serde_json::Value::String).collect(),
                ),
            );
        }
    }

    if let Some(serde_json::Value::Object(deps)) = obj.get("dependencies") {
        let opt_deps = obj
            .get("optionalDependencies")
            .and_then(serde_json::Value::as_object);
        let filtered: serde_json::Map<String, serde_json::Value> = deps
            .iter()
            .filter(|(k, _)| opt_deps.is_none_or(|opt| !opt.contains_key(k.as_str())))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !filtered.is_empty() {
            out.insert("dependencies", serde_json::Value::Object(filtered));
        }
    }

    for &key in BUNDLED_META_KEYS {
        if key == "dependencies" || key == "bundleDependencies" {
            continue;
        }
        let Some(val) = obj.get(key) else {
            continue;
        };
        let normalized = match key {
            "license" => {
                if let Some(lic_type) = val
                    .as_object()
                    .and_then(|m| m.get("type"))
                    .filter(|v| is_truthy_meta_value(v))
                {
                    lic_type.clone()
                } else {
                    val.clone()
                }
            }
            "funding" => {
                if let Some(url) = val.as_str().filter(|s| !s.is_empty()) {
                    let mut m = serde_json::Map::new();
                    m.insert("url".to_owned(), serde_json::Value::String(url.to_owned()));
                    serde_json::Value::Object(m)
                } else {
                    val.clone()
                }
            }
            _ => val.clone(),
        };
        if is_truthy_meta_value(&normalized) {
            out.insert(key, normalized);
        }
    }

    out
}
