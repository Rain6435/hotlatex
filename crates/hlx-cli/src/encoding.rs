//! Reads source files that are not UTF-8, as many older papers are.

use std::borrow::Cow;

use encoding_rs::{Encoding, WINDOWS_1252};
use hlx_backend::{Diagnostic, DiagnosticCode, Severity};
use hlx_span::{SourceLocation, SpanId};
use hlx_vfs::FileId;

use crate::diagnostics::NAME_THE_ENCODING;
use crate::project::strip_comment;

/// Text of a source file.
#[derive(Debug)]
pub(crate) struct Decoded {
    pub(crate) text: String,
    /// How the text was found, unless the file is UTF-8.
    pub(crate) reading: Option<Reading>,
}

/// How a file was read that is not UTF-8.
#[derive(Debug)]
pub(crate) struct Reading {
    encoding: &'static Encoding,
    /// The encoding that the document names, in the words of `inputenc`.
    declared: Option<String>,
    /// Place of the first character that shows that the file is not UTF-8.
    line: u32,
    column: u32,
    offset: usize,
}

impl Reading {
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.encoding == other.encoding && self.declared == other.declared
    }

    /// Whether the document itself says that this is its encoding.
    fn is_declared(&self) -> bool {
        self.declared.as_deref().and_then(known).is_some()
    }

    /// Tells the user what was done with the file.
    pub(crate) fn note(&self, file_id: FileId, name: &str) -> Diagnostic {
        let encoding = self.encoding.name();
        let read = format!("`{name}` is not UTF-8 and was read as {encoding}");
        let (severity, message, suggestion) = match &self.declared {
            Some(declared) if self.is_declared() => (
                Severity::Info,
                format!("{read}, because the document sets inputenc to `{declared}`"),
                None,
            ),
            Some(declared) => (
                Severity::Warning,
                format!("{read}. This is a guess, since inputenc is set to `{declared}`"),
                Some(NAME_THE_ENCODING.to_owned()),
            ),
            None => (
                Severity::Warning,
                format!("{read}. This is a guess, since nothing names its encoding"),
                Some(NAME_THE_ENCODING.to_owned()),
            ),
        };
        let location = SourceLocation {
            file_id,
            line: self.line,
            col_utf8: self.column,
            col_utf16: self.column,
            byte_offset: self.offset,
        };
        Diagnostic::new(
            severity,
            DiagnosticCode::InvalidUtf8,
            SpanId::DETACHED,
            Some(location),
            message,
            suggestion,
        )
    }
}

/// Reads `bytes` as UTF-8 if they are, else in the encoding that the file itself names, or else
/// that of the place where it is included. The last resort is Windows-1252: it contains Latin-1,
/// and is by far the most common one.
pub(crate) fn decode(bytes: &[u8], outer: Option<&str>) -> Decoded {
    let error = match std::str::from_utf8(bytes) {
        Ok(text) => {
            return Decoded {
                text: text.to_owned(),
                reading: None,
            };
        }
        Err(error) => error,
    };
    let own = declared(&String::from_utf8_lossy(bytes)).into_iter().next();
    let declared = own.or_else(|| outer.map(str::to_owned));
    let encoding = declared.as_deref().and_then(known).unwrap_or(WINDOWS_1252);
    let read = |bytes| encoding.decode_without_bom_handling(bytes).0;

    let before = read(bytes.get(..error.valid_up_to()).unwrap_or_default());
    let line = before.matches('\n').count();
    let column = before.len() - before.rfind('\n').map_or(0, |end| end + 1);
    Decoded {
        text: read(bytes).into_owned(),
        reading: Some(Reading {
            encoding,
            declared,
            line: u32::try_from(line).unwrap_or(u32::MAX),
            column: u32::try_from(column).unwrap_or(u32::MAX),
            offset: before.len(),
        }),
    }
}

/// Encodings that `inputenc` knows, except those of DOS and NeXT and of course UTF-8.
fn known(name: &str) -> Option<&'static Encoding> {
    let label = match name {
        // Latin-1 with characters in a range that Latin-1 has no use for.
        "latin1" | "cp1252" | "ansinew" => "windows-1252",
        "latin2" => "iso-8859-2",
        "latin3" => "iso-8859-3",
        "latin4" => "iso-8859-4",
        "latin5" => "windows-1254",
        "latin9" => "iso-8859-15",
        "latin10" => "iso-8859-16",
        "applemac" => "macintosh",
        "cp1250" => "windows-1250",
        "cp1251" => "windows-1251",
        "cp1257" => "windows-1257",
        "cp866" => "ibm866",
        "koi8-r" => "koi8-r",
        "koi8-u" => "koi8-u",
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

/// Lists the encodings that `source` sets with `inputenc`, in order.
pub(crate) fn declared(source: &str) -> Vec<String> {
    if !source.contains("inputenc") && !source.contains("\\inputencoding") {
        return Vec::new();
    }
    let code: Vec<&str> = source.lines().map(strip_comment).collect();
    let code = code.join("\n");
    let mut found = Vec::new();
    let mut class_options = "";
    let mut rest = code.as_str();
    while let Some((_, after)) = rest.split_once('\\') {
        let end = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        // An escaped character, such as a backslash.
        let next = after.chars().next().map_or(0, char::len_utf8);
        let (command, arguments) = after.split_at(end);
        rest = after.get(end.max(next)..).unwrap_or_default();
        let options = bracketed(arguments, '[', ']');
        let (options, arguments) = options.unwrap_or(("", arguments));
        let argument = bracketed(arguments, '{', '}').map_or("", |(argument, _)| argument);
        match command {
            "documentclass" => class_options = options,
            "inputencoding" => found.push(argument.trim().to_owned()),
            "usepackage" | "RequirePackage"
                if argument.split(',').any(|name| name.trim() == "inputenc") =>
            {
                let last = |options: &str| {
                    let mut options = options.split(',').map(str::trim);
                    options.rfind(|name| !name.is_empty()).map(str::to_owned)
                };
                let global = || {
                    let options = class_options.split(',').map(str::trim);
                    let mut encodings = options.filter(|name| known(name).is_some());
                    encodings.next_back().map(str::to_owned)
                };
                found.extend(last(options).or_else(global));
            }
            _ => {}
        }
    }
    found
}

/// Makes `inputenc` expect UTF-8, since the text is no longer in the encoding that it names.
///
/// Only finds a declaration that is on one line. The number of lines stays the same.
pub(crate) fn declare_utf8(source: &str) -> Cow<'_, str> {
    if declared(source).is_empty() {
        return Cow::Borrowed(source);
    }
    let mut result = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let mut rest = strip_comment(line);
        let comment = &line[rest.len()..];
        while let Some(start) = rest.find('\\') {
            let (before, command) = rest.split_at(start);
            result.push_str(before);
            let packages = || {
                let arguments = command
                    .strip_prefix("\\usepackage")
                    .or_else(|| command.strip_prefix("\\RequirePackage"))?;
                let (_, arguments) = bracketed(arguments, '[', ']')?;
                let (packages, _) = bracketed(arguments, '{', '}')?;
                let has_inputenc = packages.split(',').any(|name| name.trim() == "inputenc");
                has_inputenc.then_some(('[', ']'))
            };
            let switch = || command.starts_with("\\inputencoding").then_some(('{', '}'));
            let declaration = packages().or_else(switch).and_then(|(open, close)| {
                let (command, rest) = command.split_once(open)?;
                let (_, rest) = rest.split_once(close)?;
                Some((format!("{command}{open}utf8{close}"), rest))
            });
            if let Some((declaration, after)) = declaration {
                result.push_str(&declaration);
                rest = after;
            } else {
                result.push('\\');
                rest = &command[1..];
            }
        }
        result.push_str(rest);
        result.push_str(comment);
    }
    Cow::Owned(result)
}

/// Splits off an argument at the start of `source`.
fn bracketed(source: &str, open: char, close: char) -> Option<(&str, &str)> {
    source.trim_start().strip_prefix(open)?.split_once(close)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_found_as_latex_does() {
        let cases: [(&str, &[&str]); 8] = [
            ("\\usepackage[latin1]{inputenc}", &["latin1"]),
            ("\\usepackage[utf8, latin9]{fontenc,inputenc}", &["latin9"]),
            ("\\usepackage\n  [latin2]% why\n  {inputenc}", &["latin2"]),
            ("%\\usepackage[latin1]{inputenc}", &[]),
            ("\\usepackage[T1]{fontenc}", &[]),
            (
                "\\documentclass[a4paper,latin1,12pt]{article}\\usepackage{inputenc}",
                &["latin1"],
            ),
            (
                "\\RequirePackage[cp1252]{inputenc}\\\\\\inputencoding{latin9}",
                &["cp1252", "latin9"],
            ),
            ("inputenc \\", &[]),
        ];
        for (source, expected) in cases {
            assert_eq!(declared(source), expected, "{source}");
        }
    }

    #[test]
    fn utf8_takes_the_place_of_other_declarations() {
        for (source, expected) in [
            ("\\usepackage[T1]{fontenc}", "\\usepackage[T1]{fontenc}"),
            (
                "a\\\\é\n\\usepackage [latin1]{inputenc}% [x]\n\\inputencoding{latin9}\\input{b}",
                "a\\\\é\n\\usepackage [utf8]{inputenc}% [x]\n\\inputencoding{utf8}\\input{b}",
            ),
            (
                "%\\usepackage[latin1]{inputenc}\n\\usepackage[cp850]{inputenc}\\inputencoding",
                "%\\usepackage[latin1]{inputenc}\n\\usepackage[utf8]{inputenc}\\inputencoding",
            ),
        ] {
            assert_eq!(declare_utf8(source), expected);
        }
    }

    #[test]
    fn the_declared_encoding_decides() {
        let read = |bytes: &[u8], outer| {
            let decoded = decode(bytes, outer);
            let note = decoded.reading.map(|reading| {
                let note = reading.note(FileId::from_raw(1), "a.tex");
                (note.severity, note.message)
            });
            (decoded.text, note)
        };
        // Already UTF-8, whatever the document says.
        assert_eq!(read("é".as_bytes(), Some("latin1")), ("é".to_owned(), None));
        for (outer, text, encoding) in [
            ("latin1", "é¤", "windows-1252"),
            ("latin9", "é€", "ISO-8859-15"),
            ("applemac", "È§", "macintosh"),
        ] {
            let (found, note) = read(b"\xe9\xa4", Some(outer));
            let (severity, message) = note.unwrap();
            assert_eq!((found.as_str(), severity), (text, Severity::Info));
            assert!(message.contains(encoding), "{message}");
        }
        // The declaration in the file itself comes first.
        let own = b"\\inputencoding{latin9}\xa4";
        assert!(read(own, Some("latin1")).0.ends_with('€'));
        for outer in [None, Some("utf8"), Some("cp850")] {
            let (found, note) = read(b"\x93\xe9\x94", outer);
            let (severity, message) = note.unwrap();
            assert_eq!((found.as_str(), severity), ("“é”", Severity::Warning));
            assert!(message.contains("guess"), "{message}");
        }
    }

    #[test]
    fn the_note_points_at_the_first_such_character() {
        let decoded = decode(b"a\nb\xe9 c\xe9", None);
        let note = decoded.reading.unwrap().note(FileId::from_raw(1), "a.tex");
        let location = note.location.unwrap();
        assert_eq!(
            (location.line, location.col_utf8, location.byte_offset),
            (1, 1, 3)
        );
    }
}
