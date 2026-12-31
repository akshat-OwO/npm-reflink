use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use rayon::prelude::*;

use crate::{
    cacache::CacacheBridge,
    eligibility::{Plan, PlannedNodeKind, local_tarball_path},
    fast_path::{options::FastPathOptions, result::FastPathError},
    hidden_lockfile::HIDDEN_LOCKFILE_NAME,
    integrity_lookup::Sha1Digest,
    progress,
    store::{Integrity, Store, StoreEntry, TreeCopier},
};

pub(crate) fn touch_store_entries(store: &Store, entries: &BTreeMap<Integrity, StoreEntry>) {
    store.note_used(entries.values());
    entries.par_iter().for_each(|(_, entry)| {
        let _ = store.touch(entry);
    });
}

pub(crate) fn touch_file_now(path: &Path) -> Result<(), FastPathError> {
    set_file_modified(path, SystemTime::now())
}

pub(crate) fn distrust_hidden_lockfile(root_nm: &Path) -> Result<(), FastPathError> {
    set_file_modified(&root_nm.join(HIDDEN_LOCKFILE_NAME), SystemTime::UNIX_EPOCH)
}

pub(crate) fn set_file_modified(path: &Path, modified: SystemTime) -> Result<(), FastPathError> {
    let file = fs::File::open(path).map_err(|source| FastPathError::Io {
        operation: "open",
        path: path.to_path_buf(),
        source,
    })?;
    file.set_modified(modified)
        .map_err(|source| FastPathError::Io {
            operation: "set_modified",
            path: path.to_path_buf(),
            source,
        })
}

pub(crate) fn collect_unique_integrities(plan: &Plan) -> Result<Vec<Integrity>, FastPathError> {
    let mut set: BTreeSet<Integrity> = BTreeSet::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package { integrity, .. } = &node.kind {
            set.insert(Integrity::parse(integrity)?);
        }
    }
    Ok(set.into_iter().collect())
}

pub(crate) fn local_tarballs(plan: &Plan, cwd: &Path) -> BTreeMap<Integrity, PathBuf> {
    plan.nodes
        .iter()
        .filter_map(|node| {
            let PlannedNodeKind::Package {
                integrity,
                resolved: Some(resolved),
                ..
            } = &node.kind
            else {
                return None;
            };
            let file = cwd.join(local_tarball_path(resolved)?);
            Some((Integrity::parse(integrity).ok()?, file))
        })
        .collect()
}

pub(crate) fn collect_sha1s(plan: &Plan) -> BTreeMap<Integrity, Sha1Digest> {
    let mut found = BTreeMap::new();
    for node in &plan.nodes {
        if let PlannedNodeKind::Package {
            integrity,
            derived: Some(derived),
            ..
        } = &node.kind
            && let Some(sha1) = derived.sha1.as_deref().and_then(Sha1Digest::parse_sri_only)
            && let Ok(integrity) = Integrity::parse(integrity)
        {
            found.insert(integrity, sha1);
        }
    }
    found
}

pub(crate) fn resolve_store_root_for_opts(
    opts: &FastPathOptions,
) -> Result<PathBuf, FastPathError> {
    if let Some(dir) = &opts.store_dir {
        Ok(dir.clone())
    } else if let Some(env_dir) = opts
        .env
        .get(crate::store::STORE_DIR_ENV)
        .filter(|v| !v.is_empty())
    {
        Ok(PathBuf::from(env_dir))
    } else if let Some(home) = &opts.home {
        Ok(home.join(crate::store::DEFAULT_STORE_DIR_NAME))
    } else {
        Ok(crate::store::default_store_root()?)
    }
}

pub(crate) fn open_store(
    opts: &FastPathOptions,
    copier: Arc<dyn TreeCopier>,
) -> Result<Store, FastPathError> {
    let root = resolve_store_root_for_opts(opts)?;
    Ok(Store::with_shared_copier(root, copier))
}

pub(crate) fn open_cacache_bridge(
    store: Store,
    opts: &FastPathOptions,
    config: &crate::eligibility::NpmConfig,
) -> Result<CacacheBridge, FastPathError> {
    if let Some(cacache_dir) = &opts.cacache_dir {
        return Ok(CacacheBridge::new(store, cacache_dir));
    }
    if let Some(cache_root) = config.cache_dir(&opts.cwd, opts.home.as_deref()) {
        return Ok(CacacheBridge::from_npm_cache(store, cache_root));
    }
    if let Some(home) = &opts.home {
        return Ok(CacacheBridge::from_npm_cache(
            store,
            home.join(crate::cacache::DEFAULT_NPM_CACHE_DIR_NAME),
        ));
    }
    Ok(CacacheBridge::open_default(store)?)
}

pub(crate) fn store_check_summary(report: &crate::cacache::Report) -> String {
    let mut parts = vec![format!("{} stored", progress::count(report.hits.len()))];
    if !report.bridged.is_empty() {
        parts.push(format!(
            "{} unpacked from npm's cache",
            progress::count(report.bridged.len())
        ));
    }
    if !report.missing.is_empty() {
        parts.push(format!(
            "{} to fetch",
            progress::count(report.missing.len())
        ));
    }
    format!("Checked Package Store · {}", parts.join(", "))
}
