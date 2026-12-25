use std::{collections::BTreeSet, path::Path};

use crate::{fast_path::materializer::PackageMaterializer, umask::Umask};

#[cfg(unix)]
mod copies;
#[cfg(unix)]
mod folders;
#[cfg(unix)]
mod record;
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
        self.check_every_file()
    }

    pub fn give(&self) -> Result<usize, String> {
        let _lock =
            super::isolation::lock_project(self.materializer, self.cwd.join("node_modules"))
                .map_err(|err| err.to_string())?;
        let found = walk::walk(self)?;
        let shared = found.shared;
        copies::replace_with_copies(&found, self.materializer, self.umask)?;
        for package in &found.marked {
            self.materializer.clear_hardlink_marker(package);
        }
        let after = self.check_every_file()?;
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

    fn check_every_file(&self) -> Result<Checked, String> {
        let before = record::state(self.cwd, &self.trees);
        let found = walk::walk(self)?;
        let checked = self.checked(found.shared, found.has_leftovers());
        if checked.is_done()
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

    pub fn renew(&self, checked: &BTreeSet<String>) {
        let _ = checked;
    }
}
