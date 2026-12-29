//! Stand-ins for the output of Pygments, in the same form but without colours.

/// Commands for special characters, by the last two letters of their names.
const SPECIAL: [(char, &str); 14] = [
    ('\\', "bs"),
    ('_', "us"),
    ('{', "ob"),
    ('}', "cb"),
    ('^', "ca"),
    ('&', "am"),
    ('<', "lt"),
    ('>', "gt"),
    ('#', "sh"),
    ('%', "pc"),
    ('$', "dl"),
    ('-', "hy"),
    ('\'', "sq"),
    ('"', "dq"),
];

/// What the options of a call say about its code.
#[derive(Debug, Default)]
pub(crate) struct Options {
    /// Start of the names of all commands.
    pub(crate) prefix: String,
    pub(crate) verbatim: String,
    pub(crate) keeps_blank_lines: bool,
    pub(crate) strips_all: bool,
    pub(crate) has_math: bool,
    /// Characters around code of LaTeX.
    pub(crate) escape: Option<(char, char)>,
    /// Characters that every line loses at its start.
    pub(crate) gobble: usize,
}

/// Definitions of a style in which all code looks the same.
pub(crate) fn style(prefix: &str) -> String {
    let mut text = format!(
        "\\makeatletter\n\\def\\{prefix}@tok#1{{}}\n\\def\\{prefix}#1#2{{#2}}\n\
         \\def\\{prefix}Zti{{\\char`\\~}}\n\\def\\{prefix}Zat{{@}}\n\
         \\def\\{prefix}Zlb{{[}}\n\\def\\{prefix}Zrb{{]}}\n"
    );
    for (character, name) in SPECIAL {
        text.push_str(&format!("\\def\\{prefix}Z{name}{{\\char`\\{character}}}\n"));
    }
    text.push_str("\\makeatother\n");
    text
}

/// The environment with the code of a listing.
pub(crate) fn listing(code: &[u8], options: &Options) -> Vec<u8> {
    // Bytes in other encodings go through as they are.
    let Ok(code) = std::str::from_utf8(code) else {
        let characters: String = code.iter().copied().map(char::from).collect();
        let text = listing_of(&characters, options);
        return text
            .chars()
            .map(|c| u8::try_from(c).unwrap_or(b'?'))
            .collect();
    };
    listing_of(code, options).into_bytes()
}

fn listing_of(code: &str, options: &Options) -> String {
    let code = code.trim_start_matches('\u{feff}');
    let mut code = code.replace("\r\n", "\n").replace('\r', "\n");
    if options.strips_all {
        code = code.trim().to_owned();
    } else if !options.keeps_blank_lines {
        code = code.trim_matches('\n').to_owned();
    }
    if !code.ends_with('\n') {
        code.push('\n');
    }
    let mut text = String::from("\\begin{Verbatim}[commandchars=\\\\\\{\\}");
    if options.has_math || options.escape.is_some() {
        text.push_str(",codes={\\catcode`\\$=3\\catcode`\\^=7\\catcode`\\_=8\\relax}");
    }
    if !options.verbatim.is_empty() {
        text.push(',');
        text.push_str(&options.verbatim);
    }
    text.push_str("]\n");
    for line in code.split_inclusive('\n') {
        let start = line
            .char_indices()
            .nth(options.gobble)
            .map_or(line.len(), |(start, _)| start);
        let rest = &line[start..];
        let rest = if rest.is_empty() { "\n" } else { rest };
        escape_line(rest, options, &mut text);
    }
    text.push_str("\\end{Verbatim}\n");
    text
}

fn escape_line(line: &str, options: &Options, text: &mut String) {
    let mut rest = line;
    let mut can_escape = true;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if let Some((open, close)) = options.escape
            && c == open
            && can_escape
        {
            if let Some((code, behind)) = rest.split_once(close) {
                text.push_str(code);
                rest = behind;
                continue;
            }
            // There is none for later ones either.
            can_escape = false;
        }
        let special = SPECIAL.iter().find(|(character, _)| *character == c);
        match special {
            Some((_, name)) => {
                text.push_str(&format!("\\{}Z{name}{{}}", options.prefix));
            }
            None if c == '~' => text.push_str(&format!("\\{}Zti{{}}", options.prefix)),
            None => text.push(c),
        }
    }
}
