//! Tables and small helpers for LaTeX text: escapes, symbols, counters, units, environments.

use crate::bibtex::decode_latex_escape;
use crate::macros::{ArgReader, control_word};

/// Decodes the accent, escaped character, or symbol that `src` starts with (`\'e`, `\%`, `\ss`),
/// returning its text and source length. `is_macro` tells which names the document redefines.
pub(crate) fn decode_escape(src: &str, is_macro: impl Fn(&str) -> bool) -> Option<(String, usize)> {
    let after = src.strip_prefix('\\')?;
    let word = control_word(after);
    if word.is_empty() {
        let first = after.chars().next()?;
        let text = match first {
            '{' | '}' | '$' | '%' | '&' | '#' | '_' => first.to_string(),
            ' ' | '\n' | '\t' | ';' | ':' | '>' => " ".to_owned(),
            ',' => "\u{2009}".to_owned(),
            '!' | '-' | '/' | '@' => String::new(),
            '\'' | '`' | '^' | '"' | '~' | '=' | '.' => {
                let (text, len) = decode_latex_escape(after)?;
                return Some((text, 1 + len));
            }
            _ => return None,
        };
        return Some((text, 1 + first.len_utf8()));
    }
    if is_macro(word) {
        return None;
    }
    let len = 1 + word.len();
    match word {
        "c" | "u" | "v" | "H" | "k" | "r" | "d" | "b" => {
            let (text, consumed) = decode_latex_escape(after)?;
            (!text.is_empty()).then_some((text, 1 + consumed))
        }
        "aa" | "AA" | "ae" | "AE" | "oe" | "OE" | "o" | "O" | "l" | "L" | "ss" | "i" | "j" => {
            let (text, _) = decode_latex_escape(after)?;
            Some((text, len + space_after_command(&src[len..])))
        }
        _ => {
            let symbol = text_symbol(word)?;
            Some((symbol.to_owned(), len + space_after_command(&src[len..])))
        }
    }
}

/// Whitespace that TeX skips after a control word: spaces and at most one line break.
pub(crate) fn space_after_command(src: &str) -> usize {
    let mut newlines = 0usize;
    src.char_indices()
        .find(|&(_, c)| {
            newlines += usize::from(c == '\n');
            !matches!(c, ' ' | '\t' | '\r' | '\n') || newlines > 1
        })
        .map_or(src.len(), |(i, _)| i)
}

/// Text drawn by a symbol command outside math.
fn text_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "ldots" | "dots" | "textellipsis" => "…",
        "textbackslash" => "\\",
        "textasciitilde" => "~",
        "textasciicircum" => "^",
        "textbar" => "|",
        "textless" => "<",
        "textgreater" => ">",
        "textunderscore" => "_",
        "textbullet" => "•",
        "textperiodcentered" => "·",
        "textendash" => "–",
        "textemdash" => "—",
        "textquoteleft" | "lq" => "‘",
        "textquoteright" | "rq" => "’",
        "textquotedblleft" => "“",
        "textquotedblright" => "”",
        "textquotedbl" => "\"",
        "guillemotleft" | "guillemetleft" => "«",
        "guillemotright" | "guillemetright" => "»",
        "textdegree" => "°",
        "textregistered" => "®",
        "texttrademark" => "™",
        "copyright" | "textcopyright" => "©",
        "pounds" | "textsterling" => "£",
        "texteuro" | "euro" => "€",
        "S" | "textsection" => "§",
        "P" | "textparagraph" => "¶",
        "dag" | "textdagger" => "†",
        "ddag" | "textdaggerdbl" => "‡",
        "slash" => "/",
        _ => return None,
    })
}

/// Dash or quote ligature that `rest` starts with, and its source length.
pub(crate) fn ligature(rest: &str) -> Option<(&'static str, usize)> {
    [
        ("---", "—"),
        ("--", "–"),
        ("``", "“"),
        ("''", "”"),
        ("`", "‘"),
        ("'", "’"),
    ]
    .into_iter()
    .find(|(source, _)| rest.starts_with(source))
    .map(|(source, drawn)| (drawn, source.len()))
}

/// Commands that place or space things in ways this backend leaves to its own layout.
pub(crate) fn is_ignored_command(name: &str) -> bool {
    matches!(
        name,
        "noindent"
            | "indent"
            | "protect"
            | "relax"
            | "xspace"
            | "newblock"
            | "ignorespaces"
            | "unskip"
            | "leavevmode"
            | "null"
            | "strut"
            | "smallskip"
            | "medskip"
            | "bigskip"
            | "smallbreak"
            | "medbreak"
            | "bigbreak"
            | "vfill"
            | "sloppy"
            | "fussy"
            | "raggedright"
            | "raggedbottom"
            | "flushbottom"
            | "itemsep"
            | "bgroup"
            | "egroup"
            | "qedhere"
            | "allowbreak"
            | "nobreak"
            | "linebreak"
            | "nolinebreak"
            | "nopagebreak"
            | "hfil"
            | "maketitle"
            | "hline"
            | "boldmath"
            | "unboldmath"
            | "selectfont"
            | "frenchspacing"
            | "nonfrenchspacing"
    )
}

/// Like [`is_ignored_command`], for commands with `args` braced arguments to drop as well.
pub(crate) fn ignored_command_args(name: &str) -> Option<usize> {
    Some(match name {
        "vspace" | "vskip" | "phantom" | "vphantom" | "pagestyle" | "thispagestyle"
        | "pagenumbering" | "hypersetup" | "enlargethispage" | "stepcounter" | "selectlanguage"
        | "inputencoding" | "usetikzlibrary" | "tikzset" | "pgfplotsset" | "sisetup"
        | "setlist" | "fontfamily" => 1,
        "setcounter" | "addtocounter" | "setlength" | "addtolength" | "fontsize"
        | "hyphenation" => 2,
        "addcontentsline" => 3,
        _ => return None,
    })
}

/// Preamble commands that can be skipped without changing what this backend draws.
pub(crate) fn is_harmless_preamble_command(name: &str) -> bool {
    is_ignored_command(name)
        || matches!(
            name,
            "pagestyle"
                | "thispagestyle"
                | "pagenumbering"
                | "hypersetup"
                | "usetikzlibrary"
                | "tikzset"
                | "tikzstyle"
                | "pgfplotsset"
                | "sisetup"
                | "lstset"
                | "lstdefinestyle"
                | "captionsetup"
                | "setlist"
                | "hyphenation"
                | "setcounter"
                | "addtolength"
                | "setlength"
                | "makeatletter"
                | "makeatother"
                | "pdfoutput"
                | "allowdisplaybreaks"
                | "PassOptionsToPackage"
                | "DeclareUnicodeCharacter"
                | "bibliographystyle"
                | "graphicspath"
                | "date"
                | "ExecuteOptions"
                | "ProcessOptions"
                | "NeedsTeXFormat"
        )
}

/// Commands whose effect is not implemented by the built-in backend and should emit a warning.
pub(crate) fn unsupported_layout_setting(name: &str) -> Option<&'static str> {
    Some(match name {
        "pagestyle" | "thispagestyle" => {
            "page styles are not supported; the built-in backend always uses its default page style"
        }
        "pagenumbering" => {
            "page numbering styles are not supported; the built-in backend always uses arabic page numbers"
        }
        "setcounter" | "addtocounter" | "stepcounter" => {
            "changing counters manually is ignored by the built-in backend"
        }
        _ => return None,
    })
}

/// Returns `true` if `name` is a counter formatting macro (`\thesection`, `\thechapter`, ...)
/// whose redefinition is ignored by the built-in backend.
pub(crate) fn unsupported_counter_command(name: &str) -> bool {
    matches!(
        name,
        "thepart"
            | "thechapter"
            | "thesection"
            | "thesubsection"
            | "thesubsubsection"
            | "theparagraph"
            | "thesubparagraph"
            | "theequation"
            | "thefigure"
            | "thetable"
            | "thepage"
            | "thefootnote"
    )
}

/// Name shown in place of a drawing or program listing that this backend cannot draw.
pub(crate) fn undrawable_environment(name: &str) -> Option<&'static str> {
    Some(match name.trim_end_matches('*') {
        "tikzpicture" | "tikzcd" | "circuitikz" | "forest" | "scope" => "TikZ picture",
        "axis" | "pgfpicture" | "pgfplots" => "PGF picture",
        "picture" | "pspicture" => "Picture",
        "asy" | "asydef" => "Asymptote picture",
        "feynman" | "fmffile" | "fmfgraph" => "Feynman diagram",
        "algorithm" | "algorithm2e" | "algorithmic" | "procedure" | "function" => "Algorithm",
        _ => return None,
    })
}

/// Formats `value` with the LaTeX counter command `style` (`arabic`, `alph`, `Roman`, ...).
pub(crate) fn format_counter(style: &str, value: u32) -> Option<String> {
    let letter = |base: u8| {
        u8::try_from(value.checked_sub(1)?)
            .ok()
            .filter(|&n| n < 26)
            .map(|n| char::from(base + n).to_string())
    };
    match style {
        "arabic" => Some(value.to_string()),
        "alph" => Some(letter(b'a').unwrap_or_else(|| value.to_string())),
        "Alph" => Some(letter(b'A').unwrap_or_else(|| value.to_string())),
        "roman" => Some(roman(value)),
        "Roman" => Some(roman(value).to_uppercase()),
        _ => None,
    }
}

fn roman(mut value: u32) -> String {
    if value == 0 || value >= 4000 {
        return value.to_string();
    }
    let mut out = String::new();
    for (n, digits) in [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ] {
        while value >= n {
            out.push_str(digits);
            value -= n;
        }
    }
    out
}

/// How `enumerate` numbers its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnumLabel {
    /// Label source with counter commands written as `\alph*`.
    pub(crate) template: String,
    /// Whether a reference repeats the whole label (enumitem) or only the counter.
    pub(crate) custom: bool,
    pub(crate) start: u32,
    pub(crate) resume: bool,
}

impl EnumLabel {
    /// Parses the options of `\begin{enumerate}[...]` for a list nested `level` deep (from 0).
    pub(crate) fn parse(options: Option<&str>, level: usize) -> Self {
        let default = match level {
            0 => "\\arabic*.",
            1 => "(\\alph*)",
            2 => "\\roman*.",
            _ => "\\Alph*.",
        };
        let mut out = Self {
            template: default.to_owned(),
            custom: false,
            start: 1,
            resume: false,
        };
        for option in options.map(split_options).unwrap_or_default() {
            match option.split_once('=') {
                Some((key, value)) => {
                    let value = strip_braces(value.trim());
                    match key.trim() {
                        "label" => {
                            out.template = value.to_owned();
                            out.custom = true;
                        }
                        "start" => out.start = value.trim().parse().unwrap_or(1),
                        _ => {}
                    }
                }
                None if option.trim() == "resume" => out.resume = true,
                // Short form of the `enumerate` package, such as `[(a)]` or `[i.]`.
                None => {
                    if let Some(template) = short_label(option.trim()) {
                        out.template = template;
                        out.custom = true;
                    }
                }
            }
        }
        out
    }

    /// Label source of item number `value`.
    pub(crate) fn label(&self, value: u32) -> String {
        replace_counters(&self.template, value)
    }

    /// What a `\ref` to item number `value` shows.
    pub(crate) fn reference(&self, value: u32) -> String {
        if self.custom {
            return self.label(value);
        }
        self.label(value).trim_matches(['(', ')', '.']).to_owned()
    }
}

fn short_label(option: &str) -> Option<String> {
    let is_core = |c: char| !matches!(c, '(' | ')' | '[' | ']' | '.' | ':' | ' ' | '-');
    let start = option.find(is_core)?;
    let core = &option[start..];
    let len = core.find(|c| !is_core(c)).unwrap_or(core.len());
    let style = match &core[..len] {
        "1" => "arabic",
        "a" => "alph",
        "A" => "Alph",
        "i" => "roman",
        "I" => "Roman",
        _ => return None,
    };
    Some(format!("{}\\{style}*{}", &option[..start], &core[len..]))
}

fn replace_counters(template: &str, value: u32) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find('\\') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let name = control_word(after);
        let tail = &after[name.len()..];
        match format_counter(name, value) {
            Some(text) if tail.starts_with('*') => {
                out.push_str(&text);
                rest = &tail[1..];
            }
            // `\arabic{enumi}` as used by `\renewcommand{\labelenumi}`.
            Some(text) if tail.starts_with("{enum") => {
                out.push_str(&text);
                rest = tail.split_once('}').map_or("", |(_, r)| r);
            }
            _ => {
                let len = name
                    .len()
                    .max(after.chars().next().map_or(0, char::len_utf8));
                out.push('\\');
                out.push_str(&after[..len]);
                rest = &after[len..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Splits `key=value` options at top-level commas.
pub(crate) fn split_options(options: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, b) in options.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&options[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&options[start..]);
    parts.retain(|p| !p.trim().is_empty());
    parts
}

pub(crate) fn strip_braces(value: &str) -> &str {
    match crate::macros::group_len(value) {
        Some(len) if len == value.len() => &value[1..len - 1],
        _ => value,
    }
}

/// One `\item` or `\bibitem` of a list body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListItemSource<'a> {
    /// Offset of the command in the body.
    pub(crate) start: usize,
    pub(crate) label: Option<&'a str>,
    /// Everything after the command and its label, up to the next item.
    pub(crate) text: &'a str,
    pub(crate) text_start: usize,
}

/// Splits a list body at each `command` that belongs to this list rather than to a nested one.
pub(crate) fn split_items<'a>(body: &'a str, command: &str) -> Vec<ListItemSource<'a>> {
    let mut starts = Vec::new();
    let mut braces = 0usize;
    let mut environments = 0usize;
    let mut pos = 0usize;
    while let Some(rest) = body.get(pos..).filter(|r| !r.is_empty()) {
        let step = rest.find(['\\', '{', '}', '%']).unwrap_or(rest.len());
        if step > 0 {
            pos += step;
            continue;
        }
        match rest.as_bytes()[0] {
            b'{' => {
                braces += 1;
                pos += 1;
            }
            b'}' => {
                braces = braces.saturating_sub(1);
                pos += 1;
            }
            b'%' => pos += rest.find('\n').map_or(rest.len(), |n| n + 1),
            _ => {
                let word = control_word(&rest[1..]);
                let len = if word.is_empty() {
                    1 + rest[1..].chars().next().map_or(0, char::len_utf8)
                } else {
                    1 + word.len()
                };
                match word {
                    "begin" => environments += 1,
                    "end" => environments = environments.saturating_sub(1),
                    "verb" => {
                        pos += verb_argument(&rest[len..]).map_or(len, |(_, used)| len + used);
                        continue;
                    }
                    _ if word == command && braces == 0 && environments == 0 => {
                        starts.push((pos, pos + len));
                    }
                    _ => {}
                }
                pos += len;
            }
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &(start, after))| {
            let end = starts.get(i + 1).map_or(body.len(), |next| next.0);
            let mut args = ArgReader::new(&body[after..end]);
            let label = args.optional();
            let text_start = after + args.pos;
            ListItemSource {
                start,
                label,
                text: &body[text_start..end],
                text_start,
            }
        })
        .collect()
}

/// Text between the delimiters after `\verb`, and the length of both delimiters and text.
pub(crate) fn verb_argument(src: &str) -> Option<(&str, usize)> {
    let star = usize::from(src.starts_with('*'));
    let rest = &src[star..];
    let delimiter = rest.chars().next()?;
    if delimiter.is_whitespace() || delimiter.is_ascii_alphabetic() {
        return None;
    }
    let inner = &rest[delimiter.len_utf8()..];
    let len = inner.find(delimiter)?;
    if inner[..len].contains('\n') {
        return None;
    }
    Some((&inner[..len], star + 2 * delimiter.len_utf8() + len))
}

/// Math source for a siunitx number such as `1.5e3`.
pub(crate) fn number_to_math(raw: &str) -> String {
    let raw = raw.trim();
    match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => {
            let power = format!("10^{{{}}}", exponent.trim_start_matches('+'));
            match mantissa.trim() {
                "" => power,
                m => format!("{} \\times {power}", m.replace("+-", " \\pm ")),
            }
        }
        None => raw.replace("+-", " \\pm "),
    }
}

/// Math source for a siunitx unit such as `\kilo\meter\per\second`, and any unit commands that
/// are not known.
pub(crate) fn unit_to_math(raw: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut unknown = Vec::new();
    let mut prefix = String::new();
    let mut per = false;
    let mut power_before = None;
    let mut rest = raw.trim();

    let push_unit = |out: &mut String, text: &str, power: i32| {
        if !out.is_empty() {
            out.push_str("\\,");
        }
        out.push_str(&format!("\\mathrm{{{text}}}"));
        if power != 1 {
            out.push_str(&format!("^{{{power}}}"));
        }
    };

    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('\\') else {
            // Literal units, such as `m/s^2` or `kg.m`.
            let len = rest.find('\\').unwrap_or(rest.len());
            for part in rest[..len]
                .split(['.', '~'])
                .filter(|p| !p.trim().is_empty())
            {
                let (unit, power) = part.trim().split_once('^').unwrap_or((part.trim(), ""));
                push_unit(&mut out, unit, 1);
                if !power.is_empty() {
                    out.push_str(&format!("^{{{}}}", strip_braces(power)));
                }
            }
            rest = &rest[len..];
            continue;
        };
        let name = control_word(after);
        if name.is_empty() {
            rest = &after[after.chars().next().map_or(0, char::len_utf8)..];
            continue;
        }
        rest = after[name.len()..].trim_start();
        match name {
            "per" => per = true,
            "square" => power_before = Some(2),
            "cubic" => power_before = Some(3),
            _ => {
                if let Some(p) = unit_prefix(name) {
                    prefix.push_str(p);
                    continue;
                }
                let symbol = unit_symbol(name).unwrap_or_else(|| {
                    unknown.push(name.to_owned());
                    name
                });
                let mut power = power_before.take().unwrap_or(1);
                for (suffix, n) in [("\\squared", 2), ("\\cubed", 3)] {
                    if let Some(tail) = rest.strip_prefix(suffix) {
                        power = n;
                        rest = tail.trim_start();
                    }
                }
                if std::mem::take(&mut per) {
                    power = -power;
                }
                push_unit(&mut out, &format!("{prefix}{symbol}"), power);
                prefix.clear();
            }
        }
    }
    (out, unknown)
}

fn unit_prefix(name: &str) -> Option<&'static str> {
    Some(match name {
        "femto" => "f",
        "pico" => "p",
        "nano" => "n",
        "micro" => "\\mu ",
        "milli" => "m",
        "centi" => "c",
        "deci" => "d",
        "deca" => "da",
        "hecto" => "h",
        "kilo" => "k",
        "mega" => "M",
        "giga" => "G",
        "tera" => "T",
        "peta" => "P",
        _ => return None,
    })
}

fn unit_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "meter" | "metre" | "m" => "m",
        "gram" | "g" => "g",
        "kilogram" | "kg" => "kg",
        "second" | "s" => "s",
        "ampere" | "A" => "A",
        "kelvin" | "K" => "K",
        "mole" | "mol" => "mol",
        "candela" => "cd",
        "hertz" | "Hz" => "Hz",
        "newton" | "N" => "N",
        "pascal" | "Pa" => "Pa",
        "joule" | "J" => "J",
        "watt" | "W" => "W",
        "coulomb" => "C",
        "volt" | "V" => "V",
        "farad" => "F",
        "ohm" => "\\Omega ",
        "siemens" => "S",
        "weber" => "Wb",
        "tesla" => "T",
        "henry" => "H",
        "lumen" => "lm",
        "lux" => "lx",
        "becquerel" => "Bq",
        "gray" => "Gy",
        "sievert" => "Sv",
        "radian" => "rad",
        "steradian" => "sr",
        "celsius" | "degreeCelsius" => "°C",
        "degree" => "°",
        "percent" => "\\%",
        "liter" | "litre" | "l" => "L",
        "minute" => "min",
        "hour" => "h",
        "day" => "d",
        "hectare" => "ha",
        "tonne" => "t",
        "electronvolt" | "eV" => "eV",
        "bit" => "bit",
        "byte" => "B",
        "decibel" | "dB" => "dB",
        "bar" => "bar",
        "km" => "km",
        "cm" => "cm",
        "mm" => "mm",
        "um" => "\\mu m",
        "nm" => "nm",
        "ms" => "ms",
        "MHz" => "MHz",
        "GHz" => "GHz",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_accents_escapes_and_symbols() {
        for (src, expected, len) in [
            (r"\'e, ", "é", 3),
            (r#"\"{\i}ve"#, "ï", 6),
            (r"\H{o}s", "ő", 5),
            (r"\c c", "ç", 4),
            (r"\d{h}", "h\u{323}", 5),
            (r"\ss s", "ß", 4),
            (r"\ldots x", "…", 7),
            (r"\% x", "%", 2),
            (r"\,x", "\u{2009}", 2),
        ] {
            assert_eq!(
                decode_escape(src, |_| false),
                Some((expected.to_owned(), len)),
                "{src}"
            );
        }
        assert_eq!(decode_escape(r"\textbf{x}", |_| false), None);
        assert_eq!(decode_escape(r"\v{x}", |name| name == "v"), None);
    }

    #[test]
    fn enumerate_labels_follow_level_and_options() {
        for (options, level, label, reference) in [
            (None, 0, "2.", "2"),
            (None, 1, "(b)", "b"),
            (None, 2, "ii.", "ii"),
            (Some(r"label=(\alph*)"), 0, "(b)", "(b)"),
            (
                Some(r"label=\textbf{\Roman*},leftmargin=*"),
                0,
                r"\textbf{II}",
                r"\textbf{II}",
            ),
            (Some("(i)"), 0, "(ii)", "(ii)"),
            (Some("noitemsep"), 0, "2.", "2"),
        ] {
            let parsed = EnumLabel::parse(options, level);
            assert_eq!(parsed.label(2), label, "{options:?}");
            assert_eq!(parsed.reference(2), reference, "{options:?}");
        }
        assert_eq!(EnumLabel::parse(Some("start=4"), 0).start, 4);
        assert_eq!(format_counter("roman", 1994).as_deref(), Some("mcmxciv"));
    }

    #[test]
    fn items_of_nested_lists_stay_nested() {
        let body = r"\itemsep0pt \item One {\item no} % \item no
\item[x] Two \begin{itemize}\item in\end{itemize} \verb|\item| \item";
        let items = split_items(body, "item");
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].label, Some("x"));
        assert!(items[1].text.contains(r"\item in"));
        assert_eq!(items[2].text, "");
    }

    #[test]
    fn units_become_math() {
        assert_eq!(unit_to_math(r"\meter").0, r"\mathrm{m}");
        assert_eq!(
            unit_to_math(r"\kilo\meter\per\second\squared").0,
            r"\mathrm{km}\,\mathrm{s}^{-2}"
        );
        assert_eq!(unit_to_math(r"\foo").1, ["foo"]);
        assert_eq!(number_to_math("1.5e3"), r"1.5 \times 10^{3}");
    }
}
