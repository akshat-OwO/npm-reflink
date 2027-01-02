use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::ControlFlow,
    path::Path,
    sync::Arc,
    time::{Instant, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{LoadedProject, RunCtx, add_skips, finished, plan::preflight};
use crate::{
    counters::{self, Counter},
    eligibility::{Plan, PlanIfUnchanged},
    fast_path::{
        materializer::PackageMaterializer,
        noop::{build_noop_or_fallback, root_has_project_scripts},
        noop_save::noop_changes_nothing,
        options::{FastPathOptions, ResolvedLockfile},
        preflight::noop_runs_scripts,
        result::{FastPathResult, FastPathStatus},
    },
    hidden_lockfile::{HIDDEN_LOCKFILE_REL, noop_tree_state, split_nm_dir_and_entry},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IfUnchanged {
    pub lockfile: FileStamp,
    pub hidden_lockfile: FileStamp,
    pub folders: BTreeMap<String, FileStamp>,
    #[serde(flatten)]
    pub(crate) skips: NpmSkips,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirmable: bool,
    pub result: FastPathResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ns: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NpmSkips {
    Skipped(BTreeSet<String>),
    Unsupported(BTreeSet<String>),
}

impl FileStamp {
    fn of(file: &Path) -> Option<Self> {
        counters::inc(Counter::FsStat);
        let meta = fs::metadata(file).ok()?;
        let since_epoch = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            size: meta.len(),
            mtime_ns: since_epoch.as_nanos().to_string(),
        })
    }
}

impl NpmSkips {
    fn planned_as(ctx: &RunCtx<'_>) -> Option<Self> {
        let plan = &ctx.plan;
        if ctx.config.optional_set_rule().skips_while_unpacking() {
            Some(Self::Unsupported(plan.unpack_skips.unsupported.clone()))
        } else if plan.inert.is_empty() || !ctx.lockfile_raw.contains("\"inBundle\"") {
            Some(Self::Skipped(plan.inert.clone()))
        } else {
            None
        }
    }
}

fn package_folders(cwd: &Path, plan: &Plan) -> Option<BTreeMap<String, FileStamp>> {
    let mut folders = BTreeSet::new();
    let mut commands = BTreeSet::new();
    for node in &plan.nodes {
        let (modules, _) = split_nm_dir_and_entry(&node.path)?;
        folders.insert(modules);
        folders.insert(node.path.rsplit_once('/')?.0);
        commands.insert(format!("{modules}/.bin"));
    }
    let mut stamps = BTreeMap::new();
    for folder in folders {
        stamps.insert(folder.to_owned(), FileStamp::of(&cwd.join(folder))?);
    }
    for folder in commands {
        if let Some(stamp) = FileStamp::of(&cwd.join(&folder)) {
            stamps.insert(folder, stamp);
        }
    }
    Some(stamps)
}

fn npm_says_or_saves_more(plan: &Plan) -> bool {
    !plan.engine_warnings.is_empty()
        || !plan.config_warnings.is_empty()
        || plan.noop_lockfile_save.is_some()
}

pub(super) fn answer_if_unchanged(
    first_run: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    project: LoadedProject,
    plan: PlanIfUnchanged,
) -> Option<IfUnchanged> {
    let (plan, confirmable) = match plan {
        PlanIfUnchanged::Resolved(plan) => (plan, false),
        PlanIfUnchanged::Confirmed(plan) => (plan, true),
    };
    let opts = FastPathOptions {
        debug: false,
        prefetch: false,
        fallback_on_root_scripts: false,
        resolved_lockfile: (!confirmable).then(|| Arc::new(ResolvedLockfile::default())),
        ..first_run.clone()
    };
    let cwd = opts.cwd.as_path();
    let lockfile_path = cwd.join("package-lock.json");
    let lockfile = FileStamp::of(&lockfile_path)?;
    let hidden_lockfile = FileStamp::of(&cwd.join(HIDDEN_LOCKFILE_REL))?;
    if fs::read_to_string(&lockfile_path).ok()? != project.lockfile_raw {
        return None;
    }

    let mut ctx = RunCtx::new(&opts, materializer, project, plan);
    if ctx.plan.is_linked()
        || !ctx.plan.plans_what_it_fetches()
        || !ctx.plan.unpack_skips.unread_bundlers.is_empty()
        || (confirmable && npm_says_or_saves_more(&ctx.plan))
    {
        return None;
    }
    ctx.plan.engine_warnings.clear();
    ctx.plan.config_warnings.clear();
    let ControlFlow::Continue(_) = preflight(&mut ctx) else {
        return None;
    };
    let skips = NpmSkips::planned_as(&ctx)?;
    let folders = package_folders(cwd, &ctx.plan)?;
    let tree = noop_tree_state(cwd, &ctx.plan, &ctx.manifests, Some(&ctx.lockfile_raw))?;
    if tree.installed_bundles_differ {
        return None;
    }
    if tree.may_change_bundles() {
        let mut reread = ctx.plan.clone();
        reread.use_reread_tree(&tree);
        reread
            .use_installed_bundles(cwd, &ctx.lockfile_raw, &ctx.manifests, None)
            .ok()?;
        if !reread.recomputed.is_in_hidden_lockfile {
            return None;
        }
    }
    let result = build_noop_or_fallback(
        &opts,
        &ctx.plan,
        &ctx.lockfile_raw,
        &ctx.manifests,
        &ctx.policy,
        ctx.npm_major,
        &ctx.timings,
        Instant::now(),
        None,
    )?;
    let runs_scripts =
        !ctx.plan.ignore_scripts && root_has_project_scripts(&ctx.manifests.root, cwd);
    if result.status != FastPathStatus::Noop
        || noop_runs_scripts(&result)
        || !materializer.hardlinks_enabled()
        || runs_scripts
        || !noop_changes_nothing(&opts, &ctx.lockfile_raw, &ctx.plan, &ctx.manifests, tree)
    {
        return None;
    }
    let mut result = finished(&ctx, result);
    add_skips(&ctx, &mut result);
    Some(IfUnchanged {
        lockfile,
        hidden_lockfile,
        folders,
        skips,
        confirmable,
        result,
    })
}
