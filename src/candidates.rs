//! Recall-first multi-signal candidate generator with AST cosmetic peel-through.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, FileStatus, parse_unified_diff};
use crate::error::Result;
use crate::git::GitRepo;
use crate::metadata::{CommitClassification, CommitMeta, classify_commit};
use crate::seed::{Seed, SeedOrigin, SeedSet};
use crate::symbols::{
    is_ast_cosmetic_equivalent, is_symbol_cosmetic_equivalent, map_cosmetic_line_range,
};
use crate::types::{CommitId, Language, LineNumber, LineRange, RepoPath, SymbolInfo};

/// Tunable bounds governing candidate recall work per analysis run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateConfig {
    /// Maximum commits inspected per `git log -L` symbol query.
    pub max_line_history: usize,
    /// Maximum commits returned per `git log -S` pickaxe query.
    pub max_pickaxe_commits: usize,
    /// Maximum consecutive cosmetic commits to peel through on a blamed line.
    pub max_cosmetic_peel_depth: usize,
    /// Maximum pickaxe identifier tokens queried per seed.
    pub max_tokens_per_seed: usize,
}

impl Default for CandidateConfig {
    fn default() -> Self {
        Self {
            max_line_history: 25,
            max_pickaxe_commits: 15,
            max_cosmetic_peel_depth: 5,
            max_tokens_per_seed: 3,
        }
    }
}

/// Specific deterministic evidence tying a candidate commit to a seed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Plain `git blame -w -M -C` directly attributed a deleted line to this commit.
    DirectLineBlame {
        /// File path blamed.
        path: RepoPath,
        /// Line range blamed.
        lines: LineRange,
    },
    /// Blame initially hit cosmetic commit(s), and AST peel-through resolved to this commit.
    BlamePeeledThroughCosmetic {
        /// File path in the resolved substantive commit.
        path: RepoPath,
        /// Line range blamed in the resolved commit.
        lines: LineRange,
        /// Cosmetic commits peeled through along the way.
        skipped_cosmetic: Vec<CommitId>,
    },
    /// This commit introduced the enclosing symbol for the first time.
    SymbolIntroduced {
        /// File path where the symbol was introduced.
        path: RepoPath,
        /// Qualified symbol name.
        symbol: String,
    },
    /// This commit made a non-cosmetic AST change inside the enclosing symbol.
    SymbolBodyModified {
        /// File path modified.
        path: RepoPath,
        /// Qualified symbol name.
        symbol: String,
        /// Minimum line distance from this commit's diff hunks to the seed range.
        hunk_distance: u32,
    },
    /// Pickaxe (`git log -S`) matched a distinctive token from the seed hunk.
    PickaxeTokenMatch {
        /// File path matched.
        path: RepoPath,
        /// Token searched.
        token: String,
    },
    /// Blame on the narrow context anchor around a pure-addition fix resolved here.
    ContextAnchorBlame {
        /// File path blamed.
        path: RepoPath,
        /// Anchor line range.
        lines: LineRange,
    },
    /// DAG binary search proved this commit is the exact first failing revision.
    BisectFirstBad,
    /// Reverting this commit cleanly on top of the pre-fix parent made the repro pass.
    RevertConfirmedFix,
    /// Final-stage LLM adjudication cited concrete evidence for this commit.
    LlmAdjudicated {
        /// Short `"why it was written this way"` explanation.
        rationale: String,
        /// Non-empty cited evidence strings validated against the packet.
        cited_evidence: Vec<String>,
    },
}

/// One piece of causal evidence attributed to a specific seed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceItem {
    /// Index into [`SeedSet::seeds`].
    pub seed_index: usize,
    /// Whether the matched seed was production or test code.
    pub origin: SeedOrigin,
    /// Whether the seed was a pure-addition hunk.
    pub from_pure_addition: bool,
    /// Structured evidence payload.
    pub kind: EvidenceKind,
}

/// Aggregated raw candidate record before scoring and ranking.
#[derive(Clone, Debug)]
pub struct CandidateRecord {
    /// Commit metadata.
    pub meta: CommitMeta,
    /// Squash/cosmetic/breadth classification.
    pub classification: CommitClassification,
    /// Collected evidence items in deterministic insertion order.
    pub evidence: Vec<EvidenceItem>,
    /// Seed files where this commit was AST-verified cosmetic-only.
    pub cosmetic_seed_files: BTreeSet<RepoPath>,
    /// Seed files where this commit made a non-cosmetic change.
    pub substantive_seed_files: BTreeSet<RepoPath>,
    /// `true` if this commit touched at least one production seed or production file.
    pub touches_production: bool,
    /// `true` if this commit touched at least one test seed or test file.
    pub touches_test: bool,
    /// `true` if AST equivalence was verified for at least one touched seed file.
    pub ast_verified_any: bool,
}

impl CandidateRecord {
    /// Returns `true` when every seed file touched by this commit was verified cosmetic-only.
    #[must_use]
    pub fn is_cosmetic_only(&self) -> bool {
        !self.cosmetic_seed_files.is_empty() && self.substantive_seed_files.is_empty()
    }
}

/// Generates recall-first candidate commits strictly from ancestors of `parent`.
///
/// # Errors
///
/// Propagates git subprocess errors and tree-sitter errors.
pub fn generate_candidates(
    repo: &impl GitRepo,
    parent: &CommitId,
    seed_set: &SeedSet,
    config: &CandidateConfig,
) -> Result<BTreeMap<CommitId, CandidateRecord>> {
    let mut acc = CandidateAccumulator::new();

    for (seed_index, seed) in seed_set.seeds.iter().enumerate() {
        process_seed(repo, parent, seed_index, seed, seed_set, config, &mut acc)?;
    }

    Ok(acc.into_records())
}

fn process_seed(
    repo: &impl GitRepo,
    parent: &CommitId,
    seed_index: usize,
    seed: &Seed,
    seed_set: &SeedSet,
    config: &CandidateConfig,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let origin = seed.origin();
    let path = seed.path();
    let tokens = seed.tokens();
    let is_pure = seed.is_pure_addition();

    match seed {
        Seed::DeletedLines {
            range,
            enclosing_symbol,
            substantive,
            ..
        } => {
            if !*substantive && seed_set.has_production_seeds {
                return Ok(());
            }
            collect_peeled_blame(
                repo,
                parent,
                path,
                *range,
                seed_index,
                origin,
                false,
                false,
                config.max_cosmetic_peel_depth,
                acc,
            )?;
            if let Some(symbol) = enclosing_symbol {
                collect_symbol_history(
                    repo,
                    parent,
                    path,
                    symbol,
                    *range,
                    seed_index,
                    origin,
                    false,
                    config.max_line_history,
                    acc,
                )?;
            }
        }
        Seed::PureAdditionSymbol {
            symbol,
            anchor_range,
            ..
        } => {
            collect_symbol_history(
                repo,
                parent,
                path,
                symbol,
                *anchor_range,
                seed_index,
                origin,
                true,
                config.max_line_history,
                acc,
            )?;
            collect_peeled_blame(
                repo,
                parent,
                path,
                *anchor_range,
                seed_index,
                origin,
                true,
                true,
                config.max_cosmetic_peel_depth,
                acc,
            )?;
        }
        Seed::PureAdditionAnchor { anchor_range, .. } => {
            collect_peeled_blame(
                repo,
                parent,
                path,
                *anchor_range,
                seed_index,
                origin,
                true,
                true,
                config.max_cosmetic_peel_depth,
                acc,
            )?;
            collect_anchor_history(
                repo,
                parent,
                path,
                *anchor_range,
                seed_index,
                origin,
                config.max_line_history,
                acc,
            )?;
        }
    }

    collect_pickaxe(
        repo, parent, path, tokens, seed_index, origin, is_pure, config, acc,
    )
}

struct CandidateAccumulator {
    records: BTreeMap<CommitId, CandidateRecord>,
}

impl CandidateAccumulator {
    const fn new() -> Self {
        Self {
            records: BTreeMap::new(),
        }
    }

    fn ensure_record(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
    ) -> Result<&mut CandidateRecord> {
        if !self.records.contains_key(commit) {
            let meta = repo.commit_meta(commit)?;
            let breadth = if let Some(first_parent) = meta.parents.first() {
                repo.diff_numstat(first_parent, commit)?
            } else {
                crate::metadata::DiffBreadth::default()
            };
            let classification = classify_commit(&meta, breadth);
            let record = CandidateRecord {
                meta,
                classification,
                evidence: Vec::new(),
                cosmetic_seed_files: BTreeSet::new(),
                substantive_seed_files: BTreeSet::new(),
                touches_production: false,
                touches_test: false,
                ast_verified_any: false,
            };
            self.records.insert(commit.clone(), record);
        }
        // Key was guaranteed inserted above.
        self.records
            .get_mut(commit)
            .ok_or_else(|| crate::error::CauseError::ParseError {
                context: "candidate accumulator",
                detail: "inserted commit unexpectedly absent".to_owned(),
            })
    }

    fn record_evidence(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
        item: EvidenceItem,
        seed_path: &RepoPath,
        ast_verified: bool,
    ) -> Result<()> {
        let origin = item.origin;
        let rec = self.ensure_record(repo, commit)?;
        match origin {
            SeedOrigin::Production => rec.touches_production = true,
            SeedOrigin::Test => rec.touches_test = true,
        }
        rec.substantive_seed_files.insert(seed_path.clone());
        if ast_verified {
            rec.ast_verified_any = true;
        }
        if !rec.evidence.contains(&item) {
            rec.evidence.push(item);
        }
        Ok(())
    }

    fn record_cosmetic(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
        seed_path: &RepoPath,
        origin: SeedOrigin,
        ast_verified: bool,
    ) -> Result<()> {
        let rec = self.ensure_record(repo, commit)?;
        match origin {
            SeedOrigin::Production => rec.touches_production = true,
            SeedOrigin::Test => rec.touches_test = true,
        }
        rec.cosmetic_seed_files.insert(seed_path.clone());
        if ast_verified {
            rec.ast_verified_any = true;
        }
        Ok(())
    }

    fn into_records(self) -> BTreeMap<CommitId, CandidateRecord> {
        self.records
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileChangeAssessment {
    CosmeticVerified,
    SubstantiveVerified,
    Unverified,
}

struct FileChangeAssessmentInfo {
    assessment: FileChangeAssessment,
    prev_path: RepoPath,
    before_blob: Option<Vec<u8>>,
    after_blob: Option<Vec<u8>>,
}

/// Resolves whether commit `commit` changed `path_in_commit` purely cosmetically
/// (whitespace, comments, or pure rename with identical AST).
fn assess_file_change_in_commit(
    repo: &impl GitRepo,
    commit: &CommitId,
    path_in_commit: &RepoPath,
) -> Result<FileChangeAssessmentInfo> {
    let meta = repo.commit_meta(commit)?;
    let Some(first_parent) = meta.parents.first() else {
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::Unverified,
            prev_path: path_in_commit.clone(),
            before_blob: None,
            after_blob: None,
        });
    };

    let after_blob = repo.read_blob(commit, path_in_commit)?;
    let Some(after) = after_blob.as_ref() else {
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::Unverified,
            prev_path: path_in_commit.clone(),
            before_blob: None,
            after_blob: None,
        });
    };

    let (old_path, before_blob) = if let Some(b) = repo.read_blob(first_parent, path_in_commit)? {
        (path_in_commit.clone(), Some(b))
    } else {
        // Check whether the commit renamed the file into `path_in_commit`.
        let diff_text = repo.diff_unified_zero(first_parent, commit)?;
        let parsed = parse_unified_diff(&diff_text)?;
        let renamed_from = parsed.iter().find_map(|f| {
            if f.new_path.as_ref() == Some(path_in_commit) {
                f.old_path.clone()
            } else {
                None
            }
        });
        if let Some(prev_path) = renamed_from {
            let prev_blob = repo.read_blob(first_parent, &prev_path)?;
            (prev_path, prev_blob)
        } else {
            (path_in_commit.clone(), None)
        }
    };

    let Some(before) = before_blob.as_ref() else {
        // Newly introduced file in `commit`.
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::SubstantiveVerified,
            prev_path: old_path,
            before_blob,
            after_blob,
        });
    };

    let assessment = if before == after {
        FileChangeAssessment::CosmeticVerified
    } else if let Some(lang) = Language::from_path(path_in_commit) {
        if is_ast_cosmetic_equivalent(before, after, lang)? {
            FileChangeAssessment::CosmeticVerified
        } else {
            FileChangeAssessment::SubstantiveVerified
        }
    } else {
        FileChangeAssessment::Unverified
    };

    Ok(FileChangeAssessmentInfo {
        assessment,
        prev_path: old_path,
        before_blob,
        after_blob,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_peeled_blame(
    repo: &impl GitRepo,
    target_commit: &CommitId,
    path: &RepoPath,
    range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    is_context_anchor: bool,
    max_depth: usize,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let blamed = repo.blame_range(target_commit, path, range, true, true)?;
    let mut grouped: BTreeMap<(CommitId, RepoPath), Vec<LineNumber>> = BTreeMap::new();
    for line in blamed {
        grouped
            .entry((line.commit, line.orig_path))
            .or_default()
            .push(line.orig_line);
    }

    for ((commit, orig_path), orig_lines) in grouped {
        let Some(orig_range) = span_from_lines(&orig_lines) else {
            continue;
        };
        peel_blame_group(
            repo,
            &commit,
            &orig_path,
            orig_range,
            path,
            seed_index,
            origin,
            from_pure_addition,
            is_context_anchor,
            max_depth,
            acc,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn peel_blame_group(
    repo: &impl GitRepo,
    start_commit: &CommitId,
    start_path: &RepoPath,
    start_range: LineRange,
    seed_path: &RepoPath,
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    is_context_anchor: bool,
    max_depth: usize,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let mut stack: Vec<(CommitId, RepoPath, LineRange, Vec<CommitId>)> = vec![(
        start_commit.clone(),
        start_path.clone(),
        start_range,
        Vec::new(),
    )];
    let mut visited: BTreeSet<(CommitId, RepoPath, LineRange)> = BTreeSet::new();

    while let Some((commit, path, range, skipped)) = stack.pop() {
        if !visited.insert((commit.clone(), path.clone(), range)) {
            continue;
        }
        let info = assess_file_change_in_commit(repo, &commit, &path)?;
        if info.assessment == FileChangeAssessment::CosmeticVerified {
            acc.record_cosmetic(repo, &commit, seed_path, origin, true)?;
            let meta = repo.commit_meta(&commit)?;
            if skipped.len() < max_depth
                && let Some(parent) = meta.parents.first()
                && let Some(parent_range) = map_range_for_peel(&info, &path, range)?
            {
                let next_blamed =
                    repo.blame_range(parent, &info.prev_path, parent_range, true, true)?;
                let mut next_grouped: BTreeMap<(CommitId, RepoPath), Vec<LineNumber>> =
                    BTreeMap::new();
                for line in next_blamed {
                    next_grouped
                        .entry((line.commit, line.orig_path))
                        .or_default()
                        .push(line.orig_line);
                }
                for ((next_commit, next_path), lines) in next_grouped {
                    if let Some(next_range) = span_from_lines(&lines) {
                        let mut next_skipped = skipped.clone();
                        next_skipped.push(commit.clone());
                        stack.push((next_commit, next_path, next_range, next_skipped));
                    }
                }
                continue;
            }
            // Reached max peel depth or root commit; do not emit substantive evidence.
            continue;
        }

        let ast_verified = info.assessment == FileChangeAssessment::SubstantiveVerified;
        let kind = if !skipped.is_empty() {
            EvidenceKind::BlamePeeledThroughCosmetic {
                path,
                lines: range,
                skipped_cosmetic: skipped,
            }
        } else if is_context_anchor {
            EvidenceKind::ContextAnchorBlame { path, lines: range }
        } else {
            EvidenceKind::DirectLineBlame { path, lines: range }
        };
        acc.record_evidence(
            repo,
            &commit,
            EvidenceItem {
                seed_index,
                origin,
                from_pure_addition,
                kind,
            },
            seed_path,
            ast_verified,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_symbol_history(
    repo: &impl GitRepo,
    target_commit: &CommitId,
    seed_path: &RepoPath,
    symbol: &SymbolInfo,
    seed_range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    limit: usize,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let entries = repo.log_line_range(target_commit, seed_path, symbol.span, limit)?;
    let lang = Language::from_path(seed_path);

    for entry in entries {
        classify_symbol_entry(
            repo,
            &entry,
            seed_path,
            lang,
            symbol,
            seed_range,
            seed_index,
            origin,
            from_pure_addition,
            acc,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn classify_symbol_entry(
    repo: &impl GitRepo,
    entry: &crate::git::LineHistoryEntry,
    seed_path: &RepoPath,
    lang: Option<Language>,
    symbol: &SymbolInfo,
    seed_range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let parsed_files = parse_unified_diff(&entry.diff_text).unwrap_or_default();
    let matched_file = parsed_files.first();
    let file_path = matched_file
        .and_then(FileDiff::new_or_base_path)
        .cloned()
        .unwrap_or_else(|| seed_path.clone());
    let old_file_path = matched_file
        .and_then(|f| f.old_path.clone())
        .unwrap_or_else(|| file_path.clone());

    let is_new_file = matched_file.is_some_and(|f| matches!(f.status, FileStatus::Added));
    let record_intro = |acc: &mut CandidateAccumulator, path: RepoPath| {
        acc.record_evidence(
            repo,
            &entry.commit,
            EvidenceItem {
                seed_index,
                origin,
                from_pure_addition,
                kind: EvidenceKind::SymbolIntroduced {
                    path,
                    symbol: symbol.qualified_name.clone(),
                },
            },
            seed_path,
            true,
        )
    };

    let Some(first_parent) = entry.parents.first() else {
        return record_intro(acc, file_path);
    };
    if is_new_file {
        return record_intro(acc, file_path);
    }

    let after_blob = repo.read_blob(&entry.commit, &file_path)?;
    let before_blob = repo.read_blob(first_parent, &old_file_path)?;

    if let (Some(before), Some(after), Some(l)) = (before_blob.as_ref(), after_blob.as_ref(), lang)
    {
        if is_ast_cosmetic_equivalent(before, after, l)?
            || is_symbol_cosmetic_equivalent(before, after, l, symbol)?
        {
            return acc.record_cosmetic(repo, &entry.commit, seed_path, origin, true);
        }
        let sym_before =
            crate::symbols::find_symbol_by_name(before, l, &symbol.qualified_name, &symbol.name)?;
        let sym_after =
            crate::symbols::find_symbol_by_name(after, l, &symbol.qualified_name, &symbol.name)?;
        if sym_before.is_none() && sym_after.is_some() {
            return record_intro(acc, file_path);
        }
    } else if before_blob.is_none() && after_blob.is_some() {
        return record_intro(acc, file_path);
    }

    let hunk_distance = compute_min_hunk_distance(matched_file, seed_range);
    let ast_verified = lang.is_some() && before_blob.is_some() && after_blob.is_some();
    acc.record_evidence(
        repo,
        &entry.commit,
        EvidenceItem {
            seed_index,
            origin,
            from_pure_addition,
            kind: EvidenceKind::SymbolBodyModified {
                path: file_path,
                symbol: symbol.qualified_name.clone(),
                hunk_distance,
            },
        },
        seed_path,
        ast_verified,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_anchor_history(
    repo: &impl GitRepo,
    target_commit: &CommitId,
    seed_path: &RepoPath,
    anchor_range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    limit: usize,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let entries = repo.log_line_range(target_commit, seed_path, anchor_range, limit)?;
    for entry in entries {
        let info = assess_file_change_in_commit(repo, &entry.commit, seed_path)?;
        if info.assessment == FileChangeAssessment::CosmeticVerified {
            acc.record_cosmetic(repo, &entry.commit, seed_path, origin, true)?;
            continue;
        }
        acc.record_evidence(
            repo,
            &entry.commit,
            EvidenceItem {
                seed_index,
                origin,
                from_pure_addition: true,
                kind: EvidenceKind::ContextAnchorBlame {
                    path: seed_path.clone(),
                    lines: anchor_range,
                },
            },
            seed_path,
            info.assessment == FileChangeAssessment::SubstantiveVerified,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_pickaxe(
    repo: &impl GitRepo,
    target_commit: &CommitId,
    seed_path: &RepoPath,
    tokens: &[String],
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    config: &CandidateConfig,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    for token in tokens.iter().take(config.max_tokens_per_seed) {
        let commits =
            repo.log_pickaxe(target_commit, seed_path, token, config.max_pickaxe_commits)?;
        for commit in commits {
            let info = assess_file_change_in_commit(repo, &commit, seed_path)?;
            if info.assessment == FileChangeAssessment::CosmeticVerified {
                acc.record_cosmetic(repo, &commit, seed_path, origin, true)?;
                continue;
            }
            acc.record_evidence(
                repo,
                &commit,
                EvidenceItem {
                    seed_index,
                    origin,
                    from_pure_addition,
                    kind: EvidenceKind::PickaxeTokenMatch {
                        path: seed_path.clone(),
                        token: token.clone(),
                    },
                },
                seed_path,
                info.assessment == FileChangeAssessment::SubstantiveVerified,
            )?;
        }
    }
    Ok(())
}

fn map_range_for_peel(
    info: &FileChangeAssessmentInfo,
    path: &RepoPath,
    after_range: LineRange,
) -> Result<Option<LineRange>> {
    if let (Some(before), Some(after), Some(lang)) = (
        info.before_blob.as_deref(),
        info.after_blob.as_deref(),
        Language::from_path(path),
    ) {
        if before == after {
            return Ok(Some(after_range));
        }
        return map_cosmetic_line_range(before, after, lang, after_range);
    }
    Ok(Some(after_range))
}

fn span_from_lines(lines: &[LineNumber]) -> Option<LineRange> {
    let min = lines.iter().copied().min()?;
    let max = lines.iter().copied().max()?;
    LineRange::new(min, max).ok()
}

fn compute_min_hunk_distance(file_diff: Option<&FileDiff>, seed_range: LineRange) -> u32 {
    let Some(file) = file_diff else {
        return 100;
    };
    let mut best = u32::MAX;
    for hunk in &file.hunks {
        let deleted_lines: Vec<LineNumber> = hunk.deleted.iter().map(|l| l.line_number).collect();
        let added_lines: Vec<LineNumber> = hunk.added.iter().map(|l| l.line_number).collect();
        let del_span = span_from_lines(&deleted_lines);
        let add_span = span_from_lines(&added_lines);

        if del_span.is_some() || add_span.is_some() {
            if let Some(old_r) = del_span {
                best = best.min(old_r.distance_to(seed_range));
            }
            if let Some(new_r) = add_span {
                best = best.min(new_r.distance_to(seed_range));
            }
        } else {
            if let Some(new_r) = hunk.new_line_range() {
                best = best.min(new_r.distance_to(seed_range));
            }
            if let Some(old_r) = hunk.old_line_range() {
                best = best.min(old_r.distance_to(seed_range));
            }
        }
    }
    if best == u32::MAX { 100 } else { best }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_hunk_distance_ignores_git_log_l_context_padding() -> Result<()> {
        // `git log -L` emits ±3 context lines around line 6, inflating the `@@` range to 1..=11.
        let diff = concat!(
            "diff --git a/f.rs b/f.rs\n",
            "--- a/f.rs\n",
            "+++ b/f.rs\n",
            "@@ -3,7 +3,7 @@\n",
            " line3\n",
            " line4\n",
            " line5\n",
            "-line6_old\n",
            "+line6_new\n",
            " line7\n",
            " line8\n",
            " line9\n",
        );
        let files = parse_unified_diff(diff)?;
        let seed_at_9 = LineRange::single(LineNumber::new(9)?);
        // Exact distance from changed line 6 to seed line 9 is 3, NOT 0 from padded range 3..=9.
        assert_eq!(compute_min_hunk_distance(files.first(), seed_at_9), 3);
        Ok(())
    }
}
