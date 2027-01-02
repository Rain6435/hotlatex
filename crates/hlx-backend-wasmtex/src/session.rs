//! Typesets one document with XeTeX and, after edits, repeats only what follows the first change.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use hlx_backend::CancelToken;
use hlx_backend_tex::TexPageStream;
use hlx_index::{Job, Pass as IndexPass};
use hlx_vfs::{ContentHash, Vfs};
use wasmtime::{Module, Store};

use crate::biber;
use crate::bibliography;
use crate::checkpoint::{self, PageFormat, Pass};
use crate::config::WasmTexConfig;
use crate::error::WasmTexError;
use crate::figures::{Figures, converted_name, original_of};
use crate::format::{
    TexFormat, asks_for_dvips, asks_for_hypertex, asks_for_lualatex, asks_for_xelatex,
    has_figures_for_pdf, has_other_output,
};
use crate::host::{Cache, HostState, ReadRecord, is_source};
use crate::project::{Change, Project, SharedProject, WORK, lock};
use crate::runtime::{self, Outcome, Pygments, Runtime};

/// Passes after which cross-references that keep changing are left as they are.
const MAX_PASSES: u32 = 5;

/// The same for LuaHBTeX, whose libraries want to know the last two.
const LUATEX_ENVIRONMENT: [&str; 4] = [
    "HLX_PAGES=1",
    "TEXMFCNF=/texmf/web2c/luatex",
    "PATH=/bin",
    "HOME=/work",
];

/// Lets pdfTeX describe its pages, and find the files of pdfLaTeX before those of XeLaTeX.
const PDFTEX_ENVIRONMENT: [&str; 2] = [
    "HLX_PAGES=1",
    "TEXINPUTS=.;!!/texmf/tex/{latex,generic,plain,}//",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// A pass has to begin from nothing.
    Start,
    /// The engine continues with its memory as it is.
    Resume,
    /// TeX has reached the end of the document, but BibTeX, Biber and MakeIndex have not seen the citations and
    /// index entries yet.
    Bibliography,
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

type FileHash = (String, Option<ContentHash>);

/// What BibTeX made of the citations.
struct BibtexRun {
    /// The commands in the `.aux` files, which also change for other reasons.
    commands: String,
    /// The other files that it read.
    files: Vec<FileHash>,
    /// The output, or `None` if the project's own file is better or there is none.
    bibliography: Option<Vec<u8>>,
}

/// Finished run of MakeIndex.
struct IndexRun {
    job: Job,
    /// The files that it read.
    files: Vec<FileHash>,
    /// The output, or `None` if there is none.
    sorted: Option<Vec<u8>>,
    warnings: Vec<String>,
}

/// What Biber made of the citations.
struct BiberRun {
    /// The files that it read.
    files: Vec<FileHash>,
    /// The output, or `None` if there is none.
    bibliography: Option<Vec<u8>>,
    warnings: Vec<String>,
}

pub(crate) struct Session {
    runtime: Arc<Runtime>,
    config: WasmTexConfig,
    project: SharedProject,
    stream: TexPageStream,
    format: TexFormat,
    /// The format that a run with another one asked for, and what that run had read.
    asked_format: Option<(TexFormat, Vec<(String, ReadRecord)>)>,
    job_name: String,
    /// The engine of the current pass.
    store: Option<Store<HostState>>,
    state: State,
    passes: u32,
    /// Whether the cross-references of the last pass were up to date.
    settled: bool,
    /// Whether the last pass wrote PostScript figures.
    has_new_figures: bool,
    last_edit: Option<Change>,
    bibtex_run: Option<BibtexRun>,
    biber_run: Option<BiberRun>,
    /// What MakeIndex has sorted, by the file that it wrote.
    indexes: BTreeMap<String, IndexRun>,
    /// Files with results of Pygments that the project has.
    listings: BTreeSet<String>,
    /// What LuaLaTeX has found out about the fonts of the project.
    font_cache: Cache,
    /// Files that the last pass wrote, if it reached its end.
    written: Option<Vec<String>>,
    /// Problems that TeX does not know about.
    notes: Vec<String>,
    /// Why the engine could not go back to a checkpoint after the last edit.
    restart_reason: Option<String>,
    /// Log of a run in [`State::Bibliography`].
    finished_log: String,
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
        let figures = Arc::new(Figures::new(Arc::clone(&runtime.tree)));
        let project = Project::new(vfs.clone(), main.to_owned(), figures);
        let mut session = Self {
            runtime,
            config,
            project: Arc::new(Mutex::new(project)),
            stream,
            format: TexFormat::PdfLatex,
            asked_format: None,
            job_name: job_name.to_owned(),
            store: None,
            state: State::Start,
            passes: 0,
            settled: false,
            has_new_figures: false,
            last_edit: None,
            bibtex_run: None,
            biber_run: None,
            notes: Vec::new(),
            indexes: BTreeMap::new(),
            listings: BTreeSet::new(),
            font_cache: Cache::default(),
            written: None,
            restart_reason: None,
            finished_log: String::new(),
        };
        session.format = session.wanted_format()?;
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

    pub(crate) fn restart_reason(&self) -> Option<&String> {
        self.restart_reason.as_ref()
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
        // Specials name figures that TeX itself never opens, so no checkpoint depends on them.
        let is_figure_new = self.store.as_ref().is_some_and(|store| {
            let reads = &store.data().files.reads;
            let mut others = touched.iter().filter(|path| !reads.contains_key(*path));
            match self.format {
                TexFormat::PdfLatex | TexFormat::XeLatex => others.any(|path| is_postscript(path)),
                // They also name headers and plots.
                TexFormat::Latex => others.any(|path| !is_source(path)),
                TexFormat::PdfTex | TexFormat::LuaLatex | TexFormat::Plain => false,
            }
        });
        if changes.is_empty() && !is_figure_new {
            return Ok(());
        }
        let is_font_new = touched.iter().any(|path| is_font(path));
        if is_font_new {
            self.font_cache = Cache::default();
        }
        self.passes = 0;
        self.restart_reason = None;
        self.forget_asked_format()?;
        let format = self.wanted_format()?;
        // LaTeX does not write a file from `filecontents` again if it exists, so changes there need
        // a fresh start.
        if format != self.format || changes.iter().any(|change| change.in_contained_file) {
            self.use_format(format, vfs);
            return Ok(());
        }
        self.last_edit = changes.pop();
        // The files that LuaLaTeX prepared for the old font are also in the running engine.
        if is_figure_new || is_font_new && self.format == TexFormat::LuaLatex {
            self.discard();
            return Ok(());
        }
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
            if self.state == State::Bibliography {
                if !self.finish_bibliography(cancel)? {
                    return Ok(Progress::Cancelled);
                }
                continue;
            }
            match self.step(pages.unwrap_or(usize::MAX), cancel)? {
                Outcome::Paused => {}
                Outcome::Aborted => {
                    self.discard();
                    return Ok(Progress::Cancelled);
                }
                Outcome::Exited(status) => self.finish_pass(status)?,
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
            let is_lua = self.format == TexFormat::LuaLatex;
            let other_engine = match self.format {
                TexFormat::PdfTex | TexFormat::Latex | TexFormat::Plain => self.runtime.pdftex()?,
                TexFormat::LuaLatex => self.runtime.luahbtex()?,
                TexFormat::PdfLatex | TexFormat::XeLatex => None,
            };
            let output = match other_engine {
                Some(_) if self.format == TexFormat::Latex => PageFormat::Dvi,
                Some(_) => PageFormat::Pdf,
                None => PageFormat::Xdv,
            };
            let edit = self.last_edit.clone();
            let is_plain = self.format == TexFormat::Plain;
            let pass = Pass::new(self.stream.clone(), &self.job_name, output, is_plain, edit);
            let main = lock(&self.project).main().to_owned();
            let [program, name] = match output {
                PageFormat::Pdf if is_lua => ["/texmf/bin/luahbtex", "-progname=lualatex"],
                PageFormat::Pdf if is_plain => ["/texmf/bin/pdftex", "-progname=pdftex"],
                PageFormat::Pdf => ["/texmf/bin/pdftex", "-progname=pdflatex"],
                PageFormat::Dvi => ["/texmf/bin/pdftex", "-progname=latex"],
                PageFormat::Xdv => ["/texmf/bin/xetex", "-progname=xelatex"],
            };
            let mut arguments = vec![
                program.to_owned(),
                format!("-fmt={}", self.format.name()),
                name.to_owned(),
                "-interaction=nonstopmode".to_owned(),
                "-synctex=-1".to_owned(),
                // LaTeX only looks for converted figures if it could convert them itself, and
                // `minted` wants to give commands, too. The host answers them without any program.
                "-shell-escape".to_owned(),
            ];
            if is_lua {
                // Otherwise, it would load its library for network connections with that.
                arguments.push("--nosocket".to_owned());
            }
            if output == PageFormat::Xdv {
                arguments.push("-no-pdf".to_owned());
            }
            arguments.extend([format!("-jobname={}", self.job_name), main]);
            let mut state = self.host_state(arguments, Some(pass));
            if is_lua {
                state.cache = Arc::clone(&self.font_cache);
                // The first value of a variable counts.
                state.environment = LUATEX_ENVIRONMENT.map(str::to_owned).to_vec();
            } else if output != PageFormat::Xdv {
                state
                    .environment
                    .extend(PDFTEX_ENVIRONMENT.map(str::to_owned));
                if is_plain {
                    // Some files for plain TeX have namesakes for LaTeX.
                    let path = "TEXINPUTS=.;!!/texmf/tex/{plain,amstex,generic,latex,}//";
                    state
                        .environment
                        .retain(|entry| !entry.starts_with("TEXINPUTS="));
                    state.environment.push(path.to_owned());
                }
            }
            let module = other_engine.unwrap_or_else(|| self.runtime.xetex());
            let (mut store, instance) = self.runtime.instantiate(module, state)?;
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

    fn finish_pass(&mut self, status: i32) -> Result<(), WasmTexError> {
        self.passes += 1;
        let mut log = self.log();
        let is_lua = self.format == TexFormat::LuaLatex;
        let asked = if is_lua {
            None
        } else if asks_for_lualatex(&log) && self.runtime.luahbtex()?.is_some() {
            Some(TexFormat::LuaLatex)
        } else if self.format != TexFormat::XeLatex && asks_for_xelatex(&log) {
            Some(TexFormat::XeLatex)
        } else if self.format == TexFormat::PdfTex && self.is_for_dvips(&log)? {
            // XeTeX draws figures for both.
            Some(match self.runtime.has_latex()? {
                true if !asks_for_hypertex(&log) && !self.has_figures_for_pdf()? => {
                    TexFormat::Latex
                }
                _ => TexFormat::PdfLatex,
            })
        } else if self.format == TexFormat::Latex
            && (has_figures_for_pdf(&log) || self.has_figures_for_pdf()?)
        {
            Some(TexFormat::PdfLatex)
        } else if self.asked_format.is_none() && has_other_output(&log, self.format) {
            match self.format {
                TexFormat::Latex => Some(TexFormat::PdfTex),
                _ => self.runtime.has_latex()?.then_some(TexFormat::Latex),
            }
        } else {
            None
        };
        if let Some(format) = asked {
            self.asked_format = Some((format, self.own_reads()?));
            let vfs = lock(&self.project).vfs().clone();
            self.use_format(format, &vfs);
            return Ok(());
        }
        if let Some(store) = &self.store {
            self.font_cache = store.data().updated_cache();
            checkpoint::finish(store.data());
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
            // Files of a run that broke off may end in the middle of a command, on which the next
            // run would break off as well.
            let is_usable = !is_broken_off(&log) && (status == 0 || self.shipped() > 0);
            let outputs = store.data().project_outputs().filter(|_| is_usable);
            let mut written = Vec::new();
            let mut project = lock(&self.project);
            for (path, bytes) in outputs {
                written.push(path.to_owned());
                let is_result = [".log", ".xdv", ".dvi", ".synctex", ".synctex(busy)"]
                    .iter()
                    .any(|extension| path.ends_with(extension))
                    || path == self.output_name("pdf");
                if !is_result {
                    // The pages that show it are drawn already. Specials for dvips also name
                    // headers and plots.
                    let is_for_dvips = self.format == TexFormat::Latex
                        && !store.data().files.reads.contains_key(path);
                    self.has_new_figures |= (is_postscript(path) || is_for_dvips)
                        && project.read(path)?.as_deref() != Some(bytes);
                    project.write(path, bytes);
                }
            }
            self.written = is_usable.then_some(written);
            if matches!(self.format, TexFormat::PdfTex | TexFormat::LuaLatex) {
                for path in store.data().files.reads.keys() {
                    for warning in project.figures().warnings(path) {
                        log.push_str(&format!("\nLaTeX Warning: Figure `{path}': {warning}.\n\n"));
                    }
                }
            }
        }
        self.finished_log = log;
        self.state = State::Bibliography;
        Ok(())
    }

    /// Runs Pygments, BibTeX, Biber and MakeIndex if necessary, and decides whether the document is
    /// ready. Returns `false` if that was cancelled, in which case it has to be done again.
    fn finish_bibliography(&mut self, cancel: &CancelToken) -> Result<bool, WasmTexError> {
        let mut warnings = Vec::new();
        if !self.run_pygments(cancel, &mut warnings)?
            || !self.run_makeindex(cancel, &mut warnings)?
            || !self.run_biber(cancel, &mut warnings)?
        {
            return Ok(false);
        }
        let failure = match self.run_bibtex(cancel) {
            Ok(true) => None,
            Ok(false) => return Ok(false),
            Err(error) => Some(error),
        };
        let mut log = std::mem::take(&mut self.finished_log);
        if let Some(error) = failure {
            log.push_str(&format!("\n! BibTeX: {error}.\n"));
        }
        for warning in warnings {
            log.push_str(&format!("\nLaTeX Warning: {warning}.\n\n"));
        }
        self.stream.finish(log);
        // Another pass is due if a file that this one read has changed, such as the `.aux` file.
        self.settled = !std::mem::take(&mut self.has_new_figures) && self.is_current()?;
        self.state = if self.settled || self.passes >= MAX_PASSES {
            State::Idle
        } else {
            State::Repeat
        };
        Ok(true)
    }

    /// Whether the files that the last pass read are the same now.
    fn is_current(&self) -> Result<bool, WasmTexError> {
        let Some(store) = &self.store else {
            return Ok(false);
        };
        let mut project = lock(&self.project);
        for (path, record) in &store.data().files.reads {
            if !same_contents(&project.read(path)?, &record.contents) {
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
            Ok(true) => {
                self.state = State::Resume;
                // What LuaLaTeX prepared for fonts after that point is not lost.
                if let Some(store) = &mut self.store {
                    store.data_mut().cache = Arc::clone(&self.font_cache);
                }
            }
            Ok(false) => self.discard(),
            // An engine that cannot go back is as good as none. The document is only slower to
            // appear, but that should not go unnoticed.
            Err(error) => {
                let error = runtime::failure(error, self.store.as_ref());
                self.restart_reason = Some(format!(
                    "the document was typeset again from its start, because {error}"
                ));
                self.discard();
            }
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

    /// What the last pass read of the project's own files.
    fn own_reads(&self) -> Result<Vec<(String, ReadRecord)>, WasmTexError> {
        let mut reads = Vec::new();
        let project = lock(&self.project);
        for (path, record) in self
            .store
            .iter()
            .flat_map(|store| &store.data().files.reads)
        {
            if same_contents(&project.read_vfs(path)?, &record.contents) {
                reads.push((path.clone(), record.clone()));
            }
        }
        Ok(reads)
    }

    /// Gives the other engines another chance if what they had read has changed.
    /// Edits in the text do not count, as each would cost a run of an engine that cannot be used.
    fn forget_asked_format(&mut self) -> Result<(), WasmTexError> {
        let project = lock(&self.project);
        for (path, record) in self.asked_format.iter().flat_map(|(_, reads)| reads) {
            let contents = project.read_vfs(path)?;
            let is_same = match (&record.contents, &contents) {
                (Some(old), Some(new)) if is_source(path) => setup_lines(old).eq(setup_lines(new)),
                _ => false,
            };
            if !is_same && !record.allows(contents.as_ref()) {
                drop(project);
                self.asked_format = None;
                break;
            }
        }
        Ok(())
    }

    /// Whether the last run wanted figures that the project has for pdfTeX only.
    fn has_figures_for_pdf(&self) -> Result<bool, WasmTexError> {
        const FOR_PDF: [&str; 4] = ["pdf", "png", "jpg", "jpeg"];
        let project = lock(&self.project);
        let reads = self.store.iter();
        for (path, record) in reads.flat_map(|store| &store.data().files.reads) {
            let Some((stem, extension)) = path.rsplit_once('.') else {
                continue;
            };
            if original_of(path).is_some_and(|original| project.has_file(&original)) {
                continue;
            }
            let has = |extension: &&str| project.has_file(&format!("{stem}.{extension}"));
            // LaTeX for dvips tries `.eps` last.
            let is_wanted = match record.contents {
                Some(_) => FOR_PDF.contains(&extension),
                None => extension == "eps",
            };
            if is_wanted && FOR_PDF.iter().any(has) && !["eps", "ps"].iter().any(has) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the last run looked for figures that only `dvips` draws, and pdfTeX does not, or told
    /// LaTeX that another program follows it.
    fn is_for_dvips(&self, log: &str) -> Result<bool, WasmTexError> {
        if asks_for_dvips(log) {
            return Ok(true);
        }
        let leaves_out_specials = log.contains("Non-PDF special ignored");
        let project = lock(&self.project);
        let reads = self.store.iter();
        let reads: Vec<_> = reads.flat_map(|store| &store.data().files.reads).collect();
        for (path, record) in &reads {
            let is_found = record.contents.is_some();
            // Packages such as epsfig read the bounding box and leave the rest to dvips.
            let is_lost = is_found
                && match converted_name(path) {
                    Some(name) => !reads.iter().any(|(read, _)| **read == name),
                    None => is_postscript(path),
                };
            // pdfLaTeX tries this extension last, and dvips has one more.
            let other = path.strip_suffix(".eps").filter(|_| !is_found);
            let has_other = match other {
                Some(stem) => project.read_vfs(&format!("{stem}.ps"))?.is_some(),
                None => false,
            };
            // Handwritten specials, which pdfTeX leaves out.
            let has_special = leaves_out_specials
                && is_source(path)
                && record.contents.as_deref().is_some_and(|source| {
                    let has = |word: &[u8]| source.windows(word.len()).any(|part| part == word);
                    DVIPS_SPECIALS.iter().any(|word| has(word.as_bytes()))
                });
            if is_lost || has_other || has_special {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn wanted_format(&self) -> Result<TexFormat, WasmTexError> {
        if let Some((format, _)) = &self.asked_format {
            return Ok(*format);
        }
        let has_pdftex = self.runtime.pdftex()?.is_some();
        Ok(match TexFormat::of(&self.main_source()?) {
            TexFormat::Plain if has_pdftex && self.runtime.tree.has_format(TexFormat::Plain)? => {
                TexFormat::Plain
            }
            // Bundles without plain TeX say what is wrong in the words of LaTeX.
            TexFormat::Plain | TexFormat::PdfLatex if has_pdftex => TexFormat::PdfTex,
            TexFormat::Plain => TexFormat::PdfLatex,
            TexFormat::Latex if !self.runtime.has_latex()? => match has_pdftex {
                true => TexFormat::PdfTex,
                false => TexFormat::PdfLatex,
            },
            // XeLaTeX can do most of what documents want from LuaLaTeX.
            TexFormat::LuaLatex if self.runtime.luahbtex()?.is_none() => TexFormat::XeLatex,
            format => format,
        })
    }

    fn main_source(&self) -> Result<Arc<[u8]>, WasmTexError> {
        Ok(lock(&self.project).main_source()?.unwrap_or_default())
    }

    /// Starts the document again, perhaps with another format, without what earlier runs
    /// wrote.
    fn use_format(&mut self, format: TexFormat, vfs: &Vfs) {
        self.format = format;
        self.passes = 0;
        self.bibtex_run = None;
        self.biber_run = None;
        self.indexes.clear();
        self.listings.clear();
        let mut project = lock(&self.project);
        let main = project.main().to_owned();
        let figures = Arc::clone(project.figures());
        *project = Project::new(vfs.clone(), main, figures);
        drop(project);
        self.discard();
    }

    fn output_name(&self, extension: &str) -> String {
        format!("{}.{extension}", self.job_name)
    }

    /// Returns `false` if BibTeX was cancelled.
    fn run_bibtex(&mut self, cancel: &CancelToken) -> Result<bool, WasmTexError> {
        let aux = self.output_name("aux");
        let bbl = self.output_name("bbl");
        let commands = bibliography::commands(&mut lock(&self.project), &aux)?;
        let Some(commands) = commands else {
            if self.bibtex_run.take().is_some() && self.biber_run.is_none() {
                lock(&self.project).forget(&bbl);
            }
            self.notes.clear();
            return Ok(true);
        };
        if let Some(run) = &self.bibtex_run
            && run.commands == commands
            && self.is_unchanged(&run.files)?
        {
            // The project may have a new file of its own.
            if let Some(bibliography) = &run.bibliography {
                lock(&self.project).write(&bbl, bibliography);
            }
            return Ok(true);
        }
        self.notes.clear();
        let arguments = vec!["/texmf/bin/bibtex".to_owned(), self.job_name.clone()];
        let Some((_, store)) = self.run_program(self.runtime.bibtex()?, arguments, cancel)? else {
            return Ok(false);
        };
        let state = store.data();
        let output = |extension| format!("{WORK}/{}.{extension}", self.job_name);
        let log = String::from_utf8_lossy(state.output(&output("blg"))).into_owned();
        let missing = bibliography::missing_sources(&log);
        self.notes = missing.map(|line| format!("BibTeX: {line}")).collect();
        let bibliography = state.output(&output("bbl"));
        let keep_supplied = !self.notes.is_empty() && self.has_own_file(&bbl)?;
        let is_usable = !bibliography.is_empty() && !keep_supplied;
        let bibliography = is_usable.then(|| bibliography.to_vec());
        match &bibliography {
            Some(bibliography) => lock(&self.project).write(&bbl, bibliography),
            None => lock(&self.project).forget(&bbl),
        }
        let reads = state.files.reads.keys();
        let files = self.hash_files(reads.filter(|path| !path.ends_with(".aux")))?;
        self.bibtex_run = Some(BibtexRun {
            commands,
            files,
            bibliography,
        });
        Ok(true)
    }

    /// Runs a program that is not TeX to its end. Returns its status, or `None` if it was cancelled.
    fn run_program(
        &self,
        module: &Module,
        arguments: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<Option<(i32, Store<HostState>)>, WasmTexError> {
        let state = self.host_state(arguments, None);
        let (mut store, instance) = self.runtime.instantiate(module, state)?;
        let start = instance.get_typed_func::<(), ()>(&mut store, "_start");
        let start = start.map_err(|error| WasmTexError::Protocol(error.to_string()))?;
        let status = self.finish_program(&mut store, cancel, move |store| start.call(store, ()))?;
        Ok(status.map(|status| (status, store)))
    }

    fn finish_program(
        &self,
        store: &mut Store<HostState>,
        cancel: &CancelToken,
        call: impl FnOnce(&mut Store<HostState>) -> wasmtime::Result<()> + Send,
    ) -> Result<Option<i32>, WasmTexError> {
        store.data_mut().watchdog.resume(cancel);
        match self.runtime.run(store, call) {
            Outcome::Exited(status) => Ok(Some(status)),
            Outcome::Failed(error) => Err(error),
            Outcome::Aborted => Ok(None),
            Outcome::Paused => Err(WasmTexError::Protocol("it reached a safe point".to_owned())),
        }
    }

    /// Makes the bibliography if the last pass wrote a control file for Biber. Returns `false` if
    /// that was cancelled.
    fn run_biber(
        &mut self,
        cancel: &CancelToken,
        warnings: &mut Vec<String>,
    ) -> Result<bool, WasmTexError> {
        let control = self.output_name("bcf");
        let Some(written) = &self.written else {
            return Ok(true);
        };
        let output = self.output_name("bbl");
        if !written.contains(&control) {
            if self.biber_run.take().is_some() {
                // BibTeX may be next, or the file that came with the project.
                lock(&self.project).forget(&output);
            }
            return Ok(true);
        }
        let run = match self.biber_run.take() {
            Some(run) if self.is_unchanged(&run.files)? => run,
            old => match self.make_bibliography(cancel) {
                Ok(Some(run)) => run,
                Ok(None) => {
                    // The next attempt decides about this one.
                    self.biber_run = old;
                    return Ok(false);
                }
                Err(error) => {
                    warnings.push(format!("Biber stopped: {error}"));
                    lock(&self.project).forget(&output);
                    return Ok(true);
                }
            },
        };
        // Papers from arXiv often come with the finished `.bbl` file only, which counts again if
        // there is no new one.
        match &run.bibliography {
            Some(bibliography) => lock(&self.project).write(&output, bibliography),
            None => lock(&self.project).forget(&output),
        }
        warnings.extend(run.warnings.iter().cloned());
        self.biber_run = Some(run);
        Ok(true)
    }

    /// Runs Biber. Returns `None` if that was cancelled.
    fn make_bibliography(&self, cancel: &CancelToken) -> Result<Option<BiberRun>, WasmTexError> {
        let control = self.output_name("bcf");
        let output = self.output_name("bbl");
        let Some(module) = self.runtime.biber()? else {
            let warning =
                format!("`{output}' cannot be made, because the TeX files are without Biber");
            return Ok(Some(BiberRun {
                files: Vec::new(),
                bibliography: None,
                warnings: if self.has_own_file(&output)? {
                    Vec::new()
                } else {
                    vec![warning]
                },
            }));
        };
        let arguments = vec!["biber".to_owned(), control];
        let state = self.host_state(arguments, None);
        let (mut store, instance) = self.runtime.instantiate(module, state)?;
        store.data_mut().watchdog.expect_no_progress();
        let loaded = self.runtime.loaded_biber.get();
        let result = self.finish_program(&mut store, cancel, move |store| match loaded {
            Some(loaded) => biber::resume(store, &instance, loaded),
            None => {
                let start = instance.get_typed_func::<(), ()>(&mut *store, "_start")?;
                start.call(store, ())
            }
        });
        if let Ok(None) = result {
            return Ok(None);
        }
        if let Some(loaded) = store.data_mut().loaded.take() {
            self.runtime.loaded_biber.get_or_init(|| loaded);
        }

        let state = store.data();
        let written: BTreeSet<&str> = state.project_outputs().map(|(path, _)| path).collect();
        let reads = state.files.reads.keys();
        let files = self.hash_files(reads.filter(|path| !written.contains(path.as_str())))?;
        let bibliography = state.output(&format!("{WORK}/{output}"));
        // It also exits with an error if it only left out an entry. After a worse one, it writes
        // nothing.
        let is_usable = result.is_ok() && !bibliography.is_empty();
        let bibliography = is_usable.then(|| bibliography.to_vec());
        let warnings = match result {
            // A run that takes too long or crashes would do so again.
            Err(error) => vec![format!("Biber stopped: {error}")],
            Ok(_) => biber::warnings(&String::from_utf8_lossy(state.terminal()), is_usable),
        };
        Ok(Some(BiberRun {
            files,
            bibliography,
            warnings,
        }))
    }

    /// Sorts the indexes and glossaries whose entries have changed. Returns `false` if that was
    /// cancelled.
    fn run_makeindex(
        &mut self,
        cancel: &CancelToken,
        warnings: &mut Vec<String>,
    ) -> Result<bool, WasmTexError> {
        let (Some(written), Some(store)) = (&self.written, &self.store) else {
            return Ok(true);
        };
        let written: Vec<&str> = written.iter().map(String::as_str).collect();
        let reads = &store.data().files.reads;
        let read: Vec<&str> = reads.keys().map(String::as_str).collect();
        let pass = IndexPass {
            job_name: &self.job_name,
            log: &self.finished_log,
            written: &written,
            read: &read,
        };
        let plan = hlx_index::plan(&pass, |path| {
            let contents = lock(&self.project).read(path)?;
            Ok::<_, WasmTexError>(contents.map(|bytes| bytes.to_vec()))
        })?;
        warnings.extend(plan.warnings);

        let mut known = std::mem::take(&mut self.indexes);
        for job in plan.jobs {
            let output = job.output.clone();
            let is_current = match known.get(&output) {
                Some(run) => run.job == job && self.is_unchanged(&run.files)?,
                None => false,
            };
            let old = known.remove(&output);
            let run = match old {
                Some(run) if is_current => run,
                old => match self.sort_index(job, cancel) {
                    Ok(Some(run)) => run,
                    Ok(None) => {
                        // The next attempt decides about these.
                        self.indexes.append(&mut known);
                        self.indexes.extend(old.map(|run| (output, run)));
                        return Ok(false);
                    }
                    Err(error) => {
                        warnings.push(format!("MakeIndex stopped: {error}"));
                        lock(&self.project).forget(&output);
                        continue;
                    }
                },
            };
            // Also after a run that is not repeated, as the project may have a new file of its own.
            match &run.sorted {
                Some(sorted) => lock(&self.project).write(&output, sorted),
                None => lock(&self.project).forget(&output),
            }
            warnings.extend(run.warnings.iter().cloned());
            self.indexes.insert(output, run);
        }
        // Lists that the document no longer has.
        for output in known.keys() {
            lock(&self.project).forget(output);
        }
        Ok(true)
    }

    /// Lets Pygments highlight the code that the last pass could only show without colours. Returns
    /// `false` if that was cancelled.
    fn run_pygments(
        &mut self,
        cancel: &CancelToken,
        warnings: &mut Vec<String>,
    ) -> Result<bool, WasmTexError> {
        let Some(store) = &self.store else {
            return Ok(true);
        };
        let state = store.data();
        let is_result = |path: &&String| path.starts_with(hlx_shell::RESULTS);
        let read: BTreeSet<&String> = state.files.reads.keys().filter(is_result).collect();
        // Listings that the document no longer has.
        self.listings.retain(|path| {
            let is_used = read.contains(path);
            if !is_used {
                lock(&self.project).forget(path);
            }
            is_used
        });
        let mut jobs = BTreeMap::new();
        for path in &read {
            if let Some(job) = state.requests.get(*path)
                && lock(&self.project).read(path)?.is_none()
            {
                jobs.insert(path.as_str(), job.as_str());
            }
        }
        if !jobs.is_empty() {
            let Some(pygments) = self.runtime.pygments()? else {
                warnings.push(
                    "Code has no colours, because the TeX files are without Pygments".to_owned(),
                );
                return Ok(true);
            };
            let Some(results) = self.highlight(pygments, &jobs, cancel)? else {
                return Ok(false);
            };
            for (path, result) in results {
                lock(&self.project).write(&path, &result);
                self.listings.insert(path);
            }
        }
        for path in &self.listings {
            let result = lock(&self.project).read(path)?;
            warnings.extend(result.and_then(|result| hlx_shell::warning(&result)));
        }
        Ok(true)
    }

    /// Returns the results of `jobs`, or `None` if that was cancelled.
    fn highlight(
        &self,
        pygments: &Pygments,
        jobs: &BTreeMap<&str, &str>,
        cancel: &CancelToken,
    ) -> Result<Option<BTreeMap<String, Vec<u8>>>, WasmTexError> {
        /// Where Python finds its modules.
        const LIBRARY: &str = "/python.zip";
        let arguments = ["python", "-S", "-B", LIBRARY].map(str::to_owned).to_vec();
        let mut state = self.host_state(arguments, None);
        // Lexers in the project are programs, which get to see nothing else of it.
        state.project = Arc::new(Mutex::new(Project::new(
            Vfs::new(),
            String::new(),
            Arc::default(),
        )));
        state.environment = [
            "PYTHONHOME=/".to_owned(),
            format!("PYTHONPATH={LIBRARY}"),
            "PYTHONHASHSEED=0".to_owned(),
        ]
        .to_vec();
        state.cache = Arc::new(BTreeMap::from([(
            LIBRARY.to_owned(),
            Arc::clone(&pygments.library),
        )]));
        let input = hlx_shell::batch(jobs.iter().map(|(path, job)| (*path, *job)));
        state.set_input(input.as_bytes());
        state.open_root();
        let (mut store, instance) = self.runtime.instantiate(&pygments.python, state)?;
        let result = self.finish_program(&mut store, cancel, move |store| {
            let start = instance.get_typed_func::<(), ()>(&mut *store, "_start")?;
            start.call(store, ())
        });
        let reason = match result {
            Ok(None) => return Ok(None),
            Ok(Some(_)) => store.data().last_words(),
            Err(error) => error.to_string(),
        };
        let mut results = BTreeMap::new();
        for path in jobs.keys() {
            let result = store.data().output(&format!("{WORK}/{path}"));
            if result.is_empty() {
                // This one is to blame, and would fail again. The next pass asks for the others.
                results.insert((*path).to_owned(), hlx_shell::failure(&reason));
                break;
            }
            results.insert((*path).to_owned(), result.to_vec());
        }
        Ok(Some(results))
    }

    /// Whether the project itself has a file, whatever TeX or another program wrote in its place.
    fn has_own_file(&self, path: &str) -> Result<bool, WasmTexError> {
        Ok(lock(&self.project).read_vfs(path)?.is_some())
    }

    fn is_unchanged(&self, files: &[FileHash]) -> Result<bool, WasmTexError> {
        Ok(self.hash_files(files.iter().map(|(path, _)| path))? == *files)
    }

    /// Returns `None` if that was cancelled.
    fn sort_index(&self, job: Job, cancel: &CancelToken) -> Result<Option<IndexRun>, WasmTexError> {
        let Some(module) = self.runtime.makeindex()? else {
            let output = &job.output;
            let warning =
                format!("`{output}' cannot be made, because the TeX files are without MakeIndex");
            return Ok(Some(IndexRun {
                files: Vec::new(),
                sorted: None,
                warnings: vec![warning],
                job,
            }));
        };
        let run = || {
            let program = std::iter::once("/texmf/bin/makeindex".to_owned());
            let arguments = program.chain(job.arguments.iter().cloned()).collect();
            self.run_program(module, arguments, cancel)
        };
        let transcript = |store: &Store<HostState>| {
            let bytes = store.data().output(&format!("{WORK}/{}", job.transcript));
            String::from_utf8_lossy(bytes).into_owned()
        };
        let Some((mut status, mut store)) = run()? else {
            return Ok(None);
        };
        let files = self.hash_files(store.data().files.reads.keys())?;

        if job.is_glossary && transcript(&store).contains("multiple encaps") {
            let entries = lock(&self.project).read(&job.input)?.unwrap_or_default();
            if let Some(repaired) = hlx_index::without_clashes(&entries) {
                lock(&self.project).write(&job.input, &repaired);
                let result = run();
                lock(&self.project).write(&job.input, &entries);
                match result? {
                    Some(second) => (status, store) = second,
                    None => return Ok(None),
                }
            }
        }

        let state = store.data();
        let sorted = state.output(&format!("{WORK}/{}", job.output));
        let sorted = (status == 0 && !sorted.is_empty()).then(|| sorted.to_vec());
        let terminal = String::from_utf8_lossy(state.terminal());
        let warnings = hlx_index::warnings(&job, status, &terminal, &transcript(&store));
        Ok(Some(IndexRun {
            job,
            files,
            sorted,
            warnings,
        }))
    }

    fn hash_files<'a>(
        &self,
        paths: impl Iterator<Item = &'a String>,
    ) -> Result<Vec<FileHash>, WasmTexError> {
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

/// How specials begin that only dvips takes.
const DVIPS_SPECIALS: [&str; 7] = [
    "{PSfile=",
    "{psfile=",
    "\\special{ps:",
    "\\special{\"",
    "\\special{!",
    "\\special{em:",
    "\\special{pn",
];

fn is_postscript(path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    ["eps", "ps"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
}

fn is_font(path: &str) -> bool {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    ["otf", "ttf", "ttc", "otc", "pfb", "afm"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
}

/// Whether a log says that TeX stopped before the end of the document.
fn is_broken_off(log: &str) -> bool {
    log.lines().any(|line| {
        line.trim_end().ends_with("Emergency stop.") || line.contains("==> Fatal error occurred")
    })
}

/// Lines of a source file that may decide which engine can typeset the document.
fn setup_lines(source: &[u8]) -> impl Iterator<Item = &[u8]> {
    const WORDS: [&str; 13] = [
        "\\document",
        "{document}",
        "package",
        "Package",
        "\\input",
        "\\include",
        "\\def",
        "command",
        "\\if",
        "\\fi",
        "\\special",
        "psf",
        "PSf",
    ];
    source.split(|byte| *byte == b'\n').filter(|line| {
        let has = |word: &&str| line.windows(word.len()).any(|part| part == word.as_bytes());
        WORDS.iter().any(has)
    })
}

fn same_contents(a: &Option<Arc<[u8]>>, b: &Option<Arc<[u8]>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

#[cfg(test)]
mod content_tests {
    use super::*;

    #[test]
    fn same_contents_handles_shared_equal_and_distinct_arcs() {
        let a: Arc<[u8]> = Arc::from(&b"hello"[..]);
        let a_clone = Arc::clone(&a);
        let b: Arc<[u8]> = Arc::from(&b"hello"[..]);
        let c: Arc<[u8]> = Arc::from(&b"world"[..]);
        assert!(same_contents(&Some(a.clone()), &Some(a_clone)));
        assert!(same_contents(&Some(a.clone()), &Some(b)));
        assert!(!same_contents(&Some(a.clone()), &Some(c)));
        assert!(same_contents(&None, &None));
        assert!(!same_contents(&Some(a), &None));
    }
}
