//! Commit metadata classification, squash-merge mining, and benchmark trailer extraction.
//!
//! Note: [`extract_fixes_targets`] is strictly for the benchmark harness (`eval.rs`).
//! The causal analyzer must NEVER inspect the target fix commit's message or trailers.

use serde::{Deserialize, Serialize};

use crate::types::CommitId;

/// Commit metadata read from `git`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitMeta {
    /// Full object ID.
    pub id: CommitId,
    /// Parent object IDs (empty for root commits, length > 1 for merge commits).
    pub parents: Vec<CommitId>,
    /// Author name.
    pub author_name: String,
    /// Author Unix timestamp in seconds.
    pub timestamp: i64,
    /// First line (subject) of the commit message.
    pub subject: String,
    /// Remaining commit message body (excluding subject).
    pub body: String,
}

/// Summary diff size metrics for a commit relative to its first parent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffBreadth {
    /// Number of files modified by the commit.
    pub files_changed: usize,
    /// Total lines inserted.
    pub insertions: usize,
    /// Total lines deleted.
    pub deletions: usize,
}

/// Structural classification of a candidate commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitClassification {
    /// PR / MR numbers extracted from the subject or body.
    pub pr_numbers: Vec<u32>,
    /// Full commit SHAs referenced inside a squash-merge body.
    pub embedded_shas: Vec<CommitId>,
    /// `true` if the commit looks like a squashed pull-request merge.
    pub is_squash_merge: bool,
    /// `true` if the commit message strongly suggests formatting/style-only work.
    pub is_likely_cosmetic_msg: bool,
    /// Breadth of changes in this commit.
    pub breadth: DiffBreadth,
}

/// Classifies a candidate commit from its metadata and diff breadth.
#[must_use]
pub fn classify_commit(meta: &CommitMeta, breadth: DiffBreadth) -> CommitClassification {
    let full_message = if meta.body.is_empty() {
        meta.subject.clone()
    } else {
        format!("{}\n{}", meta.subject, meta.body)
    };

    let pr_numbers = extract_pr_numbers(&full_message);
    let embedded_shas = extract_embedded_shas(&meta.body);
    let is_squash_merge = detect_squash_merge(meta, &pr_numbers, &embedded_shas, breadth);
    let is_likely_cosmetic_msg = detect_cosmetic_message(&meta.subject);

    CommitClassification {
        pr_numbers,
        embedded_shas,
        is_squash_merge,
        is_likely_cosmetic_msg,
        breadth,
    }
}

/// Trailer source type for benchmark case mining.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinedTrailerKind {
    /// Explicit `Fixes:` trailer naming an introducing commit SHA.
    Fixes,
    /// `This reverts commit <sha>` trailer.
    Revert,
}

/// Extracts ground-truth fix target revisions from `Fixes:` and `This reverts commit` trailers.
///
/// Strictly for benchmark mining — never called by causal analysis on the fix commit itself.
#[must_use]
pub fn extract_fixes_targets(meta: &CommitMeta) -> Vec<String> {
    extract_fixes_targets_classified(meta)
        .into_iter()
        .map(|(sha, _)| sha)
        .collect()
}

/// Extracts ground-truth fix targets paired with their trailer kind (`Fixes` vs `Revert`).
///
/// Supports `Fixes: <hex>`, `Fixes: commit <hex>`, and `Fixes: https://.../commit/<hex>`.
/// Strictly for benchmark mining — never called by causal analysis on the fix commit itself.
#[must_use]
pub fn extract_fixes_targets_classified(meta: &CommitMeta) -> Vec<(String, MinedTrailerKind)> {
    let mut targets: Vec<(String, MinedTrailerKind)> = Vec::new();
    let full = format!("{}\n{}", meta.subject, meta.body);
    for raw_line in full.lines() {
        let line = raw_line.trim();
        if let Some(rest) = strip_ascii_prefix_ignore_case(line, "fixes:") {
            if let Some(sha) = parse_fixes_sha(rest) {
                push_unique_classified(&mut targets, sha, MinedTrailerKind::Fixes);
            }
        } else if let Some(rest) = strip_ascii_prefix_ignore_case(line, "this reverts commit ") {
            let token = rest
                .trim()
                .trim_end_matches('.')
                .split_whitespace()
                .next()
                .unwrap_or("");
            if is_hex_rev(token) {
                push_unique_classified(
                    &mut targets,
                    token.to_ascii_lowercase(),
                    MinedTrailerKind::Revert,
                );
            }
        }
    }
    targets
}

fn parse_fixes_sha(rest: &str) -> Option<String> {
    let mut tokens = rest.split_whitespace();
    let first = tokens.next()?;
    let candidate = if first.eq_ignore_ascii_case("commit") {
        tokens.next().unwrap_or("")
    } else if let Some(sha) = extract_commit_sha_from_url(first) {
        return Some(sha);
    } else {
        first
    };
    let cleaned = candidate.trim_matches(|c: char| !c.is_ascii_hexdigit());
    if is_hex_rev(cleaned) {
        Some(cleaned.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_commit_sha_from_url(token: &str) -> Option<String> {
    let (_, tail) = token.rsplit_once("/commit/")?;
    let end = tail.find(['#', '?', ')', '/', '.']).unwrap_or(tail.len());
    let sha = tail
        .get(..end)?
        .trim_matches(|c: char| !c.is_ascii_hexdigit());
    if is_hex_rev(sha) {
        Some(sha.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_hex_rev(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        input.get(prefix.len()..)
    } else {
        None
    }
}

fn extract_pr_numbers(message: &str) -> Vec<u32> {
    let mut numbers = Vec::new();
    let bytes = message.as_bytes();
    let mut idx = 0usize;
    while let Some(&b) = bytes.get(idx) {
        if b == b'#' {
            let is_valid_prefix = idx == 0
                || bytes.get(idx - 1).is_some_and(|&prev| {
                    prev == b'(' || prev.is_ascii_whitespace() || prev == b'/'
                });
            if is_valid_prefix && is_pr_context(message, idx) {
                let start = idx + 1;
                let mut end = start;
                while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                if end > start
                    && let Some(digits) = message.get(start..end)
                    && let Ok(num) = digits.parse::<u32>()
                    && num > 0
                    && !numbers.contains(&num)
                {
                    let followed_by_paren = bytes.get(end) == Some(&b')');
                    let followed_by_boundary = bytes
                        .get(end)
                        .is_none_or(|&next| !next.is_ascii_alphanumeric() && next != b'_');
                    if followed_by_paren || followed_by_boundary {
                        numbers.push(num);
                    }
                }
                idx = end;
                continue;
            }
        }
        idx += 1;
    }
    numbers
}

fn is_pr_context(message: &str, hash_idx: usize) -> bool {
    let before = message.get(..hash_idx).unwrap_or("");
    if before.ends_with('(') {
        return true;
    }
    let lower = before.to_ascii_lowercase();
    let trimmed = lower.trim_end();
    trimmed.ends_with("pull request")
        || trimmed.ends_with("pr")
        || trimmed.ends_with("mr")
        || trimmed.ends_with("merge request")
        || trimmed.ends_with("squash")
}

fn extract_embedded_shas(body: &str) -> Vec<CommitId> {
    let mut shas = Vec::new();
    let mut in_squash_block = false;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("squashed commit of the following") {
            in_squash_block = true;
            continue;
        }
        if let Some(rest) = lower.strip_prefix("commit ") {
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Ok(id) = CommitId::parse(token)
                && !shas.contains(&id)
            {
                shas.push(id);
            }
        } else if in_squash_block {
            for token in line.split_whitespace() {
                let cleaned = token.trim_matches(|c: char| !c.is_ascii_hexdigit());
                if let Ok(id) = CommitId::parse(cleaned)
                    && !shas.contains(&id)
                {
                    shas.push(id);
                }
            }
        }
    }
    shas
}

fn detect_squash_merge(
    meta: &CommitMeta,
    pr_numbers: &[u32],
    embedded_shas: &[CommitId],
    breadth: DiffBreadth,
) -> bool {
    let lower_body = meta.body.to_ascii_lowercase();
    if lower_body.contains("squashed commit of the following")
        || lower_body.contains("squash-merge")
        || !embedded_shas.is_empty()
    {
        return true;
    }

    let has_subject_pr = meta.subject.trim_end().ends_with(')') && !pr_numbers.is_empty();
    if !has_subject_pr || meta.parents.len() > 1 {
        return false;
    }

    let bullet_lines = meta
        .body
        .lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with("* ") || l.starts_with("- "))
        .count();
    let co_authors = meta
        .body
        .lines()
        .filter(|l| strip_ascii_prefix_ignore_case(l.trim_start(), "co-authored-by:").is_some())
        .count();

    bullet_lines >= 2 || co_authors >= 2 || breadth.files_changed >= 10
}

fn is_exempt_conventional_prefix(lower: &str) -> bool {
    ["fix", "bugfix", "hotfix", "feat", "revert"]
        .iter()
        .any(|kind| {
            lower.strip_prefix(kind).is_some_and(|rest| {
                rest.starts_with(':') || rest.starts_with('(') || rest.starts_with('!')
            })
        })
}

fn detect_cosmetic_message(subject: &str) -> bool {
    let lower = subject.trim().to_ascii_lowercase();
    if is_exempt_conventional_prefix(&lower) {
        return false;
    }
    let prefixes = [
        "style:",
        "style(",
        "fmt:",
        "fmt(",
        "format:",
        "format(",
        "reformat",
        "lint:",
        "lint(",
        "rustfmt",
        "prettier",
        "gofmt",
        "clang-format",
        "whitespace",
        "chore(fmt)",
        "chore(style)",
    ];
    if prefixes.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| {
        matches!(
            *w,
            "rustfmt" | "prettier" | "gofmt" | "clang-format" | "reformat" | "whitespace"
        )
    })
}

fn push_unique_classified(
    items: &mut Vec<(String, MinedTrailerKind)>,
    item: String,
    kind: MinedTrailerKind,
) {
    if !items.iter().any(|(existing, _)| existing == &item) {
        items.push((item, kind));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;

    #[test]
    fn detects_squash_merge_and_embedded_shas() -> Result<()> {
        let embedded = "1111111111111111111111111111111111111111";
        let meta = CommitMeta {
            id: CommitId::parse("2222222222222222222222222222222222222222")?,
            parents: vec![CommitId::parse("3333333333333333333333333333333333333333")?],
            author_name: "Alice".to_owned(),
            timestamp: 1_700_000_000,
            subject: "feat: add token cache (#42)".to_owned(),
            body: format!(
                "Squashed commit of the following:\n\ncommit {embedded}\nAuthor: Alice\n\n* initial cache\n* wire expiry"
            ),
        };
        let cls = classify_commit(
            &meta,
            DiffBreadth {
                files_changed: 3,
                insertions: 80,
                deletions: 10,
            },
        );
        assert!(cls.is_squash_merge);
        assert_eq!(cls.pr_numbers, vec![42]);
        assert_eq!(cls.embedded_shas, vec![CommitId::parse(embedded)?]);
        assert!(!cls.is_likely_cosmetic_msg);
        Ok(())
    }

    #[test]
    fn extracts_fixes_and_reverts_trailers() -> Result<()> {
        let meta = CommitMeta {
            id: CommitId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?,
            parents: vec![],
            author_name: "Bob".to_owned(),
            timestamp: 1_700_000_000,
            subject: "fix: guard null".to_owned(),
            body: "Fixes: deadbeef1234 (\"bad change\")\nFixes: commit 112233445566\nFixes: https://github.com/org/repo/commit/998877665544#diff-1\nThis reverts commit 0123456789abcdef0123456789abcdef01234567.\n".to_owned(),
        };
        let targets = extract_fixes_targets(&meta);
        assert_eq!(
            targets,
            vec![
                "deadbeef1234".to_owned(),
                "112233445566".to_owned(),
                "998877665544".to_owned(),
                "0123456789abcdef0123456789abcdef01234567".to_owned()
            ]
        );
        let classified = extract_fixes_targets_classified(&meta);
        assert_eq!(
            classified.first().map(|(_, k)| *k),
            Some(MinedTrailerKind::Fixes)
        );
        assert_eq!(
            classified.get(3).map(|(_, k)| *k),
            Some(MinedTrailerKind::Revert)
        );
        Ok(())
    }

    #[test]
    fn detects_cosmetic_messages_without_false_positives() -> Result<()> {
        let base_id = CommitId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?;
        let fmt_meta = CommitMeta {
            id: base_id.clone(),
            parents: vec![],
            author_name: "Bot".to_owned(),
            timestamp: 0,
            subject: "style: run rustfmt across repo".to_owned(),
            body: String::new(),
        };
        let bug_meta = CommitMeta {
            id: base_id,
            parents: vec![],
            author_name: "Dev".to_owned(),
            timestamp: 0,
            subject: "feat: compute timeout in milliseconds".to_owned(),
            body: String::new(),
        };
        assert!(classify_commit(&fmt_meta, DiffBreadth::default()).is_likely_cosmetic_msg);
        assert!(!classify_commit(&bug_meta, DiffBreadth::default()).is_likely_cosmetic_msg);
        Ok(())
    }

    #[test]
    fn fix_subjects_are_never_classified_cosmetic() {
        for subject in [
            "fix: preserve whitespace in lexer",
            "fix(parser): handle whitespace tokens",
            "fix!: stop reformatting user input",
            "feat: whitespace-aware diff viewer",
            "bugfix: rustfmt output mismatch",
            "revert: reformat sweep",
        ] {
            assert!(
                !detect_cosmetic_message(subject),
                "false positive on {subject:?}"
            );
        }
        for subject in [
            "style: run rustfmt",
            "chore(fmt): prettier sweep",
            "reformat all files",
            "fix whitespace",
            "chore: gofmt",
        ] {
            assert!(detect_cosmetic_message(subject), "missed {subject:?}");
        }
    }
}
