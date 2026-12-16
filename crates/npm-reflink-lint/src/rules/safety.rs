use super::FileCtx;
use crate::{
    Rule, Violation,
    lex::{CommentStyle, Kind, Token},
};

const MARK: &str = "// SAFETY:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) first: usize,
    pub(crate) last: usize,
}

impl Block {
    pub(crate) fn contains(self, at: usize) -> bool {
        self.first <= at && at <= self.last
    }
}

pub(crate) fn blocks(src: &str, tokens: &[Token]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        if token.kind != Kind::Comment(CommentStyle::Line) {
            continue;
        }
        if token.text(src).starts_with(MARK) {
            out.push(Block { first: i, last: i });
            continue;
        }
        if let Some(block) = out.last_mut()
            && block.last + 1 == i
            && tokens
                .get(block.last)
                .is_some_and(|prev| prev.line + 1 == token.line)
        {
            block.last = i;
        }
    }
    out
}

fn is_unsafe(src: &str, token: &Token) -> bool {
    token.kind == Kind::Ident && token.text(src) == "unsafe"
}

fn is_boundary(src: &str, token: &Token) -> bool {
    token.kind == Kind::Punct && matches!(token.text(src), ";" | "{" | "}")
}

fn misplaced(style: CommentStyle, text: &str) -> bool {
    let body = text.trim_start_matches(['/', '*', '!']).trim_start();
    body.starts_with("SAFETY:") && !(style == CommentStyle::Line && text.starts_with(MARK))
}

fn followed_by_unsafe(ctx: &FileCtx<'_>, last: usize) -> bool {
    for token in ctx.tokens.iter().skip(last + 1) {
        if token.kind.is_comment() {
            continue;
        }
        if is_unsafe(ctx.src, token) {
            return true;
        }
        if is_boundary(ctx.src, token) {
            return false;
        }
    }
    false
}

fn preceded_by_block(ctx: &FileCtx<'_>, blocks: &[Block], at: usize) -> bool {
    for (i, token) in ctx.tokens.iter().enumerate().take(at).rev() {
        if token.kind.is_comment() {
            if blocks.iter().any(|b| b.contains(i)) {
                return true;
            }
            continue;
        }
        if is_boundary(ctx.src, token) {
            return false;
        }
    }
    false
}

pub(super) fn check(ctx: &FileCtx<'_>, blocks: &[Block], out: &mut Vec<Violation>) {
    for block in blocks {
        if !followed_by_unsafe(ctx, block.last) {
            let line = ctx.tokens.get(block.first).map_or(1, |t| t.line);
            let message = "`// SAFETY:` comment is not followed by an `unsafe` token before the \
                           next `;`, `{` or `}`";
            out.push(Violation::new(Rule::SafetyComment, ctx.rel, line, message));
        }
    }
    for (i, token) in ctx.tokens.iter().enumerate() {
        if let Kind::Comment(style) = token.kind
            && misplaced(style, token.text(ctx.src))
        {
            let message = "SAFETY comments must be plain `// SAFETY:` line comments";
            out.push(Violation::new(
                Rule::SafetyComment,
                ctx.rel,
                token.line,
                message,
            ));
        }
        if is_unsafe(ctx.src, token) && !preceded_by_block(ctx, blocks, i) {
            let message = "`unsafe` needs a `// SAFETY:` comment before it, with no `;`, `{` or \
                           `}` in between";
            out.push(Violation::new(
                Rule::SafetyComment,
                ctx.rel,
                token.line,
                message,
            ));
        }
    }
}
