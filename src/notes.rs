//! Persistent causal graph stored in `refs/notes/cause` with history-rewrite reconciliation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::candidates::{EvidenceItem, EvidenceKind};
use crate::error::{CauseError, Result};
use crate::git::GitRepo;
use crate::metadata::CommitMeta;
use crate::ranking::CauseReport;
use crate::types::{AbstainReason, CommitId, Confidence};

/// Git notes reference name (`refs/notes/cause`).
pub const CAUSE_NOTES_REF: &str = "cause";

/// Current on-disk causal note schema version.
pub const NOTE_SCHEMA_VERSION: u32 = 1;

/// Monotonic epistemic strength tier for an attributed causal verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier {
    /// Analysis abstained or produced no candidate causal commit.
    Abstain,
    /// Unverified deterministic attribution with `Confidence::Low`.
    HeuristicLow,
    /// Unverified deterministic attribution with `Confidence::Medium`.
    HeuristicMedium,
    /// LLM-adjudicated attribution without `Confidence::High` or repro verification.
    LlmAdjudicated,
    /// Deterministic `Confidence::High` attribution without worktree repro verification.
    DeterministicHigh,
    /// Candidate revert cleanly fixed the failing reproduction command.
    VerifiedRevert,
    /// Worktree DAG bisection isolated the exact first-bad commit.
    VerifiedBisect,
    /// Both DAG bisection and clean candidate revert confirmed the commit.
    VerifiedBisectRevert,
}

impl EvidenceTier {
    /// Stable lowercase label used in trailers, JSON diagnostics, and CLI output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Abstain => "abstain",
            Self::HeuristicLow => "heuristic_low",
            Self::HeuristicMedium => "heuristic_medium",
            Self::LlmAdjudicated => "llm_adjudicated",
            Self::DeterministicHigh => "deterministic_high",
            Self::VerifiedRevert => "verified_revert",
            Self::VerifiedBisect => "verified_bisect",
            Self::VerifiedBisectRevert => "verified_bisect_revert",
        }
    }

    /// Returns `true` when backed by worktree reproduction verification (revert and/or bisect).
    #[must_use]
    pub const fn is_repro_verified(self) -> bool {
        matches!(
            self,
            Self::VerifiedRevert | Self::VerifiedBisect | Self::VerifiedBisectRevert
        )
    }

    /// Derives the monotonic evidence tier from confidence, cause presence, and verification mode.
    ///
    /// `Confidence::High` is checked before `"llm"` so LLM adjudication never downgrades a
    /// high-confidence deterministic verdict.
    #[must_use]
    pub fn derive(confidence: Confidence, has_cause: bool, verified_by: Option<&str>) -> Self {
        if confidence == Confidence::Abstain || !has_cause {
            return Self::Abstain;
        }
        match verified_by {
            Some("bisect+revert") => Self::VerifiedBisectRevert,
            Some("bisect") => Self::VerifiedBisect,
            Some("revert") => Self::VerifiedRevert,
            _ if confidence == Confidence::High => Self::DeterministicHigh,
            Some("llm") => Self::LlmAdjudicated,
            _ if confidence == Confidence::Medium => Self::HeuristicMedium,
            _ => Self::HeuristicLow,
        }
    }
}

/// Extracts the highest confirmation method recorded on the top candidate of `report`.
#[must_use]
pub fn report_verified_by(report: &CauseReport) -> Option<&'static str> {
    if report.confidence == Confidence::Abstain {
        return None;
    }
    let cand = report.candidates.first()?;
    if let Some(ref v) = cand.verification {
        let bisect = v.bisect_exact_first_bad;
        let revert = matches!(
            v.revert,
            Some(crate::verify::RevertVerdict::ConfirmedFixByRevert)
        );
        match (bisect, revert) {
            (true, true) => return Some("bisect+revert"),
            (true, false) => return Some("bisect"),
            (false, true) => return Some("revert"),
            (false, false) => {}
        }
    }
    cand.evidence.iter().find_map(|e| {
        if matches!(e.kind, EvidenceKind::LlmAdjudicated { .. }) {
            Some("llm")
        } else {
            None
        }
    })
}

/// Computes the monotonic [`EvidenceTier`] for a completed [`CauseReport`].
#[must_use]
pub fn report_evidence_tier(report: &CauseReport) -> EvidenceTier {
    let has_cause = report.confidence != Confidence::Abstain && !report.candidates.is_empty();
    EvidenceTier::derive(report.confidence, has_cause, report_verified_by(report))
}

/// Validates whether `report` satisfies proof-of-evidence persistence requirements.
///
/// Always rejects abstentions or reports with no candidate commit.
///
/// # Errors
///
/// Returns a human-readable warning message explaining which gate refused persistence.
pub fn evaluate_save_note_gate(
    report: &CauseReport,
    min_confidence: Option<Confidence>,
    min_tier: Option<EvidenceTier>,
    require_verified: bool,
) -> std::result::Result<EvidenceTier, String> {
    if report.confidence == Confidence::Abstain || report.candidates.is_empty() {
        return Err("note not saved: analysis abstained (no causal commit to record)".to_owned());
    }
    let tier = report_evidence_tier(report);
    if require_verified && !tier.is_repro_verified() {
        return Err(format!(
            "note not saved: evidence tier '{}' is not repro-verified (--require-verified)",
            tier.as_str()
        ));
    }
    if let Some(req_tier) = min_tier
        && tier < req_tier
    {
        return Err(format!(
            "note not saved: evidence tier '{}' is below --min-tier '{}'",
            tier.as_str(),
            req_tier.as_str()
        ));
    }
    if let Some(req_conf) = min_confidence
        && confidence_rank(report.confidence) < confidence_rank(req_conf)
    {
        return Err(format!(
            "note not saved: confidence '{}' is below --min-confidence '{}'",
            format_confidence_label(report.confidence),
            format_confidence_label(req_conf)
        ));
    }
    Ok(tier)
}

const fn confidence_rank(confidence: Confidence) -> u8 {
    match confidence {
        Confidence::Abstain => 0,
        Confidence::Low => 1,
        Confidence::Medium => 2,
        Confidence::High => 3,
    }
}

/// Durable causal record stored as a git note on each analyzed fix commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CausalNote {
    /// Schema version (must equal [`NOTE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Fix commit SHA when the note was recorded.
    pub fix_commit: CommitId,
    /// Canonical `git patch-id --stable` of `fix_commit` for rewrite reconciliation.
    pub fix_patch_id: Option<String>,
    /// Fix commit subject line (stored purely for rewrite metadata fallback).
    pub fix_subject: String,
    /// Fix commit author name.
    pub fix_author: String,
    /// Fix commit author timestamp in seconds.
    pub fix_timestamp: i64,
    /// Attributed causal commit SHA (`None` when abstained).
    pub cause_commit: Option<CommitId>,
    /// Canonical `git patch-id --stable` of `cause_commit`.
    pub cause_patch_id: Option<String>,
    /// Causal commit subject line.
    pub cause_subject: Option<String>,
    /// Causal commit author name.
    pub cause_author: Option<String>,
    /// Causal commit author timestamp in seconds.
    pub cause_timestamp: Option<i64>,
    /// Calibrated confidence at the time of recording.
    pub confidence: Confidence,
    /// Monotonic proof-of-evidence tier recorded with the note (`None` on legacy v1 notes).
    #[serde(default)]
    pub evidence_tier: Option<EvidenceTier>,
    /// Abstention reason, if `confidence == Confidence::Abstain`.
    pub abstain_reason: Option<AbstainReason>,
    /// Primary symbol implicated, if any.
    pub primary_symbol: Option<String>,
    /// Files touched by extracted fix seeds.
    pub files: Vec<String>,
    /// `true` if the attributed commit was a coarse squash merge.
    pub is_coarse_squash: bool,
    /// Highest-tier confirmation method (`"bisect+revert"`, `"bisect"`, `"revert"`, `"llm"`).
    pub verified_by: Option<String>,
    /// Short `"why it was written this way"` explanation.
    pub rationale: Option<String>,
    /// Concise cited evidence lines.
    pub evidence_summary: Vec<String>,
}

impl CausalNote {
    /// Returns the stored [`EvidenceTier`], or derives it for legacy v1 notes lacking the field.
    #[must_use]
    pub fn effective_evidence_tier(&self) -> EvidenceTier {
        self.evidence_tier.unwrap_or_else(|| {
            EvidenceTier::derive(
                self.confidence,
                self.cause_commit.is_some(),
                self.verified_by.as_deref(),
            )
        })
    }
}

/// How a stored [`CausalNote`] resolved against the current repository history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoteResolution {
    /// Recorded SHAs are directly reachable in the current history.
    Exact,
    /// One or more SHAs were rewritten and matched uniquely via `git patch-id --stable`.
    ReconciledByPatchId {
        /// Originally recorded fix SHA.
        original_fix: CommitId,
        /// Reconciled reachable fix SHA.
        resolved_fix: CommitId,
        /// Originally recorded cause SHA, if any.
        original_cause: Option<CommitId>,
        /// Reconciled reachable cause SHA, if any.
        resolved_cause: Option<CommitId>,
    },
    /// One or more SHAs were rewritten and matched uniquely via `(subject, author, timestamp)`.
    ReconciledByMetadata {
        /// Originally recorded fix SHA.
        original_fix: CommitId,
        /// Reconciled reachable fix SHA.
        resolved_fix: CommitId,
        /// Originally recorded cause SHA, if any.
        original_cause: Option<CommitId>,
        /// Reconciled reachable cause SHA, if any.
        resolved_cause: Option<CommitId>,
    },
    /// At least one referenced SHA could not be mapped to current reachable history.
    Stale {
        /// Missing commit SHAs.
        missing_commits: Vec<CommitId>,
    },
}

/// A causal note paired with its reconciled SHAs in the current history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciledNote {
    /// Original note payload.
    pub note: CausalNote,
    /// Effective fix SHA (reconciled when rewritten).
    pub effective_fix: CommitId,
    /// Effective cause SHA (reconciled when rewritten).
    pub effective_cause: Option<CommitId>,
    /// Resolution classification.
    pub resolution: NoteResolution,
}

/// JSON envelope returned by `git-cause notes list --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotesListReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Reconciled causal notes in deterministic order.
    pub notes: Vec<ReconciledNote>,
}

/// In-memory causal graph built from `refs/notes/cause` and reconciled against `HEAD`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CausalGraph {
    notes: Vec<ReconciledNote>,
    by_fix: BTreeMap<CommitId, usize>,
    by_cause: BTreeMap<CommitId, Vec<usize>>,
}

impl CausalGraph {
    /// Builds an indexed causal graph from reconciled notes.
    #[must_use]
    pub fn from_notes(notes: Vec<ReconciledNote>) -> Self {
        let mut by_fix = BTreeMap::new();
        let mut by_cause: BTreeMap<CommitId, Vec<usize>> = BTreeMap::new();
        for (idx, item) in notes.iter().enumerate() {
            by_fix.insert(item.effective_fix.clone(), idx);
            if let Some(ref cause) = item.effective_cause {
                by_cause.entry(cause.clone()).or_default().push(idx);
            }
        }
        Self {
            notes,
            by_fix,
            by_cause,
        }
    }

    /// Returns all reconciled notes in deterministic order (sorted by effective fix SHA).
    #[must_use]
    pub fn notes(&self) -> &[ReconciledNote] {
        &self.notes
    }

    /// Finds the causal note attached to `fix_commit`.
    #[must_use]
    pub fn find_by_fix(&self, fix_commit: &CommitId) -> Option<&ReconciledNote> {
        let idx = *self.by_fix.get(fix_commit)?;
        self.notes.get(idx)
    }

    /// Finds all later fix notes that cite `cause_commit` as their defect introduction.
    #[must_use]
    pub fn find_fixes_for_cause(&self, cause_commit: &CommitId) -> Vec<&ReconciledNote> {
        let Some(indices) = self.by_cause.get(cause_commit) else {
            return Vec::new();
        };
        indices
            .iter()
            .filter_map(|&idx| self.notes.get(idx))
            .collect()
    }

    /// Traces `start_fix -> cause -> cause_of_cause -> ...` with cycle protection.
    #[must_use]
    pub fn trace_chain(&self, start_fix: &CommitId) -> Vec<CommitId> {
        let mut chain = Vec::new();
        let mut visited = BTreeSet::new();
        let mut current = start_fix.clone();
        while visited.insert(current.clone()) {
            chain.push(current.clone());
            let Some(note) = self.find_by_fix(&current) else {
                break;
            };
            let Some(next) = note.effective_cause.clone() else {
                break;
            };
            current = next;
        }
        chain
    }
}

/// Serializes a [`CausalNote`] with human-readable git trailers above a JSON payload.
///
/// # Errors
///
/// Returns [`CauseError::Json`] if serialization fails.
pub fn format_causal_note(note: &CausalNote) -> Result<String> {
    let mut lines = vec![
        format!("Cause-Schema: {}", note.schema_version),
        format!(
            "Causal: {}",
            note.cause_commit
                .as_ref()
                .map_or("abstain", CommitId::as_str)
        ),
        format!("Confidence: {}", format_confidence_label(note.confidence)),
        format!("Evidence-Tier: {}", note.effective_evidence_tier().as_str()),
    ];
    if let Some(ref sym) = note.primary_symbol {
        lines.push(format!("Symbol: {}", sanitize_trailer_value(sym)));
    }
    if let Some(ref ver) = note.verified_by {
        lines.push(format!("Verified: {}", sanitize_trailer_value(ver)));
    }
    if let Some(ref rat) = note.rationale {
        lines.push(format!("Rationale: {}", sanitize_trailer_value(rat)));
    }
    let json = serde_json::to_string_pretty(note)?;
    Ok(format!("{}\n---\n{json}\n", lines.join("\n")))
}

/// Parses a [`CausalNote`] from either dual-view trailer+JSON format or raw JSON.
///
/// # Errors
///
/// Returns [`CauseError::NoteError`] or [`CauseError::Json`] if parsing fails
/// or the schema version is unsupported.
pub fn parse_causal_note(raw: &str) -> Result<CausalNote> {
    let json_part = raw
        .split_once("\n---\n")
        .map_or_else(|| raw.trim(), |(_, tail)| tail.trim());
    let note: CausalNote = serde_json::from_str(json_part)?;
    if note.schema_version != NOTE_SCHEMA_VERSION {
        return Err(CauseError::NoteError {
            detail: format!(
                "unsupported causal note schema version {} (expected {NOTE_SCHEMA_VERSION})",
                note.schema_version
            ),
        });
    }
    Ok(note)
}

/// Constructs a [`CausalNote`] from a completed [`CauseReport`].
///
/// # Errors
///
/// Propagates git metadata and patch-id errors.
pub fn note_from_report(repo: &impl GitRepo, report: &CauseReport) -> Result<CausalNote> {
    let fix_meta = repo.commit_meta(&report.fix_commit)?;
    let fix_patch_id = repo.commit_patch_id(&report.fix_commit)?;

    let top = if report.confidence == Confidence::Abstain {
        None
    } else {
        report.candidates.first()
    };

    let (cause_commit, cause_patch_id, cause_subject, cause_author, cause_timestamp) =
        if let Some(cand) = top {
            let meta = repo.commit_meta(&cand.commit)?;
            let pid = repo.commit_patch_id(&cand.commit)?;
            (
                Some(cand.commit.clone()),
                pid,
                Some(meta.subject),
                Some(meta.author_name),
                Some(meta.timestamp),
            )
        } else {
            (None, None, None, None, None)
        };

    let verified_by = report_verified_by(report).map(str::to_owned);
    let evidence_tier = Some(report_evidence_tier(report));

    let rationale = top.and_then(|cand| {
        cand.evidence
            .iter()
            .find_map(|e| match &e.kind {
                EvidenceKind::LlmAdjudicated { rationale, .. } if !rationale.trim().is_empty() => {
                    Some(rationale.clone())
                }
                _ => None,
            })
            .or_else(|| {
                report.adjudication.as_ref().and_then(|adj| {
                    if adj.cause_commit.as_ref() == Some(&cand.commit) {
                        adj.rationale.clone()
                    } else {
                        None
                    }
                })
            })
    });

    let evidence_summary = top
        .map(|cand| cand.evidence.iter().map(summarize_evidence).collect())
        .unwrap_or_default();

    Ok(CausalNote {
        schema_version: NOTE_SCHEMA_VERSION,
        fix_commit: report.fix_commit.clone(),
        fix_patch_id,
        fix_subject: fix_meta.subject,
        fix_author: fix_meta.author_name,
        fix_timestamp: fix_meta.timestamp,
        cause_commit,
        cause_patch_id,
        cause_subject,
        cause_author,
        cause_timestamp,
        confidence: report.confidence,
        evidence_tier,
        abstain_reason: report.abstain_reason,
        primary_symbol: top.and_then(|c| c.primary_symbol.clone()),
        files: report.fix_profile.files.clone(),
        is_coarse_squash: top.is_some_and(|c| c.is_coarse_squash),
        verified_by,
        rationale,
        evidence_summary,
    })
}

/// Builds and persists a causal note onto `report.fix_commit` in `refs/notes/cause`.
///
/// # Errors
///
/// Propagates git or serialization errors.
pub fn save_causal_note(repo: &impl GitRepo, report: &CauseReport) -> Result<CausalNote> {
    let note = note_from_report(repo, report)?;
    let formatted = format_causal_note(&note)?;
    repo.write_note(CAUSE_NOTES_REF, &report.fix_commit, &formatted)?;
    Ok(note)
}

/// Loads and parses the causal note attached to `commit`, if present.
///
/// # Errors
///
/// Propagates git read or note parse errors.
pub fn load_causal_note(repo: &impl GitRepo, commit: &CommitId) -> Result<Option<CausalNote>> {
    let Some(raw) = repo.read_note(CAUSE_NOTES_REF, commit)? else {
        return Ok(None);
    };
    Ok(Some(parse_causal_note(&raw)?))
}

/// Loads all notes from `refs/notes/cause` and reconciles rewritten SHAs against `head_rev`.
///
/// Patch IDs for reachable commits are computed lazily only when at least one note
/// references a commit SHA that is no longer reachable from `head_rev`.
///
/// # Errors
///
/// Propagates git errors or invalid note payloads.
pub fn load_reconciled_graph(
    repo: &impl GitRepo,
    head_rev: &str,
    scan_limit: usize,
) -> Result<CausalGraph> {
    let entries = repo.list_notes(CAUSE_NOTES_REF)?;
    if entries.is_empty() {
        return Ok(CausalGraph::default());
    }

    let head_commit = repo.resolve_commit(head_rev)?;
    let reachable_metas = repo.list_reachable_commits(head_rev, scan_limit)?;
    let scanned_set: BTreeSet<CommitId> = reachable_metas.iter().map(|m| m.id.clone()).collect();
    let mut reachability = Reachability {
        repo,
        head: &head_commit,
        scanned: &scanned_set,
        cache: BTreeMap::new(),
    };

    let mut parsed_notes = Vec::with_capacity(entries.len());
    let mut needs_reconcile = false;
    for (_, target_commit) in entries {
        if let Some(raw) = repo.read_note(CAUSE_NOTES_REF, &target_commit)? {
            let note = parse_causal_note(&raw)?;
            let fix_ok = reachability.is_reachable(&note.fix_commit)?;
            let cause_ok = match &note.cause_commit {
                None => true,
                Some(cause) => reachability.is_reachable(cause)?,
            };
            if !fix_ok || !cause_ok {
                needs_reconcile = true;
            }
            parsed_notes.push((note, fix_ok, cause_ok));
        }
    }

    let index = if needs_reconcile {
        Some(ReachableIndex::build(
            repo,
            head_rev,
            scan_limit,
            &reachable_metas,
        )?)
    } else {
        None
    };

    let mut reconciled = Vec::with_capacity(parsed_notes.len());
    for (note, fix_ok, cause_ok) in parsed_notes {
        reconciled.push(reconcile_note(note, fix_ok, cause_ok, index.as_ref()));
    }
    reconciled.sort_by(|a, b| {
        a.effective_fix
            .cmp(&b.effective_fix)
            .then_with(|| resolution_rank(&a.resolution).cmp(&resolution_rank(&b.resolution)))
    });
    // If two stored notes reconcile onto the same effective fix commit, keep the
    // strongest resolution (Exact > patch-id > metadata > stale) deterministically.
    let mut deduped: Vec<ReconciledNote> = Vec::with_capacity(reconciled.len());
    for item in reconciled {
        if deduped
            .last()
            .is_some_and(|prev| prev.effective_fix == item.effective_fix)
        {
            continue;
        }
        deduped.push(item);
    }
    Ok(CausalGraph::from_notes(deduped))
}

const fn resolution_rank(resolution: &NoteResolution) -> u8 {
    match resolution {
        NoteResolution::Exact => 0,
        NoteResolution::ReconciledByPatchId { .. } => 1,
        NoteResolution::ReconciledByMetadata { .. } => 2,
        NoteResolution::Stale { .. } => 3,
    }
}

/// Exact reachability check against `head`; only commits outside the scanned window
/// pay for extra `rev-parse` + `merge-base` subprocesses (memoized per commit).
struct Reachability<'a, G: GitRepo> {
    repo: &'a G,
    head: &'a CommitId,
    scanned: &'a BTreeSet<CommitId>,
    cache: BTreeMap<CommitId, bool>,
}

impl<G: GitRepo> Reachability<'_, G> {
    fn is_reachable(&mut self, commit: &CommitId) -> Result<bool> {
        if self.scanned.contains(commit) {
            return Ok(true);
        }
        if let Some(&cached) = self.cache.get(commit) {
            return Ok(cached);
        }
        let present = self.repo.resolve_optional(commit.as_str())?.as_ref() == Some(commit);
        let reachable = present && self.repo.is_ancestor(commit, self.head)?;
        self.cache.insert(commit.clone(), reachable);
        Ok(reachable)
    }
}

struct ReachableIndex {
    by_patch_id: BTreeMap<String, Vec<CommitId>>,
    by_metadata: BTreeMap<(String, String, i64), Vec<CommitId>>,
}

impl ReachableIndex {
    fn build(repo: &impl GitRepo, rev: &str, limit: usize, metas: &[CommitMeta]) -> Result<Self> {
        let mut by_patch_id: BTreeMap<String, Vec<CommitId>> = BTreeMap::new();
        for (commit, pid) in repo.reachable_patch_ids(rev, limit)? {
            by_patch_id.entry(pid).or_default().push(commit);
        }
        let mut by_metadata: BTreeMap<(String, String, i64), Vec<CommitId>> = BTreeMap::new();
        for meta in metas {
            by_metadata
                .entry((
                    meta.subject.clone(),
                    meta.author_name.clone(),
                    meta.timestamp,
                ))
                .or_default()
                .push(meta.id.clone());
        }
        Ok(Self {
            by_patch_id,
            by_metadata,
        })
    }

    fn resolve(
        &self,
        patch_id: Option<&str>,
        meta_key: Option<(&str, &str, i64)>,
    ) -> Option<(CommitId, bool)> {
        if let Some(pid) = patch_id
            && let Some(matches) = self.by_patch_id.get(pid)
        {
            if matches.len() == 1
                && let Some(only) = matches.first()
            {
                return Some((only.clone(), true));
            }
            // Disambiguate identical patch IDs via metadata fingerprint when available.
            if let Some((subj, author, ts)) = meta_key
                && let Some(meta_matches) =
                    self.by_metadata
                        .get(&(subj.to_owned(), author.to_owned(), ts))
            {
                let overlap: Vec<&CommitId> = matches
                    .iter()
                    .filter(|m| meta_matches.contains(m))
                    .collect();
                if overlap.len() == 1
                    && let Some(&only) = overlap.first()
                {
                    return Some((only.clone(), true));
                }
            }
        }
        if let Some((subj, author, ts)) = meta_key
            && let Some(meta_matches) =
                self.by_metadata
                    .get(&(subj.to_owned(), author.to_owned(), ts))
            && meta_matches.len() == 1
            && let Some(only) = meta_matches.first()
        {
            return Some((only.clone(), false));
        }
        None
    }
}

fn reconcile_note(
    note: CausalNote,
    fix_reachable: bool,
    cause_reachable: bool,
    index: Option<&ReachableIndex>,
) -> ReconciledNote {
    let mut missing = Vec::new();
    let mut used_patch_id = false;
    let mut used_metadata = false;

    let effective_fix = if fix_reachable {
        note.fix_commit.clone()
    } else if let Some((resolved, via_pid)) = index.and_then(|idx| {
        idx.resolve(
            note.fix_patch_id.as_deref(),
            Some((&note.fix_subject, &note.fix_author, note.fix_timestamp)),
        )
    }) {
        if via_pid {
            used_patch_id = true;
        } else {
            used_metadata = true;
        }
        resolved
    } else {
        missing.push(note.fix_commit.clone());
        note.fix_commit.clone()
    };

    let effective_cause = match &note.cause_commit {
        None => None,
        Some(orig_cause) if cause_reachable => Some(orig_cause.clone()),
        Some(orig_cause) => {
            let meta_key = match (
                note.cause_subject.as_deref(),
                note.cause_author.as_deref(),
                note.cause_timestamp,
            ) {
                (Some(s), Some(a), Some(t)) => Some((s, a, t)),
                _ => None,
            };
            if let Some((resolved, via_pid)) =
                index.and_then(|idx| idx.resolve(note.cause_patch_id.as_deref(), meta_key))
            {
                if via_pid {
                    used_patch_id = true;
                } else {
                    used_metadata = true;
                }
                Some(resolved)
            } else {
                missing.push(orig_cause.clone());
                Some(orig_cause.clone())
            }
        }
    };

    let resolution = if !missing.is_empty() {
        NoteResolution::Stale {
            missing_commits: missing,
        }
    } else if used_patch_id {
        NoteResolution::ReconciledByPatchId {
            original_fix: note.fix_commit.clone(),
            resolved_fix: effective_fix.clone(),
            original_cause: note.cause_commit.clone(),
            resolved_cause: effective_cause.clone(),
        }
    } else if used_metadata {
        NoteResolution::ReconciledByMetadata {
            original_fix: note.fix_commit.clone(),
            resolved_fix: effective_fix.clone(),
            original_cause: note.cause_commit.clone(),
            resolved_cause: effective_cause.clone(),
        }
    } else {
        NoteResolution::Exact
    };

    ReconciledNote {
        note,
        effective_fix,
        effective_cause,
        resolution,
    }
}

fn summarize_evidence(item: &EvidenceItem) -> String {
    match &item.kind {
        EvidenceKind::DirectLineBlame { path, lines } => format!("blame {path}:{lines}"),
        EvidenceKind::BlamePeeledThroughCosmetic {
            path,
            lines,
            skipped_cosmetic,
        } => format!(
            "peeled past {} cosmetic commit(s) -> {path}:{lines}",
            skipped_cosmetic.len()
        ),
        EvidenceKind::SymbolIntroduced { path, symbol } => {
            format!("symbol introduced {symbol} in {path}")
        }
        EvidenceKind::SymbolBodyModified {
            path,
            symbol,
            hunk_distance,
        } => format!("symbol modified {symbol} in {path} (dist {hunk_distance})"),
        EvidenceKind::PickaxeTokenMatch { path, token } => format!("pickaxe '{token}' in {path}"),
        EvidenceKind::CrossFileTokenMatch {
            matched_path,
            token,
            ..
        } => format!("cross-file '{token}' in {matched_path}"),
        EvidenceKind::GuardRemoved { path, token, .. } => {
            format!("guard removed '{token}' in {path}")
        }
        EvidenceKind::OperandIntroduced { path, token, .. } => {
            format!("operand introduced '{token}' in {path}")
        }
        EvidenceKind::ContextAnchorBlame { path, lines } => format!("anchor {path}:{lines}"),
        EvidenceKind::BisectFirstBad => "bisect exact first-bad".to_owned(),
        EvidenceKind::RevertConfirmedFix => "revert confirmed fix".to_owned(),
        EvidenceKind::LlmAdjudicated { cited_evidence, .. } => {
            format!("llm adjudicated ({} citation(s))", cited_evidence.len())
        }
    }
}

const fn format_confidence_label(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "high",
        Confidence::Medium => "medium",
        Confidence::Low => "low",
        Confidence::Abstain => "abstain",
    }
}

fn sanitize_trailer_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> Result<CommitId> {
        CommitId::parse(&format!("{n:040x}"))
    }

    #[test]
    fn note_trailer_and_json_round_trip_and_schema_guard() -> Result<()> {
        let note = CausalNote {
            schema_version: NOTE_SCHEMA_VERSION,
            fix_commit: id(2)?,
            fix_patch_id: Some("a".repeat(40)),
            fix_subject: "fix bug".to_owned(),
            fix_author: "Alice".to_owned(),
            fix_timestamp: 100,
            cause_commit: Some(id(1)?),
            cause_patch_id: Some("b".repeat(40)),
            cause_subject: Some("bad commit".to_owned()),
            cause_author: Some("Bob".to_owned()),
            cause_timestamp: Some(50),
            confidence: Confidence::High,
            evidence_tier: Some(EvidenceTier::VerifiedBisectRevert),
            abstain_reason: None,
            primary_symbol: Some("Router::resolve".to_owned()),
            files: vec!["src/router.rs".to_owned()],
            is_coarse_squash: false,
            verified_by: Some("bisect+revert".to_owned()),
            rationale: Some("multi-line\nreason here".to_owned()),
            evidence_summary: vec!["bisect exact first-bad".to_owned()],
        };
        let formatted = format_causal_note(&note)?;
        assert!(formatted.contains("Causal: "));
        assert!(formatted.contains("Rationale: multi-line reason here\n"));
        assert_eq!(parse_causal_note(&formatted)?, note);

        let bad_schema = format!(
            "{{\"schema_version\":99,\"fix_commit\":\"{}\",\"fix_patch_id\":null,\"fix_subject\":\"\",\"fix_author\":\"\",\"fix_timestamp\":0,\"cause_commit\":null,\"cause_patch_id\":null,\"cause_subject\":null,\"cause_author\":null,\"cause_timestamp\":null,\"confidence\":\"abstain\",\"abstain_reason\":null,\"primary_symbol\":null,\"files\":[],\"is_coarse_squash\":false,\"verified_by\":null,\"rationale\":null,\"evidence_summary\":[]}}",
            id(1)?
        );
        assert!(parse_causal_note(&bad_schema).is_err());
        Ok(())
    }

    #[test]
    fn graph_traces_multihop_chain_and_breaks_cycles() -> Result<()> {
        let make = |fix: CommitId, cause: CommitId| ReconciledNote {
            note: CausalNote {
                schema_version: NOTE_SCHEMA_VERSION,
                fix_commit: fix.clone(),
                fix_patch_id: None,
                fix_subject: String::new(),
                fix_author: String::new(),
                fix_timestamp: 0,
                cause_commit: Some(cause.clone()),
                cause_patch_id: None,
                cause_subject: None,
                cause_author: None,
                cause_timestamp: None,
                confidence: Confidence::Medium,
                evidence_tier: None,
                abstain_reason: None,
                primary_symbol: None,
                files: vec![],
                is_coarse_squash: false,
                verified_by: None,
                rationale: None,
                evidence_summary: vec![],
            },
            effective_fix: fix,
            effective_cause: Some(cause),
            resolution: NoteResolution::Exact,
        };

        let graph = CausalGraph::from_notes(vec![make(id(3)?, id(2)?), make(id(2)?, id(1)?)]);
        assert_eq!(graph.trace_chain(&id(3)?), vec![id(3)?, id(2)?, id(1)?]);

        let cyclic = CausalGraph::from_notes(vec![make(id(1)?, id(2)?), make(id(2)?, id(1)?)]);
        assert_eq!(cyclic.trace_chain(&id(1)?), vec![id(1)?, id(2)?]);
        Ok(())
    }
}
