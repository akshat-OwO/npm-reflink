use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use crate::{
    LintError, Rule, Violation,
    classify::{HOOK_DIR, LOADER, LOADER_HEADER},
    lex::{Kind, js},
    walk,
};

const ORDER: &str = "crates/npm-reflink-cli/hook/main.order";
const PRELUDE: &str = "prelude.cjs";
const PLACEHOLDERS: [&str; 5] = [
    "'__NPM_REFLINK_VERSION__'",
    "'__NPM_REFLINK_BIN__'",
    "'__NPM_REFLINK_BIN_SIZE__'",
    "'__NPM_REFLINK_SUPPORTED_NPM_MAJORS__'",
    "'__NPM_REFLINK_MINIMUM_NPM_VERSION__'",
];
const HEADER_PLACEHOLDER: &str = "__NPM_REFLINK_VERSION_COMMENT__";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookTree {
    pub order: Option<String>,
    pub loader: Option<String>,
    pub fragments: BTreeMap<String, String>,
    pub stray: Vec<String>,
}

impl HookTree {
    pub fn load(dir: &Path) -> Result<HookTree, LintError> {
        let mut tree = HookTree::default();
        for path in walk::files(dir)? {
            let Ok(rel) = path.strip_prefix(dir) else {
                continue;
            };
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let rel = rel.join("/");
            let js = rel.ends_with(".cjs") || rel.ends_with(".js");
            let read = || fs::read_to_string(&path).map_err(LintError::io(&path));
            if rel == "main.order" {
                tree.order = Some(read()?);
            } else if rel == "loader.cjs" {
                tree.loader = Some(read()?);
            } else if let Some(fragment) = rel.strip_prefix("main/")
                && js
            {
                tree.fragments.insert(fragment.to_owned(), read()?);
            } else if js {
                tree.stray.push(rel);
            }
        }
        Ok(tree)
    }
}

pub(super) fn check(tree: &HookTree) -> Vec<Violation> {
    let mut out = Vec::new();
    manifest(tree, &mut out);
    header(tree, &mut out);
    literals(tree, &mut out);
    super::hook_parts::check(tree, &mut out);
    out
}

fn literals(tree: &HookTree, out: &mut Vec<Violation>) {
    for (name, text) in &tree.fragments {
        for token in js::lex(text).unwrap_or_default() {
            let spans_lines = text
                .get(token.start..token.end)
                .is_some_and(|literal| literal.contains(js::is_line_terminator));
            if token.kind == Kind::Literal && spans_lines {
                let message =
                    "a string or template must not span lines; build.rs drops indentation"
                        .to_owned();
                let path = fragment_path(name);
                out.push(Violation::new(
                    Rule::HookLiteral,
                    &path,
                    token.line,
                    message,
                ));
            }
        }
    }
}

pub(super) fn fragment_path(name: &str) -> String {
    format!("{HOOK_DIR}/main/{name}")
}

fn is_kebab(part: &str) -> bool {
    !part.is_empty()
        && part.split('-').all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

fn name_problem(name: &str) -> Option<String> {
    let stem = name
        .strip_suffix(".cjs")
        .or_else(|| name.strip_suffix(".js"))
        .unwrap_or(name);
    if stem.split('/').all(is_kebab) {
        None
    } else {
        Some(format!("`{name}` is not kebab-case"))
    }
}

fn entry_problem(entry: &str) -> Option<String> {
    if entry.trim().is_empty() {
        return Some("blank line".to_owned());
    }
    if entry.starts_with('#') || entry.starts_with("//") {
        return Some("comments are not allowed".to_owned());
    }
    if entry.starts_with('/')
        || entry
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Some(format!(
            "`{entry}` must be a relative path inside hook/main/"
        ));
    }
    if !entry.ends_with(".cjs") {
        return Some(format!("`{entry}` must name a `.cjs` fragment"));
    }
    name_problem(entry)
}

fn manifest(tree: &HookTree, out: &mut Vec<Violation>) {
    let push = |out: &mut Vec<Violation>, path: &str, line: usize, message: String| {
        out.push(Violation::new(Rule::HookManifest, path, line, message));
    };
    let mut listed = BTreeSet::new();
    match &tree.order {
        None => push(
            out,
            ORDER,
            1,
            "hook/main.order is missing; list every hook/main fragment in load order".to_owned(),
        ),
        Some(order) => {
            let body = order.strip_suffix('\n').unwrap_or(order);
            if body.is_empty() {
                push(
                    out,
                    ORDER,
                    1,
                    "hook/main.order lists no fragments".to_owned(),
                );
            }
            let later_part = body.find("\n\n").map(|at| body[..at].split('\n').count());
            for (i, entry) in body.split('\n').enumerate().filter(|_| !body.is_empty()) {
                if Some(i) == later_part {
                    continue;
                }
                if let Some(problem) = entry_problem(entry) {
                    push(out, ORDER, i + 1, problem);
                } else if !listed.insert(entry) {
                    push(out, ORDER, i + 1, format!("`{entry}` is listed twice"));
                } else if !tree.fragments.contains_key(entry) {
                    let message = format!("`{entry}` does not exist under hook/main/");
                    push(out, ORDER, i + 1, message);
                }
            }
        }
    }
    for name in tree.fragments.keys() {
        let path = fragment_path(name);
        if !listed.contains(name.as_str()) {
            push(
                out,
                &path,
                1,
                "fragment is not listed in hook/main.order".to_owned(),
            );
        }
        if let Some(problem) = name_problem(name) {
            push(out, &path, 1, problem);
        }
    }
    for stray in &tree.stray {
        let message = "only loader.cjs may live in hook/ outside hook/main/".to_owned();
        push(out, &format!("{HOOK_DIR}/{stray}"), 1, message);
    }
}

fn header(tree: &HookTree, out: &mut Vec<Violation>) {
    let push = |out: &mut Vec<Violation>, path: &str, line: usize, message: String| {
        out.push(Violation::new(Rule::HookHeader, path, line, message));
    };
    match &tree.loader {
        None => push(out, LOADER, 1, "hook/loader.cjs is missing".to_owned()),
        Some(text) => {
            let first = text.split('\n').next().map(|l| l.trim_end_matches('\r'));
            if first != Some(LOADER_HEADER) {
                push(
                    out,
                    LOADER,
                    1,
                    format!("line 1 must be exactly `{LOADER_HEADER}`"),
                );
            }
        }
    }
    for (name, text) in &tree.fragments {
        for (i, line) in text.split('\n').enumerate() {
            if line.contains(HEADER_PLACEHOLDER) {
                let message =
                    format!("fragments must not contain {HEADER_PLACEHOLDER}; build.rs writes it");
                push(out, &fragment_path(name), i + 1, message);
            }
        }
    }
    for placeholder in PLACEHOLDERS {
        let mut total = 0;
        for (name, text) in &tree.fragments {
            for (i, line) in text.split('\n').enumerate() {
                let n = line.matches(placeholder).count();
                total += n;
                if n > 0 && name != PRELUDE {
                    let message = format!("{placeholder} may appear only in hook/main/{PRELUDE}");
                    push(out, &fragment_path(name), i + 1, message);
                }
            }
        }
        if total != 1 {
            let message = format!(
                "{placeholder} must occur exactly once across hook/main fragments, in \
                 {PRELUDE}; found {total}"
            );
            push(out, &fragment_path(PRELUDE), 1, message);
        }
    }
}
