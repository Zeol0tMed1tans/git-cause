//! Deterministic scoring, score breakdowns, confidence calibration, and top-level analysis.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::adjudicate::{AdjudicationReport, CandidateAdjudication, LlmVerdict};
use crate::bisect::BisectOutcome;
use crate::candidates::{
    CandidateConfig, CandidateRecord, EvidenceItem, EvidenceKind, generate_candidates,
};
use crate::diff::parse_unified_diff;
use crate::error::Result;
use crate::git::GitRepo;
use crate::metadata::classify_commit;
use crate::seed::{SeedOrigin, SeedSet, extract_seeds};
use crate::types::{AbstainReason, CommitId, Confidence, RepoPath, Score};
use crate::verify::{RevertVerdict, VerificationReport, VerificationStatus};

/// High-level summary of the target fix commit's diff shape (no commit message used).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixProfile {
    /// Total seeds extracted from the fix diff.
    pub seed_count: usize,
    /// Number of production seeds.
    pub production_seed_count: usize,
    /// Number of test-file seeds.
    pub test_seed_count: usize,
    /// `true` when every relevant seed is a pure addition (zero deleted lines).
    pub pure_addition_only: bool,
    /// `true` when every relevant substantive seed is a pure deletion (zero added lines).
    #[serde(default)]
    pub delete_only: bool,
    /// Distinct files touched by extracted seeds.
    pub files: Vec<String>,
    /// Distinct symbols enclosing extracted seeds.
    pub symbols: Vec<String>,
}

/// One transparent term in a candidate's final score.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoreComponent {
    /// Machine-readable rule name.
    pub name: String,
    /// Signed contribution added before final `[0.0, 1.0]` clamping.
    pub delta: f64,
    /// Concise explanation of why this term fired.
    pub detail: String,
}

/// Ground-truth worktree verification annotations attached to a ranked candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateVerification {
    /// `true` when DAG bisection isolated this commit as the exact first bad revision.
    pub bisect_exact_first_bad: bool,
    /// `true` when this commit remained in an ambiguous skipped-commit bisect boundary.
    pub bisect_ambiguous_candidate: bool,
    /// Outcome of attempting to revert this commit on top of the failing baseline.
    pub revert: Option<RevertVerdict>,
}

impl CandidateVerification {
    const fn tier(&self) -> u8 {
        let bisect = self.bisect_exact_first_bad;
        let revert = matches!(self.revert, Some(RevertVerdict::ConfirmedFixByRevert));
        match (bisect, revert) {
            (true, true) => 3,
            (true, false) => 2,
            (false, true) => 1,
            (false, false) => 0,
        }
    }
}

/// A scored candidate commit returned by `git-cause analyze`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RankedCandidate {
    /// Candidate commit ID.
    pub commit: CommitId,
    /// Commit subject line.
    pub subject: String,
    /// Commit author name.
    pub author: String,
    /// Author Unix timestamp in seconds.
    pub timestamp: i64,
    /// Clamped score in `[0.0, 1.0]`.
    pub score: Score,
    /// Full breakdown explaining every score bonus and penalty.
    pub breakdown: Vec<ScoreComponent>,
    /// All deterministic evidence items supporting this candidate.
    pub evidence: Vec<EvidenceItem>,
    /// Primary enclosing symbol linked to this candidate, if any.
    pub primary_symbol: Option<String>,
    /// `true` if this candidate is a squashed PR merge (coarse attribution).
    pub is_coarse_squash: bool,
    /// PR / MR numbers mined from this candidate's message.
    pub pr_numbers: Vec<u32>,
    /// `true` if every touched seed file was verified cosmetic-only.
    pub cosmetic_only: bool,
    /// Optional worktree verification annotations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<CandidateVerification>,
    /// Optional LLM adjudication verdict for this candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjudication: Option<CandidateAdjudication>,
}

/// Full structured report produced by [`analyze_commit`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Fix commit analyzed.
    pub fix_commit: CommitId,
    /// First parent used as the pre-fix baseline (`None` for root commits).
    pub parent_commit: Option<CommitId>,
    /// `true` when the fix commit has more than one parent.
    pub is_merge_fix: bool,
    /// Structural summary of the fix diff.
    pub fix_profile: FixProfile,
    /// Calibrated confidence for the top candidate.
    pub confidence: Confidence,
    /// Reason populated when `confidence == Confidence::Abstain`.
    pub abstain_reason: Option<AbstainReason>,
    /// Non-fatal caveats (e.g., coarse squash merge, merge-commit fix).
    pub warnings: Vec<String>,
    /// Deterministically ranked candidate commits (highest score first).
    pub candidates: Vec<RankedCandidate>,
    /// Optional worktree verification report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReport>,
    /// Optional LLM adjudication report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjudication: Option<AdjudicationReport>,
}

/// Runs the complete deterministic causal attribution pipeline for `rev`.
///
/// Strictly never inspects the fix commit's message or trailers (zero benchmark leakage).
///
/// # Errors
///
/// Propagates git subprocess, diff parsing, and tree-sitter errors.
pub fn analyze_commit(
    repo: &impl GitRepo,
    rev: &str,
    config: &CandidateConfig,
) -> Result<CauseReport> {
    let fix_commit = repo.resolve_commit(rev)?;
    let fix_meta = repo.commit_meta(&fix_commit)?;
    let is_merge_fix = fix_meta.parents.len() > 1;

    let Some(parent_commit) = fix_meta.parents.first().cloned() else {
        return Ok(CauseReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            fix_commit,
            parent_commit: None,
            is_merge_fix: false,
            fix_profile: empty_fix_profile(),
            confidence: Confidence::Abstain,
            abstain_reason: Some(AbstainReason::RootCommit),
            warnings: vec!["target commit is a root commit with no parent diff".to_owned()],
            candidates: Vec::new(),
            verification: None,
            adjudication: None,
        });
    };

    let mut warnings = Vec::new();
    if is_merge_fix {
        warnings
            .push("target commit is a merge commit; diffed against first parent only".to_owned());
    }

    let diff_text = repo.diff_unified_zero(&parent_commit, &fix_commit)?;
    let file_diffs = parse_unified_diff(&diff_text)?;
    let seed_set = extract_seeds(repo, &parent_commit, &file_diffs)?;
    let fix_profile = build_fix_profile(&seed_set);

    if seed_set.seeds.is_empty() {
        return Ok(CauseReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            fix_commit,
            parent_commit: Some(parent_commit),
            is_merge_fix,
            fix_profile,
            confidence: Confidence::Abstain,
            abstain_reason: Some(AbstainReason::NoSubstantiveDiff),
            warnings,
            candidates: Vec::new(),
            verification: None,
            adjudication: None,
        });
    }

    let raw_candidates = generate_candidates(repo, &parent_commit, &seed_set, config)?;
    Ok(rank_candidates(
        raw_candidates,
        &seed_set,
        fix_commit,
        parent_commit,
        is_merge_fix,
        fix_profile,
        warnings,
    ))
}

/// Scores, sorts, and calibrates confidence for collected raw candidates.
#[must_use]
pub fn rank_candidates(
    raw_candidates: BTreeMap<CommitId, CandidateRecord>,
    seed_set: &SeedSet,
    fix_commit: CommitId,
    parent_commit: CommitId,
    is_merge_fix: bool,
    fix_profile: FixProfile,
    mut warnings: Vec<String>,
) -> CauseReport {
    let seeds_with_symbol_body_mod = find_seeds_with_body_modification(&raw_candidates);
    let active_seeds = effective_seed_count(seed_set);

    let mut scored: Vec<(RankedCandidate, f64, usize)> = raw_candidates
        .into_values()
        .map(|rec| score_candidate(rec, seed_set, &seeds_with_symbol_body_mod, active_seeds))
        .collect();

    scored.sort_by(|(a, a_raw, a_ev), (b, b_raw, b_ev)| {
        b.score
            .cmp(&a.score)
            .then_with(|| b_raw.total_cmp(a_raw))
            .then_with(|| b_ev.cmp(a_ev))
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| a.commit.cmp(&b.commit))
    });

    let candidates: Vec<RankedCandidate> = scored.into_iter().map(|(c, _, _)| c).collect();
    let (confidence, abstain_reason) = calibrate_confidence(&candidates, &mut warnings);

    CauseReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        fix_commit,
        parent_commit: Some(parent_commit),
        is_merge_fix,
        fix_profile,
        confidence,
        abstain_reason,
        warnings,
        candidates,
        verification: None,
        adjudication: None,
    }
}

/// Fuses a worktree [`VerificationReport`] into a deterministic [`CauseReport`].
///
/// If pre-flight checks failed (`status != Completed`), deterministic scores and ranking
/// remain untouched and the verification warnings are appended.
///
/// # Errors
///
/// Propagates git metadata errors if an `ExactFirstBad` commit absent from deterministic analysis must be loaded.
pub fn apply_verification(
    mut report: CauseReport,
    verification: VerificationReport,
    repo: &impl GitRepo,
) -> Result<CauseReport> {
    for w in &verification.warnings {
        if !report.warnings.contains(w) {
            report.warnings.push(w.clone());
        }
    }
    if verification.status != VerificationStatus::Completed {
        report.verification = Some(verification);
        return Ok(report);
    }

    let exact_bisect = match &verification.bisect {
        Some(BisectOutcome::ExactFirstBad { commit }) => Some(commit.clone()),
        _ => None,
    };
    let ambiguous_set: BTreeSet<CommitId> = match &verification.bisect {
        Some(BisectOutcome::AmbiguousWithSkipped { candidates, .. }) => {
            candidates.iter().cloned().collect()
        }
        _ => BTreeSet::new(),
    };
    let revert_map: BTreeMap<CommitId, RevertVerdict> = verification
        .reverts
        .iter()
        .map(|r| (r.commit.clone(), r.verdict))
        .collect();

    if let Some(ref commit) = exact_bisect {
        ensure_exact_bisect_candidate(&mut report.candidates, commit, repo)?;
    }

    let pure_add = report.fix_profile.pure_addition_only;
    for cand in &mut report.candidates {
        let is_exact = exact_bisect.as_ref() == Some(&cand.commit);
        let is_ambig = ambiguous_set.contains(&cand.commit);
        let revert = revert_map.get(&cand.commit).copied();
        annotate_candidate_verification(cand, is_exact, is_ambig, revert, pure_add);
    }

    report.candidates.sort_by(|a, b| {
        let a_tier = a
            .verification
            .as_ref()
            .map_or(0, CandidateVerification::tier);
        let b_tier = b
            .verification
            .as_ref()
            .map_or(0, CandidateVerification::tier);
        let a_ev = if a.cosmetic_only { 0 } else { a.evidence.len() };
        let b_ev = if b.cosmetic_only { 0 } else { b.evidence.len() };
        b_tier
            .cmp(&a_tier)
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b_ev.cmp(&a_ev))
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| a.commit.cmp(&b.commit))
    });

    if let Some(top) = report.candidates.first()
        && top.verification.as_ref().is_some_and(|v| v.tier() >= 1)
    {
        if top.is_coarse_squash {
            let warn = format!(
                "top candidate {} is a squashed merge; attribution is coarse",
                top.commit.short()
            );
            if !report.warnings.contains(&warn) {
                report.warnings.push(warn);
            }
            report.confidence = Confidence::Medium;
        } else {
            report.confidence = Confidence::High;
        }
        report.abstain_reason = None;
    } else {
        let (confidence, abstain_reason) =
            calibrate_confidence(&report.candidates, &mut report.warnings);
        report.confidence = confidence;
        report.abstain_reason = abstain_reason;
    }

    report.verification = Some(verification);
    Ok(report)
}

/// Fuses a LLM [`AdjudicationReport`] into a [`CauseReport`].
///
/// Preserves worktree ground-truth tier primacy and caps LLM-only confidence below `High`
/// when deterministic evidence alone was not already strong.
#[must_use]
pub fn apply_adjudication(
    mut report: CauseReport,
    adjudication: AdjudicationReport,
) -> CauseReport {
    for w in &adjudication.warnings {
        if !report.warnings.contains(w) {
            report.warnings.push(w.clone());
        }
    }

    let pre_llm_scores: BTreeMap<CommitId, f64> = report
        .candidates
        .iter()
        .map(|c| (c.commit.clone(), c.score.get()))
        .collect();
    let verified_top = report.candidates.first().and_then(|c| {
        if c.verification.as_ref().is_some_and(|v| v.tier() >= 1) {
            Some(c.commit.clone())
        } else {
            None
        }
    });
    for warn in adjudication_consistency_warnings(&adjudication, verified_top.as_ref()) {
        if !report.warnings.contains(&warn) {
            report.warnings.push(warn);
        }
    }

    let adj_map: BTreeMap<CommitId, CandidateAdjudication> = adjudication
        .candidates
        .iter()
        .map(|c| (c.commit.clone(), c.clone()))
        .collect();
    let pure_add = report.fix_profile.pure_addition_only;

    for cand in &mut report.candidates {
        if let Some(ca) = adj_map.get(&cand.commit) {
            annotate_candidate_adjudication(cand, ca, pure_add);
        }
    }

    report.candidates.sort_by(|a, b| {
        let a_tier = a
            .verification
            .as_ref()
            .map_or(0, CandidateVerification::tier);
        let b_tier = b
            .verification
            .as_ref()
            .map_or(0, CandidateVerification::tier);
        let a_ev = if a.cosmetic_only { 0 } else { a.evidence.len() };
        let b_ev = if b.cosmetic_only { 0 } else { b.evidence.len() };
        b_tier
            .cmp(&a_tier)
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b_ev.cmp(&a_ev))
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| a.commit.cmp(&b.commit))
    });

    if let Some(top) = report.candidates.first() {
        let stage2_confirmed = top.verification.as_ref().is_some_and(|v| v.tier() >= 1);
        if stage2_confirmed {
            report.confidence = if top.is_coarse_squash {
                Confidence::Medium
            } else {
                Confidence::High
            };
            report.abstain_reason = None;
        } else {
            let (mut conf, reason) = calibrate_confidence(&report.candidates, &mut report.warnings);
            let det_score = pre_llm_scores.get(&top.commit).copied().unwrap_or(0.0);
            if (adjudication.verdict == LlmVerdict::CannotTell || det_score < 0.55)
                && conf == Confidence::High
            {
                conf = Confidence::Medium;
            }
            report.confidence = conf;
            report.abstain_reason = reason;
        }
    }

    report.adjudication = Some(adjudication);
    report
}

fn adjudication_consistency_warnings(
    adjudication: &AdjudicationReport,
    verified_top: Option<&CommitId>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if let (Some(verified), LlmVerdict::Introduced, Some(llm_pick)) = (
        verified_top,
        adjudication.verdict,
        &adjudication.cause_commit,
    ) && verified != llm_pick
    {
        warnings.push(format!(
            "LLM adjudication disagreed with verified ground truth ({} vs {})",
            llm_pick.short(),
            verified.short()
        ));
    }
    // Defensive guard for callers constructing `AdjudicationReport` directly: an
    // `Introduced` verdict is only actionable when the named commit has a cited
    // per-candidate `Introduced` annotation.
    if adjudication.verdict == LlmVerdict::Introduced {
        let backed = adjudication.cause_commit.as_ref().is_some_and(|cid| {
            adjudication.candidates.iter().any(|c| {
                &c.commit == cid
                    && c.verdict == LlmVerdict::Introduced
                    && !c.cited_evidence.is_empty()
            })
        });
        if !backed {
            warnings.push(
                "LLM adjudication claimed 'introduced' without a cited matching candidate; ignored"
                    .to_owned(),
            );
        }
    }
    warnings
}

fn annotate_candidate_adjudication(
    cand: &mut RankedCandidate,
    ca: &CandidateAdjudication,
    pure_add: bool,
) {
    let mut delta = 0.0_f64;
    let effective_verdict = match ca.verdict {
        LlmVerdict::Introduced if ca.cited_evidence.is_empty() => LlmVerdict::CannotTell,
        other => other,
    };
    match effective_verdict {
        LlmVerdict::Introduced => {
            delta += 0.25;
            cand.breakdown.push(ScoreComponent {
                name: "llm_introduced".to_owned(),
                delta: 0.25,
                detail: "LLM adjudicated commit as introducing the defect".to_owned(),
            });
            cand.evidence.push(EvidenceItem {
                seed_index: 0,
                origin: SeedOrigin::Production,
                from_pure_addition: pure_add,
                kind: EvidenceKind::LlmAdjudicated {
                    rationale: ca.why_written.clone(),
                    cited_evidence: ca.cited_evidence.clone(),
                },
            });
        }
        LlmVerdict::DidNotIntroduce => {
            delta -= 0.20;
            cand.breakdown.push(ScoreComponent {
                name: "llm_did_not_introduce".to_owned(),
                delta: -0.20,
                detail: "LLM adjudicated commit as not introducing the defect".to_owned(),
            });
        }
        LlmVerdict::CannotTell => {}
    }
    if delta != 0.0 {
        cand.score = Score::clamped(cand.score.get() + delta);
    }
    cand.adjudication = Some(ca.clone());
}

fn ensure_exact_bisect_candidate(
    candidates: &mut Vec<RankedCandidate>,
    commit: &CommitId,
    repo: &impl GitRepo,
) -> Result<()> {
    if candidates.iter().any(|c| &c.commit == commit) {
        return Ok(());
    }
    let meta = repo.commit_meta(commit)?;
    let breadth = if let Some(first_parent) = meta.parents.first() {
        repo.diff_numstat(first_parent, commit)?
    } else {
        repo.commit_numstat(commit)?
    };
    let cls = classify_commit(&meta, breadth);
    candidates.push(RankedCandidate {
        commit: meta.id,
        subject: meta.subject,
        author: meta.author_name,
        timestamp: meta.timestamp,
        score: Score::ZERO,
        breakdown: Vec::new(),
        evidence: Vec::new(),
        primary_symbol: None,
        is_coarse_squash: cls.is_squash_merge,
        pr_numbers: cls.pr_numbers,
        cosmetic_only: false,
        verification: None,
        adjudication: None,
    });
    Ok(())
}

fn annotate_candidate_verification(
    cand: &mut RankedCandidate,
    is_exact: bool,
    is_ambig: bool,
    revert: Option<RevertVerdict>,
    pure_add: bool,
) {
    let mut delta = 0.0_f64;
    if is_exact {
        delta += 0.55;
        cand.breakdown.push(ScoreComponent {
            name: "bisect_exact_first_bad".to_owned(),
            delta: 0.55,
            detail: "DAG bisection isolated this commit as the exact first bad revision".to_owned(),
        });
        cand.evidence.push(EvidenceItem {
            seed_index: 0,
            origin: SeedOrigin::Production,
            from_pure_addition: pure_add,
            kind: EvidenceKind::BisectFirstBad,
        });
    } else if is_ambig {
        delta += 0.20;
        cand.breakdown.push(ScoreComponent {
            name: "bisect_ambiguous_skipped".to_owned(),
            delta: 0.20,
            detail: "remained in ambiguous bisect boundary due to skipped commit(s)".to_owned(),
        });
    }
    if revert == Some(RevertVerdict::ConfirmedFixByRevert) {
        delta += 0.45;
        cand.breakdown.push(ScoreComponent {
            name: "revert_confirmed_fix".to_owned(),
            delta: 0.45,
            detail: "clean revert on pre-fix parent made the repro pass".to_owned(),
        });
        cand.evidence.push(EvidenceItem {
            seed_index: 0,
            origin: SeedOrigin::Production,
            from_pure_addition: pure_add,
            kind: EvidenceKind::RevertConfirmedFix,
        });
    } else if revert == Some(RevertVerdict::RevertDidNotFix) {
        delta -= 0.45;
        cand.breakdown.push(ScoreComponent {
            name: "revert_did_not_fix".to_owned(),
            delta: -0.45,
            detail: "clean revert on pre-fix parent left the repro failing".to_owned(),
        });
    }

    if delta != 0.0 {
        cand.score = Score::clamped(cand.score.get() + delta);
    }
    if is_exact || is_ambig || revert.is_some() {
        cand.verification = Some(CandidateVerification {
            bisect_exact_first_bad: is_exact,
            bisect_ambiguous_candidate: is_ambig,
            revert,
        });
    }
}

fn find_seeds_with_body_modification(
    candidates: &BTreeMap<CommitId, CandidateRecord>,
) -> BTreeSet<usize> {
    let mut set = BTreeSet::new();
    for rec in candidates.values() {
        if rec.is_cosmetic_only() {
            continue;
        }
        for item in &rec.evidence {
            if matches!(item.kind, EvidenceKind::SymbolBodyModified { .. }) {
                set.insert(item.seed_index);
            }
        }
    }
    set
}

type SeedTermMap = BTreeMap<usize, (f64, String)>;
type NamedBlameMap = BTreeMap<usize, (f64, &'static str, String)>;

const TEST_SEED_RAW_CAP: f64 = 0.15;

struct EvidenceScores {
    blame: NamedBlameMap,
    sym_mod: SeedTermMap,
    sym_intro: SeedTermMap,
    guard_removed: SeedTermMap,
    operand_intro: SeedTermMap,
    anchor: SeedTermMap,
    pickaxe: SeedTermMap,
    cross_pickaxe: SeedTermMap,
    corroborated_seeds: BTreeSet<usize>,
    seen_intro_symbols: BTreeSet<(RepoPath, String)>,
    primary_symbol: Option<String>,
    primary_symbol_is_production: bool,
}

impl EvidenceScores {
    const fn new() -> Self {
        Self {
            blame: BTreeMap::new(),
            sym_mod: BTreeMap::new(),
            sym_intro: BTreeMap::new(),
            guard_removed: BTreeMap::new(),
            operand_intro: BTreeMap::new(),
            anchor: BTreeMap::new(),
            pickaxe: BTreeMap::new(),
            cross_pickaxe: BTreeMap::new(),
            corroborated_seeds: BTreeSet::new(),
            seen_intro_symbols: BTreeSet::new(),
            primary_symbol: None,
            primary_symbol_is_production: false,
        }
    }

    /// Sets the reported primary symbol, preferring production-code symbols
    /// over test-code ones once both are present.
    fn consider_primary_symbol(&mut self, symbol: &str, origin: SeedOrigin) {
        let incoming_is_production = origin == SeedOrigin::Production;
        let replace = self.primary_symbol.is_none()
            || (incoming_is_production && !self.primary_symbol_is_production);
        if replace {
            self.primary_symbol = Some(symbol.to_owned());
            self.primary_symbol_is_production = incoming_is_production;
        }
    }

    fn ingest(
        &mut self,
        evidence: &[EvidenceItem],
        created_seed_files: &BTreeSet<RepoPath>,
        seed_set: &SeedSet,
        seeds_with_body_mod: &BTreeSet<usize>,
    ) {
        for item in evidence {
            self.ingest_item(item, created_seed_files, seed_set, seeds_with_body_mod);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn ingest_item(
        &mut self,
        item: &EvidenceItem,
        created_seed_files: &BTreeSet<RepoPath>,
        seed_set: &SeedSet,
        seeds_with_body_mod: &BTreeSet<usize>,
    ) {
        let origin_weight = if seed_set.has_production_seeds && item.origin == SeedOrigin::Test {
            0.20
        } else {
            1.0
        };
        let counts_for_corroboration =
            !seed_set.has_production_seeds || item.origin == SeedOrigin::Production;
        match &item.kind {
            EvidenceKind::DirectLineBlame { path, lines } => {
                self.ingest_blame(
                    item.seed_index,
                    0.52 * origin_weight,
                    "direct_line_blame",
                    format!("blame on {path}:{lines}"),
                    counts_for_corroboration,
                );
            }
            EvidenceKind::BlamePeeledThroughCosmetic {
                path,
                lines,
                skipped_cosmetic,
            } => {
                let detail = format!(
                    "peeled through {} cosmetic commit(s) to {path}:{lines}",
                    skipped_cosmetic.len()
                );
                self.ingest_blame(
                    item.seed_index,
                    0.56 * origin_weight,
                    "blame_peeled_cosmetic",
                    detail,
                    counts_for_corroboration,
                );
            }
            EvidenceKind::SymbolBodyModified {
                path,
                symbol,
                hunk_distance,
            } => {
                self.ingest_symbol_body_mod(
                    item,
                    path,
                    symbol,
                    *hunk_distance,
                    origin_weight,
                    counts_for_corroboration,
                );
            }
            EvidenceKind::SymbolIntroduced { path, symbol } => {
                self.ingest_symbol_intro(
                    item,
                    path,
                    symbol,
                    origin_weight,
                    counts_for_corroboration,
                    seeds_with_body_mod,
                );
            }
            EvidenceKind::ContextAnchorBlame { path, lines } => {
                self.mark_corroborated(counts_for_corroboration, item.seed_index);
                let base = anchor_base_weight(seed_set, item.seed_index);
                insert_best_pair(
                    &mut self.anchor,
                    item.seed_index,
                    (
                        base * origin_weight,
                        format!("context anchor blame on {path}:{lines}"),
                    ),
                );
            }
            EvidenceKind::PickaxeTokenMatch { path, token } => {
                self.ingest_pickaxe(
                    item,
                    path,
                    token,
                    created_seed_files,
                    seed_set,
                    origin_weight,
                    counts_for_corroboration,
                );
            }
            EvidenceKind::CrossFileTokenMatch {
                seed_path,
                matched_path,
                token,
            } => {
                self.ingest_cross_file(
                    item.seed_index,
                    seed_path,
                    matched_path,
                    token,
                    created_seed_files,
                    origin_weight,
                );
            }
            EvidenceKind::GuardRemoved {
                path,
                token,
                guard_text,
            } => {
                self.ingest_guard_removed(
                    item.seed_index,
                    path,
                    token,
                    guard_text,
                    origin_weight,
                    counts_for_corroboration,
                );
            }
            EvidenceKind::OperandIntroduced {
                path,
                token,
                in_existing_symbol,
            } => {
                self.ingest_operand_intro(
                    item.seed_index,
                    path,
                    token,
                    *in_existing_symbol,
                    origin_weight,
                    counts_for_corroboration,
                );
            }
            EvidenceKind::BisectFirstBad
            | EvidenceKind::RevertConfirmedFix
            | EvidenceKind::LlmAdjudicated { .. } => {}
        }
    }

    fn ingest_guard_removed(
        &mut self,
        seed_index: usize,
        path: &RepoPath,
        token: &str,
        guard_text: &str,
        origin_weight: f64,
        counts_for_corroboration: bool,
    ) {
        self.mark_corroborated(counts_for_corroboration, seed_index);
        insert_best_pair(
            &mut self.guard_removed,
            seed_index,
            (
                0.44 * origin_weight,
                format!("removed guard/cleanup '{token}' in {path}: {guard_text}"),
            ),
        );
    }

    fn ingest_operand_intro(
        &mut self,
        seed_index: usize,
        path: &RepoPath,
        token: &str,
        in_existing_symbol: bool,
        origin_weight: f64,
        counts_for_corroboration: bool,
    ) {
        self.mark_corroborated(counts_for_corroboration, seed_index);
        let (base, scope_label) = if in_existing_symbol {
            (0.24, "symbol")
        } else {
            (0.14, "file")
        };
        insert_best_pair(
            &mut self.operand_intro,
            seed_index,
            (
                base * origin_weight,
                format!("introduced guarded operand '{token}' in {scope_label} ({path})"),
            ),
        );
    }

    fn ingest_cross_file(
        &mut self,
        seed_index: usize,
        seed_path: &RepoPath,
        matched_path: &RepoPath,
        token: &str,
        created_seed_files: &BTreeSet<RepoPath>,
        origin_weight: f64,
    ) {
        let is_new_file = created_seed_files.contains(matched_path);
        let (base, detail) = if is_new_file {
            (
                0.06,
                format!(
                    "cross-file pickaxe '{token}' ({seed_path} -> newly created {matched_path})"
                ),
            )
        } else {
            (
                0.18,
                format!("cross-file pickaxe '{token}' ({seed_path} -> {matched_path})"),
            )
        };
        insert_best_pair(
            &mut self.cross_pickaxe,
            seed_index,
            (base * origin_weight, detail),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn ingest_pickaxe(
        &mut self,
        item: &EvidenceItem,
        path: &RepoPath,
        token: &str,
        created_seed_files: &BTreeSet<RepoPath>,
        seed_set: &SeedSet,
        origin_weight: f64,
        counts_for_corroboration: bool,
    ) {
        let is_new_file = created_seed_files.contains(path)
            || seed_set
                .seeds
                .get(item.seed_index)
                .is_some_and(|s| created_seed_files.contains(s.path()));
        if !is_new_file {
            self.mark_corroborated(counts_for_corroboration, item.seed_index);
        }
        let (base, detail) = if is_new_file {
            (
                0.05,
                format!("pickaxe match '{token}' in newly created {path}"),
            )
        } else {
            (0.18, format!("pickaxe match '{token}' in {path}"))
        };
        insert_best_pair(
            &mut self.pickaxe,
            item.seed_index,
            (base * origin_weight, detail),
        );
    }

    fn mark_corroborated(&mut self, counts: bool, seed_index: usize) {
        if counts {
            self.corroborated_seeds.insert(seed_index);
        }
    }

    fn ingest_blame(
        &mut self,
        seed_index: usize,
        delta: f64,
        name: &'static str,
        detail: String,
        counts_for_corroboration: bool,
    ) {
        self.mark_corroborated(counts_for_corroboration, seed_index);
        insert_best(&mut self.blame, seed_index, (delta, name, detail));
    }

    fn ingest_symbol_body_mod(
        &mut self,
        item: &EvidenceItem,
        path: &RepoPath,
        symbol: &str,
        hunk_distance: u32,
        origin_weight: f64,
        counts_for_corroboration: bool,
    ) {
        self.mark_corroborated(counts_for_corroboration, item.seed_index);
        self.consider_primary_symbol(symbol, item.origin);
        let score = symbol_body_mod_score(item.from_pure_addition, hunk_distance);
        insert_best_pair(
            &mut self.sym_mod,
            item.seed_index,
            (
                score * origin_weight,
                format!("modified {symbol} in {path} (distance {hunk_distance})"),
            ),
        );
    }

    fn ingest_symbol_intro(
        &mut self,
        item: &EvidenceItem,
        path: &RepoPath,
        symbol: &str,
        origin_weight: f64,
        counts_for_corroboration: bool,
        seeds_with_body_mod: &BTreeSet<usize>,
    ) {
        self.consider_primary_symbol(symbol, item.origin);
        let base = symbol_intro_score(
            item.from_pure_addition,
            seeds_with_body_mod.contains(&item.seed_index),
        );
        let is_first = self
            .seen_intro_symbols
            .insert((path.clone(), symbol.to_owned()));
        let (scaled, detail) = if is_first {
            self.mark_corroborated(counts_for_corroboration, item.seed_index);
            (
                base * origin_weight,
                format!("introduced {symbol} in {path}"),
            )
        } else {
            (
                0.25 * base * origin_weight,
                format!("introduced {symbol} in {path} (shared symbol)"),
            )
        };
        insert_best_pair(&mut self.sym_intro, item.seed_index, (scaled, detail));
    }

    fn flush(
        self,
        seed_set: &SeedSet,
        effective_seed_count: usize,
        breakdown: &mut Vec<ScoreComponent>,
    ) -> (f64, Option<String>) {
        let split_test = seed_set.has_production_seeds;
        let is_test_seed = |seed_index: usize| -> bool {
            split_test
                && seed_set
                    .seeds
                    .get(seed_index)
                    .is_some_and(|s| s.origin() == SeedOrigin::Test)
        };
        let has_seed_file_evidence = !self.blame.is_empty()
            || !self.sym_mod.is_empty()
            || !self.sym_intro.is_empty()
            || !self.guard_removed.is_empty()
            || !self.operand_intro.is_empty()
            || !self.anchor.is_empty()
            || !self.pickaxe.is_empty();

        let mut prod_raw_sum = 0.0_f64;
        let mut test_raw_sum = 0.0_f64;
        let mut prod_per_seed_totals: BTreeMap<usize, f64> = BTreeMap::new();
        for (seed_index, (delta, name, detail)) in self.blame {
            if is_test_seed(seed_index) {
                test_raw_sum += delta;
            } else {
                prod_raw_sum += delta;
                *prod_per_seed_totals.entry(seed_index).or_insert(0.0) += delta;
            }
            breakdown.push(ScoreComponent {
                name: name.to_owned(),
                delta,
                detail,
            });
        }
        let cross_map = if has_seed_file_evidence {
            BTreeMap::new()
        } else {
            self.cross_pickaxe
        };
        let groups: [(&str, SeedTermMap); 7] = [
            ("symbol_body_modified", self.sym_mod),
            ("symbol_introduced", self.sym_intro),
            ("guard_removed", self.guard_removed),
            ("operand_introduced", self.operand_intro),
            ("context_anchor_blame", self.anchor),
            ("pickaxe_token_match", self.pickaxe),
            ("cross_file_token_match", cross_map),
        ];
        for (name, map) in groups {
            for (seed_index, (delta, detail)) in map {
                if is_test_seed(seed_index) {
                    test_raw_sum += delta;
                } else {
                    prod_raw_sum += delta;
                    *prod_per_seed_totals.entry(seed_index).or_insert(0.0) += delta;
                }
                breakdown.push(ScoreComponent {
                    name: name.to_owned(),
                    delta,
                    detail,
                });
            }
        }
        let mut total = finalize_seed_totals(
            prod_raw_sum,
            test_raw_sum,
            &prod_per_seed_totals,
            effective_seed_count,
            split_test,
            breakdown,
        );
        if self.corroborated_seeds.len() > 1 {
            let extra = usize_to_f64(self.corroborated_seeds.len() - 1);
            let bonus = (extra * 0.08).min(0.20);
            total += bonus;
            breakdown.push(ScoreComponent {
                name: "multi_seed_corroboration".to_owned(),
                delta: bonus,
                detail: format!("explains {} distinct seeds", self.corroborated_seeds.len()),
            });
        }
        (total, self.primary_symbol)
    }
}

fn finalize_seed_totals(
    prod_raw_sum: f64,
    test_raw_sum: f64,
    prod_per_seed_totals: &BTreeMap<usize, f64>,
    effective_seed_count: usize,
    split_test: bool,
    breakdown: &mut Vec<ScoreComponent>,
) -> f64 {
    let mut total = prod_raw_sum;
    if effective_seed_count > 1 && prod_raw_sum > 0.0 {
        let peak = prod_per_seed_totals
            .values()
            .copied()
            .fold(0.0_f64, f64::max);
        let mean = prod_raw_sum / usize_to_f64(effective_seed_count);
        let normalized = 0.55_f64.mul_add(mean, 0.45 * peak);
        let norm_delta = normalized - prod_raw_sum;
        if norm_delta.abs() > 1e-9 {
            total += norm_delta;
            breakdown.push(ScoreComponent {
                name: "multi_seed_normalization".to_owned(),
                delta: norm_delta,
                detail: format!(
                    "normalized across {effective_seed_count} seeds (peak {peak:.3}, mean {mean:.3})"
                ),
            });
        }
    }
    if split_test && test_raw_sum > TEST_SEED_RAW_CAP {
        let cap_delta = TEST_SEED_RAW_CAP - test_raw_sum;
        total += TEST_SEED_RAW_CAP;
        breakdown.push(ScoreComponent {
            name: "test_seed_cap".to_owned(),
            delta: cap_delta,
            detail: format!(
                "capped combined test-seed contribution from {test_raw_sum:.3} to {TEST_SEED_RAW_CAP:.3}"
            ),
        });
    } else {
        total += test_raw_sum;
    }
    total
}

fn apply_penalties(
    rec: &CandidateRecord,
    current_total: f64,
    has_production_seeds: bool,
    breakdown: &mut Vec<ScoreComponent>,
) -> f64 {
    let mut delta = 0.0_f64;
    if rec.is_cosmetic_only() {
        let pen = -current_total.max(0.60);
        delta += pen;
        breakdown.push(ScoreComponent {
            name: "cosmetic_only_penalty".to_owned(),
            delta: pen,
            detail: "AST verified cosmetic-only across touched seed file(s)".to_owned(),
        });
    } else if rec.classification.is_likely_cosmetic_msg && !rec.ast_verified_any {
        delta -= 0.15;
        breakdown.push(ScoreComponent {
            name: "cosmetic_message_penalty".to_owned(),
            delta: -0.15,
            detail: "commit message indicates formatting/style (AST unverified)".to_owned(),
        });
    }

    let breadth = rec.classification.breadth;
    let files_changed = breadth.files_changed;
    let total_lines = breadth.insertions.saturating_add(breadth.deletions);
    let churn = breadth.insertions.min(breadth.deletions);
    let wide_pen = if files_changed >= 50 {
        Some(-0.25)
    } else if files_changed >= 15 {
        Some(-0.15)
    } else if files_changed >= 8 || churn >= 180 {
        Some(-0.025)
    } else {
        None
    };
    if let Some(pen) = wide_pen {
        delta += pen;
        breakdown.push(ScoreComponent {
            name: "wide_refactor_penalty".to_owned(),
            delta: pen,
            detail: format!("broad commit touching {files_changed} files ({total_lines} lines)"),
        });
    }

    if has_production_seeds && !rec.touches_production && rec.touches_test {
        let pen = -(0.65 * current_total.max(0.0)).max(0.35);
        delta += pen;
        breakdown.push(ScoreComponent {
            name: "test_only_candidate_penalty".to_owned(),
            delta: pen,
            detail: "candidate only touches test files while fix modifies production code"
                .to_owned(),
        });
    }
    delta
}

fn symbol_body_mod_score(from_pure_addition: bool, hunk_distance: u32) -> f64 {
    let (near, mid, far): (f64, f64, f64) = if from_pure_addition {
        (0.45, 0.30, 0.18)
    } else {
        (0.32, 0.20, 0.12)
    };
    if hunk_distance <= 30 {
        let t = f64::from(hunk_distance) / 30.0;
        (mid - near).mul_add(t, near)
    } else {
        let t = f64::from((hunk_distance - 30).min(70)) / 70.0;
        (far - mid).mul_add(t, mid)
    }
}

const fn symbol_intro_score(from_pure_addition: bool, has_body_mod: bool) -> f64 {
    match (from_pure_addition, has_body_mod) {
        (true, false) => 0.42,
        (true, true) => 0.36,
        (false, true) => 0.22,
        (false, false) => 0.28,
    }
}

fn anchor_base_weight(seed_set: &SeedSet, seed_index: usize) -> f64 {
    let no_symbol = seed_set
        .seeds
        .get(seed_index)
        .is_some_and(|s| s.symbol().is_none());
    if no_symbol { 0.30 } else { 0.18 }
}

fn effective_seed_count(seed_set: &SeedSet) -> usize {
    let count = if seed_set.has_production_seeds {
        seed_set
            .seeds
            .iter()
            .filter(|s| {
                s.origin() == SeedOrigin::Production
                    && (!seed_set.has_substantive_production_seeds || s.is_substantive())
            })
            .count()
    } else {
        seed_set.seeds.len()
    };
    count.max(1)
}

fn score_candidate(
    rec: CandidateRecord,
    seed_set: &SeedSet,
    seeds_with_body_mod: &BTreeSet<usize>,
    active_seed_count: usize,
) -> (RankedCandidate, f64, usize) {
    let mut breakdown = Vec::new();
    let mut ev_scores = EvidenceScores::new();
    ev_scores.ingest(
        &rec.evidence,
        &rec.created_seed_files,
        seed_set,
        seeds_with_body_mod,
    );
    let (mut total, primary_symbol) = ev_scores.flush(seed_set, active_seed_count, &mut breakdown);
    total += apply_penalties(&rec, total, seed_set.has_production_seeds, &mut breakdown);

    let cosmetic_only = rec.is_cosmetic_only();
    let substantive_evidence_count = if cosmetic_only { 0 } else { rec.evidence.len() };

    let candidate = RankedCandidate {
        commit: rec.meta.id,
        subject: rec.meta.subject,
        author: rec.meta.author_name,
        timestamp: rec.meta.timestamp,
        score: Score::clamped(total),
        breakdown,
        evidence: rec.evidence,
        primary_symbol,
        is_coarse_squash: rec.classification.is_squash_merge,
        pr_numbers: rec.classification.pr_numbers,
        cosmetic_only,
        verification: None,
        adjudication: None,
    };

    (candidate, total, substantive_evidence_count)
}

fn calibrate_confidence(
    candidates: &[RankedCandidate],
    warnings: &mut Vec<String>,
) -> (Confidence, Option<AbstainReason>) {
    let Some(top) = candidates.first() else {
        return (Confidence::Abstain, Some(AbstainReason::NoCandidates));
    };
    if top.cosmetic_only || top.score.get() < 0.15 {
        return (
            Confidence::Abstain,
            Some(AbstainReason::OnlyCosmeticCandidates),
        );
    }

    let runner_up = candidates.get(1).map_or(0.0, |c| c.score.get());
    let margin = top.score.get() - runner_up;

    if top.is_coarse_squash {
        let pr_hint = if top.pr_numbers.is_empty() {
            String::new()
        } else {
            let joined = top
                .pr_numbers
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(" (PR {joined})")
        };
        let warning = format!(
            "top candidate {} is a squashed merge{pr_hint}; attribution is coarse",
            top.commit.short()
        );
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    let confidence = if top.score.get() >= 0.60 && margin >= 0.12 && !top.is_coarse_squash {
        Confidence::High
    } else if top.score.get() >= 0.35 && margin >= 0.05
        || (top.score.get() >= 0.60 && margin >= 0.12 && top.is_coarse_squash)
    {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    (confidence, None)
}

fn insert_best(
    map: &mut BTreeMap<usize, (f64, &'static str, String)>,
    seed_index: usize,
    candidate: (f64, &'static str, String),
) {
    let replace = map
        .get(&seed_index)
        .is_none_or(|existing| candidate.0 > existing.0);
    if replace {
        map.insert(seed_index, candidate);
    }
}

fn insert_best_pair(
    map: &mut BTreeMap<usize, (f64, String)>,
    seed_index: usize,
    candidate: (f64, String),
) {
    let replace = map
        .get(&seed_index)
        .is_none_or(|existing| candidate.0 > existing.0);
    if replace {
        map.insert(seed_index, candidate);
    }
}

const fn empty_fix_profile() -> FixProfile {
    FixProfile {
        seed_count: 0,
        production_seed_count: 0,
        test_seed_count: 0,
        pure_addition_only: false,
        delete_only: false,
        files: Vec::new(),
        symbols: Vec::new(),
    }
}

fn build_fix_profile(seed_set: &SeedSet) -> FixProfile {
    let mut files = BTreeSet::new();
    let mut symbols = BTreeSet::new();
    let mut production_seed_count = 0usize;
    let mut test_seed_count = 0usize;

    for seed in &seed_set.seeds {
        match seed.origin() {
            SeedOrigin::Production => production_seed_count += 1,
            SeedOrigin::Test => test_seed_count += 1,
        }
        files.insert(seed.path().as_str().to_owned());
        if let Some(sym) = seed.symbol() {
            symbols.insert(sym.qualified_name.clone());
        }
    }

    FixProfile {
        seed_count: seed_set.seeds.len(),
        production_seed_count,
        test_seed_count,
        pure_addition_only: seed_set.has_pure_addition_only,
        delete_only: seed_set.has_pure_deletion_only,
        files: files.into_iter().collect(),
        symbols: symbols.into_iter().collect(),
    }
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}
