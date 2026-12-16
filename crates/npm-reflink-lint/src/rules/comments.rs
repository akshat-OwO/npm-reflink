use super::{FileCtx, safety::Block};
use crate::{
    Rule, Violation,
    classify::{LOADER, LOADER_HEADER},
    lex::{CommentStyle, Kind, Token},
};

pub(crate) fn is_loader_header(rel: &str, src: &str, token: &Token) -> bool {
    rel == LOADER
        && token.line == 1
        && token.kind == Kind::Comment(CommentStyle::Line)
        && token.text(src).trim_end_matches('\r') == LOADER_HEADER
}

fn exempt(ctx: &FileCtx<'_>, blocks: &[Block], at: usize) -> bool {
    blocks.iter().any(|b| b.contains(at))
        || ctx
            .tokens
            .get(at)
            .is_some_and(|t| is_loader_header(ctx.rel, ctx.src, t))
}

pub(super) fn check(ctx: &FileCtx<'_>, blocks: &[Block], out: &mut Vec<Violation>) {
    let mut i = 0;
    while let Some(token) = ctx.tokens.get(i) {
        let Kind::Comment(style) = token.kind else {
            i += 1;
            continue;
        };
        if exempt(ctx, blocks, i) {
            i += 1;
            continue;
        }
        let mut last = i;
        while style.is_line()
            && let (Some(prev), Some(next)) = (ctx.tokens.get(last), ctx.tokens.get(last + 1))
            && next.kind == token.kind
            && next.line == prev.line + 1
            && !exempt(ctx, blocks, last + 1)
        {
            last += 1;
        }
        let lines = last - i + 1;
        let span = if lines > 1 {
            format!(" ({lines} lines)")
        } else {
            String::new()
        };
        let message = format!("{}{span}; comments are not allowed", style.describe());
        out.push(Violation::new(
            Rule::NoComments,
            ctx.rel,
            token.line,
            message,
        ));
        i = last + 1;
    }
}
