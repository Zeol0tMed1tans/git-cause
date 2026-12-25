//! Seed extraction from a fix commit's unified-zero diff (`F^1..F`).
//!
//! Strictly reads only the diff hunks and pre-fix (`parent`) blobs. Never reads
//! the fix commit's message or trailers.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, FileStatus, Hunk};
use crate::error::Result;
use crate::git::GitRepo;
use crate::symbols::{
    common_enclosing_symbol_in, enclosing_symbol_in, extract_symbols, is_line_cosmetic_only,
    resolve_language,
};
use crate::types::{CommitId, Language, LineNumber, LineRange, RepoPath, SymbolInfo};

/// Whether a seed originated in production code or a test file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedOrigin {
    /// Non-test source or config file.
    Production,
    /// File classified as a test via [`RepoPath::is_test_path`].
    Test,
}

/// Structured guard, cleanup call, or state-reset statement added in a pure-addition hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedGuardSpec {
    /// `true` for conditional guards or assertion macros, `false` for cleanup/reset statements.
    pub is_conditional_guard: bool,
    /// Trimmed representative line text from the added statement.
    pub text: String,
    /// Distinctive operand identifiers extracted from the condition, arguments, or LHS.
    pub operand_tokens: Vec<String>,
    /// Cleanup helper callee name when the added line calls a teardown function.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_callee: Option<String>,
    /// `true` when at least one operand token was extracted from a member access (`->` or `.`).
    pub has_member_access: bool,
}

/// An actionable starting point extracted from a fix diff for candidate recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Seed {
    /// Hunk deleted or replaced lines present in the pre-fix file.
    DeletedLines {
        /// Pre-fix file path.
        path: RepoPath,
        /// Inclusive pre-fix line range deleted/modified.
        range: LineRange,
        /// Innermost enclosing tree-sitter symbol at `parent`, if supported/found.
        enclosing_symbol: Option<SymbolInfo>,
        /// `true` when at least one deleted line is neither blank nor comment-only.
        substantive: bool,
        /// `true` when the hunk deleted lines without adding any lines.
        #[serde(default)]
        pure_deletion: bool,
        /// Production vs. test classification.
        origin: SeedOrigin,
        /// Distinctive identifier tokens extracted from deleted/added lines.
        tokens: Vec<String>,
    },
    /// Pure-addition hunk located inside a known tree-sitter symbol at `parent`.
    PureAdditionSymbol {
        /// Pre-fix file path.
        path: RepoPath,
        /// Pre-fix line near where new lines were inserted.
        insertion_line: LineNumber,
        /// Enclosing symbol at `parent` that lacked the added logic.
        symbol: SymbolInfo,
        /// Narrow pre-fix anchor range clamped to `symbol.span`.
        anchor_range: LineRange,
        /// Production vs. test classification.
        origin: SeedOrigin,
        /// Distinctive identifier tokens extracted from the added lines.
        tokens: Vec<String>,
        /// Guard, cleanup, or state-reset specifications extracted from the added lines.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        added_guards: Vec<AddedGuardSpec>,
    },
    /// Pure-addition hunk with no enclosing tree-sitter symbol (unsupported language or top-level).
    PureAdditionAnchor {
        /// Pre-fix file path.
        path: RepoPath,
        /// Pre-fix context anchor range around the insertion point.
        anchor_range: LineRange,
        /// Production vs. test classification.
        origin: SeedOrigin,
        /// Distinctive identifier tokens extracted from the added lines.
        tokens: Vec<String>,
        /// Guard, cleanup, or state-reset specifications extracted from the added lines.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        added_guards: Vec<AddedGuardSpec>,
    },
}

impl Seed {
    /// Returns the repository path targeted by this seed.
    #[must_use]
    pub const fn path(&self) -> &RepoPath {
        match self {
            Self::DeletedLines { path, .. }
            | Self::PureAdditionSymbol { path, .. }
            | Self::PureAdditionAnchor { path, .. } => path,
        }
    }

    /// Returns whether this seed originates from production or test code.
    #[must_use]
    pub const fn origin(&self) -> SeedOrigin {
        match self {
            Self::DeletedLines { origin, .. }
            | Self::PureAdditionSymbol { origin, .. }
            | Self::PureAdditionAnchor { origin, .. } => *origin,
        }
    }

    /// Returns the primary line range associated with this seed in the pre-fix file.
    #[must_use]
    pub const fn primary_range(&self) -> LineRange {
        match self {
            Self::DeletedLines { range, .. } => *range,
            Self::PureAdditionSymbol { anchor_range, .. }
            | Self::PureAdditionAnchor { anchor_range, .. } => *anchor_range,
        }
    }

    /// Returns the enclosing symbol if one was resolved.
    #[must_use]
    pub const fn symbol(&self) -> Option<&SymbolInfo> {
        match self {
            Self::DeletedLines {
                enclosing_symbol, ..
            } => enclosing_symbol.as_ref(),
            Self::PureAdditionSymbol { symbol, .. } => Some(symbol),
            Self::PureAdditionAnchor { .. } => None,
        }
    }

    /// Returns distinctive identifier tokens extracted from the hunk.
    #[must_use]
    pub fn tokens(&self) -> &[String] {
        match self {
            Self::DeletedLines { tokens, .. }
            | Self::PureAdditionSymbol { tokens, .. }
            | Self::PureAdditionAnchor { tokens, .. } => tokens,
        }
    }

    /// Returns structured guard, cleanup, or state-reset specs extracted from a pure addition.
    #[must_use]
    pub fn added_guards(&self) -> &[AddedGuardSpec] {
        match self {
            Self::DeletedLines { .. } => &[],
            Self::PureAdditionSymbol { added_guards, .. }
            | Self::PureAdditionAnchor { added_guards, .. } => added_guards,
        }
    }

    /// Returns `true` for pure-addition seeds.
    #[must_use]
    pub const fn is_pure_addition(&self) -> bool {
        matches!(
            self,
            Self::PureAdditionSymbol { .. } | Self::PureAdditionAnchor { .. }
        )
    }

    /// Returns `true` for non-comment/non-blank deleted-line seeds and all pure-addition seeds.
    #[must_use]
    pub const fn is_substantive(&self) -> bool {
        match self {
            Self::DeletedLines { substantive, .. } => *substantive,
            Self::PureAdditionSymbol { .. } | Self::PureAdditionAnchor { .. } => true,
        }
    }
}

/// Complete seed collection extracted from a fix commit diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct SeedSet {
    /// Extracted seeds in deterministic diff order.
    pub seeds: Vec<Seed>,
    /// `true` if at least one seed lies in a non-test path.
    pub has_production_seeds: bool,
    /// `true` if all relevant (production if any, else all) seeds are pure additions.
    pub has_pure_addition_only: bool,
    /// `true` if at least one seed is substantive (code change rather than comment-only).
    #[serde(default)]
    pub has_substantive_seeds: bool,
    /// `true` if at least one production seed is substantive.
    #[serde(default)]
    pub has_substantive_production_seeds: bool,
    /// `true` if at least one substantive deleted-line seed exists.
    #[serde(default)]
    pub has_substantive_deleted_seeds: bool,
    /// `true` if at least one substantive production deleted-line seed exists.
    #[serde(default)]
    pub has_substantive_production_deleted_seeds: bool,
    /// `true` if every relevant substantive seed is a deletion-only hunk (zero added lines).
    #[serde(default)]
    pub has_pure_deletion_only: bool,
}

/// Extracts causal seeds from `diffs` by inspecting pre-fix blobs at `parent`.
///
/// # Errors
///
/// Propagates git blob read errors and tree-sitter parse errors.
pub fn extract_seeds(
    repo: &impl GitRepo,
    parent: &CommitId,
    diffs: &[FileDiff],
) -> Result<SeedSet> {
    let mut seeds = Vec::new();
    let has_primary_source_files = diffs.iter().any(is_primary_source_change);

    for file in diffs {
        if file.is_binary || matches!(file.status, FileStatus::Added) || file.hunks.is_empty() {
            continue;
        }
        let Some(old_path) = file.old_path.as_ref() else {
            continue;
        };
        if has_primary_source_files && old_path.is_generated_path() {
            continue;
        }
        let Some(blob) = repo.read_blob(parent, old_path)? else {
            continue;
        };
        let Some(line_count) = count_lines(&blob) else {
            continue;
        };
        if is_minified_or_oversized_blob(&blob, line_count) {
            continue;
        }
        let lang = resolve_language(old_path, &blob);
        let file_symbols = match lang {
            Some(l) => extract_symbols(&blob, l)?,
            None => Vec::new(),
        };
        let origin = if old_path.is_test_path() {
            SeedOrigin::Test
        } else {
            SeedOrigin::Production
        };

        for hunk in &file.hunks {
            if let Some(seed) =
                seed_from_hunk(old_path, &file_symbols, line_count, lang, origin, hunk)?
            {
                seeds.push(seed);
            }
        }
    }

    Ok(build_seed_set(seeds))
}

fn build_seed_set(mut seeds: Vec<Seed>) -> SeedSet {
    let has_production_seeds = seeds.iter().any(|s| s.origin() == SeedOrigin::Production);
    let has_substantive_seeds = seeds.iter().any(Seed::is_substantive);
    let has_substantive_production_seeds = seeds
        .iter()
        .any(|s| s.origin() == SeedOrigin::Production && s.is_substantive());
    let has_substantive_deleted_seeds = seeds.iter().any(|s| {
        matches!(
            s,
            Seed::DeletedLines {
                substantive: true,
                ..
            }
        )
    });
    let has_substantive_production_deleted_seeds = seeds.iter().any(|s| {
        matches!(
            s,
            Seed::DeletedLines {
                substantive: true,
                origin: SeedOrigin::Production,
                ..
            }
        )
    });
    let relevant: Vec<&Seed> = if has_production_seeds {
        seeds
            .iter()
            .filter(|s| s.origin() == SeedOrigin::Production)
            .collect()
    } else {
        seeds.iter().collect()
    };
    let has_pure_addition_only =
        !relevant.is_empty() && relevant.iter().all(|s| s.is_pure_addition());
    let relevant_substantive: Vec<&Seed> = relevant
        .iter()
        .copied()
        .filter(|s| s.is_substantive())
        .collect();
    let has_pure_deletion_only = !relevant_substantive.is_empty()
        && relevant_substantive.iter().all(|s| {
            matches!(
                s,
                Seed::DeletedLines {
                    pure_deletion: true,
                    ..
                }
            )
        });
    if has_pure_addition_only {
        promote_pure_addition_guard_tokens(&mut seeds);
    }

    SeedSet {
        seeds,
        has_production_seeds,
        has_pure_addition_only,
        has_substantive_seeds,
        has_substantive_production_seeds,
        has_substantive_deleted_seeds,
        has_substantive_production_deleted_seeds,
        has_pure_deletion_only,
    }
}

pub(crate) fn is_primary_source_change(file: &FileDiff) -> bool {
    if file.is_binary || file.hunks.is_empty() {
        return false;
    }
    let primary_path = if matches!(file.status, FileStatus::Added) {
        file.new_path.as_ref()
    } else {
        file.old_path.as_ref()
    };
    primary_path.is_some_and(|p| !p.is_generated_path())
}

const fn is_minified_or_oversized_blob(blob: &[u8], line_count: NonZeroU32) -> bool {
    const MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
    const MIN_MINIFIED_BYTES: usize = 16 * 1024;
    const MAX_AVG_LINE_BYTES: usize = 500;
    blob.len() > MAX_BLOB_BYTES
        || (blob.len() > MIN_MINIFIED_BYTES
            && blob.len() / (line_count.get() as usize) > MAX_AVG_LINE_BYTES)
}

fn seed_from_hunk(
    path: &RepoPath,
    file_symbols: &[SymbolInfo],
    line_count: NonZeroU32,
    lang: Option<Language>,
    origin: SeedOrigin,
    hunk: &Hunk,
) -> Result<Option<Seed>> {
    const MAX_HUNK_LINE_BYTES: usize = 4_096;
    let has_oversized_line = hunk
        .deleted
        .iter()
        .chain(hunk.added.iter())
        .any(|line| line.content.len() > MAX_HUNK_LINE_BYTES);
    if has_oversized_line {
        return Ok(None);
    }

    let tokens = extract_hunk_tokens(hunk);

    if let Some(raw_range) = hunk.old_line_range() {
        let Some(range) = raw_range.clamp_end(line_count) else {
            return Ok(None);
        };
        let substantive = hunk
            .deleted
            .iter()
            .chain(hunk.added.iter())
            .any(|line| !is_line_cosmetic_only(&line.content, lang));
        let sym = if lang.is_some() {
            find_symbol_for_range(file_symbols, range)?
        } else {
            None
        };
        return Ok(Some(Seed::DeletedLines {
            path: path.clone(),
            range,
            enclosing_symbol: sym,
            substantive,
            pure_deletion: hunk.added.is_empty() && !hunk.deleted.is_empty(),
            origin,
            tokens,
        }));
    }

    if !hunk.is_pure_addition() {
        return Ok(None);
    }

    // Pure addition hunk: old_start is the line *before* the insertion (or 0 for top-of-file).
    let raw_insert = hunk.old_start.clamp(1, line_count.get());
    let insertion_line = LineNumber::new(raw_insert)?;
    let next_insert = LineNumber::new(hunk.old_start.saturating_add(1).clamp(1, line_count.get()))?;

    let sym = if lang.is_some() {
        choose_pure_add_symbol(file_symbols, insertion_line, next_insert)
    } else {
        None
    };

    let added_guards = extract_added_guards(hunk, lang);

    if let Some(symbol) = sym {
        let anchor_range =
            anchor_within_bounds(insertion_line, symbol.span.start(), symbol.span.end())?;
        Ok(Some(Seed::PureAdditionSymbol {
            path: path.clone(),
            insertion_line,
            symbol,
            anchor_range,
            origin,
            tokens,
            added_guards,
        }))
    } else {
        let max_ln = LineNumber::from_non_zero(line_count);
        let min_ln = LineNumber::new(1)?;
        let anchor_range = anchor_within_bounds(insertion_line, min_ln, max_ln)?;
        Ok(Some(Seed::PureAdditionAnchor {
            path: path.clone(),
            anchor_range,
            origin,
            tokens,
            added_guards,
        }))
    }
}

fn find_symbol_for_range(
    file_symbols: &[SymbolInfo],
    range: LineRange,
) -> Result<Option<SymbolInfo>> {
    if let Some(sym) = enclosing_symbol_in(file_symbols, range.start()) {
        return Ok(Some(sym));
    }
    let mid = range.start().get() + (range.end().get() - range.start().get()) / 2;
    let mid_ln = LineNumber::new(mid)?;
    Ok(enclosing_symbol_in(file_symbols, mid_ln))
}

fn choose_pure_add_symbol(
    file_symbols: &[SymbolInfo],
    line_before: LineNumber,
    line_after: LineNumber,
) -> Option<SymbolInfo> {
    let before = enclosing_symbol_in(file_symbols, line_before);
    let after = if line_after == line_before {
        None
    } else {
        enclosing_symbol_in(file_symbols, line_after)
    };
    match (before, after) {
        // Insertion strictly inside one symbol.
        (Some(b), Some(a)) if b == a => Some(b),
        // Insertion between two sibling symbols: attribute to their common container
        // (e.g. an `impl` block or class), or to nothing at top level.
        (Some(b), Some(a)) => common_enclosing_symbol_in(file_symbols, &b, &a),
        // Insertion at a file edge or directly adjacent to a symbol boundary is not
        // enclosed by any symbol; the caller falls back to a context anchor.
        _ => None,
    }
}

fn anchor_within_bounds(
    center: LineNumber,
    min_line: LineNumber,
    max_line: LineNumber,
) -> Result<LineRange> {
    let start = center.get().saturating_sub(1).max(min_line.get());
    let end = center.get().saturating_add(1).min(max_line.get());
    let s = LineNumber::new(start.min(end))?;
    let e = LineNumber::new(end.max(start))?;
    LineRange::new(s, e)
}

fn count_lines(blob: &[u8]) -> Option<NonZeroU32> {
    if blob.is_empty() {
        return None;
    }
    let mut newlines = 0usize;
    for &b in blob {
        if b == b'\n' {
            newlines += 1;
        }
    }
    let total = if blob.ends_with(b"\n") {
        newlines
    } else {
        newlines.saturating_add(1)
    };
    let count = u32::try_from(total).ok()?;
    NonZeroU32::new(count)
}

fn promote_pure_addition_guard_tokens(seeds: &mut [Seed]) {
    for seed in seeds {
        if let Seed::PureAdditionSymbol {
            tokens,
            added_guards,
            ..
        }
        | Seed::PureAdditionAnchor {
            tokens,
            added_guards,
            ..
        } = seed
        {
            *tokens = promote_guard_tokens(std::mem::take(tokens), added_guards);
        }
    }
}

fn promote_guard_tokens(tokens: Vec<String>, guards: &[AddedGuardSpec]) -> Vec<String> {
    let mut promoted: Vec<String> = Vec::new();
    for spec in guards {
        if let Some(ref callee) = spec.primary_callee
            && !promoted.iter().any(|t| t == callee)
        {
            promoted.push(callee.clone());
        }
        for tok in &spec.operand_tokens {
            if promoted.len() >= 2 {
                break;
            }
            let (is_compound, len) = token_specificity_key(tok);
            // Only promote distinctive operands so short generic variables never displace
            // specific API/symbol tokens in pickaxe searches.
            if (is_compound || len >= 6) && !promoted.iter().any(|t| t == tok) {
                promoted.push(tok.clone());
            }
        }
        if promoted.len() >= 2 {
            break;
        }
    }
    if promoted.is_empty() {
        return tokens;
    }
    for existing in tokens {
        if !promoted.iter().any(|t| t == &existing) {
            promoted.push(existing);
        }
    }
    promoted.truncate(8);
    promoted
}

fn extract_added_guards(hunk: &Hunk, lang: Option<Language>) -> Vec<AddedGuardSpec> {
    let code_lines: Vec<&str> = hunk
        .added
        .iter()
        .map(|l| l.content.as_str())
        .filter(|c| !is_line_cosmetic_only(c, lang))
        .collect();
    if code_lines.is_empty() {
        return Vec::new();
    }

    let has_exit_action = code_lines.iter().any(|line| line_has_exit_action(line));
    let mut specs = Vec::new();

    for (idx, &line) in code_lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_assert_or_check_macro(trimmed) {
            let (operand_tokens, has_member_access) = extract_condition_operands(trimmed);
            if !operand_tokens.is_empty() {
                specs.push(AddedGuardSpec {
                    is_conditional_guard: true,
                    text: truncate_chars(trimmed, 120),
                    operand_tokens,
                    primary_callee: None,
                    has_member_access,
                });
            }
        } else if has_exit_action && starts_conditional_guard(trimmed) {
            let cond_text = collect_condition_span(&code_lines, idx);
            let (operand_tokens, has_member_access) = extract_condition_operands(&cond_text);
            if !operand_tokens.is_empty() {
                specs.push(AddedGuardSpec {
                    is_conditional_guard: true,
                    text: truncate_chars(trimmed, 120),
                    operand_tokens,
                    primary_callee: None,
                    has_member_access,
                });
            }
        }
        if specs.len() >= 2 {
            return specs;
        }
    }

    if specs.is_empty() && code_lines.len() <= 6 {
        for &line in &code_lines {
            let trimmed = line.trim();
            if let Some(spec) = extract_cleanup_or_reset(trimmed) {
                specs.push(spec);
                if specs.len() >= 2 {
                    break;
                }
            }
        }
    }
    specs
}

pub(crate) fn line_has_exit_action(line: &str) -> bool {
    let trimmed = line.trim();
    [
        "return",
        "goto ",
        "break;",
        "break ",
        "continue;",
        "continue ",
        "throw ",
        "raise ",
        "panic!",
        "bail!",
        "error_setg",
        "ERR_raise",
        "vu_panic",
    ]
    .iter()
    .any(|kw| trimmed.contains(kw))
        || trimmed.contains("?;")
        || trimmed == "break"
        || trimmed == "continue"
}

pub(crate) fn starts_conditional_guard(trimmed: &str) -> bool {
    trimmed.starts_with("if ")
        || trimmed.starts_with("if(")
        || trimmed.starts_with("else if ")
        || trimmed.starts_with("else if(")
        || trimmed.starts_with("elif ")
        || trimmed.starts_with("unless ")
}

pub(crate) fn is_assert_or_check_macro(trimmed: &str) -> bool {
    [
        "assert(",
        "assert!(",
        "debug_assert!(",
        "BUG_ON(",
        "WARN_ON(",
        "WARN_ON_ONCE(",
        "g_return_if_fail(",
        "requireNonNull(",
        "ThrowIfNull(",
    ]
    .iter()
    .any(|pat| trimmed.contains(pat))
}

fn collect_condition_span(code_lines: &[&str], start_idx: usize) -> String {
    let mut joined = String::new();
    let mut paren_depth: i32 = 0;
    let mut saw_open_paren = false;
    for offset in 0..4usize {
        let Some(&raw) = code_lines.get(start_idx + offset) else {
            break;
        };
        let trimmed = raw.trim();
        let before_brace = trimmed.split('{').next().unwrap_or(trimmed);
        if offset > 0 && is_body_exit_line(before_brace) {
            break;
        }
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(before_brace);
        for ch in before_brace.chars() {
            if ch == '(' {
                saw_open_paren = true;
                paren_depth += 1;
            } else if ch == ')' {
                paren_depth -= 1;
            }
        }
        if trimmed.contains('{') || trimmed.ends_with(':') || (saw_open_paren && paren_depth <= 0) {
            break;
        }
    }
    joined
}

fn is_body_exit_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("return")
        || t.starts_with("goto ")
        || t.starts_with("error_setg")
        || t.starts_with("ERR_raise")
        || t.starts_with("vu_panic")
        || t.starts_with("rc =")
        || t.starts_with("ret =")
}

fn extract_cleanup_or_reset(trimmed: &str) -> Option<AddedGuardSpec> {
    if let Some((callee, rest)) = match_cleanup_call(trimmed) {
        let (mut operands, has_member) = extract_condition_operands(rest);
        operands.retain(|t| t != &callee);
        return Some(AddedGuardSpec {
            is_conditional_guard: false,
            text: truncate_chars(trimmed, 120),
            operand_tokens: operands,
            primary_callee: Some(callee),
            has_member_access: has_member,
        });
    }
    if is_state_reset_assignment(trimmed)
        && let Some((lhs, _)) = trimmed.split_once('=')
        && !lhs.contains('!')
        && !lhs.contains('<')
        && !lhs.replace("->", "").contains('>')
    {
        let (operands, has_member) = extract_condition_operands(lhs);
        if !operands.is_empty() {
            return Some(AddedGuardSpec {
                is_conditional_guard: false,
                text: truncate_chars(trimmed, 120),
                operand_tokens: operands,
                primary_callee: None,
                has_member_access: has_member,
            });
        }
    }
    None
}

fn match_cleanup_call(trimmed: &str) -> Option<(String, &str)> {
    let open = trimmed.find('(')?;
    let prefix = trimmed.get(..open)?.trim();
    let callee = prefix
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()?;
    let is_cleanup = matches!(callee, "free" | "kfree" | "g_free" | "close")
        || [
            "_free", "_release", "_put", "_unref", "_unlock", "_cleanup", "_destroy", "_close",
            "_clear",
        ]
        .iter()
        .any(|suffix| callee.ends_with(suffix));
    if !is_cleanup || callee.len() < 4 {
        return None;
    }
    let args = trimmed.get(open + 1..)?;
    Some((callee.to_owned(), args))
}

pub(crate) fn is_state_reset_assignment(trimmed: &str) -> bool {
    if trimmed.contains("==") || trimmed.contains("!=") || !trimmed.contains('=') {
        return false;
    }
    let clean = trimmed.trim_end().trim_end_matches(';').trim_end();
    ["= 0", "= NULL", "= nullptr", "= false", "= None", "= nil"]
        .iter()
        .any(|suffix| clean.ends_with(suffix))
}

fn extract_condition_operands(text: &str) -> (Vec<String>, bool) {
    let bytes = text.as_bytes();
    let mut ranked: Vec<(String, bool)> = Vec::new();
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while bytes
                .get(i)
                .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_')
            {
                i += 1;
            }
            let is_member = (start >= 2 && bytes.get(start - 2..start) == Some(b"->"))
                || (start >= 1 && bytes.get(start - 1) == Some(&b'.'));
            if let Some(ident) = text.get(start..i)
                && ident.len() >= 3
                && !is_noise_token(ident)
                && !is_guard_error_token(ident)
            {
                if let Some(existing) = ranked.iter_mut().find(|(t, _)| t == ident) {
                    existing.1 |= is_member;
                } else {
                    ranked.push((ident.to_owned(), is_member));
                }
            }
        } else {
            i += 1;
        }
    }
    ranked.sort_by_key(|(tok, is_member)| {
        std::cmp::Reverse((*is_member, token_specificity_key(tok)))
    });
    let has_member = ranked.iter().any(|(_, is_member)| *is_member);
    let tokens = ranked.into_iter().take(3).map(|(tok, _)| tok).collect();
    (tokens, has_member)
}

fn is_guard_error_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ret"
            | "err"
            | "res"
            | "rc"
            | "len"
            | "size"
            | "flag"
            | "flags"
            | "mode"
            | "kind"
            | "count"
            | "index"
            | "idx"
            | "head"
            | "tail"
            | "next"
            | "prev"
            | "node"
            | "ctx"
            | "dev"
            | "req"
            | "buf"
            | "ptr"
            | "pos"
            | "off"
            | "val"
            | "key"
            | "arg"
            | "args"
            | "num"
            | "tmp"
            | "out"
            | "end"
            | "max"
            | "min"
            | "cap"
            | "cmd"
            | "msg"
            | "hdr"
            | "tag"
            | "ref"
            | "obj"
            | "old"
            | "new"
            | "errp"
            | "errno"
            | "einval"
            | "enomem"
            | "efault"
            | "erange"
            | "eoverflow"
            | "ebusy"
            | "eperm"
            | "eacces"
            | "enoent"
            | "unlikely"
            | "likely"
            | "error_setg"
            | "err_raise"
            | "err_raise_data"
            | "vu_panic"
            | "bug_on"
            | "warn_on"
            | "warn_on_once"
            | "g_return_if_fail"
            | "requirenonnull"
            | "throwifnull"
            | "debug_assert"
            | "uint64_max"
            | "uint32_max"
            | "int_max"
            | "int_min"
            | "size_max"
            | "ulong_max"
            | "long_max"
    )
}

fn truncate_chars(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("").to_owned()
}

fn extract_hunk_tokens(hunk: &Hunk) -> Vec<String> {
    let mut ranked: Vec<String> = Vec::new();
    // Prefer tokens from deleted lines first, then added lines.
    for line in hunk.deleted.iter().chain(hunk.added.iter()) {
        for ident in ascii_identifiers(&line.content) {
            if ident.len() < 4 || is_noise_token(&ident) {
                continue;
            }
            if !ranked.iter().any(|existing| existing == &ident) {
                ranked.push(ident);
            }
        }
    }
    // Prefer compound identifiers (`snake_case`, `camelCase`, `SCREAMING_SNAKE`) and longer names.
    ranked.sort_by_key(|a| std::cmp::Reverse(token_specificity_key(a)));
    ranked.truncate(8);
    ranked
}

/// Scores identifier specificity: compound identifiers rank ahead of plain single words,
/// breaking ties by length.
#[must_use]
pub fn token_specificity_key(token: &str) -> (bool, usize) {
    let has_underscore = token.contains('_');
    let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    let is_compound = has_underscore || (has_upper && has_lower);
    (is_compound, token.len())
}

fn ascii_identifiers(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while bytes
                .get(i)
                .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_')
            {
                i += 1;
            }
            if let Some(slice) = line.get(start..i) {
                out.push(slice.to_owned());
            }
        } else {
            i += 1;
        }
    }
    out
}

const NOISE_TOKENS: &[&str] = &[
    "self",
    "this",
    "super",
    "true",
    "false",
    "none",
    "null",
    "return",
    "const",
    "static",
    "final",
    "async",
    "await",
    "string",
    "usize",
    "isize",
    "bool",
    "boolean",
    "void",
    "char",
    "long",
    "short",
    "float",
    "double",
    "auto",
    "extern",
    "inline",
    "typedef",
    "sizeof",
    "error",
    "result",
    "option",
    "some",
    "value",
    "data",
    "name",
    "item",
    "list",
    "dict",
    "func",
    "function",
    "class",
    "struct",
    "enum",
    "impl",
    "trait",
    "interface",
    "package",
    "import",
    "from",
    "export",
    "default",
    "else",
    "elif",
    "match",
    "switch",
    "case",
    "break",
    "continue",
    "while",
    "try",
    "catch",
    "finally",
    "throw",
    "raise",
    "pass",
    "with",
    "defer",
    "type",
    "test",
    "assert",
    "assert_eq",
    "println",
    "print",
    "number",
    "undefined",
    "readonly",
    "public",
    "private",
    "protected",
    "override",
    "range",
    "typeof",
    "instanceof",
    "delete",
    "yield",
    "where",
    "loop",
    "crate",
    "globalthis",
    "include",
    "define",
    "ifdef",
    "ifndef",
    "endif",
    "undef",
    "pragma",
    "defined",
    "unsigned",
    "signed",
    "size_t",
    "ssize_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "uintptr_t",
    "intptr_t",
    "printf",
    "fprintf",
    "sprintf",
    "snprintf",
    "stderr",
    "stdout",
    "stdin",
    "null_ptr",
    "nullptr",
];

fn is_noise_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    NOISE_TOKENS.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffLine, DiffLineKind};

    #[test]
    fn extracts_distinctive_tokens_and_filters_keywords() -> Result<()> {
        let hunk = Hunk {
            old_start: 10,
            old_count: 1,
            new_start: 10,
            new_count: 1,
            deleted: vec![DiffLine {
                line_number: LineNumber::new(10)?,
                kind: DiffLineKind::Deleted,
                content: "    return token_cache.get(key) == None;".to_owned(),
            }],
            added: vec![DiffLine {
                line_number: LineNumber::new(10)?,
                kind: DiffLineKind::Added,
                content: "    return token_cache.checked_lookup(key);".to_owned(),
            }],
        };
        let tokens = extract_hunk_tokens(&hunk);
        assert!(tokens.contains(&"checked_lookup".to_owned()));
        assert!(tokens.contains(&"token_cache".to_owned()));
        assert!(!tokens.contains(&"return".to_owned()));
        assert!(!tokens.contains(&"None".to_owned()));
        Ok(())
    }

    #[test]
    fn counts_lines_with_and_without_trailing_newline() {
        assert_eq!(count_lines(b""), None);
        assert_eq!(count_lines(b"one\ntwo\n").map(NonZeroU32::get), Some(2));
        assert_eq!(count_lines(b"one\ntwo").map(NonZeroU32::get), Some(2));
    }

    #[test]
    fn comment_only_hunk_is_not_substantive_but_comment_to_code_is() -> Result<()> {
        let blob = b"pub fn f() -> i32 {\n    // guard missing\n    1\n}\n";
        let line_count = count_lines(blob).ok_or_else(|| crate::error::CauseError::ParseError {
            context: "test",
            detail: "blob has no lines".to_owned(),
        })?;
        let path = RepoPath::parse("src/lib.rs")?;
        let file_symbols = extract_symbols(blob, Language::Rust)?;

        let comment_hunk = Hunk {
            old_start: 2,
            old_count: 1,
            new_start: 2,
            new_count: 1,
            deleted: vec![DiffLine {
                line_number: LineNumber::new(2)?,
                kind: DiffLineKind::Deleted,
                content: "    // guard missing".to_owned(),
            }],
            added: vec![DiffLine {
                line_number: LineNumber::new(2)?,
                kind: DiffLineKind::Added,
                content: "    // guard handled elsewhere".to_owned(),
            }],
        };
        let comment_seed = seed_from_hunk(
            &path,
            &file_symbols,
            line_count,
            Some(Language::Rust),
            SeedOrigin::Production,
            &comment_hunk,
        )?;
        assert!(matches!(
            comment_seed,
            Some(Seed::DeletedLines {
                substantive: false,
                ..
            })
        ));

        let code_hunk = Hunk {
            old_start: 2,
            old_count: 1,
            new_start: 2,
            new_count: 1,
            deleted: vec![DiffLine {
                line_number: LineNumber::new(2)?,
                kind: DiffLineKind::Deleted,
                content: "    // guard missing".to_owned(),
            }],
            added: vec![DiffLine {
                line_number: LineNumber::new(2)?,
                kind: DiffLineKind::Added,
                content: "    if raw.is_empty() { return 0; }".to_owned(),
            }],
        };
        let code_seed = seed_from_hunk(
            &path,
            &file_symbols,
            line_count,
            Some(Language::Rust),
            SeedOrigin::Production,
            &code_hunk,
        )?;
        assert!(matches!(
            code_seed,
            Some(Seed::DeletedLines {
                substantive: true,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn pure_addition_at_symbol_boundaries_is_not_misattributed() -> Result<()> {
        let blob = b"pub fn first() -> i32 {\n    1\n}\n\npub fn second() -> i32 {\n    2\n}\n";
        let file_symbols = extract_symbols(blob, Language::Rust)?;
        let l2 = LineNumber::new(2)?;
        let l3 = LineNumber::new(3)?;
        let l5 = LineNumber::new(5)?;
        let l7 = LineNumber::new(7)?;

        let inside = choose_pure_add_symbol(&file_symbols, l2, l3);
        assert_eq!(inside.map(|s| s.qualified_name), Some("first".to_owned()));

        let between = choose_pure_add_symbol(&file_symbols, l3, l5);
        assert_eq!(between, None);

        let after_eof = choose_pure_add_symbol(&file_symbols, l7, l7);
        assert_eq!(after_eof, None);

        let at_top = choose_pure_add_symbol(&file_symbols, LineNumber::new(1)?, l2);
        assert_eq!(at_top.map(|s| s.qualified_name), Some("first".to_owned()));
        Ok(())
    }

    #[test]
    fn pure_addition_between_methods_uses_common_container() -> Result<()> {
        let blob = b"impl Ring {\n    pub fn push(&self) {\n        1;\n    }\n\n    pub fn pop(&self) {\n        2;\n    }\n}\n";
        let file_symbols = extract_symbols(blob, Language::Rust)?;
        let after_push = LineNumber::new(4)?;
        let at_pop = LineNumber::new(6)?;
        let sym = choose_pure_add_symbol(&file_symbols, after_push, at_pop);
        assert_eq!(sym.map(|s| s.qualified_name), Some("Ring".to_owned()));
        Ok(())
    }

    #[test]
    fn primary_source_change_counts_added_source_but_not_generated_only() -> Result<()> {
        let hunk = Hunk {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
            deleted: Vec::new(),
            added: Vec::new(),
        };
        let make = |old: Option<&str>, new: Option<&str>, status: FileStatus| -> Result<FileDiff> {
            Ok(FileDiff {
                old_path: old.map(RepoPath::parse).transpose()?,
                new_path: new.map(RepoPath::parse).transpose()?,
                status,
                is_binary: false,
                hunks: vec![hunk.clone()],
            })
        };

        let added_source = make(None, Some("src/fix.js"), FileStatus::Added)?;
        assert!(is_primary_source_change(&added_source));

        let added_generated = make(None, Some("dist/bundle.js"), FileStatus::Added)?;
        assert!(!is_primary_source_change(&added_generated));

        let added_lockfile = make(None, Some("Cargo.lock"), FileStatus::Added)?;
        assert!(!is_primary_source_change(&added_lockfile));

        let modified_generated = make(
            Some("app/dist/bundle.js"),
            Some("app/dist/bundle.js"),
            FileStatus::Modified,
        )?;
        assert!(!is_primary_source_change(&modified_generated));

        let mut binary_source = make(None, Some("src/lib.rs"), FileStatus::Added)?;
        binary_source.is_binary = true;
        assert!(!is_primary_source_change(&binary_source));

        let mut hunkless_source =
            make(Some("src/lib.rs"), Some("src/lib.rs"), FileStatus::Modified)?;
        hunkless_source.hunks.clear();
        assert!(!is_primary_source_change(&hunkless_source));
        Ok(())
    }

    #[test]
    fn extracts_conditional_guards_cleanups_and_resets_without_boilerplate() -> Result<()> {
        let make_add = |lines: &[&str]| -> Result<Hunk> {
            let mut added = Vec::new();
            for (idx, &content) in lines.iter().enumerate() {
                let ln = u32::try_from(idx + 1).unwrap_or(1);
                added.push(DiffLine {
                    line_number: LineNumber::new(ln)?,
                    kind: DiffLineKind::Added,
                    content: content.to_owned(),
                });
            }
            Ok(Hunk {
                old_start: 10,
                old_count: 0,
                new_start: 11,
                new_count: u32::try_from(lines.len()).unwrap_or(0),
                deleted: Vec::new(),
                added,
            })
        };

        let guard_hunk = make_add(&[
            "    if (pfl->blk_offset != -1",
            "        && pfl->blk_offset >= size) {",
            "        error_setg(errp, \"bad offset\");",
            "        return -EINVAL;",
            "    }",
        ])?;
        let guards = extract_added_guards(&guard_hunk, Some(Language::C));
        let first = guards
            .first()
            .ok_or_else(|| crate::error::CauseError::ParseError {
                context: "test",
                detail: "expected conditional guard".to_owned(),
            })?;
        assert!(first.is_conditional_guard);
        assert!(first.has_member_access);
        assert_eq!(
            first.operand_tokens.first().map(String::as_str),
            Some("blk_offset")
        );
        assert!(!first.operand_tokens.contains(&"errp".to_owned()));
        assert!(!first.operand_tokens.contains(&"EINVAL".to_owned()));

        let cleanup_hunk = make_add(&["    fmb_timer_free(pbdev);"])?;
        let cleanups = extract_added_guards(&cleanup_hunk, Some(Language::C));
        let c0 = cleanups
            .first()
            .ok_or_else(|| crate::error::CauseError::ParseError {
                context: "test",
                detail: "expected cleanup guard".to_owned(),
            })?;
        assert!(!c0.is_conditional_guard);
        assert_eq!(c0.primary_callee.as_deref(), Some("fmb_timer_free"));
        assert!(c0.operand_tokens.contains(&"pbdev".to_owned()));

        let reset_hunk = make_add(&["    entry->irq_ranges = NULL;"])?;
        let resets = extract_added_guards(&reset_hunk, Some(Language::C));
        let r0 = resets
            .first()
            .ok_or_else(|| crate::error::CauseError::ParseError {
                context: "test",
                detail: "expected reset guard".to_owned(),
            })?;
        assert!(!r0.is_conditional_guard);
        assert!(r0.has_member_access);
        assert_eq!(
            r0.operand_tokens.first().map(String::as_str),
            Some("irq_ranges")
        );
        Ok(())
    }
}
