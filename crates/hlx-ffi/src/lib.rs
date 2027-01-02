#![deny(unsafe_op_in_unsafe_fn)]
//! Stable C ABI (`extern "C"`) bindings for `hotlatex`.
//!
//! Every `extern "C"` entrypoint validates pointer arguments, catches panics at the FFI boundary
//! (returning [`HlxStatus::HLX_ERR_INTERNAL_PANIC`] and storing a diagnostic message in
//! thread-local storage), and documents every `unsafe` block with a `// SAFETY:` justification.

mod error;
mod ffi;
mod tex_files;
mod types;

pub use crate::error::{FfiError, HlxStatus};
pub use crate::ffi::{
    hlx_apply_edit, hlx_backward_sync, hlx_byte_buf_data, hlx_byte_buf_free, hlx_byte_buf_len,
    hlx_diagnostic_list_free, hlx_diagnostic_list_get, hlx_diagnostic_list_len,
    hlx_drive_background, hlx_engine_config_default, hlx_engine_diagnostics, hlx_engine_free,
    hlx_engine_new, hlx_engine_new_wasmtex, hlx_engine_page_count, hlx_export_config_default,
    hlx_export_pdf, hlx_forward_sync, hlx_last_error_message, hlx_location_list_free,
    hlx_location_list_get, hlx_location_list_len, hlx_mount_file, hlx_open_root,
    hlx_patch_base_offset, hlx_patch_bytes, hlx_patch_dirty_rect_count, hlx_patch_dirty_rect_get,
    hlx_patch_free, hlx_patch_revision, hlx_pixmap_free, hlx_pixmap_height, hlx_pixmap_origin_x,
    hlx_pixmap_origin_y, hlx_pixmap_rgba, hlx_pixmap_width, hlx_render_region, hlx_set_viewport,
    hlx_wasmtex_config_default,
};
pub use crate::types::{
    HlxBackendKind, HlxByteBuf, HlxDiagnosticList, HlxDiagnosticSeverity, HlxDiagnosticView,
    HlxDirtyRect, HlxEngine, HlxEngineConfig, HlxExportConfig, HlxExportProfile, HlxLocationList,
    HlxMatchConfidence, HlxPatch, HlxPdfDate, HlxPdfLocation, HlxPdfVersion, HlxPixmap, HlxRect,
    HlxSourceHit, HlxWasmTexConfig,
};

#[cfg(test)]
mod tests {
    #[test]
    fn header_matches_cbindgen_output() {
        let generated = include_str!(concat!(env!("OUT_DIR"), "/hotlatex.h"));
        let checked_in = include_str!("../../../include/hotlatex.h");
        assert_eq!(
            checked_in, generated,
            "include/hotlatex.h is out of sync with cbindgen output; run `HLX_GENERATE_HEADER=1 cargo build -p hlx-ffi`"
        );
    }
}
