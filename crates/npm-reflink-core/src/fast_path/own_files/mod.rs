use std::{collections::BTreeSet, path::Path};

#[cfg(unix)]
use self::skipped::Skipped;
#[cfg(unix)]
use crate::{fast_path::isolation::aliasing::load_lockfile_digests, git_cache::GitMemo};
use crate::{fast_path::materializer::PackageMaterializer, store::Store, umask::Umask};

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
        self.give_every_file(&Skipped::nothing(), ProjectLock::Take)
    }

    pub fn give_before_scripts(&self) -> Result<Given, String> {
        self.give_what_can_be_read(ProjectLock::Take)
    }

    pub(crate) fn give_what_can_be_read(&self, lock: ProjectLock) -> Result<Given, String> {
        let recorded = self.is_recorded();
        let mut files = 0;
        if !recorded {
            let skipped = Skipped::what_cannot_be_read();
            if !self.check_every_file(&skipped)?.is_done() {
                files = self.give_every_file(&skipped, lock)?;
            }
            if let Some(why) = skipped.first() {
                return Err(why.clone());
            }
        }
        Ok(Given {
            files,
            recorded,
            trees: self.known.clone(),
        })
    }

    fn give_every_file(&self, skipped: &Skipped, lock: ProjectLock) -> Result<usize, String> {
        let _lock = match lock {
            ProjectLock::Take => {
                super::isolation::lock_project(self.materializer, self.cwd.join("node_modules"))
                    .map_err(|err| err.to_string())?
            }
            ProjectLock::Held => None,
        };
        let found = walk::walk(self, skipped)?;
        let shared = found.shared;
        if copies::replace_with_copies(&found, self.materializer, self.umask, skipped)? {
            for package in &found.marked {
                self.materializer.clear_hardlink_marker(package);
            }
        }
        if let Some(why) = skipped.first() {
            return Err(why.clone());
        }
        let after = self.check_every_file(skipped)?;
        if after.is_done() {
            Ok(shared)
        } else {
            Err(format!("{} files are still shared", after.shared))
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
        if checked.is_done()
            && skipped.first().is_none()
            && let Some(before) = before
            && record::state(self.cwd, &self.trees).as_ref() == Some(&before)
        {
            self.write(&before);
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
    let digests = load_lockfile_digests(cwd);
    let mut integrities: BTreeSet<_> = digests.integrities.into_values().collect();
    if !digests.git.is_empty() {
        integrities.extend(GitMemo::new(store.root()).recorded_integrities());
    }
    let entries: Vec<_> = integrities
        .iter()
        .filter_map(|integrity| store.lookup(integrity))
        .collect();
    store.note_used(&entries);
}
