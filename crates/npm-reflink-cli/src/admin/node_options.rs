//! `NODE_OPTIONS` parsing and hook detection.

use std::{fs, path::Path};

/// First-line header `hook.cjs` carries to record the CLI version that wrote it.
const HOOK_VERSION_HEADER: &str = "// npm-reflink-hook-version: ";

/// Whether the current environment loads the hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    /// `NODE_OPTIONS` requires the hook and the hook file exists.
    Active,
    /// `NODE_OPTIONS` requires the hook, but `NPM_REFLINK=0` turns it off.
    OptedOut,
    /// `NODE_OPTIONS` requires the hook, but the hook file is missing.
    FileMissing,
    /// `NODE_OPTIONS` does not require the hook.
    NotLoaded,
}

impl HookState {
    /// Classifies the hook from `NODE_OPTIONS`, `NPM_REFLINK`, and the hook file on disk.
    pub fn detect(node_options: Option<&str>, opt_out: Option<&str>, hook: &Path) -> Self {
        if !node_options.is_some_and(|value| requires(value, hook)) {
            Self::NotLoaded
        } else if !hook.is_file() {
            Self::FileMissing
        } else if opt_out == Some("0") {
            Self::OptedOut
        } else {
            Self::Active
        }
    }
}

/// Formats the `NODE_OPTIONS` fragment that loads `hook`, quoting the path the way Node's
/// `NODE_OPTIONS` parser expects when it contains spaces, quotes, or backslashes.
pub fn require_fragment(hook: &Path) -> String {
    let path = hook.to_string_lossy();
    if path.contains([' ', '"', '\\']) {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("--require \"{escaped}\"")
    } else {
        format!("--require {path}")
    }
}

/// Splits `NODE_OPTIONS` like Node does (`ParseNodeOptionsEnvVar`): spaces separate arguments,
/// double quotes group, and a backslash escapes the next character inside quotes.
pub fn split(value: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut in_string = false;
    let mut new_arg = true;
    let mut chars = value.chars();
    while let Some(mut c) = chars.next() {
        if c == '\\' && in_string {
            match chars.next() {
                Some(next) => c = next,
                None => break,
            }
        } else if c == ' ' && !in_string {
            new_arg = true;
            continue;
        } else if c == '"' {
            in_string = !in_string;
            continue;
        }
        match args.last_mut() {
            Some(last) if !new_arg => last.push(c),
            _ => args.push(c.to_string()),
        }
        new_arg = false;
    }
    args
}

/// Returns whether `NODE_OPTIONS` preloads `hook` via `--require <path>`, `--require=<path>`, or
/// `-r <path>`. Node rejects `-r=<path>` in `NODE_OPTIONS`, so that spelling does not count.
pub fn requires(value: &str, hook: &Path) -> bool {
    let args = split(value);
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let path = match arg.as_str() {
            "--require" | "-r" => iter.next().map(String::as_str),
            other => other.strip_prefix("--require="),
        };
        if path.is_some_and(|p| same_path(Path::new(p), hook)) {
            return true;
        }
    }
    false
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs::canonicalize(a), fs::canonicalize(b)),
            (Ok(ca), Ok(cb)) if ca == cb
        )
}

/// Reads the CLI version recorded in `hook.cjs`'s first line.
pub fn hook_version(contents: &str) -> Option<&str> {
    contents
        .lines()
        .next()?
        .strip_prefix(HOOK_VERSION_HEADER)
        .map(str::trim)
}

/// Reads the file name of the main module `hook.cjs` loads (`const MAIN_MODULE = "<name>";`),
/// which `npm-reflink hook path` writes next to it.
pub fn hook_main_module(contents: &str) -> Option<&str> {
    contents.lines().find_map(|line| {
        line.strip_prefix("const MAIN_MODULE = \"")?
            .strip_suffix("\";")
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{requires, split};

    /// The spellings `requires` recognizes, for a hook at `hook`.
    fn recognized_forms(hook: &str) -> Vec<String> {
        vec![
            format!("--require {hook}"),
            format!("--require={hook}"),
            format!("--inspect-port=0 -r {hook}"),
            format!(r#"--require "{hook}""#),
        ]
    }

    #[test]
    fn splits_like_node() {
        assert_eq!(
            split(r#"--max-old-space-size=4096  --require "/a b/h.cjs" -r x"#),
            vec![
                "--max-old-space-size=4096",
                "--require",
                "/a b/h.cjs",
                "-r",
                "x"
            ]
        );
        assert_eq!(split(r#""a\"b\\c""#), vec![r#"a"b\c"#]);
        assert_eq!(split("a\\b"), vec!["a\\b"]);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn detects_every_require_form() {
        let hook = Path::new("/home/u/.npm-reflink/hook.cjs");
        for value in [
            "--require /home/u/.npm-reflink/hook.cjs",
            "--require=/home/u/.npm-reflink/hook.cjs",
            "--inspect -r /home/u/.npm-reflink/hook.cjs --max-old-space-size=1",
            r#"--require "/home/u/.npm-reflink/hook.cjs""#,
        ] {
            assert!(requires(value, hook), "{value}");
        }
        for value in recognized_forms("/home/u/.npm-reflink/hook.cjs") {
            assert!(requires(&value, hook), "{value}");
        }
        for value in [
            "",
            "--require /other/hook.cjs",
            "/home/u/.npm-reflink/hook.cjs",
            "--require",
            "--import /home/u/.npm-reflink/hook.cjs",
            // Node refuses to start with this spelling in `NODE_OPTIONS`.
            "-r=/home/u/.npm-reflink/hook.cjs",
        ] {
            assert!(!requires(value, hook), "{value}");
        }
    }
}
