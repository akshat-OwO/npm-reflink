#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

mod admin;
mod hook;
mod progress;
mod stdio;
mod worker;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, BufRead as _, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, ExitCode, Stdio},
    sync::{Arc, Mutex, mpsc},
};

use clap::{Args, Parser, Subcommand};
use npm_reflink_core::{
    bin_links::{PlannedBinLink, relink_bins},
    eligibility::{InstallCommand, NpmRuntime, Platform, evaluate_dir, group_reasons},
    fast_path::{
        DeferredTrash, FastPathOptions, FastPathResult, GitKeys, GitSession, GitSessionError,
        PrefetchEvent, PrefetchSession, PublicationOutcome, PublishedTree, ResolvedLockfile,
        SYNC_DELETE_ENV, all_reasons, is_debug_enabled_in, publication_outcome,
        rollback_publication, run_fast_path, run_fast_path_with_git_session,
        run_fast_path_with_prefetch_session, set_publication_listener,
    },
    store::{Integrity, Store},
};
use npm_reflink_fs::{Materializer, StagingOwner};
use stdio::{errln, print_out};

/// Speeds up npm ci and npm install with a machine-wide Package Store.
#[derive(Debug, Parser)]
#[command(name = "npm-reflink", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Evaluate Fast-Path Install eligibility and print the decision as JSON.
    #[command(hide = true)]
    Plan(PlanArgs),

    /// Execute Fast-Path Install and print a single JSON decision object on stdout.
    #[command(hide = true)]
    FastPath(FastPathArgs),

    /// Write the hook and load it from your shell profiles via `NODE_OPTIONS`.
    Enable(admin::EnableArgs),

    /// Remove the npm-reflink blocks from your shell profiles.
    Disable(admin::DisableArgs),

    /// Show Package Store usage and whether the hook is active in this shell.
    Status(admin::StatusArgs),

    /// Delete Store Entries that have not been used recently.
    Gc(admin::GcArgs),

    /// Check the installation, the store, and npm, and explain what to fix.
    Doctor(admin::DoctorArgs),

    /// Manage the Node.js preload hook (`hook.cjs`).
    Hook(HookArgs),

    /// Roll back a Fast-Path publication after a required lifecycle script failed. Reads the
    /// `publishedTrees` JSON array from stdin and prints a JSON outcome.
    #[command(hide = true)]
    RollbackPublication(RollbackPublicationArgs),

    /// Link a bin phase's `.bin` entries that a lifecycle script ran before. Reads the phase's
    /// `links` JSON array from stdin and prints how many changed.
    #[command(hide = true)]
    RelinkBins(RelinkBinsArgs),

    /// Serve `hook.cjs` Extract Hook requests as NDJSON over stdin/stdout until stdin closes.
    #[command(hide = true)]
    Worker(WorkerArgs),

    /// Unpack the tarball arriving on stdin into the Package Store as it downloads, and print a
    /// JSON outcome.
    #[command(hide = true)]
    IngestStream(IngestStreamArgs),

    /// Delete displaced `node_modules` directories previously parked under `<store>/v2/trash/`.
    #[command(hide = true)]
    ReapTrash(ReapTrashArgs),
}

#[derive(Debug, Args)]
struct ReapTrashArgs {
    /// Package Store root holding `v2/trash/`.
    #[arg(long)]
    store_dir: PathBuf,

    /// Basenames (`.tmp-del-*`) directly under `<store>/v2/trash/` to delete.
    #[arg(required = true)]
    entries: Vec<OsString>,
}

#[derive(Debug, Args)]
struct IngestStreamArgs {
    /// Package Store root. Defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`.
    #[arg(long)]
    store_dir: Option<PathBuf>,

    /// The tarball's SHA-512 SRI; nothing is stored unless the tarball matches it.
    #[arg(long)]
    integrity: String,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    /// Package Store root. Defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`.
    #[arg(long)]
    store_dir: Option<PathBuf>,

    /// npm `_cacache` directory to bridge tarballs from. Defaults to npm's default cache.
    #[arg(long)]
    cacache_dir: Option<PathBuf>,

    /// Number of request threads. Defaults to the available parallelism, capped at 8.
    #[arg(long)]
    threads: Option<std::num::NonZeroUsize>,
}

#[derive(Debug, Args)]
struct RollbackPublicationArgs {
    /// Project root containing the published `node_modules`.
    #[arg(long)]
    cwd: PathBuf,

    /// npm install command that published the trees (`ci` or `install`).
    #[arg(long)]
    command: String,
}

#[derive(Debug, Args)]
struct RelinkBinsArgs {
    /// Project root the links are relative to.
    #[arg(long)]
    cwd: PathBuf,
}

#[derive(Debug, Args)]
struct HookArgs {
    #[command(subcommand)]
    command: HookCommand,
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Ensure `~/.npm-reflink/hook.cjs` is up to date and print its path.
    Path,
}

/// Shared project, platform, and Node/npm runtime arguments reused by `plan` and `fast-path`.
#[derive(Debug, Args)]
struct RuntimeArgs {
    /// Project directory containing `package.json` and `package-lock.json`.
    #[arg(long, default_value = ".")]
    cwd: PathBuf,

    /// Target OS (`process.platform`, e.g. `darwin`, `linux`, `win32`).
    #[arg(long)]
    os: Option<String>,

    /// Target CPU architecture (`process.arch`, e.g. `arm64`, `x64`).
    #[arg(long)]
    cpu: Option<String>,

    /// Target Linux libc family (`glibc`, `musl`, or `none` to clear).
    #[arg(long)]
    libc: Option<String>,

    /// Node binary that runs npm (`process.execPath`). Defaults to `node` on `PATH`.
    #[arg(long)]
    node: Option<PathBuf>,

    /// npm's package directory (holds npm's `package.json` and builtin `npmrc`). Defaults to the
    /// package behind `npm` on `PATH`.
    #[arg(long)]
    npm_dir: Option<PathBuf>,

    /// Active Node.js version string (`process.version`, e.g. `v24.18.0`). When omitted, engine
    /// checks query `<node> -v` lazily only if needed.
    #[arg(long)]
    node_version: Option<String>,
}

#[derive(Debug, Args)]
struct PlanArgs {
    #[command(flatten)]
    runtime: RuntimeArgs,

    /// Keep checking after the first reason and list every reason the install falls back to
    /// vanilla npm, grouped for reading. Add `--json` for the full list as JSON.
    #[arg(long)]
    all_reasons: bool,

    /// Print JSON. This is already the default without `--all-reasons`.
    #[arg(long)]
    json: bool,

    /// Raw npm arguments passed after `--` (for example `-- ci --no-audit`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    npm_argv: Vec<String>,
}

#[derive(Debug, Args)]
struct FastPathArgs {
    #[command(flatten)]
    runtime: RuntimeArgs,

    /// Active npm major version (passed by `hook.cjs`).
    #[arg(long)]
    npm_major: Option<u32>,

    /// npm install command (`ci` or `install`). When omitted, split from `npm_argv`.
    #[arg(long)]
    command: Option<String>,

    /// Fall back before touching `node_modules` if npm lacks the private lifecycle API and any
    /// root, dependency, or workspace lifecycle script would run.
    #[arg(long)]
    fallback_on_root_scripts: bool,

    /// Read the Git Memo keys of the lockfile's Git dependencies from `stdin` as JSON (passed by
    /// `hook.cjs` after a run answered `git`; see `GitKeys`).
    #[arg(long, conflicts_with = "git_session")]
    git_keys_stdin: bool,

    /// Keep one run open while the hook builds Git Memo keys (passed by `hook.cjs` after a run
    /// answered `git`): print each `git`, `git_probe`, or `prefetch` answer as one JSON line, then
    /// read the hook's `GitKeys` as one JSON line from `stdin` and continue the same run with
    /// them, until the final answer. Closing `stdin` instead ends the run as a fallback.
    #[arg(long)]
    git_session: bool,

    /// Keep one run open for every Fast-Path Prefetch round of a lockfile without Git
    /// dependencies (passed by `hook.cjs` after a run answered `prefetch` with `earlyStaging`).
    /// The hook fetches that answer's round at once, which this run plans again without
    /// answering it. It reads from `stdin` one JSON line per Store Entry the hook stored
    /// (`{"stored":"<integrity>"}`), which the run materializes into its staging trees at once,
    /// then `{"fetched":true}` (with `"cacheOnly":true` when the round fetched packages without a
    /// SHA-512) once the round is fetched. It prints the answer of each later round as one JSON
    /// line. Closing `stdin` before a round is fetched ends the run as a fallback.
    #[arg(
        long,
        conflicts_with_all = ["git_session", "git_keys_stdin"],
        requires = "prefetch",
        group = "staging_owner"
    )]
    prefetch_session: bool,

    /// The nonce the hook chose for this run's staging trees, 16 to 64 lowercase hex digits
    /// (passed by `hook.cjs` with `--prefetch-session` or `--resolved-lockfile-stdin`). Each
    /// staging tree is then named `<target>.npm-reflink-tmp-<pid>-<tag>` and announced as
    /// `{"notice":"staging","path":…}` (relative to `--cwd`) before it is created, so the hook
    /// removes exactly those trees when the run ends before it publishes without cleaning up (a
    /// signal, a crash). With `--prefetch-session`, before the first swap of a live tree, the run
    /// also prints `{"notice":"publishing"}` and publishes only once the hook answers
    /// `{"publish":true}` on `stdin`: the hook never ends a run that publishes.
    #[arg(long, value_name = "HEX", requires = "staging_owner", value_parser = parse_staging_tag)]
    staging_tag: Option<String>,

    /// When some registry packages are in neither the Package Store nor `_cacache`, or some Git
    /// dependencies have no usable Git Memo record, answer `prefetch` with them instead of
    /// falling back (passed by `hook.cjs`, which fetches and prepares them with npm's pacote,
    /// then answers the Git session or runs the Fast-Path again without this flag).
    #[arg(long)]
    prefetch: bool,

    /// Draw the install's progress on this file descriptor, a terminal (passed by `hook.cjs` as
    /// its stderr). Ignored with `--git-session` and `--prefetch-session`, whose hook draws its
    /// own.
    #[arg(long, value_name = "FD")]
    progress_fd: Option<u32>,

    /// When the install started, in ms since the Unix epoch: the progress display shows nothing
    /// before 200 ms into the install.
    #[arg(long, value_name = "MS", requires = "progress_fd")]
    progress_since: Option<u64>,

    /// Width of the terminal the progress display draws on.
    #[arg(long, value_name = "COLUMNS", requires = "progress_fd")]
    progress_columns: Option<usize>,

    /// An earlier run of this install already showed reading the lockfile and checking the
    /// Package Store: leave those steps out.
    #[arg(long, requires = "progress_fd")]
    progress_resumed: bool,

    /// Read from `stdin` the lockfile npm's Arborist resolved for this `npm install` and is about
    /// to save, and install it in place of the project's `package-lock.json` (passed by `hook.cjs`
    /// after `buildIdealTree`). Falls back on any dependency or workspace lifecycle script, leaves
    /// the root's scripts and the lockfile to npm, and lists what changed in the answer's `diff`.
    /// The lockfile comes as its length in bytes on a line of its own, then the bytes. Before its
    /// first change to `node_modules`, the run prints `{"notice":"publishing"}` and changes it
    /// only once the hook answers `{"publish":true}` on `stdin`; anything else, `stdin` closing
    /// included, ends the run without changing it.
    #[arg(
        long,
        conflicts_with_all = ["git_session", "git_keys_stdin", "prefetch_session"],
        group = "staging_owner"
    )]
    resolved_lockfile_stdin: bool,

    /// Raw npm arguments passed after `--` (for example `-- --no-audit`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    npm_argv: Vec<String>,
}

fn main() -> ExitCode {
    // Read the umask while the process has a single thread: on macOS reading it briefly
    // replaces it, which must not race with threads creating files.
    npm_reflink_fs::process_umask();
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS,
        Some(Command::Plan(args)) => run_plan(args),
        Some(Command::FastPath(args)) => run_fast_path_cmd(args),
        Some(Command::Enable(args)) => admin::run_enable(args),
        Some(Command::Disable(args)) => admin::run_disable(args),
        Some(Command::Status(args)) => admin::run_status(args),
        Some(Command::Gc(args)) => admin::run_gc(args),
        Some(Command::Doctor(args)) => admin::run_doctor(args),
        Some(Command::Hook(args)) => run_hook_cmd(args),
        Some(Command::RollbackPublication(args)) => run_rollback_publication_cmd(args),
        Some(Command::RelinkBins(args)) => run_relink_bins_cmd(&args),
        Some(Command::Worker(args)) => worker::run(worker::WorkerOptions {
            store_dir: args.store_dir,
            cacache_dir: args.cacache_dir,
            threads: args.threads,
        }),
        Some(Command::IngestStream(args)) => {
            worker::run_ingest_stream(args.store_dir, &args.integrity)
        }
        Some(Command::ReapTrash(args)) => run_reap_trash_cmd(args),
    }
}

fn run_reap_trash_cmd(args: ReapTrashArgs) -> ExitCode {
    let store = Store::new(&args.store_dir);
    let mut failed = false;
    for entry in &args.entries {
        if let Err(err) = store.remove_trash_entry(entry) {
            errln!(
                "npm-reflink reap-trash: failed to remove `{}`: {err}",
                entry.to_string_lossy()
            );
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run_rollback_publication_cmd(args: RollbackPublicationArgs) -> ExitCode {
    let command = match args.command.as_str() {
        "ci" | "clean-install" => InstallCommand::Ci,
        "install" | "i" | "add" => InstallCommand::Install,
        other => {
            errln!("npm-reflink rollback-publication: unsupported command `{other}`");
            return ExitCode::FAILURE;
        }
    };
    let trees: Vec<PublishedTree> = match serde_json::from_reader(std::io::stdin().lock()) {
        Ok(trees) => trees,
        Err(err) => {
            errln!("npm-reflink rollback-publication: invalid published trees JSON: {err}");
            return ExitCode::FAILURE;
        }
    };
    match rollback_publication(&args.cwd, command, &trees, &Materializer::new()) {
        Ok(outcome) => match serde_json::to_string(&outcome) {
            Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
            Err(err) => {
                errln!("failed to serialize rollback outcome: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            errln!("npm-reflink rollback-publication internal error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_relink_bins_cmd(args: &RelinkBinsArgs) -> ExitCode {
    let links: Vec<PlannedBinLink> = match serde_json::from_reader(std::io::stdin().lock()) {
        Ok(links) => links,
        Err(err) => {
            errln!("npm-reflink relink-bins: invalid links JSON: {err}");
            return ExitCode::FAILURE;
        }
    };
    match relink_bins(&args.cwd, &links, npm_reflink_fs::process_umask()) {
        Ok(relinked) => print_out(&format!("{relinked}\n"), ExitCode::SUCCESS),
        Err(err) => {
            errln!("npm-reflink relink-bins: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_hook_cmd(args: HookArgs) -> ExitCode {
    match args.command {
        HookCommand::Path => {
            let Some(home) = home_dir_from_env().map(PathBuf::from) else {
                errln!("npm-reflink hook path: could not determine home directory");
                return ExitCode::FAILURE;
            };
            let current_exe = std::env::current_exe()
                .ok()
                .map(|p| fs::canonicalize(&p).unwrap_or(p));
            match hook::ensure_hook_file(&home, current_exe.as_deref()) {
                Ok(path) => print_out(&format!("{}\n", path.display()), ExitCode::SUCCESS),
                Err(err) => {
                    errln!("npm-reflink hook path: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

struct ResolvedEnv {
    platform: Platform,
    env: BTreeMap<String, String>,
    home: Option<PathBuf>,
    runtime: Option<NpmRuntime>,
}

fn resolve_runtime_env(args: RuntimeArgs) -> (PathBuf, ResolvedEnv) {
    let detected = Platform::detect_best_effort();
    let os = args.os.unwrap_or(detected.os);
    let cpu = args.cpu.unwrap_or(detected.cpu);
    let libc = match args.libc {
        Some(raw) if raw.is_empty() || raw.eq_ignore_ascii_case("none") => None,
        Some(raw) => Some(raw),
        None if os == "linux" => detected.libc,
        None => None,
    };
    let platform = Platform::new(os, cpu, libc);

    let env = npm_reflink_core::eligibility::collect_env(std::env::vars());
    let home = home_dir_from_env().map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let runtime =
        args.node
            .or_else(|| find_on_path(path_var.as_ref(), "node"))
            .zip(args.npm_dir.or_else(|| {
                find_on_path(path_var.as_ref(), "npm").and_then(|bin| npm_dir_of(&bin))
            }))
            .map(|(node_exec_path, npm_dir)| NpmRuntime {
                node_exec_path,
                npm_dir,
                node_version: args.node_version,
            });

    (
        args.cwd,
        ResolvedEnv {
            platform,
            env,
            home,
            runtime,
        },
    )
}

fn run_plan(args: PlanArgs) -> ExitCode {
    let (cwd, resolved) = resolve_runtime_env(args.runtime);
    if args.all_reasons {
        return run_plan_all_reasons(cwd, resolved, args.npm_argv, args.json);
    }
    let decision = evaluate_dir(
        &cwd,
        &args.npm_argv,
        resolved.platform,
        &resolved.env,
        resolved.home.as_deref(),
        resolved.runtime.as_ref(),
    );

    match serde_json::to_string_pretty(&decision) {
        Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
        Err(err) => {
            errln!("failed to serialize plan decision: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_plan_all_reasons(
    cwd: PathBuf,
    resolved: ResolvedEnv,
    npm_argv: Vec<String>,
    json: bool,
) -> ExitCode {
    let opts = FastPathOptions {
        cwd,
        npm_major: None,
        command: None,
        npm_argv,
        platform: resolved.platform,
        env: resolved.env,
        home: resolved.home,
        runtime: resolved.runtime,
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        git: None,
        debug: false,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
    };
    let reasons = all_reasons(&opts);
    let status = if reasons.is_empty() {
        "eligible"
    } else {
        "ineligible"
    };

    if json {
        let out = serde_json::json!({ "status": status, "reasons": reasons });
        return match serde_json::to_string_pretty(&out) {
            Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
            Err(err) => {
                errln!("failed to serialize plan reasons: {err}");
                ExitCode::FAILURE
            }
        };
    }

    if reasons.is_empty() {
        return print_out(
            "Eligible for the Fast-Path Install. The Package Store and the existing \
             `node_modules` are not checked.\n",
            ExitCode::SUCCESS,
        );
    }
    let count = reasons.len();
    let noun = if count == 1 { "reason" } else { "reasons" };
    let mut text = format!("Not eligible for the Fast-Path Install ({count} {noun}):\n");
    for group in group_reasons(&reasons) {
        text.push_str(&format!("  - {group}\n"));
    }
    print_out(&text, ExitCode::SUCCESS)
}

fn run_fast_path_cmd(args: FastPathArgs) -> ExitCode {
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
        // `Stdin` buffers for the whole process, so the grant is read past the frame later.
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
    // The hook ends a post-resolve run only before it lets the run change `node_modules`, and
    // fails the install when the run stops after that without putting everything back (see
    // `runPostResolve` in `hook.cjs`).
    if post_resolve {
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
    // Off the install's path: comparing the hook renders it, about half a millisecond.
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
    };

    let mut materializer = Materializer::new();
    // A post-resolve run's publication listener (above) gates its publication: the owner only
    // names and announces its staging trees.
    if post_resolve && let Some(tag) = &args.staging_tag {
        materializer = materializer.with_staging_owner(Arc::new(SessionStagingOwner {
            cwd: opts.cwd.clone(),
            tag: tag.clone(),
            debug,
            gate: None,
        }));
    }
    let outcome = if args.git_session {
        let mut session = StdioGitSession {
            input: io::stdin().lock(),
            output: io::stdout(),
        };
        run_fast_path_with_git_session(&opts, &materializer, &mut session)
    } else if args.prefetch_session {
        let (mut session, grants) = StdioPrefetchSession::start(io::stdout());
        let materializer = match args.staging_tag {
            Some(tag) => materializer.with_staging_owner(Arc::new(SessionStagingOwner {
                cwd: opts.cwd.clone(),
                tag,
                debug,
                gate: Some(Mutex::new(PublicationGate {
                    grants,
                    granted: None,
                })),
            })),
            None => materializer,
        };
        run_fast_path_with_prefetch_session(&opts, &materializer, &mut session)
    } else {
        run_fast_path(&opts, &materializer)
    };
    // Cleared before the answer, so the hook draws on a clean line.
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

/// Rewrites a stale `~/.npm-reflink/hook.cjs` (see [`hook::refresh_stale_hook`]). A failure only
/// leaves the old hook for the next install, so it is logged under `NPM_REFLINK_DEBUG` and
/// otherwise ignored.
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

/// The `--git-session` protocol: each answer is one JSON line on `output`, and each reply one
/// JSON line of [`GitKeys`] on `input`.
struct StdioGitSession<R, W> {
    input: R,
    output: W,
}

impl<R: io::BufRead, W: io::Write> GitSession for StdioGitSession<R, W> {
    fn exchange(&mut self, answer: &FastPathResult) -> Result<GitKeys, GitSessionError> {
        let json = serde_json::to_string(answer).map_err(io::Error::other)?;
        writeln!(self.output, "{json}")?;
        self.output.flush()?;
        let mut line = String::new();
        if self.input.read_line(&mut line)? == 0 {
            return Err(GitSessionError::Closed);
        }
        serde_json::from_str(&line).map_err(|err| GitSessionError::Invalid(err.to_string()))
    }
}

/// The `--prefetch-session` protocol: each answer is one JSON line on `output`. A thread reads the
/// hook's events from `stdin`, so the run materializes while the hook keeps writing.
struct StdioPrefetchSession<W> {
    events: mpsc::Receiver<Result<PrefetchEvent, GitSessionError>>,
    output: W,
}

impl<W: io::Write> StdioPrefetchSession<W> {
    /// Starts reading the hook's lines. Returns the session and the receiver of the hook's
    /// `{"publish":true}` grants (see [`SessionStagingOwner`]), which disconnects once `stdin`
    /// closes.
    fn start(output: W) -> (Self, mpsc::Receiver<()>) {
        let (send, events) = mpsc::channel();
        let (grant, grants) = mpsc::channel();
        let failed = send.clone();
        // Left running at exit: the run never waits for it after its answer.
        let reader = std::thread::Builder::new()
            .name("prefetch-session".to_owned())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    if let Ok(line) = &line
                        && is_publication_grant(line)
                    {
                        let _ = grant.send(());
                        continue;
                    }
                    let event = line
                        .map_err(GitSessionError::Io)
                        .and_then(|line| parse_prefetch_event(&line));
                    let invalid = event.is_err();
                    if send.send(event).is_err() || invalid {
                        return;
                    }
                }
                let _ = send.send(Err(GitSessionError::Closed));
            });
        if let Err(err) = reader {
            let _ = failed.send(Err(GitSessionError::Io(err)));
        }
        (Self { events, output }, grants)
    }
}

/// Reads one frame of `--resolved-lockfile-stdin`: its length in bytes in decimal on a line of
/// its own, then that many bytes of UTF-8. `stdin` stays open after it, for the hook's grant.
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

/// Prints `{"notice":"publishing"}`, which asks the hook to let the run publish.
fn ask_to_publish() -> bool {
    let mut out = io::stdout().lock();
    out.write_all(b"{\"notice\":\"publishing\"}\n")
        .and_then(|()| out.flush())
        .is_ok()
}

/// Waits for the hook's answer to `{"notice":"publishing"}`: whether its next line on `input` is
/// `{"publish":true}`. Anything else, `stdin` closing included, refuses.
fn await_grant(input: &mut impl io::BufRead) -> bool {
    let mut line = String::new();
    matches!(input.read_line(&mut line), Ok(n) if n > 0)
        && is_publication_grant(line.trim_end_matches('\n'))
}

/// Whether `line` is the hook's `{"publish":true}`, which lets a session publish.
fn is_publication_grant(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|value| {
        value.as_object().is_some_and(|object| {
            object.len() == 1 && object.get("publish") == Some(&serde_json::Value::Bool(true))
        })
    })
}

/// A `--staging-tag`: 16 to 64 lowercase hex digits.
fn parse_staging_tag(raw: &str) -> Result<String, String> {
    if (16..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(raw.to_owned())
    } else {
        Err("expected 16 to 64 lowercase hex digits".to_owned())
    }
}

/// The hook's side of a run's staging and publication (`--staging-tag`): announces each staging
/// tree on `stdout` before it exists, and in a prefetch session asks before the first swap.
#[derive(Debug)]
struct SessionStagingOwner {
    cwd: PathBuf,
    tag: String,
    debug: bool,
    /// A prefetch session's grant. `None` for a post-resolve run, whose publication listener
    /// asks the hook before the run first changes a live tree (see `set_publication_listener`).
    gate: Option<Mutex<PublicationGate>>,
}

#[derive(Debug)]
struct PublicationGate {
    grants: mpsc::Receiver<()>,
    /// The hook's answer, once asked.
    granted: Option<bool>,
}

impl SessionStagingOwner {
    fn notice(&self, notice: &serde_json::Value) -> io::Result<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{notice}")?;
        out.flush()
    }
}

impl StagingOwner for SessionStagingOwner {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn announce_staging(&self, staging: &Path) -> io::Result<()> {
        let rel = staging
            .strip_prefix(&self.cwd)
            .ok()
            .and_then(|rel| {
                rel.components()
                    .map(|component| match component {
                        std::path::Component::Normal(part) => part.to_str(),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|parts| !parts.is_empty())
            .ok_or_else(|| {
                io::Error::other(format!(
                    "staging tree {} is not a plain path under the project",
                    staging.display()
                ))
            })?;
        self.notice(&serde_json::json!({ "notice": "staging", "path": rel.join("/") }))
    }

    fn begin_publication(&self) -> io::Result<()> {
        let Some(gate) = &self.gate else {
            return Ok(());
        };
        let mut gate = gate
            .lock()
            .map_err(|_| io::Error::other("publication gate poisoned"))?;
        let granted = match gate.granted {
            Some(granted) => granted,
            None => {
                let asked = std::time::Instant::now();
                let granted = self
                    .notice(&serde_json::json!({ "notice": "publishing" }))
                    .is_ok()
                    && gate.grants.recv().is_ok();
                gate.granted = Some(granted);
                if self.debug {
                    errln!(
                        "[npm-reflink] prefetch session: publication {} in {:.2}ms",
                        if granted { "granted" } else { "refused" },
                        asked.elapsed().as_secs_f64() * 1000.0
                    );
                }
                if granted {
                    test_delay("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS");
                }
                granted
            }
        };
        if granted {
            Ok(())
        } else {
            Err(io::Error::other(
                "the hook ended the session before it published",
            ))
        }
    }
}

/// One line from the hook: `{"stored":"<integrity>"}`, or `{"fetched":true}` with
/// `"cacheOnly":true` when the round fetched packages without a SHA-512.
fn parse_prefetch_event(line: &str) -> Result<PrefetchEvent, GitSessionError> {
    let invalid = || GitSessionError::Invalid(format!("unknown event: {line}"));
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|err| GitSessionError::Invalid(err.to_string()))?;
    if let Some(stored) = value.get("stored") {
        let integrity = stored.as_str().ok_or_else(invalid)?;
        return Integrity::parse(integrity)
            .map(PrefetchEvent::Stored)
            .map_err(|err| GitSessionError::Invalid(err.to_string()));
    }
    match value.get("fetched") {
        Some(serde_json::Value::Bool(true)) => Ok(PrefetchEvent::Fetched {
            cache_only: match value.get("cacheOnly") {
                None => false,
                Some(serde_json::Value::Bool(cache_only)) => *cache_only,
                Some(_) => return Err(invalid()),
            },
        }),
        _ => Err(invalid()),
    }
}

impl<W: io::Write> PrefetchSession for StdioPrefetchSession<W> {
    fn answer(&mut self, answer: &FastPathResult) -> Result<(), GitSessionError> {
        let json = serde_json::to_string(answer).map_err(io::Error::other)?;
        writeln!(self.output, "{json}")?;
        self.output.flush()?;
        Ok(())
    }

    fn next_event(&mut self) -> Result<PrefetchEvent, GitSessionError> {
        let event = self.events.recv().unwrap_or(Err(GitSessionError::Closed));
        delay_event_for_tests(&event);
        event
    }

    fn poll_event(&mut self) -> Option<Result<PrefetchEvent, GitSessionError>> {
        let event = self.events.try_recv().ok();
        if let Some(event) = &event {
            delay_event_for_tests(event);
        }
        event
    }

    fn round_staged(&mut self) {
        test_delay("NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS");
    }
}

/// See [`test_delay`].
fn delay_event_for_tests(event: &Result<PrefetchEvent, GitSessionError>) {
    if matches!(event, Err(GitSessionError::Closed)) {
        test_delay("NPM_REFLINK_TEST_SESSION_CLOSE_DELAY_MS");
    }
}

/// Test-only delays of a prefetch session, in debug builds only: sleeps for the milliseconds in
/// `var`, so a test can hold the session at one step past the hook's timeout. Release builds
/// ignore the variables. Each delay it applies is logged on `stderr`, so a test can check it held
/// the session.
///
/// - `NPM_REFLINK_TEST_SESSION_CLOSE_DELAY_MS`: once the hook closed `stdin`, before the session
///   cleans up its staging trees.
/// - `NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS`: once the session staged the packages of a round
///   the hook reported fetched, before it plans again.
/// - `NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS`: once the hook let the session (or a
///   `--resolved-lockfile-stdin` run) publish, before its first swap.
/// - `NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS`: once a `--resolved-lockfile-stdin` run staged
///   its packages, before it asks the hook to publish.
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

fn is_sync_delete_enabled_in(env: &BTreeMap<String, String>) -> bool {
    env.get(SYNC_DELETE_ENV)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Spawns a detached `npm-reflink reap-trash` child to delete parked displaced trees after
/// `run_fast_path` has released all locks. Falls back to synchronous removal if spawning fails.
fn spawn_or_reap_trash(trash: &DeferredTrash) {
    if trash.entries.is_empty() {
        return;
    }
    let spawned = std::path::absolute(&trash.store_root).and_then(|store_root| {
        let exe = std::env::current_exe()?;
        let mut cmd = ProcessCommand::new(exe);
        cmd.arg("reap-trash")
            .arg("--store-dir")
            .arg(&store_root)
            .arg("--")
            .args(&trash.entries)
            .current_dir(&store_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        cmd.spawn()
    });
    if spawned.is_err() {
        let store = Store::new(&trash.store_root);
        for entry in &trash.entries {
            let _ = store.remove_trash_entry(entry);
        }
    }
}

/// Returns the first executable named `name` on `path_var`, with symlinks resolved, the way
/// npm's `#!/usr/bin/env node` shebang picks one: entries that are not executable files are
/// skipped.
fn find_on_path(path_var: Option<&OsString>, name: &str) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ""]
    } else {
        &[""]
    };
    std::env::split_paths(path_var?)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
        })
        .find(|candidate| is_executable_file(candidate))
        .and_then(|found| fs::canonicalize(found).ok())
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    // `execvp` (behind `/usr/bin/env`) skips entries this process cannot execute, judged with
    // its effective IDs, so ask the kernel the same question instead of reading mode bits.
    // `metadata` follows symlinks like `execvp` does.
    fs::metadata(path).is_ok_and(|m| m.is_file())
        && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Walks up from npm's resolved bin script to the directory holding npm's own `package.json`.
fn npm_dir_of(npm_bin: &Path) -> Option<PathBuf> {
    npm_bin
        .ancestors()
        .skip(1)
        .find(|dir| {
            fs::read_to_string(dir.join("package.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .is_some_and(|pkg| pkg["name"] == "npm")
        })
        .map(Path::to_path_buf)
}

fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Command, is_publication_grant, parse_staging_tag};

    #[test]
    fn cli_command_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn staging_tags_are_lowercase_hex_only() {
        assert!(parse_staging_tag("0123456789abcdef").is_ok());
        for bad in [
            "",
            "0123456789abcde",
            "0123456789ABCDEF",
            "0123456789abcdeg",
            "../../0123456789ab",
            "0123456789abcdef-1",
        ] {
            assert!(parse_staging_tag(bad).is_err(), "{bad}");
        }
        assert!(parse_staging_tag(&"a".repeat(65)).is_err());
    }

    #[test]
    fn staging_tag_needs_a_prefetch_session_or_a_resolved_lockfile() {
        let tag = "0123456789abcdef";
        let parse = |flags: &[&str]| {
            let mut argv = vec!["npm-reflink", "fast-path", "--cwd", "/tmp/project"];
            argv.extend_from_slice(flags);
            argv.extend_from_slice(&["--staging-tag", tag]);
            Cli::try_parse_from(argv)
        };
        for flags in [
            &["--prefetch", "--prefetch-session"][..],
            &["--resolved-lockfile-stdin"][..],
        ] {
            let parsed = parse(flags).unwrap();
            let Some(Command::FastPath(args)) = parsed.command else {
                panic!("expected fast-path subcommand");
            };
            assert_eq!(args.staging_tag.as_deref(), Some(tag), "{flags:?}");
        }
        for flags in [&[][..], &["--prefetch"][..], &["--git-session"][..]] {
            assert!(parse(flags).is_err(), "{flags:?}");
        }
    }

    #[test]
    fn only_an_exact_publish_line_grants_publication() {
        assert!(is_publication_grant(r#"{"publish":true}"#));
        for line in [
            r#"{"publish":false}"#,
            r#"{"publish":"true"}"#,
            r#"{"publish":true,"stored":"sha512-AA=="}"#,
            r#"{"fetched":true}"#,
            "publish",
        ] {
            assert!(!is_publication_grant(line), "{line}");
        }
    }

    #[test]
    fn plan_subcommand_parses_cwd_platform_and_npm_argv() {
        let parsed = Cli::try_parse_from([
            "npm-reflink",
            "plan",
            "--cwd",
            "/tmp/project",
            "--os",
            "linux",
            "--cpu",
            "x64",
            "--libc",
            "glibc",
            "--",
            "ci",
            "--omit=dev",
            "--no-audit",
        ])
        .unwrap();

        let Some(Command::Plan(args)) = parsed.command else {
            panic!("expected plan subcommand");
        };
        assert_eq!(args.runtime.cwd.to_str(), Some("/tmp/project"));
        assert_eq!(args.runtime.os.as_deref(), Some("linux"));
        assert_eq!(args.runtime.cpu.as_deref(), Some("x64"));
        assert_eq!(args.runtime.libc.as_deref(), Some("glibc"));
        assert_eq!(args.npm_argv, vec!["ci", "--omit=dev", "--no-audit"]);
    }

    #[test]
    fn fast_path_subcommand_parses_all_runtime_and_command_args() {
        let parsed = Cli::try_parse_from([
            "npm-reflink",
            "fast-path",
            "--cwd",
            "/tmp/project",
            "--npm-major",
            "11",
            "--command",
            "ci",
            "--os",
            "darwin",
            "--cpu",
            "arm64",
            "--node",
            "/usr/local/bin/node",
            "--npm-dir",
            "/usr/local/lib/node_modules/npm",
            "--",
            "--no-audit",
            "--ignore-scripts",
        ])
        .unwrap();

        let Some(Command::FastPath(args)) = parsed.command else {
            panic!("expected fast-path subcommand");
        };
        assert_eq!(args.runtime.cwd.to_str(), Some("/tmp/project"));
        assert_eq!(args.npm_major, Some(11));
        assert_eq!(args.command.as_deref(), Some("ci"));
        assert_eq!(args.runtime.os.as_deref(), Some("darwin"));
        assert_eq!(args.runtime.cpu.as_deref(), Some("arm64"));
        assert_eq!(
            args.runtime.node.as_deref(),
            Some(std::path::Path::new("/usr/local/bin/node"))
        );
        assert_eq!(
            args.runtime.npm_dir.as_deref(),
            Some(std::path::Path::new("/usr/local/lib/node_modules/npm"))
        );
        assert_eq!(args.npm_argv, vec!["--no-audit", "--ignore-scripts"]);
    }
}
