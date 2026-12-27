use super::*;

pub(super) fn apply_config_entry(
    layer: &mut ConfigLayer,
    key: &str,
    value: IniValue,
    env: &BTreeMap<String, String>,
) -> bool {
    if is_network_key(key) {
        let network = NetworkValue::read(key, &value, env);
        layer.network.insert(key.to_owned(), network);
    }
    if key.starts_with('@')
        && key.len() > ":registry".len()
        && key[key.len() - ":registry".len()..].eq_ignore_ascii_case(":registry")
    {
        if let Some(url) = parse_non_empty_string(&value, env) {
            let scope = key[..key.len() - ":registry".len()].to_ascii_lowercase();
            layer.scoped_registries.insert(scope, url);
        }
        return true;
    }

    match key {
        "install-strategy" => {
            layer.install_strategy = Some(parse_enum_value(
                &value,
                env,
                InstallStrategy::parse,
                "expected one of: hoisted, nested, shallow, linked",
            ));
        }
        "legacy-bundling" => {
            layer.legacy_bundling = Some(parse_bool_value(&value, env));
        }
        "global-style" => {
            layer.global_style = Some(parse_bool_value(&value, env));
        }
        "omit" => {
            layer.omit = Some(parse_list_enum_value(
                &value,
                env,
                OmitType::parse,
                "expected each item to be one of: dev, optional, peer",
            ));
        }
        "include" => {
            layer.include = Some(parse_list_enum_value(
                &value,
                env,
                IncludeType::parse,
                "expected each item to be one of: prod, dev, optional, peer",
            ));
        }
        "production" => {
            layer.production = Some(parse_nullable_bool_value(&value, env));
        }
        "only" => {
            layer.only = Some(parse_nullable_enum_value(
                &value,
                env,
                |s| match s {
                    "prod" | "production" => Some(OnlyMode::Prod),
                    _ => None,
                },
                "expected `null`, `prod`, or `production`",
            ));
        }
        "also" => {
            layer.also = Some(parse_nullable_enum_value(
                &value,
                env,
                |s| match s {
                    "dev" | "development" => Some(AlsoMode::Dev),
                    _ => None,
                },
                "expected `null`, `dev`, or `development`",
            ));
        }
        "dev" => {
            layer.dev = Some(parse_bool_value(&value, env));
        }
        "optional" => {
            layer.optional = Some(parse_nullable_bool_value(&value, env));
        }
        "os" => {
            layer.os = Some(parse_nullable_string_value(&value, env));
        }
        "cpu" => {
            layer.cpu = Some(parse_nullable_string_value(&value, env));
        }
        "libc" => {
            layer.libc = Some(parse_nullable_string_value(&value, env));
        }
        "ignore-scripts" => {
            layer.ignore_scripts = Some(parse_bool_value(&value, env));
        }
        "rebuild-bundle" => {
            layer.rebuild_bundle = Some(parse_bool_value(&value, env));
        }
        "foreground-scripts" => {
            layer.foreground_scripts = Some(parse_bool_value(&value, env));
        }
        "install-links" => {
            layer.install_links = Some(parse_bool_value(&value, env));
        }
        "legacy-peer-deps" => {
            layer.legacy_peer_deps = Some(parse_bool_value(&value, env));
        }
        "strict-peer-deps" => {
            layer.strict_peer_deps = Some(parse_bool_value(&value, env));
        }
        "package-lock" => {
            layer.package_lock = Some(parse_bool_value(&value, env));
        }
        "shrinkwrap" => {
            layer.shrinkwrap = Some(parse_bool_value(&value, env));
        }
        "save" => {
            layer.save = Some(parse_bool_value(&value, env));
        }
        "lockfile-version" => {
            layer.lockfile_version =
                Some((!is_literal_null(&value)).then(|| expanded_value(&value, env)));
        }
        "package-lock-only" => {
            layer.package_lock_only = Some(parse_bool_value(&value, env));
        }
        "dry-run" => {
            layer.dry_run = Some(parse_bool_value(&value, env));
        }
        "usage" => {
            layer.usage = Some(parse_bool_value(&value, env));
        }
        "version" => {
            layer.version = Some(parse_bool_value(&value, env));
        }
        "versions" => {
            layer.versions = Some(parse_bool_value(&value, env));
        }
        "force" => {
            layer.force = Some(parse_bool_value(&value, env));
        }
        "global" => {
            layer.global = Some(parse_bool_value(&value, env));
        }
        "location" => {
            layer.location = Some(parse_enum_value(
                &value,
                env,
                |s| match s {
                    "global" => Some(LocationMode::Global),
                    "user" => Some(LocationMode::User),
                    "project" => Some(LocationMode::Project),
                    _ => None,
                },
                "expected one of: global, user, project",
            ));
        }
        "workspace" => {
            layer.workspace = Some(parse_string_list_value(&value, env));
        }
        "workspaces" => {
            layer.workspaces = Some(parse_nullable_bool_value(&value, env));
        }
        "bin-links" => {
            layer.bin_links = Some(parse_bool_value(&value, env));
        }
        "engine-strict" => {
            layer.engine_strict = Some(parse_bool_value(&value, env));
        }
        "strict-npmrc" => {
            layer.strict_npmrc = Some(parse_bool_value(&value, env));
        }
        "strict-allow-scripts" => {
            layer.strict_allow_scripts = Some(parse_bool_value(&value, env));
        }
        "allow-scripts" => {
            layer.allow_scripts = Some(parse_string_list_value(&value, env));
        }
        "dangerously-allow-all-scripts" => {
            layer.dangerously_allow_all_scripts = Some(parse_bool_value(&value, env));
        }
        "allow-scripts-pending" => {
            layer.allow_scripts_pending = Some(parse_bool_value(&value, env));
        }
        "allow-scripts-pin" => {
            layer.allow_scripts_pin = Some(parse_bool_value(&value, env));
        }
        "allow-git" => {
            layer.allow_git = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-remote" => {
            layer.allow_remote = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-directory" => {
            layer.allow_directory = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "allow-file" => {
            layer.allow_file = Some(parse_enum_value(
                &value,
                env,
                AllowSourceMode::parse,
                "expected one of: all, none, root",
            ));
        }
        "json" => {
            layer.json = Some(parse_bool_value(&value, env));
        }
        "color" => {
            if let Some(color) = parse_color_value(&value) {
                layer.color = Some(ConfigValue::Valid(color));
            }
        }
        "timing" => {
            layer.timing = Some(!matches!(
                parse_bool_value(&value, env),
                ConfigValue::Valid(false)
            ));
        }
        "audit" => {
            layer.audit = Some(!matches!(
                parse_bool_value(&value, env),
                ConfigValue::Valid(false)
            ));
        }
        "fund" => {
            layer.fund = Some(is_truthy_in_npm(&value, env));
        }
        "progress" => {
            if let ConfigValue::Valid(progress) = parse_bool_value(&value, env) {
                layer.progress = Some(progress);
            }
        }
        "loglevel" => {
            layer.loglevel = Some(parse_enum_value(
                &value,
                env,
                |s| VALID_LOGLEVELS.contains(&s).then(|| s.to_owned()),
                "expected one of: silent, error, warn, notice, http, info, verbose, silly",
            ));
        }
        "script-shell" => {
            layer.script_shell = Some(parse_nullable_string_value(&value, env));
        }
        "extension-file" => {
            layer.extension_file = Some(match &value {
                IniValue::Null => None,
                other => Some(ini_value_display(other)),
            });
        }
        "umask" => {
            layer.umask = Some(parse_enum_value(
                &value,
                env,
                parse_npm_umask,
                "expected an octal umask with a leading `0` (such as `022`) or a decimal number",
            ));
        }
        "registry" => {
            if let Some(url) = parse_non_empty_string(&value, env) {
                layer.registry = Some(url);
            }
        }
        "replace-registry-host" => {
            layer.replace_registry_host = Some(parse_replace_registry_host_value(&value, env));
        }
        "before" => layer.before = Some(!is_null_value(&value, env)),
        "min-release-age" => {
            layer.min_release_age = if is_null_value(&value, env) {
                None
            } else {
                Some(
                    parse_non_empty_string(&value, env)
                        .and_then(|age| age.parse::<f64>().ok())
                        .is_none_or(|age| age != 0.0),
                )
            };
        }
        "cache" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.cache = Some(p);
            }
        }
        "userconfig" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.userconfig = Some(p);
            }
        }
        "globalconfig" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.globalconfig = Some(p);
            }
        }
        "prefix" => {
            if let Some(p) = parse_non_empty_string(&value, env) {
                layer.prefix = Some(p);
            }
        }
        _ => return false,
    }
    true
}
