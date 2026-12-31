use super::*;

pub(in crate::eligibility) const VALID_LOGLEVELS: &[&str] = &[
    "silent", "error", "warn", "notice", "http", "info", "verbose", "silly",
];

pub(in crate::eligibility) struct CliArgv<'a> {
    pub(in crate::eligibility) args: &'a [&'a str],
    pub(in crate::eligibility) command_at: usize,
    pub(in crate::eligibility) nopt: bool,
    pub(in crate::eligibility) normalized: Option<Vec<String>>,
}

impl<'a> CliArgv<'a> {
    pub(in crate::eligibility) fn plain(args: &'a [&'a str]) -> Self {
        Self {
            args,
            command_at: 0,
            nopt: false,
            normalized: None,
        }
    }
}

#[derive(Default)]
pub(super) struct CliFlagState {
    pub(in crate::eligibility) layer: ConfigLayer,
    pub(super) omit_vals: Vec<OmitType>,
    pub(super) include_vals: Vec<IncludeType>,
    pub(super) saw_omit: bool,
    pub(super) saw_include: bool,
    pub(super) positionals: Vec<String>,
}

pub(in crate::eligibility) fn parse_cli_flags_in<S: ReasonSink>(
    sink: &mut S,
    cli: &mut CliArgv<'_>,
    policy_keys: bool,
    npm_major: Option<u32>,
) -> Result<ConfigLayer, IneligibleReason> {
    let argv = cli.args;
    let (head, tail) = argv.split_at(cli.command_at.min(argv.len()));
    let mut state = CliFlagState::default();
    let mut deferring = Deferring {
        sink,
        reported: false,
        held: Vec::new(),
    };
    read_cli_flags_allowlist(&mut deferring, &mut state, head, policy_keys, false)?;
    deferring.flush()?;
    let rescan = if cli.nopt {
        true
    } else if read_cli_flags_allowlist(&mut deferring, &mut state, tail, policy_keys, true)? {
        state = CliFlagState::default();
        read_cli_flags_allowlist(
            &mut AllReasons::default(),
            &mut state,
            head,
            policy_keys,
            false,
        )?;
        deferring.held.clear();
        true
    } else {
        deferring.flush()?;
        false
    };
    let sink = deferring.sink;
    if rescan {
        let normalized: Vec<String> = head.iter().map(|a| (*a).to_owned()).collect();
        let ends_options = |a: &&str| {
            let value = match a.split_once('=') {
                Some((_, v)) if a.starts_with('-') => v,
                _ => *a,
            };
            value.len() >= 2 && value.bytes().all(|b| b == b'-')
        };
        if head.iter().any(ends_options) {
            state
                .positionals
                .extend(tail.iter().map(|a| (*a).to_owned()));
            cli.normalized = Some(normalized);
        } else {
            let mut normalized = normalized;
            read_cli_flags_nopt(
                sink,
                &mut state,
                &mut normalized,
                tail,
                policy_keys,
                npm_major,
            )?;
            cli.normalized = Some(normalized);
        }
    }

    let CliFlagState {
        mut layer,
        omit_vals,
        include_vals,
        saw_omit,
        saw_include,
        positionals,
    } = state;
    if !positionals.is_empty() {
        sink.report(IneligibleReason::PositionalArguments { args: positionals })?;
    }
    if saw_omit {
        layer.omit = Some(ConfigValue::Valid(omit_vals));
    }
    if saw_include {
        layer.include = Some(ConfigValue::Valid(include_vals));
    }

    Ok(layer)
}

struct Deferring<'s, S> {
    pub(in crate::eligibility) sink: &'s mut S,
    pub(in crate::eligibility) reported: bool,
    held: Vec<IneligibleReason>,
}

impl<S: ReasonSink> Deferring<'_, S> {
    fn flush(&mut self) -> Result<(), IneligibleReason> {
        for reason in std::mem::take(&mut self.held) {
            self.sink.report(reason)?;
        }
        Ok(())
    }
}

impl<S: ReasonSink> ReasonSink for Deferring<'_, S> {
    const STOPS_AT_FIRST: bool = S::STOPS_AT_FIRST;

    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        if self.reported {
            self.held.push(reason);
            Ok(())
        } else {
            self.reported = true;
            self.sink.report(reason)
        }
    }
}

fn read_cli_flags_allowlist<S: ReasonSink>(
    sink: &mut S,
    state: &mut CliFlagState,
    argv: &[&str],
    policy_keys: bool,
    switch: bool,
) -> Result<bool, IneligibleReason> {
    let mut end_of_opts = false;
    let mut idx = 0usize;
    while idx < argv.len() {
        let arg = argv[idx];
        idx += 1;

        if end_of_opts {
            state.positionals.push(arg.to_owned());
            continue;
        }

        if arg == "--" {
            end_of_opts = true;
            continue;
        }

        if !arg.starts_with('-') || arg == "-" {
            state.positionals.push(arg.to_owned());
            continue;
        }

        if let Err(reason) = apply_cli_flag(state, arg, argv, &mut idx, policy_keys) {
            let unsupported = matches!(reason, IneligibleReason::UnsupportedFlag { .. });
            sink.report(reason)?;
            if switch && unsupported {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn read_cli_flags_nopt<S: ReasonSink>(
    sink: &mut S,
    state: &mut CliFlagState,
    normalized: &mut Vec<String>,
    argv: &[&str],
    policy_keys: bool,
    npm_major: Option<u32>,
) -> Result<(), IneligibleReason> {
    let owned: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    let mut scanner = nopt::Scanner::new(nopt::NoptTables::for_npm_major(npm_major), &owned);
    let mut last_origin = None;
    let mut eq_origin = None;
    while let Some(item) = scanner.next_item() {
        match item {
            nopt::Item::EndOfOptions { origin } => {
                if let Some(&raw) = argv.get(origin)
                    && raw != "--"
                    && raw.bytes().all(|b| b == b'-')
                {
                    sink.report(IneligibleReason::UnsupportedFlag {
                        flag: raw.to_owned(),
                    })?;
                }
                state.positionals.extend(scanner.into_rest());
                break;
            }
            nopt::Item::Positional(token) => {
                if eq_origin != Some(token.origin) {
                    state.positionals.push(token.text);
                }
            }
            nopt::Item::Option { origin, value, .. } => {
                if last_origin == Some(origin) {
                    continue;
                }
                last_origin = Some(origin);
                let Some(&raw) = argv.get(origin) else {
                    continue;
                };
                let value = value.filter(|v| v.origin != origin).map(|v| v.text);
                let name = raw.split_once('=').map_or(raw, |(k, _)| k);
                let allowlisted = is_known_pre_command_bool_or_eq_flag(raw)
                    || (!policy_keys && is_npm10_ignored_policy_flag(name));
                if !allowlisted {
                    sink.report(IneligibleReason::UnsupportedFlag {
                        flag: raw.to_owned(),
                    })?;
                    if policy_keys && name == "--allow-scripts" {
                        let val = raw.split_once('=').map(|(_, v)| v.to_owned()).or(value);
                        normalized.push(format!("--allow-scripts={}", val.unwrap_or_default()));
                    }
                    continue;
                }
                let flag = if raw.contains('=') {
                    eq_origin = Some(origin);
                    raw.to_owned()
                } else {
                    match value {
                        Some(v)
                            if matches!(
                                raw,
                                "--loglevel" | "--omit" | "--include" | "--install-strategy"
                            ) =>
                        {
                            format!("{raw}={v}")
                        }
                        Some(v) => {
                            effective_bool_flag(raw, &v).unwrap_or_else(|| format!("{raw}={v}"))
                        }
                        None => raw.to_owned(),
                    }
                };
                if let Err(reason) = apply_cli_flag(state, &flag, &[], &mut 0, policy_keys) {
                    sink.report(reason)?;
                }
                normalized.push(flag);
            }
        }
    }
    Ok(())
}

fn is_npm10_ignored_policy_flag(name: &str) -> bool {
    let Some(key) = name.strip_prefix("--") else {
        return false;
    };
    matches!(
        key.strip_prefix("no-").unwrap_or(key),
        "strict-allow-scripts"
            | "dangerously-allow-all-scripts"
            | "allow-scripts"
            | "allow-scripts-pending"
            | "allow-scripts-pin"
    )
}
