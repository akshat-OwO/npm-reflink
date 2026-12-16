#[cfg(test)]
mod tests;

use super::{
    CommentStyle, Kind, LexError, Token,
    cursor::{Cursor, unterminated},
};

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let mut lexer = Lexer {
        cursor: Cursor::new(src),
        tokens: Vec::new(),
    };
    lexer.shebang();
    while let Some(ch) = lexer.cursor.peek(0) {
        lexer.step(ch)?;
    }
    Ok(lexer.tokens)
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

struct Lexer<'a> {
    cursor: Cursor<'a>,
    tokens: Vec<Token>,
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

    fn shebang(&mut self) {
        if let Some(after) = self.cursor.rest().strip_prefix("#!")
            && !after.trim_start().starts_with('[')
        {
            self.cursor.eat_while(|c| c != '\n');
            self.push(Kind::Shebang, 0, 1);
        }
    }

    fn step(&mut self, ch: char) -> Result<(), LexError> {
        let start = self.cursor.pos;
        let line = self.cursor.line;
        match ch {
            '/' if self.cursor.peek(1) == Some('/') => self.line_comment(start, line),
            '/' if self.cursor.peek(1) == Some('*') => {
                let style = block_style(self.cursor.rest());
                self.cursor.block_comment(true, line)?;
                self.push(Kind::Comment(style), start, line);
            }
            '\'' => self.quote(start, line)?,
            '"' => {
                self.cursor.bump();
                self.string_body(line)?;
                self.push(Kind::Literal, start, line);
            }
            c if c.is_whitespace() => {
                self.cursor.bump();
            }
            c if c.is_ascii_digit() => {
                self.cursor.number();
                self.push(Kind::Literal, start, line);
            }
            c if is_ident_start(c) => self.word(start, line)?,
            _ => {
                self.cursor.bump();
                self.push(Kind::Punct, start, line);
            }
        }
        Ok(())
    }

    fn line_comment(&mut self, start: usize, line: usize) {
        let rest = self.cursor.rest();
        let style = if rest.starts_with("///") && !rest.starts_with("////") {
            CommentStyle::OuterDoc
        } else if rest.starts_with("//!") {
            CommentStyle::InnerDoc
        } else {
            CommentStyle::Line
        };
        self.cursor.eat_while(|c| c != '\n');
        self.push(Kind::Comment(style), start, line);
    }

    fn quote(&mut self, start: usize, line: usize) -> Result<(), LexError> {
        if self.cursor.peek(1) == Some('\\') || self.cursor.peek(2) == Some('\'') {
            self.char_body(line)?;
            self.push(Kind::Literal, start, line);
            return Ok(());
        }
        self.cursor.bump();
        if self.cursor.eat_while(is_ident_continue) == 0 {
            return Err(LexError {
                line,
                message: "stray `'`".to_owned(),
            });
        }
        self.push(Kind::Lifetime, start, line);
        Ok(())
    }

    fn char_body(&mut self, line: usize) -> Result<(), LexError> {
        self.cursor.bump();
        loop {
            match self.cursor.bump() {
                None | Some('\n') => return Err(unterminated(line, "character literal")),
                Some('\\') => {
                    self.cursor.bump();
                }
                Some('\'') => return Ok(()),
                Some(_) => {}
            }
        }
    }

    fn string_body(&mut self, line: usize) -> Result<(), LexError> {
        loop {
            match self.cursor.bump() {
                None => return Err(unterminated(line, "string")),
                Some('\\') => {
                    self.cursor.bump();
                }
                Some('"') => return Ok(()),
                Some(_) => {}
            }
        }
    }

    fn word(&mut self, start: usize, line: usize) -> Result<(), LexError> {
        self.cursor.eat_while(is_ident_continue);
        let word = self.cursor.since(start);
        match (word, self.cursor.peek(0)) {
            ("r" | "br" | "cr", Some('"' | '#')) => return self.raw(start, line, word == "r"),
            ("b" | "c", Some('"')) => {
                self.cursor.bump();
                self.string_body(line)?;
            }
            ("b", Some('\'')) => self.char_body(line)?,
            _ => {
                self.push(Kind::Ident, start, line);
                return Ok(());
            }
        }
        self.push(Kind::Literal, start, line);
        Ok(())
    }

    fn raw(&mut self, start: usize, line: usize, may_be_ident: bool) -> Result<(), LexError> {
        let hashes = self.cursor.eat_while(|c| c == '#');
        if self.cursor.peek(0) != Some('"') {
            if may_be_ident && hashes == 1 && self.cursor.peek(0).is_some_and(is_ident_start) {
                self.cursor.eat_while(is_ident_continue);
                self.push(Kind::Ident, start, line);
                return Ok(());
            }
            return Err(LexError {
                line,
                message: "malformed raw string".to_owned(),
            });
        }
        self.cursor.bump();
        let close = format!("\"{}", "#".repeat(hashes));
        let Some(at) = self.cursor.rest().find(&close) else {
            return Err(unterminated(line, "raw string"));
        };
        self.cursor.advance(at + close.len());
        self.push(Kind::Literal, start, line);
        Ok(())
    }
}

fn block_style(rest: &str) -> CommentStyle {
    if rest.starts_with("/*!") {
        CommentStyle::InnerBlockDoc
    } else if rest.starts_with("/**") && !rest.starts_with("/***") && !rest.starts_with("/**/") {
        CommentStyle::OuterBlockDoc
    } else {
        CommentStyle::Block
    }
}
