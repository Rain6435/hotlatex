//! Checks that the web editor's completion list offers only what this backend understands.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_vfs::Vfs;
use serde_json::Value;

use crate::math::{MathNode, parse_math_with_diags};
use crate::{CancelToken, CompilerBackend, Diagnostic, DiagnosticCode, RustIncrementalBackend};

const CATALOG: &str = include_str!("../../../web/src/latex/catalog.json");

fn entries(kind: &str) -> Vec<Value> {
    let catalog: Value = serde_json::from_str(CATALOG).unwrap();
    catalog[kind].as_array().unwrap().clone()
}

/// Replaces each `${default}` snippet field with its default, or with `x` when it has none.
fn fill_fields(template: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once("${") {
        let (default, tail) = after.split_once('}').unwrap();
        out.push_str(before);
        out.push_str(if default.is_empty() { "x" } else { default });
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn field<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry[key].as_str().unwrap_or("")
}

fn diagnostics(source: &str) -> Vec<Diagnostic> {
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", Arc::<[u8]>::from(source.as_bytes()))
        .unwrap();
    let mut backend = RustIncrementalBackend::new().unwrap();
    backend.open_root(root, &vfs).unwrap();
    backend
        .converge_background(&vfs, &CancelToken::new())
        .unwrap()
        .diagnostics
        .to_vec()
}

#[test]
fn every_suggested_command_is_known() {
    let mut unknown = Vec::new();
    for entry in entries("commands") {
        let name = field(&entry, "name");
        if matches!(name, "begin" | "end") {
            continue;
        }
        let call = format!("\\{name}{}", fill_fields(field(&entry, "args")));
        let context = field(&entry, "context");

        if matches!(context, "math" | "any") {
            // The math parser renders an unknown command as its own name.
            let (node, _) = parse_math_with_diags(&call);
            let fallback = MathNode::Text(name.to_owned());
            let is_fallback = match &node {
                MathNode::Seq(nodes) => nodes.contains(&fallback),
                other => *other == fallback,
            };
            if is_fallback {
                unknown.push(call.clone());
            }
        }
        let source = match context {
            "math" => continue,
            "preamble" => {
                format!(
                    "\\documentclass{{article}}\n{call}\n\\begin{{document}}\nx\n\\end{{document}}"
                )
            }
            _ => {
                let body = match context {
                    "list" => format!("\\begin{{itemize}}\n{call} x\n\\end{{itemize}}"),
                    "figure" => format!("\\begin{{figure}}\n{call}\n\\end{{figure}}"),
                    "table" => format!("\\begin{{tabular}}{{ll}}\n{call}\nx & y\n\\end{{tabular}}"),
                    _ => format!("Text\n{call}\ntext."),
                };
                format!(
                    "\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}"
                )
            }
        };
        if diagnostics(&source)
            .iter()
            .any(|d| d.code == DiagnosticCode::UnknownCommand)
        {
            unknown.push(call);
        }
    }
    assert!(
        unknown.is_empty(),
        "suggested but not supported: {unknown:?}"
    );
}

#[test]
fn every_suggested_environment_compiles() {
    let mut failures = Vec::new();
    for entry in entries("environments") {
        let name = field(&entry, "name");
        if name == "document" {
            continue;
        }
        let body = entry["body"].as_str().unwrap_or("\t${}");
        let mut snippet = format!(
            "\\begin{{{name}}}{}\n{}\n\\end{{{name}}}",
            fill_fields(field(&entry, "args")),
            fill_fields(body)
        );
        if field(&entry, "context") == "math" {
            snippet = format!("\\[\n{snippet}\n\\]");
        }
        let source = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n{snippet}\n\\end{{document}}"
        );
        for d in diagnostics(&source) {
            // The placeholder image `x` does not exist.
            if d.code != DiagnosticCode::MissingImage {
                failures.push(format!("{name}: {}", d.message));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
