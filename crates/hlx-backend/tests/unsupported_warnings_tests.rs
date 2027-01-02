//! Verifies that constructs listed in `docs/COVERAGE.md` under
//! "Built-in backend, without a warning" either work properly or emit a warning.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend::{
    CancelToken, CompileOutput, CompilerBackend, DiagnosticCode, RustIncrementalBackend, Severity,
};
use hlx_scene::SceneKind;
use hlx_vfs::Vfs;

fn compile_doc(source: &str) -> CompileOutput {
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(source.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap()
}

fn compile_article(preamble: &str, body: &str) -> CompileOutput {
    compile_doc(&format!(
        "\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
    ))
}

fn all_text(output: &CompileOutput) -> String {
    output
        .pages
        .iter()
        .flat_map(|page| page.items.iter())
        .filter_map(|item| match &item.kind {
            SceneKind::GlyphRun(run) => Some(run.unicode_text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[track_caller]
fn assert_warns_unsupported(output: &CompileOutput, needle: &str) {
    let found = output.diagnostics.iter().any(|d| {
        d.severity == Severity::Warning
            && d.code == DiagnosticCode::Unsupported
            && d.message.contains(needle)
    });
    assert!(
        found,
        "expected Unsupported warning containing `{needle}` in {:#?}",
        output.diagnostics
    );
}

#[test]
fn warns_on_unknown_tabular_column_spec() {
    let out = compile_article("", r"\begin{tabular}{SS}1 & 2 \\ 3 & 4\end{tabular}");
    assert_warns_unsupported(&out, "`S`");
}

#[test]
fn ignores_commented_out_caption_in_figure_and_table() {
    let fig = compile_article(
        "",
        "\\begin{figure}\n%\\caption{Old}\n\\caption{New}\n\\end{figure}",
    );
    let fig_text = all_text(&fig);
    assert!(fig_text.contains("New"), "expected `New` in {fig_text}");
    assert!(!fig_text.contains("Old"), "unexpected `Old` in {fig_text}");

    let tab = compile_article(
        "",
        "\\begin{table}\n%\\caption{OldTab}\n\\caption{NewTab}\n\\begin{tabular}{l}x\\end{tabular}\n\\end{table}",
    );
    let tab_text = all_text(&tab);
    assert!(
        tab_text.contains("NewTab"),
        "expected `NewTab` in {tab_text}"
    );
    assert!(
        !tab_text.contains("OldTab"),
        "unexpected `OldTab` in {tab_text}"
    );
}

#[test]
fn warns_on_providecommand_overriding_builtin() {
    let out = compile_article(r"\providecommand{\emph}[1]{\textbf{#1}}", r"\emph{hi}");
    assert_warns_unsupported(&out, r"\providecommand");
}

#[test]
fn warns_on_chapter_in_report() {
    let out = compile_doc(
        "\\documentclass{report}\n\\begin{document}\n\\chapter{One}\n\\section{Two}\n\\end{document}\n",
    );
    assert_warns_unsupported(&out, r"\chapter");
}

#[test]
fn warns_on_tag_and_subequations() {
    let out = compile_article(
        "",
        "\\begin{subequations}\n\\begin{equation} a = b \\tag{*} \\end{equation}\n\\end{subequations}",
    );
    assert_warns_unsupported(&out, r"\tag");
    assert_warns_unsupported(&out, "subequations");
}

#[test]
fn warns_on_multiline_multline() {
    let out = compile_article("", "\\begin{multline} a \\\\ b \\end{multline}");
    assert_warns_unsupported(&out, "multline");
}

#[test]
fn warns_on_dcases_math_environment() {
    let out = compile_article("", r"\[ \begin{dcases} a & b \\ c & d \end{dcases} \]");
    assert_warns_unsupported(&out, "dcases");
}

#[test]
fn warns_on_footnote_with_ref_or_math() {
    let out = compile_article(
        "",
        r"\section{S}\label{s} Text\footnote{see \ref{s}, $\alpha$}.",
    );
    assert_warns_unsupported(&out, r"\footnote");
}

#[test]
fn warns_on_vskip_and_consumes_unit() {
    let out = compile_article("", "Before \\vskip 1cm After");
    assert_warns_unsupported(&out, r"\vskip");
    let text = all_text(&out);
    assert!(!text.contains("cm"), "unexpected `cm` in {text}");
    assert!(text.contains("Before") && text.contains("After"), "{text}");
}

#[test]
fn warns_on_textcolor_with_model_and_hides_model_spec() {
    let out = compile_article("", r"\textcolor[rgb]{1,0,0}{hello}");
    assert_warns_unsupported(&out, "[rgb]");
    let text = all_text(&out);
    assert!(!text.contains("[rgb]"), "unexpected `[rgb]` in {text}");
    assert!(!text.contains("1,0,0"), "unexpected `1,0,0` in {text}");
    assert!(text.contains("hello"), "expected `hello` in {text}");
}

#[test]
fn warns_on_pagestyle_pagenumbering_setcounter_and_thesection() {
    let out = compile_article(
        "\\pagestyle{empty}\n\\pagenumbering{roman}\n\\setcounter{section}{4}\n\\renewcommand{\\thesection}{\\Roman{section}}",
        "\\section{S}\n\\pagestyle{plain}\n\\setcounter{section}{9}",
    );
    assert_warns_unsupported(&out, r"\pagestyle");
    assert_warns_unsupported(&out, r"\pagenumbering");
    assert_warns_unsupported(&out, r"\setcounter");
    assert_warns_unsupported(&out, r"\thesection");
}

#[test]
fn warns_on_macro_expanding_to_row_break_in_table() {
    let out = compile_article(
        r"\newcommand{\nl}{\\}",
        r"\begin{tabular}{ll} a & b \nl c & d \end{tabular}",
    );
    assert_warns_unsupported(&out, r"\nl");
}

#[test]
fn loads_input_inside_environment() {
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file(
            "main.tex",
            Arc::<[u8]>::from(
                "\\documentclass{article}\n\\begin{document}\n\\begin{center}\n\\input{part.tex}\n\\end{center}\n\\end{document}\n"
                    .as_bytes(),
            ),
        )
        .unwrap();
    let _part = vfs
        .mount_file(
            "part.tex",
            Arc::<[u8]>::from("IncludedInsideEnv".as_bytes()),
        )
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    let text = all_text(&out);
    assert!(
        text.contains("IncludedInsideEnv"),
        "expected included file text in {text}; diagnostics: {:#?}",
        out.diagnostics
    );
}
