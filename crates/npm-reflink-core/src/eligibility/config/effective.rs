use super::*;

#[derive(Debug, Clone)]
pub(in crate::eligibility) struct EffectiveConfig {
    pub(in crate::eligibility) install_strategy: InstallStrategy,
    pub(in crate::eligibility) omit: BTreeSet<OmitType>,
    pub(in crate::eligibility) os: Option<String>,
    pub(in crate::eligibility) cpu: Option<String>,
    pub(in crate::eligibility) libc: Option<String>,
    pub(in crate::eligibility) ignore_scripts: bool,
    pub(in crate::eligibility) rebuild_bundle: bool,
    pub(in crate::eligibility) legacy_peer_deps: bool,
    pub(in crate::eligibility) engine_strict: bool,
    pub(in crate::eligibility) engine_strict_configured: bool,
    pub(in crate::eligibility) foreground_scripts: bool,
    pub(in crate::eligibility) strict_allow_scripts: bool,
    pub(in crate::eligibility) dangerously_allow_all_scripts: bool,
    pub(in crate::eligibility) color: Colors,
    pub(in crate::eligibility) loglevel: String,
    pub(in crate::eligibility) progress: bool,
    pub(in crate::eligibility) audit_requested: bool,
    pub(in crate::eligibility) fund: bool,
    pub(in crate::eligibility) timing: bool,
    pub(in crate::eligibility) script_shell: Option<String>,
    pub(in crate::eligibility) npm_umask: Umask,
    pub(in crate::eligibility) allow_directory: Option<AllowSourceMode>,
    pub(in crate::eligibility) allow_file: Option<AllowSourceMode>,
    pub(in crate::eligibility) allow_remote: Option<AllowSourceMode>,
    pub(in crate::eligibility) allow_git: Option<AllowSourceMode>,
    pub(in crate::eligibility) registry: String,
    pub(in crate::eligibility) scoped_registries: BTreeMap<String, String>,
    pub(in crate::eligibility) replace_registry_host: String,
    pub(in crate::eligibility) release_cutoff: ReleaseCutoff,
    pub(in crate::eligibility) npm_major: Option<u32>,
    pub(in crate::eligibility) save: Option<bool>,
    pub(in crate::eligibility) format_package_lock: bool,
    pub(in crate::eligibility) lockfile_version: Option<String>,
    pub(in crate::eligibility) refused_lockfile_version: Option<String>,
    pub(in crate::eligibility) config_warnings: Vec<ConfigWarning>,
}

impl EffectiveConfig {
    pub(in crate::eligibility) fn allow_remote_mode(&self) -> AllowSourceMode {
        self.allow_remote
            .unwrap_or(if self.npm_major.is_some_and(|major| major < 12) {
                AllowSourceMode::All
            } else {
                AllowSourceMode::None
            })
    }

    pub(in crate::eligibility) fn lockfile_format<'m>(
        &self,
        root_format: &'m crate::json_format::JsonFormat,
    ) -> Cow<'m, crate::json_format::JsonFormat> {
        if self.format_package_lock {
            Cow::Borrowed(root_format)
        } else {
            Cow::Owned(crate::json_format::JsonFormat::compact())
        }
    }
}

pub(in crate::eligibility) fn flatten_config_in<S: ReasonSink>(
    sink: &mut S,
    config: &NpmConfig,
    cli: &ConfigLayer,
    cmd: InstallCommand,
    resolved_by_npm: bool,
) -> Result<EffectiveConfig, IneligibleReason> {
    let layers: [(ConfigSource, &ConfigLayer); 6] = [
        (ConfigSource::Builtin, &config.builtin),
        (ConfigSource::Global, &config.global),
        (ConfigSource::User, &config.user),
        (ConfigSource::Project, &config.project),
        (ConfigSource::Env, &config.env),
        (ConfigSource::Cli, cli),
    ];

    for (_, layer) in &layers {
        if let Some((path, detail)) = &layer.read_error {
            sink.report(IneligibleReason::ConfigReadError {
                path: path.clone(),
                detail: detail.clone(),
            })?;
        }
    }

    let mut install_strategy = InstallStrategy::Hoisted;
    let mut deprecated_layouts = BTreeMap::new();
    for (source, layer) in &layers {
        if let Some(val) = &layer.install_strategy {
            install_strategy = sink.check(
                unwrap_config_value("install-strategy", *source, val),
                || install_strategy,
            )?;
        }
        for (key, val, strategy) in [
            (
                "global-style",
                &layer.global_style,
                InstallStrategy::Shallow,
            ),
            (
                "legacy-bundling",
                &layer.legacy_bundling,
                InstallStrategy::Nested,
            ),
        ] {
            let Some(val) = val else { continue };
            let is_on = sink.check(unwrap_config_value(key, *source, val), || false)?;
            deprecated_layouts.insert(key, is_on);
            if is_on {
                install_strategy = strategy;
            }
        }
    }
    if !resolved_by_npm {
        for (key, is_on) in deprecated_layouts {
            sink.report(IneligibleReason::UnsupportedConfigOption {
                key: key.to_owned(),
                value: is_on.to_string(),
                detail: "npm warns that this setting is deprecated".to_owned(),
                path: None,
            })?;
        }
    }
    match install_strategy {
        InstallStrategy::Hoisted | InstallStrategy::Shallow => {}
        InstallStrategy::Linked => {
            if !config.supports_modern_linked_layout() {
                sink.report(IneligibleReason::UnsupportedInstallStrategy {
                    strategy: install_strategy.as_str().to_owned(),
                })?;
            }
        }
        InstallStrategy::Nested => {
            sink.report(IneligibleReason::UnsupportedInstallStrategy {
                strategy: install_strategy.as_str().to_owned(),
            })?;
        }
    }

    let global = resolve_bool_in(sink, &layers, "global", |l| l.global.as_ref(), false)?;
    let location = resolve_value_in(
        sink,
        &layers,
        "location",
        |l| l.location.as_ref(),
        LocationMode::User,
    )?;
    if global || location == LocationMode::Global {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: if global { "global" } else { "location" }.to_owned(),
            value: if global { "true" } else { "global" }.to_owned(),
            detail: "global installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(sink, &layers, "dry-run", |l| l.dry_run.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "dry-run".to_owned(),
            value: "true".to_owned(),
            detail: "dry-run installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(
        sink,
        &layers,
        "package-lock-only",
        |l| l.package_lock_only.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "package-lock-only".to_owned(),
            value: "true".to_owned(),
            detail: "package-lock-only installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(sink, &layers, "force", |l| l.force.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "force".to_owned(),
            value: "true".to_owned(),
            detail: "`force` alters engine/platform and conflict checks".to_owned(),
            path: None,
        })?;
    }

    if resolve_bool_in(
        sink,
        &layers,
        "install-links",
        |l| l.install_links.as_ref(),
        false,
    )? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "install-links".to_owned(),
            value: "true".to_owned(),
            detail: "`install-links` packs local directory dependencies instead of linking"
                .to_owned(),
            path: None,
        })?;
    }

    let legacy_peer_deps = resolve_bool_in(
        sink,
        &layers,
        "legacy-peer-deps",
        |l| l.legacy_peer_deps.as_ref(),
        false,
    )?;

    let workspace_filter = resolve_value_in(
        sink,
        &layers,
        "workspace",
        |l| l.workspace.as_ref(),
        Vec::new(),
    )?;
    if !workspace_filter.is_empty() {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "workspace".to_owned(),
            value: workspace_filter.join(","),
            detail: "workspace-filtered installs are not eligible for Fast-Path".to_owned(),
            path: None,
        })?;
    }

    let workspaces_opt =
        resolve_value_in(sink, &layers, "workspaces", |l| l.workspaces.as_ref(), None)?;
    if workspaces_opt == Some(false) {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "workspaces".to_owned(),
            value: "false".to_owned(),
            detail: "`workspaces=false` alters workspace tree filtering".to_owned(),
            path: None,
        })?;
    }

    if !resolve_bool_in(sink, &layers, "bin-links", |l| l.bin_links.as_ref(), true)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "bin-links".to_owned(),
            value: "false".to_owned(),
            detail: "`bin-links=false` disables executable linking".to_owned(),
            path: None,
        })?;
    }

    let engine_strict_configured = layers.iter().any(|(_, l)| l.engine_strict.is_some());
    let engine_strict = resolve_bool_in(
        sink,
        &layers,
        "engine-strict",
        |l| l.engine_strict.as_ref(),
        false,
    )?;

    let has_shrinkwrap_key = config.npm_major.is_none_or(|major| major < 12);
    let mut package_lock = true;
    for (source, layer) in &layers {
        if let Some(val) = &layer.package_lock {
            package_lock = sink.check(unwrap_config_value("package-lock", *source, val), || {
                package_lock
            })?;
        }
        if has_shrinkwrap_key && let Some(val) = &layer.shrinkwrap {
            package_lock = sink.check(unwrap_config_value("shrinkwrap", *source, val), || {
                package_lock
            })?;
        }
    }
    if !package_lock && cmd == InstallCommand::Install {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "package-lock".to_owned(),
            value: "false".to_owned(),
            detail: "`npm install` ignores `package-lock.json` when `package-lock=false`"
                .to_owned(),
            path: None,
        })?;
    }

    let save = layers
        .iter()
        .rev()
        .find_map(|(_, layer)| layer.save.as_ref())
        .map_or(Some(true), |val| match val {
            ConfigValue::Valid(val) => Some(*val),
            ConfigValue::Invalid { .. } => None,
        });

    let format_package_lock = resolve_bool_in(
        sink,
        &layers,
        "format-package-lock",
        |l| l.format_package_lock.as_ref(),
        true,
    )?;

    let lockfile_version = layers
        .iter()
        .rev()
        .find_map(|(_, layer)| layer.lockfile_version.clone())
        .flatten();

    let ignore_scripts = resolve_bool_in(
        sink,
        &layers,
        "ignore-scripts",
        |l| l.ignore_scripts.as_ref(),
        false,
    )?;

    let rebuild_bundle = resolve_bool_in(
        sink,
        &layers,
        "rebuild-bundle",
        |l| l.rebuild_bundle.as_ref(),
        true,
    )?;

    let foreground_scripts = resolve_bool_in(
        sink,
        &layers,
        "foreground-scripts",
        |l| l.foreground_scripts.as_ref(),
        false,
    )?;

    let (strict_allow_scripts, dangerously_allow_all_scripts) =
        if config.defines_script_policy_keys() {
            check_script_policy_keys_in(sink, config, &layers)?
        } else {
            (false, false)
        };
    let mut config_warnings = if resolved_by_npm {
        Vec::new()
    } else {
        sink.check(deprecated_config_warnings(config, cli), Vec::new)?
    };
    config_warnings.extend(collect_config_warnings_in(sink, config, cli, &layers)?);

    let allow_directory = resolve_optional_value_in(sink, &layers, "allow-directory", |l| {
        l.allow_directory.as_ref()
    })?;
    let allow_file =
        resolve_optional_value_in(sink, &layers, "allow-file", |l| l.allow_file.as_ref())?;
    let allow_git =
        resolve_optional_value_in(sink, &layers, "allow-git", |l| l.allow_git.as_ref())?;
    let allow_remote =
        resolve_optional_value_in(sink, &layers, "allow-remote", |l| l.allow_remote.as_ref())?;

    if resolve_bool_in(sink, &layers, "json", |l| l.json.as_ref(), false)? {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "json".to_owned(),
            value: "true".to_owned(),
            detail: "`json=true` requires npm's JSON reporter".to_owned(),
            path: None,
        })?;
    }

    let color = resolve_value_in(
        sink,
        &layers,
        "color",
        |l| l.color.as_ref(),
        Colors::default(),
    )?;
    let timing = layers
        .iter()
        .filter_map(|(_, layer)| layer.timing)
        .next_back()
        .unwrap_or(false);
    let audit_requested = layers
        .iter()
        .filter_map(|(_, layer)| layer.audit)
        .next_back()
        .unwrap_or(false);
    let fund = layers
        .iter()
        .filter_map(|(_, layer)| layer.fund)
        .next_back()
        .unwrap_or(true);
    let progress = layers
        .iter()
        .filter_map(|(_, layer)| layer.progress)
        .next_back()
        .unwrap_or(true);
    let loglevel = resolve_value_in(
        sink,
        &layers,
        "loglevel",
        |l| l.loglevel.as_ref(),
        default_loglevel(),
    )?;
    let script_shell = resolve_value_in(
        sink,
        &layers,
        "script-shell",
        |l| l.script_shell.as_ref(),
        None,
    )?;

    let npm_umask = resolve_value_in(
        sink,
        &layers,
        "umask",
        |l| l.umask.as_ref(),
        Umask::default(),
    )?;
    if npm_umask.clears_execute() {
        sink.report(IneligibleReason::UnsupportedConfigOption {
            key: "umask".to_owned(),
            value: format!("{:#05o}", npm_umask.bits()),
            detail: "an npm `umask` that clears execute bits requires npm's own extraction"
                .to_owned(),
            path: None,
        })?;
    }

    let omit = resolve_omit(sink, config, &layers)?;
    let os = resolve_value_in(sink, &layers, "os", |l| l.os.as_ref(), None)?;
    let cpu = resolve_value_in(sink, &layers, "cpu", |l| l.cpu.as_ref(), None)?;
    let libc = resolve_value_in(sink, &layers, "libc", |l| l.libc.as_ref(), None)?;

    let mut registry = DEFAULT_REGISTRY.to_owned();
    let mut scoped_registries = BTreeMap::new();
    for (_, layer) in &layers {
        if let Some(reg) = &layer.registry {
            registry = reg.clone();
        }
        for (scope, reg) in &layer.scoped_registries {
            scoped_registries.insert(scope.clone(), reg.clone());
        }
    }
    let replace_registry_host = resolve_value_in(
        sink,
        &layers,
        "replace-registry-host",
        |l| l.replace_registry_host.as_ref(),
        "npmjs".to_owned(),
    )?;
    let release_cutoff =
        resolve_release_cutoff(layers.iter().map(|(_, layer)| *layer), config.npm_major);

    Ok(EffectiveConfig {
        install_strategy,
        omit,
        os,
        cpu,
        libc,
        ignore_scripts,
        rebuild_bundle,
        legacy_peer_deps,
        engine_strict,
        engine_strict_configured,
        foreground_scripts,
        strict_allow_scripts,
        dangerously_allow_all_scripts,
        color,
        loglevel,
        progress,
        audit_requested,
        fund,
        timing,
        script_shell,
        npm_umask,
        allow_directory,
        allow_file,
        allow_remote,
        allow_git,
        registry,
        scoped_registries,
        replace_registry_host,
        release_cutoff,
        npm_major: config.npm_major,
        save,
        format_package_lock,
        lockfile_version,
        refused_lockfile_version: refused_lockfile_version(&layers),
        config_warnings,
    })
}
