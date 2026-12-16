use std::path::{Component, Path};

use crate::lex::Lang;

pub const HOOK_DIR: &str = "crates/npm-reflink-cli/hook";
pub const LOADER: &str = "crates/npm-reflink-cli/hook/loader.cjs";
pub const LOADER_HEADER: &str = "// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Class {
    pub lang: Lang,
    pub test: bool,
}

pub fn rel_path(root: Option<&Path>, path: &Path) -> String {
    if let Some(root) = root
        && let Ok(rel) = path.strip_prefix(root)
    {
        return parts(rel).join("/");
    }
    let parts = parts(path);
    let from = parts.iter().rposition(|p| p == "crates").unwrap_or(0);
    parts.get(from..).unwrap_or_default().join("/")
}

fn parts(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

pub fn excluded_dir(name: &str) -> bool {
    matches!(name, "target" | "fixtures" | "node_modules") || name.starts_with('.')
}

pub fn classify(rel: &str) -> Option<Class> {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() < 3 || parts.first() != Some(&"crates") {
        return None;
    }
    let (file, dirs) = parts.split_last()?;
    if file.starts_with('.') || dirs.iter().any(|d| excluded_dir(d)) {
        return None;
    }
    let lang = Lang::of(Path::new(file))?;
    Some(Class {
        lang,
        test: lang == Lang::Rust && is_test_path(&parts),
    })
}

fn is_test_path(parts: &[&str]) -> bool {
    let [_, _, area, rest @ ..] = parts else {
        return false;
    };
    let Some((file, dirs)) = rest.split_last() else {
        return false;
    };
    match *area {
        "tests" => true,
        "src" => *file == "tests.rs" || file.ends_with("_tests.rs") || dirs.contains(&"tests"),
        _ => false,
    }
}

pub fn is_src_test_pattern(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    parts.get(2) == Some(&"src") && rel.ends_with(".rs") && is_test_path(&parts)
}

pub fn in_sys(rel: &str) -> bool {
    rel.contains("/sys/") || rel.ends_with("/sys.rs")
}

pub fn is_test_target_main(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    matches!(parts.as_slice(), ["crates", _, "tests", _, "main.rs"])
}
