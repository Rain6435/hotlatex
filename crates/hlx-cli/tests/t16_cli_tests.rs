#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use hlx_cli::{CliError, PdfDiskWriter, compute_minimal_utf8_edit};
use hlx_engine::{CompactionPolicy, EngineConfig, HotLatexEngine};

const HLX_BIN: &str = env!("CARGO_BIN_EXE_hlx");
static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hlx_cli_test_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn count_eof_markers(bytes: &[u8]) -> usize {
    let needle = b"%%EOF";
    bytes.windows(needle.len()).filter(|w| *w == needle).count()
}

fn assert_qpdf_check_file(path: &Path, label: &str) {
    let output = Command::new("qpdf")
        .args(["--check"])
        .arg(path)
        .output()
        .expect("qpdf must be installed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "qpdf --check failed for `{label}` (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        stderr.trim().is_empty(),
        "qpdf --check emitted stderr for `{label}`:\n{stderr}"
    );
    assert!(
        !stdout.contains("WARNING"),
        "qpdf --check emitted WARNING for `{label}`:\n{stdout}"
    );
}

fn assert_qpdf_pure_xref_streams(path: &Path, label: &str) {
    let output = Command::new("qpdf")
        .args(["--show-xref"])
        .arg(path)
        .output()
        .expect("qpdf --show-xref must succeed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "qpdf --show-xref failed for `{label}`:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.is_empty(),
        "qpdf --show-xref returned empty output for `{label}`"
    );
    assert!(
        stdout.contains("compressed") || stdout.contains("uncompressed"),
        "unexpected qpdf --show-xref format for `{label}`:\n{stdout}"
    );
}

fn qpdf_expand_qdf(path: &Path, temp_dir: &Path, label: &str) -> String {
    let out_path = temp_dir.join(format!("{label}_qdf.pdf"));
    let output = Command::new("qpdf")
        .args(["--qdf", "--object-streams=disable"])
        .arg(path)
        .arg(&out_path)
        .output()
        .expect("qpdf --qdf must succeed");
    assert!(
        output.status.success(),
        "qpdf --qdf failed for `{label}`: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&out_path).expect("read expanded qdf pdf");
    String::from_utf8_lossy(&bytes).into_owned()
}

fn multipage_tex() -> &'static str {
    "\\documentclass[10pt]{article}\n\
\\usepackage{geometry}\n\
\\geometry{letterpaper,margin=1in}\n\
\\begin{document}\n\
\\section{Introduction}\n\
Opening page of the HotLaTeX CLI integration test.\n\
\\input{chapter1}\n\
\\newpage\n\
\\section{Second Chapter}\n\
This paragraph contains EDIT_MARKER_ALPHA for incremental patch verification.\n\n\
Supporting prose on page two.\n\
\\newpage\n\
\\section{Third Chapter}\n\
Page three remains unchanged during targeted edits.\n\
\\newpage\n\
\\section{Conclusion}\n\
Final page validating balanced page trees and compliant export.\n\
\\end{document}\n"
}

fn chapter1_tex() -> &'static str {
    "\\subsection{Included Subfile}\n\
Loaded relative to the root input directory via \\texttt{input}.\n"
}

#[test]
fn hlx_compile_multipage_with_input_passes_qpdf() {
    let dir = TempDir::new("compile");
    let main_tex = dir.path().join("main.tex");
    let chap_tex = dir.path().join("chapter1.tex");
    let out_pdf = dir.path().join("out.pdf");

    fs::write(&main_tex, multipage_tex()).unwrap();
    fs::write(&chap_tex, chapter1_tex()).unwrap();

    let output = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&main_tex)
        .args(["-o"])
        .arg(&out_pdf)
        .output()
        .expect("run hlx compile");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "hlx compile failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(out_pdf.is_file(), "expected out.pdf to be written");
    assert!(
        stdout.contains("4 pages"),
        "expected page count in stdout: {stdout}"
    );
    assert!(
        stdout.contains("ms"),
        "expected latency in stdout: {stdout}"
    );
    assert_qpdf_check_file(&out_pdf, "cli_compile_multipage");
}

#[test]
fn hlx_compile_subsets_fonts_and_matches_standard_export() {
    let dir = TempDir::new("compile_subset");
    let main_tex = dir.path().join("main.tex");
    let chap_tex = dir.path().join("chapter1.tex");
    let compile_pdf = dir.path().join("compile.pdf");
    let export_pdf = dir.path().join("export.pdf");

    fs::write(&main_tex, multipage_tex()).unwrap();
    fs::write(&chap_tex, chapter1_tex()).unwrap();

    let compile_out = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&main_tex)
        .args(["-o"])
        .arg(&compile_pdf)
        .output()
        .expect("run hlx compile");
    assert!(
        compile_out.status.success(),
        "hlx compile failed\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let export_out = Command::new(HLX_BIN)
        .args(["export", "--backend", "rust", "--profile", "standard"])
        .arg(&main_tex)
        .args(["-o"])
        .arg(&export_pdf)
        .output()
        .expect("run hlx export standard");
    assert!(
        export_out.status.success(),
        "hlx export failed\nstderr:\n{}",
        String::from_utf8_lossy(&export_out.stderr)
    );

    let compiled_bytes = fs::read(&compile_pdf).unwrap();
    let exported_bytes = fs::read(&export_pdf).unwrap();
    assert!(compiled_bytes.starts_with(b"%PDF-2.0"));
    assert_eq!(
        count_eof_markers(&compiled_bytes),
        1,
        "compiled PDF must be compacted with exactly one %%EOF marker"
    );
    assert_eq!(
        compiled_bytes, exported_bytes,
        "hlx compile output must match hlx export --profile standard"
    );
    assert_qpdf_check_file(&compile_pdf, "cli_compile_subset");
    assert_qpdf_pure_xref_streams(&compile_pdf, "cli_compile_subset");

    // Verify embedded fonts are smaller than the uncompacted watch-mode Revision 0 PDF.
    let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
    let raw_main = multipage_tex().replace("\\input{chapter1}\n", "");
    engine
        .mount_file("main.tex", raw_main.as_bytes().to_vec())
        .unwrap();
    let init = engine.open_root("main.tex").unwrap();
    let single_tex = dir.path().join("single.tex");
    let single_pdf = dir.path().join("single.pdf");
    fs::write(&single_tex, raw_main).unwrap();
    let single_out = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&single_tex)
        .args(["-o"])
        .arg(&single_pdf)
        .output()
        .expect("run hlx compile on single.tex");
    assert!(single_out.status.success());
    let single_bytes = fs::read(&single_pdf).unwrap();
    assert!(
        single_bytes.len() < init.pdf_bytes.len(),
        "compiled subsetted PDF ({} B) must be smaller than watch-mode PDF ({} B)",
        single_bytes.len(),
        init.pdf_bytes.len()
    );
}

#[test]
fn hlx_compile_default_output_and_diagnostics_exit_codes() {
    let dir = TempDir::new("diag");
    let ok_tex = dir.path().join("paper.tex");
    fs::write(
        &ok_tex,
        "\\documentclass{article}\n\\begin{document}\nHello world.\n\\end{document}\n",
    )
    .unwrap();

    let ok_out = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&ok_tex)
        .output()
        .expect("run hlx compile default output");
    assert!(ok_out.status.success());
    let default_pdf = dir.path().join("paper.pdf");
    assert!(default_pdf.is_file(), "expected default paper.pdf");
    assert_qpdf_check_file(&default_pdf, "cli_compile_default_out");

    // Unknown command emits a rustc-style warning with file:line:col and fuzzy suggestion.
    let warn_tex = dir.path().join("warn.tex");
    fs::write(
        &warn_tex,
        "\\documentclass{article}\n\\begin{document}\n\\textb{oops}\n\\end{document}\n",
    )
    .unwrap();
    let warn_out = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&warn_tex)
        .output()
        .expect("run hlx compile on warn tex");
    let warn_stderr = String::from_utf8_lossy(&warn_out.stderr);
    assert_eq!(warn_out.status.code(), Some(0), "stderr:\n{warn_stderr}");
    assert!(
        warn_stderr.contains("warn.tex:3:1"),
        "expected file:line:col in diagnostic:\n{warn_stderr}"
    );
    assert!(
        warn_stderr.contains("= help: did you mean \\text"),
        "expected fuzzy suggestion in diagnostic:\n{warn_stderr}"
    );

    // Missing \input file emits an error-severity diagnostic and exits with code 1.
    let bad_tex = dir.path().join("bad.tex");
    fs::write(
        &bad_tex,
        "\\documentclass{article}\n\\begin{document}\n\\input{does_not_exist}\n\\end{document}\n",
    )
    .unwrap();
    let bad_out = Command::new(HLX_BIN)
        .args(["compile", "--backend", "rust"])
        .arg(&bad_tex)
        .output()
        .expect("run hlx compile on bad tex");
    let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert_eq!(bad_out.status.code(), Some(1), "stderr:\n{bad_stderr}");
    assert!(
        bad_stderr.contains("bad.tex:3:1"),
        "expected file:line:col in error diagnostic:\n{bad_stderr}"
    );
    assert!(
        bad_stderr.contains("error[MissingFile]"),
        "expected MissingFile error in stderr:\n{bad_stderr}"
    );
    // The rest of the document is there to look at.
    let bad_pdf = fs::read(dir.path().join("bad.pdf")).unwrap();
    assert!(bad_pdf.starts_with(b"%PDF-"));
    assert!(String::from_utf8_lossy(&bad_out.stdout).contains("in spite of the errors"));

    // Invalid CLI flag should exit with code 2.
    let arg_out = Command::new(HLX_BIN)
        .arg("--unknown-flag")
        .output()
        .expect("run hlx with invalid flag");
    assert_eq!(arg_out.status.code(), Some(2));
}

#[test]
fn hlx_export_pdf_a4_ua2_compliant_and_missing_title_fails() {
    let dir = TempDir::new("export");
    let main_tex = dir.path().join("main.tex");
    let chap_tex = dir.path().join("chapter1.tex");
    let compliant_pdf = dir.path().join("compliant.pdf");
    let missing_title_pdf = dir.path().join("missing_title.pdf");

    fs::write(&main_tex, multipage_tex()).unwrap();
    fs::write(&chap_tex, chapter1_tex()).unwrap();

    let ok_out = Command::new(HLX_BIN)
        .args(["export", "--backend", "rust"])
        .arg(&main_tex)
        .args([
            "-o",
            compliant_pdf.to_str().unwrap(),
            "--profile",
            "pdf-a4-ua2",
            "--title",
            "Test Doc",
            "--author",
            "HotLaTeX CLI",
            "--lang",
            "en-US",
        ])
        .output()
        .expect("run hlx export pdf-a4-ua2");
    let ok_stdout = String::from_utf8_lossy(&ok_out.stdout);
    let ok_stderr = String::from_utf8_lossy(&ok_out.stderr);
    assert!(
        ok_out.status.success(),
        "hlx export failed\nstdout:\n{ok_stdout}\nstderr:\n{ok_stderr}"
    );
    assert!(compliant_pdf.is_file());
    assert_qpdf_check_file(&compliant_pdf, "cli_export_pdf_a4_ua2");

    let pdf_bytes = fs::read(&compliant_pdf).unwrap();
    assert_eq!(
        count_eof_markers(&pdf_bytes),
        1,
        "compacted export must have exactly one %%EOF marker"
    );
    assert!(pdf_bytes.starts_with(b"%PDF-2.0"));

    let qdf = qpdf_expand_qdf(&compliant_pdf, dir.path(), "cli_export_pdf_a4_ua2");
    for needle in [
        "pdfaid:part",
        "/OutputIntents",
        "/MarkInfo",
        "/Marked true",
        "/Lang",
        "/DisplayDocTitle true",
        "/StructTreeRoot",
        "/ParentTree",
    ] {
        assert!(
            qdf.contains(needle),
            "expected `{needle}` in expanded PDF/A-4 + PDF/UA-2 export"
        );
    }

    // Omitting --title must fail with exit code 1 and clear compliance message.
    let fail_out = Command::new(HLX_BIN)
        .args(["export", "--backend", "rust"])
        .arg(&main_tex)
        .args([
            "-o",
            missing_title_pdf.to_str().unwrap(),
            "--profile",
            "pdf-a4-ua2",
            "--lang",
            "en-US",
        ])
        .output()
        .expect("run hlx export without title");
    let fail_stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert_eq!(fail_out.status.code(), Some(1), "stderr:\n{fail_stderr}");
    assert!(
        fail_stderr.to_ascii_lowercase().contains("title"),
        "expected MissingTitle compliance message in stderr:\n{fail_stderr}"
    );
    assert!(
        fail_stderr.contains("--title"),
        "expected actionable --title help hint in stderr:\n{fail_stderr}"
    );
    assert!(
        !missing_title_pdf.exists(),
        "non-compliant export must not write output file"
    );
}

#[test]
fn hlx_bench_runs_and_prints_summary_table() {
    let dir = TempDir::new("bench");
    let main_tex = dir.path().join("main.tex");
    let chap_tex = dir.path().join("chapter1.tex");
    fs::write(&main_tex, multipage_tex()).unwrap();
    fs::write(&chap_tex, chapter1_tex()).unwrap();

    let output = Command::new(HLX_BIN)
        .args(["bench", "--backend", "rust"])
        .arg(&main_tex)
        .args(["--iterations", "5"])
        .output()
        .expect("run hlx bench");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "hlx bench failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for expected in [
        "Benchmark summary:",
        "Cold compile latency",
        "Warm single-word edit latency",
        "Incremental PDF patch size",
        "Spatial forward sync latency",
        "Spatial backward sync latency",
    ] {
        assert!(
            stdout.contains(expected),
            "expected `{expected}` in bench output:\n{stdout}"
        );
    }
}

#[test]
fn pdf_disk_writer_appends_three_incremental_patches_and_compacts() {
    let dir = TempDir::new("watch_writer");
    let pdf_path = dir.path().join("live.pdf");

    let cfg = EngineConfig {
        compaction_policy: CompactionPolicy {
            max_revisions: 0,
            max_dead_byte_ratio: 0.0,
        },
        doc_seed: Some([7u8; 16]),
        ..EngineConfig::default()
    };
    let mut engine = HotLatexEngine::new(cfg).unwrap();
    let mut text = multipage_tex().replace("\\input{chapter1}\n", "");
    let file_id = engine
        .mount_file("main.tex", text.as_bytes().to_vec())
        .unwrap();
    let init = engine.open_root("main.tex").unwrap();
    engine.set_viewport(1..=1);

    let mut writer = PdfDiskWriter::write_initial(&pdf_path, &init.pdf_bytes).unwrap();
    assert_eq!(writer.written_len(), init.pdf_bytes.len() as u64);

    let steps = [
        ("EDIT_MARKER_ALPHA", "EDIT_MARKER_BETA_1"),
        ("EDIT_MARKER_BETA_1", "EDIT_MARKER_GAMMA_2"),
        ("EDIT_MARKER_GAMMA_2", "EDIT_MARKER_FINAL_3"),
    ];

    for (from_tok, to_tok) in steps {
        let next_text = text.replace(from_tok, to_tok);
        let (range, repl) = compute_minimal_utf8_edit(&text, &next_text).unwrap();
        let _ = engine.apply_edit(file_id, range, repl).unwrap();
        text = next_text;

        let patch = engine
            .compile_viewport_now()
            .unwrap()
            .expect("edit must produce incremental revision patch");
        let appended = writer.append_patch(&patch).unwrap();
        assert_eq!(appended, patch.appended_bytes.len());
    }

    let on_disk = fs::read(&pdf_path).unwrap();
    assert_eq!(
        count_eof_markers(&on_disk),
        4,
        "Revision 0 + 3 appended patches must contain 4 %%EOF markers"
    );
    assert_eq!(
        on_disk,
        engine.current_pdf_bytes(),
        "append-only disk file must match in-memory incremental PDF byte-for-byte"
    );
    assert_qpdf_check_file(&pdf_path, "watch_4_revisions");
    assert_qpdf_pure_xref_streams(&pdf_path, "watch_4_revisions");

    // Verify mismatched base_byte_offset is rejected without modifying file.
    let bad_patch = hlx_engine::RevisionPatch {
        revision: 99,
        base_byte_offset: writer.written_len() + 10,
        appended_bytes: b"garbage".to_vec(),
        dirty_pages: vec![0],
    };
    let err = writer.append_patch(&bad_patch).unwrap_err();
    assert!(
        matches!(err, CliError::PatchOffsetMismatch { .. }),
        "expected PatchOffsetMismatch, got {err:?}"
    );
    assert_eq!(
        fs::read(&pdf_path).unwrap().len() as u64,
        writer.written_len()
    );

    // Verify atomic rewrite on compaction produces a clean single-%%EOF PDF.
    let compacted = engine
        .export_pdf(hlx_engine::ExportConfig::default())
        .unwrap();
    writer.rewrite_compacted(&compacted).unwrap();
    let compacted_on_disk = fs::read(&pdf_path).unwrap();
    assert_eq!(count_eof_markers(&compacted_on_disk), 1);
    assert_qpdf_check_file(&pdf_path, "watch_compacted_rewrite");
}

/// Runs the real worker with the document's own fonts, which nothing in this test supplies.
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn hlx_compile_with_the_tex_backend_embeds_the_real_fonts() {
    if std::env::var_os("HLX_XETEX_BIN").is_none() {
        eprintln!("HLX_XETEX_BIN is not set; skipping");
        return;
    }
    let dir = TempDir::new("tex_fonts");
    let tex = dir.path().join("main.tex");
    let pdf = dir.path().join("main.pdf");
    fs::write(
        &tex,
        "\\documentclass{article}\n\\begin{document}\nHello world: $\\alpha + x^2$\n\\end{document}\n",
    )
    .unwrap();

    let output = Command::new(HLX_BIN)
        .args(["compile", "--backend", "tex"])
        .arg(&tex)
        .arg("-o")
        .arg(&pdf)
        .output()
        .expect("run hlx compile");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "hlx compile failed: {stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert_qpdf_check_file(&pdf, "tex_fonts");

    let bytes = fs::read(&pdf).unwrap();
    for font in ["LMRoman10-Regular", "CMMI10"] {
        assert!(
            bytes.windows(font.len()).any(|w| w == font.as_bytes()),
            "{font} is not in the PDF"
        );
    }
}

/// Compiles with full LaTeX, whose files `HLX_TEX_DIR` names.
#[cfg(unix)]
#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn full_latex_does_not_follow_links_out_of_the_project() {
    let dir = TempDir::new("wasmtex_links");
    let paper = dir.path().join("paper");
    fs::create_dir(&paper).unwrap();
    fs::write(dir.path().join("secret.tex"), "secret").unwrap();
    fs::write(paper.join("real.tex"), "real").unwrap();
    for (target, link) in [("../secret.tex", "link.tex"), ("real.tex", "inner.tex")] {
        std::os::unix::fs::symlink(target, paper.join(link)).unwrap();
    }
    for (name, succeeds) in [("inner", true), ("link", false)] {
        let source = "\\documentclass{article}\\begin{document}\\input{NAME}\\end{document}";
        let main = paper.join("main.tex");
        fs::write(&main, source.replace("NAME", name)).unwrap();
        let output = Command::new(HLX_BIN)
            .args(["compile", "--backend", "wasmtex"])
            .arg(&main)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), succeeds, "{name}: {stderr}");
        assert!(
            succeeds || stderr.contains("`link.tex' not found"),
            "{stderr}"
        );
    }
}

/// A document and a file that it includes, in the given encodings.
fn encoded_document(encoding: &str, text: &[u8], part: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let start = format!(
        "\\documentclass{{article}}\n\\usepackage[{encoding}]{{inputenc}}\n\\usepackage[T1]{{fontenc}}\n\\begin{{document}}\n"
    );
    let end = if encoding == "utf8" {
        "\n\\input{part}\n\\end{document}\n"
    } else {
        "\n\\inputencoding{latin9}\\input{part}\n\\end{document}\n"
    };
    (
        [start.as_bytes(), text, end.as_bytes()].concat(),
        part.to_vec(),
    )
}

/// Text in an encoding, in its bytes and in UTF-8.
const ENCODED: [(&str, &[u8], &str); 3] = [
    ("latin1", b"Caf\xe9, Gr\xf6\xdfe.", "Café, Größe."),
    ("latin9", b"\xbduvre, 5 \xa4.", "œuvre, 5 €."),
    ("cp1252", b"\x93\xe9\x94, 5 \x80.", "“é”, 5 €."),
];

/// Compiles a document in each encoding and in UTF-8, and expects the same PDF.
fn compile_encodings(name: &str, options: &[&str]) -> Vec<String> {
    let mut reports = Vec::new();
    for (encoding, bytes, text) in ENCODED {
        let dir = TempDir::new(name);
        let main = dir.path().join("main.tex");
        let compile = |(source, part): (Vec<u8>, Vec<u8>)| {
            fs::write(&main, &source).unwrap();
            fs::write(dir.path().join("part.tex"), &part).unwrap();
            let output = Command::new(HLX_BIN)
                .arg("compile")
                .arg(&main)
                .args(options)
                .output()
                .unwrap();
            let report = String::from_utf8(output.stderr).unwrap();
            assert!(output.status.success(), "{encoding}: {report}");
            assert_eq!(fs::read(&main).unwrap(), source, "the source has changed");
            (fs::read(main.with_extension("pdf")).unwrap(), report)
        };
        let (expected, report) = compile(encoded_document(
            "utf8",
            text.as_bytes(),
            "cœur 7 €".as_bytes(),
        ));
        assert!(!report.contains("InvalidUtf8"), "{report}");
        let (pdf, report) = compile(encoded_document(encoding, bytes, b"c\xbdur 7 \xa4"));
        let text = |pdf: &[u8]| {
            let path = dir.path().join("text.pdf");
            fs::write(&path, pdf).unwrap();
            qpdf_expand_qdf(&path, dir.path(), encoding)
                .lines()
                .filter(|line| line.ends_with("]TJ"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let expected = text(&expected);
        assert!(!expected.is_empty());
        assert_eq!(text(&pdf), expected, "{encoding}");
        reports.push(report);
    }
    reports
}

#[test]
fn the_built_in_backend_reads_other_encodings_and_says_so() {
    for (report, name) in compile_encodings("encodings", &["--backend", "rust"])
        .iter()
        .zip(["windows-1252", "ISO-8859-15", "windows-1252"])
    {
        let main = format!("info[InvalidUtf8]: `main.tex` is not UTF-8 and was read as {name}");
        assert!(report.contains(&main), "{report}");
        let part = "`part.tex` is not UTF-8 and was read as ISO-8859-15";
        assert!(report.contains(part), "{report}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn full_latex_reads_other_encodings_itself() {
    for report in compile_encodings("wasmtex_encodings", &["--backend", "wasmtex"]) {
        assert_eq!(report, "");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn full_latex_asks_for_the_encoding_that_is_not_named() {
    let dir = TempDir::new("wasmtex_no_encoding");
    let main = dir.path().join("main.tex");
    let source = b"\\documentclass{article}\\begin{document}\nGr\xf6\xdfe\n\\end{document}";
    fs::write(&main, source).unwrap();
    let output = Command::new(HLX_BIN)
        .args(["compile", "--backend", "wasmtex"])
        .arg(&main)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    for expected in ["Invalid UTF-8 byte", "main.tex:2:1", "[latin1]{inputenc}"] {
        assert!(report.contains(expected), "{report}");
    }
}

#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn full_latex_prints_the_date_of_the_computer() {
    let dir = TempDir::new("wasmtex_date");
    let main = dir.path().join("main.tex");
    let source = "\\documentclass{article}\\begin{document}\n\
        \\errmessage{It is \\number\\year-\\number\\month-\\number\\day}x\n\\end{document}";
    fs::write(&main, source).unwrap();
    let report = |date: Option<&str>| {
        let mut command = Command::new(HLX_BIN);
        command.args(["compile", "--backend", "wasmtex"]).arg(&main);
        match date {
            Some(date) => command.env("SOURCE_DATE_EPOCH", date),
            None => command.env_remove("SOURCE_DATE_EPOCH"),
        };
        String::from_utf8_lossy(&command.output().unwrap().stderr).into_owned()
    };
    let today = || {
        let today = chrono::Local::now().format("It is %Y-%-m-%-d.");
        today.to_string()
    };
    let (before, now, after) = (today(), report(None), today());
    assert!(now.contains(&before) || now.contains(&after), "{now}");
    let fixed = report(Some("1000000000"));
    assert!(fixed.contains("It is 2001-9-9."), "{fixed}");
}

/// A command that finds no TeX files of the computer that the tests run on.
fn without_tex_files(cache: &Path, url: &str) -> Command {
    let mut command = Command::new(HLX_BIN);
    command
        .env_remove("HLX_TEX_DIR")
        .env("HLX_TEX_URL", url)
        .env("HLX_TEX_CACHE", cache);
    command
}

#[test]
fn the_built_in_backend_stands_in_for_full_latex_and_says_so() {
    let dir = TempDir::new("no_downloads");
    let main = dir.path().join("main.tex");
    let source = "\\documentclass{article}\n\\begin{document}\nWords\n\\end{document}";
    fs::write(&main, source).unwrap();
    // Port 9 of this computer has no server.
    for (url, reason) in [
        ("", "HLX_TEX_URL is empty"),
        (
            "http://127.0.0.1:9/tex",
            "http://127.0.0.1:9/tex/index.json",
        ),
    ] {
        let run = |options: &[&str]| {
            let output = without_tex_files(dir.path(), url)
                .arg("compile")
                .arg(&main)
                .args(options)
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(report.contains(reason), "{report}");
            (output.status.success(), report)
        };
        let (success, report) = run(&[]);
        assert!(success, "{report}");
        let warning = "The built-in engine is used instead";
        assert!(report.contains(warning), "{report}");
        // Someone who asks for full LaTeX does not want anything else.
        let (success, report) = run(&["--backend", "wasmtex"]);
        assert!(!success && !report.contains(warning), "{report}");
    }
}

/// Serves the files of `root` until the test ends, and counts the requests.
fn serve(root: std::path::PathBuf) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/tex", listener.local_addr().unwrap());
    let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (root, counter) = (root.clone(), std::sync::Arc::clone(&counter));
            std::thread::spawn(move || {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while let Some(Ok(request)) = lines.next() {
                    while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let name = request.split(' ').nth(1).unwrap();
                    let file = fs::read(root.join(name.strip_prefix("/tex/").unwrap()));
                    let status = if file.is_ok() {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let body = file.unwrap_or_default();
                    let length = body.len();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n"
                    )
                    .unwrap();
                    stream.write_all(&body).unwrap();
                }
            });
        }
    });
    (url, requests)
}

/// Also shows that `tex-files.txt` belongs to the files in `HLX_TEX_DIR`.
#[test]
#[ignore = "needs HLX_TEX_DIR"]
fn full_latex_downloads_what_it_needs_once() {
    let dir = TempDir::new("downloads");
    let main = dir.path().join("main.tex");
    let source = "\\documentclass{article}\\usepackage{titlesec}\\begin{document}x\\end{document}";
    fs::write(&main, source).unwrap();
    let (url, requests) = serve(std::env::var_os("HLX_TEX_DIR").unwrap().into());
    let compile = || {
        let output = without_tex_files(&dir.path().join("cache"), &url)
            .arg("compile")
            .arg(&main)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{report}");
        let pdf = fs::read(main.with_extension("pdf")).unwrap();
        let count = requests.swap(0, std::sync::atomic::Ordering::Relaxed);
        (pdf, report, count)
    };
    let (first, report, count) = compile();
    assert!(
        report.starts_with("Downloading the LaTeX files"),
        "{report}"
    );
    assert_eq!(report.lines().count(), 1, "{report}");
    assert!(count > 5, "{count}");
    let (second, report, count) = compile();
    assert_eq!((report.as_str(), count), ("", 0));
    assert_eq!(first, second);
}
