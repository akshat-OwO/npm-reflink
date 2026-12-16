#[cfg(test)]
mod tests;

use super::{
    CommentStyle, Kind, LexError, Token,
    cursor::{Cursor, unterminated},
};

const REGEX_AFTER_KEYWORDS: [&str; 14] = [
    "await",
    "case",
    "delete",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "of",
    "return",
    "throw",
    "typeof",
    "void",
    "yield",
];

pub(crate) fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

const CONTROL_PAREN_KEYWORDS: [&str; 4] = ["for", "if", "while", "with"];

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let mut lexer = Lexer {
        cursor: Cursor::new(src),
        tokens: Vec::new(),
        templates: Vec::new(),
        parens: Vec::new(),
        last_paren_control: false,
        line_start: true,
    };
    if src.starts_with("#!") {
        lexer.cursor.eat_while(|c| !is_line_terminator(c));
        lexer.push(Kind::Shebang, 0, 1);
    }
    while let Some(ch) = lexer.cursor.peek(0) {
        lexer.step(ch)?;
    }
    if !lexer.templates.is_empty() {
        return Err(unterminated(lexer.cursor.line, "template substitution"));
    }
    Ok(lexer.tokens)
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

struct Lexer<'a> {
    cursor: Cursor<'a>,
    tokens: Vec<Token>,
    templates: Vec<usize>,
    parens: Vec<bool>,
    last_paren_control: bool,
    line_start: bool,
}

impl Lexer<'_> {
    fn push(&mut self, kind: Kind, start: usize, line: usize) {
        self.tokens.push(Token {
            kind,
            start,
            end: self.cursor.pos,
            line,
        });
    }

    fn step(&mut self, ch: char) -> Result<(), LexError> {
        let start = self.cursor.pos;
        let line = self.cursor.line;
        let rest = self.cursor.rest();
        match ch {
            c if is_line_terminator(c) => {
                self.cursor.bump();
                self.line_start = true;
                return Ok(());
            }
            c if c.is_whitespace() => {
                self.cursor.bump();
                return Ok(());
            }
            '/' if rest.starts_with("//") => {
                return self.line_comment(CommentStyle::Line, start, line);
            }
            '/' if rest.starts_with("/*") => {
                self.cursor.block_comment(false, line)?;
                self.push(Kind::Comment(CommentStyle::Block), start, line);
                if self.cursor.since(start).chars().any(is_line_terminator) {
                    self.line_start = true;
                }
                return Ok(());
            }
            '<' if rest.starts_with("<!--") => {
                return self.line_comment(CommentStyle::HtmlOpen, start, line);
            }
            '-' if self.line_start && rest.starts_with("-->") => {
                return self.line_comment(CommentStyle::HtmlClose, start, line);
            }
            _ => {}
        }
        self.line_start = false;
        self.token(ch, start, line)
    }

    fn token(&mut self, ch: char, start: usize, line: usize) -> Result<(), LexError> {
        let next = self.cursor.peek(1);
        let mut closed_control_paren = false;
        match ch {
            '\'' | '"' => {
                self.string(ch, line)?;
                self.push(Kind::Literal, start, line);
            }
            '`' => {
                self.cursor.bump();
                self.template(start, line)?;
            }
            '}' if self.templates.last() == Some(&0) => {
                self.templates.pop();
                self.cursor.bump();
                self.template(start, line)?;
            }
            '{' | '}' => {
                if let Some(depth) = self.templates.last_mut() {
                    *depth = if ch == '{' { *depth + 1 } else { *depth - 1 };
                }
                self.cursor.bump();
                self.push(Kind::Punct, start, line);
            }
            '(' => {
                let control = self.preceded_by_control_keyword();
                self.parens.push(control);
                self.cursor.bump();
                self.push(Kind::Punct, start, line);
            }
            ')' => {
                closed_control_paren = self.parens.pop().unwrap_or(false);
                self.cursor.bump();
                self.push(Kind::Punct, start, line);
            }
            '/' if self.regex_allowed() => {
                self.regex(line)?;
                self.push(Kind::Literal, start, line);
            }
            c if c.is_ascii_digit() || (c == '.' && next.is_some_and(|d| d.is_ascii_digit())) => {
                self.cursor.number();
                self.push(Kind::Literal, start, line);
            }
            c if is_ident_start(c) => {
                self.cursor.eat_while(is_ident_continue);
                self.push(Kind::Ident, start, line);
            }
            '+' | '-' if next == Some(ch) => {
                self.cursor.advance(2);
                self.push(Kind::Punct, start, line);
            }
            _ => {
                self.cursor.bump();
                self.push(Kind::Punct, start, line);
            }
        }
        self.last_paren_control = closed_control_paren;
        Ok(())
    }

    fn token_text(&self, token: &Token) -> &str {
        self.cursor
            .since(0)
            .get(token.start..token.end)
            .unwrap_or_default()
    }

    fn is_member_prefix(&self, token: Option<&Token>) -> bool {
        token.is_some_and(|t| t.kind == Kind::Punct && matches!(self.token_text(t), "." | "#"))
    }

    fn preceded_by_control_keyword(&self) -> bool {
        let mut prev = self.tokens.iter().rev().filter(|t| !t.kind.is_comment());
        let Some(first) = prev.next() else {
            return false;
        };
        if first.kind != Kind::Ident {
            return false;
        }
        let first_text = self.token_text(first);
        let second = prev.next();
        if CONTROL_PAREN_KEYWORDS.contains(&first_text) {
            return !self.is_member_prefix(second);
        }
        if first_text == "await"
            && second.is_some_and(|t| t.kind == Kind::Ident && self.token_text(t) == "for")
        {
            return !self.is_member_prefix(prev.next());
        }
        false
    }

    fn line_comment(
        &mut self,
        style: CommentStyle,
        start: usize,
        line: usize,
    ) -> Result<(), LexError> {
        self.cursor.eat_while(|c| !is_line_terminator(c));
        self.push(Kind::Comment(style), start, line);
        Ok(())
    }

    fn string(&mut self, quote: char, line: usize) -> Result<(), LexError> {
        self.cursor.bump();
        loop {
            match self.cursor.bump() {
                None | Some('\n' | '\r') => return Err(unterminated(line, "string")),
                Some('\\') => {
                    if self.cursor.rest().starts_with("\r\n") {
                        self.cursor.bump();
                    }
                    self.cursor.bump();
                }
                Some(c) if c == quote => return Ok(()),
                Some(_) => {}
            }
        }
    }

    fn template(&mut self, start: usize, line: usize) -> Result<(), LexError> {
        loop {
            match self.cursor.bump() {
                None => return Err(unterminated(line, "template literal")),
                Some('\\') => {
                    self.cursor.bump();
                }
                Some('`') => break,
                Some('$') if self.cursor.peek(0) == Some('{') => {
                    self.cursor.bump();
                    self.templates.push(0);
                    break;
                }
                Some(_) => {}
            }
        }
        self.push(Kind::Literal, start, line);
        Ok(())
    }

    fn regex(&mut self, line: usize) -> Result<(), LexError> {
        self.cursor.bump();
        let mut class = false;
        loop {
            match self.cursor.bump() {
                None => return Err(unterminated(line, "regular expression")),
                Some(c) if is_line_terminator(c) => {
                    return Err(unterminated(line, "regular expression"));
                }
                Some('\\') => {
                    if self.cursor.bump().is_none_or(is_line_terminator) {
                        return Err(unterminated(line, "regular expression"));
                    }
                }
                Some('[') => class = true,
                Some(']') => class = false,
                Some('/') if !class => break,
                Some(_) => {}
            }
        }
        self.cursor.eat_while(is_ident_continue);
        Ok(())
    }

    fn regex_allowed(&self) -> bool {
        let Some(token) = self.tokens.iter().rev().find(|t| !t.kind.is_comment()) else {
            return true;
        };
        let text = self.token_text(token);
        match token.kind {
            Kind::Punct if text == ")" => self.last_paren_control,
            Kind::Punct => !matches!(text, "]" | "}" | "++" | "--"),
            Kind::Ident => REGEX_AFTER_KEYWORDS.contains(&text),
            Kind::Literal => text.ends_with("${"),
            Kind::Shebang => true,
            Kind::Lifetime | Kind::Comment(_) => false,
        }
    }
}
