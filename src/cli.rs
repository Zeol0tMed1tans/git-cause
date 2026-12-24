//! Command-line definition and dispatch for `git-cause`.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use crate::adjudicate::{
    AdjudicateConfig, CurlHttpTransport, GhPrContext, LlmProvider, adjudicate_with_transport,
    resolve_provider_and_key,
};
use crate::candidates::CandidateConfig;
use crate::error::{CauseError, Result};
use crate::eval::{evaluate_benchmark, load_manifest, mine_benchmark_cases};
use crate::git::{CachingGit, CliGit, GitRepo};
use crate::notes::{load_causal_note, load_reconciled_graph, save_causal_note};
use crate::output::{
    write_blame_cause_report, write_cause_report, write_eval_report, write_file_history_report,
    write_note_show, write_notes_list, write_symbols, write_verification_report,
};
use crate::query::{blame_line_cause, file_causal_history};
use crate::ranking::{analyze_commit, apply_adjudication, apply_verification};
use crate::symbols::extract_symbols;
use crate::types::{Language, RepoPath};
use crate::verify::{VerifyConfig, verify_for_fix, verify_standalone};
use crate::worktree::ShellReproRunner;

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
    Analyze(AnalyzeArgs),
    /// Show `"line came from X, defect introduced by Y"` for `<path>:<line>`.
    Blame {
        /// Target `<path>:<line>` specification.
        target: String,
        /// Revision to blame.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Run live Stage 1 analysis when no cached note exists for the line commit.
        #[arg(long)]
        trace: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Show accumulated causal history and defect hotspots for a file.
    History {
        /// Repository-relative file path.
        file: String,
        /// Revision to query from.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Maximum file commits to scan.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect persisted causal notes stored under `refs/notes/cause`.
    Notes {
        /// Notes subcommand.
        #[command(subcommand)]
        action: NotesAction,
    },
    /// Bisect and revert-verify a failing repro command without needing a fix commit.
    Verify {
        /// Shell command reproducing the failure (0=pass, 125=skip, non-zero=fail).
        #[arg(long)]
        repro: String,
        /// Failing commit revision to verify from.
        #[arg(long, default_value = "HEAD")]
        bad: String,
        /// Optional known-good ancestor revision.
        #[arg(long)]
        good: Option<String>,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Per-probe timeout in seconds.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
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

#[derive(Debug, Subcommand)]
enum NotesAction {
    /// List all causal notes reconciled against `rev`.
    List {
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Revision used to reconcile rewritten SHAs.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Show the causal note attached to `rev`.
    Show {
        /// Commit revision to inspect.
        rev: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct AnalyzeArgs {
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
    /// Optional shell command to verify candidates in a throwaway worktree (0=pass, 125=skip).
    #[arg(long)]
    repro: Option<String>,
    /// Optional known-good ancestor revision for bisection (used with `--repro`).
    #[arg(long)]
    good: Option<String>,
    /// Timeout in seconds (per repro probe with `--repro`, and LLM requests with `--adjudicate`).
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// Maximum top Stage 1 candidates to revert-test (used with `--repro`).
    #[arg(long, default_value_t = 5)]
    verify_top: usize,
    /// Stage 3 LLM adjudication flags.
    #[command(flatten)]
    llm: AdjudicateArgs,
    /// Persist the final causal verdict as a git note in `refs/notes/cause`.
    #[arg(long)]
    save_note: bool,
}

#[derive(Debug, Args)]
struct AdjudicateArgs {
    /// Run Stage 3 BYO-key LLM adjudication over the surviving candidates.
    #[arg(long)]
    adjudicate: bool,
    /// LLM provider backend (auto detects from env vars or `--api-base`).
    #[arg(long, value_enum, default_value_t = LlmProvider::Auto)]
    provider: LlmProvider,
    /// Optional model override for LLM adjudication.
    #[arg(long)]
    model: Option<String>,
    /// Optional OpenAI-compatible API base URL (e.g. local Ollama server).
    #[arg(long)]
    api_base: Option<String>,
    /// Maximum surviving candidates handed to the LLM (clamped to 1..=5).
    #[arg(long, default_value_t = 3)]
    adjudicate_top: usize,
    /// Optionally enrich candidates with PR text via `gh pr view`.
    #[arg(long)]
    fetch_pr: bool,
    /// Optional failure symptom or test output passed to the LLM.
    #[arg(long)]
    failure: Option<String>,
}

fn run_analyze(opts: AnalyzeArgs, config: &CandidateConfig, out: &mut impl Write) -> Result<()> {
    let cli_git = CliGit::discover(&opts.repo)?;
    let repo_root = cli_git.repo_root().to_path_buf();
    let git = CachingGit::new(cli_git);
    let mut report = analyze_commit(&git, &opts.rev, config)?;
    if let Some(cmd) = opts.repro {
        let runner = ShellReproRunner::new(cmd, Duration::from_secs(opts.timeout));
        let verify_cfg = VerifyConfig {
            timeout: Duration::from_secs(opts.timeout),
            verify_top_reverts: opts.verify_top,
            good_rev: opts.good,
            ..VerifyConfig::default()
        };
        let verification = verify_for_fix(&git, &repo_root, &report, &runner, &verify_cfg)?;
        report = apply_verification(report, verification, &git)?;
    }
    if opts.llm.adjudicate {
        let fetch_pr = opts.llm.fetch_pr;
        let adj_cfg = AdjudicateConfig {
            provider: opts.llm.provider,
            model: opts.llm.model,
            api_base: opts.llm.api_base,
            max_candidates: opts.llm.adjudicate_top,
            timeout: Duration::from_secs(opts.timeout),
            fetch_pr,
            failure_context: opts.llm.failure,
        };
        let transport = CurlHttpTransport;
        let pr_ctx = GhPrContext::new(&repo_root);
        let pr_opt = if fetch_pr { Some(&pr_ctx) } else { None };
        // Adjudication is an optional refinement: config/transport/response failures degrade
        // to a warning so the deterministic Stage 1/2 report is never lost.
        let outcome = resolve_provider_and_key(&adj_cfg).and_then(|(provider, api_key)| {
            adjudicate_with_transport(
                &git,
                &report,
                &adj_cfg,
                provider,
                api_key.as_deref(),
                &transport,
                pr_opt,
            )
        });
        match outcome {
            Ok(adj) => report = apply_adjudication(report, adj),
            Err(err) => {
                let warn = format!("LLM adjudication failed: {err}");
                if !report.warnings.contains(&warn) {
                    report.warnings.push(warn);
                }
            }
        }
    }
    let saved = if opts.save_note {
        Some(save_causal_note(&git, &report)?)
    } else {
        None
    };
    write_cause_report(out, &report, opts.top, opts.explain, opts.json)?;
    if !opts.json
        && let Some(note) = saved
    {
        writeln!(
            out,
            "\nSaved note : refs/notes/cause on {}",
            note.fix_commit.short()
        )?;
    }
    Ok(())
}

/// Parses CLI arguments and writes command output to `out`.
///
/// # Errors
///
/// Returns [`CauseError`] on invalid arguments, git errors, or formatting errors.
pub fn run(cli: Cli, out: &mut impl Write) -> Result<()> {
    let config = CandidateConfig::default();
    match cli.command {
        Commands::Analyze(opts) => run_analyze(opts, &config, out),
        Commands::Blame {
            target,
            rev,
            repo,
            trace,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let report = blame_line_cause(&git, &rev, &target, trace, &config)?;
            write_blame_cause_report(out, &report, json)
        }
        Commands::History {
            file,
            rev,
            limit,
            repo,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let path = RepoPath::parse(&file)?;
            let report = file_causal_history(&git, &rev, &path, limit)?;
            write_file_history_report(out, &report, json)
        }
        Commands::Notes { action } => match action {
            NotesAction::List { repo, rev, json } => {
                let git = CachingGit::new(CliGit::discover(&repo)?);
                let graph = load_reconciled_graph(&git, &rev, 500)?;
                write_notes_list(out, graph.notes(), json)
            }
            NotesAction::Show { rev, repo, json } => {
                let git = CachingGit::new(CliGit::discover(&repo)?);
                let commit = git.resolve_commit(&rev)?;
                let note = load_causal_note(&git, &commit)?;
                write_note_show(out, note.as_ref(), json)
            }
        },
        Commands::Verify {
            repro,
            bad,
            good,
            repo,
            timeout,
            json,
        } => {
            let cli_git = CliGit::discover(&repo)?;
            let repo_root = cli_git.repo_root().to_path_buf();
            let git = CachingGit::new(cli_git);
            let runner = ShellReproRunner::new(repro, Duration::from_secs(timeout));
            let verify_cfg = VerifyConfig {
                timeout: Duration::from_secs(timeout),
                good_rev: good,
                ..VerifyConfig::default()
            };
            let report = verify_standalone(&git, &repo_root, &bad, &runner, &verify_cfg)?;
            write_verification_report(out, &report, json)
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
