#![forbid(unsafe_code)]
//! Command-line interface and append-only disk patch helpers for `hotlatex` (`hlx`).

mod cli;
mod commands;
mod diagnostics;
mod diff;
mod encoding;
mod error;
mod project;
mod project_files;
mod tex_files;
mod watch;

pub use crate::cli::{BackendArg, BackendArgs, CacheCommand, Cli, Command, ProfileArg};
pub use crate::diff::compute_minimal_utf8_edit;
pub use crate::error::CliError;
pub use crate::watch::{PdfDiskWriter, format_watch_telemetry};

/// Executes a parsed [`Cli`] command.
pub fn run(cli: Cli) -> Result<(), CliError> {
    match cli.command {
        Command::Compile {
            input,
            output,
            backend,
        } => commands::run_compile(&input, output.as_deref(), &backend),
        Command::Watch {
            input,
            output,
            backend,
            viewport_page,
        } => watch::run_watch(&input, output.as_deref(), &backend, viewport_page),
        Command::Export {
            input,
            output,
            profile,
            title,
            author,
            subject,
            lang,
            backend,
        } => commands::run_export(
            &input, &output, profile, title, author, subject, lang, &backend,
        ),
        Command::Bench {
            input,
            iterations,
            backend,
        } => commands::run_bench(&input, iterations, &backend),
        Command::Fetch { input, backend } => commands::run_fetch(input.as_deref(), &backend),
        Command::Cache {
            command: CacheCommand::Clear,
        } => commands::run_cache_clear(),
    }
}

/// Formats a [`CliError`] for stderr output, expanding PDF compliance violations when present.
#[must_use]
pub fn format_cli_error(err: &CliError) -> String {
    match err {
        CliError::ComplianceFailed { profile, issues } => {
            diagnostics::format_compliance_violations(profile, issues)
        }
        other => format!("error: {other}\n"),
    }
}
