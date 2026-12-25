use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use rayon::prelude::*;

use self::{
    installed_files::{InstalledFile, InstalledFiles, find_shared_files},
    replace::replace_with_private_copies,
};
use super::aliasing::{entry_paths, git_memo_entry_paths};
use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    fast_path::materializer::PackageMaterializer,
    store::{Integrity, Store},
    umask::Umask,
};

mod installed_files;
mod replace;
#[cfg(test)]
mod tests;

type FileId = (u64, u64);

pub(crate) struct KeptPackages<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) plan: &'a Plan,
    pub(crate) replaced: &'a BTreeSet<&'a str>,
    pub(crate) store: &'a Store,
}

impl KeptPackages<'_> {
    pub(crate) fn make_private(
        &self,
        materializer: &dyn PackageMaterializer,
    ) -> Result<usize, String> {
        let umask = materializer.umask().union(Umask::new(self.plan.npm_umask));
        let found = find_shared_files(self, materializer, umask)?;
        let groups = self.links_to_replace(&found)?;
        if !groups.is_empty() {
            replace_with_private_copies(self.cwd, &groups, materializer, umask)?;
        }
        for package in &found.marked {
            materializer.clear_hardlink_marker(package);
        }
        Ok(groups.iter().map(Vec::len).sum())
    }

    fn links_to_replace<'f>(
        &self,
        found: &'f InstalledFiles,
    ) -> Result<Vec<Vec<&'f InstalledFile>>, String> {
        let mut by_id: BTreeMap<FileId, Vec<&InstalledFile>> = BTreeMap::new();
        for file in &found.files {
            by_id.entry(file.id).or_default().push(file);
        }
        let store_files = StoreFiles {
            packages: self
                .plan
                .nodes
                .iter()
                .map(|node| (node.path.as_str(), node))
                .collect(),
            store: self.store,
            git_entries: std::sync::OnceLock::new(),
        };
        let groups: Vec<Vec<&InstalledFile>> = by_id
            .into_values()
            .filter(|links| links.iter().any(|link| link.kept))
            .collect();
        groups
            .into_par_iter()
            .filter_map(|links| match store_files.classify(&links) {
                Sharing::Private => None,
                Sharing::PackageStore => Some(Ok(links
                    .into_iter()
                    .filter(|link| link.kept)
                    .collect::<Vec<_>>())),
                Sharing::Unknown => Some(Err(format!(
                    "`{}` has a hardlink outside node_modules that may not be the Package Store's",
                    links
                        .iter()
                        .find(|link| link.kept)
                        .map_or(Path::new(""), |link| link.path.as_path())
                        .display()
                ))),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sharing {
    Private,
    PackageStore,
    Unknown,
}

struct StoreFiles<'a> {
    packages: BTreeMap<&'a str, &'a PlannedNode>,
    store: &'a Store,
    git_entries: std::sync::OnceLock<Vec<PathBuf>>,
}

impl StoreFiles<'_> {
    fn classify(&self, links: &[&InstalledFile]) -> Sharing {
        let all_links_installed = links
            .first()
            .is_some_and(|link| link.links == links.len() as u64);
        let marked = links.iter().any(|link| link.marked);
        if all_links_installed {
            let keeps_store_mode = marked && links.iter().any(|link| link.store_mode);
            return if keeps_store_mode {
                Sharing::PackageStore
            } else {
                Sharing::Private
            };
        }
        if marked || links.iter().any(|link| self.is_store_file(link)) {
            Sharing::PackageStore
        } else {
            Sharing::Unknown
        }
    }

    fn is_store_file(&self, link: &InstalledFile) -> bool {
        let Some(node) = self.packages.get(link.package.as_str()) else {
            return false;
        };
        let is_same = |entry: &PathBuf| {
            fs::symlink_metadata(entry.join(&link.inside))
                .is_ok_and(|meta| meta.is_file() && file_id(&meta) == link.id)
        };
        let (integrity, git) = match &node.kind {
            PlannedNodeKind::Package { integrity, .. } => (Some(integrity.as_str()), false),
            PlannedNodeKind::Git { integrity, .. } => (integrity.as_deref(), true),
            PlannedNodeKind::Bundled { .. } | PlannedNodeKind::Link { .. } => return false,
        };
        integrity
            .and_then(|integrity| Integrity::parse(integrity).ok())
            .is_some_and(|integrity| entry_paths(self.store, &integrity).iter().any(is_same))
            || git
                && self
                    .git_entries
                    .get_or_init(|| git_memo_entry_paths(self.store))
                    .iter()
                    .any(is_same)
    }
}

fn file_id(meta: &fs::Metadata) -> FileId {
    (meta.dev(), meta.ino())
}

fn unreadable(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |err| format!("`{}` can't be checked ({err})", path.display())
}
