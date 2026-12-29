use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::scene::LinkTarget;

/// What a document says about itself besides its pages: bookmarks, title, page labels and the
/// names of places that links and bookmarks lead to.
///
/// Page numbers may exceed the pages that the document has; whoever writes a file leaves out what
/// leads nowhere.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DocumentProperties {
    /// Title, author and similar information.
    pub info: DocumentInfo,
    /// Bookmarks in reading order.
    pub outline: Vec<OutlineItem>,
    /// Whether viewers should show the bookmarks when they open the document.
    pub show_outline: bool,
    /// Ranges of pages with their own numbering.
    pub page_labels: Vec<PageLabel>,
    /// Named destinations: 0-based page and distance from its top in points.
    pub destinations: BTreeMap<String, (u32, f64)>,
}

/// Descriptive information of a document. Values that the document does not set are `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DocumentInfo {
    /// Title.
    pub title: Option<String>,
    /// Author or authors.
    pub author: Option<String>,
    /// Short description.
    pub subject: Option<String>,
    /// Keywords, separated as the author chose to.
    pub keywords: Option<String>,
    /// Program that the document was written with.
    pub creator: Option<String>,
}

/// One bookmark. Those that follow with a greater `level` are below it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutlineItem {
    /// Text of the bookmark.
    pub title: String,
    /// Depth in the tree, starting at 0.
    pub level: u32,
    /// Whether the bookmarks below this one are shown at first.
    pub open: bool,
    /// Red, green and blue between 0 and 1.
    pub color: Option<[f32; 3]>,
    /// Whether the text is bold.
    pub bold: bool,
    /// Whether the text is italic.
    pub italic: bool,
    /// Where the bookmark leads. [`LinkTarget::NamedDest`] refers to
    /// [`DocumentProperties::destinations`].
    pub target: Option<LinkTarget>,
}

/// Numbering of the pages from `first_page` up to the next label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLabel {
    /// 0-based page where the numbering starts.
    pub first_page: u32,
    /// How numbers are written; `None` for pages that only show `prefix`.
    pub style: Option<PageLabelStyle>,
    /// Text in front of the number.
    pub prefix: String,
    /// Number of the first page.
    pub start: u32,
}

/// How the numbers of a [`PageLabel`] are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageLabelStyle {
    /// 1, 2, 3
    Decimal,
    /// I, II, III
    UpperRoman,
    /// i, ii, iii
    LowerRoman,
    /// A, B, C
    UpperLetters,
    /// a, b, c
    LowerLetters,
}
