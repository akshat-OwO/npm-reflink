mod files;
mod hook;
mod rust;

use crate::{
    Rule, Violation,
    classify::{self, Class},
    lex,
    rules::{FileCtx, check_size, check_tokens},
};

pub(super) fn lint_source(rel: &str, src: &str) -> Vec<Violation> {
    let class: Class = classify::classify(rel).unwrap();
    let tokens = lex::lex(class.lang, src).unwrap();
    let mut out = check_size(rel, src, class);
    out.extend(check_tokens(&FileCtx {
        rel,
        src,
        tokens: &tokens,
        class,
    }));
    out.sort();
    out
}

pub(super) fn hits(rel: &str, src: &str) -> Vec<(Rule, usize)> {
    lint_source(rel, src)
        .into_iter()
        .map(|v| (v.rule, v.line))
        .collect()
}
