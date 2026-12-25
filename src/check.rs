//! PR and CI diff risk hook (`git-cause check` / `git-cause risk`).
//!
//! Inspects a diff (`base..head`, `base...head`, or single commit `<rev>`) and flags
//! hunks that touch prior bug-fix commits, known defect origins, or hotspot symbols
//! recorded in `refs/notes/cause` (and unrecorded conventional `fix:` commits even
//! when no notes exist yet).

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::candidates::CandidateConfig;
use crate::diff::{FileDiff, FileStatus, Hunk, parse_unified_diff};
use crate::error::Result;
use crate::git::GitRepo;
use crate::metadata::{CommitMeta, extract_fixes_targets};
use crate::notes::{CausalGraph, NoteResolution, load_reconciled_graph};
use crate::ranking::analyze_commit;
use crate::seed::is_primary_source_change;
use crate::symbols::{
    enclosing_symbol_in, extract_symbols, is_ast_cosmetic_equivalent, map_cosmetic_line_range,
    resolve_language,
};
use crate::types::{
    CommitId, Confidence, Language, LineNumber, LineRange, RepoPath, SymbolInfo,
    report_schema_version,
};

const DEFAULT_GRAPH_SCAN: usize = 500;

/// Calibrated regression risk level for a hunk or an entire diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// No regression-history risk signals detected.
    None,
    /// Low signal (e.g. unrecorded `fix:` commit touch).
    Low,
    /// Medium signal (e.g. known defect origin or hotspot symbol).
    Medium,
    /// High signal (e.g. stacked independent signals, such as a prior fix line inside a hotspot symbol).
    High,
}

impl RiskLevel {
    /// Stable lowercase label for text and JSON diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    fn from_score(score: f64) -> Self {
        if score >= 0.60 {
            Self::High
        } else if score >= 0.35 {
            Self::Medium
        } else if score >= 0.15 {
            Self::Low
        } else {
            Self::None
        }
    }
}

/// CLI `--fail-on` threshold controlling exit code `4` in CI workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailThreshold {
    /// Fail when overall risk is `low`, `medium`, or `high`.
    Low,
    /// Fail when overall risk is `medium` or `high`.
    Medium,
    /// Fail only when overall risk is `high`.
    High,
}

impl FailThreshold {
    /// Converts this CLI threshold into its corresponding [`RiskLevel`].
    #[must_use]
    pub const fn into_risk_level(self) -> RiskLevel {
        match self {
            Self::Low => RiskLevel::Low,
            Self::Medium => RiskLevel::Medium,
            Self::High => RiskLevel::High,
        }
    }
}

/// One concrete regression-history risk signal on a diff hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RiskSignal {
    /// Modified lines originate from a commit with a recorded `refs/notes/cause` fix note.
    PriorFixLine {
        /// Prior fix commit SHA.
        fix_commit: CommitId,
        /// Subject of the prior fix commit.
        fix_subject: String,
        /// Root cause SHA previously attributed to that fix, if any.
        original_cause: Option<CommitId>,
        /// Stored rationale explaining why the prior defect/fix happened.
        rationale: Option<String>,
        /// Monotonic proof-of-evidence tier from the recorded causal note.
        #[serde(default)]
        evidence_tier: Option<crate::notes::EvidenceTier>,
    },
    /// Modified lines originate from a commit cited as a defect cause by later fix notes.
    KnownDefectOrigin {
        /// Defect-introducing commit SHA.
        cause_commit: CommitId,
        /// Subject of the defect-introducing commit.
        cause_subject: String,
        /// Recorded fix commits that traced back to this origin.
        recorded_fixes: Vec<CommitId>,
    },
    /// The enclosing symbol has prior recorded bug fixes in `refs/notes/cause`.
    HotspotSymbol {
        /// Qualified symbol name.
        symbol: String,
        /// Count of non-stale recorded fixes implicating this symbol.
        defect_count: usize,
        /// Recorded fix SHAs implicating this symbol.
        recent_fixes: Vec<CommitId>,
    },
    /// Modified lines originate from an unrecorded conventional `fix:`/`Fixes:` commit.
    UnrecordedFixCommitTouch {
        /// Prior fix commit SHA.
        fix_commit: CommitId,
        /// Subject of the prior fix commit.
        fix_subject: String,
        /// Optional live causal trace SHA when `--trace` is enabled.
        traced_cause: Option<CommitId>,
    },
}

impl RiskSignal {
    const fn weight(&self) -> f64 {
        match self {
            Self::PriorFixLine { .. } => 0.55,
            Self::KnownDefectOrigin { .. } => 0.50,
            Self::HotspotSymbol { defect_count, .. } => {
                if *defect_count >= 2 {
                    0.50
                } else {
                    0.35
                }
            }
            Self::UnrecordedFixCommitTouch { .. } => 0.30,
        }
    }
}

/// Risk finding for a single modified hunk in the checked diff range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskFinding {
    /// Pre-image repository-relative path.
    pub path: RepoPath,
    /// Pre-image line range inspected in `base_commit`.
    pub lines: LineRange,
    /// Enclosing tree-sitter symbol in `base_commit`, if resolved.
    pub symbol: Option<String>,
    /// Classified risk level for this hunk.
    pub risk: RiskLevel,
    /// Clamped score in `[0.0, 1.0]`.
    pub score: crate::types::Score,
    /// Signals explaining why this hunk was flagged.
    pub signals: Vec<RiskSignal>,
}

/// Full report emitted by `git-cause check` / `git-cause risk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    /// JSON report schema version.
    #[serde(default = "report_schema_version")]
    pub schema_version: u32,
    /// Base commit of the checked diff.
    pub base_commit: CommitId,
    /// Head commit of the checked diff.
    pub head_commit: CommitId,
    /// Highest risk level across all findings (`none` when clean).
    pub overall_risk: RiskLevel,
    /// Highest risk score across all findings (`0.0` when clean).
    pub risk_score: crate::types::Score,
    /// Number of non-binary, non-skipped files inspected.
    pub files_checked: usize,
    /// Number of hunks blamed against `base_commit`.
    pub hunks_checked: usize,
    /// Flagged hunks sorted by descending score, then path and line range.
    pub findings: Vec<RiskFinding>,
    /// Non-fatal caveats (e.g. root commit).
    pub warnings: Vec<String>,
}

/// Evaluates regression-history risk for a git diff range (`A..B`, `A...B`, or single `<rev>`).
///
/// # Errors
///
/// Propagates git, diff parsing, note loading, and tree-sitter errors.
pub fn check_diff_risk(
    repo: &impl GitRepo,
    range_spec: &str,
    trace_uncached: bool,
    config: &CandidateConfig,
) -> Result<CheckReport> {
    let Some((base_commit, head_commit)) = resolve_check_range(repo, range_spec)? else {
        let head = repo.resolve_commit(range_spec)?;
        return Ok(CheckReport {
            schema_version: crate::types::REPORT_SCHEMA_VERSION,
            base_commit: head.clone(),
            head_commit: head,
            overall_risk: RiskLevel::None,
            risk_score: crate::types::Score::ZERO,
            files_checked: 0,
            hunks_checked: 0,
            findings: Vec::new(),
            warnings: vec!["target commit is a root commit; nothing to check".to_owned()],
        });
    };

    let diff_text = repo.diff_unified_zero(&base_commit, &head_commit)?;
    let files = parse_unified_diff(&diff_text)?;
    let graph = load_reconciled_graph(repo, base_commit.as_str(), DEFAULT_GRAPH_SCAN)?;
    let hotspots = build_symbol_hotspots(&graph);
    let has_primary = files.iter().any(is_primary_source_change);

    let mut ctx = CheckContext {
        repo,
        base: &base_commit,
        graph: &graph,
        hotspots: &hotspots,
        trace_uncached,
        config,
        trace_cache: BTreeMap::new(),
        peel_cache: BTreeMap::new(),
    };
    let mut files_checked = 0usize;
    let mut hunks_checked = 0usize;
    let mut findings = Vec::new();

    for file in &files {
        if let Some((hunks, mut file_findings)) = check_file(&mut ctx, file, has_primary)? {
            files_checked += 1;
            hunks_checked += hunks;
            findings.append(&mut file_findings);
        }
    }

    findings.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.lines.cmp(&b.lines))
    });
    let overall_risk = findings
        .iter()
        .map(|f| f.risk)
        .max()
        .unwrap_or(RiskLevel::None);
    let risk_score = findings
        .iter()
        .map(|f| f.score)
        .max()
        .unwrap_or(crate::types::Score::ZERO);

    Ok(CheckReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        base_commit,
        head_commit,
        overall_risk,
        risk_score,
        files_checked,
        hunks_checked,
        findings,
        warnings: Vec::new(),
    })
}

struct CheckContext<'a, G: GitRepo> {
    repo: &'a G,
    base: &'a CommitId,
    graph: &'a CausalGraph,
    hotspots: &'a BTreeMap<(String, String), Vec<CommitId>>,
    trace_uncached: bool,
    config: &'a CandidateConfig,
    trace_cache: BTreeMap<CommitId, Option<CommitId>>,
    /// Per-`(commit, path)` cosmetic-peel step: `Some((parent, language))` when the change is
    /// AST-cosmetic, `None` when it is not (or cannot be peeled). Avoids re-parsing the same
    /// blobs for every blamed line in a hunk.
    peel_cache: BTreeMap<(CommitId, RepoPath), Option<(CommitId, Language)>>,
}

impl<G: GitRepo> CheckContext<'_, G> {
    fn trace_fix_cause(&mut self, fix_commit: &CommitId) -> Result<Option<CommitId>> {
        if let Some(cached) = self.trace_cache.get(fix_commit) {
            return Ok(cached.clone());
        }
        let report = analyze_commit(self.repo, fix_commit.as_str(), self.config)?;
        let cause = if report.confidence == Confidence::Abstain {
            None
        } else {
            report.candidates.first().map(|c| c.commit.clone())
        };
        self.trace_cache.insert(fix_commit.clone(), cause.clone());
        Ok(cause)
    }

    fn peel_step(
        &mut self,
        commit: &CommitId,
        path: &RepoPath,
    ) -> Result<Option<(CommitId, Language)>> {
        let key = (commit.clone(), path.clone());
        if let Some(cached) = self.peel_cache.get(&key) {
            return Ok(cached.clone());
        }
        let step = {
            let meta = self.repo.commit_meta(commit)?;
            match meta.parents.first() {
                Some(parent) => match (
                    self.repo.read_blob(parent, path)?,
                    self.repo.read_blob(commit, path)?,
                ) {
                    (Some(before), Some(after)) => match resolve_language(path, &after) {
                        Some(lang) if is_ast_cosmetic_equivalent(&before, &after, lang)? => {
                            Some((parent.clone(), lang))
                        }
                        _ => None,
                    },
                    _ => None,
                },
                None => None,
            }
        };
        self.peel_cache.insert(key, step.clone());
        Ok(step)
    }

    fn peel_blamed_commit(
        &mut self,
        start_commit: &CommitId,
        start_path: &RepoPath,
        start_line: LineNumber,
    ) -> Result<CommitId> {
        let mut commit = start_commit.clone();
        let mut path = start_path.clone();
        let mut line = start_line;
        for _ in 0..self.config.max_cosmetic_peel_depth {
            let Some((parent, lang)) = self.peel_step(&commit, &path)? else {
                break;
            };
            let (Some(before), Some(after)) = (
                self.repo.read_blob(&parent, &path)?,
                self.repo.read_blob(&commit, &path)?,
            ) else {
                break;
            };
            let Some(mapped) =
                map_cosmetic_line_range(&before, &after, lang, LineRange::single(line))?
            else {
                break;
            };
            let next = self.repo.blame_range(&parent, &path, mapped, true, true)?;
            let Some(first) = next.first() else {
                break;
            };
            commit = first.commit.clone();
            path = first.orig_path.clone();
            line = first.orig_line;
        }
        Ok(commit)
    }
}

fn resolve_check_range(repo: &impl GitRepo, spec: &str) -> Result<Option<(CommitId, CommitId)>> {
    if let Some((left, right)) = spec.split_once("...") {
        let a = repo.resolve_commit(default_head(left))?;
        let head = repo.resolve_commit(default_head(right))?;
        let base = repo.merge_base(&a, &head)?;
        return Ok(Some((base, head)));
    }
    if let Some((left, right)) = spec.split_once("..") {
        let base = repo.resolve_commit(default_head(left))?;
        let head = repo.resolve_commit(default_head(right))?;
        return Ok(Some((base, head)));
    }
    let head = repo.resolve_commit(spec)?;
    let meta = repo.commit_meta(&head)?;
    let Some(first_parent) = meta.parents.first().cloned() else {
        return Ok(None);
    };
    Ok(Some((first_parent, head)))
}

/// Mirrors git range syntax: an omitted side of `A..B` / `A...B` defaults to `HEAD`.
const fn default_head(side: &str) -> &str {
    if side.is_empty() { "HEAD" } else { side }
}

fn build_symbol_hotspots(graph: &CausalGraph) -> BTreeMap<(String, String), Vec<CommitId>> {
    let mut map: BTreeMap<(String, String), Vec<CommitId>> = BTreeMap::new();
    for rec in graph.notes() {
        if matches!(rec.resolution, NoteResolution::Stale { .. })
            || rec.note.confidence == Confidence::Abstain
        {
            continue;
        }
        let Some(ref sym) = rec.note.primary_symbol else {
            continue;
        };
        for file in &rec.note.files {
            let entry = map.entry((file.clone(), sym.clone())).or_default();
            if !entry.contains(&rec.effective_fix) {
                entry.push(rec.effective_fix.clone());
            }
        }
    }
    map
}

fn check_file<G: GitRepo>(
    ctx: &mut CheckContext<'_, G>,
    file: &FileDiff,
    has_primary: bool,
) -> Result<Option<(usize, Vec<RiskFinding>)>> {
    if file.is_binary {
        return Ok(None);
    }
    let check_path = if matches!(file.status, FileStatus::Added) {
        file.new_path.as_ref()
    } else {
        file.old_path.as_ref()
    };
    let Some(path) = check_path else {
        return Ok(None);
    };
    if has_primary && path.is_generated_path() {
        return Ok(None);
    }
    if matches!(file.status, FileStatus::Added) || file.hunks.is_empty() {
        return Ok(Some((0, Vec::new())));
    }
    let Some(blob) = ctx.repo.read_blob(ctx.base, path)? else {
        return Ok(Some((0, Vec::new())));
    };
    let Some(line_count) = count_lines(&blob) else {
        return Ok(Some((0, Vec::new())));
    };
    let file_symbols = match resolve_language(path, &blob) {
        Some(lang) => extract_symbols(&blob, lang)?,
        None => Vec::new(),
    };

    let mut hunks_checked = 0usize;
    let mut findings = Vec::new();
    for hunk in &file.hunks {
        let Some(range) = hunk_target_range(hunk, line_count)? else {
            continue;
        };
        hunks_checked += 1;
        if let Some(finding) = check_hunk(ctx, path, range, &file_symbols)? {
            findings.push(finding);
        }
    }
    Ok(Some((hunks_checked, findings)))
}

fn check_hunk<G: GitRepo>(
    ctx: &mut CheckContext<'_, G>,
    path: &RepoPath,
    range: LineRange,
    file_symbols: &[SymbolInfo],
) -> Result<Option<RiskFinding>> {
    let symbol = enclosing_symbol_in(file_symbols, range.start()).map(|s| s.qualified_name);
    let mut signals = Vec::new();

    if let Some(ref sym_name) = symbol
        && let Some(fixes) = ctx
            .hotspots
            .get(&(path.as_str().to_owned(), sym_name.clone()))
    {
        signals.push(RiskSignal::HotspotSymbol {
            symbol: sym_name.clone(),
            defect_count: fixes.len(),
            recent_fixes: fixes.iter().take(5).cloned().collect(),
        });
    }

    let blamed = ctx.repo.blame_range(ctx.base, path, range, true, true)?;
    let mut peeled_commits = BTreeSet::new();
    for line in blamed {
        let substantive = ctx.peel_blamed_commit(&line.commit, &line.orig_path, line.orig_line)?;
        peeled_commits.insert(substantive);
    }

    for commit in peeled_commits {
        if let Some(sig) = classify_blamed_commit(ctx, &commit)?
            && !signals.contains(&sig)
        {
            signals.push(sig);
        }
    }

    let raw_score: f64 = signals.iter().map(RiskSignal::weight).sum();
    let risk = RiskLevel::from_score(raw_score);
    if risk == RiskLevel::None {
        return Ok(None);
    }
    Ok(Some(RiskFinding {
        path: path.clone(),
        lines: range,
        symbol,
        risk,
        score: crate::types::Score::clamped(raw_score),
        signals,
    }))
}

fn classify_blamed_commit<G: GitRepo>(
    ctx: &mut CheckContext<'_, G>,
    commit: &CommitId,
) -> Result<Option<RiskSignal>> {
    if let Some(rec) = ctx.graph.find_by_fix(commit)
        && !matches!(rec.resolution, NoteResolution::Stale { .. })
        && rec.note.confidence != Confidence::Abstain
    {
        return Ok(Some(RiskSignal::PriorFixLine {
            fix_commit: rec.effective_fix.clone(),
            fix_subject: rec.note.fix_subject.clone(),
            original_cause: rec.effective_cause.clone(),
            rationale: rec.note.rationale.clone(),
            evidence_tier: Some(rec.note.effective_evidence_tier()),
        }));
    }

    let fixes: Vec<CommitId> = ctx
        .graph
        .find_fixes_for_cause(commit)
        .into_iter()
        .filter(|rec| !matches!(rec.resolution, NoteResolution::Stale { .. }))
        .map(|rec| rec.effective_fix.clone())
        .collect();
    if !fixes.is_empty() {
        let meta = ctx.repo.commit_meta(commit)?;
        return Ok(Some(RiskSignal::KnownDefectOrigin {
            cause_commit: commit.clone(),
            cause_subject: meta.subject,
            recorded_fixes: fixes.into_iter().take(5).collect(),
        }));
    }

    let meta = ctx.repo.commit_meta(commit)?;
    if commit_looks_like_fix(&meta) {
        let traced_cause = if ctx.trace_uncached {
            ctx.trace_fix_cause(commit)?
        } else {
            None
        };
        return Ok(Some(RiskSignal::UnrecordedFixCommitTouch {
            fix_commit: commit.clone(),
            fix_subject: meta.subject,
            traced_cause,
        }));
    }
    Ok(None)
}

fn commit_looks_like_fix(meta: &CommitMeta) -> bool {
    let lower = meta.subject.trim().to_ascii_lowercase();
    let conventional_fix = ["fix", "bugfix", "hotfix"].iter().any(|kind| {
        lower.strip_prefix(kind).is_some_and(|rest| {
            rest.starts_with(':') || rest.starts_with('(') || rest.starts_with('!')
        })
    });
    conventional_fix || !extract_fixes_targets(meta).is_empty()
}

fn hunk_target_range(hunk: &Hunk, line_count: NonZeroU32) -> Result<Option<LineRange>> {
    if let Some(raw_range) = hunk.old_line_range() {
        return Ok(raw_range.clamp_end(line_count));
    }
    if !hunk.is_pure_addition() {
        return Ok(None);
    }
    let center = hunk.old_start.clamp(1, line_count.get());
    let start = LineNumber::new(center.saturating_sub(1).max(1))?;
    let end = LineNumber::new(center.saturating_add(1).min(line_count.get()))?;
    Ok(Some(LineRange::new(start, end)?))
}

fn count_lines(blob: &[u8]) -> Option<NonZeroU32> {
    if blob.is_empty() {
        return None;
    }
    let mut newlines = 0usize;
    for &b in blob {
        if b == b'\n' {
            newlines += 1;
        }
    }
    let total = if blob.ends_with(b"\n") {
        newlines
    } else {
        newlines.saturating_add(1)
    };
    NonZeroU32::new(u32::try_from(total).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_level_thresholds_and_fix_subject_heuristic() -> Result<()> {
        assert_eq!(RiskLevel::from_score(0.0), RiskLevel::None);
        assert_eq!(RiskLevel::from_score(0.14), RiskLevel::None);
        assert_eq!(RiskLevel::from_score(0.30), RiskLevel::Low);
        assert_eq!(RiskLevel::from_score(0.50), RiskLevel::Medium);
        // A lone prior-fix-line signal (0.55) is High only once stacked past 0.60.
        assert_eq!(RiskLevel::from_score(0.55), RiskLevel::Medium);
        assert_eq!(RiskLevel::from_score(0.60), RiskLevel::High);
        assert_eq!(FailThreshold::Medium.into_risk_level(), RiskLevel::Medium);
        assert_eq!(default_head(""), "HEAD");
        assert_eq!(default_head("main"), "main");
        assert_eq!(count_lines(b""), None);
        assert_eq!(count_lines(b"a\nb\n").map(NonZeroU32::get), Some(2));
        assert_eq!(count_lines(b"a\nb").map(NonZeroU32::get), Some(2));
        assert_eq!(count_lines(b"\n").map(NonZeroU32::get), Some(1));

        let id = CommitId::parse("1111111111111111111111111111111111111111")?;
        let fix_meta = CommitMeta {
            id: id.clone(),
            parents: vec![],
            author_name: "Dev".to_owned(),
            timestamp: 0,
            subject: "fix(auth): reject empty token".to_owned(),
            body: String::new(),
        };
        let feat_meta = CommitMeta {
            id: id.clone(),
            parents: vec![],
            author_name: "Dev".to_owned(),
            timestamp: 0,
            subject: "feat: add dark theme".to_owned(),
            body: String::new(),
        };
        let trailer_meta = CommitMeta {
            id,
            parents: vec![],
            author_name: "Dev".to_owned(),
            timestamp: 0,
            subject: "guard null pointer".to_owned(),
            body: "Fixes: deadbeef1234 (\"init\")".to_owned(),
        };
        assert!(commit_looks_like_fix(&fix_meta));
        assert!(!commit_looks_like_fix(&feat_meta));
        assert!(commit_looks_like_fix(&trailer_meta));
        Ok(())
    }
}
