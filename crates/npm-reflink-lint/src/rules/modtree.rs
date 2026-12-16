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
    attrs::mod_decls(src, &code)
        .into_iter()
        .find(|d| d.name == name && !d.inline && d.depth == 0)
        .map(|d| d.cfg_test)
}

pub fn check_test_file(rel: &str, read: &dyn Fn(&str) -> Option<String>) -> Vec<Violation> {
    let mut current = rel.to_owned();
    for _ in 0..MAX_DEPTH {
        let Some(step) = declarer(&current) else {
            let message = "test file is reachable without `#[cfg(test)]`; declare it as \
                           `#[cfg(test)] mod <name>;`";
            return vec![Violation::new(Rule::TestFileLegitimacy, rel, 1, message)];
        };
        let found = step.candidates.iter().find_map(|candidate| {
            let src = read(candidate)?;
            declaration(&src, &step.name).map(|cfg_test| (candidate.clone(), cfg_test))
        });
        match found {
            None => {
                let message = format!(
                    "no parent module declares `mod {};` (looked in {})",
                    step.name,
                    step.candidates.join(", ")
                );
                return vec![Violation::new(Rule::TestFileLegitimacy, rel, 1, message)];
            }
            Some((_, true)) => return Vec::new(),
            Some((parent, false)) => current = parent,
        }
    }
    Vec::new()
}
