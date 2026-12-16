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
