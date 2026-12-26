#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use hlx_backend::{FontSlot, builtin_font_bytes};
use hlx_engine::{
    CompactionPolicy, ContentHash, EngineConfig, EngineEvent, HotLatexEngine, PdfVersion,
};
use hlx_pdf_inc::IncrementalPdfSession;
use hlx_render::{IncrementalPdfRenderer, RenderConfig};
use hlx_scene::{DocumentScene, diff_documents};
use hlx_spatial::DocumentSpatialIndex;

const MAX_PATCH_BYTES: usize = 15_360;
const BENCH_RESET_REVISIONS: u64 = 500;

fn build_n_page_document(pages: u32, target_page: u32, token: &str) -> String {
    let mut doc = String::with_capacity((pages as usize) * 512);
    doc.push_str("\\documentclass[10pt]{article}\n");
    doc.push_str("\\usepackage{amsmath,geometry}\n");
    doc.push_str("\\geometry{letterpaper,margin=1in}\n");
    doc.push_str("\\begin{document}\n");
    for page in 1..=pages {
        if page > 1 {
            doc.push_str("\\newpage\n");
        }
        doc.push_str(&format!(
            "\\section{{Section {page}}}\\label{{sec:p{page}}}\n"
        ));
        if page == target_page {
            doc.push_str(&format!(
                "Page {page} opening paragraph containing {token} for incremental hot-reload benchmarks.\n\n"
            ));
        } else {
            doc.push_str(&format!(
                "Page {page} opening paragraph with marker PAGE_{page:03}_MARKER for document realism.\n\n"
            ));
        }
        for p in 1..=3 {
            doc.push_str(&format!(
                "Supporting paragraph {p} on page {page} keeps layout, spatial indexing, and PDF page trees realistically sized.\n\n"
            ));
        }
    }
    doc.push_str("\\end{document}\n");
    doc
}

fn no_compaction_config() -> EngineConfig {
    EngineConfig {
        compaction_policy: CompactionPolicy {
            max_revisions: 0,
            max_dead_byte_ratio: 0.0,
        },
        doc_seed: Some([11u8; 16]),
        ..EngineConfig::default()
    }
}

fn new_session_with_builtins() -> IncrementalPdfSession {
    let mut session = IncrementalPdfSession::new(PdfVersion::Pdf20, [22u8; 16]);
    for slot in FontSlot::ALL {
        let bytes = builtin_font_bytes(slot);
        let hash = ContentHash::hash_bytes(&bytes);
        session.provide_font_bytes(hash, bytes.to_vec());
    }
    session
}

fn line_col_of(text: &str, byte_offset: usize) -> (u32, u32) {
    let mut line = 0u32;
    let mut col = 0u32;
    for b in &text.as_bytes()[..byte_offset] {
        if *b == b'\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

fn build_scene_pair(pages: u32, target_page: u32) -> (DocumentScene, DocumentScene) {
    let src_a = build_n_page_document(pages, target_page, "BENCH_TOKEN_ALPHA");
    let src_b = build_n_page_document(pages, target_page, "BENCH_TOKEN_BRAVO");

    let mut engine_a = HotLatexEngine::new(no_compaction_config()).unwrap();
    engine_a
        .mount_file("main.tex", src_a.as_bytes().to_vec())
        .unwrap();
    let _ = engine_a.open_root("main.tex").unwrap();
    let doc_a = engine_a.current_document().unwrap().clone();

    let mut engine_b = HotLatexEngine::new(no_compaction_config()).unwrap();
    engine_b
        .mount_file("main.tex", src_b.as_bytes().to_vec())
        .unwrap();
    let _ = engine_b.open_root("main.tex").unwrap();
    let doc_b = engine_b.current_document().unwrap().clone();

    (doc_a, doc_b)
}

fn bench_hot_reload_50_pages(c: &mut Criterion) {
    let mut group = c.benchmark_group("hot_reload_50_pages");

    let src_cold = build_n_page_document(50, 40, "PAGE_40_TOKEN_A");
    group.sample_size(10);
    group.bench_function("cold_compile_50_pages", |b| {
        b.iter(|| {
            let mut engine = HotLatexEngine::new(no_compaction_config()).unwrap();
            engine
                .mount_file("main.tex", src_cold.as_bytes().to_vec())
                .unwrap();
            let init = engine.open_root("main.tex").unwrap();
            std::hint::black_box(init.pdf_bytes.len())
        });
    });

    group.sample_size(30);
    let token_a = "PAGE_40_TOKEN_A";
    let token_b = "PAGE_40_TOKEN_B";
    let setup_engine = || {
        let mut engine = HotLatexEngine::new(no_compaction_config()).unwrap();
        let file_id = engine
            .mount_file("main.tex", src_cold.as_bytes().to_vec())
            .unwrap();
        let _ = engine.open_root("main.tex").unwrap();
        engine.set_viewport(39..=39);
        let offset = src_cold.find(token_a).unwrap();
        (engine, file_id, offset)
    };

    // Sanity check patch size before benchmarking.
    {
        let (mut eng, fid, off) = setup_engine();
        let _ = eng
            .apply_edit(fid, off..off + token_a.len(), token_b)
            .unwrap();
        let patch = eng.compile_viewport_now().unwrap().unwrap();
        assert!(
            patch.appended_bytes.len() < MAX_PATCH_BYTES,
            "50-page patch exceeded 15 KB budget: {} bytes",
            patch.appended_bytes.len()
        );
    }

    group.bench_function("warm_keystroke_page_40", |b| {
        let (mut engine, mut file_id, mut offset) = setup_engine();
        let mut use_b = true;
        b.iter_custom(|iters| {
            let mut total = Duration::ZERO;
            for _ in 0..iters {
                if engine.revision_count() >= BENCH_RESET_REVISIONS {
                    (engine, file_id, offset) = setup_engine();
                    use_b = true;
                }
                let repl = if use_b { token_b } else { token_a };
                use_b = !use_b;

                let t0 = Instant::now();
                let _ = engine
                    .apply_edit(file_id, offset..offset + token_a.len(), repl)
                    .unwrap();
                let patch = engine.compile_viewport_now().unwrap().unwrap();
                total += t0.elapsed();
                assert!(patch.appended_bytes.len() < MAX_PATCH_BYTES);
                std::hint::black_box(patch.appended_bytes.len());
            }
            total
        });
    });

    group.finish();
}

fn bench_incremental_pdf_100_pages(c: &mut Criterion) {
    let mut group = c.benchmark_group("incremental_pdf_100_pages");
    let (doc_a, doc_b) = build_scene_pair(100, 80);
    assert_eq!(doc_a.pages.len(), 100);
    assert_eq!(doc_b.pages.len(), 100);

    let diff_ab = diff_documents(&doc_a, &doc_b);
    let diff_ba = diff_documents(&doc_b, &doc_a);

    // Measure and assert single-paragraph incremental patch byte budget.
    let patch_bytes_len = {
        let mut session = new_session_with_builtins();
        let _ = session.initialize(&doc_a, &doc_a.resources).unwrap();
        let patch = session
            .apply_diff(&diff_ab, &doc_b, &doc_b.resources)
            .unwrap()
            .unwrap();
        let len = patch.appended_bytes.len();
        eprintln!("incremental_pdf_100_pages single-paragraph patch size: {len} bytes");
        assert!(
            len < MAX_PATCH_BYTES,
            "100-page single-paragraph patch exceeded 15 KB budget: {len} bytes"
        );
        len
    };

    group.throughput(Throughput::Bytes(patch_bytes_len as u64));
    group.sample_size(50);
    group.bench_function("apply_diff_100_pages", |b| {
        let mut session = new_session_with_builtins();
        let _ = session.initialize(&doc_a, &doc_a.resources).unwrap();
        let mut to_b = true;
        b.iter_custom(|iters| {
            let mut total = Duration::ZERO;
            for _ in 0..iters {
                if session.revision_count() >= BENCH_RESET_REVISIONS {
                    session = new_session_with_builtins();
                    let _ = session.initialize(&doc_a, &doc_a.resources).unwrap();
                    to_b = true;
                }
                let (diff, target) = if to_b {
                    (&diff_ab, &doc_b)
                } else {
                    (&diff_ba, &doc_a)
                };
                to_b = !to_b;

                let t0 = Instant::now();
                let patch = session
                    .apply_diff(diff, target, &target.resources)
                    .unwrap()
                    .unwrap();
                total += t0.elapsed();
                std::hint::black_box(patch.appended_bytes.len());
            }
            total
        });
    });

    group.sample_size(10);
    group.bench_function("full_initialize_100_pages", |b| {
        b.iter(|| {
            let mut session = new_session_with_builtins();
            let init = session.initialize(&doc_a, &doc_a.resources).unwrap();
            std::hint::black_box(init.appended_bytes.len())
        });
    });

    group.finish();
}

fn bench_spatial_sync(c: &mut Criterion) {
    let mut group = c.benchmark_group("spatial_sync");

    let src = build_n_page_document(50, 40, "SPATIAL_SYNC_TOKEN");
    let mut engine = HotLatexEngine::new(no_compaction_config()).unwrap();
    let file_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let _ = engine.open_root("main.tex").unwrap();

    let doc = engine.current_document().unwrap().clone();
    let page_39 = doc.pages[39].clone();
    let mut spatial_index = DocumentSpatialIndex::from_pages(&doc.pages).unwrap();

    let offset = src.find("SPATIAL_SYNC_TOKEN").unwrap();
    let (line, col) = line_col_of(&src, offset);
    let locs = engine.forward_sync(file_id, line, col);
    assert!(
        !locs.is_empty(),
        "forward_sync must locate token on page 40"
    );
    let target = locs[0];
    let cx = target.rect.x + target.rect.width * 0.5;
    let cy = target.rect.y + target.rect.height * 0.5;
    assert!(
        engine
            .backward_sync(target.page_index, cx, cy, 12.0)
            .is_some(),
        "backward_sync must hit forward-synced location"
    );

    group.bench_function("page_rtree_rebuild", |b| {
        b.iter(|| {
            spatial_index.update_page(&page_39).unwrap();
            std::hint::black_box(spatial_index.page_count())
        });
    });

    group.bench_function("forward_sync", |b| {
        b.iter(|| std::hint::black_box(engine.forward_sync(file_id, line, col)));
    });

    group.bench_function("backward_sync", |b| {
        b.iter(|| std::hint::black_box(engine.backward_sync(target.page_index, cx, cy, 12.0)));
    });

    group.finish();
}

fn bench_incremental_rasterization(c: &mut Criterion) {
    let mut group = c.benchmark_group("incremental_rasterization");
    let dpi = 144.0f32;
    let token_a = "RASTER_TOKEN_ALPHA";
    let token_b = "RASTER_TOKEN_BRAVO";
    let src = build_n_page_document(4, 2, token_a);

    let mut engine = HotLatexEngine::new(no_compaction_config()).unwrap();
    let file_id = engine
        .mount_file("main.tex", src.as_bytes().to_vec())
        .unwrap();
    let init = engine.open_root("main.tex").unwrap();
    engine.set_viewport(1..=1);
    let offset = src.find(token_a).unwrap();

    // Produce alternating revisions A and B on page 2 (page_index = 1).
    let pdf_a: Arc<[u8]> = Arc::from(init.pdf_bytes);
    let _ = engine
        .apply_edit(file_id, offset..offset + token_a.len(), token_b)
        .unwrap();
    let _ = engine.compile_viewport_now().unwrap();
    let dirty_rects = engine
        .poll_events()
        .into_iter()
        .find_map(|ev| match ev {
            EngineEvent::ViewportUpdated { dirty_rects, .. } => Some(dirty_rects),
            _ => None,
        })
        .unwrap();
    let pdf_b: Arc<[u8]> = Arc::from(engine.current_pdf_bytes());

    let mut renderer = IncrementalPdfRenderer::new(RenderConfig {
        default_dpi: dpi,
        ..RenderConfig::default()
    })
    .unwrap();
    renderer.load_pdf(Arc::clone(&pdf_a)).unwrap();
    // Warm all clean tiles on page 1.
    let _ = renderer.stitch_page(1).unwrap();

    group.sample_size(20);
    group.bench_function("dirty_tiles_only", |b| {
        let mut to_b = true;
        b.iter(|| {
            let next_pdf = if to_b {
                Arc::clone(&pdf_b)
            } else {
                Arc::clone(&pdf_a)
            };
            to_b = !to_b;
            let keys = renderer.apply_invalidation(next_pdf, &dirty_rects).unwrap();
            let tiles = renderer.render_tiles(&keys).unwrap();
            std::hint::black_box(tiles.len())
        });
    });

    group.bench_function("full_page_rasterize", |b| {
        b.iter(|| {
            let pixmap = renderer.render_page(1, dpi).unwrap();
            std::hint::black_box(pixmap.pixels.len())
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_hot_reload_50_pages,
    bench_incremental_pdf_100_pages,
    bench_spatial_sync,
    bench_incremental_rasterization
);
criterion_main!(benches);
