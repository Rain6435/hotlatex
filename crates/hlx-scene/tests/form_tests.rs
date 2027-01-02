use hlx_scene::{
    Color, FF_COMBO, FF_EDIT, FF_MULTI_SELECT, FF_MULTILINE, FF_NO_EXPORT, FF_PASSWORD,
    FF_PUSHBUTTON, FF_READ_ONLY, FF_REQUIRED, FormField, FormFieldAppearance, FormFieldFlags,
    FormFieldKind, PageScene, Rect, ResourceRegistry, Size, SpanId,
};

fn sample_fields() -> Vec<FormField> {
    vec![
        FormField {
            name: "full_name".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 100.0,
                width: 200.0,
                height: 20.0,
            },
            tooltip: Some("Enter your full name".to_owned()),
            kind: FormFieldKind::Text {
                multiline: false,
                password: false,
                max_len: Some(64),
                default_value: Some("Ada Lovelace".to_owned()),
            },
            flags: FormFieldFlags {
                required: true,
                ..FormFieldFlags::default()
            },
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "agree".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 132.0,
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
            name: "color".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 160.0,
                width: 140.0,
                height: 20.0,
            },
            tooltip: Some("Pick a color".to_owned()),
            kind: FormFieldKind::Choice {
                options: vec!["Red".to_owned(), "Green".to_owned(), "Blue".to_owned()],
                selected: Some("Green".to_owned()),
                editable: false,
                multi_select: false,
                combo: true,
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance::default(),
            span: SpanId::default(),
        },
        FormField {
            name: "submit".to_owned(),
            rect: Rect {
                x: 72.0,
                y: 196.0,
                width: 80.0,
                height: 24.0,
            },
            tooltip: Some("Submit form".to_owned()),
            kind: FormFieldKind::PushButton {
                caption: Some("Submit".to_owned()),
            },
            flags: FormFieldFlags::default(),
            appearance: FormFieldAppearance {
                fill_color: Some(Color::Gray(0.88)),
                ..FormFieldAppearance::default()
            },
            span: SpanId::default(),
        },
    ]
}

fn assert_serde<T: serde::Serialize + serde::de::DeserializeOwned>() {}

#[test]
fn form_fields_implement_serde_and_attach_to_page() {
    assert_serde::<PageScene>();
    assert_serde::<FormField>();
    assert_serde::<FormFieldKind>();
    assert_serde::<FormFieldFlags>();
    assert_serde::<FormFieldAppearance>();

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
    .with_form_fields(sample_fields(), &resources)
    .unwrap();
    assert_eq!(page.form_fields.len(), 4);
}

#[test]
fn form_field_flags_pdf_bitmasks() {
    let common = FormFieldFlags {
        read_only: true,
        required: true,
        no_export: true,
    };
    let text = FormFieldKind::Text {
        multiline: true,
        password: true,
        max_len: None,
        default_value: None,
    };
    assert_eq!(
        common.to_pdf_ff(&text),
        FF_READ_ONLY | FF_REQUIRED | FF_NO_EXPORT | FF_MULTILINE | FF_PASSWORD
    );

    let choice = FormFieldKind::Choice {
        options: vec!["A".to_owned()],
        selected: None,
        editable: true,
        multi_select: true,
        combo: true,
    };
    assert_eq!(
        FormFieldFlags::default().to_pdf_ff(&choice),
        FF_COMBO | FF_EDIT | FF_MULTI_SELECT
    );

    let btn = FormFieldKind::PushButton { caption: None };
    assert_eq!(FormFieldFlags::default().to_pdf_ff(&btn), FF_PUSHBUTTON);
}

#[test]
fn form_field_validation_rejects_invalid_inputs() {
    let base = sample_fields().into_iter().next().unwrap();

    let mut empty_name = base.clone();
    empty_name.name.clear();
    assert!(empty_name.validate().is_err());

    let mut zero_width = base.clone();
    zero_width.rect.width = 0.0;
    assert!(zero_width.validate().is_err());

    let mut zero_maxlen = base.clone();
    zero_maxlen.kind = FormFieldKind::Text {
        multiline: false,
        password: false,
        max_len: Some(0),
        default_value: None,
    };
    assert!(zero_maxlen.validate().is_err());

    let mut bad_cb_off = base.clone();
    bad_cb_off.kind = FormFieldKind::CheckBox {
        checked: false,
        export_value: "Off".to_owned(),
    };
    assert!(bad_cb_off.validate().is_err());

    let mut bad_border = base.clone();
    bad_border.appearance.border_width_pt = -1.0;
    assert!(bad_border.validate().is_err());

    let mut nan_font = base;
    nan_font.appearance.font_size_pt = f32::NAN;
    assert!(nan_font.validate().is_err());
}

#[test]
fn form_field_hashing_canonicalizes_neg_zero_and_separates_visual_vs_pdf() {
    let resources = ResourceRegistry::default();
    let size = Size {
        width: 612.0,
        height: 792.0,
    };

    let mut f_pos = sample_fields().into_iter().next().unwrap();
    f_pos.rect.x = 0.0;
    f_pos.rect.y = 0.0;
    f_pos.appearance.border_width_pt = 0.0;
    f_pos.appearance.font_size_pt = 0.0;

    let mut f_neg = f_pos.clone();
    f_neg.rect.x = -0.0;
    f_neg.rect.y = -0.0;
    f_neg.appearance.border_width_pt = -0.0;
    f_neg.appearance.font_size_pt = -0.0;

    let p_pos = PageScene::new(0, size, Vec::new(), &resources)
        .unwrap()
        .with_form_fields(vec![f_pos.clone()], &resources)
        .unwrap();
    let p_neg = PageScene::new(0, size, Vec::new(), &resources)
        .unwrap()
        .with_form_fields(vec![f_neg], &resources)
        .unwrap();

    assert_eq!(p_pos.visual_hash, p_neg.visual_hash);
    assert_eq!(p_pos.pdf_hash, p_neg.pdf_hash);

    // Changing PDF-only metadata changes pdf_hash but NOT visual_hash.
    let mut f_meta = f_pos.clone();
    f_meta.name = "renamed_field".to_owned();
    f_meta.tooltip = Some("Different tooltip".to_owned());
    f_meta.flags.read_only = true;
    let p_meta = PageScene::new(0, size, Vec::new(), &resources)
        .unwrap()
        .with_form_fields(vec![f_meta], &resources)
        .unwrap();
    assert_eq!(p_pos.visual_hash, p_meta.visual_hash);
    assert_ne!(p_pos.pdf_hash, p_meta.pdf_hash);

    // Changing visual content changes both visual_hash and pdf_hash.
    let mut f_vis = f_pos;
    f_vis.kind = FormFieldKind::Text {
        multiline: false,
        password: true,
        max_len: Some(64),
        default_value: Some("Secret".to_owned()),
    };
    let p_vis = PageScene::new(0, size, Vec::new(), &resources)
        .unwrap()
        .with_form_fields(vec![f_vis], &resources)
        .unwrap();
    assert_ne!(p_pos.visual_hash, p_vis.visual_hash);
    assert_ne!(p_pos.pdf_hash, p_vis.pdf_hash);
}
