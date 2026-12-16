use std::{collections::BTreeSet, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    eligibility::{Plan, PlannedNodeKind},
    fast_path::{
        git::{GitPrepareRequest, GitProbeRequest},
        result::{FastPathResult, FastPathStatus},
    },
    store::Integrity,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchRequest {
    pub location: String,
    pub name: String,
    pub resolved: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_remote_all: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_root: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_only: bool,
}

pub(crate) fn prefetch_requests(
    plan: &Plan,
    missing: &[Integrity],
) -> Option<Vec<PrefetchRequest>> {
    let mut wanted: BTreeSet<String> = missing.iter().map(Integrity::to_sri).collect();
    let mut requests = Vec::with_capacity(wanted.len());
    for node in &plan.nodes {
        let PlannedNodeKind::Package {
            integrity,
            resolved: Some(resolved),
            derived: None,
        } = &node.kind
        else {
            continue;
        };
        let Some(spec) = plan.prefetch.get(&node.path) else {
            continue;
        };
        if wanted.remove(integrity) {
            requests.push(PrefetchRequest {
                location: node.path.clone(),
                name: node.name.clone(),
                resolved: resolved.clone(),
                integrity: Some(integrity.clone()),
                allow_remote_all: spec.allow_remote_all,
                is_root: spec.is_root,
                cache_only: false,
            });
        }
    }
    wanted.is_empty().then_some(requests)
}

pub(crate) fn integrity_fetch_requests(plan: &Plan) -> impl Iterator<Item = PrefetchRequest> + '_ {
    let linked = plan.is_linked();
    plan.integrity_fetches
        .iter()
        .map(move |(location, fetch)| PrefetchRequest {
            location: location.clone(),
            name: if linked {
                fetch.package_name.clone()
            } else {
                fetch.name.clone()
            },
            resolved: fetch.resolved.clone(),
            integrity: if linked {
                None
            } else {
                fetch.integrity.clone()
            },
            allow_remote_all: fetch.allow_remote_all,
            is_root: false,
            cache_only: true,
        })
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
