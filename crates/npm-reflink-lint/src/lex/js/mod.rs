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

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let mut lexer = Lexer {
        cursor: Cursor::new(src),
        tokens: Vec::new(),
        templates: Vec::new(),
        line_start: true,
    };
    if src.starts_with("#!") {
        lexer.cursor.eat_while(|c| c != '\n');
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
            '\n' => {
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
                if self.cursor.since(start).contains('\n') {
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
        Ok(())
    }

    fn line_comment(
        &mut self,
        style: CommentStyle,
        start: usize,
        line: usize,
    ) -> Result<(), LexError> {
        self.cursor.eat_while(|c| c != '\n');
        self.push(Kind::Comment(style), start, line);
        Ok(())
    }

    fn string(&mut self, quote: char, line: usize) -> Result<(), LexError> {
        self.cursor.bump();
        loop {
            match self.cursor.bump() {
                None | Some('\n') => return Err(unterminated(line, "string")),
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
                None | Some('\n') => return Err(unterminated(line, "regular expression")),
                Some('\\') => {
                    if matches!(self.cursor.bump(), None | Some('\n')) {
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
        let text = self
            .cursor
            .since(0)
            .get(token.start..token.end)
            .unwrap_or_default();
        match token.kind {
            Kind::Punct => !matches!(text, ")" | "]" | "}" | "++" | "--"),
            Kind::Ident => REGEX_AFTER_KEYWORDS.contains(&text),
            Kind::Literal => text.ends_with("${"),
            Kind::Shebang => true,
            Kind::Lifetime | Kind::Comment(_) => false,
        }
    }
}
