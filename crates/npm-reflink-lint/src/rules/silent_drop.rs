use super::{FileCtx, attrs::text};
use crate::{
    Rule, Violation,
    lex::{Kind, Token},
};

const FS_CRITICAL_CALLS: &[&str] = &["write", "copy", "create_dir", "create_dir_all", "hard_link"];

const CRITICAL_CALLS: &[&str] = &[
    "create_symlink",
    "write_atomic",
    "atomic_write",
    "sync_all",
    "sync_data",
    "ingest_dir",
    "ingest_build",
    "ingest_tarball",
    "publish_staged",
    "finalize_staged",
    "announce",
    "move_aside",
    "retire_build",
    "verify_store",
    "collect_garbage",
    "lock_and_drop_builds",
    "stage_swap",
    "commit_staging",
    "stage_remove",
    "remove_target_tree",
    "rollback",
    "rollback_swap",
    "recover_interrupted",
    "try_evict_guard",
    "acquire_project_lock",
    "try_acquire_project_lock",
    "acquire_read_lock",
    "acquire_write_lock",
    "format_hidden_lockfile",
    "rewrite_hidden_lockfile_format",
    "write_hidden_lockfile",
    "replace_hidden_lockfile",
    "write_lockfile_saves",
];

const TERMINAL_ERROR_HANDLERS: &[&str] = &["unwrap_or_else", "inspect_err", "expect", "unwrap"];

const PASSTHROUGH_COMBINATORS: &[&str] = &["or_else", "and_then", "map", "map_err"];

pub(super) fn check(ctx: &FileCtx<'_>, code: &[Token], out: &mut Vec<Violation>) {
    if ctx.class.test {
        return;
    }
    let src = ctx.src;
    let mut i = 0usize;
    while i < code.len() {
        let Some((expr_start, semi)) = discarded_let_expr(src, code, i) else {
            i += 1;
            continue;
        };
        let expr = strip_enclosing_parens(src, &code[expr_start..semi]);
        if !ends_with_try(src, expr)
            && let Some(label) = find_dropped_critical_call(src, expr)
        {
            out.push(Violation::new(
                Rule::SilentErrorDrop,
                ctx.rel,
                code[i].line,
                format!(
                    "`let _ = ..` silently drops the result of `{label}`; propagate or handle \
                     the error"
                ),
            ));
        }
        i = semi + 1;
    }
}

fn discarded_let_expr(src: &str, code: &[Token], at: usize) -> Option<(usize, usize)> {
    let tok = code.get(at)?;
    if tok.kind != Kind::Ident || tok.text(src) != "let" {
        return None;
    }
    if at > 0
        && code[at - 1].kind == Kind::Ident
        && matches!(code[at - 1].text(src), "if" | "while")
    {
        return None;
    }
    let pat = code.get(at + 1)?;
    if pat.kind != Kind::Ident || pat.text(src) != "_" {
        return None;
    }
    let expr_start = match text(src, code, at + 2) {
        "=" => at + 3,
        ":" => find_top_level(src, code, at + 3, "=", ";")? + 1,
        _ => return None,
    };
    let semi = find_top_level(src, code, expr_start, ";", "")?;
    Some((expr_start, semi))
}

fn find_top_level(
    src: &str,
    code: &[Token],
    from: usize,
    target: &str,
    abort: &str,
) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, token) in code.iter().enumerate().skip(from) {
        if token.kind != Kind::Punct {
            continue;
        }
        match token.text(src) {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            t if depth == 0 && t == target => return Some(idx),
            t if depth == 0 && !abort.is_empty() && t == abort => return None,
            _ => {}
        }
    }
    None
}

fn ends_with_try(src: &str, expr: &[Token]) -> bool {
    expr.last()
        .is_some_and(|t| t.kind == Kind::Punct && t.text(src) == "?")
}

fn strip_enclosing_parens<'a>(src: &str, mut expr: &'a [Token]) -> &'a [Token] {
    while expr.len() >= 2
        && expr[0].kind == Kind::Punct
        && expr[0].text(src) == "("
        && matching_paren(src, expr, 0) == Some(expr.len() - 1)
    {
        expr = &expr[1..expr.len() - 1];
    }
    expr
}

fn is_handled_after_call(src: &str, expr: &[Token], close: usize) -> bool {
    let mut pos = close;
    loop {
        if text(src, expr, pos + 1) == "?" {
            return true;
        }
        if text(src, expr, pos + 1) != "." {
            return false;
        }
        let Some(method) = expr.get(pos + 2).filter(|t| t.kind == Kind::Ident) else {
            return false;
        };
        let Some(open) = call_open_paren(src, expr, pos + 3) else {
            return false;
        };
        let Some(next_close) = matching_paren(src, expr, open) else {
            return false;
        };
        let name = method.text(src);
        if TERMINAL_ERROR_HANDLERS.contains(&name) {
            return true;
        }
        if PASSTHROUGH_COMBINATORS.contains(&name) {
            pos = next_close;
            continue;
        }
        return false;
    }
}

fn find_dropped_critical_call(src: &str, expr: &[Token]) -> Option<String> {
    let mut k = 0usize;
    let mut depth = 0usize;
    while k < expr.len() {
        if expr[k].kind == Kind::Punct {
            match expr[k].text(src) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            k += 1;
            continue;
        }
        if depth != 0 || expr[k].kind != Kind::Ident {
            k += 1;
            continue;
        }
        let word = expr[k].text(src);
        if word == "fs"
            && text(src, expr, k + 1) == ":"
            && text(src, expr, k + 2) == ":"
            && expr.get(k + 3).is_some_and(|t| t.kind == Kind::Ident)
        {
            let op = expr[k + 3].text(src);
            if FS_CRITICAL_CALLS.contains(&op)
                && let Some(open) = call_open_paren(src, expr, k + 4)
                && let Some(close) = matching_paren(src, expr, open)
            {
                if !is_handled_after_call(src, expr, close) {
                    return Some(format!("fs::{op}"));
                }
                k = close + 1;
                continue;
            }
        }
        if CRITICAL_CALLS.contains(&word)
            && !(k > 0 && expr[k - 1].kind == Kind::Ident && expr[k - 1].text(src) == "fn")
            && let Some(open) = call_open_paren(src, expr, k + 1)
            && let Some(close) = matching_paren(src, expr, open)
        {
            if !is_handled_after_call(src, expr, close) {
                return Some(word.to_owned());
            }
            k = close + 1;
            continue;
        }
        k += 1;
    }
    None
}

fn call_open_paren(src: &str, expr: &[Token], at: usize) -> Option<usize> {
    if text(src, expr, at) == "(" {
        return Some(at);
    }
    if text(src, expr, at) == ":"
        && text(src, expr, at + 1) == ":"
        && text(src, expr, at + 2) == "<"
    {
        let mut depth = 0usize;
        for (idx, token) in expr.iter().enumerate().skip(at + 2) {
            if token.kind != Kind::Punct {
                continue;
            }
            match token.text(src) {
                "<" => depth += 1,
                ">" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return (text(src, expr, idx + 1) == "(").then_some(idx + 1);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn matching_paren(src: &str, expr: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, token) in expr.iter().enumerate().skip(open) {
        if token.kind != Kind::Punct {
            continue;
        }
        match token.text(src) {
            "(" => depth += 1,
            ")" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}
