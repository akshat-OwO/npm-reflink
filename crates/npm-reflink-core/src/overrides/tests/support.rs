use super::*;

pub(super) fn hoisted_tree() -> Value {
    json!({
        "": { "name": "root", "dependencies": { "a": "^1", "b": "^1" } },
        "node_modules/a": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/b": { "version": "1.0.0", "dependencies": { "c": "^1" } },
        "node_modules/c": { "version": "1.5.0", "dependencies": { "d": "^1" } },
        "node_modules/d": { "version": "1.0.0" },
    })
}

pub(super) fn verify_with(
    packages: &Value,
    overrides: Value,
    workspaces: &[&str],
) -> Result<(), IneligibleReason> {
    verify_raw(packages, &overrides.to_string(), workspaces)
}

pub(super) fn verify_raw_with_runtime(
    packages_json: &str,
    overrides: &str,
    workspaces: &[&str],
    runtime: OverrideRuntime,
) -> Result<(), IneligibleReason> {
    overridden_edges(packages_json, overrides, workspaces, runtime).map(|_| ())
}

pub(super) fn overridden_edges(
    packages_json: &str,
    overrides: &str,
    workspaces: &[&str],
    runtime: OverrideRuntime,
) -> Result<OverriddenEdges, IneligibleReason> {
    verified_overrides(packages_json, overrides, workspaces, runtime)
        .map(|verified| verified.overridden)
}

pub(super) fn verified_overrides(
    packages_json: &str,
    overrides: &str,
    workspaces: &[&str],
    runtime: OverrideRuntime,
) -> Result<VerifiedOverrides, IneligibleReason> {
    verified_overrides_after(packages_json, overrides, workspaces, runtime, false)
}

pub(super) fn verified_overrides_after(
    packages_json: &str,
    overrides: &str,
    workspaces: &[&str],
    runtime: OverrideRuntime,
    resolved_by_npm: bool,
) -> Result<VerifiedOverrides, IneligibleReason> {
    let lock = format!(r#"{{ "lockfileVersion": 3, "packages": {packages_json} }}"#);
    let lock = Lockfile::parse(&lock).unwrap();
    let packages = lock.packages.as_ref().unwrap();
    let deps = json!({
        "dependencies": packages[""].dependencies,
        "devDependencies": packages[""].dev_dependencies,
    })
    .to_string();
    let manifest_json = format!(
        "{}, \"overrides\": {overrides} }}",
        deps.strip_suffix('}').unwrap()
    );
    let manifest: Manifest<'_> = serde_json::from_str(&manifest_json).unwrap();
    let workspace_paths = workspaces.iter().map(|w| (*w).to_owned()).collect();
    verify_root_overrides(
        packages,
        &lock.package_order,
        &manifest,
        &workspace_paths,
        false,
        runtime,
        resolved_by_npm,
    )
    .and_then(|verified| match verified.rejected.first() {
        Some(edge) => Err(edge.reason.clone()),
        None => Ok(verified),
    })
}

pub(super) fn verify_raw_with_mode(
    packages: &Value,
    overrides: &str,
    workspaces: &[&str],
    conflict_mode: OverrideConflictMode,
) -> Result<(), IneligibleReason> {
    verify_raw_with_runtime(
        &packages.to_string(),
        overrides,
        workspaces,
        OverrideRuntime {
            conflict_mode,
            matches_raw_spec: false,
            workspace_mode: WorkspaceOverrideMode::Conservative,
        },
    )
}

pub(super) fn verify_raw(
    packages: &Value,
    overrides: &str,
    workspaces: &[&str],
) -> Result<(), IneligibleReason> {
    verify_raw_with_mode(
        packages,
        overrides,
        workspaces,
        OverrideConflictMode::Semantic,
    )
}

pub(super) fn verify(overrides: Value) -> Result<(), IneligibleReason> {
    verify_with(&hoisted_tree(), overrides, &[])
}

pub(super) fn not_satisfied_at(result: Result<(), IneligibleReason>) -> (String, String) {
    match result {
        Err(IneligibleReason::OverrideNotSatisfied { from, spec, .. }) => (from, spec),
        other => panic!("expected OverrideNotSatisfied, got {other:?}"),
    }
}

pub(super) fn assert_unsupported(result: Result<(), IneligibleReason>, needle: &str) {
    match result {
        Err(IneligibleReason::UnsupportedOverride { detail }) => {
            assert!(detail.contains(needle), "{detail:?} lacks {needle:?}");
        }
        other => panic!("expected UnsupportedOverride containing {needle:?}, got {other:?}"),
    }
}
