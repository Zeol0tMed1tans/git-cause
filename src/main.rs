//! Binary entry point for `git-cause` (dispatched natively as `git cause`).

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use git_cause::cli::{Cli, run};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut stdout = std::io::stdout().lock();
    if let Err(err) = run(cli, &mut stdout) {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "error: {err}");
        return ExitCode::FAILURE;
    }
    if let Err(err) = stdout.flush() {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
