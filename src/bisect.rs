//! Pure, deterministic DAG binary search state machine for regression bisection.
//!
//! Operates purely on `(commit, parents)` edges without invoking `git bisect`,
//! eliminating mutable repository bisect state and locale-dependent stdout parsing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::types::CommitId;

/// Outcome of running a reproduction command against a single checked-out commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReproOutcome {
    /// Exit code `0`: bug did not reproduce (good).
    Pass,
    /// Non-zero exit code other than `125`: bug reproduced (bad).
    Fail {
        /// Process exit code, or `None` if terminated by signal / pre-seeded.
        exit_code: Option<i32>,
    },
    /// Exit code `125`: commit could not be tested (e.g. build failure).
    Skip,
    /// Command exceeded its configured timeout.
    TimedOut,
}

impl ReproOutcome {
    /// Returns `true` when the repro passed (`good`).
    #[must_use]
    pub const fn is_pass(self) -> bool {
        matches!(self, Self::Pass)
    }

    /// Returns `true` when the repro failed (`bad`).
    #[must_use]
    pub const fn is_fail(self) -> bool {
        matches!(self, Self::Fail { .. })
    }

    /// Returns `true` when the commit was untestable (`Skip` or `TimedOut`).
    #[must_use]
    pub const fn is_untestable(self) -> bool {
        matches!(self, Self::Skip | Self::TimedOut)
    }
}

/// Final verdict produced by DAG bisection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BisectOutcome {
    /// Exactly one commit remains as the first failing revision.
    ExactFirstBad {
        /// Proved first-bad commit.
        commit: CommitId,
    },
    /// One or more untestable (`Skip` / `TimedOut`) commits block exact isolation.
    AmbiguousWithSkipped {
        /// Oldest known failing commit.
        bad_commit: CommitId,
        /// Remaining candidate commits (sorted ascending by `CommitId`).
        candidates: Vec<CommitId>,
    },
    /// Every ancestor down to a root commit failed the repro command.
    BugPresentAtRoot {
        /// Root commit where the bug was already present.
        root: CommitId,
    },
    /// No passing ancestor was found within the configured search window.
    NoGoodCommitFound {
        /// Oldest failing commit tested before stopping.
        oldest_tested: CommitId,
    },
    /// The supplied `(good, bad)` range contained no commits to bisect.
    EmptyRange,
}

/// Deterministic in-memory DAG bisection graph over a `good..bad` commit subgraph.
#[derive(Clone, Debug)]
pub struct BisectGraph {
    parents: BTreeMap<CommitId, Vec<CommitId>>,
    remaining: BTreeSet<CommitId>,
    current_bad: CommitId,
    tested: BTreeMap<CommitId, ReproOutcome>,
    skipped: BTreeSet<CommitId>,
}

impl BisectGraph {
    /// Constructs a bisection graph from `bad` and the `(commit, parents)` edges in `good..bad`.
    #[must_use]
    pub fn new(bad: CommitId, edges: Vec<(CommitId, Vec<CommitId>)>) -> Self {
        let mut nodes = BTreeSet::new();
        for (commit, _) in &edges {
            nodes.insert(commit.clone());
        }

        let mut parents = BTreeMap::new();
        for (commit, commit_parents) in edges {
            let filtered: Vec<CommitId> = commit_parents
                .into_iter()
                .filter(|p| nodes.contains(p))
                .collect();
            parents.insert(commit, filtered);
        }

        let mut tested = BTreeMap::new();
        if nodes.contains(&bad) {
            tested.insert(bad.clone(), ReproOutcome::Fail { exit_code: None });
        }

        Self {
            parents,
            remaining: nodes,
            current_bad: bad,
            tested,
            skipped: BTreeSet::new(),
        }
    }

    /// Returns the number of candidate commits still remaining in the search space.
    #[must_use]
    pub fn remaining_len(&self) -> usize {
        self.remaining.len()
    }

    /// Returns `true` if `commit` belongs to the current remaining search space.
    #[must_use]
    pub fn contains_remaining(&self, commit: &CommitId) -> bool {
        self.remaining.contains(commit)
    }

    /// Returns all ancestors of `start` (including `start`) that lie inside `remaining`.
    #[must_use]
    pub fn ancestors_in_remaining(&self, start: &CommitId) -> BTreeSet<CommitId> {
        let mut visited = BTreeSet::new();
        if !self.remaining.contains(start) {
            return visited;
        }
        let mut queue = VecDeque::new();
        visited.insert(start.clone());
        queue.push_back(start.clone());
        while let Some(node) = queue.pop_front() {
            if let Some(node_parents) = self.parents.get(&node) {
                for parent in node_parents {
                    if self.remaining.contains(parent) && visited.insert(parent.clone()) {
                        queue.push_back(parent.clone());
                    }
                }
            }
        }
        visited
    }

    /// Selects the next untestable-free commit that maximizes worst-case pruning balance.
    ///
    /// Ties break deterministically by ascending `CommitId`.
    #[must_use]
    pub fn next_probe(&self) -> Option<CommitId> {
        let total = self.remaining.len();
        if total <= 1 {
            return None;
        }

        let mut best: Option<(usize, CommitId)> = None;
        for candidate in &self.remaining {
            if self.tested.contains_key(candidate) || self.skipped.contains(candidate) {
                continue;
            }
            let anc_count = self.ancestors_in_remaining(candidate).len();
            let balance = anc_count.min(total.saturating_sub(anc_count));
            let replace = match &best {
                None => true,
                Some((best_balance, best_id)) => {
                    balance > *best_balance || (balance == *best_balance && candidate < best_id)
                }
            };
            if replace {
                best = Some((balance, candidate.clone()));
            }
        }

        best.map(|(_, id)| id)
    }

    /// Applies an observed repro outcome for `commit` and shrinks the search space.
    pub fn record_outcome(&mut self, commit: &CommitId, outcome: ReproOutcome) {
        self.tested.insert(commit.clone(), outcome);
        if !self.remaining.contains(commit) {
            return;
        }
        match outcome {
            ReproOutcome::Fail { .. } => {
                self.remaining = self.ancestors_in_remaining(commit);
                self.current_bad = commit.clone();
            }
            ReproOutcome::Pass => {
                let passing_ancestors = self.ancestors_in_remaining(commit);
                self.remaining.retain(|id| !passing_ancestors.contains(id));
            }
            ReproOutcome::Skip | ReproOutcome::TimedOut => {
                self.skipped.insert(commit.clone());
            }
        }
    }

    /// Produces the final [`BisectOutcome`] after probing completes.
    #[must_use]
    pub fn finish(&self) -> BisectOutcome {
        if self.remaining.is_empty() {
            return BisectOutcome::EmptyRange;
        }
        if self.remaining.len() == 1 && self.remaining.contains(&self.current_bad) {
            return BisectOutcome::ExactFirstBad {
                commit: self.current_bad.clone(),
            };
        }
        BisectOutcome::AmbiguousWithSkipped {
            bad_commit: self.current_bad.clone(),
            candidates: self.remaining.iter().cloned().collect(),
        }
    }
}

/// Drives `graph` to completion using the supplied `probe` closure.
///
/// # Errors
///
/// Propagates any error returned by `probe`.
pub fn run_bisect<F>(graph: &mut BisectGraph, mut probe: F) -> Result<BisectOutcome>
where
    F: FnMut(&CommitId) -> Result<ReproOutcome>,
{
    while let Some(next) = graph.next_probe() {
        let outcome = probe(&next)?;
        graph.record_outcome(&next, outcome);
    }
    Ok(graph.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    type DagEdges = Vec<(CommitId, Vec<CommitId>)>;

    fn id(n: u32) -> Result<CommitId> {
        CommitId::parse(&format!("{n:040x}"))
    }

    fn linear_edges(count: u32) -> Result<(CommitId, DagEdges)> {
        let mut edges = Vec::new();
        for i in 1..=count {
            let parents = if i == 1 { vec![] } else { vec![id(i - 1)?] };
            edges.push((id(i)?, parents));
        }
        Ok((id(count)?, edges))
    }

    #[test]
    fn linear_chains_bisect_in_log_steps() -> Result<()> {
        for (len, max_probes) in [(1_u32, 0_usize), (2, 1), (10, 4), (32, 5)] {
            for first_bad in 1..=len {
                let (bad, edges) = linear_edges(len)?;
                let mut graph = BisectGraph::new(bad, edges);
                let mut probes = 0usize;
                let outcome = run_bisect(&mut graph, |commit| {
                    probes += 1;
                    let idx = u32::from_str_radix(commit.as_str().trim_start_matches('0'), 16)
                        .unwrap_or(0);
                    if idx >= first_bad {
                        Ok(ReproOutcome::Fail { exit_code: Some(1) })
                    } else {
                        Ok(ReproOutcome::Pass)
                    }
                })?;
                assert_eq!(
                    outcome,
                    BisectOutcome::ExactFirstBad {
                        commit: id(first_bad)?
                    }
                );
                assert!(
                    probes <= max_probes,
                    "len={len} first_bad={first_bad} took {probes} probes (max {max_probes})"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn skipped_commits_away_vs_adjacent_to_boundary() -> Result<()> {
        // Skip commit 3 when bug starts at 7: exact isolation still succeeds.
        let (bad, edges) = linear_edges(10)?;
        let mut graph = BisectGraph::new(bad.clone(), edges.clone());
        let outcome = run_bisect(&mut graph, |commit| {
            if *commit == id(3)? {
                return Ok(ReproOutcome::Skip);
            }
            if *commit >= id(7)? {
                Ok(ReproOutcome::Fail { exit_code: Some(1) })
            } else {
                Ok(ReproOutcome::Pass)
            }
        })?;
        assert_eq!(outcome, BisectOutcome::ExactFirstBad { commit: id(7)? });

        // Skip commit 6 when bug starts at 7: ambiguous between 6 and 7.
        let mut graph2 = BisectGraph::new(bad, edges);
        let outcome2 = run_bisect(&mut graph2, |commit| {
            if *commit == id(6)? {
                return Ok(ReproOutcome::TimedOut);
            }
            if *commit >= id(7)? {
                Ok(ReproOutcome::Fail { exit_code: Some(1) })
            } else {
                Ok(ReproOutcome::Pass)
            }
        })?;
        assert_eq!(
            outcome2,
            BisectOutcome::AmbiguousWithSkipped {
                bad_commit: id(7)?,
                candidates: vec![id(6)?, id(7)?],
            }
        );
        Ok(())
    }

    #[test]
    fn diamond_merge_branch_bug_and_merge_bug() -> Result<()> {
        // DAG: 1 -> 2 (left) -> 4 (merge), 1 -> 3 (right) -> 4 (merge)
        let edges = vec![
            (id(1)?, vec![]),
            (id(2)?, vec![id(1)?]),
            (id(3)?, vec![id(1)?]),
            (id(4)?, vec![id(2)?, id(3)?]),
        ];

        // Bug introduced on branch commit 3.
        let mut g_branch = BisectGraph::new(id(4)?, edges.clone());
        let branch_outcome = run_bisect(&mut g_branch, |commit| {
            if *commit == id(3)? || *commit == id(4)? {
                Ok(ReproOutcome::Fail { exit_code: Some(1) })
            } else {
                Ok(ReproOutcome::Pass)
            }
        })?;
        assert_eq!(
            branch_outcome,
            BisectOutcome::ExactFirstBad { commit: id(3)? }
        );

        // Both parents pass; merge commit 4 introduces the regression.
        let mut g_merge = BisectGraph::new(id(4)?, edges);
        let merge_outcome = run_bisect(&mut g_merge, |commit| {
            if *commit == id(4)? {
                Ok(ReproOutcome::Fail { exit_code: Some(1) })
            } else {
                Ok(ReproOutcome::Pass)
            }
        })?;
        assert_eq!(
            merge_outcome,
            BisectOutcome::ExactFirstBad { commit: id(4)? }
        );
        Ok(())
    }

    #[test]
    fn empty_range_returns_empty_outcome() -> Result<()> {
        let mut graph = BisectGraph::new(id(1)?, vec![]);
        let outcome = run_bisect(&mut graph, |_| Ok(ReproOutcome::Pass))?;
        assert_eq!(outcome, BisectOutcome::EmptyRange);
        Ok(())
    }
}
