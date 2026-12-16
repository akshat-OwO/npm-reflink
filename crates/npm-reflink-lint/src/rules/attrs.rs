use crate::lex::{Kind, Token};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attr {
    pub(super) hash: usize,
    pub(super) open: usize,
    pub(super) close: usize,
    pub(super) inner: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModDecl {
    pub(super) name: String,
    pub(super) line: usize,
    pub(super) inline: bool,
    pub(super) depth: usize,
    pub(super) cfg_test: bool,
}

pub(super) fn text<'a>(src: &'a str, code: &[Token], at: usize) -> &'a str {
    code.get(at).map_or("", |t| t.text(src))
}

fn forward(src: &str, code: &[Token], open: usize, l: &str, r: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, token) in code.iter().enumerate().skip(open) {
        match token.text(src) {
            t if t == l => depth += 1,
            t if t == r => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn backward(src: &str, code: &[Token], close: usize, l: &str, r: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, token) in code.iter().enumerate().take(close + 1).rev() {
        match token.text(src) {
            t if t == r => depth += 1,
            t if t == l => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn attributes(src: &str, code: &[Token]) -> Vec<Attr> {
    let mut out = Vec::new();
    for (hash, token) in code.iter().enumerate() {
        if token.kind != Kind::Punct || token.text(src) != "#" {
            continue;
        }
        let (inner, open) = match (text(src, code, hash + 1), text(src, code, hash + 2)) {
            ("!", "[") => (true, hash + 2),
            ("[", _) => (false, hash + 1),
            _ => continue,
        };
        if let Some(close) = forward(src, code, open, "[", "]") {
            out.push(Attr {
                hash,
                open,
                close,
                inner,
            });
        }
    }
    out
}

fn attrs_before(src: &str, code: &[Token], at: usize) -> Vec<(usize, usize)> {
    let mut j = at;
    if j > 0 && text(src, code, j - 1) == ")" {
        if let Some(open) = backward(src, code, j - 1, "(", ")")
            && open > 0
            && text(src, code, open - 1) == "pub"
        {
            j = open - 1;
        }
    } else if j > 0 && text(src, code, j - 1) == "pub" {
        j -= 1;
    }
    let mut out = Vec::new();
    while j > 0 && text(src, code, j - 1) == "]" {
        let Some(open) = backward(src, code, j - 1, "[", "]") else {
            break;
        };
        if open == 0 || text(src, code, open - 1) != "#" {
            break;
        }
        out.push((open, j - 1));
        j = open - 1;
    }
    out
}

fn is_cfg_test(src: &str, code: &[Token], open: usize, close: usize) -> bool {
    let inner: Vec<&str> = (open + 1..close).map(|i| text(src, code, i)).collect();
    inner == ["cfg", "(", "test", ")"]
}

pub(super) fn mod_decls(src: &str, code: &[Token]) -> Vec<ModDecl> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    for (i, token) in code.iter().enumerate() {
        match (token.kind, token.text(src)) {
            (Kind::Punct, "{") => depth += 1,
            (Kind::Punct, "}") => depth = depth.saturating_sub(1),
            (Kind::Ident, "mod") => {
                let Some(name) = code.get(i + 1).filter(|t| t.kind == Kind::Ident) else {
                    continue;
                };
                let inline = match text(src, code, i + 2) {
                    ";" => false,
                    "{" => true,
                    _ => continue,
                };
                let cfg_test = attrs_before(src, code, i)
                    .into_iter()
                    .any(|(open, close)| is_cfg_test(src, code, open, close));
                out.push(ModDecl {
                    name: name.text(src).trim_start_matches("r#").to_owned(),
                    line: token.line,
                    inline,
                    depth,
                    cfg_test,
                });
            }
            _ => {}
        }
    }
    out
}
