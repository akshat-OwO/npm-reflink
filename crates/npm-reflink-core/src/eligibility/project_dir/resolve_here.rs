use std::{
    borrow::Cow,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value};

use super::*;
use crate::{
    extraneous::{BinDir, TopEntry, js_truthy, top_entry_from_disk},
    manifest_extensions::{check_manifest_extensions, check_project_extensions},
    resolver::{
        Caches, DeclaredNames, LeftToArborist, PeerRules, Project, RegistryRules, Resolved,
        resolve_lockfile,
    },
};

const SWITCHES: [&str; 3] = [
    "NPM_REFLINK_RESOLVER",
    "NPM_REFLINK_POST_RESOLVE",
    "NPM_REFLINK_PACKUMENT_INDEX",
];

const UNMODELED_CONFIG: [&str; 15] = [
    "before",
    "cache-max",
    "cache-min",
    "format-package-lock",
    "include-staged",
    "min-release-age",
    "node-version",
    "npm-version",
    "offline",
    "omit-lockfile-registry-resolved",
    "prefer-dedupe",
    "prefer-offline",
    "prefer-online",
    "scope",
    "tag",
];

const LOGLEVELS_WITHOUT_RESOLUTION: [&str; 4] = ["silent", "error", "warn", "notice"];

pub(crate) struct ProjectInputs<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) command: Option<&'a str>,
    pub(crate) npm_argv: &'a [String],
    pub(crate) platform: &'a Platform,
    pub(crate) env: &'a BTreeMap<String, String>,
    pub(crate) home: Option<&'a Path>,
    pub(crate) runtime: Option<&'a NpmRuntime>,
    pub(crate) dirs: &'a IntegrityDirs,
    pub(crate) owned: &'a BTreeSet<String>,
}

struct ConfiguredRegistry<'a> {
    effective: &'a EffectiveConfig,
    engines: EngineEvaluator<'a>,
}

impl RegistryRules for ConfiguredRegistry<'_> {
    fn owns_tarball(&self, name: &str, url: &str) -> bool {
        !url.contains(['?', '#', '\\', '%'])
            && url.ends_with(".tgz")
            && ParsedHttpUrl::parse(url)
                .zip(ParsedHttpUrl::parse(configured_registry(
                    name,
                    self.effective,
                )))
                .is_some_and(|(url, registry)| url.matches_registry(&registry))
    }

    fn engines_ok(&mut self, engines: &Value) -> Option<bool> {
        match self
            .engines
            .check(Some(&EnginesField::Raw(engines.clone())))
        {
            EngineCheck::Pass => Some(true),
            EngineCheck::Mismatch(_) => Some(false),
            EngineCheck::Indeterminate(_) => None,
        }
    }
}

pub(crate) fn could_resolve_here(evaluated: &EvaluatedDir) -> bool {
    evaluated
        .config
        .as_ref()
        .is_some_and(NpmConfig::resolves_like_verified_npm)
        && evaluated.resolvable
        && matches!(
            evaluated.decision,
            Eligibility::Ineligible(
                IneligibleReason::MissingLockfile { .. }
                    | IneligibleReason::ManifestOutOfSync { .. }
            )
        )
}

pub(crate) fn evaluate_resolving_here(
    inputs: &ProjectInputs<'_>,
    existing_lockfile: Option<&str>,
) -> Result<EvaluatedDir, LeftToArborist> {
    let cwd = inputs.cwd;
    let left = LeftToArborist::Project;
    let runtime = inputs.runtime.ok_or(left("npm's version is unknown"))?;
    check_project_files(cwd, existing_lockfile)?;
    if SWITCHES
        .iter()
        .any(|name| inputs.env.get(*name).is_some_and(|value| value == "0"))
    {
        return Err(left("it is switched off"));
    }

    let (command, args) = command_and_args(
        &mut FirstReason,
        inputs.command,
        inputs.npm_argv,
        Some(runtime),
    )
    .map_err(|_| left("npm's arguments aren't modeled"))?;
    let config = NpmConfig::load(
        cwd,
        inputs.env,
        inputs.home,
        runtime,
        inputs.platform.clone(),
    );
    let argv_refs: Vec<&str> = args.args.iter().map(String::as_str).collect();
    let new_cli = || CliArgv {
        args: &argv_refs,
        command_at: args.command_at,
        nopt: args.nopt,
        normalized: None,
    };
    let effective = modeled_config(&config, &mut new_cli())?;

    let manifests = ProjectManifests::load_from_dir_skipping(cwd, inputs.owned)
        .map_err(|_| left("`package.json` can't be read"))?;
    let extends = |_| left("npm extends manifests here");
    check_project_extensions(cwd, runtime, &config, &manifests).map_err(extends)?;
    let (root_entry, root_names) = root_entry(cwd, &config, &manifests)?;
    let peers = PeerRules {
        are_edges: !effective.legacy_peer_deps,
        are_strict: config
            .strict_peer_deps()
            .ok_or(left("`strict-peer-deps` isn't modeled"))?,
    };
    let folder = name_from_folder(&cwd.to_string_lossy()).ok_or(left("the folder has no name"))?;
    let (Some(store_root), Some(cacache_dir)) = (
        inputs.dirs.store_root(inputs.env, inputs.home),
        inputs.dirs.cacache_root(cwd, inputs.home, &config),
    ) else {
        return Err(left("the store or npm's cache has no path"));
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
        .ok_or(left("the clock is before 1970"))?;

    let ci = InstallCommand::parse(&command) == Some(InstallCommand::Ci);
    let Resolved {
        lockfile: resolved,
        extraneous,
        configs,
        gypfile_false,
        open_edges,
        overridden_peers,
        locations_in_npms_order,
    } = resolve_lockfile(
        Project {
            name: &folder,
            ci,
            path: cwd,
            root_entry,
            root_names,
            peers,
            lockfile: existing_lockfile,
            format: &manifests.root_format,
            downloads_without_dependents: matches!(
                effective.allow_remote_mode(),
                AllowSourceMode::All
            ),
        },
        &Caches {
            store_root: &store_root,
            cacache_dir: &cacache_dir,
            now_ms,
            packument_url: &|name| packument_url(name, &effective).ok(),
        },
        &mut ConfiguredRegistry {
            effective: &effective,
            engines: EngineEvaluator::new(&config),
        },
    )?;

    if !overridden_peers.is_empty() && !runtime.explains_overridden_peers_as_known() {
        return Err(left("npm explains overridden peers in another way"));
    }
    let mut lockfile =
        Lockfile::parse(&resolved).map_err(|_| left("the result can't be parsed"))?;
    if ci {
        let original = existing_lockfile
            .and_then(|text| Lockfile::parse(text).ok())
            .and_then(|lock| lock.packages)
            .ok_or(left("ci requires a lockfile inventory"))?;
        let ideal = lockfile
            .packages
            .as_ref()
            .ok_or(left("the resolved inventory is missing"))?;
        for (location, package) in ideal {
            if !location.is_empty()
                && !original
                    .get(location)
                    .is_some_and(|locked| locked.version == package.version)
            {
                return Err(LeftToArborist::Package {
                    name: location.to_string(),
                    what: "a resolved version missing from the lockfile at this location",
                });
            }
        }
    }
    extraneous.restore(&mut lockfile);
    lockfile.package_order = locations_in_npms_order
        .iter()
        .map(|loc| Cow::Borrowed(loc.as_str()))
        .collect();
    check_manifest_extensions(cwd, runtime, &config, &lockfile, &manifests).map_err(extends)?;
    let mut cli = new_cli();
    let mut lookup = inputs.dirs.lookup(cwd, inputs.env, inputs.home, &config);
    let mut plan = evaluate_inner(
        &command,
        &mut cli,
        &config,
        &config.platform,
        &lockfile,
        Some(&resolved),
        None,
        &manifests,
        Some(cwd),
        &mut FirstReason,
        &mut lookup,
        false,
        KnownPackages {
            unchecked_specs: true,
            is_final_tree: true,
            left_open: LeftOpen::Listed(&open_edges),
            ..KnownPackages::default()
        },
    )
    .map_err(|why| LeftToArborist::NotInstallable(why.to_string()))?;
    let saves = [&plan.lockfile_save, &plan.noop_lockfile_save];
    let loads_bundles = plan.recomputed.bundle_walk.is_some()
        && saves
            .iter()
            .all(|save| save.as_ref().is_some_and(|save| save.contents.is_empty()));
    if !loads_bundles && saves.iter().any(|save| save.is_some()) {
        return Err(left("npm would save the resolved lockfile differently"));
    }
    if plan.saves_lockfile && existing_lockfile != Some(resolved.as_str()) {
        let contents = if loads_bundles {
            String::new()
        } else {
            resolved.clone()
        };
        let save = Box::new(LockfileSave::of_resolved(contents));
        plan.lockfile_save = Some(save.clone());
        plan.noop_lockfile_save = Some(save);
    }
    plan.resolved_here = Some(Box::new(ResolvedHere {
        extraneous,
        configs,
        gypfile_false,
        overridden_peers,
        locations_in_npms_order,
    }));
    let argv = cli.normalized.take().unwrap_or_else(|| args.args.clone());
    Ok(EvaluatedDir {
        decision: Eligibility::Eligible(Box::new(plan)),
        config: Some(config),
        lockfile_raw: Some(resolved),
        manifests: Some(manifests),
        argv,
        integrity_lookup: lookup.stats,
        resolvable: false,
        if_resolved: None,
        if_resolved_unchanged: None,
        installs_if_confirmed: false,
        unresolvable_because: None,
        rules_out_linked: true,
    })
}

const LOCKFILE: &str = "package-lock.json";

fn check_project_files(cwd: &Path, existing_lockfile: Option<&str>) -> Result<(), LeftToArborist> {
    let left = |why| Err(LeftToArborist::Project(why));
    let exists = |name: &str| cwd.join(name).symlink_metadata().is_ok();
    if exists("npm-shrinkwrap.json") || exists("yarn.lock") {
        return left("another lockfile takes part");
    }
    if existing_lockfile.is_none() && (exists("node_modules") || exists(LOCKFILE)) {
        return left("npm resolves from the installed tree");
    }
    if fs::canonicalize(cwd).ok().as_deref() != Some(cwd) {
        return left("the project path goes through a link");
    }
    if existing_lockfile.is_some()
        && fs::OpenOptions::new()
            .write(true)
            .open(cwd.join(LOCKFILE))
            .is_err()
    {
        return left("`package-lock.json` can't be written");
    }
    Ok(())
}

pub(crate) fn cached_bundle_integrity(
    spec: &str,
    config: &NpmConfig,
    argv: &[&str],
    store_root: &Path,
    cacache_dir: &Path,
) -> Option<crate::store::Integrity> {
    let effective = modeled_config(config, &mut CliArgv::plain(argv)).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    crate::resolver::cached_bundle_integrity(
        spec,
        &Caches {
            store_root,
            cacache_dir,
            now_ms: u64::try_from(now.as_millis()).ok()?,
            packument_url: &|name| packument_url(name, &effective).ok(),
        },
        &mut ConfiguredRegistry {
            effective: &effective,
            engines: EngineEvaluator::new(config),
        },
        PeerRules {
            are_edges: !effective.legacy_peer_deps,
            are_strict: config.strict_peer_deps()?,
        },
    )
}

fn modeled_config(
    config: &NpmConfig,
    cli: &mut CliArgv<'_>,
) -> Result<EffectiveConfig, LeftToArborist> {
    let left = LeftToArborist::Project;
    if !config.resolves_like_verified_npm() {
        return Err(left(
            "this npm's resolver isn't one npm-reflink was checked against",
        ));
    }
    let cli_layer = parse_cli_flags_in(
        &mut FirstReason,
        cli,
        config.defines_script_policy_keys(),
        config.npm_major,
    )
    .map_err(|_| left("npm's arguments aren't modeled"))?;
    let sets_unmodeled = [
        &config.global,
        &config.user,
        &config.project,
        &config.env,
        &cli_layer,
    ]
    .iter()
    .flat_map(|layer| &layer.raw_keys)
    .any(|key| UNMODELED_CONFIG.contains(&key.as_str()));
    let effective = flatten_config_in(
        &mut FirstReason,
        config,
        &cli_layer,
        InstallCommand::Install,
        false,
    )
    .map_err(|_| left("npm's config isn't modeled"))?;
    let is_modeled = !sets_unmodeled
        && effective.install_strategy == InstallStrategy::Hoisted
        && effective.save == Some(true)
        && !effective.audit_requested
        && effective.release_cutoff == ReleaseCutoff::Unset
        && !effective.timing
        && normalized_replace_registry_host(&effective.replace_registry_host)
            == normalized_replace_registry_host("npmjs")
        && effective
            .lockfile_version
            .as_deref()
            .is_none_or(|version| version == "3")
        && LOGLEVELS_WITHOUT_RESOLUTION.contains(&effective.loglevel.as_str());
    is_modeled
        .then_some(effective)
        .ok_or(left("npm's config changes how it resolves"))
}

fn root_entry(
    cwd: &Path,
    config: &NpmConfig,
    manifests: &ProjectManifests<'_>,
) -> Result<(Map<String, Value>, DeclaredNames), LeftToArborist> {
    let unusual = || LeftToArborist::Project("`package.json` isn't a plain one");
    let text = manifests.raw_text.get("").ok_or_else(unusual)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(Value::Object(manifest)) = serde_json::from_str::<Value>(text) else {
        return Err(unusual());
    };
    let names = serde_json::from_str(text).map_err(|_| unusual())?;
    let is_plain_text = |key: &str| {
        manifest
            .get(key)
            .is_none_or(|value| value.as_str().is_some_and(|text| !text.is_empty()))
    };
    let is_plain = is_plain_text("name")
        && is_plain_text("version")
        && manifests.workspaces.is_empty()
        && [
            "overrides",
            "workspaces",
            "packageExtensions",
            "patchedDependencies",
        ]
        .iter()
        .all(|key| !manifest.get(*key).is_some_and(js_truthy));
    if !is_plain {
        return Err(unusual());
    }
    let bin_dir = BinDir {
        dir: cwd,
        step: &|| config.top_bin_dir_step(),
    };
    match top_entry_from_disk(
        manifest,
        &manifests.root,
        None,
        &bin_dir,
        false,
        &Map::new(),
    ) {
        TopEntry::Rewritten(entry) => Ok((entry, names)),
        TopEntry::Same | TopEntry::Unmodeled => Err(unusual()),
    }
}
