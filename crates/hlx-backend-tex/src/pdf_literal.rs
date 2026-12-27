//! Tokenizer for the PDF content-stream subset found in `pdf:literal` / `pdf:code` specials.

#![forbid(unsafe_code)]

/// Operand preceding a content-stream operator.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Operand {
    /// Integer or real number.
    Number(f64),
    /// Array of numbers (non-numeric elements are skipped).
    Array(Vec<f64>),
    /// Name, without its slash.
    Name(String),
    /// String or dictionary; no supported operator consumes these.
    Other,
}

/// Lexical element of a content stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Token<'a> {
    /// Operand value.
    Operand(Operand),
    /// Operator keyword.
    Operator(&'a str),
}

/// Splits `source` into operands and operators, never failing on malformed input.
pub(crate) fn tokenize(source: &str) -> Vec<Token<'_>> {
    let mut lexer = Lexer { source, pos: 0 };
    let mut tokens = Vec::new();
    while let Some(byte) = lexer.peek() {
        match byte {
            b if is_space(b) => lexer.pos += 1,
            b'%' => lexer.skip_comment(),
            b'[' => {
                lexer.pos += 1;
                tokens.push(Token::Operand(lexer.array()));
            }
            b'(' => {
                lexer.skip_string();
                tokens.push(Token::Operand(Operand::Other));
            }
            b'<' => {
                lexer.skip_angle();
                tokens.push(Token::Operand(Operand::Other));
            }
            b'/' => {
                lexer.pos += 1;
                tokens.push(Token::Operand(Operand::Name(lexer.word().to_owned())));
            }
            b if is_delimiter(b) => lexer.pos += 1,
            _ => {
                let word = lexer.word();
                tokens.push(match parse_number(word) {
                    Some(value) => Token::Operand(Operand::Number(value)),
                    None => Token::Operator(word),
                });
            }
        }
    }
    tokens
}

/// Parses a PDF number. Unlike [`str::parse`], rejects exponents, `inf` and `nan`.
pub(crate) fn parse_number(word: &str) -> Option<f64> {
    let digits = word.strip_prefix(['+', '-']).unwrap_or(word);
    let valid = digits.bytes().any(|b| b.is_ascii_digit())
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if !valid {
        return None;
    }
    word.parse().ok()
}

pub(crate) const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0)
}

pub(crate) const fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

struct Lexer<'a> {
    source: &'a str,
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.pos).copied()
    }

    /// Consumes a run of regular characters. Delimiters are ASCII, so slicing is always valid.
    fn word(&mut self) -> &'a str {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| !is_space(b) && !is_delimiter(b))
        {
            self.pos += 1;
        }
        self.source.get(start..self.pos).unwrap_or("")
    }

    fn skip_comment(&mut self) {
        while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
            self.pos += 1;
        }
    }

    fn skip_string(&mut self) {
        let mut depth = 0usize;
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'\\' => self.pos += 1,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// Skips a hex string or a (possibly nested) dictionary.
    fn skip_angle(&mut self) {
        let mut depth = 0usize;
        while let Some(byte) = self.peek() {
            match byte {
                b'(' => {
                    self.skip_string();
                    continue;
                }
                b'<' => depth += 1,
                b'>' => depth -= 1,
                _ => {}
            }
            self.pos += 1;
            if depth == 0 {
                return;
            }
        }
    }

    fn array(&mut self) -> Operand {
        let mut numbers = Vec::new();
        while let Some(byte) = self.peek() {
            match byte {
                b']' => {
                    self.pos += 1;
                    break;
                }
                b'(' => self.skip_string(),
                b'%' => self.skip_comment(),
                b if is_space(b) || is_delimiter(b) => self.pos += 1,
                _ => {
                    if let Some(value) = parse_number(self.word()) {
                        numbers.push(value);
                    }
                }
            }
        }
        Operand::Array(numbers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_compact_operators_arrays_and_ignored_operands() {
        assert_eq!(
            tokenize("[3 -.5]0 d/GS1 gs(a\\)b)Tj<<//K (>)>>x%c\n+2 w"),
            vec![
                Token::Operand(Operand::Array(vec![3.0, -0.5])),
                Token::Operand(Operand::Number(0.0)),
                Token::Operator("d"),
                Token::Operand(Operand::Name("GS1".to_owned())),
                Token::Operator("gs"),
                Token::Operand(Operand::Other),
                Token::Operator("Tj"),
                Token::Operand(Operand::Other),
                Token::Operator("x"),
                Token::Operand(Operand::Number(2.0)),
                Token::Operator("w"),
            ]
        );
    }

    #[test]
    fn malformed_input_terminates_without_panicking() {
        for source in [
            "(",
            "<<",
            "[",
            "\\",
            "[1 (",
            "(\\",
            "é [é",
            "--1 inf nan 1e5",
        ] {
            let _ = tokenize(source);
        }
        assert_eq!(parse_number("inf"), None);
        assert_eq!(parse_number("1e5"), None);
        assert_eq!(parse_number("-.5"), Some(-0.5));
    }
}
