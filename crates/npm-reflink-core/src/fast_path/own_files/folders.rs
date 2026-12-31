use std::{collections::BTreeSet, path::Path};

use rayon::prelude::*;

use crate::{
    fast_path::{
        isolation::{aliasing::collect_real_package_dirs_in_nm, is_real_dir_under},
        linked_folders::locked_nested_trees,
        materializer::PackageMaterializer,
    },
    lockfile::ProjectManifests,
};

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
    trees.extend(locked_nested_trees(cwd));
    trees
}

pub(super) fn installed_trees(cwd: &Path, known: &BTreeSet<String>) -> BTreeSet<String> {
    known
        .iter()
        .filter(|tree| is_real_dir_under(cwd, tree))
        .cloned()
        .collect()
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
