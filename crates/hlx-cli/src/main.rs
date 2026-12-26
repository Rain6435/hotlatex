#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use hlx_cli::{Cli, CliError, format_cli_error, run};

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = err.print();
            let code = err.exit_code().clamp(0, 255) as u8;
            return ExitCode::from(code);
        }
    };

    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err @ CliError::CompileFailed { .. }) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
        Err(err) => {
            eprint!("{}", format_cli_error(&err));
            ExitCode::from(1)
        }
    }
}
