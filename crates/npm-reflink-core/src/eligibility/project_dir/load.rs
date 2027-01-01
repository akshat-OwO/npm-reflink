use super::*;

fn bundle_that_loses_a_package<'p>(plan: &'p Plan, lockfile: &Lockfile<'_>) -> Option<&'p str> {
    let skips = &plan.unpack_skips;
    let mut lost: BTreeMap<&str, &str> = lockfile
        .packages
        .iter()
        .flatten()
        .filter(|(_, entry)| entry.extraneous && entry.in_bundle)
        .filter_map(|(path, _)| Some((path.as_ref(), path.rsplit_once("/node_modules/")?.0)))
        .filter(|(path, _)| !skips.bundled.contains(*path) && !skips.unread_copies.contains(*path))
        .collect();
    if lost.is_empty() || plan.is_linked() {
        return None;
    }
    for node in &plan.nodes {
        lost.remove(node.path.as_str());
    }
    let bundlers: BTreeSet<&str> = lost.into_values().collect();
    plan.nodes
        .iter()
        .filter(|node| node.has_bundle_dependencies)
        .map(|node| node.path.as_str())
        .find(|path| bundlers.contains(path))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the public wrappers' arguments plus the reason sink"
)]
pub(super) fn evaluate_dir_in<S: ReasonSink>(
    cwd: &Path,
    explicit_command: Option<&str>,
    raw_npm_argv: &[String],
    platform: Platform,
    env: &BTreeMap<String, String>,
    home: Option<&Path>,
    runtime: Option<&NpmRuntime>,
    dirs: &IntegrityDirs,
    owned: &BTreeSet<String>,
    sink: &mut S,
) -> EvaluatedDir {
    let ineligible = |reason: IneligibleReason| EvaluatedDir {
        decision: Eligibility::Ineligible(reason),
        config: None,
        lockfile_raw: None,
        manifests: None,
        argv: Vec::new(),
        integrity_lookup: LookupStats::default(),
        resolvable: false,
        if_resolved: None,
        if_resolved_unchanged: None,
        installs_if_confirmed: false,
        unresolvable_because: None,
        rules_out_linked: false,
    };

    let (command, args) = match command_and_args(sink, explicit_command, raw_npm_argv, runtime) {
        Ok(parts) => parts,
        Err(reason) => return ineligible(reason),
    };

    let Some(runtime) = runtime else {
        return ineligible(IneligibleReason::UnknownNpmRuntime);
    };
    let config = NpmConfig::load(cwd, env, home, runtime, platform);
    let rules_out_linked =
        !config.sets_linked_strategy() && !args.args.iter().any(|arg| arg.contains("linked"));
    let ineligible = |reason: IneligibleReason| EvaluatedDir {
        rules_out_linked,
        ..ineligible(reason)
    };
    if let Some(npm) = npm_support::blocked_npm_version(config.npm_version.as_deref(), env)
        && let Err(stop) = sink.report(npm.into())
    {
        return ineligible(stop);
    }

    let shrinkwrap_path = cwd.join("npm-shrinkwrap.json");
    let lock_path = if !shrinkwrap_path.is_file() {
        cwd.join("package-lock.json")
    } else {
        match runtime.npm_major() {
            Some(major) if major >= 12 => cwd.join("package-lock.json"),
            Some(_) => shrinkwrap_path,
            None => {
                return ineligible(IneligibleReason::InvalidLockfile {
                    detail:
                        "`npm-shrinkwrap.json` is present but npm's version is unknown: npm 12 \
                             ignores it, earlier versions prefer it over `package-lock.json`"
                            .to_owned(),
                });
            }
        }
    };

    let resolved = dirs.resolved_lockfile.as_deref();
    let lock_raw =
        match resolved.map_or_else(|| fs::read_to_string(&lock_path), |raw| Ok(raw.to_owned())) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut evaluated = ineligible(IneligibleReason::MissingLockfile {
                    path: lock_path.display().to_string(),
                });
                evaluated.resolvable = install_flags_and_config_supported(&command, &args, &config);
                evaluated.config = Some(config);
                return evaluated;
            }
            Err(err) => {
                return ineligible(IneligibleReason::InvalidLockfile {
                    detail: err.to_string(),
                });
            }
        };

    let mut lockfile = match Lockfile::parse_with_path(&lock_raw, &lock_path) {
        Ok(lock) => lock,
        Err(err) => {
            return ineligible(IneligibleReason::InvalidLockfile {
                detail: err.to_string(),
            });
        }
    };

    dirs.restore_extraneous_flags(&mut lockfile);

    let manifests = match ProjectManifests::load_from_dir_skipping(cwd, owned) {
        Ok(m) => m,
        Err(err) => {
            return ineligible(IneligibleReason::InvalidManifest {
                detail: err.to_string(),
            });
        }
    };

    if let Err(reason) = crate::manifest_extensions::check_manifest_extensions(
        cwd, runtime, &config, &lockfile, &manifests,
    ) && let Err(stop) = sink.report(reason)
    {
        return ineligible(stop);
    }

    let argv_refs: Vec<&str> = args.args.iter().map(String::as_str).collect();
    let mut cli = CliArgv {
        args: &argv_refs,
        command_at: args.command_at,
        nopt: args.nopt,
        normalized: None,
    };
    let mut lookup = dirs.lookup(cwd, env, home, &config);
    let mut evaluate = |lookup: &mut LocalLookup| {
        evaluate_inner(
            &command,
            &mut cli,
            &config,
            &config.platform,
            &lockfile,
            Some(&lock_raw),
            dirs.resolved_key_orders.as_deref(),
            &manifests,
            Some(cwd),
            sink,
            lookup,
            dirs.resolved_by_npm(),
            dirs.known_by_npm(),
        )
    };
    if S::STOPS_AT_FIRST {
        lookup.defer_publish_times();
    }
    let evaluated = evaluate(&mut lookup).and_then(|plan| {
        if lookup.has_deferred()
            && let Some(bundler) = bundle_that_loses_a_package(&plan, &lockfile)
        {
            return Err(missing_resolved(
                bundler,
                &release_age_detail("npm removes a package from its bundle"),
            ));
        }
        match lookup.read_deferred() {
            Ok(false) => Ok(plan),
            Ok(true) => evaluate(&mut lookup),
            Err(TooNew { path, detail }) => {
                Err(missing_resolved(&path, &release_age_detail(&detail)))
            }
        }
    });
    lookup.take_deferred();
    let decision = match evaluated {
        Ok(mut plan) => {
            if let Some(bins) = &dirs.resolved_link_bins {
                plan.link_bins_npm_loaded(bins);
            }
            let needs_write = resolved.is_none()
                && (plan.lockfile_save.is_some() || plan.noop_lockfile_save.is_some());
            if let Some(file) = lock_path.file_name() {
                let file = file.to_string_lossy().into_owned();
                if let Some(save) = plan.lockfile_save.as_mut() {
                    save.file = file.clone();
                }
                if let Some(save) = plan.noop_lockfile_save.as_mut() {
                    save.file = file;
                }
            }
            if needs_write {
                match fs::OpenOptions::new().write(true).open(&lock_path) {
                    Ok(_) => Eligibility::Eligible(Box::new(plan)),
                    Err(err) => {
                        let save_reason = plan
                            .lockfile_save
                            .as_deref()
                            .or(plan.noop_lockfile_save.as_deref())
                            .map(|save| save.reason)
                            .unwrap_or_default();
                        let reason = match save_reason {
                            LockfileSaveReason::ExtraneousPrune => {
                                IneligibleReason::ExtraneousPackage {
                                    path: lock_path.display().to_string(),
                                    detail: format!(
                                        "`npm install` saves this lockfile without the extraneous \
                                         entries, and it can't be written: {err}"
                                    ),
                                }
                            }
                            LockfileSaveReason::NormalizedBin => {
                                IneligibleReason::UnnormalizedBin {
                                    path: lock_path.display().to_string(),
                                    detail: format!(
                                        "`npm install` saves this lockfile with normalized `bin` \
                                         entries, and it can't be written: {err}"
                                    ),
                                }
                            }
                            LockfileSaveReason::TopEntry => IneligibleReason::TopEntryRewrite {
                                path: lock_path.display().to_string(),
                                detail: format!(
                                    "`npm install` saves this lockfile with root or workspace \
                                     entries from `package.json`, and it can't be written: {err}"
                                ),
                            },
                            LockfileSaveReason::Recomputed | LockfileSaveReason::ResolvedHere => {
                                IneligibleReason::LockfileFormatMismatch {
                                    detail: format!(
                                        "`npm install` re-saves `{}` with fields it recomputes, \
                                         and it can't be written: {err}",
                                        lock_path.display()
                                    ),
                                }
                            }
                            LockfileSaveReason::FormatMismatch => {
                                IneligibleReason::LockfileFormatMismatch {
                                    detail: format!(
                                        "`npm install` re-saves `{}` in `package.json`'s format, \
                                         and it can't be written: {err}",
                                        lock_path.display()
                                    ),
                                }
                            }
                        };
                        Eligibility::Ineligible(reason)
                    }
                }
            } else {
                Eligibility::Eligible(Box::new(plan))
            }
        }
        Err(reason) => Eligibility::Ineligible(reason),
    };
    let evaluate_knowing = |lookup: &mut LocalLookup, resolved: bool, known: KnownPackages<'_>| {
        let mut again = CliArgv {
            args: &argv_refs,
            command_at: args.command_at,
            nopt: args.nopt,
            normalized: None,
        };
        evaluate_inner(
            &command,
            &mut again,
            &config,
            &config.platform,
            &lockfile,
            Some(&lock_raw),
            dirs.resolved_key_orders.as_deref(),
            &manifests,
            Some(cwd),
            &mut FirstReason,
            lookup,
            resolved,
            known,
        )
        .ok()
        .filter(|_| !lookup.take_deferred())
        .map(Box::new)
    };
    let evaluate_as_resolved = |lookup: &mut LocalLookup, is_final_tree: bool| {
        let known = KnownPackages {
            is_final_tree,
            ..KnownPackages::default()
        };
        evaluate_knowing(lookup, true, known)
    };
    let evaluate_as_confirmed = |lookup: &mut LocalLookup| {
        let known = KnownPackages {
            unchecked_specs: true,
            ..KnownPackages::default()
        };
        evaluate_knowing(lookup, false, known)
    };
    let only_unchecked = matches!(
        decision,
        Eligibility::Ineligible(IneligibleReason::UncheckedSpec { .. })
    );
    let mut resolvable = resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::UncheckedSpec { .. }
                    | IneligibleReason::WorkspaceOutOfSync { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        );
    let mut if_resolved = None;
    if resolved.is_none()
        && let Eligibility::Ineligible(reason) = &decision
        && (reason.leaves_overrides_to_npm() || reason.leaves_warning_to_npm())
    {
        if_resolved = evaluate_as_resolved(&mut lookup, false);
        resolvable = if_resolved.is_some()
            || (reason.leaves_warning_to_npm()
                && install_flags_and_config_supported(&command, &args, &config));
    }
    let mut installs_if_confirmed = false;
    if resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Ci)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::UncheckedSpec { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        )
    {
        resolvable = evaluate_as_resolved(&mut lookup, false).is_some();
        installs_if_confirmed =
            resolvable && only_unchecked && evaluate_as_confirmed(&mut lookup).is_some();
    }
    let mut unresolvable_because = None;
    if resolvable
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && let Some(why) = in_place_blocker(cwd, &lockfile)
    {
        resolvable = false;
        unresolvable_because = Some(why);
    }
    let if_resolved_unchanged = (resolvable
        && rules_out_linked
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && cwd
            .join(crate::hidden_lockfile::HIDDEN_LOCKFILE_REL)
            .is_file())
    .then(|| {
        only_unchecked
            .then(|| evaluate_as_confirmed(&mut lookup))
            .flatten()
            .map(PlanIfUnchanged::Confirmed)
            .or_else(|| evaluate_as_resolved(&mut lookup, true).map(PlanIfUnchanged::Resolved))
    })
    .flatten();
    let argv = cli.normalized.take().unwrap_or(args.args);
    EvaluatedDir {
        decision,
        config: Some(config),
        lockfile_raw: Some(lock_raw),
        manifests: Some(manifests),
        argv,
        integrity_lookup: lookup.stats,
        resolvable,
        if_resolved,
        if_resolved_unchanged,
        installs_if_confirmed,
        unresolvable_because,
        rules_out_linked,
    }
}
