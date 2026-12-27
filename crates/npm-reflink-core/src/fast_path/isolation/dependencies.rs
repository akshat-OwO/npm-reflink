use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use rayon::prelude::*;

#[cfg(unix)]
use super::{
    aliasing::{
        LockfileDigests, dir_has_shared_inode, dir_needs_isolation, entry_paths,
        isolate_hardlinked_files_in_dir,
    },
    is_real_dir_under, lock_project, store_dirs_for_installed_dir,
};
use crate::{
    fast_path::{
        materializer::PackageMaterializer,
        own_files::{OwnFiles, note_entries_in_use},
        result::FastPathError,
    },
    store::{Integrity, Store},
    umask::Umask,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScriptIsolationScope {
    WholeTree,
    #[default]
    DirectDependencies,
}

impl ScriptIsolationScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WholeTree => "whole-tree",
            Self::DirectDependencies => "direct-dependencies",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptIsolation {
    pub scope: ScriptIsolationScope,
    pub isolated_files: usize,
    pub isolated_dirs: usize,
    pub trees: BTreeSet<String>,
}

pub fn isolate_before_dependency_scripts(
    cwd: &Path,
    script_dirs: &[PathBuf],
    known_integrities: &BTreeMap<PathBuf, Integrity>,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<ScriptIsolation, FastPathError> {
    let scope = if crate::store::has_dac_override() {
        ScriptIsolationScope::WholeTree
    } else {
        ScriptIsolationScope::DirectDependencies
    };
    isolate_before_dependency_scripts_with_scope(
        cwd,
        script_dirs,
        known_integrities,
        store,
        materializer,
        npm_umask,
        scope,
    )
}

pub fn isolate_before_dependency_scripts_with_scope(
    cwd: &Path,
    script_dirs: &[PathBuf],
    known_integrities: &BTreeMap<PathBuf, Integrity>,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
    scope: ScriptIsolationScope,
) -> Result<ScriptIsolation, FastPathError> {
    #[cfg(not(unix))]
    {
        let _ = (
            cwd,
            script_dirs,
            known_integrities,
            store,
            materializer,
            npm_umask,
        );
        Ok(ScriptIsolation {
            scope,
            ..ScriptIsolation::default()
        })
    }

    #[cfg(unix)]
    {
        if !materializer.hardlinks_enabled() {
            return Ok(ScriptIsolation {
                scope: ScriptIsolationScope::WholeTree,
                ..ScriptIsolation::default()
            });
        }
        match scope {
            ScriptIsolationScope::WholeTree => {
                isolate_whole_tree(cwd, store, materializer, npm_umask)
            }
            ScriptIsolationScope::DirectDependencies => isolate_direct_dependencies(
                cwd,
                script_dirs,
                known_integrities,
                store,
                materializer,
                npm_umask,
            ),
        }
    }
}

#[cfg(unix)]
fn isolate_whole_tree(
    cwd: &Path,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<ScriptIsolation, FastPathError> {
    let files = OwnFiles::new(cwd, BTreeSet::new(), materializer, npm_umask);
    match files.give_before_scripts() {
        Ok(given) => Ok(ScriptIsolation {
            scope: ScriptIsolationScope::WholeTree,
            isolated_files: given.files,
            isolated_dirs: usize::from(given.files > 0),
            trees: given.trees,
        }),
        Err(why) => {
            note_entries_in_use(cwd, store);
            Err(FastPathError::Io {
                operation: "isolate_before_dependency_scripts",
                path: cwd.join("node_modules"),
                source: io::Error::other(why),
            })
        }
    }
}

#[cfg(unix)]
struct PlannedTarget {
    dir: PathBuf,
    rel: String,
    has_marker: bool,
    store_dirs: Vec<PathBuf>,
}

#[cfg(unix)]
fn isolate_direct_dependencies(
    cwd: &Path,
    script_dirs: &[PathBuf],
    known_integrities: &BTreeMap<PathBuf, Integrity>,
    store: &Store,
    materializer: &dyn PackageMaterializer,
    npm_umask: Umask,
) -> Result<ScriptIsolation, FastPathError> {
    let canonical_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut targets = BTreeSet::new();
    for dir in script_dirs {
        if let Some(normalized) = normalize_node_modules_dir(cwd, &canonical_cwd, dir) {
            collect_direct_dependency_dirs(cwd, &canonical_cwd, &normalized, &mut targets);
            targets.insert(normalized);
        }
    }
    let contents_umask = materializer.umask().union(npm_umask);
    let owner_writable_under_umask = (contents_umask.file_mode(0) & 0o200) != 0;
    let mut lockfile_digests: Option<LockfileDigests> = None;
    let mut git_entries: Option<Vec<PathBuf>> = None;
    let mut work: Vec<PlannedTarget> = Vec::new();
    for dir in targets {
        let Some(rel) = dir
            .strip_prefix(cwd)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
        else {
            continue;
        };
        if !is_real_dir_under(cwd, &rel) {
            continue;
        }
        let has_marker = materializer.has_hardlink_marker(&dir);
        if !has_marker && !dir_has_shared_inode(&dir) {
            continue;
        }
        let store_dirs = if has_marker {
            Vec::new()
        } else if let Some(integrity) =
            known_integrity_for(known_integrities, &dir, &canonical_cwd, &rel)
        {
            entry_paths(store, integrity)
        } else {
            store_dirs_for_installed_dir(cwd, &dir, store, &mut lockfile_digests, &mut git_entries)
        };
        if !dir_needs_isolation(&dir, &store_dirs, has_marker, owner_writable_under_umask) {
            continue;
        }
        work.push(PlannedTarget {
            dir,
            rel,
            has_marker,
            store_dirs,
        });
    }
    note_entries_in_use(cwd, store);
    if work.is_empty() {
        return Ok(ScriptIsolation {
            scope: ScriptIsolationScope::DirectDependencies,
            ..ScriptIsolation::default()
        });
    }
    let _lock = lock_project(materializer, cwd.join("node_modules"))?;
    let isolate_one = |target: &PlannedTarget| -> Result<(usize, usize), FastPathError> {
        if !is_real_dir_under(cwd, &target.rel) {
            return Ok((0, 0));
        }
        let count = isolate_hardlinked_files_in_dir(
            &target.dir,
            &target.store_dirs,
            materializer,
            contents_umask,
            target.has_marker,
            owner_writable_under_umask,
        )?;
        if target.has_marker {
            materializer.clear_hardlink_marker(&target.dir);
        }
        Ok((count, 1))
    };
    let (isolated_files, isolated_dirs) = if work.len() > 1 {
        work.par_iter()
            .map(isolate_one)
            .try_reduce(|| (0, 0), |(f1, d1), (f2, d2)| Ok((f1 + f2, d1 + d2)))?
    } else {
        isolate_one(&work[0])?
    };
    Ok(ScriptIsolation {
        scope: ScriptIsolationScope::DirectDependencies,
        isolated_files,
        isolated_dirs,
        trees: BTreeSet::new(),
    })
}

#[cfg(unix)]
fn known_integrity_for<'a>(
    known: &'a BTreeMap<PathBuf, Integrity>,
    dir: &Path,
    canonical_cwd: &Path,
    rel: &str,
) -> Option<&'a Integrity> {
    known
        .get(dir)
        .or_else(|| known.get(&canonical_cwd.join(rel)))
}

#[cfg(unix)]
fn normalize_node_modules_dir(cwd: &Path, canonical_cwd: &Path, dir: &Path) -> Option<PathBuf> {
    let candidate = if let Ok(rel) = dir.strip_prefix(cwd) {
        let rel_str = rel.to_str()?;
        if rel_str.split('/').any(|c| c == "node_modules") && is_real_dir_under(cwd, rel_str) {
            return Some(cwd.join(rel_str));
        }
        fs::canonicalize(dir).ok()?
    } else {
        fs::canonicalize(dir).ok()?
    };
    let rel = candidate.strip_prefix(canonical_cwd).ok()?.to_str()?;
    if !rel.split('/').any(|c| c == "node_modules") || !is_real_dir_under(cwd, rel) {
        return None;
    }
    Some(cwd.join(rel))
}

#[cfg(unix)]
fn collect_direct_dependency_dirs(
    cwd: &Path,
    canonical_cwd: &Path,
    pkg_dir: &Path,
    out: &mut BTreeSet<PathBuf>,
) {
    let Ok(bytes) = fs::read(pkg_dir.join("package.json")) else {
        return;
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let mut names = BTreeSet::new();
    for field in [
        "dependencies",
        "optionalDependencies",
        "peerDependencies",
        "peerDependenciesMeta",
    ] {
        if let Some(map) = manifest.get(field).and_then(serde_json::Value::as_object) {
            for key in map.keys() {
                if is_valid_package_name(key) {
                    names.insert(key.as_str());
                }
            }
        }
    }
    for name in names {
        if let Some(target) = resolve_installed_dependency(cwd, canonical_cwd, pkg_dir, name) {
            out.insert(target);
        }
    }
}

#[cfg(unix)]
fn is_valid_package_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.contains('\\') {
        return false;
    }
    let valid_part = |part: &str| !part.is_empty() && part != "." && part != "..";
    match name.split_once('/') {
        None => valid_part(name),
        Some((scope, pkg)) => {
            scope.starts_with('@')
                && scope.len() > 1
                && valid_part(scope)
                && !pkg.contains('/')
                && valid_part(pkg)
        }
    }
}

#[cfg(unix)]
fn resolve_installed_dependency(
    cwd: &Path,
    canonical_cwd: &Path,
    from: &Path,
    dep_name: &str,
) -> Option<PathBuf> {
    let mut cur = from;
    loop {
        if cur.file_name() != Some(OsStr::new("node_modules")) {
            let candidate = cur.join("node_modules").join(dep_name);
            if let Ok(meta) = fs::symlink_metadata(&candidate) {
                let ft = meta.file_type();
                if ft.is_dir() {
                    return normalize_node_modules_dir(cwd, canonical_cwd, &candidate);
                }
                if ft.is_symlink() {
                    let real = fs::canonicalize(&candidate).ok()?;
                    if !fs::symlink_metadata(&real).is_ok_and(|m| m.file_type().is_dir()) {
                        return None;
                    }
                    return normalize_node_modules_dir(cwd, canonical_cwd, &real);
                }
                return None;
            }
        }
        if cur == cwd || cur == canonical_cwd {
            return None;
        }
        cur = cur.parent()?;
    }
}
