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

impl CauseError {
    /// Stable `snake_case` error code for structured JSON error envelopes.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidCommitId(_) => "invalid_commit_id",
            Self::InvalidRepoPath(_) => "invalid_repo_path",
            Self::InvalidLineNumber(_) => "invalid_line_number",
            Self::InvalidLineRange { .. } => "invalid_line_range",
            Self::InvalidScore(_) => "invalid_score",
            Self::GitNotFound => "git_not_found",
            Self::GitCommandFailed { .. } => "git_command_failed",
            Self::ParseError { .. } => "parse_error",
            Self::TreeSitterLanguageError { .. } => "tree_sitter_language_error",
            Self::WorktreeError { .. } => "worktree_error",
            Self::ReproError { .. } => "repro_error",
            Self::BisectError { .. } => "bisect_error",
            Self::NoteError { .. } => "note_error",
            Self::LlmConfigError { .. } => "llm_config_error",
            Self::LlmTransportError { .. } => "llm_transport_error",
            Self::LlmResponseError { .. } => "llm_response_error",
            Self::Io(_) => "io_error",
            Self::Json(_) => "json_error",
        }
    }

    /// Actionable hint for resolving the error, when one is known.
    #[must_use]
    pub const fn hint(&self) -> Option<&'static str> {
        match self {
            Self::InvalidCommitId(_) => {
                Some("pass a 40- or 64-character hex commit SHA or a valid revision")
            }
            Self::InvalidRepoPath(_) => {
                Some("pass a repository-relative path without a leading `/` or `..` component")
            }
            Self::InvalidLineNumber(_) => Some("line numbers are 1-indexed"),
            Self::GitNotFound => Some("install git and ensure it is on PATH"),
            Self::GitCommandFailed { .. } => {
                Some("run the listed git command inside the repository to inspect the failure")
            }
            Self::LlmConfigError { .. } => {
                Some("set ANTHROPIC_API_KEY, OPENAI_API_KEY, or GEMINI_API_KEY, or pass --api-base")
            }
            Self::LlmTransportError { .. } => Some(
                "check network access and the endpoint URL; --adjudicate degrades to a warning in analyze",
            ),
            Self::LlmResponseError { .. } => {
                Some("retry the adjudication or try a different model")
            }
            Self::NoteError { .. } => {
                Some("inspect refs/notes/cause with `git notes --ref=cause list`")
            }
            _ => None,
        }
    }
}

/// Library result alias using [`CauseError`].
pub type Result<T> = std::result::Result<T, CauseError>;
