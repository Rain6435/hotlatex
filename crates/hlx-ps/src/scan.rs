//! Reads the tokens of a program.

use crate::object::{Names, Object, Res, Signal, Value};
use crate::stream::{File, ascii85, hex_digits};

const SYNTAX_ERROR: Signal = Signal::Error("syntaxerror");
const MAX_NESTING: usize = 64;

pub(crate) enum Token {
    Object(Object),
    /// `//name`, whose value belongs here.
    Immediate(u32),
}

pub(crate) const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 12 | 0)
}

const fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// Reads the next token, or returns `None` at the end of the file. `lookup` finds the value of an
/// immediate name.
pub(crate) fn scan(
    file: &File,
    names: &mut Names,
    lookup: &dyn Fn(u32) -> Option<Object>,
) -> Res<Option<Object>> {
    let start = file.position();
    let token = token(file, names, lookup, 0);
    crate::budget::work(file.position().saturating_sub(start) / 16);
    match token? {
        None => Ok(None),
        Some(Token::Object(object)) => Ok(Some(object)),
        Some(Token::Immediate(name)) => lookup(name).map(Some).ok_or(Signal::Error("undefined")),
    }
}

fn token(
    file: &File,
    names: &mut Names,
    lookup: &dyn Fn(u32) -> Option<Object>,
    depth: usize,
) -> Res<Option<Token>> {
    let first = loop {
        let Some(byte) = file.next()? else {
            return Ok(None);
        };
        if byte == b'%' {
            while !matches!(file.next()?, None | Some(b'\n' | b'\r')) {}
        } else if !is_space(byte) {
            break byte;
        }
    };
    let object = match first {
        b'(' => literal_string(file)?,
        b'<' => match file.peek()? {
            Some(b'<') => {
                file.next()?;
                Object::executable(Value::Name(names.intern(b"<<")))
            }
            Some(b'~') => {
                file.next()?;
                let mut source = Vec::new();
                while let Some(byte) = file.next()? {
                    source.push(byte);
                    // A `>` alone is a digit.
                    if source.ends_with(b"~>") {
                        break;
                    }
                }
                Object::text(ascii85(&source).0)
            }
            _ => {
                let mut source = Vec::new();
                while let Some(byte) = file.next()?.filter(|byte| *byte != b'>') {
                    source.push(byte);
                }
                Object::text(hex_digits(&source).0)
            }
        },
        b'>' => {
            if file.next()? != Some(b'>') {
                return Err(SYNTAX_ERROR);
            }
            Object::executable(Value::Name(names.intern(b">>")))
        }
        b'[' | b']' => Object::executable(Value::Name(names.intern(&[first]))),
        b'{' => {
            if depth >= MAX_NESTING {
                return Err(Signal::Error("limitcheck"));
            }
            let mut items = Vec::new();
            loop {
                match token(file, names, lookup, depth + 1)? {
                    None => return Err(SYNTAX_ERROR),
                    Some(Token::Immediate(name)) => {
                        items.push(lookup(name).ok_or(Signal::Error("undefined"))?);
                    }
                    Some(Token::Object(object)) => {
                        // Only the end of a procedure is a mark that runs.
                        if object.exec && matches!(object.value, Value::Mark) {
                            break;
                        }
                        items.push(object);
                    }
                }
            }
            let mut object = Object::array(items);
            object.exec = true;
            object
        }
        b'}' if depth > 0 => Object::executable(Value::Mark),
        b'}' | b')' => return Err(SYNTAX_ERROR),
        b'/' => {
            let is_immediate = file.peek()? == Some(b'/');
            if is_immediate {
                file.next()?;
            }
            let name = names.intern(&word(file, None)?);
            if is_immediate {
                return Ok(Some(Token::Immediate(name)));
            }
            Object::new(Value::Name(name))
        }
        _ => {
            let word = word(file, Some(first))?;
            parse_number(&word)
                .unwrap_or_else(|| Object::executable(Value::Name(names.intern(&word))))
        }
    };
    Ok(Some(Token::Object(object)))
}

/// Reads up to the next space, which belongs to the word, or up to a delimiter.
fn word(file: &File, first: Option<u8>) -> Res<Vec<u8>> {
    let mut word: Vec<u8> = first.into_iter().collect();
    while let Some(byte) = file.peek()? {
        if is_delimiter(byte) {
            break;
        }
        file.next()?;
        if is_space(byte) {
            // Data may follow. A line can end with two characters.
            if byte == b'\r' && file.peek()? == Some(b'\n') {
                file.next()?;
            }
            break;
        }
        word.push(byte);
    }
    Ok(word)
}

fn literal_string(file: &File) -> Res<Object> {
    let mut bytes = Vec::new();
    let mut depth = 1;
    loop {
        let byte = file.next()?.ok_or(SYNTAX_ERROR)?;
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(Object::text(bytes));
                }
            }
            b'\r' => {
                if file.peek()? == Some(b'\n') {
                    file.next()?;
                }
                bytes.push(b'\n');
                continue;
            }
            b'\\' => {
                let escaped = file.next()?.ok_or(SYNTAX_ERROR)?;
                match escaped {
                    b'n' => bytes.push(b'\n'),
                    b'r' => bytes.push(b'\r'),
                    b't' => bytes.push(b'\t'),
                    b'b' => bytes.push(8),
                    b'f' => bytes.push(12),
                    b'\n' => {}
                    b'\r' => {
                        if file.peek()? == Some(b'\n') {
                            file.next()?;
                        }
                    }
                    b'0'..=b'7' => {
                        let mut code = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            let Some(digit @ b'0'..=b'7') = file.peek()? else {
                                break;
                            };
                            file.next()?;
                            code = code * 8 + u32::from(digit - b'0');
                        }
                        bytes.push(code as u8);
                    }
                    other => bytes.push(other),
                }
                continue;
            }
            _ => {}
        }
        bytes.push(byte);
    }
}

pub(crate) fn parse_number(word: &[u8]) -> Option<Object> {
    let text = std::str::from_utf8(word).ok()?;
    if let Some((base, digits)) = text.split_once('#') {
        let base: u32 = base.parse().ok()?;
        if !(2..=36).contains(&base) || digits.starts_with(['+', '-']) {
            return None;
        }
        let value = u32::from_str_radix(digits, base).ok()?;
        return Some(Object::new(Value::Int(i64::from(value.cast_signed()))));
    }
    // This also keeps out `inf` and `nan`, which Rust would read.
    if !text.bytes().any(|byte| byte.is_ascii_digit())
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return None;
    }
    if let Ok(value) = text.parse::<i64>() {
        return Some(Object::int(value));
    }
    let value: f64 = text.parse().ok()?;
    (value as f32).is_finite().then(|| Object::number(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(source: &str) -> Vec<Object> {
        let file = File::new(source.as_bytes().to_vec());
        let mut names = Names::default();
        let mut found = Vec::new();
        while let Ok(Some(object)) = scan(&file, &mut names, &|_| None) {
            found.push(object);
        }
        found
    }

    #[test]
    fn numbers_have_many_forms() {
        let numbers: Vec<_> = all("1 -2 +.5 1.e2 16#FF 5e-1 - 1a")
            .iter()
            .map(Object::as_number)
            .collect();
        let expected = [
            Some(1.0),
            Some(-2.0),
            Some(0.5),
            Some(100.0),
            Some(255.0),
            Some(0.5),
        ];
        assert_eq!(numbers[..6], expected);
        assert_eq!(numbers[6..], [None, None]);
    }

    #[test]
    fn strings_keep_their_bytes() {
        let strings: Vec<_> = all(r"(a(b)\)\101\n) <414> <~87cURDZ~>")
            .iter()
            .map(Object::as_bytes)
            .collect();
        let expected = [&b"a(b))A\n"[..], b"A@", b"Hello"];
        assert_eq!(strings, expected.map(|bytes| Some(bytes.to_vec())));
    }

    #[test]
    fn one_space_belongs_to_a_word() {
        let file = File::new(b"image\r\n  data{x{y}}".to_vec());
        let mut names = Names::default();
        assert!(scan(&file, &mut names, &|_| None).is_ok());
        assert_eq!(file.read(2), Ok(b"  ".to_vec()));
        scan(&file, &mut names, &|_| None).ok();
        let Ok(Some(object)) = scan(&file, &mut names, &|_| None) else {
            panic!("no procedure");
        };
        assert!(object.is_procedure());
        assert_eq!(object.as_array().map(|array| array.len), Some(2));
    }
}
