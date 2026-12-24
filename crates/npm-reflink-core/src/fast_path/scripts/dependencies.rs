use crate::{
    eligibility::{NpmConfig, Plan},
    fast_path::result::FastPathStatus,
    lockfile::Lockfile,
};

pub(crate) fn npm_counts_as_changed(
    plan: &Plan,
    config: &NpmConfig,
    lockfile_raw: &str,
    status: FastPathStatus,
) -> bool {
    match status {
        FastPathStatus::Done if !plan.nodes.is_empty() => true,
        FastPathStatus::Done | FastPathStatus::Noop => {
            npm_adds_unlinked_workspaces(plan)
                || npm_adds_left_out_packages(plan, config, lockfile_raw, status)
        }
        _ => false,
    }
}

fn npm_adds_unlinked_workspaces(plan: &Plan) -> bool {
    plan.linked.as_ref().is_some_and(|linked| {
        linked
            .workspaces
            .values()
            .any(|workspace| !workspace.declared_at_root)
    })
}

fn npm_adds_left_out_packages(
    plan: &Plan,
    config: &NpmConfig,
    lockfile_raw: &str,
    status: FastPathStatus,
) -> bool {
    let adds_omitted = !plan.omitted.is_empty() && config.unpacks_before_omitting();
    let adds_skipped = !plan.inert.is_empty()
        && plan.skipped_while_unpacking(config).is_some()
        && (status == FastPathStatus::Done || !config.lists_skipped_packages());
    if !adds_omitted && !adds_skipped {
        return false;
    }
    let lockfile = Lockfile::parse(lockfile_raw).ok();
    let is_bundled = |location: &str| {
        lockfile
            .as_ref()
            .and_then(|lockfile| lockfile.packages.as_ref()?.get(location))
            .is_some_and(|entry| entry.in_bundle)
    };
    let omitted = plan.omitted.iter().filter(|_| adds_omitted);
    let skipped = plan.inert.iter().filter(|_| adds_skipped);
    omitted.chain(skipped).any(|loc| !is_bundled(loc))
}
