//! Error types for `git-cause`.

use thiserror::Error;

/// Errors returned by `git-cause` operations.
#[derive(Debug, Error)]
pub enum CauseError {
    /// A commit identifier was not a valid 40- or 64-character lowercase hex SHA.
    #[error("invalid commit id: {0}")]
    InvalidCommitId(String),

    /// A repository-relative path failed normalization or safety checks.
    #[error("invalid repository path: {0}")]
    InvalidRepoPath(String),

    /// A line number was zero (lines are 1-indexed).
    #[error("invalid line number: {0} (must be >= 1)")]
    InvalidLineNumber(u32),

    /// A line range had `start > end`.
    #[error("invalid line range: {start}..={end} (start must be <= end)")]
    InvalidLineRange {
        /// Inclusive start line.
        start: u32,
        /// Inclusive end line.
        end: u32,
    },

    /// A score was non-finite or outside `[0.0, 1.0]`.
    #[error("invalid score: {0} (must be finite and within 0.0..=1.0)")]
    InvalidScore(f64),

    /// The `git` executable could not be found on `PATH`.
    #[error("git executable not found on PATH")]
    GitNotFound,

    /// A `git` subprocess exited unsuccessfully.
    #[error("git command failed ({status:?}): git {args_joined}: {stderr}", args_joined = args.join(" "))]
    GitCommandFailed {
        /// Arguments passed to `git` (excluding global prefix flags when concise).
        args: Vec<String>,
        /// Process exit status code, if terminated normally.
        status: Option<i32>,
        /// Trimmed standard error output.
        stderr: String,
    },

    /// Parsing structured output (diff, blame, log, manifest) failed.
    #[error("parse error in {context}: {detail}")]
    ParseError {
        /// Logical parser name.
        context: &'static str,
        /// Human-readable diagnostic.
        detail: String,
    },

    /// Loading or running a tree-sitter grammar failed.
    #[error("tree-sitter error for {language}: {detail}")]
    TreeSitterLanguageError {
        /// Grammar identifier.
        language: &'static str,
        /// Human-readable diagnostic.
        detail: String,
    },

    /// Creating, checking out, or cleaning up a throwaway git worktree failed.
    #[error("worktree error: {detail}")]
    WorktreeError {
        /// Human-readable diagnostic.
        detail: String,
    },

    /// Executing a user-supplied reproduction command failed.
    #[error("repro error for `{command}`: {detail}")]
    ReproError {
        /// Shell command executed.
        command: String,
        /// Human-readable diagnostic.
        detail: String,
    },

    /// DAG bisection encountered an invalid state or input.
    #[error("bisect error: {detail}")]
    BisectError {
        /// Human-readable diagnostic.
        detail: String,
    },

    /// Reading, parsing, or writing a causal git note failed.
    #[error("note error: {detail}")]
    NoteError {
        /// Human-readable diagnostic.
        detail: String,
    },

    /// LLM adjudication configuration or credential lookup failed.
    #[error("LLM config error: {detail}")]
    LlmConfigError {
        /// Human-readable diagnostic.
        detail: String,
    },

    /// HTTP transport call to an LLM provider failed.
    #[error("LLM transport error ({status:?}): {detail}")]
    LlmTransportError {
        /// HTTP status code, if a response was received.
        status: Option<u16>,
        /// Human-readable diagnostic (never includes API keys).
        detail: String,
    },

    /// Parsing or validating an LLM adjudication response failed.
    #[error("LLM response error: {detail}")]
    LlmResponseError {
        /// Human-readable diagnostic.
        detail: String,
    },

    /// An I/O error occurred.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// A JSON serialization or deserialization error occurred.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Library result alias using [`CauseError`].
pub type Result<T> = std::result::Result<T, CauseError>;
