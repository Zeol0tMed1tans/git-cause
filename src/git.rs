//! Hardened `git` CLI adapter, deterministic caching wrapper, and pure parsers.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{CauseError, Result};
use crate::metadata::{CommitMeta, DiffBreadth};
use crate::types::{CommitId, LineNumber, LineRange, RepoPath};

/// One blamed line parsed from `git blame --porcelain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    /// 1-indexed line number in the blamed target revision.
    pub final_line: LineNumber,
    /// 1-indexed line number in `commit`'s `orig_path`.
    pub orig_line: LineNumber,
    /// Commit blamed for introducing this line.
    pub commit: CommitId,
    /// File path in `commit` (follows renames when git reports it).
    pub orig_path: RepoPath,
    /// `true` when git marked the line as a boundary (root) commit.
    pub is_boundary: bool,
}

/// One commit entry parsed from `git log -L`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineHistoryEntry {
    /// Commit ID.
    pub commit: CommitId,
    /// Parent commit IDs (empty for root commits).
    pub parents: Vec<CommitId>,
    /// Author Unix timestamp in seconds.
    pub timestamp: i64,
    /// Commit subject line.
    pub subject: String,
    /// Unified-zero diff text emitted by `git log -L` for this commit.
    pub diff_text: String,
}

/// Abstract read-only interface over a Git repository.
pub trait GitRepo {
    /// Resolves any revision expression to a full commit ID.
    ///
    /// # Errors
    ///
    /// Returns an error if the revision does not resolve to a commit.
    fn resolve_commit(&self, rev: &str) -> Result<CommitId>;

    /// Loads commit metadata (parents, author, timestamp, subject, body).
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or returns malformed output.
    fn commit_meta(&self, commit: &CommitId) -> Result<CommitMeta>;

    /// Returns `true` if `ancestor` is an ancestor of (or equal to) `descendant`.
    ///
    /// # Errors
    ///
    /// Returns an error if git exits with an unexpected status.
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool>;

    /// Returns the best common ancestor (merge base) of `first` and `second`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or finds no merge base.
    fn merge_base(&self, first: &CommitId, second: &CommitId) -> Result<CommitId>;

    /// Returns unified-zero diff text between `base` and `head` with rename/copy detection.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails.
    fn diff_unified_zero(&self, base: &CommitId, head: &CommitId) -> Result<String>;

    /// Lists file paths changed between `base` and `head`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits an invalid path.
    fn diff_name_only(&self, base: &CommitId, head: &CommitId) -> Result<Vec<RepoPath>>;

    /// Returns aggregate file/insertion/deletion counts between `base` and `head`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or returns unparseable numstat output.
    fn diff_numstat(&self, base: &CommitId, head: &CommitId) -> Result<DiffBreadth>;

    /// Returns aggregate file/insertion/deletion counts for `commit` relative to its
    /// first parent (or against the empty tree for root commits).
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or returns unparseable numstat output.
    fn commit_numstat(&self, commit: &CommitId) -> Result<DiffBreadth>;

    /// Reads raw blob bytes for `path` at `commit`, returning `Ok(None)` if absent.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails unexpectedly.
    fn read_blob(&self, commit: &CommitId, path: &RepoPath) -> Result<Option<Vec<u8>>>;

    /// Runs `git blame --porcelain` over `range` of `path` at `commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or porcelain output is malformed.
    fn blame_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        ignore_whitespace: bool,
        detect_moves: bool,
    ) -> Result<Vec<BlameLine>>;

    /// Runs `git log -L` over `range` of `path` starting at `commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or output is malformed.
    fn log_line_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        limit: usize,
    ) -> Result<Vec<LineHistoryEntry>>;

    /// Runs `git log -S <token>` following renames for `path` starting at `commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or returns invalid commit IDs.
    fn log_pickaxe(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        token: &str,
        limit: usize,
    ) -> Result<Vec<CommitId>>;

    /// Lists up to `limit` commits whose message matches the extended regex `pattern`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or output is malformed.
    fn list_commits_with_grep(&self, pattern: &str, limit: usize) -> Result<Vec<CommitMeta>>;

    /// Returns `(commit, parents)` edges for every commit in `good..bad`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits malformed commit IDs.
    fn rev_list_parents(
        &self,
        good: &CommitId,
        bad: &CommitId,
    ) -> Result<Vec<(CommitId, Vec<CommitId>)>>;

    /// Lists up to `limit` commits following first-parent links backwards from `start`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits malformed commit IDs.
    fn first_parent_chain(&self, start: &CommitId, limit: usize) -> Result<Vec<CommitId>>;

    /// Reads the raw text of a git note attached to `commit` under `refs/notes/<notes_ref>`.
    ///
    /// Returns `Ok(None)` when no note exists for `commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails for reasons other than a missing note.
    fn read_note(&self, notes_ref: &str, commit: &CommitId) -> Result<Option<String>>;

    /// Writes or overwrites a git note attached to `commit` under `refs/notes/<notes_ref>`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails.
    fn write_note(&self, notes_ref: &str, commit: &CommitId, content: &str) -> Result<()>;

    /// Lists all `(note_blob_id, target_commit_id)` entries under `refs/notes/<notes_ref>`.
    ///
    /// Returns an empty list if the notes ref does not exist yet.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits invalid SHAs.
    fn list_notes(&self, notes_ref: &str) -> Result<Vec<(CommitId, CommitId)>>;

    /// Computes `git patch-id --stable` for `commit` (`None` if the commit patch is empty).
    ///
    /// # Errors
    ///
    /// Returns an error if git fails.
    fn commit_patch_id(&self, commit: &CommitId) -> Result<Option<String>>;

    /// Lists up to `limit` commits affecting `path` (following renames) reachable from `rev`.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits invalid SHAs.
    fn list_file_commits(&self, rev: &str, path: &RepoPath, limit: usize) -> Result<Vec<CommitId>>;

    /// Lists up to `limit` commits reachable from `rev` with full metadata.
    ///
    /// # Errors
    ///
    /// Returns an error if git fails or emits malformed metadata.
    fn list_reachable_commits(&self, rev: &str, limit: usize) -> Result<Vec<CommitMeta>>;

    /// Resolves `rev` to a commit ID, returning `Ok(None)` when `rev` does not exist.
    ///
    /// # Errors
    ///
    /// Returns an error if git exits with an unexpected status or emits a malformed SHA.
    fn resolve_optional(&self, rev: &str) -> Result<Option<CommitId>>;

    /// Computes `git patch-id --stable` for up to `limit` commits reachable from `rev`
    /// in a single batched `git log -p | git patch-id` pipeline.
    ///
    /// # Errors
    ///
    /// Returns an error if either git process fails or emits malformed output.
    fn reachable_patch_ids(&self, rev: &str, limit: usize) -> Result<BTreeMap<CommitId, String>>;

    /// Returns the prior path when `new_path` was renamed between `base` and `head`.
    ///
    /// # Errors
    ///
    /// Returns an error if git diff fails or emits malformed output.
    fn renamed_from(
        &self,
        base: &CommitId,
        head: &CommitId,
        new_path: &RepoPath,
    ) -> Result<Option<RepoPath>> {
        Ok(self
            .list_renames(base, head)?
            .into_iter()
            .find_map(|(old_p, new_p)| {
                if &new_p == new_path {
                    Some(old_p)
                } else {
                    None
                }
            }))
    }

    /// Lists `(old_path, new_path)` rename pairs between `base` and `head`.
    ///
    /// # Errors
    ///
    /// Returns an error if git diff fails or emits malformed output.
    fn list_renames(&self, base: &CommitId, head: &CommitId) -> Result<Vec<(RepoPath, RepoPath)>> {
        let diff_text = self.diff_unified_zero(base, head)?;
        let parsed = crate::diff::parse_unified_diff(&diff_text)?;
        Ok(parsed
            .into_iter()
            .filter_map(|f| match (f.status, f.old_path, f.new_path) {
                (crate::diff::FileStatus::Renamed { .. }, Some(old_p), Some(new_p)) => {
                    Some((old_p, new_p))
                }
                _ => None,
            })
            .collect())
    }

    /// Lists non-binary repository files containing the fixed literal `needle` at `commit`.
    ///
    /// # Errors
    ///
    /// Returns an error if `git grep` fails with an unexpected status or emits invalid paths.
    fn grep_files_fixed(&self, commit: &CommitId, needle: &str) -> Result<Vec<RepoPath>> {
        let _ = (commit, needle);
        Ok(Vec::new())
    }
}

/// Hardened `git` CLI wrapper overriding user config for deterministic parsing.
#[derive(Clone, Debug)]
pub struct CliGit {
    repo_root: PathBuf,
}

impl CliGit {
    /// Creates a `CliGit` handle rooted at `repo_root`.
    #[must_use]
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
        }
    }

    /// Resolves the canonical repository root (or `.git` dir for bare repositories).
    ///
    /// # Errors
    ///
    /// Returns an error if `path` is not inside a git repository or `git` is unavailable.
    pub fn discover(path: &Path) -> Result<Self> {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(map_spawn_error)?;
        if output.status.success() {
            let top = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !top.is_empty() {
                return Ok(Self::new(PathBuf::from(top)));
            }
        }

        let bare = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--is-bare-repository"])
            .output()
            .map_err(map_spawn_error)?;
        if bare.status.success() && String::from_utf8_lossy(&bare.stdout).trim() == "true" {
            let git_dir_out = Command::new("git")
                .arg("-C")
                .arg(path)
                .args(["rev-parse", "--git-dir"])
                .output()
                .map_err(map_spawn_error)?;
            if git_dir_out.status.success() {
                let raw_dir = String::from_utf8_lossy(&git_dir_out.stdout)
                    .trim()
                    .to_owned();
                let dir_path = PathBuf::from(&raw_dir);
                let resolved = if dir_path.is_relative() {
                    path.join(dir_path)
                } else {
                    dir_path
                };
                return Ok(Self::new(resolved));
            }
        }

        Err(CauseError::GitCommandFailed {
            args: vec!["rev-parse".to_owned(), "--show-toplevel".to_owned()],
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }

    /// Returns the repository root path.
    #[must_use]
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.repo_root).args([
            "-c",
            "core.quotePath=false",
            "-c",
            "color.ui=never",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.renameLimit=64",
            "--no-pager",
        ]);
        cmd.env("LC_ALL", "C");
        cmd
    }

    fn run_bytes(&self, args: &[String]) -> Result<Vec<u8>> {
        let output = self
            .base_command()
            .args(args)
            .output()
            .map_err(map_spawn_error)?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: args.to_vec(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(output.stdout)
    }

    fn run_utf8(&self, args: &[String]) -> Result<String> {
        let bytes = self.run_bytes(args)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl GitRepo for CliGit {
    fn resolve_commit(&self, rev: &str) -> Result<CommitId> {
        let target = format!("{rev}^{{commit}}");
        let out = self.run_utf8(&[
            "rev-parse".to_owned(),
            "--verify".to_owned(),
            "--end-of-options".to_owned(),
            target,
        ])?;
        CommitId::parse(&out)
    }

    fn commit_meta(&self, commit: &CommitId) -> Result<CommitMeta> {
        let out = self.run_utf8(&[
            "log".to_owned(),
            "-1".to_owned(),
            "--format=%H%x00%P%x00%an%x00%at%x00%s%x00%b".to_owned(),
            commit.as_str().to_owned(),
        ])?;
        parse_commit_record(out.trim_end_matches('\n'))
    }

    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool> {
        let output = self
            .base_command()
            .args([
                "merge-base",
                "--is-ancestor",
                ancestor.as_str(),
                descendant.as_str(),
            ])
            .output()
            .map_err(map_spawn_error)?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            code => Err(CauseError::GitCommandFailed {
                args: vec![
                    "merge-base".to_owned(),
                    "--is-ancestor".to_owned(),
                    ancestor.as_str().to_owned(),
                    descendant.as_str().to_owned(),
                ],
                status: code,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            }),
        }
    }

    fn merge_base(&self, first: &CommitId, second: &CommitId) -> Result<CommitId> {
        let out = self.run_utf8(&[
            "merge-base".to_owned(),
            first.as_str().to_owned(),
            second.as_str().to_owned(),
        ])?;
        CommitId::parse(&out)
    }

    fn diff_unified_zero(&self, base: &CommitId, head: &CommitId) -> Result<String> {
        self.run_utf8(&[
            "diff".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--diff-algorithm=histogram".to_owned(),
            "-M".to_owned(),
            "-C".to_owned(),
            "--unified=0".to_owned(),
            base.as_str().to_owned(),
            head.as_str().to_owned(),
        ])
    }

    fn diff_name_only(&self, base: &CommitId, head: &CommitId) -> Result<Vec<RepoPath>> {
        let out = self.run_utf8(&[
            "diff".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "-M".to_owned(),
            "-C".to_owned(),
            "--name-only".to_owned(),
            base.as_str().to_owned(),
            head.as_str().to_owned(),
        ])?;
        let mut paths = Vec::new();
        for line in out.lines() {
            if !line.is_empty() {
                paths.push(RepoPath::parse(line)?);
            }
        }
        Ok(paths)
    }

    fn diff_numstat(&self, base: &CommitId, head: &CommitId) -> Result<DiffBreadth> {
        let out = self.run_utf8(&[
            "diff".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "-M".to_owned(),
            "--numstat".to_owned(),
            base.as_str().to_owned(),
            head.as_str().to_owned(),
        ])?;
        parse_numstat(&out)
    }

    fn commit_numstat(&self, commit: &CommitId) -> Result<DiffBreadth> {
        let meta = self.commit_meta(commit)?;
        // `diff-tree --first-parent <merge>` emits nothing for a merge commit, and
        // `-m --first-parent` emits one diff per parent. Diff explicitly against
        // the first parent instead so merge commits report their first-parent delta.
        if let Some(first_parent) = meta.parents.first() {
            return self.diff_numstat(first_parent, commit);
        }
        let out = self.run_utf8(&[
            "diff-tree".to_owned(),
            "--numstat".to_owned(),
            "--root".to_owned(),
            "-r".to_owned(),
            "--no-commit-id".to_owned(),
            "-M".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            commit.as_str().to_owned(),
        ])?;
        parse_numstat(&out)
    }

    fn read_blob(&self, commit: &CommitId, path: &RepoPath) -> Result<Option<Vec<u8>>> {
        let spec = format!("{}:{}", commit.as_str(), path.as_str());
        let output = self
            .base_command()
            .args(["cat-file", "blob", &spec])
            .output()
            .map_err(map_spawn_error)?;
        if output.status.success() {
            return Ok(Some(output.stdout));
        }
        if output.status.code() == Some(128) {
            return Ok(None);
        }
        Err(CauseError::GitCommandFailed {
            args: vec!["cat-file".to_owned(), "blob".to_owned(), spec],
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }

    fn blame_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        ignore_whitespace: bool,
        detect_moves: bool,
    ) -> Result<Vec<BlameLine>> {
        let mut args = vec!["blame".to_owned(), "--line-porcelain".to_owned()];
        if ignore_whitespace {
            args.push("-w".to_owned());
        }
        if detect_moves {
            args.push("-M".to_owned());
            args.push("-C".to_owned());
        }
        args.push("-L".to_owned());
        args.push(format!("{},{}", range.start(), range.end()));
        args.push(commit.as_str().to_owned());
        args.push("--".to_owned());
        args.push(path.as_str().to_owned());
        let out = self.run_utf8(&args)?;
        parse_blame_porcelain(&out)
    }

    fn log_line_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        limit: usize,
    ) -> Result<Vec<LineHistoryEntry>> {
        let range_spec = format!("{},{}:{}", range.start(), range.end(), path.as_str());
        // Intentionally NO `--follow` here: git rejects combining `--follow` with `-L`.
        let out = self.run_utf8(&[
            "log".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "--diff-algorithm=histogram".to_owned(),
            "--unified=0".to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            "--format=%x1e%H%x00%P%x00%at%x00%s%x1f".to_owned(),
            "-L".to_owned(),
            range_spec,
            commit.as_str().to_owned(),
        ])?;
        parse_line_history(&out)
    }

    fn log_pickaxe(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        token: &str,
        limit: usize,
    ) -> Result<Vec<CommitId>> {
        let out = self.run_utf8(&[
            "log".to_owned(),
            "--no-merges".to_owned(),
            "--follow".to_owned(),
            "-S".to_owned(),
            token.to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            "--format=%H".to_owned(),
            commit.as_str().to_owned(),
            "--".to_owned(),
            path.as_str().to_owned(),
        ])?;
        let mut commits = Vec::new();
        for line in out.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                commits.push(CommitId::parse(trimmed)?);
            }
        }
        Ok(commits)
    }

    fn list_commits_with_grep(&self, pattern: &str, limit: usize) -> Result<Vec<CommitMeta>> {
        let out = self.run_utf8(&[
            "log".to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            format!("--grep={pattern}"),
            "-E".to_owned(),
            "--regexp-ignore-case".to_owned(),
            "--format=%x1e%H%x00%P%x00%an%x00%at%x00%s%x00%b".to_owned(),
        ])?;
        let mut metas = Vec::new();
        for record in out.split('\x1e') {
            let cleaned = record.trim_end_matches('\n');
            if cleaned.trim().is_empty() {
                continue;
            }
            metas.push(parse_commit_record(cleaned)?);
        }
        Ok(metas)
    }

    fn rev_list_parents(
        &self,
        good: &CommitId,
        bad: &CommitId,
    ) -> Result<Vec<(CommitId, Vec<CommitId>)>> {
        let range = format!("{}..{}", good.as_str(), bad.as_str());
        let out = self.run_utf8(&["rev-list".to_owned(), "--parents".to_owned(), range])?;
        parse_rev_list_parents(&out)
    }

    fn first_parent_chain(&self, start: &CommitId, limit: usize) -> Result<Vec<CommitId>> {
        let out = self.run_utf8(&[
            "rev-list".to_owned(),
            "--first-parent".to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            start.as_str().to_owned(),
        ])?;
        let mut commits = Vec::new();
        for line in out.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                commits.push(CommitId::parse(trimmed)?);
            }
        }
        Ok(commits)
    }

    fn read_note(&self, notes_ref: &str, commit: &CommitId) -> Result<Option<String>> {
        let output = self
            .base_command()
            .args([
                "notes",
                &format!("--ref={notes_ref}"),
                "show",
                commit.as_str(),
            ])
            .output()
            .map_err(map_spawn_error)?;
        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.to_ascii_lowercase().contains("no note found") {
            return Ok(None);
        }
        Err(CauseError::GitCommandFailed {
            args: vec![
                "notes".to_owned(),
                format!("--ref={notes_ref}"),
                "show".to_owned(),
                commit.as_str().to_owned(),
            ],
            status: output.status.code(),
            stderr: stderr.trim().to_owned(),
        })
    }

    fn write_note(&self, notes_ref: &str, commit: &CommitId, content: &str) -> Result<()> {
        let mut child = self
            .base_command()
            .args([
                "notes",
                &format!("--ref={notes_ref}"),
                "add",
                "-f",
                "-F",
                "-",
                commit.as_str(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(map_spawn_error)?;
        if let Some(mut stdin) = child.stdin.take() {
            // Ignore broken-pipe errors here; the exit status below reports the real failure.
            let _ = stdin.write_all(content.as_bytes());
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec![
                    "notes".to_owned(),
                    format!("--ref={notes_ref}"),
                    "add".to_owned(),
                    "-f".to_owned(),
                    "-F".to_owned(),
                    "-".to_owned(),
                    commit.as_str().to_owned(),
                ],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(())
    }

    fn list_notes(&self, notes_ref: &str) -> Result<Vec<(CommitId, CommitId)>> {
        let output = self
            .base_command()
            .args(["notes", &format!("--ref={notes_ref}"), "list"])
            .output()
            .map_err(map_spawn_error)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
            if stderr.contains("no such ref") || stderr.contains("not a valid ref") {
                return Ok(Vec::new());
            }
            return Err(CauseError::GitCommandFailed {
                args: vec![
                    "notes".to_owned(),
                    format!("--ref={notes_ref}"),
                    "list".to_owned(),
                ],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        parse_notes_list(&String::from_utf8_lossy(&output.stdout))
    }

    fn commit_patch_id(&self, commit: &CommitId) -> Result<Option<String>> {
        let meta = self.commit_meta(commit)?;
        let patch_bytes = if meta.parents.len() > 1 {
            if let Some(first_parent) = meta.parents.first() {
                self.run_bytes(&[
                    "diff".to_owned(),
                    "--no-ext-diff".to_owned(),
                    "--no-textconv".to_owned(),
                    "-M".to_owned(),
                    "-C".to_owned(),
                    first_parent.as_str().to_owned(),
                    commit.as_str().to_owned(),
                ])?
            } else {
                Vec::new()
            }
        } else {
            self.run_bytes(&[
                "diff-tree".to_owned(),
                "-p".to_owned(),
                "--root".to_owned(),
                "--no-commit-id".to_owned(),
                "--no-ext-diff".to_owned(),
                "--no-textconv".to_owned(),
                "-M".to_owned(),
                "-C".to_owned(),
                commit.as_str().to_owned(),
            ])?
        };
        if patch_bytes.is_empty() {
            return Ok(None);
        }
        let mut child = self
            .base_command()
            .args(["patch-id", "--stable"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(map_spawn_error)?;
        if let Some(mut stdin) = child.stdin.take() {
            // Ignore broken-pipe errors here; the exit status below reports the real failure.
            let _ = stdin.write_all(&patch_bytes);
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["patch-id".to_owned(), "--stable".to_owned()],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(parse_patch_id(&String::from_utf8_lossy(&output.stdout)))
    }

    fn list_file_commits(&self, rev: &str, path: &RepoPath, limit: usize) -> Result<Vec<CommitId>> {
        let out = self.run_utf8(&[
            "log".to_owned(),
            "--follow".to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            "--format=%H".to_owned(),
            rev.to_owned(),
            "--".to_owned(),
            path.as_str().to_owned(),
        ])?;
        let mut commits = Vec::new();
        for line in out.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                commits.push(CommitId::parse(trimmed)?);
            }
        }
        Ok(commits)
    }

    fn list_reachable_commits(&self, rev: &str, limit: usize) -> Result<Vec<CommitMeta>> {
        let out = self.run_utf8(&[
            "log".to_owned(),
            "-n".to_owned(),
            limit.to_string(),
            "--format=%x1e%H%x00%P%x00%an%x00%at%x00%s%x00%b".to_owned(),
            rev.to_owned(),
        ])?;
        let mut metas = Vec::new();
        for record in out.split('\x1e') {
            let cleaned = record.trim_end_matches('\n');
            if cleaned.trim().is_empty() {
                continue;
            }
            metas.push(parse_commit_record(cleaned)?);
        }
        Ok(metas)
    }

    fn resolve_optional(&self, rev: &str) -> Result<Option<CommitId>> {
        let target = format!("{rev}^{{commit}}");
        let args = [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &target,
        ];
        let output = self
            .base_command()
            .args(args)
            .output()
            .map_err(map_spawn_error)?;
        match output.status.code() {
            Some(0) => Ok(Some(CommitId::parse(&String::from_utf8_lossy(
                &output.stdout,
            ))?)),
            Some(1) => Ok(None),
            code => Err(CauseError::GitCommandFailed {
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                status: code,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            }),
        }
    }

    fn reachable_patch_ids(&self, rev: &str, limit: usize) -> Result<BTreeMap<CommitId, String>> {
        let limit_str = limit.to_string();
        let log_args = [
            "log",
            "-n",
            &limit_str,
            "--format=tformat:commit %H",
            "-p",
            "--root",
            "--diff-merges=first-parent",
            "-M",
            "-C",
            "--no-ext-diff",
            "--no-textconv",
            rev,
        ];
        let log_failed = |status: Option<i32>, stderr: &str| CauseError::GitCommandFailed {
            args: log_args.iter().map(|s| (*s).to_owned()).collect(),
            status,
            stderr: stderr.trim().to_owned(),
        };
        let mut log_stderr_file = tempfile::tempfile()?;
        let log_stderr = log_stderr_file.try_clone()?;
        let mut log = self
            .base_command()
            .args(log_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log_stderr))
            .spawn()
            .map_err(map_spawn_error)?;
        let Some(log_stdout) = log.stdout.take() else {
            let _ = log.kill();
            let _ = log.wait();
            return Err(CauseError::Io(std::io::Error::other(
                "git log stdout pipe was unavailable",
            )));
        };
        let patch = self
            .base_command()
            .args(["patch-id", "--stable"])
            .stdin(Stdio::from(log_stdout))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let patch = match patch {
            Ok(child) => child,
            Err(err) => {
                let _ = log.kill();
                let _ = log.wait();
                return Err(map_spawn_error(err));
            }
        };
        let patch_res = patch.wait_with_output();
        let log_status = log.wait()?;
        let patch_out = patch_res?;
        if !log_status.success() {
            log_stderr_file.seek(SeekFrom::Start(0))?;
            let mut log_stderr_text = String::new();
            let _ = log_stderr_file.read_to_string(&mut log_stderr_text);
            return Err(log_failed(log_status.code(), &log_stderr_text));
        }
        if !patch_out.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["patch-id".to_owned(), "--stable".to_owned()],
                status: patch_out.status.code(),
                stderr: String::from_utf8_lossy(&patch_out.stderr).trim().to_owned(),
            });
        }
        parse_patch_id_map(&String::from_utf8_lossy(&patch_out.stdout))
    }

    fn list_renames(&self, base: &CommitId, head: &CommitId) -> Result<Vec<(RepoPath, RepoPath)>> {
        let out = self.run_utf8(&[
            "diff".to_owned(),
            "--no-ext-diff".to_owned(),
            "--no-textconv".to_owned(),
            "-M".to_owned(),
            "--name-status".to_owned(),
            "--diff-filter=R".to_owned(),
            base.as_str().to_owned(),
            head.as_str().to_owned(),
        ])?;
        parse_rename_status(&out)
    }

    fn grep_files_fixed(&self, commit: &CommitId, needle: &str) -> Result<Vec<RepoPath>> {
        let output = self
            .base_command()
            .args([
                "grep",
                "-I",
                "-l",
                "-F",
                "-e",
                needle,
                commit.as_str(),
                "--",
            ])
            .output()
            .map_err(map_spawn_error)?;
        match output.status.code() {
            Some(0) => parse_grep_file_list(&String::from_utf8_lossy(&output.stdout), commit),
            Some(1) => Ok(Vec::new()),
            code => Err(CauseError::GitCommandFailed {
                args: vec![
                    "grep".to_owned(),
                    "-I".to_owned(),
                    "-l".to_owned(),
                    "-F".to_owned(),
                    "-e".to_owned(),
                    needle.to_owned(),
                    commit.as_str().to_owned(),
                ],
                status: code,
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            }),
        }
    }
}

type BlobCache = RefCell<BTreeMap<(CommitId, RepoPath), Option<Vec<u8>>>>;
type RenameCache = RefCell<BTreeMap<(CommitId, CommitId), Vec<(RepoPath, RepoPath)>>>;
type GrepCache = RefCell<BTreeMap<(CommitId, String), Vec<RepoPath>>>;

/// Single-threaded deterministic memoizing wrapper around any [`GitRepo`].
pub struct CachingGit<G> {
    inner: G,
    meta_cache: RefCell<BTreeMap<CommitId, CommitMeta>>,
    blob_cache: BlobCache,
    numstat_cache: RefCell<BTreeMap<(CommitId, CommitId), DiffBreadth>>,
    commit_numstat_cache: RefCell<BTreeMap<CommitId, DiffBreadth>>,
    patch_id_cache: RefCell<BTreeMap<CommitId, Option<String>>>,
    renames_cache: RenameCache,
    grep_cache: GrepCache,
}

impl<G> CachingGit<G> {
    /// Wraps `inner` with in-memory caches for commit metadata, blobs, and numstats.
    #[must_use]
    pub const fn new(inner: G) -> Self {
        Self {
            inner,
            meta_cache: RefCell::new(BTreeMap::new()),
            blob_cache: RefCell::new(BTreeMap::new()),
            numstat_cache: RefCell::new(BTreeMap::new()),
            commit_numstat_cache: RefCell::new(BTreeMap::new()),
            patch_id_cache: RefCell::new(BTreeMap::new()),
            renames_cache: RefCell::new(BTreeMap::new()),
            grep_cache: RefCell::new(BTreeMap::new()),
        }
    }

    /// Returns a reference to the wrapped repository implementation.
    #[must_use]
    pub const fn inner(&self) -> &G {
        &self.inner
    }
}

impl<G: GitRepo> GitRepo for CachingGit<G> {
    fn resolve_commit(&self, rev: &str) -> Result<CommitId> {
        self.inner.resolve_commit(rev)
    }

    fn commit_meta(&self, commit: &CommitId) -> Result<CommitMeta> {
        if let Some(cached) = self.meta_cache.borrow().get(commit) {
            return Ok(cached.clone());
        }
        let meta = self.inner.commit_meta(commit)?;
        self.meta_cache
            .borrow_mut()
            .insert(commit.clone(), meta.clone());
        Ok(meta)
    }

    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool> {
        self.inner.is_ancestor(ancestor, descendant)
    }

    fn merge_base(&self, first: &CommitId, second: &CommitId) -> Result<CommitId> {
        self.inner.merge_base(first, second)
    }

    fn diff_unified_zero(&self, base: &CommitId, head: &CommitId) -> Result<String> {
        self.inner.diff_unified_zero(base, head)
    }

    fn diff_name_only(&self, base: &CommitId, head: &CommitId) -> Result<Vec<RepoPath>> {
        self.inner.diff_name_only(base, head)
    }

    fn diff_numstat(&self, base: &CommitId, head: &CommitId) -> Result<DiffBreadth> {
        let key = (base.clone(), head.clone());
        if let Some(&cached) = self.numstat_cache.borrow().get(&key) {
            return Ok(cached);
        }
        let breadth = self.inner.diff_numstat(base, head)?;
        self.numstat_cache.borrow_mut().insert(key, breadth);
        Ok(breadth)
    }

    fn commit_numstat(&self, commit: &CommitId) -> Result<DiffBreadth> {
        if let Some(&cached) = self.commit_numstat_cache.borrow().get(commit) {
            return Ok(cached);
        }
        let breadth = self.inner.commit_numstat(commit)?;
        self.commit_numstat_cache
            .borrow_mut()
            .insert(commit.clone(), breadth);
        Ok(breadth)
    }

    fn read_blob(&self, commit: &CommitId, path: &RepoPath) -> Result<Option<Vec<u8>>> {
        let key = (commit.clone(), path.clone());
        if let Some(cached) = self.blob_cache.borrow().get(&key) {
            return Ok(cached.clone());
        }
        let blob = self.inner.read_blob(commit, path)?;
        self.blob_cache.borrow_mut().insert(key, blob.clone());
        Ok(blob)
    }

    fn blame_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        ignore_whitespace: bool,
        detect_moves: bool,
    ) -> Result<Vec<BlameLine>> {
        self.inner
            .blame_range(commit, path, range, ignore_whitespace, detect_moves)
    }

    fn log_line_range(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        range: LineRange,
        limit: usize,
    ) -> Result<Vec<LineHistoryEntry>> {
        self.inner.log_line_range(commit, path, range, limit)
    }

    fn log_pickaxe(
        &self,
        commit: &CommitId,
        path: &RepoPath,
        token: &str,
        limit: usize,
    ) -> Result<Vec<CommitId>> {
        self.inner.log_pickaxe(commit, path, token, limit)
    }

    fn list_commits_with_grep(&self, pattern: &str, limit: usize) -> Result<Vec<CommitMeta>> {
        self.inner.list_commits_with_grep(pattern, limit)
    }

    fn rev_list_parents(
        &self,
        good: &CommitId,
        bad: &CommitId,
    ) -> Result<Vec<(CommitId, Vec<CommitId>)>> {
        self.inner.rev_list_parents(good, bad)
    }

    fn first_parent_chain(&self, start: &CommitId, limit: usize) -> Result<Vec<CommitId>> {
        self.inner.first_parent_chain(start, limit)
    }

    fn read_note(&self, notes_ref: &str, commit: &CommitId) -> Result<Option<String>> {
        self.inner.read_note(notes_ref, commit)
    }

    fn write_note(&self, notes_ref: &str, commit: &CommitId, content: &str) -> Result<()> {
        self.inner.write_note(notes_ref, commit, content)
    }

    fn list_notes(&self, notes_ref: &str) -> Result<Vec<(CommitId, CommitId)>> {
        self.inner.list_notes(notes_ref)
    }

    fn commit_patch_id(&self, commit: &CommitId) -> Result<Option<String>> {
        if let Some(cached) = self.patch_id_cache.borrow().get(commit) {
            return Ok(cached.clone());
        }
        let patch_id = self.inner.commit_patch_id(commit)?;
        self.patch_id_cache
            .borrow_mut()
            .insert(commit.clone(), patch_id.clone());
        Ok(patch_id)
    }

    fn list_file_commits(&self, rev: &str, path: &RepoPath, limit: usize) -> Result<Vec<CommitId>> {
        self.inner.list_file_commits(rev, path, limit)
    }

    fn list_reachable_commits(&self, rev: &str, limit: usize) -> Result<Vec<CommitMeta>> {
        self.inner.list_reachable_commits(rev, limit)
    }

    fn resolve_optional(&self, rev: &str) -> Result<Option<CommitId>> {
        self.inner.resolve_optional(rev)
    }

    fn reachable_patch_ids(&self, rev: &str, limit: usize) -> Result<BTreeMap<CommitId, String>> {
        self.inner.reachable_patch_ids(rev, limit)
    }

    fn list_renames(&self, base: &CommitId, head: &CommitId) -> Result<Vec<(RepoPath, RepoPath)>> {
        let key = (base.clone(), head.clone());
        if let Some(cached) = self.renames_cache.borrow().get(&key) {
            return Ok(cached.clone());
        }
        let renames = self.inner.list_renames(base, head)?;
        self.renames_cache.borrow_mut().insert(key, renames.clone());
        Ok(renames)
    }

    fn grep_files_fixed(&self, commit: &CommitId, needle: &str) -> Result<Vec<RepoPath>> {
        let key = (commit.clone(), needle.to_owned());
        if let Some(cached) = self.grep_cache.borrow().get(&key) {
            return Ok(cached.clone());
        }
        let files = self.inner.grep_files_fixed(commit, needle)?;
        self.grep_cache.borrow_mut().insert(key, files.clone());
        Ok(files)
    }
}

/// Parses `git grep -l <commit>` output lines (`<commit>:<path>`) into validated paths.
///
/// # Errors
///
/// Returns [`CauseError::InvalidRepoPath`] if a matched path is invalid.
pub fn parse_grep_file_list(input: &str, commit: &CommitId) -> Result<Vec<RepoPath>> {
    let prefix = format!("{}:", commit.as_str());
    let mut paths = Vec::new();
    for line in input.lines() {
        let trimmed = line.strip_suffix('\r').unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let rel = trimmed.strip_prefix(&prefix).unwrap_or(trimmed);
        paths.push(RepoPath::parse(rel)?);
    }
    Ok(paths)
}

/// Parses `git diff --name-status --diff-filter=R` lines into `(old_path, new_path)` pairs.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] or [`CauseError::InvalidRepoPath`] on malformed lines.
pub fn parse_rename_status(input: &str) -> Result<Vec<(RepoPath, RepoPath)>> {
    let mut renames = Vec::new();
    for line in input.lines() {
        let trimmed = line.strip_suffix('\r').unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let mut cols = trimmed.splitn(3, '\t');
        let Some(status) = cols.next() else {
            continue;
        };
        if !status.starts_with('R') {
            continue;
        }
        let old_raw = cols.next().ok_or_else(|| CauseError::ParseError {
            context: "rename status",
            detail: format!("missing old path in line: {trimmed}"),
        })?;
        let new_raw = cols.next().ok_or_else(|| CauseError::ParseError {
            context: "rename status",
            detail: format!("missing new path in line: {trimmed}"),
        })?;
        renames.push((RepoPath::parse(old_raw)?, RepoPath::parse(new_raw)?));
    }
    Ok(renames)
}

/// Parses `git notes list` lines into `(note_blob_id, target_commit_id)` pairs.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] or [`CauseError::InvalidCommitId`] on malformed lines.
pub fn parse_notes_list(input: &str) -> Result<Vec<(CommitId, CommitId)>> {
    let mut entries = Vec::new();
    for line in input.lines() {
        let mut parts = line.split_whitespace();
        let Some(blob_raw) = parts.next() else {
            continue;
        };
        let target_raw = parts.next().ok_or_else(|| CauseError::ParseError {
            context: "notes list",
            detail: format!("missing target commit in line: {line}"),
        })?;
        entries.push((CommitId::parse(blob_raw)?, CommitId::parse(target_raw)?));
    }
    Ok(entries)
}

/// Parses the first stable patch ID from `git patch-id --stable` output.
#[must_use]
pub fn parse_patch_id(input: &str) -> Option<String> {
    let first = input.split_whitespace().next()?;
    let trimmed = first.trim();
    if (trimmed.len() == 40 || trimmed.len() == 64)
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parses multi-commit `git patch-id --stable` output into `commit -> patch id`.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] or [`CauseError::InvalidCommitId`] on malformed lines.
pub fn parse_patch_id_map(input: &str) -> Result<BTreeMap<CommitId, String>> {
    let mut map = BTreeMap::new();
    for line in input.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(pid_raw), Some(commit_raw)) = (parts.next(), parts.next()) else {
            return Err(CauseError::ParseError {
                context: "patch-id",
                detail: format!("expected '<patch-id> <commit>' line, got '{line}'"),
            });
        };
        let patch_id = parse_patch_id(pid_raw).ok_or_else(|| CauseError::ParseError {
            context: "patch-id",
            detail: format!("invalid patch id '{pid_raw}'"),
        })?;
        map.insert(CommitId::parse(commit_raw)?, patch_id);
    }
    Ok(map)
}

/// Parses `git rev-list --parents <good>..<bad>` output into `(commit, parents)` pairs.
///
/// # Errors
///
/// Returns [`CauseError::InvalidCommitId`] if any line contains a malformed SHA.
pub fn parse_rev_list_parents(input: &str) -> Result<Vec<(CommitId, Vec<CommitId>)>> {
    let mut edges = Vec::new();
    for line in input.lines() {
        let mut parts = line.split_whitespace();
        let Some(commit_raw) = parts.next() else {
            continue;
        };
        let commit = CommitId::parse(commit_raw)?;
        let mut parents = Vec::new();
        for p in parts {
            parents.push(CommitId::parse(p)?);
        }
        edges.push((commit, parents));
    }
    Ok(edges)
}

/// Parses `git blame --porcelain` output, caching commit headers omitted on repeated SHAs.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] on malformed header lines or missing filename metadata.
pub fn parse_blame_porcelain(input: &str) -> Result<Vec<BlameLine>> {
    struct PendingBlame {
        commit: CommitId,
        orig_line: LineNumber,
        final_line: LineNumber,
        filename: Option<RepoPath>,
        is_boundary: bool,
    }

    let mut cache: BTreeMap<CommitId, (Option<RepoPath>, bool)> = BTreeMap::new();
    let mut lines = Vec::new();
    let mut pending: Option<PendingBlame> = None;

    for raw_line in input.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(current) = pending.as_mut() {
            if line.starts_with('\t') {
                let entry = cache
                    .entry(current.commit.clone())
                    .or_insert_with(|| (None, false));
                if let Some(ref path) = current.filename {
                    entry.0 = Some(path.clone());
                }
                if current.is_boundary {
                    entry.1 = true;
                }
                let orig_path = current
                    .filename
                    .clone()
                    .or_else(|| entry.0.clone())
                    .ok_or_else(|| CauseError::ParseError {
                        context: "blame porcelain",
                        detail: format!("missing filename for commit {}", current.commit.short()),
                    })?;
                let is_boundary = current.is_boundary || entry.1;
                lines.push(BlameLine {
                    final_line: current.final_line,
                    orig_line: current.orig_line,
                    commit: current.commit.clone(),
                    orig_path,
                    is_boundary,
                });
                pending = None;
            } else if let Some(rest) = line.strip_prefix("filename ") {
                current.filename = Some(RepoPath::parse(rest)?);
            } else if line == "boundary" {
                current.is_boundary = true;
            }
            continue;
        }

        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let sha_raw = parts.next().ok_or_else(|| CauseError::ParseError {
            context: "blame porcelain",
            detail: format!("missing commit SHA in line: {line}"),
        })?;
        let orig_raw = parts.next().ok_or_else(|| CauseError::ParseError {
            context: "blame porcelain",
            detail: format!("missing orig line number in line: {line}"),
        })?;
        let final_raw = parts.next().ok_or_else(|| CauseError::ParseError {
            context: "blame porcelain",
            detail: format!("missing final line number in line: {line}"),
        })?;
        let commit = CommitId::parse(sha_raw)?;
        let orig_num = orig_raw
            .parse::<u32>()
            .map_err(|e| CauseError::ParseError {
                context: "blame porcelain",
                detail: format!("invalid orig line '{orig_raw}': {e}"),
            })?;
        let final_num = final_raw
            .parse::<u32>()
            .map_err(|e| CauseError::ParseError {
                context: "blame porcelain",
                detail: format!("invalid final line '{final_raw}': {e}"),
            })?;
        pending = Some(PendingBlame {
            commit,
            orig_line: LineNumber::new(orig_num)?,
            final_line: LineNumber::new(final_num)?,
            filename: None,
            is_boundary: false,
        });
    }

    Ok(lines)
}

/// Parses `git log -L` output formatted with `%x1e%H%x00%P%x00%at%x00%s%x1f`.
///
/// # Errors
///
/// Returns [`CauseError::ParseError`] if a commit header record is malformed.
pub fn parse_line_history(input: &str) -> Result<Vec<LineHistoryEntry>> {
    let mut entries = Vec::new();
    for record in input.split('\x1e') {
        if record.trim().is_empty() {
            continue;
        }
        let (header, diff_text) =
            record
                .split_once('\x1f')
                .ok_or_else(|| CauseError::ParseError {
                    context: "line history",
                    detail: "missing header/diff delimiter (0x1f)".to_owned(),
                })?;
        let mut fields = header.split('\0');
        let sha_raw = fields.next().ok_or_else(|| CauseError::ParseError {
            context: "line history",
            detail: "missing commit hash".to_owned(),
        })?;
        let parents_raw = fields.next().unwrap_or("");
        let ts_raw = fields.next().unwrap_or("0");
        let subject = fields
            .next()
            .unwrap_or("")
            .trim_end_matches('\n')
            .to_owned();

        let commit = CommitId::parse(sha_raw)?;
        let parents = parse_parent_list(parents_raw)?;
        let timestamp = ts_raw
            .trim()
            .parse::<i64>()
            .map_err(|e| CauseError::ParseError {
                context: "line history",
                detail: format!("invalid timestamp '{ts_raw}': {e}"),
            })?;
        entries.push(LineHistoryEntry {
            commit,
            parents,
            timestamp,
            subject,
            diff_text: diff_text.trim_start_matches('\n').to_owned(),
        });
    }
    Ok(entries)
}

fn parse_commit_record(record: &str) -> Result<CommitMeta> {
    let mut fields = record.splitn(6, '\0');
    let sha_raw = fields.next().ok_or_else(|| CauseError::ParseError {
        context: "commit metadata",
        detail: "missing commit hash".to_owned(),
    })?;
    let parents_raw = fields.next().ok_or_else(|| CauseError::ParseError {
        context: "commit metadata",
        detail: "missing parent list".to_owned(),
    })?;
    let author_name = fields.next().unwrap_or("").to_owned();
    let ts_raw = fields.next().unwrap_or("0");
    let subject = fields.next().unwrap_or("").to_owned();
    let body = fields.next().unwrap_or("").trim_end().to_owned();

    let id = CommitId::parse(sha_raw)?;
    let parents = parse_parent_list(parents_raw)?;
    let timestamp = ts_raw
        .trim()
        .parse::<i64>()
        .map_err(|e| CauseError::ParseError {
            context: "commit metadata",
            detail: format!("invalid timestamp '{ts_raw}': {e}"),
        })?;
    Ok(CommitMeta {
        id,
        parents,
        author_name,
        timestamp,
        subject,
        body,
    })
}

fn parse_parent_list(raw: &str) -> Result<Vec<CommitId>> {
    let mut parents = Vec::new();
    for token in raw.split_whitespace() {
        parents.push(CommitId::parse(token)?);
    }
    Ok(parents)
}

fn parse_numstat(input: &str) -> Result<DiffBreadth> {
    let mut breadth = DiffBreadth::default();
    for line in input.lines() {
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(3, '\t');
        let ins_s = cols.next().ok_or_else(|| CauseError::ParseError {
            context: "numstat",
            detail: format!("missing insertions column: {line}"),
        })?;
        let del_s = cols.next().ok_or_else(|| CauseError::ParseError {
            context: "numstat",
            detail: format!("missing deletions column: {line}"),
        })?;
        breadth.files_changed = breadth.files_changed.saturating_add(1);
        if ins_s != "-" {
            let ins = ins_s.parse::<usize>().map_err(|e| CauseError::ParseError {
                context: "numstat",
                detail: format!("invalid insertions count '{ins_s}': {e}"),
            })?;
            breadth.insertions = breadth.insertions.saturating_add(ins);
        }
        if del_s != "-" {
            let del = del_s.parse::<usize>().map_err(|e| CauseError::ParseError {
                context: "numstat",
                detail: format!("invalid deletions count '{del_s}': {e}"),
            })?;
            breadth.deletions = breadth.deletions.saturating_add(del);
        }
    }
    Ok(breadth)
}

fn map_spawn_error(err: std::io::Error) -> CauseError {
    if err.kind() == ErrorKind::NotFound {
        CauseError::GitNotFound
    } else {
        CauseError::Io(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blame_porcelain_with_repeated_sha_cache() -> Result<()> {
        let sha1 = "1111111111111111111111111111111111111111";
        let sha2 = "2222222222222222222222222222222222222222";
        let input = format!(
            "\
{sha1} 1 1 2
author Alice
boundary
filename src/old.rs
\tlet a = 1;
{sha2} 5 2 1
author Bob
filename src/new.rs
\tlet b = 2;
{sha1} 2 3
\tlet c = 3;
"
        );
        let parsed = parse_blame_porcelain(&input)?;
        assert_eq!(parsed.len(), 3);
        let p2 = parsed.get(2).ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing line 3".to_owned(),
        })?;
        assert_eq!(p2.commit, CommitId::parse(sha1)?);
        assert_eq!(p2.orig_path.as_str(), "src/old.rs");
        assert!(p2.is_boundary);
        Ok(())
    }

    #[test]
    fn parses_line_history_and_numstat() -> Result<()> {
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let parent = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let raw =
            format!("\x1e{sha}\0{parent}\01700000010\0fix bug\x1f\ndiff --git a/x.rs b/x.rs\n");
        let entries = parse_line_history(&raw)?;
        assert_eq!(entries.len(), 1);
        let e = entries.first().ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "missing entry".to_owned(),
        })?;
        assert_eq!(e.commit, CommitId::parse(sha)?);
        assert_eq!(e.parents, vec![CommitId::parse(parent)?]);
        assert_eq!(e.timestamp, 1_700_000_010);
        assert!(e.diff_text.starts_with("diff --git"));

        let breadth = parse_numstat("12\t3\tsrc/a.rs\n-\t-\timg.png\n")?;
        assert_eq!(
            breadth,
            DiffBreadth {
                files_changed: 2,
                insertions: 12,
                deletions: 3
            }
        );
        Ok(())
    }

    #[test]
    fn parses_rev_list_parents_edges() -> Result<()> {
        let c1 = "1111111111111111111111111111111111111111";
        let c2 = "2222222222222222222222222222222222222222";
        let c3 = "3333333333333333333333333333333333333333";
        let raw = format!("{c3} {c2} {c1}\n{c2} {c1}\n{c1}\n");
        let parsed = parse_rev_list_parents(&raw)?;
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed.first(),
            Some(&(
                CommitId::parse(c3)?,
                vec![CommitId::parse(c2)?, CommitId::parse(c1)?]
            ))
        );
        assert_eq!(parsed.get(2), Some(&(CommitId::parse(c1)?, vec![])));
        Ok(())
    }

    #[test]
    fn parses_notes_list_and_patch_id() -> Result<()> {
        let b1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let c1 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let list = parse_notes_list(&format!("{b1} {c1}\n\n"))?;
        assert_eq!(list, vec![(CommitId::parse(b1)?, CommitId::parse(c1)?)]);
        assert!(parse_notes_list("deadbeef\n").is_err());

        let pid = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse_patch_id(&format!("{pid} {c1}\n")),
            Some(pid.to_owned())
        );
        assert_eq!(parse_patch_id(""), None);
        assert_eq!(parse_patch_id("short deadbeef"), None);

        let map = parse_patch_id_map(&format!("{pid} {c1}\n{pid} {b1}\n\n"))?;
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&CommitId::parse(c1)?), Some(&pid.to_owned()));
        assert!(parse_patch_id_map("garbage\n").is_err());
        assert!(parse_patch_id_map(&format!("{pid}\n")).is_err());
        Ok(())
    }

    #[test]
    fn commit_numstat_reports_root_and_child_breadth() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let run = |args: &[&str]| -> Result<String> {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()?;
            assert!(out.status.success(), "git {args:?} failed");
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        run(&["init", "-b", "main"])?;
        run(&["config", "user.name", "Test"])?;
        run(&["config", "user.email", "test@example.com"])?;
        run(&["config", "commit.gpgsign", "false"])?;
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\nfn b() {}\n")?;
        std::fs::write(dir.path().join("b.rs"), "fn c() {}\n")?;
        run(&["add", "-A"])?;
        run(&["commit", "-q", "-m", "root"])?;
        let root = CommitId::parse(&run(&["rev-parse", "HEAD"])?)?;

        std::fs::write(dir.path().join("a.rs"), "fn a() { 1; }\nfn b() {}\n")?;
        run(&["add", "-A"])?;
        run(&["commit", "-q", "-m", "child"])?;
        let child = CommitId::parse(&run(&["rev-parse", "HEAD"])?)?;

        // Merge commit: feature branch edits only b.rs; merge brings 1 line in/out
        // relative to the first parent (child on main).
        run(&["checkout", "-q", "-b", "feature"])?;
        std::fs::write(dir.path().join("b.rs"), "fn c() { 42; }\n")?;
        run(&["add", "-A"])?;
        run(&["commit", "-q", "-m", "feature"])?;
        run(&["checkout", "-q", "main"])?;
        run(&["merge", "-q", "--no-ff", "-m", "merge feature", "feature"])?;
        let merge = CommitId::parse(&run(&["rev-parse", "HEAD"])?)?;

        let repo = CachingGit::new(CliGit::new(dir.path()));
        let root_breadth = repo.commit_numstat(&root)?;
        assert_eq!(
            root_breadth,
            DiffBreadth {
                files_changed: 2,
                insertions: 3,
                deletions: 0,
            }
        );
        let child_breadth = repo.commit_numstat(&child)?;
        assert_eq!(
            child_breadth,
            DiffBreadth {
                files_changed: 1,
                insertions: 1,
                deletions: 1,
            }
        );
        let merge_breadth = repo.commit_numstat(&merge)?;
        assert_eq!(
            merge_breadth,
            DiffBreadth {
                files_changed: 1,
                insertions: 1,
                deletions: 1,
            }
        );
        Ok(())
    }

    #[test]
    fn discover_supports_bare_repositories() -> Result<()> {
        let work = tempfile::TempDir::new()?;
        let bare = tempfile::TempDir::new()?;
        let run = |dir: &Path, args: &[&str]| -> Result<()> {
            let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
            assert!(out.status.success(), "git {args:?} failed");
            Ok(())
        };
        run(work.path(), &["init", "-b", "main"])?;
        run(work.path(), &["config", "user.name", "Test"])?;
        run(work.path(), &["config", "user.email", "test@example.com"])?;
        run(work.path(), &["config", "commit.gpgsign", "false"])?;
        std::fs::write(work.path().join("f.c"), "int f() { return 1; }\n")?;
        run(work.path(), &["add", "-A"])?;
        run(work.path(), &["commit", "-q", "-m", "init"])?;
        let bare_path = bare.path().join("repo.git");
        let work_str = work.path().to_string_lossy().into_owned();
        let bare_str = bare_path.to_string_lossy().into_owned();
        let clone_out = Command::new("git")
            .args(["clone", "--bare", &work_str, &bare_str])
            .output()?;
        assert!(clone_out.status.success());

        let git = CliGit::discover(&bare_path)?;
        let head = git.resolve_commit("HEAD")?;
        assert_eq!(git.commit_meta(&head)?.subject, "init");
        assert_eq!(git.read_blob(&head, &RepoPath::parse("missing.c")?)?, None);
        assert!(git.read_blob(&head, &RepoPath::parse("f.c")?)?.is_some());
        Ok(())
    }

    #[test]
    fn parses_rename_status_lines() -> Result<()> {
        let parsed = parse_rename_status("R100\tsrc/old.rs\tsrc/new.rs\nR087\ta b.c\tc d.c\n\n")?;
        assert_eq!(
            parsed,
            vec![
                (
                    RepoPath::parse("src/old.rs")?,
                    RepoPath::parse("src/new.rs")?
                ),
                (RepoPath::parse("a b.c")?, RepoPath::parse("c d.c")?),
            ]
        );
        assert!(parse_rename_status("R100\tsrc/only_one.rs\n").is_err());
        Ok(())
    }

    #[test]
    fn parses_grep_file_list_and_strips_commit_prefix() -> Result<()> {
        let cid = CommitId::parse("1111111111111111111111111111111111111111")?;
        let parsed = parse_grep_file_list(
            "1111111111111111111111111111111111111111:include/api.h\n\
             1111111111111111111111111111111111111111:src/caller.c\n\n",
            &cid,
        )?;
        assert_eq!(
            parsed,
            vec![
                RepoPath::parse("include/api.h")?,
                RepoPath::parse("src/caller.c")?,
            ]
        );
        Ok(())
    }
}
