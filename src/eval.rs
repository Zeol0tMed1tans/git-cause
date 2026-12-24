//! Real-repo (`Fixes:` / revert trailer) and manifest-driven evaluation harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::adjudicate::{
    AdjudicateConfig, CurlHttpTransport, GhPrContext, adjudicate_with_transport,
    resolve_provider_and_key,
};
use crate::baseline::baseline_blame;
use crate::candidates::CandidateConfig;
use crate::error::Result;
use crate::git::GitRepo;
use crate::metadata::{MinedTrailerKind, extract_fixes_targets_classified};
use crate::ranking::{analyze_commit, apply_adjudication};
use crate::types::{AbstainReason, CommitId, Confidence};

/// A single labeled benchmark case pairing a fix commit with its known causal commit(s).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkCase {
    /// Human-readable identifier.
    pub id: String,
    /// Fix commit to analyze.
    pub fix_commit: CommitId,
    /// Ground-truth bug-introducing commit(s).
    pub expected_causes: Vec<CommitId>,
    /// Optional scenario category (e.g. `pure_addition`, `reformat`, `fixes_trailer`).
    #[serde(default)]
    pub category: Option<String>,
    /// Optional short description.
    #[serde(default)]
    pub description: Option<String>,
}

/// Aggregate accuracy metrics for a single attribution method.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MethodMetrics {
    /// Total evaluated cases.
    pub total: usize,
    /// Cases where an expected cause ranked #1.
    pub top1_hits: usize,
    /// Cases where an expected cause ranked within top 3.
    pub top3_hits: usize,
    /// Cases where an expected cause ranked within top 5.
    pub top5_hits: usize,
    /// Mean reciprocal rank across all cases.
    pub mrr: f64,
    /// Number of cases where the method abstained (or returned 0 candidates).
    pub abstentions: usize,
    /// Top-1 precision restricted to non-abstaining cases.
    pub selective_top1_precision: f64,
    /// Total pure-addition fix cases.
    pub pure_addition_total: usize,
    /// Pure-addition cases hit at Top-1.
    pub pure_addition_top1_hits: usize,
    /// Average number of candidate commits returned per case.
    pub avg_candidates: f64,
}

/// Head-to-head outcome category for one benchmark case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseOutcome {
    /// `git-cause` hit Top-1 while plain `git blame` missed.
    CauseWin,
    /// Plain `git blame` hit Top-1 while `git-cause` missed.
    BlameWin,
    /// Both hit Top-1.
    TieHit,
    /// Neither hit Top-1.
    TieMiss,
}

/// Optional opt-in per-case ranking diagnostics emitted by `git-cause bench --diagnose`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseDiagnostics {
    /// Total candidates ranked by `git-cause`.
    pub candidate_count: usize,
    /// Score of the top-1 candidate, if any.
    pub top1_score: Option<f64>,
    /// Score breakdown of the top-1 candidate.
    pub top1_breakdown: Vec<crate::ranking::ScoreComponent>,
    /// Score of the first matching expected cause candidate, if present.
    pub expected_cause_score: Option<f64>,
    /// Score breakdown of the first matching expected cause candidate, if present.
    pub expected_cause_breakdown: Vec<crate::ranking::ScoreComponent>,
}

/// Per-case comparison between `git-cause` and plain `git blame`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseEval {
    /// Case identifier.
    pub id: String,
    /// Fix commit ID.
    pub fix_commit: CommitId,
    /// Ground-truth expected cause commit IDs.
    pub expected_causes: Vec<CommitId>,
    /// Optional scenario category.
    pub category: Option<String>,
    /// `true` if the fix only added lines (no deletions).
    pub is_pure_addition: bool,
    /// `git-cause` calibrated confidence tier.
    pub cause_confidence: Confidence,
    /// Abstention reason when `cause_confidence == Confidence::Abstain`.
    #[serde(default)]
    pub cause_abstain_reason: Option<AbstainReason>,
    /// 1-based rank of first matching cause in `git-cause` output, if found.
    pub cause_rank: Option<usize>,
    /// Top 3 candidates returned by `git-cause`.
    pub cause_top3: Vec<CommitId>,
    /// 1-based rank of first matching cause in plain `git blame`, if found.
    pub blame_rank: Option<usize>,
    /// Top 3 candidates returned by plain `git blame`.
    pub blame_top3: Vec<CommitId>,
    /// Head-to-head Top-1 outcome.
    pub outcome: CaseOutcome,
    /// Wall-clock evaluation time for this case in milliseconds.
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Optional diagnostic breakdown (populated only with `--diagnose`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<CaseDiagnostics>,
}

/// Complete evaluation report comparing `git-cause` against plain `git blame`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Metrics for `git-cause`.
    pub git_cause: MethodMetrics,
    /// Metrics for plain `git blame`.
    pub plain_blame: MethodMetrics,
    /// Cases where `git-cause` hit Top-1 and plain `git blame` missed.
    #[serde(default)]
    pub cause_wins: usize,
    /// Cases where plain `git blame` hit Top-1 and `git-cause` missed.
    #[serde(default)]
    pub blame_wins: usize,
    /// Cases where both hit Top-1.
    #[serde(default)]
    pub ties_hit: usize,
    /// Cases where neither hit Top-1.
    #[serde(default)]
    pub ties_miss: usize,
    /// Counts of `git-cause` abstentions keyed by snake-case [`AbstainReason`].
    #[serde(default)]
    pub abstain_reasons: BTreeMap<String, usize>,
    /// Total wall-clock benchmark time in milliseconds.
    #[serde(default)]
    pub total_elapsed_ms: u64,
    /// Individual case results.
    pub cases: Vec<CaseEval>,
}

/// Mines benchmark cases from `Fixes:` and `This reverts commit` trailers in git history.
///
/// Verifies every mined cause commit resolves cleanly and is strictly an ancestor
/// of the fix commit's first parent. Merge commits are skipped.
///
/// # Errors
///
/// Propagates git subprocess errors.
pub fn mine_benchmark_cases(repo: &impl GitRepo, max_cases: usize) -> Result<Vec<BenchmarkCase>> {
    mine_benchmark_cases_filtered(repo, max_cases, false)
}

const FIXES_SHA_GREP: &str = "Fixes:[[:space:]]*[^[:space:]#0-9a-f]*(commit[[:space:]]+[^[:space:]0-9a-f]*|https?://[^[:space:]]+/commit/)?[0-9a-f]{7,}";

/// Mines benchmark cases with optional filtering to `Fixes:` trailers only (excluding reverts).
///
/// Verifies every mined cause commit resolves cleanly and is strictly an ancestor
/// of the fix commit's single parent. Merge commits are skipped.
///
/// # Errors
///
/// Propagates git subprocess errors.
pub fn mine_benchmark_cases_filtered(
    repo: &impl GitRepo,
    max_cases: usize,
    fixes_only: bool,
) -> Result<Vec<BenchmarkCase>> {
    let combined_pattern;
    let pattern = if fixes_only {
        FIXES_SHA_GREP
    } else {
        combined_pattern = format!("{FIXES_SHA_GREP}|This reverts commit [0-9a-f]{{7,}}");
        &combined_pattern
    };
    let metas = repo.list_commits_with_grep(pattern, max_cases.saturating_mul(4))?;
    let mut cases = Vec::new();

    for meta in metas {
        if cases.len() >= max_cases {
            break;
        }
        // Skip root and merge commits so PR merges repeating `Fixes:` do not distort evaluation.
        if meta.parents.len() != 1 {
            continue;
        }
        let Some(first_parent) = meta.parents.first() else {
            continue;
        };
        let raw_targets = extract_fixes_targets_classified(&meta);
        if raw_targets.is_empty() {
            continue;
        }
        let mut expected_causes = Vec::new();
        let mut saw_fixes = false;
        for (target, kind) in raw_targets {
            if fixes_only && kind != MinedTrailerKind::Fixes {
                continue;
            }
            if let Ok(resolved) = repo.resolve_commit(&target)
                && resolved != meta.id
                && repo.is_ancestor(&resolved, first_parent)?
                && !expected_causes.contains(&resolved)
            {
                if kind == MinedTrailerKind::Fixes {
                    saw_fixes = true;
                }
                expected_causes.push(resolved);
            }
        }
        if expected_causes.is_empty() {
            continue;
        }
        let category = if saw_fixes {
            "fixes_trailer"
        } else {
            "revert_trailer"
        };
        let id = format!("mined-{}", meta.id.short());
        cases.push(BenchmarkCase {
            id,
            fix_commit: meta.id,
            expected_causes,
            category: Some(category.to_owned()),
            description: Some(meta.subject),
        });
    }

    Ok(cases)
}

/// Loads curated benchmark cases from a JSON manifest file.
///
/// # Errors
///
/// Returns I/O or JSON deserialization errors.
pub fn load_manifest(path: &Path) -> Result<Vec<BenchmarkCase>> {
    let raw = fs::read_to_string(path)?;
    let cases = serde_json::from_str::<Vec<BenchmarkCase>>(&raw)?;
    Ok(cases)
}

/// Evaluates `git-cause` and plain `git blame` across all supplied `cases`.
///
/// # Errors
///
/// Propagates analysis or git subprocess errors.
pub fn evaluate_benchmark(
    repo: &impl GitRepo,
    cases: &[BenchmarkCase],
    config: &CandidateConfig,
) -> Result<EvalReport> {
    evaluate_benchmark_with_adjudication(repo, Path::new("."), cases, config, None)
}

/// Evaluates `git-cause` (optionally fused with LLM adjudication) and plain
/// `git blame` across all supplied `cases`.
///
/// # Errors
///
/// Propagates provider configuration errors (checked once up front), analysis errors,
/// and git subprocess errors. Per-case LLM transport failures degrade to warnings so
/// long benchmark runs continue cleanly.
pub fn evaluate_benchmark_with_adjudication(
    repo: &impl GitRepo,
    repo_root: &Path,
    cases: &[BenchmarkCase],
    config: &CandidateConfig,
    adjudicate: Option<&AdjudicateConfig>,
) -> Result<EvalReport> {
    evaluate_benchmark_with_options(repo, repo_root, cases, config, adjudicate, false)
}

/// Evaluates `git-cause` with optional LLM adjudication and optional per-case diagnostics.
///
/// # Errors
///
/// Propagates provider configuration errors (checked once up front), analysis errors,
/// and git subprocess errors.
pub fn evaluate_benchmark_with_options(
    repo: &impl GitRepo,
    repo_root: &Path,
    cases: &[BenchmarkCase],
    config: &CandidateConfig,
    adjudicate: Option<&AdjudicateConfig>,
    diagnose: bool,
) -> Result<EvalReport> {
    let resolved_llm = adjudicate.map(resolve_provider_and_key).transpose()?;
    let transport = CurlHttpTransport;
    let pr_ctx = GhPrContext::new(repo_root);
    let mut cause_acc = MetricsAccumulator::default();
    let mut blame_acc = MetricsAccumulator::default();
    let mut evals = Vec::with_capacity(cases.len());
    let mut cause_wins = 0usize;
    let mut blame_wins = 0usize;
    let mut ties_hit = 0usize;
    let mut ties_miss = 0usize;
    let mut abstain_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let started = Instant::now();

    for case in cases {
        let case_start = Instant::now();
        let cause_report = run_case_analysis(
            repo,
            &case.fix_commit,
            config,
            adjudicate,
            resolved_llm.as_ref(),
            transport,
            &pr_ctx,
        )?;
        let blame_report = baseline_blame(repo, case.fix_commit.as_str())?;
        let elapsed_ms = duration_to_ms(case_start.elapsed());
        let is_pure_add = cause_report.fix_profile.pure_addition_only;

        let cause_ids: Vec<CommitId> = cause_report
            .candidates
            .iter()
            .map(|c| c.commit.clone())
            .collect();
        let cause_rank = first_match_rank(&cause_ids, &case.expected_causes);
        let blame_rank = first_match_rank(&blame_report.candidates, &case.expected_causes);

        let cause_abstained = cause_report.confidence == Confidence::Abstain;
        let blame_abstained = blame_report.candidates.is_empty();
        if cause_abstained {
            let key = abstain_reason_key(cause_report.abstain_reason);
            *abstain_reasons.entry(key.to_owned()).or_insert(0) += 1;
        }

        cause_acc.record(cause_rank, cause_abstained, is_pure_add, cause_ids.len());
        blame_acc.record(
            blame_rank,
            blame_abstained,
            is_pure_add,
            blame_report.candidate_count,
        );

        let cause_top1 = cause_rank == Some(1) && !cause_abstained;
        let blame_top1 = blame_rank == Some(1);
        let outcome = match (cause_top1, blame_top1) {
            (true, false) => {
                cause_wins += 1;
                CaseOutcome::CauseWin
            }
            (false, true) => {
                blame_wins += 1;
                CaseOutcome::BlameWin
            }
            (true, true) => {
                ties_hit += 1;
                CaseOutcome::TieHit
            }
            (false, false) => {
                ties_miss += 1;
                CaseOutcome::TieMiss
            }
        };

        let diagnostics =
            diagnose.then(|| build_case_diagnostics(&cause_report, &case.expected_causes));
        evals.push(CaseEval {
            id: case.id.clone(),
            fix_commit: case.fix_commit.clone(),
            expected_causes: case.expected_causes.clone(),
            category: case.category.clone(),
            is_pure_addition: is_pure_add,
            cause_confidence: cause_report.confidence,
            cause_abstain_reason: cause_report.abstain_reason,
            cause_rank,
            cause_top3: cause_ids.into_iter().take(3).collect(),
            blame_rank,
            blame_top3: blame_report.candidates.into_iter().take(3).collect(),
            outcome,
            elapsed_ms,
            diagnostics,
        });
    }

    Ok(EvalReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        git_cause: cause_acc.finish(),
        plain_blame: blame_acc.finish(),
        cause_wins,
        blame_wins,
        ties_hit,
        ties_miss,
        abstain_reasons,
        total_elapsed_ms: duration_to_ms(started.elapsed()),
        cases: evals,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_case_analysis(
    repo: &impl GitRepo,
    fix_commit: &CommitId,
    config: &CandidateConfig,
    adjudicate: Option<&AdjudicateConfig>,
    resolved_llm: Option<&(crate::adjudicate::ResolvedProvider, Option<String>)>,
    transport: CurlHttpTransport,
    pr_ctx: &GhPrContext,
) -> Result<crate::ranking::CauseReport> {
    let mut cause_report = analyze_commit(repo, fix_commit.as_str(), config)?;
    if let (Some(adj_cfg), Some((provider, api_key))) = (adjudicate, resolved_llm)
        && cause_report.confidence != Confidence::Abstain
    {
        let pr_opt = if adj_cfg.fetch_pr { Some(pr_ctx) } else { None };
        match adjudicate_with_transport(
            repo,
            &cause_report,
            adj_cfg,
            *provider,
            api_key.as_deref(),
            &transport,
            pr_opt,
        ) {
            Ok(adj) => cause_report = apply_adjudication(cause_report, adj),
            Err(err) => {
                let warn = format!("LLM adjudication failed: {err}");
                if !cause_report.warnings.contains(&warn) {
                    cause_report.warnings.push(warn);
                }
            }
        }
    }
    Ok(cause_report)
}

fn build_case_diagnostics(
    report: &crate::ranking::CauseReport,
    expected_causes: &[CommitId],
) -> CaseDiagnostics {
    let top1 = report.candidates.first();
    let expected = report
        .candidates
        .iter()
        .find(|cand| expected_causes.contains(&cand.commit));
    CaseDiagnostics {
        candidate_count: report.candidates.len(),
        top1_score: top1.map(|c| c.score.get()),
        top1_breakdown: top1.map(|c| c.breakdown.clone()).unwrap_or_default(),
        expected_cause_score: expected.map(|c| c.score.get()),
        expected_cause_breakdown: expected.map(|c| c.breakdown.clone()).unwrap_or_default(),
    }
}

const fn abstain_reason_key(reason: Option<AbstainReason>) -> &'static str {
    match reason {
        Some(AbstainReason::RootCommit) => "root_commit",
        Some(AbstainReason::NoSubstantiveDiff) => "no_substantive_diff",
        Some(AbstainReason::NoCandidates) => "no_candidates",
        Some(AbstainReason::OnlyCosmeticCandidates) => "only_cosmetic_candidates",
        None => "unspecified",
    }
}

fn duration_to_ms(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn first_match_rank(candidates: &[CommitId], expected: &[CommitId]) -> Option<usize> {
    candidates
        .iter()
        .position(|c| expected.contains(c))
        .map(|idx| idx + 1)
}

#[derive(Default)]
struct MetricsAccumulator {
    total: usize,
    top1_hits: usize,
    top3_hits: usize,
    top5_hits: usize,
    reciprocal_rank_sum: f64,
    abstentions: usize,
    answered: usize,
    answered_top1_hits: usize,
    pure_addition_total: usize,
    pure_addition_top1_hits: usize,
    candidate_sum: usize,
}

impl MetricsAccumulator {
    fn record(
        &mut self,
        rank: Option<usize>,
        abstained: bool,
        is_pure_addition: bool,
        candidate_count: usize,
    ) {
        self.total += 1;
        self.candidate_sum += candidate_count;
        if is_pure_addition {
            self.pure_addition_total += 1;
        }
        if abstained {
            self.abstentions += 1;
            return;
        }
        self.answered += 1;
        if let Some(r) = rank {
            if r == 1 {
                self.top1_hits += 1;
                self.answered_top1_hits += 1;
                if is_pure_addition {
                    self.pure_addition_top1_hits += 1;
                }
            }
            if r <= 3 {
                self.top3_hits += 1;
            }
            if r <= 5 {
                self.top5_hits += 1;
            }
            self.reciprocal_rank_sum += 1.0 / usize_to_f64(r);
        }
    }

    fn finish(self) -> MethodMetrics {
        let mrr = if self.total == 0 {
            0.0
        } else {
            self.reciprocal_rank_sum / usize_to_f64(self.total)
        };
        let selective_top1_precision = if self.answered == 0 {
            0.0
        } else {
            usize_to_f64(self.answered_top1_hits) / usize_to_f64(self.answered)
        };
        let avg_candidates = if self.total == 0 {
            0.0
        } else {
            usize_to_f64(self.candidate_sum) / usize_to_f64(self.total)
        };
        MethodMetrics {
            total: self.total,
            top1_hits: self.top1_hits,
            top3_hits: self.top3_hits,
            top5_hits: self.top5_hits,
            mrr,
            abstentions: self.abstentions,
            selective_top1_precision,
            pure_addition_total: self.pure_addition_total,
            pure_addition_top1_hits: self.pure_addition_top1_hits,
            avg_candidates,
        }
    }
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}
