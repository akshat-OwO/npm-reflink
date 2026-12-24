use std::{borrow::Cow, collections::BTreeMap, fs, path::Path};

use super::reread::{Installed, same_version};
use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind},
    lockfile::{BinField, LockfilePackage},
};

pub(crate) fn add_unlisted_in_tree(
    cwd: &Path,
    plan: &Plan,
    packages: &mut BTreeMap<Cow<'_, str>, LockfilePackage<'_>>,
) -> bool {
    let unlisted = &plan.unlisted.linked_from_skipped;
    if unlisted.is_empty() {
        return false;
    }
    let mut added = false;
    for node in &plan.nodes {
        let Some(name) = unlisted.get(&node.path) else {
            continue;
        };
        if packages.contains_key(node.path.as_str()) {
            continue;
        }
        if is_installed(cwd, node, name.as_deref()) {
            let entry = planned_entry(node, name.as_deref());
            packages.insert(Cow::Owned(node.path.clone()), entry);
            added = true;
        }
    }
    added
}

fn is_installed(cwd: &Path, node: &PlannedNode, name: Option<&str>) -> bool {
    let Ok(raw) = fs::read_to_string(cwd.join(&node.path).join("package.json")) else {
        return false;
    };
    serde_json::from_str::<Installed<'_>>(&raw).is_ok_and(|installed| {
        installed.name.as_deref() == name.or(Some(&node.name))
            && same_version(installed.version.as_deref(), node.version.as_deref())
    })
}

fn planned_entry(node: &PlannedNode, name: Option<&str>) -> LockfilePackage<'static> {
    let owned = |text: Option<&str>| text.map(|text| Cow::Owned(text.to_owned()));
    let (resolved, integrity) = match &node.kind {
        PlannedNodeKind::Package {
            integrity,
            resolved,
            derived,
        } => (
            resolved.as_deref(),
            match derived {
                Some(derived) => derived.lockfile.as_deref(),
                None => Some(integrity.as_str()),
            },
        ),
        PlannedNodeKind::Git {
            resolved,
            integrity,
            ..
        } => (Some(resolved.as_str()), integrity.as_deref()),
        PlannedNodeKind::Link { .. } | PlannedNodeKind::Bundled { .. } => (None, None),
    };
    let bins = node
        .bins
        .iter()
        .map(|(name, target)| (Cow::Owned(name.clone()), Some(Cow::Owned(target.clone()))));
    LockfilePackage {
        name: owned(name),
        version: owned(node.version.as_deref()),
        resolved: owned(resolved),
        integrity: owned(integrity),
        in_bundle: node.in_bundle,
        has_install_script: node.mutable,
        dev: node.dev,
        optional: node.optional,
        dev_optional: node.dev_optional,
        peer: node.peer,
        bin: (!node.bins.is_empty()).then(|| BinField::Map(bins.collect())),
        ..LockfilePackage::default()
    }
}
