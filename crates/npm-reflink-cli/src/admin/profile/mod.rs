mod block;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
};

use clap::ValueEnum;
use npm_reflink_core::store::{ensure_sandbox_home_allowed, ensure_sandbox_profile_allowed};

use self::block::{created_by_enable, remove_blocks, upsert_block};
use super::{
    AdminEnv, AdminError,
    atomic::{read_optional, resolve_symlinks, write_atomic},
    node_options::{HookState, require_fragment},
};

pub const BLOCK_START: &str = "# >>> npm-reflink >>>";

pub const BLOCK_END: &str = "# <<< npm-reflink <<<";

const BLOCK_NOTE: &str = "# Added by `npm-reflink enable`; remove with `npm-reflink disable`.";

const CREATED_NOTE: &str =
    "# `npm-reflink enable` created this file; `npm-reflink disable` deletes it.";

const FISH_FILE: &str = "npm-reflink.fish";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Shell {
    #[value(help = "`$ZDOTDIR/.zshrc` (default `~/.zshrc`)")]
    Zsh,
    #[value(
        help = "`~/.bashrc`, plus an existing `~/.bash_profile` on macOS when it does not source \
                `~/.bashrc`"
    )]
    Bash,
    #[value(help = "`~/.config/fish/conf.d/npm-reflink.fish`")]
    Fish,
}

impl Shell {
    fn from_login(env: &AdminEnv) -> Option<Self> {
        let shell = Path::new(env.var("SHELL")?).file_name()?.to_str()?;
        match shell {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }
}

pub fn snippet(shell: Shell, hook: &Path) -> String {
    block(shell, hook, false)
}

fn block(shell: Shell, hook: &Path, created: bool) -> String {
    let fragment = require_fragment(hook);
    let created = if created {
        format!("{CREATED_NOTE}\n")
    } else {
        String::new()
    };
    match shell {
        Shell::Zsh | Shell::Bash => {
            let file = sh_quote(&hook.to_string_lossy());
            let pattern = sh_quote(&format!(" {fragment} "));
            let value = sh_quote(&fragment);
            format!(
                "{BLOCK_START}\n{BLOCK_NOTE}\n{created}\
                 if [ -f {file} ]; then\n  \
                 case \" ${{NODE_OPTIONS-}} \" in\n    \
                 *{pattern}*) ;;\n    \
                 *) export NODE_OPTIONS=\"${{NODE_OPTIONS:+$NODE_OPTIONS }}\"{value} ;;\n  \
                 esac\n\
                 fi\n{BLOCK_END}\n"
            )
        }
        Shell::Fish => {
            let file = fish_quote(&hook.to_string_lossy());
            let needle = fish_quote(&format!(" {fragment} "));
            let suffix = fish_quote(&format!(" {fragment}"));
            let value = fish_quote(&fragment);
            format!(
                "{BLOCK_START}\n{BLOCK_NOTE}\n{created}\
                 if test -f {file}; and not string replace -q -- {needle} '' \" $NODE_OPTIONS \"\n    \
                 if test -n \"$NODE_OPTIONS\"\n        \
                 set -gx NODE_OPTIONS \"$NODE_OPTIONS\"{suffix}\n    \
                 else\n        \
                 set -gx NODE_OPTIONS {value}\n    \
                 end\n\
                 end\n{BLOCK_END}\n"
            )
        }
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn fish_quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', r"\\").replace('\'', r"\'"))
}

pub fn enable(
    env: &AdminEnv,
    shells: &[Shell],
    print_only: bool,
    current_exe: Option<&Path>,
) -> Result<String, AdminError> {
    let hook = env.hook_path();
    if print_only {
        let shell = shells
            .first()
            .copied()
            .or_else(|| Shell::from_login(env))
            .unwrap_or(Shell::Zsh);
        return Ok(snippet(shell, &hook));
    }

    ensure_sandbox_home_allowed(&env.home).map_err(AdminError::from_sandbox)?;
    let targets = enable_targets(env, shells)?;
    let mut resolved_targets = Vec::with_capacity(targets.len());
    for (shell, path) in targets {
        ensure_sandbox_profile_allowed(&path).map_err(AdminError::from_sandbox)?;
        let resolved = resolve_symlinks(&path).map_err(profile_err("resolve", &path))?;
        ensure_sandbox_profile_allowed(&resolved).map_err(AdminError::from_sandbox)?;
        resolved_targets.push((shell, path, resolved));
    }
    crate::hook::ensure_hook_file(&env.home, current_exe).map_err(|source| {
        AdminError::WriteHook {
            path: hook.clone(),
            source,
        }
    })?;

    let mut out = format!("Hook: {}\n", env.display(&hook));
    let mut seen = BTreeSet::new();
    for (shell, path, resolved) in resolved_targets {
        if !seen.insert(resolved.clone()) {
            continue;
        }
        let outcome = upsert_file(&resolved, shell, &hook)?;
        let _ = writeln!(out, "  {outcome:<9} {}", describe(env, &path, &resolved));
    }
    let state = HookState::detect(env.var("NODE_OPTIONS"), env.var("NPM_REFLINK"), &hook);
    out.push_str(if state == HookState::Active {
        "The hook is already active in this shell.\n"
    } else {
        "Open a new shell to load the hook.\n"
    });
    Ok(out)
}

pub fn disable(env: &AdminEnv) -> Result<String, AdminError> {
    ensure_sandbox_home_allowed(&env.home).map_err(AdminError::from_sandbox)?;
    let mut out = String::new();
    let mut seen = BTreeSet::new();
    let candidates = [
        zshrc(env),
        env.home.join(".zshrc"),
        env.home.join(".bashrc"),
        env.home.join(".bash_profile"),
        fish_conf(env),
    ];
    for path in candidates {
        ensure_sandbox_profile_allowed(&path).map_err(AdminError::from_sandbox)?;
        let resolved = resolve_symlinks(&path).map_err(profile_err("resolve", &path))?;
        if !seen.insert(resolved.clone()) {
            continue;
        }
        ensure_sandbox_profile_allowed(&resolved).map_err(AdminError::from_sandbox)?;
        let Some(bytes) = read_optional(&resolved).map_err(profile_err("read", &resolved))? else {
            continue;
        };
        let Some(rest) = remove_blocks(&bytes).map_err(|()| unterminated(&resolved))? else {
            continue;
        };
        let shown = describe(env, &path, &resolved);
        if created_by_enable(&bytes) && rest.is_empty() {
            fs::remove_file(&resolved).map_err(profile_err("delete", &resolved))?;
            let _ = writeln!(out, "  deleted {shown}");
        } else {
            write_atomic(&resolved, &rest).map_err(profile_err("write", &resolved))?;
            let _ = writeln!(out, "  removed block from {shown}");
        }
    }

    if out.is_empty() {
        out.push_str("npm-reflink is not enabled in any shell profile.\n");
    }
    if HookState::detect(env.var("NODE_OPTIONS"), None, &env.hook_path()) != HookState::NotLoaded {
        out.push_str("This shell's NODE_OPTIONS still loads the hook; open a new shell.\n");
    }
    Ok(out)
}

fn enable_targets(env: &AdminEnv, shells: &[Shell]) -> Result<Vec<(Shell, PathBuf)>, AdminError> {
    let login = Shell::from_login(env);
    let bashrc = env.home.join(".bashrc");
    let bash_profile = env.home.join(".bash_profile");
    let wanted = |shell: Shell| {
        if !shells.is_empty() {
            return shells.contains(&shell);
        }
        login == Some(shell)
            || match shell {
                Shell::Zsh => exists(&zshrc(env)),
                Shell::Bash => exists(&bashrc) || (env.macos && exists(&bash_profile)),
                Shell::Fish => exists(&fish_config_dir(env)),
            }
    };

    let [zsh, bash, fish] = [Shell::Zsh, Shell::Bash, Shell::Fish].map(wanted);

    let mut targets = Vec::new();
    if zsh {
        targets.push((Shell::Zsh, zshrc(env)));
    }
    if bash {
        let profile_needs_block = env.macos
            && match read_optional(&bash_profile).map_err(profile_err("read", &bash_profile))? {
                Some(bytes) => !sources_bashrc(&bytes),
                None => false,
            };
        targets.push((Shell::Bash, bashrc));
        if profile_needs_block {
            targets.push((Shell::Bash, bash_profile));
        }
    }
    if fish {
        targets.push((Shell::Fish, fish_conf(env)));
    }
    if targets.is_empty() {
        return Err(AdminError::NoShell);
    }
    Ok(targets)
}

fn zshrc(env: &AdminEnv) -> PathBuf {
    env.var("ZDOTDIR")
        .map_or_else(|| env.home.clone(), PathBuf::from)
        .join(".zshrc")
}

fn fish_config_dir(env: &AdminEnv) -> PathBuf {
    env.var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| env.home.join(".config"))
        .join("fish")
}

fn fish_conf(env: &AdminEnv) -> PathBuf {
    fish_config_dir(env).join("conf.d").join(FISH_FILE)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn sources_bashrc(bytes: &[u8]) -> bool {
    String::from_utf8_lossy(bytes).lines().any(|line| {
        let code = line.split('#').next().unwrap_or("");
        let words: Vec<&str> = code
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
            .filter(|w| !w.is_empty())
            .collect();
        words.iter().any(|w| matches!(*w, "." | "source"))
            && words
                .iter()
                .any(|w| w.trim_matches(['"', '\'']).ends_with(".bashrc"))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Created,
    Updated,
    Unchanged,
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
        })
    }
}

fn upsert_file(path: &Path, shell: Shell, hook: &Path) -> Result<Outcome, AdminError> {
    let existing = read_optional(path).map_err(profile_err("read", path))?;
    let (bytes, outcome) = match existing {
        None => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(profile_err("create", parent))?;
            }
            (block(shell, hook, true).into_bytes(), Outcome::Created)
        }
        Some(bytes) => {
            let block = block(shell, hook, created_by_enable(&bytes));
            match upsert_block(&bytes, &block).map_err(|()| unterminated(path))? {
                None => return Ok(Outcome::Unchanged),
                Some(new) => (new, Outcome::Updated),
            }
        }
    };
    write_atomic(path, &bytes).map_err(profile_err("write", path))?;
    Ok(outcome)
}

fn describe(env: &AdminEnv, path: &Path, resolved: &Path) -> String {
    if path == resolved {
        env.display(path)
    } else {
        format!("{} -> {}", env.display(path), env.display(resolved))
    }
}

fn profile_err(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> AdminError {
    let path = path.to_path_buf();
    move |source| AdminError::Profile {
        action,
        path,
        source,
    }
}

fn unterminated(path: &Path) -> AdminError {
    AdminError::UnterminatedBlock {
        path: path.to_path_buf(),
        start: BLOCK_START,
        end: BLOCK_END,
    }
}
