//! Pure parser for unified-zero (`git diff --unified=0 -M -C`) output.

use crate::error::{CauseError, Result};
use crate::types::{LineNumber, LineRange, RepoPath};

/// File-level change status reported in a git diff header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    /// File did not exist in the base commit.
    Added,
    /// File does not exist in the head commit.
    Deleted,
    /// Existing file was modified in place.
    Modified,
    /// File was renamed, with optional similarity percentage (0..=100).
    Renamed {
        /// Similarity score reported by git (`similarity index N%`).
        similarity: Option<u8>,
    },
    /// File was copied, with optional similarity percentage (0..=100).
    Copied {
        /// Similarity score reported by git (`similarity index N%`).
        similarity: Option<u8>,
    },
}

/// Whether a single changed line was added or deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    /// Line added in the head commit (`+`).
    Added,
    /// Line deleted from the base commit (`-`).
    Deleted,
}

/// A single added or deleted line within a diff hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    /// 1-indexed line number in the base file (for deleted) or head file (for added).
    pub line_number: LineNumber,
    /// Addition or deletion marker.
    pub kind: DiffLineKind,
    /// Line contents without the leading `+`/`-` or trailing line ending.
    pub content: String,
}

/// A contiguous hunk in a unified-zero diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// Header start line in the base file (`0` indicates insertion before line 1).
    pub old_start: u32,
    /// Number of deleted lines in the base file.
    pub old_count: u32,
    /// Header start line in the head file (`0` indicates deletion of all lines).
    pub new_start: u32,
    /// Number of added lines in the head file.
    pub new_count: u32,
    /// Lines deleted from the base file.
    pub deleted: Vec<DiffLine>,
    /// Lines added in the head file.
    pub added: Vec<DiffLine>,
}

impl Hunk {
    /// Returns `true` when the hunk only adds lines (nothing deleted in the base file).
    #[must_use]
    pub const fn is_pure_addition(&self) -> bool {
        self.old_count == 0 && self.new_count > 0
    }

    /// Inclusive 1-indexed line range deleted in the base file, if any.
    #[must_use]
    pub fn old_line_range(&self) -> Option<LineRange> {
        range_from_start_count(self.old_start, self.old_count)
    }

    /// Inclusive 1-indexed line range added in the head file, if any.
    #[must_use]
    pub fn new_line_range(&self) -> Option<LineRange> {
        range_from_start_count(self.new_start, self.new_count)
    }
}

/// Parsed diff for a single file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    /// Path in the base commit (`None` for newly added files).
    pub old_path: Option<RepoPath>,
    /// Path in the head commit (`None` for deleted files).
    pub new_path: Option<RepoPath>,
    /// Classified file status.
    pub status: FileStatus,
    /// `true` if git reported the file as binary.
    pub is_binary: bool,
    /// Hunks belonging to this file.
    pub hunks: Vec<Hunk>,
}

impl FileDiff {
    /// Returns the preferred pre-fix path (falling back to post-fix path for added files).
    #[must_use]
    pub const fn base_or_new_path(&self) -> Option<&RepoPath> {
        match (&self.old_path, &self.new_path) {
            (Some(old), _) => Some(old),
            (None, Some(new_p)) => Some(new_p),
            (None, None) => None,
        }
    }

    /// Returns the post-fix path if present, otherwise the pre-fix path.
    #[must_use]
    pub const fn new_or_base_path(&self) -> Option<&RepoPath> {
        match (&self.new_path, &self.old_path) {
            (Some(new_p), _) => Some(new_p),
            (None, Some(old)) => Some(old),
            (None, None) => None,
        }
    }
}

fn range_from_start_count(start: u32, count: u32) -> Option<LineRange> {
    if count == 0 || start == 0 {
        return None;
    }
    let end = start.checked_add(count.checked_sub(1)?)?;
    let start_ln = LineNumber::new(start).ok()?;
    let end_ln = LineNumber::new(end).ok()?;
    LineRange::new(start_ln, end_ln).ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
}

struct PendingFile {
    old_path: Option<RepoPath>,
    new_path: Option<RepoPath>,
    fallback_old: Option<RepoPath>,
    fallback_new: Option<RepoPath>,
    pending_status: PendingStatus,
    similarity: Option<u8>,
    is_binary: bool,
    hunks: Vec<Hunk>,
}

impl PendingFile {
    const fn new() -> Self {
        Self {
            old_path: None,
            new_path: None,
            fallback_old: None,
            fallback_new: None,
            pending_status: PendingStatus::Modified,
            similarity: None,
            is_binary: false,
            hunks: Vec::new(),
        }
    }

    fn finish(self) -> FileDiff {
        let old_path = if self.pending_status == PendingStatus::Added {
            None
        } else {
            self.old_path.or(self.fallback_old)
        };
        let new_path = if self.pending_status == PendingStatus::Deleted {
            None
        } else {
            self.new_path.or(self.fallback_new)
        };
        let status = match self.pending_status {
            PendingStatus::Renamed => FileStatus::Renamed {
                similarity: self.similarity,
            },
            PendingStatus::Copied => FileStatus::Copied {
                similarity: self.similarity,
            },
            PendingStatus::Added => FileStatus::Added,
            PendingStatus::Deleted => FileStatus::Deleted,
            PendingStatus::Modified => {
                if old_path.is_none() {
                    FileStatus::Added
                } else if new_path.is_none() {
                    FileStatus::Deleted
                } else {
                    FileStatus::Modified
                }
            }
        };
        FileDiff {
            old_path,
            new_path,
            status,
            is_binary: self.is_binary,
            hunks: self.hunks,
        }
    }
}

struct PendingHunk {
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    next_old: u32,
    next_new: u32,
    deleted: Vec<DiffLine>,
    added: Vec<DiffLine>,
}

impl PendingHunk {
    fn finish(self) -> Hunk {
        Hunk {
            old_start: self.old_start,
            old_count: self.old_count,
            new_start: self.new_start,
            new_count: self.new_count,
            deleted: self.deleted,
            added: self.added,
        }
    }
}

/// Parses the output of `git diff --unified=0 -M -C`.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] if a hunk header or diff path is malformed.
pub fn parse_unified_diff(input: &str) -> Result<Vec<FileDiff>> {
    let mut files = Vec::new();
    let mut current_file: Option<PendingFile> = None;
    let mut current_hunk: Option<PendingHunk> = None;

    for raw_line in input.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            if let Some(file) = current_file.take() {
                files.push(file.finish());
            }
            let mut file = PendingFile::new();
            if let Some((old_p, new_p)) = parse_diff_git_paths(rest) {
                file.fallback_old = Some(old_p);
                file.fallback_new = Some(new_p);
            }
            current_file = Some(file);
            continue;
        }

        if current_file.is_none() {
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            if let Some(content) = line.strip_prefix('-') {
                let line_number =
                    LineNumber::new(hunk.next_old).map_err(|_| CauseError::ParseError {
                        context: "unified diff",
                        detail: format!("deleted line number underflow/zero at hunk line: {line}"),
                    })?;
                hunk.next_old = hunk.next_old.saturating_add(1);
                hunk.deleted.push(DiffLine {
                    line_number,
                    kind: DiffLineKind::Deleted,
                    content: content.to_owned(),
                });
                continue;
            }
            if let Some(content) = line.strip_prefix('+') {
                let line_number =
                    LineNumber::new(hunk.next_new).map_err(|_| CauseError::ParseError {
                        context: "unified diff",
                        detail: format!("added line number underflow/zero at hunk line: {line}"),
                    })?;
                hunk.next_new = hunk.next_new.saturating_add(1);
                hunk.added.push(DiffLine {
                    line_number,
                    kind: DiffLineKind::Added,
                    content: content.to_owned(),
                });
                continue;
            }
            if line.starts_with('\\') {
                // "\ No newline at end of file"
                continue;
            }
            if line.starts_with(' ') {
                // Defensive support if context lines ever appear.
                hunk.next_old = hunk.next_old.saturating_add(1);
                hunk.next_new = hunk.next_new.saturating_add(1);
                continue;
            }
        }

        if line.starts_with("@@ ") {
            flush_hunk(&mut current_file, &mut current_hunk);
            let parsed = parse_hunk_header(line)?;
            current_hunk = Some(parsed);
            continue;
        }

        if let Some(file) = current_file.as_mut() {
            parse_file_header_line(file, line)?;
        }
    }

    flush_hunk(&mut current_file, &mut current_hunk);
    if let Some(file) = current_file.take() {
        files.push(file.finish());
    }
    Ok(files)
}

fn flush_hunk(current_file: &mut Option<PendingFile>, current_hunk: &mut Option<PendingHunk>) {
    if let (Some(file), Some(hunk)) = (current_file.as_mut(), current_hunk.take()) {
        file.hunks.push(hunk.finish());
    }
}

fn parse_file_header_line(file: &mut PendingFile, line: &str) -> Result<()> {
    if line.starts_with("new file mode ") {
        file.pending_status = PendingStatus::Added;
    } else if line.starts_with("deleted file mode ") {
        file.pending_status = PendingStatus::Deleted;
    } else if let Some(rest) = line.strip_prefix("rename from ") {
        file.pending_status = PendingStatus::Renamed;
        file.old_path = Some(RepoPath::parse(rest)?);
    } else if let Some(rest) = line.strip_prefix("rename to ") {
        file.pending_status = PendingStatus::Renamed;
        file.new_path = Some(RepoPath::parse(rest)?);
    } else if let Some(rest) = line.strip_prefix("copy from ") {
        file.pending_status = PendingStatus::Copied;
        file.old_path = Some(RepoPath::parse(rest)?);
    } else if let Some(rest) = line.strip_prefix("copy to ") {
        file.pending_status = PendingStatus::Copied;
        file.new_path = Some(RepoPath::parse(rest)?);
    } else if let Some(rest) = line.strip_prefix("similarity index ") {
        file.similarity = rest
            .strip_suffix('%')
            .and_then(|num| num.parse::<u8>().ok());
    } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
        file.is_binary = true;
    } else if let Some(rest) = line.strip_prefix("--- ") {
        let path_part = rest.split('\t').next().unwrap_or(rest);
        if path_part == "/dev/null" {
            file.pending_status = PendingStatus::Added;
            file.old_path = None;
        } else {
            let stripped = path_part.strip_prefix("a/").unwrap_or(path_part);
            file.old_path = Some(RepoPath::parse(stripped)?);
        }
    } else if let Some(rest) = line.strip_prefix("+++ ") {
        let path_part = rest.split('\t').next().unwrap_or(rest);
        if path_part == "/dev/null" {
            file.pending_status = PendingStatus::Deleted;
            file.new_path = None;
        } else {
            let stripped = path_part.strip_prefix("b/").unwrap_or(path_part);
            file.new_path = Some(RepoPath::parse(stripped)?);
        }
    }
    Ok(())
}

fn parse_diff_git_paths(rest: &str) -> Option<(RepoPath, RepoPath)> {
    // Common case: "a/<path> b/<path>" where the paths are identical after stripping prefixes.
    let without_a = rest.strip_prefix("a/")?;
    let sep = " b/";
    let mut search_from = 0usize;
    while let Some(rel_idx) = without_a.get(search_from..).and_then(|s| s.find(sep)) {
        let split_idx = search_from + rel_idx;
        let old_candidate = without_a.get(..split_idx)?;
        let new_candidate = without_a.get(split_idx + sep.len()..)?;
        if old_candidate == new_candidate {
            return Some((
                RepoPath::parse(old_candidate).ok()?,
                RepoPath::parse(new_candidate).ok()?,
            ));
        }
        search_from = split_idx + 1;
    }
    // Fallback for single-space-free renames; explicit `rename from`/`rename to` overrides this.
    let (old_raw, new_raw) = without_a.split_once(sep)?;
    Some((
        RepoPath::parse(old_raw).ok()?,
        RepoPath::parse(new_raw).ok()?,
    ))
}

fn parse_hunk_header(line: &str) -> Result<PendingHunk> {
    let inner = line
        .strip_prefix("@@ ")
        .and_then(|s| s.split_once(" @@"))
        .map(|(coords, _)| coords)
        .ok_or_else(|| CauseError::ParseError {
            context: "hunk header",
            detail: format!("invalid hunk header: {line}"),
        })?;
    let (old_part, new_part) = inner
        .split_once(' ')
        .ok_or_else(|| CauseError::ParseError {
            context: "hunk header",
            detail: format!("missing range separator in hunk header: {line}"),
        })?;
    let (old_start, old_count) = parse_range_spec(old_part, '-', line)?;
    let (new_start, new_count) = parse_range_spec(new_part, '+', line)?;
    Ok(PendingHunk {
        old_start,
        old_count,
        new_start,
        new_count,
        next_old: old_start,
        next_new: new_start,
        deleted: Vec::new(),
        added: Vec::new(),
    })
}

fn parse_range_spec(spec: &str, prefix: char, full_line: &str) -> Result<(u32, u32)> {
    let body = spec
        .strip_prefix(prefix)
        .ok_or_else(|| CauseError::ParseError {
            context: "hunk header",
            detail: format!("expected '{prefix}' prefix in '{spec}' ({full_line})"),
        })?;
    if let Some((start_s, count_s)) = body.split_once(',') {
        let start = start_s.parse::<u32>().map_err(|e| CauseError::ParseError {
            context: "hunk header",
            detail: format!("invalid start line '{start_s}' ({full_line}): {e}"),
        })?;
        let count = count_s.parse::<u32>().map_err(|e| CauseError::ParseError {
            context: "hunk header",
            detail: format!("invalid count '{count_s}' ({full_line}): {e}"),
        })?;
        Ok((start, count))
    } else {
        let start = body.parse::<u32>().map_err(|e| CauseError::ParseError {
            context: "hunk header",
            detail: format!("invalid start line '{body}' ({full_line}): {e}"),
        })?;
        Ok((start, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_omitted_counts_and_pure_addition() -> Result<()> {
        let diff = "\
diff --git a/src/math.rs b/src/math.rs
index 1111111..2222222 100644
--- a/src/math.rs
+++ b/src/math.rs
@@ -10 +10 @@ fn divide
-    a / b
+    a.checked_div(b)
@@ -0,0 +1,2 @@
+// header
+use core::num;
@@ -14,0 +17,2 @@ fn guard
+    if b == 0 { return None; }
+    // safe
\\ No newline at end of file
";
        let files = parse_unified_diff(diff)?;
        assert_eq!(files.len(), 1);
        let file = files.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing file".to_owned(),
        })?;
        assert_eq!(file.status, FileStatus::Modified);
        assert_eq!(file.hunks.len(), 3);

        let h0 = file.hunks.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing hunk 0".to_owned(),
        })?;
        assert!(!h0.is_pure_addition());
        assert_eq!(
            h0.old_line_range(),
            Some(LineRange::single(LineNumber::new(10)?))
        );
        assert_eq!(h0.deleted.len(), 1);
        assert_eq!(h0.added.len(), 1);

        let h1 = file.hunks.get(1).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing hunk 1".to_owned(),
        })?;
        assert!(h1.is_pure_addition());
        assert_eq!(h1.old_line_range(), None);
        assert_eq!(h1.new_start, 1);

        let h2 = file.hunks.get(2).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing hunk 2".to_owned(),
        })?;
        assert!(h2.is_pure_addition());
        assert_eq!(h2.old_start, 14);
        assert_eq!(h2.added.len(), 2);
        Ok(())
    }

    #[test]
    fn parses_rename_new_deleted_binary_and_spaces() -> Result<()> {
        let diff = "\
diff --git a/src/old name.rs b/src/new name.rs
similarity index 92%
rename from src/old name.rs
rename to src/new name.rs
--- a/src/old name.rs
+++ b/src/new name.rs
@@ -3 +3 @@
-let x = 1;
+let x = 2;
diff --git a/src/added file.rs b/src/added file.rs
new file mode 100644
--- /dev/null
+++ b/src/added file.rs
@@ -0,0 +1 @@
+fn ok() {}
diff --git a/assets/logo.png b/assets/logo.png
Binary files a/assets/logo.png and b/assets/logo.png differ
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-bye
";
        let files = parse_unified_diff(diff)?;
        assert_eq!(files.len(), 4);

        let renamed = files.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing renamed".to_owned(),
        })?;
        assert_eq!(
            renamed.status,
            FileStatus::Renamed {
                similarity: Some(92)
            }
        );
        assert_eq!(
            renamed.old_path.as_ref().map(RepoPath::as_str),
            Some("src/old name.rs")
        );
        assert_eq!(
            renamed.new_path.as_ref().map(RepoPath::as_str),
            Some("src/new name.rs")
        );

        let added = files.get(1).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing added".to_owned(),
        })?;
        assert_eq!(added.status, FileStatus::Added);
        assert_eq!(added.old_path, None);

        let binary = files.get(2).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing binary".to_owned(),
        })?;
        assert!(binary.is_binary);

        let deleted = files.get(3).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing deleted".to_owned(),
        })?;
        assert_eq!(deleted.status, FileStatus::Deleted);
        assert_eq!(deleted.new_path, None);
        Ok(())
    }

    #[test]
    fn parses_context_lines_emitted_by_git_log_l() -> Result<()> {
        // `git log -L` ignores `--unified=0` and emits 3 lines of context,
        // with blank context lines rendered as a single leading space.
        let diff = concat!(
            "diff --git a/f.rs b/f.rs\n",
            "index c027772..fbe1c9d 100644\n",
            "--- a/f.rs\n",
            "+++ b/f.rs\n",
            "@@ -1,8 +1,8 @@\n",
            " pub fn f() {\n",
            "     let a = 1;\n",
            " \n",
            "     let b = 2;\n",
            " \n",
            "-    let c = 3;\n",
            "+    let c = 30;\n",
            "     a + b + c\n",
            " }\n",
        );
        let files = parse_unified_diff(diff)?;
        let file = files.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing file".to_owned(),
        })?;
        let hunk = file.hunks.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing hunk".to_owned(),
        })?;
        assert_eq!(hunk.deleted.len(), 1);
        assert_eq!(hunk.added.len(), 1);
        assert_eq!(
            hunk.deleted.first().map(|l| l.line_number),
            Some(LineNumber::new(6)?)
        );
        assert_eq!(
            hunk.added.first().map(|l| l.line_number),
            Some(LineNumber::new(6)?)
        );
        assert!(!hunk.is_pure_addition());
        Ok(())
    }
}
