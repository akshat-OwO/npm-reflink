use std::{fs, path::Path, time::SystemTime};

use crate::{
    eligibility::Plan,
    fast_path::{options::FastPathOptions, result::FastPathError},
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenBinMode, HiddenEntries, NoopTree,
        format_hidden_lockfile_with_mode, hidden_lockfile_needs_format,
    },
    lockfile::ProjectManifests,
};

pub(super) enum HiddenLockfileSave {
    Keep,
    MarkRead(SystemTime),
    Write(String),
}

impl HiddenLockfileSave {
    pub(super) fn writes_nothing(&self, cwd: &Path) -> bool {
        match self {
            Self::Keep => true,
            Self::MarkRead(read_at) => !hidden_lockfile_is_older(cwd, *read_at),
            Self::Write(_) => false,
        }
    }
}

pub(super) fn hidden_lockfile_save(
    cwd: &Path,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: NoopTree,
    post_resolve: bool,
) -> Result<HiddenLockfileSave, FastPathError> {
    let unchanged = tree
        .reread_at
        .map_or(HiddenLockfileSave::Keep, HiddenLockfileSave::MarkRead);
    let text_current = (!plan.has_unnormalized_bins || plan.nodes.is_empty())
        && plan.top_entries.is_empty()
        && match tree.entries {
            HiddenEntries::Current => {
                post_resolve || plan.recomputed.is_empty() || plan.recomputed.is_in_hidden_lockfile
            }
            HiddenEntries::FlagsBuiltGyp => post_resolve,
            HiddenEntries::Stale => false,
        }
        && !hidden_lockfile_needs_format(cwd, plan, manifests)?;
    if text_current {
        return Ok(unchanged);
    }
    let expected = format_hidden_lockfile_with_mode(
        lockfile_raw,
        plan,
        manifests,
        HiddenBinMode::PreserveRaw,
    )?;
    let current = fs::read_to_string(cwd.join(HIDDEN_LOCKFILE_REL)).ok();
    Ok(if current.as_deref() == Some(expected.as_str()) {
        unchanged
    } else {
        HiddenLockfileSave::Write(expected)
    })
}

pub(crate) fn noop_writes_nothing(
    opts: &FastPathOptions,
    lockfile_raw: &str,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    tree: NoopTree,
) -> bool {
    let cwd = opts.cwd.as_path();
    hidden_lockfile_save(
        cwd,
        lockfile_raw,
        plan,
        manifests,
        tree,
        opts.post_resolve(),
    )
    .is_ok_and(|save| save.writes_nothing(cwd))
        && plan
            .skipped_parent_dirs
            .iter()
            .all(|dir| fs::symlink_metadata(cwd.join(dir)).is_ok())
}

pub(super) fn hidden_lockfile_is_older(cwd: &Path, than: SystemTime) -> bool {
    fs::metadata(cwd.join(HIDDEN_LOCKFILE_REL))
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| mtime < than)
}
