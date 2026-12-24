//! Binary entry point for `git-cause` (dispatched natively as `git cause`).

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;
use git_cause::cli::{Cli, run};
use git_cause::error::CauseError;

fn main() -> ExitCode {
    let stdout_is_tty = std::io::stdout().is_terminal();
    let mut cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => return handle_clap_error(&err, stdout_is_tty),
    };
    cli.prepare_output(stdout_is_tty);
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

fn handle_clap_error(err: &clap::Error, stdout_is_tty: bool) -> ExitCode {
    if matches!(
        err.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        let mut stdout = std::io::stdout().lock();
        let _ = write!(stdout, "{err}");
        return ExitCode::SUCCESS;
    }
    let mut stderr = std::io::stderr().lock();
    if json_mode_from_raw_env(stdout_is_tty) {
        let envelope = serde_json::json!({
            "error": {
                "code": "usage_error",
                "message": err.to_string().trim(),
                "hint": "run with --help to inspect valid arguments",
            }
        });
        let _ = writeln!(stderr, "{envelope}");
    } else {
        let _ = write!(stderr, "{err}");
    }
    ExitCode::from(2)
}

fn json_mode_from_raw_env(stdout_is_tty: bool) -> bool {
    let mut has_json_or_agent = false;
    for arg in std::env::args_os().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--text" {
            return false;
        }
        if arg == "--json" || arg == "--agent" {
            has_json_or_agent = true;
        }
    }
    if has_json_or_agent {
        return true;
    }
    let env_auto =
        std::env::var("GIT_CAUSE_FORMAT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("auto"));
    env_auto && !stdout_is_tty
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
