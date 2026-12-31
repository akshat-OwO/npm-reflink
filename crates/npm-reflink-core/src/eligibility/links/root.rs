use super::*;
use crate::ideal_tree::{FlagWalk, LazyFlagGraph};

pub(in crate::eligibility) fn omitted_root_links<'a>(
    effective: &EffectiveConfig,
    recalculation: &FlagRecalculation<'_>,
    root: &Manifest<'_>,
    cwd: Option<&Path>,
    packages: &'a Packages<'a>,
    flag_graph: &LazyFlagGraph<'_, '_>,
) -> Result<BTreeSet<&'a str>, IneligibleReason> {
    let links_to_the_root: Vec<&str> = packages
        .iter()
        .filter(|(_, entry)| entry.link && entry.resolved.as_deref() == Some(""))
        .map(|(loc, _)| loc.as_ref())
        .collect();
    let npm_reuses_the_loaded_tree =
        !recalculation.is_final_tree() && recalculation.happens() == Some(false);
    if links_to_the_root.is_empty() || npm_reuses_the_loaded_tree {
        return Ok(BTreeSet::new());
    }
    let root_gets_the_flags = recalculation.walk() != FlagWalk::Queue;
    let optional_links_fall_back =
        root_gets_the_flags || npm_runs_the_scripts_of_links(effective, root, cwd);
    if effective.omit.is_empty() && !optional_links_fall_back {
        return Ok(BTreeSet::new());
    }
    let graph = flag_graph();
    let flags = graph.calc(FlagWalk::Queue);
    let mut omitted = BTreeSet::new();
    for loc in links_to_the_root {
        let Some(at) = graph.index_of(loc) else {
            continue;
        };
        let is_omitted = should_omit_flags(flags[at], &effective.omit);
        if is_omitted && !root_gets_the_flags {
            omitted.insert(loc);
        } else if is_omitted || (flags[at].optional && optional_links_fall_back) {
            return Err(IneligibleReason::NonWorkspaceLink {
                path: loc.to_owned(),
                target: String::new(),
            });
        }
    }
    Ok(omitted)
}

fn npm_runs_the_scripts_of_links(
    effective: &EffectiveConfig,
    root: &Manifest<'_>,
    cwd: Option<&Path>,
) -> bool {
    let policy_allows_them = effective.dangerously_allow_all_scripts
        || effective.npm_major.is_none_or(|major| major < 12);
    !effective.ignore_scripts
        && policy_allows_them
        && cwd.is_none_or(|cwd| !root.resolve_install_scripts(cwd, true).is_empty())
}

pub(super) fn validate_root_link(
    ctx: &PlanContext<'_>,
    loc_str: &str,
) -> Result<ValidNonWsLink, IneligibleReason> {
    let reject = || IneligibleReason::NonWorkspaceLink {
        path: loc_str.to_owned(),
        target: String::new(),
    };
    let root = &ctx.manifests.root;
    if !is_inside_node_modules(loc_str)
        || ctx.effective.install_strategy == InstallStrategy::Linked
        || !every_edge_accepts_the_root(ctx, loc_str)
    {
        return Err(reject());
    }
    check_directory_allowed(loc_str, "", ctx.effective, ctx.graph, ctx.workspace_paths)?;
    if root.has_bundle_dependencies() {
        return Err(IneligibleReason::BundledDependency {
            path: loc_str.to_owned(),
            detail: "npm rebuilds the root's `bundleDependencies` through its link to the root"
                .to_owned(),
        });
    }
    let bins = root.normalized_bins(None);
    let bin_dir_step = || ctx.config.top_bin_dir_step();
    if bins.is_empty()
        && workspace_declares_bin_at(root, ctx.manifests, ctx.cwd, "", &bin_dir_step) != Some(false)
    {
        return Err(reject());
    }
    Ok(ValidNonWsLink {
        bins,
        has_manifest_bin: false,
    })
}

fn every_edge_accepts_the_root(ctx: &PlanContext<'_>, loc_str: &str) -> bool {
    let Some(link) = ctx.packages.keys().position(|loc| loc == loc_str) else {
        return false;
    };
    let edges = ctx
        .packages
        .keys()
        .zip(&ctx.graph.raw_edges)
        .flat_map(|(from, edges)| edges.iter().map(move |edge| (from.as_ref(), edge)))
        .filter(|(_, edge)| edge.to == link);
    let mut names_the_folder = false;
    for (from, edge) in edges {
        if let Some(folder) = folder_spec_path(edge.spec) {
            if !leads_to_the_root(ctx.cwd, from, folder) {
                return false;
            }
            names_the_folder = true;
        } else if !version_satisfies(ctx.manifests.root.version.as_deref(), edge.spec) {
            return false;
        }
    }
    names_the_folder
}

fn folder_spec_path(spec: &str) -> Option<&str> {
    let spec = spec.trim();
    parse_dir_spec_path(spec).or_else(|| {
        spec.split('/')
            .all(|segment| matches!(segment, "" | "." | ".."))
            .then_some(spec)
            .filter(|spec| spec.starts_with('.'))
    })
}

fn leads_to_the_root(cwd: Option<&Path>, from: &str, folder: &str) -> bool {
    if resolve_relpath_from(from, folder).is_none_or(|reached| !is_project_root(&reached)) {
        return false;
    }
    is_project_root(from)
        || cwd.is_some_and(|cwd| {
            fs::canonicalize(cwd.join(from).join(folder))
                .is_ok_and(|reached| fs::canonicalize(cwd).is_ok_and(|root| reached == root))
        })
}

fn version_satisfies(version: Option<&str>, spec: &str) -> bool {
    if is_non_registry_spec(spec) {
        return false;
    }
    if spec.trim() == "*" {
        return true;
    }
    version
        .and_then(npm_semver::Version::parse)
        .zip(npm_semver::Range::parse(spec))
        .is_some_and(|(version, range)| range.test(&version))
}
