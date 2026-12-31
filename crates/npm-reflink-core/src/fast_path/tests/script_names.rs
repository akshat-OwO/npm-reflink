use std::collections::BTreeMap;

use serde_json::json;

use crate::{
    eligibility::{Eligibility, NpmConfig, Plan, Platform},
    fast_path::scripts::script_package_for_node,
    lockfile::{Lockfile, Manifest, ProjectManifests},
    policy::{Decision, ScriptPolicy, SkipReason, trusted_display_identity},
};

const NPMRC: &str = "registry=https://npm.corp.test/repo/
@corp:registry=https://npm.pkg.github.com/
@lab:registry=https://gitlab.test/api/v4/packages/npm/
allow-remote=all";

const ROWS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz",
        "foo@1.0.0",
        "both",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz",
        "foo@2.0.0",
        "neither",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/download/foo-1.0.0.tgz",
        "foo",
        "both",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/download/foo-1.0.0.tgz",
        "foo@1.0.0",
        "deny",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/download/foo-1.0.0.tgz",
        "foo@2.0.0 || 3.0.0",
        "deny",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/download/foo-1.0.0.tgz",
        "bar",
        "neither",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz?sig=1",
        "foo",
        "both",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz?sig=1",
        "foo@1.0.0",
        "deny",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz?file=/foo-1.0.0.tgz",
        "foo@1.0.0",
        "both",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz?file=/foo-1.0.0.tgz",
        "foo@2.0.0",
        "neither",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz?file=/bar-1.0.0.tgz",
        "foo@2.0.0",
        "deny",
    ),
    (
        "@corp/ui",
        "1.0.0",
        "https://npm.pkg.github.com/download/@corp/ui/1.0.0/0123abcd",
        "@corp/ui",
        "both",
    ),
    (
        "@corp/ui",
        "1.0.0",
        "https://npm.pkg.github.com/download/@corp/ui/1.0.0/0123abcd",
        "@corp/ui@1.0.0",
        "deny",
    ),
    (
        "@lab/ui",
        "1.0.0",
        "https://gitlab.test/api/v4/packages/npm/@lab/ui/-/@lab/ui-1.0.0.tgz",
        "@lab/ui",
        "both",
    ),
    (
        "@lab/ui",
        "1.0.0",
        "https://gitlab.test/api/v4/packages/npm/@lab/ui/-/@lab/ui-1.0.0.tgz",
        "@lab/ui@1.0.0",
        "deny",
    ),
    (
        "foo",
        "https://files.test/foo.tgz",
        "https://files.test/foo.tgz",
        "foo",
        "neither",
    ),
    (
        "foo",
        "https://files.test/foo/-/foo-1.0.0.tgz",
        "https://files.test/foo/-/foo-1.0.0.tgz",
        "foo",
        "neither",
    ),
    (
        "foo",
        "https://files.test/foo/-/foo-1.0.0.tgz",
        "https://files.test/foo/-/foo-1.0.0.tgz",
        "foo@1.0.0",
        "neither",
    ),
    (
        "foo",
        "npm:bar@1.0.0",
        "https://npm.corp.test/repo/bar/-/bar-1.0.0.tgz",
        "bar@1.0.0",
        "both",
    ),
    (
        "foo",
        "npm:bar@1.0.0",
        "https://npm.corp.test/repo/bar/-/bar-1.0.0.tgz",
        "foo",
        "neither",
    ),
];

fn planned(npm: &str, name: &str, spec: &str, resolved: &str) -> Plan {
    let root = json!({"name": "app", "version": "1.0.0", "dependencies": {name: spec}});
    let mut entry = json!({
        "version": "1.0.0",
        "resolved": resolved,
        "integrity": crate::store::Integrity::from_sha512_bytes([0; 64]).to_sri(),
    });
    if spec.starts_with("npm:") {
        entry["name"] = "bar".into();
    }
    let lockfile = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": {"": root, format!("node_modules/{name}"): entry},
    })
    .to_string();
    let root = root.to_string();
    let manifests = ProjectManifests {
        root: Manifest::parse(&root).unwrap(),
        ..ProjectManifests::default()
    };
    let platform = Platform::new("linux", "x64", None::<String>);
    let config = NpmConfig::from_sources(None, None, Some(NPMRC), &BTreeMap::new(), platform)
        .with_npm_version(npm);
    match Eligibility::evaluate(
        "ci",
        &[],
        &config,
        &Lockfile::parse(&lockfile).unwrap(),
        &manifests,
    ) {
        Eligibility::Eligible(plan) => *plan,
        Eligibility::Ineligible(reason) => panic!("{resolved}: {reason}"),
    }
}

fn decide(plan: &Plan, npm_major: u32, allow_scripts: &str) -> Decision {
    let root = format!(r#"{{"name":"app","allowScripts":{allow_scripts}}}"#);
    let config = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
    let policy = ScriptPolicy::resolve(npm_major, &Manifest::parse(&root).unwrap(), &config, &[]);
    policy.decide(&script_package_for_node(plan, &plan.nodes[0]))
}

#[test]
fn allow_scripts_keys_match_the_names_npm_gives_packages() {
    for &(name, spec, resolved, key, matched) in ROWS {
        for (npm, unreviewed) in [
            ("11.21.3", Decision::Run),
            ("12.2.3", Decision::Skip(SkipReason::Unreviewed)),
        ] {
            let plan = planned(npm, name, spec, resolved);
            let major = npm[..2].parse().unwrap();
            for (allowed, matches, decision) in [
                (true, matched == "both", Decision::Run),
                (
                    false,
                    matched != "neither",
                    Decision::Skip(SkipReason::Denied),
                ),
            ] {
                assert_eq!(
                    decide(&plan, major, &format!(r#"{{"{key}":{allowed}}}"#)),
                    if matches {
                        decision
                    } else {
                        unreviewed.clone()
                    },
                    "npm {npm}: {name}@{spec} from {resolved}, {key}: {allowed}"
                );
            }
        }
    }
}

#[test]
fn a_script_found_late_in_an_unnamed_alias_goes_to_npm() {
    let resolved = "https://npm.corp.test/repo/bar/download/bar-1.0.0.tgz";
    let plan = planned("12.2.3", "foo", "npm:bar@1.0.0", resolved);
    assert!(matches!(
        decide(&plan, 12, r#"{"bar":true}"#),
        Decision::Fallback(_)
    ));
}

const SHOWN: &[(&str, &str, &str, &str)] = &[
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/-/foo-1.0.0.tgz",
        "foo@1.0.0",
    ),
    (
        "foo",
        "1.0.0",
        "https://npm.corp.test/repo/foo/download/foo-2.0.0.tgz",
        "foo@1.0.0",
    ),
    (
        "@corp/ui",
        "1.0.0",
        "https://npm.pkg.github.com/download/@corp/ui/2.0.0/0123abcd",
        "@corp/ui@1.0.0",
    ),
    (
        "foo",
        "https://files.test/foo.tgz",
        "https://files.test/foo.tgz",
        "foo@1.0.0",
    ),
    (
        "foo",
        "https://files.test/bar/-/bar-2.0.0.tgz",
        "https://files.test/bar/-/bar-2.0.0.tgz",
        "bar@2.0.0",
    ),
    (
        "foo",
        "npm:bar@1.0.0",
        "https://npm.corp.test/repo/bar/-/bar-1.0.0.tgz",
        "bar@1.0.0",
    ),
];

#[test]
fn unreviewed_scripts_are_listed_under_the_names_npm_shows() {
    for &(name, spec, resolved, shown) in SHOWN {
        let plan = planned("12.2.3", name, spec, resolved);
        let (listed, version) =
            trusted_display_identity(&script_package_for_node(&plan, &plan.nodes[0]));
        assert_eq!(
            format!("{listed}@{}", version.unwrap()),
            shown,
            "{name}@{spec} from {resolved}"
        );
    }
}
