use super::*;

type Split = Result<(String, Vec<String>), IneligibleReason>;

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn split_ok(cmd: &str, rest: &[&str]) -> Split {
    Ok((cmd.to_owned(), owned(rest)))
}

fn unsupported(flag: &str) -> IneligibleReason {
    IneligibleReason::UnsupportedFlag {
        flag: flag.to_owned(),
    }
}

fn split_both(args: &[&str]) -> (Split, Split, Vec<IneligibleReason>) {
    let argv = owned(args);
    let first = split_npm_argv(&argv);
    let mut all = AllReasons::default();
    let collected = split_npm_argv_in(&mut all, &argv, || Some(11)).map(|(c, a)| (c, a.args));
    (first, collected, all.reasons)
}

#[test]
fn split_npm_argv_recovers_the_command_npm_runs_after_an_unsupported_flag() {
    let cases: &[(&[&str], Split, &[&str])] = &[
        (
            &["--reg", "https://r.example", "ci"],
            split_ok("ci", &[]),
            &["--reg"],
        ),
        (&["-gC", "/x", "ci"], split_ok("ci", &[]), &["-gC"]),
        (
            &["--regis", "https://r.example", "ci"],
            split_ok("ci", &[]),
            &["--regis"],
        ),
        (
            &["--cach", "/x", "ci"],
            split_ok("/x", &["ci"]),
            &["--cach"],
        ),
        (
            &["--no-cache", "/x", "ci"],
            split_ok("/x", &["ci"]),
            &["--no-cache"],
        ),
        (&["--cache", "-g", "ci"], split_ok("ci", &[]), &["--cache"]),
        (
            &["--json", "--", "ci", "--global"],
            split_ok("ci", &["--", "--global"]),
            &["--json"],
        ),
        (
            &[
                "--cache",
                "/x",
                "--loglevel",
                "warn",
                "-g",
                "ci",
                "--offline",
            ],
            split_ok("ci", &["--loglevel=warn", "--offline"]),
            &["--cache", "-g"],
        ),
        (
            &["--cache", "ci"],
            Err(unsupported("--cache")),
            &["--cache"],
        ),
    ];
    for (args, collected_want, reported) in cases {
        let (first, collected, reasons) = split_both(args);
        assert_eq!(first, Err(unsupported(reported[0])), "{args:?}");
        assert_eq!(&collected, collected_want, "{args:?}");
        let reported: Vec<_> = reported.iter().map(|f| unsupported(f)).collect();
        assert_eq!(reasons, reported, "{args:?}");
    }
}

#[test]
fn split_npm_argv_without_an_unsupported_flag_is_the_same_in_both_modes() {
    let cases: &[(&[&str], Split)] = &[
        (&["ci"], split_ok("ci", &[])),
        (
            &["--offline", "ci", "--no-audit"],
            split_ok("ci", &["--offline", "--no-audit"]),
        ),
        (
            &["--loglevel", "warn", "ci"],
            split_ok("ci", &["--loglevel", "warn"]),
        ),
        (&["-s", "ci"], split_ok("ci", &["-s"])),
        (
            &["ci", "--", "--global"],
            split_ok("ci", &["--", "--global"]),
        ),
        (&["ci", "--global"], split_ok("ci", &["--global"])),
        (&["--", "ci"], Err(IneligibleReason::MissingCommand)),
        (&[], Err(IneligibleReason::MissingCommand)),
    ];
    for (args, want) in cases {
        let (first, collected, reasons) = split_both(args);
        assert_eq!(&first, want, "{args:?}");
        assert_eq!(&collected, want, "{args:?}");
        assert!(reasons.is_empty(), "{args:?}");
    }
}

fn invalid(flag: &str, value: &str) -> IneligibleReason {
    let detail = if flag.starts_with("--no-") {
        "negated flag does not accept a value"
    } else if value.is_empty() {
        "missing flag value"
    } else if flag == "--loglevel" {
        return IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: value.to_owned(),
            detail: format!("expected one of: {}", VALID_LOGLEVELS.join(", ")),
        };
    } else {
        "expected `true` or `false`"
    };
    IneligibleReason::InvalidFlagValue {
        flag: flag.to_owned(),
        value: value.to_owned(),
        detail: detail.to_owned(),
    }
}

fn positional(args: &[&str]) -> IneligibleReason {
    IneligibleReason::PositionalArguments { args: owned(args) }
}

fn read_cli(
    major: u32,
    args: &[&str],
) -> (
    Option<IneligibleReason>,
    Vec<IneligibleReason>,
    Option<Vec<String>>,
) {
    let policy_keys = defines_script_policy_keys(Some(major), None);
    let first = parse_cli_flags_in(
        &mut FirstReason,
        &mut CliArgv::plain(args),
        policy_keys,
        Some(major),
    )
    .err();
    let mut all = AllReasons::default();
    let mut cli = CliArgv::plain(args);
    parse_cli_flags_in(&mut all, &mut cli, policy_keys, Some(major))
        .expect("a collecting sink never stops");
    (first, all.reasons, cli.normalized)
}

#[test]
fn parse_cli_flags_reads_like_nopt_after_an_unsupported_flag() {
    type Case<'a> = (&'a [&'a str], Vec<IneligibleReason>, &'a [&'a str]);
    let cases: Vec<Case<'_>> = vec![
        (&["-gC", "/x"], vec![unsupported("-gC")], &[]),
        (
            &["--no-ignore-scripts", "false", "--cache", "/y"],
            vec![unsupported("--cache")],
            &["--ignore-scripts"],
        ),
        (
            &["--cache", "/y", "--audit", "false"],
            vec![unsupported("--cache")],
            &["--no-audit"],
        ),
        (
            &["--cache", "/y", "--loglevel", "warn"],
            vec![unsupported("--cache")],
            &["--loglevel=warn"],
        ),
        (
            &["--cache", "/y", "--loglevel", "--", "x"],
            vec![
                unsupported("--cache"),
                invalid("--loglevel", ""),
                positional(&["x"]),
            ],
            &["--loglevel"],
        ),
        (
            &["--global=foo"],
            vec![unsupported("--global=foo"), positional(&["foo"])],
            &[],
        ),
        (
            &["--cache", "/y", "--strict-allow-scripts=maybe"],
            vec![
                unsupported("--cache"),
                invalid("--strict-allow-scripts", "maybe"),
            ],
            &["--strict-allow-scripts=maybe"],
        ),
        (
            &["--cache", "--strict-allow-scripts"],
            vec![unsupported("--cache")],
            &[],
        ),
        (
            &["--allow-scripts", "dep"],
            vec![unsupported("--allow-scripts")],
            &["--allow-scripts=dep"],
        ),
    ];
    for (args, want, normalized) in cases {
        let (first, all, got_normalized) = read_cli(11, args);
        assert_eq!(first.as_ref(), want.first(), "{args:?}");
        assert_eq!(all, want, "{args:?}");
        assert_eq!(got_normalized, Some(owned(normalized)), "{args:?}");
    }
}

#[test]
fn parse_cli_flags_rescan_keeps_the_command_boundary() {
    for (args, want, normalized) in [
        (
            &["--no-audit", "ci", "false", "--cache", "/y"][..],
            vec![unsupported("--cache"), positional(&["false"])],
            &["--no-audit"][..],
        ),
        (
            &[
                "--loglevel",
                "--",
                "ci",
                "--cache",
                "/y",
                "--strict-allow-scripts",
            ],
            vec![
                invalid("--loglevel", "--"),
                positional(&["--cache", "/y", "--strict-allow-scripts"]),
            ],
            &["--loglevel", "--"],
        ),
        (
            &["--loglevel", "foo=--", "ci", "--cache", "/y", "--offline"],
            vec![invalid("--loglevel", "foo=--"), unsupported("--cache")],
            &["--loglevel", "foo=--", "--offline"],
        ),
        (
            &["ci", "--loglevel", "--", "--cache", "/y"],
            vec![
                invalid("--loglevel", "--"),
                invalid("--loglevel", ""),
                positional(&["--cache", "/y"]),
            ],
            &["--loglevel"],
        ),
    ] {
        let mut all = AllReasons::default();
        let (cmd, rest) = split_npm_argv_in(&mut all, &owned(args), || Some(11)).unwrap();
        assert_eq!(cmd, "ci", "{args:?}");
        assert!(!rest.nopt, "{args:?}");
        let refs: Vec<&str> = rest.args.iter().map(String::as_str).collect();
        let make_cli = || CliArgv {
            args: &refs,
            command_at: rest.command_at,
            nopt: false,
            normalized: None,
        };
        let first = parse_cli_flags_in(&mut FirstReason, &mut make_cli(), true, Some(11)).err();
        let mut cli = make_cli();
        parse_cli_flags_in(&mut all, &mut cli, true, Some(11)).unwrap();
        assert_eq!(first.as_ref(), want.first(), "{args:?}");
        assert_eq!(all.reasons, want, "{args:?}");
        assert_eq!(cli.normalized, Some(owned(normalized)), "{args:?}");
    }
}
