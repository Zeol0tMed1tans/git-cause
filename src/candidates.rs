//! Recall-first multi-signal candidate generator with AST cosmetic peel-through.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, FileStatus, parse_unified_diff};
use crate::error::Result;
use crate::git::{GitRepo, LineHistoryEntry};
use crate::metadata::{CommitClassification, CommitMeta, classify_commit};
use crate::seed::{AddedGuardSpec, Seed, SeedOrigin, SeedSet, token_specificity_key};
use crate::symbols::{
    ParsedFile, events_are_rename_only, is_line_cosmetic_only, is_whitespace_only_equivalent,
    slice_line_span,
};
use crate::types::{CommitId, Language, LineNumber, LineRange, RepoPath, SymbolInfo};

const MAX_PICKAXE_QUERIES_PER_RUN: usize = 24;
const MAX_CROSS_FILE_GREPS: usize = 3;
const MAX_CROSS_FILE_PICKAXES: usize = 3;
const MAX_CROSS_FILE_MATCH_COUNT: usize = 20;
const MAX_CROSS_FILE_SIBLINGS_PER_TOKEN: usize = 1;
const GIANT_CONTAINER_LINES: u32 = 80;
const GIANT_CALLABLE_LINES: u32 = 160;
/// Maximum identifier-only rename sweeps blamed through before giving up.
const MAX_MECHANICAL_PEEL_DEPTH: usize = 12;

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
    /// Pickaxe matched a high-specificity seed token in a sibling repository file.
    CrossFileTokenMatch {
        /// Seed file where the token appeared in the fix diff.
        seed_path: RepoPath,
        /// Sibling file in the repository where the token history matched.
        matched_path: RepoPath,
        /// Token searched.
        token: String,
    },
    /// Commit deleted a guard, cleanup call, or state reset restored by a pure-addition fix.
    GuardRemoved {
        /// File path where the guard/cleanup line was deleted.
        path: RepoPath,
        /// Distinctive token matched in the deleted statement.
        token: String,
        /// Trimmed deleted line text.
        guard_text: String,
    },
    /// Commit introduced an unchecked operand or member field that a pure-addition fix now guards.
    OperandIntroduced {
        /// File path where the operand first appeared.
        path: RepoPath,
        /// Distinctive operand token introduced.
        token: String,
        /// `true` when the operand first appeared inside an existing enclosing symbol.
        in_existing_symbol: bool,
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

    for seed_index in &selected {
        if let Some(seed) = seed_set.seeds.get(*seed_index) {
            process_seed(
                repo,
                parent,
                *seed_index,
                seed,
                seed_set,
                config,
                &mut cache,
                &mut acc,
            )?;
        }
    }

    collect_cross_file_candidates(repo, parent, &selected, seed_set, &mut cache, &mut acc)?;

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
    line_history: BTreeMap<(CommitId, RepoPath, LineRange, usize), Vec<LineHistoryEntry>>,
    pickaxe: BTreeMap<(RepoPath, String, usize), Vec<CommitId>>,
    pickaxe_queries_run: usize,
    parsed_blobs: BTreeMap<(CommitId, RepoPath), Option<Rc<ParsedFile>>>,
    commit_paths: BTreeMap<(CommitId, RepoPath), Option<RepoPath>>,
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
        let key = (target.clone(), path.clone(), range, limit);
        if let Some(cached) = self.line_history.get(&key) {
            return Ok(cached.clone());
        }
        let entries = repo.log_line_range(target, path, range, limit)?;
        self.line_history.insert(key, entries.clone());
        Ok(entries)
    }

    fn resolve_commit_path_cached(
        &mut self,
        repo: &impl GitRepo,
        commit: &CommitId,
        first_parent: Option<&CommitId>,
        seed_path: &RepoPath,
    ) -> Result<Option<RepoPath>> {
        let key = (commit.clone(), seed_path.clone());
        if let Some(cached) = self.commit_paths.get(&key) {
            return Ok(cached.clone());
        }
        let resolved = resolve_commit_path(repo, commit, first_parent, seed_path)?;
        self.commit_paths.insert(key, resolved.clone());
        Ok(resolved)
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
            added_guards,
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
                added_guards,
                seed_index,
                origin,
                seed_set,
                config,
                cache,
                acc,
            )?;
        }
        Seed::PureAdditionAnchor {
            anchor_range,
            added_guards,
            ..
        } => {
            if is_test_with_prod {
                return Ok(());
            }
            process_pure_addition_seed(
                repo,
                parent,
                path,
                None,
                *anchor_range,
                added_guards,
                seed_index,
                origin,
                seed_set,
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
    added_guards: &[AddedGuardSpec],
    seed_index: usize,
    origin: SeedOrigin,
    seed_set: &SeedSet,
    config: &CandidateConfig,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let pickaxe_limit = if seed_set.seeds.len() > 6 {
        config.max_pickaxe_commits.min(8)
    } else {
        config.max_pickaxe_commits
    };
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
        )?;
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
        )?;
    }
    if seed_set.has_pure_addition_only
        && origin == SeedOrigin::Production
        && !added_guards.is_empty()
    {
        collect_guard_and_operand_evidence(
            repo,
            parent,
            path,
            symbol,
            added_guards,
            seed_index,
            origin,
            pickaxe_limit,
            cache,
            acc,
        )?;
    }
    Ok(())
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
            SeedOrigin::Production => seed_set.has_substantive_production_deleted_seeds,
            SeedOrigin::Test => seed_set.has_substantive_deleted_seeds,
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

    fn has_commit(&self, commit: &CommitId) -> bool {
        self.records.contains_key(commit)
    }

    fn has_multi_seed_blame_candidate(&self) -> bool {
        self.records.values().any(|rec| {
            if rec.is_cosmetic_only() {
                return false;
            }
            let mut blame_seeds = BTreeSet::new();
            for item in &rec.evidence {
                if matches!(
                    item.kind,
                    EvidenceKind::DirectLineBlame { .. }
                        | EvidenceKind::BlamePeeledThroughCosmetic { .. }
                ) {
                    blame_seeds.insert(item.seed_index);
                    if blame_seeds.len() >= 2 {
                        return true;
                    }
                }
            }
            false
        })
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
    /// Identifier-only rename sweep: behavior-preserving, so blame peels through it.
    MechanicalRenameVerified,
    SubstantiveVerified,
    Unverified,
}

impl FileChangeAssessment {
    /// Returns `true` for changes that cannot alter behavior and may be peeled through.
    const fn is_peelable(self) -> bool {
        matches!(
            self,
            Self::CosmeticVerified | Self::MechanicalRenameVerified
        )
    }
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

    let after_parsed = cache.parse_and_cache(commit, path_in_commit, after.clone())?;
    let before_parsed = if after_parsed.is_some() {
        cache.parse_and_cache(first_parent, &old_path, before.clone())?
    } else {
        None
    };

    let assessment = match (before_parsed.as_ref(), after_parsed.as_ref()) {
        (Some(bp), Some(ap)) => {
            if bp.source() == ap.source() {
                FileChangeAssessment::CosmeticVerified
            } else {
                let events_before = bp.canonical_events();
                let events_after = ap.canonical_events();
                if events_before == events_after {
                    FileChangeAssessment::CosmeticVerified
                } else if events_are_rename_only(&events_before, &events_after) {
                    FileChangeAssessment::MechanicalRenameVerified
                } else if bp.has_parse_error() || ap.has_parse_error() {
                    if is_whitespace_only_equivalent(&before, &after) {
                        FileChangeAssessment::CosmeticVerified
                    } else {
                        FileChangeAssessment::Unverified
                    }
                } else {
                    FileChangeAssessment::SubstantiveVerified
                }
            }
        }
        _ => {
            if is_whitespace_only_equivalent(&before, &after) {
                FileChangeAssessment::CosmeticVerified
            } else {
                FileChangeAssessment::Unverified
            }
        }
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
    let mut stack: Vec<(CommitId, RepoPath, LineRange, Vec<CommitId>, usize)> = vec![(
        start_commit.clone(),
        start_path.clone(),
        start_range,
        Vec::new(),
        0,
    )];
    let mut visited: BTreeSet<(CommitId, RepoPath, LineRange)> = BTreeSet::new();

    while let Some((commit, path, range, skipped, mechanical_skips)) = stack.pop() {
        if !visited.insert((commit.clone(), path.clone(), range)) {
            continue;
        }
        let info = cache.assess_file_cached(repo, &commit, &path)?;
        if info.assessment.is_peelable() && !allow_cosmetic_target {
            acc.record_cosmetic(repo, &commit, seed_path, origin, true)?;
            let meta = repo.commit_meta(&commit)?;
            let is_mechanical = info.assessment == FileChangeAssessment::MechanicalRenameVerified;
            let next_mechanical = mechanical_skips + usize::from(is_mechanical);
            // Formatting-only commits share the cosmetic depth budget; mechanical rename
            // sweeps get their own larger budget so long rename chains still resolve.
            let within_budget = skipped.len() < max_depth + mechanical_skips
                && next_mechanical <= MAX_MECHANICAL_PEEL_DEPTH;
            if within_budget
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
                        stack.push((
                            next_commit,
                            next_path,
                            next_range,
                            next_skipped,
                            next_mechanical,
                        ));
                    }
                }
                continue;
            }
            // Reached max peel depth or root commit; do not emit substantive evidence.
            continue;
        }

        let ast_verified = info.assessment == FileChangeAssessment::SubstantiveVerified;
        // Anchor lines are unchanged context next to a pure addition: however many
        // behavior-preserving commits they were reached through, they stay context
        // evidence and must never be promoted to full-weight blame.
        let kind = if is_context_anchor {
            EvidenceKind::ContextAnchorBlame { path, lines: range }
        } else if !skipped.is_empty() {
            EvidenceKind::BlamePeeledThroughCosmetic {
                path,
                lines: range,
                skipped_cosmetic: skipped,
            }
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
    const MAX_RENAME_HOPS: usize = 2;
    let mut cur_commit = target_commit.clone();
    let mut cur_path = seed_path.clone();
    let mut cur_sym = symbol.clone();
    let mut cur_range = seed_range;
    let mut remaining_limit = limit;

    for hop in 0..=MAX_RENAME_HOPS {
        let Some((query_range, query_limit)) =
            symbol_query_window(&cur_sym, cur_range, remaining_limit, from_pure_addition)
        else {
            return Ok(());
        };
        let entries =
            cache.log_line_range_cached(repo, &cur_commit, &cur_path, query_range, query_limit)?;
        for entry in &entries {
            classify_symbol_entry(
                repo,
                entry,
                seed_path,
                &cur_path,
                &cur_sym,
                cur_range,
                seed_index,
                origin,
                from_pure_addition,
                cache,
                acc,
            )?;
        }
        if hop == MAX_RENAME_HOPS || entries.len() >= query_limit {
            break;
        }
        let Some(oldest) = entries.last() else {
            break;
        };
        let Some(first_parent) = oldest.parents.first() else {
            break;
        };
        let Some(prev_path) = repo.renamed_from(first_parent, &oldest.commit, &cur_path)? else {
            break;
        };
        let Some(prev_parsed) = cache.parsed_blob_cached(repo, first_parent, &prev_path)? else {
            break;
        };
        let Some(prev_sym) = prev_parsed
            .find_symbol(&cur_sym.qualified_name, &cur_sym.name)
            .cloned()
        else {
            break;
        };
        remaining_limit = query_limit.saturating_sub(entries.len()).max(1);
        cur_commit = first_parent.clone();
        cur_path = prev_path;
        cur_range = prev_sym.span;
        cur_sym = prev_sym;
    }

    Ok(())
}

fn symbol_query_window(
    symbol: &SymbolInfo,
    seed_range: LineRange,
    limit: usize,
    from_pure_addition: bool,
) -> Option<(LineRange, usize)> {
    if !symbol.kind.is_callable() && symbol.span.len() > GIANT_CONTAINER_LINES {
        if !from_pure_addition {
            return None;
        }
        Some((
            expand_range_within(seed_range, 25, symbol.span),
            limit.min(12),
        ))
    } else if symbol.kind.is_callable() && symbol.span.len() > GIANT_CALLABLE_LINES {
        Some((expand_range_within(seed_range, 60, symbol.span), limit))
    } else {
        Some((symbol.span, limit))
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_symbol_entry(
    repo: &impl GitRepo,
    entry: &LineHistoryEntry,
    seed_path: &RepoPath,
    query_path: &RepoPath,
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
        .unwrap_or_else(|| query_path.clone());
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
    let after_parsed = cache.parsed_blob_cached(repo, &entry.commit, file_path)?;
    let mut before_parsed = if is_new_file {
        None
    } else {
        cache.parsed_blob_cached(repo, first_parent, old_file_path)?
    };
    if before_parsed.is_none()
        && let Some(real_old) = repo.renamed_from(first_parent, &entry.commit, file_path)?
    {
        before_parsed = cache.parsed_blob_cached(repo, first_parent, &real_old)?;
    }
    if is_new_file && before_parsed.is_none() {
        return Ok(SymbolCommitOutcome::Introduced { file_created: true });
    }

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
fn collect_guard_and_operand_evidence(
    repo: &impl GitRepo,
    target_commit: &CommitId,
    seed_path: &RepoPath,
    symbol: Option<&SymbolInfo>,
    added_guards: &[AddedGuardSpec],
    seed_index: usize,
    origin: SeedOrigin,
    pickaxe_limit: usize,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let mut queried_tokens: BTreeSet<String> = BTreeSet::new();
    for spec in added_guards {
        let anchors: Vec<String> = guard_anchor_tokens(spec)
            .into_iter()
            .filter(|tok| {
                if spec.primary_callee.as_deref() == Some(tok.as_str()) {
                    return true;
                }
                let (is_compound, len) = token_specificity_key(tok);
                is_compound || len >= 6
            })
            .collect();
        let mut found_guard_removed = false;
        for anchor_tok in anchors {
            if queried_tokens.len() >= 2 && !queried_tokens.contains(&anchor_tok) {
                continue;
            }
            queried_tokens.insert(anchor_tok.clone());
            let Some(commits) = cache.log_pickaxe_cached(
                repo,
                target_commit,
                seed_path,
                &anchor_tok,
                pickaxe_limit,
            )?
            else {
                return Ok(());
            };
            for commit in commits {
                inspect_guard_commit(
                    repo,
                    &commit,
                    seed_path,
                    symbol,
                    spec,
                    &anchor_tok,
                    seed_index,
                    origin,
                    &mut found_guard_removed,
                    cache,
                    acc,
                )?;
            }
        }
    }
    Ok(())
}

fn guard_anchor_tokens(spec: &AddedGuardSpec) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ref callee) = spec.primary_callee {
        out.push(callee.clone());
    }
    for tok in &spec.operand_tokens {
        if !out.iter().any(|existing| existing == tok) {
            out.push(tok.clone());
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn inspect_guard_commit(
    repo: &impl GitRepo,
    commit: &CommitId,
    seed_path: &RepoPath,
    symbol: Option<&SymbolInfo>,
    spec: &AddedGuardSpec,
    anchor_tok: &str,
    seed_index: usize,
    origin: SeedOrigin,
    found_guard_removed: &mut bool,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    let meta = repo.commit_meta(commit)?;
    let first_parent = meta.parents.first();
    let Some(path_at_c) =
        cache.resolve_commit_path_cached(repo, commit, first_parent, seed_path)?
    else {
        return Ok(());
    };
    let info = cache.assess_file_cached(repo, commit, &path_at_c)?;
    if info.assessment.is_peelable() {
        return Ok(());
    }
    let lang = info
        .after_parsed
        .as_ref()
        .map(|p| p.language())
        .or_else(|| Language::from_path(&path_at_c));

    if let Some(fp) = first_parent
        && let (Some(before_bytes), Some(after_bytes)) = (
            repo.read_blob(fp, &info.prev_path)?,
            repo.read_blob(commit, &path_at_c)?,
        )
    {
        let before_str = String::from_utf8_lossy(&before_bytes);
        let after_str = String::from_utf8_lossy(&after_bytes);
        if let Some(deleted_text) =
            find_unmoved_deleted_guard_in_blobs(&before_str, &after_str, spec, anchor_tok, lang)
        {
            *found_guard_removed = true;
            return acc.record_evidence(
                repo,
                commit,
                EvidenceItem {
                    seed_index,
                    origin,
                    from_pure_addition: true,
                    kind: EvidenceKind::GuardRemoved {
                        path: path_at_c,
                        token: anchor_tok.to_owned(),
                        guard_text: deleted_text,
                    },
                },
                seed_path,
                info.assessment == FileChangeAssessment::SubstantiveVerified,
                info.newly_created,
            );
        }
    }

    if *found_guard_removed
        || !(spec.is_conditional_guard || spec.has_member_access)
        || anchor_tok.len() < 5
        || !(token_specificity_key(anchor_tok).0 || spec.has_member_access)
    {
        return Ok(());
    }
    if let (Some(bp), Some(ap)) = (info.before_parsed.as_ref(), info.after_parsed.as_ref()) {
        let in_sym = symbol.is_some_and(|sym| {
            let Some(sb) = bp.find_symbol(&sym.qualified_name, &sym.name) else {
                return false;
            };
            let Some(sa) = ap.find_symbol(&sym.qualified_name, &sym.name) else {
                return false;
            };
            count_ident_bytes(slice_line_span(bp.source(), sb.span), anchor_tok) == 0
                && count_ident_bytes(slice_line_span(ap.source(), sa.span), anchor_tok) > 0
        });
        let in_file = !in_sym
            && !info.newly_created
            && count_ident_bytes(bp.source(), anchor_tok) == 0
            && count_ident_bytes(ap.source(), anchor_tok) > 0;
        if in_sym || in_file {
            acc.record_evidence(
                repo,
                commit,
                EvidenceItem {
                    seed_index,
                    origin,
                    from_pure_addition: true,
                    kind: EvidenceKind::OperandIntroduced {
                        path: path_at_c,
                        token: anchor_tok.to_owned(),
                        in_existing_symbol: in_sym,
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

fn find_unmoved_deleted_guard_in_blobs(
    before_str: &str,
    after_str: &str,
    spec: &AddedGuardSpec,
    anchor_tok: &str,
    lang: Option<Language>,
) -> Option<String> {
    let secondary = spec
        .operand_tokens
        .iter()
        .find(|t| t.as_str() != anchor_tok)
        .map(String::as_str);
    let is_callee = spec.primary_callee.as_deref() == Some(anchor_tok);
    if !is_callee
        && spec.is_conditional_guard
        && !token_specificity_key(anchor_tok).0
        && secondary.is_none()
        && anchor_tok.len() < 10
    {
        return None;
    }

    let before_matches =
        collect_guard_line_matches(before_str, spec, anchor_tok, secondary, is_callee, lang);
    let after_matches =
        collect_guard_line_matches(after_str, spec, anchor_tok, secondary, is_callee, lang);
    if before_matches.len() <= after_matches.len() {
        return None;
    }

    let mut before_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &line in &before_matches {
        *before_counts.entry(line).or_insert(0) += 1;
    }
    let mut after_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &line in &after_matches {
        *after_counts.entry(line).or_insert(0) += 1;
    }
    let chosen = before_matches
        .iter()
        .copied()
        .find(|line| {
            before_counts.get(line).copied().unwrap_or(0)
                > after_counts.get(line).copied().unwrap_or(0)
        })
        .or_else(|| before_matches.first().copied())?;
    Some(truncate_guard_text(chosen, 120))
}

fn collect_guard_line_matches<'a>(
    source: &'a str,
    spec: &AddedGuardSpec,
    anchor_tok: &str,
    secondary: Option<&str>,
    is_callee: bool,
    lang: Option<Language>,
) -> Vec<&'a str> {
    let trimmed_lines: Vec<&'a str> = source.lines().map(str::trim).collect();
    let mut matches = Vec::new();
    for (idx, &trimmed) in trimmed_lines.iter().enumerate() {
        if is_line_cosmetic_only(trimmed, lang) {
            continue;
        }
        let is_match = if is_callee {
            contains_ident_str(trimmed, anchor_tok) && trimmed.contains('(')
        } else if !spec.is_conditional_guard {
            crate::seed::is_state_reset_assignment(trimmed)
                && trimmed
                    .split_once('=')
                    .is_some_and(|(lhs, _)| contains_ident_str(lhs, anchor_tok))
        } else {
            contains_ident_str(trimmed, anchor_tok)
                && secondary.is_none_or(|sec| contains_ident_str(trimmed, sec))
                && (crate::seed::is_assert_or_check_macro(trimmed)
                    || ((crate::seed::starts_conditional_guard(trimmed)
                        || trimmed.contains(" if (")
                        || trimmed.contains(" if("))
                        && has_nearby_exit_action(&trimmed_lines, idx, lang)))
        };
        if is_match {
            matches.push(trimmed);
        }
    }
    matches
}

fn has_nearby_exit_action(
    trimmed_lines: &[&str],
    start_idx: usize,
    lang: Option<Language>,
) -> bool {
    let end_idx = (start_idx + 4).min(trimmed_lines.len().saturating_sub(1));
    for idx in start_idx..=end_idx {
        let Some(&line) = trimmed_lines.get(idx) else {
            break;
        };
        if is_line_cosmetic_only(line, lang) {
            continue;
        }
        if idx > start_idx
            && (line.starts_with("else ")
                || line.starts_with("else{")
                || line == "else"
                || line.starts_with("} else"))
        {
            return false;
        }
        if crate::seed::line_has_exit_action(line) {
            return true;
        }
    }
    false
}

fn contains_ident_str(text: &str, needle: &str) -> bool {
    count_ident_bytes(text.as_bytes(), needle) > 0
}

fn count_ident_bytes(haystack: &[u8], needle: &str) -> usize {
    let target = needle.as_bytes();
    if target.is_empty() || haystack.len() < target.len() {
        return 0;
    }
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut count = 0usize;
    let mut idx = 0usize;
    while idx + target.len() <= haystack.len() {
        if haystack.get(idx..idx + target.len()) == Some(target) {
            let before_ok = idx == 0 || !haystack.get(idx - 1).is_some_and(|&b| is_ident_byte(b));
            let after_ok = haystack
                .get(idx + target.len())
                .is_none_or(|&b| !is_ident_byte(b));
            if before_ok && after_ok {
                count += 1;
                idx += target.len();
                continue;
            }
        }
        idx += 1;
    }
    count
}

fn truncate_guard_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("").to_owned()
}

fn resolve_commit_path(
    repo: &impl GitRepo,
    commit: &CommitId,
    first_parent: Option<&CommitId>,
    seed_path: &RepoPath,
) -> Result<Option<RepoPath>> {
    if repo.read_blob(commit, seed_path)?.is_some() {
        return Ok(Some(seed_path.clone()));
    }
    let Some(fp) = first_parent else {
        return Ok(None);
    };
    let changed = repo.diff_name_only(fp, commit)?;
    let seed_base = seed_path
        .as_str()
        .rsplit_once('/')
        .map_or(seed_path.as_str(), |(_, f)| f);
    if let Some(exact_base) = changed.iter().find(|p| {
        let b = p.as_str().rsplit_once('/').map_or(p.as_str(), |(_, f)| f);
        b == seed_base
    }) {
        return Ok(Some(exact_base.clone()));
    }
    let seed_stem = path_stem(seed_path.as_str());
    let seed_ext = seed_path.extension();
    Ok(changed
        .into_iter()
        .find(|p| path_stem(p.as_str()) == seed_stem && p.extension() == seed_ext))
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
            let meta = repo.commit_meta(&commit)?;
            let path_at_commit = cache
                .resolve_commit_path_cached(repo, &commit, meta.parents.first(), seed_path)?
                .unwrap_or_else(|| seed_path.clone());
            let info = cache.assess_file_cached(repo, &commit, &path_at_commit)?;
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
                        path: path_at_commit,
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

fn collect_cross_file_candidates(
    repo: &impl GitRepo,
    parent: &CommitId,
    selected: &[usize],
    seed_set: &SeedSet,
    cache: &mut CandidateWorkCache,
    acc: &mut CandidateAccumulator,
) -> Result<()> {
    if selected.len() >= 3 && acc.has_multi_seed_blame_candidate() {
        return Ok(());
    }
    let seed_paths: BTreeSet<&RepoPath> = seed_set.seeds.iter().map(Seed::path).collect();
    let mut token_items: Vec<(usize, SeedOrigin, bool, &RepoPath, &str)> = Vec::new();
    let mut seen_tokens: BTreeSet<&str> = BTreeSet::new();
    for &seed_index in selected {
        let Some(seed) = seed_set.seeds.get(seed_index) else {
            continue;
        };
        if seed_set.has_production_seeds && seed.origin() != SeedOrigin::Production {
            continue;
        }
        for token in seed.tokens() {
            let (is_compound, len) = token_specificity_key(token.as_str());
            if len < 6 || (!is_compound && len < 12) || !seen_tokens.insert(token.as_str()) {
                continue;
            }
            token_items.push((
                seed_index,
                seed.origin(),
                seed.is_pure_addition(),
                seed.path(),
                token.as_str(),
            ));
        }
    }
    token_items.sort_by_key(|item| std::cmp::Reverse(token_specificity_key(item.4)));

    let mut pickaxes_used = 0usize;
    for (seed_index, origin, from_pure_addition, seed_path, token) in
        token_items.into_iter().take(MAX_CROSS_FILE_GREPS)
    {
        if pickaxes_used >= MAX_CROSS_FILE_PICKAXES {
            break;
        }
        let matches = repo.grep_files_fixed(parent, token)?;
        if matches.is_empty() || matches.len() > MAX_CROSS_FILE_MATCH_COUNT {
            continue;
        }
        let mut siblings: Vec<RepoPath> = matches
            .into_iter()
            .filter(|p| !seed_paths.contains(p) && !p.is_generated_path())
            .collect();
        siblings.sort_by_key(|p| (sibling_path_priority(seed_path, p), p.clone()));
        for sibling_path in siblings.into_iter().take(MAX_CROSS_FILE_SIBLINGS_PER_TOKEN) {
            if pickaxes_used >= MAX_CROSS_FILE_PICKAXES {
                break;
            }
            let key = (sibling_path.clone(), token.to_owned(), 5usize);
            let commits = if let Some(cached) = cache.pickaxe.get(&key) {
                cached.clone()
            } else {
                pickaxes_used += 1;
                let found = repo.log_pickaxe(parent, &sibling_path, token, 5)?;
                cache.pickaxe.insert(key, found.clone());
                found
            };
            for commit in commits {
                if acc.has_commit(&commit) {
                    continue;
                }
                let info = cache.assess_file_cached(repo, &commit, &sibling_path)?;
                if info.assessment == FileChangeAssessment::CosmeticVerified {
                    continue;
                }
                acc.record_evidence(
                    repo,
                    &commit,
                    EvidenceItem {
                        seed_index,
                        origin,
                        from_pure_addition,
                        kind: EvidenceKind::CrossFileTokenMatch {
                            seed_path: seed_path.clone(),
                            matched_path: sibling_path.clone(),
                            token: token.to_owned(),
                        },
                    },
                    &sibling_path,
                    info.assessment == FileChangeAssessment::SubstantiveVerified,
                    info.newly_created,
                )?;
            }
        }
    }
    Ok(())
}

fn sibling_path_priority(seed_path: &RepoPath, candidate: &RepoPath) -> u8 {
    let ext = candidate.extension().unwrap_or("");
    let is_header = matches!(
        ext.to_ascii_lowercase().as_str(),
        "h" | "hpp" | "hh" | "hxx" | "d.ts"
    );
    if is_header {
        return 0;
    }
    let is_doc_or_map = matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "rst" | "txt" | "po" | "map" | "1" | "2" | "3" | "5" | "7"
    );
    if candidate.is_test_path() || is_doc_or_map {
        return 3;
    }
    let seed_str = seed_path.as_str();
    let cand_str = candidate.as_str();
    let seed_dir = seed_str.rsplit_once('/').map_or("", |(d, _)| d);
    let cand_dir = cand_str.rsplit_once('/').map_or("", |(d, _)| d);
    if seed_dir == cand_dir || path_stem(seed_str) == path_stem(cand_str) {
        1
    } else {
        2
    }
}

fn path_stem(s: &str) -> &str {
    let base = s.rsplit_once('/').map_or(s, |(_, f)| f);
    base.rsplit_once('.').map_or(base, |(stem, _)| stem)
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

    #[test]
    fn deleted_guard_matching_enforces_kind_and_exit_context() {
        let reset_spec = AddedGuardSpec {
            is_conditional_guard: false,
            text: "signature = NULL;".to_owned(),
            operand_tokens: vec!["signature".to_owned()],
            primary_callee: None,
            has_member_access: false,
        };
        let reset_before_real = "EVP_SIGNATURE_free(signature);\nsignature = NULL;\n";
        let reset_after = "EVP_SIGNATURE_free(signature);\n";
        assert_eq!(
            find_unmoved_deleted_guard_in_blobs(
                reset_before_real,
                reset_after,
                &reset_spec,
                "signature",
                Some(Language::C),
            )
            .as_deref(),
            Some("signature = NULL;")
        );
        let reset_before_if = "if (signature != NULL && ctx == NULL) {\n    return -1;\n}\n";
        assert_eq!(
            find_unmoved_deleted_guard_in_blobs(
                reset_before_if,
                "",
                &reset_spec,
                "signature",
                Some(Language::C),
            ),
            None
        );

        let cond_spec = AddedGuardSpec {
            is_conditional_guard: true,
            text: "if (nr_bufs > max_bufs) return -EINVAL;".to_owned(),
            operand_tokens: vec!["nr_bufs".to_owned()],
            primary_callee: None,
            has_member_access: false,
        };
        let cond_before_real = "if (nr_bufs > limit)\n    return -EINVAL;\n";
        assert_eq!(
            find_unmoved_deleted_guard_in_blobs(
                cond_before_real,
                "",
                &cond_spec,
                "nr_bufs",
                Some(Language::C),
            )
            .as_deref(),
            Some("if (nr_bufs > limit)")
        );
        assert_eq!(
            find_unmoved_deleted_guard_in_blobs(
                "return dm_op(domid, nr_bufs, nat);\n",
                "",
                &cond_spec,
                "nr_bufs",
                Some(Language::C),
            ),
            None
        );
        assert_eq!(
            find_unmoved_deleted_guard_in_blobs(
                "if (nr_bufs > 0) {\n    total += nr_bufs;\n}\n",
                "",
                &cond_spec,
                "nr_bufs",
                Some(Language::C),
            ),
            None
        );
    }
}
