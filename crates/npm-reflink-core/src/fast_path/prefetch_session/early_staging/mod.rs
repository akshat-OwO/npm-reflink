use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{
    eligibility::Plan,
    fast_path::{
        materialize::root_last,
        materializer::{DeferredTrash, PackageMaterializer},
        publish::transaction::StagedRoot,
        result::FastPathResult,
    },
    policy::Policy,
    store::{Integrity, Store, StoreEntry},
    store_lock::StoreReadGuard,
    umask::Umask,
};

pub(super) mod adopt;
pub(super) mod round;

pub(crate) struct EarlyStaging<'m> {
    materializer: &'m dyn PackageMaterializer,
    defer_delete: bool,
    debug: bool,
    opening: bool,
    state: Option<Staged>,
    parked: Parked,
}

#[derive(Default)]
pub(crate) struct Parked {
    store_root: Option<PathBuf>,
    pub(crate) entries: Vec<OsString>,
}

impl Parked {
    pub(crate) fn add_to(self, result: &mut FastPathResult) {
        if self.entries.is_empty() {
            return;
        }
        match &mut result.deferred_trash {
            Some(trash) => trash.entries.extend(self.entries),
            None => {
                result.deferred_trash = Some(DeferredTrash {
                    store_root: self.store_root.unwrap_or_default(),
                    entries: self.entries,
                });
            }
        }
    }
}

pub(crate) struct Staged {
    store: Store,
    _guard: StoreReadGuard,
    cwd: PathBuf,
    roots: BTreeMap<String, PathBuf>,
    created: BTreeMap<String, StagedRoot>,
    done: BTreeMap<String, StagedNode>,
    broken: bool,
    round: Round,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagedNode {
    Package {
        integrity: Integrity,
        mutable: bool,
        npm_umask: Umask,
    },
    Link {
        target: String,
    },
}

pub(crate) struct Round {
    targets: Vec<Target>,
    by_integrity: BTreeMap<Integrity, Vec<usize>>,
    available: BTreeSet<Integrity>,
    waiting: BTreeSet<(usize, usize)>,
    all_mutable: bool,
    npm_umask: Umask,
    prepared: bool,
}

impl Round {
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

pub(crate) struct Target {
    path: String,
    depth: usize,
    parent: Parent,
    kind: TargetKind,
}

pub(crate) enum TargetKind {
    Package {
        integrity: Integrity,
        node_mutable: bool,
        scripts_may_run: bool,
        has_bundle_dependencies: bool,
    },
    Link {
        link_target: String,
    },
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parent {
    None,
    Package(String),
    Other,
}

pub(crate) struct Adopted {
    pub(crate) roots: BTreeMap<String, StagedRoot>,
    pub(crate) done: BTreeSet<String>,
}

pub(crate) struct RoundPlan<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) plan: &'a Plan,
    pub(crate) store: &'a Store,
    pub(crate) required_nm_roots: &'a BTreeSet<String>,
    pub(crate) present: &'a BTreeSet<Integrity>,
    pub(crate) root_scripts: bool,
    pub(crate) policy: &'a Policy,
}

pub(crate) struct Ready<'t> {
    key: (usize, usize),
    target: &'t Target,
    dst: PathBuf,
    how: Create,
}

pub(crate) type Created = ((usize, usize), String, StagedNode);

pub(crate) enum Create {
    Package { entry: StoreEntry, mutable: bool },
    Link { relative: String },
}

impl<'m> EarlyStaging<'m> {
    pub(crate) fn new(
        materializer: &'m dyn PackageMaterializer,
        defer_delete: bool,
        debug: bool,
    ) -> Self {
        Self {
            materializer,
            defer_delete,
            debug,
            opening: true,
            state: None,
            parked: Parked::default(),
        }
    }

    pub(crate) fn plan_only(&self) -> bool {
        self.opening
    }

    pub(crate) fn end_opening(&mut self) -> bool {
        std::mem::replace(&mut self.opening, false)
    }

    pub(crate) fn owned_paths(&self) -> BTreeSet<String> {
        let Some(state) = &self.state else {
            return BTreeSet::new();
        };
        state
            .roots
            .values()
            .filter_map(|staged| relative_posix_path_under(&state.cwd, staged))
            .collect()
    }

    pub(crate) fn staged(&self) -> usize {
        self.state.as_ref().map_or(0, |state| state.done.len())
    }

    pub(crate) fn finish(mut self) -> Parked {
        self.discard();
        std::mem::take(&mut self.parked)
    }
}

impl Drop for EarlyStaging<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            for staged in root_last(state.roots) {
                let _ = self.materializer.abort_staging(&staged);
            }
        }
    }
}
