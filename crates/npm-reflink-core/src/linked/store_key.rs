use base64::Engine as _;
use rayon::prelude::*;
use sha3::{
    Shake256,
    digest::{ExtendableOutput as _, Update as _, XofReader as _},
};

use super::*;

pub(super) struct Reachable {
    pub(super) packages: Vec<usize>,
    pub(super) skipped_links: Vec<usize>,
}

impl IsolatedGraph<'_> {
    pub(super) fn reachable(&self) -> Result<Reachable, IneligibleReason> {
        let Self {
            nodes,
            workspace_ids,
            walked_inert,
            skipped_link_targets,
            edges_out,
            ..
        } = self;
        let mut reachable_external: Vec<usize> = Vec::new();
        let mut skipped_links: Vec<usize> = Vec::new();
        {
            let mut processed: BTreeSet<usize> = BTreeSet::new();
            let mut queue: Vec<usize> = Vec::with_capacity(1 + workspace_ids.len());
            queue.push(0);
            queue.extend(workspace_ids.iter().copied());
            while let Some(next) = queue.pop() {
                if !processed.insert(next) {
                    continue;
                }
                if nodes[next].in_bundle {
                    return Err(edges::bundle_reached(&nodes[next].logical_loc));
                }
                if !nodes[next].is_project_root
                    && !nodes[next].is_workspace
                    && nodes[next].hoisted_plan_idx.is_none()
                    && !walked_inert.contains(&next)
                {
                    continue;
                }
                if skipped_link_targets.contains_key(&next) {
                    skipped_links.push(next);
                    continue;
                }
                for &dep in &edges_out[next] {
                    if !nodes[dep].is_workspace {
                        queue.push(dep);
                    }
                }
                if nodes[next].hoisted_plan_idx.is_some() {
                    reachable_external.push(next);
                }
            }
        }

        Ok(Reachable {
            packages: reachable_external,
            skipped_links,
        })
    }

    pub(super) fn store_keys(&self, reachable_external: &[usize]) -> BTreeMap<usize, String> {
        reachable_external
            .par_iter()
            .map(|&ext_id| (ext_id, compute_store_key(ext_id, &self.nodes)))
            .collect::<Vec<_>>()
            .into_iter()
            .collect()
    }
}

pub(super) fn compute_store_key(start: usize, nodes: &[GraphNode]) -> String {
    fn dfs(
        id: usize,
        nodes: &[GraphNode],
        seen: &mut [bool],
        branch: &mut String,
        deps: &mut Vec<String>,
    ) {
        if std::mem::replace(&mut seen[id], true) {
            return;
        }
        let node = &nodes[id];
        let (version, resolved) = node.key_fields();
        let parent_len = branch.len();
        if parent_len > 0 {
            branch.push_str("->");
        }
        branch.push_str(&node.package_name);
        branch.push('@');
        branch.push_str(version);
        let mut entry = String::with_capacity(branch.len() + 2 + resolved.len());
        entry.push_str(branch);
        entry.push_str("::");
        entry.push_str(resolved);
        deps.push(entry);
        for &child in &node.dependencies {
            dfs(child, nodes, seen, branch, deps);
        }
        branch.truncate(parent_len);
    }

    let mut deps = Vec::new();
    let mut branch = String::new();
    let mut seen = vec![false; nodes.len()];
    dfs(start, nodes, &mut seen, &mut branch, &mut deps);

    if deps.iter().any(|d| d.bytes().any(|b| b >= 0xF0)) {
        deps.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    } else {
        deps.sort_unstable();
    }

    let mut hasher = Shake256::default();
    for (i, dep) in deps.iter().enumerate() {
        if i > 0 {
            hasher.update(b",");
        }
        hasher.update(dep.as_bytes());
    }
    let mut out = [0u8; 16];
    hasher.finalize_xof().read(&mut out);
    let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(out);
    let (version, _) = nodes[start].key_fields();
    format!("{}@{version}-{hash}", nodes[start].package_name)
}
