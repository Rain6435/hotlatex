//! The part of the shell's language that LaTeX packages use.

use std::iter::Peekable;
use std::str::Chars;

/// Command without operators.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Simple {
    pub(crate) words: Vec<Word>,
    /// File for its standard output.
    pub(crate) target: Option<String>,
    /// Whether it only runs if the one before succeeded.
    pub(crate) needs_success: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Word {
    Text(String),
    /// The first of these files that exists, or the last one, from `kpsewhich A || B`.
    Found(Vec<String>),
}

/// Splits a command line. Returns `None` if it uses anything else of the shell.
pub(crate) fn parse(line: &str) -> Option<Vec<Simple>> {
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut target = None;
    let mut needs_success = false;
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        let separator = match chars.peek() {
            Some('`') => {
                chars.next();
                words.push(Word::Found(found_names(&mut chars)?));
                continue;
            }
            Some('>') => {
                target = Some(redirection(&mut chars)?);
                continue;
            }
            Some(';') | None => chars.next(),
            Some('&') => {
                chars.next();
                chars.next_if_eq(&'&')?;
                Some('&')
            }
            Some(_) => {
                let word = text(&mut chars)?;
                match (word.as_str(), chars.peek()) {
                    ("1", Some('>')) => target = Some(redirection(&mut chars)?),
                    // Nobody sees the messages of errors.
                    ("2", Some('>')) => {
                        redirection(&mut chars)?;
                    }
                    _ => words.push(Word::Text(word)),
                }
                continue;
            }
        };
        if !words.is_empty() {
            commands.push(Simple {
                words: std::mem::take(&mut words),
                target: target.take(),
                needs_success,
            });
        } else if separator == Some('&') || target.is_some() {
            return None;
        }
        if separator.is_none() {
            return Some(commands).filter(|commands| !commands.is_empty());
        }
        needs_success = separator == Some('&');
    }
}

/// Reads `> FILE` or `>&1`, and returns the file.
fn redirection(chars: &mut Peekable<Chars<'_>>) -> Option<String> {
    chars.next();
    if chars.next_if_eq(&'&').is_some() {
        chars.next_if_eq(&'1')?;
        return Some(String::from("/dev/null"));
    }
    while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
    Some(text(chars)?).filter(|name| !name.is_empty())
}

/// Reads a word up to a space or an operator, and removes its quotes.
fn text(chars: &mut Peekable<Chars<'_>>) -> Option<String> {
    let mut text = String::new();
    while let Some(c) =
        chars.next_if(|c| !c.is_ascii_whitespace() && !matches!(c, ';' | '&' | '>' | '`'))
    {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => text.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        c @ ('"' | '\\' | '$' | '`') => text.push(c),
                        c => text.extend(['\\', c]),
                    },
                    '$' | '`' => return None,
                    c => text.push(c),
                }
            },
            '\\' => text.push(chars.next()?),
            // Other programs, variables and patterns.
            '|' | '<' | '$' | '(' | ')' | '*' | '?' => return None,
            c => text.push(c),
        }
    }
    Some(text)
}

/// Reads the rest of `` `kpsewhich A || B` ``.
fn found_names(chars: &mut Peekable<Chars<'_>>) -> Option<Vec<String>> {
    let inner: String = chars.by_ref().take_while(|c| *c != '`').collect();
    let mut names = Vec::new();
    for (index, part) in inner.split("||").enumerate() {
        let commands = parse(part)?;
        let [Simple { words, .. }] = commands.as_slice() else {
            return None;
        };
        let name = match (index, words.as_slice()) {
            (0, [Word::Text(program), Word::Text(name)]) if program == "kpsewhich" => name,
            (1.., [Word::Text(name)]) => name,
            _ => return None,
        };
        names.push(name.clone());
    }
    Some(names)
}
