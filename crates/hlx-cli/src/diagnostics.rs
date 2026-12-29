use std::fmt::Write as _;

use hlx_backend::{Diagnostic, Severity};
use hlx_pdf_inc::{ComplianceIssue, ComplianceIssueKind};
use hlx_vfs::FileId;

use crate::project::ProjectWorkspace;

pub(crate) const NAME_THE_ENCODING: &str =
    "save the file as UTF-8, or name its encoding, such as \\usepackage[latin1]{inputenc}";

/// Formats a single [`Diagnostic`] in a rustc-style layout with `file:line:col` and help text.
pub(crate) fn format_diagnostic<'a>(
    diag: &Diagnostic,
    lookup_file: impl Fn(FileId) -> Option<(&'a str, &'a str)>,
) -> String {
    let severity = match diag.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    };

    let mut out = String::new();
    let _ = writeln!(out, "{severity}[{:?}]: {}", diag.code, diag.message);

    if let Some(loc) = diag.location {
        let line_no = loc.line.saturating_add(1);
        let col_no = loc.col_utf8.saturating_add(1);
        if let Some((filename, source_text)) = lookup_file(loc.file_id) {
            let gutter_width = line_no.to_string().len();
            let _ = writeln!(
                out,
                "{:>width$}--> {filename}:{line_no}:{col_no}",
                "",
                width = gutter_width
            );
            if let Some(source_line) = source_text.lines().nth(loc.line as usize) {
                let caret_col = source_line.get(..loc.col_utf8 as usize).map_or_else(
                    || {
                        let clamped = (loc.col_utf8 as usize).min(source_line.len());
                        source_line
                            .char_indices()
                            .take_while(|(idx, _)| *idx < clamped)
                            .count()
                    },
                    |prefix| prefix.chars().count(),
                );
                let _ = writeln!(out, "{:>width$} |", "", width = gutter_width);
                let _ = writeln!(
                    out,
                    "{line_no:>width$} | {source_line}",
                    width = gutter_width
                );
                let _ = writeln!(
                    out,
                    "{:>width$} | {:>caret$}^",
                    "",
                    "",
                    width = gutter_width,
                    caret = caret_col
                );
            }
        } else {
            let _ = writeln!(
                out,
                " --> <file:{}>:{line_no}:{col_no}",
                loc.file_id.as_u32()
            );
        }
    }

    // LaTeX reads source without `inputenc` as UTF-8, and says this about any other.
    let encoding = diag
        .message
        .contains("Invalid UTF-8 byte")
        .then_some(NAME_THE_ENCODING);
    if let Some(suggestion) = diag.suggestion.as_deref().or(encoding) {
        let _ = writeln!(out, "  = help: {suggestion}");
    }

    out
}

/// Prints formatted diagnostics to stderr and returns `(error_count, warning_count)`.
pub(crate) fn print_diagnostics(
    diagnostics: &[Diagnostic],
    workspace: &ProjectWorkspace,
) -> (usize, usize) {
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for diag in diagnostics {
        match diag.severity {
            Severity::Error => errors = errors.saturating_add(1),
            Severity::Warning => warnings = warnings.saturating_add(1),
            Severity::Info => {}
        }
        let formatted = format_diagnostic(diag, |fid| {
            let name = workspace.display_name(fid)?;
            let src = workspace.source_text(fid)?;
            Some((name, src))
        });
        eprint!("{formatted}");
    }
    (errors, warnings)
}

/// Formats PDF compliance violations with actionable CLI flag hints.
pub(crate) fn format_compliance_violations(profile: &str, issues: &[ComplianceIssue]) -> String {
    let mut out = format!(
        "error: export failed PDF compliance checks for profile `{profile}` ({} issue(s)):\n",
        issues.len()
    );
    for (idx, issue) in issues.iter().enumerate() {
        let _ = writeln!(out, "  {}. {}", idx + 1, issue.message);
        let hint = match &issue.kind {
            ComplianceIssueKind::MissingTitle => Some("pass `--title \"<DOCUMENT TITLE>\"`"),
            ComplianceIssueKind::MissingLanguage => {
                Some("pass `--lang <BCP-47-TAG>` (e.g. `en-US`)")
            }
            _ => None,
        };
        if let Some(hint_text) = hint {
            let _ = writeln!(out, "     help: {hint_text}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use hlx_backend::{Diagnostic, DiagnosticCode, Severity};
    use hlx_span::{SourceLocation, SpanId};
    use hlx_vfs::FileId;

    use super::format_diagnostic;

    #[test]
    fn formats_rustc_style_diagnostic_with_suggestion() {
        let fid = FileId::from_raw(1);
        let source = "\\documentclass{article}\n\\textb{oops}\n";
        let loc = SourceLocation {
            file_id: fid,
            line: 1,
            col_utf8: 0,
            col_utf16: 0,
            byte_offset: 24,
        };
        let diag = Diagnostic::new(
            Severity::Error,
            DiagnosticCode::UnknownCommand,
            SpanId::DETACHED,
            Some(loc),
            "unknown command `\\textb`",
            Some("did you mean \\textbf?".to_owned()),
        );
        let rendered = format_diagnostic(&diag, |id| (id == fid).then_some(("main.tex", source)));
        assert!(rendered.contains("error[UnknownCommand]: unknown command `\\textb`"));
        assert!(rendered.contains("main.tex:2:1"));
        assert!(rendered.contains("\\textb{oops}"));
        assert!(rendered.contains("help: did you mean \\textbf?"));
    }
}
