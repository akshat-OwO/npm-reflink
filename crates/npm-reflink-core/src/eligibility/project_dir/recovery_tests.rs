use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use npm_reflink_testing::TempDir;

use super::{
    super::{NpmRuntime, Platform},
    written_workspaces,
};

fn project_with_workspace(tmp: &Path) -> (std::path::PathBuf, NpmRuntime) {
    let project = tmp.join("project");
    let ws = project.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        project.join("package.json"),
        r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"]}"#,
    )
    .unwrap();
    fs::write(
        ws.join("package.json"),
        r#"{"name":"ws","version":"1.0.0"}"#,
    )
    .unwrap();
    let npm_dir = tmp.join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        r#"{"name":"npm","version":"11.0.0"}"#,
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: tmp.join("bin/node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    };
    (project, runtime)
}

fn check(
    project: &Path,
    runtime: &NpmRuntime,
    home: &Path,
    command: Option<&str>,
    argv: &[&str],
    env: &BTreeMap<String, String>,
) -> Option<Vec<String>> {
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    written_workspaces(
        project,
        command,
        &argv,
        Platform::detect_best_effort(),
        env,
        Some(home),
        Some(runtime),
        &BTreeSet::new(),
    )
}

#[test]
fn written_workspaces_accepts_package_adds_and_tree_writing_flags() {
    let tmp = TempDir::new().unwrap();
    let (project, runtime) = project_with_workspace(tmp.path());
    let env = BTreeMap::new();
    let expected = Some(vec!["packages/ws".to_owned()]);

    for (label, command, argv) in [
        ("plain install", Some("install"), &[][..]),
        ("plain ci", Some("ci"), &[][..]),
        ("add package", Some("install"), &["added"][..]),
        ("add dev package", Some("install"), &["-D", "added"][..]),
        (
            "save-exact and registry",
            Some("install"),
            &["--save-exact", "--registry", "https://r.example", "added"][..],
        ),
        (
            "force and json",
            Some("install"),
            &["--force", "--json"][..],
        ),
        (
            "end of options package named like flag",
            Some("install"),
            &["--", "--dry-run"][..],
        ),
        (
            "workspaces null resets filter",
            Some("install"),
            &["--workspaces=null", "added"][..],
        ),
        (
            "double-negated workspaces",
            Some("install"),
            &["--no-workspaces=false", "added"][..],
        ),
        (
            "implicit install with pre-command flag",
            None,
            &["-D", "install", "added"][..],
        ),
        ("ci with trailing arg", Some("ci"), &["added"][..]),
    ] {
        assert_eq!(
            check(&project, &runtime, tmp.path(), command, argv, &env),
            expected,
            "{label}"
        );
    }
}

#[test]
fn written_workspaces_waits_for_non_writing_filtered_or_relocated_installs() {
    let tmp = TempDir::new().unwrap();
    let (project, runtime) = project_with_workspace(tmp.path());
    let env = BTreeMap::new();

    for (label, command, argv) in [
        ("dry-run", Some("install"), &["--dry-run", "added"][..]),
        (
            "dry-run garbage value",
            Some("install"),
            &["--dry-run=garbage", "added"][..],
        ),
        (
            "double-negated dry-run",
            Some("install"),
            &["--no-dry-run=false", "added"][..],
        ),
        (
            "package-lock-only install",
            Some("install"),
            &["--package-lock-only", "added"][..],
        ),
        (
            "package-lock-only ci",
            Some("ci"),
            &["--package-lock-only"][..],
        ),
        ("global short", Some("install"), &["-g", "added"][..]),
        ("glommed global dev", Some("install"), &["-gD", "added"][..]),
        (
            "location global",
            Some("install"),
            &["-L", "global", "added"][..],
        ),
        (
            "workspace filter",
            Some("install"),
            &["-w", "packages/ws", "added"][..],
        ),
        (
            "negated workspace filter",
            Some("install"),
            &["--no-workspace", "added"][..],
        ),
        (
            "workspaces disabled",
            Some("install"),
            &["--no-workspaces", "added"][..],
        ),
        (
            "workspaces false",
            Some("install"),
            &["--workspaces=false", "added"][..],
        ),
        (
            "prefix flag",
            Some("install"),
            &["-C", "other", "added"][..],
        ),
        ("help flag", Some("install"), &["--help"][..]),
        ("version flag", Some("install"), &["-v"][..]),
        ("versions flag", Some("install"), &["--versions"][..]),
        (
            "userconfig override",
            Some("install"),
            &["--userconfig", "other.npmrc", "added"][..],
        ),
        (
            "globalconfig override",
            Some("install"),
            &["--globalconfig", "other.npmrc", "added"][..],
        ),
        (
            "implicit pre-command dry-run",
            None,
            &["--dry-run", "install", "added"][..],
        ),
        (
            "end of options before command",
            None,
            &["--", "install", "added"][..],
        ),
        ("non-install command", Some("test"), &[][..]),
    ] {
        assert_eq!(
            check(&project, &runtime, tmp.path(), command, argv, &env),
            None,
            "{label}"
        );
    }
}

#[test]
fn written_workspaces_honors_config_layers_and_cli_overrides() {
    let tmp = TempDir::new().unwrap();
    let (project, runtime) = project_with_workspace(tmp.path());
    let expected = Some(vec!["packages/ws".to_owned()]);

    let mut env = BTreeMap::new();
    env.insert("npm_config_dry_run".to_owned(), "true".to_owned());
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &env
        ),
        None,
        "env dry-run blocks recovery"
    );
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["--no-dry-run", "added"],
            &env,
        ),
        expected,
        "cli --no-dry-run overrides env dry-run"
    );

    let mut usage_env = BTreeMap::new();
    usage_env.insert("npm_config_usage".to_owned(), "true".to_owned());
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &usage_env,
        ),
        None,
        "npm_config_usage=true blocks recovery"
    );
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["--no-usage", "added"],
            &usage_env,
        ),
        expected,
        "--no-usage overrides npm_config_usage=true"
    );

    for key in ["npm_config_version", "npm_config_versions"] {
        let mut env = BTreeMap::new();
        env.insert(key.to_owned(), "true".to_owned());
        assert_eq!(
            check(
                &project,
                &runtime,
                tmp.path(),
                Some("install"),
                &["added"],
                &env,
            ),
            expected,
            "{key}=true still runs install, so recovery runs"
        );
    }

    let empty_env = BTreeMap::new();
    fs::write(project.join(".npmrc"), "usage=true\n").unwrap();
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &empty_env,
        ),
        None,
        "project .npmrc usage=true blocks recovery"
    );
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["--no-usage", "added"],
            &empty_env,
        ),
        expected,
        "cli --no-usage overrides project .npmrc usage=true"
    );

    fs::write(project.join(".npmrc"), "location=global\n").unwrap();
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &empty_env,
        ),
        None,
        "project .npmrc location=global blocks recovery"
    );
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["--location=project", "added"],
            &empty_env,
        ),
        expected,
        "cli --location=project overrides project .npmrc"
    );

    fs::write(project.join(".npmrc"), "workspaces=false\n").unwrap();
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &empty_env,
        ),
        None,
        "project .npmrc workspaces=false blocks recovery"
    );

    fs::remove_file(project.join(".npmrc")).unwrap();
    fs::create_dir(project.join(".npmrc")).unwrap();
    assert_eq!(
        check(
            &project,
            &runtime,
            tmp.path(),
            Some("install"),
            &["added"],
            &empty_env,
        ),
        None,
        "unreadable project .npmrc blocks recovery"
    );
}
