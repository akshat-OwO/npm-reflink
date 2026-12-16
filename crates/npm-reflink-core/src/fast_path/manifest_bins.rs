use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    eligibility::{Plan, PlannedNodeKind},
    integrity_lookup::{ManifestBins, ManifestBinsMemo, PackumentMiss, read_packument_bin_targets},
    store::Store,
};

const MANIFEST_BINS_REASON: &str = "unknown registry manifest bins";

pub(crate) fn registry_manifest_bins(
    plan: &Plan,
    store: &Store,
    cacache_dir: Option<&Path>,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let memo = ManifestBinsMemo::new(store.root());
    let mut read: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for node in &plan.nodes {
        let PlannedNodeKind::Package { resolved: None, .. } = &node.kind else {
            continue;
        };
        let miss = |why: &dyn std::fmt::Display| {
            format!("{MANIFEST_BINS_REASON} for `{}`: {why}", node.path)
        };
        let location = plan
            .linked
            .as_ref()
            .and_then(|linked| linked.source_lockfile_paths.get(&node.path))
            .unwrap_or(&node.path);
        let manifest = plan
            .registry_manifests
            .get(location)
            .ok_or_else(|| miss(&"no registry manifest source"))?;
        let url = manifest.packument_url.as_deref().map_err(|why| miss(why))?;
        let targets = match read.get(&(url, manifest.version.as_str())) {
            Some(targets) => targets.clone(),
            None => {
                let targets = match cacache_dir
                    .map(|dir| read_packument_bin_targets(dir, url, &manifest.version))
                {
                    Some(Ok(found)) => {
                        let record = ManifestBins {
                            targets: found.targets,
                            packument: Some(found.packument),
                        };
                        if memo.get(url, &manifest.version).as_ref() != Some(&record) {
                            let _ = memo.put(url, &manifest.version, &record);
                        }
                        record.targets
                    }
                    Some(Err(PackumentMiss::NotCached)) | None => {
                        match memo.get(url, &manifest.version) {
                            Some(record) => record.targets,
                            None if cacache_dir.is_none() => {
                                return Err(miss(&"npm's cache directory is unknown"));
                            }
                            None => return Err(miss(&PackumentMiss::NotCached)),
                        }
                    }
                    Some(Err(why @ PackumentMiss::ContentMissing(index))) => {
                        match memo.get(url, &manifest.version) {
                            Some(record) if record.packument == Some(index) => record.targets,
                            _ => return Err(miss(&why)),
                        }
                    }
                    Some(Err(why)) => return Err(miss(&why)),
                };
                read.insert((url, manifest.version.as_str()), targets.clone());
                targets
            }
        };
        out.insert(node.path.clone(), targets);
    }
    Ok(out)
}
