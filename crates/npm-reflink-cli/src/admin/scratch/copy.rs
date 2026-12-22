use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde_json::{Map, Value};

use super::{Halt, Purpose, folder::NAME_PREFIX};
use crate::admin::{AdminEnv, interrupts::Interrupts};

const LOCKFILES: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];

pub(super) struct ProjectFiles {
    root: PathBuf,
    local_packages: BTreeSet<PathBuf>,
    has_workspaces: bool,
    packages: usize,
}

impl ProjectFiles {
    pub(super) fn inspect(env: &AdminEnv, purpose: Purpose) -> Result<Self, Halt> {
        let root = env.cwd.clone();
        let Ok(raw_manifest) = fs::read_to_string(root.join("package.json")) else {
            return Err(Halt::refused(
                format!("no package.json in {}", env.display(&root)),
                Some(&format!(
                    "run `npm-reflink doctor --{}` in a project directory",
                    purpose.name()
                )),
            ));
        };
        let manifest: Value = serde_json::from_str(&raw_manifest).unwrap_or(Value::Null);
        let mut files = Self {
            root,
            local_packages: BTreeSet::new(),
            has_workspaces: manifest.get("workspaces").is_some(),
            packages: 0,
        };
        let mut found = false;
        for name in LOCKFILES {
            if !files.root.join(name).is_file() {
                continue;
            }
            let packages = read_lockfile(&files.root, name)?;
            files.add_local_packages(&packages)?;
            if !found {
                files.packages = packages.keys().filter(|key| !key.is_empty()).count();
            }
            found = true;
        }
        if !found {
            return Err(Halt::refused(
                "`npm ci` needs a package-lock.json, and this project has none",
                Some("run `npm install` once to create it"),
            ));
        }
        if purpose == Purpose::Benchmark && files.has_local_packages() {
            return Err(Halt::refused(
                "projects with workspaces or local `file:` and linked dependencies are not \
                 supported",
                None,
            ));
        }
        Ok(files)
    }

    pub(super) fn packages(&self) -> usize {
        self.packages
    }

    fn has_local_packages(&self) -> bool {
        self.has_workspaces || !self.local_packages.is_empty()
    }

    fn add_local_packages(&mut self, packages: &Map<String, Value>) -> Result<(), Halt> {
        for (key, entry) in packages {
            let in_node_modules = key.split('/').any(|part| part == "node_modules");
            if !key.is_empty() && !in_node_modules {
                self.add_local_package(key)?;
            }
            let Some(resolved) = entry.get("resolved").and_then(Value::as_str) else {
                continue;
            };
            if let Some(path) = resolved.strip_prefix("file:") {
                self.add_local_package(path)?;
            } else if entry.get("link").and_then(Value::as_bool) == Some(true) {
                self.add_local_package(resolved)?;
            }
        }
        Ok(())
    }

    fn add_local_package(&mut self, raw: &str) -> Result<(), Halt> {
        let Some(relative) = contained(Path::new(raw)) else {
            return Err(Halt::refused(
                format!(
                    "the lockfile uses the local package `{raw}` outside this folder, which a \
                     copy can't include"
                ),
                None,
            ));
        };
        let mut path = self.root.clone();
        for part in &relative {
            path.push(part);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() => {
                    return Err(Halt::refused(
                        format!("the local package `{raw}` is behind a symlink"),
                        None,
                    ));
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(Halt::refused(
                        format!("cannot read the local package `{raw}` of the lockfile: {err}"),
                        Some("run `npm install` to update the lockfile"),
                    ));
                }
            }
        }
        self.local_packages.insert(relative);
        Ok(())
    }

    pub(super) fn copy_to(
        &self,
        dest: &Path,
        interrupts: &Interrupts,
    ) -> Result<Vec<PathBuf>, Halt> {
        create_dir(dest)?;
        for name in ["package.json", ".npmrc"].into_iter().chain(LOCKFILES) {
            let from = self.root.join(name);
            if from.is_file() {
                copy_file(&from, &dest.join(name))?;
            }
        }
        if !self.has_local_packages() {
            return Ok(Vec::new());
        }
        let mut copy = LocalCopy {
            files: self,
            dest,
            interrupts,
            links: Vec::new(),
            left_out: Vec::new(),
        };
        copy.walk(Path::new(""), self.local_packages.contains(Path::new("")))?;
        copy.follow_links()?;
        copy.remove_escaping_links()?;
        copy.left_out.sort();
        Ok(copy.left_out)
    }
}

struct LocalCopy<'a> {
    files: &'a ProjectFiles,
    dest: &'a Path,
    interrupts: &'a Interrupts,
    links: Vec<PathBuf>,
    left_out: Vec<PathBuf>,
}

impl LocalCopy<'_> {
    fn walk(&mut self, dir: &Path, in_package: bool) -> Result<(), Halt> {
        let source = self.files.root.join(dir);
        let entries = match read_dir_sorted(&source) {
            Ok(entries) => entries,
            Err(_) if !in_package => return Ok(()),
            Err(err) => return Err(copy_error(&source, &err)),
        };
        if in_package {
            create_dir(&self.dest.join(dir))?;
        }
        for (name, kind) in entries {
            if self.interrupts.received().is_some() {
                return Err(Halt::Interrupted);
            }
            let text = name.to_string_lossy();
            if is_excluded(&text) {
                continue;
            }
            let path = dir.join(&name);
            let wanted = in_package || self.files.local_packages.contains(&path);
            if kind.is_dir() {
                self.walk(&path, wanted)?;
            } else if kind.is_file() && (wanted || text == "package.json") {
                self.copy_new_file(&path)?;
            } else if kind.is_symlink() && wanted {
                self.copy_link(path)?;
            }
        }
        Ok(())
    }

    fn copy_new_file(&self, path: &Path) -> Result<(), Halt> {
        let to = self.dest.join(path);
        if fs::symlink_metadata(&to).is_ok() {
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            create_dir(parent)?;
        }
        copy_file(&self.files.root.join(path), &to)
    }

    fn copy_link(&mut self, path: PathBuf) -> Result<(), Halt> {
        let to = self.dest.join(&path);
        if fs::symlink_metadata(&to).is_ok() {
            return Ok(());
        }
        let source = self.files.root.join(&path);
        let target = fs::read_link(&source).map_err(|err| copy_error(&source, &err))?;
        let from_root = path.parent().unwrap_or(Path::new("")).join(&target);
        if contained(&from_root).is_some() && symlink(&target, &to).is_ok() {
            self.links.push(path);
        } else {
            self.left_out.push(path);
        }
        Ok(())
    }

    fn follow_links(&mut self) -> Result<(), Halt> {
        let mut followed = BTreeSet::new();
        let mut next = 0;
        while let Some(link) = self.links.get(next).cloned() {
            next += 1;
            let to = fs::read_link(self.dest.join(&link)).map_err(|err| copy_error(&link, &err))?;
            let from_root = link.parent().unwrap_or(Path::new("")).join(to);
            let Some(target) = contained(&from_root) else {
                continue;
            };
            let excluded = target
                .iter()
                .any(|part| is_excluded(&part.to_string_lossy()));
            if excluded || link.starts_with(&target) || !followed.insert(target.clone()) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(self.files.root.join(&target)) else {
                continue;
            };
            if meta.is_dir() {
                self.walk(&target, true)?;
            } else if meta.is_file() {
                self.copy_new_file(&target)?;
            } else if meta.is_symlink() {
                if let Some(parent) = self.dest.join(&target).parent() {
                    create_dir(parent)?;
                }
                self.copy_link(target)?;
            }
        }
        Ok(())
    }

    fn remove_escaping_links(&mut self) -> Result<(), Halt> {
        let root = fs::canonicalize(self.dest).map_err(|err| copy_error(self.dest, &err))?;
        for path in std::mem::take(&mut self.links) {
            let link = self.dest.join(&path);
            if fs::canonicalize(&link).is_ok_and(|target| !target.starts_with(&root)) {
                fs::remove_file(&link).map_err(|err| copy_error(&link, &err))?;
                self.left_out.push(path);
            }
        }
        Ok(())
    }
}

pub(super) fn copy_tree(from: &Path, to: &Path, interrupts: &Interrupts) -> Result<(), Halt> {
    create_dir(to)?;
    for (name, kind) in read_dir_sorted(from).map_err(|err| copy_error(from, &err))? {
        if interrupts.received().is_some() {
            return Err(Halt::Interrupted);
        }
        let (source, target) = (from.join(&name), to.join(&name));
        if kind.is_dir() {
            copy_tree(&source, &target, interrupts)?;
        } else if kind.is_symlink() {
            fs::read_link(&source)
                .and_then(|link| symlink(&link, &target))
                .map_err(|err| copy_error(&source, &err))?;
        } else {
            copy_file(&source, &target)?;
        }
    }
    Ok(())
}

fn read_lockfile(root: &Path, name: &str) -> Result<Map<String, Value>, Halt> {
    let raw = fs::read_to_string(root.join(name))
        .map_err(|err| Halt::refused(format!("could not read {name}: {err}"), None))?;
    match serde_json::from_str(&raw) {
        Ok(Value::Object(mut lock)) => match lock.remove("packages") {
            Some(Value::Object(packages)) => Ok(packages),
            _ => Err(Halt::refused(
                format!("{name} has no `packages` section (lockfileVersion 1)"),
                Some("run `npm install` with npm 7 or later to upgrade it"),
            )),
        },
        _ => Err(Halt::refused(format!("{name} is not valid JSON"), None)),
    }
}

fn is_excluded(name: &str) -> bool {
    name == "node_modules" || name == ".git" || name.starts_with(NAME_PREFIX)
}

fn contained(path: &Path) -> Option<PathBuf> {
    let mut parts = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part),
            Component::ParentDir => {
                if !parts.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts)
}

fn read_dir_sorted(dir: &Path) -> io::Result<Vec<(std::ffi::OsString, fs::FileType)>> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| entry.and_then(|entry| Ok((entry.file_name(), entry.file_type()?))))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn create_dir(dir: &Path) -> Result<(), Halt> {
    fs::create_dir_all(dir)
        .map_err(|err| Halt::Failed(format!("could not create {}: {err}", dir.display())))
}

fn copy_file(from: &Path, to: &Path) -> Result<(), Halt> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|err| copy_error(from, &err))
}

fn copy_error(path: &Path, err: &io::Error) -> Halt {
    Halt::Failed(format!("could not copy {}: {err}", path.display()))
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
