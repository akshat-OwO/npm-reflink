use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use crate::{
    eligibility::{
        AllReasons, Eligibility, IneligibleReason, NpmRuntime, Plan, ReasonSink,
        UnplannedScriptEntry, evaluate_dir_collect, node_modules_depth,
    },
    fast_path::{
        ROOT_LIFECYCLE_SCRIPT_REASON, ROOT_PREINSTALL_REASON, WORKSPACE_ALLOW_SCRIPTS_REASON,
        linked_folders::is_linked_folder,
        noop::root_has_project_scripts,
        options::FastPathOptions,
        result::{FastPathResult, FastPathStatus},
        scripts::{edge_name, script_package_for_node},
    },
    lockfile::ProjectManifests,
    policy::{Decision, Policy, ScriptPackage, ScriptPolicy},
};

pub fn all_reasons(opts: &FastPathOptions) -> Vec<IneligibleReason> {
    all_reasons_skipping(opts, &BTreeSet::new())
}

pub(crate) fn all_reasons_skipping(
    opts: &FastPathOptions,
    owned: &BTreeSet<String>,
) -> Vec<IneligibleReason> {
    let (mut sink, evaluated) = evaluate_dir_collect(
        &opts.cwd,
        opts.command.as_deref(),
        &opts.npm_argv,
        opts.platform.clone(),
        &opts.env,
        opts.home.as_deref(),
        opts.runtime.as_ref(),
        &opts.integrity_dirs(),
        owned,
    );
    if let (Some(config), Some(manifests)) = (&evaluated.config, &evaluated.manifests) {
        let argv_refs: Vec<&str> = evaluated.argv.iter().map(String::as_str).collect();
        let npm_major = effective_npm_major(opts);
        let policy = ScriptPolicy::resolve(npm_major, &manifests.root, config, &argv_refs);
        let _ = check_script_policy_preflight(&mut sink, opts, &policy, manifests, None, npm_major);
        if let Eligibility::Eligible(plan) = &evaluated.decision {
            let unplanned = std::mem::take(&mut sink.unplanned_scripts);
            check_strict_allow_scripts_all(&mut sink, &policy, plan, &unplanned);
        }
    }
    sink.reasons
}

fn check_strict_allow_scripts_all(
    sink: &mut AllReasons,
    policy: &Policy,
    plan: &Plan,
    unplanned: &[UnplannedScriptEntry],
) {
    if !policy.strict_allow_scripts() {
        return;
    }
    let mut packages: Vec<ScriptPackage<'_>> = plan
        .nodes
        .iter()
        .filter(|node| node.mutable)
        .map(|node| script_package_for_node(plan, node))
        .chain(unplanned.iter().map(|entry| ScriptPackage {
            path: &entry.path,
            name: &entry.name,
            version: entry.version.as_deref(),
            resolved: entry.resolved.as_deref(),
            is_workspace: false,
            in_bundle: entry.in_bundle,
            has_install_script: true,
            edge_name: edge_name(plan, &entry.path),
        }))
        .collect();
    packages.sort_by(|a, b| {
        node_modules_depth(a.path)
            .cmp(&node_modules_depth(b.path))
            .then_with(|| a.path.cmp(b.path))
    });
    for pkg in &packages {
        if let Decision::Fallback(reason) = policy.decide(pkg) {
            let _ = sink.report(script_policy_reason(&reason, Some(pkg.path)));
        }
    }
}

pub(crate) fn effective_npm_major(opts: &FastPathOptions) -> u32 {
    opts.npm_major
        .or_else(|| opts.runtime.as_ref().and_then(NpmRuntime::npm_major))
        .unwrap_or(11)
}

fn script_policy_reason(code: &str, path: Option<&str>) -> IneligibleReason {
    IneligibleReason::ScriptPolicy {
        code: code.to_owned(),
        path: path.map(str::to_owned),
    }
}

pub(crate) fn check_script_policy_preflight<S: ReasonSink>(
    sink: &mut S,
    opts: &FastPathOptions,
    policy: &Policy,
    manifests: &ProjectManifests<'_>,
    plan: Option<&Plan>,
    npm_major: u32,
) -> Result<(), IneligibleReason> {
    if let Some(reason) = policy.fallback_reason() {
        sink.report(script_policy_reason(reason, None))?;
    }

    if policy.has_script_policy()
        && manifests
            .workspaces
            .values()
            .any(|ws| ws.allow_scripts.is_some())
    {
        sink.report(script_policy_reason(WORKSPACE_ALLOW_SCRIPTS_REASON, None))?;
    }

    if npm_major >= 12
        && !opts.post_resolve()
        && !policy.ignore_scripts()
        && manifests.root.has_preinstall_script()
    {
        sink.report(script_policy_reason(ROOT_PREINSTALL_REASON, None))?;
    }

    if opts.fallback_on_root_scripts
        && !policy.ignore_scripts()
        && root_has_project_scripts(&manifests.root, &opts.cwd)
    {
        sink.report(script_policy_reason(ROOT_LIFECYCLE_SCRIPT_REASON, None))?;
    }

    if let Some(plan) = plan
        && policy.strict_allow_scripts()
    {
        for node in &plan.nodes {
            if node.mutable
                && let Decision::Fallback(reason) =
                    policy.decide(&script_package_for_node(plan, node))
            {
                sink.report(script_policy_reason(&reason, Some(&node.path)))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn fill_store_integrity(
    linked: &mut crate::linked::LinkedPlanMeta,
    manifest_integrity: &BTreeMap<String, String>,
) {
    linked.store_integrity = linked
        .source_lockfile_paths
        .iter()
        .filter_map(|(location, source)| {
            Some((location.clone(), manifest_integrity.get(source)?.clone()))
        })
        .collect();
}

pub(crate) fn post_resolve_noop_declines(opts: &FastPathOptions, res: &FastPathResult) -> bool {
    opts.post_resolve() && res.status == FastPathStatus::Noop && noop_runs_scripts(res)
}

pub(crate) fn noop_runs_scripts(res: &FastPathResult) -> bool {
    !res.scripts.is_empty() || !res.script_plan.is_empty() || !res.bin_phases.is_empty()
}

pub(crate) fn can_commit_plan_safely(
    cwd: &Path,
    plan: &Plan,
    manifests: &crate::lockfile::ProjectManifests<'_>,
    required_nm_roots: &BTreeSet<String>,
) -> bool {
    let mut known_ws_nm_roots: BTreeSet<String> = BTreeSet::new();
    for ws_rel in manifests.workspaces.keys() {
        if !is_safe_workspace_rel(ws_rel) {
            return false;
        }
        if !cwd.join(ws_rel).is_dir() {
            return false;
        }
        known_ws_nm_roots.insert(format!("{ws_rel}/node_modules"));
    }

    for nm_rel in required_nm_roots {
        if nm_rel == "node_modules" {
            continue;
        }
        if known_ws_nm_roots.contains(nm_rel) {
            continue;
        }
        let is_linked = nm_rel.strip_suffix("/node_modules").is_some_and(|folder| {
            is_safe_workspace_rel(folder)
                && is_linked_folder(plan, folder)
                && is_folder_or_missing(&cwd.join(folder))
        });
        if !is_linked {
            return false;
        }
    }

    for node in &plan.nodes {
        let covered = required_nm_roots.iter().any(|nm_rel| {
            node.path == *nm_rel
                || node
                    .path
                    .strip_prefix(nm_rel.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if !covered {
            return false;
        }
    }

    true
}

fn is_folder_or_missing(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(_) => {
            fs::symlink_metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        }
    }
}

fn is_safe_workspace_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg != "node_modules")
}
