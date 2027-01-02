use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use crate::{
    eligibility::{NpmRuntime, Plan, PlannedNodeKind},
    fast_path::{
        UNWRITABLE_PROJECT_REASON,
        in_place::mount::same_mount,
        materializer::PackageMaterializer,
        noop::{plan_has_linked_prepare, root_scripts_need_npm_in_place, workspaces_have_scripts},
        options::{FastPathOptions, PhaseTimings},
        preflight::effective_npm_major,
        publish::set_dir_mode,
        result::{FastPathError, FastPathResult, FastPathStatus},
        scripts::{links::linked_folders_have_scripts, npm_prepares_links_anyway},
    },
    fault,
    lockfile::ProjectManifests,
    reconcile::keeps_package_without_its_bin,
    umask::Umask,
};

pub(super) mod hoisted;
pub(super) mod linked;
pub(super) mod mount;
pub(super) mod npm_tree;

pub(crate) struct InPlace {
    pub(crate) full: Box<Plan>,
    pub(crate) delta: InPlaceDelta,
    pub(crate) all_mutable: bool,
    pub(crate) checked_trees: Option<BTreeSet<String>>,
    pub(crate) _lock: Box<dyn Send>,
}

pub(crate) enum InPlaceDelta {
    Hoisted(crate::reconcile::Reconcile),
    Linked(crate::reconcile::LinkedReconcile),
}

impl InPlaceDelta {
    pub(crate) fn keeps_bundles(&self, plan: &Plan, staged: &BTreeSet<&str>) -> bool {
        matches!(self, Self::Hoisted(delta) if delta.installed_bundles_differ || plan.keeps_bundles(staged))
    }

    pub(crate) fn left_bundles(&self) -> BTreeSet<String> {
        match self {
            Self::Hoisted(delta) => delta.left_bundles.clone(),
            Self::Linked(_) => BTreeSet::new(),
        }
    }

    pub(crate) fn staged(&self) -> BTreeSet<&str> {
        match self {
            Self::Hoisted(delta) => delta.staged(),
            Self::Linked(delta) => delta.materialized(),
        }
    }
}

pub(crate) const IN_PLACE_STAGE: &str = ".npm-reflink-stage";

pub(crate) const IN_PLACE_TMP_MARKER: &str = ".npm-reflink-tmp-";

pub(crate) const IN_PLACE_OLD_MARKER: &str = ".npm-reflink-old-";

static IN_PLACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn in_place_temp(dir: &Path, marker: &str) -> PathBuf {
    let seq = IN_PLACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(
        "{IN_PLACE_STAGE}{marker}{}-{seq}",
        std::process::id()
    ))
}

pub(crate) fn create_in_place_staging(
    materializer: &dyn PackageMaterializer,
    live_nm: &Path,
) -> Result<PathBuf, FastPathError> {
    let create = |target: &Path| {
        materializer
            .create_staging(target)
            .map_err(|source| FastPathError::Io {
                operation: "create_staging",
                path: target.to_path_buf(),
                source,
            })
    };
    let staged = create(live_nm)?;
    if same_mount(live_nm, &staged) {
        return Ok(staged);
    }
    let _ = materializer.abort_staging(&staged);
    create(&live_nm.join(IN_PLACE_STAGE))
}

pub(super) fn unwritable_project_fallback(
    opts: &FastPathOptions,
    timings: &PhaseTimings,
    total_start: Instant,
) -> FastPathResult {
    let elapsed = total_start.elapsed();
    if opts.debug {
        timings.emit_debug(
            FastPathStatus::Fallback,
            Some(UNWRITABLE_PROJECT_REASON),
            elapsed,
        );
    }
    FastPathResult::fallback(UNWRITABLE_PROJECT_REASON, elapsed)
}

pub(crate) struct PlannedUpdate {
    pub(crate) delta: InPlaceDelta,
    pub(crate) licenses: crate::reconcile::BundleLicenses,
    pub(crate) lock: Box<dyn Send>,
}

pub(crate) fn plan_in_place(
    opts: &FastPathOptions,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    materializer: &dyn PackageMaterializer,
) -> Result<PlannedUpdate, String> {
    let npm_major = effective_npm_major(opts);
    if !plan.ignore_scripts {
        if root_scripts_need_npm_in_place(&manifests.root, npm_major) {
            return Err("the project runs lifecycle scripts".to_owned());
        }
        if workspaces_have_scripts(&opts.cwd, manifests) {
            return Err("a workspace runs lifecycle scripts".to_owned());
        }
        if linked_folders_have_scripts(&opts.cwd, plan, manifests) {
            return Err("a linked folder runs lifecycle scripts".to_owned());
        }
    }
    if npm_prepares_links_anyway(plan.ignore_scripts, npm_major)
        && plan_has_linked_prepare(&opts.cwd, plan, manifests)
    {
        return Err("this npm runs `prepare` in linked folders with --ignore-scripts".to_owned());
    }
    if plan.is_linked() {
        if !opts
            .runtime
            .as_ref()
            .is_some_and(NpmRuntime::supports_linked_in_place)
        {
            return Err("this npm updates a linked tree differently".to_owned());
        }
        if !plan.ignore_scripts
            && let Some(node) = plan.nodes.iter().find(|node| {
                matches!(
                    node.kind,
                    PlannedNodeKind::Package { .. } | PlannedNodeKind::Git { .. }
                ) && (node.mutable || opts.cwd.join(&node.path).join("binding.gyp").is_file())
            })
        {
            return Err(format!("store package `{}` has install scripts", node.path));
        }
    }
    let lock = materializer
        .acquire_project_lock(&opts.cwd.join("node_modules"))
        .map_err(|err| format!("the project lock is unavailable ({err})"))?;
    let (delta, licenses) = if plan.is_linked() {
        (
            InPlaceDelta::Linked(crate::reconcile::plan_linked_reconcile(&opts.cwd, plan)?),
            Default::default(),
        )
    } else {
        let npm_tree = opts
            .resolved_lockfile
            .as_ref()
            .and_then(|resolved| resolved.installed_tree.as_deref());
        let (delta, licenses) =
            crate::reconcile::plan_reconcile_with_licenses(&opts.cwd, plan, npm_tree)?;
        let delta = InPlaceDelta::Hoisted(delta);
        if npm_tree.is_some() && delta.keeps_bundles(plan, &delta.staged()) {
            return Err("npm's tree has bundled packages".to_owned());
        }
        (delta, licenses)
    };
    Ok(PlannedUpdate {
        delta,
        licenses,
        lock,
    })
}

pub(crate) fn check_kept_commands(
    opts: &FastPathOptions,
    full: &Plan,
    delta: &InPlaceDelta,
    materializer: &dyn PackageMaterializer,
) -> Result<(), String> {
    let staged = delta.staged();
    let stages_git = || {
        full.nodes.iter().any(|node| {
            matches!(node.kind, PlannedNodeKind::Git { .. }) && staged.contains(node.path.as_str())
        })
    };
    if (!materializer.hardlinks_enabled() || opts.post_resolve() && stages_git())
        && keeps_package_without_its_bin(&opts.cwd, full, &staged)
    {
        return Err("npm reinstalls a kept package whose bin file is missing".to_owned());
    }
    Ok(())
}

pub(crate) struct CreatedDirs {
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) armed: bool,
}

impl CreatedDirs {
    pub(crate) fn kept() -> Self {
        Self {
            dirs: Vec::new(),
            armed: false,
        }
    }

    pub(crate) fn ensure(&mut self, dir: &Path, umask: Umask) -> Result<(), FastPathError> {
        let mut missing = Vec::new();
        let mut cur = dir;
        while fs::symlink_metadata(cur).is_err() {
            missing.push(cur.to_path_buf());
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
        for path in missing.into_iter().rev() {
            match fault::step("parent-dir-created", || fs::create_dir(&path)) {
                Ok(()) => {
                    set_dir_mode(&path, umask)?;
                    self.dirs.push(path);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(FastPathError::Io {
                        operation: "create_dir",
                        path,
                        source,
                    });
                }
            }
        }
        Ok(())
    }
}

impl Drop for CreatedDirs {
    fn drop(&mut self) {
        if self.armed {
            for dir in self.dirs.drain(..).rev() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}
