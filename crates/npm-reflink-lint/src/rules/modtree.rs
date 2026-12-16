use std::collections::BTreeSet;

use super::attrs;
use crate::{
    Rule, Violation,
    lex::{self, Token},
};

const MAX_DEPTH: usize = 64;

struct Step {
    name: String,
    candidates: Vec<String>,
}

fn is_src_dir(dir: &str) -> bool {
    let parts: Vec<&str> = dir.split('/').collect();
    matches!(parts.as_slice(), ["crates", _, "src"])
}

fn declarer(path: &str) -> Option<Step> {
    let (dir, file) = path.rsplit_once('/')?;
    let (container, name) = if file == "mod.rs" {
        dir.rsplit_once('/')?
    } else {
        let name = file.strip_suffix(".rs")?;
        if is_src_dir(dir) && (name == "lib" || name == "main") {
            return None;
        }
        (dir, name)
    };
    let candidates = if is_src_dir(container) {
        vec![
            format!("{container}/lib.rs"),
            format!("{container}/main.rs"),
        ]
    } else {
        vec![format!("{container}/mod.rs"), format!("{container}.rs")]
    };
    Some(Step {
        name: name.to_owned(),
        candidates,
    })
}

fn declaration(src: &str, name: &str) -> Option<bool> {
    let tokens = lex::rust::lex(src).ok()?;
    let code: Vec<Token> = tokens
        .into_iter()
        .filter(|t| !t.kind.is_comment())
        .collect();
    let mut found = false;
    let mut all_cfg_test = true;
    for decl in attrs::mod_decls(src, &code) {
        if decl.name == name && !decl.inline && decl.depth == 0 {
            found = true;
            all_cfg_test &= decl.cfg_test;
        }
    }
    found.then_some(all_cfg_test)
}

pub fn check_test_file(rel: &str, read: &dyn Fn(&str) -> Option<String>) -> Vec<Violation> {
    let mut stack = vec![(rel.to_owned(), 0usize)];
    let mut visited = BTreeSet::new();
    while let Some((current, depth)) = stack.pop() {
        if depth >= MAX_DEPTH || !visited.insert(current.clone()) {
            continue;
        }
        let Some(step) = declarer(&current) else {
            let message = "test file is reachable without `#[cfg(test)]`; declare it as \
                           `#[cfg(test)] mod <name>;`";
            return vec![Violation::new(Rule::TestFileLegitimacy, rel, 1, message)];
        };
        let parents: Vec<(String, bool)> = step
            .candidates
            .iter()
            .filter_map(|candidate| {
                let src = read(candidate)?;
                declaration(&src, &step.name).map(|cfg_test| (candidate.clone(), cfg_test))
            })
            .collect();
        if parents.is_empty() {
            let message = format!(
                "no parent module declares `mod {};` (looked in {})",
                step.name,
                step.candidates.join(", ")
            );
            return vec![Violation::new(Rule::TestFileLegitimacy, rel, 1, message)];
        }
        for (parent, cfg_test) in parents {
            if !cfg_test {
                stack.push((parent, depth + 1));
            }
        }
    }
    Vec::new()
}
