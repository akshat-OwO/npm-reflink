use std::{fs, io, path::Path};

use crate::{
    eligibility::{IneligibleReason, NpmConfig, NpmRuntime},
    lockfile::{Lockfile, ProjectManifests},
};

const EXTENSION_FILES: [&str; 2] = [".npm-extension.mjs", ".npm-extension.cjs"];

pub(crate) fn check_manifest_extensions(
    cwd: &Path,
    runtime: &NpmRuntime,
    config: &NpmConfig,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
) -> Result<(), IneligibleReason> {
    let fail = |detail: String| Err(IneligibleReason::ManifestExtension { detail });

    for (loc, entry) in lockfile.packages.iter().flatten() {
        let fields = [
            (
                "packageExtensionsHash",
                entry.package_extensions_hash.is_some(),
            ),
            ("npmExtensionHash", entry.npm_extension_hash.is_some()),
            (
                "packageExtensionsApplied",
                entry.package_extensions_applied.is_some(),
            ),
            ("npmExtensionApplied", entry.npm_extension_applied.is_some()),
        ];
        if let Some((field, _)) = fields.iter().find(|(_, present)| *present) {
            let entry_name = if loc.is_empty() {
                "the lockfile root entry".to_owned()
            } else {
                format!("lockfile entry `{loc}`")
            };
            return fail(format!("{entry_name} records `{field}`"));
        }
    }

    check_project_extensions(cwd, runtime, config, manifests)
}

pub(crate) fn check_project_extensions(
    cwd: &Path,
    runtime: &NpmRuntime,
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
) -> Result<(), IneligibleReason> {
    let fail = |detail: String| Err(IneligibleReason::ManifestExtension { detail });

    if !runtime.reads_manifest_extensions() {
        return Ok(());
    }

    if manifests.root.package_extensions.is_some() {
        return fail("the root `package.json` declares `packageExtensions`".to_owned());
    }

    if let Some((source, value)) = config.extension_file_setting() {
        return fail(format!(
            "npm config `extension-file` is set to `{value}` in {source} config"
        ));
    }

    if let Some(detail) = find_extension_file(cwd) {
        return fail(format!("{detail} at the project root"));
    }

    for ws in manifests.workspaces.keys() {
        if let Some(detail) = find_extension_file(&cwd.join(ws)) {
            return fail(format!(
                "{detail} in workspace `{ws}`, which npm warns about"
            ));
        }
    }

    Ok(())
}

fn find_extension_file(dir: &Path) -> Option<String> {
    EXTENSION_FILES
        .iter()
        .find_map(|name| match fs::symlink_metadata(dir.join(name)) {
            Ok(_) => Some(format!("`{name}` is present")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => Some(format!("`{name}` cannot be checked ({err})")),
        })
}
