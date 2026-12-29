//! Compiles real documents with the engines and packages that `tools/xetex-wasm` builds.
//!
//! `HLX_TEX_DIR=/path/to/site cargo test --release -p hlx-backend-wasmtex -- --ignored --nocapture`
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use hlx_backend::{BackendError, CancelToken, CompileOutput, CompilerBackend, Severity};
use hlx_backend_wasmtex::{
    BundleSource, DirectoryBundle, ModuleCache, WasmTexBackend, WasmTexConfig, WasmTexError,
};
use hlx_scene::{BlendMode, FontResource, GroupItem, SceneHash, SceneItem, SceneKind};
use hlx_span::SpanId;
use hlx_vfs::Vfs;

fn tex_dir() -> PathBuf {
    let directory = std::env::var_os("HLX_TEX_DIR");
    PathBuf::from(directory.expect("HLX_TEX_DIR must name the files built by tools/xetex-wasm"))
}

/// Whether the bundle has LuaHBTeX, which `tools/luatex-wasm` builds.
fn has_luatex() -> bool {
    tex_dir().join("luahbtex-lualatex.fmt.gz").exists()
}

/// Whether the bundle has pdfTeX, which `tools/pdftex-wasm` builds.
fn has_pdftex() -> bool {
    tex_dir().join("pdftex-pdflatex.fmt.gz").exists()
}

fn config() -> WasmTexConfig {
    let mut config = WasmTexConfig::new(tex_dir());
    config.module_cache = ModuleCache::Directory(std::env::temp_dir().join("hlx-wasmtex-tests"));
    config
}

/// Paths and contents.
type Files = Vec<(String, Vec<u8>)>;

struct Document {
    vfs: Vfs,
    backend: WasmTexBackend,
}

impl Document {
    fn new(files: Files, config: WasmTexConfig) -> Self {
        let mut vfs = Vfs::new();
        for (path, bytes) in files {
            vfs.mount_file(&path, bytes).unwrap();
        }
        Self::open(vfs, config)
    }

    fn open(vfs: Vfs, config: WasmTexConfig) -> Self {
        let root = vfs.file_id("main.tex").unwrap().unwrap();
        let mut backend = WasmTexBackend::new(config).unwrap();
        backend.open_root(root, &vfs).unwrap();
        Self { vfs, backend }
    }

    fn text(source: &str) -> Self {
        let main = ("main.tex".to_owned(), source.as_bytes().to_vec());
        Self::new(vec![main], config())
    }

    fn corpus(project: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus");
        Self::new(read_tree(&root.join(project)), config())
    }

    fn converge(&mut self) -> CompileOutput {
        let cancel = CancelToken::new();
        self.backend
            .converge_background(&self.vfs, &cancel)
            .unwrap()
    }

    fn viewport(&mut self, page: u32) -> CompileOutput {
        let cancel = CancelToken::new();
        self.backend
            .compile_viewport(&self.vfs, page, &cancel)
            .unwrap()
    }

    /// Replaces the first `old` in a file.
    fn replace(&mut self, path: &str, old: &str, new: &str) {
        let file = self.vfs.file_id(path).unwrap().unwrap();
        let source = self.vfs.read_bytes(file).unwrap();
        let start = std::str::from_utf8(&source).unwrap().find(old);
        let start = start.unwrap_or_else(|| panic!("no `{old}` in {path}"));
        self.replace_at(path, start, old, new);
    }

    fn replace_at(&mut self, path: &str, start: usize, old: &str, new: &str) {
        let file = self.vfs.file_id(path).unwrap().unwrap();
        let summary = self.vfs.apply_edit(file, start..start + old.len(), new);
        self.backend.notify_edit(&summary.unwrap(), &self.vfs);
    }

    fn mount(&mut self, path: &str, contents: &str) {
        let file = self.vfs.mount_file(path, contents.as_bytes().to_vec());
        self.backend.notify_vfs_change(&[file.unwrap()], &self.vfs);
    }

    /// Compares the current pages with those of a backend that knows nothing about earlier edits.
    fn assert_like_new(&mut self, what: &str) -> CompileOutput {
        let edited = self.converge();
        assert!(edited.converged, "{what}: {:?}", errors(&edited));
        let fresh = Self::open(self.vfs.clone(), config()).converge();
        let pairs = hashes(&edited).into_iter().zip(hashes(&fresh));
        let different: Vec<usize> = pairs
            .enumerate()
            .filter_map(|(page, (edited, fresh))| (edited != fresh).then_some(page + 1))
            .collect();
        assert_eq!(edited.pages.len(), fresh.pages.len(), "{what}");
        assert_eq!(different, [0; 0], "{what}: pages differ");
        edited
    }
}

fn hashes(output: &CompileOutput) -> Vec<SceneHash> {
    output.pages.iter().map(|page| page.pdf_hash).collect()
}

fn errors(output: &CompileOutput) -> Vec<String> {
    let errors = output.diagnostics.iter();
    errors
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

fn messages(output: &CompileOutput) -> String {
    let messages = output.diagnostics.iter();
    messages
        .map(|found| format!("{}\n", found.message))
        .collect()
}

/// Returns every file below `directory`, with its relative path.
fn read_tree(directory: &Path) -> Files {
    let mut files = Vec::new();
    let mut waiting = vec![directory.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                waiting.push(path);
            } else {
                let name = path.strip_prefix(directory).unwrap().to_str().unwrap();
                files.push((name.replace('\\', "/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    files
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn the_corpus_compiles() {
    for (project, pages) in [
        ("ieee_twocolumn", 2..=4),
        ("thesis_multifile", 50..=70),
        ("accessible_report", 2..=5),
        ("tikz_slides", 3..=3),
    ] {
        let mut document = Document::corpus(project);
        let output = document.converge();
        // This one uses a command that only the built-in backend knows.
        let expected: &[&str] = match project {
            "accessible_report" => &["Undefined control sequence."],
            _ => &[],
        };
        assert_eq!(errors(&output), expected, "{project}");
        assert_eq!(output.converged, expected.is_empty(), "{project}");
        assert!(!messages(&output).contains("undefined"), "{project}");
        let count = output.pages.len();
        println!("{project}: {count} pages, {} passes", output.metrics.passes);
        assert!(pages.contains(&count), "{project} has {count} pages");
        assert!(!document.backend.has_pending_work());
        // Nothing changed, so there is nothing to typeset.
        assert_eq!(document.converge().updated_pages, [0; 0]);
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn edits_give_the_same_pages_as_a_new_compilation() {
    let mut document = Document::corpus("thesis_multifile");
    let original = hashes(&document.converge());

    let edit = ("Relative positions solve", "Relative places solve");
    document.replace("chapters/ch3.tex", edit.0, edit.1);
    let output = document.assert_like_new("edit of an included file");
    let updated = output.updated_pages.len();
    println!(
        "edit of chapter 3 changed {updated} of {} pages",
        original.len()
    );
    assert!((1..10).contains(&updated));
    document.replace("chapters/ch3.tex", edit.1, edit.0);
    assert_eq!(hashes(&document.converge()), original, "undo");

    let edit = ("\\begin{document}", "\\linespread{1.1}\n\\begin{document}");
    document.replace("main.tex", edit.0, edit.1);
    document.assert_like_new("edit of the preamble");
    document.replace("main.tex", edit.1, edit.0);
    assert_eq!(
        hashes(&document.converge()),
        original,
        "undo in the preamble"
    );

    // The new section moves the numbers in the table of contents, and references to them.
    let edit = (
        "\\subsection{Error Tolerance}",
        "\\subsection{New}\\newpage Text.\n\\subsection{Error Tolerance}",
    );
    document.replace("chapters/ch2.tex", edit.0, edit.1);
    let output = document.assert_like_new("new section");
    assert!(output.updated_pages[0] < 3, "the table of contents changed");
    document.replace("chapters/ch2.tex", edit.1, edit.0);
    assert_eq!(hashes(&document.converge()), original, "undo of a section");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_label_changes_pages_before_it() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\begin{document}\nSee section~\\ref{end}.\n\\newpage\n\
         Middle.\n\\newpage\n\\section{Last}\\label{end}\nEnd.\n\\end{document}\n",
    );
    let original = hashes(&document.converge());
    document.replace("main.tex", "Middle.", "\\section{First}");
    let output = document.assert_like_new("new number");
    assert_eq!(output.updated_pages, [0, 1, 2]);
    document.replace("main.tex", "\\section{First}", "Middle.");
    assert_eq!(hashes(&document.converge()), original);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn the_viewport_comes_before_the_rest() {
    let mut document = Document::corpus("thesis_multifile");
    let first = document.viewport(2);
    assert_eq!(first.pages.len(), 3);
    assert!(!first.converged && document.backend.has_pending_work());
    // Edits before, in and behind the part that is typeset already.
    document.replace("chapters/ch5.tex", "The ", "Every ");
    document.replace("chapters/ch1.tex", "The ", "Every ");
    assert_eq!(document.viewport(0).pages.len(), 1);
    document.replace("chapters/ch1.tex", "Every ", "Each ");
    document.assert_like_new("several edits at once");
    // The document has no such page.
    let last = document.converge().pages.len();
    document.replace("chapters/ch5.tex", "Every ", "Each ");
    assert_eq!(document.viewport(1000).pages.len(), last);
    document.assert_like_new("viewport behind the end");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn bibtex_follows_citations_and_databases() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\begin{document}\nOne \\cite{one}.\n\
         \\bibliographystyle{plain}\\bibliography{refs}\n\\end{document}\n",
    );
    let output = document.converge();
    assert!(messages(&output).contains("I couldn't open database file refs.bib"));

    let entry = |key, title| format!("@misc{{{key}, author={{A. Author}}, title={{{title}}}}}\n");
    let both = entry("one", "First") + &entry("two", "Second");
    document.mount("refs.bib", &both);
    let output = document.assert_like_new("new database");
    assert!(!messages(&output).contains("undefined"));
    let original = hashes(&output);

    document.replace("main.tex", "\\cite{one}", "\\cite{one,two}");
    let output = document.assert_like_new("new citation");
    assert!(!messages(&output).contains("undefined"));
    document.mount("refs.bib", &both.replace("Second", "Other"));
    let updated = document.assert_like_new("changed database").updated_pages;
    assert_eq!(updated, [0]);
    document.replace("main.tex", "\\cite{one,two}", "\\cite{one}");
    assert_eq!(hashes(&document.converge()), original);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_supplied_bibliography_stays_without_its_database() {
    let main = "\\documentclass{article}\n\\begin{document}\nOne \\cite{one}.\n\
                \\bibliographystyle{plain}\\bibliography{refs}\n\\end{document}\n";
    let bbl = "\\begin{thebibliography}{1}\n\\bibitem{one} Supplied.\n\\end{thebibliography}\n";
    let files = [("main.tex", main), ("main.bbl", bbl)];
    let files = files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec()));
    let output = Document::new(files.to_vec(), config()).converge();
    assert!(
        !messages(&output).contains("undefined"),
        "{}",
        messages(&output)
    );
}

/// Entries sorted into another order than that of the text, with a style of the project.
const INDEXED: &str = "\\documentclass{article}\n\\usepackage{imakeidx}\n\
    \\makeindex[options=-s dots.ist]\\makeindex[name=people]\n\\begin{document}\n\
    One\\index{zebra}\\index[people]{Lamport}\\newpage\nTwo\\index{apple}\\index[people]{Knuth}\n\
    \\printindex\\printindex[people]\n\\end{document}\n";

fn words(output: &CompileOutput) -> String {
    let texts = texts(output).into_iter().map(|(text, _)| text);
    texts.collect()
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn indexes_follow_their_entries_and_styles() {
    for xetex in [false, true] {
        let main = if xetex {
            INDEXED.replace("{imakeidx}", "{fontspec,imakeidx}")
        } else {
            INDEXED.to_owned()
        };
        // Glyphs of XeTeX's own fonts have no text here.
        let check = |output: &CompileOutput, text: &str| {
            let words = words(output);
            assert!(xetex || words.contains(text), "{words}");
        };
        let mut document = Document::text(&main);
        let output = document.converge();
        assert!(
            messages(&output).contains("dots.ist not found"),
            "{}",
            messages(&output)
        );
        check(&output, "Knuth,2Lamport,1");

        document.mount("dots.ist", "delim_0 \" at \"\n");
        let output = document.assert_like_new("new style");
        check(&output, "appleat2zebraat1");
        assert!(
            !messages(&output).contains("MakeIndex"),
            "{}",
            messages(&output)
        );

        document.replace("main.tex", "\\newpage", "\\newpage\\null\\newpage");
        let output = document.assert_like_new("entry on another page");
        check(&output, "appleat3zebraat1");
        document.mount("dots.ist", "delim_0 \" on \"\n");
        let output = document.assert_like_new("changed style");
        check(&output, "appleon3zebraon1");

        // As after a run of TeX Live in the same folder.
        document.mount(
            "people.ind",
            "\\begin{theindex}\\item Foreign\\end{theindex}\n",
        );
        let output = document.assert_like_new("sorted file of the project");
        check(&output, "Knuth,3Lamport,1");

        document.replace("main.tex", "\\index[people]{Lamport}", "");
        document.replace("main.tex", "\\index[people]{Knuth}", "");
        let output = document.assert_like_new("index without entries");
        assert!(!words(&output).contains("Knuth"), "{}", words(&output));
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn glossaries_and_symbols_are_sorted() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\usepackage[acronym]{glossaries}\\makeglossaries\n\
         \\usepackage{nomencl}\\makenomenclature\n\
         \\newglossaryentry{tex}{name=TeX,description={a program}}\n\
         \\newglossaryentry{cat}{name=cat,description={an animal}}\n\
         \\newacronym{pdf}{PDF}{portable document format}\n\
         \\begin{document}\n\\gls{tex} \\gls{cat} \\gls[format=textbf]{cat} \\gls{pdf}\n\
         \\nomenclature{m}{mass}\\nomenclature{c}{speed}\n\
         \\printglossaries\\printnomenclature\n\\end{document}\n",
    );
    let output = document.converge();
    let text = words(&output);
    // The normal and the bold page number are the same page, so only one of them stays.
    assert!(text.contains("catananimal.1TeXaprogram.1"), "{text}");
    assert!(text.contains("PDFportabledocumentformat.1"), "{text}");
    assert!(text.contains("cspeedmmass"), "{text}");
    assert!(
        !messages(&output).contains("MakeIndex"),
        "{}",
        messages(&output)
    );

    document.replace("main.tex", "\\gls{tex} ", "");
    let text = words(&document.assert_like_new("entry without a use"));
    assert!(!text.contains("TeXaprogram"), "{text}");
}

/// The TeX files without one of the programs.
struct Without(&'static str, DirectoryBundle);

impl BundleSource for Without {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        if name.starts_with(self.0) {
            return Ok(None);
        }
        self.1.read(name)
    }

    fn location(&self) -> String {
        self.1.location()
    }
}

fn config_without(program: &'static str) -> WasmTexConfig {
    let bundle = Without(program, DirectoryBundle::new(tex_dir()));
    WasmTexConfig {
        module_cache: config().module_cache,
        ..WasmTexConfig::with_bundle(Arc::new(bundle))
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_missing_makeindex_is_reported() {
    let files = vec![("main.tex".to_owned(), INDEXED.as_bytes().to_vec())];
    let output = Document::new(files, config_without("makeindex")).converge();
    assert!(output.converged);
    let messages = messages(&output);
    assert!(messages.contains("without MakeIndex"), "{messages}");
}

const WITH_BIBER: &str = "\\documentclass{article}\\usepackage{biblatex}\n\
    \\addbibresource{refs.bib}\n\\begin{document}\nOne \\cite{one}.\n\\newpage\nWord\n\
    \\printbibliography\n\\end{document}\n";

fn book(key: &str, author: &str) -> String {
    format!("@book{{{key}, author={{{author}}}, title={{Title}}, date={{2020-05}}}}\n")
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn biber_follows_citations_and_databases() {
    let mut document = Document::text(WITH_BIBER);
    let output = document.converge();
    assert!(messages(&output).contains("Biber: Cannot find 'refs.bib'!"));

    let both = book("one", "Zuse, Konrad") + &book("two", "Émilie Ångström");
    document.mount("refs.bib", &both);
    let output = document.assert_like_new("new database");
    let text = words(&output);
    assert!(text.contains("KonradZuse"), "{text}");
    assert!(
        !messages(&output).contains("Biber"),
        "{}",
        messages(&output)
    );
    let original = hashes(&output);

    document.replace("main.tex", "\\cite{one}", "\\cite{one,two}");
    let text = words(&document.assert_like_new("new citation"));
    // Sorted by the last names, whose accents do not count.
    let place = |name| {
        text.rfind(name)
            .unwrap_or_else(|| panic!("no {name} in {text}"))
    };
    assert!(place("Angstr") < place("Zuse"), "{text}");

    document.mount("refs.bib", &both.replace("Konrad", "Horst"));
    let output = document.assert_like_new("changed database");
    assert!(words(&output).contains("HorstZuse"));
    document.mount("refs.bib", &both);
    document.replace("main.tex", "\\cite{one,two}", "\\cite{one}");
    assert_eq!(hashes(&document.converge()), original);

    document.replace("main.tex", "Word", "Words");
    document.assert_like_new("edit of the text");
    document.replace("main.tex", "\\cite{one}", "\\cite{other}");
    let output = document.assert_like_new("citation without an entry");
    assert!(messages(&output).contains("database entry for 'other'"));
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn biber_leaves_out_a_broken_entry_only() {
    let mut document = Document::text(&WITH_BIBER.replace("{one}", "{one,two}"));
    let database = book("one", "Konrad Zuse") + &book("two", "Too, Many, Commas, In, It");
    document.mount("refs.bib", &database);
    let output = document.converge();
    assert!(
        messages(&output).contains("Biber: "),
        "{}",
        messages(&output)
    );
    let text = words(&output);
    assert!(text.contains("KonradZuse"), "{text}");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_document_can_change_between_biber_and_bibtex() {
    let mut document = Document::text(WITH_BIBER);
    document.mount("refs.bib", &book("one", "Konrad Zuse"));
    document.mount(
        "main.bbl",
        "\\begin{thebibliography}{1}\n\\bibitem{one} Supplied.\n\\end{thebibliography}\n",
    );
    let first = hashes(&document.assert_like_new("with Biber"));

    let to_bibtex = [
        (
            "\\usepackage{biblatex}\n\\addbibresource{refs.bib}",
            "\\bibliographystyle{plain}",
        ),
        ("\\printbibliography", "\\bibliography{refs}"),
    ];
    for _ in 0..2 {
        for (biber, bibtex) in to_bibtex {
            document.replace("main.tex", biber, bibtex);
        }
        let text = words(&document.assert_like_new("with BibTeX"));
        assert!(text.contains("KonradZuse"), "{text}");
        document.replace("main.tex", "\\bibliography{refs}", "\\bibliography{none}");
        let text = words(&document.assert_like_new("without a database"));
        assert!(text.contains("Supplied"), "{text}");
        document.replace("main.tex", "\\bibliography{none}", "\\bibliography{refs}");
        for (biber, bibtex) in to_bibtex {
            document.replace("main.tex", bibtex, biber);
        }
        assert_eq!(hashes(&document.converge()), first);
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn cancelling_biber_loses_nothing() {
    let database: String = (0..300)
        .map(|n| book(&format!("k{n}"), "Konrad Zuse"))
        .collect();
    let source = WITH_BIBER.replace("\\printb", "\\nocite{*}\\printb");
    let mut document = Document::text(&source);
    document.mount("refs.bib", &database);
    // TeX needs much less than a second for its first pass, and Biber more than one.
    for delay in [800, 1200, 1600] {
        let cancel = CancelToken::new();
        let remote = cancel.clone();
        let timer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay));
            remote.cancel();
            Instant::now()
        });
        let vfs = document.vfs.clone();
        let result = document.backend.converge_background(&vfs, &cancel);
        let waited = Instant::now().saturating_duration_since(timer.join().unwrap());
        println!(
            "cancelled after {delay} ms: {}, returned after {waited:?}",
            result.is_err()
        );
        assert!(waited < Duration::from_millis(900));
    }
    document.assert_like_new("cancelled bibliography");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_supplied_bibliography_replaces_biber() {
    let database = book("one", "Konrad Zuse");
    let files = |list: &[(&str, &[u8])]| -> Files {
        let list = list
            .iter()
            .map(|(path, text)| ((*path).to_owned(), text.to_vec()));
        list.collect()
    };
    let main = ("main.tex", WITH_BIBER.as_bytes());
    let output = Document::new(files(&[main]), config_without("biber")).converge();
    assert!(
        messages(&output).contains("without Biber"),
        "{}",
        messages(&output)
    );

    // Made by TeX Live's Biber for this document.
    let bibliography = include_bytes!("fixtures/biber.bbl");
    for (list, config) in [
        (vec![main, ("main.bbl", bibliography)], config()),
        (
            vec![
                main,
                ("main.bbl", bibliography),
                ("refs.bib", database.as_bytes()),
            ],
            config_without("biber"),
        ),
    ] {
        let text = words(&Document::new(files(&list), config).converge());
        assert!(text.contains("SuppliedZuse"), "{text}");
    }
    // A database that is there counts more.
    let list = [
        main,
        ("main.bbl", bibliography),
        ("refs.bib", database.as_bytes()),
    ];
    let text = words(&Document::new(files(&list), config()).converge());
    assert!(text.contains("KonradZuse"), "{text}");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn files_that_the_document_writes_can_be_read_back() {
    let mut document = Document::text(
        "\\begin{filecontents}{part.tex}\nWritten by the document.\\newpage Two.\n\
         \\end{filecontents}\n\\documentclass{article}\n\\begin{document}\n\\input{part}\n\
         \\end{document}\n",
    );
    assert_eq!(document.converge().pages.len(), 2);
    document.replace("main.tex", "Two.", "Two.\\newpage Three.");
    assert_eq!(document.assert_like_new("written file").pages.len(), 3);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn files_that_an_included_file_contains_are_written_again() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\begin{document}\n\\input{outer}\\input{inner}\n\
         \\end{document}\n",
    );
    let outer = "\\begin{filecontents}{inner.tex}\nOne.\n\\end{filecontents}\n";
    document.mount("outer.tex", outer);
    assert_eq!(document.converge().pages.len(), 1);
    document.replace("outer.tex", "One.", "One.\\newpage Two.");
    assert_eq!(document.assert_like_new("contained file").pages.len(), 2);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn opentype_fonts_get_xelatex() {
    for loads in [
        "\\usepackage{fontspec}\\setmainfont{TeX Gyre Pagella}",
        // The source itself does not say that it needs XeLaTeX.
        "\\usepackage{mystyle}",
    ] {
        let source = format!(
            "\\documentclass{{article}}\n{loads}\n\\begin{{document}}\nGrüße Ελλάδα\n\\end{{document}}\n"
        );
        let mut document = Document::text(&source);
        document.mount("mystyle.sty", "\\RequirePackage{fontspec}\n");
        let output = document.converge();
        assert_eq!(errors(&output), [""; 0], "{loads}");
        assert!(output.converged && output.pages.len() == 1);
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn documents_can_stop_to_need_xelatex() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\input{pre}\n\\begin{document}\nGo on.\n\\end{document}\n",
    );
    document.mount("pre.tex", "\\usepackage{fontspec}\n");
    assert_eq!(errors(&document.converge()), [""; 0]);
    // Edits elsewhere do not try pdfTeX again.
    document.replace("main.tex", "Go on.", "Go on and on.");
    document.assert_like_new("with fontspec");
    document.replace("pre.tex", "\\usepackage{fontspec}", "\\relax");
    document.assert_like_new("without fontspec");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn untrusted_documents_are_contained() {
    let document = |body: &str| {
        let source = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\nStart.\n{body}\n\\end{{document}}\n"
        );
        let mut config = config();
        config.limits.stall = Duration::from_secs(2);
        config.limits.pages = 50;
        config.limits.output = 4 << 20;
        Document::new(vec![("main.tex".to_owned(), source.into_bytes())], config)
    };
    let failure = |body: &str| {
        let mut document = document(body);
        let start = Instant::now();
        let output = document
            .backend
            .converge_background(&document.vfs, &CancelToken::new());
        assert!(start.elapsed() < Duration::from_secs(20), "{body}");
        match output {
            Ok(output) => errors(&output).join("\n"),
            Err(error) => error.to_string(),
        }
    };
    for (body, expected) in [
        // Loops without output, in the expansion of macros and in commands.
        ("\\def\\x{\\x}\\x", "endless loop"),
        ("\\def\\x{\\relax\\x}\\x", "endless loop"),
        ("\\loop\\iftrue\\repeat", "endless loop"),
        // Endless output.
        ("\\loop x\\newpage\\iftrue\\repeat", "more than 50 pages"),
        (
            "\\newwrite\\w\\immediate\\openout\\w=big.txt \
          \\loop\\immediate\\write\\w{xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx}\\iftrue\\repeat",
            "more output than allowed",
        ),
        // Endless memory, which TeX limits itself.
        ("\\def\\x{\\x x}\\x", "TeX capacity exceeded"),
        ("\\def\\x{\\hbox\\bgroup\\x}\\x", "TeX capacity exceeded"),
        ("\\input{missing}", "`missing.tex' not found"),
        ("\\includegraphics{missing}", "Undefined control sequence"),
    ] {
        let found = failure(body);
        assert!(found.contains(expected), "{body}: {found}");
    }

    // Files outside the project do not exist, and there are no other programs.
    let probe = "\\newread\\r\\openin\\r=/etc/passwd \\ifeof\\r\\else\\newpage\\fi\n\
                 \\openin\\r=../../etc/passwd \\ifeof\\r\\else\\newpage\\fi\n\
                 \\immediate\\write18{echo text > shell.tex}\n\
                 \\IfFileExists{shell.tex}{\\newpage}{}Only page.";
    let output = document(probe).converge();
    assert_eq!((output.pages.len(), errors(&output)), (1, vec![]));

    // The document recovers from a failure.
    let mut document = document("Text.\\relax");
    let original = hashes(&document.converge());
    document.replace("main.tex", "\\relax", "\\def\\x{\\x}\\x");
    let output = document.converge();
    assert!(
        errors(&output)[0].contains("endless loop"),
        "{:?}",
        errors(&output)
    );
    assert_eq!(output.pages.len(), 1, "the last pages stay");
    document.replace("main.tex", "\\def\\x{\\x}\\x", "\\relax");
    assert_eq!(hashes(&document.converge()), original);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn deep_recursion_is_an_error() {
    let mut nested = String::from("\\documentclass{article}\n\\begin{document}\n\\newcount\\n\n");
    nested.push_str("\\n=0");
    nested.push_str(&"\\ifnum0=0".repeat(20_000));
    nested.push_str("\\relax\n\\end{document}\n");
    let mut document = Document::text(&nested);
    let vfs = document.vfs.clone();
    let result = document
        .backend
        .converge_background(&vfs, &CancelToken::new());
    let message = result.unwrap_err().to_string();
    assert!(message.contains("TeX capacity exceeded"), "{message}");
    // The backend is as good as new.
    document.replace("main.tex", &"\\ifnum0=0".repeat(20_000), "1 Text.");
    let output = document.assert_like_new("shorter document");
    assert_eq!((output.pages.len(), errors(&output)), (1, vec![]));
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn a_document_recovers_after_it_broke_off() {
    let body = "\\section{One}\\label{one}\\newpage\n\\section{Two} See \\ref{one}.";
    let source = |body: &str| {
        format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n")
    };
    let mut document = Document::text(&source(body));
    let original = hashes(&document.converge());
    for broken in [
        // The file ends in the middle of an argument, on the second page and before the first.
        ("Two}", "Two"),
        ("\\section{One}", "\\csname "),
        ("\\documentclass", "\\documentclas"),
    ] {
        document.replace("main.tex", broken.0, broken.1);
        let vfs = document.vfs.clone();
        let result = document
            .backend
            .converge_background(&vfs, &CancelToken::new());
        assert!(result.map_or(true, |output| !errors(&output).is_empty()));
        document.replace("main.tex", broken.1, broken.0);
        assert_eq!(hashes(&document.converge()), original, "{broken:?}");
    }

    // The first run ever breaks off.
    let mut document = Document::text(&source("\\section{A}\\textbf{"));
    let vfs = document.vfs.clone();
    let _ = document
        .backend
        .converge_background(&vfs, &CancelToken::new());
    document.replace("main.tex", "\\textbf{", "\\textbf{B}");
    document.assert_like_new("after a first run that broke off");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn millions_of_items_on_a_page_take_seconds() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\begin{document}\n\\shipout\\hbox{\\xleaders\\hbox to 1000sp\
         {\\vrule width 1sp height 1pt\\hss}\\hskip 5000pt}\n\\end{document}\n",
    );
    let start = Instant::now();
    let output = document.converge();
    let elapsed = start.elapsed();
    println!("{} items in {elapsed:.1?}", output.pages[0].items.len());
    assert!(output.pages[0].items.len() > 300_000);
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn sizes_of_files_are_current() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\begin{document}\n\\ifdefined\\filesize\\else\n\
         \\let\\filesize\\pdffilesize\\fi Size: \\filesize{part.tex}\n\\end{document}\n",
    );
    document.mount("part.tex", "short");
    let original = hashes(&document.converge());
    document.replace("part.tex", "short", "much longer");
    let output = document.assert_like_new("another size");
    assert_ne!(hashes(&output), original);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn cancelling_returns_soon_and_loses_nothing() {
    let mut document = Document::corpus("thesis_multifile");
    let cancel = CancelToken::new();
    cancel.cancel();
    let vfs = document.vfs.clone();
    let result = document.backend.converge_background(&vfs, &cancel);
    assert!(matches!(result, Err(BackendError::Cancelled)));

    for delay in [30, 150, 400] {
        let cancel = CancelToken::new();
        let remote = cancel.clone();
        let timer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay));
            remote.cancel();
            Instant::now()
        });
        let result = document.backend.converge_background(&vfs, &cancel);
        let end = Instant::now();
        let waited = end.saturating_duration_since(timer.join().unwrap());
        println!(
            "cancelled after {delay} ms: {}, returned after {waited:?}",
            result.is_err()
        );
        assert!(waited < Duration::from_millis(700));
    }
    document.assert_like_new("cancelled compilation");

    // This one never gets to a safe point.
    let mut endless = Document::text(
        "\\documentclass{article}\n\\begin{document}\n\\def\\x{\\x}\\x\n\\end{document}\n",
    );
    let cancel = CancelToken::new();
    let remote = cancel.clone();
    let timer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        remote.cancel();
    });
    let start = Instant::now();
    let vfs = endless.vfs.clone();
    let result = endless.backend.converge_background(&vfs, &cancel);
    assert!(matches!(result, Err(BackendError::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(4));
    timer.join().unwrap();
}

/// Bundle without pdfTeX.
struct OnlyXetex(DirectoryBundle);

impl BundleSource for OnlyXetex {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        if name.starts_with("pdftex") {
            return Ok(None);
        }
        self.0.read(name)
    }

    fn location(&self) -> String {
        self.0.location()
    }
}

/// Text and source position of every run of glyphs.
fn texts(output: &CompileOutput) -> Vec<(String, SpanId)> {
    let mut texts: Vec<(String, SpanId)> = Vec::new();
    for item in output.pages.iter().flat_map(|page| &page.items) {
        if let SceneKind::GlyphRun(run) = &item.kind {
            let clusters = run
                .glyphs
                .iter()
                .map(|glyph| glyph.unicode_cluster.as_str());
            texts.push((clusters.collect(), item.span));
        }
    }
    texts
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn pages_of_pdftex_know_their_source() {
    if !has_pdftex() {
        return;
    }
    let source = "\\documentclass{article}\n\\begin{document}\nFirst\n\nSecond\n\n\\[x\\]\n\
                  \\newpage\nThird\n\\end{document}\n";
    let mut document = Document::text(source);
    let pdftex = texts(&document.converge());
    let mut config =
        WasmTexConfig::with_bundle(Arc::new(OnlyXetex(DirectoryBundle::new(tex_dir()))));
    config.module_cache = self::config().module_cache;
    let xetex = texts(&Document::open(document.vfs.clone(), config).converge());
    // XeTeX hands out these characters one by one.
    let mut xetex = xetex.iter();
    for (text, span) in &pdftex {
        let characters: Vec<_> = xetex.by_ref().take(text.len()).collect();
        let same: String = characters.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!((text, *span), (&same, characters[0].1));
    }
    assert!(pdftex.iter().any(|(text, _)| text == "Third"), "{pdftex:?}");
}

/// Names of the fonts on all pages.
fn fonts(output: &CompileOutput) -> Vec<String> {
    let fonts = output.resources.fonts();
    let name = |font: &FontResource| font.postscript_name.clone();
    fonts.map(name).collect()
}

/// The text of all pages without spaces, since kerns split words too.
fn all_text(output: &CompileOutput) -> String {
    texts(output).into_iter().map(|(text, _)| text).collect()
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn plain_tex_and_ams_tex_are_typeset() {
    if !tex_dir().join("pdftex-plain.fmt.gz").exists() {
        return;
    }
    let source = "\\magnification=\\magstep1\n\\beginsection Title\n\nHello $x$\n\\vfill\\eject\nSecond\n\\bye\n";
    let mut document = Document::text(source);
    let output = document.converge();
    assert_eq!(errors(&output), [""; 0]);
    assert_eq!(output.pages.len(), 2);
    assert!(all_text(&output).contains("Hello"));

    // An edit continues in the middle.
    document.replace("main.tex", "Second", "Another");
    let output = document.converge();
    assert!(all_text(&output).contains("Another"));
    // Words know their source, also on a magnified page.
    let words = texts(&output);
    let word = words.iter().find(|(text, _)| text.contains("nother"));
    assert!(
        word.is_some_and(|(_, span)| *span != SpanId::DETACHED),
        "{words:?}"
    );

    let source = "\\input amstex\n\\documentstyle{amsppt}\n\\topmatter\\title Rings\\endtitle\\endtopmatter\n\
                  \\document\nLet $\\Bbb R$ be\n\\enddocument\n";
    let output = Document::text(source).converge();
    assert_eq!(errors(&output), [""; 0]);
    let text = all_text(&output);
    assert!(text.contains("RINGS") && text.contains("Let"), "{text}");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn fonts_that_metafont_draws_are_found() {
    if !tex_dir().join("pdftex-plain.fmt.gz").exists() {
        return;
    }
    let source = "\\documentclass{article}\n\\usepackage[T2A]{fontenc}\\usepackage{bbm}\n\
                  \\begin{document}\nДа {\\Large $\\mathbbm{1}$}\n\\end{document}\n";
    for xetex_only in [false, true] {
        let mut config = config();
        if xetex_only {
            let bundle = OnlyXetex(DirectoryBundle::new(tex_dir()));
            config = WasmTexConfig::with_bundle(Arc::new(bundle));
            config.module_cache = self::config().module_cache;
        }
        let main = ("main.tex".to_owned(), source.as_bytes().to_vec());
        let output = Document::new(vec![main], config).converge();
        assert_eq!(messages(&output), "", "{xetex_only}");
        let fonts = fonts(&output);
        assert!(
            fonts.iter().any(|name| name.starts_with("bbm")),
            "{fonts:?}"
        );
        assert!(fonts.iter().any(|name| name == "sfrm1000"), "{fonts:?}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn hyperref_accepts_the_options_of_dvi_programs() {
    for option in ["ps2pdf", "dvipdfm", "dvips", "hypertex", "dvips=true"] {
        let source = format!(
            "\\documentclass{{article}}\n\\usepackage[{option},pdftitle={{A, B}}]{{hyperref}}\n\
             \\begin{{document}}\n\\url{{https://example.org}}\n\\end{{document}}\n"
        );
        let output = Document::text(&source).converge();
        assert_eq!(errors(&output), [""; 0], "{option}");
        let title = &output.properties.info.title;
        assert_eq!(title.as_deref(), Some("A, B"), "{option}");
        let mut items = output.pages[0].items.iter();
        assert!(items.any(|item| matches!(item.kind, SceneKind::LinkAnnotation(_))));
    }
    for package in ["", "\\usepackage{hyperref}"] {
        let source = format!(
            "\\documentclass[dvips]{{article}}\n{package}\n\\begin{{document}}\nText\n\\end{{document}}\n"
        );
        let output = Document::text(&source).converge();
        assert_eq!(errors(&output), [""; 0], "{package}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn pdftex_expands_fonts() {
    if !has_pdftex() {
        return;
    }
    let words = "Typographically expansive words are stretched slightly. ".repeat(8);
    let source = format!(
        "\\documentclass{{article}}\n\\usepackage[T1]{{fontenc}}\\usepackage{{lmodern,microtype}}\n\
         \\ifnum\\pdftexversion=140\\else\\ERROR\\fi\n\\begin{{document}}\n{words}\n\
         \\end{{document}}\n"
    );
    let output = Document::text(&source).converge();
    assert_eq!(errors(&output), [""; 0]);
    // Lines whose characters have another width than usual are groups with a matrix.
    let items = output.pages[0].items.iter();
    let groups = items.filter(|item| matches!(item.kind, SceneKind::Group(_)));
    assert!(groups.count() > 2);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn transparency_groups_and_blend_modes_are_kept() {
    let body = "\\begin{document}\n\\begin{tikzpicture}\n\
        \\begin{scope}[transparency group=knockout,opacity=.5]\\fill[red](0,0) rectangle(2,2);\
        \\fill[blue,opacity=.8](1,1) circle(1);\\end{scope}\n\
        \\begin{scope}[blend group=multiply]\\fill[red!50](4,0) circle(1);\
        \\fill[blue!50](5,0) circle(1);\\end{scope}\n\
        \\end{tikzpicture}\n\\end{document}\n";
    for package in ["", "\\usepackage{fontspec}\n"] {
        let source = format!("\\documentclass{{article}}\n{package}\\usepackage{{tikz}}\n{body}");
        let output = Document::text(&source).converge();
        assert_eq!(messages(&output), "", "{package}");
        let mut layers = Vec::new();
        find_layers(&output.pages[0].items, &mut layers);
        let has = |opacity, blend_mode, knockout| {
            layers.iter().any(|layer: &GroupItem| {
                let compositing = layer.compositing;
                (layer.opacity, compositing.blend_mode) == (opacity, blend_mode)
                    && compositing.knockout == knockout
            })
        };
        assert!(has(0.5, BlendMode::Normal, true), "{package}: {layers:?}");
        assert!(has(0.8, BlendMode::Normal, false), "{package}: {layers:?}");
        assert!(
            has(1.0, BlendMode::Multiply, false),
            "{package}: {layers:?}"
        );
    }
}

fn find_layers(items: &[SceneItem], layers: &mut Vec<GroupItem>) {
    for item in items {
        if let SceneKind::Group(group) = &item.kind {
            if group.is_layer() {
                layers.push(group.clone());
            }
            find_layers(&group.children, layers);
        }
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn pictures_do_not_depend_on_what_was_edited_before() {
    let mut document = Document::text(
        "\\documentclass{article}\n\\usepackage{tikz,hyperref}\n\\begin{document}\nHere.\n\n\
         \\newpage\n\\begin{tikzpicture}\\shade[left color=blue,right color=yellow,opacity=.5] \
         (0,0) rectangle (3,1);\\end{tikzpicture}\n\\end{document}\n",
    );
    document.converge();
    // The link takes the number of an object.
    document.replace("main.tex", "Here", "\\href{https://example.org}{Here}");
    let output = document.assert_like_new("a link before a picture");
    assert_eq!(output.updated_pages, [0], "the picture is the same");
    let items = &output.pages[1].items;
    assert!(!items.is_empty());
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn postscript_figures_are_drawn() {
    // A square that a figure of its own names by a word of its own.
    let figure = |size: u32| {
        format!(
            "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 10 10 {0} {0}\n\
             /square {{ 10 10 40 40 rectfill }} def\nsquare\n",
            size + 10
        )
    };
    let source = |body: &str| {
        format!(
            "\\documentclass{{article}}\n\\usepackage{{graphicx,epsfig}}\n\
             \\begin{{document}}\n{body}\n\\end{{document}}\n"
        )
    };
    let widths = |output: &CompileOutput| -> Vec<f64> {
        let items = output.pages.iter().flat_map(|page| &page.items);
        let pictures = items.filter(|item| matches!(item.kind, SceneKind::Image(_)));
        pictures.map(|item| item.bbox.width.round()).collect()
    };
    for body in [
        "\\includegraphics{part/figure.eps}",
        "\\includegraphics{part/figure}",
        // Only `dvips` takes these.
        "\\includegraphics{old.ps}",
        "\\includegraphics{old}",
        "\\mbox{\\special{PSfile=old.ps}}",
        "\\epsfig{file=old.ps}",
    ] {
        let mut document = Document::text(&source(body));
        document.mount("part/figure.eps", &figure(50));
        document.mount("old.ps", &figure(50));
        let output = document.converge();
        assert_eq!(messages(&output), "", "{body}");
        assert_eq!(widths(&output), [50.0], "{body}");
        for path in ["part/figure.eps", "old.ps"] {
            document.mount(path, &figure(70));
        }
        let output = document.converge();
        assert_eq!(widths(&output), [70.0], "{body}");
    }

    // What a figure lacks is a warning.
    let mut document = Document::text(&source("\\includegraphics{part/figure.eps}"));
    document.mount("part/figure.eps", &(figure(50) + "unknownword\n"));
    let messages = messages(&document.converge());
    assert!(messages.contains("unknownword"), "{messages}");
}

/// Bundle in which one kind of file is damaged.
struct Damaged {
    files: DirectoryBundle,
    prefix: &'static str,
    damage: fn(&mut Vec<u8>),
}

impl BundleSource for Damaged {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        let mut bytes = self.files.read(name)?;
        if let Some(bytes) = bytes.as_mut().filter(|_| name.starts_with(self.prefix)) {
            (self.damage)(bytes);
        }
        Ok(bytes)
    }

    fn location(&self) -> String {
        self.files.location()
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn damaged_files_are_reported() {
    let cut: fn(&mut Vec<u8>) = |bytes| bytes.truncate(bytes.len() / 2);
    let flip: fn(&mut Vec<u8>) = |bytes| {
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x55;
    };
    let format = if has_pdftex() {
        "pdftex-pdflatex"
    } else {
        "pdflatex"
    };
    for damage in [cut, flip] {
        for prefix in ["blobs/", format, "index", "xetex"] {
            let files = DirectoryBundle::new(tex_dir());
            let bundle = Damaged {
                files,
                prefix,
                damage,
            };
            let mut damaged = WasmTexConfig::with_bundle(Arc::new(bundle));
            damaged.module_cache = config().module_cache;
            let error = WasmTexBackend::new(damaged).map(|mut backend| {
                let mut vfs = Vfs::new();
                let source = "\\documentclass{article}\n\\begin{document}x\\end{document}\n";
                let root = vfs.mount_file("main.tex", source.as_bytes().to_vec());
                backend.open_root(root.unwrap(), &vfs)?;
                let result = backend.converge_background(&vfs, &CancelToken::new());
                result.map(|output| errors(&output).join("\n"))
            });
            let message = match error {
                Err(error) => error.to_string(),
                Ok(Err(error)) => error.to_string(),
                Ok(Ok(messages)) => messages,
            };
            println!("{prefix}: {message}");
            // A changed byte in the index or in the machine code may do no harm here.
            if ["blobs/", format].contains(&prefix) {
                assert!(message.contains("is damaged"), "{prefix}: {message}");
            }
        }
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn two_compilations_are_the_same() {
    let source = "\\documentclass{article}\n\\begin{document}\n\\today\\ \\number\\time\\ \
                  \\the\\year\n\\end{document}\n";
    let first = Document::text(source).converge();
    thread::sleep(Duration::from_millis(50));
    assert_eq!(hashes(&first), hashes(&Document::text(source).converge()));
    let mut other = config();
    other.date += 86_400;
    let files = vec![("main.tex".to_owned(), source.as_bytes().to_vec())];
    let other = Document::new(files, other).converge();
    assert_ne!(hashes(&first), hashes(&other));
}

/// Prints the times that ADR 1 compares, for the documents named in `HLX_BENCH_DOCS`, separated by
/// commas. The edit inserts and removes a letter in the paragraph after the middle.
#[test]
#[ignore = "needs HLX_TEX_DIR and HLX_BENCH_DOCS"]
fn measure() {
    let Ok(paths) = std::env::var("HLX_BENCH_DOCS") else {
        return;
    };
    for path in paths.split(',') {
        let source = std::fs::read_to_string(path).unwrap();
        let start = Instant::now();
        let mut document = Document::text(&source);
        let loaded = start.elapsed();
        document.viewport(0);
        let first = start.elapsed();
        let output = document.converge();
        let complete = start.elapsed();
        let middle = source.len() / 2;
        let site = source[middle..].find("Paragraph").map(|at| middle + at);
        let site = site.or_else(|| source.rfind("Fig ")).unwrap();
        // The page with the edit.
        document.replace_at("main.tex", site, "", "x");
        let updated = document.converge().updated_pages;
        document.replace_at("main.tex", site, "x", "");
        document.converge();
        let page = updated.first().copied().unwrap_or(0);
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..20 {
            let (old, new) = if round % 2 == 0 { ("", "x") } else { ("x", "") };
            let start = Instant::now();
            document.replace_at("main.tex", site, old, new);
            document.viewport(page);
            times[0].push(start.elapsed());
            document.converge();
            times[1].push(start.elapsed());
        }
        let [viewport, settled] = times.map(|mut times| {
            times.sort();
            times[times.len() / 2]
        });
        println!(
            "{path}: {} pages in {} passes, loaded {loaded:.0?}, first page {first:.0?}, complete \
             {complete:.0?}; edit on page {}: shown {viewport:.1?}, settled {settled:.1?}",
            output.pages.len(),
            output.metrics.passes,
            page + 1,
        );
    }
}

/// Prints the number of pages of every document below `HLX_TEST_DOCS`, which has the layout of
/// `tools/coverage/documents`: `.tex` files, and folders whose file `MAIN` names the main file.
#[test]
#[ignore = "needs HLX_TEX_DIR and HLX_TEST_DOCS"]
fn count_pages() {
    let Ok(directory) = std::env::var("HLX_TEST_DOCS") else {
        return;
    };
    let all = read_tree(Path::new(&directory));
    let folders = all
        .iter()
        .filter_map(|(path, _)| path.strip_suffix("/MAIN"));
    let mut documents: Vec<(String, String, Files)> = Vec::new();
    for folder in folders {
        let files = all.iter().filter_map(|(path, bytes)| {
            let name = path.strip_prefix(folder)?.strip_prefix('/')?;
            Some((name.to_owned(), bytes.clone()))
        });
        let files: Vec<_> = files.collect();
        let main = files.iter().find(|(name, _)| name == "MAIN").unwrap();
        let main = String::from_utf8_lossy(&main.1).trim().to_owned();
        documents.push((folder.to_owned(), main, files));
    }
    for (path, bytes) in all.iter().filter(|(path, _)| path.ends_with(".tex")) {
        if !documents
            .iter()
            .any(|(folder, ..)| Path::new(path).starts_with(folder))
        {
            let part = ("part.tex".to_owned(), b"Included text.\n".to_vec());
            let files = vec![("doc.tex".to_owned(), bytes.clone()), part];
            documents.push((path.clone(), "doc.tex".to_owned(), files));
        }
    }
    documents.sort();
    for (name, main, files) in documents {
        let mut vfs = Vfs::new();
        for (path, bytes) in files.into_iter().filter(|(path, _)| path != "MAIN") {
            vfs.mount_file(&path, bytes).unwrap();
        }
        let root = vfs.file_id(&main).unwrap().unwrap();
        let mut backend = WasmTexBackend::new(config()).unwrap();
        backend.open_root(root, &vfs).unwrap();
        let start = Instant::now();
        let result = backend.converge_background(&vfs, &CancelToken::new());
        let (pages, errors) = match result {
            Ok(output) => (output.pages.len(), errors(&output)),
            Err(error) => (0, vec![error.to_string()]),
        };
        let seconds = start.elapsed().as_secs_f32();
        let error = errors.first().map_or("", String::as_str).replace('\n', " ");
        println!(
            "PAGES\t{name}\t{pages}\t{seconds:.1}\t{}\t{error}",
            errors.len()
        );
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR with LuaHBTeX"]
fn lualatex_typesets_documents_that_ask_for_it() {
    if !has_luatex() {
        return;
    }
    let body = "\\begin{document}\n\\directlua{tex.print(6 * 7)} \\textsc{Small} office\n";
    let asked = format!("% !TeX program = lualatex\n\\documentclass{{article}}\n{body}");
    let package = format!("\\documentclass{{article}}\n\\usepackage{{luacode}}\n{body}");
    let fonts = format!("\\documentclass{{article}}\n\\usepackage{{fontspec}}\n{body}");
    for source in [asked, package, fonts] {
        let mut document = Document::text(&format!("{source}\\end{{document}}\n"));
        let output = document.converge();
        assert_eq!(errors(&output), [""; 0], "{}", messages(&output));
        let text = all_text(&output);
        assert!(text.starts_with("42Smalloffice"), "{text}");
        document.assert_like_new("nothing changed");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR with LuaHBTeX"]
fn edits_of_lualatex_documents_give_the_same_pages_as_a_new_compilation() {
    if !has_luatex() {
        return;
    }
    // The font for mathematics fills the memory in which the first checkpoint has its copy, and
    // the program ships several pages in one command.
    let paragraphs: String = (0..120)
        .map(|n| {
            format!(
                "Paragraph {n}: $x_{{{n}}}=\\frac{{a}}{{b}}$ {}\n\n",
                "words ".repeat(80)
            )
        })
        .collect();
    let source = format!(
        "\\documentclass{{article}}\n\\usepackage{{unicode-math,luacode}}\n\
         \\setmainfont{{Libertinus Serif}}\n\\setmathfont{{Libertinus Math}}\n\
         \\begin{{luacode*}}\nfunction twice(text)\n  for _ = 1, 2 do\n    \
         local box = node.new('hlist')\n    box.head = node.new('glyph')\n    \
         box.head.char, box.head.font = text:byte(), font.current()\n    \
         tex.box[255] = node.new('vlist')\n    tex.box[255].head = box\n    tex.shipout(255)\n  \
         end\nend\n\\end{{luacode*}}\n\\begin{{document}}\n\\tableofcontents\n{paragraphs}\n\
         \\newpage\\directlua{{twice('L')}}\n\\section{{Last}}The end.\n\\end{{document}}\n"
    );
    let mut document = Document::text(&source);
    let original = hashes(&document.converge());
    for (what, old, new) in [
        ("in the middle", "Paragraph 60:", "Paragraphs 60:"),
        (
            "before it",
            "Paragraph 20:",
            "\\directlua{tex.print('20')} Paragraph:",
        ),
        ("behind it", "Paragraph 90:", "\\scantokens{Ninety}"),
        ("pages from Lua", "twice('L')", "twice('M')"),
        ("a section", "Paragraph 70:", "\\section{New}"),
        ("the preamble", "{Libertinus Serif}", "{Libertinus Sans}"),
    ] {
        document.replace("main.tex", old, new);
        let output = document.assert_like_new(what);
        assert_eq!(errors(&output), [""; 0], "{what}");
        assert!(!output.updated_pages.is_empty(), "{what}");
        document.replace("main.tex", new, old);
        assert_eq!(hashes(&document.converge()), original, "undo: {what}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR with LuaHBTeX"]
fn lualatex_keeps_what_it_prepared_for_the_fonts_of_a_project() {
    if !has_luatex() {
        return;
    }
    let font = |name: &str| {
        let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hlx-backend/assets");
        std::fs::read(fonts.join(name)).unwrap()
    };
    let source = "\\documentclass{article}\n\\directlua{known = \
                  lfs.isfile('/texmf/luatex-cache/generic/fonts/otl/own.luc')}\n\
                  \\usepackage{fontspec}\\setmainfont{own.ttf}\n\
                  \\begin{document}\n\\directlua{tex.print(tostring(known))}\n\\end{document}\n";
    let files = vec![
        ("main.tex".to_owned(), source.as_bytes().to_vec()),
        ("own.ttf".to_owned(), font("DejaVuSerif.ttf")),
    ];
    let mut document = Document::new(files, config());
    let first = document.converge();
    assert_eq!(errors(&first), [""; 0]);
    assert!(
        all_text(&first).starts_with("false"),
        "{}",
        all_text(&first)
    );
    document.replace("main.tex", "{article}", "{report}");
    let text = all_text(&document.converge());
    assert!(text.starts_with("true"), "{text}");

    let own = document
        .vfs
        .mount_file("own.ttf", font("DejaVuSerif-Bold.ttf"));
    let changed = [own.unwrap()];
    document.backend.notify_vfs_change(&changed, &document.vfs);
    let bold = document.converge();
    assert!(all_text(&bold).starts_with("false"), "{}", all_text(&bold));
    assert_ne!(hashes(&bold), hashes(&first));
}

#[test]
#[ignore = "needs HLX_TEX_DIR with LuaHBTeX"]
fn files_that_lua_changes_go_back_with_the_document() {
    if !has_luatex() {
        return;
    }
    let step = "\\directlua{step()}Some words for a paragraph.\n\n".repeat(1500);
    let source = format!(
        "\\documentclass{{article}}\n\\usepackage{{luacode}}\n\\begin{{luacode*}}\n\
         local f = io.open('count.txt', 'w+')\nf:write('0    ')\n\
         function count() f:seek('set', 0) return f:read('n') end\n\
         function step() local n = count() f:seek('set', 0) f:write(n + 1) f:flush() end\n\
         function look(name, mode)\n  local file = io.open(name, mode)\n  \
         tex.print(file and file:read('a') or 'none')\nend\n\
         \\end{{luacode*}}\n\\begin{{document}}\n\
         \\directlua{{look('none.txt', 'r+')}} \\directlua{{look('own.txt', 'r+')}}\n\n\
         {step}\\label{{a}}\\ref{{a}} Total: \\directlua{{tex.print(count())}}.\n\\end{{document}}\n"
    );
    let own = |name: &str, text: &str| (name.to_owned(), text.as_bytes().to_vec());
    let files = vec![own("main.tex", &source), own("own.txt", "Own")];
    let mut document = Document::new(files, config());
    let text = all_text(&document.converge());
    assert!(text.starts_with("noneOwn"), "{}", &text[..40]);
    assert!(text.contains("Total:1500."), "{}", &text[text.len() - 80..]);
    let middle = source.len() / 2;
    let place = middle + source[middle..].find("words").unwrap();
    document.replace_at("main.tex", place, "words", "letters");
    let text = all_text(&document.assert_like_new("a word"));
    assert!(text.contains("Total:1500."), "{}", &text[text.len() - 80..]);
}

#[test]
#[ignore = "needs HLX_TEX_DIR with LuaHBTeX"]
fn a_growing_heap_leaves_room_to_describe_pages() {
    if !has_luatex() {
        return;
    }
    // The heap reaches the copy of the memory in steps that are smaller than a description.
    let source = "\\documentclass{article}\n\\directlua{kept = {}}\n\\begin{document}\n\
                  \\newcount\\n\n\\loop\\ifnum\\n<3000 \\advance\\n 1\n\
                  \\directlua{kept[\\the\\n] = string.rep('\\the\\n', 12000)}Page\\newpage\n\
                  \\repeat\n\\end{document}\n";
    let mut document = Document::text(source);
    let output = document.converge();
    assert_eq!(errors(&output), [""; 0]);
    assert_eq!(output.pages.len(), 3000);
}

fn has_latex() -> bool {
    tex_dir().join("pdftex-latex.fmt.gz").exists()
}

/// What `find` says of all items, also of those in groups.
fn find<T>(output: &CompileOutput, find: fn(&SceneKind) -> Option<T>) -> Vec<T> {
    fn walk<T>(items: &[SceneItem], find: fn(&SceneKind) -> Option<T>, found: &mut Vec<T>) {
        for item in items {
            found.extend(find(&item.kind));
            if let SceneKind::Group(group) = &item.kind {
                walk(&group.children, find, found);
            }
        }
    }
    let mut found = Vec::new();
    for page in &output.pages {
        walk(&page.items, find, &mut found);
    }
    found
}

fn count(output: &CompileOutput, wanted: fn(&SceneKind) -> Option<()>) -> usize {
    find(output, wanted).len()
}

fn text_in_groups(output: &CompileOutput) -> String {
    let runs = find(output, |kind| match kind {
        SceneKind::GlyphRun(run) => Some(run.unicode_text().to_owned()),
        _ => None,
    });
    runs.concat()
}

const PICTURES: &str = "\\documentclass{article}\n\\usepackage{pstricks,pst-node}\n\
    \\usepackage[dvips,colorlinks]{hyperref}\n\\begin{document}\n\
    \\section{One}\nBefore \\ref{two}\n\n\
    \\begin{pspicture}(4,2)\n\\psframe[fillstyle=solid,fillcolor=yellow](0,0)(4,2)\n\
    \\rput{30}(2,1){\\rnode{a}{Turned}}\\rput(3.5,0.5){\\rnode{b}{End}}\\ncline{->}{a}{b}\n\
    \\end{pspicture}\n\\newpage\n\\section{Two}\\label{two}\nLast page\n\\end{document}\n";

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn pstricks_draws_around_the_text() {
    if !has_latex() {
        return;
    }
    let mut document = Document::text(PICTURES);
    let output = document.converge();
    assert_eq!(messages(&output), "");
    assert_eq!(output.pages.len(), 2);
    let text = text_in_groups(&output);
    assert!(text.contains("Turned"), "{text}");
    assert!(all_text(&output).contains("Last"));
    let turned = |kind: &SceneKind| {
        matches!(kind, SceneKind::Group(g) if g.transform.b().abs() > 0.4).then_some(())
    };
    assert!(
        count(&output, turned) > 0,
        "nothing is turned by 30 degrees"
    );
    let shapes = |kind: &SceneKind| matches!(kind, SceneKind::Path(_)).then_some(());
    assert!(count(&output, shapes) > 3, "no frame and no arrow");
    let links = |kind: &SceneKind| matches!(kind, SceneKind::LinkAnnotation(_)).then_some(());
    assert_eq!(count(&output, links), 1);
    let titles = output.properties.outline.iter();
    assert_eq!(
        titles.map(|b| b.title.as_str()).collect::<Vec<_>>(),
        ["One", "Two"]
    );

    document.replace("main.tex", "Turned", "Changed");
    let output = document.assert_like_new("text in a picture");
    assert!(text_in_groups(&output).contains("Changed"));
    document.replace("main.tex", "yellow", "green");
    document.assert_like_new("colour of a picture");
    document.replace("main.tex", "Last", "The last");
    document.assert_like_new("text behind a picture");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn latex_reads_figures_that_it_has_written() {
    if !has_latex() {
        return;
    }
    let source = "% !TeX program = latex\n\\begin{filecontents}[noheader]{own.eps}\n\
        %!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 50 50\n0 0 50 50 rectfill\n\
        \\end{filecontents}\n\\documentclass{article}\n\\usepackage{graphicx}\n\
        \\begin{document}\n\\ifnum\\pdfoutput=0 DVI\\fi\n\
        \\includegraphics{own.eps}\n\\end{document}\n";
    let output = Document::text(source).converge();
    assert_eq!(messages(&output), "");
    assert!(all_text(&output).contains("DVI"));
    let images = |kind: &SceneKind| matches!(kind, SceneKind::Image(_)).then_some(());
    assert_eq!(count(&output, images), 1);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn documents_choose_dvi_in_several_ways() {
    if !has_latex() {
        return;
    }
    let body =
        "\\documentclass{article}\n\\begin{document}\nout\\the\\pdfoutput.\n\\end{document}\n";
    let setup = ("setup.tex".to_owned(), b"\\pdfoutput=0\n".to_vec());
    for (start, expected) in [
        ("\\pdfoutput=0\n", "out0."),
        (
            "\\ifx\\pdfoutput\\undefined\\else\\pdfoutput=0\\fi\n",
            "out0.",
        ),
        ("\\input{setup}\n", "out0."),
        ("% \\pdfoutput=0\n", "out1."),
        (
            "% !TeX program = latex\n\\csname pdfoutput\\endcsname=1\n",
            "out1.",
        ),
    ] {
        let main = format!("{start}{body}").into_bytes();
        let files = vec![("main.tex".to_owned(), main), setup.clone()];
        let output = Document::new(files, config()).converge();
        assert_eq!(messages(&output), "", "{start}");
        assert!(all_text(&output).starts_with(expected), "{start}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn figures_left_by_pdflatex_do_not_change_the_format() {
    if !has_latex() {
        return;
    }
    let figure = "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 50 50\n0 0 50 50 rectfill\n";
    let source = "\\documentclass{article}\n\\usepackage{graphicx,pstricks}\n\
        \\special{header=own.pro}\n\\begin{document}\n\
        \\includegraphics{a}\\psframe*(0,0)(1,1)\\special{ps:own}\n\\end{document}\n";
    let header = "/own { 1 0 0 setrgbcolor 0 0 600 600 rectfill } def\n";
    let files = vec![
        ("main.tex".to_owned(), source.as_bytes().to_vec()),
        ("a.eps".to_owned(), figure.as_bytes().to_vec()),
        ("a-eps-converted-to.pdf".to_owned(), b"%PDF-1.4\n".to_vec()),
        ("own.pro".to_owned(), header.as_bytes().to_vec()),
    ];
    let mut document = Document::new(files, config());
    assert_eq!(messages(&document.converge()), "");
    let before = hashes(&document.converge());
    document.replace("own.pro", "1 0 0", "0 0 1");
    let after = document.assert_like_new("header");
    assert_ne!(before, hashes(&after));
}

const WITH_CODE: &str = "\\documentclass{article}\n\\usepackage{minted}\n\\begin{document}\nWord\n\n\
    \\begin{minted}[autogobble]{python}\n    def first():\n        return '%s' % 1\n\\end{minted}\n\
    \\mintinline{c}{int a_b;}\n\n\\begin{minted}[style=monokai]{rust}\nfn last() {}\n\\end{minted}\n\
    \\end{document}\n";

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn code_has_colours_that_follow_edits() {
    let mut document = Document::text(WITH_CODE);
    let output = document.converge();
    assert!(output.converged);
    assert_eq!(messages(&output), "");
    let text = words(&output);
    assert!(text.contains("deffirst():return"), "{text}");
    let original = hashes(&output);

    // The same text without colours.
    let main = || ("main.tex".to_owned(), WITH_CODE.as_bytes().to_vec());
    let plain = Document::new(vec![main()], config_without("python")).converge();
    assert!(messages(&plain).contains("without Pygments"));
    assert_eq!(words(&plain), text);
    assert_ne!(hashes(&plain), original);

    document.replace("main.tex", "last()", "end()");
    document.assert_like_new("other code");
    document.replace("main.tex", "Word", "Words");
    document.assert_like_new("other text");
    document.replace("main.tex", "{rust}", "{unknown}");
    let output = document.converge();
    // As with Pygments itself, there is an error besides, since the code is missing.
    assert!(!errors(&output).is_empty());
    let messages = messages(&output);
    assert!(
        messages.contains("Pygments: no lexer for alias 'unknown' found"),
        "{messages}"
    );
    document.replace("main.tex", "{unknown}", "{rust}");
    document.replace("main.tex", "Words", "Word");
    document.replace("main.tex", "end()", "last()");
    assert_eq!(hashes(&document.converge()), original);
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn all_engines_give_commands() {
    for package in [
        "",
        "\\usepackage{fontspec}",
        "\\usepackage{fontspec,luacode}",
        "\\usepackage{pstricks}",
    ] {
        let source = WITH_CODE.replace(
            "\\usepackage{minted}",
            &format!("{package}\\usepackage{{minted}}"),
        );
        let output = Document::text(&source).converge();
        assert_eq!(messages(&output), "", "{package}");
        assert_eq!(output.pages.len(), 1, "{package}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn externalized_pictures_stay_in_place() {
    let source = |setup: &str| {
        format!(
            "\\documentclass{{article}}\n\\usepackage{{tikz}}\\usetikzlibrary{{external}}{setup}\n\
             \\begin{{document}}\nA \\tikz\\draw(0,0)circle(1); B\n\
             \\begin{{tikzpicture}}\\node[draw]{{Node}};\\end{{tikzpicture}}\n\\end{{document}}\n"
        )
    };
    let normal = Document::text(&source("")).converge();
    for setup in ["\\tikzexternalize", "\\tikzexternalize[prefix=figures/]"] {
        let output = Document::text(&source(setup)).converge();
        assert_eq!(messages(&output), "", "{setup}");
        assert_eq!(hashes(&output), hashes(&normal), "{setup}");
    }
}

/// A PDF that shows a filled square and has no text.
const SQUARE: &str = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
    2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
    3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 30 30]/Contents 4 0 R/Resources<<>>>>endobj\n\
    4 0 obj<</Length 12>>stream\n0 0 30 30 re f\nendstream endobj\n\
    trailer<</Root 1 0 R>>\n";

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn finished_pictures_are_used_until_their_source_changes() {
    let source = "\\documentclass{article}\n\
        \\usepackage{tikz}\\usetikzlibrary{external}\\tikzexternalize\n\\begin{document}\n\
        A \\tikz\\draw(0,0)circle(1); B\n\
        \\begin{tikzpicture}\\node[draw]{Node};\\end{tikzpicture}\n\\end{document}\n";
    let file = |name: &str, contents: &str| (name.to_owned(), contents.as_bytes().to_vec());
    let checksum = "\\def \\tikzexternallastkey {238FBB6D2796A6FBDC27DE1A7DFBEC36}%\n";
    for (checksums, is_new) in [(Some(checksum), true), (None, false)] {
        let mut files = vec![
            file("main.tex", source),
            file("main-figure1.pdf", SQUARE),
            file("main-figure1.dpth", "\\pgfexternal@restore{0.0pt}%\n"),
        ];
        files.extend(checksums.map(|text| file("main-figure1.md5", text)));
        let mut document = Document::new(files, config());
        let output = document.converge();
        assert_eq!(messages(&output), "");
        assert!(!words(&output).contains("Node"), "{}", words(&output));
        document.replace("main.tex", "{Node}", "{Other}");
        let output = document.converge();
        assert_eq!(messages(&output), "");
        assert_eq!(words(&output).contains("Other"), is_new);
        document.replace("main.tex", "{Other}", "{Node}");
        let output = document.converge();
        assert!(!words(&output).contains("Node"), "{}", words(&output));
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn output_of_programs_is_empty_if_they_are_missing() {
    for package in ["", "\\usepackage{fontspec}", "\\usepackage{luacode}"] {
        let document = |empty: &str, system: &str| {
            let source = format!(
                "\\documentclass{{article}}\n{package}\n\\usepackage{{svg}}\n\
                 \\begin{{document}}\nA{empty}B\n\n{system}\n\\end{{document}}\n"
            );
            Document::text(&source).converge()
        };
        let output = document(
            "\\input{|\"inkscape -V\"}",
            "\\newread\\pipe\\openin\\pipe=|\"uname\"\\read\\pipe to\\system\\closein\\pipe\\system",
        );
        assert_eq!(messages(&output), "", "{package}");
        assert_eq!(
            hashes(&output),
            hashes(&document("\\par ", "Linux ")),
            "{package}"
        );
    }
}

/// Shows `bla` as a lexer of the project reads it.
const OWN_LEXER: &str = "\\immediate\\openout3=c.txt \\immediate\\write3{bla}\\immediate\\closeout3\n\
    \\immediate\\write18{pygmentize -f latex -S default > style.tex}\n\
    \\makeatletter\\input{style}\\makeatother\n\
    \\immediate\\write18{pygmentize -x -f latex -l lexer.py -o c.tex c.txt}\n\
    \\InputIfFileExists{c.tex}{}{}\n";

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn code_can_have_its_own_lexer_and_another_encoding() {
    let mut source = b"\\documentclass{article}\n\\usepackage[latin1]{inputenc}\n\
        \\usepackage[T1]{fontenc}\n\\usepackage[outputdir=build]{minted}\n\\begin{document}\n\
        \\begin{minted}{python}\n# caf\xe9\n\\end{minted}\n"
        .to_vec();
    source.extend(OWN_LEXER.bytes());
    source.extend(b"\\end{document}\n");
    let lexer = "from pygments.lexer import RegexLexer\nfrom pygments.token import Comment\n\
        class CustomLexer(RegexLexer):\n    tokens = {'root': [(r'.+|\\n', Comment)]}\n";
    let mut document = Document::new(
        vec![
            ("main.tex".to_owned(), source),
            ("lexer.py".to_owned(), lexer.as_bytes().to_vec()),
        ],
        config(),
    );
    let output = document.converge();
    assert_eq!(messages(&output), "");
    let words = words(&output);
    assert!(words.contains("#caf\u{e9}bla"), "{words}");

    document.replace("lexer.py", "tokens = {", "tokens = 1 / 0, {");
    let output = messages(&document.converge());
    assert!(output.contains("division by zero"), "{output}");
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn an_endless_lexer_does_not_spoil_other_code() {
    let source = format!(
        "\\documentclass{{article}}\n\\usepackage{{minted}}\n\\begin{{document}}\n{OWN_LEXER}\
         \\mint{{python}}|def|\\mint{{python}}|return|\\mint{{ruby}}|begin|\n\\end{{document}}\n"
    );
    let lexer = "class CustomLexer:\n    def __init__(self, **options):\n        while 1: pass\n";
    let mut document = Document::new(
        vec![
            ("main.tex".to_owned(), source.as_bytes().to_vec()),
            ("lexer.py".to_owned(), lexer.as_bytes().to_vec()),
        ],
        config(),
    );
    let output = messages(&document.converge());
    assert_eq!(output.matches("Pygments:").count(), 1, "{output}");
    assert!(output.contains("does not come to an end"), "{output}");
}
