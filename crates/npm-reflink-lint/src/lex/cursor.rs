use super::LexError;

pub(crate) struct Cursor<'a> {
    src: &'a str,
    pub(crate) pos: usize,
    pub(crate) line: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Cursor {
            src,
            pos: 0,
            line: 1,
        }
    }

    pub(crate) fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or_default()
    }

    pub(crate) fn since(&self, start: usize) -> &'a str {
        self.src.get(start..self.pos).unwrap_or_default()
    }

    pub(crate) fn peek(&self, n: usize) -> Option<char> {
        self.rest().chars().nth(n)
    }

    pub(crate) fn bump(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    pub(crate) fn eat_while(&mut self, keep: impl Fn(char) -> bool) -> usize {
        let mut n = 0;
        while self.peek(0).is_some_and(&keep) {
            self.bump();
            n += 1;
        }
        n
    }

    pub(crate) fn advance(&mut self, bytes: usize) {
        let skipped = self.rest().get(..bytes).unwrap_or_default();
        self.line += skipped.matches('\n').count();
        self.pos += skipped.len();
    }

    pub(crate) fn block_comment(&mut self, nested: bool, line: usize) -> Result<(), LexError> {
        self.advance(2);
        let mut depth = 1usize;
        while depth > 0 {
            match self.bump() {
                None => return Err(unterminated(line, "block comment")),
                Some('/') if nested && self.peek(0) == Some('*') => {
                    self.bump();
                    depth += 1;
                }
                Some('*') if self.peek(0) == Some('/') => {
                    self.bump();
                    depth -= 1;
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    pub(crate) fn number(&mut self) {
        let rest = self.rest();
        let radix = rest.starts_with('0')
            && matches!(
                rest.as_bytes().get(1),
                Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            );
        let mut seen_dot = rest.starts_with('.');
        if seen_dot {
            self.bump();
        }
        let mut plain = !radix;
        while let Some(c) = self.peek(0) {
            if c.is_ascii_digit() || c == '_' {
                self.bump();
            } else if c.is_ascii_alphanumeric() {
                self.bump();
                let exponent = plain
                    && matches!(c, 'e' | 'E')
                    && matches!(self.peek(0), Some('+' | '-'))
                    && self.peek(1).is_some_and(|d| d.is_ascii_digit());
                plain = false;
                if exponent {
                    self.bump();
                }
            } else if c == '.'
                && !seen_dot
                && plain
                && self.peek(1).is_some_and(|d| d.is_ascii_digit())
            {
                seen_dot = true;
                self.bump();
            } else {
                break;
            }
        }
    }
}

pub(crate) fn unterminated(line: usize, what: &str) -> LexError {
    LexError {
        line,
        message: format!("unterminated {what}"),
    }
}
