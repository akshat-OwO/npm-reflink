use super::*;
use crate::{
    overrides::{
        OverriddenEdges, OverrideRuntime, VerifiedOverrides, WorkspaceOverrideMode,
        verify_root_overrides,
    },
    yarn_lock::npm_updates_yarn_lock,
};

#[allow(
    clippy::too_many_arguments,
    reason = "the parsed project inputs that decide which override npm applies"
)]
pub(super) fn verified_overrides(
    lockfile: &Lockfile<'_>,
    packages: &Packages<'_>,
    manifests: &ProjectManifests<'_>,
    workspace_paths: &BTreeSet<String>,
    cmd: InstallCommand,
    effective: &EffectiveConfig,
    config: &NpmConfig,
    cwd: Option<&Path>,
    resolved_by_npm: bool,
) -> Result<VerifiedOverrides, IneligibleReason> {
    let workspace_mode = if manifests.root.overrides.is_some() && !workspace_paths.is_empty() {
        config.workspace_override_mode()
    } else {
        WorkspaceOverrideMode::Conservative
    };
    let verified = verify_root_overrides(
        packages,
        &lockfile.package_order,
        &manifests.root,
        workspace_paths,
        effective.legacy_peer_deps,
        OverrideRuntime {
            conflict_mode: config.override_conflict_mode,
            matches_raw_spec: config.override_matches_raw_spec,
            workspace_mode,
        },
        resolved_by_npm,
    )?;
    if let Some((from, name)) = chosen_by_load_order(&verified.overridden)
        && cwd.is_some_and(|cwd| npm_updates_yarn_lock(cwd, cmd, effective.install_strategy))
    {
        return Err(IneligibleReason::UnsupportedOverride {
            detail: format!(
                "nested overrides give `{from}`'s dependency `{name}` different ranges, and the \
                 order in which npm loads the tree decides which one it writes to `yarn.lock`"
            ),
        });
    }
    Ok(verified)
}

fn chosen_by_load_order(overridden: &OverriddenEdges) -> Option<&(String, String)> {
    overridden
        .iter()
        .find_map(|(edge, spec)| spec.is_none().then_some(edge))
}
