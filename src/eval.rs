//! Real-repo (`Fixes:` / revert trailer) and manifest-driven evaluation harness.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::baseline::baseline_blame;
use crate::candidates::CandidateConfig;
use crate::error::Result;
use crate::git::GitRepo;
use crate::metadata::extract_fixes_targets;
use crate::ranking::analyze_commit;
use crate::types::{CommitId, Confidence};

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

/// Per-case comparison between `git-cause` and plain `git blame`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Individual case results.
    pub cases: Vec<CaseEval>,
}

/// Mines benchmark cases from `Fixes:` and `This reverts commit` trailers in git history.
///
/// Verifies every mined cause commit resolves cleanly and is strictly an ancestor
/// of the fix commit's first parent.
///
/// # Errors
///
/// Propagates git subprocess errors.
pub fn mine_benchmark_cases(repo: &impl GitRepo, max_cases: usize) -> Result<Vec<BenchmarkCase>> {
    let metas =
        repo.list_commits_with_grep("Fixes:|This reverts commit ", max_cases.saturating_mul(3))?;
    let mut cases = Vec::new();

    for meta in metas {
        if cases.len() >= max_cases {
            break;
        }
        let Some(first_parent) = meta.parents.first() else {
            continue;
        };
        let raw_targets = extract_fixes_targets(&meta);
        if raw_targets.is_empty() {
            continue;
        }
        let mut expected_causes = Vec::new();
        for target in raw_targets {
            if let Ok(resolved) = repo.resolve_commit(&target)
                && resolved != meta.id
                && repo.is_ancestor(&resolved, first_parent)?
                && !expected_causes.contains(&resolved)
            {
                expected_causes.push(resolved);
            }
        }
        if expected_causes.is_empty() {
            continue;
        }
        let id = format!("mined-{}", meta.id.short());
        cases.push(BenchmarkCase {
            id,
            fix_commit: meta.id,
            expected_causes,
            category: Some("fixes_trailer".to_owned()),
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
    let mut cause_acc = MetricsAccumulator::default();
    let mut blame_acc = MetricsAccumulator::default();
    let mut evals = Vec::with_capacity(cases.len());

    for case in cases {
        let cause_report = analyze_commit(repo, case.fix_commit.as_str(), config)?;
        let blame_report = baseline_blame(repo, case.fix_commit.as_str())?;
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
            (true, false) => CaseOutcome::CauseWin,
            (false, true) => CaseOutcome::BlameWin,
            (true, true) => CaseOutcome::TieHit,
            (false, false) => CaseOutcome::TieMiss,
        };

        evals.push(CaseEval {
            id: case.id.clone(),
            fix_commit: case.fix_commit.clone(),
            expected_causes: case.expected_causes.clone(),
            category: case.category.clone(),
            is_pure_addition: is_pure_add,
            cause_confidence: cause_report.confidence,
            cause_rank,
            cause_top3: cause_ids.into_iter().take(3).collect(),
            blame_rank,
            blame_top3: blame_report.candidates.into_iter().take(3).collect(),
            outcome,
        });
    }

    Ok(EvalReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        git_cause: cause_acc.finish(),
        plain_blame: blame_acc.finish(),
        cases: evals,
    })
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
