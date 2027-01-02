use super::*;

pub(super) fn apply_cli_flag<'a>(
    state: &mut CliFlagState,
    arg: &'a str,
    argv: &[&'a str],
    idx: &mut usize,
    policy_keys: bool,
) -> Result<(), IneligibleReason> {
    match arg {
        "-s" | "--silent" => {
            state.layer.loglevel = Some(ConfigValue::Valid("silent".to_owned()));
            state.layer.note_raw_key("loglevel");
            return Ok(());
        }
        "-q" | "--quiet" => {
            state.layer.loglevel = Some(ConfigValue::Valid("warn".to_owned()));
            state.layer.note_raw_key("loglevel");
            return Ok(());
        }
        _ => {}
    }

    let (flag, eq_val) = match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    };

    if !policy_keys {
        match flag {
            "--strict-allow-scripts"
            | "--dangerously-allow-all-scripts"
            | "--allow-scripts"
            | "--allow-scripts-pending"
            | "--allow-scripts-pin" => {
                return match eq_val {
                    Some(v) if v.len() >= 2 && v.bytes().all(|b| b == b'-') => {
                        Err(IneligibleReason::InvalidFlagValue {
                            flag: flag.to_owned(),
                            value: v.to_owned(),
                            detail: "npm 10 reads this value as the end of its options".to_owned(),
                        })
                    }
                    _ => {
                        state.layer.note_raw_key(&flag[2..]);
                        Ok(())
                    }
                };
            }
            "--no-strict-allow-scripts"
            | "--no-dangerously-allow-all-scripts"
            | "--no-allow-scripts"
            | "--no-allow-scripts-pending"
            | "--no-allow-scripts-pin" => {
                return match eq_val {
                    None | Some("true" | "false") => {
                        state.layer.note_raw_key(&flag[5..]);
                        Ok(())
                    }
                    Some(_) => reject_eq_val(flag, eq_val),
                };
            }
            _ => {}
        }
    }

    apply_cli_flag_body(state, arg, flag, eq_val, argv, idx)?;
    if let Some(key) = flag.strip_prefix("--") {
        let key = key.strip_prefix("no-").unwrap_or(key);
        state.layer.note_raw_key(key);
    }
    Ok(())
}

fn apply_cli_flag_body<'a>(
    state: &mut CliFlagState,
    arg: &'a str,
    flag: &'a str,
    eq_val: Option<&'a str>,
    argv: &[&'a str],
    idx: &mut usize,
) -> Result<(), IneligibleReason> {
    match flag {
        "--ignore-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.ignore_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-ignore-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.ignore_scripts = Some(ConfigValue::Valid(false));
        }
        "--rebuild-bundle" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.rebuild_bundle = Some(ConfigValue::Valid(val));
        }
        "--no-rebuild-bundle" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.rebuild_bundle = Some(ConfigValue::Valid(false));
        }
        "--legacy-peer-deps" => {
            if matches!(eq_val, Some("")) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: String::new(),
                    detail: "expected `true` or `false`".to_owned(),
                });
            }
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.legacy_peer_deps = Some(ConfigValue::Valid(val));
        }
        "--no-legacy-peer-deps" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.legacy_peer_deps = Some(ConfigValue::Valid(false));
        }
        "--engine-strict" => {
            if matches!(eq_val, Some("")) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: String::new(),
                    detail: "expected `true` or `false`".to_owned(),
                });
            }
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.engine_strict = Some(ConfigValue::Valid(val));
        }
        "--no-engine-strict" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.engine_strict = Some(ConfigValue::Valid(false));
        }
        "--no-audit" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.audit = Some(false);
        }
        "--audit" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
            state.layer.audit = Some(false);
        }
        "--no-fund" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.fund = Some(false);
        }
        "--fund" => {
            state.layer.fund = Some(parse_cli_bool(flag, eq_val, true)?);
        }
        "--no-save" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.save = Some(ConfigValue::Valid(false));
        }
        "--format-package-lock" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.format_package_lock = Some(ConfigValue::Valid(val));
        }
        "--no-format-package-lock" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.format_package_lock = Some(ConfigValue::Valid(false));
        }
        "--save" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
            state.layer.save = Some(ConfigValue::Valid(false));
        }
        "--no-progress" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.progress = Some(false);
        }
        "--progress" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            if val {
                return Err(IneligibleReason::UnsupportedFlag {
                    flag: arg.to_owned(),
                });
            }
        }
        "--timing" => {
            state.layer.timing = Some(parse_cli_bool(flag, eq_val, true)?);
        }
        "--no-timing" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.timing = Some(false);
        }
        "--offline" => {
            let offline = parse_cli_bool(flag, eq_val, true)?;
            state.layer.set_offline(offline);
        }
        "--no-offline" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.set_offline(false);
        }
        "--prefer-online" | "--prefer-offline" => {
            let _ = parse_cli_bool(flag, eq_val, true)?;
        }
        "--no-prefer-online" | "--no-prefer-offline" => {
            reject_eq_val(flag, eq_val)?;
        }
        "--foreground-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.foreground_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-foreground-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.foreground_scripts = Some(ConfigValue::Valid(false));
        }
        "--strict-allow-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.strict_allow_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-strict-allow-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.strict_allow_scripts = Some(ConfigValue::Valid(false));
        }
        "--dangerously-allow-all-scripts" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.dangerously_allow_all_scripts = Some(ConfigValue::Valid(val));
        }
        "--no-dangerously-allow-all-scripts" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.dangerously_allow_all_scripts = Some(ConfigValue::Valid(false));
        }
        "--production" => {
            let val = parse_cli_bool(flag, eq_val, true)?;
            state.layer.production = Some(ConfigValue::Valid(Some(val)));
        }
        "--no-production" => {
            reject_eq_val(flag, eq_val)?;
            state.layer.production = Some(ConfigValue::Valid(Some(false)));
        }
        "--loglevel" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            if !VALID_LOGLEVELS.contains(&val) {
                return Err(IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: format!("expected one of: {}", VALID_LOGLEVELS.join(", ")),
                });
            }
            state.layer.loglevel = Some(ConfigValue::Valid(val.to_owned()));
        }
        "--omit" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                OmitType::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: dev, optional, peer".to_owned(),
                })?;
            state.saw_omit = true;
            state.omit_vals.push(parsed);
        }
        "--include" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                IncludeType::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: prod, dev, optional, peer".to_owned(),
                })?;
            state.saw_include = true;
            state.include_vals.push(parsed);
        }
        "--install-strategy" => {
            let val = take_cli_value(flag, eq_val, argv, idx)?;
            let parsed =
                InstallStrategy::parse(val).ok_or_else(|| IneligibleReason::InvalidFlagValue {
                    flag: flag.to_owned(),
                    value: val.to_owned(),
                    detail: "expected one of: hoisted, nested, shallow, linked".to_owned(),
                })?;
            state.layer.install_strategy = Some(ConfigValue::Valid(parsed));
        }
        _ => {
            return Err(IneligibleReason::UnsupportedFlag {
                flag: arg.to_owned(),
            });
        }
    }
    Ok(())
}

pub(in crate::eligibility) fn parse_cli_bool(
    flag: &str,
    eq_val: Option<&str>,
    bare_default: bool,
) -> Result<bool, IneligibleReason> {
    match eq_val {
        None | Some("") => Ok(bare_default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: other.to_owned(),
            detail: "expected `true` or `false`".to_owned(),
        }),
    }
}

fn reject_eq_val(flag: &str, eq_val: Option<&str>) -> Result<(), IneligibleReason> {
    if let Some(val) = eq_val {
        return Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: val.to_owned(),
            detail: "negated flag does not accept a value".to_owned(),
        });
    }
    Ok(())
}

fn take_cli_value<'a>(
    flag: &str,
    eq_val: Option<&'a str>,
    argv: &[&'a str],
    idx: &mut usize,
) -> Result<&'a str, IneligibleReason> {
    if let Some(val) = eq_val {
        if val.is_empty() {
            return Err(IneligibleReason::InvalidFlagValue {
                flag: flag.to_owned(),
                value: String::new(),
                detail: "flag requires a non-empty value".to_owned(),
            });
        }
        return Ok(val);
    }
    let Some(&next) = argv.get(*idx) else {
        return Err(IneligibleReason::InvalidFlagValue {
            flag: flag.to_owned(),
            value: String::new(),
            detail: "missing flag value".to_owned(),
        });
    };
    *idx += 1;
    Ok(next)
}
