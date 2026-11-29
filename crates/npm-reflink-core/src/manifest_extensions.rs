//! Fallback for npm 12 manifest extensions: root `packageExtensions` and `.npm-extension.mjs` /
//! `.npm-extension.cjs` files.
//!
//! Both rewrite third-party manifests before Arborist reads their dependency edges, and `npm ci`
//! validates both against the lockfile (`lib/commands/ci.js#L95-L107`,
//! `lib/utils/validate-lockfile.js#L49-L126`, npm `v12.2.3`, commit
//! `cfd03796843cc9ae26c7034ab99bae6c002a4ba4`). The Fast-Path does not verify them, so any
//! extension state is ineligible:
//!
//! - Lockfile state (`packageExtensionsHash` / `npmExtensionHash` on the root entry, or
//!   `packageExtensionsApplied` / `npmExtensionApplied` on any entry) is ineligible on every npm
//!   version. npm 12 writes it only in `lockfileVersion: 4` lockfiles
//!   (`workspaces/arborist/lib/shrinkwrap.js#L1011-L1018`). npm 10 and 11 ignore it, but drop the
//!   per-package fields from the Hidden Lockfile (`pkgMetaKeys` in their `shrinkwrap.js`), which
//!   the Fast-Path would copy verbatim.
//! - Root `packageExtensions`, the `extension-file` config, and `.npm-extension` files are
//!   ineligible only when npm may read them (see [`NpmRuntime::reads_manifest_extensions`]).
//!   npm 10 and 11 never read them.

use std::{fs, io, path::Path};

use crate::{
    eligibility::{IneligibleReason, NpmConfig, NpmRuntime},
    lockfile::{Lockfile, ProjectManifests},
};

/// Default discovery filenames (`workspaces/arborist/lib/npm-extension.js#L16-L19`).
const EXTENSION_FILES: [&str; 2] = [".npm-extension.mjs", ".npm-extension.cjs"];

/// Returns [`IneligibleReason::ManifestExtension`] naming the first extension state found.
pub(crate) fn check_manifest_extensions(
    cwd: &Path,
    runtime: &NpmRuntime,
    config: &NpmConfig,
    lockfile: &Lockfile<'_>,
    manifests: &ProjectManifests<'_>,
) -> Result<(), IneligibleReason> {
    let fail = |detail: String| Err(IneligibleReason::ManifestExtension { detail });

    // npm 12 reads both hashes from `packages[""]` (`shrinkwrap.js#L528-L531`) and provenance from
    // every entry (`load-virtual.js#L246-L247`).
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

    if !runtime.reads_manifest_extensions() {
        return Ok(());
    }

    // Any value other than `undefined` is extension state, `{}` included, and `null` throws
    // `EEXTENSIONROOT` (`workspaces/arborist/lib/package-extensions.js#L180-L199`).
    if manifests.root.package_extensions.is_some() {
        return fail("the root `package.json` declares `packageExtensions`".to_owned());
    }

    // A configured `extension-file` replaces discovery and must name an existing file
    // (`npm-extension.js#L39-L52`). npm honors it only from project config and rejects it from
    // any other source with `ENPMEXTENSIONCONFIG` (`lib/npm.js#L121-L132`).
    if let Some((source, value)) = config.extension_file_setting() {
        return fail(format!(
            "npm config `extension-file` is set to `{value}` in {source} config"
        ));
    }

    // `npm ci` hashes the root file even under `ignore-extension` or `ignore-scripts`
    // (`ci.js#L68-L71, L98-L107`), so neither config makes a present file eligible.
    if let Some(detail) = find_extension_file(cwd) {
        return fail(format!("{detail} at the project root"));
    }

    // npm 12 warns about a workspace's own extension file, which only the root may have
    // (`build-ideal-tree.js#L357-L369`).
    for ws in manifests.workspaces.keys() {
        if let Some(detail) = find_extension_file(&cwd.join(ws)) {
            return fail(format!(
                "{detail} in workspace `{ws}`, which npm warns about"
            ));
        }
    }

    Ok(())
}

/// Describes the first default extension filename present in `dir`.
///
/// Any directory entry counts, including a dangling symlink or a directory, and so does an entry
/// that cannot be checked. npm skips only a missing file (`npm-extension.js#L24-L34`).
fn find_extension_file(dir: &Path) -> Option<String> {
    EXTENSION_FILES
        .iter()
        .find_map(|name| match fs::symlink_metadata(dir.join(name)) {
            Ok(_) => Some(format!("`{name}` is present")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => Some(format!("`{name}` cannot be checked ({err})")),
        })
}
