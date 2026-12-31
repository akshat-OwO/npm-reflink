use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

#[test]
fn release_cutoffs_layer_as_npm_flattens_them() {
    let cutoff = |sources: &[&str], npm_major| {
        let layers: Vec<ConfigLayer> = sources
            .iter()
            .map(|npmrc| parse_npmrc_layer(npmrc, &BTreeMap::new()))
            .collect();
        resolve_release_cutoff(&layers, npm_major)
    };
    let is_set = |sources: &[&str], npm_major| cutoff(sources, npm_major) != ReleaseCutoff::Unset;
    let window = ["min-release-age=7"];
    assert!(!is_set(&window, Some(10)));
    assert!(is_set(&window, Some(11)));
    assert!(is_set(&window, Some(12)));
    assert!(is_set(&window, None));
    let clear = ["before=2024-01-01", "min-release-age=0"];
    assert!(is_set(&clear, Some(10)));
    assert!(!is_set(&clear, Some(11)));
    assert!(!is_set(&["before=null\nmin-release-age=7"], Some(11)));
    assert!(is_set(&["before=2024-01-01", ""], Some(11)));
    assert!(is_set(&["before=null", "min-release-age=7"], Some(11)));
    assert_eq!(
        cutoff(&["before=2024-01-01", "min-release-age=7"], Some(11)),
        ReleaseCutoff::Unknown
    );
}

#[test]
fn release_cutoffs_are_read_exactly_or_not_at_all() {
    let cutoff = |npmrc: &str| {
        resolve_release_cutoff(&[parse_npmrc_layer(npmrc, &BTreeMap::new())], Some(12))
    };
    for (npmrc, ms) in [
        ("before=2024-03-01", 1_709_251_200_000),
        ("before=2024-03-01T00:00:00Z", 1_709_251_200_000),
        ("before=2024-03-01T00:00:01.500Z", 1_709_251_201_500),
    ] {
        assert_eq!(cutoff(npmrc), ReleaseCutoff::PublishedBy(ms), "{npmrc}");
    }
    for npmrc in [
        "before=2024-03-01T00:00:00",
        "before=2024-3-1",
        "before=1 March 2024",
        "before=2024",
        "before=",
        "min-release-age=0x10",
        "min-release-age=1e3",
        "min-release-age=-1",
        "min-release-age=inf",
        "min-release-age=999999999",
    ] {
        assert_eq!(cutoff(npmrc), ReleaseCutoff::Unknown, "{npmrc}");
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let ReleaseCutoff::PublishedBy(ms) = cutoff("min-release-age=1.5") else {
        panic!("expected a cutoff");
    };
    let age = i64::try_from(now).unwrap() - ms;
    assert!((129_600_000..129_600_000 + 120_000).contains(&age), "{age}");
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
