use std::{ffi::OsString, num::NonZeroUsize, path::PathBuf};

use clap::{Args, Parser, Subcommand};

use crate::{admin, fast_path::parse_staging_tag};

#[derive(Debug, Parser)]
#[command(
    name = "npm-reflink",
    version,
    about = "Speeds up npm ci and npm install with a machine-wide Package Store"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    #[command(
        hide = true,
        about = "Evaluate Fast-Path Install eligibility and print the decision as JSON"
    )]
    Plan(PlanArgs),

    #[command(
        hide = true,
        about = "Execute Fast-Path Install and print a single JSON decision object on stdout"
    )]
    FastPath(FastPathArgs),

    #[command(about = "Write the hook and load it from your shell profiles via `NODE_OPTIONS`")]
    Enable(admin::EnableArgs),

    #[command(about = "Remove the npm-reflink blocks from your shell profiles")]
    Disable(admin::DisableArgs),

    #[command(about = "Show Package Store usage and whether the hook is active in this shell")]
    Status(admin::StatusArgs),

    #[command(
        about = "Verify every Store Entry against its Entry Record and optionally repair damage"
    )]
    Verify(admin::VerifyArgs),

    #[command(about = "Delete Store Entries that have not been used recently")]
    Gc(admin::GcArgs),

    #[command(about = "Check the installation, the store, and npm, and explain what to fix")]
    Doctor(admin::DoctorArgs),

    #[command(about = "Manage the Node.js preload hook (`hook.cjs`)")]
    Hook(HookArgs),

    #[command(
        hide = true,
        about = "Roll back a Fast-Path publication after a required lifecycle script failed. \
                 Reads the `publishedTrees` JSON array from stdin and prints a JSON outcome"
    )]
    RollbackPublication(RollbackPublicationArgs),

    #[command(
        hide = true,
        about = "Link a bin phase's `.bin` entries that a lifecycle script ran before. Reads the \
                 phase's `links` JSON array from stdin and prints how many changed"
    )]
    RelinkBins(RelinkBinsArgs),

    #[command(
        hide = true,
        about = "Serve `hook.cjs` Extract Hook requests as NDJSON over stdin/stdout until stdin \
                 closes"
    )]
    Worker(WorkerArgs),

    #[cfg(unix)]
    #[command(
        hide = true,
        about = "Run an install's lifecycle scripts for the npm hook, which sends the job as JSON \
                 on file descriptor 3 and answers there"
    )]
    RunScripts,

    #[command(
        hide = true,
        about = "Unpack the tarball arriving on stdin into the Package Store as it downloads, \
                 and print a JSON outcome"
    )]
    IngestStream(IngestStreamArgs),

    #[command(
        hide = true,
        about = "Delete displaced `node_modules` directories previously parked under \
                 `<store>/v2/trash/`"
    )]
    ReapTrash(ReapTrashArgs),

    #[command(
        hide = true,
        about = "Once no install uses the store, compare the Store Entries that installs used \
                 with their Entry Records and replace damaged ones"
    )]
    CheckEntries(CheckEntriesArgs),
}

#[derive(Debug, Args)]
pub(crate) struct CheckEntriesArgs {
    #[arg(long, help = "Package Store root")]
    pub(crate) store_dir: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct ReapTrashArgs {
    #[arg(long, help = "Package Store root holding `v2/trash/`")]
    pub(crate) store_dir: PathBuf,

    #[arg(
        required = true,
        help = "Basenames (`.tmp-del-*`) directly under `<store>/v2/trash/` to delete"
    )]
    pub(crate) entries: Vec<OsString>,
}

#[derive(Debug, Args)]
pub(crate) struct IngestStreamArgs {
    #[arg(
        long,
        help = "Package Store root. Defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`"
    )]
    pub(crate) store_dir: Option<PathBuf>,

    #[arg(
        long,
        help = "The tarball's SHA-512 SRI; nothing is stored unless the tarball matches it"
    )]
    pub(crate) integrity: String,
}

#[derive(Debug, Args)]
pub(crate) struct WorkerArgs {
    #[arg(
        long,
        help = "Package Store root. Defaults to `$NPM_REFLINK_DIR` or `~/.npm-reflink`"
    )]
    pub(crate) store_dir: Option<PathBuf>,

    #[arg(
        long,
        help = "npm `_cacache` directory to bridge tarballs from. Defaults to npm's default cache"
    )]
    pub(crate) cacache_dir: Option<PathBuf>,

    #[arg(
        long,
        help = "Number of request threads. Defaults to the available parallelism, capped at 8"
    )]
    pub(crate) threads: Option<NonZeroUsize>,
}

#[derive(Debug, Args)]
pub(crate) struct RollbackPublicationArgs {
    #[arg(long, help = "Project root containing the published `node_modules`")]
    pub(crate) cwd: PathBuf,

    #[arg(
        long,
        help = "Which `.bin` links npm had made when the script failed: `none`, those of \
                `packages`, or `all` with the links of workspaces and linked folders"
    )]
    pub(crate) bins: String,
}

#[derive(Debug, Args)]
pub(crate) struct RelinkBinsArgs {
    #[arg(long, help = "Project root the links are relative to")]
    pub(crate) cwd: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct HookArgs {
    #[command(subcommand)]
    pub(crate) command: HookCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum HookCommand {
    #[command(about = "Ensure `~/.npm-reflink/hook.cjs` is up to date and print its path")]
    Path,
}

#[derive(Debug, Args)]
pub(crate) struct RuntimeArgs {
    #[arg(
        long,
        default_value = ".",
        help = "Project directory containing `package.json` and `package-lock.json`"
    )]
    pub(crate) cwd: PathBuf,

    #[arg(
        long,
        help = "Target OS (`process.platform`, e.g. `darwin`, `linux`, `win32`)"
    )]
    pub(crate) os: Option<String>,

    #[arg(
        long,
        help = "Target CPU architecture (`process.arch`, e.g. `arm64`, `x64`)"
    )]
    pub(crate) cpu: Option<String>,

    #[arg(
        long,
        help = "Target Linux libc family (`glibc`, `musl`, or `none` to clear)"
    )]
    pub(crate) libc: Option<String>,

    #[arg(
        long,
        help = "Node binary that runs npm (`process.execPath`). Defaults to `node` on `PATH`"
    )]
    pub(crate) node: Option<PathBuf>,

    #[arg(
        long,
        help = "npm's package directory (holds npm's `package.json` and builtin `npmrc`). \
                Defaults to the package behind `npm` on `PATH`"
    )]
    pub(crate) npm_dir: Option<PathBuf>,

    #[arg(
        long,
        help = "Active Node.js version string (`process.version`, e.g. `v24.18.0`). When \
                omitted, engine checks query `<node> -v` lazily only if needed"
    )]
    pub(crate) node_version: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct PlanArgs {
    #[command(flatten)]
    pub(crate) runtime: RuntimeArgs,

    #[arg(
        long,
        help = "Keep checking after the first reason and list every reason the install falls \
                back to vanilla npm, grouped for reading. Add `--json` for the full list as JSON"
    )]
    pub(crate) all_reasons: bool,

    #[arg(
        long,
        help = "Print JSON. This is already the default without `--all-reasons`"
    )]
    pub(crate) json: bool,

    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        help = "Raw npm arguments passed after `--` (for example `-- ci --no-audit`)"
    )]
    pub(crate) npm_argv: Vec<String>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("staging_owner").multiple(true)))]
pub(crate) struct FastPathArgs {
    #[command(flatten)]
    pub(crate) runtime: RuntimeArgs,

    #[arg(long, help = "Active npm major version (passed by `hook.cjs`)")]
    pub(crate) npm_major: Option<u32>,

    #[arg(
        long,
        help = "npm install command (`ci` or `install`). When omitted, split from `npm_argv`"
    )]
    pub(crate) command: Option<String>,

    #[arg(
        long,
        help = "Fall back before touching `node_modules` if npm lacks the private lifecycle API \
                and any root, dependency, or workspace lifecycle script would run"
    )]
    pub(crate) fallback_on_root_scripts: bool,

    #[arg(
        long,
        conflicts_with = "resolved_lockfile_stdin",
        help = "Accept the lockfile's bundled packages for tag, Git and URL dependencies, which \
                npm can't check (passed by `hook.cjs` after npm gave the same answers as when it \
                last accepted this lockfile)"
    )]
    pub(crate) confirmed_by_npm: bool,

    #[arg(
        long,
        conflicts_with = "git_session",
        help = "Read the Git Memo keys of the lockfile's Git dependencies from `stdin` as JSON \
                (passed by `hook.cjs` after a run answered `git`; see `GitKeys`)"
    )]
    pub(crate) git_keys_stdin: bool,

    #[arg(
        long,
        help = "Keep one run open while the hook builds Git Memo keys (passed by `hook.cjs` \
                after a run answered `git`): print each `git`, `git_probe`, or `prefetch` answer \
                as one JSON line, then read the hook's `GitKeys` as one JSON line from `stdin` \
                and continue the same run with them, until the final answer. Closing `stdin` \
                instead ends the run as a fallback. With `--resolved-lockfile-stdin`, the \
                lockfile comes first"
    )]
    pub(crate) git_session: bool,

    #[arg(
        long,
        value_name = "MS",
        requires = "prefetch",
        conflicts_with_all = [
            "confirmed_by_npm",
            "git_keys_stdin",
            "git_session",
            "prefetch_session",
            "resolved_lockfile_stdin",
        ],
        help = "Download missing registry packages in this run for up to this long, and leave \
                the rest to the `prefetch` answer"
    )]
    pub(crate) native_fetch_ms: Option<u64>,

    #[arg(
        long,
        requires = "prefetch",
        conflicts_with_all = [
            "confirmed_by_npm",
            "git_keys_stdin",
            "git_session",
            "native_fetch_ms",
            "prefetch_session",
            "resolved_lockfile_stdin",
        ],
        help = "Mark a `prefetch` answer with `fetchesNatively` when a run with \
                `--native-fetch-ms` could download its packages"
    )]
    pub(crate) offer_native_fetch: bool,

    #[arg(
        long,
        conflicts_with_all = ["git_session", "git_keys_stdin"],
        requires = "prefetch",
        group = "staging_owner",
        help = "Keep one run open for every Fast-Path Prefetch round of a lockfile without Git \
                dependencies (passed by `hook.cjs` after a run answered `prefetch` with \
                `earlyStaging`). The hook fetches that answer's round at once, which this run \
                plans again without answering it. It reads from `stdin` one JSON line per Store \
                Entry the hook stored (`{\"stored\":\"<integrity>\"}`), which the run \
                materializes into its staging trees at once, then `{\"fetched\":true}` (with \
                `\"cacheOnly\":true` when the round fetched packages without a SHA-512) once the \
                round is fetched. It prints the answer of each later round as one JSON line. \
                Closing `stdin` before a round is fetched ends the run as a fallback. With \
                `--resolved-lockfile-stdin`, the run answers its first round too, so the hook \
                learns which packages it still waits for"
    )]
    pub(crate) prefetch_session: bool,

    #[arg(
        long,
        value_name = "HEX",
        requires = "staging_owner",
        value_parser = parse_staging_tag,
        help = "The nonce the hook chose for this run's staging trees, 16 to 64 lowercase hex \
                digits (passed by `hook.cjs` with `--prefetch-session` or \
                `--resolved-lockfile-stdin`). Each staging tree is then named \
                `<target>.npm-reflink-tmp-<pid>-<tag>` and announced as \
                `{\"notice\":\"staging\",\"path\":…}` (relative to `--cwd`) before it is \
                created, so the hook removes exactly those trees when the run ends before it \
                publishes without cleaning up (a signal, a crash). With `--prefetch-session`, \
                before the first swap of a live tree, the run also prints \
                `{\"notice\":\"publishing\"}` and publishes only once the hook answers \
                `{\"publish\":true}` on `stdin`: the hook never ends a run that publishes"
    )]
    pub(crate) staging_tag: Option<String>,

    #[arg(
        long,
        help = "When some registry packages are in neither the Package Store nor `_cacache`, or \
                some Git dependencies have no usable Git Memo record, answer `prefetch` with them \
                instead of falling back (passed by `hook.cjs`, which fetches and prepares them \
                with npm's pacote, then answers the Git session or runs the Fast-Path again \
                without this flag)"
    )]
    pub(crate) prefetch: bool,

    #[arg(
        long,
        value_name = "FD",
        help = "Draw the install's progress on this file descriptor, a terminal (passed by \
                `hook.cjs` as its stderr). Ignored with `--git-session` and \
                `--prefetch-session`, whose hook draws its own"
    )]
    pub(crate) progress_fd: Option<u32>,

    #[arg(
        long,
        value_name = "MS",
        requires = "progress_fd",
        help = "When the install started, in ms since the Unix epoch: the progress display \
                shows nothing before 200 ms into the install"
    )]
    pub(crate) progress_since: Option<u64>,

    #[arg(
        long,
        value_name = "COLUMNS",
        requires = "progress_fd",
        help = "Width of the terminal the progress display draws on"
    )]
    pub(crate) progress_columns: Option<usize>,

    #[arg(
        long,
        requires = "progress_fd",
        help = "An earlier run of this install already showed reading the lockfile and checking \
                the Package Store: leave those steps out"
    )]
    pub(crate) progress_resumed: bool,

    #[arg(
        long,
        conflicts_with = "git_keys_stdin",
        group = "staging_owner",
        help = "Read from `stdin` the lockfile npm's Arborist resolved for this `npm install` \
                and is about to save, and install it in place of the project's \
                `package-lock.json` (passed by `hook.cjs` after `buildIdealTree`). Falls back on \
                any dependency or workspace lifecycle script, leaves the root's scripts and the \
                lockfile to npm, and lists what changed in the answer's `diff`. The lockfile \
                comes as its length in bytes on a line of its own, then the bytes. Before its \
                first change to `node_modules`, the run prints `{\"notice\":\"publishing\"}` and \
                changes it only once the hook answers `{\"publish\":true}` on `stdin`; anything \
                else, `stdin` closing included, ends the run without changing it"
    )]
    pub(crate) resolved_lockfile_stdin: bool,

    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        help = "Raw npm arguments passed after `--` (for example `-- --no-audit`)"
    )]
    pub(crate) npm_argv: Vec<String>,
}
