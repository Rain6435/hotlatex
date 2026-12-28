//! [`CompilerBackend`] on top of [`Session`].

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use hlx_backend::{
    BackendError, CancelToken, CompileOutput, CompilerBackend, Diagnostic, DiagnosticCode, Severity,
};
use hlx_backend_tex::{StreamedTexBackend, TexPageStream};
use hlx_span::{LineIndex, SpanId, SpanTable};
use hlx_vfs::{BundleProvider, FileId, Vfs};

use crate::config::WasmTexConfig;
use crate::error::WasmTexError;
use crate::project::{AssetFiles, SharedProject};
use crate::runtime::Runtime;
use crate::session::{Progress, Session};

/// Backend that typesets with XeTeX in WebAssembly.
///
/// XeTeX stops at checkpoints on its way through the document. After an edit it goes back to the
/// last one before the change and repeats only what follows. The pages go through the same
/// translator as those of the web app.
pub struct WasmTexBackend {
    config: WasmTexConfig,
    runtime: Arc<Runtime>,
    pages: StreamedTexBackend,
    stream: TexPageStream,
    assets: Arc<AssetFiles>,
    /// Project of the session, for the translator.
    project: Arc<Mutex<Option<SharedProject>>>,
    session: Option<Session>,
    /// Files that changed since the last compilation.
    touched: BTreeSet<String>,
}

impl fmt::Debug for WasmTexBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmTexBackend")
            .field("config", &self.config)
            .field("pages", &self.pages)
            .finish_non_exhaustive()
    }
}

impl WasmTexBackend {
    /// Loads the engine and the list of packages. This takes about a second, unless
    /// [`WasmTexConfig::module_cache`] has the compiled engine.
    pub fn new(config: WasmTexConfig) -> Result<Self, WasmTexError> {
        let runtime = Arc::new(Runtime::load(&config)?);
        let project = Arc::new(Mutex::new(None));
        let assets = AssetFiles::new(Arc::clone(&runtime.tree), Arc::clone(&project));
        let assets = Arc::new(assets);
        let stream = TexPageStream::new();
        Ok(Self {
            pages: new_pages(&stream, &assets),
            config,
            runtime,
            stream,
            assets,
            project,
            session: None,
            touched: BTreeSet::new(),
        })
    }

    fn open(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), WasmTexError> {
        let main = vfs.path(root_file)?.to_owned();
        vfs.read(root_file)?;
        self.stream = TexPageStream::new();
        self.pages = new_pages(&self.stream, &self.assets);
        self.touched.clear();
        let session = Session::new(
            Arc::clone(&self.runtime),
            self.config.clone(),
            self.stream.clone(),
            vfs,
            &main,
        )?;
        let mut project = self.project.lock().unwrap_or_else(PoisonError::into_inner);
        *project = Some(Arc::clone(session.project()));
        self.session = Some(session);
        Ok(())
    }

    fn compile(
        &mut self,
        vfs: &Vfs,
        viewport_page: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        let session = self.session.as_mut().ok_or(BackendError::RootNotOpened)?;
        session.update(vfs, &self.touched)?;
        self.touched.clear();
        let wanted = viewport_page.map(|page| page as usize + 1);
        if session.run(wanted, cancel)? == Progress::Cancelled {
            return Err(BackendError::Cancelled);
        }
        let mut output = match viewport_page {
            Some(page) => self.pages.compile_viewport(vfs, page, cancel)?,
            None => self.pages.converge_background(vfs, cancel)?,
        };
        if output.pages.is_empty() {
            let errors = output.diagnostics.iter();
            let first = errors
                .filter(|diagnostic| diagnostic.severity == Severity::Error)
                .map(|diagnostic| diagnostic.message.clone())
                .next();
            let reason = first.unwrap_or_else(|| "the document is empty".to_owned());
            return Err(WasmTexError::NoPages(reason).into());
        }
        output.converged &= session.is_settled();
        output.metrics.passes = session.passes().max(1);
        let warning = |code: DiagnosticCode| {
            move |message: &String| (Severity::Warning, code, message.clone())
        };
        let notes = session.notes().iter();
        let notes = notes.map(warning(DiagnosticCode::MissingFile));
        let restart = session.restart_reason();
        let restart = restart.map(warning(DiagnosticCode::Unsupported));
        let errors = self.assets.errors().into_iter();
        let errors = errors.map(|error| (Severity::Error, DiagnosticCode::MissingFile, error));
        output
            .diagnostics
            .extend(
                notes
                    .chain(restart)
                    .chain(errors)
                    .map(|(severity, code, message)| {
                        Diagnostic::new(severity, code, SpanId::DETACHED, None, message, None)
                    }),
            );
        Ok(output)
    }
}

fn new_pages(stream: &TexPageStream, assets: &Arc<AssetFiles>) -> StreamedTexBackend {
    let assets: Arc<dyn BundleProvider> = Arc::<AssetFiles>::clone(assets);
    StreamedTexBackend::new(stream.clone(), assets)
}

impl CompilerBackend for WasmTexBackend {
    fn open_root(&mut self, root_file: FileId, vfs: &Vfs) -> Result<(), BackendError> {
        self.open(root_file, vfs)?;
        self.pages.open_root(root_file, vfs)
    }

    fn notify_vfs_change(&mut self, changed_files: &[FileId], vfs: &Vfs) {
        let paths = changed_files.iter().filter_map(|file| vfs.path(*file).ok());
        self.touched.extend(paths.map(str::to_owned));
    }

    fn compile_viewport(
        &mut self,
        vfs: &Vfs,
        viewport_page: u32,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.compile(vfs, Some(viewport_page), cancel)
    }

    fn converge_background(
        &mut self,
        vfs: &Vfs,
        cancel: &CancelToken,
    ) -> Result<CompileOutput, BackendError> {
        self.compile(vfs, None, cancel)
    }

    fn has_pending_work(&self) -> bool {
        let session = self.session.as_ref();
        session.is_some_and(|session| !session.is_idle()) || self.pages.has_pending_work()
    }

    fn span_table(&self, file_id: FileId) -> Option<SpanTable> {
        self.pages.span_table(file_id)
    }

    fn line_index(&self, file_id: FileId) -> Option<LineIndex> {
        self.pages.line_index(file_id)
    }
}
