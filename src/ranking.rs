//! Deterministic scoring, score breakdowns, confidence calibration, and top-level analysis.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::candidates::{
    CandidateConfig, CandidateRecord, EvidenceItem, EvidenceKind, generate_candidates,
};
use crate::diff::parse_unified_diff;
use crate::error::Result;
use crate::git::GitRepo;
use crate::seed::{SeedOrigin, SeedSet, extract_seeds};
use crate::types::{AbstainReason, CommitId, Confidence, Score};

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
}

/// Full structured report produced by [`analyze_commit`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseReport {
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
}

/// Runs the complete Stage 1 deterministic causal attribution pipeline for `rev`.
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
            fix_commit,
            parent_commit: None,
            is_merge_fix: false,
            fix_profile: empty_fix_profile(),
            confidence: Confidence::Abstain,
            abstain_reason: Some(AbstainReason::RootCommit),
            warnings: vec!["target commit is a root commit with no parent diff".to_owned()],
            candidates: Vec::new(),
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
            fix_commit,
            parent_commit: Some(parent_commit),
            is_merge_fix,
            fix_profile,
            confidence: Confidence::Abstain,
            abstain_reason: Some(AbstainReason::NoSubstantiveDiff),
            warnings,
            candidates: Vec::new(),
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

    let mut scored: Vec<(RankedCandidate, usize)> = raw_candidates
        .into_values()
        .map(|rec| score_candidate(rec, seed_set, &seeds_with_symbol_body_mod))
        .collect();

    scored.sort_by(|(a, a_ev), (b, b_ev)| {
        b.score
            .cmp(&a.score)
            .then_with(|| b_ev.cmp(a_ev))
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| a.commit.cmp(&b.commit))
    });

    let candidates: Vec<RankedCandidate> = scored.into_iter().map(|(c, _)| c).collect();
    let (confidence, abstain_reason) = calibrate_confidence(&candidates, &mut warnings);

    CauseReport {
        fix_commit,
        parent_commit: Some(parent_commit),
        is_merge_fix,
        fix_profile,
        confidence,
        abstain_reason,
        warnings,
        candidates,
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

struct EvidenceScores {
    blame: NamedBlameMap,
    sym_mod: SeedTermMap,
    sym_intro: SeedTermMap,
    anchor: SeedTermMap,
    pickaxe: SeedTermMap,
    explained_seeds: BTreeSet<usize>,
    primary_symbol: Option<String>,
    primary_symbol_is_production: bool,
}

impl EvidenceScores {
    const fn new() -> Self {
        Self {
            blame: BTreeMap::new(),
            sym_mod: BTreeMap::new(),
            sym_intro: BTreeMap::new(),
            anchor: BTreeMap::new(),
            pickaxe: BTreeMap::new(),
            explained_seeds: BTreeSet::new(),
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
        has_production_seeds: bool,
        seeds_with_body_mod: &BTreeSet<usize>,
    ) {
        for item in evidence {
            let origin_weight = if has_production_seeds && item.origin == SeedOrigin::Test {
                0.20
            } else {
                1.0
            };
            self.explained_seeds.insert(item.seed_index);
            match &item.kind {
                EvidenceKind::DirectLineBlame { path, lines } => {
                    insert_best(
                        &mut self.blame,
                        item.seed_index,
                        (
                            0.45 * origin_weight,
                            "direct_line_blame",
                            format!("blame on {path}:{lines}"),
                        ),
                    );
                }
                EvidenceKind::BlamePeeledThroughCosmetic {
                    path,
                    lines,
                    skipped_cosmetic,
                } => {
                    insert_best(
                        &mut self.blame,
                        item.seed_index,
                        (
                            0.50 * origin_weight,
                            "blame_peeled_cosmetic",
                            format!(
                                "peeled through {} cosmetic commit(s) to {path}:{lines}",
                                skipped_cosmetic.len()
                            ),
                        ),
                    );
                }
                EvidenceKind::SymbolBodyModified {
                    path,
                    symbol,
                    hunk_distance,
                } => {
                    self.consider_primary_symbol(symbol, item.origin);
                    let base = if item.from_pure_addition { 0.45 } else { 0.35 };
                    let clamped_dist = f64::from((*hunk_distance).min(15));
                    let proximity = 0.15 * (1.0 - clamped_dist / 15.0);
                    insert_best_pair(
                        &mut self.sym_mod,
                        item.seed_index,
                        (
                            (base + proximity) * origin_weight,
                            format!("modified {symbol} in {path} (distance {hunk_distance})"),
                        ),
                    );
                }
                EvidenceKind::SymbolIntroduced { path, symbol } => {
                    self.consider_primary_symbol(symbol, item.origin);
                    let base = if item.from_pure_addition
                        && !seeds_with_body_mod.contains(&item.seed_index)
                    {
                        0.42
                    } else {
                        0.28
                    };
                    insert_best_pair(
                        &mut self.sym_intro,
                        item.seed_index,
                        (
                            base * origin_weight,
                            format!("introduced {symbol} in {path}"),
                        ),
                    );
                }
                EvidenceKind::ContextAnchorBlame { path, lines } => {
                    insert_best_pair(
                        &mut self.anchor,
                        item.seed_index,
                        (
                            0.18 * origin_weight,
                            format!("context anchor blame on {path}:{lines}"),
                        ),
                    );
                }
                EvidenceKind::PickaxeTokenMatch { path, token } => {
                    insert_best_pair(
                        &mut self.pickaxe,
                        item.seed_index,
                        (
                            0.18 * origin_weight,
                            format!("pickaxe match '{token}' in {path}"),
                        ),
                    );
                }
            }
        }
    }

    fn flush(self, breakdown: &mut Vec<ScoreComponent>) -> (f64, Option<String>) {
        let mut total = 0.0_f64;
        for (_, (delta, name, detail)) in self.blame {
            total += delta;
            breakdown.push(ScoreComponent {
                name: name.to_owned(),
                delta,
                detail,
            });
        }
        let groups: [(&str, SeedTermMap); 4] = [
            ("symbol_body_modified", self.sym_mod),
            ("symbol_introduced", self.sym_intro),
            ("context_anchor_blame", self.anchor),
            ("pickaxe_token_match", self.pickaxe),
        ];
        for (name, map) in groups {
            for (_, (delta, detail)) in map {
                total += delta;
                breakdown.push(ScoreComponent {
                    name: name.to_owned(),
                    delta,
                    detail,
                });
            }
        }
        if self.explained_seeds.len() > 1 {
            let extra = usize_to_f64(self.explained_seeds.len() - 1);
            let bonus = (extra * 0.08).min(0.20);
            total += bonus;
            breakdown.push(ScoreComponent {
                name: "multi_seed_corroboration".to_owned(),
                delta: bonus,
                detail: format!("explains {} distinct seeds", self.explained_seeds.len()),
            });
        }
        (total, self.primary_symbol)
    }
}

fn apply_penalties(
    rec: &CandidateRecord,
    has_production_seeds: bool,
    breakdown: &mut Vec<ScoreComponent>,
) -> f64 {
    let mut delta = 0.0_f64;
    if rec.is_cosmetic_only() {
        delta -= 0.60;
        breakdown.push(ScoreComponent {
            name: "cosmetic_only_penalty".to_owned(),
            delta: -0.60,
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

    let files_changed = rec.classification.breadth.files_changed;
    if files_changed >= 50 {
        delta -= 0.25;
        breakdown.push(ScoreComponent {
            name: "wide_refactor_penalty".to_owned(),
            delta: -0.25,
            detail: format!("broad commit touching {files_changed} files"),
        });
    } else if files_changed >= 15 {
        delta -= 0.15;
        breakdown.push(ScoreComponent {
            name: "wide_refactor_penalty".to_owned(),
            delta: -0.15,
            detail: format!("broad commit touching {files_changed} files"),
        });
    }

    if has_production_seeds && !rec.touches_production && rec.touches_test {
        delta -= 0.35;
        breakdown.push(ScoreComponent {
            name: "test_only_candidate_penalty".to_owned(),
            delta: -0.35,
            detail: "candidate only touches test files while fix modifies production code"
                .to_owned(),
        });
    }
    delta
}

fn score_candidate(
    rec: CandidateRecord,
    seed_set: &SeedSet,
    seeds_with_body_mod: &BTreeSet<usize>,
) -> (RankedCandidate, usize) {
    let mut breakdown = Vec::new();
    let mut ev_scores = EvidenceScores::new();
    ev_scores.ingest(
        &rec.evidence,
        seed_set.has_production_seeds,
        seeds_with_body_mod,
    );
    let (mut total, primary_symbol) = ev_scores.flush(&mut breakdown);
    total += apply_penalties(&rec, seed_set.has_production_seeds, &mut breakdown);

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
    };

    (candidate, substantive_evidence_count)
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
        warnings.push(format!(
            "top candidate {} is a squashed merge{pr_hint}; attribution is coarse",
            top.commit.short()
        ));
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
        files: files.into_iter().collect(),
        symbols: symbols.into_iter().collect(),
    }
}

#[allow(clippy::cast_precision_loss)]
const fn usize_to_f64(value: usize) -> f64 {
    value as f64
}
