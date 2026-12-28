use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    eligibility::{NpmRuntime, Plan, PlannedNodeKind},
    fast_path::{
        in_place::mount::same_mount, materializer::PackageMaterializer,
        noop::project_has_any_scripts, options::FastPathOptions, preflight::effective_npm_major,
        publish::set_dir_mode, result::FastPathError, scripts::npm_prepares_links_anyway,
    },
    fault,
    lockfile::{Manifest, ProjectManifests},
    reconcile::keeps_package_without_its_bin,
    umask::Umask,
};

pub(super) mod hoisted;
pub(super) mod linked;
pub(super) mod mount;

pub(crate) struct InPlace {
    pub(crate) full: Box<Plan>,
    pub(crate) delta: InPlaceDelta,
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
    if plan.ignore_scripts && npm_prepares_linked_folders_anyway(opts, plan) {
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
    let delta = if plan.is_linked() {
        InPlaceDelta::Linked(crate::reconcile::plan_linked_reconcile(&opts.cwd, plan)?)
    } else {
        InPlaceDelta::Hoisted(crate::reconcile::plan_reconcile(&opts.cwd, plan)?)
    };
    Ok((delta, lock))
}

fn npm_prepares_linked_folders_anyway(opts: &FastPathOptions, plan: &Plan) -> bool {
    npm_prepares_links_anyway(plan.ignore_scripts, effective_npm_major(opts))
        && plan.nodes.iter().any(|node| {
            matches!(&node.kind, PlannedNodeKind::Link { link_target }
                if has_prepare_script(&opts.cwd.join(link_target)))
        })
}

fn has_prepare_script(folder: &Path) -> bool {
    let path = folder.join("package.json");
    fs::read_to_string(&path).is_ok_and(|raw| {
        Manifest::parse_with_path(&raw, &path).is_ok_and(|manifest| {
            manifest
                .scripts
                .get("prepare")
                .is_some_and(|cmd| !cmd.is_empty())
        })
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
