use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use npm_reflink_core::store::STORE_DIR_ENV;
use npm_reflink_fs::{Backend, FallbackReason, HARDLINKS_ENV};

use super::{Check, DoctorInputs, Level, ProbeFn};
use crate::admin::{
    AdminEnv,
    node_options::{HookState, hook_main_module, hook_version},
};

pub(super) fn version_check(inputs: &DoctorInputs<'_>) -> Check {
    let env = inputs.env;
    let hook = env.hook_path();
    let bin = match inputs.bin_path {
        Some(path) => format!("npm-reflink {} ({})", inputs.bin_version, env.display(path)),
        None => format!("npm-reflink {}", inputs.bin_version),
    };
    match fs::read_to_string(&hook) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            Check::new(Level::Warn, "version", format!("{bin}; hook not installed"))
                .help("run `npm-reflink enable`")
        }
        Err(err) => Check::new(
            Level::Fail,
            "version",
            format!("{bin}; cannot read {}: {err}", env.display(&hook)),
        ),
        Ok(contents) => match hook_version(&contents) {
            Some(v) if v == inputs.bin_version => match hook_main_module(&contents) {
                Some(main) if !hook.with_file_name(main).is_file() => Check::new(
                    Level::Warn,
                    "version",
                    format!("{bin}; the hook's main module {main} is missing"),
                )
                .help("run `npm-reflink enable` to rewrite the hook"),
                _ => Check::new(Level::Ok, "version", format!("{bin}, hook {v}")),
            },
            Some(v) => Check::new(
                Level::Warn,
                "version",
                format!("{bin}, but the hook was written by {v}"),
            )
            .help("run `npm-reflink enable` to rewrite the hook"),
            None => Check::new(
                Level::Warn,
                "version",
                format!("{bin}; {} has no version header", env.display(&hook)),
            )
            .help("run `npm-reflink enable` to rewrite the hook"),
        },
    }
}

pub(super) fn node_options_check(env: &AdminEnv) -> Check {
    let hook = env.display(&env.hook_path());
    match HookState::detect(
        env.var("NODE_OPTIONS"),
        env.var("NPM_REFLINK"),
        &env.hook_path(),
    ) {
        HookState::Active => Check::new(Level::Ok, "NODE_OPTIONS", format!("loads {hook}")),
        HookState::OptedOut => Check::new(
            Level::Warn,
            "NODE_OPTIONS",
            format!("loads {hook}, but NPM_REFLINK=0 turns it off"),
        )
        .help("unset NPM_REFLINK to use the store"),
        HookState::FileMissing => Check::new(
            Level::Fail,
            "NODE_OPTIONS",
            format!("loads {hook}, which does not exist, so every node process fails to start"),
        )
        .help("run `npm-reflink enable` to write the hook"),
        HookState::NotLoaded => {
            Check::new(Level::Warn, "NODE_OPTIONS", format!("does not load {hook}"))
                .help("run `npm-reflink enable`, then open a new shell")
        }
    }
}

pub(super) fn store_check(env: &AdminEnv) -> Check {
    let root = env.store_root();
    let shown = env.display(&root);
    let fix = format!("fix the permissions or set {STORE_DIR_ENV} to a writable directory");
    match fs::metadata(&root) {
        Ok(meta) if meta.is_dir() => match probe_writable(&root) {
            Ok(()) => Check::new(
                Level::Ok,
                "store",
                format!("{shown} is writable; run `npm-reflink verify` to check entries"),
            ),
            Err(err) => Check::new(
                Level::Fail,
                "store",
                format!("{shown} is not writable: {err}"),
            )
            .help(fix),
        },
        Ok(_) => Check::new(Level::Fail, "store", format!("{shown} is not a directory"))
            .help(format!("remove it or set {STORE_DIR_ENV}")),
        Err(_) => {
            let parent = existing_ancestor(&root);
            match parent.as_deref().map(probe_writable) {
                Some(Ok(())) => Check::new(
                    Level::Ok,
                    "store",
                    format!("{shown} will be created on the first install"),
                ),
                Some(Err(err)) => Check::new(
                    Level::Fail,
                    "store",
                    format!("{shown} cannot be created: {err}"),
                )
                .help(fix),
                None => Check::new(
                    Level::Fail,
                    "store",
                    format!("{shown} has no existing parent directory"),
                )
                .help(fix),
            }
        }
    }
}

pub(super) fn filesystem_check(env: &AdminEnv, probe: ProbeFn<'_>) -> Check {
    let cwd = env.display(&env.cwd);
    let root = env.store_root();
    let Some(store_side) = existing_ancestor(&root) else {
        return Check::new(
            Level::Warn,
            "filesystem",
            "skipped: the store has no existing parent directory".to_owned(),
        );
    };
    let hardlinks_disabled = env.vars.get(HARDLINKS_ENV).is_some_and(|v| v == "0");
    match probe(&store_side, &env.cwd) {
        Err(err) => Check::new(
            Level::Warn,
            "filesystem",
            format!("could not probe store <-> {cwd}: {err}"),
        ),
        Ok(caps) if caps.clone_supported => {
            let detail = if caps.shared_backend == Backend::Hardlink && !hardlinks_disabled {
                format!(
                    "store <-> {cwd}: hardlinks for regular packages, copy-on-write clones ({}) \
                     for packages with install scripts",
                    caps.mutable_backend
                )
            } else if caps.shared_backend == Backend::Hardlink && hardlinks_disabled {
                format!(
                    "store <-> {cwd}: copy-on-write clones ({}) (hardlinks disabled via {HARDLINKS_ENV}=0)",
                    caps.mutable_backend
                )
            } else {
                format!(
                    "store <-> {cwd}: copy-on-write clones ({})",
                    caps.mutable_backend
                )
            };
            Check::new(Level::Ok, "filesystem", detail)
        }
        Ok(caps) => {
            let how = match caps.shared_backend {
                Backend::Hardlink if hardlinks_disabled => {
                    "copies every package (hardlinks disabled via NPM_REFLINK_HARDLINKS=0)"
                }
                Backend::Hardlink => "hardlinks packages, copies those with install scripts",
                _ => "copies every package",
            };
            let reason = caps
                .fallback_reason
                .as_ref()
                .map_or_else(|| "no copy-on-write clones".to_owned(), ToString::to_string);
            let check = Check::new(
                Level::Warn,
                "filesystem",
                format!("store <-> {cwd}: {reason}; {how}"),
            );
            if matches!(
                caps.fallback_reason,
                Some(FallbackReason::CrossDevice { .. })
            ) {
                check.help(format!(
                    "the store and this project are on different filesystems; set \
                     {STORE_DIR_ENV} to a directory on the project's filesystem"
                ))
            } else {
                check
            }
        }
    }
}

fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .map(Path::to_path_buf)
}

fn probe_writable(dir: &Path) -> io::Result<()> {
    let probe = dir.join(format!(".npm-reflink-doctor-{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    fs::remove_file(&probe)
}
