use super::*;

pub(super) struct JsonScanner<'a> {
    bytes: &'a [u8],
    pub(super) pos: usize,
    end: usize,
}

impl<'a> JsonScanner<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            end: bytes.len(),
        }
    }

    pub(super) fn new_slice(bytes: &'a [u8], start: usize, end: usize) -> Self {
        Self {
            bytes,
            pos: start,
            end,
        }
    }

    pub(super) fn peek(&self) -> Option<u8> {
        if self.pos < self.end {
            self.bytes.get(self.pos).copied()
        } else {
            None
        }
    }

    pub(super) fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    pub(super) fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(format!(
                "expected `{}` at byte {}",
                char::from(expected),
                self.pos
            )),
        }
    }

    pub(super) fn read_string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.skip_string()?;
        let raw = &self.bytes[start..self.pos];
        serde_json::from_slice::<String>(raw)
            .map_err(|e| format!("invalid JSON string at byte {start}: {e}"))
    }

    fn skip_string(&mut self) -> Result<(), String> {
        self.expect_byte(b'"')?;
        while self.pos < self.end {
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            self.pos += 1;
            match b {
                b'"' => return Ok(()),
                b'\\' => {
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("unterminated string escape".to_owned());
                    };
                    if self.pos >= self.end {
                        return Err("unterminated string escape".to_owned());
                    }
                    self.pos += 1;
                    if esc == b'u' {
                        let hex_end = self.pos.saturating_add(4);
                        if hex_end > self.end {
                            return Err("truncated \\u escape".to_owned());
                        }
                        self.pos = hex_end;
                    }
                }
                0x00..=0x1f => return Err("unescaped control character in string".to_owned()),
                _ => {}
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    pub(super) fn scan_value(&mut self, depth: usize) -> Result<usize, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".to_owned());
        }
        let Some(first) = self.peek() else {
            return Err("unexpected end of JSON".to_owned());
        };
        match first {
            b'"' => {
                self.skip_string()?;
                Ok(self.pos)
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(self.pos);
                }
                loop {
                    self.skip_ws();
                    self.skip_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_ws();
                    self.scan_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(self.pos);
                        }
                        _ => return Err(format!("expected `,` or `}}` at byte {}", self.pos)),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(self.pos);
                }
                loop {
                    self.skip_ws();
                    self.scan_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(self.pos);
                        }
                        _ => return Err(format!("expected `,` or `]` at byte {}", self.pos)),
                    }
                }
            }
            b't' => self.expect_literal(b"true"),
            b'f' => self.expect_literal(b"false"),
            b'n' => self.expect_literal(b"null"),
            b'-' | b'0'..=b'9' => self.scan_number(),
            other => Err(format!(
                "unexpected byte 0x{other:02x} at byte {}",
                self.pos
            )),
        }
    }

    fn expect_literal(&mut self, literal: &[u8]) -> Result<usize, String> {
        let end = self.pos.saturating_add(literal.len());
        if end <= self.end && &self.bytes[self.pos..end] == literal {
            self.pos = end;
            Ok(self.pos)
        } else {
            Err(format!("invalid JSON literal at byte {}", self.pos))
        }
    }

    fn scan_number(&mut self) -> Result<usize, String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at byte {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction in number at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent in number at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(self.pos)
    }
}
