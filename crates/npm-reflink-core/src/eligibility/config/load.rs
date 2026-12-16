use super::*;

impl NpmConfig {
    pub fn from_sources(
        global_rc: Option<&str>,
        user_rc: Option<&str>,
        project_rc: Option<&str>,
        env: &BTreeMap<String, String>,
        platform: Platform,
    ) -> Self {
        let node_env_production = env.get("NODE_ENV").is_some_and(|v| v == "production");
        let env_layer = parse_env_layer(env);
        let project = project_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();
        let user = user_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();
        let global = global_rc
            .map(|raw| parse_npmrc_layer(raw, env))
            .unwrap_or_default();

        Self {
            platform,
            node_env_production,
            builtin: ConfigLayer::default(),
            global,
            user,
            project,
            env: env_layer,
            npm_major: None,
            npm_version: None,
            node_version: None,
            node_exec_path: None,
            override_conflict_mode: crate::overrides::OverrideConflictMode::Semantic,
            override_matches_raw_spec: false,
            workspace_override_mode: None,
            npm_dir: None,
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    pub fn load(
        cwd: &Path,
        env: &BTreeMap<String, String>,
        home: Option<&Path>,
        runtime: &NpmRuntime,
        platform: Platform,
    ) -> Self {
        let node_env_production = env.get("NODE_ENV").is_some_and(|v| v == "production");
        let env_layer = parse_env_layer(env);

        let builtin = load_npmrc_file(&runtime.npm_dir.join("npmrc"), env);
        let expand = |p: &String| expand_config_path(p, cwd, home);

        let default_user_path = home.map(|h| h.join(".npmrc"));
        let env_userconfig = env_layer.userconfig.as_ref().map(expand);
        let builtin_userconfig = builtin.userconfig.as_ref().map(expand);

        let project_path = cwd.join(".npmrc");
        let initial_user_path = env_userconfig
            .clone()
            .or_else(|| builtin_userconfig.clone())
            .or_else(|| default_user_path.clone());

        let same_as_user = initial_user_path
            .as_deref()
            .is_some_and(|u| paths_refer_to_same_location(&project_path, u));
        let project = if same_as_user {
            ConfigLayer::default()
        } else {
            load_npmrc_file(&project_path, env)
        };

        let user_path = env_userconfig
            .or_else(|| project.userconfig.as_ref().map(expand))
            .or(builtin_userconfig)
            .or(default_user_path);
        let user = user_path
            .as_deref()
            .map(|p| load_npmrc_file(p, env))
            .unwrap_or_default();

        let layers_so_far = [&env_layer, &project, &user, &builtin];
        let global_path = layers_so_far
            .iter()
            .find_map(|l| l.globalconfig.as_ref())
            .map(expand)
            .unwrap_or_else(|| {
                layers_so_far
                    .iter()
                    .find_map(|l| l.prefix.as_ref())
                    .map(expand)
                    .unwrap_or_else(|| runtime.default_global_prefix(env, &platform))
                    .join("etc")
                    .join("npmrc")
            });
        let global = load_npmrc_file(&global_path, env);

        let npm_version = runtime.npm_version();
        let npm_major = npm_version
            .as_deref()
            .and_then(parse_npm_semver_str)
            .map(|(major, _, _)| major);

        Self {
            platform,
            node_env_production,
            builtin,
            global,
            user,
            project,
            env: env_layer,
            npm_major,
            npm_version,
            node_version: runtime.node_version.clone(),
            node_exec_path: Some(runtime.node_exec_path.clone()),
            override_conflict_mode: runtime.override_conflict_mode(),
            override_matches_raw_spec: runtime.override_matches_raw_spec(),
            workspace_override_mode: None,
            npm_dir: Some(runtime.npm_dir.clone()),
            supports_modern_linked_layout: None,
            supports_dev_engines: None,
            skips_omitted_engine_checks: None,
            ci_prunes_extraneous: None,
            ci_skips_invalid_peer_optional: None,
            bin_paths_normalizes_bin: None,
        }
    }

    pub fn cache_dir(&self, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
        let layers = [
            &self.env,
            &self.project,
            &self.user,
            &self.global,
            &self.builtin,
        ];
        layers
            .iter()
            .find_map(|layer| layer.cache.as_ref())
            .map(|raw| expand_config_path(raw, cwd, home))
    }

    pub(crate) fn extension_file_setting(&self) -> Option<(&'static str, &str)> {
        [
            (ConfigSource::Env, &self.env),
            (ConfigSource::Project, &self.project),
            (ConfigSource::User, &self.user),
            (ConfigSource::Global, &self.global),
            (ConfigSource::Builtin, &self.builtin),
        ]
        .into_iter()
        .find_map(|(source, layer)| layer.extension_file.as_ref().map(|value| (source, value)))
        .and_then(|(source, value)| value.as_deref().map(|value| (source.as_str(), value)))
    }
}

fn load_npmrc_file(path: &Path, env: &BTreeMap<String, String>) -> ConfigLayer {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let mut layer = parse_npmrc_layer(&raw, env);
            if let Some((file, _)) = &mut layer.read_error {
                *file = path.display().to_string();
            }
            layer
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => ConfigLayer::default(),
        Err(err) => ConfigLayer {
            read_error: Some((path.display().to_string(), err.to_string())),
            ..ConfigLayer::default()
        },
    }
}

fn expand_config_path(raw: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home_dir) = home
    {
        return home_dir.join(rest);
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}
