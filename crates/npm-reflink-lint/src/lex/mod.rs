mod cursor;
pub mod js;
pub mod rust;
#[cfg(test)]
mod tests;

use std::{fmt, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lang {
    Rust,
    Js,
}

impl Lang {
    pub fn of(path: &Path) -> Option<Lang> {
        match path.extension()?.to_str()? {
            "rs" => Some(Lang::Rust),
            "cjs" | "js" => Some(Lang::Js),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentStyle {
    Line,
    OuterDoc,
    InnerDoc,
    Block,
    OuterBlockDoc,
    InnerBlockDoc,
    HtmlOpen,
    HtmlClose,
}

impl CommentStyle {
    pub fn describe(self) -> &'static str {
        match self {
            CommentStyle::Line => "`//` comment",
            CommentStyle::OuterDoc => "`///` doc comment",
            CommentStyle::InnerDoc => "`//!` doc comment",
            CommentStyle::Block => "`/* */` comment",
            CommentStyle::OuterBlockDoc => "`/** */` doc comment",
            CommentStyle::InnerBlockDoc => "`/*! */` doc comment",
            CommentStyle::HtmlOpen => "`<!--` HTML-like comment",
            CommentStyle::HtmlClose => "`-->` HTML-like comment",
        }
    }

    pub fn is_line(self) -> bool {
        matches!(
            self,
            CommentStyle::Line
                | CommentStyle::OuterDoc
                | CommentStyle::InnerDoc
                | CommentStyle::HtmlOpen
                | CommentStyle::HtmlClose
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ident,
    Lifetime,
    Literal,
    Punct,
    Shebang,
    Comment(CommentStyle),
}

impl Kind {
    pub fn is_comment(self) -> bool {
        matches!(self, Kind::Comment(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

impl Token {
    pub fn text(self, src: &str) -> &str {
        src.get(self.start..self.end).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

pub fn lex(lang: Lang, src: &str) -> Result<Vec<Token>, LexError> {
    match lang {
        Lang::Rust => rust::lex(src),
        Lang::Js => js::lex(src),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Divergence {
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
}

impl fmt::Display for Divergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} vs {}", side(&self.left), side(&self.right))
    }
}

fn side(at: &Option<(usize, String)>) -> String {
    match at {
        Some((line, text)) => format!("line {line} `{text}`"),
        None => "end of file".to_owned(),
    }
}

pub fn significant(tokens: &[Token]) -> usize {
    tokens.iter().filter(|t| !t.kind.is_comment()).count()
}

pub fn first_divergence(
    left: &str,
    left_tokens: &[Token],
    right: &str,
    right_tokens: &[Token],
) -> Option<Divergence> {
    let mut a = left_tokens.iter().filter(|t| !t.kind.is_comment());
    let mut b = right_tokens.iter().filter(|t| !t.kind.is_comment());
    loop {
        let (x, y) = (a.next(), b.next());
        if x.is_none() && y.is_none() {
            return None;
        }
        if let (Some(x), Some(y)) = (x, y)
            && x.kind == y.kind
            && x.text(left) == y.text(right)
        {
            continue;
        }
        return Some(Divergence {
            left: x.map(|t| excerpt(*t, left)),
            right: y.map(|t| excerpt(*t, right)),
        });
    }
}

fn excerpt(token: Token, src: &str) -> (usize, String) {
    (token.line, token.text(src).chars().take(60).collect())
}
