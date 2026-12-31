use super::*;

const MIRROR: &str = "https://mirror.example.com/foo/-/foo-1.0.0.tgz";
const LEGACY: &str = "https://mirror.example.com/foo/download/foo-1.0.0.tgz";

const MOVED: &str = "https://npm.corp.example/repo/foo/-/foo-1.0.0.tgz";

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    FetchedFrom(String),
    OnlyStored,
    LeftToNpm,
}

fn from(url: &str) -> Outcome {
    Outcome::FetchedFrom(url.to_owned())
}

fn outcome(eligibility: Eligibility, resolved: &str) -> Outcome {
    match eligibility {
        Eligibility::Eligible(plan) => match plan.prefetch.get("node_modules/foo") {
            Some(spec) => from(spec.rewritten.as_deref().unwrap_or(resolved)),
            None => Outcome::OnlyStored,
        },
        Eligibility::Ineligible(
            IneligibleReason::NonRegistryResolved { .. }
            | IneligibleReason::UnsupportedConfigOption { .. },
        ) => Outcome::LeftToNpm,
        Eligibility::Ineligible(why) => panic!("{resolved}: {why}"),
    }
}

fn config(npm: &str, rc: &str) -> NpmConfig {
    cfg_rc(rc).with_npm_version(npm)
}

fn foo_from(npm: &str, rc: &str, resolved: &str) -> Outcome {
    let root = j(r#"{"name":"app","version":"1.0.0","dependencies":{"foo":"1.0.0"}}"#);
    let packages = json!({
        "node_modules/foo": {"version": "1.0.0", "resolved": resolved, "integrity": ZERO_SRI},
    });
    outcome(
        eval_lock("ci", &[], &config(npm, rc), &root, packages),
        resolved,
    )
}

#[test]
fn takes_tarballs_of_other_hosts_where_npm_may_download_them() {
    for (npm, rc, expected) in [
        ("10.9.11", "", from(MIRROR)),
        ("10.9.11", "replace-registry-host=never", from(MIRROR)),
        ("11.21.3", "", from(MIRROR)),
        ("11.21.3", "allow-remote=all", from(MIRROR)),
        ("11.21.3", "allow-remote=root", Outcome::LeftToNpm),
        ("11.21.3", "allow-remote=none", Outcome::LeftToNpm),
        ("12.2.3", "", Outcome::LeftToNpm),
        ("12.2.3", "allow-remote=all", from(MIRROR)),
        ("12.2.3", "allow-remote=root", Outcome::LeftToNpm),
    ] {
        assert_eq!(foo_from(npm, rc, MIRROR), expected, "npm {npm}, {rc}");
    }
}

#[test]
fn downloads_from_the_url_npm_would_use() {
    let npmjs = "https://registry.npmjs.org/foo/-/foo-1.0.0.tgz";
    let http = "http://mirror.example.com:8080/foo/-/foo-1.0.0.tgz";
    let query = "https://mirror.example.com/foo/download/foo-1.0.0.tgz?cache=0&other_urls=a%2Fb";
    let login = "https://me:pw@mirror.example.com/foo/-/foo-1.0.0.tgz";
    let corp = "registry=https://npm.corp.example/repo/\n";
    let replacing = |host: &str| format!("{corp}replace-registry-host={host}");
    for npm in ["10.9.11", "11.21.3", "12.2.3"] {
        for (rc, resolved, expected) in [
            (String::new(), LEGACY, from(LEGACY)),
            (String::new(), http, from(http)),
            (String::new(), query, from(query)),
            (corp.to_owned(), MIRROR, from(MIRROR)),
            (corp.to_owned(), npmjs, from(MOVED)),
            (replacing("never"), npmjs, from(npmjs)),
            (replacing("always"), MIRROR, from(MOVED)),
            (replacing("mirror.example.com"), MIRROR, from(MOVED)),
            (replacing("other.example.com"), MIRROR, from(MIRROR)),
            (replacing("always"), query, Outcome::OnlyStored),
            (replacing("always"), login, Outcome::OnlyStored),
        ] {
            let rc = format!("{rc}\nallow-remote=all");
            assert_eq!(
                foo_from(npm, &rc, resolved),
                expected,
                "npm {npm}, {resolved}, {rc}"
            );
        }
    }
}

#[test]
fn leaves_only_an_unnamed_alias_with_scripts_to_npm() {
    let aliased = r#"{"foo":"npm:bar@1.0.0"}"#;
    let plain = r#"{"foo":"1.0.0"}"#;
    let allowing = r#","allowScripts":{"foo":true}"#;
    let denying = r#","allowScripts":{"foo":false}"#;
    let own = "registry=https://mirror.example.com/";
    let moving = "registry=https://npm.corp.example/repo/\nreplace-registry-host=always";
    let moved = "https://npm.corp.example/repo/foo/download/foo-1.0.0.tgz";
    for (npm, dependencies, has_script, manifest, rc, resolved, expected) in [
        ("11.21.3", plain, true, allowing, "", MIRROR, from(MIRROR)),
        ("11.21.3", plain, true, allowing, "", LEGACY, from(LEGACY)),
        (
            "11.21.3",
            plain,
            true,
            "",
            "allow-scripts=foo",
            LEGACY,
            from(LEGACY),
        ),
        ("11.21.3", plain, true, denying, moving, LEGACY, from(moved)),
        ("11.21.3", plain, true, denying, own, LEGACY, from(LEGACY)),
        ("11.21.3", plain, true, denying, moving, MIRROR, from(MOVED)),
        (
            "11.21.3",
            aliased,
            false,
            allowing,
            "",
            LEGACY,
            from(LEGACY),
        ),
        ("11.21.3", aliased, true, "", "", MIRROR, from(MIRROR)),
        ("11.21.3", aliased, true, "", "", LEGACY, Outcome::LeftToNpm),
        ("12.2.3", aliased, true, "", own, LEGACY, Outcome::LeftToNpm),
        ("10.9.11", aliased, true, allowing, "", LEGACY, from(LEGACY)),
    ] {
        let root = j(&format!(
            r#"{{"name":"app","version":"1.0.0","dependencies":{dependencies}{manifest}}}"#
        ));
        let mut entry = json!({
            "version": "1.0.0",
            "resolved": resolved,
            "integrity": ZERO_SRI,
            "hasInstallScript": has_script,
        });
        if dependencies == aliased {
            entry["name"] = "bar".into();
        }
        let packages = json!({ "node_modules/foo": entry });
        let rc = if npm.starts_with("12") {
            format!("{rc}\nallow-remote=all")
        } else {
            rc.to_owned()
        };
        assert_eq!(
            outcome(
                eval_lock("ci", &[], &config(npm, &rc), &root, packages),
                resolved
            ),
            expected,
            "npm {npm}, {dependencies}{manifest} {has_script} {rc} {resolved}"
        );
    }
}

#[test]
fn takes_registry_urls_that_name_no_package_beside_allowed_scripts() {
    for (registry, resolved) in [
        (
            "https://npm.pkg.github.com/",
            "https://npm.pkg.github.com/download/@corp/ui/1.0.0/0123abcd",
        ),
        (
            "https://gitlab.example.com/api/v4/projects/7/packages/npm/",
            "https://gitlab.example.com/api/v4/projects/7/packages/npm/@corp/ui/-/@corp/ui-1.0.0.tgz",
        ),
    ] {
        for npm in ["11.21.3", "12.2.3"] {
            let root = j(
                r#"{"name":"app","version":"1.0.0","dependencies":{"@corp/ui":"1.0.0"},"allowScripts":{"esbuild":true}}"#,
            );
            let packages = json!({
                "node_modules/@corp/ui": {
                    "version": "1.0.0",
                    "resolved": resolved,
                    "integrity": ZERO_SRI,
                },
            });
            let rc = format!("@corp:registry={registry}\nallow-remote=all");
            let found = eval_lock("ci", &[], &config(npm, &rc), &root, packages);
            assert!(found.is_eligible(), "npm {npm}: {resolved}: {found:?}");
        }
    }
}

#[test]
fn leaves_the_script_name_of_an_overridden_alias_to_npm() {
    let root = j(
        r#"{"name":"app","version":"1.0.0","dependencies":{"needs-foo":"1.0.0"},"overrides":{"foo":"npm:bar@1.0.0"}}"#,
    );
    for (resolved, expected) in [(MIRROR, from(MIRROR)), (LEGACY, Outcome::LeftToNpm)] {
        let packages = json!({
            "node_modules/needs-foo": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/needs-foo/-/needs-foo-1.0.0.tgz",
                "integrity": ZERO_SRI,
                "dependencies": {"foo": "^2.0.0"},
            },
            "node_modules/foo": {
                "name": "bar",
                "version": "1.0.0",
                "resolved": resolved,
                "integrity": ZERO_SRI,
                "hasInstallScript": true,
            },
        });
        assert_eq!(
            outcome(
                eval_lock("ci", &[], &config("11.21.3", ""), &root, packages),
                resolved
            ),
            expected,
            "{resolved}"
        );
    }
}
