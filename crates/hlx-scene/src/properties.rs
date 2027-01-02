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
    /// Files embedded inside the document (from `\attachfile` or `\embedfile`).
    pub attachments: Vec<AttachedFile>,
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
    /// Program that produced the PDF (overrides the default `"hotlatex"` when set).
    pub producer: Option<String>,
    /// Creation date as a PDF date string (e.g., `"D:20260115123000Z"`).
    pub creation_date: Option<String>,
    /// Modification date as a PDF date string (e.g., `"D:20260115123000Z"`).
    pub mod_date: Option<String>,
    /// Additional custom entries for the PDF `/Info` dictionary, ordered deterministically.
    pub custom_info: BTreeMap<String, String>,
}

/// Relationship between an attached/embedded file and the document (ISO 32000-2 §14.13.3,
/// PDF/A-4F `/AFRelationship`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssociatedFileRelationship {
    /// Content from which the document was created.
    Source,
    /// Additional data associated with the document.
    Data,
    /// Alternative representation of the document.
    Alternative,
    /// Supplemental material.
    Supplement,
    /// Encrypted payload.
    EncryptedPayload,
    /// Form data.
    FormData,
    /// Schema describing data.
    Schema,
    /// Relationship is unknown or does not match any other category.
    #[default]
    Unspecified,
}

/// A file embedded inside the PDF document (from `\attachfile` or `\embedfile`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachedFile {
    /// File name shown to viewers and used as the key in `/EmbeddedFiles`.
    pub name: String,
    /// Optional human-readable description (`/Desc`).
    pub description: Option<String>,
    /// Optional MIME media type (e.g., `"text/plain"`, `"application/json"`).
    pub mime_type: Option<String>,
    /// Raw uncompressed bytes of the attached file.
    pub bytes: Vec<u8>,
    /// Relationship to the document for PDF 2.0 / PDF/A-4F (`/AFRelationship` and `/AF`).
    pub pdfa_relationship: AssociatedFileRelationship,
}

/// Action executed when a bookmark ([`OutlineItem`]) is activated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BookmarkAction {
    /// Jump to a destination inside this document (page + Y offset, or named destination).
    Destination(LinkTarget),
    /// Open an external URI (`/S /URI`).
    Uri(String),
    /// Jump to a destination in another PDF file (`/S /GoToR`).
    GoToR {
        /// Path or file specification of the target PDF (`/F`).
        file: String,
        /// Optional destination name or page specification inside the target PDF (`/D`).
        destination: Option<String>,
        /// Whether to open the target PDF in a new window (`/NewWindow`).
        new_window: Option<bool>,
    },
    /// Launch an external application or open a document (`/S /Launch`).
    Launch {
        /// Application or file path to launch (`/F`).
        file: String,
        /// Whether to open in a new window (`/NewWindow`).
        new_window: Option<bool>,
    },
    /// Execute a predefined named action such as `"NextPage"` or `"LastPage"` (`/S /Named`).
    Named(String),
}

/// One bookmark. Those that follow with a greater `level` are below it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    /// Explicit action to run when the bookmark is activated.
    /// When `Some`, this takes precedence over [`Self::target`].
    pub action: Option<BookmarkAction>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_properties_have_empty_extensions() {
        let props = DocumentProperties::default();
        assert!(props.attachments.is_empty());
        assert!(props.info.producer.is_none());
        assert!(props.info.creation_date.is_none());
        assert!(props.info.mod_date.is_none());
        assert!(props.info.custom_info.is_empty());
        assert_eq!(
            AssociatedFileRelationship::default(),
            AssociatedFileRelationship::Unspecified
        );
        let item = OutlineItem::default();
        assert!(item.action.is_none());
    }

    #[test]
    fn custom_info_orders_keys_deterministically() {
        let mut info = DocumentInfo::default();
        info.custom_info.insert("ZKey".into(), "last".into());
        info.custom_info.insert("AKey".into(), "first".into());
        info.custom_info.insert("MKey".into(), "mid".into());
        let keys: Vec<&str> = info.custom_info.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["AKey", "MKey", "ZKey"]);
    }

    #[test]
    fn attachment_and_bookmark_action_variants_round_trip_clone_eq() {
        let file = AttachedFile {
            name: "data.csv".into(),
            description: Some("Measurements".into()),
            mime_type: Some("text/csv".into()),
            bytes: b"a,b\n1,2\n".to_vec(),
            pdfa_relationship: AssociatedFileRelationship::Data,
        };
        assert_eq!(file.clone(), file);

        let actions = vec![
            BookmarkAction::Destination(LinkTarget::InternalPage {
                page: 0,
                y_pt: 12.0,
            }),
            BookmarkAction::Uri("https://example.org".into()),
            BookmarkAction::GoToR {
                file: "other.pdf".into(),
                destination: Some("sec:intro".into()),
                new_window: Some(true),
            },
            BookmarkAction::Launch {
                file: "tool.sh".into(),
                new_window: Some(false),
            },
            BookmarkAction::Named("NextPage".into()),
        ];
        assert_eq!(actions.clone(), actions);
    }

    #[test]
    fn serde_traits_are_implemented() {
        fn assert_serde<T: Serialize + for<'de> Deserialize<'de>>() {}
        assert_serde::<DocumentProperties>();
        assert_serde::<DocumentInfo>();
        assert_serde::<AttachedFile>();
        assert_serde::<AssociatedFileRelationship>();
        assert_serde::<BookmarkAction>();
        assert_serde::<OutlineItem>();
    }
}
