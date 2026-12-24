//! Validated domain newtypes and core data model.

use std::cmp::Ordering;
use std::fmt;
use std::num::NonZeroU32;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{CauseError, Result};

/// Version of every JSON report document emitted by `git-cause`.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Serde default for report `schema_version` fields (tolerates older payloads).
#[must_use]
pub const fn report_schema_version() -> u32 {
    REPORT_SCHEMA_VERSION
}

/// A validated full Git object ID (40-char SHA-1 or 64-char SHA-256, lowercase ASCII hex).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommitId(String);

impl CommitId {
    /// Parses and validates a lowercase hexadecimal commit ID.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::InvalidCommitId`] if `raw` is not 40 or 64 ASCII hex digits.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let len = trimmed.len();
        if (len != 40 && len != 64) || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CauseError::InvalidCommitId(trimmed.to_owned()));
        }
        Ok(Self(trimmed.to_ascii_lowercase()))
    }

    /// Returns the full lowercase hex string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns a 12-character short prefix suitable for display.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(..12).unwrap_or(&self.0)
    }
}

impl fmt::Debug for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CommitId").field(&self.short()).finish()
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for CommitId {
    type Error = CauseError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<CommitId> for String {
    fn from(value: CommitId) -> Self {
        value.0
    }
}

/// A validated repository-relative path using `/` separators.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoPath(String);

impl RepoPath {
    /// Parses and validates a git-relative path.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::InvalidRepoPath`] if the path is empty, absolute,
    /// contains NUL bytes, or escapes the repository via `..`.
    pub fn parse(raw: &str) -> Result<Self> {
        if raw.is_empty() || raw.contains('\0') {
            return Err(CauseError::InvalidRepoPath(raw.to_owned()));
        }
        let normalized = raw.replace('\\', "/");
        if normalized.starts_with('/') {
            return Err(CauseError::InvalidRepoPath(raw.to_owned()));
        }
        let mut parts = Vec::new();
        for segment in normalized.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }
            if segment == ".." {
                return Err(CauseError::InvalidRepoPath(raw.to_owned()));
            }
            parts.push(segment);
        }
        if parts.is_empty() {
            return Err(CauseError::InvalidRepoPath(raw.to_owned()));
        }
        Ok(Self(parts.join("/")))
    }

    /// Returns the normalized path string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the file extension without the leading dot, if present.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        Path::new(&self.0).extension().and_then(|ext| ext.to_str())
    }

    /// Heuristically identifies generated, bundled, vendored, or lockfile artifacts.
    ///
    /// Directory markers (`dist`, `build`, `out`, `target`, etc.) are matched strictly
    /// against parent directory segments so source files like `build.rs` or
    /// `scripts/build-v10.mjs` are never misclassified as generated.
    #[must_use]
    pub fn is_generated_path(&self) -> bool {
        let lower = self.0.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').collect();
        let Some((&file_name, parent_dirs)) = segments.split_last() else {
            return false;
        };
        if parent_dirs.iter().any(|dir| {
            matches!(
                *dir,
                "dist"
                    | "build"
                    | "out"
                    | ".next"
                    | ".nuxt"
                    | ".svelte-kit"
                    | "coverage"
                    | "node_modules"
                    | "vendor"
                    | "target"
                    | "__pycache__"
            )
        }) {
            return true;
        }
        if matches!(
            file_name,
            "cargo.lock"
                | "package-lock.json"
                | "pnpm-lock.yaml"
                | "yarn.lock"
                | "bun.lock"
                | "bun.lockb"
                | "go.sum"
                | "poetry.lock"
                | "uv.lock"
                | "gemfile.lock"
                | "composer.lock"
        ) {
            return true;
        }
        [
            ".map",
            ".min.js",
            ".min.mjs",
            ".min.cjs",
            ".min.css",
            ".bundle.js",
            "-bundle.js",
            ".chunk.js",
            ".pb.go",
            "_pb2.py",
            ".generated.ts",
            ".generated.js",
            ".generated.rs",
            ".g.dart",
        ]
        .iter()
        .any(|suffix| file_name.ends_with(suffix))
    }

    /// Heuristically identifies test files based on path segments and naming conventions.
    #[must_use]
    pub fn is_test_path(&self) -> bool {
        let lower = self.0.to_ascii_lowercase();
        let segments: Vec<&str> = lower.split('/').collect();
        if segments.iter().any(|s| {
            matches!(
                *s,
                "test" | "tests" | "__tests__" | "spec" | "specs" | "testing"
            )
        }) {
            return true;
        }
        let Some(file_name) = segments.last().copied() else {
            return false;
        };
        file_name.starts_with("test_")
            || file_name.ends_with("_test.rs")
            || file_name.ends_with("_test.go")
            || file_name.ends_with("_test.py")
            || file_name.ends_with("_test.c")
            || file_name.ends_with(".test.ts")
            || file_name.ends_with(".test.tsx")
            || file_name.ends_with(".test.js")
            || file_name.ends_with(".test.jsx")
            || file_name.ends_with(".spec.ts")
            || file_name.ends_with(".spec.tsx")
            || file_name.ends_with(".spec.js")
            || file_name.ends_with(".spec.jsx")
    }
}

impl fmt::Debug for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RepoPath").field(&self.0).finish()
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RepoPath {
    type Error = CauseError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<RepoPath> for String {
    fn from(value: RepoPath) -> Self {
        value.0
    }
}

/// A 1-indexed line number guaranteed to be non-zero.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct LineNumber(NonZeroU32);

impl LineNumber {
    /// Creates a 1-indexed line number.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::InvalidLineNumber`] if `line == 0`.
    pub const fn new(line: u32) -> Result<Self> {
        match NonZeroU32::new(line) {
            Some(nz) => Ok(Self(nz)),
            None => Err(CauseError::InvalidLineNumber(0)),
        }
    }

    /// Creates a `LineNumber` from an existing [`NonZeroU32`].
    #[must_use]
    pub const fn from_non_zero(line: NonZeroU32) -> Self {
        Self(line)
    }

    /// Returns the 1-indexed line number as `u32`.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// Returns the underlying [`NonZeroU32`].
    #[must_use]
    pub const fn as_non_zero(self) -> NonZeroU32 {
        self.0
    }
}

impl fmt::Debug for LineNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.get())
    }
}

impl fmt::Display for LineNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.get())
    }
}

impl TryFrom<u32> for LineNumber {
    type Error = CauseError;

    fn try_from(value: u32) -> Result<Self> {
        Self::new(value)
    }
}

impl From<LineNumber> for u32 {
    fn from(value: LineNumber) -> Self {
        value.0.get()
    }
}

/// An inclusive 1-indexed line range with invariant `start <= end`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "LineRangeWire", into = "LineRangeWire")]
pub struct LineRange {
    start: LineNumber,
    end: LineNumber,
}

#[derive(Serialize, Deserialize)]
struct LineRangeWire {
    start: u32,
    end: u32,
}

impl LineRange {
    /// Creates an inclusive line range.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::InvalidLineRange`] if `start > end`.
    pub const fn new(start: LineNumber, end: LineNumber) -> Result<Self> {
        if start.get() > end.get() {
            return Err(CauseError::InvalidLineRange {
                start: start.get(),
                end: end.get(),
            });
        }
        Ok(Self { start, end })
    }

    /// Creates a single-line range.
    #[must_use]
    pub const fn single(line: LineNumber) -> Self {
        Self {
            start: line,
            end: line,
        }
    }

    /// Inclusive start line.
    #[must_use]
    pub const fn start(self) -> LineNumber {
        self.start
    }

    /// Inclusive end line.
    #[must_use]
    pub const fn end(self) -> LineNumber {
        self.end
    }

    /// Number of lines covered by this range.
    #[must_use]
    pub const fn len(self) -> u32 {
        self.end
            .get()
            .saturating_sub(self.start.get())
            .saturating_add(1)
    }

    /// Always `false` since a valid `LineRange` covers at least one line.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        false
    }

    /// Returns `true` if `line` lies inside `[start, end]`.
    #[must_use]
    pub const fn contains(self, line: LineNumber) -> bool {
        line.get() >= self.start.get() && line.get() <= self.end.get()
    }

    /// Returns `true` if two ranges share at least one line.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start.get() <= other.end.get() && other.start.get() <= self.end.get()
    }

    /// Minimum line distance between two ranges (`0` if overlapping).
    #[must_use]
    pub const fn distance_to(self, other: Self) -> u32 {
        if self.end.get() < other.start.get() {
            other.start.get() - self.end.get()
        } else if other.end.get() < self.start.get() {
            self.start.get() - other.end.get()
        } else {
            0
        }
    }

    /// Clamps the end of this range to `max_line`. Returns `None` if `start > max_line`.
    #[must_use]
    pub const fn clamp_end(self, max_line: NonZeroU32) -> Option<Self> {
        if self.start.get() > max_line.get() {
            return None;
        }
        let end = if self.end.get() > max_line.get() {
            LineNumber::from_non_zero(max_line)
        } else {
            self.end
        };
        Some(Self {
            start: self.start,
            end,
        })
    }
}

impl fmt::Debug for LineRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl fmt::Display for LineRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end)
        }
    }
}

impl TryFrom<LineRangeWire> for LineRange {
    type Error = CauseError;

    fn try_from(value: LineRangeWire) -> Result<Self> {
        let start = LineNumber::new(value.start)?;
        let end = LineNumber::new(value.end)?;
        Self::new(start, end)
    }
}

impl From<LineRange> for LineRangeWire {
    fn from(value: LineRange) -> Self {
        Self {
            start: value.start.get(),
            end: value.end.get(),
        }
    }
}

/// A finite confidence/ranking score clamped within `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Score(f64);

impl Score {
    /// Zero score (`0.0`).
    pub const ZERO: Self = Self(0.0);

    /// Validates that `value` is finite and within `[0.0, 1.0]`.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::InvalidScore`] if `value` is NaN, infinite, or out of range.
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(CauseError::InvalidScore(value));
        }
        Ok(Self(value))
    }

    /// Clamps a finite floating-point score into `[0.0, 1.0]` (maps non-finite to `0.0`).
    #[must_use]
    pub const fn clamped(value: f64) -> Self {
        if !value.is_finite() {
            return Self::ZERO;
        }
        if value < 0.0 {
            Self(0.0)
        } else if value > 1.0 {
            Self(1.0)
        } else {
            Self(value)
        }
    }

    /// Returns the underlying `f64` value.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for Score {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0) == Ordering::Equal
    }
}

impl Eq for Score {}

impl PartialOrd for Score {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Score {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3}", self.0)
    }
}

impl TryFrom<f64> for Score {
    type Error = CauseError;

    fn try_from(value: f64) -> Result<Self> {
        Self::new(value)
    }
}

impl From<Score> for f64 {
    fn from(value: Score) -> Self {
        value.0
    }
}

/// Source languages supported by the tree-sitter symbol and AST-equivalence engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    /// Rust (`.rs`).
    Rust,
    /// Python (`.py`, `.pyi`).
    Python,
    /// TypeScript (`.ts`, `.mts`, `.cts`).
    TypeScript,
    /// TypeScript with JSX (`.tsx`).
    Tsx,
    /// JavaScript / JSX (`.js`, `.mjs`, `.cjs`, `.jsx`).
    JavaScript,
    /// Go (`.go`).
    Go,
    /// C (`.c`, `.h`).
    C,
    /// C++ (`.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.ipp`, and C++ `.h` headers).
    Cpp,
    /// Java (`.java`).
    Java,
    /// C# (`.cs`).
    CSharp,
}

impl Language {
    /// Infers the supported language from a repository path's extension.
    #[must_use]
    pub fn from_path(path: &RepoPath) -> Option<Self> {
        let ext = path.extension()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "go" => Some(Self::Go),
            "c" | "h" => Some(Self::C),
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ipp" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "cs" => Some(Self::CSharp),
            _ => None,
        }
    }

    /// Returns a stable lowercase identifier for diagnostics and serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Java => "java",
            Self::CSharp => "csharp",
        }
    }
}

/// Kind of structural symbol extracted by tree-sitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    /// Standalone function.
    Function,
    /// Method associated with a class, struct, or receiver.
    Method,
    /// Class declaration.
    Class,
    /// Struct declaration.
    Struct,
    /// Enum declaration.
    Enum,
    /// Trait declaration.
    Trait,
    /// Impl block.
    Impl,
    /// Interface declaration.
    Interface,
    /// Module declaration.
    Module,
    /// Macro definition.
    Macro,
}

impl SymbolKind {
    /// Whether this symbol represents a callable body (preferred over container scopes).
    #[must_use]
    pub const fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method | Self::Macro)
    }
}

/// A structural symbol and its 1-indexed inclusive line span inside a source file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SymbolInfo {
    /// Symbol category.
    pub kind: SymbolKind,
    /// Unqualified symbol name.
    pub name: String,
    /// Container-qualified symbol name (e.g. `Router::resolve` or `Parser.parse`).
    pub qualified_name: String,
    /// Inclusive line span covering the symbol definition.
    pub span: LineRange,
}

/// Calibrated confidence tier for the top causal verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Strong deterministic evidence and clear separation over runner-up.
    High,
    /// Plausible top candidate, or high-signal candidate softened by squash coarseness.
    Medium,
    /// Weak or ambiguous evidence; manual inspection recommended.
    Low,
    /// Tool explicitly declines to attribute a cause.
    Abstain,
}

/// Reason why `git-cause` abstained from naming a causal commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbstainReason {
    /// Target commit has no parent commit.
    RootCommit,
    /// Target commit made no substantive diff (e.g. empty commit or binary-only).
    NoSubstantiveDiff,
    /// No candidate ancestor commits were recovered from any evidence channel.
    NoCandidates,
    /// Every recovered candidate was verified cosmetic-only or below minimum score.
    OnlyCosmeticCandidates,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_id_validation() {
        let sha1 = "0123456789abcdef0123456789ABCDEF01234567";
        let id = CommitId::parse(sha1);
        assert!(id.is_ok());
        if let Ok(valid) = id {
            assert_eq!(valid.short(), "0123456789ab");
            assert_eq!(valid.as_str(), sha1.to_ascii_lowercase());
        }
        assert!(CommitId::parse("deadbeef").is_err());
        assert!(CommitId::parse(&"g".repeat(40)).is_err());
        assert!(CommitId::parse(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn repo_path_validation_and_test_detection() {
        assert!(RepoPath::parse("src/lib.rs").is_ok());
        assert!(RepoPath::parse("./src//main.rs").is_ok());
        assert!(RepoPath::parse("").is_err());
        assert!(RepoPath::parse("/etc/passwd").is_err());
        assert!(RepoPath::parse("../secret.rs").is_err());
        assert!(RepoPath::parse("a/../b.rs").is_err());

        if let Ok(p) = RepoPath::parse("tests/unit/auth.rs") {
            assert!(p.is_test_path());
        }
        if let Ok(p) = RepoPath::parse("src/auth_test.go") {
            assert!(p.is_test_path());
        }
        if let Ok(p) = RepoPath::parse("src/auth.rs") {
            assert!(!p.is_test_path());
        }
    }

    #[test]
    fn repo_path_generated_detection() {
        for generated in [
            "app/dist/core.js",
            "app/dist/core.js.map",
            "Cargo.lock",
            "sub/package-lock.json",
            "assets/vendor.min.js",
            "web/app-bundle.js",
            "proto/msg.pb.go",
            "target/debug/out.txt",
            "build/generated.rs",
        ] {
            if let Ok(p) = RepoPath::parse(generated) {
                assert!(p.is_generated_path(), "expected generated: {generated}");
            }
        }
        for source in [
            "build.rs",
            "src/build.rs",
            "scripts/build-v10.mjs",
            "src/dist_utils.rs",
            "src/vendor_api.py",
            "src/main.rs",
        ] {
            if let Ok(p) = RepoPath::parse(source) {
                assert!(!p.is_generated_path(), "false positive: {source}");
            }
        }
    }

    #[test]
    fn line_range_operations() -> Result<()> {
        let l3 = LineNumber::new(3)?;
        let l7 = LineNumber::new(7)?;
        let l10 = LineNumber::new(10)?;
        assert!(LineNumber::new(0).is_err());
        assert!(LineRange::new(l7, l3).is_err());

        let r1 = LineRange::new(l3, l7)?;
        let r2 = LineRange::new(l10, LineNumber::new(12)?)?;
        assert_eq!(r1.len(), 5);
        assert!(r1.contains(LineNumber::new(5)?));
        assert!(!r1.overlaps(r2));
        assert_eq!(r1.distance_to(r2), 3);
        assert_eq!(r2.distance_to(r1), 3);
        assert_eq!(
            r1.clamp_end(LineNumber::new(5)?.as_non_zero()),
            Some(LineRange::new(l3, LineNumber::new(5)?)?)
        );
        assert_eq!(r2.clamp_end(LineNumber::new(5)?.as_non_zero()), None);
        Ok(())
    }

    #[test]
    fn score_invariants() {
        assert!(Score::new(0.5).is_ok());
        assert!(Score::new(-0.01).is_err());
        assert!(Score::new(1.01).is_err());
        assert!(Score::new(f64::NAN).is_err());
        assert!(Score::new(f64::INFINITY).is_err());
        assert_eq!(Score::clamped(f64::NAN), Score::ZERO);
        assert_eq!(Score::clamped(1.5).get(), 1.0);
        assert_eq!(Score::clamped(-0.5).get(), 0.0);
    }
}
