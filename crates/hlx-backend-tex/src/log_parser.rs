//! Structured diagnostic parser for intercepted XeTeX/LaTeX `.log` output streams.

use hlx_backend::{Diagnostic, DiagnosticCode, Severity, suggest_command};
use hlx_span::SpanId;
use hlx_vfs::{FileId, Vfs};

use crate::synctex::SourceSpanStore;

/// Parses a TeX `.log` stream into structured [`Diagnostic`]s with resolved [`SpanId`]s and
/// source line/column locations.
pub fn parse_tex_log(
    log_text: &str,
    root_file: Option<FileId>,
    vfs: &Vfs,
    spans: &mut SourceSpanStore,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut file_stack: Vec<String> = Vec::new();
    let lines = unwrap_lines(log_text);
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();

        // Update file nesting stack from `(<path>` / `)` markers on non-error lines.
        if !trimmed.starts_with('!') {
            update_file_stack(trimmed, &mut file_stack);
        }

        // Standard TeX error style: `! <message>` followed eventually by `l.<line> <context>`.
        // Indented lines are something else, such as the banner of LaTeX 2.09 documents.
        if let Some(msg) = lines[i].strip_prefix('!') {
            let err_msg = msg.trim();
            let mut err_line: Option<u32> = None;
            let mut context_cmd: Option<String> = None;
            let mut j = i + 1;
            let limit = (i + 8).min(lines.len());
            while j < limit {
                let next = lines[j].trim();
                if let Some(rest) = next.strip_prefix("l.") {
                    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = digits.parse::<u32>() {
                        err_line = Some(n);
                    }
                    let after_num = rest[digits.len()..].trim();
                    context_cmd = extract_last_command(after_num);
                    break;
                }
                if next.starts_with('!') {
                    break;
                }
                j += 1;
            }

            let active_file = resolve_active_file(&file_stack, root_file, vfs);
            let (code, suggestion) = classify_error(err_msg, context_cmd.as_deref());
            let (span, location) = resolve_diag_location(active_file, err_line, vfs, spans);
            diagnostics.push(Diagnostic::new(
                Severity::Error,
                code,
                span,
                location,
                err_msg.to_owned(),
                suggestion,
            ));
            i = if j > i { j + 1 } else { i + 1 };
            continue;
        }

        // `-file-line-error` format: `<path>:<line>: <message>`
        if let Some((file_path, line_num, msg)) = parse_file_line_error(trimmed) {
            let file_id = resolve_path(&file_path, root_file, vfs);
            let cmd = extract_last_command(&msg);
            let (code, suggestion) = classify_error(&msg, cmd.as_deref());
            let (span, location) = resolve_diag_location(file_id, Some(line_num), vfs, spans);
            diagnostics.push(Diagnostic::new(
                Severity::Error,
                code,
                span,
                location,
                msg,
                suggestion,
            ));
            i += 1;
            continue;
        }

        // LaTeX warning format: `LaTeX Warning: <msg> on input line <line>.`
        if let Some(rest) = trimmed.strip_prefix("LaTeX Warning:") {
            let mut full_msg = rest.trim().to_owned();
            let mut j = i + 1;
            while !full_msg.contains('.') && j < lines.len() && j < i + 4 {
                let cont = lines[j].trim();
                if cont.is_empty() {
                    break;
                }
                full_msg.push(' ');
                full_msg.push_str(cont);
                j += 1;
            }
            let warn_line = extract_input_line_number(&full_msg);
            let code = if full_msg.contains("Reference") && full_msg.contains("undefined") {
                DiagnosticCode::UndefinedReference
            } else {
                DiagnosticCode::LayoutWarning
            };
            let active_file = resolve_active_file(&file_stack, root_file, vfs);
            let (span, location) = resolve_diag_location(active_file, warn_line, vfs, spans);
            diagnostics.push(Diagnostic::new(
                Severity::Warning,
                code,
                span,
                location,
                full_msg,
                None,
            ));
            i = j;
            continue;
        }

        i += 1;
    }

    diagnostics
}

/// Joins the pieces of lines that TeX broke at `max_print_line`.
fn unwrap_lines(log_text: &str) -> Vec<String> {
    const MAX_PRINT_LINE: usize = 79;
    let mut lines: Vec<String> = Vec::new();
    let mut continues = false;
    for piece in log_text.lines() {
        match lines.last_mut() {
            Some(line) if continues => line.push_str(piece),
            _ => lines.push(piece.to_owned()),
        }
        continues = piece.len() == MAX_PRINT_LINE || piece.chars().count() == MAX_PRINT_LINE;
    }
    lines
}

fn update_file_stack(line: &str, stack: &mut Vec<String>) {
    let bytes = line.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'(' {
            let start = idx + 1;
            let mut end = start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b')' {
                end += 1;
            }
            let token = &line[start..end];
            if looks_like_source_path(token) {
                stack.push(token.to_owned());
            }
            idx = end;
        } else if bytes[idx] == b')' {
            let _ = stack.pop();
            idx += 1;
        } else {
            idx += 1;
        }
    }
}

fn looks_like_source_path(token: &str) -> bool {
    !token.is_empty()
        && (token.starts_with('/')
            || token.starts_with("./")
            || token.ends_with(".tex")
            || token.ends_with(".sty")
            || token.ends_with(".cls"))
}

fn parse_file_line_error(line: &str) -> Option<(String, u32, String)> {
    // Reject URLs or messages without `<path>:<digits>: <msg>`.
    let mut parts = line.splitn(3, ':');
    let path = parts.next()?.trim();
    let line_str = parts.next()?.trim();
    let msg = parts.next()?.trim();
    if path.is_empty() || msg.is_empty() || !looks_like_source_path(path) {
        return None;
    }
    let line_num = line_str.parse::<u32>().ok()?;
    Some((path.to_owned(), line_num, msg.to_owned()))
}

fn extract_input_line_number(msg: &str) -> Option<u32> {
    let idx = msg.find("on input line ")?;
    let rest = &msg[idx + "on input line ".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

fn extract_last_command(context: &str) -> Option<String> {
    let idx = context.rfind('\\')?;
    let after = &context[idx + 1..];
    let cmd: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if cmd.is_empty() { None } else { Some(cmd) }
}

fn classify_error(msg: &str, context_cmd: Option<&str>) -> (DiagnosticCode, Option<String>) {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("undefined control sequence") {
        let suggestion = context_cmd.and_then(suggest_command);
        (DiagnosticCode::UnknownCommand, suggestion)
    } else if lower.contains("file `") && lower.contains("not found")
        || lower.contains("cannot find file")
    {
        (DiagnosticCode::MissingFile, None)
    } else if lower.contains("ended by \\end{") || lower.contains("missing \\end") {
        (DiagnosticCode::UnclosedEnvironment, None)
    } else if lower.contains("missing }") || lower.contains("unclosed") {
        (DiagnosticCode::UnclosedGroup, None)
    } else {
        (DiagnosticCode::SyntaxError, None)
    }
}

fn resolve_active_file(stack: &[String], root_file: Option<FileId>, vfs: &Vfs) -> Option<FileId> {
    for path in stack.iter().rev() {
        if let Some(fid) = resolve_path(path, root_file, vfs) {
            return Some(fid);
        }
    }
    root_file
}

pub(crate) fn resolve_path(path: &str, root_file: Option<FileId>, vfs: &Vfs) -> Option<FileId> {
    if let Ok(Some(fid)) = vfs.file_id(path) {
        return Some(fid);
    }
    let trimmed = path.strip_prefix("./").unwrap_or(path);
    if let Ok(Some(fid)) = vfs.file_id(trimmed) {
        return Some(fid);
    }
    if let Some(root) = root_file
        && let Ok(root_path) = vfs.path(root)
        && (root_path == trimmed || root_path.ends_with(&format!("/{trimmed}")))
    {
        return Some(root);
    }
    None
}

pub(crate) fn resolve_diag_location(
    file_id: Option<FileId>,
    line_1based: Option<u32>,
    vfs: &Vfs,
    spans: &mut SourceSpanStore,
) -> (SpanId, Option<hlx_span::SourceLocation>) {
    let (Some(fid), Some(line_num)) = (file_id, line_1based) else {
        return (SpanId::DETACHED, None);
    };
    let span = spans
        .span_for_line_col(fid, line_num, 0, vfs)
        .unwrap_or(SpanId::DETACHED);
    let location = if !span.is_detached() {
        if let (Some(table), Some(line_idx)) = (spans.span_table(fid), spans.line_index(fid)) {
            table.resolve_location(span, &line_idx).ok()
        } else {
            None
        }
    } else {
        None
    };
    (span, location)
}
