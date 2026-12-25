use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use rayon::prelude::*;
use serde::{Deserialize, de::IgnoredAny};

use crate::{
    fast_path::{
        isolation::{aliasing::collect_real_package_dirs_in_nm, is_real_dir_under},
        materializer::PackageMaterializer,
    },
    hidden_lockfile::HIDDEN_LOCKFILE_REL,
    lockfile::ProjectManifests,
};

const LOCKFILES: [&str; 3] = [
    HIDDEN_LOCKFILE_REL,
    "npm-shrinkwrap.json",
    "package-lock.json",
];

#[derive(Deserialize)]
struct LockedPaths<'a> {
    #[serde(borrow, default)]
    packages: BTreeMap<Cow<'a, str>, IgnoredAny>,
}

pub(super) fn known_trees(cwd: &Path, planned: BTreeSet<String>) -> BTreeSet<String> {
    let mut trees = planned;
    trees.insert("node_modules".to_owned());
    if let Ok(manifests) = ProjectManifests::load_from_dir(cwd) {
        trees.extend(
            manifests
                .workspaces
                .keys()
                .map(|workspace| format!("{workspace}/node_modules")),
        );
    }
    for lockfile in LOCKFILES {
        let Ok(raw) = fs::read_to_string(cwd.join(lockfile)) else {
            continue;
        };
        if let Ok(locked) = serde_json::from_str::<LockedPaths<'_>>(&raw) {
            trees.extend(locked.packages.keys().filter_map(|path| nested_tree(path)));
        }
    }
    trees
}

pub(super) fn installed_trees(cwd: &Path, known: &BTreeSet<String>) -> BTreeSet<String> {
    known
        .iter()
        .filter(|tree| is_real_dir_under(cwd, tree))
        .cloned()
        .collect()
}

fn nested_tree(path: &str) -> Option<String> {
    if path.starts_with("node_modules/") {
        return None;
    }
    let (folder, _) = path.split_once("/node_modules/")?;
    Some(format!("{folder}/node_modules"))
}

pub(super) fn has_hardlink_marker(
    cwd: &Path,
    trees: &BTreeSet<String>,
    materializer: &dyn PackageMaterializer,
) -> bool {
    let mut packages = Vec::new();
    for tree in trees {
        collect_real_package_dirs_in_nm(&cwd.join(tree), &mut packages);
    }
    packages
        .par_iter()
        .any(|package| materializer.has_hardlink_marker(package))
}
