use std::{fs, path::Path};

const HOOK_VERSION_HEADER: &str = "// npm-reflink-hook-version: ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    Active,
    OptedOut,
    FileMissing,
    NotLoaded,
}

impl HookState {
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

pub fn require_fragment(hook: &Path) -> String {
    let path = hook.to_string_lossy();
    if path.contains([' ', '"', '\\']) {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("--require \"{escaped}\"")
    } else {
        format!("--require {path}")
    }
}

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

pub fn hook_version(contents: &str) -> Option<&str> {
    contents
        .lines()
        .next()?
        .strip_prefix(HOOK_VERSION_HEADER)
        .map(str::trim)
}

pub fn hook_main_module(contents: &str) -> Option<&str> {
    contents.lines().find_map(|line| {
        line.strip_prefix("const MAIN_MODULE = \"")?
            .strip_suffix("\";")
    })
}

#[cfg(test)]
mod tests;
