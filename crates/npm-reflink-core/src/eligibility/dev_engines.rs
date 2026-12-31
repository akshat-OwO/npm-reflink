use super::*;

pub(super) fn is_js_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    }
}

const DEV_ENGINES_RECOGNIZED_ENGINES: &[&str] = &["packageManager", "runtime", "cpu", "libc", "os"];
const DEV_ENGINES_RECOGNIZED_PROPS: &[&str] = &["name", "version", "onFail"];
const DEV_ENGINES_RECOGNIZED_ON_FAIL: &[&str] = &["ignore", "warn", "error", "download"];

pub(super) fn check_dev_engines_in<S: ReasonSink>(
    sink: &mut S,
    wanted: &serde_json::Value,
    platform: &Platform,
    host_libc: Option<&str>,
    engine_eval: &mut EngineEvaluator<'_>,
) -> Result<bool, IneligibleReason> {
    let Some(root_map) = wanted.as_object() else {
        sink.report(IneligibleReason::IncompatibleDevEngine {
            engine: String::new(),
            detail: "invalid non-object value for `devEngines`".to_owned(),
        })?;
        return Ok(false);
    };

    let mut npm_warns = false;
    for (engine, raw_entry) in root_map {
        if !DEV_ENGINES_RECOGNIZED_ENGINES.contains(&engine.as_str()) {
            sink.report(IneligibleReason::IncompatibleDevEngine {
                engine: engine.clone(),
                detail: format!("invalid property `devEngines.{engine}`"),
            })?;
            continue;
        }

        let deps: Vec<&serde_json::Value> = match raw_entry.as_array() {
            Some(arr) => arr.iter().collect(),
            None => vec![raw_entry],
        };
        if deps.is_empty() {
            continue;
        }

        let (current_name, current_ver): (
            Option<&str>,
            Option<(String, Option<npm_semver::Version>)>,
        ) = match engine.as_str() {
            "cpu" => (Some(platform.cpu.as_str()), None),
            "libc" => (host_libc, None),
            "os" => (Some(platform.os.as_str()), None),
            "packageManager" => (
                Some("npm"),
                engine_eval
                    .npm_version()
                    .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned())),
            ),
            "runtime" => (
                Some("node"),
                engine_eval
                    .node_version()
                    .map(|(raw, parsed)| (raw.to_owned(), parsed.cloned())),
            ),
            _ => (None, None),
        };

        let mut dep_errors = 0usize;
        let mut first_error_detail: Option<String> = None;
        let mut threw: Option<String> = None;

        for dep in &deps {
            let Some(dep_obj) = dep.as_object() else {
                threw = Some(format!("invalid non-object value for `{engine}`"));
                break;
            };
            if let Some(bad_prop) = dep_obj
                .keys()
                .find(|k| !DEV_ENGINES_RECOGNIZED_PROPS.contains(&k.as_str()))
            {
                threw = Some(format!("invalid property `{bad_prop}` for `{engine}`"));
                break;
            }
            let Some(name_val) = dep_obj.get("name") else {
                threw = Some(format!("missing `name` property for `{engine}`"));
                break;
            };
            let Some(wanted_name) = name_val.as_str() else {
                threw = Some(format!(
                    "invalid non-string value for `name` within `{engine}`"
                ));
                break;
            };
            let Some(cur_name) = current_name.filter(|s| !s.is_empty()) else {
                threw = Some(format!("unable to determine `name` for `{engine}`"));
                break;
            };
            if let Some(on_fail_val) = dep_obj.get("onFail") {
                let Some(on_fail) = on_fail_val.as_str() else {
                    threw = Some(format!(
                        "invalid non-string value for `onFail` within `{engine}`"
                    ));
                    break;
                };
                if !DEV_ENGINES_RECOGNIZED_ON_FAIL.contains(&on_fail) {
                    threw = Some(format!("invalid onFail value `{on_fail}` for `{engine}`"));
                    break;
                }
            }
            if wanted_name != cur_name {
                dep_errors += 1;
                if first_error_detail.is_none() {
                    first_error_detail =
                        Some(format!("required `{wanted_name}`, active `{cur_name}`"));
                }
                continue;
            }
            if let Some(ver_val) = dep_obj.get("version") {
                let Some(wanted_ver) = ver_val.as_str() else {
                    threw = Some(format!(
                        "invalid non-string value for `version` within `{engine}`"
                    ));
                    break;
                };
                if engine == "os" {
                    threw = Some(
                        "`devEngines.os.version` requires checking host OS release in npm"
                            .to_owned(),
                    );
                    break;
                }
                let Some((cur_ver_raw, cur_ver_parsed)) =
                    current_ver.as_ref().filter(|(raw, _)| !raw.is_empty())
                else {
                    threw = Some(format!(
                        "unable to determine `version` for `{engine}` `{wanted_name}`"
                    ));
                    break;
                };
                if let Some(range) = npm_semver::Range::parse(wanted_ver) {
                    let Some(parsed_cur) = cur_ver_parsed else {
                        threw = Some(format!(
                            "active {engine} version `{cur_ver_raw}` is outside the supported semver subset"
                        ));
                        break;
                    };
                    if !range.test(parsed_cur) {
                        dep_errors += 1;
                        if first_error_detail.is_none() {
                            first_error_detail = Some(format!(
                                "active `{cur_ver_raw}` does not satisfy `{wanted_ver}`"
                            ));
                        }
                    }
                } else if wanted_ver != cur_ver_raw {
                    dep_errors += 1;
                    if first_error_detail.is_none() {
                        first_error_detail = Some(format!(
                            "active `{cur_ver_raw}` does not match `{wanted_ver}`"
                        ));
                    }
                }
            }
        }

        if let Some(detail) = threw {
            sink.report(IneligibleReason::IncompatibleDevEngine {
                engine: engine.clone(),
                detail,
            })?;
            continue;
        }

        if dep_errors == deps.len() {
            let on_fail = deps
                .last()
                .and_then(|d| d.get("onFail"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("error");
            if on_fail == "warn" {
                npm_warns = true;
            } else if on_fail != "ignore" {
                let reason_detail =
                    first_error_detail.unwrap_or_else(|| format!("invalid `devEngines.{engine}`"));
                sink.report(IneligibleReason::IncompatibleDevEngine {
                    engine: engine.clone(),
                    detail: format!("{reason_detail} (onFail={on_fail})"),
                })?;
            }
        }
    }

    Ok(npm_warns)
}
