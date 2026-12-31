use std::time::Instant;

use npm_reflink_testing::TempDir;
use serde_json::json;

use super::ignored_prepare::{linked_fixture, opts_for};
use crate::{
    eligibility::{NpmConfig, Platform},
    fast_path::{
        noop::build_noop_or_fallback,
        options::PhaseTimings,
        scripts::{LifecycleEvent, links::link_to_the_root_runs_scripts},
    },
    lockfile::Manifest,
    policy::ScriptPolicy,
};

#[test]
fn the_scripts_of_a_link_to_the_root_run_as_often_as_with_npm() {
    use LifecycleEvent::{Install, Postinstall, Preinstall, Prepare};
    let every_event = &[Preinstall, Prepare, Install, Postinstall][..];
    for (npm_major, flags, expected) in [
        (10, &[][..], every_event),
        (11, &[], every_event),
        (12, &[], &[]),
        (12, &["--dangerously-allow-all-scripts"], every_event),
        (10, &["--ignore-scripts"], &[Prepare]),
        (11, &["--ignore-scripts"], &[]),
        (12, &["--ignore-scripts"], &[]),
    ] {
        let case = format!("npm {npm_major} {flags:?}");
        let tmp = TempDir::new().unwrap();
        let scripts = json!({
            "preinstall": "1", "prepare": "2", "install": "3", "postinstall": "4", "test": "5",
        });
        let (mut plan, mut manifests, _store, _entries) =
            linked_fixture(&tmp, "", "self", scripts.clone(), false, false);
        plan.ignore_scripts = flags.contains(&"--ignore-scripts");
        let root = json!({"name": "self", "version": "1.0.0", "scripts": scripts}).to_string();
        manifests.root = Manifest::parse(&root).unwrap().into_owned();
        let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
        let policy = ScriptPolicy::resolve(npm_major, &manifests.root, &config, flags);
        let result = build_noop_or_fallback(
            &opts_for(tmp.path(), npm_major),
            &plan,
            &manifests,
            &policy,
            npm_major,
            &PhaseTimings::default(),
            Instant::now(),
            None,
        )
        .unwrap();
        let planned: Vec<_> = result
            .script_plan
            .iter()
            .map(|script| (script.event, script.cwd_rel.as_str()))
            .collect();
        let expected: Vec<_> = expected.iter().map(|event| (*event, "")).collect();
        assert_eq!(planned, expected, "{case}");
        assert_eq!(
            link_to_the_root_runs_scripts(tmp.path(), &plan, &manifests, &policy, npm_major),
            !expected.is_empty() && !plan.ignore_scripts,
            "{case}: an in-place update leaves them to npm"
        );
    }
}
