use super::*;

#[test]
fn unknown_config_keys_across_sources_and_npm_versions() {
    let project = "\
registry=https://registry.npmjs.org/\n\
some-unknown-key=1\n\
//registry.npmjs.org/:_authToken=tok\n\
//registry.npmjs.org/:unknown-nerf=abc\n\
silent=true\n\
shrinkwrap=false\n\
some-unknown-key=2\n\
[one.two]\nx=1\n\
[three]\ny=2\n";
    let user = "user-typo=yes\n";
    let global = "global-typo=no\n";
    let env: BTreeMap<String, String> = [
        ("npm_config_env_unknown", "1"),
        ("npm_config_//registry.npmjs.org/:env_nerf", "x"),
        ("npm_config_local_prefix", "/x"),
        ("npm_config_ignored_empty", ""),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let flatten_for = |version: &str, proj: &str, cli_args: &[&str]| {
        let cfg =
            NpmConfig::from_sources(Some(global), Some(user), Some(proj), &env, test_platform())
                .with_npm_version(version);
        let cli = parse_cli_flags_in(
            &mut FirstReason,
            &mut CliArgv::plain(cli_args),
            cfg.defines_script_policy_keys(),
            cfg.npm_major,
        )
        .unwrap_or_default();
        flatten_config_in(
            &mut AllReasons::default(),
            &cfg,
            &cli,
            InstallCommand::Ci,
            false,
        )
    };
    let warn_msg = |source: &str, key: &str, env_future: bool, hint: bool| {
        let body = if env_future && source == "env" {
            "This will error in a future major version of npm."
        } else {
            "This will stop working in the next major version of npm."
        };
        let tail = if hint && source != "cli" {
            " See `npm help npmrc` for supported config options."
        } else {
            ""
        };
        format!("Unknown {source} config {key}. {body}{tail}")
    };

    for ver in ["10.9.11", "11.1.0"] {
        assert!(
            flatten_for(ver, project, &[])
                .unwrap()
                .config_warnings
                .is_empty()
        );
    }

    let base = [
        ("env", r#""env_nerf" (//registry.npmjs.org/:env_nerf)"#),
        ("env", r#""env-unknown""#),
        ("project", r#""some-unknown-key""#),
        (
            "project",
            r#""unknown-nerf" (//registry.npmjs.org/:unknown-nerf)"#,
        ),
        ("project", r#""silent""#),
        ("project", r#""three""#),
        ("project", r#""one""#),
        ("user", r#""user-typo""#),
        ("global", r#""global-typo""#),
    ];
    let msgs = |ver: &str, proj: &str, cli: &[&str]| -> Vec<String> {
        flatten_for(ver, proj, cli)
            .unwrap()
            .config_warnings
            .into_iter()
            .map(|w| w.message)
            .collect()
    };
    assert_eq!(
        msgs("11.2.0", project, &[]),
        base.iter()
            .map(|(s, k)| warn_msg(s, k, false, false))
            .collect::<Vec<_>>()
    );
    assert!(msgs("11.21.3", project, &[])[0].ends_with("for supported config options."));

    let mut base12 = base.to_vec();
    base12.insert(5, ("project", r#""shrinkwrap""#));
    assert_eq!(
        msgs("12.2.1", project, &[]),
        base12
            .iter()
            .map(|(s, k)| warn_msg(s, k, true, true))
            .collect::<Vec<_>>()
    );

    let policy_rc = "strict-allow-scripts=false\nallow-scripts[]=dep\n";
    let policy_cli = ["--no-allow-scripts-pin"];
    let w11_2_policy: Vec<(String, String)> = flatten_for("11.2.0", policy_rc, &policy_cli)
        .unwrap()
        .config_warnings
        .into_iter()
        .filter(|w| matches!(w.source.as_str(), "cli" | "project"))
        .map(|w| (w.source, w.key))
        .collect();
    assert_eq!(
        w11_2_policy,
        vec![
            ("cli".to_owned(), "allow-scripts-pin".to_owned()),
            ("project".to_owned(), "strict-allow-scripts".to_owned()),
            ("project".to_owned(), "allow-scripts".to_owned()),
        ]
    );
    assert!(
        flatten_for("11.16.0", policy_rc, &[])
            .unwrap()
            .config_warnings
            .iter()
            .all(|w| w.source != "project")
    );

    let strict_cfg = NpmConfig::from_sources(
        None,
        None,
        Some("strict-npmrc=true\nsome-unknown=1\n"),
        &env,
        test_platform(),
    )
    .with_npm_version("12.2.1");
    assert!(matches!(
        flatten_config_in(
            &mut FirstReason,
            &strict_cfg,
            &ConfigLayer::default(),
            InstallCommand::Ci,
            false,
        ),
        Err(IneligibleReason::UnsupportedConfigOption { ref key, .. }) if key == "strict-npmrc"
    ));
    let strict_env_only = NpmConfig::from_sources(
        None,
        None,
        Some("strict-npmrc=true\nregistry=https://registry.npmjs.org/\n"),
        &env,
        test_platform(),
    )
    .with_npm_version("12.2.1");
    assert_eq!(
        flatten_config_in(
            &mut AllReasons::default(),
            &strict_env_only,
            &ConfigLayer::default(),
            InstallCommand::Ci,
            false,
        )
        .unwrap()
        .config_warnings
        .len(),
        2
    );
    assert!(
        flatten_for("11.21.3", "strict-npmrc=true\n", &[])
            .unwrap()
            .config_warnings
            .iter()
            .any(|w| w.source == "project" && w.key == "strict-npmrc")
    );
}

#[test]
fn npm_runtime_config_definitions_probe_reads_definitions_and_detects_unmodeled() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let npm_dir = dir.path();
    let config_lib = npm_dir.join("node_modules/@npmcli/config/lib");
    fs::create_dir_all(config_lib.join("definitions")).unwrap();
    fs::create_dir_all(npm_dir.join("lib")).unwrap();
    fs::write(
            config_lib.join("definitions/definitions.js"),
            "const definitions = {\n  registry: new Definition('registry', {}),\n  'custom-key': new Definition('custom-key', {}),\n}\n",
        )
        .unwrap();
    fs::write(
        config_lib.join("definitions/index.js"),
        "const nerfDarts = [\n  '_authToken',\n  '_customNerf',\n]\n",
    )
    .unwrap();
    fs::write(
            config_lib.join("index.js"),
            "const internalEnv = ['npm-version']\ncheckUnknown() { /* error in a future major version of npm See `npm help npmrc` for supported config options. */ }\n",
        )
        .unwrap();
    fs::write(
        npm_dir.join("lib/base-cmd.js"),
        "validateCli () { /* See `npm help npmrc` for supported config options. */ }\n",
    )
    .unwrap();

    let defs = ConfigDefinitions::from_npm_dir(npm_dir, (12, 2, 1));
    assert!(!defs.unmodeled);
    assert!(defs.has_check_unknown);
    assert!(defs.has_validate_cli);
    assert!(defs.has_hint);
    assert!(defs.env_errors_in_future);
    assert!(defs.is_known("custom-key", (12, 2, 1)));
    assert!(defs.is_known("//reg.example/:_customNerf", (12, 2, 1)));
    assert!(!defs.is_known("allow-scripts", (12, 2, 1)));

    fs::write(
        config_lib.join("definitions/definitions.js"),
        "module.exports = require('./dynamic.js')\n",
    )
    .unwrap();
    let unmodeled = ConfigDefinitions::from_npm_dir(npm_dir, (12, 2, 1));
    assert!(unmodeled.unmodeled);
}
