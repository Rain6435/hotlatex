//! Shared deterministic collation, location parsing, and brace-balanced LaTeX helpers.

use std::cmp::Ordering;

/// Supported collation rule sets for sorting indexes and glossaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollationLocale {
    /// General/English ASCII folding (`é` -> `e`, `ü` -> `u`, `ß` -> `ss`).
    #[default]
    General,
    /// German DIN-5007-1 (dictionary order: `ä` -> `a`, `ö` -> `o`, `ü` -> `u`, `ß` -> `ss`).
    German,
    /// German DIN-5007-2 (phonebook order: `ä` -> `ae`, `ö` -> `oe`, `ü` -> `ue`, `ß` -> `ss`).
    GermanPhonebook,
    /// French base-letter primary sort with accented secondary order.
    French,
    /// Spanish order (`ñ` sorts after `n` and before `o`).
    Spanish,
    /// Swedish/Nordic order (`å`, `ä`, `ö` sort after `z`).
    Swedish,
}

impl CollationLocale {
    /// Infers a collation locale from a language name, BCP 47 tag, or xindy `require` path.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.contains("duden") || lower.contains("phonebook") || lower.contains("din5007-2") {
            Self::GermanPhonebook
        } else if lower.starts_with("de") || lower.contains("german") {
            Self::German
        } else if lower.starts_with("fr") || lower.contains("french") {
            Self::French
        } else if lower.starts_with("es") || lower.contains("spanish") {
            Self::Spanish
        } else if lower.starts_with("sv") || lower.contains("swedish") || lower.contains("nordic") {
            Self::Swedish
        } else {
            Self::General
        }
    }
}

/// Strips simple LaTeX control words and braces for sort-key comparison while keeping text.
pub(crate) fn strip_tex_for_sort(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' | '}' | '$' => {}
            '\\' => {
                // Consume control word or escaped char.
                if let Some(&next) = chars.peek() {
                    if next.is_ascii_alphabetic() {
                        let mut cmd = String::new();
                        while let Some(&c) = chars.peek() {
                            if c.is_ascii_alphabetic() {
                                cmd.push(c);
                                chars.next();
                            } else {
                                break;
                            }
                        }
                        // Unwrap common accent commands like `\'{e}` -> `e`, `\"u` -> `u`.
                        let _ = cmd;
                    } else {
                        // Accent shortcut like `\'`, `\"`, `` \` ``, `\^`, `\~`.
                        chars.next();
                        if let Some(&c) = chars.peek()
                            && c.is_ascii_alphabetic()
                        {
                            out.push(c);
                            chars.next();
                        }
                    }
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Produces a primary sort key according to `locale`.
///
/// The key maps locale-special letters to deterministic sortable sequences so that
/// comparisons are stable across platforms without OS collation tables.
pub(crate) fn fold_for_sort(input: &str, locale: CollationLocale) -> String {
    let cleaned = strip_tex_for_sort(input);
    let mut out = String::with_capacity(cleaned.len() * 2);
    for ch in cleaned.chars() {
        for lower in ch.to_lowercase() {
            match (locale, lower) {
                (CollationLocale::GermanPhonebook, 'ä') => out.push_str("ae"),
                (CollationLocale::GermanPhonebook, 'ö') => out.push_str("oe"),
                (CollationLocale::GermanPhonebook, 'ü') => out.push_str("ue"),
                (CollationLocale::Spanish, 'ñ') => out.push_str("n\u{00ff}"),
                (CollationLocale::Swedish, 'å') => out.push_str("{1"),
                (CollationLocale::Swedish, 'ä') => out.push_str("{2"),
                (CollationLocale::Swedish, 'ö') => out.push_str("{3"),
                (_, c) => push_folded_char(c, &mut out),
            }
        }
    }
    out.trim().to_owned()
}

fn push_folded_char(ch: char, out: &mut String) {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
        'æ' => out.push_str("ae"),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
        'ď' | 'đ' => out.push('d'),
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
        'ĥ' | 'ħ' => out.push('h'),
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
        'ĵ' => out.push('j'),
        'ķ' => out.push('k'),
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => out.push('l'),
        'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
        'œ' => out.push_str("oe"),
        'ŕ' | 'ŗ' | 'ř' => out.push('r'),
        'ś' | 'ŝ' | 'ş' | 'š' => out.push('s'),
        'ß' => out.push_str("ss"),
        'ţ' | 'ť' | 'ŧ' => out.push('t'),
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
        'ŵ' => out.push('w'),
        'ý' | 'ÿ' | 'ŷ' => out.push('y'),
        'ź' | 'ż' | 'ž' => out.push('z'),
        other => out.push(other),
    }
}

/// Deterministic comparison using `locale` with case-insensitive secondary and exact tertiary tie-breakers.
pub(crate) fn compare_locale(a: &str, b: &str, locale: CollationLocale) -> Ordering {
    let fa = fold_for_sort(a, locale);
    let fb = fold_for_sort(b, locale);
    fa.cmp(&fb)
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

/// Computes the default uppercase letter group heading for a sort key.
pub(crate) fn letter_group_heading(sort_key: &str, locale: CollationLocale) -> String {
    let cleaned = strip_tex_for_sort(sort_key);
    let orig_first = cleaned
        .trim()
        .chars()
        .next()
        .and_then(|c| c.to_lowercase().next());
    if let Some(c) = orig_first {
        match (locale, c) {
            (CollationLocale::Swedish, 'å') => return "Å".to_owned(),
            (CollationLocale::Swedish, 'ä') => return "Ä".to_owned(),
            (CollationLocale::Swedish, 'ö') => return "Ö".to_owned(),
            (CollationLocale::Spanish, 'ñ') => return "Ñ".to_owned(),
            _ => {}
        }
    }
    let folded = fold_for_sort(sort_key, locale);
    let Some(first) = folded.chars().next() else {
        return "Symbols".to_owned();
    };
    if first.is_ascii_alphabetic() {
        first.to_ascii_uppercase().to_string()
    } else if first.is_ascii_digit() {
        "Numbers".to_owned()
    } else {
        "Symbols".to_owned()
    }
}

/// Parsed page/location number kind for ordering and range collapsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocationKind {
    RomanLower(u32),
    Arabic(u32),
    Alpha(String),
    RomanUpper(u32),
    Other(String),
}

impl LocationKind {
    pub(crate) fn parse(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() {
            return Self::Other(String::new());
        }
        if let Ok(n) = s.parse::<u32>() {
            return Self::Arabic(n);
        }
        if s.chars()
            .all(|c| matches!(c, 'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'))
            && let Some(n) = parse_roman(&s.to_ascii_uppercase())
        {
            return Self::RomanLower(n);
        }
        if s.len() == 1 && s.chars().all(|c| c.is_ascii_alphabetic()) {
            return Self::Alpha(s.to_owned());
        }
        if s.chars()
            .all(|c| matches!(c, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M'))
            && let Some(n) = parse_roman(s)
        {
            return Self::RomanUpper(n);
        }
        Self::Other(s.to_owned())
    }

    fn order_rank(&self) -> u8 {
        match self {
            Self::RomanLower(_) => 0,
            Self::Arabic(_) => 1,
            Self::Alpha(_) => 2,
            Self::RomanUpper(_) => 3,
            Self::Other(_) => 4,
        }
    }

    /// Returns `Some(next)` if `self` and `other` are consecutive numbers of the same kind.
    pub(crate) fn is_consecutive_before(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Arabic(a), Self::Arabic(b))
            | (Self::RomanLower(a), Self::RomanLower(b))
            | (Self::RomanUpper(a), Self::RomanUpper(b)) => a.checked_add(1) == Some(*b),
            _ => false,
        }
    }
}

impl Ord for LocationKind {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order_rank()
            .cmp(&other.order_rank())
            .then_with(|| match (self, other) {
                (Self::RomanLower(a), Self::RomanLower(b))
                | (Self::Arabic(a), Self::Arabic(b))
                | (Self::RomanUpper(a), Self::RomanUpper(b)) => a.cmp(b),
                (Self::Alpha(a), Self::Alpha(b)) | (Self::Other(a), Self::Other(b)) => a.cmp(b),
                _ => Ordering::Equal,
            })
    }
}

impl PartialOrd for LocationKind {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_roman(s: &str) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut total: u32 = 0;
    let mut prev: u32 = 0;
    for ch in s.chars().rev() {
        let val = match ch {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            'L' => 50,
            'C' => 100,
            'D' => 500,
            'M' => 1000,
            _ => return None,
        };
        if val < prev {
            total = total.checked_sub(val)?;
        } else {
            total = total.checked_add(val)?;
            prev = val;
        }
    }
    Some(total)
}

/// Extracts a brace-balanced `{...}` group starting at the beginning of `s` (after optional leading whitespace).
/// Returns `(inside_content, rest_after_closing_brace)`.
pub(crate) fn take_braced(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    let rest = trimmed.strip_prefix('{')?;
    let mut depth: usize = 1;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&rest[..idx], &rest[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Collapses consecutive numeric locations with identical encapsulators into ranges (`min_range_len` defaults to 2 or 3).
pub(crate) fn format_location_list(
    locations: &[(String, String)],
    range_sep: &str,
    list_sep: &str,
    min_span: usize,
) -> String {
    if locations.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < locations.len() {
        let (ref start_loc, ref encap) = locations[i];
        let mut end = i;
        while end + 1 < locations.len() && locations[end + 1].1 == *encap {
            let cur_kind = LocationKind::parse(&locations[end].0);
            let next_kind = LocationKind::parse(&locations[end + 1].0);
            if cur_kind.is_consecutive_before(&next_kind) {
                end += 1;
            } else {
                break;
            }
        }
        let span = end - i + 1;
        let formatted = if span >= min_span {
            let text = format!("{start_loc}{range_sep}{}", locations[end].0);
            wrap_encap(&text, encap)
        } else {
            wrap_encap(start_loc, encap)
        };
        if span >= min_span {
            out.push(formatted);
            i = end + 1;
        } else {
            out.push(formatted);
            i += 1;
        }
    }
    out.join(list_sep)
}

pub(crate) fn wrap_encap(location: &str, encap: &str) -> String {
    let e = encap.trim();
    if e.is_empty() {
        location.to_owned()
    } else if e.starts_with('\\') {
        format!("{e}{{{location}}}")
    } else {
        format!("\\{e}{{{location}}}")
    }
}

/// Splits a raw MakeIndex/LaTeX key on unescaped `!` characters (respecting `"` quoting).
pub(crate) fn split_unescaped(input: &str, delimiter: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if ch == delimiter {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
}

/// Splits a single level on unescaped `@` into `(sort_key, display_text)`.
pub(crate) fn split_sort_actual(level: &str) -> (String, String) {
    let parts = split_unescaped(level, '@');
    if parts.len() >= 2 {
        (parts[0].clone(), parts[1..].join("@"))
    } else {
        (parts[0].clone(), parts[0].clone())
    }
}

/// Splits an `\indexentry` / `\glossaryentry` key on unescaped `|` into `(key, encap)`.
pub(crate) fn split_key_encap(raw: &str) -> (String, String) {
    let parts = split_unescaped(raw, '|');
    if parts.len() >= 2 {
        (parts[0].clone(), parts[1..].join("|"))
    } else {
        (parts[0].clone(), String::new())
    }
}
