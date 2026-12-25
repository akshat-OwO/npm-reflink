#[cfg(unix)]
use std::time::Instant;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    eligibility::{NpmRuntime, Plan, PlannedNodeKind},
    fast_path::{
        in_place::mount::same_mount, materializer::PackageMaterializer,
        noop::project_has_any_scripts, options::FastPathOptions, publish::set_dir_mode,
        result::FastPathError,
    },
    fault,
    lockfile::ProjectManifests,
    reconcile::keeps_package_without_its_bin,
    umask::Umask,
};
#[cfg(unix)]
use crate::{
    fast_path::{
        isolation::kept::KeptPackages,
        options::{debug_log, ms},
        store_access::resolve_store_root_for_opts,
    },
    store::Store,
};

pub(super) mod hoisted;
pub(super) mod linked;
pub(super) mod mount;

pub(crate) struct InPlace {
    pub(crate) full: Box<Plan>,
    pub(crate) delta: InPlaceDelta,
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

    fn replaced(&self) -> BTreeSet<&str> {
        let (changed, gone) = match self {
            Self::Hoisted(delta) => (&delta.changed, &delta.removed),
            Self::Linked(delta) => (&delta.changed, &delta.orphans),
        };
        changed.iter().chain(gone).map(String::as_str).collect()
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

pub(crate) fn plan_in_place(
    opts: &FastPathOptions,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
    materializer: &dyn PackageMaterializer,
) -> Result<(InPlaceDelta, Box<dyn Send>), String> {
    if !plan.ignore_scripts && project_has_any_scripts(&opts.cwd, manifests) {
        return Err("the project runs lifecycle scripts".to_owned());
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
    let delta = if plan.is_linked() {
        InPlaceDelta::Linked(crate::reconcile::plan_linked_reconcile(&opts.cwd, plan)?)
    } else {
        InPlaceDelta::Hoisted(crate::reconcile::plan_reconcile(&opts.cwd, plan)?)
    };
    Ok((delta, lock))
}

pub(crate) fn check_kept_packages(
    opts: &FastPathOptions,
    full: &Plan,
    delta: &InPlaceDelta,
    materializer: &dyn PackageMaterializer,
) -> Result<(), String> {
    let needs_private_files = !materializer.hardlinks_enabled();
    if (needs_private_files || (opts.post_resolve() && full.has_git_nodes()))
        && keeps_package_without_its_bin(&opts.cwd, full, &delta.staged())
    {
        return Err("npm reinstalls a kept package whose bin file is missing".to_owned());
    }
    #[cfg(unix)]
    if needs_private_files {
        let start = Instant::now();
        let store = resolve_store_root_for_opts(opts)
            .map(Store::new)
            .map_err(|err| err.to_string())?;
        let files = KeptPackages {
            cwd: &opts.cwd,
            plan: full,
            replaced: &delta.replaced(),
            store: &store,
        }
        .make_private(materializer)?;
        if opts.debug {
            debug_log(format_args!(
                "[npm-reflink] in-place update: gave {files} kept files private copies in {:.2}ms",
                ms(start.elapsed())
            ));
        }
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
