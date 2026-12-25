//! Causal `blame <file:line>` and file `history` queries backed by `refs/notes/cause`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::candidates::CandidateConfig;
use crate::error::{CauseError, Result};
use crate::git::GitRepo;
use crate::notes::{EvidenceTier, NoteResolution, load_reconciled_graph};
use crate::ranking::analyze_commit;
use crate::symbols::{
    enclosing_symbol, is_ast_cosmetic_equivalent, map_cosmetic_line_range, resolve_language,
};
use crate::types::{CommitId, Confidence, LineNumber, LineRange, RepoPath};

const DEFAULT_GRAPH_SCAN: usize = 500;
const MAX_PEEL_DEPTH: usize = 5;

/// How [`blame_line_cause`] resolved the line's defect attribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlameCauseSource {
    /// Found a cached causal note directly on the blamed line's commit (or peeled commit).
    CachedNoteOnLineCommit,
    /// The blamed commit itself was cited as the cause of a later fix note.
    CachedNoteReferencingLineCommit,
    /// No note existed, but AST peel-through resolved past cosmetic commit(s).
    CosmeticPeelThrough,
    /// No note existed and `--trace` ran live causal analysis on the blamed commit.
    LiveTrace,
    /// Plain blamed commit with no causal note found.
    BlameOnly,
}

/// Result of `git-cause blame <file:line>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameCauseReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Repository-relative path blamed.
    pub path: RepoPath,
    /// 1-indexed line number blamed.
    pub line: LineNumber,
    /// Resolved target revision.
    pub rev: CommitId,
    /// Enclosing tree-sitter symbol at `rev`, if available.
    pub enclosing_symbol: Option<String>,
    /// Commit that last touched the line (`X`).
    pub line_commit: CommitId,
    /// Subject of `line_commit`.
    pub line_subject: String,
    /// Underlying substantive commit if `line_commit` was AST-cosmetic.
    pub substantive_commit: Option<CommitId>,
    /// Defect-introducing commit (`Y`), if known from notes or live trace.
    pub defect_commit: Option<CommitId>,
    /// Subject of `defect_commit`.
    pub defect_subject: Option<String>,
    /// Multi-hop causal chain from `refs/notes/cause`.
    pub causal_chain: Vec<CommitId>,
    /// Confidence associated with `defect_commit`, if any.
    pub confidence: Option<Confidence>,
    /// Rationale explaining why the defect commit was written that way, if recorded.
    pub rationale: Option<String>,
    /// Reconciliation status of the matched note, if any.
    pub note_resolution: Option<NoteResolution>,
    /// Source of attribution.
    pub source: BlameCauseSource,
    /// Non-fatal caveats (e.g. stale note, peeled cosmetic commits).
    pub warnings: Vec<String>,
}

/// One recorded causal link touching a file in `git-cause history <file>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Effective (reconciled) fix commit.
    pub fix_commit: CommitId,
    /// Fix commit subject.
    pub fix_subject: String,
    /// Effective (reconciled) cause commit, if recorded.
    pub cause_commit: Option<CommitId>,
    /// Cause commit subject.
    pub cause_subject: Option<String>,
    /// Recorded confidence tier.
    pub confidence: Confidence,
    /// Monotonic proof-of-evidence tier for this entry.
    pub evidence_tier: EvidenceTier,
    /// Primary implicated symbol, if any.
    pub primary_symbol: Option<String>,
    /// Highest confirmation method recorded.
    pub verified_by: Option<String>,
    /// Short rationale recorded.
    pub rationale: Option<String>,
    /// Rewrite reconciliation status.
    pub resolution: NoteResolution,
}

/// Defect hotspot commit ranked by how many recorded fixes traced back to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefectHotspot {
    /// Cause commit SHA.
    pub commit: CommitId,
    /// Cause commit subject.
    pub subject: String,
    /// Number of recorded fixes attributed to this commit.
    pub defect_count: usize,
    /// Distinct symbols implicated across those fixes.
    pub symbols: Vec<String>,
}

/// Full report returned by `git-cause history <file>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryReport {
    /// JSON report schema version.
    #[serde(default = "crate::types::report_schema_version")]
    pub schema_version: u32,
    /// Queried repository-relative path.
    pub path: RepoPath,
    /// Resolved revision queried.
    pub rev: CommitId,
    /// Total file commits scanned (following renames).
    pub total_file_commits: usize,
    /// Recorded causal entries linked to this file.
    pub entries: Vec<HistoryEntry>,
    /// Hotspot defect-introducing commits sorted by count desc, SHA asc.
    pub hotspots: Vec<DefectHotspot>,
    /// Number of notes reconciled after history rewrites.
    pub reconciled_count: usize,
    /// Number of notes marked stale.
    pub stale_count: usize,
}

/// Parses a `<path>:<line>` specification (splitting on the last `:`).
///
/// # Errors
///
/// Returns [`CauseError::ParseError`], [`CauseError::InvalidRepoPath`], or
/// [`CauseError::InvalidLineNumber`] on invalid syntax.
pub fn parse_file_line_spec(spec: &str) -> Result<(RepoPath, LineNumber)> {
    let (raw_path, raw_line) = spec
        .rsplit_once(':')
        .ok_or_else(|| CauseError::ParseError {
            context: "blame spec",
            detail: format!("expected <path>:<line>, got '{spec}'"),
        })?;
    let path = RepoPath::parse(raw_path)?;
    let line_num = raw_line
        .parse::<u32>()
        .map_err(|err| CauseError::ParseError {
            context: "blame spec",
            detail: format!("invalid line number '{raw_line}': {err}"),
        })?;
    Ok((path, LineNumber::new(line_num)?))
}

/// Answers `"line came from X, defect introduced by Y"` using `refs/notes/cause`
/// and optional live causal fallback (`trace_uncached`).
///
/// # Errors
///
/// Propagates git, parsing, and tree-sitter errors.
pub fn blame_line_cause(
    repo: &impl GitRepo,
    rev: &str,
    spec: &str,
    trace_uncached: bool,
    config: &CandidateConfig,
) -> Result<BlameCauseReport> {
    let (path, line) = parse_file_line_spec(spec)?;
    let resolved_rev = repo.resolve_commit(rev)?;
    let blamed = repo.blame_range(&resolved_rev, &path, LineRange::single(line), false, true)?;
    let first = blamed.first().ok_or_else(|| CauseError::ParseError {
        context: "blame",
        detail: format!("no blame line returned for {path}:{line}"),
    })?;
    let line_commit = first.commit.clone();
    let line_meta = repo.commit_meta(&line_commit)?;

    let enclosing = if let Some(blob) = repo.read_blob(&resolved_rev, &path)?
        && let Some(lang) = resolve_language(&path, &blob)
    {
        enclosing_symbol(&blob, lang, line)?.map(|s| s.qualified_name)
    } else {
        None
    };

    let graph = load_reconciled_graph(repo, resolved_rev.as_str(), DEFAULT_GRAPH_SCAN)?;
    let mut warnings = Vec::new();

    // 1. Direct note on `line_commit` (`X`).
    if let Some(rec) = graph.find_by_fix(&line_commit) {
        return Ok(report_from_cached_note(
            repo,
            &graph,
            rec,
            path,
            line,
            resolved_rev,
            enclosing,
            line_commit,
            line_meta.subject,
            None,
            warnings,
        ));
    }

    // 2. Check if `line_commit` is AST-cosmetic and peel through to substantive commit.
    let (peeled_commit, skipped) =
        peel_single_line(repo, &line_commit, &first.orig_path, first.orig_line)?;
    let substantive_commit = if skipped.is_empty() {
        None
    } else {
        warnings.push(format!(
            "line commit {} was cosmetic; peeled past {} commit(s)",
            line_commit.short(),
            skipped.len()
        ));
        Some(peeled_commit)
    };
    let lookup_commit = substantive_commit
        .clone()
        .unwrap_or_else(|| line_commit.clone());

    if let Some(rec) = graph.find_by_fix(&lookup_commit) {
        return Ok(report_from_cached_note(
            repo,
            &graph,
            rec,
            path,
            line,
            resolved_rev,
            enclosing,
            line_commit,
            line_meta.subject,
            substantive_commit,
            warnings,
        ));
    }

    let base = BlameCauseReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        path,
        line,
        rev: resolved_rev,
        enclosing_symbol: enclosing,
        line_commit,
        line_subject: line_meta.subject,
        substantive_commit,
        defect_commit: None,
        defect_subject: None,
        causal_chain: Vec::new(),
        confidence: None,
        rationale: None,
        note_resolution: None,
        source: BlameCauseSource::BlameOnly,
        warnings,
    };
    finish_uncached_blame(repo, &graph, lookup_commit, base, trace_uncached, config)
}

fn finish_uncached_blame(
    repo: &impl GitRepo,
    graph: &crate::notes::CausalGraph,
    lookup_commit: CommitId,
    mut report: BlameCauseReport,
    trace_uncached: bool,
    config: &CandidateConfig,
) -> Result<BlameCauseReport> {
    let fixes = graph.find_fixes_for_cause(&lookup_commit);
    if !fixes.is_empty() {
        let fix_ids: Vec<String> = fixes
            .iter()
            .map(|r| r.effective_fix.short().to_owned())
            .collect();
        report.warnings.push(format!(
            "later fix note(s) recorded {} as a defect cause: {}",
            lookup_commit.short(),
            fix_ids.join(", ")
        ));
        let first_note = fixes.first().copied();
        report.defect_subject = repo.commit_meta(&lookup_commit).ok().map(|m| m.subject);
        report.defect_commit = Some(lookup_commit.clone());
        report.causal_chain = vec![lookup_commit];
        report.confidence = first_note.map(|n| n.note.confidence);
        report.rationale = first_note.and_then(|n| n.note.rationale.clone());
        report.note_resolution = first_note.map(|n| n.resolution.clone());
        report.source = BlameCauseSource::CachedNoteReferencingLineCommit;
        return Ok(report);
    }

    if trace_uncached {
        let trace_report = analyze_commit(repo, lookup_commit.as_str(), config)?;
        let top = if trace_report.confidence == Confidence::Abstain {
            None
        } else {
            trace_report.candidates.first()
        };
        report.defect_commit = top.map(|c| c.commit.clone());
        report.defect_subject = top.map(|c| c.subject.clone());
        report.causal_chain = top.map_or_else(Vec::new, |c| vec![lookup_commit, c.commit.clone()]);
        report.confidence = Some(trace_report.confidence);
        report.source = BlameCauseSource::LiveTrace;
        return Ok(report);
    }

    if report.substantive_commit.is_some() {
        report.source = BlameCauseSource::CosmeticPeelThrough;
    }
    Ok(report)
}

/// Lists accumulated causal links and hotspot defect commits touching `path`.
///
/// # Errors
///
/// Propagates git and note-loading errors.
pub fn file_causal_history(
    repo: &impl GitRepo,
    rev: &str,
    path: &RepoPath,
    limit: usize,
) -> Result<FileHistoryReport> {
    let resolved_rev = repo.resolve_commit(rev)?;
    let file_commits = repo.list_file_commits(resolved_rev.as_str(), path, limit)?;
    let commit_set: BTreeSet<CommitId> = file_commits.iter().cloned().collect();
    let graph = load_reconciled_graph(repo, resolved_rev.as_str(), limit.max(DEFAULT_GRAPH_SCAN))?;

    let mut entries = Vec::new();
    let mut hotspots_map: BTreeMap<CommitId, (String, usize, BTreeSet<String>)> = BTreeMap::new();
    let mut reconciled_count = 0usize;
    let mut stale_count = 0usize;
    let path_str = path.as_str();

    for rec in graph.notes() {
        let touches_file = commit_set.contains(&rec.effective_fix)
            || rec
                .effective_cause
                .as_ref()
                .is_some_and(|c| commit_set.contains(c))
            || rec.note.files.iter().any(|f| f == path_str);
        if !touches_file {
            continue;
        }
        match rec.resolution {
            NoteResolution::ReconciledByPatchId { .. }
            | NoteResolution::ReconciledByMetadata { .. } => reconciled_count += 1,
            NoteResolution::Stale { .. } => stale_count += 1,
            NoteResolution::Exact => {}
        }

        let fix_subject = repo
            .commit_meta(&rec.effective_fix)
            .map_or_else(|_| rec.note.fix_subject.clone(), |m| m.subject);
        let cause_subject = rec.effective_cause.as_ref().and_then(|c| {
            repo.commit_meta(c)
                .ok()
                .map(|m| m.subject)
                .or_else(|| rec.note.cause_subject.clone())
        });

        // Hotspots rank causes that still exist in current history; stale notes stay listed
        // as entries but do not contribute unreachable SHAs to the hotspot table.
        if !matches!(rec.resolution, NoteResolution::Stale { .. })
            && let Some(ref cause) = rec.effective_cause
        {
            let entry = hotspots_map.entry(cause.clone()).or_insert_with(|| {
                (
                    cause_subject.clone().unwrap_or_default(),
                    0,
                    BTreeSet::new(),
                )
            });
            entry.1 += 1;
            if let Some(ref sym) = rec.note.primary_symbol {
                entry.2.insert(sym.clone());
            }
        }

        entries.push(HistoryEntry {
            fix_commit: rec.effective_fix.clone(),
            fix_subject,
            cause_commit: rec.effective_cause.clone(),
            cause_subject,
            confidence: rec.note.confidence,
            evidence_tier: rec.note.effective_evidence_tier(),
            primary_symbol: rec.note.primary_symbol.clone(),
            verified_by: rec.note.verified_by.clone(),
            rationale: rec.note.rationale.clone(),
            resolution: rec.resolution.clone(),
        });
    }

    let mut hotspots: Vec<DefectHotspot> = hotspots_map
        .into_iter()
        .map(|(commit, (subject, defect_count, syms))| DefectHotspot {
            commit,
            subject,
            defect_count,
            symbols: syms.into_iter().collect(),
        })
        .collect();
    hotspots.sort_by(|a, b| {
        b.defect_count
            .cmp(&a.defect_count)
            .then_with(|| a.commit.cmp(&b.commit))
    });

    Ok(FileHistoryReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        path: path.clone(),
        rev: resolved_rev,
        total_file_commits: file_commits.len(),
        entries,
        hotspots,
        reconciled_count,
        stale_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn report_from_cached_note(
    repo: &impl GitRepo,
    graph: &crate::notes::CausalGraph,
    rec: &crate::notes::ReconciledNote,
    path: RepoPath,
    line: LineNumber,
    rev: CommitId,
    enclosing_symbol: Option<String>,
    line_commit: CommitId,
    line_subject: String,
    substantive_commit: Option<CommitId>,
    mut warnings: Vec<String>,
) -> BlameCauseReport {
    let defect_subject = rec
        .effective_cause
        .as_ref()
        .and_then(|c| repo.commit_meta(c).ok().map(|m| m.subject));
    if matches!(rec.resolution, NoteResolution::Stale { .. }) {
        warnings.push("matched causal note is stale across history rewrite".to_owned());
    }
    let chain_start = substantive_commit.as_ref().unwrap_or(&line_commit);
    let causal_chain = graph.trace_chain(chain_start);
    BlameCauseReport {
        schema_version: crate::types::REPORT_SCHEMA_VERSION,
        path,
        line,
        rev,
        enclosing_symbol,
        line_commit,
        line_subject,
        causal_chain,
        substantive_commit,
        defect_commit: rec.effective_cause.clone(),
        defect_subject,
        confidence: Some(rec.note.confidence),
        rationale: rec.note.rationale.clone(),
        note_resolution: Some(rec.resolution.clone()),
        source: BlameCauseSource::CachedNoteOnLineCommit,
        warnings,
    }
}

fn peel_single_line(
    repo: &impl GitRepo,
    start_commit: &CommitId,
    start_path: &RepoPath,
    start_line: LineNumber,
) -> Result<(CommitId, Vec<CommitId>)> {
    let mut commit = start_commit.clone();
    let mut path = start_path.clone();
    let mut line = start_line;
    let mut skipped = Vec::new();

    for _ in 0..MAX_PEEL_DEPTH {
        let meta = repo.commit_meta(&commit)?;
        let Some(parent) = meta.parents.first() else {
            break;
        };
        let (Some(before), Some(after)) = (
            repo.read_blob(parent, &path)?,
            repo.read_blob(&commit, &path)?,
        ) else {
            break;
        };
        let Some(lang) = resolve_language(&path, &after) else {
            break;
        };
        if !is_ast_cosmetic_equivalent(&before, &after, lang)? {
            break;
        }
        let Some(mapped) = map_cosmetic_line_range(&before, &after, lang, LineRange::single(line))?
        else {
            break;
        };
        let next = repo.blame_range(parent, &path, mapped, true, true)?;
        let Some(next_line) = next.first() else {
            break;
        };
        skipped.push(commit);
        commit = next_line.commit.clone();
        path = next_line.orig_path.clone();
        line = next_line.orig_line;
    }

    Ok((commit, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_line_spec_including_spaces() -> Result<()> {
        let (p, l) = parse_file_line_spec("src/my file.rs:42")?;
        assert_eq!(p.as_str(), "src/my file.rs");
        assert_eq!(l.get(), 42);
        assert!(parse_file_line_spec("src/a.rs:0").is_err());
        assert!(parse_file_line_spec("src/a.rs").is_err());
        assert!(parse_file_line_spec("src/a.rs:abc").is_err());
        Ok(())
    }
}
