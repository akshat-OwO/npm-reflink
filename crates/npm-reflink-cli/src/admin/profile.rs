//! Shell profile edits behind `enable` and `disable`.
//!
//! `enable` appends one fenced block per profile, separated from existing content by a single
//! newline; `disable` deletes the block and, when it ends the file, that separator, so the two
//! round-trip to the original bytes. A profile that `enable` created carries [`CREATED_NOTE`] in
//! its block, and `disable` deletes that file (never a symlink to it) once nothing else is left.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use clap::ValueEnum;

use super::{
    AdminEnv, AdminError,
    atomic::{read_optional, resolve_symlinks, write_atomic},
    node_options::{HookState, require_fragment},
};

/// First line of every block `enable` writes.
pub const BLOCK_START: &str = "# >>> npm-reflink >>>";
/// Last line of every block `enable` writes.
pub const BLOCK_END: &str = "# <<< npm-reflink <<<";
const BLOCK_NOTE: &str = "# Added by `npm-reflink enable`; remove with `npm-reflink disable`.";
/// Extra block line marking a file that `enable` created, so `disable` may delete it.
const CREATED_NOTE: &str =
    "# `npm-reflink enable` created this file; `npm-reflink disable` deletes it.";
const FISH_FILE: &str = "npm-reflink.fish";

/// Shells whose profiles `enable` can edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Shell {
    /// `$ZDOTDIR/.zshrc` (default `~/.zshrc`).
    Zsh,
    /// `~/.bashrc`, plus an existing `~/.bash_profile` on macOS when it does not source
    /// `~/.bashrc`.
    Bash,
    /// `~/.config/fish/conf.d/npm-reflink.fish`.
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

/// Renders the block that appends `--require <hook>` to `NODE_OPTIONS` once, even when the
/// profile is sourced again.
pub fn snippet(shell: Shell, hook: &Path) -> String {
    block(shell, hook, false)
}

/// [`snippet`], plus [`CREATED_NOTE`] when `created` is set.
fn block(shell: Shell, hook: &Path, created: bool) -> String {
    let fragment = require_fragment(hook);
    let created = if created {
        format!("{CREATED_NOTE}\n")
    } else {
        String::new()
    };
    match shell {
        Shell::Zsh | Shell::Bash => {
            let pattern = sh_quote(&format!(" {fragment} "));
            let value = sh_quote(&fragment);
            format!(
                "{BLOCK_START}\n{BLOCK_NOTE}\n{created}\
                 case \" ${{NODE_OPTIONS-}} \" in\n  \
                 *{pattern}*) ;;\n  \
                 *) export NODE_OPTIONS=\"${{NODE_OPTIONS:+$NODE_OPTIONS }}\"{value} ;;\n\
                 esac\n{BLOCK_END}\n"
            )
        }
        Shell::Fish => {
            let needle = fish_quote(&format!(" {fragment} "));
            let suffix = fish_quote(&format!(" {fragment}"));
            let value = fish_quote(&fragment);
            format!(
                "{BLOCK_START}\n{BLOCK_NOTE}\n{created}\
                 if not string replace -q -- {needle} '' \" $NODE_OPTIONS \"\n    \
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

/// Implements `npm-reflink enable` and returns the text to print.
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

    let targets = enable_targets(env, shells)?;
    crate::hook::ensure_hook_file(&env.home, current_exe).map_err(|source| {
        AdminError::WriteHook {
            path: hook.clone(),
            source,
        }
    })?;

    let mut out = format!("Hook: {}\n", env.display(&hook));
    let mut seen = BTreeSet::new();
    for (shell, path) in targets {
        let resolved = resolve_symlinks(&path).map_err(profile_err("resolve", &path))?;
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

/// Implements `npm-reflink disable` and returns the text to print.
pub fn disable(env: &AdminEnv) -> Result<String, AdminError> {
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
        let resolved = resolve_symlinks(&path).map_err(profile_err("resolve", &path))?;
        if !seen.insert(resolved.clone()) {
            continue;
        }
        let Some(bytes) = read_optional(&resolved).map_err(profile_err("read", &resolved))? else {
            continue;
        };
        let Some(rest) = remove_blocks(&bytes).map_err(|()| unterminated(&resolved))? else {
            continue;
        };
        let shown = describe(env, &path, &resolved);
        // Delete only a file `enable` created, and through any symlink, never the link itself.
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

/// Picks the profiles to edit: those of `shells`, or by default those of the login shell plus
/// every shell that already has a profile, so `enable` never creates files for unused shells.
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
        // Interactive non-login shells read only `~/.bashrc`, and on macOS login shells read
        // only `~/.bash_profile`, so both get the block.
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

/// Detects a `source ~/.bashrc` or `. ~/.bashrc` line outside comments.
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

/// Byte ranges of every fenced block, each from the start of its `BLOCK_START` line through the
/// end of its `BLOCK_END` line. Errors when a block is never closed.
fn find_blocks(bytes: &[u8]) -> Result<Vec<Range<usize>>, ()> {
    let mut blocks = Vec::new();
    let mut open = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| pos + i + 1);
        let line = bytes[pos..end].trim_ascii();
        match open {
            None if line == BLOCK_START.as_bytes() => open = Some(pos),
            Some(start) if line == BLOCK_END.as_bytes() => {
                blocks.push(start..end);
                open = None;
            }
            _ => {}
        }
        pos = end;
    }
    match open {
        Some(_) => Err(()),
        None => Ok(blocks),
    }
}

/// Whether a block in `bytes` carries [`CREATED_NOTE`].
fn created_by_enable(bytes: &[u8]) -> bool {
    find_blocks(bytes).is_ok_and(|blocks| {
        blocks.into_iter().any(|range| {
            bytes[range]
                .split(|&b| b == b'\n')
                .any(|line| line.trim_ascii() == CREATED_NOTE.as_bytes())
        })
    })
}

/// Appends `block` (after a one-newline separator) or replaces the existing block. Returns
/// `None` when the file already holds exactly this block.
fn upsert_block(bytes: &[u8], block: &str) -> Result<Option<Vec<u8>>, ()> {
    let blocks = find_blocks(bytes)?;
    let Some(first) = blocks.first() else {
        let mut out = Vec::with_capacity(bytes.len() + block.len() + 1);
        out.extend_from_slice(bytes);
        if !out.is_empty() {
            out.push(b'\n');
        }
        out.extend_from_slice(block.as_bytes());
        return Ok(Some(out));
    };
    if blocks.len() == 1 && bytes[first.clone()] == *block.as_bytes() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(bytes.len() + block.len());
    out.extend_from_slice(&bytes[..first.start]);
    out.extend_from_slice(block.as_bytes());
    let mut cursor = first.end;
    for extra in &blocks[1..] {
        out.extend_from_slice(&bytes[cursor..extra.start]);
        cursor = extra.end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    Ok(Some(out))
}

/// Removes every block, plus the separator newline before a block that ends the file. Returns
/// `None` when there is no block.
fn remove_blocks(bytes: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let blocks = find_blocks(bytes)?;
    if blocks.is_empty() {
        return Ok(None);
    }
    let mut out = bytes.to_vec();
    for range in blocks.into_iter().rev() {
        let at_eof = range.end == out.len();
        let start = range.start;
        out.drain(range);
        if at_eof && start > 0 && out.last() == Some(&b'\n') {
            out.pop();
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path, process::Command};

    use tempfile::TempDir;

    use super::*;

    const HOOK: &str = "/home/u/.npm-reflink/hook.cjs";

    fn env_in(home: &Path, vars: &[(&str, &str)], macos: bool) -> AdminEnv {
        AdminEnv::for_test(
            vars.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            home,
            home,
            macos,
        )
    }

    #[test]
    fn posix_snippet_matches_expected_text() {
        assert_eq!(
            snippet(Shell::Zsh, Path::new(HOOK)),
            "# >>> npm-reflink >>>\n\
             # Added by `npm-reflink enable`; remove with `npm-reflink disable`.\n\
             case \" ${NODE_OPTIONS-} \" in\n  \
             *' --require /home/u/.npm-reflink/hook.cjs '*) ;;\n  \
             *) export NODE_OPTIONS=\"${NODE_OPTIONS:+$NODE_OPTIONS }\"'--require /home/u/.npm-reflink/hook.cjs' ;;\n\
             esac\n\
             # <<< npm-reflink <<<\n"
        );
    }

    #[test]
    fn fish_snippet_matches_expected_text() {
        assert_eq!(
            snippet(Shell::Fish, Path::new("/it's/hook.cjs")),
            "# >>> npm-reflink >>>\n\
             # Added by `npm-reflink enable`; remove with `npm-reflink disable`.\n\
             if not string replace -q -- ' --require /it\\'s/hook.cjs ' '' \" $NODE_OPTIONS \"\n    \
             if test -n \"$NODE_OPTIONS\"\n        \
             set -gx NODE_OPTIONS \"$NODE_OPTIONS\"' --require /it\\'s/hook.cjs'\n    \
             else\n        \
             set -gx NODE_OPTIONS '--require /it\\'s/hook.cjs'\n    \
             end\n\
             end\n\
             # <<< npm-reflink <<<\n"
        );
    }

    /// Sources the snippet twice in `shell` on top of an existing `NODE_OPTIONS` and returns the
    /// final value, or `None` when the shell is not installed.
    fn eval_twice(shell: &str, hook: &Path, initial: Option<&str>) -> Option<String> {
        let tmp = TempDir::new().unwrap();
        let rc = tmp.path().join("rc");
        fs::write(&rc, snippet(Shell::Zsh, hook)).unwrap();
        let mut cmd = Command::new(shell);
        cmd.arg("-c")
            .arg(r#". "$1"; . "$1"; printf '%s' "$NODE_OPTIONS""#)
            .arg(shell)
            .arg(&rc)
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        if let Some(value) = initial {
            cmd.env("NODE_OPTIONS", value);
        }
        let out = cmd.output().ok()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(String::from_utf8(out.stdout).unwrap())
    }

    #[test]
    fn posix_snippet_appends_once_in_real_shells() {
        let spaced = Path::new("/a dir/it's/hook.cjs");
        for shell in ["sh", "bash", "zsh"] {
            let Some(value) = eval_twice(shell, Path::new(HOOK), None) else {
                continue;
            };
            assert_eq!(value, format!("--require {HOOK}"), "{shell}");
            let value =
                eval_twice(shell, Path::new(HOOK), Some("--max-old-space-size=4096")).unwrap();
            assert_eq!(
                value,
                format!("--max-old-space-size=4096 --require {HOOK}"),
                "{shell}"
            );
            let value = eval_twice(shell, spaced, Some("-r x")).unwrap();
            assert_eq!(value, r#"-r x --require "/a dir/it's/hook.cjs""#, "{shell}");
        }
    }

    #[test]
    fn fish_snippet_appends_once_when_fish_is_installed() {
        let tmp = TempDir::new().unwrap();
        let rc = tmp.path().join("rc.fish");
        fs::write(&rc, snippet(Shell::Fish, Path::new(HOOK))).unwrap();
        let Ok(out) = Command::new("fish")
            .arg("-c")
            .arg(r#"source $argv[1]; source $argv[1]; printf '%s' "$NODE_OPTIONS""#)
            .arg(&rc)
            .env("NODE_OPTIONS", "--inspect")
            .output()
        else {
            return;
        };
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("--inspect --require {HOOK}")
        );
    }

    #[test]
    fn upsert_then_remove_restores_original_bytes() {
        let block = snippet(Shell::Zsh, Path::new(HOOK));
        for original in [
            "",
            "\n",
            "export PATH=/x\n",
            "export NODE_OPTIONS=--max-old-space-size=4096",
            "a\n\n\n",
            "crlf\r\n",
        ] {
            let once = upsert_block(original.as_bytes(), &block).unwrap().unwrap();
            assert_eq!(upsert_block(&once, &block).unwrap(), None, "{original:?}");
            let back = remove_blocks(&once).unwrap().unwrap();
            assert_eq!(back, original.as_bytes(), "{original:?}");
        }
    }

    #[test]
    fn upsert_replaces_stale_block_in_place_and_drops_duplicates() {
        let old = snippet(Shell::Zsh, Path::new("/old/hook.cjs"));
        let new = snippet(Shell::Zsh, Path::new(HOOK));
        let file = format!("top\n{old}middle\n{old}bottom\n");
        let out = upsert_block(file.as_bytes(), &new).unwrap().unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("top\n{new}middle\nbottom\n")
        );
        // A block the user moved mid-file is removed without touching neighbouring lines.
        let removed = remove_blocks(format!("a\n{new}b\n").as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(removed, b"a\nb\n");
    }

    #[test]
    fn unterminated_block_is_an_error() {
        let file = format!("x\n{BLOCK_START}\nexport A=1\n");
        assert!(find_blocks(file.as_bytes()).is_err());
        assert!(remove_blocks(file.as_bytes()).is_err());
    }

    #[test]
    fn detects_bash_profile_sourcing_bashrc() {
        for yes in [
            "source ~/.bashrc\n",
            "[ -f ~/.bashrc ] && . ~/.bashrc\n",
            "if [ -f \"$HOME/.bashrc\" ]; then source \"$HOME/.bashrc\"; fi\n",
        ] {
            assert!(sources_bashrc(yes.as_bytes()), "{yes}");
        }
        for no in [
            "# source ~/.bashrc\n",
            "export PATH=/x\n",
            "cp ~/.bashrc /tmp\n",
        ] {
            assert!(!sources_bashrc(no.as_bytes()), "{no}");
        }
    }

    #[test]
    fn default_targets_follow_existing_profiles_and_login_shell() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let zdot = home.join("zdot");
        fs::create_dir(&zdot).unwrap();
        fs::write(home.join(".bashrc"), "").unwrap();
        fs::write(home.join(".bash_profile"), "export A=1\n").unwrap();
        let env = env_in(
            home,
            &[("SHELL", "/bin/zsh"), ("ZDOTDIR", zdot.to_str().unwrap())],
            true,
        );
        let targets = enable_targets(&env, &[]).unwrap();
        assert_eq!(
            targets,
            vec![
                (Shell::Zsh, zdot.join(".zshrc")),
                (Shell::Bash, home.join(".bashrc")),
                (Shell::Bash, home.join(".bash_profile")),
            ]
        );

        // Linux ignores `.bash_profile`; a profile that sources `.bashrc` is skipped on macOS.
        let linux = AdminEnv {
            macos: false,
            ..env.clone()
        };
        assert!(
            !enable_targets(&linux, &[Shell::Bash])
                .unwrap()
                .iter()
                .any(|(_, p)| p.ends_with(".bash_profile"))
        );
        fs::write(home.join(".bash_profile"), ". ~/.bashrc\n").unwrap();
        assert_eq!(
            enable_targets(&env, &[Shell::Bash]).unwrap(),
            vec![(Shell::Bash, home.join(".bashrc"))]
        );

        // macOS without `.bashrc`: non-login shells still need it, so both get the block.
        fs::remove_file(home.join(".bashrc")).unwrap();
        fs::write(home.join(".bash_profile"), "export A=1\n").unwrap();
        assert_eq!(
            enable_targets(&env, &[Shell::Bash]).unwrap(),
            vec![
                (Shell::Bash, home.join(".bashrc")),
                (Shell::Bash, home.join(".bash_profile")),
            ]
        );

        let bare = env_in(home, &[("SHELL", "/bin/tcsh")], false);
        fs::remove_file(home.join(".bash_profile")).unwrap();
        assert!(matches!(
            enable_targets(&bare, &[]),
            Err(AdminError::NoShell)
        ));
        let fish = env_in(home, &[("XDG_CONFIG_HOME", "/xdg")], false);
        assert_eq!(
            enable_targets(&fish, &[Shell::Fish]).unwrap(),
            vec![(
                Shell::Fish,
                Path::new("/xdg/fish/conf.d/npm-reflink.fish").into()
            )]
        );
    }

    #[test]
    fn macos_bash_gets_bashrc_and_login_profile_and_disable_restores_both() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let profile = home.join(".bash_profile");
        fs::write(&profile, "export A=1\n").unwrap();
        let env = env_in(home, &[("SHELL", "/bin/zsh")], true);

        let out = enable(&env, &[Shell::Bash], false, None).unwrap();
        assert!(out.contains("created   ~/.bashrc\n"), "{out}");
        assert!(out.contains("updated   ~/.bash_profile\n"), "{out}");
        let hook = env.hook_path();
        for path in [home.join(".bashrc"), profile.clone()] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                text.contains(&require_fragment(&hook)),
                "{}",
                path.display()
            );
        }

        let out = disable(&env).unwrap();
        assert!(out.contains("deleted ~/.bashrc\n"), "{out}");
        assert!(
            out.contains("removed block from ~/.bash_profile\n"),
            "{out}"
        );
        assert!(!home.join(".bashrc").exists());
        assert_eq!(fs::read_to_string(&profile).unwrap(), "export A=1\n");
    }

    #[cfg(unix)]
    #[test]
    fn disable_deletes_only_profiles_enable_created_and_never_symlinks() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let env = env_in(home, &[], false);
        let conf_d = home.join(".config/fish/conf.d");
        let fish = conf_d.join(FISH_FILE);
        fs::create_dir_all(&conf_d).unwrap();

        // A symlink to a blank file in a dotfiles repo: the target is restored through the link.
        let dotfiles = home.join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        fs::write(dotfiles.join("blank.fish"), "  \n").unwrap();
        std::os::unix::fs::symlink(dotfiles.join("blank.fish"), &fish).unwrap();
        enable(&env, &[Shell::Fish], false, None).unwrap();
        assert!(
            fs::read_to_string(dotfiles.join("blank.fish"))
                .unwrap()
                .contains(BLOCK_START)
        );
        let out = disable(&env).unwrap();
        assert!(out.contains("removed block from"), "{out}");
        assert!(fs::symlink_metadata(&fish).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(dotfiles.join("blank.fish")).unwrap(),
            "  \n"
        );

        // A pre-existing empty file is kept.
        fs::remove_file(&fish).unwrap();
        fs::write(&fish, "").unwrap();
        enable(&env, &[Shell::Fish], false, None).unwrap();
        disable(&env).unwrap();
        assert_eq!(fs::read(&fish).unwrap(), b"");

        // A file `enable` created is deleted, even after a second `enable`.
        fs::remove_file(&fish).unwrap();
        enable(&env, &[Shell::Fish], false, None).unwrap();
        let created = fs::read_to_string(&fish).unwrap();
        assert!(created.contains(CREATED_NOTE), "{created}");
        assert!(
            enable(&env, &[Shell::Fish], false, None)
                .unwrap()
                .contains("unchanged")
        );
        let out = disable(&env).unwrap();
        assert!(
            out.contains("deleted ~/.config/fish/conf.d/npm-reflink.fish"),
            "{out}"
        );
        assert!(!fish.exists());

        // Whitespace the user added to a file `enable` created is kept.
        enable(&env, &[Shell::Fish], false, None).unwrap();
        let mut appended = fs::read(&fish).unwrap();
        appended.extend_from_slice(b"  \n");
        fs::write(&fish, &appended).unwrap();
        let out = disable(&env).unwrap();
        assert!(out.contains("removed block from"), "{out}");
        assert_eq!(fs::read(&fish).unwrap(), b"  \n");
        fs::remove_file(&fish).unwrap();

        // A dangling symlink: `enable` creates the target, `disable` deletes only that target.
        std::os::unix::fs::symlink(dotfiles.join("new.fish"), &fish).unwrap();
        enable(&env, &[Shell::Fish], false, None).unwrap();
        assert!(dotfiles.join("new.fish").is_file());
        disable(&env).unwrap();
        assert!(fs::symlink_metadata(&fish).unwrap().is_symlink());
        assert!(!dotfiles.join("new.fish").exists());
    }
}
