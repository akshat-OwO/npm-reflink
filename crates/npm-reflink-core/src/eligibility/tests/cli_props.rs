use proptest::prelude::*;

use super::*;

fn supported_value_flag() -> impl Strategy<Value = (&'static str, &'static str)> {
    prop_oneof![
        prop::sample::select(&["dev", "optional", "peer"]).prop_map(|v| ("--omit", v)),
        prop::sample::select(&["prod", "dev", "optional", "peer"]).prop_map(|v| ("--include", v)),
        prop::sample::select(&[
            "silent", "error", "warn", "notice", "http", "info", "verbose", "silly"
        ])
        .prop_map(|v| ("--loglevel", v)),
        prop::sample::select(&["hoisted", "linked", "nested", "shallow"])
            .prop_map(|v| ("--install-strategy", v)),
    ]
}

fn pre_command_value_flag() -> impl Strategy<Value = (String, String)> {
    prop_oneof![
        supported_value_flag().prop_map(|(k, v)| (k.to_owned(), v.to_owned())),
        "/?[a-z][a-z0-9_./-]{0,12}".prop_map(|v| ("--cache".to_owned(), v)),
        "/?[a-z][a-z0-9_./-]{0,12}".prop_map(|v| ("--prefix".to_owned(), v)),
    ]
}

proptest! {
    #[test]
    fn split_npm_argv_recovers_command_past_pre_command_value_flags(
        major in prop::sample::select(&[10u32, 11, 12]),
        pre in prop::collection::vec((pre_command_value_flag(), any::<bool>()), 0..6),
        cmd in prop::sample::select(&["ci", "install"]),
        post in prop::collection::vec(supported_value_flag(), 0..4),
    ) {
        let mut argv = Vec::new();
        for ((k, v), eq) in pre {
            if eq {
                argv.push(format!("{k}={v}"));
            } else {
                argv.push(k);
                argv.push(v);
            }
        }
        argv.push(cmd.to_owned());
        for (k, v) in post {
            argv.push(k.to_owned());
            argv.push(v.to_owned());
        }

        let mut sink = AllReasons::default();
        let (got_cmd, _) = split_npm_argv_in(&mut sink, &argv, || Some(major))
            .expect("command recovery should succeed");
        prop_assert_eq!(got_cmd, cmd);
    }

    #[test]
    fn space_and_equals_forms_produce_equivalent_cli_layers(
        flags in prop::collection::vec(supported_value_flag(), 0..10),
    ) {
        let mut spaced = Vec::new();
        let mut eq_form = Vec::new();
        for (k, v) in flags {
            spaced.push(k.to_owned());
            spaced.push(v.to_owned());
            eq_form.push(format!("{k}={v}"));
        }
        let spaced_refs: Vec<&str> = spaced.iter().map(String::as_str).collect();
        let eq_refs: Vec<&str> = eq_form.iter().map(String::as_str).collect();

        let layer_spaced = parse_cli_flags(&spaced_refs).expect("valid flags must parse");
        let layer_eq = parse_cli_flags(&eq_refs).expect("valid equals flags must parse");

        prop_assert_eq!(layer_spaced.omit, layer_eq.omit);
        prop_assert_eq!(layer_spaced.include, layer_eq.include);
        prop_assert_eq!(layer_spaced.loglevel, layer_eq.loglevel);
        prop_assert_eq!(layer_spaced.install_strategy, layer_eq.install_strategy);
    }
}
