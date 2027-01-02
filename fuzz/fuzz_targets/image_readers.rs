#![no_main]

use hlx_pdf_inc::{IncrementalPdfSession, PdfVersion};
use hlx_scene::{
    ContentHash, DocumentProperties, DocumentScene, ImageDescriptor, ImageFormat, ImageItem,
    ItemId, PageScene, Rect, ResourceRegistry, SceneItem, SceneKind, Size, SpanId, Transform2D,
};
use libfuzzer_sys::fuzz_target;

fn fuzz_pdf_inc_image(format: ImageFormat, data: &[u8]) {
    let mut resources = ResourceRegistry::new();
    let content_hash = ContentHash::hash_bytes(data);
    let Ok(image_id) = resources.register_image(ImageDescriptor {
        format,
        intrinsic_size: Size {
            width: 10.0,
            height: 10.0,
        },
        content_hash,
    }) else {
        return;
    };

    let rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 10.0,
        height: 10.0,
    };
    let item = SceneItem::new(
        ItemId::from_span(SpanId::default(), 0),
        rect,
        SpanId::default(),
        None,
        SceneKind::Image(ImageItem {
            image_id,
            dest_rect: rect,
            transform: Transform2D::IDENTITY,
        }),
    );
    let Ok(item) = item else {
        return;
    };
    let Ok(page) = PageScene::new(0, Size::US_LETTER, vec![item], &resources) else {
        return;
    };
    let doc = DocumentScene {
        resources: resources.clone(),
        pages: vec![page],
        properties: DocumentProperties::default(),
    };
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [0u8; 16]);
    session.provide_image_bytes(content_hash, data);
    let _ = session.initialize(&doc, &doc.resources);
}

fuzz_target!(|data: &[u8]| {
    // Pure-Rust backend header sniffing
    let _ = hlx_backend::parse_image_header(data);

    // TeX backend media bounds probing
    let _ = hlx_backend_tex::probe_png(data);
    let _ = hlx_backend_tex::probe_jpeg(data);
    let _ = hlx_backend_tex::probe_pdf_page_bounds(data, 1, 0);
    let _ = hlx_backend_tex::probe_media(data, "", 0, 1);

    // PDF incremental writer image decoding (PNG, JPEG, PDF Form XObject)
    fuzz_pdf_inc_image(ImageFormat::Png, data);
    fuzz_pdf_inc_image(ImageFormat::Jpeg, data);
    fuzz_pdf_inc_image(ImageFormat::PdfXObject, data);
});
