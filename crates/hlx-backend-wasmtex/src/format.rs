//! Finds out which TeX format a document is written for.

use std::ops::RangeInclusive;

/// Macros of TeX for one engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TexFormat {
    /// XeTeX with 8-bit fonts, for bundles without pdfTeX. It only looks like pdfLaTeX.
    PdfLatex,
    XeLatex,
    /// pdfLaTeX with its own engine.
    PdfTex,
    /// LaTeX with pdfTeX, for documents that go through dvips.
    Latex,
    /// LuaLaTeX with LuaHBTeX.
    LuaLatex,
    /// Plain TeX with pdfTeX, on which AMS-TeX and others build.
    Plain,
}

impl TexFormat {
    pub(crate) const ALL: [Self; 6] = [
        Self::PdfLatex,
        Self::XeLatex,
        Self::PdfTex,
        Self::Latex,
        Self::LuaLatex,
        Self::Plain,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::PdfLatex => "pdflatex",
            Self::XeLatex => "xelatex",
            Self::PdfTex => "pdftex-pdflatex",
            Self::Latex => "pdftex-latex",
            Self::LuaLatex => "luahbtex-lualatex",
            Self::Plain => "pdftex-plain",
        }
    }

    /// Path of the format in the TeX tree.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::PdfLatex => "/web2c/pdflatex.fmt",
            Self::XeLatex => "/web2c/xelatex.fmt",
            Self::PdfTex => "/web2c/pdftex-pdflatex.fmt",
            Self::Latex => "/web2c/pdftex-latex.fmt",
            Self::LuaLatex => "/web2c/luahbtex-lualatex.fmt",
            Self::Plain => "/web2c/pdftex-plain.fmt",
        }
    }

    /// The format that `source` asks for.
    pub(crate) fn of(source: &[u8]) -> Self {
        let source = String::from_utf8_lossy(source);
        if is_plain(&source) {
            return Self::Plain;
        }
        let preamble = source
            .split_once("\\begin{document}")
            .map_or(&*source, |(preamble, _)| preamble);
        engine_of(preamble)
    }
}

/// Written to the log by the pdfLaTeX format when a package loads OpenType fonts.
const NEEDS_XELATEX: &str = "hlx: this document needs xelatex";

/// Written to the log by `fontspec`, which other packages for OpenType fonts load, with pdfTeX.
const FONTSPEC_ERROR: &str = "The fontspec package requires either XeTeX or";

/// Whether the log of another format says that the document needs XeLaTeX.
pub(crate) fn asks_for_xelatex(log: &str) -> bool {
    log.contains(NEEDS_XELATEX) || log.contains(FONTSPEC_ERROR)
}

/// Returns the log from each error on. Errors begin with `! `, or with the file and the line.
fn error_messages(log: &str) -> impl Iterator<Item = &str> {
    let starts = std::iter::once(0).chain(log.match_indices('\n').map(|(at, _)| at + 1));
    starts.filter_map(|start| {
        let rest = &log[start..];
        if let Some(message) = rest.strip_prefix("! ") {
            return Some(message);
        }
        let line = rest.lines().next()?;
        let (before, _) = line.split_once(": ")?;
        let (file, number) = before.rsplit_once(':')?;
        let is_place = !file.is_empty() && number.parse::<u32>().is_ok();
        is_place.then(|| &rest[before.len() + 2..])
    })
}

/// Whether the log of another format says that the document needs LuaLaTeX, and that XeLaTeX would
/// not do.
pub(crate) fn asks_for_lualatex(log: &str) -> bool {
    error_messages(log).any(|error| {
        if let Some(context) = error.strip_prefix("Undefined control sequence.\n") {
            let line = context.lines().next().unwrap_or_default().trim_end();
            return ["\\directlua", "\\latelua", "\\luafunction"]
                .iter()
                .any(|command| line.ends_with(command));
        }
        // What follows the first sentence are hints.
        let end = [".\n", ". ", "\n\n"]
            .iter()
            .filter_map(|end| error.find(end));
        let message = &error[..end.min().unwrap_or(error.len())];
        let words: Vec<&str> = message.split_whitespace().collect();
        let message = words.join(" ").to_ascii_lowercase();
        let names = |names: &[&str]| names.iter().any(|name| message.contains(name));
        names(&["luatex", "lualatex", "luahbtex"])
            && !names(&["xetex", "xelatex", "xe/lua"])
            // `hyperref` says so about options for dvips.
            && !names(&["pdftex or luatex is running"])
    })
}

/// Packages that say little or nothing about why they do not work with another engine.
const LUALATEX_PACKAGES: [&str; 13] = [
    "chickenize",
    "emoji",
    "lua-ul",
    "luacode",
    "luacolor",
    "lualatex-math",
    "luamplib",
    "luaotfload",
    "luatexbase",
    "luatexja",
    "luatexja-fontspec",
    "luatexja-preset",
    "luatextra",
];

/// Starts of the names of classes that only work with LuaLaTeX.
const LUALATEX_CLASSES: [&str; 4] = ["ltjs", "ltjt", "letgut", "novel"];

const XELATEX_PACKAGES: [&str; 6] = [
    "fontspec",
    "unicode-math",
    "polyglossia",
    "xeCJK",
    "mathspec",
    "xltxtra",
];

/// Returns the text of all files that `source` contains in `filecontents` environments, with the
/// names of those files, or `None` if there are none.
pub(crate) fn contained_files(source: &[u8]) -> Option<String> {
    let source = String::from_utf8_lossy(source);
    let mut files = String::new();
    let mut rest = &*source;
    while let Some((before, after)) = rest.split_once("\\begin{filecontents") {
        let line = before.rsplit('\n').next().unwrap_or(before);
        if without_comment(line).len() < line.len() {
            rest = after;
            continue;
        }
        let (file, after) = after
            .split_once("\\end{filecontents")
            .unwrap_or((after, ""));
        files.push_str(file);
        rest = after;
    }
    (!files.is_empty()).then_some(files)
}

/// Whether the source is written for plain TeX or AMS-TeX. A file that shows neither is taken for
/// LaTeX, such as one that only has `\input`.
fn is_plain(source: &str) -> bool {
    let mut found = false;
    for line in source.lines().map(without_comment) {
        let mut before = "";
        for (command, rest) in commands(line) {
            // Documents define commands of their own with names that LaTeX has too, and vice versa.
            let is_defined = matches!(before, "def" | "gdef" | "edef" | "xdef" | "let");
            before = command;
            if is_defined {
                continue;
            }
            let argument = rest.trim_start();
            match command {
                "input" if argument.starts_with("amstex") => return true,
                // AMS-TeX uses the same command as LaTeX 2.09.
                "documentstyle" => return argument.starts_with("{amsppt}"),
                "documentclass" | "usepackage" | "RequirePackage" => return false,
                "begin" | "end" if argument.starts_with("{document}") => return false,
                "end" => found |= argument.is_empty(),
                "bye" | "magnification" | "headline" | "footline" | "beginsection" => found = true,
                _ => {}
            }
        }
    }
    found
}

/// Returns the names of the commands in `line`, each with what follows it.
fn commands(line: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = line;
    std::iter::from_fn(move || {
        let (_, after) = rest.split_once('\\')?;
        let end = after.find(|next: char| !next.is_ascii_alphabetic());
        // A command such as `\,` has one character.
        let end = match end.unwrap_or(after.len()) {
            0 => after.chars().next().map_or(0, char::len_utf8),
            end => end,
        };
        let (command, next) = after.split_at(end);
        rest = next;
        Some((command, next))
    })
}

/// Packages whose pictures are PostScript, which pdfTeX leaves out.
const DVIPS_FILES: [&str; 12] = [
    "auto-pst-pdf.sty",
    "axodraw.sty",
    "axodraw4j.sty",
    "eepic.sty",
    "feynarts.sty",
    "powerdot.cls",
    "prosper.cls",
    "psfrag.sty",
    "pst-pdf.sty",
    "pstcol.sty",
    "pstricks.sty",
    "pstricks.tex",
];

/// Whether the log of pdfLaTeX says that the document needs dvips: it loaded a package that draws
/// with PostScript, or told LaTeX that another program follows it.
pub(crate) fn asks_for_dvips(log: &str) -> bool {
    const WRONG_DRIVER: [&str; 2] = [
        "hyperref Error: Wrong DVI mode driver option",
        "LaTeX Error: Backend request inconsistent with engine",
    ];
    // TeX breaks its lines anywhere.
    let log: String = log.split('\n').collect();
    WRONG_DRIVER.iter().any(|message| log.contains(message)) || loads_dvips_file(&log)
}

fn loads_dvips_file(log: &str) -> bool {
    DVIPS_FILES.iter().any(|file| {
        log.match_indices(file).any(|(at, _)| {
            let path = &log[..at];
            path.ends_with('/') && path.rfind('(') > path.rfind(char::is_whitespace)
        })
    })
}

/// Whether the log of pdfLaTeX says that the document needs another engine only for the links of
/// hyperref's `hypertex` driver, which dvips leaves out.
pub(crate) fn asks_for_hypertex(log: &str) -> bool {
    let log: String = log.split('\n').collect();
    log.contains("Wrong DVI mode driver option `hypertex'") && !loads_dvips_file(&log)
}

/// Whether the log of LaTeX for dvips says that it found figures which only pdfLaTeX takes.
pub(crate) fn has_figures_for_pdf(log: &str) -> bool {
    log.contains("LaTeX Error: Cannot determine size of graphic")
        || log.contains("LaTeX Error: Unknown graphics extension")
}

/// Whether the log says that the document chose the other kind of output than its format has.
pub(crate) fn has_other_output(log: &str, format: TexFormat) -> bool {
    let log: String = log.split('\n').collect();
    let Some((_, output)) = log.rsplit_once("Output written on ") else {
        return false;
    };
    let name = output.split(" (").next().unwrap_or_default();
    match format {
        TexFormat::PdfTex => name.ends_with(".dvi"),
        TexFormat::Latex => name.ends_with(".pdf"),
        _ => false,
    }
}

/// The format for LaTeX source. What shows no other engine is taken for pdfLaTeX.
fn engine_of(preamble: &str) -> TexFormat {
    if let Some(format) = preamble.lines().find_map(magic_comment) {
        return format;
    }
    let code: Vec<&str> = preamble.lines().map(without_comment).collect();
    let code = code.join("\n");
    let loads = |packages: &[&str]| {
        ["\\usepackage", "\\RequirePackage"]
            .iter()
            .flat_map(|command| arguments(&code, command))
            .flat_map(|list| list.split(','))
            .any(|item| packages.contains(&item.trim()))
    };
    let has_class = |starts: &[&str]| {
        arguments(&code, "\\documentclass")
            .any(|class| starts.iter().any(|start| class.trim().starts_with(start)))
    };
    // Documents for several engines ask which one it is before they load such packages.
    let is_for_several = ["\\ifluatex", "\\ifLuaTeX", "\\ifluahbtex", "\\ifLuaHBTeX"]
        .iter()
        .any(|test| code.contains(test));
    if !is_for_several && (loads(&LUALATEX_PACKAGES) || code.contains("\\directlua"))
        || has_class(&LUALATEX_CLASSES)
    {
        TexFormat::LuaLatex
    } else if loads(&XELATEX_PACKAGES) || code.contains("\\setmainfont") || has_class(&["ctex"]) {
        TexFormat::XeLatex
    } else if pdf_outputs(code.as_bytes())
        .next()
        .is_some_and(|(_, output)| output == b'0')
    {
        TexFormat::Latex
    } else {
        TexFormat::PdfLatex
    }
}

/// Reads `% !TeX program = xelatex`, as editors do.
fn magic_comment(line: &str) -> Option<TexFormat> {
    let program = || {
        let line = line.strip_prefix('%')?.trim_start().strip_prefix('!')?;
        let line = line.trim_start().to_ascii_lowercase();
        let line = line.strip_prefix("tex")?.trim_start().to_owned();
        let line = line.strip_prefix("ts-").unwrap_or(&line);
        let line = line.strip_prefix("program")?.trim_start();
        Some(line.strip_prefix('=')?.trim_start().to_owned())
    };
    let name = program()?;
    let is = |known: &[&str]| known.iter().any(|known| name.starts_with(known));
    if is(&["xelatex", "xetex"]) {
        Some(TexFormat::XeLatex)
    } else if is(&["lualatex", "luatex", "luahbtex"]) {
        Some(TexFormat::LuaLatex)
    } else {
        // Names such as `latexmk` say nothing.
        let word = name
            .split(|next: char| !next.is_ascii_alphanumeric())
            .next();
        matches!(word, Some("latex" | "dvips")).then_some(TexFormat::Latex)
    }
}

fn without_comment(line: &str) -> &str {
    let mut escaped = false;
    for (index, byte) in line.bytes().enumerate() {
        match byte {
            b'%' if !escaped => return &line[..index],
            b'\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    line
}

/// Returns the first mandatory argument of each `command` in `code`.
fn arguments<'a>(code: &'a str, command: &'a str) -> impl Iterator<Item = &'a str> {
    code.split(command).skip(1).filter_map(|rest| {
        let mut rest = rest.trim_start();
        if let Some(options) = rest.strip_prefix('[') {
            rest = options.split_once(']')?.1.trim_start();
        }
        Some(rest.strip_prefix('{')?.split_once('}')?.0)
    })
}

/// Bytes in which `\pdfoutput` is looked for; arXiv wants it in the first lines.
const PDF_OUTPUT_RANGE: usize = 4096;

/// Blanks out `\pdfoutput=1`, which arXiv asks for. XeTeX has no such command, and packages would
/// take one for a sign of pdfTeX.
pub(crate) fn without_pdf_output(source: &[u8]) -> Option<Vec<u8>> {
    let mut places = pdf_outputs(source).peekable();
    places.peek()?;
    let mut changed = source.to_vec();
    for (range, _) in places {
        changed[range].fill(b' ');
    }
    Some(changed)
}

/// Finds the places where the head of `source` sets `\pdfoutput`, and the digits.
fn pdf_outputs(source: &[u8]) -> impl Iterator<Item = (RangeInclusive<usize>, u8)> {
    const COMMAND: &[u8] = b"\\pdfoutput";
    let head = &source[..source.len().min(PDF_OUTPUT_RANGE)];
    let skip_space = move |mut at: usize| {
        while head.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    (0..head.len()).filter_map(move |start| {
        let before = head[..start].trim_ascii_end();
        if !head[start..].starts_with(COMMAND) || before.ends_with(b"\\ifnum") {
            return None;
        }
        let mut end = skip_space(start + COMMAND.len());
        if head.get(end) == Some(&b'=') {
            end = skip_space(end + 1);
        }
        let digit = *head.get(end)?;
        matches!(digit, b'0' | b'1').then_some((start..=end, digit))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contained_files_are_found() {
        let source = b"a\\begin{filecontents*}{x.bib}\nX\n\\end{filecontents*}b";
        assert_eq!(contained_files(source).as_deref(), Some("*}{x.bib}\nX\n"));
        assert_eq!(contained_files(b"% \\begin{filecontents}{a}X"), None);
        assert_eq!(contained_files(b"\\documentclass{article}"), None);
    }

    #[test]
    fn documents_with_opentype_fonts_get_xelatex() {
        for source in [
            "% !TeX program = xelatex\n\\documentclass{article}",
            "\\usepackage{amsmath, fontspec}",
            "\\RequirePackage[math-style=ISO]{unicode-math}\n",
            "\\documentclass[a4paper]{ctexart}",
        ] {
            assert_eq!(
                TexFormat::of(source.as_bytes()),
                TexFormat::XeLatex,
                "{source}"
            );
        }
    }

    #[test]
    fn documents_with_lua_get_lualatex() {
        for source in [
            "%!TEX TS-program = LuaLaTeX\n\\usepackage{fontspec}",
            "\\usepackage{fontspec}\\usepackage{amsmath, luacode}",
            "\\documentclass{ltjsarticle}",
            "\\newcommand\\x{\\directlua{tex.print(1)}}",
        ] {
            let format = TexFormat::of(source.as_bytes());
            assert_eq!(format, TexFormat::LuaLatex, "{source}");
        }
        for (source, expected) in [
            (
                "% !TeX program = xelatex\n\\usepackage{luacode}",
                TexFormat::XeLatex,
            ),
            (
                "\\usepackage{iftex}\\ifLuaTeX\\directlua{x()}\\fi",
                TexFormat::PdfLatex,
            ),
            (
                "\\ifluatex\\usepackage{luatexja}\\else\\usepackage{xeCJK}\\fi",
                TexFormat::XeLatex,
            ),
        ] {
            assert_eq!(TexFormat::of(source.as_bytes()), expected, "{source}");
        }
    }

    #[test]
    fn errors_that_ask_for_lualatex_are_recognized() {
        for log in [
            "x\n! Package luacode Error: LuaTeX is required for this package. Aborting.\n\nSee",
            "\n! Package luaquotes Error: This package only works\n(luaquotes)   with LuaTeX.\n",
            "\n! Package a Error: It requires LuaLaTeX.\n\nInstead of XeLaTeX.",
            "\n! Undefined control sequence.\nl.4 \\directlua\n              {x}",
            "x\n./a b.tex:4: Undefined control sequence.\nl.4 \\directlua\n    {x}",
            "x\n./a.tex:12: Package a Error: It requires LuaLaTeX.\n\nSee",
        ] {
            assert!(asks_for_lualatex(log), "{log}");
        }
        for log in [
            "LuaTeX is required",
            "\n! The fontspec package requires either XeTeX or\n(fontspec) LuaTeX.\n",
            "\n! Undefined control sequence.\nl.4 \\foo\n  \\directlua",
            "\n! Package hyperref Error: Wrong DVI mode driver option `ps2pdf',\n\
             (hyperref)                because pdfTeX or LuaTeX is running in PDF mode.\n",
            "\n! Missing $ inserted.\nl.4 LuaTeX",
            "\n./a.tex:4: Missing $ inserted.\nl.4 LuaTeX",
            "\nPackage: a 1.0 (x:3): LuaTeX",
        ] {
            assert!(!asks_for_lualatex(log), "{log}");
        }
    }

    #[test]
    fn other_documents_get_pdflatex() {
        for source in [
            "\\documentclass{article}\n",
            "% \\usepackage{fontspec}\n",
            "% !TeX program = pdflatex\n",
            "\\begin{document}\\verb|\\usepackage{fontspec}|",
            "\\usepackage{fontspec",
        ] {
            assert_eq!(
                TexFormat::of(source.as_bytes()),
                TexFormat::PdfLatex,
                "{source}"
            );
        }
    }

    #[test]
    fn documents_for_dvips_are_recognized() {
        for source in [
            "% !TeX program = latex\n\\documentclass{article}",
            "\\pdfoutput=0\n\\documentclass{article}",
        ] {
            let format = TexFormat::of(source.as_bytes());
            assert_eq!(format, TexFormat::Latex, "{source}");
        }
        let source = "\\ifx\\pdfoutput\\undefined\\else\\pdfoutput=0\\fi";
        assert_eq!(TexFormat::of(source.as_bytes()), TexFormat::Latex);
        for source in [
            "% !TeX program = latexmk\n",
            "%\\pdfoutput=0\n",
            "\\pdfoutput=1\n",
        ] {
            let format = TexFormat::of(source.as_bytes());
            assert_eq!(format, TexFormat::PdfLatex, "{source}");
        }
        for log in [
            "(/texmf/tex/generic/pstricks/pstricks.tex",
            "(/texmf/tex/latex/psfr\nag/psfrag.sty\n",
            "\n! Package hyperref Error: Wrong DVI mode driver option `dvips',",
        ] {
            assert!(asks_for_dvips(log), "{log}");
        }
        let hypertex = "Package hyperref Error: Wrong DVI mode driver option `hypertex',";
        assert!(asks_for_hypertex(hypertex));
        assert!(!asks_for_hypertex(&format!("{hypertex}(/a/pstricks.tex")));
        for log in ["File: a/pstricks.tex", "(/x/my-psfrag.sty", "psfrag.sty"] {
            assert!(!asks_for_dvips(log), "{log}");
        }
        assert!(has_figures_for_pdf(
            "! LaTeX Error: Cannot determine size of graphic in a.png"
        ));
        assert!(!has_figures_for_pdf(""));
        let log = "Output written on a.d\nvi (1 page, 300 bytes).\n";
        assert!(has_other_output(log, TexFormat::PdfTex));
        assert!(!has_other_output(log, TexFormat::Latex));
    }

    #[test]
    fn plain_tex_is_recognized() {
        for source in [
            "\\input amstex\n\\documentstyle{amsppt}\n\\begin{x}",
            "Hello\n\\bye\n",
            "\\magnification=\\magstep1\nText\n\\end",
            "\\def\\section#1{{\\bf #1}}\n\\section{A}\n\\bye",
            "\\def\\begin#1{}\\begin{abstract}\n\\end % done",
        ] {
            let format = TexFormat::of(source.as_bytes());
            assert_eq!(format, TexFormat::Plain, "{source}");
        }
        for source in [
            "Hello",
            "% \\bye\nHello",
            "\\input preamble\n\\begin{document}\\bye\\end{document}",
            "\\hsize=3in\\documentstyle[12pt]{article}",
            "\\endinput",
            "\\input{preamble}\n\\input{body}\n\\end{document}",
            "\\input{preamble}\n\\hsize=4in\n\\begin {document}\n\\end {document}",
            "\\input{a}\\\\end\\let\\bye\\relax",
        ] {
            let format = TexFormat::of(source.as_bytes());
            assert_eq!(format, TexFormat::PdfLatex, "{source}");
        }
    }

    #[test]
    fn pdf_output_is_blanked_out_without_moving_the_rest() {
        let changed = without_pdf_output(b"% x\n\\pdfoutput = 1 % arXiv\n").unwrap();
        assert_eq!(changed, b"% x\n               % arXiv\n");
        assert_eq!(without_pdf_output(b"\\pdfoutput"), None);
        assert_eq!(without_pdf_output(b"\\ifnum\\pdfoutput>0"), None);
        assert_eq!(without_pdf_output(b"\\ifnum\\pdfoutput=0 a\\fi"), None);
        let changed = without_pdf_output(b"\\ifnum \\pdfoutput=0\\pdfoutput1").unwrap();
        assert_eq!(changed, b"\\ifnum \\pdfoutput=0           ");
    }
}
