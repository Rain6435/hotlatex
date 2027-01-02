use std::ffi::{CStr, c_char};
use std::path::Path;
use std::ptr;
use std::slice;
use std::sync::Arc;

use hlx_backend_wasmtex::{ENGINE_DATE, ModuleCache, WasmTexBackend, WasmTexConfig};
use hlx_engine::{
    BackendKind, CompactionPolicy, DocumentMetadata, EngineConfig, EngineEvent, ExportConfig,
    FileId, HotLatexEngine, PdfDate, Rect, TexWorkerConfig,
};
use hlx_render::{IncrementalPdfRenderer, RenderConfig};

use crate::error::{
    HlxStatus, ffi_guard, ffi_guard_val, last_error_ptr, map_engine_error, map_render_error,
};
use crate::tex_files::TexFiles;
use crate::types::{
    HlxBackendKind, HlxByteBuf, HlxDiagnosticList, HlxDiagnosticView, HlxDirtyRect, HlxEngine,
    HlxEngineConfig, HlxExportConfig, HlxLocationList, HlxPatch, HlxPdfDate, HlxPdfLocation,
    HlxPixmap, HlxRect, HlxSourceHit, HlxWasmTexConfig, OwnedDiagnostic,
};

// ---------------------------------------------------------------------------
// Internal pointer & string validation helpers
// ---------------------------------------------------------------------------

unsafe fn require_ref<'a, T>(
    ptr: *const T,
    name: &'static str,
) -> Result<&'a T, (HlxStatus, String)> {
    if ptr.is_null() {
        return Err((HlxStatus::HLX_ERR_NULL_PTR, format!("null pointer: {name}")));
    }
    // SAFETY: Caller guarantees `ptr` is non-null, properly aligned, and valid for `'a`.
    Ok(unsafe { &*ptr })
}

unsafe fn require_mut<'a, T>(
    ptr: *mut T,
    name: &'static str,
) -> Result<&'a mut T, (HlxStatus, String)> {
    if ptr.is_null() {
        return Err((HlxStatus::HLX_ERR_NULL_PTR, format!("null pointer: {name}")));
    }
    // SAFETY: Caller guarantees `ptr` is non-null, aligned, uniquely borrowed, and valid for `'a`.
    Ok(unsafe { &mut *ptr })
}

unsafe fn require_cstr<'a>(
    ptr: *const c_char,
    name: &'static str,
) -> Result<&'a str, (HlxStatus, String)> {
    if ptr.is_null() {
        return Err((HlxStatus::HLX_ERR_NULL_PTR, format!("null pointer: {name}")));
    }
    // SAFETY: Caller guarantees `ptr` points to a valid null-terminated C string.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str().map_err(|err| {
        (
            HlxStatus::HLX_ERR_INVALID_UTF8,
            format!("invalid UTF-8 in {name}: {err}"),
        )
    })
}

unsafe fn optional_cstr(
    ptr: *const c_char,
    name: &'static str,
) -> Result<Option<String>, (HlxStatus, String)> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: Caller guarantees non-null `ptr` points to a valid null-terminated C string.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    let text = cstr.to_str().map_err(|err| {
        (
            HlxStatus::HLX_ERR_INVALID_UTF8,
            format!("invalid UTF-8 in {name}: {err}"),
        )
    })?;
    Ok(Some(text.to_owned()))
}

unsafe fn slice_from_raw<'a>(
    ptr: *const u8,
    len: usize,
    name: &'static str,
) -> Result<&'a [u8], (HlxStatus, String)> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err((
            HlxStatus::HLX_ERR_NULL_PTR,
            format!("null pointer with non-zero len: {name}"),
        ));
    }
    // SAFETY: Caller guarantees `ptr` is valid for reads of `len` bytes for lifetime `'a`.
    Ok(unsafe { slice::from_raw_parts(ptr, len) })
}

fn convert_pdf_date(date: HlxPdfDate) -> Result<PdfDate, (HlxStatus, String)> {
    PdfDate::new(
        date.year,
        date.month,
        date.day,
        date.hour,
        date.minute,
        date.second,
        date.utc_offset_minutes,
    )
    .map_err(|err| (HlxStatus::HLX_ERR_INVALID_ARG, err.to_string()))
}

fn flatten_dirty_rects(dirty_by_page: &[(u32, Vec<Rect>)]) -> Vec<HlxDirtyRect> {
    let mut out = Vec::new();
    for (page_index, rects) in dirty_by_page {
        for &rect in rects {
            out.push(HlxDirtyRect {
                page_index: *page_index,
                rect: rect.into(),
            });
        }
    }
    out
}

fn drain_events_into_render_state(handle: &mut HlxEngine) -> Vec<(u32, Vec<Rect>)> {
    let events = handle.engine.poll_events();
    let mut dirty = Vec::new();
    for event in events {
        match event {
            EngineEvent::ViewportUpdated { dirty_rects, .. }
            | EngineEvent::BackgroundConverged { dirty_rects, .. } => {
                for (page_index, rects) in dirty_rects {
                    if !rects.is_empty() {
                        dirty.push((page_index, rects.clone()));
                        handle.pending_render_dirty.push((page_index, rects));
                    }
                }
            }
            EngineEvent::SessionCompacted { .. } => {
                handle.renderer_needs_full_reload = true;
                handle.pending_render_dirty.clear();
            }
            EngineEvent::DiagnosticsUpdated { .. } => {}
        }
    }
    dirty
}

fn sync_renderer(handle: &mut HlxEngine) -> Result<(), (HlxStatus, String)> {
    let pdf_bytes: Arc<[u8]> = Arc::from(handle.engine.current_pdf_bytes());
    if handle.renderer_needs_full_reload {
        handle
            .renderer
            .load_pdf(pdf_bytes)
            .map_err(map_render_error)?;
        handle.renderer_needs_full_reload = false;
        handle.pending_render_dirty.clear();
    } else if !handle.pending_render_dirty.is_empty() {
        let dirty = std::mem::take(&mut handle.pending_render_dirty);
        handle
            .renderer
            .apply_invalidation(pdf_bytes, &dirty)
            .map_err(map_render_error)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Error & configuration defaults
// ---------------------------------------------------------------------------

/// Returns a null-terminated UTF-8 string describing the last error on the calling thread.
///
/// The returned pointer is owned by `hlx-ffi` thread-local storage and must NOT be freed by the
/// caller. It remains valid until the next `hlx_*` call on the same thread overwrites the error
/// slot. Never returns `NULL`.
#[unsafe(no_mangle)]
pub extern "C" fn hlx_last_error_message() -> *const c_char {
    ffi_guard_val(c"internal panic".as_ptr(), last_error_ptr)
}

/// Returns default values for [`HlxEngineConfig`].
#[unsafe(no_mangle)]
pub extern "C" fn hlx_engine_config_default() -> HlxEngineConfig {
    ffi_guard_val(HlxEngineConfig::default(), HlxEngineConfig::default)
}

/// Returns default values for [`HlxWasmTexConfig`].
#[unsafe(no_mangle)]
pub extern "C" fn hlx_wasmtex_config_default() -> HlxWasmTexConfig {
    ffi_guard_val(HlxWasmTexConfig::default(), HlxWasmTexConfig::default)
}

/// Returns default values for [`HlxExportConfig`].
#[unsafe(no_mangle)]
pub extern "C" fn hlx_export_config_default() -> HlxExportConfig {
    ffi_guard_val(HlxExportConfig::default(), HlxExportConfig::default)
}

// ---------------------------------------------------------------------------
// Engine lifecycle
// ---------------------------------------------------------------------------

unsafe fn convert_engine_config(
    config: *const HlxEngineConfig,
) -> (EngineConfig, RenderConfig, HlxBackendKind) {
    if config.is_null() {
        (
            EngineConfig::default(),
            RenderConfig::default(),
            HlxBackendKind::HLX_BACKEND_RUST_INCREMENTAL,
        )
    } else {
        // SAFETY: `config` was checked non-null; caller provides a valid `HlxEngineConfig`.
        let c = unsafe { &*config };
        let backend_kind = match c.backend_kind {
            HlxBackendKind::HLX_BACKEND_RUST_INCREMENTAL => BackendKind::RustIncremental,
            HlxBackendKind::HLX_BACKEND_CHECKPOINTED_TEX => {
                BackendKind::CheckpointedTex(TexWorkerConfig::default())
            }
            HlxBackendKind::HLX_BACKEND_WASM_TEX => BackendKind::RustIncremental,
        };
        let eng = EngineConfig {
            backend_kind,
            pdf_version: c.pdf_version.into(),
            compaction_policy: CompactionPolicy {
                max_revisions: c.max_revisions,
                max_dead_byte_ratio: c.max_dead_byte_ratio,
            },
            dirty_rect_padding_pt: c.dirty_rect_padding_pt,
            doc_seed: c.has_doc_seed.then_some(c.doc_seed),
            enable_background_worker: false,
            ..EngineConfig::default()
        };
        let ren = RenderConfig {
            tile_size_px: c.render_tile_size_px,
            cache_budget_bytes: c.render_cache_budget_bytes,
            ..RenderConfig::default()
        };
        (eng, ren, c.backend_kind)
    }
}

#[allow(clippy::too_many_arguments)]
fn create_wasmtex_engine(
    eng_cfg: EngineConfig,
    render_cfg: RenderConfig,
    tex_dir: Option<String>,
    url: Option<String>,
    cache_dir: Option<String>,
    has_date: bool,
    date: u64,
    use_module_cache: bool,
) -> Result<HlxEngine, (HlxStatus, String)> {
    let mut wasmtex_cfg = match tex_dir {
        Some(dir) => {
            if dir.is_empty() {
                return Err((
                    HlxStatus::HLX_ERR_INVALID_ARG,
                    "tex_dir must not be empty".to_owned(),
                ));
            }
            let path = Path::new(&dir);
            if !path.exists() {
                return Err((
                    HlxStatus::HLX_ERR_VFS,
                    format!("TeX bundle directory does not exist: {dir}"),
                ));
            }
            if !path.is_dir() {
                return Err((
                    HlxStatus::HLX_ERR_INVALID_ARG,
                    format!("tex_dir is not a directory: {dir}"),
                ));
            }
            WasmTexConfig::new(dir)
        }
        None => {
            if url.as_deref() == Some("") {
                return Err((
                    HlxStatus::HLX_ERR_INVALID_ARG,
                    "url must not be empty".to_owned(),
                ));
            }
            if cache_dir.as_deref() == Some("") {
                return Err((
                    HlxStatus::HLX_ERR_INVALID_ARG,
                    "cache_dir must not be empty".to_owned(),
                ));
            }
            let files = TexFiles::from_options(url.as_deref(), cache_dir.as_deref().map(Path::new))
                .map_err(|msg| (HlxStatus::HLX_ERR_INVALID_ARG, msg))?;
            WasmTexConfig::with_bundle(Arc::new(files))
        }
    };
    wasmtex_cfg.date = if has_date { date } else { ENGINE_DATE };
    wasmtex_cfg.module_cache = if use_module_cache {
        ModuleCache::User
    } else {
        ModuleCache::Off
    };

    let backend = WasmTexBackend::new(wasmtex_cfg)
        .map_err(|err| (HlxStatus::HLX_ERR_COMPILE, err.to_string()))?;
    let engine =
        HotLatexEngine::with_backend(eng_cfg, Box::new(backend)).map_err(map_engine_error)?;
    let renderer = IncrementalPdfRenderer::new(render_cfg).map_err(map_render_error)?;
    Ok(HlxEngine {
        engine,
        renderer,
        renderer_needs_full_reload: false,
        pending_render_dirty: Vec::new(),
        has_document: false,
    })
}

/// Creates a new `HlxEngine` instance and stores its owning handle in `*out_engine`.
///
/// If `config` is `NULL`, default engine and renderer settings are used. When
/// `config->backend_kind` is `HLX_BACKEND_WASM_TEX`, creates a full LaTeX engine using
/// on-demand downloads with default settings (see [`hlx_engine_new_wasmtex`] for explicit
/// folder, URL, cache, date, or module-cache configuration).
///
/// On success, the caller owns `*out_engine` and must release it with [`hlx_engine_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_engine_new(
    config: *const HlxEngineConfig,
    out_engine: *mut *mut HlxEngine,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_engine.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_engine = ptr::null_mut() };
        }
        // SAFETY: `require_mut` checks for null before dereferencing.
        let out = unsafe { require_mut(out_engine, "out_engine")? };
        // SAFETY: `convert_engine_config` handles null and caller guarantees valid non-null config.
        let (eng_cfg, render_cfg, kind) = unsafe { convert_engine_config(config) };

        let handle = if kind == HlxBackendKind::HLX_BACKEND_WASM_TEX {
            create_wasmtex_engine(eng_cfg, render_cfg, None, None, None, false, 0, true)?
        } else {
            let engine = HotLatexEngine::new(eng_cfg).map_err(map_engine_error)?;
            let renderer = IncrementalPdfRenderer::new(render_cfg).map_err(map_render_error)?;
            HlxEngine {
                engine,
                renderer,
                renderer_needs_full_reload: false,
                pending_render_dirty: Vec::new(),
                has_document: false,
            }
        };
        *out = Box::into_raw(Box::new(handle));
        Ok(())
    })
}

/// Creates a new `HlxEngine` backed by full LaTeX in WebAssembly (pdfTeX, XeTeX, and LuaHBTeX
/// run via Wasmtime) and stores its owning handle in `*out_engine`.
///
/// If `engine_config` is `NULL`, default engine and renderer settings are used.
/// If `wasmtex_config` is `NULL`, files are downloaded on demand using `HLX_TEX_URL` (or the
/// built-in default URL) and cached in `HLX_TEX_CACHE` (or the user cache directory), with
/// module caching enabled and the deterministic default `ENGINE_DATE`.
///
/// Returns `HLX_ERR_VFS` if `tex_dir` does not exist, `HLX_ERR_INVALID_ARG` if `tex_dir` is
/// empty or not a directory (or `url`/`cache_dir` is empty), and `HLX_ERR_COMPILE` if the TeX
/// bundle files are missing, corrupt, or rejected by Wasmtime.
///
/// On success, the caller owns `*out_engine` and must release it with [`hlx_engine_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_engine_new_wasmtex(
    engine_config: *const HlxEngineConfig,
    wasmtex_config: *const HlxWasmTexConfig,
    out_engine: *mut *mut HlxEngine,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_engine.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_engine = ptr::null_mut() };
        }
        // SAFETY: `require_mut` checks for null before dereferencing.
        let out = unsafe { require_mut(out_engine, "out_engine")? };
        // SAFETY: `convert_engine_config` handles null and caller guarantees valid non-null config.
        let (eng_cfg, render_cfg, _) = unsafe { convert_engine_config(engine_config) };

        let wt = if wasmtex_config.is_null() {
            HlxWasmTexConfig::default()
        } else {
            // SAFETY: Checked non-null; caller provides a valid `HlxWasmTexConfig`.
            unsafe { *wasmtex_config }
        };

        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let tex_dir = unsafe { optional_cstr(wt.tex_dir, "wasmtex_config.tex_dir")? };
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let url = unsafe { optional_cstr(wt.url, "wasmtex_config.url")? };
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let cache_dir = unsafe { optional_cstr(wt.cache_dir, "wasmtex_config.cache_dir")? };

        let handle = create_wasmtex_engine(
            eng_cfg,
            render_cfg,
            tex_dir,
            url,
            cache_dir,
            wt.has_date,
            wt.date,
            wt.use_module_cache,
        )?;
        *out = Box::into_raw(Box::new(handle));
        Ok(())
    })
}

/// Frees an `HlxEngine` handle created by [`hlx_engine_new`].
///
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_engine_free(engine: *mut HlxEngine) {
    ffi_guard_val((), || {
        if !engine.is_null() {
            // SAFETY: `engine` was allocated via `Box::into_raw` by `hlx_engine_new`.
            unsafe {
                drop(Box::from_raw(engine));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// VFS & Editing
// ---------------------------------------------------------------------------

/// Mounts or updates a file in the engine's virtual filesystem and writes its `FileId` to
/// `*out_file_id`.
///
/// `path` must be a valid null-terminated UTF-8 string. `data` may be `NULL` only when `len == 0`.
/// The engine copies `data` internally, so the caller retains ownership of the input buffer.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_mount_file(
    engine: *mut HlxEngine,
    path: *const c_char,
    data: *const u8,
    len: usize,
    out_file_id: *mut u32,
) -> HlxStatus {
    ffi_guard(|| {
        // SAFETY: Helpers validate pointers for null and UTF-8 before dereferencing.
        let handle = unsafe { require_mut(engine, "engine")? };
        // SAFETY: Helpers validate pointers for null and UTF-8 before dereferencing.
        let path_str = unsafe { require_cstr(path, "path")? };
        // SAFETY: Helpers validate pointers for null and `len == 0` when `data` is null.
        let bytes = unsafe { slice_from_raw(data, len, "data")? };
        // SAFETY: Helper validates `out_file_id` is non-null.
        let out_id = unsafe { require_mut(out_file_id, "out_file_id")? };

        let file_id = handle
            .engine
            .mount_file(path_str, bytes.to_vec())
            .map_err(map_engine_error)?;
        *out_id = file_id.as_u32();
        Ok(())
    })
}

/// Opens `root_path` as the root document, performs the initial compile (Revision 0), and stores
/// the complete Revision 0 PDF bytes in `*out_initial_pdf`.
///
/// On success, the caller owns `*out_initial_pdf` and must free it with [`hlx_byte_buf_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_open_root(
    engine: *mut HlxEngine,
    root_path: *const c_char,
    out_initial_pdf: *mut *mut HlxByteBuf,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_initial_pdf.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_initial_pdf = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null and UTF-8 before dereferencing.
        let handle = unsafe { require_mut(engine, "engine")? };
        // SAFETY: Helpers validate pointers for null and UTF-8 before dereferencing.
        let root_str = unsafe { require_cstr(root_path, "root_path")? };
        // SAFETY: Helper validates `out_initial_pdf` is non-null.
        let out = unsafe { require_mut(out_initial_pdf, "out_initial_pdf")? };

        let initial = handle
            .engine
            .open_root(root_str)
            .map_err(map_engine_error)?;
        handle.has_document = true;
        handle.renderer_needs_full_reload = true;
        handle.pending_render_dirty.clear();
        let _ = handle.engine.poll_events();

        *out = Box::into_raw(Box::new(HlxByteBuf {
            bytes: initial.pdf_bytes,
        }));
        Ok(())
    })
}

/// Sets the active 0-based visible page range `[start_page, end_page]` for fast-path priority.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_set_viewport(
    engine: *mut HlxEngine,
    start_page: u32,
    end_page: u32,
) -> HlxStatus {
    ffi_guard(|| {
        // SAFETY: Helper validates `engine` is non-null.
        let handle = unsafe { require_mut(engine, "engine")? };
        handle.engine.set_viewport(start_page..=end_page);
        Ok(())
    })
}

/// Applies an incremental UTF-8 edit `[start_byte, end_byte)` to `file_id`, runs the fast-path
/// viewport compile, and writes the resulting incremental PDF patch to `*out_patch`.
///
/// If the edit was a no-op, produced no visible PDF change, or preserved the previous revision due
/// to a syntax error, `*out_patch` is set to `NULL` and `HLX_OK` is returned. When non-`NULL`, the
/// caller owns `*out_patch` and must free it with [`hlx_patch_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_apply_edit(
    engine: *mut HlxEngine,
    file_id: u32,
    start_byte: usize,
    end_byte: usize,
    replacement: *const c_char,
    replacement_len: usize,
    out_patch: *mut *mut HlxPatch,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_patch.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_patch = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_mut(engine, "engine")? };
        // SAFETY: Helper validates `out_patch` is non-null.
        let out = unsafe { require_mut(out_patch, "out_patch")? };
        // SAFETY: Helper validates non-null when `replacement_len > 0`.
        let repl_bytes =
            unsafe { slice_from_raw(replacement.cast::<u8>(), replacement_len, "replacement")? };
        let repl_str = std::str::from_utf8(repl_bytes).map_err(|err| {
            (
                HlxStatus::HLX_ERR_INVALID_UTF8,
                format!("invalid UTF-8 in replacement: {err}"),
            )
        })?;

        let _ticket = handle
            .engine
            .apply_edit(FileId::from_raw(file_id), start_byte..end_byte, repl_str)
            .map_err(map_engine_error)?;

        let patch_opt = handle
            .engine
            .compile_viewport_now()
            .map_err(map_engine_error)?;
        let dirty_by_page = drain_events_into_render_state(handle);

        if let Some(patch) = patch_opt {
            let dirty_rects = flatten_dirty_rects(&dirty_by_page);
            *out = Box::into_raw(Box::new(HlxPatch { patch, dirty_rects }));
        }
        Ok(())
    })
}

/// Runs background convergence across remaining pages and cross-references, plus idle compaction
/// when policy thresholds are met.
///
/// If a PDF revision patch was emitted, stores it in `*out_patch` (owned by the caller; free with
/// [`hlx_patch_free`]). Otherwise sets `*out_patch` to `NULL` and returns `HLX_OK`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_drive_background(
    engine: *mut HlxEngine,
    out_patch: *mut *mut HlxPatch,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_patch.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_patch = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_mut(engine, "engine")? };
        // SAFETY: Helper validates `out_patch` is non-null.
        let out = unsafe { require_mut(out_patch, "out_patch")? };

        let patch_opt = handle
            .engine
            .drive_background_convergence()
            .map_err(map_engine_error)?;
        let dirty_by_page = drain_events_into_render_state(handle);

        if let Some(patch) = patch_opt {
            let dirty_rects = flatten_dirty_rects(&dirty_by_page);
            *out = Box::into_raw(Box::new(HlxPatch { patch, dirty_rects }));
        }
        Ok(())
    })
}

/// Returns the page count of the last committed document, or `0` if `engine` is `NULL` or unopened.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_engine_page_count(engine: *const HlxEngine) -> u32 {
    ffi_guard_val(0, || {
        if engine.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid shared `HlxEngine` pointer.
        unsafe { (&*engine).engine.page_count() }
    })
}

/// Captures a snapshot of the engine's latest compiler diagnostics into `*out_diags`.
///
/// On success, the caller owns `*out_diags` and must release it with [`hlx_diagnostic_list_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_engine_diagnostics(
    engine: *const HlxEngine,
    out_diags: *mut *mut HlxDiagnosticList,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_diags.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_diags = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_ref(engine, "engine")? };
        // SAFETY: Helper validates `out_diags` is non-null.
        let out = unsafe { require_mut(out_diags, "out_diags")? };

        let entries = handle
            .engine
            .diagnostics()
            .iter()
            .map(OwnedDiagnostic::from_diagnostic)
            .collect();
        *out = Box::into_raw(Box::new(HlxDiagnosticList { entries }));
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Patch & Byte Buffer inspection
// ---------------------------------------------------------------------------

/// Returns the incremental PDF revision number for `patch`, or `0` if `patch` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_revision(patch: *const HlxPatch) -> u64 {
    ffi_guard_val(0, || {
        if patch.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPatch` pointer.
        unsafe { (&*patch).patch.revision }
    })
}

/// Returns the exact byte offset in the full PDF where `patch`'s bytes must be appended, or `0`
/// if `patch` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_base_offset(patch: *const HlxPatch) -> u64 {
    ffi_guard_val(0, || {
        if patch.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPatch` pointer.
        unsafe { (&*patch).patch.base_byte_offset }
    })
}

/// Returns a borrowed pointer to `patch`'s raw append-only PDF bytes and writes its length to
/// `*out_len` (when non-`NULL`).
///
/// The pointer remains valid until [`hlx_patch_free`] is called on `patch`. Returns `NULL` if
/// `patch` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_bytes(patch: *const HlxPatch, out_len: *mut usize) -> *const u8 {
    ffi_guard_val(ptr::null(), || {
        if patch.is_null() {
            if !out_len.is_null() {
                // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
                unsafe { *out_len = 0 };
            }
            return ptr::null();
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPatch` pointer.
        let bytes = unsafe { &(&*patch).patch.appended_bytes };
        if !out_len.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
            unsafe { *out_len = bytes.len() };
        }
        bytes.as_ptr()
    })
}

/// Returns the number of sub-page dirty rectangles recorded in `patch`, or `0` if `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_dirty_rect_count(patch: *const HlxPatch) -> usize {
    ffi_guard_val(0, || {
        if patch.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPatch` pointer.
        unsafe { (&*patch).dirty_rects.len() }
    })
}

/// Copies the dirty rectangle at `index` from `patch` into `*out_rect`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_dirty_rect_get(
    patch: *const HlxPatch,
    index: usize,
    out_rect: *mut HlxDirtyRect,
) -> HlxStatus {
    ffi_guard(|| {
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let p = unsafe { require_ref(patch, "patch")? };
        // SAFETY: Helper validates `out_rect` is non-null.
        let out = unsafe { require_mut(out_rect, "out_rect")? };
        let rect = p.dirty_rects.get(index).ok_or_else(|| {
            (
                HlxStatus::HLX_ERR_INVALID_ARG,
                format!(
                    "dirty rect index {index} out of bounds for length {}",
                    p.dirty_rects.len()
                ),
            )
        })?;
        *out = *rect;
        Ok(())
    })
}

/// Frees an `HlxPatch` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_patch_free(patch: *mut HlxPatch) {
    ffi_guard_val((), || {
        if !patch.is_null() {
            // SAFETY: `patch` was allocated via `Box::into_raw` by `hlx-ffi`.
            unsafe {
                drop(Box::from_raw(patch));
            }
        }
    });
}

/// Returns a borrowed pointer to `buf`'s bytes and optionally writes its length to `*out_len`.
///
/// The pointer remains valid until [`hlx_byte_buf_free`] is called on `buf`. Returns `NULL` if
/// `buf` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_byte_buf_data(
    buf: *const HlxByteBuf,
    out_len: *mut usize,
) -> *const u8 {
    ffi_guard_val(ptr::null(), || {
        if buf.is_null() {
            if !out_len.is_null() {
                // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
                unsafe { *out_len = 0 };
            }
            return ptr::null();
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxByteBuf` pointer.
        let bytes = unsafe { &(&*buf).bytes };
        if !out_len.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
            unsafe { *out_len = bytes.len() };
        }
        bytes.as_ptr()
    })
}

/// Returns the byte length of `buf`, or `0` if `buf` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_byte_buf_len(buf: *const HlxByteBuf) -> usize {
    ffi_guard_val(0, || {
        if buf.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxByteBuf` pointer.
        unsafe { (&*buf).bytes.len() }
    })
}

/// Frees an `HlxByteBuf` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_byte_buf_free(buf: *mut HlxByteBuf) {
    ffi_guard_val((), || {
        if !buf.is_null() {
            // SAFETY: `buf` was allocated via `Box::into_raw` by `hlx-ffi`.
            unsafe {
                drop(Box::from_raw(buf));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Live Spatial Sync
// ---------------------------------------------------------------------------

/// Maps a 0-based source coordinate `(file_id, line, col)` (UTF-8 byte column) to PDF bounding
/// boxes and stores the result list in `*out_locs`.
///
/// On success, the caller owns `*out_locs` and must free it with [`hlx_location_list_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_forward_sync(
    engine: *const HlxEngine,
    file_id: u32,
    line: u32,
    col: u32,
    out_locs: *mut *mut HlxLocationList,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_locs.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_locs = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_ref(engine, "engine")? };
        // SAFETY: Helper validates `out_locs` is non-null.
        let out = unsafe { require_mut(out_locs, "out_locs")? };

        let locations = handle
            .engine
            .forward_sync(FileId::from_raw(file_id), line, col)
            .into_iter()
            .map(|loc| HlxPdfLocation {
                page_index: loc.page_index,
                rect: loc.rect.into(),
                confidence: loc.confidence.into(),
            })
            .collect();
        *out = Box::into_raw(Box::new(HlxLocationList { locations }));
        Ok(())
    })
}

/// Maps a page-space point `(x_pt, y_pt)` (top-left Y-down, points) on `page_index` to the
/// closest LaTeX source location within `radius_pt`.
///
/// Writes `true` to `*out_found` and populates `*out_hit` when a match is found; otherwise sets
/// `*out_found` to `false` and returns `HLX_OK`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_backward_sync(
    engine: *const HlxEngine,
    page_index: u32,
    x_pt: f64,
    y_pt: f64,
    radius_pt: f64,
    out_hit: *mut HlxSourceHit,
    out_found: *mut bool,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_found.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for `out_found`.
            unsafe { *out_found = false };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_ref(engine, "engine")? };
        // SAFETY: Helper validates `out_hit` is non-null.
        let hit_out = unsafe { require_mut(out_hit, "out_hit")? };
        // SAFETY: Helper validates `out_found` is non-null.
        let found_out = unsafe { require_mut(out_found, "out_found")? };

        if !x_pt.is_finite() || !y_pt.is_finite() || !radius_pt.is_finite() || radius_pt < 0.0 {
            return Err((
                HlxStatus::HLX_ERR_INVALID_ARG,
                "x_pt, y_pt, and radius_pt must be finite and radius_pt must be non-negative"
                    .to_owned(),
            ));
        }

        if let Some(hit) = handle
            .engine
            .backward_sync(page_index, x_pt, y_pt, radius_pt)
        {
            *hit_out = HlxSourceHit {
                span_id: hit.span.into_raw(),
                file_id: hit.location.file_id.as_u32(),
                line: hit.location.line,
                col_utf8: hit.location.col_utf8,
                col_utf16: hit.location.col_utf16,
                byte_offset: hit.location.byte_offset,
                pdf_rect: hit.pdf_rect.into(),
                confidence: hit.confidence.into(),
            };
            *found_out = true;
        }
        Ok(())
    })
}

/// Returns the number of entries in `list`, or `0` if `list` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_location_list_len(list: *const HlxLocationList) -> usize {
    ffi_guard_val(0, || {
        if list.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxLocationList` pointer.
        unsafe { (&*list).locations.len() }
    })
}

/// Copies the PDF location at `index` from `list` into `*out_loc`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_location_list_get(
    list: *const HlxLocationList,
    index: usize,
    out_loc: *mut HlxPdfLocation,
) -> HlxStatus {
    ffi_guard(|| {
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let l = unsafe { require_ref(list, "list")? };
        // SAFETY: Helper validates `out_loc` is non-null.
        let out = unsafe { require_mut(out_loc, "out_loc")? };
        let loc = l.locations.get(index).ok_or_else(|| {
            (
                HlxStatus::HLX_ERR_INVALID_ARG,
                format!(
                    "location index {index} out of bounds for length {}",
                    l.locations.len()
                ),
            )
        })?;
        *out = *loc;
        Ok(())
    })
}

/// Frees an `HlxLocationList` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_location_list_free(list: *mut HlxLocationList) {
    ffi_guard_val((), || {
        if !list.is_null() {
            // SAFETY: `list` was allocated via `Box::into_raw` by `hlx-ffi`.
            unsafe {
                drop(Box::from_raw(list));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Diagnostics Inspection
// ---------------------------------------------------------------------------

/// Returns the number of diagnostics in `list`, or `0` if `list` is `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_diagnostic_list_len(list: *const HlxDiagnosticList) -> usize {
    ffi_guard_val(0, || {
        if list.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxDiagnosticList` pointer.
        unsafe { (&*list).entries.len() }
    })
}

/// Copies a borrowed view of diagnostic `index` into `*out_diag`.
///
/// The string pointers inside `*out_diag` borrow from `list` and remain valid only until
/// [`hlx_diagnostic_list_free`] is called.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_diagnostic_list_get(
    list: *const HlxDiagnosticList,
    index: usize,
    out_diag: *mut HlxDiagnosticView,
) -> HlxStatus {
    ffi_guard(|| {
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let l = unsafe { require_ref(list, "list")? };
        // SAFETY: Helper validates `out_diag` is non-null.
        let out = unsafe { require_mut(out_diag, "out_diag")? };
        let entry = l.entries.get(index).ok_or_else(|| {
            (
                HlxStatus::HLX_ERR_INVALID_ARG,
                format!(
                    "diagnostic index {index} out of bounds for length {}",
                    l.entries.len()
                ),
            )
        })?;
        *out = entry.as_view();
        Ok(())
    })
}

/// Frees an `HlxDiagnosticList` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_diagnostic_list_free(list: *mut HlxDiagnosticList) {
    ffi_guard_val((), || {
        if !list.is_null() {
            // SAFETY: `list` was allocated via `Box::into_raw` by `hlx-ffi`.
            unsafe {
                drop(Box::from_raw(list));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Incremental Rendering
// ---------------------------------------------------------------------------

/// Rasterizes the clipped region `rect_pt` (page-space points, top-left Y-down) on `page_index`
/// at `dpi` into a straight RGBA8 `HlxPixmap`.
///
/// Automatically synchronizes the internal `IncrementalPdfRenderer` with any pending incremental
/// PDF revisions and dirty rectangles. On success, the caller owns `*out_pixmap` and must release
/// it with [`hlx_pixmap_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_render_region(
    engine: *mut HlxEngine,
    page_index: u32,
    rect_pt: HlxRect,
    dpi: f32,
    out_pixmap: *mut *mut HlxPixmap,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_pixmap.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_pixmap = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_mut(engine, "engine")? };
        // SAFETY: Helper validates `out_pixmap` is non-null.
        let out = unsafe { require_mut(out_pixmap, "out_pixmap")? };

        if !handle.has_document {
            return Err((
                HlxStatus::HLX_ERR_RENDER,
                "cannot render region before opening a root document".to_owned(),
            ));
        }

        let rect = Rect::new(rect_pt.x, rect_pt.y, rect_pt.width, rect_pt.height)
            .map_err(|err| (HlxStatus::HLX_ERR_RENDER, err.to_string()))?;
        if !dpi.is_finite() || dpi <= 0.0 {
            return Err((
                HlxStatus::HLX_ERR_RENDER,
                format!("dpi must be finite and positive, got {dpi}"),
            ));
        }

        sync_renderer(handle)?;
        let pixmap = handle
            .renderer
            .render_page_region(page_index, rect, dpi)
            .map_err(map_render_error)?;
        *out = Box::into_raw(Box::new(HlxPixmap { pixmap }));
        Ok(())
    })
}

/// Returns the width of `pixmap` in pixels, or `0` if `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_width(pixmap: *const HlxPixmap) -> u32 {
    ffi_guard_val(0, || {
        if pixmap.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPixmap` pointer.
        unsafe { (&*pixmap).pixmap.width }
    })
}

/// Returns the height of `pixmap` in pixels, or `0` if `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_height(pixmap: *const HlxPixmap) -> u32 {
    ffi_guard_val(0, || {
        if pixmap.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPixmap` pointer.
        unsafe { (&*pixmap).pixmap.height }
    })
}

/// Returns the page-space X origin of `pixmap` in pixels, or `0` if `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_origin_x(pixmap: *const HlxPixmap) -> u32 {
    ffi_guard_val(0, || {
        if pixmap.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPixmap` pointer.
        unsafe { (&*pixmap).pixmap.origin_x }
    })
}

/// Returns the page-space Y origin of `pixmap` in pixels, or `0` if `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_origin_y(pixmap: *const HlxPixmap) -> u32 {
    ffi_guard_val(0, || {
        if pixmap.is_null() {
            return 0;
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPixmap` pointer.
        unsafe { (&*pixmap).pixmap.origin_y }
    })
}

/// Returns a borrowed pointer to `pixmap`'s tightly packed straight RGBA8 pixel bytes and
/// optionally writes the byte length (`width * height * 4`) to `*out_len`.
///
/// The pointer remains valid until [`hlx_pixmap_free`] is called. Returns `NULL` if `pixmap` is
/// `NULL`.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_rgba(
    pixmap: *const HlxPixmap,
    out_len: *mut usize,
) -> *const u8 {
    ffi_guard_val(ptr::null(), || {
        if pixmap.is_null() {
            if !out_len.is_null() {
                // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
                unsafe { *out_len = 0 };
            }
            return ptr::null();
        }
        // SAFETY: Checked non-null; caller provides a valid `HlxPixmap` pointer.
        let pixels = unsafe { &(&*pixmap).pixmap.pixels };
        if !out_len.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for `out_len`.
            unsafe { *out_len = pixels.len() };
        }
        pixels.as_ptr()
    })
}

/// Frees an `HlxPixmap` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_pixmap_free(pixmap: *mut HlxPixmap) {
    ffi_guard_val((), || {
        if !pixmap.is_null() {
            // SAFETY: `pixmap` was allocated via `Box::into_raw` by `hlx-ffi`.
            unsafe {
                drop(Box::from_raw(pixmap));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Compacted / Standards-Compliant Export
// ---------------------------------------------------------------------------

/// Exports a clean, single-xref, font-subsetted PDF 2.0 conforming to `config->profile` without
/// mutating the live incremental session.
///
/// On success, the caller owns `*out_pdf` and must release it with [`hlx_byte_buf_free`].
///
/// # Safety
/// All non-null pointer arguments must be valid, properly aligned, and satisfy the
/// ownership and lifetime requirements described above (mut pointers must be exclusive).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hlx_export_pdf(
    engine: *const HlxEngine,
    config: *const HlxExportConfig,
    out_pdf: *mut *mut HlxByteBuf,
) -> HlxStatus {
    ffi_guard(|| {
        if !out_pdf.is_null() {
            // SAFETY: Checked non-null; caller provides writable storage for the output handle.
            unsafe { *out_pdf = ptr::null_mut() };
        }
        // SAFETY: Helpers validate pointers for null before dereferencing.
        let handle = unsafe { require_ref(engine, "engine")? };
        // SAFETY: Helper validates `config` is non-null.
        let cfg = unsafe { require_ref(config, "config")? };
        // SAFETY: Helper validates `out_pdf` is non-null.
        let out = unsafe { require_mut(out_pdf, "out_pdf")? };

        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let title = unsafe { optional_cstr(cfg.title, "config.title")? };
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let author = unsafe { optional_cstr(cfg.author, "config.author")? };
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let subject = unsafe { optional_cstr(cfg.subject, "config.subject")? };
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let language = unsafe { optional_cstr(cfg.language, "config.language")? }
            .unwrap_or_else(|| "en-US".to_owned());
        // SAFETY: `optional_cstr` checks null and validates UTF-8.
        let creator = unsafe { optional_cstr(cfg.creator, "config.creator")? }
            .unwrap_or_else(|| "hotlatex".to_owned());

        let creation_date = if cfg.has_creation_date {
            Some(convert_pdf_date(cfg.creation_date)?)
        } else {
            None
        };
        let mod_date = if cfg.has_mod_date {
            Some(convert_pdf_date(cfg.mod_date)?)
        } else {
            None
        };

        let export_cfg = ExportConfig {
            profile: cfg.profile.into(),
            metadata: DocumentMetadata {
                title,
                author,
                subject,
                keywords: Vec::new(),
                language,
                creator,
                creation_date,
                mod_date,
            },
            doc_seed: cfg.doc_seed,
        };

        let bytes = handle
            .engine
            .export_pdf(export_cfg)
            .map_err(map_engine_error)?;
        *out = Box::into_raw(Box::new(HlxByteBuf { bytes }));
        Ok(())
    })
}
