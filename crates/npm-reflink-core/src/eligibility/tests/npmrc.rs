use super::*;

#[test]
fn env_replace_mirrors_npm_semantics() {
    let mut env = BTreeMap::new();
    env.insert("FOO".to_owned(), "bar".to_owned());
    env.insert("EMPTY".to_owned(), String::new());

    assert_eq!(env_replace("${FOO}", &env), "bar");
    assert_eq!(env_replace("pre-${FOO}-post", &env), "pre-bar-post");
    assert_eq!(env_replace("${MISSING}", &env), "${MISSING}");
    assert_eq!(env_replace("${MISSING?}", &env), "");
    assert_eq!(env_replace("${EMPTY}", &env), "");
    assert_eq!(env_replace(r"\${FOO}", &env), "${FOO}");
    assert_eq!(env_replace(r"\\${FOO}", &env), r"\bar");
    assert_eq!(env_replace(r"\\\${FOO}", &env), r"\${FOO}");
}

#[test]
fn npmrc_ini_handles_quotes_comments_arrays_and_sections() {
    let mut env = BTreeMap::new();
    env.insert("STRAT".to_owned(), "hoisted".to_owned());
    let rc = r#"
            # leading comment
            ; semicolon comment
            install-strategy = "${STRAT}"
            omit[] = dev ; inline comment
            omit[] = optional # hash comment
            ignore-scripts
"#;
    let rc = format!("{rc}[ignored-section]\ninstall-strategy = linked\n");
    let layer = parse_npmrc_layer(&rc, &env);
    assert_eq!(
        layer.install_strategy,
        Some(ConfigValue::Valid(InstallStrategy::Hoisted))
    );
    assert_eq!(
        layer.omit,
        Some(ConfigValue::Valid(vec![OmitType::Dev, OmitType::Optional]))
    );
    assert_eq!(layer.ignore_scripts, Some(ConfigValue::Valid(true)));
    let omit = |src: &str| parse_npmrc_layer(src, &BTreeMap::new()).omit;
    assert_eq!(
        omit("omit[]=dev\n[omit]\n1=optional\n"),
        Some(ConfigValue::Valid(vec![OmitType::Dev, OmitType::Optional]))
    );
    assert!(matches!(
        omit("omit[]=dev\n[omit]\n2=optional\n"),
        Some(ConfigValue::Invalid { .. })
    ));
}

#[test]
fn npmrc_top_level_keys_match_npm_ini_decode() {
    for (src, want) in [
        ("  [s]\n  a = 1\n", &["[s]", "a"][..]),
        ("[one.two]\nx=1\n[three]\ny=2\n", &["three", "one"]),
        ("[one\\.two]\nx=1\n", &["one.two"]),
        ("b=1\n10=x\n2=y\na=2\n", &["2", "10", "b", "a"]),
        ("a.b=null\nc=1\n", &["c", "a"]),
    ] {
        let decoded = ini_decode(src);
        assert_eq!(decoded.error, None, "{src:?}");
        assert_eq!(decoded.keys(), want.to_vec(), "{src:?}");
    }

    for src in [
        "registry=https://example.test/\n[registry.mirror]\nk=1\n",
        "a=null\n[a.b]\n",
        "[a]\nb=null\n[a.b.c]\n",
    ] {
        assert!(
            parse_npmrc_layer(src, &BTreeMap::new())
                .read_error
                .is_some(),
            "{src:?}"
        );
    }
    let ok = parse_npmrc_layer("[a]\nx=null\n[a.b.c]\n", &BTreeMap::new());
    assert!(ok.read_error.is_none());

    let cfg = NpmConfig::from_sources(
        None,
        None,
        Some("a=null\n[a.b]\n"),
        &BTreeMap::new(),
        test_platform(),
    );
    assert!(matches!(
        flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci),
        Err(IneligibleReason::ConfigReadError { .. })
    ));
}

#[test]
fn conflicting_strict_npmrc_env_aliases_follow_process_env_order_on_npm_12() {
    let map = |vars: [(&str, &str); 2]| -> BTreeMap<String, String> {
        vars.into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    let ordered = |vars: [(&str, &str); 2]| {
        collect_env(vars.into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())))
    };
    let flatten = |env: &BTreeMap<String, String>, rc: &str| {
        let cfg = NpmConfig::from_sources(None, None, Some(rc), env, test_platform())
            .with_npm_version("12.2.3");
        flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci)
    };
    let unordered = map([
        ("npm_config_strict_npmrc", "false"),
        ("NPM_CONFIG_STRICT_NPMRC", "true"),
    ]);
    assert!(matches!(
        flatten(&unordered, "some-unknown-key=1\n"),
        Err(IneligibleReason::InvalidConfig { ref key, .. }) if key == "strict-npmrc"
    ));
    assert!(flatten(&unordered, "registry=https://registry.npmjs.org/\n").is_ok());

    let last_true = ordered([
        ("npm_config_strict_npmrc", "false"),
        ("NPM_CONFIG_STRICT_NPMRC", "true"),
    ]);
    assert!(matches!(
        flatten(&last_true, "some-unknown-key=1\n"),
        Err(IneligibleReason::UnsupportedConfigOption { ref key, .. }) if key == "strict-npmrc"
    ));
    let last_false = ordered([
        ("NPM_CONFIG_STRICT_NPMRC", "true"),
        ("npm_config_strict_npmrc", "false"),
    ]);
    let warnings: Vec<String> = flatten(&last_false, "some-unknown-key=1\n")
        .unwrap()
        .config_warnings
        .into_iter()
        .map(|w| w.key)
        .collect();
    assert_eq!(warnings, ["some-unknown-key"]);
}
