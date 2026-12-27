use super::*;
use crate::ideal_tree::DepFlags;

#[derive(Debug)]
pub struct EvaluatedDir {
    pub decision: Eligibility,
    pub config: Option<NpmConfig>,
    pub lockfile_raw: Option<String>,
    pub manifests: Option<ProjectManifests<'static>>,
    pub argv: Vec<String>,
    pub integrity_lookup: LookupStats,
    pub resolvable: bool,
    pub if_resolved_unchanged: Option<PlanIfUnchanged>,
    pub installs_if_confirmed: bool,
    pub unresolvable_because: Option<&'static str>,
    pub rules_out_linked: bool,
}

#[derive(Debug)]
pub enum PlanIfUnchanged {
    Resolved(Box<Plan>),
    Confirmed(Box<Plan>),
}

#[derive(Debug, Clone, Default)]
pub struct IntegrityDirs {
    pub store_dir: Option<PathBuf>,
    pub cacache_dir: Option<PathBuf>,
    pub fetch_misses: bool,
    pub resolved_lockfile: Option<Arc<str>>,
    pub resolved_key_orders: Option<Arc<BTreeMap<String, crate::linked::ManifestKeyOrder>>>,
    pub resolved_skips: Option<Arc<BTreeSet<String>>>,
    pub resolved_unsupported: Option<Arc<BTreeSet<String>>>,
    pub resolved_link_bins: Option<Arc<BTreeMap<String, BTreeMap<String, String>>>>,
    pub resolved_extraneous: Option<Arc<ExtraneousFlags>>,
    pub confirmed_by_npm: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(transparent)]
pub struct ExtraneousFlags(BTreeMap<String, DepFlags>);

impl ExtraneousFlags {
    pub(crate) fn record(&mut self, location: String, flags: DepFlags) {
        self.0.insert(location, flags);
    }

    fn restore(&self, lockfile: &mut Lockfile<'_>) {
        let Some(packages) = &mut lockfile.packages else {
            return;
        };
        for (loc, flags) in &self.0 {
            if let Some(entry) = packages.get_mut(loc.as_str()).filter(|e| e.extraneous) {
                flags.apply(entry);
            }
        }
    }
}

impl IntegrityDirs {
    pub(super) fn resolved_by_npm(&self) -> bool {
        self.resolved_lockfile.is_some()
    }

    pub(super) fn known_by_npm(&self) -> KnownPackages<'_> {
        let skipped = self.resolved_skips.as_deref().map(KnownSkips::ByNpm);
        let unsupported = self.resolved_unsupported.as_deref();
        KnownPackages {
            skips: skipped.or_else(|| unsupported.map(KnownSkips::Unsupported)),
            unpacked: None,
            is_final_tree: self.resolved_by_npm(),
            unchecked_specs: self.confirmed_by_npm,
            left_open: LeftOpen::default(),
        }
    }

    pub(super) fn restore_extraneous_flags(&self, lockfile: &mut Lockfile<'_>) {
        if let Some(flags) = &self.resolved_extraneous {
            flags.restore(lockfile);
        }
    }

    pub(super) fn lookup(
        &self,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        home: Option<&Path>,
        config: &NpmConfig,
    ) -> LocalLookup {
        let store_root = self.store_root(env, home);
        let cacache_dir = self.cacache_root(cwd, home, config);
        LocalLookup::new(store_root.as_deref(), cacache_dir).fetching_misses(self.fetch_misses)
    }

    fn store_root(&self, env: &BTreeMap<String, String>, home: Option<&Path>) -> Option<PathBuf> {
        self.store_dir
            .clone()
            .or_else(|| {
                env.get(crate::store::STORE_DIR_ENV)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| home.map(|h| h.join(crate::store::DEFAULT_STORE_DIR_NAME)))
    }

    fn cacache_root(&self, cwd: &Path, home: Option<&Path>, config: &NpmConfig) -> Option<PathBuf> {
        self.cacache_dir
            .clone()
            .or_else(|| {
                config
                    .cache_dir(cwd, home)
                    .map(|root| root.join(crate::cacache::CACACHE_DIR_NAME))
            })
            .or_else(|| {
                home.map(|h| {
                    h.join(crate::cacache::DEFAULT_NPM_CACHE_DIR_NAME)
                        .join(crate::cacache::CACACHE_DIR_NAME)
                })
            })
    }
}

pub fn evaluate_dir(
    cwd: &Path,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> Eligibility {
    evaluate_dir_with_context(cwd, None, raw_npm_argv, platform, env, home, runtime).decision
}

pub fn evaluate_dir_with_context(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> EvaluatedDir {
    evaluate_dir_with_integrity_dirs(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        &IntegrityDirs::default(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the integrity lookup directories"
)]
pub fn evaluate_dir_with_integrity_dirs(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
) -> EvaluatedDir {
    evaluate_dir_skipping(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        &BTreeSet::new(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the staging trees to skip"
)]
pub(crate) fn evaluate_dir_skipping(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
) -> EvaluatedDir {
    evaluate_dir_in(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        owned,
        &mut FirstReason,
    )
}

pub fn evaluate_dir_all_reasons(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
) -> (Vec<IneligibleReason>, EvaluatedDir) {
    let (all, evaluated) = evaluate_dir_collect(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        &IntegrityDirs::default(),
        &BTreeSet::new(),
    );
    (all.reasons, evaluated)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the public wrapper's arguments plus the integrity lookup directories and the \
              staging trees to skip"
)]
pub(crate) fn evaluate_dir_collect(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
) -> (AllReasons, EvaluatedDir) {
    let mut all = AllReasons::default();
    let evaluated = evaluate_dir_in(
        cwd,
        explicit_command,
        raw_npm_argv,
        platform,
        env,
        home,
        runtime,
        dirs,
        owned,
        &mut all,
    );
    if let Eligibility::Ineligible(stop) = &evaluated.decision {
        let _ = all.report(stop.clone());
    }
    (all, evaluated)
}

pub(super) fn in_place_blocker(cwd: &Path, lockfile: &Lockfile<'_>) -> Option<&'static str> {
    let packages = lockfile.packages.as_ref()?;
    let orphans = match crate::extraneous::orphaned(packages) {
        Ok(orphans) if orphans.is_empty() => return None,
        Ok(orphans) => orphans,
        Err(_) => return Some("the lockfile has extraneous entries npm can't install"),
    };
    let hidden = fs::read_to_string(cwd.join(crate::hidden_lockfile::HIDDEN_LOCKFILE_REL)).ok()?;
    orphans
        .iter()
        .any(|loc| serde_json::to_string(loc).is_ok_and(|key| hidden.contains(&format!("{key}:"))))
        .then_some("the Hidden Lockfile lists extraneous entries npm never installs")
}

pub(super) fn install_flags_and_config_supported(
    command: &str,
    args: &CommandArgs,
    config: &NpmConfig,
) -> bool {
    InstallCommand::parse(command) == Some(InstallCommand::Install)
        && flags_and_config_supported(InstallCommand::Install, args, config)
}

fn flags_and_config_supported(
    command: InstallCommand,
    args: &CommandArgs,
    config: &NpmConfig,
) -> bool {
    cli_layer_and_effective(command, args, config).is_ok()
}

fn cli_layer_and_effective(
    command: InstallCommand,
    args: &CommandArgs,
    config: &NpmConfig,
) -> Result<(ConfigLayer, EffectiveConfig), IneligibleReason> {
    let argv_refs: Vec<&str> = args.args.iter().map(String::as_str).collect();
    let mut cli = CliArgv {
        args: &argv_refs,
        command_at: args.command_at,
        nopt: args.nopt,
        normalized: None,
    };
    let layer = parse_cli_flags_in(
        &mut FirstReason,
        &mut cli,
        config.defines_script_policy_keys(),
        config.npm_major,
    )?;
    let effective = flatten_config_in(&mut FirstReason, config, &layer, command)?;
    Ok((layer, effective))
}

pub(crate) fn registry_access(
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    env: &BTreeMap<String, String>,
    runtime: Option<&NpmRuntime>,
    config: &NpmConfig,
) -> Result<RegistryAccess, String> {
    let read = || {
        let (command, args) =
            command_and_args(&mut FirstReason, explicit_command, raw_npm_argv, runtime)?;
        let install = InstallCommand::parse(&command).unwrap_or(InstallCommand::Ci);
        let (cli, effective) = cli_layer_and_effective(install, &args, config)?;
        Ok::<_, IneligibleReason>((command, cli, effective))
    };
    let (command, cli, effective) = read().map_err(|reason| reason.to_string())?;
    RegistryAccess::new(&command, config, &cli, effective, env)
}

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
    let (command, args) = command_and_args(
        &mut FirstReason,
        explicit_command,
        raw_npm_argv,
        Some(runtime),
    )
    .ok()?;
    let command = InstallCommand::parse(&command)?;
    let config = NpmConfig::load(cwd, env, home, runtime, platform);
    if !flags_and_config_supported(command, &args, &config) {
        return None;
    }
    let manifests = ProjectManifests::load_from_dir_skipping(cwd, owned).ok()?;
    Some(manifests.workspaces.keys().cloned().collect())
}

fn command_and_args<S: ReasonSink>(
    sink: &mut S,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    runtime: Option<&NpmRuntime>,
) -> Result<(String, CommandArgs), IneligibleReason> {
    match explicit_command {
        Some(command) => Ok((
            command.to_owned(),
            CommandArgs {
                args: raw_npm_argv.to_vec(),
                ..CommandArgs::default()
            },
        )),
        None => split_npm_argv_in(sink, raw_npm_argv, || {
            runtime.and_then(NpmRuntime::npm_major)
        }),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the loaded project inputs plus the integrity lookup context"
)]
pub(crate) fn evaluate_lockfile_raw(
    cwd: &Path,
    command: &str,
    argv: &[&str],
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
    lockfile_raw: &str,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    dirs: &IntegrityDirs,
    skipped_while_unpacking: Option<&BTreeSet<String>>,
    unpacked: &BTreeSet<String>,
    resolved_here: Option<&ExtraneousFlags>,
) -> Result<Plan, IneligibleReason> {
    let mut lockfile =
        Lockfile::parse(lockfile_raw).map_err(|err| IneligibleReason::InvalidLockfile {
            detail: err.to_string(),
        })?;
    dirs.restore_extraneous_flags(&mut lockfile);
    if let Some(extraneous) = resolved_here {
        extraneous.restore(&mut lockfile);
    }
    let is_final_tree = dirs.resolved_by_npm() || resolved_here.is_some();
    let mut lookup = dirs.lookup(cwd, env, home, config);
    evaluate_inner(
        command,
        &mut CliArgv::plain(argv),
        config,
        &config.platform,
        &lockfile,
        Some(lockfile_raw),
        dirs.resolved_key_orders.as_deref(),
        manifests,
        Some(cwd),
        &mut FirstReason,
        &mut lookup,
        dirs.resolved_by_npm(),
        KnownPackages {
            skips: skipped_while_unpacking
                .map(KnownSkips::WhileUnpacking)
                .or(dirs.known_by_npm().skips),
            unpacked: Some(unpacked),
            is_final_tree,
            unchecked_specs: true,
            left_open: if resolved_here.is_some() {
                LeftOpen::Anything
            } else {
                LeftOpen::Nothing
            },
        },
    )
}

mod load;
use load::*;

mod resolve_here;
pub(crate) use resolve_here::{ProjectInputs, could_resolve_here, evaluate_resolving_here};
