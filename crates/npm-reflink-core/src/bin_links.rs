//! Executable `.bin` symlink creation and target fixing mirroring `npm/bin-links` (`v6.0.2`,
//! commit `023399ca5c0de380f21076c88c95d8a58f6f77af`), `@npmcli/arborist` `v9.9.2`
//! (`npm/cli` `v11.20.0`, commit `d12b9434dd010b5fb7044c3cc149cdda317813f8`), and
//! `@isaacs/string-locale-compare` `v1.1.0`.
//!
//! Rules mirrored:
//! - Regular dependency nodes link bins before workspace link nodes (`rebuild.js#L56-L74, L103-L140`).
//! - Within each pass, nodes are sorted by `(depth, Intl.Collator('en').compare(a.path, b.path))`
//!   (`rebuild.js#L6, L18, L389`, `@isaacs/string-locale-compare` `index.js#L5-L8`).
//! - First package claiming a `.bin/<name>` destination wins (`bin-links/lib/link-gently.js#L30-L39`).
//! - An `npm install` over an up-to-date tree rebuilds only links (`reify.js` `[_build]`), which
//!   claim their `.bin` entries again with `force` (see [`plan_rebuilt_link_bins`]).
//! - Bin targets are relative symlinks from `<nm>/.bin/<name>` to `<node_path>/<target>`
//!   (`bin-links/lib/link-bins.js#L12-L17`, `bin-links/lib/bin-target.js`).
//! - Targets escaping their package root are rejected.
//! - Missing target files are skipped (`bin-links/lib/link-gently.js#L46-L52`).
//! - Linked targets are marked executable and Windows CRLF shebang lines (`#!...\r\n`) are
//!   normalized to LF (`bin-links/lib/fix-bin.js`), breaking hardlinks before writing or chmodding
//!   so immutable Package Store entries are never mutated.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read as _},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind, node_modules_depth},
    hidden_lockfile::{en_locale_cmp, join_posix, split_nm_dir_and_entry},
    umask::Umask,
};

static BIN_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Errors returned while planning or materializing `.bin` links.
#[derive(Debug, Error)]
pub enum BinLinksError {
    /// A package declared a bin name or relative target that attempts to escape its package root.
    #[error("unsafe bin `{bin_name}` -> `{target}` in package `{package}`: {reason}")]
    UnsafeTarget {
        package: String,
        bin_name: String,
        target: String,
        reason: String,
    },

    /// A filesystem operation failed while linking or fixing an executable bin target.
    #[error("bin-link filesystem operation `{operation}` failed on `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Deterministic specification of a single `.bin` symlink to create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedBinLink {
    /// POSIX relative path of the symlink from the project root (e.g. `node_modules/.bin/tsc`).
    pub link_rel_path: String,
    /// POSIX relative path of the `.bin` directory (e.g. `node_modules/.bin`).
    pub bin_dir_rel: String,
    /// Relative symlink target stored in the symlink (e.g. `../typescript/bin/tsc`).
    pub symlink_target: String,
    /// POSIX relative path of the owning package or link node (e.g. `node_modules/@demo/pkg-a`).
    pub node_path: String,
    /// Normalized target file path relative to the package root (e.g. `bin/cli.js`).
    pub target_rel_in_pkg: String,
    /// When the owning node is a workspace link, its workspace target directory relative to `cwd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_target: Option<String>,
    /// When the owning node is a linked-strategy store link (`isStoreLink`), the materialized
    /// store package path inside `node_modules/.store/...` relative to `cwd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_target: Option<String>,
}

impl PlannedBinLink {
    /// The package folder the bin target lives in, relative to `cwd`: a link's target, or the
    /// owning node itself.
    pub fn package_rel(&self) -> &str {
        match (&self.workspace_target, &self.store_target) {
            (Some(ws_rel), _) => ws_rel,
            (None, Some(store_rel)) => store_rel,
            (None, None) => &self.node_path,
        }
    }

    /// Whether npm links this bin in the links pass (a workspace link that isn't a store link,
    /// `rebuild.js` `linkNodes`) rather than the deps pass (packages and store links, including
    /// a store link to a workspace).
    pub fn in_links_pass(&self, plan: &Plan) -> bool {
        self.workspace_target.is_some() && !plan.is_store_link(&self.node_path)
    }

    /// The bin's target file under `cwd`, inside [`Self::package_rel`].
    pub fn target_path(&self, cwd: &Path) -> PathBuf {
        join_posix(
            &join_posix(cwd, self.package_rel()),
            &self.target_rel_in_pkg,
        )
    }

    /// Whether the `.bin` entry at `cwd` already points where this link would.
    pub fn is_in_place(&self, cwd: &Path) -> bool {
        fs::read_link(join_posix(cwd, &self.link_rel_path))
            .is_ok_and(|current| current == Path::new(&self.symlink_target))
    }
}

/// Computes the deterministic, conflict-resolved list of `.bin` symlinks for `plan`.
///
/// Mirrors `rebuild.js#L18, L56-L74, L103-L140, L379-L396` and
/// `bin-links/lib/link-gently.js#L30-L39`.
pub fn plan_bin_links(plan: &Plan) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, false, |_| true)
}

/// Computes the `.bin` links an in-place update leaves, where npm adds or replaces the packages
/// in `rebuilt` and keeps the rest.
///
/// `reify.js` `[_build]` rebuilds only the added and changed packages and the links the project
/// manages (`linkedFromRoot`). `bin-links` links them in `rebuild.js` order with the first
/// claimant winning, and with `force`, so a rebuilt package takes a `.bin` entry from a kept
/// package that claimed it earlier, even one that sorts first in [`plan_bin_links`].
pub fn plan_rebuild_bins(
    plan: &Plan,
    rebuilt: &BTreeSet<&str>,
) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, false, |node| {
        rebuilt.contains(node.path.as_str()) || matches!(node.kind, PlannedNodeKind::Link { .. })
    })
}

/// Computes the `.bin` links an `npm install` over an up-to-date tree leaves.
///
/// With nothing to add or change, `reify.js` `[_build]` rebuilds only the unchanged links the
/// project manages (`linkedFromRoot`): every workspace link, and under `install-strategy=linked`
/// every store link. It doesn't rebuild packages. `bin-links` links a non-top node's bins with
/// `force` (`index.js`), so these links claim their `.bin` entries again, in `rebuild.js` order
/// with the first claimant winning, and replace what a package claimed first in `npm ci`. For
/// example, a store package and its dependency both declaring a bin: `npm ci` links the package
/// that sorts first, and a repeat `npm install` the dependency, through its store link.
pub fn plan_rebuilt_link_bins(plan: &Plan) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    plan_bins_of(plan, true, |_| true)
}

fn plan_bins_of(
    plan: &Plan,
    links_only: bool,
    include: impl Fn(&PlannedNode) -> bool,
) -> Result<Vec<PlannedBinLink>, BinLinksError> {
    let mut dep_nodes: Vec<&PlannedNode> = Vec::new();
    let mut link_nodes: Vec<&PlannedNode> = Vec::new();

    for node in &plan.nodes {
        if plan.linked_bins(node).is_empty() || !include(node) {
            continue;
        }
        match node.kind {
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. } => {
                if !links_only {
                    dep_nodes.push(node);
                }
            }
            // Mirrors `rebuild.js#L178`: `--no-rebuild-bundle` skips adding `inDepBundle`
            // descendants to the build queue, so neither their `.bin` links nor their scripts run.
            PlannedNodeKind::Bundled { .. } => {
                if plan.rebuild_bundle && !links_only {
                    dep_nodes.push(node);
                }
            }
            PlannedNodeKind::Link { .. } => {
                // Mirrors `rebuild.js#L109-L122`: store links (`isStoreLink`) run in the `deps`
                // pass before workspace links (`linkNodes`).
                if plan.is_store_link(&node.path) {
                    dep_nodes.push(node);
                } else {
                    link_nodes.push(node);
                }
            }
        }
    }

    let cmp_nodes = |a: &&PlannedNode, b: &&PlannedNode| {
        node_modules_depth(&a.path)
            .cmp(&node_modules_depth(&b.path))
            .then_with(|| en_locale_cmp(&a.path, &b.path))
    };
    dep_nodes.sort_by(cmp_nodes);
    link_nodes.sort_by(cmp_nodes);

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut planned: Vec<PlannedBinLink> = Vec::new();

    for node in dep_nodes.into_iter().chain(link_nodes) {
        let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
            continue;
        };
        let bin_dir_rel = format!("{nm_dir}/.bin");
        let (workspace_target, store_target) = match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                if link_target.starts_with("node_modules/.store/") {
                    (None, Some(link_target.clone()))
                } else {
                    (Some(link_target.clone()), None)
                }
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => (None, None),
        };

        for (bin_name, target_rel) in plan.linked_bins(node) {
            validate_bin_name(&node.path, bin_name, target_rel)?;
            validate_bin_rel_target(&node.path, bin_name, target_rel)?;

            let link_rel_path = format!("{bin_dir_rel}/{bin_name}");
            // Mirrors `bin-links/lib/link-gently.js#L36-L39`: first claimant wins even if its
            // target file is later missing on disk.
            if !seen.insert(link_rel_path.clone()) {
                continue;
            }

            let logical_target = format!("{}/{target_rel}", node.path);
            let symlink_target = relative_posix_path(&bin_dir_rel, &logical_target);

            planned.push(PlannedBinLink {
                link_rel_path,
                bin_dir_rel: bin_dir_rel.clone(),
                symlink_target,
                node_path: node.path.clone(),
                target_rel_in_pkg: target_rel.clone(),
                workspace_target: workspace_target.clone(),
                store_target: store_target.clone(),
            });
        }
    }

    Ok(planned)
}

/// Materializes all planned `.bin` symlinks inside their respective staged `node_modules`
/// directories and runs `fix_bin` (`chmod +x` and CRLF shebang normalization) on each linked
/// target. `.bin` directories and bin targets get the modes npm derives from `umask`.
///
/// `staged_nm_roots` maps each logical top-level `node_modules` POSIX path (e.g. `"node_modules"`
/// or `"packages/pkg-b/node_modules"`) to its live sibling staging directory on disk.
pub fn materialize_bin_links(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    umask: Umask,
) -> Result<(), BinLinksError> {
    let planned = plan_bin_links(plan)?;
    let mut created_bin_dirs: BTreeSet<PathBuf> = BTreeSet::new();

    for bin in planned {
        let staged_link = resolve_in_staged(staged_nm_roots, &bin.link_rel_path)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.link_rel_path))?;
        let staged_bin_dir = resolve_in_staged(staged_nm_roots, &bin.bin_dir_rel)
            .ok_or_else(|| missing_staged_root_err(cwd, &bin.bin_dir_rel))?;

        let (pkg_root, target_abs) = match (&bin.workspace_target, &bin.store_target) {
            (Some(ws_rel), _) => {
                let root = join_posix(cwd, ws_rel);
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
            (None, Some(store_rel)) => {
                let root = resolve_in_staged(staged_nm_roots, store_rel)
                    .ok_or_else(|| missing_staged_root_err(cwd, store_rel))?;
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
            (None, None) => {
                let root = resolve_in_staged(staged_nm_roots, &bin.node_path)
                    .ok_or_else(|| missing_staged_root_err(cwd, &bin.node_path))?;
                let target = join_posix(&root, &bin.target_rel_in_pkg);
                (root, target)
            }
        };

        // Mirrors `bin-links/lib/link-gently.js#L46-L52`: missing target file is skipped silently.
        if !bin_target_exists(&pkg_root, &target_abs, &bin)? {
            continue;
        }

        // Create `.bin` directory lazily only when at least one valid bin is linked into it.
        if created_bin_dirs.insert(staged_bin_dir.clone()) {
            fs::create_dir_all(&staged_bin_dir).map_err(|source| BinLinksError::Io {
                operation: "create_dir_all",
                path: staged_bin_dir.clone(),
                source,
            })?;
            set_dir_mode(&staged_bin_dir, umask)?;
        }

        create_file_symlink(Path::new(&bin.symlink_target), &staged_link)?;
        fix_bin_target(&target_abs, umask)?;
    }

    Ok(())
}

/// Marks the registry manifest's bins of each package without a lockfile `resolved` executable,
/// as npm's extraction does for them, before any `.bin` link exists.
///
/// npm extracts such a package by manifest (`<name>@<version>`, pacote's `RegistryFetcher`), and
/// pacote marks every tarball file the registry manifest names as a bin executable
/// (`pacote/lib/fetcher.js` `#entryMode`, `util/is-package-bin.js`). A package with a `resolved`
/// URL is extracted without a manifest and keeps the tarball's modes, so its bins become
/// executable only where they win a `.bin` link ([`materialize_bin_links`]). Store Entries keep
/// the tarball's modes for both.
///
/// `manifest_bins` maps each such node's path to its registry manifest's bin targets, which
/// neither the lockfile nor the tarball's `package.json` need match. `umask` is the process umask
/// together with npm's `umask` config. A target hardlinked to the Package Store is replaced by a
/// private executable copy rather than `chmod`ed.
pub fn mark_manifest_bins_executable(
    cwd: &Path,
    plan: &Plan,
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    manifest_bins: &BTreeMap<String, BTreeSet<String>>,
    umask: Umask,
) -> Result<(), BinLinksError> {
    for node in &plan.nodes {
        let PlannedNodeKind::Package { resolved: None, .. } = &node.kind else {
            continue;
        };
        let Some(targets) = manifest_bins.get(&node.path).filter(|t| !t.is_empty()) else {
            continue;
        };
        let pkg_root = resolve_in_staged(staged_nm_roots, &node.path)
            .ok_or_else(|| missing_staged_root_err(cwd, &node.path))?;
        for target_rel in targets {
            // pacote matches tarball entry paths, which a Store Entry holds as regular files in
            // real directories.
            if let Some(target_abs) = regular_file_in_package(&pkg_root, target_rel) {
                ensure_executable_without_mutating_store(&target_abs, umask)?;
            }
        }
    }
    Ok(())
}

/// Returns `pkg_root/target_rel` when every component of the relative POSIX path `target_rel`
/// exists, none is a symlink, and the last is a regular file.
pub(crate) fn regular_file_in_package(pkg_root: &Path, target_rel: &str) -> Option<PathBuf> {
    let mut cur = pkg_root.to_path_buf();
    let mut parts = target_rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        cur.push(part);
        let meta = fs::symlink_metadata(&cur).ok()?;
        let wanted = if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if !wanted {
            return None;
        }
    }
    Some(cur)
}

/// Re-points `bins` in the live tree at `cwd`, as `bin-links` does with `force` at a rebuild's bin
/// phase, and returns how many changed. Mirrors `bin-links/lib/link-gently.js`: a link already
/// pointing at its target stays, anything else at its path is replaced, and a missing target file
/// is skipped. A replaced link's target is fixed as in [`materialize_bin_links`]. Each
/// replacement is an atomic rename, so the `.bin` entry never goes missing.
///
/// `bins` may come from the hook (`npm-reflink relink-bins`), so each one must be what
/// [`plan_bin_links`] would plan: a safe bin name and target, and the symlink text derived from
/// them.
pub fn relink_bins(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<usize, BinLinksError> {
    let mut relinked = 0;
    for bin in bins {
        if !needs_relink(cwd, bin)? {
            continue;
        }
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
        let link_abs = join_posix(cwd, &bin.link_rel_path);
        let bin_dir = join_posix(cwd, &bin.bin_dir_rel);
        if fs::symlink_metadata(&bin_dir).is_err() {
            fs::create_dir_all(&bin_dir).map_err(|source| BinLinksError::Io {
                operation: "create_dir_all",
                path: bin_dir.clone(),
                source,
            })?;
            set_dir_mode(&bin_dir, umask)?;
        }
        let seq = BIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = bin_dir.join(format!(".npm-reflink-bin-{}-{seq}", std::process::id()));
        create_file_symlink(Path::new(&bin.symlink_target), &tmp)?;
        if let Err(err) = fs::rename(&tmp, &link_abs) {
            // `rename` can't replace a directory; `link-gently` removes whatever is there.
            let replaced = fs::remove_dir_all(&link_abs).and_then(|()| fs::rename(&tmp, &link_abs));
            if replaced.is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(BinLinksError::Io {
                    operation: "rename",
                    path: link_abs,
                    source: err,
                });
            }
        }
        fix_bin_target(&target_abs, umask)?;
        relinked += 1;
    }
    Ok(relinked)
}

/// The bins of `bins` that [`relink_bins`] would link at `cwd` as it stands: each one whose target
/// file exists and whose `.bin` entry isn't already in place. An in-place update moves aside what
/// is at each one's path first, so it can put it back.
pub fn bins_to_relink<'a>(
    cwd: &Path,
    bins: &'a [PlannedBinLink],
) -> Result<Vec<&'a PlannedBinLink>, BinLinksError> {
    let mut pending = Vec::new();
    for bin in bins {
        if needs_relink(cwd, bin)? {
            pending.push(bin);
        }
    }
    Ok(pending)
}

/// Whether [`relink_bins`] links `bin` at `cwd`: it is a bin [`plan_bin_links`] would plan, its
/// target file exists, and its `.bin` entry isn't already in place.
fn needs_relink(cwd: &Path, bin: &PlannedBinLink) -> Result<bool, BinLinksError> {
    validate_relink(bin)?;
    let pkg_root = join_posix(cwd, bin.package_rel());
    let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
    Ok(bin_target_exists(&pkg_root, &target_abs, bin)? && !bin.is_in_place(cwd))
}

/// Fixes the target of each bin in `bins` that exists in the live tree at `cwd`, as `bin-links`
/// does when it links a package's bins: marks it executable and rewrites a Windows hashbang. An
/// in-place update calls it for the packages it materialized, whose links may already be in place
/// (so [`relink_bins`] leaves them, and their targets, alone).
pub fn fix_bin_targets(
    cwd: &Path,
    bins: &[PlannedBinLink],
    umask: Umask,
) -> Result<(), BinLinksError> {
    for bin in bins {
        let pkg_root = join_posix(cwd, bin.package_rel());
        let target_abs = join_posix(&pkg_root, &bin.target_rel_in_pkg);
        if bin_target_exists(&pkg_root, &target_abs, bin)? {
            fix_bin_target(&target_abs, umask)?;
        }
    }
    Ok(())
}

/// Rejects a bin link [`plan_bin_links`] would never plan: one whose paths leave `cwd`, whose
/// `.bin` entry isn't in its `.bin` directory, or whose symlink text isn't derived from its owner
/// and target.
fn validate_relink(bin: &PlannedBinLink) -> Result<(), BinLinksError> {
    let bin_name = bin
        .link_rel_path
        .strip_prefix(&bin.bin_dir_rel)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or_default();
    validate_bin_name(&bin.node_path, bin_name, &bin.target_rel_in_pkg)?;
    validate_bin_rel_target(&bin.node_path, bin_name, &bin.target_rel_in_pkg)?;
    let inside_cwd = |rel: &str| {
        !rel.is_empty()
            && Path::new(rel)
                .components()
                .all(|comp| matches!(comp, Component::Normal(_)))
    };
    let expected_target = relative_posix_path(
        &bin.bin_dir_rel,
        &format!("{}/{}", bin.node_path, bin.target_rel_in_pkg),
    );
    if !inside_cwd(&bin.bin_dir_rel)
        || !inside_cwd(&bin.node_path)
        || !inside_cwd(bin.package_rel())
        || bin.symlink_target != expected_target
    {
        return Err(BinLinksError::UnsafeTarget {
            package: bin.node_path.clone(),
            bin_name: bin_name.to_owned(),
            target: bin.target_rel_in_pkg.clone(),
            reason: format!(
                "`{}` -> `{}` is not a planned bin link",
                bin.link_rel_path, bin.symlink_target
            ),
        });
    }
    Ok(())
}

/// Whether `target_abs` exists (`bin-links` skips a bin whose target is missing), rejecting a
/// target that escapes `pkg_root` through symlinks.
fn bin_target_exists(
    pkg_root: &Path,
    target_abs: &Path,
    bin: &PlannedBinLink,
) -> Result<bool, BinLinksError> {
    match fs::symlink_metadata(target_abs) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(BinLinksError::Io {
                operation: "symlink_metadata",
                path: target_abs.to_path_buf(),
                source,
            });
        }
    }
    let canonical_pkg = fs::canonicalize(pkg_root).map_err(|source| BinLinksError::Io {
        operation: "canonicalize",
        path: pkg_root.to_path_buf(),
        source,
    })?;
    let canonical_target = match fs::canonicalize(target_abs) {
        Ok(path) => path,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(BinLinksError::Io {
                operation: "canonicalize",
                path: target_abs.to_path_buf(),
                source,
            });
        }
    };
    if !canonical_target.starts_with(&canonical_pkg) {
        return Err(BinLinksError::UnsafeTarget {
            package: bin.node_path.clone(),
            bin_name: bin
                .link_rel_path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned(),
            target: bin.target_rel_in_pkg.clone(),
            reason: format!(
                "resolved target `{}` escapes package root `{}`",
                canonical_target.display(),
                canonical_pkg.display()
            ),
        });
    }
    Ok(true)
}

/// Maps a logical POSIX path relative to `cwd` into the matching staged `node_modules` directory.
///
/// Returns `None` if `logical_rel` does not belong to any staged `node_modules` root, so callers
/// never accidentally write into a live workspace or project directory outside staging.
pub(crate) fn resolve_in_staged(
    staged_nm_roots: &BTreeMap<String, PathBuf>,
    logical_rel: &str,
) -> Option<PathBuf> {
    for (nm_rel, staged_root) in staged_nm_roots {
        if logical_rel == nm_rel {
            return Some(staged_root.clone());
        }
        if let Some(rest) = logical_rel
            .strip_prefix(nm_rel.as_str())
            .and_then(|s| s.strip_prefix('/'))
        {
            return Some(join_posix(staged_root, rest));
        }
    }
    None
}

fn missing_staged_root_err(cwd: &Path, logical_rel: &str) -> BinLinksError {
    BinLinksError::Io {
        operation: "resolve_in_staged",
        path: join_posix(cwd, logical_rel),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("no staged node_modules root covers `{logical_rel}`"),
        ),
    }
}

fn validate_bin_name(package: &str, bin_name: &str, target: &str) -> Result<(), BinLinksError> {
    if bin_name.is_empty()
        || bin_name == "."
        || bin_name == ".."
        || bin_name.contains(['/', '\\', '\0'])
    {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin name must be a single safe path segment".to_owned(),
        });
    }
    Ok(())
}

fn validate_bin_rel_target(
    package: &str,
    bin_name: &str,
    target: &str,
) -> Result<(), BinLinksError> {
    if target.is_empty() || target.contains('\0') {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin target is empty or contains NUL".to_owned(),
        });
    }
    let path = Path::new(target);
    let mut depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth = depth.saturating_add(1),
            Component::ParentDir => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| BinLinksError::UnsafeTarget {
                        package: package.to_owned(),
                        bin_name: bin_name.to_owned(),
                        target: target.to_owned(),
                        reason: "bin target climbs above package root".to_owned(),
                    })?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(BinLinksError::UnsafeTarget {
                    package: package.to_owned(),
                    bin_name: bin_name.to_owned(),
                    target: target.to_owned(),
                    reason: "bin target must be relative".to_owned(),
                });
            }
        }
    }
    if depth == 0 {
        return Err(BinLinksError::UnsafeTarget {
            package: package.to_owned(),
            bin_name: bin_name.to_owned(),
            target: target.to_owned(),
            reason: "bin target resolves to package root".to_owned(),
        });
    }
    Ok(())
}

/// Computes a POSIX relative path from `from_dir` to `to_path` (both POSIX paths relative to the
/// same root), mirroring `path.posix.relative(from_dir, to_path)`.
pub(crate) fn relative_posix_path(from_dir: &str, to_path: &str) -> String {
    let from_segs: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_segs: Vec<&str> = to_path.split('/').filter(|s| !s.is_empty()).collect();

    let common = from_segs
        .iter()
        .zip(to_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut out: Vec<&str> =
        Vec::with_capacity((from_segs.len() - common) + (to_segs.len() - common));
    out.extend(std::iter::repeat_n("..", from_segs.len() - common));
    out.extend_from_slice(&to_segs[common..]);
    out.join("/")
}

/// Mirrors `bin-links/lib/fix-bin.js`: sets the bin target to npm's executable mode
/// (`0o777 & !umask`) and strips `\r` from Windows CRLF shebang lines (`#!...\r\n`).
///
/// If the target is hardlinked to an immutable Package Store entry (`nlink > 1`), never modifies
/// or chmods the shared inode in place; instead atomically replaces the destination file with a
/// private copy if a modification is needed.
fn fix_bin_target(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    if is_windows_hashbang_file(path)? {
        rewrite_dos2unix_hashbang(path, umask)?;
        return Ok(());
    }

    ensure_executable_without_mutating_store(path, umask)
}

/// What [`relink_bins`] (through `fix_bin_target`) would do to an existing bin target file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinTargetFix {
    /// Leaves it as it is.
    None,
    /// Changes its mode in place; `mode` is its current mode (permission bits).
    Chmod { mode: u32 },
    /// Replaces it with a new file (a rewritten hashbang, or a private copy of a hardlinked
    /// file), leaving its current inode alone.
    Replace,
}

/// What `fix_bin_target` would do to the bin target at `path` under `umask`, without changing
/// it, so a caller can record what it needs to put the file back.
pub fn bin_target_fix(path: &Path, umask: Umask) -> Result<BinTargetFix, BinLinksError> {
    if is_windows_hashbang_file(path)? {
        return Ok(BinTargetFix::Replace);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let meta = fs::metadata(path).map_err(|source| BinLinksError::Io {
            operation: "metadata",
            path: path.to_path_buf(),
            source,
        })?;
        if !meta.is_file() {
            return Ok(BinTargetFix::None);
        }
        let mode = meta.permissions().mode();
        if meta.nlink() > 1 {
            return Ok(if mode & 0o111 == 0o111 {
                BinTargetFix::None
            } else {
                BinTargetFix::Replace
            });
        }
        if mode & 0o777 != umask.exec_mode() {
            return Ok(BinTargetFix::Chmod {
                mode: mode & 0o7777,
            });
        }
    }
    #[cfg(not(unix))]
    let _ = umask;
    Ok(BinTargetFix::None)
}

/// Mirrors `bin-links/lib/fix-bin.js#L11-L29` (`isWindowsHashBang` / `isWindowsHashbangFile`).
fn is_windows_hashbang_file(path: &Path) -> Result<bool, BinLinksError> {
    let Ok(mut file) = fs::File::open(path) else {
        return Ok(false);
    };
    let mut buf = [0u8; 2048];
    let n = match file.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return Ok(false),
    };
    let slice = &buf[..n];
    if slice.len() < 4 || slice[0] != b'#' || slice[1] != b'!' {
        return Ok(false);
    }
    let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') else {
        return Ok(false);
    };
    Ok(nl_pos >= 3 && slice[nl_pos - 1] == b'\r')
}

/// Mirrors `bin-links/lib/fix-bin.js#L31-L33` (`dos2Unix`): replaces the first `#!...\r\n` with
/// `#!...\n` via an atomic sibling write+rename (which also breaks any hardlink).
fn rewrite_dos2unix_hashbang(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    let mut bytes = fs::read(path).map_err(|source| BinLinksError::Io {
        operation: "read",
        path: path.to_path_buf(),
        source,
    })?;
    if bytes.starts_with(b"#!")
        && let Some(nl_pos) = bytes.iter().position(|&b| b == b'\n')
        && nl_pos >= 3
        && bytes[nl_pos - 1] == b'\r'
    {
        bytes.remove(nl_pos - 1);
    }
    atomic_replace_executable_file(path, &bytes, umask)
}

#[cfg(unix)]
fn ensure_executable_without_mutating_store(
    path: &Path,
    umask: Umask,
) -> Result<(), BinLinksError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let meta = fs::metadata(path).map_err(|source| BinLinksError::Io {
        operation: "metadata",
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Ok(());
    }

    let mode = meta.permissions().mode() & 0o777;
    if meta.nlink() > 1 {
        // Hardlinked to the read-only Package Store: never chmod the shared inode.
        // If already executable for everyone (`0o555`), keep the hardlink intact; otherwise break
        // it with a private executable copy.
        if mode & 0o111 == 0o111 {
            return Ok(());
        }
        let bytes = fs::read(path).map_err(|source| BinLinksError::Io {
            operation: "read",
            path: path.to_path_buf(),
            source,
        })?;
        return atomic_replace_executable_file(path, &bytes, umask);
    }

    let exec_mode = umask.exec_mode();
    if mode != exec_mode {
        fs::set_permissions(path, fs::Permissions::from_mode(exec_mode)).map_err(|source| {
            BinLinksError::Io {
                operation: "set_permissions",
                path: path.to_path_buf(),
                source,
            }
        })?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_executable_without_mutating_store(
    _path: &Path,
    _umask: Umask,
) -> Result<(), BinLinksError> {
    Ok(())
}

fn atomic_replace_executable_file(
    path: &Path,
    bytes: &[u8],
    umask: Umask,
) -> Result<(), BinLinksError> {
    let parent = path.parent().ok_or_else(|| BinLinksError::Io {
        operation: "parent",
        path: path.to_path_buf(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "bin target has no parent"),
    })?;
    #[cfg(not(unix))]
    let _ = umask;
    let (tmp, mut file) = {
        let mut created = None;
        for _ in 0..10_000 {
            let seq = BIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".npm-reflink-bin-{}-{seq}", std::process::id()));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(BinLinksError::Io {
                        operation: "atomic_replace",
                        path: path.to_path_buf(),
                        source,
                    });
                }
            }
        }
        created.ok_or_else(|| BinLinksError::Io {
            operation: "atomic_replace",
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exhausted temporary names while replacing bin",
            ),
        })?
    };
    let write_res = (|| -> io::Result<()> {
        use std::io::Write as _;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(umask.exec_mode()))?;
        }
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(BinLinksError::Io {
            operation: "atomic_replace",
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(unix)]
fn set_dir_mode(path: &Path, umask: Umask) -> Result<(), BinLinksError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(umask.dir_mode())).map_err(|source| {
        BinLinksError::Io {
            operation: "set_permissions",
            path: path.to_path_buf(),
            source,
        }
    })
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path, _umask: Umask) -> Result<(), BinLinksError> {
    Ok(())
}

#[cfg(unix)]
fn create_file_symlink(target: &Path, dst: &Path) -> Result<(), BinLinksError> {
    std::os::unix::fs::symlink(target, dst).map_err(|source| BinLinksError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn create_file_symlink(_target: &Path, dst: &Path) -> Result<(), BinLinksError> {
    Err(BinLinksError::Io {
        operation: "symlink",
        path: dst.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::Unsupported,
            "bin symlinks are not supported on this platform",
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tempfile::TempDir;

    use super::*;
    use crate::eligibility::{InstallCommand, InstallStrategy, Platform};

    fn make_plan(nodes: Vec<PlannedNode>) -> Plan {
        Plan {
            command: InstallCommand::Ci,
            lockfile_version: 3,
            install_strategy: InstallStrategy::Hoisted,
            ignore_scripts: false,
            rebuild_bundle: true,
            foreground_scripts: false,
            strict_allow_scripts: false,
            dangerously_allow_all_scripts: false,
            color: true,
            loglevel: "notice".to_owned(),
            progress: true,
            timing: false,
            script_shell: None,
            npm_umask: 0,
            legacy_peer_deps: false,
            omit: BTreeSet::new(),
            platform: Platform::new("darwin", "arm64", None::<String>),
            nodes,
            linked: None,
            prefetch: BTreeMap::new(),
            registry_manifests: BTreeMap::new(),
            integrity_fetches: BTreeMap::new(),
            omitted: Default::default(),
            inert: Default::default(),
            deprecations: BTreeMap::new(),
            engine_warnings: Vec::new(),
            config_warnings: Vec::new(),
            lockfile_save: None,
            noop_lockfile_save: None,
            has_unnormalized_bins: false,
            node_constructor_normalizes_bin: false,
            raw_bin_diff_checks: Box::default(),
            orphaned_extraneous: Vec::new(),
            materialize_bin_edits: BTreeMap::new(),
            link_target_bins: BTreeSet::new(),
            workspace_link_bins: BTreeMap::new(),
            recomputed_flags: BTreeMap::new(),
            top_entries: BTreeMap::new(),
            workspace_entry_text: Default::default(),
        }
    }

    #[test]
    fn relative_posix_path_handles_scoped_nested_and_workspace_bins() {
        assert_eq!(
            relative_posix_path("node_modules/.bin", "node_modules/esbuild/bin/esbuild"),
            "../esbuild/bin/esbuild"
        );
        assert_eq!(
            relative_posix_path("node_modules/.bin", "node_modules/@demo/pkg-a/bin/cli.js"),
            "../@demo/pkg-a/bin/cli.js"
        );
        assert_eq!(
            relative_posix_path("node_modules/@demo", "packages/pkg-a"),
            "../../packages/pkg-a"
        );
        assert_eq!(
            relative_posix_path(
                "packages/pkg-b/node_modules/.bin",
                "packages/pkg-b/node_modules/left-pad/cli.js"
            ),
            "../left-pad/cli.js"
        );
    }

    #[test]
    fn dep_nodes_win_bin_conflicts_before_links_and_by_locale_order() {
        let mut a_bins = BTreeMap::new();
        a_bins.insert("tool".to_owned(), "bin/a.js".to_owned());
        let mut b_bins = BTreeMap::new();
        b_bins.insert("tool".to_owned(), "bin/b.js".to_owned());
        let mut ws_bins = BTreeMap::new();
        ws_bins.insert("tool".to_owned(), "bin/ws.js".to_owned());
        ws_bins.insert("ws-only".to_owned(), "bin/only.js".to_owned());

        let plan = make_plan(vec![
            PlannedNode {
                path: "node_modules/@aaa/ws".to_owned(),
                name: "@aaa/ws".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Link {
                    link_target: "packages/ws".to_owned(),
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: ws_bins,
            },
            PlannedNode {
                path: "node_modules/zeta".to_owned(),
                name: "zeta".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-x".to_owned(),
                    resolved: Some("https://registry.npmjs.org/zeta/-/zeta-1.0.0.tgz".to_owned()),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: b_bins,
            },
            PlannedNode {
                path: "node_modules/alpha".to_owned(),
                name: "alpha".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-y".to_owned(),
                    resolved: Some("https://registry.npmjs.org/alpha/-/alpha-1.0.0.tgz".to_owned()),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: a_bins,
            },
        ]);

        let planned = plan_bin_links(&plan).unwrap();
        assert_eq!(planned.len(), 2);
        // `alpha` beats both `zeta` (alphabetical) and `@aaa/ws` (regular dep beats link).
        assert_eq!(planned[0].link_rel_path, "node_modules/.bin/tool");
        assert_eq!(planned[0].symlink_target, "../alpha/bin/a.js");
        assert_eq!(planned[1].link_rel_path, "node_modules/.bin/ws-only");
        assert_eq!(planned[1].symlink_target, "../@aaa/ws/bin/only.js");
    }

    /// `npm ci` links `alpha`'s `tool`, and a repeat `npm install` rebuilds only the workspace
    /// link, which re-points it. Once it points there, a repeat install changes nothing.
    #[cfg(unix)]
    #[test]
    fn repeat_install_relinks_bins_the_rebuilt_links_claim() {
        let node = |path: &str, kind: PlannedNodeKind, bin: &str| PlannedNode {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or_default().to_owned(),
            version: Some("1.0.0".to_owned()),
            kind,
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([("tool".to_owned(), bin.to_owned())]),
        };
        let plan = make_plan(vec![
            node(
                "node_modules/ws",
                PlannedNodeKind::Link {
                    link_target: "packages/ws".to_owned(),
                },
                "ws.js",
            ),
            node(
                "node_modules/alpha",
                PlannedNodeKind::Package {
                    integrity: "sha512-y".to_owned(),
                    resolved: None,
                    derived: None,
                },
                "a.js",
            ),
        ]);
        let ci = plan_bin_links(&plan).unwrap();
        assert_eq!(ci.len(), 1);
        assert_eq!(ci[0].symlink_target, "../alpha/a.js");
        let rebuilt = plan_rebuilt_link_bins(&plan).unwrap();
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].link_rel_path, "node_modules/.bin/tool");
        assert_eq!(rebuilt[0].symlink_target, "../ws/ws.js");

        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        fs::create_dir_all(cwd.join("packages/ws")).unwrap();
        fs::write(cwd.join("packages/ws/ws.js"), "#!/usr/bin/env node\n").unwrap();
        fs::create_dir_all(cwd.join("node_modules/alpha")).unwrap();
        fs::write(cwd.join("node_modules/alpha/a.js"), "#!/usr/bin/env node\n").unwrap();
        fs::create_dir_all(cwd.join("node_modules/.bin")).unwrap();
        std::os::unix::fs::symlink("../../packages/ws", cwd.join("node_modules/ws")).unwrap();
        std::os::unix::fs::symlink("../alpha/a.js", cwd.join("node_modules/.bin/tool")).unwrap();

        let umask = Umask::new(0o022);
        assert_eq!(relink_bins(cwd, &rebuilt, umask).unwrap(), 1);
        assert_eq!(
            fs::read_link(cwd.join("node_modules/.bin/tool")).unwrap(),
            Path::new("../ws/ws.js")
        );
        assert!(rebuilt[0].is_in_place(cwd));
        assert_eq!(relink_bins(cwd, &rebuilt, umask).unwrap(), 0);
        let leftovers: Vec<_> = fs::read_dir(cwd.join("node_modules/.bin"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, ["tool"]);
    }

    /// `relink-bins` takes its links from the hook, so it links only what `plan_bin_links` could
    /// have planned.
    #[test]
    fn relink_bins_rejects_links_it_would_never_plan() {
        let tmp = TempDir::new().unwrap();
        let planned = PlannedBinLink {
            link_rel_path: "node_modules/.bin/tool".to_owned(),
            bin_dir_rel: "node_modules/.bin".to_owned(),
            symlink_target: "../ws/cli.js".to_owned(),
            node_path: "node_modules/ws".to_owned(),
            target_rel_in_pkg: "cli.js".to_owned(),
            workspace_target: Some("packages/ws".to_owned()),
            store_target: None,
        };
        let umask = Umask::new(0o022);
        // Nothing on disk: the target is missing, so nothing is linked.
        assert_eq!(
            relink_bins(tmp.path(), std::slice::from_ref(&planned), umask).unwrap(),
            0
        );
        for forged in [
            PlannedBinLink {
                symlink_target: "../../../etc/passwd".to_owned(),
                ..planned.clone()
            },
            PlannedBinLink {
                link_rel_path: "node_modules/.bin/../../outside".to_owned(),
                ..planned.clone()
            },
            PlannedBinLink {
                bin_dir_rel: "../node_modules/.bin".to_owned(),
                link_rel_path: "../node_modules/.bin/tool".to_owned(),
                symlink_target: "../../node_modules/ws/cli.js".to_owned(),
                ..planned.clone()
            },
            PlannedBinLink {
                workspace_target: Some("/tmp".to_owned()),
                ..planned.clone()
            },
            PlannedBinLink {
                target_rel_in_pkg: "../cli.js".to_owned(),
                symlink_target: "../cli.js".to_owned(),
                ..planned.clone()
            },
        ] {
            assert!(
                matches!(
                    relink_bins(tmp.path(), std::slice::from_ref(&forged), umask),
                    Err(BinLinksError::UnsafeTarget { .. })
                ),
                "{forged:?}"
            );
        }
    }

    #[test]
    fn foo_bar_underscore_wins_bin_conflict_over_foo_bar_hyphen() {
        let mut dash_bins = BTreeMap::new();
        dash_bins.insert("tool".to_owned(), "cli.js".to_owned());
        let mut under_bins = BTreeMap::new();
        under_bins.insert("tool".to_owned(), "cli.js".to_owned());

        let plan = make_plan(vec![
            PlannedNode {
                path: "node_modules/foo-bar".to_owned(),
                name: "foo-bar".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-x".to_owned(),
                    resolved: Some(
                        "https://registry.npmjs.org/foo-bar/-/foo-bar-1.0.0.tgz".to_owned(),
                    ),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: dash_bins,
            },
            PlannedNode {
                path: "node_modules/foo_bar".to_owned(),
                name: "foo_bar".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-y".to_owned(),
                    resolved: Some(
                        "https://registry.npmjs.org/foo_bar/-/foo_bar-1.0.0.tgz".to_owned(),
                    ),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: under_bins,
            },
        ]);

        let planned = plan_bin_links(&plan).unwrap();
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].link_rel_path, "node_modules/.bin/tool");
        assert_eq!(planned[0].symlink_target, "../foo_bar/cli.js");
    }

    #[cfg(unix)]
    #[test]
    fn manifest_bins_become_executable_only_without_resolved_and_never_in_the_store() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

        let tmp = TempDir::new().unwrap();
        let store_file = tmp.path().join("store-cli.js");
        fs::write(&store_file, "#!/usr/bin/env node\n").unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

        let staged_nm = tmp.path().join("node_modules.tmp");
        for name in ["by-manifest", "by-url"] {
            let dir = staged_nm.join(name);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::hard_link(&store_file, dir.join("cli.js")).unwrap();
            fs::write(dir.join("bin/own.js"), "#!/usr/bin/env node\n").unwrap();
            fs::set_permissions(dir.join("bin/own.js"), fs::Permissions::from_mode(0o644)).unwrap();
            symlink(&store_file, dir.join("link.js")).unwrap();
            for own in ["own-only.js", "lockfile-only.js"] {
                fs::write(dir.join(own), "#!/usr/bin/env node\n").unwrap();
                fs::set_permissions(dir.join(own), fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        let node = |name: &str, resolved: Option<&str>| PlannedNode {
            path: format!("node_modules/{name}"),
            name: name.to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: resolved.map(str::to_owned),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([
                ("a".to_owned(), "cli.js".to_owned()),
                ("b".to_owned(), "bin/own.js".to_owned()),
                ("c".to_owned(), "link.js".to_owned()),
                ("d".to_owned(), "lockfile-only.js".to_owned()),
            ]),
        };
        let plan = make_plan(vec![
            node("by-manifest", None),
            node(
                "by-url",
                Some("https://registry.example/by-url/-/by-url-1.0.0.tgz"),
            ),
        ]);
        let roots = BTreeMap::from([("node_modules".to_owned(), staged_nm.clone())]);

        // The registry manifest's bins, which leave out `lockfile-only.js` that the lockfile
        // declares and add `own-only.js` that it does not.
        let manifest_bins: BTreeMap<String, BTreeSet<String>> = ["by-manifest", "by-url"]
            .into_iter()
            .map(|name| {
                let targets = [
                    "cli.js",
                    "bin/own.js",
                    "link.js",
                    "own-only.js",
                    "missing.js",
                ];
                (
                    format!("node_modules/{name}"),
                    targets.into_iter().map(str::to_owned).collect(),
                )
            })
            .collect();
        mark_manifest_bins_executable(tmp.path(), &plan, &roots, &manifest_bins, Umask::new(0o022))
            .unwrap();

        let meta = |p: PathBuf| fs::symlink_metadata(p).unwrap();
        let mode = |p: PathBuf| meta(p).permissions().mode() & 0o7777;
        let manifest = staged_nm.join("by-manifest");
        assert_eq!(mode(manifest.join("cli.js")), 0o755);
        assert_eq!(meta(manifest.join("cli.js")).nlink(), 1, "a private copy");
        assert_eq!(mode(manifest.join("bin/own.js")), 0o755);
        assert!(meta(manifest.join("link.js")).file_type().is_symlink());
        assert_eq!(mode(manifest.join("own-only.js")), 0o755);
        assert_eq!(mode(manifest.join("lockfile-only.js")), 0o644);

        let url = staged_nm.join("by-url");
        assert_eq!(mode(url.join("cli.js")), 0o444);
        assert_eq!(meta(url.join("cli.js")).nlink(), 2, "still the Store file");
        assert_eq!(mode(url.join("bin/own.js")), 0o644);
        assert_eq!(mode(url.join("own-only.js")), 0o644);

        assert_eq!(mode(store_file), 0o444, "the Store file keeps its mode");
    }

    #[cfg(unix)]
    #[test]
    fn materialize_rejects_symlink_escaping_package_and_fixes_crlf_hashbang() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("secret.sh");
        fs::write(&outside, "#!/bin/sh\necho secret\n").unwrap();

        let staged_nm = tmp.path().join("node_modules.tmp");
        let pkg_dir = staged_nm.join("evil");
        fs::create_dir_all(&pkg_dir).unwrap();
        symlink(&outside, pkg_dir.join("escape.sh")).unwrap();

        let mut evil_bins = BTreeMap::new();
        evil_bins.insert("evil".to_owned(), "escape.sh".to_owned());
        let evil_plan = make_plan(vec![PlannedNode {
            path: "node_modules/evil".to_owned(),
            name: "evil".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-x".to_owned(),
                resolved: Some("https://registry.npmjs.org/evil/-/evil-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: evil_bins,
        }]);
        let mut roots = BTreeMap::new();
        roots.insert("node_modules".to_owned(), staged_nm.clone());

        // A umask other than the usual 022, passed in so the process umask stays untouched.
        let umask = Umask::new(0o027);
        let err = materialize_bin_links(tmp.path(), &evil_plan, &roots, umask).unwrap_err();
        assert!(matches!(err, BinLinksError::UnsafeTarget { .. }), "{err}");

        // Now verify CRLF hashbang conversion and chmod +x.
        let good_dir = staged_nm.join("good");
        fs::create_dir_all(good_dir.join("bin")).unwrap();
        let cli_path = good_dir.join("bin/cli.js");
        fs::write(&cli_path, b"#!/usr/bin/env node\r\nconsole.log('ok')\r\n").unwrap();
        fs::set_permissions(&cli_path, fs::Permissions::from_mode(0o644)).unwrap();

        let mut good_bins = BTreeMap::new();
        good_bins.insert("good".to_owned(), "bin/cli.js".to_owned());
        let good_plan = make_plan(vec![PlannedNode {
            path: "node_modules/good".to_owned(),
            name: "good".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-y".to_owned(),
                resolved: Some("https://registry.npmjs.org/good/-/good-1.0.0.tgz".to_owned()),
                derived: None,
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: good_bins,
        }]);
        materialize_bin_links(tmp.path(), &good_plan, &roots, umask).unwrap();

        let content = fs::read(&cli_path).unwrap();
        assert_eq!(content, b"#!/usr/bin/env node\nconsole.log('ok')\r\n");
        let mode = fs::metadata(&cli_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        let bin_dir_mode = fs::metadata(staged_nm.join(".bin"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(bin_dir_mode & 0o777, 0o750);
        assert_eq!(
            fs::read_link(staged_nm.join(".bin/good")).unwrap(),
            PathBuf::from("../good/bin/cli.js")
        );
    }

    #[test]
    fn bundled_nodes_link_bins_when_rebuild_bundle_is_true_and_skip_when_false() {
        let mut child_bins = BTreeMap::new();
        child_bins.insert("bcli".to_owned(), "bin/cli.js".to_owned());
        let mut scoped_bins = BTreeMap::new();
        scoped_bins.insert("scoped-tool".to_owned(), "cli.js".to_owned());
        let mut normal_bins = BTreeMap::new();
        normal_bins.insert("normal-cli".to_owned(), "bin/n.js".to_owned());

        let nodes = vec![
            PlannedNode {
                path: "node_modules/bundler".to_owned(),
                name: "bundler".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-x".to_owned(),
                    resolved: Some(
                        "https://registry.npmjs.org/bundler/-/bundler-1.0.0.tgz".to_owned(),
                    ),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: true,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: BTreeMap::new(),
            },
            PlannedNode {
                path: "node_modules/bundler/node_modules/bundled-child".to_owned(),
                name: "bundled-child".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Bundled {
                    bundler: "node_modules/bundler".to_owned(),
                    resolved: None,
                    integrity: None,
                },
                mutable: false,
                in_bundle: true,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: child_bins,
            },
            PlannedNode {
                path: "node_modules/bundler/node_modules/@demo/scoped-child".to_owned(),
                name: "@demo/scoped-child".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Bundled {
                    bundler: "node_modules/bundler".to_owned(),
                    resolved: None,
                    integrity: None,
                },
                mutable: false,
                in_bundle: true,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: scoped_bins,
            },
            PlannedNode {
                path: "node_modules/bundler/node_modules/normal-nested".to_owned(),
                name: "normal-nested".to_owned(),
                version: Some("1.0.0".to_owned()),
                kind: PlannedNodeKind::Package {
                    integrity: "sha512-y".to_owned(),
                    resolved: Some(
                        "https://registry.npmjs.org/normal-nested/-/normal-nested-1.0.0.tgz"
                            .to_owned(),
                    ),
                    derived: None,
                },
                mutable: false,
                in_bundle: false,
                has_bundle_dependencies: false,
                optional: false,
                dev: false,
                peer: false,
                dev_optional: false,
                optional_set: Vec::new(),
                bins: normal_bins,
            },
        ];

        let plan_rebuild = make_plan(nodes.clone());
        let planned = plan_bin_links(&plan_rebuild).unwrap();
        assert_eq!(planned.len(), 3);
        assert_eq!(
            planned[0].link_rel_path,
            "node_modules/bundler/node_modules/.bin/scoped-tool"
        );
        assert_eq!(planned[0].symlink_target, "../@demo/scoped-child/cli.js");
        assert_eq!(
            planned[1].link_rel_path,
            "node_modules/bundler/node_modules/.bin/bcli"
        );
        assert_eq!(planned[1].symlink_target, "../bundled-child/bin/cli.js");
        assert_eq!(
            planned[2].link_rel_path,
            "node_modules/bundler/node_modules/.bin/normal-cli"
        );
        assert_eq!(planned[2].symlink_target, "../normal-nested/bin/n.js");

        // `--no-rebuild-bundle` skips bundled children's `.bin` links while keeping non-bundled
        // nested dependencies' `.bin` links.
        let mut plan_no_rebuild = make_plan(nodes);
        plan_no_rebuild.rebuild_bundle = false;
        let planned_no_rebuild = plan_bin_links(&plan_no_rebuild).unwrap();
        assert_eq!(planned_no_rebuild.len(), 1);
        assert_eq!(
            planned_no_rebuild[0].link_rel_path,
            "node_modules/bundler/node_modules/.bin/normal-cli"
        );
    }
}
