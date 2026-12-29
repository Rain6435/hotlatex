#![forbid(unsafe_code)]
//! WebAssembly (`wasm-bindgen`) SDK bindings for the `hotlatex` (`hlx`) engine.
//!
//! Wraps [`hlx_engine::HotLatexEngine`] and [`hlx_render::IncrementalPdfRenderer`] inside a
//! testable, JS-independent [`WasmCore`] plus a thin [`WasmHotLatexEngine`] binding layer that
//! transfers PDF patches as `Uint8Array`, RGBA pixel buffers as `Uint8ClampedArray`, and errors
//! as structured JS `Error` objects without panicking.

mod clock;
mod core;
mod error;
mod js_convert;
mod tex_files;
mod types;

use std::sync::Arc;

use js_sys::{Function, Uint8Array};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

pub use crate::core::WasmCore;
pub use crate::error::{WasmComplianceIssue, WasmError, WasmErrorDetails};
use crate::tex_files::TexFiles;
pub use crate::types::{
    ConvertedFigure, OpenRootResult, PatchResult, RenderedBitmap, WasmDiagnostic, WasmDirtyRect,
    WasmEngineConfig, WasmExportMetadata, WasmMatchConfidence, WasmPageSize, WasmPdfDate,
    WasmPdfLocation, WasmRect, WasmSeverity, WasmSourceHit, WasmSourceLocation, WasmTileKey,
};

/// WebAssembly handle exposing the full `hotlatex` incremental LaTeX-to-PDF pipeline to JS/TS.
#[wasm_bindgen]
#[derive(Debug)]
pub struct WasmHotLatexEngine {
    inner: WasmCore,
}

#[wasm_bindgen]
impl WasmHotLatexEngine {
    /// Creates a new `WasmHotLatexEngine`.
    ///
    /// Accepts an optional configuration object:
    /// `{ pdfVersion?: "1.7" | "2.0", maxRevisions?: number, maxDeadByteRatio?: number, tileSizePx?: number, tileCacheBudgetMiB?: number }`.
    ///
    /// With `read_tex_file`, the engine compiles nothing itself. It takes its pages from a TeX
    /// engine that the page runs, through the `tex_*` methods, and calls
    /// `read_tex_file(path) => Uint8Array | null` for fonts and figures of the TeX installation.
    /// The function must work synchronously and may get a bare file name. Engines of one thread
    /// share the function given last.
    #[wasm_bindgen(constructor)]
    pub fn new(
        config_js: JsValue,
        read_tex_file: Option<Function>,
    ) -> Result<WasmHotLatexEngine, JsValue> {
        let config: WasmEngineConfig = js_convert::from_optional_js(config_js, "engine config")
            .map_err(|e| e.to_js_value())?;
        let inner = match read_tex_file {
            Some(read) => WasmCore::with_tex_engine(config, Arc::new(TexFiles::new(read))),
            None => WasmCore::new(config),
        };
        Ok(Self {
            inner: inner.map_err(|e| e.to_js_value())?,
        })
    }

    /// Adds the next page of the TeX engine, as the bytes it appended to its XDV and SyncTeX output.
    pub fn tex_page(&self, xdv: &[u8], synctex: &[u8]) -> Result<(), JsValue> {
        self.inner
            .tex_page(xdv, synctex)
            .map_err(|e| e.to_js_value())
    }

    /// Adds the next page of pdfTeX, as the bytes it appended to its PDF and SyncTeX output, and what
    /// its `hlx_page_info` says about the page.
    pub fn tex_pdf_page(&self, pdf: &[u8], info: &str, synctex: &[u8]) -> Result<(), JsValue> {
        self.inner
            .tex_pdf_page(pdf, info, synctex)
            .map_err(|e| e.to_js_value())
    }

    /// Adds what pdfTeX wrote to its PDF output after the last page.
    pub fn tex_pdf_end(&self, pdf: &[u8]) -> Result<(), JsValue> {
        self.inner.tex_pdf_end(pdf).map_err(|e| e.to_js_value())
    }

    /// Turns a PostScript figure into a PDF file for pdfTeX. Returns
    /// `{ pdf: Uint8Array | null, warnings: string[] }`, without a file if it is not PostScript.
    pub fn convert_figure(&self, source: &[u8]) -> Result<JsValue, JsValue> {
        let figure = self
            .inner
            .convert_figure(source)
            .map_err(|e| e.to_js_value())?;
        js_convert::figure_to_js(figure).map_err(|e| e.to_js_value())
    }

    /// Notes that the TeX engine saved its state after the pages so far.
    pub fn tex_checkpoint(&self) -> Result<(), JsValue> {
        self.inner.tex_checkpoint().map_err(|e| e.to_js_value())
    }

    /// Notes that the TeX engine went back to when `page_count` pages were finished, which is the
    /// start or an earlier checkpoint.
    pub fn tex_rewind(&self, page_count: usize) -> Result<(), JsValue> {
        self.inner
            .tex_rewind(page_count)
            .map_err(|e| e.to_js_value())
    }

    /// Notes that the TeX engine is done with the document, with its complete log.
    pub fn tex_finished(&self, log: &str) -> Result<(), JsValue> {
        self.inner.tex_finished(log).map_err(|e| e.to_js_value())
    }

    /// Mounts raw binary file bytes into the engine's virtual filesystem and returns its `file_id`.
    pub fn mount_file(&mut self, path: &str, bytes: &[u8]) -> Result<u32, JsValue> {
        self.inner
            .mount_file(path, bytes)
            .map_err(|e| e.to_js_value())
    }

    /// Mounts UTF-8 text into the engine's virtual filesystem and returns its `file_id`.
    pub fn mount_text_file(&mut self, path: &str, text: &str) -> Result<u32, JsValue> {
        self.inner
            .mount_text_file(path, text)
            .map_err(|e| e.to_js_value())
    }

    /// Opens `root_path`, compiles Revision 0, loads it into the incremental renderer, and returns
    /// `{ pageCount, revision, pdfBytes, pageSizes, diagnostics, converged }`.
    pub fn open_root(&mut self, root_path: &str) -> Result<JsValue, JsValue> {
        let result = self
            .inner
            .open_root(root_path)
            .map_err(|e| e.to_js_value())?;
        js_convert::open_root_to_js(result).map_err(|e| e.to_js_value())
    }

    /// Sets the 0-based visible page range prioritized by fast-path incremental compiles.
    pub fn set_viewport(&mut self, start_page: u32, end_page: u32) {
        self.inner.set_viewport(start_page, end_page);
    }

    /// Applies an incremental UTF-8 edit to `file_id`, runs fast-path viewport compile + spatial
    /// update + ISO 32000-2 incremental PDF patch + tile invalidation, and returns the patch
    /// payload `{ changed, converged, revision, baseOffset, patchBytes, dirtyRects, invalidatedTiles, diagnostics, pageCount, pageSizes, latencyMs, compacted }`.
    pub fn apply_edit(
        &mut self,
        file_id: u32,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
    ) -> Result<JsValue, JsValue> {
        let result = self
            .inner
            .apply_edit(file_id, start_byte, end_byte, replacement)
            .map_err(|e| e.to_js_value())?;
        js_convert::patch_result_to_js(result).map_err(|e| e.to_js_value())
    }

    /// Drives background convergence across remaining pages and cross-references, triggering
    /// automatic compaction when thresholds are reached.
    pub fn drive_background(&mut self) -> Result<JsValue, JsValue> {
        let result = self.inner.drive_background().map_err(|e| e.to_js_value())?;
        js_convert::patch_result_to_js(result).map_err(|e| e.to_js_value())
    }

    /// Performs forward sync from 0-based `(line, col_utf8)` to
    /// `Array<{ pageIndex, x, y, width, height, confidence }>`.
    pub fn forward_sync(&self, file_id: u32, line: u32, col: u32) -> Result<JsValue, JsValue> {
        let hits = self
            .inner
            .forward_sync(file_id, line, col)
            .map_err(|e| e.to_js_value())?;
        js_convert::to_js_compat(&hits).map_err(|e| e.to_js_value())
    }

    /// Performs backward sync from page-space coordinates `(x_pt, y_pt)` (top-left Y-down, pt) to
    /// `{ fileId, line, colUtf8, colUtf16, byteOffset, endLine, endColUtf8, endColUtf16,
    /// endByteOffset, pdfRect, confidence } | null`, where start and end enclose the source of the
    /// word or math symbol at that point.
    pub fn backward_sync(
        &self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        radius_pt: f64,
    ) -> Result<JsValue, JsValue> {
        let hit = self
            .inner
            .backward_sync(page_index, x_pt, y_pt, radius_pt)
            .map_err(|e| e.to_js_value())?;
        js_convert::source_hit_to_js(hit).map_err(|e| e.to_js_value())
    }

    /// Rasterizes a clipped page region (in top-left Y-down PDF points) at `dpi` and returns
    /// `{ width, height, offsetX, offsetY, rgba: Uint8ClampedArray }`.
    pub fn render_region(
        &mut self,
        page_index: u32,
        x_pt: f64,
        y_pt: f64,
        width_pt: f64,
        height_pt: f64,
        dpi: f32,
    ) -> Result<JsValue, JsValue> {
        let bitmap = self
            .inner
            .render_region(page_index, x_pt, y_pt, width_pt, height_pt, dpi)
            .map_err(|e| e.to_js_value())?;
        js_convert::bitmap_to_js(bitmap).map_err(|e| e.to_js_value())
    }

    /// Rasterizes an entire page at `dpi` and returns
    /// `{ width, height, offsetX, offsetY, rgba: Uint8ClampedArray }`.
    pub fn render_page(&mut self, page_index: u32, dpi: f32) -> Result<JsValue, JsValue> {
        let bitmap = self
            .inner
            .render_page(page_index, dpi)
            .map_err(|e| e.to_js_value())?;
        js_convert::bitmap_to_js(bitmap).map_err(|e| e.to_js_value())
    }

    /// Returns the complete live incremental PDF byte buffer as a `Uint8Array`.
    pub fn current_pdf_bytes(&self) -> Uint8Array {
        Uint8Array::from(self.inner.current_pdf_bytes())
    }

    /// Exports a clean, single-xref, font-subsetted PDF 2.0 conforming to `profile`:
    /// `"standard"`, `"pdf-a4"`, `"pdf-ua2"`, or `"pdf-a4-ua2"`.
    pub fn export_pdf(&self, profile: &str, metadata_js: JsValue) -> Result<Uint8Array, JsValue> {
        let metadata: WasmExportMetadata =
            js_convert::from_optional_js(metadata_js, "export metadata")
                .map_err(|e| e.to_js_value())?;
        let bytes = self
            .inner
            .export_pdf(profile, metadata)
            .map_err(|e| e.to_js_value())?;
        Ok(Uint8Array::from(bytes.as_slice()))
    }
}
