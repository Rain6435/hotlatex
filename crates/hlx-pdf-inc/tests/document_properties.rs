//! Bookmarks, document information, page labels and named destinations in live and exported files.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use hlx_pdf_inc::{
    DocumentMetadata, ExportConfig, ExportProfile, IncrementalPdfSession, PdfDate, PdfVersion,
    compact_export, verify_xref_chain,
};
use hlx_scene::{
    Color, DocumentProperties, DocumentScene, FillRule, FillStyle, ItemId, LinkTarget, OutlineItem,
    PageLabel, PageLabelStyle, PageScene, PathCmd, PathItem, Point, Rect, ResourceRegistry,
    SceneItem, SceneKind, Size, SpanId, diff_documents,
};

fn page(index: u32, width: f64) -> PageScene {
    let corner = |x: f64, y: f64| Point::new(x, y).unwrap();
    let path = PathItem {
        commands: vec![
            PathCmd::MoveTo(corner(10.0, 10.0)),
            PathCmd::LineTo(corner(10.0 + width, 10.0)),
            PathCmd::LineTo(corner(10.0, 20.0)),
            PathCmd::Close,
        ],
        fill: Some(FillStyle {
            color: Color::BLACK,
            rule: FillRule::NonZero,
        }),
        stroke: None,
    };
    let bbox = Rect::new(10.0, 10.0, width, 10.0).unwrap();
    let item = SceneItem::new(
        ItemId::from_raw(1),
        bbox,
        SpanId::DETACHED,
        None,
        SceneKind::Path(path),
    );
    let size = Size {
        width: 600.0,
        height: 800.0,
    };
    PageScene::new(index, size, vec![item.unwrap()], &ResourceRegistry::new()).unwrap()
}

/// A document with a page of each width.
fn document(widths: &[f64], properties: &DocumentProperties) -> DocumentScene {
    let pages = (0u32..).zip(widths).map(|(i, &w)| page(i, w)).collect();
    DocumentScene {
        properties: properties.clone(),
        ..DocumentScene::new(pages, ResourceRegistry::new()).unwrap()
    }
}

fn bookmark(title: &str, level: u32, dest: &str) -> OutlineItem {
    OutlineItem {
        title: title.to_owned(),
        level,
        target: Some(LinkTarget::NamedDest(dest.to_owned())),
        ..OutlineItem::default()
    }
}

fn properties() -> DocumentProperties {
    let mut properties = DocumentProperties {
        outline: vec![
            OutlineItem {
                open: true,
                bold: true,
                color: Some([1.0, 0.0, 0.5]),
                ..bookmark("One", 0, "one")
            },
            bookmark("Über", 1, "two"),
            bookmark("Deep", 2, "two"),
            bookmark("Last", 0, "gone"),
        ],
        show_outline: true,
        page_labels: vec![PageLabel {
            first_page: 1,
            style: Some(PageLabelStyle::LowerRoman),
            prefix: "A-".to_owned(),
            start: 4,
        }],
        destinations: BTreeMap::from([
            ("one".to_owned(), (0, 100.0)),
            ("two".to_owned(), (1, 50.0)),
            ("beyond".to_owned(), (99, 0.0)),
        ]),
        ..DocumentProperties::default()
    };
    properties.info.title = Some("Tïtle <1>".to_owned());
    properties.info.author = Some("Jane".to_owned());
    properties.info.keywords = Some("a; b".to_owned());
    properties
}

struct Live {
    session: IncrementalPdfSession,
    doc: DocumentScene,
}

impl Live {
    fn open(doc: DocumentScene) -> Self {
        let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [3; 16]);
        session.initialize(&doc, &doc.resources).unwrap();
        let live = Self { session, doc };
        live.check();
        live
    }

    /// Returns the bytes that the update appends.
    fn update(&mut self, doc: DocumentScene) -> String {
        let diff = diff_documents(&self.doc, &doc);
        let patch = self.session.apply_diff(&diff, &doc, &doc.resources);
        self.doc = doc;
        self.check();
        patch.unwrap().map_or_else(String::new, |patch| {
            String::from_utf8_lossy(&patch.appended_bytes).into_owned()
        })
    }

    fn check(&self) {
        qpdf(self.session.full_bytes(), &["--check"]);
        verify_xref_chain(self.session.full_bytes()).unwrap();
    }

    fn text(&self) -> String {
        qpdf(
            self.session.full_bytes(),
            &["--qdf", "--object-streams=disable"],
        )
    }
}

/// Runs `qpdf` on `pdf`, requires that it has no complaints, and returns its output.
fn qpdf(pdf: &[u8], args: &[&str]) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("hlx_properties_{}_{number}.pdf", std::process::id());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, pdf).unwrap();
    let mut command = Command::new("qpdf");
    command.args(args).arg(&path);
    if args[0] == "--qdf" {
        command.arg("-");
    }
    let output = command.output().expect("run qpdf");
    std::fs::remove_file(&path).unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn count(text: &str, part: &str) -> usize {
    text.matches(part).count()
}

#[test]
fn live_files_have_all_properties() {
    let live = Live::open(document(&[50.0, 60.0], &properties()));
    let bytes = String::from_utf8_lossy(live.session.full_bytes()).into_owned();
    // One, Über and Last are shown; Deep is below a closed bookmark.
    let root = "/Type/Outlines/First 9 0 R/Last 12 0 R/Count 3";
    for part in [
        root,
        "/Title(One)",
        "/First 10 0 R/Last 10 0 R/Count 1/Dest[2 0 R/XYZ null 700 null]/C[1 0 0.5]/F 2",
        "/First 11 0 R/Last 11 0 R/Count -1",
        "/PageMode/UseOutlines",
        "/Nums[0<</S/D>>1<</S/r/P(A-)/St 4>>]",
        "/Limits[(one)(two)]",
        "/Author(Jane)/Keywords(a; b)/Producer(hotlatex)",
        "/Info ",
    ] {
        let spaceless = |text: &str| text.replace([' ', '\n'], "");
        assert!(
            spaceless(&bytes).contains(&spaceless(part)),
            "{part}\n{bytes}"
        );
    }
    assert_eq!(count(&bytes, "/Dest["), 3, "`gone` leads nowhere");
    assert!(!bytes.contains("beyond"));
}

#[test]
fn an_update_writes_only_what_changed() {
    let mut properties = properties();
    for number in 0..100 {
        let dest = (0, f64::from(number));
        properties.destinations.insert(format!("x{number}"), dest);
    }
    let mut live = Live::open(document(&[50.0, 60.0], &properties));

    let same = document(&[50.0, 60.0], &properties);
    assert_eq!(live.update(same), "");
    let text_edit = live.update(document(&[51.0, 60.0], &properties));
    for part in ["/Title", "/Limits", "/Catalog", "/Nums", "/Outlines"] {
        assert!(!text_edit.contains(part), "{part}");
    }
    assert!(text_edit.contains("/Info "), "every trailer names it");

    // Pages move without a change of the properties: references stay as they are.
    properties.destinations.insert("two".to_owned(), (2, 50.0));
    let moved = live.update(document(&[51.0, 70.0, 60.0], &properties));
    assert!(
        !moved.contains("/Title") && !moved.contains("/Limits"),
        "{moved}"
    );

    // A destination moves on its page: two bookmarks and one node of the name tree.
    properties.destinations.insert("two".to_owned(), (2, 80.0));
    let shifted = live.update(document(&[51.0, 70.0, 60.0], &properties));
    assert_eq!(
        (count(&shifted, "/Title"), count(&shifted, "/Limits")),
        (2, 1)
    );
    assert!(!shifted.contains("/Catalog"));

    // Bookmarks, information and labels go away again, and nothing refers to them.
    let dead = live.session.dead_byte_estimate();
    live.update(document(
        &[51.0, 70.0, 60.0],
        &DocumentProperties::default(),
    ));
    assert!(live.session.dead_byte_estimate() > dead + 2000);
    let text = live.text();
    for part in ["/Outlines", "/Info", "/Names", "/PageLabels", "/PageMode"] {
        assert!(!text.contains(part), "{part}");
    }
    // Objects that were dropped are written anew.
    let again = live.update(document(&[51.0, 70.0, 60.0], &properties));
    assert_eq!(count(&again, "/Title"), 5);

    let compacted = live
        .session
        .compact_in_place(&live.doc, &live.doc.resources);
    assert_eq!(
        count(&String::from_utf8_lossy(&compacted.unwrap()), "/Title"),
        5
    );
    live.check();
}

fn export(doc: &DocumentScene, profile: ExportProfile, metadata: DocumentMetadata) -> String {
    let config = ExportConfig {
        profile,
        metadata,
        doc_seed: [1; 16],
    };
    let nothing = BTreeMap::new();
    let export = || compact_export(doc, &doc.resources, &nothing, &nothing, &config).unwrap();
    let pdf = export();
    assert_eq!(pdf, export());
    qpdf(&pdf, &["--check"]);
    qpdf(&pdf, &["--qdf", "--object-streams=disable"])
}

#[test]
fn exports_use_the_information_of_the_document() {
    let doc = document(&[50.0, 60.0], &properties());
    for profile in [
        ExportProfile::StandardPdf20,
        ExportProfile::PdfA4,
        ExportProfile::PdfUA2,
        ExportProfile::PdfA4AndUA2,
    ] {
        let metadata = DocumentMetadata {
            author: Some("Given".to_owned()),
            creation_date: PdfDate::utc(2026, 1, 2, 3, 4, 5).ok(),
            ..DocumentMetadata::default()
        };
        let text = export(&doc, profile, metadata);
        for part in [
            "Tïtle &lt;1&gt;</rdf:li>",
            "<rdf:li>Given</rdf:li>",
            "<pdf:Keywords>a; b</pdf:Keywords>",
            "/Outlines ",
            "/PageLabels ",
            "/Dests ",
        ] {
            assert!(text.contains(part), "{profile:?}: {part}");
        }
        assert!(!text.contains("Jane"));
        assert_eq!(
            count(&text, "/Title "),
            if profile.is_pdf_a4() { 4 } else { 5 }
        );
        // PDF/A-4 does not allow the information dictionary.
        assert_eq!(text.contains("/Producer (hotlatex)"), !profile.is_pdf_a4());
        assert_eq!(text.contains("(D:20260102030405Z)"), !profile.is_pdf_a4());
    }
    // Nothing is made up for a document that says nothing.
    let plain = document(&[50.0], &DocumentProperties::default());
    let text = export(
        &plain,
        ExportProfile::StandardPdf20,
        DocumentMetadata::default(),
    );
    assert!(!text.contains("/Info ") && !text.contains("/Metadata"));
}

#[test]
fn hostile_properties_give_valid_files() {
    let mut properties = DocumentProperties::default();
    for level in (0..200).chain([u32::MAX, 3, 0]) {
        properties.outline.push(OutlineItem {
            open: level % 2 == 0,
            color: Some([f32::NAN, f32::INFINITY, -1.0]),
            target: Some(LinkTarget::InternalPage {
                page: level,
                y_pt: f64::NAN,
            }),
            ..bookmark("(\\\u{0}\u{FFFF}", level, "")
        });
    }
    let label = |first_page, start| PageLabel {
        first_page,
        style: None,
        prefix: String::new(),
        start,
    };
    properties.page_labels = vec![label(u32::MAX, 1), label(0, 0), label(0, u32::MAX)];
    properties.info.title = Some("\u{1}".to_owned());
    for (name, y) in [
        ("", 1e300),
        ("(\\", f64::NEG_INFINITY),
        ("é", -0.0),
        ("\n", 9e9),
    ] {
        properties.destinations.insert(name.to_owned(), (0, y));
    }
    let doc = document(&[50.0], &properties);
    let live = Live::open(doc.clone());
    let bytes = String::from_utf8_lossy(live.session.full_bytes()).into_owned();
    assert!(!bytes.contains("inf") && !bytes.contains("NaN"));
    assert!(!bytes.contains("/Info "));
    export(&doc, ExportProfile::PdfA4, DocumentMetadata::default());
}
