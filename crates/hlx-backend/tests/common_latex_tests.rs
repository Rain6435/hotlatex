//! Everyday LaTeX that authors paste in: lists, theorems, accents, their own macros, and content
//! the built-in backend can only report.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend::{
    CancelToken, CompileOutput, CompilerBackend, DiagnosticCode, RustIncrementalBackend, Severity,
};
use hlx_scene::{GlyphRun, SceneKind};
use hlx_vfs::{FileId, Vfs};

struct Project {
    vfs: Vfs,
    root: FileId,
    backend: RustIncrementalBackend,
}

impl Project {
    fn new(source: &str) -> Self {
        let mut vfs = Vfs::new();
        let root = vfs
            .mount_file("main.tex", Arc::<[u8]>::from(source.as_bytes()))
            .unwrap();
        let mut backend = RustIncrementalBackend::new().unwrap();
        backend.open_root(root, &vfs).unwrap();
        Self { vfs, root, backend }
    }

    fn compile(&mut self) -> CompileOutput {
        self.backend
            .converge_background(&self.vfs, &CancelToken::new())
            .unwrap()
    }

    fn replace(&mut self, old: &str, new: &str) -> CompileOutput {
        let bytes = self.vfs.read_bytes(self.root).unwrap();
        let start = std::str::from_utf8(&bytes).unwrap().find(old).unwrap();
        let summary = self
            .vfs
            .apply_edit(self.root, start..start + old.len(), new)
            .unwrap();
        self.backend.notify_edit(&summary, &self.vfs);
        self.compile()
    }

    fn source(&self) -> String {
        String::from_utf8(self.vfs.read_bytes(self.root).unwrap().to_vec()).unwrap()
    }
}

fn article(preamble: &str, body: &str) -> String {
    format!(
        "\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
    )
}

fn compile(preamble: &str, body: &str) -> CompileOutput {
    Project::new(&article(preamble, body)).compile()
}

fn runs(output: &CompileOutput) -> Vec<&GlyphRun> {
    output
        .pages
        .iter()
        .flat_map(|page| page.items.iter())
        .filter_map(|item| match &item.kind {
            SceneKind::GlyphRun(run) => Some(run),
            _ => None,
        })
        .collect()
}

/// The drawn text, one string per baseline, without the page number.
fn lines(output: &CompileOutput) -> Vec<String> {
    let mut lines: Vec<(f64, String)> = Vec::new();
    for run in runs(output) {
        let y = run.origin.y;
        match lines.last_mut() {
            Some((last, text)) if (*last - y).abs() < 0.01 => {
                text.push(' ');
                text.push_str(&run.unicode_text());
            }
            _ => lines.push((y, run.unicode_text())),
        }
    }
    lines.pop();
    lines
        .into_iter()
        .map(|(_, text)| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn text(output: &CompileOutput) -> String {
    lines(output).join("\n")
}

/// Left edge of the run that contains `needle`.
fn x_of(output: &CompileOutput, needle: &str) -> f64 {
    runs(output)
        .into_iter()
        .find(|run| run.unicode_text().contains(needle))
        .unwrap_or_else(|| panic!("`{needle}` not drawn in {:?}", lines(output)))
        .origin
        .x
}

#[track_caller]
fn assert_clean(output: &CompileOutput) {
    assert!(output.diagnostics.is_empty(), "{:#?}", output.diagnostics);
}

#[track_caller]
fn assert_warns(output: &CompileOutput, code: DiagnosticCode, message: &str, line: u32) {
    let found = output
        .diagnostics
        .iter()
        .find(|d| d.code == code && d.message.contains(message))
        .unwrap_or_else(|| panic!("no `{message}` in {:#?}", output.diagnostics));
    assert_eq!(found.severity, Severity::Warning);
    assert_eq!(found.location.as_ref().unwrap().line + 1, line);
}

#[test]
fn nested_lists_are_numbered_per_level_and_indented() {
    let output = compile(
        "",
        "\\begin{enumerate}\n\\item one\n\\begin{enumerate}\n\\item inner\\label{in}\n\
         \\begin{itemize}\\item bullet\\end{itemize}\n\\end{enumerate}\n\\item two, see \\ref{in}\n\
         \\end{enumerate}\n\\begin{enumerate}\\item fresh\\end{enumerate}",
    );
    assert_clean(&output);
    assert_eq!(
        lines(&output),
        [
            "1. one",
            "(a) inner",
            "• bullet",
            "2. two, see 1a",
            "1. fresh"
        ]
    );
    assert!(x_of(&output, "one") < x_of(&output, "inner"));
    assert!(x_of(&output, "inner") < x_of(&output, "bullet"));
}

#[test]
fn list_items_hold_paragraphs_equations_and_custom_labels() {
    let output = compile(
        "\\usepackage{enumitem}",
        "\\begin{enumerate}[label=(\\roman*), start=3]\n\\item first\n\nmore of it\n\
         \\item then\n\\[ x = y \\]\nafter\n\\item[!] marked\n\\end{enumerate}\n\
         \\begin{description}\\item[Term] meaning\\end{description}",
    );
    assert_clean(&output);
    assert_eq!(
        lines(&output),
        [
            "(iii) first",
            "more of it",
            "(iv) then",
            "x = y",
            "after",
            "! marked",
            "Term meaning"
        ]
    );
    assert!((x_of(&output, "after") - x_of(&output, "more")).abs() < 0.01);
}

#[test]
fn theorems_have_headings_shared_counters_and_references() {
    let output = compile(
        "\\usepackage{amsthm}\n\\newtheorem{theorem}{Theorem}[section]\n\
         \\newtheorem{lemma}[theorem]{Lemma}\n\\newtheorem*{remark}{Remark}",
        "\\section{A}\n\\begin{theorem}[Euler]\\label{t} Body.\\end{theorem}\n\
         \\begin{lemma} Next.\\end{lemma}\n\\begin{remark} Note.\\end{remark}\n\
         \\begin{proof} By Theorem~\\ref{t}.\\end{proof}\n\\section{B}\n\
         \\begin{lemma} Reset.\\end{lemma}",
    );
    assert_clean(&output);
    assert_eq!(
        lines(&output),
        [
            "1 A",
            "Theorem 1.1 (Euler) . Body.",
            "Lemma 1.2. Next.",
            "Remark. Note.",
            "Proof. By Theorem 1.1. □",
            "2 B",
            "Lemma 2.1. Reset.",
        ]
    );
}

#[test]
fn accents_dashes_quotes_and_symbols_are_decoded() {
    let output = compile(
        "\\title{Erd\\H{o}s in $\\ell^2$}\n\\author{Bj\\o rn \\AA s}\n\\date{}",
        "\\maketitle\nCaf\\'e na\\\"{\\i}ve \\c{c}a \\v{s} \\~n \\ss, 1--2 --- ``so'' it's 5\\% \\& \\S 3.",
    );
    assert_clean(&output);
    let text = text(&output);
    assert!(text.contains("Erdős in l²"), "{text}");
    assert!(text.contains("Bjørn Ås"), "{text}");
    assert!(
        text.contains("Café naïve ça š ñ ß, 1–2 — “so” it’s 5% & §3."),
        "{text}"
    );
}

#[test]
fn user_macros_work_in_text_and_math() {
    let output = compile(
        "\\usepackage{amsmath}\n\\newcommand{\\R}{\\mathbb{R}}\n\\def\\eps{\\varepsilon}\n\
         \\newcommand{\\norm}[2][2]{\\lVert #2 \\rVert_{#1}}\n\\DeclareMathOperator{\\tr}{tr}\n\
         \\newcommand{\\be}{\\begin{equation}}\n\\newcommand{\\ee}{\\end{equation}}\n\
         \\newcommand{\\who}[1]{\\textbf{#1}!}\n\
         \\newenvironment{note}[1]{\\begin{quote}\\textbf{#1:} }{\\end{quote}}",
        "\\section{S}\n\\who{Ada} $x \\in \\R$, $\\eps$, $\\norm{v}$, $\\tr A$.\n\
         \\be a = b \\ee\n\\begin{note}{Careful} text\\end{note}",
    );
    assert_clean(&output);
    let text = text(&output).replace(' ', "");
    for expected in [
        "Ada!",
        "x∈ℝ",
        "ε",
        "‖v‖",
        "trA",
        "a=b",
        "(1)",
        "Careful:text",
    ] {
        assert!(text.contains(expected), "`{expected}` missing in {text}");
    }
}

#[test]
fn runaway_macros_are_an_error_and_terminate() {
    let output = compile("\\newcommand{\\x}{\\x\\x}", "$\\x$ and \\x");
    assert!(
        output
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::MacroRecursionLimit && d.severity == Severity::Error)
    );
}

#[test]
fn empty_macro_fan_out_is_bounded_and_reported() {
    // Each level calls the next one twice and the leaves expand to nothing, so the output stays
    // empty while the number of expansions doubles at every level.
    let name = |i: u8| format!("\\m{}", char::from(b'a' + i));
    let mut preamble = format!("\\newcommand{{{}}}{{}}\n", name(0));
    for i in 1..=24 {
        preamble.push_str(&format!(
            "\\newcommand{{{}}}{{{}{}}}\n",
            name(i),
            name(i - 1),
            name(i - 1)
        ));
    }
    let output = compile(&preamble, &format!("${}$", name(24)));
    assert!(
        output
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::MacroRecursionLimit && d.severity == Severity::Error)
    );
}

#[test]
fn undrawable_content_shows_a_placeholder_and_a_warning() {
    let output = compile(
        "",
        "Before.\n\n\\begin{tikzpicture}\n\\draw (0,0) -- (1,1);\n\\end{tikzpicture}\n\n\
         A \\tikz\\draw (0,0) circle (1); B\n\n\\includegraphics[width=2cm]{cat.png}",
    );
    let text = text(&output);
    assert!(!text.contains("draw ("), "{text}");
    assert_eq!(
        text.matches("TikZ picture (not drawn)").count(),
        2,
        "{text}"
    );
    assert!(text.contains("cat.png"), "{text}");
    assert_warns(&output, DiagnosticCode::Unsupported, "TikZ picture", 6);
    assert_warns(&output, DiagnosticCode::Unsupported, "cat.png", 12);
}

#[test]
fn everything_left_out_is_reported() {
    let output = compile(
        "",
        "\\mystery{x}\n\n$\\foo + \\mathfrak{g}$\n\n\\begin{strange}inside\\end{strange}\n\n\
         A \u{1F600} face",
    );
    assert_warns(&output, DiagnosticCode::UnknownCommand, "\\mystery", 4);
    assert_warns(&output, DiagnosticCode::UnknownCommand, "\\foo", 6);
    assert_warns(&output, DiagnosticCode::Unsupported, "\\mathfrak", 6);
    assert_warns(&output, DiagnosticCode::Unsupported, "strange", 8);
    assert_warns(&output, DiagnosticCode::Unsupported, "no glyph", 10);
    assert!(text(&output).contains("inside"));
}

#[test]
fn common_math_symbols_have_glyphs() {
    let output = compile(
        "\\usepackage{amssymb}",
        "$a \\ll b \\gg c \\cong d \\leqslant e \\preceq f$, $\\ell \\Re \\emptyset \\star A \\setminus B$\n\
         \\[ \\begin{pmatrix} 1 & \\cdots \\\\ \\vdots & \\ddots \\end{pmatrix} \\]",
    );
    assert_clean(&output);
    let text = text(&output);
    for symbol in ["≪", "≫", "≅", "⩽", "⪯", "ℓ", "∅", "⋆", "∖", "⋮", "⋱"] {
        assert!(text.contains(symbol), "`{symbol}` missing in {text}");
    }
}

#[test]
fn blank_lines_stay_inside_their_environment() {
    let output = compile(
        "",
        "{\\small tiny}\n\\begin{quote}\nOne.\n\nTwo.\n\\end{quote}\nplain",
    );
    assert_clean(&output);
    assert_eq!(lines(&output), ["tiny", "One.", "Two.", "plain"]);
    assert!((x_of(&output, "One.") - x_of(&output, "Two.")).abs() < 0.01);
    assert!(x_of(&output, "Two.") > x_of(&output, "plain"));
}

#[test]
fn edits_give_the_same_pages_as_a_fresh_compile() {
    let mut project = Project::new(&article(
        "\\usepackage{amsthm}\n\\newtheorem{theorem}{Theorem}\n\\newcommand{\\who}{Ada}\n\
         \\newcommand{\\be}{\\begin{equation}}\n\\newcommand{\\ee}{\\end{equation}}\n\
         \\newcommand{\\R}{\\mathbb{R}}",
        "\\begin{theorem} About \\who.\\end{theorem}\n\nSee $\\R$ and \\textbf{style}.\n\n\
         \\begin{enumerate}\n\\item one\n\\item two\n\\end{enumerate}\n\n\
         \\be x \\ee\n\n\\begin{theorem} Last.\\end{theorem}",
    ));
    project.compile();
    for (old, new) in [
        ("{Ada}", "{Grace}"),
        ("\\mathbb{R}", "\\mathbf{Q}"),
        ("\\textbf{style}", "\\textit{style}"),
        ("\\item one\n", "\\item one\n\\item added\n"),
        ("\\begin{equation}}", "\\begin{equation*}}"),
        ("\\end{equation}}", "\\end{equation*}}"),
        ("{Theorem}", "{Claim}"),
        ("\\begin{theorem} About \\who.\\end{theorem}", ""),
        ("\\newcommand{\\be}{\\begin{equation*}}\n", ""),
    ] {
        let edited = project.replace(old, new);
        let fresh = Project::new(&project.source()).compile();
        let positions = |output: &CompileOutput| -> Vec<(String, String)> {
            runs(output)
                .iter()
                .map(|run| {
                    let place = format!("{:?} {:?} {:?}", run.origin, run.font, run.font_size_pt);
                    (run.unicode_text(), place)
                })
                .collect()
        };
        assert_eq!(
            positions(&edited),
            positions(&fresh),
            "after {old} -> {new}"
        );
        assert_eq!(edited.diagnostics.len(), fresh.diagnostics.len());
    }
}
