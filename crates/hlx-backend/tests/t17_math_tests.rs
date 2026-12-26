#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::Arc;

use hlx_backend::{CancelToken, CompilerBackend, DiagnosticCode, RustIncrementalBackend, Severity};
use hlx_scene::{PageScene, SceneItem, SceneKind, StructTag};
use hlx_span::SpanId;
use hlx_vfs::Vfs;

fn compile_doc(src: &str) -> hlx_backend::CompileOutput {
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap()
}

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

#[test]
fn t17_comprehensive_math_document_and_geometry() {
    let src = r#"\documentclass[10pt]{article}
\usepackage{amsmath,amssymb}
\begin{document}
\section{Advanced Math}

We state that $\text{for all } x \in \mathbb{R}$ and $\mathbf{v} \in \mathcal{L}$, inline sum $\sum_{i=1}^{n} i$ has side limits, while $\left(\frac{a}{b}\right)$ stretches cleanly.

\[\left(\frac{a}{b}\right) + \left[\frac{c}{d}\right] + \left\{\frac{e}{f}\right\} + \left|\frac{g}{h}\right| + \left\|\frac{p}{q}\right\| + \left\langle u, v \right\rangle + \left\lfloor \frac{n}{2} \right\rfloor + \left\lceil \frac{m}{2} \right\rceil + \left. \frac{dy}{dx} \right|_{0}\]

\[\big( x \big) \Big[ y \Big] \bigg\{ z \bigg\} \Bigg| w \Bigg|\]

\[
\begin{pmatrix}
111 & 2 \\
3 & 444
\end{pmatrix}
\quad
\begin{bmatrix}
a & b \\
c & d
\end{bmatrix}
\quad
\begin{Bmatrix}
p & q
\end{Bmatrix}
\quad
\begin{vmatrix}
u & v
\end{vmatrix}
\quad
\begin{Vmatrix}
r & s
\end{Vmatrix}
\quad
\begin{matrix}
1 & 0 \\
0 & 1
\end{matrix}
\quad
\begin{smallmatrix}
1 & 2 \\
3 & 4
\end{smallmatrix}
\]

\[
f(x) = \begin{cases}
x^2 + 1 & x \geq 0 \\
-x & x < 0
\end{cases}
\]

\[\sum_{i=1}^{n} \frac{1}{i^2} = \frac{\pi^2}{6}, \quad \prod_{k=1}^{m} k, \quad \coprod_{j} A_j, \quad \bigcup_{k=1}^{N} E_k, \quad \bigcap_{k=1}^{N} F_k\]

\[\int_{0}^{1} x\,dx + \int\limits_{0}^{1} t\:dt + \iint_{D} f\;dA + \iiint_{V} g\!dV + \oint_{C} \mathbf{F}\cdot d\mathbf{r}\]

\[\lim_{n \to \infty} a_n + \sup_{x} g(x) + \inf_{y} h(y) + \max_{k} p_k + \min_{j} q_j + \arg\min_{\theta} L(\theta) + \arg\max_{\phi} P(\phi)\]

\[\hat{x} + \widehat{abc} + \bar{y} + \overline{x+y} + \underline{z} + \tilde{f} + \widetilde{fg} + \vec{v} + \dot{q} + \ddot{q} + \overbrace{a+b}^{2} + \underbrace{x_1 + \cdots + x_n}_{n \text{ terms}}\]

\[\mathbf{M} + \mathrm{d}x + \mathit{AB} + \mathcal{H} + \mathbb{Z} \qquad \mathbb{C}\]

See Euler identity \eqref{eq:euler} and third line \eqref{eq:third}.

\begin{align}
e^{i\pi} + 1 &= 0 \label{eq:euler} \\
\alpha + \beta &= \gamma \nonumber \\
\delta + \varepsilon &= \zeta \label{eq:third}
\end{align}

\begin{align*}
u &= v \\
w &= z
\end{align*}

\begin{gather}
a + b = c \\
d + e = f
\end{gather}

\begin{gather*}
p = q
\end{gather*}
\end{document}
"#;

    let out1 = compile_doc(src);
    let out2 = compile_doc(src);

    assert!(out1.converged, "expected convergence");
    assert!(
        !out1
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected error diagnostics: {:?}",
        out1.diagnostics
    );
    assert!(
        !out1
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::UndefinedReference),
        "unexpected undefined references: {:?}",
        out1.diagnostics
    );

    // Determinism and PageScene validation.
    assert_eq!(out1.document.pages.len(), out2.document.pages.len());
    for (p1, p2) in out1.document.pages.iter().zip(out2.document.pages.iter()) {
        p1.validate(&out1.resources)
            .expect("valid PageScene geometry and resource refs");
        assert_eq!(p1.visual_hash, p2.visual_hash);
        assert_eq!(p1.pdf_hash, p2.pdf_hash);
    }

    let all_text: String = out1.document.pages.iter().map(page_text).collect();
    assert!(
        all_text.contains("for all"),
        "expected \\text{{for all }} rendered in upright text: {all_text}"
    );
    assert!(
        all_text.contains('ℝ') && all_text.contains('ℤ') && all_text.contains('ℂ'),
        "expected blackboard bold glyphs ℝ, ℤ, ℂ: {all_text}"
    );
    assert!(
        all_text.contains("(1)") && all_text.contains("(2)"),
        "expected \\eqref{{eq:euler}} -> (1) and \\eqref{{eq:third}} -> (2): {all_text}"
    );
    assert!(
        !all_text.contains("(??)"),
        "expected all \\eqref references to resolve: {all_text}"
    );

    // Verify all math items have StructTag::Formula and non-detached SpanIds.
    let mut formula_item_count = 0usize;
    let mut path_count = 0usize;
    for page in &out1.document.pages {
        let mut items = Vec::new();
        collect_items(page, &mut items);
        for item in items {
            if matches!(item.struct_tag, Some(StructTag::Formula { .. })) {
                formula_item_count += 1;
                assert_ne!(
                    item.span,
                    SpanId::DETACHED,
                    "formula item must carry non-detached SpanId: {item:?}"
                );
                if matches!(item.kind, SceneKind::Path(_)) {
                    path_count += 1;
                }
            }
        }
    }
    assert!(formula_item_count > 50, "expected rich formula scene items");
    assert!(
        path_count > 20,
        "expected stretchy delimiters, fraction bars, and accents as PathItems, got {path_count}"
    );
}

#[test]
fn t17_exact_stretchy_delimiter_matrix_limits_and_align_geometry() {
    // 1. Stretchy \left(\frac{a}{b}\right): delimiter height >= enclosed fraction height
    //    and symmetric around math axis (~0.25 em above baseline).
    let delim_doc = r#"\documentclass[10pt]{article}
\begin{document}
\[\left(\frac{a}{b}\right)\]
\end{document}
"#;
    let out = compile_doc(delim_doc);
    let page = &out.document.pages[0];
    let mut items = Vec::new();
    collect_items(page, &mut items);

    let mut path_items: Vec<&SceneItem> = items
        .iter()
        .copied()
        .filter(|i| {
            matches!(i.struct_tag, Some(StructTag::Formula { .. }))
                && matches!(i.kind, SceneKind::Path(_))
        })
        .collect();
    // Expect 3 paths: left `(`, fraction bar, right `)`.
    assert_eq!(
        path_items.len(),
        3,
        "expected 3 math paths (left, bar, right)"
    );
    path_items.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));

    let left_paren = path_items[0];
    let frac_bar = path_items[1];
    let right_paren = path_items[2];

    // Find numerator `a` and denominator `b` glyph runs.
    let mut runs = Vec::new();
    collect_glyph_runs(page, &mut runs);
    let a_item = runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "a")
        .expect("numerator a")
        .0;
    let b_item = runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "b")
        .expect("denominator b")
        .0;

    let frac_span_h = b_item.bbox.max_y() - a_item.bbox.min_y();
    assert!(
        left_paren.bbox.height >= frac_span_h,
        "left paren height {} should be >= enclosed frac height {}",
        left_paren.bbox.height,
        frac_span_h
    );
    assert!(
        (left_paren.bbox.height - right_paren.bbox.height).abs() < 1e-6,
        "left and right delimiters must match height"
    );
    // Symmetric around math axis (which equals the fraction bar y center!).
    let bar_center_y = frac_bar.bbox.center().y;
    let paren_center_y = left_paren.bbox.center().y;
    assert!(
        (paren_center_y - bar_center_y).abs() < 0.5,
        "delimiter center {paren_center_y} should sit on math axis {bar_center_y}"
    );

    // 2. Matrix column alignment and multi-line SpanIds.
    let matrix_doc = r#"\documentclass[10pt]{article}
\begin{document}
\[
\begin{pmatrix}
11111 & 2 \\
3 & 44444
\end{pmatrix}
\]

\[
\begin{cases}
x & x > 0 \\
-x & x \le 0
\end{cases}
\]
\end{document}
"#;
    let m_out = compile_doc(matrix_doc);
    let m_page = &m_out.document.pages[0];
    let mut m_runs = Vec::new();
    collect_glyph_runs(m_page, &mut m_runs);

    let cell_11111 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "11111")
        .expect("11111")
        .0;
    let cell_3 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "3")
        .expect("3")
        .0;
    let cell_2 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "2")
        .expect("2")
        .0;
    let cell_44444 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "44444")
        .expect("44444")
        .0;

    // Centered column alignment in pmatrix: center_x of `3` matches center_x of `11111`,
    // and center_x of `2` matches center_x of `44444`.
    assert!(
        (cell_11111.bbox.center().x - cell_3.bbox.center().x).abs() < 0.5,
        "pmatrix col 0 must be centered: 11111 cx={}, 3 cx={}",
        cell_11111.bbox.center().x,
        cell_3.bbox.center().x
    );
    assert!(
        (cell_2.bbox.center().x - cell_44444.bbox.center().x).abs() < 0.5,
        "pmatrix col 1 must be centered: 2 cx={}, 44444 cx={}",
        cell_2.bbox.center().x,
        cell_44444.bbox.center().x
    );
    // Row baselines align across columns.
    assert!(
        (cell_11111.bbox.y - cell_2.bbox.y).abs() < 1e-4,
        "row 0 cells must share y alignment"
    );
    // Distinct line SpanIds for row 0 vs row 1!
    assert_ne!(cell_11111.span, SpanId::DETACHED);
    assert_ne!(cell_3.span, SpanId::DETACHED);
    assert_ne!(
        cell_11111.span, cell_3.span,
        "cells on different lines of pmatrix should have distinct line SpanIds"
    );

    // 3. Big operator stacked vs side limits.
    let ops_doc = r#"\documentclass[10pt]{article}
\begin{document}
Inline sum $\sum_{k=1}^{m} k$.

\[\sum_{i=1}^{n} a_i\]

\[\int_{0}^{9} f(x)\,dx\]

\[\int\limits_{7}^{8} g(t)\,dt\]
\end{document}
"#;
    let ops_out = compile_doc(ops_doc);
    let ops_page = &ops_out.document.pages[0];
    let mut ops_runs = Vec::new();
    collect_glyph_runs(ops_page, &mut ops_runs);

    // Display \sum: `n` above `∑`, `i` below `∑`, centered on `∑`.
    let display_sum = ops_runs
        .iter()
        .rfind(|(_, r)| r.unicode_text() == "∑")
        .expect("display ∑")
        .0;
    let sup_n = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "n")
        .expect("display sum sup n")
        .0;
    let sub_i = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "i" && r.origin.y > display_sum.bbox.y)
        .expect("display sum sub i")
        .0;
    assert!(
        sup_n.bbox.max_y() <= display_sum.bbox.center().y,
        "display sum superscript must stack above operator"
    );
    assert!(
        sub_i.bbox.min_y() >= display_sum.bbox.center().y,
        "display sum subscript must stack below operator"
    );
    assert!(
        (sup_n.bbox.center().x - display_sum.bbox.center().x).abs() < 4.0,
        "display sum superscript must be centered on operator"
    );

    // Inline \sum: side limits (`m` is to the right of inline `∑`).
    let inline_sum = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "∑")
        .expect("inline ∑")
        .0;
    let inline_m = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "m")
        .expect("inline sum sup m")
        .0;
    assert!(
        inline_m.bbox.min_x() >= inline_sum.bbox.max_x() - 1.0,
        "inline sum limits must be placed to the side of ∑"
    );

    // Display \int defaults to side limits (`0` and `9` to the right of `∫`).
    let int_op = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "∫")
        .expect("display ∫")
        .0;
    let int_upper = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "9")
        .expect("int upper 9")
        .0;
    assert!(
        int_upper.bbox.min_x() >= int_op.bbox.max_x() - 1.0,
        "display \\int without \\limits must default to side limits"
    );

    // Display \int\limits stacks `8` above and `7` below.
    let int_lim_op = ops_runs
        .iter()
        .rfind(|(_, r)| r.unicode_text() == "∫")
        .expect("display ∫ with \\limits")
        .0;
    let int_lim_upper = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "8")
        .expect("int\\limits upper 8")
        .0;
    let int_lim_lower = ops_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "7")
        .expect("int\\limits lower 7")
        .0;
    assert!(
        int_lim_upper.bbox.center().y < int_lim_op.bbox.center().y
            && int_lim_lower.bbox.center().y > int_lim_op.bbox.center().y,
        "\\int\\limits must stack limits above and below operator"
    );
    assert!(
        (int_lim_upper.bbox.center().x - int_lim_op.bbox.center().x).abs() < 4.0,
        "\\int\\limits upper limit must center over ∫"
    );

    // 4. 3-row align: `=` signs aligned on same X, `\label{eq:euler}` -> `\eqref{eq:euler}` = `(1)`.
    let align_doc = r#"\documentclass[10pt]{article}
\begin{document}
Recall \eqref{eq:euler} and \eqref{eq:third}.

\begin{align}
x &= 1 \label{eq:euler} \\
y + z &= 222 \nonumber \\
w &= 3333 \label{eq:third}
\end{align}
\end{document}
"#;
    let a_out = compile_doc(align_doc);
    let a_page = &a_out.document.pages[0];
    let a_text = page_text(a_page);
    assert!(
        a_text.contains("Recall (1) and (2)"),
        "expected converged \\eqref values (1) and (2): {a_text}"
    );
    let mut a_runs = Vec::new();
    collect_glyph_runs(a_page, &mut a_runs);
    let eq_signs: Vec<_> = a_runs
        .iter()
        .filter(|(_, r)| r.unicode_text().starts_with('='))
        .collect();
    assert_eq!(eq_signs.len(), 3, "expected 3 aligned = signs");
    let x0 = eq_signs[0].0.bbox.x;
    for (item, _) in &eq_signs {
        assert!(
            (item.bbox.x - x0).abs() < 0.5,
            "align `=` column must align horizontally: expected x={x0}, got {}",
            item.bbox.x
        );
    }

    // Distinct row SpanIds for the 3 align rows.
    let row_spans: BTreeSet<SpanId> = eq_signs.iter().map(|(item, _)| item.span).collect();
    assert_eq!(
        row_spans.len(),
        3,
        "expected distinct line SpanIds for each align row"
    );

    // 5. `cases` left-aligned columns with ~1.0 em (10pt) gap.
    let cases_runs: Vec<_> = m_runs
        .iter()
        .filter(|(_, r)| matches!(r.unicode_text().as_str(), "x" | "0"))
        .collect();
    assert!(cases_runs.len() >= 2, "expected cases cells");
    let c0_item = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "x" && r.origin.y > cell_44444.bbox.max_y())
        .expect("cases row 0 col 0")
        .0;
    let c0_row1 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "−" && r.origin.y > c0_item.bbox.max_y())
        .expect("cases row 1 col 0")
        .0;
    assert!(
        (c0_item.bbox.x - c0_row1.bbox.x).abs() < 0.5,
        "cases col 0 must be left-aligned: row0 x={}, row1 x={}",
        c0_item.bbox.x,
        c0_row1.bbox.x
    );
    let c1_row0 = m_runs
        .iter()
        .find(|(_, r)| r.unicode_text() == "x" && r.origin.x > c0_item.bbox.max_x() + 5.0)
        .expect("cases row 0 col 1")
        .0;
    let c0_row1_x = m_runs
        .iter()
        .find(|(item, r)| {
            r.unicode_text() == "x"
                && (item.bbox.y - c0_row1.bbox.y).abs() < 0.5
                && r.origin.x < c1_row0.bbox.x
        })
        .expect("cases row 1 col 0 variable x")
        .0;
    let col0_max_x = c0_item.bbox.max_x().max(c0_row1_x.bbox.max_x());
    let gap = c1_row0.bbox.x - col0_max_x;
    assert!(
        (9.0..=11.0).contains(&gap),
        "expected ~1.0 em (10pt) gap in cases, got {gap}"
    );

    // 6. Accents (\hat{x}, \vec{v}, \underbrace{a+b}_{n}) emit PathItems above/below bases.
    let acc_doc = r#"\documentclass[10pt]{article}
\begin{document}
\[\hat{x} + \vec{v} + \underbrace{a+b}_{n}\]
\end{document}
"#;
    let acc_out = compile_doc(acc_doc);
    let acc_page = &acc_out.document.pages[0];
    let mut acc_items = Vec::new();
    collect_items(acc_page, &mut acc_items);
    let acc_paths: Vec<_> = acc_items
        .iter()
        .copied()
        .filter(|i| {
            matches!(i.struct_tag, Some(StructTag::Formula { .. }))
                && matches!(i.kind, SceneKind::Path(_))
        })
        .collect();
    assert!(
        acc_paths.len() >= 3,
        "expected PathItems for hat, vec, and underbrace, got {}",
        acc_paths.len()
    );
}

#[test]
fn t17_error_resilience_mismatched_left_and_unclosed_pmatrix() {
    let broken = r#"\documentclass{article}
\begin{document}
Valid leading paragraph renders first.

\[\left(\frac{a}{b}\]

Inline broken $\left( x + y$ still recovers.

\[\right) z\]

\[\begin{pmatrix} 1 & 2 \\ 3 & 4\]

\begin{pmatrix}
5 & 6

Valid trailing paragraph renders cleanly.
\end{document}
"#;

    let out = compile_doc(broken);
    assert!(!out.document.pages.is_empty());

    for page in &out.document.pages {
        page.validate(&out.resources)
            .expect("recovered pages must still pass PageScene validation");
    }

    let all_text: String = out.document.pages.iter().map(page_text).collect();
    assert!(
        all_text.contains("Valid leading paragraph renders first"),
        "expected leading paragraph: {all_text}"
    );
    assert!(
        all_text.contains("still recovers"),
        "expected inline recovery text: {all_text}"
    );
    assert!(
        all_text.contains("Valid trailing paragraph renders cleanly"),
        "expected trailing paragraph after unclosed pmatrix: {all_text}"
    );

    let err_diags: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        err_diags.len() >= 4,
        "expected diagnostics for mismatched \\left, stray \\right, and unclosed pmatrix: {err_diags:?}"
    );
    assert!(
        err_diags
            .iter()
            .any(|d| d.code == DiagnosticCode::SyntaxError && d.message.contains("\\left")),
        "expected \\left mismatch diagnostic: {err_diags:?}"
    );
    assert!(
        err_diags
            .iter()
            .any(|d| d.code == DiagnosticCode::SyntaxError && d.message.contains("\\right")),
        "expected stray \\right diagnostic: {err_diags:?}"
    );
    assert!(
        err_diags
            .iter()
            .any(|d| d.code == DiagnosticCode::UnclosedEnvironment),
        "expected UnclosedEnvironment diagnostic for unclosed pmatrix: {err_diags:?}"
    );
}

#[test]
fn t17_math_memoization_reuses_unchanged_equations() {
    let src = r#"\documentclass{article}
\begin{document}
Prose before formula with inline math $\left(\frac{x}{y}\right) + \mathbb{R}$.

\begin{align}
a &= \begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix} \label{eq:m} \\
b &= \sum_{i=1}^{n} \frac{1}{i^2}
\end{align}

Prose after formula stays editable here.
\end{document}
"#;

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(src.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();

    let cancel = CancelToken::new();
    let cold = backend.converge_background(&vfs, &cancel).unwrap();
    assert!(cold.converged);

    // Edit only the trailing prose paragraph; unchanged inline & display math must cache-hit!
    let needle = "stays editable here";
    let start = src.find(needle).unwrap();
    let end = start + needle.len();
    let summary = vfs.apply_edit(root, start..end, "WAS EDITED").unwrap();
    backend.notify_edit(&summary, &vfs);

    let warm = backend.compile_viewport(&vfs, 0, &cancel).unwrap();
    assert!(
        warm.metrics.cache_hits >= 2,
        "expected cached hits on unchanged math & first paragraph, got hits={} misses={}",
        warm.metrics.cache_hits,
        warm.metrics.cache_misses
    );
    assert!(page_text(&warm.pages[0]).contains("WAS EDITED"));
}
