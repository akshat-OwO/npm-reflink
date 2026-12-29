use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use self::skipped::Skipped;
#[cfg(not(unix))]
use crate::fast_path::DeferredTrash;
#[cfg(unix)]
use crate::{
    fast_path::isolation::aliasing::{LOCKFILES, digests_in},
    git_cache::GitMemo,
};
use crate::{fast_path::materializer::PackageMaterializer, store::Store, umask::Umask};

#[cfg(unix)]
mod ahead;
#[cfg(unix)]
mod copies;
#[cfg(unix)]
mod folders;
#[cfg(unix)]
mod record;
#[cfg(unix)]
mod skipped;
#[cfg(unix)]
mod walk;
#[cfg(unix)]
mod whole;

#[cfg(unix)]
pub use self::ahead::CopiedAhead;

pub struct OwnFiles<'a> {
    cwd: &'a Path,
    materializer: &'a dyn PackageMaterializer,
    umask: Umask,
    known: BTreeSet<String>,
    trees: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    pub shared: usize,
    pub leftovers: bool,
    pub recorded: bool,
    pub trees: BTreeSet<String>,
}

impl Checked {
    pub fn is_done(&self) -> bool {
        self.shared == 0 && !self.leftovers
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    pub files: usize,
    pub recorded: bool,
    pub trees: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeptOriginal {
    pub folder: PathBuf,
    pub place: PathBuf,
    pub is_in_trash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectLock {
    Take,
    Held,
}

#[cfg(unix)]
impl<'a> OwnFiles<'a> {
    pub fn new(
        cwd: &'a Path,
        planned: BTreeSet<String>,
        materializer: &'a dyn PackageMaterializer,
        npm_umask: Umask,
    ) -> Self {
        let known = folders::known_trees(cwd, planned);
        Self {
            cwd,
            materializer,
            umask: materializer.umask().union(npm_umask),
            trees: folders::installed_trees(cwd, &known),
            known,
        }
    }

    pub fn check(&self) -> Result<Checked, String> {
        if self.is_recorded() {
            return Ok(Checked {
                recorded: true,
                ..self.checked(0, false)
            });
        }
        self.check_every_file(&Skipped::nothing())
    }

    pub fn give(&self) -> Result<usize, String> {
        self.give_every_file(&Skipped::nothing(), ProjectLock::Take, None)
    }

    pub fn give_before_scripts(&self) -> Result<Given, String> {
        self.give_what_can_be_read(ProjectLock::Take)
    }

    pub fn give_copies_made_ahead(&self, ahead: &CopiedAhead<'_>) -> Result<Given, String> {
        self.give_readable(
            ProjectLock::Take,
            Some(ahead).filter(|ahead| ahead.is_for(self)),
        )
    }

    pub(crate) fn give_what_can_be_read(&self, lock: ProjectLock) -> Result<Given, String> {
        self.give_readable(lock, None)
    }

    fn give_readable(
        &self,
        lock: ProjectLock,
        ahead: Option<&CopiedAhead<'_>>,
    ) -> Result<Given, String> {
        let recorded = self.is_recorded();
        let files = if recorded {
            0
        } else {
            self.give_every_file(&Skipped::what_cannot_be_read(), lock, ahead)?
        };
        Ok(Given {
            files,
            recorded,
            trees: self.known.clone(),
        })
    }

    fn give_every_file(
        &self,
        skipped: &Skipped,
        lock: ProjectLock,
        ahead: Option<&CopiedAhead<'_>>,
    ) -> Result<usize, String> {
        let _lock = match lock {
            ProjectLock::Take => {
                super::isolation::lock_project(self.materializer, self.cwd.join("node_modules"))
                    .map_err(|err| err.to_string())?
            }
            ProjectLock::Held => None,
        };
        let before = record::state(self.cwd, &self.trees);
        let mut found = match ahead {
            Some(_) => walk::walk_noting_folders(self, skipped)?,
            None => walk::walk(self, skipped)?,
        };
        if found.has_leftovers() {
            if let Some(ahead) = ahead {
                found.trees = ahead.take_places(found.trees);
            }
            let trees = &found.trees;
            copies::replace_with_copies(trees, self.materializer, self.umask, skipped, ahead)?;
        }
        for package in &found.marked {
            if !skipped.is_inside(package) {
                self.materializer.clear_hardlink_marker(package);
            }
        }
        if let Some(why) = skipped.first() {
            return Err(why.clone());
        }
        self.record_unless_changed(before.as_deref());
        Ok(found.shared)
    }

    fn record_unless_changed(&self, before: Option<&str>) {
        if let Some(before) = before
            && record::state(self.cwd, &self.trees).as_deref() == Some(before)
        {
            self.write(before);
        }
    }

    pub fn renew(&self, checked: &BTreeSet<String>) {
        if self.trees.is_subset(checked)
            && let Some(state) = record::state(self.cwd, &self.trees)
        {
            self.write(&state);
        }
    }

    fn is_recorded(&self) -> bool {
        let modules = self.cwd.join("node_modules");
        let Some(recorded) = self.materializer.own_files_record(&modules) else {
            return false;
        };
        record::state(self.cwd, &self.trees).is_some_and(|state| state.as_bytes() == recorded)
            && !folders::has_hardlink_marker(self.cwd, &self.trees, self.materializer)
    }

    fn check_every_file(&self, skipped: &Skipped) -> Result<Checked, String> {
        let before = record::state(self.cwd, &self.trees);
        let found = walk::walk(self, skipped)?;
        let checked = self.checked(found.shared, found.has_leftovers());
        if checked.is_done() && skipped.first().is_none() {
            self.record_unless_changed(before.as_deref());
        }
        Ok(checked)
    }

    fn write(&self, state: &str) {
        let modules = self.cwd.join("node_modules");
        if self.materializer.own_files_record(&modules).as_deref() != Some(state.as_bytes()) {
            self.materializer
                .write_own_files_record(&modules, state.as_bytes());
        }
    }

    fn checked(&self, shared: usize, leftovers: bool) -> Checked {
        Checked {
            shared,
            leftovers,
            recorded: false,
            trees: self.known.clone(),
        }
    }
}

#[cfg(not(unix))]
pub struct CopiedAhead<'a>(std::marker::PhantomData<&'a ()>);

#[cfg(not(unix))]
impl<'a> CopiedAhead<'a> {
    pub fn copy(
        cwd: &Path,
        store: &'a Store,
        materializer: &'a dyn PackageMaterializer,
        npm_umask: Umask,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<Self>, String> {
        let _ = (cwd, store, materializer, npm_umask, stop);
        Ok(None)
    }

    pub fn leave_for_deletion(self) -> DeferredTrash {
        DeferredTrash {
            store_root: PathBuf::new(),
            entries: Vec::new(),
        }
    }

    pub fn kept_originals(&self) -> BTreeSet<KeptOriginal> {
        BTreeSet::new()
    }

    pub fn len(&self) -> usize {
        0
    }

    pub fn is_empty(&self) -> bool {
        true
    }
}

#[cfg(not(unix))]
impl<'a> OwnFiles<'a> {
    pub fn new(
        cwd: &'a Path,
        planned: BTreeSet<String>,
        materializer: &'a dyn PackageMaterializer,
        npm_umask: Umask,
    ) -> Self {
        Self {
            cwd,
            materializer,
            umask: npm_umask,
            known: planned,
            trees: BTreeSet::new(),
        }
    }

    pub fn check(&self) -> Result<Checked, String> {
        let _ = (self.cwd, self.materializer, self.umask);
        Ok(Checked {
            trees: self.known.union(&self.trees).cloned().collect(),
            ..Checked::default()
        })
    }

    pub fn give(&self) -> Result<usize, String> {
        Ok(0)
    }

    pub fn give_before_scripts(&self) -> Result<Given, String> {
        self.give_what_can_be_read(ProjectLock::Take)
    }

    pub fn give_copies_made_ahead(&self, ahead: &CopiedAhead<'_>) -> Result<Given, String> {
        let _ = ahead;
        self.give_before_scripts()
    }

    pub(crate) fn give_what_can_be_read(&self, lock: ProjectLock) -> Result<Given, String> {
        let _ = lock;
        Ok(Given {
            trees: self.known.clone(),
            ..Given::default()
        })
    }

    pub fn renew(&self, checked: &BTreeSet<String>) {
        let _ = checked;
    }
}

#[cfg(not(unix))]
pub fn note_entries_in_use(cwd: &Path, store: &Store) {
    let _ = (cwd, store);
}

#[cfg(unix)]
pub fn note_entries_in_use(cwd: &Path, store: &Store) {
    let lockfiles = LOCKFILES.map(|lockfile| digests_in(cwd, &[lockfile]));
    let has_git = lockfiles.iter().any(|digests| !digests.git.is_empty());
    let mut integrities: BTreeSet<_> = lockfiles
        .into_iter()
        .flat_map(|digests| digests.integrities.into_values())
        .collect();
    if has_git {
        integrities.extend(GitMemo::new(store.root()).recorded_integrities());
    }
    let entries: Vec<_> = integrities
        .iter()
        .filter_map(|integrity| store.lookup(integrity))
        .collect();
    store.note_used(&entries);
}
