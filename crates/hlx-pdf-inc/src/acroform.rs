//! ISO 32000-2 §12.7 AcroForm widget annotations, `/AcroForm` catalog dictionary, and
//! normal appearance (`/AP /N`) stream generators.

use hlx_scene::{Color, FormField, FormFieldAppearance, FormFieldKind};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::types::AnnotationType;
use pdf_writer::{Chunk, Content, Dict, Filter, Finish, Name, Rect as PdfRect, Ref, Str, TextStr};

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;

/// Default zlib compression level for appearance streams.
const ZLIB_LEVEL: u8 = 6;

/// PDF annotation flag bit for Print (`/F 4`, ISO 32000-2 §12.5.3).
const ANNOT_FLAG_PRINT: i32 = 4;

/// A lowered AcroForm field ready for PDF serialization on a page.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CollectedFormField {
    /// PDF user-space bounding box `[llx, lly, urx, ury]` (bottom-left Y-up).
    pub(crate) pdf_bbox: [f32; 4],
    /// Width in points.
    pub(crate) width: f32,
    /// Height in points.
    pub(crate) height: f32,
    /// Source scene field definition.
    pub(crate) field: FormField,
}

/// Allocated indirect object references for a single widget annotation and its appearance streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WidgetRefs {
    /// Indirect reference to the `/Subtype /Widget` annotation dictionary.
    pub(crate) annot_ref: Ref,
    /// Normal appearance stream reference (`/AP /N`), or the checked-state stream for checkboxes.
    pub(crate) ap_normal_ref: Ref,
    /// Unchecked appearance stream reference (`/AP /N /Off`) for checkboxes only.
    pub(crate) ap_off_ref: Option<Ref>,
}

impl WidgetRefs {
    /// Allocates the required indirect object IDs for `field`.
    pub(crate) fn alloc_for(
        field: &FormField,
        alloc: &mut ObjIdAllocator,
    ) -> Result<Self, PdfError> {
        let annot_ref = alloc.alloc()?;
        let ap_normal_ref = alloc.alloc()?;
        let ap_off_ref = if matches!(field.kind, FormFieldKind::CheckBox { .. }) {
            Some(alloc.alloc()?)
        } else {
            None
        };
        Ok(Self {
            annot_ref,
            ap_normal_ref,
            ap_off_ref,
        })
    }

    /// Returns all allocated object IDs belonging to this widget (annotation + appearance streams).
    pub(crate) fn all_object_ids(&self) -> Vec<i32> {
        let mut ids = vec![self.annot_ref.get(), self.ap_normal_ref.get()];
        if let Some(off_ref) = self.ap_off_ref {
            ids.push(off_ref.get());
        }
        ids
    }
}

/// Converts a slice of scene [`FormField`]s (top-left Y-down) into PDF coordinates (bottom-left Y-up).
pub(crate) fn collect_form_fields(
    fields: &[FormField],
    page_height: f64,
) -> Result<Vec<CollectedFormField>, PdfError> {
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        field.validate()?;
        let llx = canon_f32(field.rect.x);
        let urx = canon_f32(field.rect.x + field.rect.width);
        let lly = canon_f32(page_height - (field.rect.y + field.rect.height));
        let ury = canon_f32(page_height - field.rect.y);
        let width = canon_f32(field.rect.width);
        let height = canon_f32(field.rect.height);
        out.push(CollectedFormField {
            pdf_bbox: [llx, lly, urx, ury],
            width,
            height,
            field: field.clone(),
        });
    }
    Ok(out)
}

/// Writes the shared standard Type1 `/Helvetica` font dictionary used by AcroForm appearances.
pub(crate) fn write_helv_font(chunk: &mut Chunk, font_ref: Ref) {
    let mut font = chunk.indirect(font_ref).dict();
    font.pair(Name(b"Type"), Name(b"Font"));
    font.pair(Name(b"Subtype"), Name(b"Type1"));
    font.pair(Name(b"BaseFont"), Name(b"Helvetica"));
    font.pair(Name(b"Encoding"), Name(b"WinAnsiEncoding"));
    font.finish();
}

/// Writes the `/AcroForm` dictionary entry onto the document `/Catalog` when `fields` is non-empty.
pub(crate) fn write_catalog_acroform(
    catalog: &mut Dict<'_>,
    field_refs: &[Ref],
    helv_font_ref: Ref,
) {
    if field_refs.is_empty() {
        return;
    }
    let mut acro = catalog.insert(Name(b"AcroForm")).dict();
    let mut fields_arr = acro.insert(Name(b"Fields")).array();
    for &r in field_refs {
        fields_arr.item(r);
    }
    fields_arr.finish();
    acro.pair(Name(b"NeedAppearances"), false);
    acro.pair(Name(b"DA"), Str(b"/Helv 0 Tf 0 g"));
    let mut dr = acro.insert(Name(b"DR")).dict();
    let mut fonts = dr.insert(Name(b"Font")).dict();
    fonts.pair(Name(b"Helv"), helv_font_ref);
    fonts.finish();
    dr.finish();
    acro.finish();
}

/// Writes the `/Subtype /Widget` annotation dictionary and its normal appearance stream(s).
///
/// The caller must record each `(obj_ref, byte_offset)` pair via `mark_fn`.
pub(crate) fn write_widget_and_appearances(
    chunk: &mut Chunk,
    refs: &WidgetRefs,
    page_ref: Ref,
    helv_font_ref: Ref,
    collected: &CollectedFormField,
    mut mark_fn: impl FnMut(Ref, usize),
) {
    let field = &collected.field;
    let width = collected.width;
    let height = collected.height;

    // 1. Emit appearance stream(s).
    match &field.kind {
        FormFieldKind::CheckBox { export_value, .. } => {
            let on_bytes = build_checkbox_appearance(width, height, &field.appearance, true);
            let off_bytes = build_checkbox_appearance(width, height, &field.appearance, false);
            mark_fn(refs.ap_normal_ref, chunk.len());
            write_appearance_xobject(chunk, refs.ap_normal_ref, width, height, None, &on_bytes);
            if let Some(off_ref) = refs.ap_off_ref {
                mark_fn(off_ref, chunk.len());
                write_appearance_xobject(chunk, off_ref, width, height, None, &off_bytes);
            }
            let _ = export_value;
        }
        FormFieldKind::Text {
            multiline,
            password,
            default_value,
            ..
        } => {
            let text = default_value.as_deref().unwrap_or("");
            let bytes = build_text_appearance(
                width,
                height,
                &field.appearance,
                text,
                *multiline,
                *password,
            );
            mark_fn(refs.ap_normal_ref, chunk.len());
            write_appearance_xobject(
                chunk,
                refs.ap_normal_ref,
                width,
                height,
                Some(helv_font_ref),
                &bytes,
            );
        }
        FormFieldKind::Choice {
            options,
            selected,
            combo,
            ..
        } => {
            let bytes = build_choice_appearance(
                width,
                height,
                &field.appearance,
                options,
                selected.as_deref(),
                *combo,
            );
            mark_fn(refs.ap_normal_ref, chunk.len());
            write_appearance_xobject(
                chunk,
                refs.ap_normal_ref,
                width,
                height,
                Some(helv_font_ref),
                &bytes,
            );
        }
        FormFieldKind::PushButton { caption } => {
            let bytes =
                build_button_appearance(width, height, &field.appearance, caption.as_deref());
            mark_fn(refs.ap_normal_ref, chunk.len());
            write_appearance_xobject(
                chunk,
                refs.ap_normal_ref,
                width,
                height,
                Some(helv_font_ref),
                &bytes,
            );
        }
    }

    // 2. Emit merged field + widget annotation dictionary.
    mark_fn(refs.annot_ref, chunk.len());
    let mut annot = chunk.annotation(refs.annot_ref);
    annot.subtype(AnnotationType::Widget);
    annot.rect(PdfRect::new(
        collected.pdf_bbox[0],
        collected.pdf_bbox[1],
        collected.pdf_bbox[2],
        collected.pdf_bbox[3],
    ));
    annot.page(page_ref);
    annot.pair(Name(b"F"), ANNOT_FLAG_PRINT);
    annot.pair(Name(b"FT"), Name(field.kind.pdf_ft_name()));
    annot.pair(Name(b"T"), TextStr(&field.name));
    if let Some(tooltip) = &field.tooltip {
        annot.pair(Name(b"TU"), TextStr(tooltip));
    }

    let ff = field.flags.to_pdf_ff(&field.kind);
    if ff != 0 {
        annot.pair(Name(b"Ff"), ff as i32);
    }

    match &field.kind {
        FormFieldKind::Text {
            max_len,
            default_value,
            ..
        } => {
            let da = format_da_string(&field.appearance);
            annot.pair(Name(b"DA"), Str(da.as_bytes()));
            if let Some(max_len) = max_len {
                annot.pair(Name(b"MaxLen"), *max_len as i32);
            }
            if let Some(val) = default_value {
                annot.pair(Name(b"V"), TextStr(val));
                annot.pair(Name(b"DV"), TextStr(val));
            }
        }
        FormFieldKind::CheckBox {
            checked,
            export_value,
        } => {
            let state_name = if *checked {
                export_value.as_bytes()
            } else {
                b"Off"
            };
            annot.pair(Name(b"V"), Name(state_name));
            annot.pair(Name(b"DV"), Name(state_name));
            annot.pair(Name(b"AS"), Name(state_name));
        }
        FormFieldKind::Choice {
            options, selected, ..
        } => {
            let da = format_da_string(&field.appearance);
            annot.pair(Name(b"DA"), Str(da.as_bytes()));
            let mut opt_arr = annot.insert(Name(b"Opt")).array();
            for opt in options {
                opt_arr.item(TextStr(opt));
            }
            opt_arr.finish();
            if let Some(sel) = selected {
                annot.pair(Name(b"V"), TextStr(sel));
                annot.pair(Name(b"DV"), TextStr(sel));
            }
        }
        FormFieldKind::PushButton { .. } => {}
    }

    // Appearance characteristics dictionary (/MK).
    let has_mk = field.appearance.fill_color.is_some()
        || field.appearance.border_color.is_some()
        || matches!(
            &field.kind,
            FormFieldKind::PushButton {
                caption: Some(_),
                ..
            }
        );
    if has_mk {
        let mut mk = annot.insert(Name(b"MK")).dict();
        if let Some(border) = field.appearance.border_color {
            write_mk_color(&mut mk, b"BC", border);
        }
        if let Some(fill) = field.appearance.fill_color {
            write_mk_color(&mut mk, b"BG", fill);
        }
        if let FormFieldKind::PushButton {
            caption: Some(caption),
        } = &field.kind
        {
            mk.pair(Name(b"CA"), TextStr(caption));
        }
        mk.finish();
    }

    // Normal appearance (/AP).
    let mut ap = annot.insert(Name(b"AP")).dict();
    match (&field.kind, refs.ap_off_ref) {
        (FormFieldKind::CheckBox { export_value, .. }, Some(off_ref)) => {
            let mut n = ap.insert(Name(b"N")).dict();
            n.pair(Name(export_value.as_bytes()), refs.ap_normal_ref);
            n.pair(Name(b"Off"), off_ref);
            n.finish();
        }
        _ => {
            ap.pair(Name(b"N"), refs.ap_normal_ref);
        }
    }
    ap.finish();

    annot.finish();
}

fn write_appearance_xobject(
    chunk: &mut Chunk,
    obj_ref: Ref,
    width: f32,
    height: f32,
    helv_font_ref: Option<Ref>,
    raw_content: &[u8],
) {
    let compressed = compress_to_vec_zlib(raw_content, ZLIB_LEVEL);
    let mut form = chunk.form_xobject(obj_ref, &compressed);
    form.filter(Filter::FlateDecode);
    form.bbox(PdfRect::new(0.0, 0.0, width, height));
    if let Some(font_ref) = helv_font_ref {
        let mut resources = form.resources();
        let mut fonts = resources.insert(Name(b"Font")).dict();
        fonts.pair(Name(b"Helv"), font_ref);
        fonts.finish();
        resources.finish();
    }
    form.finish();
}

fn format_da_string(appearance: &FormFieldAppearance) -> String {
    let size = canon_f32(f64::from(appearance.font_size_pt));
    let color_op = match appearance.text_color {
        Color::Gray(g) => format!("{} g", canon_f32(f64::from(g))),
        Color::Rgba8 { r, g, b, .. } => format!(
            "{:.4} {:.4} {:.4} rg",
            canon_f32(f64::from(r) / 255.0),
            canon_f32(f64::from(g) / 255.0),
            canon_f32(f64::from(b) / 255.0),
        ),
        Color::Cmyk { c, m, y, k } => format!(
            "{:.4} {:.4} {:.4} {:.4} k",
            canon_f32(f64::from(c)),
            canon_f32(f64::from(m)),
            canon_f32(f64::from(y)),
            canon_f32(f64::from(k)),
        ),
    };
    format!("/Helv {size} Tf {color_op}")
}

fn write_mk_color(mk: &mut Dict<'_>, key: &[u8], color: Color) {
    let mut arr = mk.insert(Name(key)).array();
    match color {
        Color::Gray(g) => {
            arr.item(canon_f32(f64::from(g)));
        }
        Color::Rgba8 { r, g, b, .. } => {
            arr.item(canon_f32(f64::from(r) / 255.0));
            arr.item(canon_f32(f64::from(g) / 255.0));
            arr.item(canon_f32(f64::from(b) / 255.0));
        }
        Color::Cmyk { c, m, y, k } => {
            arr.item(canon_f32(f64::from(c)));
            arr.item(canon_f32(f64::from(m)));
            arr.item(canon_f32(f64::from(y)));
            arr.item(canon_f32(f64::from(k)));
        }
    }
    arr.finish();
}

fn set_fill_color(content: &mut Content, color: Color) {
    match color {
        Color::Gray(g) => {
            content.set_fill_gray(canon_f32(f64::from(g)));
        }
        Color::Rgba8 { r, g, b, .. } => {
            content.set_fill_rgb(
                canon_f32(f64::from(r) / 255.0),
                canon_f32(f64::from(g) / 255.0),
                canon_f32(f64::from(b) / 255.0),
            );
        }
        Color::Cmyk { c, m, y, k } => {
            content.set_fill_cmyk(
                canon_f32(f64::from(c)),
                canon_f32(f64::from(m)),
                canon_f32(f64::from(y)),
                canon_f32(f64::from(k)),
            );
        }
    }
}

fn set_stroke_color(content: &mut Content, color: Color) {
    match color {
        Color::Gray(g) => {
            content.set_stroke_gray(canon_f32(f64::from(g)));
        }
        Color::Rgba8 { r, g, b, .. } => {
            content.set_stroke_rgb(
                canon_f32(f64::from(r) / 255.0),
                canon_f32(f64::from(g) / 255.0),
                canon_f32(f64::from(b) / 255.0),
            );
        }
        Color::Cmyk { c, m, y, k } => {
            content.set_stroke_cmyk(
                canon_f32(f64::from(c)),
                canon_f32(f64::from(m)),
                canon_f32(f64::from(y)),
                canon_f32(f64::from(k)),
            );
        }
    }
}

fn draw_box(
    content: &mut Content,
    width: f32,
    height: f32,
    appearance: &FormFieldAppearance,
    default_fill: Option<Color>,
) {
    let fill = appearance.fill_color.or(default_fill);
    if let Some(fill_color) = fill {
        content.save_state();
        set_fill_color(content, fill_color);
        content.rect(0.0, 0.0, width, height);
        content.fill_nonzero();
        content.restore_state();
    }
    let bw = canon_f32(appearance.border_width_pt);
    if let Some(border_color) = appearance.border_color
        && bw > 0.0
    {
        let inset = bw * 0.5;
        let iw = (width - bw).max(0.0);
        let ih = (height - bw).max(0.0);
        content.save_state();
        set_stroke_color(content, border_color);
        content.set_line_width(bw);
        content.rect(inset, inset, iw, ih);
        content.stroke();
        content.restore_state();
    }
}

fn effective_font_size(appearance: &FormFieldAppearance, height: f32) -> f32 {
    if appearance.font_size_pt > 0.0 {
        canon_f32(f64::from(appearance.font_size_pt))
    } else {
        canon_f32((f64::from(height) * 0.6).clamp(4.0, 12.0))
    }
}

fn encode_win_ansi_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
            out.push(code as u8);
        } else {
            out.push(b'?');
        }
    }
    out
}

fn draw_text_line(content: &mut Content, x: f32, y: f32, font_size: f32, color: Color, text: &str) {
    if text.is_empty() {
        return;
    }
    content.begin_text();
    content.set_font(Name(b"Helv"), font_size);
    set_fill_color(content, color);
    content.next_line(x, y);
    content.show(Str(&encode_win_ansi_bytes(text)));
    content.end_text();
}

fn build_text_appearance(
    width: f32,
    height: f32,
    appearance: &FormFieldAppearance,
    text: &str,
    multiline: bool,
    password: bool,
) -> Vec<u8> {
    let mut content = Content::new();
    draw_box(
        &mut content,
        width,
        height,
        appearance,
        Some(Color::Gray(1.0)),
    );

    let display: String = if password {
        "*".repeat(text.chars().count())
    } else {
        text.to_owned()
    };

    if !display.is_empty() {
        let pad = canon_f32(appearance.border_width_pt.max(1.0) + 1.5);
        let clip_w = (width - 2.0 * pad).max(0.0);
        let clip_h = (height - 2.0 * pad).max(0.0);
        let font_size = effective_font_size(appearance, height);

        content.save_state();
        content.rect(pad, pad, clip_w, clip_h);
        content.clip_nonzero();
        content.end_path();

        if multiline {
            let line_h = font_size * 1.2;
            let mut y = height - pad - font_size;
            for line in display.lines() {
                draw_text_line(&mut content, pad, y, font_size, appearance.text_color, line);
                y -= line_h;
                if y + font_size < 0.0 {
                    break;
                }
            }
        } else {
            let y = canon_f32(f64::from((height - font_size * 0.72) * 0.5));
            draw_text_line(
                &mut content,
                pad,
                y,
                font_size,
                appearance.text_color,
                &display,
            );
        }

        content.restore_state();
    }

    content.finish().to_vec()
}

fn build_checkbox_appearance(
    width: f32,
    height: f32,
    appearance: &FormFieldAppearance,
    checked: bool,
) -> Vec<u8> {
    let mut content = Content::new();
    draw_box(
        &mut content,
        width,
        height,
        appearance,
        Some(Color::Gray(1.0)),
    );

    if checked {
        let stroke_w = canon_f32((f64::from(width.min(height)) * 0.14).max(0.8));
        content.save_state();
        set_stroke_color(&mut content, appearance.text_color);
        content.set_line_width(stroke_w);
        content.move_to(width * 0.2, height * 0.48);
        content.line_to(width * 0.42, height * 0.24);
        content.line_to(width * 0.8, height * 0.76);
        content.stroke();
        content.restore_state();
    }

    content.finish().to_vec()
}

fn build_choice_appearance(
    width: f32,
    height: f32,
    appearance: &FormFieldAppearance,
    options: &[String],
    selected: Option<&str>,
    combo: bool,
) -> Vec<u8> {
    let mut content = Content::new();
    draw_box(
        &mut content,
        width,
        height,
        appearance,
        Some(Color::Gray(1.0)),
    );

    let pad = canon_f32(appearance.border_width_pt.max(1.0) + 1.5);
    let font_size = effective_font_size(appearance, height);

    if combo {
        let arrow_box_w = height.min(width * 0.35);
        let arrow_x = (width - arrow_box_w).max(0.0);

        // Draw subtle dropdown button background and downward triangle.
        content.save_state();
        content.set_fill_gray(0.88);
        content.rect(arrow_x, 0.0, arrow_box_w, height);
        content.fill_nonzero();
        set_fill_color(&mut content, appearance.text_color);
        let cx = arrow_x + arrow_box_w * 0.5;
        let cy = height * 0.5;
        let dx = arrow_box_w * 0.22;
        let dy = height * 0.14;
        content.move_to(cx - dx, cy + dy);
        content.line_to(cx + dx, cy + dy);
        content.line_to(cx, cy - dy);
        content.close_path();
        content.fill_nonzero();
        content.restore_state();

        if let Some(sel) = selected {
            let clip_w = (arrow_x - pad).max(0.0);
            let clip_h = (height - 2.0 * pad).max(0.0);
            let y = canon_f32(f64::from((height - font_size * 0.72) * 0.5));
            content.save_state();
            content.rect(pad, pad, clip_w, clip_h);
            content.clip_nonzero();
            content.end_path();
            draw_text_line(&mut content, pad, y, font_size, appearance.text_color, sel);
            content.restore_state();
        }
    } else {
        // List box: stack options top-to-bottom and highlight the selected option.
        let line_h = (font_size * 1.25).max(1.0);
        let clip_w = (width - 2.0 * pad).max(0.0);
        let clip_h = (height - 2.0 * pad).max(0.0);
        content.save_state();
        content.rect(pad, pad, clip_w, clip_h);
        content.clip_nonzero();
        content.end_path();

        let mut row_top = height - pad;
        for opt in options {
            let row_bottom = row_top - line_h;
            if selected == Some(opt.as_str()) {
                content.save_state();
                content.set_fill_rgb(0.82, 0.89, 0.98);
                content.rect(pad, row_bottom, clip_w, line_h);
                content.fill_nonzero();
                content.restore_state();
            }
            let text_y = row_bottom + (line_h - font_size * 0.72) * 0.5;
            draw_text_line(
                &mut content,
                pad,
                text_y,
                font_size,
                appearance.text_color,
                opt,
            );
            row_top = row_bottom;
            if row_top < 0.0 {
                break;
            }
        }

        content.restore_state();
    }

    content.finish().to_vec()
}

fn build_button_appearance(
    width: f32,
    height: f32,
    appearance: &FormFieldAppearance,
    caption: Option<&str>,
) -> Vec<u8> {
    let mut content = Content::new();
    draw_box(
        &mut content,
        width,
        height,
        appearance,
        Some(Color::Gray(0.9)),
    );

    if let Some(label) = caption
        && !label.is_empty()
    {
        let font_size = effective_font_size(appearance, height);
        // Approximate Helvetica average glyph width (~0.52 em) to center deterministically.
        let est_text_w = label.chars().count() as f32 * font_size * 0.52;
        let x = ((width - est_text_w) * 0.5).max(2.0);
        let y = canon_f32(f64::from((height - font_size * 0.72) * 0.5));
        content.save_state();
        content.rect(1.0, 1.0, (width - 2.0).max(0.0), (height - 2.0).max(0.0));
        content.clip_nonzero();
        content.end_path();
        draw_text_line(&mut content, x, y, font_size, appearance.text_color, label);
        content.restore_state();
    }

    content.finish().to_vec()
}

#[inline]
fn canon_f32(value: f64) -> f32 {
    let f = value as f32;
    if f == 0.0 { 0.0 } else { f }
}
