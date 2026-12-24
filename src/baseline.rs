//! Plain `git blame` baseline used strictly for empirical comparison in `bench`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::diff::{FileStatus, parse_unified_diff};
use crate::error::Result;
use crate::git::GitRepo;
use crate::types::CommitId;

/// Result produced by plain unenhanced `git blame` on deleted lines of `F^1..F`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameBaselineReport {
    /// Distinct commits returned by plain `git blame`, ranked by blamed line count desc.
    pub candidates: Vec<CommitId>,
    /// Total distinct candidate commits returned (measures ambiguity).
    pub candidate_count: usize,
    /// `true` when the fix deleted zero lines (so plain blame had nothing to trace).
    pub had_no_deleted_lines: bool,
}

/// Runs plain `git blame --porcelain` (no `-w`, no `-M -C`, no AST peel-through, no symbols).
///
/// # Errors
///
/// Propagates git subprocess and parsing errors.
pub fn baseline_blame(repo: &impl GitRepo, rev: &str) -> Result<BlameBaselineReport> {
    let fix_commit = repo.resolve_commit(rev)?;
    let fix_meta = repo.commit_meta(&fix_commit)?;
    let Some(parent_commit) = fix_meta.parents.first() else {
        return Ok(BlameBaselineReport {
            candidates: Vec::new(),
            candidate_count: 0,
            had_no_deleted_lines: true,
        });
    };

    let diff_text = repo.diff_unified_zero(parent_commit, &fix_commit)?;
    let files = parse_unified_diff(&diff_text)?;

    let mut counts: BTreeMap<CommitId, usize> = BTreeMap::new();
    let mut saw_deleted_lines = false;

    for file in &files {
        if file.is_binary || matches!(file.status, FileStatus::Added) {
            continue;
        }
        let Some(old_path) = file.old_path.as_ref() else {
            continue;
        };
        for hunk in &file.hunks {
            let Some(old_range) = hunk.old_line_range() else {
                continue;
            };
            saw_deleted_lines = true;
            let blamed = repo.blame_range(parent_commit, old_path, old_range, false, false)?;
            for line in blamed {
                *counts.entry(line.commit).or_insert(0) += 1;
            }
        }
    }

    let mut ranked: Vec<(CommitId, usize, i64)> = Vec::with_capacity(counts.len());
    for (commit, count) in counts {
        let meta = repo.commit_meta(&commit)?;
        ranked.push((commit, count, meta.timestamp));
    }
    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let candidates: Vec<CommitId> = ranked.into_iter().map(|(id, _, _)| id).collect();
    let candidate_count = candidates.len();

    Ok(BlameBaselineReport {
        candidates,
        candidate_count,
        had_no_deleted_lines: !saw_deleted_lines,
    })
}
