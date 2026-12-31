use proptest::prelude::*;

use super::*;

#[derive(Clone, Debug)]
enum LockfileVerSpec {
    Unset,
    LiteralNull,
    Valid(&'static str),
    DirectInvalid(&'static str),
    Interpolated(String),
}

fn lockfile_ver_spec() -> impl Strategy<Value = LockfileVerSpec> {
    prop_oneof![
        Just(LockfileVerSpec::Unset),
        Just(LockfileVerSpec::LiteralNull),
        prop::sample::select(&["1", "2", "3"]).prop_map(LockfileVerSpec::Valid),
        prop::sample::select(&["0", "4", "bogus"]).prop_map(LockfileVerSpec::DirectInvalid),
        prop::sample::select(&["null", "", "1", "2", "3", "4", "invalid"])
            .prop_map(|v| LockfileVerSpec::Interpolated((*v).to_owned())),
    ]
}

fn render_lockfile_layer(
    spec: &LockfileVerSpec,
    var: &str,
    env: &mut BTreeMap<String, String>,
) -> Option<String> {
    match spec {
        LockfileVerSpec::Unset => None,
        LockfileVerSpec::LiteralNull => Some("lockfile-version = null\n".to_owned()),
        LockfileVerSpec::Valid(v) => Some(format!("lockfile-version = {v}\n")),
        LockfileVerSpec::DirectInvalid(v) => Some(format!("lockfile-version = {v}\n")),
        LockfileVerSpec::Interpolated(v) => {
            env.insert(var.to_owned(), v.clone());
            Some(format!("lockfile-version = ${{{var}}}\n"))
        }
    }
}

fn expected_refused(layers: &[&LockfileVerSpec]) -> Option<String> {
    let mut overrides = 0usize;
    for spec in layers.iter().rev() {
        match spec {
            LockfileVerSpec::Unset => continue,
            LockfileVerSpec::LiteralNull => {
                overrides += 1;
            }
            LockfileVerSpec::Valid(_) => {
                overrides += 1;
            }
            LockfileVerSpec::DirectInvalid(v) => return Some((*v).to_owned()),
            LockfileVerSpec::Interpolated(v) => {
                match v.as_str() {
                    "1" | "2" | "3" => {}
                    "null" if overrides > 0 => {}
                    other => return Some(other.to_owned()),
                }
                overrides += 1;
            }
        }
    }
    None
}

proptest! {
    #[test]
    fn env_replace_interpolation_and_escaping_invariants(
        var in "[A-Z][A-Z0-9_]{0,10}",
        prefix in "[a-z0-9_/-]{0,10}",
        suffix in "[a-z0-9_/-]{0,10}",
        val in "[a-z0-9_./:-]{0,12}",
    ) {
        let mut env = BTreeMap::new();
        let expr = format!("{prefix}${{{var}}}{suffix}");
        let opt_expr = format!("{prefix}${{{var}?}}{suffix}");
        let escaped = format!("{prefix}\\${{{var}}}{suffix}");
        let double_bs = format!("{prefix}\\\\${{{var}}}{suffix}");

        prop_assert_eq!(env_replace(&expr, &env), expr.clone());
        prop_assert_eq!(env_replace(&opt_expr, &env), format!("{prefix}{suffix}"));
        prop_assert_eq!(env_replace(&escaped, &env), format!("{prefix}${{{var}}}{suffix}"));

        env.insert(var.clone(), val.clone());
        prop_assert_eq!(env_replace(&expr, &env), format!("{prefix}{val}{suffix}"));
        prop_assert_eq!(env_replace(&opt_expr, &env), format!("{prefix}{val}{suffix}"));
        prop_assert_eq!(env_replace(&escaped, &env), format!("{prefix}${{{var}}}{suffix}"));
        prop_assert_eq!(
            env_replace(&double_bs, &env),
            format!("{prefix}\\{val}{suffix}")
        );
    }

    #[test]
    fn lockfile_version_interpolation_matches_precedence_rules(
        global in lockfile_ver_spec(),
        user in lockfile_ver_spec(),
        project in lockfile_ver_spec(),
    ) {
        let mut env = BTreeMap::new();
        let g = render_lockfile_layer(&global, "LV_G", &mut env);
        let u = render_lockfile_layer(&user, "LV_U", &mut env);
        let p = render_lockfile_layer(&project, "LV_P", &mut env);

        let cfg = NpmConfig::from_sources(
            g.as_deref(),
            u.as_deref(),
            p.as_deref(),
            &env,
            test_platform(),
        );
        let eff = flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci)
            .expect("lockfile-version refusal is carried on EffectiveConfig");

        let want = expected_refused(&[&global, &user, &project]);
        prop_assert_eq!(eff.refused_lockfile_version, want);
    }

    #[test]
    fn lower_precedence_invalid_value_is_reported_even_when_shadowed(
        invalid_raw in "[a-z]{3,8}".prop_filter("must not be a valid strategy", |s| {
            !matches!(s.as_str(), "hoisted" | "linked" | "nested" | "shallow")
        }),
        in_global in any::<bool>(),
    ) {
        let bad = format!("install-strategy = {invalid_raw}\n");
        let good = "install-strategy = hoisted\n";
        let (g, u) = if in_global {
            (Some(bad.as_str()), None)
        } else {
            (None, Some(bad.as_str()))
        };
        let cfg = NpmConfig::from_sources(g, u, Some(good), &BTreeMap::new(), test_platform());
        let first = flatten_config(&cfg, &ConfigLayer::default(), InstallCommand::Ci);
        let first_invalid = matches!(
            first,
            Err(IneligibleReason::InvalidConfig { ref key, ref value, .. })
                if key == "install-strategy" && value == &invalid_raw
        );
        prop_assert!(first_invalid, "expected InvalidConfig for {invalid_raw}, got {first:?}");

        let mut all = AllReasons::default();
        let eff = flatten_config_in(&mut all, &cfg, &ConfigLayer::default(), InstallCommand::Ci, false)
            .expect("AllReasons collects instead of stopping");
        prop_assert_eq!(eff.install_strategy, InstallStrategy::Hoisted);
        let collected_invalid = all.reasons.iter().any(|r| matches!(
            r,
            IneligibleReason::InvalidConfig { key, value, .. }
                if key == "install-strategy" && value == &invalid_raw
        ));
        prop_assert!(
            collected_invalid,
            "expected collected InvalidConfig for {invalid_raw}, got {:?}",
            all.reasons
        );
    }

    #[test]
    fn ini_decode_and_parse_npmrc_never_panic_on_arbitrary_input(
        raw in "[a-zA-Z0-9_\\-\\.=\\[\\]\\\\;#'\"${}? \t\r\n]{0,120}",
    ) {
        let env = BTreeMap::from([("X".to_owned(), "null".to_owned())]);
        let _ = ini_decode(&raw);
        let _ = parse_npmrc_layer(&raw, &env);
    }

    #[test]
    fn contained_relpath_validation_rejects_escapes_and_accepts_safe_paths(
        segments in prop::collection::vec("[a-z0-9_.-]{1,8}", 1..8),
    ) {
        let raw = segments.join("/");
        let mut depth: isize = 0;
        let mut escaped = false;
        for seg in &segments {
            match seg.as_str() {
                "" | "." => {}
                ".." => {
                    depth -= 1;
                    if depth < 0 {
                        escaped = true;
                        break;
                    }
                }
                _ => depth += 1,
            }
        }
        let res = validate_contained_relpath(&raw, &raw);
        if escaped || depth == 0 {
            prop_assert!(res.is_err(), "expected escape/root `{raw}` to be rejected");
        } else {
            prop_assert!(res.is_ok(), "expected safe path `{raw}` to be accepted: {res:?}");
            let normalized = normalize_relpath(&raw);
            prop_assert!(!normalized.is_empty());
            prop_assert!(!normalized.split('/').any(|s| s == ".." || s == "."));
        }
    }
}
