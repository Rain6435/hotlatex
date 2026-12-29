//! Finds out which TeX format a document is written for.

/// Macros of TeX for one engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TexFormat {
    /// XeTeX with 8-bit fonts, for bundles without pdfTeX. It only looks like pdfLaTeX.
    PdfLatex,
    XeLatex,
    /// pdfLaTeX with its own engine.
    PdfTex,
    /// Plain TeX with pdfTeX, on which AMS-TeX and others build.
    Plain,
}

impl TexFormat {
    pub(crate) const ALL: [Self; 4] = [Self::PdfLatex, Self::XeLatex, Self::PdfTex, Self::Plain];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::PdfLatex => "pdflatex",
            Self::XeLatex => "xelatex",
            Self::PdfTex => "pdftex-pdflatex",
            Self::Plain => "pdftex-plain",
        }
    }

    /// Path of the format in the TeX tree.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::PdfLatex => "/web2c/pdflatex.fmt",
            Self::XeLatex => "/web2c/xelatex.fmt",
            Self::PdfTex => "/web2c/pdftex-pdflatex.fmt",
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
        if needs_xelatex(preamble) {
            Self::XeLatex
        } else {
            Self::PdfLatex
        }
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

/// Whether LaTeX source is written for XeLaTeX or LuaLaTeX. All else is taken for pdfLaTeX.
fn needs_xelatex(preamble: &str) -> bool {
    if preamble.lines().any(is_magic_comment) {
        return true;
    }
    let code: Vec<&str> = preamble.lines().map(without_comment).collect();
    let code = code.join("\n");
    let loads = |command: &str| {
        arguments(&code, command).any(|list| {
            list.split(',')
                .any(|item| XELATEX_PACKAGES.contains(&item.trim()))
        })
    };
    loads("\\usepackage")
        || loads("\\RequirePackage")
        || code.contains("\\setmainfont")
        || arguments(&code, "\\documentclass").any(|class| class.trim().starts_with("ctex"))
}

/// Recognizes `% !TeX program = xelatex`, as editors do.
fn is_magic_comment(line: &str) -> bool {
    let program = || {
        let line = line.strip_prefix('%')?.trim_start().strip_prefix('!')?;
        let line = line.trim_start().to_ascii_lowercase();
        let line = line.strip_prefix("tex")?.trim_start().to_owned();
        let line = line.strip_prefix("ts-").unwrap_or(&line);
        let line = line.strip_prefix("program")?.trim_start();
        Some(line.strip_prefix('=')?.trim_start().to_owned())
    };
    program().is_some_and(|name| {
        ["xelatex", "xetex", "lualatex", "luatex"]
            .iter()
            .any(|known| name.starts_with(known))
    })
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
    const COMMAND: &[u8] = b"\\pdfoutput";
    let head = &source[..source.len().min(PDF_OUTPUT_RANGE)];
    let start = head
        .windows(COMMAND.len())
        .position(|part| part == COMMAND)?;
    let skip_space = |mut at: usize| {
        while head.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    let mut end = skip_space(start + COMMAND.len());
    if head.get(end) == Some(&b'=') {
        end = skip_space(end + 1);
    }
    if !matches!(head.get(end), Some(b'0' | b'1')) {
        return None;
    }
    let mut changed = source.to_vec();
    changed[start..=end].fill(b' ');
    Some(changed)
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
            "%!TEX TS-program = LuaLaTeX\n",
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
    }
}
