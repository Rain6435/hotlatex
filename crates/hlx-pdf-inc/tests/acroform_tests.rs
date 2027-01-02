#![allow(clippy::unwrap_used)]

use hlx_pdf_inc::{IncrementalPdfSession, PdfVersion, verify_xref_chain};
use hlx_scene::{
    Color, DocumentScene, FormField, FormFieldAppearance, FormFieldFlags, FormFieldKind, PageScene,
    Rect, ResourceRegistry, Size, SpanId, diff_documents,
};

fn all_form_fields() -> Vec<FormField> {
    vec![
        FormField {
            name: "user_name".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 80.0,
                width: 200.0,
                height: 20.0,
            },
            tooltip: Some("Your name".to_owned()),
            kind: FormFieldKind::Text {
                multiline: false,
                password: false,
                max_len: Some(40),
                default_value: Some("Alice".to_owned()),
            },
            flags: FormFieldFlags {
                required: true,
                ..FormFieldFlags::default()
            },
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "accept_terms".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 112.0,
                width: 14.0,
                height: 14.0,
            },
            tooltip: None,
            kind: FormFieldKind::CheckBox {
                checked: true,
                export_value: "Yes".to_owned(),
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "favorite_color".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 140.0,
                width: 150.0,
                height: 20.0,
            },
            tooltip: Some("Select color".to_owned()),
            kind: FormFieldKind::Choice {
                options: vec!["Red".to_owned(), "Green".to_owned(), "Blue".to_owned()],
                selected: Some("Blue".to_owned()),
                editable: false,
                multi_select: false,
                combo: true,
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "list_box".to_owned(),
            rect: Rect {
                x: 240.0,
                y: 140.0,
                width: 120.0,
                height: 48.0,
            },
            tooltip: None,
            kind: FormFieldKind::Choice {
                options: vec!["One".to_owned(), "Two".to_owned(), "Three".to_owned()],
                selected: Some("Two".to_owned()),
                editable: false,
                multi_select: false,
                combo: false,
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "send_btn".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 200.0,
                width: 80.0,
                height: 24.0,
            },
            tooltip: Some("Send form".to_owned()),
            kind: FormFieldKind::PushButton {
                caption: Some("Send".to_owned()),
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance {
                fill_color: Some(Color::Gray(0.9)),
                ..FormFieldAppearance::default()
            },
            span: SpanId::default(),
        },
    ]
}

fn make_doc(fields: Vec<FormField>) -> (DocumentScene, ResourceRegistry) {
    let resources = ResourceRegistry::default();
    let page = PageScene::new(
        0,
        Size {
            width: 612.0,
            height: 792.0,
        },
        Vec::new(),
        &resources,
    )
    .unwrap()
    .with_form_fields(fields, &resources)
    .unwrap();
    let doc = DocumentScene::new(vec![page], resources.clone()).unwrap();
    (doc, resources)
}

#[test]
fn emits_acroform_catalog_widgets_and_appearances() {
    let (doc, resources) = make_doc(all_form_fields());
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [7u8; 16]);
    let patch = session.initialize(&doc, &resources).unwrap();
    assert_eq!(patch.revision, 0);

    let pdf_bytes = session.full_bytes();
    let report = verify_xref_chain(pdf_bytes).unwrap();
    assert_eq!(report.revisions.len(), 1);

    let text = String::from_utf8_lossy(pdf_bytes);
    assert!(text.contains("/AcroForm"), "catalog must contain /AcroForm");
    assert!(
        text.contains("/NeedAppearances false"),
        "should emit explicit appearances instead of /NeedAppearances true"
    );
    assert!(
        text.contains("/BaseFont/Helvetica"),
        "shared /Helv font dictionary must be emitted"
    );
    assert!(text.contains("/Subtype/Widget"));
    assert!(text.contains("/FT/Tx"));
    assert!(text.contains("/FT/Btn"));
    assert!(text.contains("/FT/Ch"));
    assert!(text.contains("/MaxLen 40"));
    assert!(text.contains("/AS/Yes"));
    assert!(text.contains("/V/Yes"));
    assert!(text.contains("/DV/Yes"));
    assert!(text.contains("/Off"));
    assert!(text.contains("/Opt"));
    assert!(text.contains("/CA(Send)"));
    assert!(text.contains("/AP<</N"));
    assert!(text.contains("/Annots["));
    assert!(text.contains("/Subtype/Form"));

    // Verify determinism: identical input produces byte-identical PDF.
    let mut session2 = IncrementalPdfSession::new(PdfVersion::Pdf20, [7u8; 16]);
    let patch2 = session2.initialize(&doc, &resources).unwrap();
    assert_eq!(patch.appended_bytes, patch2.appended_bytes);
}

#[test]
fn incremental_update_adds_and_removes_acroform_fields() {
    let (doc0, resources) = make_doc(Vec::new());
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [3u8; 16]);
    session.initialize(&doc0, &resources).unwrap();
    assert!(!String::from_utf8_lossy(session.full_bytes()).contains("/AcroForm"));

    // Rev 1: add a TextField and CheckBox.
    let (doc1, _) = make_doc(all_form_fields().into_iter().take(2).collect());
    let diff1 = diff_documents(&doc0, &doc1);
    let patch1 = session.apply_diff(&diff1, &doc1, &resources).unwrap();
    assert!(patch1.is_some());
    let report1 = verify_xref_chain(session.full_bytes()).unwrap();
    assert_eq!(report1.revisions.len(), 2);
    let p1 = patch1.unwrap();
    let rev1_text = String::from_utf8_lossy(&p1.appended_bytes);
    assert!(rev1_text.contains("/AcroForm"));
    assert!(rev1_text.contains("/Subtype/Widget"));
    assert!(rev1_text.contains("/BaseFont/Helvetica"));

    // Rev 2: remove all fields; latest catalog should omit /AcroForm.
    let (doc2, _) = make_doc(Vec::new());
    let diff2 = diff_documents(&doc1, &doc2);
    let patch2 = session.apply_diff(&diff2, &doc2, &resources).unwrap();
    assert!(patch2.is_some());
    let report2 = verify_xref_chain(session.full_bytes()).unwrap();
    assert_eq!(report2.revisions.len(), 3);
    let p2 = patch2.unwrap();
    let rev2_text = String::from_utf8_lossy(&p2.appended_bytes);
    assert!(
        !rev2_text.contains("/AcroForm"),
        "rewritten catalog must omit /AcroForm when all fields are removed"
    );
}
