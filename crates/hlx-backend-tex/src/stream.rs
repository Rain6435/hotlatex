//! [`CompilerBackend`] for a TeX engine that its host drives, such as XeTeX in a web page.
//!
//! The host runs the engine, saves and restores its state, and feeds the finished pages into a
//! [`TexPageStream`]. [`StreamedTexBackend`] turns them into scenes in the same way as
//! [`crate::CheckpointedTexBackend`], without processes, sockets or a file system.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hlx_backend::{
    BackendError, CancelToken, CompileMetrics, CompileOutput, CompilerBackend, Diagnostic, Severity,
};
use hlx_scene::{DocumentProperties, PageScene, ResourceRegistry};
use hlx_span::{LineIndex, SpanTable};
use hlx_vfs::{BundleProvider, FileId, Vfs};

use crate::asset_resolver::TexAssetResolver;
use crate::backend::TexBridgeConfig;
use crate::document::DocumentRecord;
use crate::error::TexBridgeError;
use crate::graphics::XdvWarning;
use crate::log_parser::parse_tex_log;
use crate::pdf_page::{PdfPageTranslator, Surroundings};
use crate::specials::{DestinationTable, has_named_links, links_are_current, resolve_named_links};
use crate::synctex::{SourceSpanStore, SyncTexStream, correlate_page_with_synctex};
use crate::xdv::XdvTranslator;

#[derive(Debug)]
enum Event {
    Page {
        output: PageOutput,
        synctex: Vec<u8>,
    },
    /// The rest of the PDF file.
    End(Vec<u8>),
    Checkpoint,
    Rewind(usize),
    Finished {
        log: String,
    },
}

/// Form in which an engine hands out a page.
#[derive(Debug)]
enum PageOutput {
    Xdv(Vec<u8>),
    Pdf { bytes: Vec<u8>, info: String },
}

/// Output of a running TeX engine on its way to a [`StreamedTexBackend`]. Clones share one stream.
#[derive(Debug, Clone, Default)]
pub struct TexPageStream {
    queue: Arc<Mutex<EventQueue>>,
}

#[derive(Debug, Default)]
struct EventQueue {
    events: VecDeque<Event>,
    /// Pages of the engine's current run, including those whose events were taken already.
    page_count: usize,
}

impl EventQueue {
    /// Adds a rewind, or just forgets what followed if the checkpoint is still in the queue.
    fn rewind(&mut self, page_count: usize) {
        let mut pages_before = self.page_count;
        self.page_count = page_count;
        for (index, event) in self.events.iter().enumerate().rev() {
            match event {
                Event::Checkpoint | Event::Rewind(_) if pages_before == page_count => {
                    self.events.truncate(index + 1);
                    return;
                }
                Event::Page { .. } => pages_before = pages_before.saturating_sub(1),
                Event::Checkpoint | Event::Rewind(_) | Event::End(_) | Event::Finished { .. } => {}
            }
        }
        // The checkpoint is older than everything in the queue.
        self.events.clear();
        self.events.push_back(Event::Rewind(page_count));
    }
}

impl TexPageStream {
    /// Creates an empty stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next page, as the bytes that the engine appended to its XDV and SyncTeX output.
    pub fn push_page(&self, xdv: Vec<u8>, synctex: Vec<u8>) {
        self.push(PageOutput::Xdv(xdv), synctex);
    }

    /// Adds the next page of pdfTeX, as the bytes that it appended to its PDF and SyncTeX output, and
    /// what `hlx_page_info` says about the page (see `tools/pdftex-wasm`).
    pub fn push_pdf_page(&self, bytes: Vec<u8>, info: String, synctex: Vec<u8>) {
        self.push(PageOutput::Pdf { bytes, info }, synctex);
    }

    /// Adds what pdfTeX wrote to its PDF file after the last page.
    pub fn push_pdf_end(&self, bytes: Vec<u8>) {
        self.queue().events.push_back(Event::End(bytes));
    }

    fn push(&self, output: PageOutput, synctex: Vec<u8>) {
        let mut queue = self.queue();
        queue.events.push_back(Event::Page { output, synctex });
        queue.page_count += 1;
    }

    /// Notes that the engine saved its state, so that [`Self::rewind`] may return to this point.
    pub fn checkpoint(&self) {
        self.queue().events.push_back(Event::Checkpoint);
    }

    /// Drops all pages after the first `page_count`, because the engine typesets them again.
    ///
    /// `page_count` must be zero or the number of pages at an earlier [`Self::checkpoint`].
    pub fn rewind(&self, page_count: usize) {
        self.queue().rewind(page_count);
    }

    /// Notes that the engine reached the end of the document or gave up, with its complete log.
    pub fn finish(&self, log: String) {
        self.queue().events.push_back(Event::Finished { log });
    }

    fn queue(&self) -> MutexGuard<'_, EventQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Readers of the engine's output after a number of pages.
#[derive(Debug, Clone)]
struct Readers {
    page_count: usize,
    xdv: XdvTranslator,
    /// Used in place of `xdv` if the engine is pdfTeX.
    pdf: PdfPageTranslator,
    synctex: SyncTexStream,
}

impl Readers {
    fn uses_pdf(&self) -> bool {
        self.pdf.page_count() > 0
    }

    fn destinations(&self) -> &DestinationTable {
        if self.uses_pdf() {
            self.pdf.destinations()
        } else {
            self.xdv.destinations()
        }
    }

    fn document(&self) -> DocumentRecord {
        if self.uses_pdf() {
            self.pdf.document().clone()
        } else {
            self.xdv.document().clone()
        }
    }

    fn warnings(&self) -> &[XdvWarning] {
        if self.uses_pdf() {
            self.pdf.warnings()
        } else {
            self.xdv.warnings()
        }
    }
}

/// Backend that compiles nothing itself and reports what arrived on a [`TexPageStream`].
///
/// `compile_viewport` returns [`BackendError::Cancelled`] until the viewport's pages have arrived.
pub struct StreamedTexBackend {
    stream: TexPageStream,
    config: TexBridgeConfig,
    asset_resolver: TexAssetResolver,
    resources: ResourceRegistry,
    spans: SourceSpanStore,
    root_file: Option<FileId>,
    readers: Readers,
    checkpoints: Vec<Readers>,
    /// Pages of the current run, whose links to named destinations are not resolved.
    pages: Vec<Arc<PageScene>>,
    /// Whether the current run is over.
    finished: bool,
    /// Whether the current run is over and reached the end of the document.
    complete: bool,
    /// What the log of the last finished run says.
    diagnostics: Vec<Diagnostic>,
    /// The translator's warnings for the last output.
    last_warnings: Vec<XdvWarning>,
    last_destinations: DestinationTable,
    last_document: DocumentRecord,
    last_properties: Arc<DocumentProperties>,
    last_pages: Vec<Arc<PageScene>>,
    linked_pages: Vec<LinkedPage>,
}

/// A page as it came from TeX, next to the same page with resolved links.
struct LinkedPage {
    raw: Arc<PageScene>,
    linked: Arc<PageScene>,
    has_named_links: bool,
}

impl std::fmt::Debug for StreamedTexBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamedTexBackend")
            .field("root_file", &self.root_file)
            .field("pages", &self.pages.len())
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl StreamedTexBackend {
    /// Creates a backend that reads pages from `stream` and the fonts and figures of the TeX
    /// installation from `tex_files`.
    ///
    /// `tex_files` is asked for paths without a leading slash and for bare file names such as
    /// `cmr10.tfm`.
    #[must_use]
    pub fn new(stream: TexPageStream, tex_files: Arc<dyn BundleProvider>) -> Self {
        let config = TexBridgeConfig {
            bundle_provider: Some(tex_files),
            allow_system_tex_search: false,
            ..TexBridgeConfig::default()
        };
        Self {
            stream,
            asset_resolver: TexAssetResolver::from_config(&config),
            readers: new_readers(&config),
            config,
            resources: ResourceRegistry::new(),
            spans: SourceSpanStore::new(),
            root_file: None,
            checkpoints: Vec::new(),
            pages: Vec::new(),
            finished: false,
            complete: false,
            diagnostics: Vec::new(),
            last_warnings: Vec::new(),
            last_destinations: DestinationTable::new(),
            last_document: DocumentRecord::default(),
            last_properties: Arc::default(),
            last_pages: Vec::new(),
            linked_pages: Vec::new(),
        }
    }

    fn receive_events(&mut self, vfs: &Vfs, cancel: &CancelToken) -> Result<(), TexBridgeError> {
        loop {
            // What is left in the queue after this waits for the next call.
            cancel.check().map_err(|_| TexBridgeError::Cancelled)?;
            let event = self.stream.queue().events.pop_front();
            let Some(event) = event else {
                return Ok(());
            };
            match event {
                Event::Page { output, synctex } => self.receive_page(&output, &synctex, vfs)?,
                Event::End(bytes) => self.readers.pdf.push_end(&bytes),
                Event::Checkpoint => {
                    self.checkpoints
                        .retain(|saved| saved.page_count < self.pages.len());
                    self.checkpoints.push(self.readers.clone());
                }
                Event::Rewind(page_count) => self.rewind(page_count)?,
                Event::Finished { log } => {
                    self.finished = true;
                    self.complete = !["Emergency stop", "Fatal error", "TeX stopped"]
                        .iter()
                        .any(|end| log.contains(end));
                    self.diagnostics = parse_tex_log(&log, self.root_file, vfs, &mut self.spans);
                }
            }
        }
    }

    fn receive_page(
        &mut self,
        output: &PageOutput,
        synctex: &[u8],
        vfs: &Vfs,
    ) -> Result<(), TexBridgeError> {
        let pages = match output {
            PageOutput::Xdv(xdv) => self.readers.xdv.push_bytes_with_resolver(
                xdv,
                &mut self.resources,
                Some(vfs),
                Some(&mut self.asset_resolver),
            )?,
            PageOutput::Pdf { bytes, info } => {
                let mut surroundings = Surroundings {
                    resources: &mut self.resources,
                    resolver: &mut self.asset_resolver,
                    vfs,
                };
                let page = self.readers.pdf.push_page(bytes, info, &mut surroundings);
                vec![page?]
            }
        };
        let mut sheets = self.readers.synctex.push_bytes(synctex)?.into_iter();
        for mut page in pages {
            if let Some(sheet) = sheets.next() {
                correlate_page_with_synctex(
                    &mut page,
                    &sheet,
                    self.readers.synctex.inputs(),
                    vfs,
                    self.root_file,
                    &mut self.spans,
                )?;
            }
            self.pages.push(Arc::new(page));
        }
        self.readers.page_count = self.pages.len();
        Ok(())
    }

    fn rewind(&mut self, page_count: usize) -> Result<(), TexBridgeError> {
        self.checkpoints
            .retain(|saved| saved.page_count <= page_count);
        self.readers = match self.checkpoints.last() {
            _ if page_count == 0 => new_readers(&self.config),
            Some(saved) if saved.page_count == page_count => saved.clone(),
            _ => {
                return Err(TexBridgeError::Protocol(format!(
                    "rewind to {page_count} pages, where no checkpoint was taken"
                )));
            }
        };
        self.pages.truncate(page_count);
        self.finished = false;
        self.complete = false;
        Ok(())
    }

    fn output(
        &mut self,
        vfs: &Vfs,
        viewport_page: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, TexBridgeError> {
        cancel.check().map_err(|_| TexBridgeError::Cancelled)?;
        let root_file = self.root_file.ok_or(TexBridgeError::RootNotOpened)?;
        self.spans.ensure_indexed(root_file, vfs)?;
        self.receive_events(vfs, cancel)?;

        let mut pages = self.pages.clone();
        let wanted = viewport_page.map_or(usize::MAX, |page| page as usize + 1);
        if pages.len() >= wanted {
            pages.truncate(wanted);
        } else if !self.complete {
            if viewport_page.is_some() && !self.finished {
                return Err(TexBridgeError::Cancelled);
            }
            // Pages that this run did not reach stay as they were.
            pages.extend(self.last_pages.iter().skip(pages.len()).cloned());
        }

        // Links to pages that are still to come lead where they led before.
        let fresh = self.readers.destinations().clone();
        let mut document = self.readers.document();
        if self.complete {
            self.last_destinations = fresh;
        } else {
            self.last_destinations.extend(fresh);
            document.fill_from(&self.last_document, self.pages.len());
        }
        self.last_document = document;
        self.last_properties = self
            .last_document
            .properties(&self.last_destinations, &self.last_properties);
        let page_count = u32::try_from(pages.len().max(self.last_pages.len())).unwrap_or(u32::MAX);
        for (index, page) in pages.iter_mut().enumerate() {
            let destinations = &self.last_destinations;
            // Most pages and their links are as they were in the last output.
            if let Some(known) = self.linked_pages.get(index)
                && Arc::ptr_eq(&known.raw, page)
                && (!known.has_named_links
                    || links_are_current(&known.raw, &known.linked, destinations, page_count))
            {
                *page = Arc::clone(&known.linked);
                continue;
            }
            let raw = Arc::clone(page);
            if let Some(resolved) =
                resolve_named_links(page, destinations, page_count, &self.resources)?
            {
                *page = Arc::new(resolved);
            }
            let entry = LinkedPage {
                has_named_links: has_named_links(&raw),
                raw,
                linked: Arc::clone(page),
            };
            match self.linked_pages.get_mut(index) {
                Some(known) => *known = entry,
                None => self.linked_pages.push(entry),
            }
        }
        if viewport_page.is_none() {
            self.linked_pages.truncate(pages.len());
        }

        let updated_pages: Vec<u32> = (0u32..)
            .zip(&pages)
            .filter(|(index, page)| {
                self.last_pages
                    .get(*index as usize)
                    .is_none_or(|last| last.pdf_hash != page.pdf_hash)
            })
            .map(|(index, _)| index)
            .collect();
        if viewport_page.is_none() || pages.len() >= self.last_pages.len() {
            self.last_pages.clone_from(&pages);
        } else {
            self.last_pages[..pages.len()].clone_from_slice(&pages);
        }

        self.update_warnings();
        let has_error = self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error);
        let built = pages.len() as u64;
        let missed = updated_pages.len() as u64;
        let mut metrics = CompileMetrics {
            cache_hits: built.saturating_sub(missed),
            cache_misses: missed,
            passes: 1,
            pages_built: u32::try_from(built).unwrap_or(u32::MAX),
            ..CompileMetrics::default()
        };
        metrics.finalize_hit_rate();
        Ok(CompileOutput {
            updated_pages,
            resources: Arc::new(self.resources.clone()),
            properties: Arc::clone(&self.last_properties),
            font_data: self.embeddable_fonts(),
            image_data: self.asset_resolver.image_data().clone(),
            diagnostics: self
                .diagnostics
                .iter()
                .cloned()
                .chain(self.last_warnings.iter().map(XdvWarning::to_diagnostic))
                .collect(),
            converged: self.finished && !has_error,
            metrics,
            pages,
        })
    }

    /// Takes the warnings of the pages that were typeset. A rewind forgets those of the pages
    /// that are typeset again, because the readers that hold them are restored.
    fn update_warnings(&mut self) {
        let mut warnings = self.readers.warnings().to_vec();
        if !self.complete {
            // Pages that this run did not reach keep their warnings, as they keep their content.
            let reached = self.pages.len();
            for old in &self.last_warnings {
                if old.page_index as usize >= reached
                    && !warnings.iter().any(|new| new.message == old.message)
                {
                    warnings.push(old.clone());
                }
            }
        }
        self.last_warnings = warnings;
    }

    fn embeddable_fonts(&self) -> BTreeMap<hlx_scene::ContentHash, Arc<[u8]>> {
        let data = self.asset_resolver.font_data();
        self.resources
            .fonts()
            .filter_map(|font| {
                let bytes = data.get(&font.content_hash)?;
                Some((font.content_hash, Arc::clone(bytes)))
            })
            .collect()
    }
}

impl CompilerBackend for StreamedTexBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        self.root_file = Some(root_file);
        self.spans
            .ensure_indexed(root_file, vfs)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn notify_vfs_change(&mut self, _changed_files: &[FileId], _vfs: &Vfs) {
        // The host tells the engine about changes, and spans are indexed by content.
    }

    fn compile_viewport(
        &mut self,
        vfs: &Vfs,
        viewport_page: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.output(vfs, Some(viewport_page), cancel)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.output(vfs, None, cancel)
            .map_err(TexBridgeError::into_backend_error)
    }

    fn has_pending_work(&self) -> bool {
        !self.stream.queue().events.is_empty()
    }

    fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.spans.span_table(file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.spans.line_index(file_id)
    }
}

fn new_readers(config: &TexBridgeConfig) -> Readers {
    Readers {
        page_count: 0,
        xdv: XdvTranslator::new(config.default_page_size, config.page_origin_pt),
        pdf: PdfPageTranslator::new(),
        synctex: SyncTexStream::new(),
    }
}
