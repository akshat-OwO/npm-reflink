use super::{
    FileCtx,
    attrs::{self, Attr, text},
};
use crate::{
    Rule, Violation, classify,
    lex::{Kind, Token},
};

pub(super) fn check(ctx: &FileCtx<'_>, out: &mut Vec<Violation>) {
    let code: Vec<Token> = ctx
        .tokens
        .iter()
        .filter(|t| !t.kind.is_comment())
        .copied()
        .collect();
    if !classify::in_sys(ctx.rel) {
        for token in &code {
            if token.kind == Kind::Ident && token.text(ctx.src) == "unsafe" {
                let message = "`unsafe` is allowed only in files under a `sys/` directory or \
                               named `sys.rs`";
                out.push(Violation::new(
                    Rule::UnsafeLocation,
                    ctx.rel,
                    token.line,
                    message,
                ));
            }
        }
    }
    if !ctx.class.test {
        for decl in attrs::mod_decls(ctx.src, &code) {
            if decl.inline && decl.cfg_test {
                let message = format!(
                    "inline `#[cfg(test)] mod {} {{ .. }}`; move the body to a test file and \
                     declare `#[cfg(test)] mod {};`",
                    decl.name, decl.name
                );
                out.push(Violation::new(
                    Rule::NoInlineTestModule,
                    ctx.rel,
                    decl.line,
                    message,
                ));
            }
        }
    }
    for attr in attrs::attributes(ctx.src, &code) {
        attribute(ctx, &code, attr, out);
    }
    super::silent_drop::check(ctx, &code, out);
}

fn attribute(ctx: &FileCtx<'_>, code: &[Token], attr: Attr, out: &mut Vec<Violation>) {
    let src = ctx.src;
    let first = text(src, code, attr.open + 1);
    let keys: Vec<&str> = if first == "cfg_attr" {
        (attr.open + 1..attr.close)
            .filter(|&k| {
                code.get(k).is_some_and(|t| t.kind == Kind::Ident) && text(src, code, k + 1) == "="
            })
            .map(|k| text(src, code, k))
            .collect()
    } else if text(src, code, attr.open + 2) == "=" {
        vec![first]
    } else {
        Vec::new()
    };
    let line = code.get(attr.hash).map_or(1, |t| t.line);
    for key in keys {
        match key {
            "path" if !shared_common(ctx, code, attr) => {
                let message = "`#[path = ..]` is not allowed; use the default module file layout";
                out.push(Violation::new(Rule::NoPathAttr, ctx.rel, line, message));
            }
            "doc" => {
                let message = "`#[doc = ..]` is a comment in another form and is not allowed";
                out.push(Violation::new(Rule::NoDocAttr, ctx.rel, line, message));
            }
            _ => {}
        }
    }
}

fn shared_common(ctx: &FileCtx<'_>, code: &[Token], attr: Attr) -> bool {
    let src = ctx.src;
    let inner: Vec<&str> = (attr.open + 1..attr.close)
        .map(|i| text(src, code, i))
        .collect();
    let after: Vec<&str> = (attr.close + 1..attr.close + 4)
        .map(|i| text(src, code, i))
        .collect();
    classify::is_test_target_main(ctx.rel)
        && !attr.inner
        && inner == ["path", "=", "\"../common/mod.rs\""]
        && after == ["mod", "common", ";"]
}
