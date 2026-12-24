//! Worktree verification orchestrator: pre-flight, bracket search, DAG bisect, and revert checks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::bisect::{BisectGraph, BisectOutcome, ReproOutcome, run_bisect};
use crate::error::Result;
use crate::git::GitRepo;
use crate::ranking::CauseReport;
use crate::types::CommitId;
use crate::worktree::{ReproRunner, RevertApplyOutcome, WorktreeGuard};

/// Configuration governing worktree verification runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyConfig {
    /// Per-probe wall-clock timeout.
    pub timeout: Duration,
    /// Maximum number of top deterministic candidates to revert-test.
    pub verify_top_reverts: usize,
    /// Maximum first-parent commits searched during exponential backoff.
    pub max_backoff_depth: usize,
    /// Optional user-supplied known-good revision.
    pub good_rev: Option<String>,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            verify_top_reverts: 5,
            max_backoff_depth: 64,
            good_rev: None,
        }
    }
}

/// Logical phase in which a repro probe executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbePhase {
    /// Pre-flight check on the fix commit (must pass).
    PreFlightFix,
    /// Pre-flight check on the pre-fix / bad commit (must fail).
    PreFlightBad,
    /// Fast-path probe on a deterministic candidate's parent (or candidate itself).
    CandidateParent,
    /// Exponential backoff probe along first-parent history to locate a passing commit.
    Backoff,
    /// Probe chosen by DAG binary search.
    Bisect,
    /// Probe executed after cleanly reverting a candidate on top of `bad`.
    CandidateRevert,
}

/// Audit log record for one repro execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRecord {
    /// Commit checked out (or reverted in `CandidateRevert` phase).
    pub commit: CommitId,
    /// Verification phase.
    pub phase: ProbePhase,
    /// Repro outcome.
    pub outcome: ReproOutcome,
    /// Elapsed runtime in milliseconds.
    pub duration_ms: u64,
}

/// Result of attempting to revert a single candidate commit on top of the failing baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertVerdict {
    /// Reverting this commit cleanly made the failing repro pass.
    ConfirmedFixByRevert,
    /// Reverting this commit cleanly left the repro failing.
    RevertDidNotFix,
    /// Reverting this commit conflicted with subsequent changes.
    Conflict,
    /// Reverting applied cleanly, but the repro returned `Skip` or `TimedOut`.
    Untestable,
    /// Candidate is a root commit and cannot be reverted.
    RootCommit,
}

/// Revert confirmation record for one candidate commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRevertResult {
    /// Candidate commit tested by revert.
    pub commit: CommitId,
    /// Outcome verdict.
    pub verdict: RevertVerdict,
    /// Elapsed runtime in milliseconds (`0` for conflict/root).
    pub duration_ms: u64,
}

/// High-level validity and completion status of a verification run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    /// Pre-flight succeeded and verification completed.
    Completed,
    /// Pre-flight failed: the repro did not pass on the fix commit.
    InvalidReproFixFailed,
    /// Pre-flight failed: the repro passed on the supposedly failing commit.
    InvalidReproBadPassed,
    /// Pre-flight failed: the repro was untestable (`Skip`/`TimedOut`) or had no parent commit.
    InvalidReproUntestable,
}

/// Full ground-truth worktree verification report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Failing commit used as the verification baseline (`fix^1` or standalone `--bad`).
    pub bad_commit: CommitId,
    /// Target fix commit, if verifying an `analyze` run.
    pub fix_commit: Option<CommitId>,
    /// Passing ancestor used as the lower bound of bisection, if found.
    pub good_commit: Option<CommitId>,
    /// Completion or pre-flight validity status.
    pub status: VerificationStatus,
    /// Outcome of DAG bisection, if attempted.
    pub bisect: Option<BisectOutcome>,
    /// Candidate-revert verification results.
    pub reverts: Vec<CandidateRevertResult>,
    /// Chronological audit trail of every repro probe executed.
    pub probes: Vec<ProbeRecord>,
    /// Non-fatal caveats discovered during verification.
    pub warnings: Vec<String>,
}

struct ProbeSession<'a, R: ReproRunner> {
    worktree: &'a WorktreeGuard,
    runner: &'a R,
    memo: BTreeMap<CommitId, ReproOutcome>,
    probes: Vec<ProbeRecord>,
}

impl<'a, R: ReproRunner> ProbeSession<'a, R> {
    const fn new(worktree: &'a WorktreeGuard, runner: &'a R) -> Self {
        Self {
            worktree,
            runner,
            memo: BTreeMap::new(),
            probes: Vec::new(),
        }
    }

    fn probe_commit(&mut self, commit: &CommitId, phase: ProbePhase) -> Result<ReproOutcome> {
        if let Some(&cached) = self.memo.get(commit) {
            return Ok(cached);
        }
        self.worktree.checkout(commit)?;
        let exec = self.runner.run(self.worktree.path())?;
        self.memo.insert(commit.clone(), exec.outcome);
        self.probes.push(ProbeRecord {
            commit: commit.clone(),
            phase,
            outcome: exec.outcome,
            duration_ms: exec.duration_ms,
        });
        Ok(exec.outcome)
    }
}

/// Verifies a deterministic [`CauseReport`] inside a detached throwaway worktree.
///
/// # Errors
///
/// Propagates git subprocess, worktree, and repro-spawning errors.
pub fn verify_for_fix(
    repo: &impl GitRepo,
    repo_root: &Path,
    report: &CauseReport,
    runner: &impl ReproRunner,
    config: &VerifyConfig,
) -> Result<VerificationReport> {
    let Some(parent) = report.parent_commit.clone() else {
        return Ok(VerificationReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            bad_commit: report.fix_commit.clone(),
            fix_commit: Some(report.fix_commit.clone()),
            good_commit: None,
            status: VerificationStatus::InvalidReproUntestable,
            bisect: None,
            reverts: Vec::new(),
            probes: Vec::new(),
            warnings: vec!["target commit is a root commit with no pre-fix parent".to_owned()],
        });
    };

    let worktree = WorktreeGuard::create(repo_root, &parent)?;
    let mut session = ProbeSession::new(&worktree, runner);
    let mut warnings = Vec::new();

    // Pre-flight checks: fix must pass and pre-fix parent must fail.
    if let Some(status) = preflight_fix(&report.fix_commit, &parent, &mut session, &mut warnings)? {
        let probes = session.probes;
        worktree.cleanup()?;
        return Ok(VerificationReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            bad_commit: parent,
            fix_commit: Some(report.fix_commit.clone()),
            good_commit: None,
            status,
            bisect: None,
            reverts: Vec::new(),
            probes,
            warnings,
        });
    }

    let stage1_candidates: Vec<CommitId> = report
        .candidates
        .iter()
        .filter(|c| !c.cosmetic_only)
        .map(|c| c.commit.clone())
        .collect();

    let (good_commit, bisect_outcome) = find_and_bisect(
        repo,
        &parent,
        &stage1_candidates,
        config,
        &mut session,
        &mut warnings,
    )?;

    let revert_targets = collect_revert_targets(
        bisect_outcome.as_ref(),
        &stage1_candidates,
        config.verify_top_reverts,
    );
    let reverts = run_revert_checks(repo, &parent, &revert_targets, &mut session)?;

    let probes = session.probes;
    worktree.cleanup()?;

    Ok(VerificationReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        bad_commit: parent,
        fix_commit: Some(report.fix_commit.clone()),
        good_commit,
        status: VerificationStatus::Completed,
        bisect: bisect_outcome,
        reverts,
        probes,
        warnings,
    })
}

/// Runs standalone failure localization (`git-cause verify`) without a fix commit.
///
/// # Errors
///
/// Propagates git subprocess, worktree, and repro-spawning errors.
pub fn verify_standalone(
    repo: &impl GitRepo,
    repo_root: &Path,
    bad_rev: &str,
    runner: &impl ReproRunner,
    config: &VerifyConfig,
) -> Result<VerificationReport> {
    let bad = repo.resolve_commit(bad_rev)?;
    let worktree = WorktreeGuard::create(repo_root, &bad)?;
    let mut session = ProbeSession::new(&worktree, runner);
    let mut warnings = Vec::new();

    let bad_outcome = session.probe_commit(&bad, ProbePhase::PreFlightBad)?;
    if bad_outcome.is_pass() {
        let probes = session.probes;
        worktree.cleanup()?;
        warnings.push(format!(
            "repro passed on bad commit {}; bug did not reproduce",
            bad.short()
        ));
        return Ok(VerificationReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            bad_commit: bad,
            fix_commit: None,
            good_commit: None,
            status: VerificationStatus::InvalidReproBadPassed,
            bisect: None,
            reverts: Vec::new(),
            probes,
            warnings,
        });
    }
    if bad_outcome.is_untestable() {
        let probes = session.probes;
        worktree.cleanup()?;
        warnings.push(format!(
            "repro was untestable on bad commit {} ({bad_outcome:?})",
            bad.short()
        ));
        return Ok(VerificationReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            bad_commit: bad,
            fix_commit: None,
            good_commit: None,
            status: VerificationStatus::InvalidReproUntestable,
            bisect: None,
            reverts: Vec::new(),
            probes,
            warnings,
        });
    }

    let (good_commit, bisect_outcome) =
        find_and_bisect(repo, &bad, &[], config, &mut session, &mut warnings)?;

    let revert_targets = collect_revert_targets(bisect_outcome.as_ref(), &[], 1);
    let reverts = run_revert_checks(repo, &bad, &revert_targets, &mut session)?;

    let probes = session.probes;
    worktree.cleanup()?;

    Ok(VerificationReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        bad_commit: bad,
        fix_commit: None,
        good_commit,
        status: VerificationStatus::Completed,
        bisect: bisect_outcome,
        reverts,
        probes,
        warnings,
    })
}

fn preflight_fix(
    fix_commit: &CommitId,
    parent: &CommitId,
    session: &mut ProbeSession<'_, impl ReproRunner>,
    warnings: &mut Vec<String>,
) -> Result<Option<VerificationStatus>> {
    let fix_outcome = session.probe_commit(fix_commit, ProbePhase::PreFlightFix)?;
    if !fix_outcome.is_pass() {
        warnings.push(format!(
            "repro did not pass on fix commit {} ({fix_outcome:?})",
            fix_commit.short()
        ));
        return Ok(Some(VerificationStatus::InvalidReproFixFailed));
    }
    let bad_outcome = session.probe_commit(parent, ProbePhase::PreFlightBad)?;
    if bad_outcome.is_pass() {
        warnings.push(format!(
            "repro already passed on pre-fix parent {}; bug did not reproduce",
            parent.short()
        ));
        return Ok(Some(VerificationStatus::InvalidReproBadPassed));
    }
    if bad_outcome.is_untestable() {
        warnings.push(format!(
            "repro was untestable on pre-fix parent {} ({bad_outcome:?})",
            parent.short()
        ));
        return Ok(Some(VerificationStatus::InvalidReproUntestable));
    }
    Ok(None)
}

enum BracketResult {
    Found { good: CommitId, bad: CommitId },
    Terminated(BisectOutcome),
}

fn find_and_bisect(
    repo: &impl GitRepo,
    bad: &CommitId,
    stage1_candidates: &[CommitId],
    config: &VerifyConfig,
    session: &mut ProbeSession<'_, impl ReproRunner>,
    warnings: &mut Vec<String>,
) -> Result<(Option<CommitId>, Option<BisectOutcome>)> {
    let bracket = if let Some(ref good_rev) = config.good_rev {
        resolve_explicit_good(repo, good_rev, bad, session, warnings)?
    } else if let Some(fast) = try_candidate_parent_fast_path(
        repo,
        bad,
        stage1_candidates,
        config.verify_top_reverts,
        session,
    )? {
        fast
    } else {
        find_good_by_backoff(repo, bad, config.max_backoff_depth, session)?
    };

    match bracket {
        BracketResult::Terminated(outcome) => Ok((None, Some(outcome))),
        BracketResult::Found {
            good,
            bad: narrow_bad,
        } => {
            let edges = repo.rev_list_parents(&good, &narrow_bad)?;
            let mut graph = BisectGraph::new(narrow_bad, edges);
            // Seed with any already-probed outcomes inside the subgraph (apply passes first,
            // then oldest-to-newest failures so we never waste a duplicate probe).
            let memo_snapshot: Vec<(CommitId, ReproOutcome)> =
                session.memo.iter().map(|(k, v)| (k.clone(), *v)).collect();
            for (commit, outcome) in &memo_snapshot {
                if graph.contains_remaining(commit) && outcome.is_untestable() {
                    graph.record_outcome(commit, *outcome);
                }
            }
            for (commit, outcome) in &memo_snapshot {
                if graph.contains_remaining(commit) && outcome.is_pass() {
                    graph.record_outcome(commit, *outcome);
                }
            }
            for (commit, outcome) in &memo_snapshot {
                if graph.contains_remaining(commit) && outcome.is_fail() {
                    graph.record_outcome(commit, *outcome);
                }
            }

            let bisect_outcome = run_bisect(&mut graph, |commit| {
                session.probe_commit(commit, ProbePhase::Bisect)
            })?;
            Ok((Some(good), Some(bisect_outcome)))
        }
    }
}

fn resolve_explicit_good(
    repo: &impl GitRepo,
    good_rev: &str,
    bad: &CommitId,
    session: &mut ProbeSession<'_, impl ReproRunner>,
    warnings: &mut Vec<String>,
) -> Result<BracketResult> {
    let good = repo.resolve_commit(good_rev)?;
    if good == *bad {
        warnings.push("supplied --good revision equals the failing commit".to_owned());
        return Ok(BracketResult::Terminated(BisectOutcome::EmptyRange));
    }
    if !repo.is_ancestor(&good, bad)? {
        warnings.push(format!(
            "supplied --good revision {} is not an ancestor of {}",
            good.short(),
            bad.short()
        ));
        return Ok(BracketResult::Terminated(BisectOutcome::EmptyRange));
    }
    let outcome = session.probe_commit(&good, ProbePhase::Backoff)?;
    if !outcome.is_pass() {
        warnings.push(format!(
            "supplied --good revision {} did not pass ({outcome:?})",
            good.short()
        ));
        return Ok(BracketResult::Terminated(
            BisectOutcome::NoGoodCommitFound {
                oldest_tested: good,
            },
        ));
    }
    Ok(BracketResult::Found {
        good,
        bad: bad.clone(),
    })
}

fn try_candidate_parent_fast_path(
    repo: &impl GitRepo,
    bad: &CommitId,
    candidates: &[CommitId],
    limit: usize,
    session: &mut ProbeSession<'_, impl ReproRunner>,
) -> Result<Option<BracketResult>> {
    let probe_limit = limit.min(5);
    for candidate in candidates.iter().take(probe_limit) {
        let meta = repo.commit_meta(candidate)?;
        let Some(first_parent) = meta.parents.first() else {
            continue;
        };
        if !repo.is_ancestor(first_parent, bad)? {
            continue;
        }
        let parent_outcome = session.probe_commit(first_parent, ProbePhase::CandidateParent)?;
        if !parent_outcome.is_pass() {
            continue;
        }
        let cand_outcome = session.probe_commit(candidate, ProbePhase::CandidateParent)?;
        if cand_outcome.is_fail() {
            return Ok(Some(BracketResult::Found {
                good: first_parent.clone(),
                bad: candidate.clone(),
            }));
        }
    }
    Ok(None)
}

fn find_good_by_backoff(
    repo: &impl GitRepo,
    bad: &CommitId,
    max_depth: usize,
    session: &mut ProbeSession<'_, impl ReproRunner>,
) -> Result<BracketResult> {
    let chain = repo.first_parent_chain(bad, max_depth.max(2))?;
    if chain.len() <= 1 {
        let meta = repo.commit_meta(bad)?;
        if meta.parents.is_empty() {
            return Ok(BracketResult::Terminated(BisectOutcome::BugPresentAtRoot {
                root: bad.clone(),
            }));
        }
        return Ok(BracketResult::Terminated(
            BisectOutcome::NoGoodCommitFound {
                oldest_tested: bad.clone(),
            },
        ));
    }

    let last_idx = chain.len() - 1;
    let mut offsets = Vec::new();
    let mut step = 1usize;
    while step < last_idx {
        offsets.push(step);
        step = step.saturating_mul(2);
    }
    offsets.push(last_idx);

    let mut narrow_bad = bad.clone();
    for offset in offsets {
        let Some(commit) = chain.get(offset) else {
            continue;
        };
        let outcome = session.probe_commit(commit, ProbePhase::Backoff)?;
        if outcome.is_pass() {
            return Ok(BracketResult::Found {
                good: commit.clone(),
                bad: narrow_bad,
            });
        }
        if outcome.is_fail() {
            narrow_bad = commit.clone();
        }
    }

    let oldest = chain.last().cloned().unwrap_or_else(|| bad.clone());
    let oldest_meta = repo.commit_meta(&oldest)?;
    if oldest_meta.parents.is_empty() && session.memo.get(&oldest).is_some_and(|o| o.is_fail()) {
        return Ok(BracketResult::Terminated(BisectOutcome::BugPresentAtRoot {
            root: oldest,
        }));
    }
    Ok(BracketResult::Terminated(
        BisectOutcome::NoGoodCommitFound {
            oldest_tested: oldest,
        },
    ))
}

fn collect_revert_targets(
    bisect: Option<&BisectOutcome>,
    stage1_candidates: &[CommitId],
    max_stage1: usize,
) -> Vec<CommitId> {
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    if let Some(BisectOutcome::ExactFirstBad { commit }) = bisect
        && seen.insert(commit.clone())
    {
        targets.push(commit.clone());
    }
    for commit in stage1_candidates.iter().take(max_stage1) {
        if seen.insert(commit.clone()) {
            targets.push(commit.clone());
        }
    }
    targets
}

fn run_revert_checks(
    repo: &impl GitRepo,
    baseline: &CommitId,
    targets: &[CommitId],
    session: &mut ProbeSession<'_, impl ReproRunner>,
) -> Result<Vec<CandidateRevertResult>> {
    let mut results = Vec::with_capacity(targets.len());
    for commit in targets {
        let meta = repo.commit_meta(commit)?;
        session.worktree.checkout(baseline)?;
        let apply = session
            .worktree
            .try_revert_no_commit(commit, meta.parents.len())?;
        let (verdict, duration_ms, probe_outcome) = match apply {
            RevertApplyOutcome::RootCommit => (RevertVerdict::RootCommit, 0, None),
            RevertApplyOutcome::Conflict => (RevertVerdict::Conflict, 0, None),
            RevertApplyOutcome::Clean => {
                let exec = session.runner.run(session.worktree.path())?;
                let v = match exec.outcome {
                    ReproOutcome::Pass => RevertVerdict::ConfirmedFixByRevert,
                    ReproOutcome::Fail { .. } => RevertVerdict::RevertDidNotFix,
                    ReproOutcome::Skip | ReproOutcome::TimedOut => RevertVerdict::Untestable,
                };
                (v, exec.duration_ms, Some(exec.outcome))
            }
        };
        if let Some(outcome) = probe_outcome {
            session.probes.push(ProbeRecord {
                commit: commit.clone(),
                phase: ProbePhase::CandidateRevert,
                outcome,
                duration_ms,
            });
        }
        results.push(CandidateRevertResult {
            commit: commit.clone(),
            verdict,
            duration_ms,
        });
    }
    Ok(results)
}
