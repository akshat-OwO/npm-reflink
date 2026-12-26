mod attrs;
mod comments;
mod hook;
mod hook_parts;
mod modtree;
mod safety;
mod silent_drop;
mod size;
mod syntax;
#[cfg(test)]
mod tests;

pub use hook::HookTree;
pub use modtree::check_test_file;
pub use size::line_count;

pub(crate) use self::{comments::is_loader_header, safety::blocks as safety_blocks};
use crate::{
    Violation,
    classify::Class,
    lex::{Lang, Token},
};

pub struct FileCtx<'a> {
    pub rel: &'a str,
    pub src: &'a str,
    pub tokens: &'a [Token],
    pub class: Class,
}

pub fn check_size(rel: &str, src: &str, class: Class) -> Vec<Violation> {
    size::check(rel, src, class)
}

pub fn check_tokens(ctx: &FileCtx<'_>) -> Vec<Violation> {
    let mut out = Vec::new();
    let rust = ctx.class.lang == Lang::Rust;
    let blocks = if rust {
        safety::blocks(ctx.src, ctx.tokens)
    } else {
        Vec::new()
    };
    comments::check(ctx, &blocks, &mut out);
    if rust {
        safety::check(ctx, &blocks, &mut out);
        syntax::check(ctx, &mut out);
    }
    out
}

pub fn check_hook(tree: &HookTree) -> Vec<Violation> {
    hook::check(tree)
}
