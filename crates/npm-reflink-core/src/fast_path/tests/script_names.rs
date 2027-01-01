use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::{
    eligibility::{Eligibility, IneligibleReason, NpmConfig, Plan, Platform},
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
    let path = format!("node_modules/{name}");
    evaluated(npm, NPMRC, &root, &json!({"": root, path: entry}))
        .unwrap_or_else(|reason| panic!("{resolved}: {reason}"))
}

fn evaluated(
    npm: &str,
    npmrc: &str,
    root: &Value,
    packages: &Value,
) -> Result<Plan, IneligibleReason> {
    let lockfile = json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": packages,
    })
    .to_string();
    let root = root.to_string();
    let manifests = ProjectManifests {
        root: Manifest::parse(&root).unwrap(),
        ..ProjectManifests::default()
    };
    let platform = Platform::new("linux", "x64", None::<String>);
    let config = NpmConfig::from_sources(None, None, Some(npmrc), &BTreeMap::new(), platform)
        .with_npm_version(npm)
        .with_modern_linked_layout(true);
    match Eligibility::evaluate(
        "ci",
        &[],
        &config,
        &Lockfile::parse(&lockfile).unwrap(),
        &manifests,
    ) {
        Eligibility::Eligible(plan) => Ok(*plan),
        Eligibility::Ineligible(reason) => Err(reason),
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

const HOISTED: &str = "node_modules/foo";
const NESTED: &str = "node_modules/a/node_modules/foo";
const LINKED: &str = "install-strategy=linked";
const BAR: &str = "npm:bar@1.0.0";
const PLAIN: &str = "^1.0.0";

type AliasCase<'a> = (
    &'a str,
    &'a str,
    [&'a str; 3],
    &'a str,
    &'a str,
    Option<&'a str>,
);

#[test]
fn an_alias_without_a_url_is_named_after_the_dependent_npm_loads_first() {
    assert_names_and_follows_the_rule(&[
        ("the project", "", [BAR, "", ""], "", HOISTED, Some("bar")),
        ("before a", "", [BAR, PLAIN, ""], "", HOISTED, Some("bar")),
        ("plain", "", [PLAIN, BAR, ""], "", HOISTED, Some("foo")),
        ("agreed", "", ["", BAR, BAR], "", HOISTED, Some("bar")),
        ("disagreed", "", ["", BAR, PLAIN], "", HOISTED, None),
        ("nested", "", [PLAIN, BAR, ""], "", NESTED, Some("bar")),
        ("override", "", ["", PLAIN, ""], BAR, HOISTED, Some("bar")),
    ]);
}

#[test]
fn a_linked_install_follows_the_rule_that_npm_ignores_without_a_url() {
    assert_names_and_follows_the_rule(&[
        ("agreed", LINKED, [BAR, BAR, ""], "", HOISTED, Some("bar")),
        ("disagreed", LINKED, [BAR, PLAIN, ""], "", HOISTED, None),
    ]);
}

fn assert_names_and_follows_the_rule(cases: &[AliasCase<'_>]) {
    for &(case, npmrc, [root, a, b], overridden, location, named) in cases {
        let depends_on_foo = |spec: &str| match spec {
            "" => json!({}),
            spec => json!({"foo": spec}),
        };
        let package = |version: &str, name: Option<&str>, spec: &str| {
            let mut entry = json!({
                "version": version,
                "integrity": crate::store::Integrity::from_sha512_bytes([0; 64]).to_sri(),
                "dependencies": depends_on_foo(spec),
            });
            if let Some(name) = name {
                entry["name"] = name.into();
                entry["hasInstallScript"] = true.into();
            }
            entry
        };
        let mut dependencies = depends_on_foo(root);
        dependencies["a"] = "1.0.0".into();
        dependencies["b"] = "1.0.0".into();
        let mut manifest = json!({"name": "app", "version": "1.0.0", "dependencies": dependencies});
        let mut packages = json!({
            "": manifest,
            "node_modules/a": package("1.0.0", None, a),
            "node_modules/b": package("1.0.0", None, b),
        });
        if location == NESTED {
            packages[HOISTED] = package("1.0.0", None, "");
        }
        packages[location] = package("1.0.0", Some("bar"), "");
        manifest["overrides"] = depends_on_foo(overridden);
        let result = evaluated("12.2.3", npmrc, &manifest, &packages);
        let Some(named) = named else {
            let reason = result.unwrap_err().to_string();
            assert!(reason.contains("which don't agree"), "{case}: {reason}");
            continue;
        };
        let plan = result.unwrap_or_else(|reason| panic!("{case}: {reason}"));
        let node = plan
            .nodes
            .iter()
            .filter(|node| !plan.is_store_link(&node.path))
            .find(|node| plan.source_lockfile_path(&node.path) == location)
            .unwrap();
        let package = script_package_for_node(&plan, node);
        assert_eq!(trusted_display_identity(&package).0, named, "{case}");
        for key in ["foo", "bar"] {
            for (allowed, decision) in [
                (true, Decision::Run),
                (false, Decision::Skip(SkipReason::Denied)),
            ] {
                let expected = if key == named {
                    decision
                } else {
                    Decision::Skip(SkipReason::Unreviewed)
                };
                let config = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
                let root = json!({"name": "app", "allowScripts": {key: allowed}}).to_string();
                let root = Manifest::parse(&root).unwrap();
                let policy = ScriptPolicy::resolve(12, &root, &config, &[]);
                assert_eq!(
                    policy.decide(&package),
                    expected,
                    "{case}, {key}: {allowed}"
                );
            }
        }
    }
}
