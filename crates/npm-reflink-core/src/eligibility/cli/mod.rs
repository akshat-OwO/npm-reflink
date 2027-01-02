use super::*;

pub fn split_npm_argv(raw_argv: &[String]) -> Result<(String, Vec<String>), IneligibleReason> {
    split_npm_argv_in(&mut FirstReason, raw_argv, || None).map(|(cmd, args)| (cmd, args.args))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CommandArgs {
    pub(super) args: Vec<String>,
    pub(super) command_at: usize,
    pub(super) nopt: bool,
}

pub(super) fn split_npm_argv_in<S: ReasonSink>(
    sink: &mut S,
    raw_argv: &[String],
    npm_major: impl FnOnce() -> Option<u32>,
) -> Result<(String, CommandArgs), IneligibleReason> {
    let mut command: Option<String> = None;
    let mut rest: Vec<String> = Vec::with_capacity(raw_argv.len());
    let mut command_at = 0usize;
    let mut idx = 0usize;

    while idx < raw_argv.len() {
        let arg = &raw_argv[idx];
        if command.is_some() {
            rest.push(arg.clone());
            idx += 1;
            continue;
        }

        if arg == "--" {
            return Err(IneligibleReason::MissingCommand);
        }

        if arg.starts_with('-') {
            if matches!(
                arg.as_str(),
                "--loglevel" | "--omit" | "--include" | "--install-strategy"
            ) {
                rest.push(arg.clone());
                if let Some(val) = raw_argv.get(idx + 1) {
                    rest.push(val.clone());
                    idx += 2;
                } else {
                    idx += 1;
                }
            } else {
                if !is_known_pre_command_bool_or_eq_flag(arg) {
                    sink.report(IneligibleReason::UnsupportedFlag { flag: arg.clone() })?;
                    let first = IneligibleReason::UnsupportedFlag { flag: arg.clone() };
                    let raw_rest = raw_argv.get(idx..).unwrap_or_default();
                    return recover_npm_command(sink, raw_rest, rest, first, npm_major());
                }
                rest.push(arg.clone());
                idx += 1;
            }
        } else {
            command = Some(arg.clone());
            command_at = rest.len();
            idx += 1;
        }
    }

    let Some(cmd) = command else {
        return Err(IneligibleReason::MissingCommand);
    };

    Ok((
        cmd,
        CommandArgs {
            args: rest,
            command_at,
            nopt: false,
        },
    ))
}

fn recover_npm_command<S: ReasonSink>(
    sink: &mut S,
    raw_rest: &[String],
    mut rest: Vec<String>,
    first: IneligibleReason,
    npm_major: Option<u32>,
) -> Result<(String, CommandArgs), IneligibleReason> {
    let mut scanner = nopt::Scanner::new(nopt::NoptTables::for_npm_major(npm_major), raw_rest);
    let mut last_origin = 0usize;
    loop {
        match scanner.next_item() {
            None => return Err(first),
            Some(nopt::Item::EndOfOptions { .. }) => {
                let mut positionals = scanner.into_rest().into_iter();
                let Some(cmd) = positionals.next() else {
                    return Err(first);
                };
                let command_at = rest.len();
                rest.push("--".to_owned());
                rest.extend(positionals);
                return Ok((
                    cmd,
                    CommandArgs {
                        args: rest,
                        command_at,
                        nopt: true,
                    },
                ));
            }
            Some(nopt::Item::Positional(token)) => {
                let command_at = rest.len();
                rest.extend(scanner.into_rest());
                return Ok((
                    token.text,
                    CommandArgs {
                        args: rest,
                        command_at,
                        nopt: true,
                    },
                ));
            }
            Some(nopt::Item::Option { origin, value, .. }) => {
                if origin == last_origin {
                    continue;
                }
                last_origin = origin;
                let Some(raw) = raw_rest.get(origin) else {
                    continue;
                };
                if is_known_pre_command_bool_or_eq_flag(raw) {
                    match value.filter(|v| v.origin != origin) {
                        Some(value) => rest.push(
                            effective_bool_flag(raw, &value.text)
                                .unwrap_or_else(|| format!("{raw}={}", value.text)),
                        ),
                        None => rest.push(raw.clone()),
                    }
                } else {
                    sink.report(IneligibleReason::UnsupportedFlag { flag: raw.clone() })?;
                }
            }
        }
    }
}

pub(super) fn effective_bool_flag(raw: &str, value: &str) -> Option<String> {
    let on = match value {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    let key = raw.strip_prefix("--")?;
    let (base, negated) = key
        .strip_prefix("no-")
        .map_or((key, false), |base| (base, true));
    if matches!(base, "loglevel" | "omit" | "include" | "install-strategy") {
        return None;
    }
    let flag = if on != negated {
        format!("--{base}")
    } else {
        format!("--no-{base}")
    };
    is_known_pre_command_bool_or_eq_flag(&flag).then_some(flag)
}

pub(super) fn is_known_pre_command_bool_or_eq_flag(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(k, _)| k);
    matches!(
        name,
        "--ignore-scripts"
            | "--no-ignore-scripts"
            | "--rebuild-bundle"
            | "--no-rebuild-bundle"
            | "--legacy-peer-deps"
            | "--no-legacy-peer-deps"
            | "--engine-strict"
            | "--no-engine-strict"
            | "--no-audit"
            | "--audit"
            | "--no-fund"
            | "--fund"
            | "--prefer-offline"
            | "--no-prefer-offline"
            | "--prefer-online"
            | "--no-prefer-online"
            | "--timing"
            | "--no-timing"
            | "--offline"
            | "--no-offline"
            | "--loglevel"
            | "--silent"
            | "-s"
            | "--quiet"
            | "-q"
            | "--omit"
            | "--include"
            | "--install-strategy"
            | "--production"
            | "--no-production"
            | "--no-save"
            | "--save"
            | "--format-package-lock"
            | "--no-format-package-lock"
            | "--no-progress"
            | "--progress"
            | "--foreground-scripts"
            | "--no-foreground-scripts"
            | "--strict-allow-scripts"
            | "--no-strict-allow-scripts"
            | "--dangerously-allow-all-scripts"
            | "--no-dangerously-allow-all-scripts"
    )
}

mod flags;
pub(super) use flags::*;

mod apply;
pub(super) use apply::*;
