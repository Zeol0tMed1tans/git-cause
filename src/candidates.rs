//! Recall-first multi-signal candidate generator with AST cosmetic peel-through.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, FileStatus, parse_unified_diff};
use crate::error::Result;
use crate::git::{GitRepo, LineHistoryEntry};
use crate::metadata::{CommitClassification, CommitMeta, classify_commit};
use crate::seed::{Seed, SeedOrigin, SeedSet};
use crate::symbols::ParsedFile;
use crate::types::{CommitId, Language, LineNumber, LineRange, RepoPath, SymbolInfo};

const MAX_PICKAXE_QUERIES_PER_RUN: usize = 24;
const GIANT_CONTAINER_LINES: u32 = 80;
const GIANT_CALLABLE_LINES: u32 = 160;

const fn default_max_seeds() -> usize {
    64
}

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
    /// Maximum seeds processed per analysis run (file-fair round-robin when exceeded).
    #[serde(default = "default_max_seeds")]
    pub max_seeds: usize,
}

impl Default for CandidateConfig {
    fn default() -> Self {
        Self {
            max_line_history: 25,
            max_pickaxe_commits: 15,
            max_cosmetic_peel_depth: 5,
            max_tokens_per_seed: 3,
            max_seeds: default_max_seeds(),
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
    /// Seed files newly created by this commit (not renamed or modified from parent).
    pub created_seed_files: BTreeSet<RepoPath>,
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
    let mut cache = CandidateWorkCache::default();
    let mut selected = select_seed_indices(seed_set, config.max_seeds);
    // Process production seeds first so test seeds never exhaust the pickaxe budget.
    selected.sort_by_key(|&idx| {
        let is_test = seed_set
            .seeds
            .get(idx)
            .is_some_and(|s| s.origin() == SeedOrigin::Test);
        (u8::from(is_test), idx)
    });

    for seed_index in selected {
        if let Some(seed) = seed_set.seeds.get(seed_index) {
            process_seed(
                repo, parent, seed_index, seed, seed_set, config, &mut cache, &mut acc,
            )?;
        }
    }

    Ok(acc.into_records())
}

fn select_seed_indices(seed_set: &SeedSet, max_seeds: usize) -> Vec<usize> {
    let total = seed_set.seeds.len();
    if total <= max_seeds {
        return (0..total).collect();
    }
    let mut by_path: BTreeMap<&RepoPath, Vec<usize>> = BTreeMap::new();
    for (idx, seed) in seed_set.seeds.iter().enumerate() {
        by_path.entry(seed.path()).or_default().push(idx);
    }
    for indices in by_path.values_mut() {
        indices.sort_by_key(|&idx| {
            let prio = seed_set
                .seeds
                .get(idx)
                .map_or(u8::MAX, seed_selection_priority);
            (prio, idx)
        });
    }
    let groups: Vec<Vec<usize>> = by_path.into_values().collect();
    let mut selected = Vec::with_capacity(max_seeds);
    let mut depth = 0usize;
    while selected.len() < max_seeds {
        let mut added_any = false;
        for group in &groups {
            if let Some(&idx) = group.get(depth) {
                selected.push(idx);
                added_any = true;
                if selected.len() == max_seeds {
                    break;
                }
            }
        }
        if !added_any {
            break;
        }
        depth += 1;
    }
    selected
}

const fn seed_selection_priority(seed: &Seed) -> u8 {
    let base = match seed {
        Seed::DeletedLines {
            substantive: true, ..
        } => 0,
        Seed::PureAdditionSymbol { .. } => 1,
        Seed::PureAdditionAnchor { .. } => 2,
        Seed::DeletedLines {
            substantive: false, ..
        } => 3,
    };
    match seed.origin() {
        SeedOrigin::Production => base,
        SeedOrigin::Test => base + 4,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SymbolCommitOutcome {
    Introduced { file_created: bool },
    Cosmetic,
    Modified { ast_verified: bool },
}

#[derive(Default)]
struct CandidateWorkCache {
    line_history: BTreeMap<(RepoPath, LineRange, usize), Vec<LineHistoryEntry>>,
    pickaxe: BTreeMap<(RepoPath, String, usize), Vec<CommitId>>,
    pickaxe_queries_run: usize,
    parsed_blobs: BTreeMap<(CommitId, RepoPath), Option<Rc<ParsedFile>>>,
    path_lang_hints: BTreeMap<RepoPath, Language>,
    file_assessments: BTreeMap<(CommitId, RepoPath), Rc<FileChangeAssessmentInfo>>,
    symbol_assessments: BTreeMap<(CommitId, RepoPath, String), SymbolCommitOutcome>,
}

impl CandidateWorkCache {
    fn parse_and_cache(
        &mut self,
        commit: &CommitId,
        path: &RepoPath,
        bytes: Vec<u8>,
    ) -> Result<Option<Rc<ParsedFile>>> {
        let key = (commit.clone(), path.clone());
        if let Some(cached) = self.parsed_blobs.get(&key) {
            return Ok(cached.clone());
        }
        let hint = self.path_lang_hints.get(path).copied();
        let parsed = ParsedFile::parse(path, bytes, hint)?.map(|pf| {
            let is_dot_h = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("h"));
            if !pf.has_error() || (is_dot_h && pf.language() == Language::Cpp) {
                self.path_lang_hints.insert(path.clone(), pf.language());
            }
            Rc::new(pf)
        });
        self.parsed_blobs.insert(key, parsed.clone());
        Ok(parsed)
    }

    fn parsed_blob_cached(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
        path: &RepoPath,
    ) -> Result<Option<Rc<ParsedFile>>> {
        let key = (commit.clone(), path.clone());
        if let Some(cached) = self.parsed_blobs.get(&key) {
            return Ok(cached.clone());
        }
        if Language::from_path(path).is_none() {
            self.parsed_blobs.insert(key, None);
            return Ok(None);
        }
        let Some(bytes) = repo.read_blob(commit, path)? else {
            self.parsed_blobs.insert(key, None);
            return Ok(None);
        };
        self.parse_and_cache(commit, path, bytes)
    }

    fn log_line_range_cached(
        &mut self,
        repo: &impl GitRepo,
        target: &CommitId,
        path: &RepoPath,
        range: LineRange,
        limit: usize,
    ) -> Result<Vec<LineHistoryEntry>> {
        let key = (path.clone(), range, limit);
        if let Some(cached) = self.line_history.get(&key) {
            return Ok(cached.clone());
        }
        let entries = repo.log_line_range(target, path, range, limit)?;
        self.line_history.insert(key, entries.clone());
        Ok(entries)
    }

    fn log_pickaxe_cached(
        &mut self,
        repo: &impl GitRepo,
        target: &CommitId,
        path: &RepoPath,
        token: &str,
        limit: usize,
    ) -> Result<Option<Vec<CommitId>>> {
        let key = (path.clone(), token.to_owned(), limit);
        if let Some(cached) = self.pickaxe.get(&key) {
            return Ok(Some(cached.clone()));
        }
        if self.pickaxe_queries_run >= MAX_PICKAXE_QUERIES_PER_RUN {
            return Ok(None);
        }
        self.pickaxe_queries_run += 1;
        let commits = repo.log_pickaxe(target, path, token, limit)?;
        self.pickaxe.insert(key, commits.clone());
        Ok(Some(commits))
    }

    fn assess_file_cached(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
        path: &RepoPath,
    ) -> Result<Rc<FileChangeAssessmentInfo>> {
        let key = (commit.clone(), path.clone());
        if let Some(cached) = self.file_assessments.get(&key) {
            return Ok(Rc::clone(cached));
        }
        let info = Rc::new(assess_file_change_in_commit(repo, self, commit, path)?);
        self.file_assessments.insert(key, Rc::clone(&info));
        Ok(info)
    }
}

#[allow(clippy::too_many_arguments)]
fn process_seed(
    repo: &impl GitRepo,
    parent: &CommitId,
    seed_index: usize,
    seed: &Seed,
    seed_set: &SeedSet,
    config: &CandidateConfig,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let origin = seed.origin();
    let path = seed.path();
    let tokens = seed.tokens();
    let is_pure = seed.is_pure_addition();
    let is_test_with_prod = origin == SeedOrigin::Test && seed_set.has_production_seeds;
    match seed {
        Seed::DeletedLines {
            range,
            enclosing_symbol,
            substantive,
            ..
        } => {
            if !process_deleted_seed(
                repo,
                parent,
                path,
                *range,
                enclosing_symbol.as_ref(),
                *substantive,
                seed_index,
                origin,
                is_pure,
                seed_set,
                config,
                cache,
                acc,
            )? {
                return Ok(());
            }
        }
        Seed::PureAdditionSymbol {
            symbol,
            anchor_range,
            ..
        } => {
            if is_test_with_prod {
                return Ok(());
            }
            process_pure_addition_seed(
                repo,
                parent,
                path,
                Some(symbol),
                *anchor_range,
                seed_index,
                origin,
                config,
                cache,
                acc,
            )?;
        }
        Seed::PureAdditionAnchor { anchor_range, .. } => {
            if is_test_with_prod {
                return Ok(());
            }
            process_pure_addition_seed(
                repo,
                parent,
                path,
                None,
                *anchor_range,
                seed_index,
                origin,
                config,
                cache,
                acc,
            )?;
        }
    }

    let pickaxe_limit = if seed_set.seeds.len() > 6 {
        config.max_pickaxe_commits.min(8)
    } else {
        config.max_pickaxe_commits
    };
    collect_pickaxe(
        repo,
        parent,
        path,
        tokens,
        seed_index,
        origin,
        is_pure,
        config.max_tokens_per_seed,
        pickaxe_limit,
        cache,
        acc,
    )
}

#[allow(clippy::too_many_arguments)]
fn process_pure_addition_seed(
    repo: &impl GitRepo,
    parent: &CommitId,
    path: &RepoPath,
    symbol: Option<&SymbolInfo>,
    anchor_range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    config: &CandidateConfig,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    if let Some(sym) = symbol {
        collect_symbol_history(
            repo,
            parent,
            path,
            sym,
            anchor_range,
            seed_index,
            origin,
            true,
            config.max_line_history,
            cache,
            acc,
        )?;
        collect_peeled_blame(
            repo,
            parent,
            path,
            anchor_range,
            seed_index,
            origin,
            true,
            true,
            config.max_cosmetic_peel_depth,
            false,
            cache,
            acc,
        )
    } else {
        collect_peeled_blame(
            repo,
            parent,
            path,
            anchor_range,
            seed_index,
            origin,
            true,
            true,
            config.max_cosmetic_peel_depth,
            false,
            cache,
            acc,
        )?;
        collect_anchor_history(
            repo,
            parent,
            path,
            anchor_range,
            seed_index,
            origin,
            config.max_line_history,
            cache,
            acc,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn process_deleted_seed(
    repo: &impl GitRepo,
    parent: &CommitId,
    path: &RepoPath,
    range: LineRange,
    enclosing_symbol: Option<&SymbolInfo>,
    substantive: bool,
    seed_index: usize,
    origin: SeedOrigin,
    is_pure: bool,
    seed_set: &SeedSet,
    config: &CandidateConfig,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<bool> {
    if !substantive {
        let skip = match origin {
            SeedOrigin::Production => seed_set.has_substantive_production_seeds,
            SeedOrigin::Test => seed_set.has_substantive_seeds,
        };
        if !skip {
            collect_peeled_blame(
                repo, parent, path, range, seed_index, origin, is_pure, false, 0, true, cache, acc,
            )?;
        }
        return Ok(false);
    }
    collect_peeled_blame(
        repo,
        parent,
        path,
        range,
        seed_index,
        origin,
        is_pure,
        false,
        config.max_cosmetic_peel_depth,
        false,
        cache,
        acc,
    )?;
    if origin == SeedOrigin::Test && seed_set.has_production_seeds {
        return Ok(false);
    }
    if let Some(symbol) = enclosing_symbol {
        collect_symbol_history(
            repo,
            parent,
            path,
            symbol,
            range,
            seed_index,
            origin,
            is_pure,
            config.max_line_history,
            cache,
            acc,
        )?;
    }
    Ok(true)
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
                repo.commit_numstat(commit)?
            };
            let classification = classify_commit(&meta, breadth);
            let record = CandidateRecord {
                meta,
                classification,
                evidence: Vec::new(),
                cosmetic_seed_files: BTreeSet::new(),
                substantive_seed_files: BTreeSet::new(),
                created_seed_files: BTreeSet::new(),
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
        file_created: bool,
    ) -> Result<()> {
        let origin = item.origin;
        let rec = self.ensure_record(repo, commit)?;
        match origin {
            SeedOrigin::Production => rec.touches_production = true,
            SeedOrigin::Test => rec.touches_test = true,
        }
        rec.substantive_seed_files.insert(seed_path.clone());
        if file_created {
            rec.created_seed_files.insert(seed_path.clone());
        }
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
    before_parsed: Option<Rc<ParsedFile>>,
    after_parsed: Option<Rc<ParsedFile>>,
    newly_created: bool,
}

/// Resolves whether commit `commit` changed `path_in_commit` purely cosmetically
/// (whitespace, comments, or pure rename with identical AST).
fn assess_file_change_in_commit(
    repo: &impl GitRepo,
    cache: &mut CandidateWorkCache,
    commit: &CommitId,
    path_in_commit: &RepoPath,
) -> Result<FileChangeAssessmentInfo> {
    let meta = repo.commit_meta(commit)?;
    let Some(first_parent) = meta.parents.first() else {
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::Unverified,
            prev_path: path_in_commit.clone(),
            before_parsed: None,
            after_parsed: None,
            newly_created: true,
        });
    };

    let after_blob = repo.read_blob(commit, path_in_commit)?;
    let Some(after) = after_blob else {
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::Unverified,
            prev_path: path_in_commit.clone(),
            before_parsed: None,
            after_parsed: None,
            newly_created: false,
        });
    };

    let (old_path, before_blob) = if let Some(b) = repo.read_blob(first_parent, path_in_commit)? {
        (path_in_commit.clone(), Some(b))
    } else if let Some(prev_path) = repo.renamed_from(first_parent, commit, path_in_commit)? {
        let prev_blob = repo.read_blob(first_parent, &prev_path)?;
        (prev_path, prev_blob)
    } else {
        (path_in_commit.clone(), None)
    };

    let Some(before) = before_blob else {
        // Newly introduced file in `commit`.
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::SubstantiveVerified,
            prev_path: old_path,
            before_parsed: None,
            after_parsed: None,
            newly_created: true,
        });
    };

    if before == after {
        return Ok(FileChangeAssessmentInfo {
            assessment: FileChangeAssessment::CosmeticVerified,
            prev_path: old_path,
            before_parsed: None,
            after_parsed: None,
            newly_created: false,
        });
    }

    let after_parsed = cache.parse_and_cache(commit, path_in_commit, after)?;
    let before_parsed = if after_parsed.is_some() {
        cache.parse_and_cache(first_parent, &old_path, before)?
    } else {
        None
    };

    let assessment = match (before_parsed.as_ref(), after_parsed.as_ref()) {
        (Some(bp), Some(ap)) => {
            if bp.is_ast_cosmetic_equivalent(ap)? {
                FileChangeAssessment::CosmeticVerified
            } else {
                FileChangeAssessment::SubstantiveVerified
            }
        }
        _ => FileChangeAssessment::Unverified,
    };

    Ok(FileChangeAssessmentInfo {
        assessment,
        prev_path: old_path,
        before_parsed,
        after_parsed,
        newly_created: false,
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
    allow_cosmetic_target: bool,
    cache: &mut CandidateWorkCache,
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
            allow_cosmetic_target,
            cache,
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
    allow_cosmetic_target: bool,
    cache: &mut CandidateWorkCache,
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
        let info = cache.assess_file_cached(repo, &commit, &path)?;
        if info.assessment == FileChangeAssessment::CosmeticVerified && !allow_cosmetic_target {
            acc.record_cosmetic(repo, &commit, seed_path, origin, true)?;
            let meta = repo.commit_meta(&commit)?;
            if skipped.len() < max_depth
                && let Some(parent) = meta.parents.first()
                && let Some(parent_range) = map_range_for_peel(&info, range)?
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
            info.newly_created,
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
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let (query_range, query_limit) =
        if !symbol.kind.is_callable() && symbol.span.len() > GIANT_CONTAINER_LINES {
            if !from_pure_addition {
                return Ok(());
            }
            (
                expand_range_within(seed_range, 25, symbol.span),
                limit.min(12),
            )
        } else if symbol.kind.is_callable() && symbol.span.len() > GIANT_CALLABLE_LINES {
            (expand_range_within(seed_range, 60, symbol.span), limit)
        } else {
            (symbol.span, limit)
        };

    let entries =
        cache.log_line_range_cached(repo, target_commit, seed_path, query_range, query_limit)?;

    for entry in entries {
        classify_symbol_entry(
            repo,
            &entry,
            seed_path,
            symbol,
            seed_range,
            seed_index,
            origin,
            from_pure_addition,
            cache,
            acc,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn classify_symbol_entry(
    repo: &impl GitRepo,
    entry: &LineHistoryEntry,
    seed_path: &RepoPath,
    symbol: &SymbolInfo,
    seed_range: LineRange,
    seed_index: usize,
    origin: SeedOrigin,
    from_pure_addition: bool,
    cache: &mut CandidateWorkCache,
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

    let sym_key = (
        entry.commit.clone(),
        file_path.clone(),
        symbol.qualified_name.clone(),
    );
    let outcome = if let Some(&cached) = cache.symbol_assessments.get(&sym_key) {
        cached
    } else {
        let computed = evaluate_symbol_commit(
            repo,
            cache,
            entry,
            &file_path,
            &old_file_path,
            matched_file,
            symbol,
        )?;
        cache.symbol_assessments.insert(sym_key, computed);
        computed
    };

    match outcome {
        SymbolCommitOutcome::Introduced { file_created } => acc.record_evidence(
            repo,
            &entry.commit,
            EvidenceItem {
                seed_index,
                origin,
                from_pure_addition,
                kind: EvidenceKind::SymbolIntroduced {
                    path: file_path,
                    symbol: symbol.qualified_name.clone(),
                },
            },
            seed_path,
            true,
            file_created,
        ),
        SymbolCommitOutcome::Cosmetic => {
            acc.record_cosmetic(repo, &entry.commit, seed_path, origin, true)
        }
        SymbolCommitOutcome::Modified { ast_verified } => {
            let hunk_distance = compute_min_hunk_distance(matched_file, seed_range);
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
                false,
            )
        }
    }
}

fn evaluate_symbol_commit(
    repo: &impl GitRepo,
    cache: &mut CandidateWorkCache,
    entry: &LineHistoryEntry,
    file_path: &RepoPath,
    old_file_path: &RepoPath,
    matched_file: Option<&FileDiff>,
    symbol: &SymbolInfo,
) -> Result<SymbolCommitOutcome> {
    let is_new_file = matched_file.is_some_and(|f| matches!(f.status, FileStatus::Added));
    let Some(first_parent) = entry.parents.first() else {
        return Ok(SymbolCommitOutcome::Introduced { file_created: true });
    };
    if is_new_file {
        return Ok(SymbolCommitOutcome::Introduced { file_created: true });
    }

    let after_parsed = cache.parsed_blob_cached(repo, &entry.commit, file_path)?;
    let before_parsed = cache.parsed_blob_cached(repo, first_parent, old_file_path)?;

    if let (Some(before), Some(after)) = (before_parsed.as_ref(), after_parsed.as_ref()) {
        if before.is_ast_cosmetic_equivalent(after)?
            || before.is_symbol_cosmetic_equivalent(after, symbol)?
        {
            return Ok(SymbolCommitOutcome::Cosmetic);
        }
        let sym_before = before.find_symbol(&symbol.qualified_name, &symbol.name);
        let sym_after = after.find_symbol(&symbol.qualified_name, &symbol.name);
        if sym_before.is_none() && sym_after.is_some() {
            return Ok(SymbolCommitOutcome::Introduced {
                file_created: false,
            });
        }
    } else if before_parsed.is_none() && after_parsed.is_some() {
        return Ok(SymbolCommitOutcome::Introduced { file_created: true });
    }

    let ast_verified = before_parsed.is_some() && after_parsed.is_some();
    Ok(SymbolCommitOutcome::Modified { ast_verified })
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
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let entries =
        cache.log_line_range_cached(repo, target_commit, seed_path, anchor_range, limit)?;
    for entry in entries {
        let info = cache.assess_file_cached(repo, &entry.commit, seed_path)?;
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
            info.newly_created,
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
    max_tokens_per_seed: usize,
    pickaxe_limit: usize,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    for token in tokens.iter().take(max_tokens_per_seed) {
        let Some(commits) =
            cache.log_pickaxe_cached(repo, target_commit, seed_path, token, pickaxe_limit)?
        else {
            break;
        };
        for commit in commits {
            let info = cache.assess_file_cached(repo, &commit, seed_path)?;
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
                info.newly_created,
            )?;
        }
    }
    Ok(())
}

fn expand_range_within(range: LineRange, padding: u32, bounds: LineRange) -> LineRange {
    let start_num = range
        .start()
        .get()
        .saturating_sub(padding)
        .max(bounds.start().get());
    let end_num = range
        .end()
        .get()
        .saturating_add(padding)
        .min(bounds.end().get());
    let clamped_start = start_num.min(end_num);
    let clamped_end = end_num.max(start_num);
    match (LineNumber::new(clamped_start), LineNumber::new(clamped_end)) {
        (Ok(s), Ok(e)) => LineRange::new(s, e).unwrap_or(bounds),
        _ => bounds,
    }
}

fn map_range_for_peel(
    info: &FileChangeAssessmentInfo,
    after_range: LineRange,
) -> Result<Option<LineRange>> {
    if let (Some(before), Some(after)) = (info.before_parsed.as_ref(), info.after_parsed.as_ref()) {
        if before.source() == after.source() {
            return Ok(Some(after_range));
        }
        return before.map_cosmetic_line_range(after, after_range);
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
