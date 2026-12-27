use super::*;

#[allow(
    clippy::too_many_arguments,
    reason = "the inputs evaluate_dir_skipping reads the command, config and manifests from"
)]
pub(crate) fn written_workspaces(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    owned: &BTreeSet<String>,
) -> Option<Vec<String>> {
    let runtime = runtime?;
    let config = NpmConfig::load(cwd, env, home, runtime, platform);
    if npm_support::blocked_npm_version(config.npm_version.as_deref(), env).is_some() {
        return None;
    }
    let cli = scan_tree_writing_cli(explicit_command, raw_npm_argv, config.npm_major)?;
    if !writes_all_project_trees(&config, &cli) {
        return None;
    }
    let manifests = ProjectManifests::load_from_dir_skipping(cwd, owned).ok()?;
    Some(manifests.workspaces.keys().cloned().collect())
}

fn scan_tree_writing_cli(
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    npm_major: Option<u32>,
) -> Option<ConfigLayer> {
    let mut command = explicit_command.and_then(InstallCommand::parse);
    if explicit_command.is_some() && command.is_none() {
        return None;
    }
    let mut scanner = nopt::Scanner::new(nopt::NoptTables::for_npm_major(npm_major), raw_npm_argv);
    let mut cli = ConfigLayer::default();
    while let Some(item) = scanner.next_item() {
        match item {
            nopt::Item::EndOfOptions { .. } => break,
            nopt::Item::Positional(token) => {
                if command.is_none() {
                    command = Some(InstallCommand::parse(&token.text)?);
                }
            }
            nopt::Item::Option {
                key,
                negated,
                value,
                ..
            } => {
                let value = value.as_ref().map(|token| token.text.as_str());
                match key.as_str() {
                    "prefix" | "userconfig" | "globalconfig" => return None,
                    "usage" => {
                        cli.usage = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "version" => {
                        cli.version = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "versions" => {
                        cli.versions = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "dry-run" => {
                        cli.dry_run = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "package-lock-only" => {
                        cli.package_lock_only = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "global" => {
                        cli.global = Some(ConfigValue::Valid(nopt_bool(negated, value)));
                    }
                    "location" => {
                        let mode = match value {
                            Some("global") => Some(LocationMode::Global),
                            Some("user") => Some(LocationMode::User),
                            Some("project") => Some(LocationMode::Project),
                            _ => None,
                        };
                        if let Some(mode) = mode {
                            cli.location = Some(ConfigValue::Valid(mode));
                        }
                    }
                    "workspace" => {
                        cli.workspace = Some(ConfigValue::Valid(vec![
                            value.unwrap_or_default().to_owned(),
                        ]));
                    }
                    "workspaces" => {
                        let parsed = match value {
                            Some("null") => None,
                            _ => Some(nopt_bool(negated, value)),
                        };
                        cli.workspaces = Some(ConfigValue::Valid(parsed));
                    }
                    _ => {}
                }
            }
        }
    }
    command?;
    Some(cli)
}

fn nopt_bool(negated: Option<bool>, value: Option<&str>) -> bool {
    let raw = !matches!(value, Some("false"));
    if negated == Some(true) { !raw } else { raw }
}

fn writes_all_project_trees(config: &NpmConfig, cli: &ConfigLayer) -> bool {
    let layers: [(ConfigSource, &ConfigLayer); 6] = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Global, &config.global),
        (ConfigSource::User, &config.user),
        (ConfigSource::Project, &config.project),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Cli, cli),
    ];
    if layers.iter().any(|(_, layer)| layer.read_error.is_some()) {
        return false;
    }
    let check = || -> Result<bool, IneligibleReason> {
        let sink = &mut FirstReason;
        let global = resolve_bool_in(sink, &layers, "global", |l| l.global.as_ref(), false)?;
        let location = resolve_value_in(
            sink,
            &layers,
            "location",
            |l| l.location.as_ref(),
            LocationMode::User,
        )?;
        let dry_run = resolve_bool_in(sink, &layers, "dry-run", |l| l.dry_run.as_ref(), false)?;
        let usage = resolve_bool_in(sink, &layers, "usage", |l| l.usage.as_ref(), false)?;
        let version = resolve_bool_in(sink, &layers, "version", |l| l.version.as_ref(), false)?;
        let versions = resolve_bool_in(sink, &layers, "versions", |l| l.versions.as_ref(), false)?;
        let package_lock_only = resolve_bool_in(
            sink,
            &layers,
            "package-lock-only",
            |l| l.package_lock_only.as_ref(),
            false,
        )?;
        let workspace = resolve_value_in(
            sink,
            &layers,
            "workspace",
            |l| l.workspace.as_ref(),
            Vec::new(),
        )?;
        let workspaces =
            resolve_value_in(sink, &layers, "workspaces", |l| l.workspaces.as_ref(), None)?;
        Ok(!global
            && location != LocationMode::Global
            && !dry_run
            && !usage
            && !version
            && !versions
            && !package_lock_only
            && workspace.is_empty()
            && workspaces != Some(false))
    };
    check().unwrap_or(false)
}
