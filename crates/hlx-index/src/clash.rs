//! Glossary entries for the same page in different formats.

use std::collections::HashMap;

/// Entry of a glossary, as `\glossaryentry{TERM|FORMAT}{PAGE}`.
struct Entry<'a> {
    line: &'a str,
    term: &'a str,
    /// Such as `setentrycounter[]{page}"\glsnumberformat`, with `(` or `)` before it in a range.
    format: &'a str,
    page: &'a str,
}

impl<'a> Entry<'a> {
    fn new(line: &'a str) -> Option<Self> {
        let rest = line.strip_prefix("\\glossaryentry{")?.strip_suffix('}')?;
        let (entry, page) = rest.rsplit_once("}{")?;
        let (term, format) = entry.rsplit_once('|')?;
        Some(Self {
            line,
            term,
            format,
            page,
        })
    }

    fn is_range(&self) -> bool {
        self.format.starts_with(['(', ')'])
    }

    /// Counter of the page number, such as `setentrycounter[]{page}`, without the format.
    fn counter(&self) -> &str {
        let format = self.format.trim_start_matches(['(', ')']);
        match format.split_once("\"\\") {
            Some((counter, _)) if counter.starts_with("setentrycounter") => counter,
            _ => "",
        }
    }

    /// Whether only one of two entries for the same term and page can stay.
    fn clashes_with(&self, other: &Self) -> bool {
        self.counter() == other.counter()
            && self.format != other.format
            && !(self.is_range() && other.is_range())
    }

    /// Whether this entry takes the place of `other`, which was first.
    fn overrides(&self, other: &Self) -> bool {
        let has = |entry: &Self, name| entry.format.trim_end().ends_with(name);
        if self.is_range() || other.is_range() {
            return self.is_range();
        }
        if has(self, "\\glsignore") || has(other, "\\glsignore") {
            return has(other, "\\glsignore") && !has(self, "\\glsignore");
        }
        has(other, "\\glsnumberformat") || !has(self, "\\glsnumberformat")
    }
}

/// Keeps one format where a glossary has several for the same page, as the program `makeglossaries`
/// does after MakeIndex has complained. Returns `None` if there is no such case, or if a line of the
/// file is not understood.
#[must_use]
pub fn without_clashes(glossary: &[u8]) -> Option<Vec<u8>> {
    // The file may be in any encoding, so each byte stands for a character here.
    let glossary: String = glossary.iter().copied().map(char::from).collect();
    let kept = keep_one_format(&glossary)?;
    Some(kept.chars().map(|character| character as u8).collect())
}

fn keep_one_format(glossary: &str) -> Option<String> {
    let mut kept: Vec<Entry<'_>> = Vec::new();
    let mut places: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    let mut has_changed = false;
    for line in glossary.lines() {
        let entry = Entry::new(line)?;
        let same_place = places.entry((entry.term, entry.page)).or_default();
        let clash = same_place
            .iter()
            .find(|index| entry.clashes_with(&kept[**index]));
        if let Some(&index) = clash {
            has_changed = true;
            if entry.overrides(&kept[index]) {
                kept[index] = entry;
            }
            continue;
        }
        let is_known = same_place
            .iter()
            .any(|index| kept[*index].format == entry.format);
        if !is_known {
            same_place.push(kept.len());
        } else if !entry.is_range() {
            // MakeIndex would show it once.
            continue;
        }
        kept.push(entry);
    }
    has_changed.then(|| {
        let lines = kept.iter().map(|entry| format!("{}\n", entry.line));
        lines.collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(term: &str, format: &str, page: &str) -> String {
        format!("\\glossaryentry{{{term}|{format}}}{{{page}}}\n")
    }

    const NORMAL: &str = "setentrycounter[]{page}\"\\glsnumberformat";
    const BOLD: &str = "setentrycounter[]{page}\"\\textbf";
    const IGNORED: &str = "setentrycounter[]{page}\"\\glsignore";

    #[test]
    fn a_special_format_wins() {
        for (first, second, winner) in [
            (NORMAL, BOLD, BOLD),
            (BOLD, NORMAL, BOLD),
            (NORMAL, IGNORED, NORMAL),
            (IGNORED, NORMAL, NORMAL),
        ] {
            let input = line("a", first, "1") + &line("a", second, "1");
            assert_eq!(keep_one_format(&input), Some(line("a", winner, "1")));
        }
    }

    #[test]
    fn repeated_entries_count_once() {
        let normal = line("a", NORMAL, "1");
        let bold = line("a", BOLD, "1");
        let input = normal.repeat(2) + &bold + &normal;
        assert_eq!(keep_one_format(&input), Some(bold));
        // Both ranges stay, since the second may end elsewhere.
        let ranges = ["(", ")", "("].map(|end| line("b", &format!("{end}{NORMAL}"), "1"));
        let input = normal.clone() + &line("a", BOLD, "1") + &ranges.concat();
        let expected = line("a", BOLD, "1") + &ranges.concat();
        assert_eq!(keep_one_format(&input), Some(expected));
    }

    #[test]
    fn a_range_wins() {
        let open = format!("({NORMAL}");
        let input = line("a", BOLD, "1") + &line("a", &open, "1");
        assert_eq!(keep_one_format(&input), Some(line("a", &open, "1")));
        let input = line("a", &open, "1") + &line("a", BOLD, "1");
        assert_eq!(keep_one_format(&input), Some(line("a", &open, "1")));
    }

    #[test]
    fn other_entries_stay() {
        let input = line("a", NORMAL, "1") + &line("a", BOLD, "2") + &line("b", BOLD, "1");
        assert_eq!(keep_one_format(&input), None);
        let section = "setentrycounter[]{section}\"\\textbf";
        let input = line("a", NORMAL, "1") + &line("a", section, "1");
        assert_eq!(keep_one_format(&input), None);
        assert_eq!(without_clashes(b"\\glossaryentry{a}{1}\nodd\n"), None);
        assert_eq!(without_clashes(b""), None);
    }

    #[test]
    fn bytes_of_any_encoding_stay() {
        let latin = |text: &str| {
            text.replace("cafe", "caf\u{e9}")
                .chars()
                .map(|c| c as u8)
                .collect()
        };
        let input: Vec<u8> = latin(&(line("cafe", NORMAL, "1") + &line("cafe", BOLD, "1")));
        assert!(input.contains(&0xe9));
        assert_eq!(
            without_clashes(&input),
            Some(latin(&line("cafe", BOLD, "1")))
        );
    }
}
