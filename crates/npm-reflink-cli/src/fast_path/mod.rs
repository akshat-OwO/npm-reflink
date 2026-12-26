mod git_session;
mod native_fetch;
mod prefetch_session;
mod staging_owner;

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read as _, Write as _},
    path::Path,
    process::ExitCode,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use npm_reflink_core::fast_path::{
    FastPathOptions, GitKeys, PublicationOutcome, ResolvedLockfile, is_debug_enabled_in,
    publication_outcome, run_fast_path, run_fast_path_offering_native_fetch,
    run_fast_path_with_git_session, run_fast_path_with_native_fetch,
    run_fast_path_with_prefetch_session, set_publication_listener, take_entries_a_failed_run_used,
};
use npm_reflink_fs::Materializer;

pub(crate) use self::staging_owner::parse_staging_tag;
use self::{
    git_session::StdioGitSession,
    native_fetch::InterruptibleFetch,
    prefetch_session::StdioPrefetchSession,
    staging_owner::{PublicationGate, SessionStagingOwner, ask_session_to_publish},
};
use crate::{
    cli::FastPathArgs,
    entry_check::{ChecksStarting, npm_process, spawn_entry_check},
    hook, progress,
    runtime_env::resolve_runtime_env,
    stdio::{errln, print_out},
    trash::{is_sync_delete_enabled_in, spawn_or_reap_trash},
};

pub(crate) fn run_fast_path_cmd(args: FastPathArgs) -> ExitCode {
    let npm = npm_process();
    let started = SystemTime::now();
    let git = if args.git_keys_stdin {
        let mut raw = String::new();
        if let Err(err) = io::stdin().read_to_string(&mut raw) {
            errln!("npm-reflink fast-path: cannot read Git keys: {err}");
            return ExitCode::FAILURE;
        }
        match serde_json::from_str::<GitKeys>(&raw) {
            Ok(keys) => Some(keys),
            Err(err) => {
                errln!("npm-reflink fast-path: invalid Git keys: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let resolved_lockfile = if args.resolved_lockfile_stdin {
        let raw = match read_framed(&mut io::stdin().lock()) {
            Ok(raw) => raw,
            Err(err) => {
                errln!("npm-reflink fast-path: cannot read the resolved lockfile: {err}");
                return ExitCode::FAILURE;
            }
        };
        match ResolvedLockfile::parse(&raw) {
            Ok(resolved) => Some(Arc::new(resolved)),
            Err(err) => {
                errln!("npm-reflink fast-path: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let post_resolve = resolved_lockfile.is_some();
    let (cwd, resolved) = resolve_runtime_env(args.runtime);
    let debug = is_debug_enabled_in(&resolved.env);
    let mut prefetch_session = args.prefetch_session.then(|| {
        let (session, grants) = StdioPrefetchSession::start(io::stdout());
        let gate = Arc::new(Mutex::new(PublicationGate {
            grants,
            granted: None,
        }));
        (session, gate)
    });
    if post_resolve && let Some((_, gate)) = &prefetch_session {
        let gate = Arc::clone(gate);
        set_publication_listener(Box::new(move || {
            test_delay("NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS");
            ask_session_to_publish(&gate, debug)
        }));
    } else if post_resolve {
        set_publication_listener(Box::new(move || {
            test_delay("NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS");
            let asked = std::time::Instant::now();
            let granted = ask_to_publish() && await_grant(&mut io::stdin().lock());
            if debug {
                errln!(
                    "[npm-reflink] post-resolve: publication {} in {:.2}ms",
                    if granted { "granted" } else { "refused" },
                    asked.elapsed().as_secs_f64() * 1000.0
                );
            }
            if granted {
                test_delay("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS");
            }
            granted
        }));
    }
    let hook_refresh = resolved.home.clone().and_then(|home| {
        let env: BTreeMap<String, String> = ["NODE_OPTIONS", "NPM_REFLINK_BIN"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), resolved.env.get(key)?.clone())))
            .collect();
        std::thread::Builder::new()
            .name("hook-refresh".to_owned())
            .spawn(move || refresh_stale_hook(&env, &home, debug))
            .ok()
    });
    let defer_delete = !is_sync_delete_enabled_in(&resolved.env);
    let display = match args.progress_fd {
        Some(fd) if !args.git_session && !args.prefetch_session => progress::TtyProgress::open(
            fd,
            args.progress_since,
            args.progress_columns,
            args.progress_resumed,
        ),
        _ => None,
    };
    if let Some(display) = &display {
        npm_reflink_core::progress::set_reporter(display.reporter());
    }
    let opts = FastPathOptions {
        cwd,
        npm_major: args.npm_major,
        command: args.command,
        npm_argv: args.npm_argv,
        platform: resolved.platform,
        env: resolved.env,
        home: resolved.home,
        runtime: resolved.runtime,
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: args.fallback_on_root_scripts,
        debug,
        git,
        defer_delete,
        prefetch: args.prefetch,
        resolved_lockfile,
        confirmed_by_npm: args.confirmed_by_npm,
    };

    let checks_starting = ChecksStarting::while_installing(&opts.cwd, started, npm.as_ref());
    let mut materializer = Materializer::new();
    if post_resolve
        && prefetch_session.is_none()
        && let Some(tag) = &args.staging_tag
    {
        materializer = materializer.with_staging_owner(Arc::new(SessionStagingOwner {
            cwd: opts.cwd.clone(),
            tag: tag.clone(),
            debug,
            gate: None,
        }));
    }
    let outcome = if args.git_session {
        let mut session = StdioGitSession {
            input: io::stdin(),
            output: io::stdout(),
        };
        run_fast_path_with_git_session(&opts, &materializer, &mut session)
    } else if let Some((mut session, gate)) = prefetch_session.take() {
        let materializer = match args.staging_tag {
            Some(tag) => materializer.with_staging_owner(Arc::new(SessionStagingOwner {
                cwd: opts.cwd.clone(),
                tag,
                debug,
                gate: Some(gate),
            })),
            None => materializer,
        };
        run_fast_path_with_prefetch_session(&opts, &materializer, &mut session)
    } else if let Some(budget) = args.native_fetch_ms {
        let mut fetch = InterruptibleFetch::new(Duration::from_millis(budget));
        let installed = run_fast_path_with_native_fetch(&opts, &materializer, &mut fetch);
        fetch.end_process_unless_npm_reports();
        installed
    } else if args.offer_native_fetch {
        let mut fetch = InterruptibleFetch::new(Duration::ZERO);
        run_fast_path_offering_native_fetch(&opts, &materializer, &mut fetch)
    } else {
        run_fast_path(&opts, &materializer)
    };
    checks_starting.finish();
    let report = display.map(progress::TtyProgress::finish);
    if let Some(refresh) = hook_refresh {
        let _ = refresh.join();
    }
    match outcome {
        Ok(mut result) => {
            result.progress_report = report;
            if let Some(trash) = &result.deferred_trash {
                spawn_or_reap_trash(trash);
            }
            if let Some(used) = &result.used_entries {
                let _ = spawn_entry_check(used, &opts.cwd, started, npm.as_ref());
            }
            match serde_json::to_string(&result) {
                Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
                Err(err) => {
                    errln!("failed to serialize fast-path result: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            errln!("npm-reflink fast-path internal error: {err}");
            if let Some(used) = take_entries_a_failed_run_used() {
                let _ = spawn_entry_check(&used, &opts.cwd, started, npm.as_ref());
            }
            if post_resolve {
                match publication_outcome() {
                    PublicationOutcome::RolledBack => {
                        return print_out("{\"notice\":\"rolledBack\"}\n", ExitCode::FAILURE);
                    }
                    PublicationOutcome::Incomplete => {
                        errln!("npm-reflink fast-path: node_modules may hold part of the update");
                    }
                    PublicationOutcome::Untouched => {}
                }
            }
            ExitCode::FAILURE
        }
    }
}

fn refresh_stale_hook(env: &BTreeMap<String, String>, home: &Path, debug: bool) {
    let current_exe = std::env::current_exe()
        .ok()
        .map(|p| fs::canonicalize(&p).unwrap_or(p));
    match hook::refresh_stale_hook(env, home, current_exe.as_deref()) {
        Ok(Some(old)) if debug => errln!(
            "[npm-reflink] hook: rewrote {} from {old} to {}",
            hook::hook_file_path(home).display(),
            hook::HOOK_VERSION
        ),
        Err(err) if debug => errln!(
            "[npm-reflink] hook: could not rewrite {}: {err}",
            hook::hook_file_path(home).display()
        ),
        _ => {}
    }
}

fn read_framed(input: &mut impl io::BufRead) -> io::Result<String> {
    let mut header = String::new();
    input.read_line(&mut header)?;
    let len: usize = header.trim_end_matches('\n').parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected a length line, got {header:?}"),
        )
    })?;
    let mut bytes = Vec::new();
    let read = input.take(len as u64).read_to_end(&mut bytes)?;
    if read != len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("expected {len} bytes, got {read}"),
        ));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn ask_to_publish() -> bool {
    let mut out = io::stdout().lock();
    out.write_all(b"{\"notice\":\"publishing\"}\n")
        .and_then(|()| out.flush())
        .is_ok()
}

fn await_grant(input: &mut impl io::BufRead) -> bool {
    let mut line = String::new();
    matches!(input.read_line(&mut line), Ok(n) if n > 0)
        && is_publication_grant(line.trim_end_matches('\n'))
}

pub(crate) fn is_publication_grant(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|value| {
        value.as_object().is_some_and(|object| {
            object.len() == 1 && object.get("publish") == Some(&serde_json::Value::Bool(true))
        })
    })
}

fn test_delay(var: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(ms) = std::env::var(var)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
    else {
        return;
    };
    errln!("[npm-reflink] test delay: {var}={ms}");
    std::thread::sleep(std::time::Duration::from_millis(ms));
}
