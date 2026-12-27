#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend::{CancelToken, CompilerBackend, DiagnosticCode, RustIncrementalBackend, Severity};
use hlx_scene::{PageScene, PathCmd, SceneItem, SceneKind, StructTag};
use hlx_vfs::Vfs;

fn collect_items<'a>(page: &'a PageScene, out: &mut Vec<&'a SceneItem>) {
    fn walk<'a>(items: &'a [SceneItem], out: &mut Vec<&'a SceneItem>) {
        for item in items {
            out.push(item);
            if let SceneKind::Group(g) = &item.kind {
                walk(&g.children, out);
            }
        }
    }
    walk(&page.items, out);
}

fn collect_glyph_runs<'a>(
    page: &'a PageScene,
    out: &mut Vec<(&'a SceneItem, &'a hlx_scene::GlyphRun)>,
) {
    let mut all = Vec::new();
    collect_items(page, &mut all);
    for item in all {
        if let SceneKind::GlyphRun(run) = &item.kind {
            out.push((item, run));
        }
    }
}

fn page_text(page: &PageScene) -> String {
    let mut runs = Vec::new();
    collect_glyph_runs(page, &mut runs);
    let mut out = String::new();
    for (_, run) in runs {
        out.push_str(&run.unicode_text());
        out.push(' ');
    }
    out
}

fn build_minimal_png(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png.extend_from_slice(&0u32.to_be_bytes());
    png
}

#[test]
fn t19_twocolumn_geometry_maketitle_abstract_and_figure_star() {
    let mut tex = String::from(
        r"\documentclass[twocolumn]{article}
\usepackage{graphicx}
\title{Two-Column Academic Paper Title That Spans Both Columns}
\author{Alice Researcher \and Bob Scientist}
\date{2026}
\begin{document}
\maketitle
\begin{abstract}
This abstract spans across the full text width before dual-column body flow begins on page one.
\end{abstract}
",
    );

    for i in 1..=20 {
        tex.push_str(&format!(
            "Body paragraph {i} discusses incremental typesetting in dual-column layout with \
             constrained memoization and deterministic page breaking across columns and pages.\n\n"
        ));
        if i == 8 {
            tex.push_str(
                r"\begin{figure*}[t]
\centering
\includegraphics[width=0.9\textwidth]{banner.png}
\caption{Full-width overview banner across both columns.}
\label{fig:banner}
\end{figure*}

",
            );
        }
    }
    tex.push_str("See Figure~\\ref{fig:banner} on page~\\pageref{fig:banner}.\n");
    tex.push_str("\\end{document}\n");

    let banner_png = build_minimal_png(400, 120);
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    vfs.mount_file("banner.png", Arc::<[u8]>::from(banner_png.as_slice()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(out.converged, "expected convergence");
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected errors: {:?}",
        out.diagnostics
    );
    assert!(
        out.document.pages.len() >= 2,
        "expected multi-page two-column document, got {} pages",
        out.document.pages.len()
    );

    // US Letter default: width=612, margins=72 -> text_w=468, col_sep=18, col_w=225.
    let margin_l = 72.0;
    let text_w = 468.0;
    let col_sep = 18.0;
    let col_w = (text_w - col_sep) * 0.5;
    let col1_min_x = margin_l;
    let col1_max_x = margin_l + col_w;
    let col2_min_x = margin_l + col_w + col_sep;
    let col2_max_x = margin_l + text_w;

    // 1) Verify `\maketitle` spans across the center gutter (`> col1_max_x` and centered in text_w).
    let p0 = &out.document.pages[0];
    let mut p0_runs = Vec::new();
    collect_glyph_runs(p0, &mut p0_runs);
    let title_run = p0_runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("Two-Column Academic Paper"))
        .expect("title run on page 0");
    assert!(
        title_run.0.bbox.x < col1_max_x && title_run.0.bbox.max_x() > col2_min_x,
        "expected \\maketitle to span across both columns, got bbox {:?}",
        title_run.0.bbox
    );

    // 2) Verify body paragraphs occupy the two non-overlapping column x-ranges.
    let mut saw_col1 = false;
    let mut saw_col2 = false;
    for page in &out.document.pages {
        let mut runs = Vec::new();
        collect_glyph_runs(page, &mut runs);
        for (item, run) in runs {
            let txt = run.unicode_text();
            if !txt.contains("Body paragraph") && !txt.contains("memoization") {
                continue;
            }
            let x0 = item.bbox.x;
            let x1 = item.bbox.max_x();
            let in_col1 = x0 >= col1_min_x - 0.5 && x1 <= col1_max_x + 1.0;
            let in_col2 = x0 >= col2_min_x - 0.5 && x1 <= col2_max_x + 1.0;
            assert!(
                in_col1 || in_col2,
                "body text `{txt}` must lie inside col 1 [{col1_min_x}, {col1_max_x}] or col 2 [{col2_min_x}, {col2_max_x}], got [{x0}, {x1}]"
            );
            assert!(
                !(x0 < col1_max_x - 1.0 && x1 > col2_min_x + 1.0),
                "body text `{txt}` must not cross gutter: [{x0}, {x1}]"
            );
            if in_col1 {
                saw_col1 = true;
            }
            if in_col2 {
                saw_col2 = true;
            }
        }
    }
    assert!(saw_col1 && saw_col2, "expected body text in both columns");

    // 3) Verify `figure*` spans full width at the top of its page without overlapping either column.
    let (fig_page_idx, fig_page, fig_item) = out
        .document
        .pages
        .iter()
        .enumerate()
        .find_map(|(idx, p)| {
            let mut all = Vec::new();
            collect_items(p, &mut all);
            all.into_iter().find_map(|it| {
                if matches!(it.kind, SceneKind::Image(_)) {
                    Some((idx, p, it.clone()))
                } else {
                    None
                }
            })
        })
        .expect("expected figure* image in document");

    assert!(
        matches!(fig_item.struct_tag, Some(StructTag::Figure { .. })),
        "expected StructTag::Figure on figure* image"
    );
    assert!(
        fig_item.bbox.width > col_w + col_sep,
        "expected figure* width ({}) to exceed single column ({col_w})",
        fig_item.bbox.width
    );
    assert!(
        fig_item.bbox.y <= 90.0,
        "expected figure* at top of page {fig_page_idx}, got y={}",
        fig_item.bbox.y
    );

    // Find the caption of `figure*` on the same page and ensure all body runs start below it.
    let mut fig_page_runs = Vec::new();
    collect_glyph_runs(fig_page, &mut fig_page_runs);
    let cap_bottom = fig_page_runs
        .iter()
        .filter(|(_, r)| {
            let t = r.unicode_text();
            t.contains("Figure 1:") || t.contains("Full-width overview")
        })
        .map(|(it, _)| it.bbox.max_y())
        .fold(fig_item.bbox.max_y(), f64::max);

    for (item, run) in &fig_page_runs {
        let txt = run.unicode_text();
        if txt.contains("Body paragraph") || txt.contains("incremental typesetting") {
            assert!(
                item.bbox.y >= cap_bottom - 0.5,
                "body text `{txt}` at y={} overlaps figure* bottom {cap_bottom}",
                item.bbox.y
            );
        }
    }

    // Verify \ref{fig:banner} and \pageref{fig:banner} resolved accurately.
    let all_text: String = out.document.pages.iter().map(page_text).collect();
    let expected_page = fig_page_idx + 1;
    assert!(
        all_text.contains(&format!("Figure 1 on page {expected_page}")),
        "expected resolved Figure 1 and page {expected_page}, got: {all_text}"
    );
}

#[test]
fn t19_float_deferral_clearpage_and_ref_resolution() {
    // Fill most of column 1, then insert a tall [htbp] figure that cannot fit at the bottom of
    // column 1 and must defer cleanly to the top of column 2 / next page.
    let mut tex = String::from(
        r"\documentclass[twocolumn]{article}
\usepackage{graphicx}
\begin{document}
\section{Experiments}
",
    );

    // ~9 medium paragraphs fill column 1 to ~75% on US Letter, leaving < 364pt before bottom.
    for i in 1..=9 {
        tex.push_str(&format!(
            "Column one paragraph {i} contains enough text to advance down the left column \
             so remaining space becomes small before the tall figure appears in source order.\n\n"
        ));
    }

    tex.push_str(
        r"\begin{figure}[htbp]
\centering
\includegraphics[width=0.9\linewidth]{tall.png}
\caption{Tall deferred figure.}
\label{fig:tall}
\end{figure}

More text after the figure declaration that continues filling column one and column two.
See Figure~\ref{fig:tall} on page~\pageref{fig:tall}.

\clearpage
\section{Post Clearpage}
\begin{figure}[b]
\centering
\rule{1.5in}{0.6in}
\caption{Bottom float after clearpage.}
\label{fig:bot}
\end{figure}
Text in section two after clearpage referencing Figure~\ref{fig:bot}.
\end{document}
",
    );

    let tall_png = build_minimal_png(200, 360);
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    vfs.mount_file("tall.png", Arc::<[u8]>::from(tall_png.as_slice()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(out.converged);
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected errors: {:?}",
        out.diagnostics
    );

    // Locate tall.png and verify it landed at the top of column 2 (or top of next page), never overlapping!
    let (tall_page_idx, tall_page, tall_item) = out
        .document
        .pages
        .iter()
        .enumerate()
        .find_map(|(idx, p)| {
            let mut all = Vec::new();
            collect_items(p, &mut all);
            all.into_iter().find_map(|it| {
                if matches!(it.kind, SceneKind::Image(_)) {
                    Some((idx, p, it.clone()))
                } else {
                    None
                }
            })
        })
        .expect("tall.png image placed");

    assert!(
        tall_item.bbox.y <= 90.0,
        "expected deferred [htbp] figure at top of column 2 / next page, got y={}",
        tall_item.bbox.y
    );

    // Ensure no text in the same column as `tall_item` overlaps its bounding box vertically.
    let mut runs = Vec::new();
    collect_glyph_runs(tall_page, &mut runs);
    let same_col_left = tall_item.bbox.x - 20.0;
    let same_col_right = tall_item.bbox.max_x() + 20.0;
    for (it, run) in &runs {
        if it.bbox.x >= same_col_left && it.bbox.max_x() <= same_col_right {
            let t = run.unicode_text();
            if t.contains("Figure 1:") || t.contains("Tall deferred") {
                continue;
            }
            let overlaps_y = it.bbox.y < tall_item.bbox.max_y() - 0.5
                && it.bbox.max_y() > tall_item.bbox.y + 0.5;
            assert!(
                !overlaps_y,
                "text `{t}` bbox {:?} overlaps deferred figure {:?}",
                it.bbox, tall_item.bbox
            );
        }
    }

    // Verify \clearpage pushed "Post Clearpage" onto a subsequent page after the tall figure's page (or after flushing).
    let post_clearpage_idx = out
        .document
        .pages
        .iter()
        .position(|p| page_text(p).contains("Post Clearpage"))
        .expect("Post Clearpage section present");
    assert!(
        post_clearpage_idx >= tall_page_idx,
        "\\clearpage section (page {post_clearpage_idx}) must not precede deferred float (page {tall_page_idx})"
    );

    // Verify accurate \ref resolution for both Figure 1 and Figure 2.
    let full_text: String = out.document.pages.iter().map(page_text).collect();
    assert!(
        full_text.contains(&format!("Figure 1 on page {}", tall_page_idx + 1)),
        "expected Figure 1 ref + pageref, got: {full_text}"
    );
    assert!(
        full_text.contains("referencing Figure 2"),
        "expected Figure 2 ref, got: {full_text}"
    );
}

#[test]
fn t19_rich_tabular_p_width_multicolumn_and_booktabs() {
    let tex = r"\documentclass{article}
\usepackage{booktabs,array}
\begin{document}
\begin{table}[htbp]
\centering
\caption{Rich booktabs table with paragraph column and multicolumn.}
\label{tab:rich}
\begin{tabular}{l p{2in} r}
\toprule
Metric & \multicolumn{2}{c}{Header} \\
\cline{2-3}
Alpha & This is a fairly long paragraph inside a two inch fixed width column that must wrap cleanly into multiple lines without overflowing & 42 \\
\midrule
Beta & Short note & 99 \\
\bottomrule
\end{tabular}
\end{table}

Results are summarized in Table~\ref{tab:rich}.
\end{document}
";

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(out.converged);
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected errors: {:?}",
        out.diagnostics
    );

    let p0 = &out.document.pages[0];
    let text = page_text(p0);
    assert!(
        text.contains("Table 1:"),
        "expected Table 1 caption, got: {text}"
    );
    assert!(
        text.contains("Table 1."),
        "expected resolved Table 1 ref, got: {text}"
    );

    // Collect all table PathItems (toprule, cline{2-3}, midrule, bottomrule) and table GlyphRuns.
    let mut all = Vec::new();
    collect_items(p0, &mut all);

    let mut rules: Vec<(f64, f64, f64, f64)> = Vec::new(); // (x0, x1, y, stroke_width)
    let mut table_runs: Vec<(&SceneItem, String)> = Vec::new();
    for item in &all {
        if item.struct_tag != Some(StructTag::Table) {
            continue;
        }
        match &item.kind {
            SceneKind::Path(path) => {
                if let Some(stroke) = &path.stroke
                    && let (Some(PathCmd::MoveTo(p_start)), Some(PathCmd::LineTo(p_end))) =
                        (path.commands.first(), path.commands.get(1))
                {
                    rules.push((p_start.x, p_end.x, p_start.y, stroke.width));
                }
            }
            SceneKind::GlyphRun(run) => {
                table_runs.push((item, run.unicode_text()));
            }
            _ => {}
        }
    }

    // Should have 4 horizontal rules: \toprule (0.8), \cline{2-3} (0.5), \midrule (0.5), \bottomrule (0.8).
    assert_eq!(
        rules.len(),
        4,
        "expected 4 table rules (toprule, cline, midrule, bottomrule), got {:?}",
        rules
    );

    // Sort rules top-to-bottom by y.
    rules.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap());
    let (top_x0, top_x1, _, top_w) = rules[0];
    let (cl_x0, cl_x1, _, cl_w) = rules[1];
    let (mid_x0, mid_x1, _, mid_w) = rules[2];
    let (bot_x0, bot_x1, _, bot_w) = rules[3];

    assert!(
        (top_w - 0.8).abs() < 1e-3,
        "expected toprule 0.8pt, got {top_w}"
    );
    assert!(
        (cl_w - 0.5).abs() < 1e-3,
        "expected cline 0.5pt, got {cl_w}"
    );
    assert!(
        (mid_w - 0.5).abs() < 1e-3,
        "expected midrule 0.5pt, got {mid_w}"
    );
    assert!(
        (bot_w - 0.8).abs() < 1e-3,
        "expected bottomrule 0.8pt, got {bot_w}"
    );

    // Full-width rules share identical [x0, x1]; `\cline{2-3}` starts strictly right of column 1 (`cl_x0 > top_x0`)
    // and ends at the right edge of column 3 (`cl_x1 == top_x1`).
    assert!((top_x0 - mid_x0).abs() < 1e-3 && (top_x0 - bot_x0).abs() < 1e-3);
    assert!((top_x1 - mid_x1).abs() < 1e-3 && (top_x1 - bot_x1).abs() < 1e-3);
    assert!(
        cl_x0 > top_x0 + 20.0 && (cl_x1 - top_x1).abs() < 1e-3,
        "expected \\cline{{2-3}} [{cl_x0}, {cl_x1}] to span cols 2..3 inside [{top_x0}, {top_x1}]"
    );

    // Check wrapped lines inside `p{2in}` (`144 pt` width):
    // Find all GlyphRuns belonging to the wrapped `p{2in}` cell ("fairly long paragraph", etc.).
    let wrapped_lines: Vec<&SceneItem> = table_runs
        .iter()
        .filter(|(_, t)| {
            t.contains("fairly")
                || t.contains("fixed width")
                || t.contains("wrap cleanly")
                || t.contains("overflowing")
        })
        .map(|(it, _)| *it)
        .collect();
    assert!(
        wrapped_lines.len() >= 2,
        "expected p{{2in}} cell to wrap across >= 2 lines, got {}",
        wrapped_lines.len()
    );
    for it in &wrapped_lines {
        assert!(
            it.bbox.width <= 144.0 + 0.5,
            "wrapped line inside p{{2in}} exceeded 144 pt width: width={}",
            it.bbox.width
        );
        assert!(
            it.bbox.x >= cl_x0 && it.bbox.max_x() <= cl_x0 + 144.0 + 12.5,
            "wrapped line {:?} fell outside p{{2in}} column starting at {cl_x0}",
            it.bbox
        );
    }

    // Check `\multicolumn{2}{c}{Header}` is centered within `[cl_x0, cl_x1]`.
    let (hdr_item, _) = table_runs
        .iter()
        .find(|(_, t)| t.contains("Header"))
        .expect("Header multicolumn run");
    let hdr_center = hdr_item.bbox.x + hdr_item.bbox.width * 0.5;
    let span_center = (cl_x0 + cl_x1) * 0.5;
    assert!(
        (hdr_center - span_center).abs() < 2.0,
        "expected \\multicolumn{{2}}{{c}}{{Header}} centered at {span_center}, got {hdr_center}"
    );
}

#[test]
fn t19_oversized_float_warning_dynamic_column_switch_memoization_and_balance() {
    // 1) Oversized float (> page height) must emit DiagnosticCode::OverfullVBox and never hang.
    let huge_png = build_minimal_png(400, 1200);
    let oversized_tex = r"\documentclass[twocolumn]{article}
\usepackage{graphicx}
\begin{document}
Before oversized float.
\begin{figure}[t]
\includegraphics[width=3in]{huge.png}
\caption{Oversized figure.}
\end{figure}
After oversized float.
\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(oversized_tex.as_bytes()))
        .unwrap();
    vfs.mount_file("huge.png", Arc::<[u8]>::from(huge_png.as_slice()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning && d.code == DiagnosticCode::OverfullVBox),
        "expected OverfullVBox warning for oversized float, got {:?}",
        out.diagnostics
    );
    let all_txt: String = out.document.pages.iter().map(page_text).collect();
    assert!(all_txt.contains("Before oversized") && all_txt.contains("After oversized"));

    // 2) Dynamic \twocolumn / \onecolumn / \setlength{\columnsep} + \balance + memoization key check.
    let switch_tex = r"\documentclass{article}
\usepackage{balance}
\setlength{\columnsep}{24pt}
\begin{document}
One-column introductory paragraph with enough words to span across the full page width nicely.

\twocolumn
First balanced two-column paragraph with several words to wrap at the narrower column width.

Second balanced two-column paragraph with several words to test column balancing at the end.

Third balanced two-column paragraph with enough words to fill left and right columns evenly.

\balance
\onecolumn
Final one-column conclusion paragraph back at full width again.
\end{document}
";
    let mut vfs2 = Vfs::new();
    let root2 = vfs2
        .mount_file("switch.tex", Arc::<[u8]>::from(switch_tex.as_bytes()))
        .unwrap();
    let mut b2 = RustIncrementalBackend::new().unwrap();
    b2.open_root(root2, &vfs2).unwrap();
    let res1 = b2.converge_background(&vfs2, &CancelToken::new()).unwrap();

    assert!(
        res1.document.pages.len() >= 3,
        "expected >= 3 pages across 1-col -> 2-col -> 1-col switches, got {}",
        res1.document.pages.len()
    );

    // On page 1 (the two-column balanced section with columnsep=24pt -> col_w=(468-24)/2=222pt):
    let p_two = &res1.document.pages[1];
    let mut two_runs = Vec::new();
    collect_glyph_runs(p_two, &mut two_runs);
    let in_left = two_runs
        .iter()
        .any(|(it, _r)| !matches!(it.struct_tag, Some(StructTag::Artifact)) && it.bbox.x < 294.0);
    let in_right = two_runs
        .iter()
        .any(|(it, _r)| !matches!(it.struct_tag, Some(StructTag::Artifact)) && it.bbox.x >= 317.5);
    let _ = two_runs; // used above
    assert!(
        in_left && in_right,
        "expected \\balance to distribute two-column paragraphs across both columns"
    );

    // Edit document to switch `\documentclass{article}` -> `\documentclass[twocolumn]{article}`
    // and ensure memoized paragraph lines re-wrap to the new column width (no stale 1-col cache).
    let edited = switch_tex.replace(
        "\\documentclass{article}",
        "\\documentclass[twocolumn]{article}",
    );
    let sum = vfs2
        .apply_edit(root2, 0..switch_tex.len(), &edited)
        .unwrap();
    b2.notify_edit(&sum, &vfs2);
    let res2 = b2.converge_background(&vfs2, &CancelToken::new()).unwrap();
    let mut p0_runs = Vec::new();
    collect_glyph_runs(&res2.document.pages[0], &mut p0_runs);
    for (it, r) in p0_runs {
        if r.unicode_text().contains("One-column introductory") {
            assert!(
                it.bbox.max_x() <= 72.0 + 222.0 + 2.0,
                "memoized paragraph must re-wrap to 2-col width when switching to twocolumn, got max_x={}",
                it.bbox.max_x()
            );
        }
    }

    // Determinism check: re-compiling identical source yields identical visual_hash and pdf_hash.
    let mut b3 = RustIncrementalBackend::new().unwrap();
    b3.open_root(root2, &vfs2).unwrap();
    let res3 = b3.converge_background(&vfs2, &CancelToken::new()).unwrap();
    assert_eq!(res2.document.pages.len(), res3.document.pages.len());
    for (pa, pb) in res2.document.pages.iter().zip(res3.document.pages.iter()) {
        assert_eq!(pa.visual_hash, pb.visual_hash);
        assert_eq!(pa.pdf_hash, pb.pdf_hash);
    }
}

#[test]
fn t19_newpage_advances_column_in_twocolumn_mode_and_booktabs_widths() {
    let tex = r"\documentclass[twocolumn]{article}
\usepackage{booktabs}
\begin{document}
Left column only line.
\newpage
Right column line after newpage.

\begin{tabular}{l p{0.4\linewidth}}
\toprule
K & Long description inside 0.4 linewidth column that wraps properly \\
\bottomrule
\end{tabular}
\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert_eq!(
        out.document.pages.len(),
        1,
        "\\newpage in column 1 of twocolumn mode should advance to column 2 on the same page"
    );

    let p0 = &out.document.pages[0];
    let mut runs = Vec::new();
    collect_glyph_runs(p0, &mut runs);
    let left_run = runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("Left column only"))
        .expect("left column run");
    let right_run = runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("Right column line"))
        .expect("right column run");

    assert!(left_run.0.bbox.x < 297.0);
    assert!(
        right_run.0.bbox.x >= 314.0,
        "expected right column x >= 315, got {}",
        right_run.0.bbox.x
    );
}

#[test]
fn t19_float_specifiers_h_b_table_star_and_vertical_rules() {
    let tex = r"\documentclass[twocolumn]{article}
\usepackage{booktabs,float}
\begin{document}
Intro paragraph before exact H float.

\begin{figure}[H]
\centering
\rule{1.2in}{0.4in}
\caption{Exact inline H figure.}
\label{fig:exacth}
\end{figure}

Paragraph after H float and before bottom b float.

\begin{figure}[b]
\centering
\rule{1.2in}{0.5in}
\caption{Bottom column b figure.}
\label{fig:botb}
\end{figure}

Body paragraph that flows above the bottom b float in column one.

\begin{table*}[t]
\centering
\caption{Wide two-column table star.}
\label{tab:wide}
\begin{tabular}{|l|p{3cm}|p{25mm}|p{4em}|}
\hline
ID & \multicolumn{2}{c|}{Spanned Middle} & Val \\
\hline
1 & Text wrapping inside three centimeters & Text inside twenty five millimeters & 10 \\
\hline
\end{tabular}
\end{table*}

See Figure~\ref{fig:exacth}, Figure~\ref{fig:botb}, and Table~\ref{tab:wide}.
\end{document}
";
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(out.converged);
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected errors: {:?}",
        out.diagnostics
    );

    let p0 = &out.document.pages[0];
    let mut p0_items = Vec::new();
    collect_items(p0, &mut p0_items);

    // `[H]` figure appears near top after "Intro paragraph", while `[b]` figure sits near bottom.
    let mut p0_runs = Vec::new();
    collect_glyph_runs(p0, &mut p0_runs);
    let fig1_cap = p0_runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("Figure 1:"))
        .expect("Figure 1 caption on page 0");
    let fig2_cap = p0_runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("Figure 2:"))
        .expect("Figure 2 caption on page 0");
    let body_above = p0_runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("flows above"))
        .expect("body text above [b] float");

    assert!(
        fig1_cap.0.bbox.y < body_above.0.bbox.y,
        "expected [H] figure above body text"
    );
    assert!(
        fig2_cap.0.bbox.y > body_above.0.bbox.max_y() + 100.0,
        "expected [b] figure anchored near bottom of column (fig2_y={}, body_max_y={})",
        fig2_cap.0.bbox.y,
        body_above.0.bbox.max_y()
    );

    // Verify `table*` placed at top of page 2 (`pages[1]`) with vertical rules `|`.
    assert!(out.document.pages.len() >= 2, "expected table* on page 2");
    let p1 = &out.document.pages[1];
    let mut p1_items = Vec::new();
    collect_items(p1, &mut p1_items);
    let vrule_count = p1_items
        .iter()
        .filter(|it| {
            it.struct_tag == Some(StructTag::Table)
                && matches!(&it.kind, SceneKind::Path(p) if p.commands.windows(2).any(|w| {
                    matches!((&w[0], &w[1]), (PathCmd::MoveTo(a), PathCmd::LineTo(b)) if (a.x - b.x).abs() < 1e-3 && (b.y - a.y).abs() > 5.0)
                }))
        })
        .count();
    assert!(
        vrule_count >= 5,
        "expected vertical rules from |...| table spec, got {vrule_count}"
    );

    let full_text: String = out.document.pages.iter().map(page_text).collect();
    assert!(
        full_text.contains("Figure 1")
            && full_text.contains("Figure 2")
            && full_text.contains("Table 1"),
        "expected all float refs resolved, got: {full_text}"
    );
}
