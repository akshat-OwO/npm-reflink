use super::*;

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
        unresolvable_because: None,
    };

    let (command, args) = match command_and_args(sink, explicit_command, raw_npm_argv, runtime) {
        Ok(parts) => parts,
        Err(reason) => return ineligible(reason),
    };

    let Some(runtime) = runtime else {
        return ineligible(IneligibleReason::UnknownNpmRuntime);
    };
    let config = NpmConfig::load(cwd, env, home, runtime, platform);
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
    let decision = match evaluate_inner(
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
        &mut lookup,
        dirs.resolved_by_npm(),
        dirs.known_by_npm(),
    ) {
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
                            LockfileSaveReason::Recomputed => {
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
    let mut resolvable = resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::WorkspaceOutOfSync { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        );
    if resolved.is_none()
        && InstallCommand::parse(&command) == Some(InstallCommand::Ci)
        && matches!(
            decision,
            Eligibility::Ineligible(
                IneligibleReason::ManifestOutOfSync { .. }
                    | IneligibleReason::DependencyFlags { .. }
            )
        )
    {
        let mut recheck = CliArgv {
            args: &argv_refs,
            command_at: args.command_at,
            nopt: args.nopt,
            normalized: None,
        };
        resolvable = evaluate_inner(
            &command,
            &mut recheck,
            &config,
            &config.platform,
            &lockfile,
            Some(&lock_raw),
            dirs.resolved_key_orders.as_deref(),
            &manifests,
            Some(cwd),
            &mut FirstReason,
            &mut lookup,
            true,
            KnownPackages::default(),
        )
        .is_ok();
    }
    let mut unresolvable_because = None;
    if resolvable
        && InstallCommand::parse(&command) == Some(InstallCommand::Install)
        && let Some(why) = in_place_blocker(cwd, &lockfile)
    {
        resolvable = false;
        unresolvable_because = Some(why);
    }
    let argv = cli.normalized.take().unwrap_or(args.args);
    EvaluatedDir {
        decision,
        config: Some(config),
        lockfile_raw: Some(lock_raw),
        manifests: Some(manifests),
        argv,
        integrity_lookup: lookup.stats,
        resolvable,
        unresolvable_because,
    }
}
