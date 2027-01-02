//! Bookmarks, document information and page labels from `pdf:` specials.

#![forbid(unsafe_code)]

use std::sync::Arc;

use hlx_scene::{
    DocumentInfo, DocumentProperties, LinkTarget, OutlineItem, PageLabel, PageLabelStyle,
};

use crate::pdf_literal::parse_number;
use crate::pdf_objects::{Entries, find_entry, numbered_values, parse_entries};
use crate::specials::{
    DestY, DestinationTable, name_value, parse_components, parse_link_target, parse_view,
    split_number, text_value,
};

/// Bookmarks and page labels after this many are left out.
const MAX_ENTRIES: usize = 100_000;

/// Deepest level of a bookmark.
const MAX_LEVELS: usize = 64;

/// What the specials of a document say about it so far, apart from named destinations.
#[derive(Debug, Clone, Default)]
pub(crate) struct DocumentRecord {
    info: DocumentInfo,
    bookmarks: Vec<Bookmark>,
    page_labels: Option<Vec<PageLabel>>,
    show_outline: bool,
}

#[derive(Debug, Clone)]
struct Bookmark {
    /// Page whose special defines the bookmark, not the one that it leads to.
    defined_on: u32,
    /// Level as in the document, where only the order of the numbers matters.
    level: i32,
    item: OutlineItem,
}

impl DocumentRecord {
    /// `pdf:docinfo`; keeps what an earlier one set and this one does not.
    pub(crate) fn add_info(&mut self, entries: &Entries) {
        let info = &mut self.info;
        for (key, value) in [
            ("Title", &mut info.title),
            ("Author", &mut info.author),
            ("Subject", &mut info.subject),
            ("Keywords", &mut info.keywords),
            ("Creator", &mut info.creator),
        ] {
            if let Some(text) = text_value(entries, key) {
                *value = Some(text).filter(|text| !text.is_empty());
            }
        }
    }

    /// `/PageMode` of the catalog.
    pub(crate) fn set_page_mode(&mut self, mode: &str) {
        self.show_outline = mode == "/UseOutlines";
    }

    /// `/PageLabels` of the catalog; `resolve` reads dictionaries. Returns whether they are valid.
    pub(crate) fn set_page_labels(
        &mut self,
        labels: &str,
        resolve: impl Fn(&str) -> Option<Entries>,
    ) -> bool {
        let read = || {
            let tree = resolve(labels)?;
            numbered_values(find_entry(&tree, "Nums")?)
                .take(MAX_ENTRIES)
                .map(|(page, label)| page_label(page, &resolve(label)?))
                .collect()
        };
        let Some(labels) = read() else {
            return false;
        };
        self.page_labels = Some(labels);
        true
    }

    /// `pdf:outline` on page `page_index`, which is `page_height` high. Returns whether it is
    /// valid.
    pub(crate) fn add_bookmark(&mut self, args: &str, page_index: u32, page_height: f64) -> bool {
        let Some((level, item)) = parse_bookmark(args, page_index, page_height) else {
            return false;
        };
        if self.bookmarks.len() < MAX_ENTRIES {
            self.bookmarks.push(Bookmark {
                defined_on: page_index,
                level,
                item,
            });
        }
        true
    }

    /// Completes the record of a run that ended after `reached` pages with that of the last
    /// output, as the pages after them are completed.
    pub(crate) fn fill_from(&mut self, last: &Self, reached: usize) {
        let mine = &mut self.info;
        for (value, old) in [
            (&mut mine.title, &last.info.title),
            (&mut mine.author, &last.info.author),
            (&mut mine.subject, &last.info.subject),
            (&mut mine.keywords, &last.info.keywords),
            (&mut mine.creator, &last.info.creator),
        ] {
            if value.is_none() {
                value.clone_from(old);
            }
        }
        let later = last.bookmarks.iter();
        let later = later.filter(|bookmark| bookmark.defined_on as usize >= reached);
        self.bookmarks.extend(later.cloned());
        if self.page_labels.is_none() {
            self.page_labels.clone_from(&last.page_labels);
        }
        self.show_outline |= last.show_outline;
    }

    /// Returns `last` if nothing changed.
    pub(crate) fn properties(
        &self,
        destinations: &DestinationTable,
        last: &Arc<DocumentProperties>,
    ) -> Arc<DocumentProperties> {
        // Levels of the bookmarks above the current one.
        let mut above: Vec<i32> = Vec::new();
        let outline = self.bookmarks.iter().map(|bookmark| {
            while above.last().is_some_and(|&level| level >= bookmark.level) {
                above.pop();
            }
            let level = above.len() as u32;
            if above.len() + 1 < MAX_LEVELS {
                above.push(bookmark.level);
            }
            OutlineItem {
                level,
                ..bookmark.item.clone()
            }
        });
        let properties = DocumentProperties {
            info: self.info.clone(),
            outline: outline.collect(),
            show_outline: self.show_outline,
            page_labels: self.page_labels.clone().unwrap_or_default(),
            destinations: destinations.clone(),
            attachments: Vec::new(),
        };
        if properties == **last {
            Arc::clone(last)
        } else {
            Arc::new(properties)
        }
    }
}

/// Parses `[-] level <</Title(..)/A<<..>>>>`, where `[-]` is a closed bookmark and `[]` an open
/// one.
fn parse_bookmark(args: &str, page_index: u32, page_height: f64) -> Option<(i32, OutlineItem)> {
    let args = args.trim_start();
    let (open, rest) = match args.strip_prefix('[') {
        Some(rest) => {
            let (state, rest) = rest.split_once(']')?;
            (!state.trim_start().starts_with('-'), rest)
        }
        // `xdvipdfmx` closes all bookmarks that do not say what they are.
        None => (false, args),
    };
    let (level, rest) = split_number(rest)?;
    let entries = parse_entries(rest)?;
    let title = text_value(&entries, "Title").filter(|title| !title.is_empty())?;
    let color = find_entry(&entries, "C").and_then(parse_components);
    let color = color.and_then(|color| <[f64; 3]>::try_from(color).ok());
    let style = find_entry(&entries, "F")
        .and_then(parse_number)
        .map_or(0, |style| style as u32);
    let item = OutlineItem {
        title,
        level: 0,
        open,
        color: color.map(|color| color.map(|v| v.clamp(0.0, 1.0) as f32)),
        bold: style & 2 != 0,
        italic: style & 1 != 0,
        target: bookmark_target(rest, &entries, page_index, page_height),
        action: None,
    };
    Some((level as i32, item))
}

/// Whether the bookmark in `args` has an action that is left out.
pub(crate) fn has_unknown_action(args: &str) -> bool {
    let dictionary = args.find("<<").and_then(|at| args.get(at..));
    dictionary.and_then(parse_entries).is_some_and(|entries| {
        (find_entry(&entries, "A").is_some() || find_entry(&entries, "Dest").is_some())
            && bookmark_target(args, &entries, 0, 0.0).is_none()
    })
}

fn bookmark_target(
    dictionary: &str,
    entries: &Entries,
    page_index: u32,
    page_height: f64,
) -> Option<LinkTarget> {
    if let Some(target) = parse_link_target(dictionary) {
        return Some(target);
    }
    // A place instead of a name: `[@page3 /XYZ 0 700 null]`.
    let action = find_entry(entries, "A").and_then(parse_entries);
    let view = match &action {
        Some(action) if name_value(dictionary, "S") == Some("GoTo") => find_entry(action, "D"),
        Some(_) => None,
        None => find_entry(entries, "Dest"),
    };
    let (page, y) = parse_view(view?.trim_start().strip_prefix('[')?);
    let y_pt = match y {
        DestY::FromBottom(y) => (page_height - y).max(0.0),
        DestY::Cursor | DestY::Top => 0.0,
    };
    let page = page.unwrap_or(page_index);
    Some(LinkTarget::InternalPage { page, y_pt })
}

fn page_label(first_page: u32, entries: &Entries) -> Option<PageLabel> {
    let style = match find_entry(entries, "S") {
        Some("/D") => Some(PageLabelStyle::Decimal),
        Some("/R") => Some(PageLabelStyle::UpperRoman),
        Some("/r") => Some(PageLabelStyle::LowerRoman),
        Some("/A") => Some(PageLabelStyle::UpperLetters),
        Some("/a") => Some(PageLabelStyle::LowerLetters),
        Some(_) => return None,
        None => None,
    };
    let start = find_entry(entries, "St").and_then(parse_number);
    Some(PageLabel {
        first_page,
        style,
        prefix: text_value(entries, "P").unwrap_or_default(),
        start: start.map_or(1, |start| start.max(1.0) as u32),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(specials: &[&str]) -> Vec<OutlineItem> {
        let mut record = DocumentRecord::default();
        for special in specials {
            assert!(record.add_bookmark(special, 0, 800.0), "{special}");
        }
        let properties = record.properties(&DestinationTable::new(), &Arc::default());
        properties.outline.clone()
    }

    #[test]
    fn bookmarks_keep_their_state_style_and_target() {
        let items = outline(&[
            r"[-] 1<</Title(\376\377\000\334)/C[1 0 .5]/F 3/A<</S/GoTo/D(section.1)>>>>",
            "[] 2 <</Title<FEFF03A9>/A<</S/URI/URI(https://e.org)>>>>",
            r"[] 1 <</Title(\344 \200)/A<</S/GoTo/D[@page3 /XYZ 0 700 null]>>>>",
            "0 <</Title(ä)/A<</S/Named/N/Next>>>>",
        ]);
        let titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, ["Ü", "Ω", "ä •", "ä"]);
        assert_eq!(items[0].color, Some([1.0, 0.0, 0.5]));
        assert!(items[0].bold && items[0].italic && !items[0].open && items[1].open);
        assert_eq!(
            items.iter().map(|i| i.target.clone()).collect::<Vec<_>>(),
            [
                Some(LinkTarget::NamedDest("section.1".to_owned())),
                Some(LinkTarget::ExternalUri("https://e.org".to_owned())),
                Some(LinkTarget::InternalPage {
                    page: 2,
                    y_pt: 100.0
                }),
                None
            ]
        );
        assert!(has_unknown_action("0 <</Title(x)/A<</S/Named/N/Next>>>>"));
        assert!(!has_unknown_action("0 <</Title(x)>>"));
    }

    #[test]
    fn levels_are_relative_and_bounded() {
        let levels = |numbers: &[i32]| -> Vec<u32> {
            let specials: Vec<String> = numbers
                .iter()
                .map(|n| format!("[] {n} <</Title(x)>>"))
                .collect();
            let specials: Vec<&str> = specials.iter().map(String::as_str).collect();
            outline(&specials).iter().map(|item| item.level).collect()
        };
        assert_eq!(levels(&[2, 1, 2, 5, 3, -1, 0]), [0, 0, 1, 2, 2, 0, 1]);
        let deep: Vec<i32> = (0..500).collect();
        assert_eq!(levels(&deep).into_iter().max(), Some(63));
    }

    #[test]
    fn malformed_input_is_refused() {
        let mut record = DocumentRecord::default();
        for special in [
            "",
            "[",
            "[]",
            "[-] <</Title(x)>>",
            "1",
            "1 <<",
            "1 <</Title>>",
            "1 <</Title()>>",
            "1 <</Title(é",
            "x <</Title(x)>>",
        ] {
            assert!(!record.add_bookmark(special, 0, 0.0), "{special}");
        }
        for labels in [
            "",
            "<<>>",
            "<</Nums[0]>>",
            "<</Nums[0<<]>>",
            "<</Nums[0<</S/X>>]>>",
            "<</Nums[0 é]>>",
        ] {
            assert!(!record.set_page_labels(labels, parse_entries), "{labels}");
        }
        assert!(record.set_page_labels("<</Nums[0<</P(A-)/St 0>>2<</S/r/St 3>>]>>", parse_entries));
        let labels = record.page_labels.unwrap();
        assert_eq!((labels[0].start, labels[0].prefix.as_str()), (1, "A-"));
        assert_eq!((labels[1].first_page, labels[1].start), (2, 3));
    }
}
