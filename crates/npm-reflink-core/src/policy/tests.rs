use super::*;
use crate::eligibility::Platform;

fn default_config() -> NpmConfig {
    NpmConfig::new(Platform::new("darwin", "arm64", None::<String>))
}

fn dep_pkg<'a>(name: &'a str, version: &'a str, resolved: &'a str) -> ScriptPackage<'a> {
    ScriptPackage {
        path: "node_modules/pkg",
        name,
        version: Some(version),
        resolved: Some(resolved),
        is_workspace: false,
        in_bundle: false,
        has_install_script: true,
        edge_name: EdgeName::Folder,
    }
}

fn manifest_with_allow_scripts(json: &str) -> Manifest<'static> {
    let full = format!(r#"{{"name":"root","version":"1.0.0","allowScripts":{json}}}"#);
    Manifest::parse(&full).unwrap().into_owned()
}

#[test]
fn version_from_tgz_matches_arborist_rules() {
    assert_eq!(
        version_from_tgz("https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz"),
        Some(("esbuild".to_owned(), "0.27.3".to_owned()))
    );
    assert_eq!(
        version_from_tgz("https://registry.npmjs.org/@scope/pkg/-/pkg-1.2.3-beta.1+build.tgz"),
        Some(("@scope/pkg".to_owned(), "1.2.3-beta.1".to_owned()))
    );
    assert_eq!(
        version_from_tgz("http://127.0.0.1:12345/prefix/@demo%2ftool/-/tool-2.0.0.tgz"),
        Some(("@demo/tool".to_owned(), "2.0.0".to_owned()))
    );
    assert_eq!(
        version_from_tgz("https://evil.example.com/-/esbuild-0.27.3.tgz"),
        None
    );
    assert_eq!(
        version_from_tgz("git+https://github.com/org/repo.git#abc"),
        None
    );
}

#[test]
fn version_from_tgz_compares_the_whole_urls_basename_with_the_path() {
    for (rest, is_named) in [
        ("/-/foo-1.0.0.tgz?x=/foo-1.0.0.tgz", true),
        ("/-/foo-1.0.0.tgz#/foo-1.0.0.tgz", true),
        ("/-/foo-1.0.0.tgz?a/-/foo-1.0.0.tgz", true),
        ("/-/foo-1.0.0.tgz?x=foo-1.0.0.tgz", false),
        ("/-/foo-1.0.0.tgz?x=/bar-1.0.0.tgz", false),
        ("/-/foo-1.0.0.tgz/", false),
        ("/download/foo-1.0.0.tgz?x=/foo-1.0.0.tgz", false),
    ] {
        assert_eq!(
            version_from_tgz(&format!("https://r.test/foo{rest}")),
            is_named.then(|| ("foo".to_owned(), "1.0.0".to_owned())),
            "{rest}"
        );
    }
}

#[test]
fn allow_scripts_supports_bare_wildcard_exact_disjunction_and_deny_wins() {
    let cfg = default_config();
    let pkg = dep_pkg(
        "esbuild",
        "0.27.3",
        "https://registry.npmjs.org/esbuild/-/esbuild-0.27.3.tgz",
    );

    for allow_json in [
        r#"{"esbuild": true}"#,
        r#"{"esbuild@*": true}"#,
        r#"{"esbuild@0.27.3": true}"#,
        r#"{"esbuild@0.25.0 || 0.27.3": true}"#,
    ] {
        let root = manifest_with_allow_scripts(allow_json);
        let policy = ScriptPolicy::resolve(12, &root, &cfg, &[]);
        assert_eq!(
            policy.decide(&pkg),
            Decision::Run,
            "failed for {allow_json}"
        );
        assert!(!policy.is_unreviewed(&pkg));
    }

    let root_mismatch = manifest_with_allow_scripts(r#"{"esbuild@0.27.2": true}"#);
    let p12 = ScriptPolicy::resolve(12, &root_mismatch, &cfg, &[]);
    assert_eq!(p12.decide(&pkg), Decision::Skip(SkipReason::Unreviewed));
    assert!(p12.is_unreviewed(&pkg));

    let root_conflict =
        manifest_with_allow_scripts(r#"{"esbuild": true, "esbuild@0.27.3": false}"#);
    for major in [11, 12] {
        let policy = ScriptPolicy::resolve(major, &root_conflict, &cfg, &[]);
        assert_eq!(policy.decide(&pkg), Decision::Skip(SkipReason::Denied));
        assert!(!policy.is_unreviewed(&pkg));
    }

    let forged = dep_pkg(
        "esbuild",
        "0.27.3",
        "https://registry.npmjs.org/evil-pkg/-/evil-pkg-0.27.3.tgz",
    );
    let root_allow = manifest_with_allow_scripts(r#"{"esbuild": true}"#);
    let p12 = ScriptPolicy::resolve(12, &root_allow, &cfg, &[]);
    assert_eq!(p12.decide(&forged), Decision::Skip(SkipReason::Unreviewed));
}

#[test]
fn bundled_dependencies_follow_npm_10_11_12_script_policy() {
    let cfg = default_config();
    let bundled = ScriptPackage {
        path: "node_modules/bundler-pkg/node_modules/inner-pkg",
        name: "inner-pkg",
        version: Some("1.0.0"),
        resolved: None,
        is_workspace: false,
        in_bundle: true,
        has_install_script: true,
        edge_name: EdgeName::Folder,
    };

    let p10 = ScriptPolicy::resolve(10, &Manifest::default(), &cfg, &[]);
    assert_eq!(p10.decide(&bundled), Decision::Run);
    assert!(!p10.is_unreviewed(&bundled));

    let root_deny = manifest_with_allow_scripts(r#"{"inner-pkg": false}"#);
    let p11_deny = ScriptPolicy::resolve(11, &root_deny, &cfg, &["--strict-allow-scripts"]);
    assert_eq!(p11_deny.decide(&bundled), Decision::Run);
    assert!(!p11_deny.is_unreviewed(&bundled));

    let root_allow = manifest_with_allow_scripts(r#"{"inner-pkg": true}"#);
    let p12_allow = ScriptPolicy::resolve(12, &root_allow, &cfg, &["--strict-allow-scripts"]);
    assert_eq!(
        p12_allow.decide(&bundled),
        Decision::Skip(SkipReason::Bundled)
    );
    assert!(!p12_allow.is_unreviewed(&bundled));

    let p12_danger =
        ScriptPolicy::resolve(12, &root_deny, &cfg, &["--dangerously-allow-all-scripts"]);
    assert_eq!(p12_danger.decide(&bundled), Decision::Run);
    assert!(!p12_danger.is_unreviewed(&bundled));

    for major in [10, 11, 12] {
        let p_ign = ScriptPolicy::resolve(major, &root_allow, &cfg, &["--ignore-scripts"]);
        assert_eq!(
            p_ign.decide(&bundled),
            Decision::Skip(SkipReason::IgnoreScripts)
        );
    }
}

#[test]
fn github_rules_match_the_resolved_repository_and_commit() {
    const COMMIT: &str = "cb93efcc1881c826ee98ad34e66955c08713acb2";
    let cfg = default_config();
    let resolved = |base: &str| format!("{base}#{COMMIT}");
    let ssh = resolved("git+ssh://git@github.com/laverdet/isolated-vm.git");
    let with_path = ssh.replace('#', "#path:packages/vm::");
    let unreviewed = Decision::Skip(SkipReason::Unreviewed);
    let unsupported = Decision::Fallback("unsupported-allow-scripts-spec".to_owned());
    for (rule, resolved, expected) in [
        (
            format!("github:laverdet/isolated-vm#{COMMIT}"),
            &ssh,
            Decision::Run,
        ),
        (
            "github:laverdet/isolated-vm#cb93efc".to_owned(),
            &ssh,
            Decision::Run,
        ),
        (
            "github:laverdet/isolated-vm#93efc".to_owned(),
            &ssh,
            unreviewed.clone(),
        ),
        (
            format!("github:laverdet/isolated-vm#{COMMIT}0"),
            &ssh,
            unreviewed.clone(),
        ),
        (
            format!("github:other/isolated-vm#{COMMIT}"),
            &ssh,
            unreviewed.clone(),
        ),
        (
            format!("github:laverdet/isolated-vm#{COMMIT}"),
            &resolved("git+ssh://git@gitlab.com/laverdet/isolated-vm.git"),
            unreviewed.clone(),
        ),
        (
            format!("github:laverdet/isolated-vm#{COMMIT}"),
            &"https://registry.npmjs.org/isolated-vm/-/isolated-vm-5.0.0.tgz".to_owned(),
            unreviewed.clone(),
        ),
        ("isolated-vm".to_owned(), &ssh, unreviewed.clone()),
        (
            "github:laverdet/isolated-vm".to_owned(),
            &resolved("git+https://github.com/laverdet/isolated-vm.git"),
            Decision::Run,
        ),
        (
            "github:laverdet/isolated-vm.git#".to_owned(),
            &ssh,
            Decision::Run,
        ),
        (
            format!("github:laverdet/isolated-vm#{COMMIT}"),
            &with_path,
            Decision::Run,
        ),
        (
            "github:laverdet/isolated-vm#path".to_owned(),
            &with_path,
            unreviewed.clone(),
        ),
        (
            "github:Laverdet/isolated-vm".to_owned(),
            &ssh,
            unreviewed.clone(),
        ),
        (
            "github:laverdet/isolated-vm#v5".to_owned(),
            &ssh,
            unreviewed.clone(),
        ),
        (
            "github:laverdet/isolated-vm#semver:^5".to_owned(),
            &ssh,
            unsupported.clone(),
        ),
        (
            "github:laverdet/isolated-vm#v%35".to_owned(),
            &ssh,
            unsupported.clone(),
        ),
        (
            "github:laverdet/isolated-vm".to_owned(),
            &resolved("git+http://github.com/laverdet/isolated-vm.git"),
            unsupported.clone(),
        ),
        ("gitlab:laverdet/isolated-vm".to_owned(), &ssh, unsupported),
    ] {
        let root = manifest_with_allow_scripts(&format!("{{\"{rule}\": true}}"));
        let policy = ScriptPolicy::resolve(12, &root, &cfg, &[]);
        let pkg = dep_pkg("isolated-vm", "5.0.0", resolved);
        assert_eq!(policy.decide(&pkg), expected, "{rule} against {resolved}");
    }
}
