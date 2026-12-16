mod files;
#[cfg(test)]
mod tests;

use std::fmt;

pub use files::{StripSummary, strip_paths};

use crate::{
    lex::{self, Divergence, Kind, Lang, LexError, Token},
    rules,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StripError {
    Lex(LexError),
    Relex(LexError),
    Diverged(Divergence),
}

impl fmt::Display for StripError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StripError::Lex(e) => write!(f, "cannot lex: {e}"),
            StripError::Relex(e) => write!(f, "stripped text no longer lexes: {e}"),
            StripError::Diverged(d) => write!(f, "non-comment tokens diverge: {d}"),
        }
    }
}

struct Edit {
    start: usize,
    end: usize,
    with: &'static str,
}

pub fn strip_source(lang: Lang, rel: &str, src: &str) -> Result<Option<String>, StripError> {
    let tokens = lex::lex(lang, src).map_err(StripError::Lex)?;
    let removable = removable(lang, rel, src, &tokens);
    if !removable.contains(&true) {
        return Ok(None);
    }
    let mid = apply(src, &plan(lang, src, &tokens, &removable));
    let mid_tokens = lex::lex(lang, &mid).map_err(StripError::Relex)?;
    let out = tidy(lang, &mid, &mid_tokens);
    let out_tokens = lex::lex(lang, &out).map_err(StripError::Relex)?;
    if let Some(divergence) = lex::first_divergence(src, &tokens, &out, &out_tokens) {
        return Err(StripError::Diverged(divergence));
    }
    Ok(Some(out))
}

fn removable(lang: Lang, rel: &str, src: &str, tokens: &[Token]) -> Vec<bool> {
    let blocks = if lang == Lang::Rust {
        rules::safety_blocks(src, tokens)
    } else {
        Vec::new()
    };
    tokens
        .iter()
        .enumerate()
        .map(|(i, t)| {
            t.kind.is_comment()
                && !blocks.iter().any(|b| b.contains(i))
                && !rules::is_loader_header(rel, src, t)
        })
        .collect()
}

fn plan(lang: Lang, src: &str, tokens: &[Token], removable: &[bool]) -> Vec<Edit> {
    let mut next_kept = Vec::with_capacity(tokens.len());
    let mut upcoming = None;
    for (token, &gone) in tokens.iter().zip(removable).rev() {
        next_kept.push(upcoming);
        if !gone {
            upcoming = Some(token.start);
        }
    }
    next_kept.reverse();
    let mut edits = Vec::new();
    let mut prev_end = None;
    for ((token, &gone), next_start) in tokens.iter().zip(removable).zip(next_kept) {
        if gone {
            edits.push(edit_for(lang, src, *token, prev_end, next_start));
        } else {
            prev_end = Some(token.end);
        }
    }
    edits
}

fn horizontal(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn is_terminator(lang: Lang, c: char) -> bool {
    if lang == Lang::Js {
        lex::js::is_line_terminator(c)
    } else {
        c == '\n'
    }
}

fn edit_for(
    lang: Lang,
    src: &str,
    token: Token,
    prev_end: Option<usize>,
    next_start: Option<usize>,
) -> Edit {
    let head = src.get(..token.start).unwrap_or_default();
    let tail = src.get(token.end..).unwrap_or_default();
    let line_begin = head.rfind(|c| is_terminator(lang, c)).map_or(0, |p| {
        p + head
            .get(p..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8)
    });
    let (line_end, after_line) = match tail.find(|c| is_terminator(lang, c)) {
        Some(p) => {
            let end = token.end + p;
            let rest = tail.get(p..).unwrap_or_default();
            let term_len = if rest.starts_with("\r\n") {
                2
            } else {
                rest.chars().next().map_or(0, char::len_utf8)
            };
            (end, end + term_len)
        }
        None => (src.len(), src.len()),
    };
    let leading = prev_end.is_none_or(|e| e <= line_begin);
    let trailing = next_start.is_none_or(|s| s > line_end);
    let start = token.start - (head.len() - head.trim_end_matches(horizontal).len());
    let end = token.end + (tail.len() - tail.trim_start_matches(horizontal).len());
    match (leading, trailing) {
        (true, true) => Edit {
            start: line_begin,
            end: after_line.min(src.len()),
            with: "",
        },
        (false, true) => Edit {
            start,
            end,
            with: "",
        },
        (true, false) => Edit {
            start: token.start,
            end,
            with: "",
        },
        (false, false) => Edit {
            start,
            end,
            with: joiner(lang, src, token, start, end),
        },
    }
}

fn joiner(lang: Lang, src: &str, token: Token, start: usize, end: usize) -> &'static str {
    if lang == Lang::Js && token.text(src).chars().any(lex::js::is_line_terminator) {
        return "\n";
    }
    let prev = src.get(..start).and_then(|s| s.chars().next_back());
    let next = src.get(end..).and_then(|s| s.chars().next());
    match (prev, next) {
        (Some(p), Some(n))
            if !p.is_whitespace()
                && !n.is_whitespace()
                && !"([{".contains(p)
                && !")]},;.".contains(n) =>
        {
            " "
        }
        _ => "",
    }
}

fn apply(src: &str, edits: &[Edit]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0;
    for edit in edits {
        let start = edit.start.max(cursor);
        if edit.end < start {
            continue;
        }
        out.push_str(src.get(cursor..start).unwrap_or_default());
        if !(edit.with == " " && out.ends_with(' ')) {
            out.push_str(edit.with);
        }
        cursor = edit.end;
    }
    out.push_str(src.get(cursor..).unwrap_or_default());
    out
}

fn is_punct(text: &str, token: Option<&Token>, want: &str) -> bool {
    token.is_some_and(|t| t.kind == Kind::Punct && t.text(text) == want)
}

fn brace_adjacent(text: &str, tokens: &[Token], start: usize, end: usize) -> bool {
    let before = tokens.partition_point(|t| t.end <= start);
    let prev = before.checked_sub(1).and_then(|i| tokens.get(i));
    let next = tokens.get(tokens.partition_point(|t| t.start < end));
    is_punct(text, prev, "{") || is_punct(text, next, "}")
}

fn tidy(lang: Lang, text: &str, tokens: &[Token]) -> String {
    let spans: Vec<(usize, usize)> = tokens
        .iter()
        .filter(|t| t.text(text).contains('\n'))
        .map(|t| (t.start, t.end))
        .collect();
    let mut kept: Vec<(&str, bool)> = Vec::new();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        let inside = spans.iter().any(|&(s, e)| s < start && start < e);
        let blank = !inside && line.trim().is_empty();
        let after_blank = kept.last().is_none_or(|&(_, b)| b);
        let hugs_brace = lang == Lang::Js && brace_adjacent(text, tokens, start, pos);
        if blank && (after_blank || hugs_brace) {
            continue;
        }
        kept.push((line, blank));
    }
    while kept.last().is_some_and(|&(_, b)| b) {
        kept.pop();
    }
    kept.into_iter().map(|(line, _)| line).collect()
}
