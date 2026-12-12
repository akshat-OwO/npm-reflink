//! Fast-Path Prefetch in one run (`fast-path --prefetch-session`): materializes each Store Entry
//! into the staging trees as soon as the hook reports it stored, while the other downloads
//! continue, instead of materializing every package after the last one arrives.
//!
//! The hook starts fetching the first round from the answer of its own first run, so the session
//! never holds a download back: its opening run plans that round beside the downloads, without
//! answering it and without installing.
//!
//! Each round still runs the whole Fast-Path again ([`run_fast_path_inner`]): it plans, checks the
//! Package Store, resolves the scripts and decides as a run after a prefetch always did. Only its
//! Materialization step changes: it adopts each package and link staged early that matches what
//! that run would create at the same path (the same Store Entry, mutability and npm `umask`, or
//! the same link target), removes the others, and materializes the rest. Nothing reaches `node_modules` before
//! the run's own swap, so a fallback still leaves `node_modules` unchanged.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use rayon::prelude::*;

use super::{
    DeferredTrash, FastPathError, FastPathOptions, FastPathResult, FastPathStatus, GitSessionError,
    PackageMaterializer, create_dir_symlink, debug_log, ms, read_pkg_install_scripts,
    relative_posix_path, resolve_planned_in_staged, run_fast_path_inner, set_dir_mode,
};
use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind, node_modules_depth},
    lockfile::ProjectManifests,
    store::{EntryKind, Integrity, Store, StoreEntry},
    store_lock::StoreReadGuard,
    umask::Umask,
};

/// Reason string returned when the hook ends a prefetch session before it reported the round
/// fetched: a download failed, or the hook exited.
pub const PREFETCH_SESSION_REASON: &str = "prefetch-session";

/// What the hook reports while it fetches a round of a prefetch session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefetchEvent {
    /// This Store Entry is now in the Package Store.
    Stored(Integrity),
    /// Every request of the round was fetched (and stored, unless `cache_only`). `cache_only`:
    /// some of them were, so the next run plans with the prefetch on.
    Fetched { cache_only: bool },
}

/// The hook's side of a prefetch session (`fast-path --prefetch-session`).
pub trait PrefetchSession {
    /// Sends `answer`, a [`FastPathStatus::Prefetch`] result.
    fn answer(&mut self, answer: &FastPathResult) -> Result<(), GitSessionError>;

    /// Waits for the hook's next event.
    fn next_event(&mut self) -> Result<PrefetchEvent, GitSessionError>;

    /// Returns the next event the hook already sent, without waiting.
    fn poll_event(&mut self) -> Option<Result<PrefetchEvent, GitSessionError>>;

    /// Called once the packages of a fetched round are staged, before the run plans again.
    fn round_staged(&mut self) {}
}

/// [`super::run_fast_path`] with every prefetch round in this one run, started once the hook's
/// own run answered [`FastPathStatus::Prefetch`] with [`FastPathResult::early_staging`]. The hook
/// fetches that answer's requests at once: the opening run plans the same round beside the
/// downloads, and answers nothing. Each later [`FastPathStatus::Prefetch`] answer goes to
/// `session`. The packages the hook reports stored are materialized into private staging trees
/// while it fetches the rest, and the run after the last round adopts them (see the module docs).
/// Never returns [`FastPathStatus::Prefetch`]: a session that ends before the hook reported a
/// round fetched falls back with [`PREFETCH_SESSION_REASON`].
///
/// As with a run per round, a round that fetched `cache_only` packages plans again with the
/// prefetch on, and the round after any other runs with it off, so anything still missing falls
/// back.
pub fn run_fast_path_with_prefetch_session(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    session: &mut dyn PrefetchSession,
) -> Result<FastPathResult, FastPathError> {
    let start = Instant::now();
    let mut early = EarlyStaging::new(materializer, opts.defer_delete, opts.debug);
    let mut round = opts.clone();
    round.prefetch = true;
    let mut result = loop {
        let answer = run_fast_path_inner(&round, materializer, None, Some(&mut early))?;
        let opening = early.end_opening();
        if !opening {
            if answer.status != FastPathStatus::Prefetch {
                break answer;
            }
            if let Err(err) = session.answer(&answer) {
                break FastPathResult::fallback(
                    format!("{PREFETCH_SESSION_REASON}: {err}"),
                    start.elapsed(),
                );
            }
        } else if answer.status != FastPathStatus::Prefetch {
            // The hook fetches its round anyway. The run after it decides.
            early.discard();
        }
        let round_start = Instant::now();
        let before = early.staged();
        // Links, and packages already in the Package Store, stage while the downloads run.
        early.stage(&[]);
        let cache_only = match follow_round(session, &mut early) {
            Ok(cache_only) => cache_only,
            Err(err) => {
                break FastPathResult::fallback(
                    format!("{PREFETCH_SESSION_REASON}: {err}"),
                    start.elapsed(),
                );
            }
        };
        if opts.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: staged {} nodes during a {:.2}ms round",
                early.staged() - before,
                ms(round_start.elapsed()),
            ));
        }
        round.prefetch = cache_only;
    };
    // Whatever the last run did not adopt, such as the trees of a run that fell back.
    let parked = early.finish();
    if !parked.is_empty() {
        match &mut result.deferred_trash {
            Some(trash) => trash.entries.extend(parked.entries),
            None => result.deferred_trash = Some(parked.into_trash()),
        }
    }
    Ok(result)
}

/// Stages what the hook reports stored until it reports the round fetched, and returns whether
/// that round fetched `cache_only` packages. Events that arrive while a batch materializes are
/// staged together.
fn follow_round(
    session: &mut dyn PrefetchSession,
    early: &mut EarlyStaging<'_>,
) -> Result<bool, GitSessionError> {
    loop {
        let mut stored = Vec::new();
        let mut fetched = None;
        let mut event = Some(session.next_event());
        while let Some(next) = event {
            match next? {
                PrefetchEvent::Stored(integrity) => stored.push(integrity),
                PrefetchEvent::Fetched { cache_only } => {
                    fetched = Some(cache_only);
                    break;
                }
            }
            event = session.poll_event();
        }
        early.stage(&stored);
        if let Some(cache_only) = fetched {
            session.round_staged();
            return Ok(cache_only);
        }
    }
}

/// Staging trees that a session fills before its last run, and what each node staged in them
/// was created from.
pub(super) struct EarlyStaging<'m> {
    materializer: &'m dyn PackageMaterializer,
    defer_delete: bool,
    debug: bool,
    /// Until the opening run returns: it plans the round the hook already fetches.
    opening: bool,
    state: Option<Staged>,
    parked: Parked,
}

/// Trees parked in the Package Store's trash for a detached remover.
#[derive(Default)]
struct Parked {
    store_root: Option<PathBuf>,
    entries: Vec<OsString>,
}

impl Parked {
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn into_trash(self) -> DeferredTrash {
        DeferredTrash {
            store_root: self.store_root.unwrap_or_default(),
            entries: self.entries,
        }
    }
}

struct Staged {
    store: Store,
    /// Keeps `gc` from evicting a Store Entry while it is cloned, between the runs' own guards.
    _guard: StoreReadGuard,
    cwd: PathBuf,
    /// The staging tree of each `node_modules` root, keyed like `required_nm_roots`.
    roots: BTreeMap<String, PathBuf>,
    /// Every package and link created in `roots`, by lockfile path.
    done: BTreeMap<String, StagedNode>,
    /// A Materialization failed and may have left part of a package behind.
    broken: bool,
    round: Round,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StagedNode {
    Package {
        integrity: Integrity,
        mutable: bool,
        /// The npm `umask` its file modes were set under.
        npm_umask: Umask,
    },
    /// A link to the plan's `link_target`.
    Link { target: String },
}

/// The nodes of the latest round's plan, and which of their Store Entries are present.
struct Round {
    targets: Vec<Target>,
    /// The package targets of each Store Entry.
    by_integrity: BTreeMap<Integrity, Vec<usize>>,
    available: BTreeSet<Integrity>,
    /// The targets, as `(depth, index)`, that can be created but are not staged yet: links, and
    /// packages whose Store Entry is present. Some wait for the package above them.
    waiting: BTreeSet<(usize, usize)>,
    all_mutable: bool,
    npm_umask: Umask,
    prepared: bool,
}

impl Round {
    /// Notes the Store Entries in `present`, and queues their targets that `done` lacks.
    fn note_present(
        &mut self,
        present: impl IntoIterator<Item = Integrity>,
        done: &BTreeMap<String, StagedNode>,
    ) {
        for integrity in present {
            if !self.available.insert(integrity) {
                continue;
            }
            let indices = self
                .by_integrity
                .get(&integrity)
                .cloned()
                .unwrap_or_default();
            for index in indices {
                self.queue(index, done);
            }
        }
    }

    fn queue(&mut self, index: usize, done: &BTreeMap<String, StagedNode>) {
        let target = &self.targets[index];
        if target.parent != Parent::Other && !done.contains_key(&target.path) {
            self.waiting.insert((target.depth, index));
        }
    }
}

struct Target {
    path: String,
    depth: usize,
    parent: Parent,
    kind: TargetKind,
}

enum TargetKind {
    Package {
        integrity: Integrity,
        node_mutable: bool,
        has_bundle_dependencies: bool,
    },
    Link {
        link_target: String,
    },
}

/// `path` relative to `root` as a POSIX path, when `path` is strictly under `root` and every
/// component is plain UTF-8.
fn relative_posix_path_under(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_str()?),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The nearest planned node above a node, which Materialization must create first: a cloned
/// directory takes its whole path, so a parent package can't be cloned around a nested one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Parent {
    /// Only directories the staging tree creates.
    None,
    /// A package, staged first.
    Package(String),
    /// A link, a bundled package or a Git dependency: left to the last run.
    Other,
}

/// What a run's Materialization takes over from the early staging.
pub(super) struct Adopted {
    pub(super) roots: BTreeMap<String, PathBuf>,
    pub(super) done: BTreeSet<String>,
}

/// What a round needs from the run that answers its prefetch.
pub(super) struct RoundPlan<'a> {
    pub(super) cwd: &'a Path,
    pub(super) plan: &'a Plan,
    pub(super) store: &'a Store,
    pub(super) required_nm_roots: &'a BTreeSet<String>,
    /// The Store Entries the run found present.
    pub(super) present: &'a BTreeSet<Integrity>,
    pub(super) root_scripts: bool,
}

/// A package or link ready to create at `dst`.
struct Ready<'t> {
    key: (usize, usize),
    target: &'t Target,
    dst: PathBuf,
    how: Create,
}

/// A node created in a staging tree: its `waiting` key, lockfile path and what it is.
type Created = ((usize, usize), String, StagedNode);

enum Create {
    Package { entry: StoreEntry, mutable: bool },
    Link { relative: String },
}

impl<'m> EarlyStaging<'m> {
    fn new(materializer: &'m dyn PackageMaterializer, defer_delete: bool, debug: bool) -> Self {
        Self {
            materializer,
            defer_delete,
            debug,
            opening: true,
            state: None,
            parked: Parked::default(),
        }
    }

    /// Whether the run in progress is the opening one, which plans the round the hook already
    /// fetches: it answers that round even when nothing is missing any more, and never installs.
    pub(super) fn plan_only(&self) -> bool {
        self.opening
    }

    /// Ends the opening run, and returns whether it was the opening one.
    fn end_opening(&mut self) -> bool {
        std::mem::replace(&mut self.opening, false)
    }

    /// The staging trees created so far, as POSIX paths relative to the project root. They are
    /// this process's own: a run's workspace discovery skips exactly these paths, since npm never
    /// sees them, and a glob such as `packages/**` would otherwise read the packages staged under
    /// a workspace's `node_modules` sibling as workspaces.
    pub(super) fn owned_paths(&self) -> BTreeSet<String> {
        let Some(state) = &self.state else {
            return BTreeSet::new();
        };
        state
            .roots
            .values()
            .filter_map(|staged| relative_posix_path_under(&state.cwd, staged))
            .collect()
    }

    fn staged(&self) -> usize {
        self.state.as_ref().map_or(0, |state| state.done.len())
    }

    /// Takes the plan of the round a run is about to answer (one [`can_stage_early`] accepts).
    /// Keeps what earlier rounds staged that still fits this plan, and removes the rest.
    pub(super) fn plan_round(&mut self, round: &RoundPlan<'_>) {
        let plan = round.plan;
        let npm_umask = Umask::new(plan.npm_umask);
        let planned: BTreeMap<&str, &PlannedNode> = plan
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node))
            .collect();
        let mut targets = Vec::with_capacity(plan.nodes.len());
        for node in &plan.nodes {
            let kind = match &node.kind {
                PlannedNodeKind::Package { integrity, .. } => {
                    let Ok(integrity) = Integrity::parse(integrity) else {
                        self.discard();
                        return;
                    };
                    TargetKind::Package {
                        integrity,
                        node_mutable: node.mutable,
                        has_bundle_dependencies: node.has_bundle_dependencies,
                    }
                }
                PlannedNodeKind::Link { link_target } => TargetKind::Link {
                    link_target: link_target.clone(),
                },
                _ => continue,
            };
            targets.push(Target {
                path: node.path.clone(),
                depth: node_modules_depth(&node.path),
                parent: parent_of(&node.path, &planned),
                kind,
            });
        }
        let mut by_integrity: BTreeMap<Integrity, Vec<usize>> = BTreeMap::new();
        for (index, target) in targets.iter().enumerate() {
            if let TargetKind::Package { integrity, .. } = &target.kind {
                by_integrity.entry(*integrity).or_default().push(index);
            }
        }
        let mut next = Round {
            targets,
            by_integrity,
            available: BTreeSet::new(),
            waiting: BTreeSet::new(),
            all_mutable: !plan.ignore_scripts && round.root_scripts,
            npm_umask,
            prepared: false,
        };
        // A plan that grew (after `cache_only` fetches) can move a few nodes: under
        // `install-strategy=linked`, a package's store path names its dependencies.
        if let Some(state) = &self.state {
            let fits = !state.broken
                && state
                    .roots
                    .keys()
                    .all(|rel| round.required_nm_roots.contains(rel));
            // Modes set under another npm `umask` (the config changed between two plans) don't fit.
            let unfit = unfit_nodes(&state.done, &planned, |_, staged| {
                staged_under(staged, npm_umask)
            });
            if !fits || !self.prune(&unfit) {
                self.discard();
            }
        }
        let empty = BTreeMap::new();
        let done = self.state.as_ref().map_or(&empty, |state| &state.done);
        next.note_present(round.present.iter().copied(), done);
        for index in 0..next.targets.len() {
            if matches!(next.targets[index].kind, TargetKind::Link { .. }) {
                next.queue(index, done);
            }
        }
        if self.state.is_none() {
            let Ok(guard) = round.store.read_guard() else {
                return;
            };
            self.state = Some(Staged {
                store: round.store.clone(),
                _guard: guard,
                cwd: round.cwd.to_path_buf(),
                roots: BTreeMap::new(),
                done: BTreeMap::new(),
                broken: false,
                round: next,
            });
        } else if let Some(state) = &mut self.state {
            state.round = next;
        }
        let Some(state) = &mut self.state else {
            return;
        };
        for rel in round.required_nm_roots {
            if state.roots.contains_key(rel) {
                continue;
            }
            match self.materializer.create_staging(&state.cwd.join(rel)) {
                Ok(staged) => {
                    state.roots.insert(rel.clone(), staged);
                }
                Err(_) => {
                    state.broken = true;
                    break;
                }
            }
        }
        if state.broken {
            self.discard();
        }
    }

    /// Notes `stored` as present and creates every node of the round that is now ready: a link,
    /// or a package whose Store Entry is present, below a package that is staged, if any.
    fn stage(&mut self, stored: &[Integrity]) {
        let materializer = self.materializer;
        let Some(state) = &mut self.state else {
            return;
        };
        if state.broken {
            return;
        }
        state
            .round
            .note_present(stored.iter().copied(), &state.done);
        if state.round.waiting.is_empty() {
            return;
        }
        // Shallower first, so a package stages before the nodes inside it in the same call.
        let waiting: Vec<(usize, usize)> = state.round.waiting.iter().copied().collect();
        let store = &state.store;
        let writable_store = store.publishes_writable_entries();
        let mut start = 0;
        while start < waiting.len() {
            let depth = waiting[start].0;
            let end = start
                + waiting[start..]
                    .iter()
                    .take_while(|(d, _)| *d == depth)
                    .count();
            let mut level: Vec<Ready<'_>> = Vec::new();
            for &key in &waiting[start..end] {
                let target = &state.round.targets[key.1];
                let parent_staged = match &target.parent {
                    Parent::None => true,
                    Parent::Package(parent) => state.done.contains_key(parent),
                    Parent::Other => false,
                };
                if !parent_staged {
                    continue;
                }
                let how = match &target.kind {
                    TargetKind::Package {
                        integrity,
                        node_mutable,
                        has_bundle_dependencies,
                    } => {
                        // An entry the last run would migrate to a writable one first stays
                        // for it.
                        let entry = store.lookup(integrity).filter(|entry| {
                            !(entry.kind() == EntryKind::ReadOnly && writable_store)
                        });
                        let Some(entry) = entry else {
                            state.round.waiting.remove(&key);
                            continue;
                        };
                        let mutable = state.round.all_mutable
                            || *node_mutable
                            || needs_private_files(
                                *node_mutable,
                                *has_bundle_dependencies,
                                entry.path(),
                            );
                        Create::Package { entry, mutable }
                    }
                    TargetKind::Link { link_target } => {
                        let parent_posix = target.path.rsplit_once('/').map_or("", |(p, _)| p);
                        Create::Link {
                            relative: relative_posix_path(parent_posix, link_target),
                        }
                    }
                };
                let Ok(dst) = resolve_planned_in_staged(&state.cwd, &state.roots, &target.path)
                else {
                    state.broken = true;
                    return;
                };
                level.push(Ready {
                    key,
                    target,
                    dst,
                    how,
                });
            }
            start = end;
            if level.is_empty() {
                continue;
            }
            if !state.round.prepared
                && let Some(entry) = level.iter().find_map(|ready| match &ready.how {
                    Create::Package { entry, .. } => Some(entry),
                    Create::Link { .. } => None,
                })
            {
                state.round.prepared = true;
                for staged_root in state.roots.values() {
                    materializer.prepare_pair(entry.path(), staged_root, true);
                }
            }
            let parents: BTreeSet<&Path> = level
                .iter()
                .filter_map(|ready| ready.dst.parent())
                .collect();
            for parent in parents {
                if fs::create_dir_all(parent).is_err()
                    || set_dir_mode(parent, materializer.umask()).is_err()
                {
                    state.broken = true;
                    return;
                }
            }
            let npm_umask = state.round.npm_umask;
            let created: Vec<Option<Created>> = level
                .par_iter()
                .map(|ready| {
                    let node = match (&ready.how, &ready.target.kind) {
                        (
                            Create::Package { entry, mutable },
                            TargetKind::Package { integrity, .. },
                        ) => materializer
                            .materialize_package(entry, &ready.dst, *mutable, npm_umask)
                            .ok()
                            .map(|()| StagedNode::Package {
                                integrity: *integrity,
                                mutable: *mutable,
                                npm_umask,
                            }),
                        (Create::Link { relative }, TargetKind::Link { link_target }) => {
                            create_dir_symlink(Path::new(relative), &ready.dst)
                                .ok()
                                .map(|()| StagedNode::Link {
                                    target: link_target.clone(),
                                })
                        }
                        _ => None,
                    };
                    node.map(|node| (ready.key, ready.target.path.clone(), node))
                })
                .collect();
            for node in created {
                match node {
                    Some((key, path, node)) => {
                        state.round.waiting.remove(&key);
                        state.done.insert(path, node);
                    }
                    None => state.broken = true,
                }
            }
            if state.broken {
                return;
            }
        }
    }

    /// Hands the staging trees to a run's Materialization, keeping each staged node that the run
    /// would create at its path (`mutable` gives the mutability it decided for each package, and
    /// the plan's npm `umask` the modes), and removing the others. Returns `None` once it discarded the trees instead, and the run then
    /// stages everything itself.
    pub(super) fn adopt(
        &mut self,
        plan: &Plan,
        required_nm_roots: &BTreeSet<String>,
        mutable: impl Fn(&PlannedNode) -> bool,
    ) -> Option<Adopted> {
        let state = self.state.as_ref()?;
        let planned: BTreeMap<&str, &PlannedNode> = plan
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node))
            .collect();
        let fits = !state.broken
            && state
                .roots
                .keys()
                .all(|rel| required_nm_roots.contains(rel));
        let npm_umask = Umask::new(plan.npm_umask);
        let unfit = unfit_nodes(&state.done, &planned, |node, staged| match staged {
            StagedNode::Package { mutable: was, .. } => {
                mutable(node) == *was && staged_under(staged, npm_umask)
            }
            StagedNode::Link { .. } => true,
        });
        if !fits || !self.prune(&unfit) {
            self.discard();
            return None;
        }
        let state = self.state.take()?;
        Some(Adopted {
            roots: state.roots,
            done: state.done.into_keys().collect(),
        })
    }

    /// Removes the staged nodes at `unfit` (and any staged inside them), and the directories the
    /// staging created above them that are now empty, so a run creates those paths afresh. A
    /// removed package is parked for a detached remover when it can be. Returns `false`, having
    /// removed nothing, when a node to remove lies inside a staged package that stays, whose Store
    /// Entry may hold the directories between them; the caller then discards everything.
    fn prune(&mut self, unfit: &[String]) -> bool {
        let Some(state) = &mut self.state else {
            return true;
        };
        if unfit.is_empty() {
            return true;
        }
        let removed: BTreeSet<&str> = unfit.iter().map(String::as_str).collect();
        let enclosed = state.done.keys().any(|kept| {
            !removed.contains(kept.as_str()) && unfit.iter().any(|path| is_inside(path, kept))
        });
        if enclosed {
            return false;
        }
        for path in unfit {
            // Already gone with a package around it.
            let Some(node) = state.done.remove(path) else {
                continue;
            };
            state.done.retain(|staged, _| !is_inside(staged, path));
            let Ok(dst) = resolve_planned_in_staged(&state.cwd, &state.roots, path) else {
                return false;
            };
            let gone = match node {
                StagedNode::Link { .. } => fs::remove_file(&dst).is_ok(),
                StagedNode::Package { .. } => {
                    if self.defer_delete
                        && let Ok(name) = state.store.park_for_deletion(&dst)
                    {
                        self.parked.store_root = Some(state.store.root().to_path_buf());
                        self.parked.entries.push(name);
                        true
                    } else {
                        fs::remove_dir_all(&dst).is_ok()
                    }
                }
            };
            if !gone {
                return false;
            }
            let mut parent = dst.parent();
            while let Some(current) = parent {
                if state.roots.values().any(|root| root == current)
                    || fs::remove_dir(current).is_err()
                {
                    break;
                }
                parent = current.parent();
            }
        }
        if self.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: removed {} staged nodes that no longer fit",
                unfit.len()
            ));
        }
        true
    }

    /// Parks the staging trees for a detached remover, or removes them now when they can't be
    /// parked.
    pub(super) fn discard(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        if self.debug {
            debug_log(format_args!(
                "[npm-reflink] prefetch session: discarded {} nodes staged early",
                state.done.len()
            ));
        }
        for staged in state.roots.into_values() {
            if self.defer_delete
                && let Ok(name) = state.store.park_for_deletion(&staged)
            {
                self.parked.store_root = Some(state.store.root().to_path_buf());
                self.parked.entries.push(name);
                continue;
            }
            let _ = self.materializer.abort_staging(&staged);
        }
    }

    /// Discards what no run adopted, and returns the trees parked for a detached remover.
    fn finish(mut self) -> Parked {
        self.discard();
        std::mem::take(&mut self.parked)
    }
}

impl Drop for EarlyStaging<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            for staged in state.roots.into_values() {
                let _ = self.materializer.abort_staging(&staged);
            }
        }
    }
}

/// Whether a prefetch session can stage `plan`'s packages while the hook fetches them. A
/// workspace's install script makes every package mutable, but only once the run resolves the
/// Script Policy: such installs (with scripts on) are left to the run after the downloads, and the
/// hook then starts no session.
pub(super) fn can_stage_early(cwd: &Path, plan: &Plan, manifests: &ProjectManifests<'_>) -> bool {
    plan.ignore_scripts
        || manifests
            .workspaces
            .iter()
            .all(|(rel, ws)| ws.resolve_install_scripts(&cwd.join(rel), true).is_empty())
}

/// Whether a staged package's modes were set under `npm_umask`. Links have no modes of their own.
fn staged_under(staged: &StagedNode, npm_umask: Umask) -> bool {
    match staged {
        StagedNode::Package { npm_umask: was, .. } => *was == npm_umask,
        StagedNode::Link { .. } => true,
    }
}

/// Whether the lockfile path `path` lies inside the node at `outer`.
fn is_inside(path: &str, outer: &str) -> bool {
    path.len() > outer.len() && path.starts_with(outer) && path[outer.len()..].starts_with('/')
}

/// The staged nodes that `planned` doesn't keep, in path order: each kept one is a node of
/// `planned` at the same path, a package from the same Store Entry that `same` accepts or a link
/// to the same target, below a parent that is staged and kept too.
fn unfit_nodes(
    done: &BTreeMap<String, StagedNode>,
    planned: &BTreeMap<&str, &PlannedNode>,
    same: impl Fn(&PlannedNode, &StagedNode) -> bool,
) -> Vec<String> {
    let mut unfit: Vec<String> = Vec::new();
    // A parent's path sorts before the paths inside it, so its verdict is known first.
    for (path, staged) in done {
        let fits = planned.get(path.as_str()).is_some_and(|node| {
            let same_kind = match (&node.kind, staged) {
                (
                    PlannedNodeKind::Package { integrity, .. },
                    StagedNode::Package { integrity: was, .. },
                ) => Integrity::parse(integrity).ok() == Some(*was),
                (PlannedNodeKind::Link { link_target }, StagedNode::Link { target }) => {
                    link_target == target
                }
                _ => false,
            };
            same_kind
                && same(node, staged)
                && match parent_of(path, planned) {
                    Parent::None => true,
                    Parent::Package(parent) => {
                        done.contains_key(&parent) && !unfit.contains(&parent)
                    }
                    Parent::Other => false,
                }
        });
        if !fits {
            unfit.push(path.clone());
        }
    }
    unfit
}

/// The nearest planned node above `path`: each `<prefix>/node_modules/<name>` path lies inside
/// `<prefix>` when `<prefix>` is a node.
fn parent_of(path: &str, planned: &BTreeMap<&str, &PlannedNode>) -> Parent {
    let mut rest = path;
    while let Some(idx) = rest.rfind("/node_modules/") {
        rest = &rest[..idx];
        if let Some(node) = planned.get(rest) {
            return match node.kind {
                PlannedNodeKind::Package { .. } => Parent::Package(rest.to_owned()),
                _ => Parent::Other,
            };
        }
    }
    Parent::None
}

/// Whether the run's script resolution will make this package mutable although its lockfile entry
/// has no `hasInstallScript`: its Store Entry holds a `node_modules/` directory, it bundles
/// dependencies, or it has a `binding.gyp` and install scripts (see `resolve_plan_scripts` and
/// `verify_bundled_store_entries`). The run checks its own answer before it adopts the package.
fn needs_private_files(
    node_mutable: bool,
    has_bundle_dependencies: bool,
    entry_dir: &Path,
) -> bool {
    has_bundle_dependencies
        || fs::symlink_metadata(entry_dir.join("node_modules")).is_ok()
        || (!node_mutable
            && entry_dir.join("binding.gyp").is_file()
            && !read_pkg_install_scripts(entry_dir, false).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, kind: PlannedNodeKind) -> PlannedNode {
        PlannedNode {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            version: None,
            kind,
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::new(),
        }
    }

    fn package(path: &str) -> PlannedNode {
        node(
            path,
            PlannedNodeKind::Package {
                integrity: "sha512-AAAA".to_owned(),
                resolved: None,
                derived: None,
            },
        )
    }

    fn package_with(path: &str, integrity: &Integrity) -> PlannedNode {
        node(
            path,
            PlannedNodeKind::Package {
                integrity: integrity.to_sri(),
                resolved: None,
                derived: None,
            },
        )
    }

    #[test]
    fn staged_packages_fit_only_the_same_package_at_the_same_path() {
        let a = Integrity::from_sha512_bytes([1; 64]);
        let b = Integrity::from_sha512_bytes([2; 64]);
        let staged = |integrity: Integrity| StagedNode::Package {
            integrity,
            mutable: false,
            npm_umask: Umask::new(0o022),
        };
        let done: BTreeMap<String, StagedNode> = [
            ("node_modules/a".to_owned(), staged(a)),
            ("node_modules/a/node_modules/b".to_owned(), staged(b)),
        ]
        .into();
        let fits = |nodes: &[PlannedNode]| {
            let planned: BTreeMap<&str, &PlannedNode> =
                nodes.iter().map(|n| (n.path.as_str(), n)).collect();
            unfit_nodes(&done, &planned, |_, _| true)
        };
        let same = [
            package_with("node_modules/a", &a),
            package_with("node_modules/a/node_modules/b", &b),
            package_with("node_modules/c", &b),
        ];
        assert_eq!(fits(&same), Vec::<String>::new());
        // Another Store Entry at a staged path, and so the package staged inside it.
        assert_eq!(
            fits(&[
                package_with("node_modules/a", &b),
                package_with("node_modules/a/node_modules/b", &b),
            ]),
            ["node_modules/a", "node_modules/a/node_modules/b"]
        );
        // A staged package the plan no longer has.
        assert_eq!(
            fits(&[package_with("node_modules/a", &a)]),
            ["node_modules/a/node_modules/b"]
        );
        // A package staged while the plan left out the package around it, which the plan now
        // has: that package can't be cloned around it.
        let nested: BTreeMap<String, StagedNode> =
            [("node_modules/a/node_modules/b".to_owned(), staged(b))].into();
        let outer = [
            package_with("node_modules/a", &a),
            package_with("node_modules/a/node_modules/b", &b),
        ];
        let planned: BTreeMap<&str, &PlannedNode> =
            outer.iter().map(|n| (n.path.as_str(), n)).collect();
        assert_eq!(
            unfit_nodes(&nested, &planned, |_, _| true),
            ["node_modules/a/node_modules/b"]
        );
        let planned: BTreeMap<&str, &PlannedNode> =
            outer[1..].iter().map(|n| (n.path.as_str(), n)).collect();
        assert!(unfit_nodes(&nested, &planned, |_, _| true).is_empty());
        // A staged path the plan now links.
        assert_eq!(
            fits(&[
                node(
                    "node_modules/a",
                    PlannedNodeKind::Link {
                        link_target: "packages/a".to_owned(),
                    },
                ),
                package_with("node_modules/a/node_modules/b", &b),
            ]),
            ["node_modules/a", "node_modules/a/node_modules/b"]
        );
        // The run decided another mutability.
        let planned: BTreeMap<&str, &PlannedNode> =
            same.iter().map(|n| (n.path.as_str(), n)).collect();
        assert_eq!(
            unfit_nodes(&done, &planned, |node, staged| {
                (node.path == "node_modules/a")
                    == matches!(staged, StagedNode::Package { mutable: true, .. })
            }),
            ["node_modules/a", "node_modules/a/node_modules/b"]
        );
    }

    /// A plan whose npm `umask` changed since a package was staged (`.npmrc` edited between two
    /// rounds, or before the last run) gets that package afresh, and everything staged inside it.
    #[test]
    fn staged_packages_fit_only_the_same_npm_umask() {
        let a = Integrity::from_sha512_bytes([1; 64]);
        let b = Integrity::from_sha512_bytes([2; 64]);
        let staged = |integrity: Integrity, umask: u32| StagedNode::Package {
            integrity,
            mutable: false,
            npm_umask: Umask::new(umask),
        };
        let done: BTreeMap<String, StagedNode> = [
            ("node_modules/a".to_owned(), staged(a, 0o000)),
            ("node_modules/a/node_modules/b".to_owned(), staged(b, 0o077)),
            (
                "node_modules/l".to_owned(),
                StagedNode::Link {
                    target: "packages/l".to_owned(),
                },
            ),
        ]
        .into();
        let nodes = [
            package_with("node_modules/a", &a),
            package_with("node_modules/a/node_modules/b", &b),
            node(
                "node_modules/l",
                PlannedNodeKind::Link {
                    link_target: "packages/l".to_owned(),
                },
            ),
        ];
        let planned: BTreeMap<&str, &PlannedNode> =
            nodes.iter().map(|n| (n.path.as_str(), n)).collect();
        let under = |umask: u32| {
            unfit_nodes(&done, &planned, |_, node| {
                staged_under(node, Umask::new(umask))
            })
        };
        assert_eq!(
            under(0o000),
            ["node_modules/a/node_modules/b"],
            "b was staged under another umask"
        );
        assert_eq!(
            under(0o077),
            ["node_modules/a", "node_modules/a/node_modules/b"],
            "b goes with a"
        );
        assert_eq!(
            under(0o022),
            ["node_modules/a", "node_modules/a/node_modules/b"]
        );
    }

    #[test]
    fn staged_links_fit_only_a_link_to_the_same_target() {
        let link = |path: &str, target: &str| {
            node(
                path,
                PlannedNodeKind::Link {
                    link_target: target.to_owned(),
                },
            )
        };
        let done: BTreeMap<String, StagedNode> = [(
            "node_modules/a".to_owned(),
            StagedNode::Link {
                target: "node_modules/.store/a@1/node_modules/a".to_owned(),
            },
        )]
        .into();
        let unfit = |nodes: &[PlannedNode]| {
            let planned: BTreeMap<&str, &PlannedNode> =
                nodes.iter().map(|n| (n.path.as_str(), n)).collect();
            unfit_nodes(&done, &planned, |_, _| true)
        };
        assert!(
            unfit(&[link(
                "node_modules/a",
                "node_modules/.store/a@1/node_modules/a"
            )])
            .is_empty()
        );
        // The linked store path moved, as it does when the plan gains a dependency of `a`.
        assert_eq!(
            unfit(&[link(
                "node_modules/a",
                "node_modules/.store/a@2/node_modules/a"
            )]),
            ["node_modules/a"]
        );
        // The plan now has a package at the linked path.
        assert_eq!(unfit(&[package("node_modules/a")]), ["node_modules/a"]);
    }

    /// Only `abort_staging` is called, by [`EarlyStaging`]'s drop.
    struct NoMaterializer;

    impl PackageMaterializer for NoMaterializer {
        fn materialize_package(
            &self,
            _entry: &StoreEntry,
            _dst: &Path,
            _mutable: bool,
            _npm_umask: Umask,
        ) -> std::io::Result<()> {
            unreachable!()
        }
        fn copy_for_ingestion(&self, _src: &Path, _dst: &Path) -> std::io::Result<()> {
            unreachable!()
        }
        fn create_staging(&self, _target: &Path) -> std::io::Result<PathBuf> {
            unreachable!()
        }
        fn acquire_project_lock(&self, _root_target: &Path) -> std::io::Result<Box<dyn Send>> {
            unreachable!()
        }
        fn stage_swap(
            &self,
            _staging: &Path,
            _target: &Path,
            _preserve_dot_entries: bool,
            _touch_after_preserve: Option<&str>,
        ) -> std::io::Result<super::super::SwapHandle> {
            unreachable!()
        }
        fn stage_remove(
            &self,
            _target: &Path,
            _preserve_dot_entries: bool,
        ) -> std::io::Result<Option<super::super::SwapHandle>> {
            unreachable!()
        }
        fn commit_swap(&self, _handle: super::super::SwapHandle) -> std::io::Result<()> {
            unreachable!()
        }
        fn rollback_swap(&self, _handle: super::super::SwapHandle) -> std::io::Result<()> {
            unreachable!()
        }
        fn abort_staging(&self, staging: &Path) -> std::io::Result<()> {
            fs::remove_dir_all(staging)
        }
        fn sweep_stale_siblings(&self, _target: &Path) -> std::io::Result<usize> {
            unreachable!()
        }
        fn umask(&self) -> Umask {
            Umask::new(0o022)
        }
    }

    #[test]
    fn owned_paths_are_the_staging_roots_relative_to_the_project() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path().join("project");
        let store = Store::new(tmp.path().join("store"));
        let materializer = NoMaterializer;
        let mut early = EarlyStaging::new(&materializer, false, false);
        assert!(early.owned_paths().is_empty());
        let roots: BTreeMap<String, PathBuf> = [
            (
                "node_modules".to_owned(),
                cwd.join("node_modules.npm-reflink-tmp-1"),
            ),
            (
                "packages/a/node_modules".to_owned(),
                cwd.join("packages/a/node_modules.npm-reflink-tmp-1-2"),
            ),
            // Not under the project: never a workspace candidate.
            ("elsewhere".to_owned(), tmp.path().join("other")),
        ]
        .into();
        early.state = Some(Staged {
            _guard: store.read_guard().unwrap(),
            store,
            cwd: cwd.clone(),
            roots,
            done: BTreeMap::new(),
            broken: false,
            round: Round {
                targets: Vec::new(),
                by_integrity: BTreeMap::new(),
                available: BTreeSet::new(),
                waiting: BTreeSet::new(),
                all_mutable: false,
                npm_umask: Umask::new(0o022),
                prepared: false,
            },
        });
        assert_eq!(
            early.owned_paths().into_iter().collect::<Vec<_>>(),
            [
                "node_modules.npm-reflink-tmp-1",
                "packages/a/node_modules.npm-reflink-tmp-1-2",
            ]
        );
        // The trees are not on disk; drop them from the state so `Drop` has nothing to remove.
        if let Some(state) = &mut early.state {
            state.roots.clear();
        }
    }

    #[test]
    fn prune_removes_moved_packages_and_the_directories_left_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cwd = tmp.path().join("project");
        let root = cwd.join("node_modules.npm-reflink-tmp-1");
        let store = Store::new(tmp.path().join("store"));
        let a = Integrity::from_sha512_bytes([1; 64]);
        let paths = [
            "node_modules/.store/a@1-old/node_modules/a",
            "node_modules/.store/b@1-key/node_modules/b",
            "node_modules/@s/c",
            "node_modules/d",
            "node_modules/d/node_modules/e",
        ];
        for path in paths {
            let dir = root.join(path.strip_prefix("node_modules/").unwrap());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("package.json"), "{}").unwrap();
        }
        let materializer = NoMaterializer;
        let mut early = EarlyStaging::new(&materializer, false, false);
        early.state = Some(Staged {
            _guard: store.read_guard().unwrap(),
            store,
            cwd,
            roots: [("node_modules".to_owned(), root.clone())].into(),
            done: paths
                .iter()
                .map(|path| {
                    (
                        (*path).to_owned(),
                        StagedNode::Package {
                            integrity: a,
                            mutable: false,
                            npm_umask: Umask::new(0o022),
                        },
                    )
                })
                .collect(),
            broken: false,
            round: Round {
                targets: Vec::new(),
                by_integrity: BTreeMap::new(),
                available: BTreeSet::new(),
                waiting: BTreeSet::new(),
                all_mutable: false,
                npm_umask: Umask::new(0o022),
                prepared: false,
            },
        });

        // `e` lies inside `d`, which stays: the directories between them may be `d`'s own.
        assert!(!early.prune(&["node_modules/d/node_modules/e".to_owned()]));

        assert!(early.prune(&[
            "node_modules/.store/a@1-old/node_modules/a".to_owned(),
            "node_modules/@s/c".to_owned(),
        ]));
        assert!(!root.join(".store/a@1-old").exists());
        assert!(
            root.join(".store/b@1-key/node_modules/b/package.json")
                .is_file()
        );
        assert!(!root.join("@s").exists());
        assert!(root.join("d/node_modules/e/package.json").is_file());
        let kept: Vec<&str> = early
            .state
            .as_ref()
            .unwrap()
            .done
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            kept,
            [
                "node_modules/.store/b@1-key/node_modules/b",
                "node_modules/d",
                "node_modules/d/node_modules/e",
            ]
        );

        // Removing `d` takes `e` with it.
        assert!(early.prune(&["node_modules/d".to_owned()]));
        assert!(!root.join("d").exists());
        assert_eq!(early.state.as_ref().unwrap().done.len(), 1);
    }

    #[test]
    fn parent_of_finds_the_nearest_planned_node() {
        let nodes = [
            package("node_modules/a"),
            package("node_modules/a/node_modules/b/node_modules/c"),
            node(
                "node_modules/ws",
                PlannedNodeKind::Link {
                    link_target: "packages/ws".to_owned(),
                },
            ),
            package("packages/ws/node_modules/d"),
            package("node_modules/.store/e@1/node_modules/e"),
        ];
        let planned: BTreeMap<&str, &PlannedNode> =
            nodes.iter().map(|n| (n.path.as_str(), n)).collect();
        assert_eq!(parent_of("node_modules/a", &planned), Parent::None);
        // `b` is not planned: `c` is cloned into the directory `a` leaves.
        assert_eq!(
            parent_of("node_modules/a/node_modules/b/node_modules/c", &planned),
            Parent::Package("node_modules/a".to_owned())
        );
        assert_eq!(
            parent_of("node_modules/ws/node_modules/x", &planned),
            Parent::Other
        );
        assert_eq!(
            parent_of("packages/ws/node_modules/d", &planned),
            Parent::None
        );
        assert_eq!(
            parent_of("node_modules/.store/e@1/node_modules/e", &planned),
            Parent::None
        );
    }
}
