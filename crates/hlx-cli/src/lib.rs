#![forbid(unsafe_code)]
//! Command-line interface and append-only disk patch helpers for `hotlatex` (`hlx`).

mod cli;
mod commands;
mod diagnostics;
mod diff;
mod error;
mod project;
mod watch;

pub use crate::cli::{BackendArg, Cli, Command, ProfileArg};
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
            xetex_bin,
        } => commands::run_compile(&input, output.as_deref(), backend, xetex_bin.as_deref()),
        Command::Watch {
            input,
            output,
            backend,
            xetex_bin,
            viewport_page,
        } => watch::run_watch(
            &input,
            output.as_deref(),
            backend,
            xetex_bin.as_deref(),
            viewport_page,
        ),
        Command::Export {
            input,
            output,
            profile,
            title,
            author,
            subject,
            lang,
            backend,
            xetex_bin,
        } => commands::run_export(
            &input,
            &output,
            profile,
            title,
            author,
            subject,
            lang,
            backend,
            xetex_bin.as_deref(),
        ),
        Command::Bench {
            input,
            iterations,
            backend,
            xetex_bin,
        } => commands::run_bench(&input, iterations, backend, xetex_bin.as_deref()),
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
