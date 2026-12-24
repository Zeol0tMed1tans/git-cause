//! Hardened `git` CLI adapter, deterministic caching wrapper, and pure parsers.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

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

    /// Resolves the canonical repository top-level directory for `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` is not inside a git work tree or `git` is unavailable.
    pub fn discover(path: &Path) -> Result<Self> {
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(map_spawn_error)?;
        if !output.status.success() {
            return Err(CauseError::GitCommandFailed {
                args: vec!["rev-parse".to_owned(), "--show-toplevel".to_owned()],
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        let top = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok(Self::new(PathBuf::from(top)))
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
            "--no-pager",
        ]);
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
            "-C".to_owned(),
            "--numstat".to_owned(),
            base.as_str().to_owned(),
            head.as_str().to_owned(),
        ])?;
        parse_numstat(&out)
    }

    fn read_blob(&self, commit: &CommitId, path: &RepoPath) -> Result<Option<Vec<u8>>> {
        let spec = format!("{}:{}", commit.as_str(), path.as_str());
        let exists = self
            .base_command()
            .args(["cat-file", "-e", &spec])
            .output()
            .map_err(map_spawn_error)?;
        if !exists.status.success() {
            return Ok(None);
        }
        let bytes = self.run_bytes(&["cat-file".to_owned(), "blob".to_owned(), spec])?;
        Ok(Some(bytes))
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
}

type BlobCache = RefCell<BTreeMap<(CommitId, RepoPath), Option<Vec<u8>>>>;

/// Single-threaded deterministic memoizing wrapper around any [`GitRepo`].
pub struct CachingGit<G> {
    inner: G,
    meta_cache: RefCell<BTreeMap<CommitId, CommitMeta>>,
    blob_cache: BlobCache,
    numstat_cache: RefCell<BTreeMap<(CommitId, CommitId), DiffBreadth>>,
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
}
