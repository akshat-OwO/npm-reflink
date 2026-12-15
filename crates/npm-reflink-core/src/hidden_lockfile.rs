//! Hidden Lockfile (`node_modules/.package-lock.json`) generation and fast no-op freshness
//! verification.
//!
//! Mirrors `@npmcli/arborist/lib/shrinkwrap.js` (`npm/cli` `v11.20.0`, commit
//! `d12b9434dd010b5fb7044c3cc149cdda317813f8`):
//! - Key ordering and formatting: `shrinkwrap.js#L55-L65, L1185-L1193` (`swKeyOrder`,
//!   `json-stringify-nice`, trailing newline). A hoisted Hidden Lockfile takes its indent and
//!   newline from the root `package.json` (`build-ideal-tree.js` `#initTree`,
//!   [`JsonFormat::detect`]); the `install-strategy=linked` one always uses a 2-space indent and
//!   `\n`.
//! - Hidden lockfile structure: `shrinkwrap.js#L324-L325, L520-L526, L942-L1018`
//!   (`lockfileVersion: 3`, `requires: true`, no root `""` entry, no legacy `dependencies` map,
//!   only materialized packages + workspace links + workspace targets).
//! - Freshness validation: `shrinkwrap.js#L131-L210, L490-L496` (`assertNoNewer` with `+10ms`
//!   mtime tolerance) and `diff.js#L112-L162` (`getAction`, checking versions, integrities,
//!   resolved targets, and `.bin` existence).

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde_json::{Map, Value};
use thiserror::Error;

use crate::{
    bin_links::{plan_bin_links, relative_posix_path},
    eligibility::{
        Plan, PlannedNodeKind, normalize_relpath, normalizes_bin_on_materialize, rfind_nm_sep,
    },
    json_format::JsonFormat,
    lockfile::{Lockfile, ProjectManifests},
    store::Integrity,
};

/// Path of the Hidden Lockfile relative to the project root.
pub const HIDDEN_LOCKFILE_REL: &str = "node_modules/.package-lock.json";

/// Filename of the Hidden Lockfile inside `node_modules`.
pub const HIDDEN_LOCKFILE_NAME: &str = ".package-lock.json";

/// Clock/filesystem mtime jitter tolerance mirrored from
/// `workspaces/arborist/lib/shrinkwrap.js#L492` (`+ 10` ms).
pub(crate) const MTIME_JITTER: Duration = Duration::from_millis(10);

/// Key precedence order mirrored from `workspaces/arborist/lib/shrinkwrap.js#L56-L65`.
pub(crate) const SW_KEY_ORDER: &[&str] = &[
    "name",
    "version",
    "lockfileVersion",
    "resolved",
    "integrity",
    "requires",
    "packages",
    "dependencies",
];

/// Errors returned while generating a Hidden Lockfile.
#[derive(Debug, Error)]
pub enum HiddenLockfileError {
    /// Failed to parse the source `package-lock.json` JSON while constructing the Hidden Lockfile.
    #[error("failed to parse source lockfile JSON for Hidden Lockfile generation: {source}")]
    ParseSource {
        #[source]
        source: serde_json::Error,
    },

    /// The source lockfile was missing an expected `packages` object or planned package entry.
    #[error("source lockfile is missing expected entry `{key}`")]
    MissingSourceEntry { key: String },

    /// Failed to serialize a JSON value while formatting the Hidden Lockfile.
    #[error("failed to serialize Hidden Lockfile JSON: {source}")]
    Serialize {
        #[source]
        source: serde_json::Error,
    },

    /// Failed to read or write the existing Hidden Lockfile.
    #[error("failed to {operation} `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The existing Hidden Lockfile isn't valid JSON.
    #[error("failed to parse `{path}`: {source}")]
    ParseExisting {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// How [`format_hidden_lockfile_with_mode`] serializes package `bin` fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HiddenBinMode<'a> {
    /// Materialization (`npm ci` and fresh `npm install`): write npm-normalized `bin` for every
    /// node passed through `bin-links`, omitting `"bin"` when normalization empties it.
    Normalize,
    /// No-op `npm install` (empty diff): `bin-links` did not run, so keep the source lockfile's
    /// raw `bin` values while still stripping empty `""` / `{}` / `[]` as `Shrinkwrap.metaFromNode`
    /// does.
    PreserveRaw,
    /// A `hoisted` in-place update: `bin-links` ran on the packages at these locations, the ones
    /// added or replaced, and every other one keeps its raw `bin` (unless npm's `Node` normalized
    /// every `bin` on load, see `Plan::node_constructor_normalizes_bin`).
    Materialized(&'a BTreeSet<&'a str>),
}

impl HiddenBinMode<'_> {
    /// Whether the Hidden Lockfile records `node`'s normalized `bin` in this mode.
    fn normalizes(self, plan: &Plan, node: &crate::eligibility::PlannedNode) -> bool {
        match self {
            Self::Normalize => normalizes_bin_on_materialize(node),
            Self::PreserveRaw => false,
            Self::Materialized(materialized) => {
                normalizes_bin_on_materialize(node)
                    && (plan.node_constructor_normalizes_bin
                        || materialized.contains(node.path.as_str()))
            }
        }
    }
}

/// Formats `node_modules/.package-lock.json` matching npm 11's `Shrinkwrap#toString` output
/// (`workspaces/arborist/lib/shrinkwrap.js#L55-L65, L942-L1018, L1185-L1193`), with the indent
/// and newline of the root `package.json` (`manifests.root_format`) on a hoisted install.
pub fn format_hidden_lockfile(
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<String, HiddenLockfileError> {
    format_hidden_lockfile_with_mode(lockfile_raw, plan, manifests, HiddenBinMode::Normalize)
}

fn copy_source_entry_preserving_or_normalizing_bin(
    source_packages: &Map<String, Value>,
    loc: &str,
    node_constructor_normalizes_bin: bool,
) -> Result<Value, HiddenLockfileError> {
    let mut entry = source_packages.get(loc).cloned().ok_or_else(|| {
        HiddenLockfileError::MissingSourceEntry {
            key: loc.to_owned(),
        }
    })?;
    if let Some(obj) = entry.as_object_mut() {
        if node_constructor_normalizes_bin
            && let Some(bin_val) = obj.get("bin")
            && let Ok(bin_json) = serde_json::to_string(bin_val)
            && let Ok(parsed_bin) = serde_json::from_str::<crate::lockfile::BinField<'_>>(&bin_json)
        {
            let pkg_name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| crate::lockfile::name_from_folder(loc));
            let bins = crate::lockfile::normalize_bin_field(&parsed_bin, pkg_name.as_deref());
            apply_hidden_entry_bin(obj, &bins, true);
        } else {
            strip_empty_raw_bin(obj);
        }
    }
    Ok(entry)
}

/// Formats `node_modules/.package-lock.json` under the given [`HiddenBinMode`].
pub(crate) fn format_hidden_lockfile_with_mode(
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    bin_mode: HiddenBinMode,
) -> Result<String, HiddenLockfileError> {
    let source_val: Value = serde_json::from_str(lockfile_raw)
        .map_err(|source| HiddenLockfileError::ParseSource { source })?;
    let source_obj =
        source_val
            .as_object()
            .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
                key: "<root>".to_owned(),
            })?;
    let source_packages = source_obj
        .get("packages")
        .and_then(Value::as_object)
        .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
            key: "packages".to_owned(),
        })?;

    if let Some(linked) = plan.linked.as_ref() {
        return format_linked_hidden_lockfile(source_packages, plan, linked, manifests, bin_mode);
    }

    let mut packages = Map::new();
    let mut workspace_targets: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                // Mirrors `Shrinkwrap.metaFromNode` (`shrinkwrap.js#L249-L254`).
                let mut link_obj = Map::new();
                link_obj.insert("resolved".to_owned(), Value::String(link_target.clone()));
                link_obj.insert("link".to_owned(), Value::Bool(true));
                packages.insert(node.path.clone(), Value::Object(link_obj));
                workspace_targets.insert(link_target.clone(), node.bins.clone());
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => {
                let mut entry = source_packages.get(&node.path).cloned().ok_or_else(|| {
                    HiddenLockfileError::MissingSourceEntry {
                        key: node.path.clone(),
                    }
                })?;
                if let Some(obj) = entry.as_object_mut() {
                    let normalize = matches!(node.kind, PlannedNodeKind::Bundled { .. })
                        || bin_mode.normalizes(plan, node);
                    apply_hidden_entry_bin(obj, &node.bins, normalize);
                    // npm writes the flags its `calcDepFlags` computed, not the lockfile's.
                    if let Some(flags) = plan.recomputed_flags.get(&node.path) {
                        flags.write_json(obj);
                    }
                }
                packages.insert(node.path.clone(), entry);
            }
        }
    }

    // npm lists the extraneous entries whose parent folder has no entry although it never
    // installs them (see `Plan::orphaned_extraneous`), as well as link targets outside
    // `node_modules` even when the link in `node_modules` was omitted by `--omit=...`
    // (`shrinkwrap.js#L962-L992`: `fsChildren` remain in `root.inventory`).
    for loc in &plan.orphaned_extraneous {
        let entry = copy_source_entry_preserving_or_normalizing_bin(
            source_packages,
            loc,
            plan.node_constructor_normalizes_bin,
        )?;
        packages.insert(loc.clone(), entry);
    }

    // Include every workspace target referenced by a workspace link, matching
    // `shrinkwrap.js#L955-L985` (workspace fsChildren live in `root.inventory`) and
    // `load-virtual.js#L228` (workspace manifests are normalized from disk, so a workspace whose
    // `package.json` changed gets the entry npm writes from it, `Plan::top_entries`).
    for (ws_target, ws_bins) in &workspace_targets {
        let mut entry = top_entry_or_source(plan, source_packages, ws_target)?;

        // A rewritten entry already has the `bin` npm writes, `directories.bin` expanded.
        if !plan.top_entries.contains_key(ws_target)
            && (manifests
                .workspaces
                .get(ws_target)
                .is_some_and(|m| m.bin.is_some())
                || plan.link_target_bins.contains(ws_target))
        {
            if ws_bins.is_empty() {
                entry.remove("bin");
            } else {
                let bin_map: Map<String, Value> = ws_bins
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                entry.insert("bin".to_owned(), Value::Object(bin_map));
            }
        }

        packages.insert(ws_target.clone(), Value::Object(entry));
    }

    for loc in &plan.omitted {
        if crate::eligibility::is_inside_node_modules(loc) || workspace_targets.contains_key(loc) {
            continue;
        }
        let mut entry = match plan.top_entries.get(loc) {
            Some(top) => Value::Object(top.clone()),
            None => copy_source_entry_preserving_or_normalizing_bin(
                source_packages,
                loc,
                plan.node_constructor_normalizes_bin,
            )?,
        };
        if let (Some(flags), Some(obj)) = (plan.recomputed_flags.get(loc), entry.as_object_mut()) {
            flags.write_json(obj);
        }
        packages.insert(loc.clone(), entry);
    }

    // Mirrors `shrinkwrap.js#L1000`: hidden lockfiles omit the `""` root entry.
    packages.remove("");

    let mut root = Map::new();
    if let Some(name) = source_obj
        .get("name")
        .and_then(Value::as_str)
        .or(manifests.root.name.as_deref())
    {
        root.insert("name".to_owned(), Value::String(name.to_owned()));
    }
    if let Some(version) = source_obj
        .get("version")
        .and_then(Value::as_str)
        .or(manifests.root.version.as_deref())
    {
        root.insert("version".to_owned(), Value::String(version.to_owned()));
    }
    // Mirrors `shrinkwrap.js#L324-L325, L522-L523`: hidden lockfile is always v3 with `requires: true`.
    root.insert("lockfileVersion".to_owned(), Value::from(3u32));
    root.insert("requires".to_owned(), Value::Bool(true));
    root.insert("packages".to_owned(), Value::Object(packages));

    stringify_nice(&Value::Object(root), SW_KEY_ORDER, &manifests.root_format)
}

/// The Hidden Lockfile entry of the workspace at `loc`: the one npm writes from its `package.json`
/// when that differs from the lockfile's (`Plan::top_entries`), else the lockfile's.
fn top_entry_or_source(
    plan: &Plan,
    source_packages: &Map<String, Value>,
    loc: &str,
) -> Result<Map<String, Value>, HiddenLockfileError> {
    if let Some(entry) = plan.top_entries.get(loc) {
        return Ok(entry.clone());
    }
    source_packages
        .get(loc)
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
            key: loc.to_owned(),
        })
}

/// The format npm renders the Hidden Lockfile of `plan` with: the root `package.json`'s on a
/// hoisted install, and the default on `install-strategy=linked`, whose `Shrinkwrap` never
/// infers one.
pub fn hidden_lockfile_format<'m>(
    plan: &Plan,
    manifests: &'m ProjectManifests<'_>,
) -> std::borrow::Cow<'m, JsonFormat> {
    // The same test `format_hidden_lockfile` renders the linked file by.
    if plan.linked.is_some() {
        std::borrow::Cow::Owned(JsonFormat::default())
    } else {
        std::borrow::Cow::Borrowed(&manifests.root_format)
    }
}

/// Whether the Hidden Lockfile of an up-to-date tree is in a different format than npm would
/// write it in now, so a no-op `npm install` must call [`rewrite_hidden_lockfile_format`].
///
/// npm saves the Hidden Lockfile on every install, even when nothing changed, so a warm
/// `npm install` leaves it in the format of the current root `package.json`. The no-op Fast-Path
/// writes nothing, so after `package.json` is reformatted, or after an upgrade from a release
/// that always wrote 2 spaces, the file would keep the old format. This reads only the first few
/// bytes and takes no lock, so a no-op whose format matches costs one small read. A missing file
/// needs nothing.
pub fn hidden_lockfile_needs_format(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<bool, HiddenLockfileError> {
    let path = cwd.join(HIDDEN_LOCKFILE_REL);
    match starts_in_format(&path, &hidden_lockfile_format(plan, manifests)) {
        Ok(matches) => Ok(!matches),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(HiddenLockfileError::Io {
            operation: "read",
            path,
            source,
        }),
    }
}

/// What [`rewrite_hidden_lockfile_format`] found under the project publication lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenLockfileRewrite {
    /// The Hidden Lockfile is in the current format now: this call rewrote it.
    Rewritten,
    /// Another install already left it in the current format.
    AlreadyCurrent,
    /// The tree no longer matches the plan, so the install is not a no-op.
    TreeChanged,
}

/// Puts the Hidden Lockfile of an up-to-date tree into the format npm would write it in now. The
/// caller holds the project publication lock, so no Fast-Path install publishes a tree meanwhile.
///
/// Another install may have published a tree since [`hidden_lockfile_needs_format`] ran, so this
/// first checks the tree again and reports [`HiddenLockfileRewrite::TreeChanged`] when the plan
/// no longer matches it. Then, if the format is still stale, it reformats the existing file,
/// whose content [`is_tree_up_to_date`] just accepted, and replaces it atomically.
pub fn rewrite_hidden_lockfile_format(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<HiddenLockfileRewrite, HiddenLockfileError> {
    if !is_tree_up_to_date(cwd, plan, manifests) {
        return Ok(HiddenLockfileRewrite::TreeChanged);
    }
    if !hidden_lockfile_needs_format(cwd, plan, manifests)? {
        return Ok(HiddenLockfileRewrite::AlreadyCurrent);
    }
    let path = cwd.join(HIDDEN_LOCKFILE_REL);
    let io_err = |operation, source| HiddenLockfileError::Io {
        operation,
        path: path.clone(),
        source,
    };
    let text = fs::read_to_string(&path).map_err(|err| io_err("read", err))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|source| HiddenLockfileError::ParseExisting {
            path: path.clone(),
            source,
        })?;
    let rendered = stringify_nice(
        &value,
        SW_KEY_ORDER,
        &hidden_lockfile_format(plan, manifests),
    )?;
    replace_file(&path, &rendered).map_err(|err| io_err("replace", err))?;
    Ok(HiddenLockfileRewrite::Rewritten)
}

/// Distinguishes the temporary files of concurrent [`replace_file`] calls in one process.
static REPLACE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Replaces `path` with `content` through a new sibling temporary file and a rename, keeping its
/// permissions. The temporary file is created exclusively, so nothing already at its path is
/// truncated or followed, and only a file this call created is removed on error. The rename
/// changes the mtime of `node_modules`, so the file's mtime is set afterwards, keeping it no older
/// than the directory, as [`is_tree_up_to_date`] requires.
fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write as _;

    let permissions = fs::metadata(path)?.permissions();
    // `node_modules` dot entries are never packages, and the no-op check skips them.
    let tmp = path.with_file_name(format!(
        ".npm-reflink-hidden-lockfile-{}-{}.tmp",
        std::process::id(),
        REPLACE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let published = (|| {
        file.write_all(content.as_bytes())?;
        file.set_permissions(permissions)?;
        fs::rename(&tmp, path)
    })();
    if let Err(err) = published {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    // The handle still refers to the renamed file.
    file.set_modified(SystemTime::now())
}

/// Whether the file at `path` starts with `{`, a line break, one indent and a key, as `format`
/// renders every Hidden Lockfile. Reads only those bytes.
fn starts_in_format(path: &Path, format: &JsonFormat) -> io::Result<bool> {
    use std::io::Read as _;

    let newline = format.newline();
    let expected = format!("{{{newline}{}\"", format.indent().replace('\n', newline));
    let mut head = vec![0; expected.len()];
    match fs::File::open(path)?.read_exact(&mut head) {
        Ok(()) => Ok(head == expected.as_bytes()),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

/// Checks whether the existing `node_modules` tree at `cwd` already matches `plan` so `npm install`
/// can return `noop` immediately without touching the Package Store or disk.
///
/// Mirrors `workspaces/arborist/lib/shrinkwrap.js#L131-L210, L490-L496` (`assertNoNewer`) and
/// `workspaces/arborist/lib/diff.js#L112-L162` (`getAction`, including `.bin` existence checks).
/// Any uncertainty, staleness, missing bin, or unexpected extra non-dot entry returns `false` so
/// the Fast-Path proceeds to full materialization.
pub fn is_tree_up_to_date(cwd: &Path, plan: &Plan, manifests: &ProjectManifests<'_>) -> bool {
    noop_tree_state(cwd, plan, manifests).is_some()
}

/// [`is_tree_up_to_date`], from the same single read of the Hidden Lockfile: `None` when the tree
/// is out of date, else whether the Hidden Lockfile's workspace entries are the ones npm writes
/// now (see [`workspace_entries_current`]). A no-op `npm install` rewrites the Hidden Lockfile
/// when they aren't.
pub(crate) fn noop_tree_state(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Option<bool> {
    let mut entries_current = true;
    let up_to_date = match plan.linked.as_ref() {
        Some(linked) => {
            is_linked_tree_up_to_date(cwd, plan, linked, manifests, &mut entries_current)
        }
        None => is_hoisted_tree_up_to_date(cwd, plan, manifests, &mut entries_current),
    };
    up_to_date.then_some(entries_current)
}

/// Whether the workspace entries of the Hidden Lockfile `hidden` hold the lockfile's text for
/// each workspace npm keeps as it is (`Plan::workspace_entry_text`), ignoring whitespace. An
/// `npm ci` after a metadata edit wrote another entry, which npm replaces once `package.json`
/// matches the lockfile again. `false` only costs the full comparison of the rewrite.
fn workspace_entries_current(hidden: &Lockfile<'_>, plan: &Plan) -> bool {
    plan.workspace_entry_text.iter().all(|(loc, text)| {
        hidden
            .top_entry_text
            .get(loc)
            .is_some_and(|hidden_text| crate::extraneous::json_tokens_eq(hidden_text, text))
    })
}

fn is_hoisted_tree_up_to_date(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    entries_current: &mut bool,
) -> bool {
    if plan.nodes.is_empty() {
        return is_empty_tree_up_to_date(cwd, manifests);
    }

    let root_nm = cwd.join("node_modules");
    let Ok(nm_meta) = fs::symlink_metadata(&root_nm) else {
        return false;
    };
    if !nm_meta.file_type().is_dir() {
        return false;
    }

    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let Ok(hidden_meta) = fs::symlink_metadata(&hidden_path) else {
        return false;
    };
    if !hidden_meta.file_type().is_file() {
        return false;
    }
    let Ok(lock_mtime) = hidden_meta.modified() else {
        return false;
    };
    let lock_deadline = lock_mtime + MTIME_JITTER;

    if !mtime_not_newer(&nm_meta, lock_deadline) {
        return false;
    }

    // Parse Hidden Lockfile using zero-copy `Lockfile::parse`.
    let Ok(raw_hidden) = fs::read_to_string(&hidden_path) else {
        return false;
    };
    let Ok(hidden) = Lockfile::parse(&raw_hidden) else {
        return false;
    };
    if hidden.lockfile_version != Some(3) {
        return false;
    }
    let Some(hidden_pkgs) = hidden.packages.as_ref() else {
        return false;
    };
    if hidden_pkgs.contains_key("") {
        return false;
    }

    // Verify Hidden Lockfile entries match `plan` 1-to-1.
    let mut workspace_targets: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for node in &plan.nodes {
        let Some(entry) = hidden_pkgs.get(node.path.as_str()) else {
            return false;
        };
        match &node.kind {
            PlannedNodeKind::Package {
                integrity,
                resolved,
                derived,
            } => {
                if entry.link || entry.in_bundle != node.in_bundle {
                    return false;
                }
                if entry.version.as_deref() != node.version.as_deref() {
                    return false;
                }
                if entry.resolved.as_deref() != resolved.as_deref() {
                    return false;
                }
                // npm writes the lockfile's own `integrity` (none, or `sha1-`) for an entry whose
                // SHA-512 was found locally.
                let integrity_ok = match derived {
                    Some(derived) => entry.integrity.as_deref() == derived.lockfile.as_deref(),
                    None => integrity_matches(entry.integrity.as_deref(), integrity),
                };
                if !integrity_ok {
                    return false;
                }
                if entry.normalized_bins(Some(&node.name)) != node.bins {
                    return false;
                }
            }
            // npm records a Git dependency with its `resolved` URL and the lockfile's
            // `integrity`, if any.
            PlannedNodeKind::Git {
                resolved,
                integrity,
                ..
            } => {
                if entry.link
                    || entry.in_bundle != node.in_bundle
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != Some(resolved.as_str())
                    || entry.integrity.as_deref() != integrity.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Bundled {
                resolved,
                integrity,
                ..
            } => {
                if entry.link
                    || !entry.in_bundle
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != resolved.as_deref()
                    || entry.integrity.as_deref() != integrity.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Link { link_target } => {
                if !entry.link {
                    return false;
                }
                let Some(entry_resolved) = entry.resolved.as_deref() else {
                    return false;
                };
                if normalize_relpath(entry_resolved) != *link_target {
                    return false;
                }
                workspace_targets.insert(link_target.as_str(), node.version.as_deref());
            }
        }
    }

    let omitted_outside_nm: Vec<&str> = plan
        .omitted
        .iter()
        .map(String::as_str)
        .filter(|loc| {
            !crate::eligibility::is_inside_node_modules(loc)
                && !workspace_targets.contains_key(*loc)
        })
        .collect();

    if hidden_pkgs.len()
        != plan.nodes.len()
            + workspace_targets.len()
            + plan.orphaned_extraneous.len()
            + omitted_outside_nm.len()
        || !plan
            .orphaned_extraneous
            .iter()
            .all(|loc| hidden_pkgs.contains_key(loc.as_str()))
        || !omitted_outside_nm
            .iter()
            .all(|loc| hidden_pkgs.get(*loc).is_some_and(|e| !e.link))
    {
        return false;
    }

    for (&ws_target, &expected_ver) in &workspace_targets {
        let Some(ws_entry) = hidden_pkgs.get(ws_target) else {
            return false;
        };
        if ws_entry.link || ws_entry.version.as_deref() != expected_ver {
            return false;
        }
        // Mirrors `assertNoNewer` (`shrinkwrap.js#L165-L167`): workspace directory mtime must not
        // exceed Hidden Lockfile mtime.
        let ws_dir = cwd.join(ws_target);
        let Ok(ws_meta) = fs::symlink_metadata(&ws_dir) else {
            return false;
        };
        if !ws_meta.is_dir() || !mtime_not_newer(&ws_meta, lock_deadline) {
            return false;
        }
    }

    // Build expected direct children for every `node_modules` directory in the tree so we catch
    // extra extraneous entries and missing directories/symlinks on disk.
    let mut expected_by_nm_dir: BTreeMap<String, BTreeMap<String, ExpectedEntry>> = BTreeMap::new();
    expected_by_nm_dir.insert("node_modules".to_owned(), BTreeMap::new());
    for ws_rel in manifests.workspaces.keys() {
        expected_by_nm_dir.insert(format!("{ws_rel}/node_modules"), BTreeMap::new());
    }

    for node in &plan.nodes {
        let Some((nm_dir, entry_name)) = split_nm_dir_and_entry(&node.path) else {
            return false;
        };
        let expected = match &node.kind {
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => ExpectedEntry::Dir,
            PlannedNodeKind::Link { link_target } => {
                let parent = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                ExpectedEntry::Symlink(relative_posix_path(parent, link_target))
            }
        };
        expected_by_nm_dir
            .entry(nm_dir.to_owned())
            .or_default()
            .insert(entry_name.to_owned(), expected);
    }

    for (nm_rel, expected_entries) in &expected_by_nm_dir {
        let nm_abs = cwd.join(nm_rel);
        if expected_entries.is_empty() {
            // An empty expected workspace `node_modules` is valid if absent, or if present with no
            // non-dot entries and a fresh mtime.
            match fs::symlink_metadata(&nm_abs) {
                Ok(meta) => {
                    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
                        return false;
                    }
                    if has_any_non_dot_entry(&nm_abs).unwrap_or(true) {
                        return false;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return false,
            }
            continue;
        }

        if !verify_nm_dir_entries(&nm_abs, expected_entries, lock_deadline) {
            return false;
        }
    }

    // Verify every package at depth >= 2 and every expected package's own `node_modules` dir does
    // not contain unrecorded nested packages.
    for node in &plan.nodes {
        if matches!(
            node.kind,
            PlannedNodeKind::Package { .. }
                | PlannedNodeKind::Git { .. }
                | PlannedNodeKind::Bundled { .. }
        ) {
            let pkg_abs = cwd.join(&node.path);
            let nested_nm_rel = format!("{}/node_modules", node.path);
            if !expected_by_nm_dir.contains_key(&nested_nm_rel) {
                let nested_nm_abs = pkg_abs.join("node_modules");
                if fs::symlink_metadata(&nested_nm_abs).is_ok()
                    && has_any_non_dot_entry(&nested_nm_abs).unwrap_or(true)
                {
                    return false;
                }
            }
            // Every package at depth >= 2 (`assertNoNewer`) is an entry of its parent's
            // `node_modules`, which `verify_nm_dir_entries` already checked to be a directory no
            // newer than the Hidden Lockfile.
        }
    }

    // Mirrors `workspaces/arborist/lib/diff.js#L135`: verify every planned `.bin` link whose
    // target exists in the package is present and resolves cleanly.
    let Ok(planned_bins) = plan_bin_links(plan) else {
        return false;
    };
    for bin in &planned_bins {
        // A link that resolves passes whether its target exists or not, so the target is only
        // looked at when the link does not resolve.
        if fs::metadata(cwd.join(&bin.link_rel_path)).is_ok() {
            continue;
        }
        // `diff.js` checks only the `.bin` path (`existsSync`), so a workspace link whose bin is
        // missing or dangles changes, whether its target exists or not.
        if bin.workspace_target.is_some() {
            return false;
        }
        // Missing target file is skipped by `bin-links` (`link-gently.js#L50-L52`).
        if fs::symlink_metadata(cwd.join(&bin.node_path).join(&bin.target_rel_in_pkg)).is_ok() {
            return false;
        }
    }

    // `diff.js` checks a workspace link's `binPaths` from its lockfile entry, linked or not.
    if !plan.workspace_link_bins.is_empty() {
        for node in &plan.nodes {
            if !matches!(node.kind, PlannedNodeKind::Link { .. }) {
                continue;
            }
            let Some(ws) = plan.workspace_link_bins.get(&node.path) else {
                continue;
            };
            let Some((nm_dir, _)) = split_nm_dir_and_entry(&node.path) else {
                continue;
            };
            // The linked ones went through `planned_bins` above.
            if ws.linked {
                continue;
            }
            if ws
                .bins
                .keys()
                .any(|name| fs::metadata(cwd.join(format!("{nm_dir}/.bin/{name}"))).is_err())
            {
                return false;
            }
        }
    }

    if !raw_bin_diff_paths_exist(cwd, &plan.raw_bin_diff_checks, false) {
        return false;
    }

    *entries_current = workspace_entries_current(&hidden, plan);
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedEntry {
    Dir,
    Symlink(String),
}

fn is_empty_tree_up_to_date(cwd: &Path, manifests: &ProjectManifests<'_>) -> bool {
    let root_nm = cwd.join("node_modules");
    if let Ok(meta) = fs::symlink_metadata(&root_nm)
        && (!meta.file_type().is_dir()
            || has_any_non_dot_entry(&root_nm).unwrap_or(true)
            || fs::symlink_metadata(root_nm.join(".store")).is_ok())
    {
        return false;
    }
    for ws_rel in manifests.workspaces.keys() {
        let ws_nm = cwd.join(ws_rel).join("node_modules");
        if let Ok(meta) = fs::symlink_metadata(&ws_nm)
            && (!meta.file_type().is_dir() || has_any_non_dot_entry(&ws_nm).unwrap_or(true))
        {
            return false;
        }
    }
    true
}

/// Keys from `pkgMetaKeys` (`shrinkwrap.js#L82-L103`) retained on `IsolatedNode` store packages
/// when `#saveLinkedHiddenLockfile` serializes `node_modules/.package-lock.json`.
/// `bundleDependencies` is explicitly cleared by `isolated-reifier.js#L219`; `integrity`, `dev`,
/// `peer`, `devOptional`, `inBundle`, `hasShrinkwrap`, `extraneous`, and `name` are omitted on
/// store nodes (`isolated-classes.js` + `shrinkwrap.js#L256-L308`).
const LINKED_STORE_PKG_KEYS: &[&str] = &[
    "version",
    "resolved",
    "dependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "acceptDependencies",
    "funding",
    "engines",
    "os",
    "cpu",
    "libc",
    "license",
    "hasInstallScript",
    "bin",
    "deprecated",
    "workspaces",
];

/// Formats `node_modules/.package-lock.json` for `install-strategy=linked`, matching npm 11/12's
/// `Reifier##saveLinkedHiddenLockfile` (`reify.js#L862-L899`).
fn format_linked_hidden_lockfile(
    source_packages: &Map<String, Value>,
    plan: &Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &ProjectManifests<'_>,
    bin_mode: HiddenBinMode,
) -> Result<String, HiddenLockfileError> {
    let mut packages = Map::new();

    for container in &linked.store_containers {
        packages.insert(container.clone(), Value::Object(Map::new()));
    }

    for node in &plan.nodes {
        match &node.kind {
            PlannedNodeKind::Link { link_target } => {
                let mut link_obj = Map::new();
                link_obj.insert("resolved".to_owned(), Value::String(link_target.clone()));
                link_obj.insert("link".to_owned(), Value::Bool(true));
                packages.insert(node.path.clone(), Value::Object(link_obj));
            }
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => {
                let src_key = plan.source_lockfile_path(&node.path);
                let src_obj = source_packages
                    .get(src_key)
                    .and_then(Value::as_object)
                    .ok_or_else(|| HiddenLockfileError::MissingSourceEntry {
                        key: src_key.to_owned(),
                    })?;
                let mut entry = Map::new();
                let install_script = linked.store_install_script.get(&node.path).copied();
                for &key in LINKED_STORE_PKG_KEYS {
                    if key == "hasInstallScript"
                        && let Some(has) = install_script
                    {
                        if has {
                            entry.insert(key.to_owned(), Value::Bool(true));
                        }
                        continue;
                    }
                    if let Some(val) = src_obj.get(key) {
                        entry.insert(key.to_owned(), val.clone());
                    }
                }
                if let Some(integrity) = linked.store_integrity.get(&node.path) {
                    entry.insert("integrity".to_owned(), Value::String(integrity.clone()));
                }
                apply_hidden_entry_bin(&mut entry, &node.bins, bin_mode.normalizes(plan, node));
                if node.optional {
                    entry.insert("optional".to_owned(), Value::Bool(true));
                }
                packages.insert(node.path.clone(), Value::Object(entry));
            }
        }
    }

    for (ws_rel, ws_meta) in &linked.workspaces {
        let mut entry = top_entry_or_source(plan, source_packages, ws_rel)?;
        if let Some(ws_manifest) = manifests.workspaces.get(ws_rel)
            && ws_manifest.bin.is_some()
        {
            let ws_bins = ws_manifest.normalized_bins(Some(&ws_meta.name));
            if ws_bins.is_empty() {
                entry.remove("bin");
            } else {
                let bin_map: Map<String, Value> = ws_bins
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                entry.insert("bin".to_owned(), Value::Object(bin_map));
            }
        }
        packages.insert(ws_rel.clone(), Value::Object(entry));
    }

    packages.remove("");

    // `#saveLinkedHiddenLockfile` creates a fresh `Shrinkwrap` without adding root, so the top
    // level has only `lockfileVersion`, `requires`, and `packages` (no `name` or `version`).
    // That `Shrinkwrap` never infers a format either, so it keeps the 2-space indent and `\n`.
    let mut root = Map::new();
    root.insert("lockfileVersion".to_owned(), Value::from(3u32));
    root.insert("requires".to_owned(), Value::Bool(true));
    root.insert("packages".to_owned(), Value::Object(packages));

    stringify_nice(&Value::Object(root), SW_KEY_ORDER, &JsonFormat::default())
}

/// Checks whether an existing `install-strategy=linked` `node_modules` tree matches `plan`.
fn is_linked_tree_up_to_date(
    cwd: &Path,
    plan: &Plan,
    linked: &crate::linked::LinkedPlanMeta,
    manifests: &ProjectManifests<'_>,
    entries_current: &mut bool,
) -> bool {
    if plan.nodes.is_empty() && linked.workspaces.is_empty() {
        return is_empty_tree_up_to_date(cwd, manifests);
    }

    let root_nm = cwd.join("node_modules");
    let Ok(nm_meta) = fs::symlink_metadata(&root_nm) else {
        return false;
    };
    if !nm_meta.file_type().is_dir() {
        return false;
    }

    let hidden_path = root_nm.join(HIDDEN_LOCKFILE_NAME);
    let Ok(hidden_meta) = fs::symlink_metadata(&hidden_path) else {
        return false;
    };
    if !hidden_meta.file_type().is_file() {
        return false;
    }
    let Ok(lock_mtime) = hidden_meta.modified() else {
        return false;
    };
    let lock_deadline = lock_mtime + MTIME_JITTER;
    if !mtime_not_newer(&nm_meta, lock_deadline) {
        return false;
    }

    let Ok(raw_hidden) = fs::read_to_string(&hidden_path) else {
        return false;
    };
    let Ok(hidden) = Lockfile::parse(&raw_hidden) else {
        return false;
    };
    if hidden.lockfile_version != Some(3) {
        return false;
    }
    let Some(hidden_pkgs) = hidden.packages.as_ref() else {
        return false;
    };
    if hidden_pkgs.contains_key("") {
        return false;
    }

    let expected_hidden_len =
        linked.store_containers.len() + plan.nodes.len() + linked.workspaces.len();
    if hidden_pkgs.len() != expected_hidden_len {
        return false;
    }

    for container in &linked.store_containers {
        let Some(entry) = hidden_pkgs.get(container.as_str()) else {
            return false;
        };
        if entry.link
            || entry.version.is_some()
            || entry.resolved.is_some()
            || entry.integrity.is_some()
        {
            return false;
        }
    }

    for node in &plan.nodes {
        let Some(entry) = hidden_pkgs.get(node.path.as_str()) else {
            return false;
        };
        match &node.kind {
            PlannedNodeKind::Package { resolved, .. } => {
                if entry.link
                    || entry.in_bundle
                    || entry.integrity.is_some()
                    || entry.optional != node.optional
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != resolved.as_deref()
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Git { resolved, .. } => {
                if entry.link
                    || entry.in_bundle
                    || entry.integrity.is_some()
                    || entry.optional != node.optional
                    || entry.version.as_deref() != node.version.as_deref()
                    || entry.resolved.as_deref() != Some(resolved.as_str())
                    || entry.normalized_bins(Some(&node.name)) != node.bins
                {
                    return false;
                }
            }
            PlannedNodeKind::Bundled { .. } => return false,
            PlannedNodeKind::Link { link_target } => {
                if !entry.link {
                    return false;
                }
                let Some(entry_resolved) = entry.resolved.as_deref() else {
                    return false;
                };
                if normalize_relpath(entry_resolved) != *link_target {
                    return false;
                }
            }
        }
    }

    for (ws_rel, ws_meta) in &linked.workspaces {
        let Some(ws_entry) = hidden_pkgs.get(ws_rel.as_str()) else {
            return false;
        };
        if ws_entry.link || ws_entry.version.as_deref() != ws_meta.version.as_deref() {
            return false;
        }
        let ws_dir = cwd.join(ws_rel);
        let Ok(ws_meta_fs) = fs::symlink_metadata(&ws_dir) else {
            return false;
        };
        if !ws_meta_fs.is_dir() || !mtime_not_newer(&ws_meta_fs, lock_deadline) {
            return false;
        }
    }

    // Verify `node_modules/.store` holds only the expected `<key>` entries (descending one level
    // into `@scope` directories), catching stale or orphaned store entries.
    let store_dir = root_nm.join(".store");
    if linked.store_containers.is_empty() {
        if fs::symlink_metadata(&store_dir).is_ok() {
            return false;
        }
    } else if !verify_linked_store_containers(&store_dir, &linked.store_containers, lock_deadline) {
        return false;
    }

    // Verify direct entries of root `node_modules`, every workspace `node_modules`, and every
    // `node_modules/.store/<key>/node_modules`.
    let mut expected_by_nm_dir: BTreeMap<String, BTreeMap<String, ExpectedEntry>> = BTreeMap::new();
    expected_by_nm_dir.insert("node_modules".to_owned(), BTreeMap::new());
    for ws_rel in manifests.workspaces.keys() {
        expected_by_nm_dir.insert(format!("{ws_rel}/node_modules"), BTreeMap::new());
    }
    for container in &linked.store_containers {
        expected_by_nm_dir.insert(format!("{container}/node_modules"), BTreeMap::new());
    }

    for node in &plan.nodes {
        let Some((nm_dir, entry_name)) = split_nm_dir_and_entry(&node.path) else {
            return false;
        };
        let expected = match &node.kind {
            PlannedNodeKind::Package { .. }
            | PlannedNodeKind::Git { .. }
            | PlannedNodeKind::Bundled { .. } => ExpectedEntry::Dir,
            PlannedNodeKind::Link { link_target } => {
                let parent = node.path.rsplit_once('/').map_or("", |(p, _)| p);
                ExpectedEntry::Symlink(relative_posix_path(parent, link_target))
            }
        };
        expected_by_nm_dir
            .entry(nm_dir.to_owned())
            .or_default()
            .insert(entry_name.to_owned(), expected);
    }

    for (nm_rel, expected_entries) in &expected_by_nm_dir {
        let nm_abs = cwd.join(nm_rel);
        if expected_entries.is_empty() {
            match fs::symlink_metadata(&nm_abs) {
                Ok(meta) => {
                    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
                        return false;
                    }
                    if has_any_non_dot_entry(&nm_abs).unwrap_or(true) {
                        return false;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return false,
            }
            continue;
        }
        if !verify_nm_dir_entries(&nm_abs, expected_entries, lock_deadline) {
            return false;
        }
    }

    // Verify no store package has unexpected nested `node_modules`.
    for node in &plan.nodes {
        if matches!(
            node.kind,
            PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
        ) {
            let nested_nm_abs = cwd.join(&node.path).join("node_modules");
            if fs::symlink_metadata(&nested_nm_abs).is_ok()
                && has_any_non_dot_entry(&nested_nm_abs).unwrap_or(true)
            {
                return false;
            }
        }
    }

    // Verify every planned `.bin` link whose target exists on disk resolves cleanly.
    let Ok(planned_bins) = plan_bin_links(plan) else {
        return false;
    };
    for bin in &planned_bins {
        // A link that resolves passes whether its target exists or not, so the target is only
        // looked at when the link does not resolve.
        if fs::metadata(cwd.join(&bin.link_rel_path)).is_ok() {
            continue;
        }
        let target_abs = match (&bin.workspace_target, &bin.store_target) {
            (Some(ws), _) => cwd.join(ws).join(&bin.target_rel_in_pkg),
            (None, Some(store_rel)) => cwd.join(store_rel).join(&bin.target_rel_in_pkg),
            (None, None) => cwd.join(&bin.node_path).join(&bin.target_rel_in_pkg),
        };
        if fs::symlink_metadata(&target_abs).is_ok() {
            return false;
        }
    }

    if !raw_bin_diff_paths_exist(cwd, &plan.raw_bin_diff_checks, true) {
        return false;
    }

    *entries_current = workspace_entries_current(&hidden, plan);
    true
}

/// Verifies `node_modules/.store` contains exactly the expected container directories (descending
/// one level into `@scope` directories for scoped store keys, matching `reify.js#L1473`).
fn verify_linked_store_containers(
    store_dir: &Path,
    containers: &BTreeSet<String>,
    lock_deadline: SystemTime,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(store_dir) else {
        return false;
    };
    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
        return false;
    }

    let mut expected_keys: BTreeSet<&str> = BTreeSet::new();
    let mut expected_scopes: BTreeSet<&str> = BTreeSet::new();
    for container in containers {
        let Some(key) = container.strip_prefix("node_modules/.store/") else {
            return false;
        };
        expected_keys.insert(key);
        if let Some((scope, _)) = key.split_once('/') {
            expected_scopes.insert(scope);
        }
    }

    let mut seen_count = 0usize;
    let Ok(rd) = fs::read_dir(store_dir) else {
        return false;
    };
    for entry_res in rd {
        let Ok(entry) = entry_res else {
            return false;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return false;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if !ft.is_dir() {
            return false;
        }
        let entry_path = entry.path();
        let Ok(entry_meta) = fs::symlink_metadata(&entry_path) else {
            return false;
        };
        if !mtime_not_newer(&entry_meta, lock_deadline) {
            return false;
        }
        if name.starts_with('@') {
            if !expected_scopes.contains(name) {
                return false;
            }
            let Ok(scope_rd) = fs::read_dir(&entry_path) else {
                return false;
            };
            for sub_res in scope_rd {
                let Ok(sub) = sub_res else {
                    return false;
                };
                let sub_os = sub.file_name();
                let Some(sub_name) = sub_os.to_str() else {
                    return false;
                };
                if sub_name.starts_with('.') {
                    continue;
                }
                let Ok(sub_ft) = sub.file_type() else {
                    return false;
                };
                if !sub_ft.is_dir() {
                    return false;
                }
                let full_key = format!("{name}/{sub_name}");
                if !expected_keys.contains(full_key.as_str()) {
                    return false;
                }
                let Ok(sub_meta) = fs::symlink_metadata(sub.path()) else {
                    return false;
                };
                if !mtime_not_newer(&sub_meta, lock_deadline) {
                    return false;
                }
                seen_count += 1;
            }
        } else {
            if !expected_keys.contains(name) {
                return false;
            }
            seen_count += 1;
        }
    }

    seen_count == expected_keys.len()
}

fn mtime_not_newer(meta: &fs::Metadata, deadline: SystemTime) -> bool {
    meta.modified().is_ok_and(|mtime| mtime <= deadline)
}

fn integrity_matches(actual: Option<&str>, expected_canonical: &str) -> bool {
    let Some(raw) = actual else {
        return false;
    };
    if raw == expected_canonical {
        return true;
    }
    Integrity::parse(raw).is_ok_and(|parsed| parsed.to_sri() == expected_canonical)
}

fn has_any_non_dot_entry(dir: &Path) -> io::Result<bool> {
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Ok(true);
        };
        if name_str.starts_with('.') {
            continue;
        }
        if name_str.starts_with('@') && entry.file_type()?.is_dir() {
            if has_any_non_dot_entry(&entry.path())? {
                return Ok(true);
            }
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

fn verify_nm_dir_entries(
    nm_abs: &Path,
    expected: &BTreeMap<String, ExpectedEntry>,
    lock_deadline: SystemTime,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(nm_abs) else {
        return false;
    };
    if !meta.file_type().is_dir() || !mtime_not_newer(&meta, lock_deadline) {
        return false;
    }

    let mut expected_scopes: BTreeSet<&str> = BTreeSet::new();
    for key in expected.keys() {
        if let Some((scope, _)) = key.split_once('/') {
            expected_scopes.insert(scope);
        }
    }

    let mut seen_count = 0usize;
    let Ok(read_dir) = fs::read_dir(nm_abs) else {
        return false;
    };
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            return false;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return false;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if name.starts_with('@') {
            if !ft.is_dir() {
                return false;
            }
            let scope_path = entry.path();
            let Ok(scope_meta) = fs::symlink_metadata(&scope_path) else {
                return false;
            };
            if !mtime_not_newer(&scope_meta, lock_deadline) {
                return false;
            }
            // `assertNoNewer` (`shrinkwrap.js`) walks every `@scope` directory and accepts one
            // without packages: npm leaves it behind when it removes the scope's last package.
            if !expected_scopes.contains(name) {
                if has_any_non_dot_entry(&scope_path).unwrap_or(true) {
                    return false;
                }
                continue;
            }
            let Ok(scope_rd) = fs::read_dir(&scope_path) else {
                return false;
            };
            for pkg_res in scope_rd {
                let Ok(pkg_entry) = pkg_res else {
                    return false;
                };
                let pkg_os = pkg_entry.file_name();
                let Some(pkg_name) = pkg_os.to_str() else {
                    return false;
                };
                if pkg_name.starts_with('.') {
                    continue;
                }
                let full_key = format!("{name}/{pkg_name}");
                let Some(exp) = expected.get(&full_key) else {
                    return false;
                };
                if !verify_single_entry(&pkg_entry, pkg_entry.file_type(), exp, lock_deadline) {
                    return false;
                }
                seen_count += 1;
            }
        } else {
            let Some(exp) = expected.get(name) else {
                return false;
            };
            if !verify_single_entry(&entry, Ok(ft), exp, lock_deadline) {
                return false;
            }
            seen_count += 1;
        }
    }

    seen_count == expected.len()
}

fn verify_single_entry(
    entry: &fs::DirEntry,
    file_type: io::Result<fs::FileType>,
    expected: &ExpectedEntry,
    lock_deadline: SystemTime,
) -> bool {
    let Ok(ft) = file_type else {
        return false;
    };
    match expected {
        ExpectedEntry::Dir => {
            if !ft.is_dir() {
                return false;
            }
            // `DirEntry::metadata` does not follow symlinks, like `symlink_metadata`, and on Linux
            // and macOS stats the name relative to the open directory instead of walking the
            // whole path again.
            entry
                .metadata()
                .is_ok_and(|m| mtime_not_newer(&m, lock_deadline))
        }
        ExpectedEntry::Symlink(expected_target) => {
            if !ft.is_symlink() {
                return false;
            }
            let path = entry.path();
            if fs::read_link(&path)
                .is_ok_and(|actual| actual.to_string_lossy().replace('\\', "/") == *expected_target)
            {
                return true;
            }
            // npm compares realpaths, so other text for the same folder, such as an absolute
            // path, is up to date too. Only a link npm didn't write pays for the two lookups.
            let Some(parent) = path.parent() else {
                return false;
            };
            match (
                fs::canonicalize(&path),
                fs::canonicalize(parent.join(expected_target)),
            ) {
                (Ok(live), Ok(target)) => live == target,
                _ => false,
            }
        }
    }
}

/// Splits a lockfile path like `"node_modules/@scope/pkg"` or
/// `"packages/pkg-b/node_modules/left-pad"` into `("<prefix>node_modules", "<pkg_or_scope/pkg>")`.
pub(crate) fn split_nm_dir_and_entry(loc: &str) -> Option<(&str, &str)> {
    if let Some(idx) = rfind_nm_sep(loc) {
        let nm_dir = &loc[..idx + "/node_modules".len()];
        let rest = &loc[idx + "/node_modules/".len()..];
        if rest.is_empty() {
            None
        } else {
            Some((nm_dir, rest))
        }
    } else if let Some(rest) = loc.strip_prefix("node_modules/") {
        if rest.is_empty() {
            None
        } else {
            Some(("node_modules", rest))
        }
    } else {
        None
    }
}

/// English-locale string ordering mirroring `Intl.Collator('en')` /
/// `String.prototype.localeCompare(b, 'en')` across all printable ASCII characters (`0x20..=0x7E`).
///
/// Matches the exact comparison used by npm `v11.20.0` (`d12b9434dd010b5fb7044c3cc149cdda317813f8`):
/// - `@npmcli/arborist` `v9.9.2` `workspaces/arborist/lib/arborist/rebuild.js#L6,L18,L389`
///   (`const localeCompare = require('@isaacs/string-locale-compare')('en')`)
/// - `@isaacs/string-locale-compare` `v1.1.0` `index.js#L5-L8` (`new Intl.Collator('en')`)
/// - `bin-links` `v6.0.2` (`023399ca5c0de380f21076c88c95d8a58f6f77af`) `lib/link-gently.js#L30-L39`
/// - `json-stringify-nice` `v1.1.4` `index.js#L8` (`ak.localeCompare(bk, 'en')`)
pub(crate) fn en_locale_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars();
    let mut bi = b.chars();
    let mut first_case_diff: Option<Ordering> = None;

    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return first_case_diff.unwrap_or(Ordering::Equal),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) => {
                let aw = en_primary_weight(ac);
                let bw = en_primary_weight(bc);
                if aw != bw {
                    return aw.cmp(&bw);
                }
                if ac != bc && first_case_diff.is_none() {
                    // In `en` locale, lowercase sorts before uppercase (`'a'.localeCompare('A', 'en') < 0`).
                    first_case_diff = Some(if ac.is_ascii_lowercase() {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    });
                }
            }
        }
    }
}

/// Primary UCA/CLDR `en` collation weight table for ASCII (`0x00..=0x7F`), verified against Node.js
/// `new Intl.Collator('en')`. Uppercase ASCII letters share the primary weight of their lowercase
/// counterparts and are ordered at the tertiary (case) level.
const ASCII_EN_PRIMARY: [u16; 128] = build_ascii_en_primary();

const fn build_ascii_en_primary() -> [u16; 128] {
    // Exact UCA/CLDR `en` primary order for all 95 printable ASCII characters (`0x20..=0x7E`),
    // putting `_` before `-`, punctuation before digits, and digits before letters.
    const PRINTABLE_ORDER: &[u8] =
        b" _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

    let mut table = [0u16; 128];
    let mut i = 0usize;
    while i < 128 {
        table[i] = i as u16;
        i += 1;
    }

    let mut rank = 0usize;
    while rank < PRINTABLE_ORDER.len() {
        let ch = PRINTABLE_ORDER[rank];
        let weight = 0x20 + rank as u16;
        table[ch as usize] = weight;
        if ch >= b'a' && ch <= b'z' {
            table[(ch - b'a' + b'A') as usize] = weight;
        }
        rank += 1;
    }
    // Keep DEL (`0x7F`) distinct from printable weights.
    table[0x7F] = 0x20 + PRINTABLE_ORDER.len() as u16;
    table
}

fn en_primary_weight(c: char) -> u32 {
    if c.is_ascii() {
        u32::from(ASCII_EN_PRIMARY[c as usize])
    } else {
        0x100 + (c as u32)
    }
}

/// Formats `value` using the exact rules of `json-stringify-nice` with `pref_keys`, indented with
/// `format.indent()` plus a trailing newline, and with every `\n` replaced by `format.newline()`
/// (`workspaces/arborist/lib/shrinkwrap.js#L1185-L1193`).
pub(crate) fn stringify_nice(
    value: &Value,
    pref_keys: &[&str],
    format: &JsonFormat,
) -> Result<String, HiddenLockfileError> {
    let newline = format.newline();
    // `toString` replaces every `\n`, including any in the indent itself. `JSON.stringify` escapes
    // line breaks inside strings, so every other `\n` is a structural one.
    let indent = format.indent().replace('\n', newline);
    let mut out = String::with_capacity(4096);
    let style = Style {
        indent: &indent,
        newline,
        pref_keys,
    };
    write_nice_value(&mut out, value, &style, 0)?;
    out.push_str(newline);
    Ok(out)
}

/// `value` as [`stringify_nice`] renders it when it is nested `depth` levels deep, without a
/// trailing newline: the text of one member's value inside a file [`stringify_nice`] rendered.
pub(crate) fn stringify_nice_nested(
    value: &Value,
    pref_keys: &[&str],
    format: &JsonFormat,
    depth: usize,
) -> Result<String, HiddenLockfileError> {
    let newline = format.newline();
    let indent = format.indent().replace('\n', newline);
    let mut out = String::new();
    let style = Style {
        indent: &indent,
        newline,
        pref_keys,
    };
    write_nice_value(&mut out, value, &style, depth)?;
    Ok(out)
}

/// How [`write_nice_value`] lays out its output.
struct Style<'a> {
    indent: &'a str,
    newline: &'a str,
    pref_keys: &'a [&'a str],
}

fn write_nice_value(
    out: &mut String,
    value: &Value,
    style: &Style<'_>,
    depth: usize,
) -> Result<(), HiddenLockfileError> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            let s = serde_json::to_string(value)
                .map_err(|source| HiddenLockfileError::Serialize { source })?;
            out.push_str(&s);
            Ok(())
        }
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            out.push_str(style.newline);
            let child_depth = depth + 1;
            for (idx, item) in items.iter().enumerate() {
                push_indent(out, style.indent, child_depth);
                write_nice_value(out, item, style, child_depth)?;
                if idx + 1 < items.len() {
                    out.push(',');
                }
                out.push_str(style.newline);
            }
            push_indent(out, style.indent, depth);
            out.push(']');
            Ok(())
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|&(ak, av), &(bk, bv)| {
                nice_entry_cmp(ak, av.is_object(), bk, bv.is_object(), style.pref_keys)
            });

            out.push('{');
            out.push_str(style.newline);
            let child_depth = depth + 1;
            for (idx, (k, v)) in entries.iter().enumerate() {
                push_indent(out, style.indent, child_depth);
                let key_json = serde_json::to_string(k)
                    .map_err(|source| HiddenLockfileError::Serialize { source })?;
                out.push_str(&key_json);
                out.push_str(": ");
                write_nice_value(out, v, style, child_depth)?;
                if idx + 1 < entries.len() {
                    out.push(',');
                }
                out.push_str(style.newline);
            }
            push_indent(out, style.indent, depth);
            out.push('}');
            Ok(())
        }
    }
}

/// Updates `entry["bin"]` for a Hidden Lockfile package entry: writes normalized bins when
/// `normalize` is `true` (removing `"bin"` when normalization empties it), or preserves the raw
/// lockfile `"bin"` while stripping empty `""` / `{}` / `[]` as `Shrinkwrap.metaFromNode` does.
fn apply_hidden_entry_bin(
    entry: &mut Map<String, Value>,
    normalized_bins: &BTreeMap<String, String>,
    normalize: bool,
) {
    if !entry.contains_key("bin") {
        return;
    }
    if !normalize {
        strip_empty_raw_bin(entry);
        return;
    }
    if normalized_bins.is_empty() {
        entry.remove("bin");
    } else {
        let bin_map: Map<String, Value> = normalized_bins
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        entry.insert("bin".to_owned(), Value::Object(bin_map));
    }
}

/// Removes `"bin"` when its raw JSON value is falsy or an empty object/array, mirroring
/// `metaFieldFromPkg` (`shrinkwrap.js#L115-L128`).
fn strip_empty_raw_bin(entry: &mut Map<String, Value>) {
    let remove = match entry.get("bin") {
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Object(m)) => m.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Null | Value::Bool(false)) => true,
        _ => false,
    };
    if remove {
        entry.remove("bin");
    }
}

/// Parses an ECMAScript array index (`ECMA-262 §6.1.7`): a canonical decimal integer in
/// `0..u32::MAX` (no leading zeros except `"0"`, and excluding `2^32 - 1`).
///
/// JavaScript's `OrdinaryOwnPropertyKeys` (used by `JSON.stringify` on the object built by
/// `json-stringify-nice`) always emits array-index keys first in ascending numeric order, before
/// any non-index string keys regardless of value type or `pref_keys`.
pub(crate) fn js_array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n < u32::MAX)
}

/// Key comparator matching `JSON.stringify` over `json-stringify-nice` with npm's `swKeyOrder`
/// (`shrinkwrap.js#L56-L65`) for objects whose values are all in the same group (e.g. `bin`).
pub(crate) fn sw_key_cmp(a: &str, b: &str) -> Ordering {
    nice_entry_cmp(a, false, b, false, SW_KEY_ORDER)
}

/// Entry comparator matching `JSON.stringify` over `json-stringify-nice` with npm's `swKeyOrder`,
/// accounting for both ECMAScript array-index ordering and non-object-before-object grouping.
pub(crate) fn sw_entry_cmp(ak: &str, a_is_obj: bool, bk: &str, b_is_obj: bool) -> Ordering {
    nice_entry_cmp(ak, a_is_obj, bk, b_is_obj, SW_KEY_ORDER)
}

fn nice_entry_cmp(
    ak: &str,
    a_is_obj: bool,
    bk: &str,
    b_is_obj: bool,
    pref_keys: &[&str],
) -> Ordering {
    match (js_array_index(ak), js_array_index(bk)) {
        (Some(ai), Some(bi)) => ai.cmp(&bi),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => match (a_is_obj, b_is_obj) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            _ => compare_keys(ak, bk, pref_keys),
        },
    }
}

/// Mirrors `arborist/lib/diff.js#L135` (`ideal.binPaths.every(existsSync)`) for npm versions whose
/// `bin-links/lib/get-paths.js` (<= 6.0.2) or `isolated-reifier.js` inspects raw `pkg.bin` keys
/// without normalizing first. Returns `false` when any raw key's resolved path is missing on disk,
/// signalling that Arborist's diff is non-empty and will rebuild the affected packages.
fn raw_bin_diff_paths_exist(cwd: &Path, checks: &[(String, String)], is_linked: bool) -> bool {
    for (bin_dir_rel, raw_key) in checks {
        let base = join_posix(cwd, bin_dir_rel);
        let resolved = resolve_js_bin_path(&base, raw_key, is_linked);
        let Ok(meta) = fs::metadata(&resolved) else {
            return false;
        };
        // Node's `path.join` (used by npm 11.19.1 `isolated-reifier.js`) preserves a trailing path
        // separator, so `existsSync` requires a directory (rejecting an executable symlink or
        // regular file for a raw command like `"vitest/"`). `path.resolve` (used by `bin-links`
        // 6.0.2 `get-paths.js`) strips trailing separators.
        let requires_dir = is_linked && raw_key.ends_with(is_js_path_sep);
        if requires_dir && !meta.is_dir() {
            return false;
        }
        #[cfg(windows)]
        if !is_linked {
            for ext in [".cmd", ".ps1"] {
                let mut os = resolved.as_os_str().to_os_string();
                os.push(ext);
                if fs::metadata(Path::new(&os)).is_err() {
                    return false;
                }
            }
        }
    }
    true
}

fn is_js_path_sep(c: char) -> bool {
    if cfg!(windows) {
        c == '/' || c == '\\'
    } else {
        c == '/'
    }
}

fn resolve_js_bin_path(base: &Path, raw_key: &str, join_only: bool) -> PathBuf {
    #[cfg(windows)]
    let is_abs = {
        let bytes = raw_key.as_bytes();
        bytes.starts_with(b"/")
            || bytes.starts_with(b"\\")
            || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    };
    #[cfg(not(windows))]
    let is_abs = raw_key.starts_with('/');

    let mut out = if !join_only && is_abs {
        #[cfg(windows)]
        {
            PathBuf::from(raw_key)
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/")
        }
    } else {
        base.to_path_buf()
    };

    #[cfg(windows)]
    if !join_only && is_abs {
        return out;
    }

    for seg in raw_key.split(is_js_path_sep) {
        match seg {
            "" | "." => {}
            ".." => {
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push("..");
                }
            }
            part => out.push(part),
        }
    }
    out
}

fn compare_keys(a: &str, b: &str, pref_keys: &[&str]) -> Ordering {
    let ai = pref_keys.iter().position(|&k| k == a);
    let bi = pref_keys.iter().position(|&k| k == b);
    match (ai, bi) {
        (Some(i), Some(j)) => i.cmp(&j),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => en_locale_cmp(a, b),
    }
}

fn push_indent(out: &mut String, indent: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str(indent);
    }
}

/// Computes the filesystem path for a relative POSIX path inside `base`.
pub(crate) fn join_posix(base: &Path, posix_rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in posix_rel.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eligibility::{Eligibility, NpmConfig, Platform};

    #[test]
    fn hidden_lockfile_matches_npm_key_order_and_trailing_newline() {
        let lock_raw = r#"{
  "name": "ws-test",
  "version": "1.0.0",
  "lockfileVersion": 2,
  "requires": true,
  "packages": {
    "": {
      "name": "ws-test",
      "version": "1.0.0",
      "workspaces": ["packages/*"],
      "optionalDependencies": {
        "win-only": "1.0.0"
      }
    },
    "node_modules/@demo/pkg-a": {
      "resolved": "packages/pkg-a",
      "link": true
    },
    "packages/pkg-a": {
      "name": "@demo/pkg-a",
      "version": "1.0.0",
      "bin": {
        "demo-a": "bin/cli.js"
      },
      "dependencies": {
        "left-pad": "^1.3.0"
      }
    },
    "node_modules/left-pad": {
      "version": "1.3.0",
      "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "license": "MIT"
    },
    "node_modules/win-only": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/win-only/-/win-only-1.0.0.tgz",
      "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==",
      "optional": true,
      "os": ["win32"]
    }
  },
  "dependencies": {
    "left-pad": { "version": "1.3.0" }
  }
}"#;
        let lock = Lockfile::parse(lock_raw).unwrap();
        let mut manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"ws-test","version":"1.0.0","workspaces":["packages/*"],"optionalDependencies":{"win-only":"1.0.0"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
        manifests.workspaces.insert(
            "packages/pkg-a".to_owned(),
            crate::lockfile::Manifest::parse(
                r#"{"name":"@demo/pkg-a","version":"1.0.0","bin":{"demo-a":"./bin/cli.js"},"dependencies":{"left-pad":"^1.3.0"}}"#,
            )
            .unwrap()
            .into_owned(),
        );
        let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));
        let Eligibility::Eligible(plan) = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };

        let rendered = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
        assert!(rendered.ends_with('\n'), "must end with trailing newline");

        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["lockfileVersion"], 3);
        assert_eq!(parsed["requires"], true);
        assert!(parsed.get("dependencies").is_none());
        let pkgs = parsed["packages"].as_object().unwrap();
        assert!(!pkgs.contains_key(""));
        assert!(pkgs.contains_key("node_modules/left-pad"));
        assert!(pkgs.contains_key("node_modules/@demo/pkg-a"));
        assert!(pkgs.contains_key("packages/pkg-a"));
        assert!(
            !pkgs.contains_key("node_modules/win-only"),
            "inert platform-incompatible optional dep must be excluded"
        );

        // Verify `dependencies` precedes `bin` inside `packages/pkg-a` (matches `swKeyOrder` in
        // `json-stringify-nice`).
        let deps_idx = rendered.find("\"dependencies\"").unwrap();
        let bin_idx = rendered.find("\"bin\"").unwrap();
        assert!(deps_idx < bin_idx, "rendered:\n{rendered}");
    }

    #[test]
    fn empty_scope_directory_left_by_npm_keeps_the_tree_up_to_date() {
        let lock_raw = r#"{
  "name": "scope-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": { "name": "scope-demo", "version": "1.0.0", "dependencies": { "ms": "2.1.3" } },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "license": "MIT"
    }
  }
}"#;
        let lock = Lockfile::parse(lock_raw).unwrap();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"scope-demo","version":"1.0.0","dependencies":{"ms":"2.1.3"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
        let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));
        let Eligibility::Eligible(plan) =
            Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        fs::create_dir_all(nm.join("ms")).unwrap();
        fs::write(
            nm.join("ms/package.json"),
            r#"{"name":"ms","version":"2.1.3"}"#,
        )
        .unwrap();
        fs::create_dir_all(nm.join("@gone")).unwrap();
        let write_hidden = || {
            let hidden = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
            fs::write(nm.join(HIDDEN_LOCKFILE_NAME), hidden).unwrap();
        };
        write_hidden();
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));

        // A package npm does not know about inside that scope still makes it out of date.
        fs::create_dir_all(nm.join("@gone/stray")).unwrap();
        write_hidden();
        assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
    }

    /// The no-op check still catches a nested package directory newer than the Hidden Lockfile,
    /// and a missing `.bin` link only when its target exists.
    #[cfg(unix)]
    #[test]
    fn noop_check_sees_newer_nested_packages_and_missing_bin_links() {
        let lock_raw = r#"{
  "name": "nested-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "nested-demo",
      "version": "1.0.0",
      "dependencies": { "a": "1.0.0", "b": "1.0.0", "ms": "2.1.3" }
    },
    "node_modules/a": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz",
      "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==",
      "dependencies": { "b": "2.0.0" }
    },
    "node_modules/a/node_modules/b": {
      "version": "2.0.0",
      "resolved": "https://registry.npmjs.org/b/-/b-2.0.0.tgz",
      "integrity": "sha512-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg=="
    },
    "node_modules/b": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/b/-/b-1.0.0.tgz",
      "integrity": "sha512-AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAw=="
    },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBA==",
      "bin": { "ms": "cli.js" }
    }
  }
}"#;
        let lock = Lockfile::parse(lock_raw).unwrap();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"nested-demo","version":"1.0.0","dependencies":{"a":"1.0.0","b":"1.0.0","ms":"2.1.3"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
        let cfg = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
        let Eligibility::Eligible(plan) =
            Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        for dir in ["a/node_modules/b", "b", "ms", ".bin"] {
            fs::create_dir_all(nm.join(dir)).unwrap();
        }
        fs::write(nm.join("ms/cli.js"), "").unwrap();
        std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
        let hidden = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
        let hidden_path = nm.join(HIDDEN_LOCKFILE_NAME);
        fs::write(&hidden_path, hidden).unwrap();
        let lock_mtime = fs::metadata(&hidden_path).unwrap().modified().unwrap();
        // Directories created above are no newer than the Hidden Lockfile written after them.
        let set_mtime = |path: &Path, time: SystemTime| {
            fs::File::open(path).unwrap().set_modified(time).unwrap();
        };
        let older = lock_mtime - std::time::Duration::from_secs(60);
        for dir in [
            "",
            "a",
            "a/node_modules",
            "a/node_modules/b",
            "b",
            "ms",
            ".bin",
        ] {
            set_mtime(&nm.join(dir), older);
        }
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));

        // A package two levels deep, newer than the Hidden Lockfile (`assertNoNewer`).
        let nested = nm.join("a/node_modules/b");
        set_mtime(&nested, lock_mtime + std::time::Duration::from_secs(60));
        assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
        set_mtime(&nested, older);
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));

        // Removing or adding an entry bumps its directory's mtime. Reset both directories after
        // each change, so only the bin check decides the outcome however long the test takes.
        let settle = || {
            for dir in ["ms", ".bin"] {
                set_mtime(&nm.join(dir), older);
            }
        };

        // A missing `.bin` link whose target exists is out of date.
        fs::remove_file(nm.join(".bin/ms")).unwrap();
        settle();
        assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
        // With the target gone too, `bin-links` would skip the link.
        fs::remove_file(nm.join("ms/cli.js")).unwrap();
        settle();
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
        // A dangling link to a missing target is skipped as well.
        std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
        settle();
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
    }

    #[cfg(unix)]
    #[test]
    fn hoisted_hidden_lockfile_uses_the_root_package_json_format() {
        let lock_raw = r#"{
  "name": "format-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": { "name": "format-demo", "version": "1.0.0", "dependencies": { "ms": "2.1.3" } },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "license": "MIT",
      "bin": { "ms": "cli.js" },
      "engines": { "node": ">=8" }
    }
  }
}"#;
        let package_json = "{\r\n\t\"name\": \"format-demo\",\r\n\t\"version\": \"1.0.0\",\r\n\t\"dependencies\": {\r\n\t\t\"ms\": \"2.1.3\"\r\n\t}\r\n}\r\n";
        let lock = Lockfile::parse(lock_raw).unwrap();
        let mut manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(package_json)
                .unwrap()
                .into_owned(),
            workspaces: BTreeMap::new(),
        };
        let cfg = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
        let Eligibility::Eligible(plan) =
            Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };

        let default = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
        assert!(default.starts_with("{\n  \"name\": \"format-demo\",\n"));
        assert!(!default.contains('\t') && !default.contains('\r'));

        manifests.root_format = JsonFormat::detect(package_json);
        let rendered = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
        assert_eq!(
            rendered,
            default.replace("  ", "\t").replace('\n', "\r\n"),
            "same JSON, with tabs and CRLF"
        );

        // A no-op `npm install` puts an existing 2-space file into the current format, and the
        // no-op check accepts the file before and after.
        let tmp = tempfile::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        fs::create_dir_all(nm.join("ms")).unwrap();
        fs::write(
            nm.join("ms/package.json"),
            r#"{"name":"ms","version":"2.1.3","bin":{"ms":"cli.js"}}"#,
        )
        .unwrap();
        fs::create_dir_all(nm.join(".bin")).unwrap();
        std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
        let hidden = nm.join(HIDDEN_LOCKFILE_NAME);
        let needs = |m: &ProjectManifests<'_>| hidden_lockfile_needs_format(tmp.path(), &plan, m);
        let rewrite = |m: &ProjectManifests<'_>| {
            rewrite_hidden_lockfile_format(tmp.path(), &plan, m).unwrap()
        };
        use HiddenLockfileRewrite::{AlreadyCurrent, Rewritten, TreeChanged};
        assert!(
            !needs(&manifests).unwrap(),
            "no Hidden Lockfile: nothing to rewrite"
        );
        fs::write(&hidden, &default).unwrap();
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
        assert!(needs(&manifests).unwrap());
        assert_eq!(rewrite(&manifests), Rewritten);
        assert_eq!(fs::read_to_string(&hidden).unwrap(), rendered);
        assert!(!needs(&manifests).unwrap());
        assert_eq!(rewrite(&manifests), AlreadyCurrent);
        assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
        assert!(
            fs::read_dir(&nm).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")),
            "no temporary file left behind"
        );

        // Back to the defaults, and to an indent that holds a line break, which npm expands with
        // the rest: `{\r\n \r\n\t"` in `package.json` renders as `{\r\n \r\r\n\t"`.
        manifests.root_format = JsonFormat::default();
        assert_eq!(rewrite(&manifests), Rewritten);
        assert_eq!(fs::read_to_string(&hidden).unwrap(), default);
        let mut odd_manifests = manifests.clone();
        odd_manifests.root_format =
            JsonFormat::detect(&package_json.replacen("{\r\n", "{\r\n \r\n", 1));
        assert_eq!(rewrite(&odd_manifests), Rewritten);
        let odd = fs::read_to_string(&hidden).unwrap();
        assert!(odd.starts_with("{\r\n \r\r\n\t\"name\""), "{odd:?}");
        assert!(!needs(&odd_manifests).unwrap());

        // Another install publishes between the lock-free check and the locked rewrite. If it
        // wrote the file in the current format, the rewrite leaves its file alone.
        fs::write(&hidden, &default).unwrap();
        let mut tab_manifests = manifests.clone();
        tab_manifests.root_format = JsonFormat::detect(package_json);
        assert!(needs(&tab_manifests).unwrap());
        let newer = rendered.replace("\"MIT\"", "\"ISC\"");
        fs::write(&hidden, &newer).unwrap();
        assert_eq!(rewrite(&tab_manifests), AlreadyCurrent);
        assert_eq!(fs::read_to_string(&hidden).unwrap(), newer);

        // If it published a tree this plan doesn't match, the install isn't a no-op, whatever
        // format the file is in, and the rewrite leaves the file alone.
        fs::rename(nm.join("ms"), tmp.path().join("ms-moved")).unwrap();
        assert_eq!(rewrite(&tab_manifests), TreeChanged, "current format");
        assert_eq!(fs::read_to_string(&hidden).unwrap(), newer);
        fs::write(&hidden, &default).unwrap();
        assert!(needs(&tab_manifests).unwrap());
        assert_eq!(rewrite(&tab_manifests), TreeChanged, "stale format");
        assert_eq!(fs::read_to_string(&hidden).unwrap(), default);

        // The temporary file is created exclusively: a file already at its path is never
        // truncated, and is left in place.
        fs::rename(tmp.path().join("ms-moved"), nm.join("ms")).unwrap();
        let foreign = nm.join(format!(
            ".npm-reflink-hidden-lockfile-{}-{}.tmp",
            std::process::id(),
            REPLACE_TMP_SEQ.load(std::sync::atomic::Ordering::Relaxed)
        ));
        fs::write(&foreign, "foreign").unwrap();
        // Restoring the package and creating that file bumped the `node_modules` mtime: touch the
        // Hidden Lockfile so the tree check passes and the rewrite reaches the exclusive open.
        fs::File::options()
            .write(true)
            .open(&hidden)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
        assert!(rewrite_hidden_lockfile_format(tmp.path(), &plan, &tab_manifests).is_err());
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "foreign");
        assert_eq!(fs::read_to_string(&hidden).unwrap(), default);
    }

    #[test]
    fn en_locale_cmp_matches_intl_collator_en_for_package_names() {
        // `_` sorts before `-` in UCA/CLDR `en` collation (opposite of ASCII order).
        assert_eq!(en_locale_cmp("foo_bar", "foo-bar"), Ordering::Less);
        assert_eq!(en_locale_cmp("foo-bar", "foo_bar"), Ordering::Greater);
        assert_eq!(
            en_locale_cmp("node_modules/foo_bar", "node_modules/foo-bar"),
            Ordering::Less
        );

        // Full package-name punctuation, digits, and case order verified against Node.js
        // `new Intl.Collator('en')`.
        let expected_order = [
            "_", "-", ",", ";", "!", ".", "'", "(", ")", "@", "*", "/", "&", "+", "=", "~", "$",
            "0", "9", "a", "A", "b", "B", "z", "Z",
        ];
        for pair in expected_order.windows(2) {
            assert_eq!(
                en_locale_cmp(pair[0], pair[1]),
                Ordering::Less,
                "expected {:?} < {:?} in en collation",
                pair[0],
                pair[1]
            );
        }

        // Case breaks ties only after primary weights match across the entire string.
        assert_eq!(en_locale_cmp("aA", "Aa"), Ordering::Less);
        assert_eq!(en_locale_cmp("aB", "Ab"), Ordering::Less);
        assert_eq!(en_locale_cmp("A_b", "a-b"), Ordering::Less);
        assert_eq!(
            en_locale_cmp("node_modules/@a/foo", "node_modules/a"),
            Ordering::Less
        );
    }

    #[test]
    fn format_hidden_lockfile_normalizes_and_preserves_raw_bins_by_mode() {
        let lock_raw = r#"{
  "name": "bin-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "bin-demo",
      "version": "1.0.0",
      "dependencies": {
        "vitest": "1.0.0",
        "single": "1.0.0",
        "empty-target": "1.0.0",
        "empty-obj": "1.0.0"
      }
    },
    "node_modules/vitest": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/vitest/-/vitest-1.0.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "bin": {
        "vitest": "./vitest.mjs"
      }
    },
    "node_modules/single": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/single/-/single-1.0.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQ==",
      "bin": "./cli.js"
    },
    "node_modules/empty-target": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/empty-target/-/empty-target-1.0.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAg==",
      "bin": {
        "bad": "."
      }
    },
    "node_modules/empty-obj": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/empty-obj/-/empty-obj-1.0.0.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAw==",
      "bin": {}
    }
  }
}"#;
        let lock = Lockfile::parse(lock_raw).unwrap();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"bin-demo","version":"1.0.0","dependencies":{"vitest":"1.0.0","single":"1.0.0","empty-target":"1.0.0","empty-obj":"1.0.0"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
        let cfg = NpmConfig::new(Platform::new("darwin", "arm64", None::<String>));
        let Eligibility::Eligible(plan) = Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests)
        else {
            panic!("expected eligible");
        };

        let norm: Value =
            serde_json::from_str(&format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap())
                .unwrap();
        assert_eq!(
            norm["packages"]["node_modules/vitest"]["bin"],
            serde_json::json!({ "vitest": "vitest.mjs" })
        );
        assert_eq!(
            norm["packages"]["node_modules/single"]["bin"],
            serde_json::json!({ "single": "cli.js" })
        );
        assert!(
            norm["packages"]["node_modules/empty-target"]
                .get("bin")
                .is_none()
        );
        assert!(
            norm["packages"]["node_modules/empty-obj"]
                .get("bin")
                .is_none()
        );

        let raw_mode: Value = serde_json::from_str(
            &format_hidden_lockfile_with_mode(
                lock_raw,
                &plan,
                &manifests,
                HiddenBinMode::PreserveRaw,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            raw_mode["packages"]["node_modules/vitest"]["bin"],
            serde_json::json!({ "vitest": "./vitest.mjs" })
        );
        assert_eq!(
            raw_mode["packages"]["node_modules/single"]["bin"],
            serde_json::json!("./cli.js")
        );
        assert_eq!(
            raw_mode["packages"]["node_modules/empty-target"]["bin"],
            serde_json::json!({ "bad": "." })
        );
        // Empty `{}` is stripped by `Shrinkwrap.metaFromNode` even on Noop.
        assert!(
            raw_mode["packages"]["node_modules/empty-obj"]
                .get("bin")
                .is_none()
        );
    }

    #[test]
    fn stringify_nice_orders_js_array_index_keys_first_numerically() {
        let mut obj = Map::new();
        obj.insert("version".to_owned(), Value::String("v.js".to_owned()));
        obj.insert("10".to_owned(), Value::String("ten.js".to_owned()));
        obj.insert("2".to_owned(), Value::String("two.js".to_owned()));
        obj.insert("01".to_owned(), Value::String("zero-one.js".to_owned()));
        obj.insert("4294967295".to_owned(), Value::String("over.js".to_owned()));
        obj.insert("4294967294".to_owned(), Value::String("max.js".to_owned()));
        obj.insert("0".to_owned(), Value::String("zero.js".to_owned()));
        let text =
            stringify_nice(&Value::Object(obj), SW_KEY_ORDER, &JsonFormat::default()).unwrap();
        let expected = "{\n  \"0\": \"zero.js\",\n  \"2\": \"two.js\",\n  \"10\": \"ten.js\",\n  \"4294967294\": \"max.js\",\n  \"version\": \"v.js\",\n  \"01\": \"zero-one.js\",\n  \"4294967295\": \"over.js\"\n}\n";
        assert_eq!(text, expected);

        assert_eq!(js_array_index("0"), Some(0));
        assert_eq!(js_array_index("2"), Some(2));
        assert_eq!(js_array_index("4294967294"), Some(4_294_967_294));
        assert_eq!(js_array_index("4294967295"), None);
        assert_eq!(js_array_index("01"), None);
        assert_eq!(js_array_index("-1"), None);
        assert_eq!(js_array_index(""), None);
    }

    #[test]
    fn raw_bin_diff_paths_exist_preserves_trailing_separator_for_linked() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("node_modules/.bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("vitest"), "#!/bin/sh\n").unwrap();

        let trailing = vec![("node_modules/.bin".to_owned(), "vitest/".to_owned())];
        // `path.join` preserves the trailing `/`, so `existsSync(".../.bin/vitest/")` fails on a
        // non-directory executable file/symlink; `path.resolve` strips the trailing `/`.
        assert!(!raw_bin_diff_paths_exist(dir.path(), &trailing, true));
        #[cfg(unix)]
        assert!(raw_bin_diff_paths_exist(dir.path(), &trailing, false));

        let parent_dir = vec![("node_modules/.bin".to_owned(), "vitest/../".to_owned())];
        assert!(raw_bin_diff_paths_exist(dir.path(), &parent_dir, true));
    }
}
