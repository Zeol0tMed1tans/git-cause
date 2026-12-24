//! Command-line definition and dispatch for `git-cause`.

use std::io::Write;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::candidates::CandidateConfig;
use crate::error::{CauseError, Result};
use crate::eval::{evaluate_benchmark, load_manifest, mine_benchmark_cases};
use crate::git::{CachingGit, CliGit, GitRepo};
use crate::output::{write_cause_report, write_eval_report, write_symbols};
use crate::ranking::analyze_commit;
use crate::symbols::extract_symbols;
use crate::types::{Language, RepoPath};

/// Deterministic causal attribution over git history.
#[derive(Debug, Parser)]
#[command(name = "git-cause", version, about)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Trace a fix commit back to its most likely bug-introducing commit(s).
    Analyze {
        /// Fix commit revision (SHA, branch, tag, `HEAD`, etc.).
        rev: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Maximum number of candidates to display in text mode.
        #[arg(long, default_value_t = 5)]
        top: usize,
        /// Print per-rule score breakdowns for every displayed candidate.
        #[arg(long)]
        explain: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Benchmark `git-cause` against plain `git blame` on a manifest or `Fixes:` history.
    Bench {
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Optional JSON manifest of labeled benchmark cases.
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Maximum number of cases to mine when `--manifest` is omitted.
        #[arg(long, default_value_t = 50)]
        max_cases: usize,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect tree-sitter symbols extracted from a file at a given revision.
    Symbols {
        /// Repository-relative path to the source file.
        file: String,
        /// Revision to read the file blob from.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Parses CLI arguments and writes command output to `out`.
///
/// # Errors
///
/// Returns [`CauseError`] on invalid arguments, git errors, or formatting errors.
pub fn run(cli: Cli, out: &mut impl Write) -> Result<()> {
    let config = CandidateConfig::default();
    match cli.command {
        Commands::Analyze {
            rev,
            repo,
            top,
            explain,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let report = analyze_commit(&git, &rev, &config)?;
            write_cause_report(out, &report, top, explain, json)
        }
        Commands::Bench {
            repo,
            manifest,
            max_cases,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let cases = match manifest {
                Some(path) => load_manifest(&path)?,
                None => mine_benchmark_cases(&git, max_cases)?,
            };
            let report = evaluate_benchmark(&git, &cases, &config)?;
            write_eval_report(out, &report, json)
        }
        Commands::Symbols {
            file,
            rev,
            repo,
            json,
        } => {
            let git = CliGit::discover(&repo)?;
            let commit = git.resolve_commit(&rev)?;
            let path = RepoPath::parse(&file)?;
            let lang = Language::from_path(&path).ok_or_else(|| CauseError::ParseError {
                context: "symbols",
                detail: format!("unsupported language for path '{}'", path.as_str()),
            })?;
            let blob = git
                .read_blob(&commit, &path)?
                .ok_or_else(|| CauseError::ParseError {
                    context: "symbols",
                    detail: format!(
                        "path '{}' does not exist at commit {}",
                        path.as_str(),
                        commit.short()
                    ),
                })?;
            let symbols = extract_symbols(&blob, lang)?;
            write_symbols(out, &symbols, json)
        }
    }
}
