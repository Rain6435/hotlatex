#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend::{CancelToken, CompilerBackend, DiagnosticCode, RustIncrementalBackend, Severity};
use hlx_scene::{LinkTarget, PageScene, SceneItem, SceneKind, StructTag};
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

fn collect_links(page: &PageScene) -> Vec<&hlx_scene::LinkAnnotation> {
    let mut all = Vec::new();
    collect_items(page, &mut all);
    all.into_iter()
        .filter_map(|it| match &it.kind {
            SceneKind::LinkAnnotation(l) => Some(l),
            _ => None,
        })
        .collect()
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

const SAMPLE_BIB: &str = r#"
@string{AW = "Addison-" # "Wesley"}

@book{knuth1984,
  author = {Donald Ervin Knuth},
  title = {The {TeX}book},
  publisher = AW,
  year = 1984,
}

@article{lamport1994,
  author = {Lamport, Leslie},
  title = {Document Preparation},
  journal = {Journal of Typesetting},
  volume = 12,
  pages = {10--25},
  year = 1994,
}

@inproceedings{turing1950,
  author = {Alan M. Turing and Alonso Church and others},
  title = {Computing Machinery},
  booktitle = {Proceedings of Mind},
  year = 1950,
}

@misc{unused2026,
  author = {Unused Author},
  title = {Only Included Via Nocite Star},
  year = 2026,
}
"#;

#[test]
fn t18_end_to_end_citations_links_struct_tags_and_hanging_indent() {
    let tex = r#"\documentclass{article}
\bibliographystyle{plain}
\begin{document}
\section{Introduction}
Seminal typesetting work \cite{knuth1984} and structured markup \cite[p.~42]{lamport1994}
as well as \citet{turing1950} and combined \citep{knuth1984,lamport1994}.

\newpage
\bibliography{refs}
\end{document}
"#;

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    vfs.mount_file("refs.bib", Arc::<[u8]>::from(SAMPLE_BIB.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    assert!(out.converged, "expected bibliography links to converge");
    assert!(
        !out.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "unexpected error diagnostics: {:?}",
        out.diagnostics
    );
    assert_eq!(out.document.pages.len(), 2);

    let p0_text = page_text(&out.document.pages[0]);
    let p1_text = page_text(&out.document.pages[1]);

    // Sorted alphabetically under `plain`:
    // [1] Donald Ervin Knuth (knuth1984)
    // [2] Leslie Lamport (lamport1994)
    // [3] Alan M. Turing, Alonso Church et al. (turing1950)
    assert!(p0_text.contains("[1]"), "expected [1] on page 0: {p0_text}");
    assert!(
        p0_text.contains("p.\u{00A0}42") || p0_text.contains("42"),
        "expected note p. 42 on page 0: {p0_text}"
    );
    assert!(
        p0_text.contains("Turing et al.") && p0_text.contains("[3]"),
        "expected \\citet author + [3] on page 0: {p0_text}"
    );

    assert!(
        p1_text.contains("References"),
        "expected References heading on page 1: {p1_text}"
    );
    assert!(
        p1_text.contains("Donald Ervin Knuth") && p1_text.contains("The TeXbook"),
        "expected Knuth entry on page 1: {p1_text}"
    );
    assert!(
        p1_text.contains("Leslie Lamport") && p1_text.contains("Journal of Typesetting"),
        "expected Lamport entry on page 1: {p1_text}"
    );
    assert!(
        p1_text.contains("Alan M. Turing") && p1_text.contains("et al."),
        "expected Turing entry on page 1: {p1_text}"
    );
    // `unused2026` was NOT cited and `\nocite{*}` was NOT used.
    assert!(
        !p1_text.contains("Only Included Via Nocite Star"),
        "uncited entry should not appear without \\nocite"
    );

    // Every in-text citation carries an internal LinkAnnotation pointing to page 1 (0-based)
    // with valid y_pt matching the bibliography entries' vertical range.
    let links = collect_links(&out.document.pages[0]);
    assert!(
        links.len() >= 5,
        "expected internal LinkAnnotations for all 5 cited occurrences, got {}",
        links.len()
    );
    let mut y_targets = Vec::new();
    for link in &links {
        match link.target {
            LinkTarget::InternalPage { page, y_pt } => {
                assert_eq!(
                    page, 1,
                    "expected citation link to target bibliography page 1"
                );
                assert!(y_pt >= 72.0, "expected y_pt inside content box, got {y_pt}");
                y_targets.push(y_pt);
            }
            ref other => panic!("expected InternalPage link target, got {other:?}"),
        }
    }
    // Entry [1] (Knuth) should have smaller y_pt than entry [2] (Lamport) < entry [3] (Turing).
    assert!(
        y_targets[0] < y_targets[1] && y_targets[1] < y_targets[2],
        "expected distinct increasing y_pt targets for entries 1, 2, 3: {y_targets:?}"
    );

    // Verify StructTags on page 1: Heading(1) for References, List + ListItem for entries,
    // and italic font on journal/book titles.
    let mut all_p1 = Vec::new();
    collect_items(&out.document.pages[1], &mut all_p1);
    let has_ref_heading = all_p1.iter().any(|it| {
        matches!(it.struct_tag, Some(StructTag::Heading(1)))
            && matches!(&it.kind, SceneKind::GlyphRun(r) if r.unicode_text().contains("References"))
    });
    assert!(
        has_ref_heading,
        "expected StructTag::Heading(1) on References"
    );

    let has_list_group = all_p1.iter().any(|it| {
        matches!(it.struct_tag, Some(StructTag::List)) && matches!(it.kind, SceneKind::Group(_))
    });
    assert!(has_list_group, "expected StructTag::List container group");

    let list_item_runs: Vec<_> = all_p1
        .iter()
        .filter_map(|it| match (&it.struct_tag, &it.kind) {
            (Some(StructTag::ListItem), SceneKind::GlyphRun(r)) => Some((it, r)),
            _ => None,
        })
        .collect();
    assert!(
        !list_item_runs.is_empty(),
        "expected StructTag::ListItem glyph runs"
    );

    // Verify continuation lines have hanging indent (start further right than `[1]` label).
    let label1_x = list_item_runs
        .iter()
        .find(|(_, r)| r.unicode_text().contains("[1]"))
        .map(|(it, _)| it.bbox.x)
        .expect("expected [1] label run");
    let min_x_all = list_item_runs
        .iter()
        .map(|(it, _)| it.bbox.x)
        .fold(f64::INFINITY, f64::min);
    assert!(
        (label1_x - min_x_all).abs() < 1.0,
        "expected [1] at left margin {min_x_all}, got {label1_x}"
    );
    let has_indented_cont = list_item_runs
        .iter()
        .any(|(it, r)| !r.unicode_text().starts_with('[') && it.bbox.x > label1_x + 15.0);
    assert!(
        has_indented_cont,
        "expected bibliography text/continuation lines indented past [1] label"
    );

    let distinct_bib_fonts: std::collections::BTreeSet<_> =
        list_item_runs.iter().map(|(_, r)| r.font).collect();
    assert!(
        distinct_bib_fonts.len() >= 2,
        "expected both regular and italic fonts in bibliography entries, got {:?}",
        distinct_bib_fonts
    );
}

#[test]
fn t18_styles_unsrt_abbrv_alpha_and_addbibresource_nocite() {
    let bib = r#"
@book{knuth1984a,
  author = {Donald Ervin Knuth},
  title = {The {TeX}book},
  publisher = {Addison-Wesley},
  year = 1984,
}
@book{knuth1984b,
  author = {Donald Ervin Knuth},
  title = {METAFONTbook},
  publisher = {Addison-Wesley},
  year = 1984,
}
@article{alpha2020,
  author = {Alice Alpha},
  title = {Alpha Paper},
  journal = {Alpha Journal},
  year = 2020,
}
@misc{extra2026,
  author = {Xavier Extra},
  title = {Extra Resource},
  year = 2026,
}
"#;

    // 1. `alpha` style with `\addbibresource` + `\printbibliography` + `\nocite{extra2026}`
    let tex_alpha = r#"\documentclass{article}
\usepackage{biblatex}
\bibliographystyle{alpha}
\addbibresource{refs.bib}
\begin{document}
Cite \cite{knuth1984b}, \cite{knuth1984a}, and \cite{alpha2020}.
\nocite{extra2026}
\printbibliography
\end{document}
"#;
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex_alpha.as_bytes()))
        .unwrap();
    vfs.mount_file("refs.bib", Arc::<[u8]>::from(bib.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();
    let all: String = out.document.pages.iter().map(page_text).collect();
    assert!(all.contains("[Knu84a]"), "expected [Knu84a]: {all}");
    assert!(all.contains("[Knu84b]"), "expected [Knu84b]: {all}");
    assert!(all.contains("[Alp20]"), "expected [Alp20]: {all}");
    assert!(
        all.contains("[Ext26]") && all.contains("Extra Resource"),
        "expected \\nocite entry: {all}"
    );

    // 2. `unsrt` + `\nocite{*}` + multiple `.bib` files (`\bibliography{a,b}`)
    let bib_a = r#"
@article{second2021,
  author = {Zack Zebra},
  title = {Cited First},
  journal = {Z Journal},
  year = 2021,
}
"#;
    let bib_b = r#"
@article{first2020,
  author = {Alice Aardvark},
  title = {Cited Second},
  journal = {A Journal},
  year = 2020,
}
"#;
    let tex_unsrt = r#"\documentclass{article}
\bibliographystyle{unsrt}
\begin{document}
First cite \cite{second2021}, then \cite{first2020}.
\bibliography{a,b}
\end{document}
"#;
    let mut vfs2 = Vfs::new();
    let root2 = vfs2
        .mount_file("main.tex", Arc::<[u8]>::from(tex_unsrt.as_bytes()))
        .unwrap();
    vfs2.mount_file("a.bib", Arc::<[u8]>::from(bib_a.as_bytes()))
        .unwrap();
    vfs2.mount_file("b.bib", Arc::<[u8]>::from(bib_b.as_bytes()))
        .unwrap();

    backend.open_root(root2, &vfs2).unwrap();
    let out2 = backend
        .converge_background(&vfs2, &CancelToken::new())
        .unwrap();
    let text2: String = out2.document.pages.iter().map(page_text).collect();
    let pos_zack = text2.find("Zack Zebra").expect("Zack Zebra present");
    let pos_alice = text2
        .find("Alice Aardvark")
        .expect("Alice Aardvark present");
    assert!(
        pos_zack < pos_alice,
        "unsrt must order first-cited Zack Zebra before second-cited Alice Aardvark"
    );

    // 3. `abbrv` + `\nocite{*}`
    let tex_abbrv = r#"\documentclass{article}
\bibliographystyle{abbrv}
\begin{document}
Only \cite{alpha2020}, plus all via nocite.
\nocite{*}
\bibliography{refs}
\end{document}
"#;
    let mut vfs3 = Vfs::new();
    let root3 = vfs3
        .mount_file("main.tex", Arc::<[u8]>::from(tex_abbrv.as_bytes()))
        .unwrap();
    vfs3.mount_file("refs.bib", Arc::<[u8]>::from(bib.as_bytes()))
        .unwrap();
    backend.open_root(root3, &vfs3).unwrap();
    let out3 = backend
        .converge_background(&vfs3, &CancelToken::new())
        .unwrap();
    let text3: String = out3.document.pages.iter().map(page_text).collect();
    assert!(
        text3.contains("D. E. Knuth"),
        "abbrv must abbreviate Donald Ervin Knuth -> D. E. Knuth: {text3}"
    );
    assert!(
        text3.contains("Extra Resource"),
        "\\nocite{{*}} must include uncited entries: {text3}"
    );
}

#[test]
fn t18_incremental_bib_hot_reload_invalidates_only_affected_pages() {
    let tex = r#"\documentclass{article}
\bibliographystyle{plain}
\begin{document}
Page zero cites Alpha \cite{alpha2020}.
\newpage
Page one is completely unrelated prose with no citations at all.
\newpage
Page two cites Beta \cite{beta2021}.
\newpage
\bibliography{refs}
\end{document}
"#;
    let bib_v1 = r#"
@article{alpha2020,
  author = {Alice Alpha},
  title = {Original Alpha Title},
  journal = {Alpha J.},
  year = 2020,
}

@article{beta2021,
  author = {Bob Beta},
  title = {Beta Title},
  journal = {Beta J.},
  year = 2021,
}
"#;

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex.as_bytes()))
        .unwrap();
    let bib_id = vfs
        .mount_file("refs.bib", Arc::<[u8]>::from(bib_v1.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let cancel = CancelToken::new();

    let cold = backend.converge_background(&vfs, &cancel).unwrap();
    assert_eq!(cold.document.pages.len(), 4);
    assert!(page_text(&cold.document.pages[3]).contains("Original Alpha Title"));

    // 1. Edit only the title in `refs.bib`: only the bibliography page (page 3) should rebuild!
    let needle = "Original Alpha Title";
    let start = bib_v1.find(needle).unwrap();
    let summary = vfs
        .apply_edit(bib_id, start..start + needle.len(), "Updated Alpha Title")
        .unwrap();
    backend.notify_edit(&summary, &vfs);

    let warm_title = backend.converge_background(&vfs, &cancel).unwrap();
    assert!(
        page_text(&warm_title.document.pages[3]).contains("Updated Alpha Title"),
        "expected updated title in bibliography"
    );
    assert_eq!(
        warm_title.updated_pages,
        vec![3],
        "title-only .bib edit should invalidate ONLY bibliography page 3, got {:?}",
        warm_title.updated_pages
    );
    assert!(warm_title.metrics.cache_hit_rate > 0.7);

    // 2. Edit the author in `refs.bib` from `Alice Alpha` -> `Zack Zeta` so [1] and [2] swap!
    // Pages 0, 2, and 3 must update, while unrelated Page 1 MUST NOT be invalidated!
    let bib_v2_bytes = vfs.read_bytes(bib_id).unwrap();
    let bib_v2 = std::str::from_utf8(&bib_v2_bytes).unwrap();
    let auth_needle = "Alice Alpha";
    let a_start = bib_v2.find(auth_needle).unwrap();
    let sum2 = vfs
        .apply_edit(bib_id, a_start..a_start + auth_needle.len(), "Zack Zeta")
        .unwrap();
    backend.notify_edit(&sum2, &vfs);

    let warm_author = backend.converge_background(&vfs, &cancel).unwrap();
    assert!(page_text(&warm_author.document.pages[0]).contains("[2]"));
    assert!(page_text(&warm_author.document.pages[2]).contains("[1]"));
    assert!(page_text(&warm_author.document.pages[3]).contains("Zack Zeta"));
    assert!(
        !warm_author.updated_pages.contains(&1),
        "unrelated page 1 must stay cached when .bib changes, got {:?}",
        warm_author.updated_pages
    );
    assert!(warm_author.updated_pages.contains(&0));
    assert!(warm_author.updated_pages.contains(&2));
    assert!(warm_author.updated_pages.contains(&3));

    // 3. Edit unrelated prose on Page 1 of `main.tex`: bibliography page 3 stays cached!
    let tex_needle = "completely unrelated prose";
    let t_start = tex.find(tex_needle).unwrap();
    let sum3 = vfs
        .apply_edit(
            root,
            t_start..t_start + tex_needle.len(),
            "edited unrelated prose",
        )
        .unwrap();
    backend.notify_edit(&sum3, &vfs);

    let warm_tex = backend.compile_viewport(&vfs, 3, &cancel).unwrap();
    assert_eq!(
        warm_tex.updated_pages,
        vec![1],
        "unrelated .tex edit should invalidate ONLY page 1, got {:?}",
        warm_tex.updated_pages
    );
}

#[test]
fn t18_fuzzy_citation_warning_and_empty_or_missing_bib_resilience() {
    // 1. Undefined key with fuzzy suggestion.
    let tex_undef = r#"\documentclass{article}
\begin{document}
See \cite{knuth1985} for details.
\bibliography{refs}
\end{document}
"#;
    let bib = r#"
@book{knuth1984,
  author = {Donald Knuth},
  title = {The TeXbook},
  publisher = {AW},
  year = 1984,
}
"#;
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(tex_undef.as_bytes()))
        .unwrap();
    vfs.mount_file("refs.bib", Arc::<[u8]>::from(bib.as_bytes()))
        .unwrap();

    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap();

    let text = page_text(&out.document.pages[0]);
    assert!(
        text.contains("[?]"),
        "expected [?] for undefined citation: {text}"
    );
    let warn = out
        .diagnostics
        .iter()
        .find(|d| {
            d.severity == Severity::Warning
                && d.code == DiagnosticCode::UndefinedReference
                && d.message.contains("knuth1985")
        })
        .expect("expected warning for undefined citation knuth1985");
    assert_eq!(
        warn.suggestion.as_deref(),
        Some("did you mean 'knuth1984'?")
    );

    // 2. Missing .bib file -> Diagnostic::Error + [?] without crashing.
    let tex_missing = r#"\documentclass{article}
\begin{document}
Missing \cite{foo}.
\bibliography{nonexistent_refs}
\end{document}
"#;
    let mut vfs_miss = Vfs::new();
    let root_miss = vfs_miss
        .mount_file("main.tex", Arc::<[u8]>::from(tex_missing.as_bytes()))
        .unwrap();
    backend.open_root(root_miss, &vfs_miss).unwrap();
    let out_miss = backend
        .converge_background(&vfs_miss, &CancelToken::new())
        .unwrap();
    assert!(page_text(&out_miss.document.pages[0]).contains("[?]"));
    assert!(
        out_miss
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error && d.code == DiagnosticCode::MissingFile),
        "expected MissingFile error: {:?}",
        out_miss.diagnostics
    );

    // 3. Empty .bib file -> Diagnostic::Error + [?] without crashing.
    let mut vfs_empty = Vfs::new();
    let root_empty = vfs_empty
        .mount_file("main.tex", Arc::<[u8]>::from(tex_undef.as_bytes()))
        .unwrap();
    let empty_bib_id = vfs_empty
        .mount_file("refs.bib", Arc::<[u8]>::from(b"".as_slice()))
        .unwrap();
    backend.open_root(root_empty, &vfs_empty).unwrap();
    let out_empty = backend
        .converge_background(&vfs_empty, &CancelToken::new())
        .unwrap();
    assert!(page_text(&out_empty.document.pages[0]).contains("[?]"));
    assert!(
        out_empty.diagnostics.iter().any(|d| {
            d.severity == Severity::Error && d.location.is_some_and(|l| l.file_id == empty_bib_id)
        }),
        "expected error diagnostic pointing to empty refs.bib: {:?}",
        out_empty.diagnostics
    );
}
