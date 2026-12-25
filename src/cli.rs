//! Command-line definition and dispatch for `git-cause`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::adjudicate::{
    AdjudicateConfig, CurlHttpTransport, GhPrContext, LlmProvider, adjudicate_with_transport,
    resolve_provider_and_key,
};
use crate::candidates::CandidateConfig;
use crate::check::{FailThreshold, check_diff_risk};
use crate::error::{CauseError, Result};
use crate::eval::{evaluate_benchmark_with_options, load_manifest, mine_benchmark_cases_filtered};
use crate::git::{CachingGit, CliGit, GitRepo};
use crate::mcp::install::{
    ClientSelection, InstallAction, InstallScope, McpInstallOptions, run_install_action,
    write_install_report,
};
use crate::mcp::{McpServeOptions, run_stdio_server};
use crate::notes::{
    EvidenceTier, evaluate_save_note_gate, load_causal_note, load_reconciled_graph,
    save_causal_note,
};
use crate::output::{
    write_blame_cause_report, write_cause_report, write_check_report, write_eval_report,
    write_file_history_report, write_note_show, write_notes_list, write_symbols,
    write_verification_report,
};
use crate::query::{blame_line_cause, file_causal_history};
use crate::ranking::{analyze_commit, apply_adjudication, apply_verification};
use crate::schema::{capabilities_document, schema_document};
use crate::symbols::{extract_symbols, resolve_language};
use crate::types::{Confidence, RepoPath};
use crate::verify::{VerifyConfig, verify_for_fix, verify_standalone};
use crate::worktree::ShellReproRunner;

const AFTER_HELP: &str = "\
Examples:
  git-cause analyze HEAD --json                     # compact JSON attribution report
  git-cause analyze HEAD~1 --repro 'cargo test' --save-note
  git-cause blame src/lib.rs:42                     # line came from X, defect by Y
  git-cause why src/lib.rs:42 --trace               # alias of blame with live causal trace
  git-cause history src/lib.rs                      # causal links + defect hotspots
  git-cause check main...HEAD --fail-on medium      # PR/CI regression-risk diff check
  git-cause notes list                              # reconciled refs/notes/cause entries
  git-cause mcp install                             # register stdio MCP server with AI IDEs
  git-cause schema --json                           # machine-readable CLI contract
  git-cause capabilities --json                     # runtime capabilities (no secret values)

Output defaults to human-readable text. Pass --json (compact single-line JSON), or --agent
(compact JSON for every subcommand), or set GIT_CAUSE_FORMAT=auto to emit compact JSON only
when stdout is not a TTY. --text overrides --agent/GIT_CAUSE_FORMAT=auto.
Exit codes: 0 ok, 1 runtime error, 2 usage error, 3 abstain/no result, 4 risk threshold exceeded.";

/// Deterministic causal attribution over git history.
#[derive(Debug, Parser)]
#[command(name = "git-cause", version, about, after_help = AFTER_HELP)]
pub struct Cli {
    /// Force human-readable text output (overrides `--agent` and `GIT_CAUSE_FORMAT=auto`).
    #[arg(long, global = true)]
    text: bool,
    /// Emit compact JSON for every subcommand (agent/LLM-friendly mode).
    #[arg(long, global = true)]
    agent: bool,
    /// Suppress supplementary human-readable confirmations on stdout.
    #[arg(long, global = true)]
    quiet: bool,
    /// Subcommand to execute.
    #[command(subcommand)]
    command: Commands,
}

impl Cli {
    /// Switches the active subcommand to compact JSON when `--agent` is passed, or when
    /// `GIT_CAUSE_FORMAT=auto` is set and stdout is not a TTY. `--text` disables both.
    /// Default behavior (no flags, no env) is unchanged: explicit `--json` or text.
    pub fn prepare_output(&mut self, stdout_is_tty: bool) {
        if self.text {
            return;
        }
        let env_auto =
            std::env::var("GIT_CAUSE_FORMAT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("auto"));
        if self.agent || (env_auto && !stdout_is_tty) {
            self.enable_json();
        }
    }

    const fn enable_json(&mut self) {
        match &mut self.command {
            Commands::Analyze(args) => args.json = true,
            Commands::Blame { json, .. }
            | Commands::Check { json, .. }
            | Commands::History { json, .. }
            | Commands::Verify { json, .. }
            | Commands::Bench { json, .. }
            | Commands::Symbols { json, .. }
            | Commands::Schema { json }
            | Commands::Capabilities { json } => *json = true,
            Commands::Notes { action } => match action {
                NotesAction::List { json, .. } | NotesAction::Show { json, .. } => *json = true,
            },
            Commands::Mcp(args) => match &mut args.action {
                None | Some(McpAction::Serve { .. }) => {}
                Some(
                    McpAction::Install(sub) | McpAction::Uninstall(sub) | McpAction::Status(sub),
                ) => sub.json = true,
            },
        }
    }

    /// Returns whether the active subcommand will emit JSON.
    #[must_use]
    pub const fn json_selected(&self) -> bool {
        match &self.command {
            Commands::Analyze(args) => args.json,
            Commands::Blame { json, .. }
            | Commands::Check { json, .. }
            | Commands::History { json, .. }
            | Commands::Verify { json, .. }
            | Commands::Bench { json, .. }
            | Commands::Symbols { json, .. }
            | Commands::Schema { json }
            | Commands::Capabilities { json } => *json,
            Commands::Notes { action } => match action {
                NotesAction::List { json, .. } | NotesAction::Show { json, .. } => *json,
            },
            Commands::Mcp(args) => match &args.action {
                None | Some(McpAction::Serve { .. }) => false,
                Some(
                    McpAction::Install(sub) | McpAction::Uninstall(sub) | McpAction::Status(sub),
                ) => sub.json,
            },
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Trace a fix commit back to its most likely bug-introducing commit(s).
    Analyze(AnalyzeArgs),
    /// Show `"line came from X, defect introduced by Y"` for `<path>:<line>` (alias: why).
    #[command(alias = "why")]
    Blame {
        /// Target `<path>:<line>` specification.
        target: String,
        /// Revision to blame.
        #[arg(long, default_value = "HEAD")]
        rev: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Run live causal analysis when no cached note exists for the line commit.
        #[arg(long)]
        trace: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Flag diff hunks touching prior bug-fix commits or causal hotspots (alias: risk).
    #[command(alias = "risk")]
    Check {
        /// Diff range (`A..B`, `A...B` merge-base, or single `<rev>`).
        #[arg(default_value = "HEAD~1..HEAD")]
        range: String,
        /// Path inside the target git repository.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Run live causal analysis on unrecorded fix commits to populate `traced_cause`.
        #[arg(long)]
        trace: bool,
        /// Exit with code `4` when overall risk meets or exceeds this threshold.
        #[arg(long, value_enum)]
        fail_on: Option<FailThreshold>,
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
    /// Print the machine-readable CLI/JSON report contract.
    Schema {
        /// Emit compact JSON (default when stdout is not a TTY).
        #[arg(long)]
        json: bool,
    },
    /// Describe runtime capabilities and available LLM providers without exposing secrets.
    Capabilities {
        /// Emit compact JSON (default when stdout is not a TTY).
        #[arg(long)]
        json: bool,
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
        /// Mine only explicit `Fixes:` trailers (skip `This reverts commit` trailers).
        #[arg(long)]
        fixes_only: bool,
        /// Include per-case candidate counts and score breakdowns in JSON output.
        #[arg(long)]
        diagnose: bool,
        /// Per-case LLM request timeout in seconds (used with `--adjudicate`).
        #[arg(long, default_value_t = 90)]
        timeout: u64,
        /// LLM adjudication flags.
        #[command(flatten)]
        llm: AdjudicateArgs,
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
    /// Run the built-in stdio MCP server or register it with AI IDEs/agents.
    Mcp(McpArgs),
}

#[derive(Debug, Args)]
struct McpArgs {
    /// MCP subcommand (defaults to `serve` when omitted).
    #[command(subcommand)]
    action: Option<McpAction>,
}

#[derive(Debug, Subcommand)]
enum McpAction {
    /// Run the newline-delimited JSON-RPC 2.0 MCP server over stdio.
    Serve {
        /// Default repository path when tool calls omit `repo`.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Expose `git_cause_verify` (allows shell repro execution in throwaway worktrees).
        #[arg(long)]
        allow_exec: bool,
    },
    /// Register `git-cause` in MCP client configuration files.
    Install(McpClientArgs),
    /// Remove `git-cause` from MCP client configuration files.
    Uninstall(McpClientArgs),
    /// Inspect MCP registration status across supported clients.
    Status(McpClientArgs),
}

#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
struct McpClientArgs {
    /// Target all supported MCP clients.
    #[arg(long)]
    all: bool,
    /// Target Antigravity (`mcp_config.json`).
    #[arg(long)]
    antigravity: bool,
    /// Target Claude Code (`~/.claude.json` or `.mcp.json`).
    #[arg(long)]
    claude_code: bool,
    /// Target Claude Desktop (`claude_desktop_config.json`).
    #[arg(long)]
    claude_desktop: bool,
    /// Target Cursor (`mcp.json`).
    #[arg(long)]
    cursor: bool,
    /// Target Windsurf (`mcp_config.json`).
    #[arg(long)]
    windsurf: bool,
    /// Target Gemini CLI (`settings.json`).
    #[arg(long)]
    gemini: bool,
    /// Target VS Code / GitHub Copilot (`mcp.json` using `"servers"`).
    #[arg(long)]
    vscode: bool,
    /// Target `OpenAI` Codex (`config.toml`).
    #[arg(long)]
    codex: bool,
    /// Write project-local config under DIR (defaults to `.`).
    #[arg(long, value_name = "DIR", num_args = 0..=1, default_missing_value = ".")]
    project: Option<PathBuf>,
    /// Override binary path written to client configs.
    #[arg(long)]
    bin: Option<PathBuf>,
    /// MCP server entry key name.
    #[arg(long, default_value = "git-cause")]
    name: String,
    /// Include `--allow-exec` in installed server args.
    #[arg(long)]
    allow_exec: bool,
    /// Preview changes without touching disk.
    #[arg(long)]
    dry_run: bool,
    /// Emit compact single-line JSON output.
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SaveConfidenceGate {
    Low,
    Medium,
    High,
}

impl SaveConfidenceGate {
    const fn into_confidence(self) -> Confidence {
        match self {
            Self::Low => Confidence::Low,
            Self::Medium => Confidence::Medium,
            Self::High => Confidence::High,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SaveTierGate {
    HeuristicLow,
    HeuristicMedium,
    LlmAdjudicated,
    DeterministicHigh,
    VerifiedRevert,
    VerifiedBisect,
    VerifiedBisectRevert,
}

impl SaveTierGate {
    const fn into_tier(self) -> EvidenceTier {
        match self {
            Self::HeuristicLow => EvidenceTier::HeuristicLow,
            Self::HeuristicMedium => EvidenceTier::HeuristicMedium,
            Self::LlmAdjudicated => EvidenceTier::LlmAdjudicated,
            Self::DeterministicHigh => EvidenceTier::DeterministicHigh,
            Self::VerifiedRevert => EvidenceTier::VerifiedRevert,
            Self::VerifiedBisect => EvidenceTier::VerifiedBisect,
            Self::VerifiedBisectRevert => EvidenceTier::VerifiedBisectRevert,
        }
    }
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
#[allow(clippy::struct_excessive_bools)]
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
    /// Maximum top deterministic candidates to revert-test (used with `--repro`).
    #[arg(long, default_value_t = 5)]
    verify_top: usize,
    /// LLM adjudication flags.
    #[command(flatten)]
    llm: AdjudicateArgs,
    /// Persist the final causal verdict as a git note in `refs/notes/cause`.
    #[arg(long)]
    save_note: bool,
    /// Minimum confidence required to persist a causal note.
    #[arg(long, value_enum, requires = "save_note")]
    min_confidence: Option<SaveConfidenceGate>,
    /// Minimum monotonic evidence tier required to persist a causal note.
    #[arg(long, value_enum, requires = "save_note")]
    min_tier: Option<SaveTierGate>,
    /// Require worktree repro verification (revert and/or bisect) before saving a note.
    #[arg(long, requires = "save_note")]
    require_verified: bool,
}

#[derive(Debug, Args)]
struct AdjudicateArgs {
    /// Run BYO-key or local-CLI LLM adjudication over the surviving candidates.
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

fn run_analyze(
    opts: AnalyzeArgs,
    config: &CandidateConfig,
    quiet: bool,
    out: &mut impl Write,
) -> Result<u8> {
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
        // to a warning so the deterministic report is never lost.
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
        match evaluate_save_note_gate(
            &report,
            opts.min_confidence.map(SaveConfidenceGate::into_confidence),
            opts.min_tier.map(SaveTierGate::into_tier),
            opts.require_verified,
        ) {
            Ok(_) => Some(save_causal_note(&git, &report)?),
            Err(warn) => {
                if !report.warnings.contains(&warn) {
                    report.warnings.push(warn);
                }
                None
            }
        }
    } else {
        None
    };
    write_cause_report(out, &report, opts.top, opts.explain, opts.json)?;
    if !opts.json
        && !quiet
        && let Some(note) = saved
    {
        writeln!(
            out,
            "\nSaved note : refs/notes/cause on {}",
            note.fix_commit.short()
        )?;
    }
    Ok(if report.confidence == Confidence::Abstain {
        3
    } else {
        0
    })
}

/// Parses CLI arguments and writes command output to `out`.
///
/// Returns the process exit code: `0` on success, `3` when the command succeeded
/// but produced no attribution/result (abstain, empty history, missing note).
///
/// # Errors
///
/// Returns [`CauseError`] on invalid arguments, git errors, or formatting errors.
pub fn run(cli: Cli, out: &mut impl Write) -> Result<u8> {
    let config = CandidateConfig::default();
    let quiet = cli.quiet;
    match cli.command {
        Commands::Analyze(opts) => run_analyze(opts, &config, quiet, out),
        Commands::Blame {
            target,
            rev,
            repo,
            trace,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let report = blame_line_cause(&git, &rev, &target, trace, &config)?;
            write_blame_cause_report(out, &report, json)?;
            Ok(if report.defect_commit.is_none() { 3 } else { 0 })
        }
        Commands::Check {
            range,
            repo,
            trace,
            fail_on,
            json,
        } => {
            let git = CachingGit::new(CliGit::discover(&repo)?);
            let report = check_diff_risk(&git, &range, trace, &config)?;
            write_check_report(out, &report, json)?;
            let exceeded = fail_on.is_some_and(|t| report.overall_risk >= t.into_risk_level());
            Ok(if exceeded { 4 } else { 0 })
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
            write_file_history_report(out, &report, json)?;
            Ok(if report.entries.is_empty() { 3 } else { 0 })
        }
        Commands::Notes { action } => match action {
            NotesAction::List { repo, rev, json } => {
                let git = CachingGit::new(CliGit::discover(&repo)?);
                let graph = load_reconciled_graph(&git, &rev, 500)?;
                write_notes_list(out, graph.notes(), json)?;
                Ok(if graph.notes().is_empty() { 3 } else { 0 })
            }
            NotesAction::Show { rev, repo, json } => {
                let git = CachingGit::new(CliGit::discover(&repo)?);
                let commit = git.resolve_commit(&rev)?;
                let note = load_causal_note(&git, &commit)?;
                write_note_show(out, note.as_ref(), json)?;
                Ok(if note.is_some() { 0 } else { 3 })
            }
        },
        Commands::Schema { json } => write_contract(out, &schema_document(), json),
        Commands::Capabilities { json } => write_contract(out, &capabilities_document(), json),
        Commands::Verify {
            repro,
            bad,
            good,
            repo,
            timeout,
            json,
        } => run_verify_cmd(&repro, &bad, good, &repo, timeout, json, out),
        Commands::Bench {
            repo,
            manifest,
            max_cases,
            fixes_only,
            diagnose,
            timeout,
            llm,
            json,
        } => run_bench_cmd(
            &repo, manifest, max_cases, fixes_only, diagnose, timeout, llm, &config, json, out,
        ),
        Commands::Symbols {
            file,
            rev,
            repo,
            json,
        } => run_symbols_cmd(&file, &rev, &repo, json, out),
        Commands::Mcp(args) => run_mcp_cmd(args, out),
    }
}

fn run_mcp_cmd(args: McpArgs, out: &mut impl Write) -> Result<u8> {
    match args.action {
        None => {
            let mut stdin = std::io::stdin().lock();
            run_stdio_server(&mut stdin, out, &McpServeOptions::default())?;
            Ok(0)
        }
        Some(McpAction::Serve { repo, allow_exec }) => {
            let mut stdin = std::io::stdin().lock();
            run_stdio_server(
                &mut stdin,
                out,
                &McpServeOptions {
                    default_repo: repo,
                    allow_exec,
                },
            )?;
            Ok(0)
        }
        Some(McpAction::Install(sub)) => run_mcp_client_cmd(InstallAction::Install, sub, out),
        Some(McpAction::Uninstall(sub)) => run_mcp_client_cmd(InstallAction::Uninstall, sub, out),
        Some(McpAction::Status(sub)) => run_mcp_client_cmd(InstallAction::Status, sub, out),
    }
}

fn run_mcp_client_cmd(
    action: InstallAction,
    sub: McpClientArgs,
    out: &mut impl Write,
) -> Result<u8> {
    let scope = sub
        .project
        .map_or(InstallScope::Global, InstallScope::Project);
    let opts = McpInstallOptions {
        scope,
        clients: ClientSelection {
            all: sub.all,
            antigravity: sub.antigravity,
            claude_code: sub.claude_code,
            claude_desktop: sub.claude_desktop,
            cursor: sub.cursor,
            windsurf: sub.windsurf,
            gemini: sub.gemini,
            vscode: sub.vscode,
            codex: sub.codex,
        },
        bin: sub.bin,
        server_name: sub.name,
        allow_exec: sub.allow_exec,
        dry_run: sub.dry_run,
    };
    let report = run_install_action(action, &opts)?;
    write_install_report(out, &report, sub.json)?;
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn run_bench_cmd(
    repo: &Path,
    manifest: Option<PathBuf>,
    max_cases: usize,
    fixes_only: bool,
    diagnose: bool,
    timeout: u64,
    llm: AdjudicateArgs,
    config: &CandidateConfig,
    json: bool,
    out: &mut impl Write,
) -> Result<u8> {
    let cli_git = CliGit::discover(repo)?;
    let repo_root = cli_git.repo_root().to_path_buf();
    let git = CachingGit::new(cli_git);
    let cases = match manifest {
        Some(path) => load_manifest(&path)?,
        None => mine_benchmark_cases_filtered(&git, max_cases, fixes_only)?,
    };
    let adj_cfg = llm.adjudicate.then(|| AdjudicateConfig {
        provider: llm.provider,
        model: llm.model,
        api_base: llm.api_base,
        max_candidates: llm.adjudicate_top,
        timeout: Duration::from_secs(timeout),
        fetch_pr: llm.fetch_pr,
        failure_context: llm.failure,
    });
    let report = evaluate_benchmark_with_options(
        &git,
        &repo_root,
        &cases,
        config,
        adj_cfg.as_ref(),
        diagnose,
    )?;
    write_eval_report(out, &report, json)?;
    Ok(0)
}

fn run_verify_cmd(
    repro_cmd: &str,
    bad: &str,
    good: Option<String>,
    repo: &Path,
    timeout: u64,
    json: bool,
    out: &mut impl Write,
) -> Result<u8> {
    let cli_git = CliGit::discover(repo)?;
    let repo_root = cli_git.repo_root().to_path_buf();
    let git = CachingGit::new(cli_git);
    let runner = ShellReproRunner::new(repro_cmd, Duration::from_secs(timeout));
    let verify_cfg = VerifyConfig {
        timeout: Duration::from_secs(timeout),
        good_rev: good,
        ..VerifyConfig::default()
    };
    let report = verify_standalone(&git, &repo_root, bad, &runner, &verify_cfg)?;
    write_verification_report(out, &report, json)?;
    Ok(0)
}

fn run_symbols_cmd(
    file: &str,
    rev: &str,
    repo: &Path,
    json: bool,
    out: &mut impl Write,
) -> Result<u8> {
    let git = CliGit::discover(repo)?;
    let commit = git.resolve_commit(rev)?;
    let path = RepoPath::parse(file)?;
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
    let lang = resolve_language(&path, &blob).ok_or_else(|| CauseError::ParseError {
        context: "symbols",
        detail: format!("unsupported language for path '{}'", path.as_str()),
    })?;
    let symbols = extract_symbols(&blob, lang)?;
    write_symbols(out, &symbols, json)?;
    Ok(0)
}

fn write_contract(out: &mut impl Write, doc: &serde_json::Value, json: bool) -> Result<u8> {
    if json {
        serde_json::to_writer(&mut *out, doc)?;
        writeln!(out)?;
    } else {
        writeln!(out, "{}", serde_json::to_string_pretty(doc)?)?;
    }
    Ok(0)
}
