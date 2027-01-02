use super::{store_links::EdgeBuilder, *};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedFolderMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub repeats_deprecation: bool,
}

impl IsolatedGraph<'_> {
    pub(super) fn add_linked_folders(&mut self, links: &[usize]) -> Vec<usize> {
        let targets = links.iter().filter_map(|link| {
            let location = self.skipped_link_targets.get(link)?;
            self.node_id_by_loc.get(location).copied()
        });
        let mut folders = Vec::new();
        for target in targets.collect::<Vec<_>>() {
            let folder = GraphNode {
                version: None,
                hoisted_plan_idx: None,
                ..self.nodes[target].clone()
            };
            folders.push(self.nodes.len());
            self.nodes.push(folder);
        }
        folders
    }

    pub(super) fn linked_folders(
        &self,
        folders: &[usize],
        packages: &Packages<'_>,
    ) -> BTreeMap<String, LinkedFolderMeta> {
        let mut last_of_name: BTreeMap<&str, usize> = BTreeMap::new();
        for &id in folders {
            last_of_name.insert(&self.nodes[id].package_name, id);
        }
        folders
            .iter()
            .map(|&id| {
                let node = &self.nodes[id];
                let name = node.package_name.as_str();
                let location = node.logical_loc.as_str();
                let meta = LinkedFolderMeta {
                    version: packages
                        .get(location)
                        .and_then(|entry| entry.version.as_deref())
                        .map(str::to_owned),
                    repeats_deprecation: last_of_name.get(name) == Some(&id)
                        && !self.root_declared_deps.contains(name),
                };
                (location.to_owned(), meta)
            })
            .collect()
    }
}

impl EdgeBuilder<'_> {
    pub(super) fn process_folders(&mut self, folders: &[usize]) -> BTreeSet<String> {
        let mut link_paths: BTreeSet<String> = self.links_by_path.keys().cloned().collect();
        link_paths.extend(folders.iter().flat_map(|&id| self.links_in_folder(id)));
        let mut left_out = BTreeSet::new();
        for &id in folders {
            let location = &self.nodes[id].logical_loc;
            let is_behind_a_link =
                with_parent_packages(location).any(|path| link_paths.contains(path));
            if is_behind_a_link && !self.links_in_folder(id).is_empty() {
                left_out.insert(location.clone());
            } else {
                self.process_edges(id, false);
            }
        }
        left_out
    }

    fn links_in_folder(&self, id: usize) -> Vec<String> {
        let folder = &self.nodes[id];
        folder
            .dependencies
            .iter()
            .filter(|dep| {
                self.store_keys
                    .get(dep)
                    .is_some_and(|key| self.store_loc_by_key.contains_key(key))
            })
            .map(|&dep| {
                format!(
                    "{}/node_modules/{}",
                    folder.logical_loc, self.nodes[dep].name
                )
            })
            .collect()
    }
}

pub(crate) fn with_parent_packages(location: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(location), |path| {
        path.rfind("/node_modules/").map(|end| &path[..end])
    })
    .filter(|path| crate::eligibility::is_inside_node_modules(path))
}
