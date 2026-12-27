//! Clicking a drawn word, math symbol, or generated label selects exactly its LaTeX source, and
//! moving the cursor there highlights exactly what it draws.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hlx_engine::{EngineConfig, FileId, HotLatexEngine, Rect, SourceTarget};
use hlx_scene::{SceneItem, SceneKind};

struct Opened {
    engine: HotLatexEngine,
    file_id: FileId,
    source: String,
}

/// Drawn character with the page position of its middle.
struct Drawn {
    ch: char,
    page: u32,
    x: f64,
    y: f64,
}

fn open(preamble: &str, body: &str) -> Opened {
    let source = format!(
        "\\documentclass{{article}}\n{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n"
    );
    let mut engine = HotLatexEngine::new(EngineConfig {
        enable_background_worker: false,
        ..EngineConfig::default()
    })
    .unwrap();
    let file_id = engine
        .mount_file("main.tex", source.as_bytes().to_vec())
        .unwrap();
    engine.open_root("main.tex").unwrap();
    engine.drive_to_convergence().unwrap();
    Opened {
        engine,
        file_id,
        source,
    }
}

impl Opened {
    fn drawn(&self) -> Vec<Drawn> {
        fn visit(items: &[SceneItem], page: u32, out: &mut Vec<Drawn>) {
            for item in items {
                match &item.kind {
                    SceneKind::GlyphRun(run) => {
                        let mut x = run.origin.x;
                        for glyph in &run.glyphs {
                            let advance = f64::from(glyph.x_advance);
                            out.extend(glyph.unicode_cluster.chars().map(|ch| Drawn {
                                ch,
                                page,
                                x: x + advance * 0.5,
                                y: run.origin.y - 0.25 * f64::from(run.font_size_pt),
                            }));
                            x += advance;
                        }
                    }
                    SceneKind::Group(group) => visit(&group.children, page, out),
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        for page in &self.engine.current_document().unwrap().pages {
            visit(&page.items, page.page_index, &mut out);
        }
        out.retain(|d| !d.ch.is_whitespace());
        out
    }

    /// Clicks the first character of the `nth` place where `text` (without spaces) is drawn.
    fn click(&self, text: &str, nth: usize) -> SourceTarget {
        let drawn = self.drawn();
        let wanted: Vec<char> = text.chars().collect();
        let at = drawn
            .windows(wanted.len())
            .enumerate()
            .filter(|(_, w)| w.iter().map(|d| d.ch).eq(wanted.iter().copied()))
            .nth(nth)
            .map(|(at, _)| at)
            .unwrap_or_else(|| panic!("{text:?} #{nth} is not drawn"));
        let Drawn { page, x, y, .. } = drawn[at];
        self.engine
            .backward_sync_target(page, x, y, 24.0)
            .expect("a click on a glyph has a source")
    }

    /// Asserts that the click selects the first `selected` found after `context` in the source.
    #[track_caller]
    fn assert_selects(&self, text: &str, nth: usize, context: &str, selected: &str) {
        let target = self.click(text, nth);
        let range = target.hit.location.byte_offset..target.end.byte_offset;
        let after = self.source.find(context).expect("context in source");
        let start = after
            + self.source[after..]
                .find(selected)
                .expect("selection in source");
        assert_eq!(
            range,
            start..start + selected.len(),
            "clicking {text:?} #{nth} selected {:?}",
            &self.source[range.clone()]
        );
    }

    /// Asserts that a cursor `offset` bytes into the first `at` after `context` highlights exactly
    /// the text `drawn`, and returns the highlighted areas.
    #[track_caller]
    fn assert_highlights(&self, context: &str, at: &str, offset: usize, drawn: &str) -> Vec<Rect> {
        let after = self.source.find(context).expect("context in source");
        let start = after + self.source[after..].find(at).expect("position in source");
        let before = &self.source[..start + offset];
        let line = before.matches('\n').count() as u32;
        let col = (before.len() - before.rfind('\n').map_or(0, |i| i + 1)) as u32;
        let areas = self.engine.forward_sync_target(self.file_id, line, col);
        let highlighted: String = self
            .drawn()
            .iter()
            .filter(|d| {
                areas.iter().any(|a| {
                    a.page_index == d.page
                        && (a.rect.min_x()..a.rect.max_x()).contains(&d.x)
                        && (a.rect.min_y()..a.rect.max_y()).contains(&d.y)
                })
            })
            .map(|d| d.ch)
            .collect();
        assert_eq!(highlighted, drawn, "cursor {offset} into {at:?}");
        areas.iter().map(|a| a.rect).collect()
    }

    #[track_caller]
    fn assert_only_line(&self, text: &str, nth: usize) {
        let target = self.click(text, nth);
        assert_eq!(target.hit.location, target.end, "{target:?}");
    }
}

#[test]
fn text_click_selects_the_clicked_occurrence_of_a_word() {
    let doc = open(
        "",
        "The cat sat on the mat, and the \\textbf{cat} didn't move.\n\
         Another line has a cat % not this cat\nand 50\\% of ``quoted'' na\u{ef}ve words.",
    );
    doc.assert_selects("cat", 0, "The cat", "cat");
    doc.assert_selects("cat", 1, "\\textbf", "cat");
    doc.assert_selects("cat", 2, "has a", "cat");
    doc.assert_selects("didn\u{2019}t", 0, "The", "didn't");
    doc.assert_selects("\u{2019}tmove", 0, "The", "didn't");
    doc.assert_selects("%", 0, "50", "\\%");
    doc.assert_selects("quoted", 0, "and 50", "quoted");
    doc.assert_selects("words", 0, "and 50", "words");

    let target = doc.click("na", 0);
    let text = &doc.source[target.hit.location.byte_offset..target.end.byte_offset];
    assert_eq!(text, "na\u{ef}ve");
    assert_eq!(target.end.col_utf16 - target.hit.location.col_utf16, 5);
}

#[test]
fn highlight_covers_the_word_only() {
    let doc = open("", "Short words and extraordinary words.");
    let line = doc.engine.backward_sync(0, 0.0, 0.0, 1e4).unwrap().pdf_rect;
    let word = doc.click("extra", 0).hit.pdf_rect;
    let other = doc.click("and", 0).hit.pdf_rect;
    assert!(word.width < line.width * 0.6 && word.width > other.width * 2.0);
    assert!(other.max_x() <= word.min_x());
}

#[test]
fn math_click_selects_one_symbol_number_or_command() {
    let doc = open(
        "",
        "Inline $x^2_i + \\alpha_{12} = \\frac{a+b}{c-a}$ here.\n\
         \\begin{equation}\nE = mc^2 + \\sum_{k=1}^{n} \\sin(\\theta) + 3.14 \\text{ if valid}\n\\end{equation}\n\
         \\begin{align}\nu &= v + w \\\\\nw &= u - 7\n\\end{align}",
    );
    doc.assert_selects("x", 0, "$x", "x");
    doc.assert_selects("2", 0, "$x", "2");
    doc.assert_selects("i+", 0, "$x", "i");
    doc.assert_selects("α", 0, "$x", "\\alpha");
    doc.assert_selects("12", 0, "$x", "12");
    doc.assert_selects("a+", 0, "a+b", "a");
    doc.assert_selects("c", 0, "}{", "c");
    doc.assert_selects("c", 1, "E = m", "c");
    doc.assert_selects("∑", 0, "E =", "\\sum");
    doc.assert_selects("sin", 0, "E =", "\\sin");
    doc.assert_selects("θ", 0, "E =", "\\theta");
    doc.assert_selects("3.14", 0, "E =", "3.14");
    doc.assert_selects("valid", 0, "E =", "valid");
    doc.assert_selects("w", 0, "u &=", "w");
    doc.assert_selects("w", 1, "\\\\\n", "w");
    doc.assert_selects("7", 0, "u -", "7");
}

#[test]
fn generated_text_selects_the_command_that_draws_it() {
    let doc = open(
        "\\newcommand{\\R}{\\mathbb{R}}\n\\newcommand{\\eg}{for example}\n\
         \\title{A Title}\n\\author{Jane Doe}",
        "\\maketitle\n\\section{First Part}\\label{sec:a}\nBefore \\eg after, see \\ref{sec:a}; \
         $f \\in \\R$ and more\\footnote{Small print.} text.\n\
         \\begin{itemize}\n\\item apples\n\\item pears\n\\end{itemize}",
    );
    doc.assert_selects("Title", 0, "\\title", "Title");
    doc.assert_selects("Doe", 0, "\\author", "Doe");
    doc.assert_selects("1First", 0, "\\maketitle", "\\section");
    doc.assert_selects("Part", 0, "\\section", "Part");
    doc.assert_selects("forexample", 0, "Before", "\\eg");
    doc.assert_selects("example", 0, "Before", "\\eg");
    doc.assert_selects("after", 0, "Before", "after");
    doc.assert_selects("1;", 0, "see", "\\ref{sec:a}");
    doc.assert_selects("ℝand", 0, "\\in", "\\R");
    doc.assert_selects("print", 0, "\\footnote", "print");
    doc.assert_selects("\u{2022}pears", 0, "apples", "\\item");
}

#[test]
fn untraceable_glyphs_keep_their_line() {
    let doc = open("", "\\begin{equation}\na = b + c\n\\end{equation}");
    doc.assert_only_line("(1)", 0);
}

#[test]
fn selection_follows_edits() {
    let mut doc = open("", "One two three.\n\nFour five six.");
    let at = doc.source.find("two").unwrap();
    doc.engine
        .apply_edit(doc.file_id, at..at + 3, "\u{e9}t\u{e9} zwei")
        .unwrap();
    doc.source.replace_range(at..at + 3, "\u{e9}t\u{e9} zwei");
    doc.engine.compile_viewport_now().unwrap();
    doc.assert_selects("zwei", 0, "One", "zwei");
    doc.assert_selects("three", 0, "One", "three");
    doc.assert_selects("five", 0, "Four", "five");
}

#[test]
fn long_single_line_paragraph_resolves_every_repeated_word() {
    let mut body = String::new();
    for i in 0..600 {
        body.push_str(&format!("word number{i} is \\emph{{here}} "));
    }
    let doc = open("", &body);
    doc.assert_selects("number7is", 0, "number7 ", "number7");
    doc.assert_selects("word", 599, "number598 ", "word");
    doc.assert_selects("here", 300, "number300 ", "here");
}

#[test]
fn cursor_highlights_the_word_it_touches() {
    let mut doc = open(
        "\\newcommand{\\eg}{for example}\n\\title{A Title}",
        "\\maketitle\nThe cat sat, and the \\textbf{cat} slept \\eg here.\nNext line has a cat.\n\n\\section{Part}\\label{sec:a} See \\ref{sec:a}.",
    );
    let first = doc.assert_highlights("The", "cat", 0, "cat");
    assert_eq!(first, doc.assert_highlights("The", "cat", 3, "cat"));
    let bold = doc.assert_highlights("\\textbf", "cat", 1, "cat");
    let last = doc.assert_highlights("has a", "cat", 3, "cat");
    assert!(first != bold && bold != last && first != last);
    doc.assert_highlights("The", "sat", 3, "sat");
    doc.assert_highlights("slept", "\\eg", 2, "forexample");
    doc.assert_highlights("\\title", "Title", 2, "Title");
    doc.assert_highlights("See", "\\ref", 6, "1");

    let at = doc.source.find("slept").unwrap();
    doc.engine
        .apply_edit(doc.file_id, at..at, "never ")
        .unwrap();
    doc.source.insert_str(at, "never ");
    doc.engine.compile_viewport_now().unwrap();
    doc.assert_highlights("never", "never", 5, "never");
    doc.assert_highlights("never", "slept", 0, "slept");
}

#[test]
fn cursor_in_math_highlights_one_symbol() {
    let doc = open(
        "",
        "\\begin{equation}\nE = m + \\alpha + 3.14 + \\sin(k)\n\\end{equation}",
    );
    doc.assert_highlights("E =", "E", 0, "E");
    doc.assert_highlights("E =", "m", 1, "m");
    doc.assert_highlights("E =", "\\alpha", 3, "α");
    doc.assert_highlights("E =", "3.14", 2, "3.14");
    doc.assert_highlights("E =", "\\sin", 1, "sin");
}

#[test]
fn cursor_on_markup_highlights_its_line() {
    let doc = open("", "Some \\textbf{bold} words.");
    let source_line = doc.source[..doc.source.find("Some").unwrap()]
        .matches('\n')
        .count() as u32;
    let col = "Some \\tex".len() as u32;
    let areas = doc
        .engine
        .forward_sync_target(doc.file_id, source_line, col);
    assert!(!areas.is_empty());
    assert_eq!(
        areas,
        doc.engine.forward_sync(doc.file_id, source_line, col)
    );
}

#[test]
fn clicks_in_theorems_nested_lists_and_accented_text_select_their_word() {
    let doc = open(
        "\\newtheorem{theorem}{Theorem}\n\\newcommand{\\norm}[1]{\\lVert #1 \\rVert}",
        "\\begin{theorem}[Euler] Every graph has colours.\\end{theorem}\n\n\
         \\begin{enumerate}\n\\item outer\n\\begin{itemize}\n\\item nested pear\n\\end{itemize}\n\
         \\end{enumerate}\n\nA caf\\'e near $\\norm{v}$ closes --- early.",
    );
    doc.assert_selects("graph", 0, "Every", "graph");
    doc.assert_selects("nested", 0, "\\begin{itemize}", "nested");
    doc.assert_selects("pear", 0, "nested", "pear");
    doc.assert_selects("near", 0, "A caf", "near");
    doc.assert_selects("closes", 0, "$", "closes");
    doc.assert_selects("early", 0, "---", "early");
    let cafe = doc.click("caf", 0);
    let text = &doc.source[cafe.hit.location.byte_offset..cafe.end.byte_offset];
    assert!(text.starts_with("caf"), "{text}");
}
