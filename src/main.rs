//! Binary entry point for `git-cause` (dispatched natively as `git cause`).

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use clap::Parser;
use git_cause::cli::{Cli, run};
use git_cause::error::CauseError;

fn main() -> ExitCode {
    let mut cli = Cli::parse();
    cli.prepare_output(std::io::stdout().is_terminal());
    let json_mode = cli.json_selected();
    let mut stdout = std::io::stdout().lock();
    match run(cli, &mut stdout) {
        Ok(code) => {
            if let Err(err) = stdout.flush() {
                report_error(&CauseError::Io(err), json_mode);
                return ExitCode::FAILURE;
            }
            ExitCode::from(code)
        }
        Err(err) => {
            report_error(&err, json_mode);
            ExitCode::FAILURE
        }
    }
}

fn report_error(err: &CauseError, json_mode: bool) {
    let mut stderr = std::io::stderr().lock();
    if json_mode {
        let envelope = serde_json::json!({
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "hint": err.hint(),
            }
        });
        let _ = writeln!(stderr, "{envelope}");
    } else {
        let _ = writeln!(stderr, "error: {err}");
        if let Some(hint) = err.hint() {
            let _ = writeln!(stderr, "hint: {hint}");
        }
    }
}
