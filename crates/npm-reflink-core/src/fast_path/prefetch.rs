use std::{collections::BTreeSet, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    eligibility::{Plan, PlannedNode, PlannedNodeKind, TarballSource},
    fast_path::{
        git::{GitPrepareRequest, GitProbeRequest},
        result::{FastPathResult, FastPathStatus},
    },
    integrity_lookup::Sha1Digest,
    store::Integrity,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchRequest {
    pub location: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packument: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1_npm_ignores: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_remote_all: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_root: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_only: bool,
}

impl PrefetchRequest {
    fn new(location: &str, name: &str, source: &TarballSource, integrity: Option<String>) -> Self {
        let (resolved, spec, packument) = match source {
            TarballSource::Resolved {
                resolved,
                rewritten,
            } => (Some(resolved), rewritten.as_ref(), None),
            TarballSource::Packument { url, version } => (None, Some(version), Some(url)),
        };
        Self {
            location: location.to_owned(),
            name: name.to_owned(),
            resolved: resolved.cloned(),
            spec: spec.map(|wanted| format!("{name}@{wanted}")),
            packument: packument.cloned(),
            integrity,
            sha1_npm_ignores: None,
            allow_remote_all: false,
            is_root: false,
            cache_only: false,
        }
    }
}

pub(crate) fn prefetch_requests(
    plan: &Plan,
    missing: &[Integrity],
) -> Option<Vec<PrefetchRequest>> {
    let mut wanted: BTreeSet<String> = missing.iter().map(Integrity::to_sri).collect();
    let mut requests = Vec::with_capacity(wanted.len());
    for node in &plan.nodes {
        let PlannedNodeKind::Package { integrity, .. } = &node.kind else {
            continue;
        };
        if wanted.contains(integrity)
            && let Some(request) = package_request(plan, node)
        {
            wanted.remove(integrity);
            requests.push(request);
        }
    }
    wanted.is_empty().then_some(requests)
}

fn package_request(plan: &Plan, node: &PlannedNode) -> Option<PrefetchRequest> {
    let PlannedNodeKind::Package {
        integrity,
        resolved,
        derived,
    } = &node.kind
    else {
        return None;
    };
    let Some(resolved) = resolved else {
        let location = plan.source_lockfile_path(&node.path);
        let manifest = plan.registry_manifests.get(location)?;
        let source = TarballSource::Packument {
            url: manifest.packument_url.clone().ok()?,
            version: manifest.version.clone(),
        };
        let integrity = match derived {
            Some(derived) => derived.lockfile.clone().filter(|_| !plan.is_linked()),
            None => Some(integrity.clone()),
        };
        return Some(PrefetchRequest {
            cache_only: derived.is_some(),
            ..PrefetchRequest::new(&node.path, &manifest.package_name, &source, integrity)
        });
    };
    let spec = plan
        .prefetch
        .get(&node.path)
        .filter(|_| derived.is_none())?;
    let source = TarballSource::Resolved {
        resolved: resolved.clone(),
        rewritten: spec.rewritten.clone(),
    };
    Some(PrefetchRequest {
        allow_remote_all: spec.allow_remote_all,
        is_root: spec.is_root,
        ..PrefetchRequest::new(&node.path, &node.name, &source, Some(integrity.clone()))
    })
}

pub(crate) fn integrity_fetch_requests(plan: &Plan) -> Vec<PrefetchRequest> {
    let linked = plan.is_linked();
    let mut asked = BTreeSet::new();
    let mut requests = Vec::with_capacity(plan.integrity_fetches.len());
    for (location, fetch) in &plan.integrity_fetches {
        let by_version = matches!(fetch.source, TarballSource::Packument { .. });
        let name = if linked || by_version {
            &fetch.package_name
        } else {
            &fetch.name
        };
        let locked = fetch.integrity.as_deref();
        let sha1_npm_ignores = locked
            .filter(|_| linked || by_version)
            .and_then(Sha1Digest::parse_sri_only)
            .map(Sha1Digest::to_sri);
        let integrity = fetch.integrity.clone().filter(|_| !linked);
        let request = PrefetchRequest {
            allow_remote_all: fetch.allow_remote_all,
            is_root: fetch.is_root,
            cache_only: true,
            sha1_npm_ignores,
            ..PrefetchRequest::new(location, name, &fetch.source, integrity)
        };
        if !by_version || asked.insert((request.spec.clone(), request.integrity.clone())) {
            requests.push(request);
        }
    }
    requests
}

pub(crate) fn ask_first_for_what_may_be_rejected(requests: &mut [PrefetchRequest]) {
    requests.sort_by_key(|request| request.sha1_npm_ignores.is_none());
}

pub(crate) fn prefetch_answer(
    plan: &Plan,
    elapsed: Duration,
    requests: Vec<PrefetchRequest>,
    prepare: Vec<GitPrepareRequest>,
    probes: Vec<GitProbeRequest>,
) -> FastPathResult {
    let mut result = FastPathResult::fallback(String::new(), elapsed);
    result.status = FastPathStatus::Prefetch;
    result.reason = None;
    result.prefetch = requests;
    result.git_prepare = prepare;
    result.git_probe = probes;
    result.silent = plan.loglevel == "silent";
    result.loglevel = plan.loglevel.clone();
    result.color = plan.color;
    result.progress = plan.progress;
    result
}
