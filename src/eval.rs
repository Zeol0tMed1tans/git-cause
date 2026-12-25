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
    /// Optional security label metadata (e.g. `cve`, `security_keyword`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_label: Option<String>,
    /// Optional benchmark label provenance (e.g. `developer_sha`, `manual`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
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
    /// Optional security label metadata propagated from the benchmark case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_label: Option<String>,
    /// Optional label provenance propagated from the benchmark case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `true` if the fix only added lines (no deletions).
    pub is_pure_addition: bool,
    /// `true` if every relevant substantive hunk only deleted lines (no additions).
    #[serde(default)]
    pub is_delete_only: bool,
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

/// Aggregate metrics for a named benchmark slice with deterministic bootstrap 95% CI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SliceMetrics {
    /// Total cases in this slice.
    pub total: usize,
    /// Cases where `git-cause` ranked an expected cause #1.
    pub top1_hits: usize,
    /// Cases where `git-cause` ranked an expected cause within top 3.
    pub top3_hits: usize,
    /// Cases where `git-cause` ranked an expected cause within top 5.
    pub top5_hits: usize,
    /// Mean reciprocal rank for `git-cause`.
    pub mrr: f64,
    /// Number of cases where `git-cause` abstained.
    pub abstentions: usize,
    /// Number of cases where no expected cause entered the candidate list.
    pub absent_from_candidates: usize,
    /// Cases where plain `git blame` ranked an expected cause #1.
    pub blame_top1_hits: usize,
    /// Mean reciprocal rank for plain `git blame`.
    pub blame_mrr: f64,
    /// Lower bound of the deterministic 2,000-resample bootstrap 95% CI for Top-1 rate.
    pub top1_ci95_low: f64,
    /// Upper bound of the deterministic 2,000-resample bootstrap 95% CI for Top-1 rate.
    pub top1_ci95_high: f64,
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
    /// Per-slice aggregate metrics keyed by diff shape (`add_only`, `mixed`, `delete_only`),
    /// `label:<security_label>`, and `source:<source>`.
    #[serde(default)]
    pub slices: BTreeMap<String, SliceMetrics>,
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
            security_label: None,
            source: Some("developer_sha".to_owned()),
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

/// Evaluates `git-cause` with optional adjudication and optional per-case diagnostics.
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
    let mut outcomes = OutcomeCounts::default();
    let mut abstain_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let started = Instant::now();

    for case in cases {
        let eval = evaluate_single_case(
            repo,
            case,
            config,
            adjudicate,
            resolved_llm.as_ref(),
            transport,
            &pr_ctx,
            diagnose,
            &mut cause_acc,
            &mut blame_acc,
            &mut abstain_reasons,
        )?;
        outcomes.record(eval.outcome);
        evals.push(eval);
    }

    let slices = compute_slices(&evals);
    Ok(EvalReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        git_cause: cause_acc.finish(),
        plain_blame: blame_acc.finish(),
        cause_wins: outcomes.cause_wins,
        blame_wins: outcomes.blame_wins,
        ties_hit: outcomes.ties_hit,
        ties_miss: outcomes.ties_miss,
        abstain_reasons,
        slices,
        total_elapsed_ms: duration_to_ms(started.elapsed()),
        cases: evals,
    })
}

#[derive(Default)]
struct OutcomeCounts {
    cause_wins: usize,
    blame_wins: usize,
    ties_hit: usize,
    ties_miss: usize,
}

impl OutcomeCounts {
    const fn record(&mut self, outcome: CaseOutcome) {
        match outcome {
            CaseOutcome::CauseWin => self.cause_wins += 1,
            CaseOutcome::BlameWin => self.blame_wins += 1,
            CaseOutcome::TieHit => self.ties_hit += 1,
            CaseOutcome::TieMiss => self.ties_miss += 1,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_single_case(
    repo: &impl GitRepo,
    case: &BenchmarkCase,
    config: &CandidateConfig,
    adjudicate: Option<&AdjudicateConfig>,
    resolved_llm: Option<&(crate::adjudicate::ResolvedProvider, Option<String>)>,
    transport: CurlHttpTransport,
    pr_ctx: &GhPrContext,
    diagnose: bool,
    cause_acc: &mut MetricsAccumulator,
    blame_acc: &mut MetricsAccumulator,
    abstain_reasons: &mut BTreeMap<String, usize>,
) -> Result<CaseEval> {
    let case_start = Instant::now();
    let cause_report = run_case_analysis(
        repo,
        &case.fix_commit,
        config,
        adjudicate,
        resolved_llm,
        transport,
        pr_ctx,
    )?;
    let blame_report = baseline_blame(repo, case.fix_commit.as_str())?;
    let elapsed_ms = duration_to_ms(case_start.elapsed());
    let is_pure_add = cause_report.fix_profile.pure_addition_only;
    let is_delete_only = cause_report.fix_profile.delete_only;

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

    let outcome = match (
        cause_rank == Some(1) && !cause_abstained,
        blame_rank == Some(1),
    ) {
        (true, false) => CaseOutcome::CauseWin,
        (false, true) => CaseOutcome::BlameWin,
        (true, true) => CaseOutcome::TieHit,
        (false, false) => CaseOutcome::TieMiss,
    };

    let diagnostics =
        diagnose.then(|| build_case_diagnostics(&cause_report, &case.expected_causes));
    Ok(CaseEval {
        id: case.id.clone(),
        fix_commit: case.fix_commit.clone(),
        expected_causes: case.expected_causes.clone(),
        category: case.category.clone(),
        security_label: case.security_label.clone(),
        source: case.source.clone(),
        is_pure_addition: is_pure_add,
        is_delete_only,
        cause_confidence: cause_report.confidence,
        cause_abstain_reason: cause_report.abstain_reason,
        cause_rank,
        cause_top3: cause_ids.into_iter().take(3).collect(),
        blame_rank,
        blame_top3: blame_report.candidates.into_iter().take(3).collect(),
        outcome,
        elapsed_ms,
        diagnostics,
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

/// Computes per-slice aggregate metrics with deterministic bootstrap 95% CIs.
#[must_use]
pub fn compute_slices(cases: &[CaseEval]) -> BTreeMap<String, SliceMetrics> {
    let mut grouped: BTreeMap<String, Vec<&CaseEval>> = BTreeMap::new();
    for case in cases {
        let shape = if case.is_pure_addition {
            "add_only"
        } else if case.is_delete_only {
            "delete_only"
        } else {
            "mixed"
        };
        grouped.entry(shape.to_owned()).or_default().push(case);
        if let Some(ref label) = case.security_label {
            grouped
                .entry(format!("label:{label}"))
                .or_default()
                .push(case);
        }
        if let Some(ref src) = case.source {
            grouped
                .entry(format!("source:{src}"))
                .or_default()
                .push(case);
        }
    }

    grouped
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(key, items)| {
            let metrics = summarize_slice(&key, &items);
            (key, metrics)
        })
        .collect()
}

fn summarize_slice(key: &str, items: &[&CaseEval]) -> SliceMetrics {
    let total = items.len();
    let mut top1_hits = 0usize;
    let mut top3_hits = 0usize;
    let mut top5_hits = 0usize;
    let mut abstentions = 0usize;
    let mut absent_from_candidates = 0usize;
    let mut blame_top1_hits = 0usize;
    let mut rr_sum = 0.0_f64;
    let mut blame_rr_sum = 0.0_f64;
    let mut top1_outcomes = Vec::with_capacity(total);

    for case in items {
        let abstained = case.cause_confidence == Confidence::Abstain;
        if abstained {
            abstentions += 1;
        }
        let hit_top1 = !abstained && case.cause_rank == Some(1);
        top1_outcomes.push(hit_top1);
        if let Some(r) = case.cause_rank {
            if !abstained {
                if r == 1 {
                    top1_hits += 1;
                }
                if r <= 3 {
                    top3_hits += 1;
                }
                if r <= 5 {
                    top5_hits += 1;
                }
                rr_sum += 1.0 / usize_to_f64(r);
            }
        } else {
            absent_from_candidates += 1;
        }
        if let Some(br) = case.blame_rank {
            if br == 1 {
                blame_top1_hits += 1;
            }
            blame_rr_sum += 1.0 / usize_to_f64(br);
        }
    }

    let denom = usize_to_f64(total);
    let (top1_ci95_low, top1_ci95_high) = bootstrap_rate_ci95(key, &top1_outcomes);
    SliceMetrics {
        total,
        top1_hits,
        top3_hits,
        top5_hits,
        mrr: if total == 0 { 0.0 } else { rr_sum / denom },
        abstentions,
        absent_from_candidates,
        blame_top1_hits,
        blame_mrr: if total == 0 {
            0.0
        } else {
            blame_rr_sum / denom
        },
        top1_ci95_low,
        top1_ci95_high,
    }
}

fn bootstrap_rate_ci95(slice_key: &str, outcomes: &[bool]) -> (f64, f64) {
    const RESAMPLES: usize = 2_000;
    const SEED_BASE: u64 = 0x9E37_79B9_7F4A_7C15;
    let n = outcomes.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let n_u64 = u64::try_from(n).unwrap_or(u64::MAX);
    let denom = usize_to_f64(n);
    let mut state = SEED_BASE ^ fnv1a_64(slice_key.as_bytes());
    let mut rates = Vec::with_capacity(RESAMPLES);
    for _ in 0..RESAMPLES {
        let mut hits = 0usize;
        for _ in 0..n {
            let draw = splitmix64_next(&mut state);
            let idx_u64 = draw % n_u64;
            let idx = usize::try_from(idx_u64).unwrap_or(0);
            if outcomes.get(idx).copied().unwrap_or(false) {
                hits += 1;
            }
        }
        rates.push(usize_to_f64(hits) / denom);
    }
    rates.sort_by(f64::total_cmp);
    let low = rates.get(50).copied().unwrap_or(0.0);
    let high = rates.get(1_949).copied().unwrap_or(1.0);
    (low, high)
}

const fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_case(
        id: &str,
        fix: &CommitId,
        cause: &CommitId,
        flags: (bool, bool),
        meta: (Option<&str>, Option<&str>),
        ranks: (Option<usize>, Option<usize>),
        conf: Confidence,
    ) -> CaseEval {
        CaseEval {
            id: id.to_owned(),
            fix_commit: fix.clone(),
            expected_causes: vec![cause.clone()],
            category: None,
            security_label: meta.0.map(str::to_owned),
            source: meta.1.map(str::to_owned),
            is_pure_addition: flags.0,
            is_delete_only: flags.1,
            cause_confidence: conf,
            cause_abstain_reason: None,
            cause_rank: ranks.0,
            cause_top3: Vec::new(),
            blame_rank: ranks.1,
            blame_top3: Vec::new(),
            outcome: CaseOutcome::TieMiss,
            elapsed_ms: 0,
            diagnostics: None,
        }
    }

    fn require_slice<'a>(
        slices: &'a BTreeMap<String, SliceMetrics>,
        key: &str,
    ) -> Result<&'a SliceMetrics> {
        slices
            .get(key)
            .ok_or_else(|| crate::error::CauseError::ParseError {
                context: "test",
                detail: format!("missing {key} slice"),
            })
    }

    #[test]
    fn slice_metrics_and_bootstrap_ci_are_deterministic() -> Result<()> {
        let fix = CommitId::parse(&format!("{:040x}", 1))?;
        let cause = CommitId::parse(&format!("{:040x}", 2))?;
        let cases = vec![
            make_synthetic_case(
                "c1",
                &fix,
                &cause,
                (true, false),
                (Some("cve"), Some("developer_sha")),
                (Some(1), None),
                Confidence::High,
            ),
            make_synthetic_case(
                "c2",
                &fix,
                &cause,
                (true, false),
                (Some("security_keyword"), Some("developer_sha")),
                (Some(2), None),
                Confidence::Medium,
            ),
            make_synthetic_case(
                "c3",
                &fix,
                &cause,
                (false, true),
                (Some("cve"), Some("manual")),
                (None, Some(1)),
                Confidence::Low,
            ),
            make_synthetic_case(
                "c4",
                &fix,
                &cause,
                (false, false),
                (Some("security_keyword"), Some("developer_sha")),
                (Some(1), Some(1)),
                Confidence::High,
            ),
            make_synthetic_case(
                "c5",
                &fix,
                &cause,
                (false, false),
                (None, Some("developer_sha")),
                (Some(4), Some(3)),
                Confidence::Abstain,
            ),
        ];

        let first = compute_slices(&cases);
        let second = compute_slices(&cases);
        assert_eq!(first, second);

        let add = require_slice(&first, "add_only")?;
        assert_eq!(
            (add.total, add.top1_hits, add.top3_hits, add.blame_top1_hits),
            (2, 1, 2, 0)
        );
        assert!((add.mrr - 0.75).abs() < 1e-9);
        assert!(0.0 <= add.top1_ci95_low && add.top1_ci95_low <= 0.5);
        assert!(0.5 <= add.top1_ci95_high && add.top1_ci95_high <= 1.0);

        let del = require_slice(&first, "delete_only")?;
        assert_eq!(
            (del.total, del.absent_from_candidates, del.blame_top1_hits),
            (1, 1, 1)
        );

        let mixed = require_slice(&first, "mixed")?;
        assert_eq!(
            (
                mixed.total,
                mixed.top1_hits,
                mixed.abstentions,
                mixed.top5_hits
            ),
            (2, 1, 1, 1)
        );

        let cve = require_slice(&first, "label:cve")?;
        assert_eq!((cve.total, cve.top1_hits), (2, 1));
        assert_eq!(require_slice(&first, "source:manual")?.total, 1);
        Ok(())
    }
}
