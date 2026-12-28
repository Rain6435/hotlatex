//! Typesets one document with XeTeX and, after edits, repeats only what follows the first change.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use hlx_backend::CancelToken;
use hlx_backend_tex::TexPageStream;
use hlx_vfs::{ContentHash, Vfs};
use wasmtime::Store;

use crate::bibliography;
use crate::checkpoint::{self, Pass};
use crate::config::WasmTexConfig;
use crate::error::WasmTexError;
use crate::format::{NEEDS_XELATEX, TexFormat, contained_files};
use crate::host::HostState;
use crate::project::{Change, Project, SharedProject, WORK, lock};
use crate::runtime::{Outcome, Runtime};

/// Passes after which cross-references that keep changing are left as they are.
const MAX_PASSES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// A pass has to begin from nothing.
    Start,
    /// The engine continues with its memory as it is.
    Resume,
    /// A pass is complete, but the document needs another one.
    Repeat,
    /// There is nothing to do.
    Idle,
}

/// How far [`Session::run`] got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    /// The wanted pages are ready, or the document has fewer.
    Reached,
    Cancelled,
}

/// What a BibTeX run depended on: the citations, and the files that it read.
type BibliographyInput = (String, Vec<(String, Option<ContentHash>)>);

pub(crate) struct Session {
    runtime: Arc<Runtime>,
    config: WasmTexConfig,
    project: SharedProject,
    stream: TexPageStream,
    format: TexFormat,
    /// Whether the document turned out to need XeLaTeX, whatever its source says.
    needs_xelatex: bool,
    /// Files that the document itself contains.
    contained: Vec<u8>,
    job_name: String,
    /// The engine of the current pass.
    store: Option<Store<HostState>>,
    state: State,
    passes: u32,
    /// Whether the cross-references of the last pass were up to date.
    settled: bool,
    last_edit: Option<Change>,
    /// Whether the project came with a `.bbl` file.
    has_bibliography: bool,
    bibliography_input: Option<BibliographyInput>,
    /// Problems that TeX does not know about.
    notes: Vec<String>,
}

impl Session {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        config: WasmTexConfig,
        stream: TexPageStream,
        vfs: &Vfs,
        main: &str,
    ) -> Result<Self, WasmTexError> {
        let name = main.rsplit('/').next().unwrap_or(main);
        let job_name = match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem,
            _ => name,
        };
        let mut session = Self {
            runtime,
            config,
            project: Arc::new(Mutex::new(Project::new(vfs.clone(), main.to_owned()))),
            stream,
            format: TexFormat::PdfLatex,
            needs_xelatex: false,
            contained: Vec::new(),
            job_name: job_name.to_owned(),
            store: None,
            state: State::Start,
            passes: 0,
            settled: false,
            last_edit: None,
            has_bibliography: false,
            bibliography_input: None,
            notes: Vec::new(),
        };
        session.format = session.wanted_format()?;
        session.contained = contained_files(&session.main_source()?);
        let bibliography = session.output_name("bbl");
        session.has_bibliography = lock(&session.project).read(&bibliography)?.is_some();
        Ok(session)
    }

    pub(crate) fn project(&self) -> &SharedProject {
        &self.project
    }

    pub(crate) fn passes(&self) -> u32 {
        self.passes
    }

    pub(crate) fn notes(&self) -> &[String] {
        &self.notes
    }

    /// Whether the document is complete.
    pub(crate) fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// Whether the document is complete and its cross-references are up to date.
    pub(crate) fn is_settled(&self) -> bool {
        self.is_idle() && self.settled
    }

    /// Takes over a new state of the project, in which the files `touched` may have changed.
    pub(crate) fn update(
        &mut self,
        vfs: &Vfs,
        touched: &BTreeSet<String>,
    ) -> Result<(), WasmTexError> {
        let mut changes = lock(&self.project).update(vfs, touched)?;
        if changes.is_empty() {
            return Ok(());
        }
        self.passes = 0;
        let format = self.wanted_format()?;
        // LaTeX does not write such a file again if it exists, so changes need a fresh start.
        let contained = contained_files(&self.main_source()?);
        if format != self.format || contained != self.contained {
            self.contained = contained;
            self.use_format(format, vfs);
            return Ok(());
        }
        self.last_edit = changes.pop();
        self.rewind()
    }

    /// Typesets until `pages` pages are complete, or all of them without `pages`.
    pub(crate) fn run(
        &mut self,
        pages: Option<usize>,
        cancel: &CancelToken,
    ) -> Result<Progress, WasmTexError> {
        loop {
            if cancel.is_cancelled() {
                return Ok(Progress::Cancelled);
            }
            if self.state == State::Idle || pages.is_some_and(|pages| self.shipped() >= pages) {
                return Ok(Progress::Reached);
            }
            if self.state == State::Repeat {
                self.rewind()?;
            }
            match self.step(pages.unwrap_or(usize::MAX), cancel)? {
                Outcome::Paused => {}
                Outcome::Aborted => {
                    self.discard();
                    return Ok(Progress::Cancelled);
                }
                Outcome::Exited(status) => self.finish_pass(status, cancel)?,
                Outcome::Failed(error) => self.give_up(&error),
            }
            // Pages behind the end of the document will not come, whatever the next pass does.
            if pages.is_some() && self.state == State::Repeat {
                return Ok(Progress::Reached);
            }
        }
    }

    fn shipped(&self) -> usize {
        let pass = self
            .store
            .as_ref()
            .and_then(|store| store.data().pass.as_ref());
        pass.map_or(0, |pass| pass.shipped)
    }

    /// Lets the engine work until it pauses or ends.
    fn step(&mut self, page_goal: usize, cancel: &CancelToken) -> Result<Outcome, WasmTexError> {
        let start = self.state == State::Start;
        let mut entry = None;
        if start {
            self.discard();
            self.stream.rewind(0);
            let pass = Pass::new(self.stream.clone(), &self.job_name, self.last_edit.clone());
            let main = lock(&self.project).main().to_owned();
            let arguments = vec![
                "/texmf/bin/xetex".to_owned(),
                format!("-fmt={}", self.format.name()),
                "-progname=xelatex".to_owned(),
                "-interaction=nonstopmode".to_owned(),
                "-synctex=-1".to_owned(),
                "-no-pdf".to_owned(),
                format!("-jobname={}", self.job_name),
                main,
            ];
            let state = self.host_state(arguments, Some(pass));
            let (mut store, instance) = self.runtime.instantiate(self.runtime.xetex(), state)?;
            let incompatible = |error: wasmtime::Error| WasmTexError::Protocol(error.to_string());
            checkpoint::connect(&mut store, &instance).map_err(incompatible)?;
            let function = instance.get_typed_func::<(), ()>(&mut store, "_start");
            entry = Some(function.map_err(incompatible)?);
            self.store = Some(store);
        }
        let Some(store) = self.store.as_mut() else {
            return Err(WasmTexError::Protocol(
                "there is no engine to continue".into(),
            ));
        };
        self.state = State::Resume;
        let state = store.data_mut();
        state.watchdog.resume(cancel);
        if let Some(pass) = state.pass.as_mut() {
            pass.page_goal = page_goal;
        }
        Ok(self.runtime.run(store, move |store| match entry {
            Some(start) => start.call(store, ()),
            None => checkpoint::resume(store),
        }))
    }

    fn host_state(&self, arguments: Vec<String>, pass: Option<Pass>) -> HostState {
        HostState::new(
            arguments,
            self.config.date,
            self.config.limits.clone(),
            Arc::clone(&self.project),
            Arc::clone(&self.runtime.tree),
            pass,
        )
    }

    fn finish_pass(&mut self, status: i32, cancel: &CancelToken) -> Result<(), WasmTexError> {
        self.passes += 1;
        let mut log = self.log();
        if self.format == TexFormat::PdfLatex && log.contains(NEEDS_XELATEX) {
            self.needs_xelatex = true;
            let vfs = lock(&self.project).vfs().clone();
            self.use_format(TexFormat::XeLatex, &vfs);
            return Ok(());
        }
        if let Some(store) = &self.store {
            // TeX itself says why it stops. The C library around it does so on the terminal only.
            if !ENDINGS.iter().any(|ending| log.contains(ending)) {
                let error = if store.data().limiter.denied {
                    let limit = store.data().limits.memory;
                    WasmTexError::MemoryLimit { limit }
                } else {
                    let reason = store.data().last_words();
                    WasmTexError::Crashed(format!("{reason} (status {status})"))
                };
                self.give_up(&error);
                return Ok(());
            }
            let mut project = lock(&self.project);
            for (path, bytes) in store.data().project_outputs() {
                let is_result = [".log", ".xdv", ".synctex", ".synctex(busy)"]
                    .iter()
                    .any(|extension| path.ends_with(extension));
                if !is_result {
                    project.write(path, bytes);
                }
            }
        }
        if let Err(error) = self.run_bibtex(cancel) {
            log.push_str(&format!("\n! BibTeX: {error}.\n"));
        }
        self.stream.finish(log);
        // Another pass is due if a file that this one read has changed, such as the `.aux` file.
        self.settled = self.is_current()?;
        self.state = if self.settled || self.passes >= MAX_PASSES {
            State::Idle
        } else {
            State::Repeat
        };
        Ok(())
    }

    /// Whether the files that the last pass read are the same now.
    fn is_current(&self) -> Result<bool, WasmTexError> {
        let Some(store) = &self.store else {
            return Ok(false);
        };
        let mut project = lock(&self.project);
        for (path, record) in &store.data().files.reads {
            if project.read(path)? != record.contents {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn rewind(&mut self) -> Result<(), WasmTexError> {
        let edit = self.last_edit.clone();
        let resumed = match self.store.as_mut() {
            Some(store) => checkpoint::rewind(store, edit),
            None => Ok(false),
        };
        match resumed {
            Ok(true) => self.state = State::Resume,
            // An engine that cannot go back is as good as none.
            Ok(false) | Err(_) => self.discard(),
        }
        Ok(())
    }

    fn discard(&mut self) {
        self.store = None;
        self.state = State::Start;
    }

    /// Ends the document where the engine failed.
    fn give_up(&mut self, error: &WasmTexError) {
        let log = self.log();
        self.discard();
        self.state = State::Idle;
        self.settled = false;
        self.stream
            .finish(format!("{log}\n! TeX stopped: {error}.\n"));
    }

    fn log(&mut self) -> String {
        let path = format!("{WORK}/{}", self.output_name("log"));
        let Some(store) = self.store.as_mut() else {
            return String::new();
        };
        store.data_mut().watchdog.resume(&CancelToken::new());
        // An engine that crashed may not be able to write the rest of its log.
        let _ = self.runtime.run(store, checkpoint::flush);
        String::from_utf8_lossy(store.data().output(&path)).into_owned()
    }

    fn wanted_format(&self) -> Result<TexFormat, WasmTexError> {
        if self.needs_xelatex {
            return Ok(TexFormat::XeLatex);
        }
        Ok(TexFormat::of(&self.main_source()?))
    }

    fn main_source(&self) -> Result<Arc<[u8]>, WasmTexError> {
        let mut project = lock(&self.project);
        let main = project.main().to_owned();
        Ok(project.read(&main)?.unwrap_or_default())
    }

    /// Starts the document again, perhaps with another format, without what earlier runs
    /// wrote.
    fn use_format(&mut self, format: TexFormat, vfs: &Vfs) {
        self.format = format;
        self.passes = 0;
        self.bibliography_input = None;
        let mut project = lock(&self.project);
        let main = project.main().to_owned();
        *project = Project::new(vfs.clone(), main);
        drop(project);
        self.discard();
    }

    fn output_name(&self, extension: &str) -> String {
        format!("{}.{extension}", self.job_name)
    }

    fn run_bibtex(&mut self, cancel: &CancelToken) -> Result<(), WasmTexError> {
        let aux = self.output_name("aux");
        let commands = bibliography::commands(&mut lock(&self.project), &aux)?;
        let Some(commands) = commands else {
            self.bibliography_input = None;
            self.notes.clear();
            return Ok(());
        };
        if let Some((known, files)) = &self.bibliography_input
            && *known == commands
            && self.hash_files(files.iter().map(|(path, _)| path))? == *files
        {
            return Ok(());
        }
        self.notes.clear();
        let arguments = vec!["/texmf/bin/bibtex".to_owned(), self.job_name.clone()];
        let state = self.host_state(arguments, None);
        let (mut store, instance) = self.runtime.instantiate(self.runtime.bibtex()?, state)?;
        let start = instance.get_typed_func::<(), ()>(&mut store, "_start");
        let start = start.map_err(|error| WasmTexError::Protocol(error.to_string()))?;
        store.data_mut().watchdog.resume(cancel);
        match self
            .runtime
            .run(&mut store, move |store| start.call(store, ()))
        {
            Outcome::Exited(_) => {}
            Outcome::Failed(error) => return Err(error),
            // The next pass runs it again.
            Outcome::Paused | Outcome::Aborted => return Ok(()),
        }
        let state = store.data();
        let output = |extension| format!("{WORK}/{}.{extension}", self.job_name);
        let log = String::from_utf8_lossy(state.output(&output("blg"))).into_owned();
        let missing = bibliography::missing_sources(&log);
        self.notes = missing.map(|line| format!("BibTeX: {line}")).collect();
        let bibliography = state.output(&output("bbl"));
        let keep_supplied = self.has_bibliography && !self.notes.is_empty();
        if !bibliography.is_empty() && !keep_supplied {
            lock(&self.project).write(&self.output_name("bbl"), bibliography);
        }
        // The commands stand for the `.aux` files, which also change for other reasons.
        let reads = state.files.reads.keys();
        let files = self.hash_files(reads.filter(|path| !path.ends_with(".aux")))?;
        self.bibliography_input = Some((commands, files));
        Ok(())
    }

    fn hash_files<'a>(
        &self,
        paths: impl Iterator<Item = &'a String>,
    ) -> Result<Vec<(String, Option<ContentHash>)>, WasmTexError> {
        let mut project = lock(&self.project);
        let mut files = Vec::new();
        for path in paths {
            let contents = project.read(path)?;
            let hash = contents.map(|bytes| ContentHash::hash_bytes(&bytes));
            files.push((path.clone(), hash));
        }
        Ok(files)
    }
}

/// What TeX writes at the end of its log.
const ENDINGS: [&str; 4] = [
    "Output written on ",
    "No pages of output",
    "Emergency stop",
    "Fatal error",
];
