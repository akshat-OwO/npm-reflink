use super::*;

#[test]
fn release_age_cutoff_ignores_min_release_age_on_npm_10() {
    let layer = |before, min_release_age| ConfigLayer {
        before,
        min_release_age,
        ..ConfigLayer::default()
    };
    let window = [layer(None, Some(true))];
    assert!(!resolve_release_age_filter(&window, Some(10)));
    assert!(resolve_release_age_filter(&window, Some(11)));
    assert!(resolve_release_age_filter(&window, Some(12)));
    assert!(resolve_release_age_filter(&window, None));
    let clear = [layer(Some(true), None), layer(None, Some(false))];
    assert!(resolve_release_age_filter(&clear, Some(10)));
    assert!(!resolve_release_age_filter(&clear, Some(11)));
    let same_src = parse_npmrc_layer("before=null\nmin-release-age=7\n", &BTreeMap::new());
    assert!(!resolve_release_age_filter(&[same_src], Some(11)));
    assert!(resolve_release_age_filter(
        &[layer(Some(true), None), layer(None, None)],
        Some(11)
    ));
    assert!(resolve_release_age_filter(
        &[layer(Some(false), None), layer(None, Some(true))],
        Some(11)
    ));
}

#[test]
fn config_precedence_cli_over_env_over_project_over_user_over_global() {
    let mut env = BTreeMap::new();
    env.insert(
        "NPM_CONFIG_INSTALL_STRATEGY".to_owned(),
        "hoisted".to_owned(),
    );
    env.insert("npm_config_omit".to_owned(), "dev\n\npeer".to_owned());

    let cfg = NpmConfig::from_sources(
        Some("install-strategy = nested\nignore-scripts = true"),
        Some("install-strategy = shallow"),
        Some("install-strategy = linked\nomit[] = optional"),
        &env,
        test_platform(),
    );

    let cli = parse_cli_flags(&["--omit=optional", "--no-ignore-scripts"]).unwrap();
    let eff = flatten_config(&cfg, &cli, InstallCommand::Ci).unwrap();
    assert!(!eff.ignore_scripts);
    assert_eq!(eff.omit, BTreeSet::from([OmitType::Optional]));
}

#[test]
fn fund_values_count_as_on_or_off_the_way_npm_reads_them() {
    let env = BTreeMap::from([("NO".to_owned(), "false".to_owned())]);
    for (rc, on) in [
        ("fund", true),
        ("fund=", true),
        ("fund=0", true),
        ("fund=${NO}", true),
        ("fund[]=true", true),
        ("fund=false", false),
        ("fund=null", false),
        ("fund=undefined", false),
        ("fund=${UNSET?}", false),
    ] {
        let cfg = NpmConfig::from_sources(None, None, Some(rc), &env, test_platform());
        let eff = flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci).unwrap();
        assert_eq!(eff.fund, on, "{rc}");
    }
}

#[test]
fn invalid_tree_config_value_is_ineligible_not_default() {
    let env = BTreeMap::new();
    let cfg = NpmConfig::from_sources(
        None,
        None,
        Some("install-strategy = bogus"),
        &env,
        test_platform(),
    );
    let cli = ConfigLayer::default();
    let err = flatten_config(&cfg, &cli, InstallCommand::Ci).unwrap_err();
    assert!(matches!(
        err,
        IneligibleReason::InvalidConfig { ref key, ref value, .. }
            if key == "install-strategy" && value == "bogus"
    ));
}
