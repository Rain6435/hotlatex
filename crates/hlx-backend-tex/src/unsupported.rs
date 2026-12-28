//! What the translator says about specials and annotations that it leaves out.
//!
//! Whatever changes what a reader sees or can do has a warning, which is reported once per
//! document. What has no visible effect is listed in [`is_harmless`] or next to the check for it,
//! with the reason.

#![forbid(unsafe_code)]

use crate::pdf_objects::{Entries, find_entry, parse_entries, write_entries};
use crate::specials::{name_value, parse_link_target, string_value};

const FORMS: &str = "form fields are not supported yet";
const COMMENTS: &str = "PDF comments and notes are not supported yet";
const ATTACHMENTS: &str = "attached files are not embedded";
const MEDIA: &str = "embedded audio, video and 3D content are not supported";
const LINK_ACTIONS: &str = "links that open other files or run actions are not clickable";
const BOOKMARKS: &str = "PDF bookmarks are not written yet";
const METADATA: &str = "the PDF title, author and other document information are not written yet";
const BACKGROUND: &str = "page background colours are not drawn yet";
const POSTSCRIPT: &str = "PostScript specials, as used by PSTricks, are not supported";
const TPIC: &str = "emTeX and tpic line drawing specials, as used by eepic, are not drawn";
const HYPERTEX: &str = "links of hyperref's `hypertex` driver are not supported";
const LANDSCAPE: &str = "the `landscape` special is not supported; the page is not turned";
const ROTATION: &str = "page rotation, as from pdflscape, is not applied";
const BOXES: &str = "page boxes such as the crop box are not applied";
const TRANSITIONS: &str = "page transitions are not supported";
const LAYERS: &str = "PDF layers are not supported; all layers are always shown";
const PAGE_LABELS: &str = "PDF page labels are not written; viewers number the pages from 1";
const SCRIPTS: &str = "PDF JavaScript and page actions are not supported";
const THREADS: &str = "article threads are not supported";
const ENCRYPTION: &str = "PDF encryption and permissions are not applied";
const FILE_STREAMS: &str = "files embedded with `pdf:fstream` are left out";

/// Specials whose loss a reader does not notice.
fn is_harmless(command: &str) -> bool {
    matches!(
        command,
        // Where a line of the source is, for editors that look it up in DVI files.
        "src:"
        // Settings of the `xdvipdfmx` program, which does not run.
        | "dvipdfmx:"
        // Font maps: a font that cannot be found is reported where it is used.
        | "pdf:mapline" | "pdf:mapfile" | "x:fontmapline" | "x:fontmapfile"
        // Tables for copying text: the PDF writers make their own.
        | "pdf:tounicode"
        // The version of the PDF file and its identifier.
        | "pdf:majorversion" | "pdf:minorversion" | "pdf:pdfversion" | "pdf:trailerid"
        // Objects need no closing.
        | "pdf:close"
        // Only say whether what follows counts towards the area of a link.
        | "pdf:link" | "pdf:nolink"
    )
}

fn unknown(command: &str) -> Option<String> {
    if is_harmless(command) {
        return None;
    }
    let name: String = command.chars().take(40).collect();
    Some(format!("ignored the unsupported special `{name}`"))
}

/// For a special other than `pdf:`, `x:`, `color` and `papersize`.
pub(crate) fn plain_special(special: &str) -> Option<String> {
    if special.starts_with('!') || special.starts_with('"') {
        return Some(POSTSCRIPT.to_owned());
    }
    let end = special
        .find(|c: char| c.is_whitespace() || c == '=' || c == ':')
        .map_or(special.len(), |at| {
            // A colon belongs to the name, as in `src:12`.
            at + usize::from(special[at..].starts_with(':'))
        });
    let (name, args) = special.split_at(end);
    let message = match name {
        "" => return None,
        "background" => return background(args),
        "landscape" => LANDSCAPE,
        "ps:" | "PST:" | "PSfile" | "psfile" | "header" => POSTSCRIPT,
        "html:" => HYPERTEX,
        "em:" | "pn" | "pa" | "fp" | "ip" | "da" | "dt" | "sp" | "ar" | "ia" | "sh" | "wh"
        | "bk" | "tx" => TPIC,
        _ => return unknown(name),
    };
    Some(message.to_owned())
}

/// White is what a page without a background colour looks like.
fn background(color: &str) -> Option<String> {
    let color = color.trim();
    let white = matches!(color, "white" | "gray 1" | "rgb 1 1 1" | "cmyk 0 0 0 0");
    (!white).then(|| BACKGROUND.to_owned())
}

/// For an `x:` special that is not handled.
pub(crate) fn xetex_special(command: &str, args: &str) -> Option<String> {
    if command == "backgroundcolor" {
        return background(args);
    }
    unknown(&format!("x:{command}"))
}

/// For a `pdf:` special that is not handled.
pub(crate) fn pdf_special(command: &str, args: &str) -> Option<String> {
    let message = match command {
        "outline" | "out" => BOOKMARKS,
        "docinfo" => return document_info(&parse_entries(args)?),
        "names" if args.contains("/EmbeddedFiles") => ATTACHMENTS,
        "names" if args.contains("/JavaScript") => SCRIPTS,
        // Other name trees are only looked up by features that have their own warning.
        "names" => return None,
        "article" | "art" | "bead" | "thread" => THREADS,
        "encrypt" => ENCRYPTION,
        "fstream" => FILE_STREAMS,
        "bgcolor" | "bgc" | "bg" => return background(args),
        _ => return unknown(&format!("pdf:{command}")),
    };
    Some(message.to_owned())
}

/// `hyperref` always writes this dictionary, mostly with nothing that the user set.
fn document_info(entries: &Entries) -> Option<String> {
    let dictionary = write_entries(entries);
    ["Title", "Author", "Subject", "Keywords"]
        .iter()
        .any(|key| string_value(&dictionary, key).is_some_and(|value| !value.is_empty()))
        .then(|| METADATA.to_owned())
}

/// For `pdf:put` into an object that the file has by itself, such as `@catalog` or `@thispage`.
///
/// Entries that are not listed here say how a viewer shows the file or describe it to other
/// programs, such as `/PageMode`, `/Lang` or XMP `/Metadata`.
pub(crate) fn put_into(name: &str, entries: &Entries) -> Vec<String> {
    if name == "docinfo" {
        return document_info(entries).into_iter().collect();
    }
    let is_page = name == "thispage" || name == "pages" || name.starts_with("page");
    entries
        .iter()
        .filter_map(|(key, value)| {
            Some(match key.as_str() {
                "Rotate" if is_page => ROTATION,
                "CropBox" | "BleedBox" | "TrimBox" | "ArtBox" | "MediaBox" if is_page => BOXES,
                // `beamer` asks on every page for `R`, which replaces the page like no transition.
                "Trans" if is_page && name_value(value, "S") != Some("R") => TRANSITIONS,
                "Dur" if is_page => TRANSITIONS,
                "AA" => SCRIPTS,
                "AcroForm" if name == "catalog" => FORMS,
                "OCProperties" if name == "catalog" => LAYERS,
                "PageLabels" if name == "catalog" && !counts_from_one(value) => PAGE_LABELS,
                "EmbeddedFiles" if name == "names" => ATTACHMENTS,
                "JavaScript" if name == "names" => SCRIPTS,
                "Names" if find_entry(entries, key)?.contains("/EmbeddedFiles") => ATTACHMENTS,
                _ => return None,
            })
        })
        .map(str::to_owned)
        .collect()
}

/// `hyperref` writes page labels for every document. Those of a plain one say what viewers do
/// without them.
fn counts_from_one(labels: &str) -> bool {
    let compact: String = labels.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "<</Nums[0<</S/D>>]>>"
}

/// For the dictionary of `pdf:ann` or `pdf:bann`, unless it is a link that can be followed.
pub(crate) fn annotation(dictionary: &str) -> Option<String> {
    let message = match name_value(dictionary, "Subtype") {
        // `animate`, `media9` and `ocgx2` add this button to work around a fault of Adobe Reader.
        Some("Widget")
            if string_value(dictionary, "T").is_some_and(|t| t.starts_with("pbs@ARFix")) =>
        {
            return None;
        }
        Some("Widget") => FORMS,
        Some("Link") | None if parse_link_target(dictionary).is_some() => return None,
        // Buttons of the viewer, such as "back", which `beamer` puts on every slide.
        Some("Link") if name_value(dictionary, "S") == Some("Named") => return None,
        Some("Link") => LINK_ACTIONS,
        Some(
            "Text" | "FreeText" | "Popup" | "Highlight" | "Underline" | "Squiggly" | "StrikeOut"
            | "Caret" | "Stamp" | "Ink" | "Line" | "Square" | "Circle" | "Polygon" | "PolyLine",
        ) => COMMENTS,
        Some("FileAttachment") => ATTACHMENTS,
        Some("Movie" | "Sound" | "Screen" | "RichMedia" | "3D") => MEDIA,
        Some(other) => {
            let name: String = other.chars().take(40).collect();
            return Some(format!("PDF `{name}` annotations are not supported"));
        }
        None => return Some("ignored a PDF annotation that is not a link".to_owned()),
    };
    Some(message.to_owned())
}
