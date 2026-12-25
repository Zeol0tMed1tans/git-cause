//! Multi-language tree-sitter symbol extraction and AST cosmetic-equivalence checks.

use std::collections::HashMap;

use tree_sitter::{Node, Parser, Tree};

use crate::error::{CauseError, Result};
use crate::types::{Language, LineNumber, LineRange, RepoPath, SymbolInfo, SymbolKind};

/// Cached tree-sitter parse result for one `(commit, path)` blob so AST queries
/// and symbol lookups never re-parse the same source file.
pub struct ParsedFile {
    source: Vec<u8>,
    lang: Language,
    tree: Tree,
    symbols: Vec<SymbolInfo>,
}

impl ParsedFile {
    /// Parses `source` for `path`, disambiguating `.h` headers with an optional
    /// cached language hint so each grammar parses at most once.
    ///
    /// Returns `Ok(None)` when the file extension is unsupported.
    ///
    /// # Errors
    ///
    /// Returns [`CauseError::TreeSitterLanguageError`] if parser initialization or
    /// parsing fails.
    pub fn parse(
        path: &RepoPath,
        source: Vec<u8>,
        lang_hint: Option<Language>,
    ) -> Result<Option<Self>> {
        let Some(base) = Language::from_path(path) else {
            return Ok(None);
        };
        let is_dot_h = base == Language::C
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("h"));
        let (lang, tree) = if is_dot_h {
            let initial = match lang_hint {
                Some(Language::Cpp) => Language::Cpp,
                _ => Language::C,
            };
            let first_tree = parse_source(&source, initial)?;
            if first_tree.root_node().has_error() {
                let alt = if initial == Language::C {
                    Language::Cpp
                } else {
                    Language::C
                };
                match parse_source(&source, alt) {
                    Ok(alt_tree) if !alt_tree.root_node().has_error() => (alt, alt_tree),
                    _ => (initial, first_tree),
                }
            } else {
                (initial, first_tree)
            }
        } else {
            (base, parse_source(&source, base)?)
        };

        let mut symbols = Vec::new();
        let mut scope: Vec<String> = Vec::new();
        collect_symbols(tree.root_node(), &source, lang, &mut scope, &mut symbols);
        symbols.sort_by(|a, b| {
            a.span
                .start()
                .cmp(&b.span.start())
                .then_with(|| b.span.end().cmp(&a.span.end()))
                .then_with(|| a.qualified_name.cmp(&b.qualified_name))
        });

        Ok(Some(Self {
            source,
            lang,
            tree,
            symbols,
        }))
    }

    /// Returns the resolved tree-sitter [`Language`].
    #[must_use]
    pub const fn language(&self) -> Language {
        self.lang
    }

    /// Returns the raw source bytes.
    #[must_use]
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// Returns pre-extracted symbols sorted by `(span.start asc, span.end desc)`.
    #[must_use]
    pub fn symbols(&self) -> &[SymbolInfo] {
        &self.symbols
    }

    /// Returns `true` when the syntax tree contains parse errors.
    #[must_use]
    pub fn has_error(&self) -> bool {
        self.tree.root_node().has_error()
    }

    /// Finds a symbol by exact `qualified_name`, falling back to a unique `name` match.
    #[must_use]
    pub fn find_symbol(&self, qualified_name: &str, name: &str) -> Option<&SymbolInfo> {
        if let Some(exact) = self
            .symbols
            .iter()
            .find(|sym| sym.qualified_name == qualified_name)
        {
            return Some(exact);
        }
        let mut name_matches = self.symbols.iter().filter(|sym| sym.name == name);
        let first = name_matches.next()?;
        if name_matches.next().is_some() {
            return None;
        }
        Some(first)
    }

    /// Builds the canonical structural token stream for this file.
    #[must_use]
    pub(crate) fn canonical_events(&self) -> Vec<AstEvent<'_>> {
        canonical_ast_events(self.tree.root_node(), &self.source, self.lang)
    }

    /// Returns `true` when tree-sitter could not parse this file cleanly.
    #[must_use]
    pub(crate) fn has_parse_error(&self) -> bool {
        self.tree.root_node().has_error()
    }

    /// Returns `true` when `self` and `other` differ only in formatting or comments.
    ///
    /// # Errors
    ///
    /// Propagates tree-sitter errors if a `.h` language mismatch requires reparsing.
    pub fn is_ast_cosmetic_equivalent(&self, other: &Self) -> Result<bool> {
        if self.source == other.source {
            return Ok(true);
        }
        if self.lang != other.lang {
            return is_ast_cosmetic_equivalent(&self.source, &other.source, other.lang);
        }
        if self.tree.root_node().has_error() || other.tree.root_node().has_error() {
            return Ok(whitespace_only_equivalent(&self.source, &other.source));
        }
        let events_before = canonical_ast_events(self.tree.root_node(), &self.source, self.lang);
        let events_after = canonical_ast_events(other.tree.root_node(), &other.source, other.lang);
        Ok(events_before == events_after)
    }

    /// Returns `true` when `symbol` exists in both parsed files with identical semantic AST events.
    ///
    /// # Errors
    ///
    /// Propagates tree-sitter errors if a `.h` language mismatch requires reparsing.
    pub fn is_symbol_cosmetic_equivalent(&self, other: &Self, symbol: &SymbolInfo) -> Result<bool> {
        if self.lang != other.lang {
            return is_symbol_cosmetic_equivalent(&self.source, &other.source, other.lang, symbol);
        }
        if self.tree.root_node().has_error() || other.tree.root_node().has_error() {
            let sym_before = self.find_symbol(&symbol.qualified_name, &symbol.name);
            let sym_after = other.find_symbol(&symbol.qualified_name, &symbol.name);
            return match (sym_before, sym_after) {
                (Some(sb), Some(sa)) => Ok(whitespace_only_equivalent(
                    slice_lines(&self.source, sb.span),
                    slice_lines(&other.source, sa.span),
                )),
                _ => Ok(false),
            };
        }
        let node_before = find_symbol_node(
            self.tree.root_node(),
            &self.source,
            self.lang,
            &symbol.qualified_name,
            &symbol.name,
        );
        let node_after = find_symbol_node(
            other.tree.root_node(),
            &other.source,
            other.lang,
            &symbol.qualified_name,
            &symbol.name,
        );
        match (node_before, node_after) {
            (Some(nb), Some(na)) => Ok(symbol_ast_events(nb, &self.source, self.lang)
                == symbol_ast_events(na, &other.source, other.lang)),
            _ => Ok(false),
        }
    }

    /// Returns `true` when `other` is `self` with identifier tokens consistently renamed
    /// one-to-one (a mechanical rename sweep), ignoring comments and formatting.
    ///
    /// Such a change cannot alter program behavior, so blame and symbol history may be
    /// peeled through it exactly like a formatting-only commit. The check is deliberately
    /// strict: token shape must be identical, every differing leaf must be an identifier,
    /// the substitution must be a bijection that renames *all* occurrences of each renamed
    /// token (no merges or splits), and permutation cycles are rejected.
    #[must_use]
    pub fn is_rename_only_equivalent(&self, other: &Self) -> bool {
        if self.lang != other.lang || self.source == other.source {
            return false;
        }
        // Parse errors do not invalidate the comparison: every token is still emitted as a
        // leaf, so an identical token shape with a consistent identifier bijection remains
        // sound even when tree-sitter recovers from errors differently in each revision.
        events_are_rename_only(&self.canonical_events(), &other.canonical_events())
    }

    /// Maps `after_range` in `after` back to its corresponding line range in `self`
    /// across cosmetic formatting sweeps without reparsing either file.
    ///
    /// # Errors
    ///
    /// Propagates tree-sitter errors if a `.h` language mismatch requires reparsing.
    pub fn map_cosmetic_line_range(
        &self,
        after: &Self,
        after_range: LineRange,
    ) -> Result<Option<LineRange>> {
        if self.lang != after.lang {
            return map_cosmetic_line_range(&self.source, &after.source, after.lang, after_range);
        }
        let Some(before_lines) = count_source_lines(&self.source) else {
            return Ok(None);
        };
        if self.tree.root_node().has_error() || after.tree.root_node().has_error() {
            return Ok(Some(clamp_range_to_file(after_range, before_lines)));
        }
        map_range_from_trees(
            self.tree.root_node(),
            &self.source,
            after.tree.root_node(),
            &after.source,
            self.lang,
            after_range,
            before_lines,
        )
    }
}

/// Resolves the tree-sitter [`Language`] for `path`, disambiguating `.h` headers
/// by trying C first and switching to C++ only when C has syntax errors and C++ parses cleanly.
#[must_use]
pub fn resolve_language(path: &RepoPath, source: &[u8]) -> Option<Language> {
    let base = Language::from_path(path)?;
    if base == Language::C
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("h"))
    {
        let c_has_error =
            parse_source(source, Language::C).is_ok_and(|t| t.root_node().has_error());
        if c_has_error
            && parse_source(source, Language::Cpp).is_ok_and(|t| !t.root_node().has_error())
        {
            return Some(Language::Cpp);
        }
    }
    Some(base)
}

/// Extracts structural symbols from `source` sorted by `(span.start asc, span.end desc)`.
///
/// # Errors
///
/// Returns [`CauseError::TreeSitterLanguageError`] if the grammar cannot be initialized
/// or tree-sitter fails to produce a syntax tree.
pub fn extract_symbols(source: &[u8], lang: Language) -> Result<Vec<SymbolInfo>> {
    let tree = parse_source(source, lang)?;
    let mut symbols = Vec::new();
    let mut scope: Vec<String> = Vec::new();
    collect_symbols(tree.root_node(), source, lang, &mut scope, &mut symbols);
    symbols.sort_by(|a, b| {
        a.span
            .start()
            .cmp(&b.span.start())
            .then_with(|| b.span.end().cmp(&a.span.end()))
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
    });
    Ok(symbols)
}

/// Returns the innermost symbol whose span encloses `line` from a pre-extracted slice.
///
/// Callable symbols (`Function`, `Method`, `Macro`) are preferred over enclosing
/// containers when spans tie.
#[must_use]
pub fn enclosing_symbol_in(symbols: &[SymbolInfo], line: LineNumber) -> Option<SymbolInfo> {
    symbols
        .iter()
        .filter(|sym| sym.span.contains(line))
        .min_by_key(|sym| {
            let callable_rank = u8::from(!sym.kind.is_callable());
            (sym.span.len(), callable_rank, sym.span.start().get())
        })
        .cloned()
}

/// Returns the innermost symbol whose span encloses `line`.
///
/// Callable symbols (`Function`, `Method`, `Macro`) are preferred over enclosing
/// containers when spans tie.
///
/// # Errors
///
/// Propagates tree-sitter parsing errors from [`extract_symbols`].
pub fn enclosing_symbol(
    source: &[u8],
    lang: Language,
    line: LineNumber,
) -> Result<Option<SymbolInfo>> {
    let symbols = extract_symbols(source, lang)?;
    Ok(enclosing_symbol_in(&symbols, line))
}

/// Returns the smallest symbol whose span encloses the full spans of both `first` and `second`
/// from a pre-extracted slice.
///
/// Useful when an insertion sits between two sibling symbols: the common container
/// (e.g. an `impl` block or class) is the enclosing scope, while two top-level siblings
/// have no common enclosing symbol.
#[must_use]
pub fn common_enclosing_symbol_in(
    symbols: &[SymbolInfo],
    first: &SymbolInfo,
    second: &SymbolInfo,
) -> Option<SymbolInfo> {
    symbols
        .iter()
        .filter(|sym| {
            sym.span.contains(first.span.start())
                && sym.span.contains(first.span.end())
                && sym.span.contains(second.span.start())
                && sym.span.contains(second.span.end())
        })
        .min_by_key(|sym| {
            let callable_rank = u8::from(!sym.kind.is_callable());
            (sym.span.len(), callable_rank, sym.span.start().get())
        })
        .cloned()
}

/// Returns the smallest symbol whose span encloses the full spans of both `first` and `second`.
///
/// Useful when an insertion sits between two sibling symbols: the common container
/// (e.g. an `impl` block or class) is the enclosing scope, while two top-level siblings
/// have no common enclosing symbol.
///
/// # Errors
///
/// Propagates tree-sitter parsing errors from [`extract_symbols`].
pub fn common_enclosing_symbol(
    source: &[u8],
    lang: Language,
    first: &SymbolInfo,
    second: &SymbolInfo,
) -> Result<Option<SymbolInfo>> {
    let symbols = extract_symbols(source, lang)?;
    Ok(common_enclosing_symbol_in(&symbols, first, second))
}

/// Finds a symbol in `source` by exact `qualified_name`, falling back to a unique `name` match.
///
/// # Errors
///
/// Propagates tree-sitter parsing errors from [`extract_symbols`].
pub fn find_symbol_by_name(
    source: &[u8],
    lang: Language,
    qualified_name: &str,
    name: &str,
) -> Result<Option<SymbolInfo>> {
    let symbols = extract_symbols(source, lang)?;
    if let Some(exact) = symbols
        .iter()
        .find(|sym| sym.qualified_name == qualified_name)
    {
        return Ok(Some(exact.clone()));
    }
    let mut name_matches = symbols.into_iter().filter(|sym| sym.name == name);
    let first = name_matches.next();
    if name_matches.next().is_some() {
        return Ok(None);
    }
    Ok(first)
}

/// Returns `true` when `before` and `after` differ only in whitespace or comments.
///
/// If either tree contains syntax errors (`has_error()`), falls back conservatively
/// to whitespace-only token equality so broken parses never hide real logic changes.
///
/// # Errors
///
/// Returns [`CauseError::TreeSitterLanguageError`] if grammar initialization or parsing fails.
pub fn is_ast_cosmetic_equivalent(before: &[u8], after: &[u8], lang: Language) -> Result<bool> {
    if before == after {
        return Ok(true);
    }
    let tree_before = parse_source(before, lang)?;
    let tree_after = parse_source(after, lang)?;
    if tree_before.root_node().has_error() || tree_after.root_node().has_error() {
        return Ok(whitespace_only_equivalent(before, after));
    }
    let events_before = canonical_ast_events(tree_before.root_node(), before, lang);
    let events_after = canonical_ast_events(tree_after.root_node(), after, lang);
    Ok(events_before == events_after)
}

/// Maps a line range in `after` back to its corresponding line range in `before`
/// when both revisions are AST-cosmetic-equivalent (e.g. across formatting sweeps
/// that wrap or unwrap lines).
///
/// Falls back to clamping `after_range` to `before`'s line count if parsing fails
/// or the token streams cannot be aligned 1-to-1.
///
/// # Errors
///
/// Returns [`CauseError::TreeSitterLanguageError`] if grammar initialization or parsing fails.
pub fn map_cosmetic_line_range(
    before: &[u8],
    after: &[u8],
    lang: Language,
    after_range: LineRange,
) -> Result<Option<LineRange>> {
    let Some(before_lines) = count_source_lines(before) else {
        return Ok(None);
    };
    let tree_before = parse_source(before, lang)?;
    let tree_after = parse_source(after, lang)?;
    if tree_before.root_node().has_error() || tree_after.root_node().has_error() {
        return Ok(Some(clamp_range_to_file(after_range, before_lines)));
    }
    map_range_from_trees(
        tree_before.root_node(),
        before,
        tree_after.root_node(),
        after,
        lang,
        after_range,
        before_lines,
    )
}

fn map_range_from_trees(
    before_root: Node<'_>,
    before: &[u8],
    after_root: Node<'_>,
    after: &[u8],
    lang: Language,
    after_range: LineRange,
    before_lines: std::num::NonZeroU32,
) -> Result<Option<LineRange>> {
    let before_tokens = semantic_tokens_with_lines(before_root, before, lang);
    let after_tokens = semantic_tokens_with_lines(after_root, after, lang);
    if before_tokens.len() != after_tokens.len() || before_tokens.is_empty() {
        return Ok(Some(clamp_range_to_file(after_range, before_lines)));
    }

    let mut matched_indices: Vec<usize> = after_tokens
        .iter()
        .enumerate()
        .filter(|(_, tok)| after_range.contains(tok.line))
        .map(|(idx, _)| idx)
        .collect();

    if matched_indices.is_empty() {
        // Range landed on a comment, blank line, or stripped grouping paren; pick nearest token.
        let target = after_range.start().get();
        if let Some((nearest_idx, _)) = after_tokens
            .iter()
            .enumerate()
            .min_by_key(|(_, tok)| tok.line.get().abs_diff(target))
        {
            matched_indices.push(nearest_idx);
        }
    }

    let mut min_line: Option<LineNumber> = None;
    let mut max_line: Option<LineNumber> = None;
    for idx in matched_indices {
        if let Some(btok) = before_tokens.get(idx) {
            min_line = Some(min_line.map_or(btok.line, |cur| cur.min(btok.line)));
            max_line = Some(max_line.map_or(btok.line, |cur| cur.max(btok.line)));
        }
    }

    match (min_line, max_line) {
        (Some(start), Some(end)) => Ok(Some(LineRange::new(start, end)?)),
        _ => Ok(Some(clamp_range_to_file(after_range, before_lines))),
    }
}

/// Returns `true` when the named symbol exists in both `before` and `after` and its
/// semantic AST token stream (excluding comments and whitespace) is unchanged.
///
/// Returns `Ok(false)` if the symbol is missing from either revision.
///
/// # Errors
///
/// Returns [`CauseError::TreeSitterLanguageError`] if grammar initialization or parsing fails.
pub fn is_symbol_cosmetic_equivalent(
    before: &[u8],
    after: &[u8],
    lang: Language,
    symbol: &SymbolInfo,
) -> Result<bool> {
    let tree_before = parse_source(before, lang)?;
    let tree_after = parse_source(after, lang)?;
    if tree_before.root_node().has_error() || tree_after.root_node().has_error() {
        let sym_before = find_symbol_by_name(before, lang, &symbol.qualified_name, &symbol.name)?;
        let sym_after = find_symbol_by_name(after, lang, &symbol.qualified_name, &symbol.name)?;
        return match (sym_before, sym_after) {
            (Some(sb), Some(sa)) => Ok(whitespace_only_equivalent(
                slice_lines(before, sb.span),
                slice_lines(after, sa.span),
            )),
            _ => Ok(false),
        };
    }

    let node_before = find_symbol_node(
        tree_before.root_node(),
        before,
        lang,
        &symbol.qualified_name,
        &symbol.name,
    );
    let node_after = find_symbol_node(
        tree_after.root_node(),
        after,
        lang,
        &symbol.qualified_name,
        &symbol.name,
    );
    match (node_before, node_after) {
        (Some(nb), Some(na)) => {
            Ok(symbol_ast_events(nb, before, lang) == symbol_ast_events(na, after, lang))
        }
        _ => Ok(false),
    }
}

/// Returns `true` if a single diff line is empty, whitespace-only, or purely a comment.
#[must_use]
pub fn is_line_cosmetic_only(line: &str, lang: Option<Language>) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    match lang {
        Some(Language::Python) => trimmed.starts_with('#'),
        Some(
            Language::Rust
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Go
            | Language::C
            | Language::Cpp
            | Language::Java
            | Language::CSharp,
        ) => is_c_style_comment_line(trimmed),
        None => {
            trimmed.starts_with("//")
                || (trimmed.starts_with('#') && !is_preprocessor_or_shebang(trimmed))
                || is_c_style_comment_line(trimmed)
        }
    }
}

/// Identifies C/autoconf preprocessor directives and shebang lines so they are
/// never misclassified as `#` comments when language is unknown (e.g. `configure`).
///
/// A `#` followed by whitespace (e.g. `# shell comment`) is a shell/Makefile comment,
/// not a preprocessor directive.
fn is_preprocessor_or_shebang(trimmed: &str) -> bool {
    if trimmed.starts_with("#!") {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix('#') else {
        return false;
    };
    let directive = rest
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    matches!(
        directive,
        "define"
            | "undef"
            | "include"
            | "include_next"
            | "import"
            | "if"
            | "ifdef"
            | "ifndef"
            | "elif"
            | "else"
            | "endif"
            | "pragma"
            | "error"
            | "warning"
            | "line"
    )
}

/// Detects comment-only lines for C-style block/line comments without misclassifying
/// Rust dereference lines such as `*ptr = 0;` as block-comment continuations.
fn is_c_style_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed == "*"
        || trimmed.starts_with("* ")
        || trimmed.starts_with("*\t")
        || trimmed.starts_with("*/")
}

fn parse_source(source: &[u8], lang: Language) -> Result<Tree> {
    let mut parser = Parser::new();
    let ts_lang = match lang {
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::Go => tree_sitter_go::LANGUAGE.into(),
        Language::C => tree_sitter_c::LANGUAGE.into(),
        Language::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Language::Java => tree_sitter_java::LANGUAGE.into(),
        Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
    };
    parser
        .set_language(&ts_lang)
        .map_err(|err| CauseError::TreeSitterLanguageError {
            language: lang.as_str(),
            detail: err.to_string(),
        })?;
    parser
        .parse(source, None)
        .ok_or_else(|| CauseError::TreeSitterLanguageError {
            language: lang.as_str(),
            detail: "parser returned no syntax tree".to_owned(),
        })
}

fn collect_symbols(
    node: Node<'_>,
    source: &[u8],
    lang: Language,
    scope: &mut Vec<String>,
    out: &mut Vec<SymbolInfo>,
) {
    let classified = classify_node(node, source, lang, scope);
    let pushed_scope = if let Some((kind, name, qualified_name, push_to_scope)) = classified {
        if let Some(span) = symbol_line_range(node, lang) {
            out.push(SymbolInfo {
                kind,
                name: name.clone(),
                qualified_name,
                span,
            });
        }
        if push_to_scope {
            scope.push(name);
            true
        } else {
            false
        }
    } else {
        false
    };

    let scope_len_before = scope.len();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if lang == Language::CSharp
            && node.kind() == "compilation_unit"
            && child.kind() == "file_scoped_namespace_declaration"
            && let Some(ns_name) = csharp_namespace_name(child, source)
        {
            if let Some(decl_span) = node_line_range(child) {
                // A file-scoped namespace governs the rest of the file, not just its declaration line.
                let end = node_line_range(node)
                    .map_or_else(|| decl_span.end(), |unit| unit.end().max(decl_span.end()));
                if let Ok(span) = LineRange::new(decl_span.start(), end) {
                    let qualified = qualify(scope, &ns_name, lang);
                    out.push(SymbolInfo {
                        kind: SymbolKind::Module,
                        name: ns_name.clone(),
                        qualified_name: qualified,
                        span,
                    });
                }
            }
            scope.push(ns_name);
            continue;
        }
        collect_symbols(child, source, lang, scope, out);
    }
    scope.truncate(scope_len_before);

    if pushed_scope {
        let _ = scope.pop();
    }
}

fn symbol_ast_node(node: Node<'_>, lang: Language) -> Node<'_> {
    let mut cur = node;
    if lang == Language::Cpp {
        while let Some(parent) = cur.parent() {
            if parent.kind() == "template_declaration" {
                cur = parent;
            } else {
                break;
            }
        }
    }
    cur
}

fn symbol_line_range(node: Node<'_>, lang: Language) -> Option<LineRange> {
    node_line_range(symbol_ast_node(node, lang))
}

fn find_symbol_node<'a>(
    root: Node<'a>,
    source: &[u8],
    lang: Language,
    qualified_name: &str,
    name: &str,
) -> Option<Node<'a>> {
    let mut scope = Vec::new();
    let mut exact = None;
    let mut name_matches = Vec::new();
    search_symbol_node(
        root,
        source,
        lang,
        &mut scope,
        qualified_name,
        name,
        &mut exact,
        &mut name_matches,
    );
    if exact.is_some() {
        return exact;
    }
    if name_matches.len() == 1 {
        name_matches.into_iter().next()
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn search_symbol_node<'a>(
    node: Node<'a>,
    source: &[u8],
    lang: Language,
    scope: &mut Vec<String>,
    target_qualified: &str,
    target_name: &str,
    exact: &mut Option<Node<'a>>,
    name_matches: &mut Vec<Node<'a>>,
) {
    if exact.is_some() {
        return;
    }
    let pushed = if let Some((_, sym_name, sym_qualified, push_to_scope)) =
        classify_node(node, source, lang, scope)
    {
        if sym_qualified == target_qualified {
            *exact = Some(node);
            return;
        }
        if sym_name == target_name {
            name_matches.push(node);
        }
        if push_to_scope {
            scope.push(sym_name);
            true
        } else {
            false
        }
    } else {
        false
    };

    let scope_len_before = scope.len();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if lang == Language::CSharp
            && node.kind() == "compilation_unit"
            && child.kind() == "file_scoped_namespace_declaration"
            && let Some(ns_name) = csharp_namespace_name(child, source)
        {
            let ns_qualified = qualify(scope, &ns_name, lang);
            if ns_qualified == target_qualified {
                *exact = Some(child);
                scope.truncate(scope_len_before);
                if pushed {
                    let _ = scope.pop();
                }
                return;
            }
            if ns_name == target_name {
                name_matches.push(child);
            }
            scope.push(ns_name);
            continue;
        }
        search_symbol_node(
            child,
            source,
            lang,
            scope,
            target_qualified,
            target_name,
            exact,
            name_matches,
        );
        if exact.is_some() {
            break;
        }
    }
    scope.truncate(scope_len_before);

    if pushed {
        let _ = scope.pop();
    }
}

const fn scope_separator(lang: Language) -> &'static str {
    match lang {
        Language::Rust | Language::Cpp => "::",
        Language::Python
        | Language::TypeScript
        | Language::Tsx
        | Language::JavaScript
        | Language::Go
        | Language::C
        | Language::Java
        | Language::CSharp => ".",
    }
}

fn qualify(scope: &[String], name: &str, lang: Language) -> String {
    if scope.is_empty() {
        name.to_owned()
    } else {
        format!(
            "{}{}{}",
            scope.join(scope_separator(lang)),
            scope_separator(lang),
            name
        )
    }
}

/// Returns `(kind, name, qualified_name, push_to_scope)`.
fn classify_node(
    node: Node<'_>,
    source: &[u8],
    lang: Language,
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    let kind = node.kind();
    match lang {
        Language::Rust => classify_rust(node, kind, source, scope),
        Language::Python => classify_python(node, kind, source, scope),
        Language::TypeScript | Language::Tsx | Language::JavaScript => {
            classify_js_ts(node, kind, source, scope, lang)
        }
        Language::Go => classify_go(node, kind, source, scope),
        Language::C => classify_c(node, kind, source, scope),
        Language::Cpp => classify_cpp(node, kind, source, scope),
        Language::Java => classify_java(node, kind, source, scope),
        Language::CSharp => classify_csharp(node, kind, source, scope),
    }
}

fn classify_rust(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "function_item" => {
            let name = field_text(node, "name", source)?;
            let sym_kind = if scope.is_empty() {
                SymbolKind::Function
            } else {
                SymbolKind::Method
            };
            let qualified = qualify(scope, &name, Language::Rust);
            Some((sym_kind, name, qualified, false))
        }
        "struct_item" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Struct, name, qualified, true))
        }
        "enum_item" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Enum, name, qualified, true))
        }
        "trait_item" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Trait, name, qualified, true))
        }
        "mod_item" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Module, name, qualified, true))
        }
        "macro_definition" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Macro, name, qualified, false))
        }
        "impl_item" => {
            let type_node = node.child_by_field_name("type")?;
            let raw = node_text(type_node, source)?;
            let name = simplify_type_name(raw);
            let qualified = qualify(scope, &name, Language::Rust);
            Some((SymbolKind::Impl, name, qualified, true))
        }
        _ => None,
    }
}

fn classify_python(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "class_definition" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Python);
            Some((SymbolKind::Class, name, qualified, true))
        }
        "function_definition" => {
            let name = field_text(node, "name", source)?;
            let sym_kind = if scope.is_empty() {
                SymbolKind::Function
            } else {
                SymbolKind::Method
            };
            let qualified = qualify(scope, &name, Language::Python);
            Some((sym_kind, name, qualified, false))
        }
        _ => None,
    }
}

fn classify_js_ts(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
    lang: Language,
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "class_declaration" | "abstract_class_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, lang);
            Some((SymbolKind::Class, name, qualified, true))
        }
        "interface_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, lang);
            Some((SymbolKind::Interface, name, qualified, true))
        }
        "function_declaration" | "generator_function_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, lang);
            Some((SymbolKind::Function, name, qualified, false))
        }
        "method_definition" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, lang);
            Some((SymbolKind::Method, name, qualified, false))
        }
        "variable_declarator" => {
            let value = node.child_by_field_name("value")?;
            if matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            ) {
                let name = field_text(node, "name", source)?;
                let qualified = qualify(scope, &name, lang);
                Some((SymbolKind::Function, name, qualified, false))
            } else {
                None
            }
        }
        "call_expression" => classify_js_ts_test_call(node, source, scope, lang),
        _ => None,
    }
}

fn classify_js_ts_test_call(
    node: Node<'_>,
    source: &[u8],
    scope: &[String],
    lang: Language,
) -> Option<(SymbolKind, String, String, bool)> {
    let func = node.child_by_field_name("function")?;
    let callee = match func.kind() {
        "identifier" => node_text(func, source)?,
        "member_expression" => {
            let prop = func.child_by_field_name("property")?;
            let prop_text = node_text(prop, source)?;
            if !matches!(prop_text, "only" | "skip") {
                return None;
            }
            let obj = func.child_by_field_name("object")?;
            if obj.kind() != "identifier" {
                return None;
            }
            node_text(obj, source)?
        }
        _ => return None,
    };
    let (sym_kind, push_to_scope) = match callee {
        "describe" | "suite" | "context" => (SymbolKind::Module, true),
        "it" | "test" | "asyncTest" => (SymbolKind::Function, false),
        _ => return None,
    };
    let args = node.child_by_field_name("arguments")?;
    let mut label: Option<String> = None;
    let mut has_callback = false;
    let mut cursor = args.walk();
    for child in args.children(&mut cursor) {
        if label.is_none() && is_plain_js_label_node(child) {
            if let Some(raw) = node_text(child, source) {
                let cleaned = clean_js_test_label(raw);
                if !cleaned.is_empty() {
                    label = Some(cleaned);
                }
            }
        } else if matches!(child.kind(), "arrow_function" | "function_expression") {
            has_callback = true;
        }
    }
    if !has_callback {
        return None;
    }
    let label = label?;
    let name = format!("{callee}:{label}");
    let qualified = qualify(scope, &name, lang);
    Some((sym_kind, name, qualified, push_to_scope))
}

fn is_plain_js_label_node(node: Node<'_>) -> bool {
    if node.kind() == "string" {
        return true;
    }
    if node.kind() == "template_string" {
        let mut cursor = node.walk();
        return !node
            .children(&mut cursor)
            .any(|c| c.kind() == "template_substitution");
    }
    false
}

fn clean_js_test_label(raw: &str) -> String {
    let trimmed = raw.trim();
    let unwrapped = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .or_else(|| trimmed.strip_prefix('`').and_then(|s| s.strip_suffix('`')))
        .unwrap_or(trimmed);
    let collapsed = unwrapped.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_label(&collapsed, 48)
}

fn truncate_label(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = text.get(..end).unwrap_or("");
    format!("{prefix}...")
}

fn classify_go(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "function_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::Go);
            Some((SymbolKind::Function, name, qualified, false))
        }
        "method_declaration" => {
            let name = field_text(node, "name", source)?;
            let receiver = go_receiver_type(node, source);
            let qualified = receiver.map_or_else(
                || qualify(scope, &name, Language::Go),
                |recv| format!("{recv}.{name}"),
            );
            Some((SymbolKind::Method, name, qualified, false))
        }
        "type_spec" => {
            let name = field_text(node, "name", source)?;
            let type_node = node.child_by_field_name("type");
            let sym_kind = match type_node.map(|n| n.kind()) {
                Some("interface_type") => SymbolKind::Interface,
                _ => SymbolKind::Struct,
            };
            let qualified = qualify(scope, &name, Language::Go);
            Some((sym_kind, name, qualified, false))
        }
        _ => None,
    }
}

fn go_receiver_type(method_node: Node<'_>, source: &[u8]) -> Option<String> {
    let receiver = method_node.child_by_field_name("receiver")?;
    let mut cursor = receiver.walk();
    for param in receiver.children(&mut cursor) {
        if param.kind() == "parameter_declaration"
            && let Some(type_node) = param.child_by_field_name("type")
        {
            let raw = node_text(type_node, source)?;
            return Some(simplify_type_name(raw));
        }
    }
    None
}

fn classify_c(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "function_definition" => {
            let decl = node.child_by_field_name("declarator")?;
            let name = c_declarator_name(decl, source)?;
            let qualified = qualify(scope, &name, Language::C);
            Some((SymbolKind::Function, name, qualified, false))
        }
        "struct_specifier" => {
            // Only emit definitions with bodies, not forward references.
            let _body = node.child_by_field_name("body")?;
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::C);
            Some((SymbolKind::Struct, name, qualified, true))
        }
        "enum_specifier" => {
            let _body = node.child_by_field_name("body")?;
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::C);
            Some((SymbolKind::Enum, name, qualified, false))
        }
        _ => None,
    }
}

fn classify_cpp(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "namespace_definition" => {
            let raw = field_text(node, "name", source).or_else(|| {
                let mut cursor = node.walk();
                node.children(&mut cursor)
                    .find(|c| {
                        matches!(
                            c.kind(),
                            "namespace_identifier" | "nested_namespace_specifier"
                        )
                    })
                    .and_then(|c| node_text(c, source).map(str::to_owned))
            })?;
            let name = raw.trim().to_owned();
            if name.is_empty() {
                return None;
            }
            let qualified = qualify(scope, &name, Language::Cpp);
            Some((SymbolKind::Module, name, qualified, true))
        }
        "class_specifier" | "struct_specifier" => {
            let _body = node.child_by_field_name("body")?;
            let raw = field_text(node, "name", source)?;
            let name = simplify_cpp_qualified_name(&raw);
            let sym_kind = if kind == "class_specifier" {
                SymbolKind::Class
            } else {
                SymbolKind::Struct
            };
            let qualified = qualify(scope, &name, Language::Cpp);
            Some((sym_kind, name, qualified, true))
        }
        "enum_specifier" => {
            let _body = node.child_by_field_name("body")?;
            let raw = field_text(node, "name", source)?;
            let name = simplify_cpp_qualified_name(&raw);
            let qualified = qualify(scope, &name, Language::Cpp);
            Some((SymbolKind::Enum, name, qualified, false))
        }
        "function_definition" => {
            let decl = node.child_by_field_name("declarator")?;
            let (raw_name, is_qualified) = cpp_declarator_name(decl, source)?;
            let clean = simplify_cpp_qualified_name(&raw_name);
            let short_name = clean.rsplit("::").next().unwrap_or(&clean).to_owned();
            let sym_kind = if is_qualified || cpp_function_in_class_body(node) {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            };
            let qualified = qualify(scope, &clean, Language::Cpp);
            Some((sym_kind, short_name, qualified, false))
        }
        _ => None,
    }
}

/// Returns `true` when `node` is lexically inside a class/struct body (not merely a namespace).
fn cpp_function_in_class_body(node: Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "field_declaration_list" => return true,
            "namespace_definition" | "translation_unit" => return false,
            _ => {}
        }
        current = parent.parent();
    }
    false
}

fn cpp_declarator_name(node: Node<'_>, source: &[u8]) -> Option<(String, bool)> {
    match node.kind() {
        "qualified_identifier" => node_text(node, source).map(|t| (t.trim().to_owned(), true)),
        "identifier" | "field_identifier" | "destructor_name" | "operator_name" => {
            node_text(node, source).map(|t| (t.trim().to_owned(), false))
        }
        _ => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return cpp_declarator_name(inner, source);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(found) = cpp_declarator_name(child, source) {
                    return Some(found);
                }
            }
            None
        }
    }
}

fn simplify_cpp_qualified_name(raw: &str) -> String {
    raw.split("::")
        .map(simplify_type_name)
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("::")
}

fn classify_java(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    let (sym_kind, push_to_scope) = match kind {
        "class_declaration" | "record_declaration" => (SymbolKind::Class, true),
        "interface_declaration" | "annotation_type_declaration" => (SymbolKind::Interface, true),
        "enum_declaration" => (SymbolKind::Enum, true),
        "method_declaration" | "constructor_declaration" | "compact_constructor_declaration" => {
            (SymbolKind::Method, false)
        }
        _ => return None,
    };
    let name = field_text(node, "name", source)?;
    let qualified = qualify(scope, &name, Language::Java);
    Some((sym_kind, name, qualified, push_to_scope))
}

fn classify_csharp(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    scope: &[String],
) -> Option<(SymbolKind, String, String, bool)> {
    match kind {
        "namespace_declaration" => {
            let name = csharp_namespace_name(node, source)?;
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((SymbolKind::Module, name, qualified, true))
        }
        "class_declaration" | "record_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((SymbolKind::Class, name, qualified, true))
        }
        "struct_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((SymbolKind::Struct, name, qualified, true))
        }
        "interface_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((SymbolKind::Interface, name, qualified, true))
        }
        "enum_declaration" => {
            let name = field_text(node, "name", source)?;
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((SymbolKind::Enum, name, qualified, false))
        }
        "method_declaration" | "constructor_declaration" | "local_function_statement" => {
            let name = field_text(node, "name", source)?;
            let sym_kind = if scope.is_empty() {
                SymbolKind::Function
            } else {
                SymbolKind::Method
            };
            let qualified = qualify(scope, &name, Language::CSharp);
            Some((sym_kind, name, qualified, false))
        }
        _ => None,
    }
}

fn csharp_namespace_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    field_text(node, "name", source)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn c_declarator_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() == "identifier" {
        return node_text(node, source).map(str::to_owned);
    }
    if let Some(inner) = node.child_by_field_name("declarator") {
        return c_declarator_name(inner, source);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = c_declarator_name(child, source) {
            return Some(found);
        }
    }
    None
}

fn field_text(node: Node<'_>, field: &str, source: &[u8]) -> Option<String> {
    let child = node.child_by_field_name(field)?;
    node_text(child, source).map(str::to_owned)
}

fn node_text<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let slice = source.get(node.start_byte()..node.end_byte())?;
    std::str::from_utf8(slice).ok()
}

fn simplify_type_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches(['*', '&']);
    let without_generics = trimmed.split_once('<').map_or(trimmed, |(head, _)| head);
    let without_brackets = without_generics
        .split_once('[')
        .map_or(without_generics, |(head, _)| head);
    without_brackets.trim().to_owned()
}

fn node_line_range(node: Node<'_>) -> Option<LineRange> {
    let start_row = u32::try_from(node.start_position().row).ok()?;
    let end_row = u32::try_from(node.end_position().row).ok()?;
    let start = LineNumber::new(start_row.checked_add(1)?).ok()?;
    let end = LineNumber::new(end_row.checked_add(1)?).ok()?;
    LineRange::new(start, end).ok()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AstEvent<'a> {
    Enter(&'static str),
    Leaf(&'static str, &'a [u8]),
    Exit,
}

struct SemanticToken<'a> {
    kind: &'static str,
    bytes: &'a [u8],
    line: LineNumber,
    in_py_tuple: bool,
}

/// Emits a structural token stream that ignores comments, whitespace, stylistic trailing
/// commas (preserving Python tuples), and redundant `parenthesized_expression` wrappers
/// while retaining AST nesting so operator precedence changes are never conflated.
fn canonical_ast_events<'a>(root: Node<'a>, source: &'a [u8], lang: Language) -> Vec<AstEvent<'a>> {
    let mut events = Vec::new();
    collect_ast_events(root, source, lang, &mut events);
    finalize_ast_events(&events)
}

fn symbol_ast_events<'a>(node: Node<'a>, source: &'a [u8], lang: Language) -> Vec<AstEvent<'a>> {
    if lang == Language::CSharp
        && node.kind() == "file_scoped_namespace_declaration"
        && let Some(unit) = node.parent()
    {
        let mut events = Vec::new();
        let start_byte = node.start_byte();
        let mut cursor = unit.walk();
        for child in unit.children(&mut cursor) {
            if child.start_byte() >= start_byte {
                collect_ast_events(child, source, lang, &mut events);
            }
        }
        return finalize_ast_events(&events);
    }
    canonical_ast_events(symbol_ast_node(node, lang), source, lang)
}

fn finalize_ast_events<'a>(events: &[(AstEvent<'a>, bool)]) -> Vec<AstEvent<'a>> {
    // Drop stylistic trailing commas immediately before closing delimiters.
    let mut out = Vec::with_capacity(events.len());
    for idx in 0..events.len() {
        let Some((ev, in_py_tuple)) = events.get(idx) else {
            continue;
        };
        if matches!(ev, AstEvent::Leaf(",", _)) && !*in_py_tuple {
            let next_is_closer = events
                .get(idx + 1)
                .is_some_and(|(next_ev, _)| matches!(next_ev, AstEvent::Leaf(")" | "]" | "}", _)));
            if next_is_closer {
                continue;
            }
        }
        let cloned = match ev {
            AstEvent::Enter(k) => AstEvent::Enter(k),
            AstEvent::Leaf(k, b) => AstEvent::Leaf(k, b),
            AstEvent::Exit => AstEvent::Exit,
        };
        out.push(cloned);
    }
    out
}

/// Maps a Python `string_start` token (prefix + opening quote) to a canonical lowercase
/// form so formatter-only changes (`f'x'` -> `f"x"`, `RF'{x}'` -> `fr"{x}"`,
/// `rb'..'` -> `br".."`) compare equal while semantically distinct prefixes stay distinct.
fn canonical_python_string_start(bytes: &[u8]) -> Option<&'static [u8]> {
    const PREFIXES: &[(&[u8], &[u8])] = &[
        (b"", b"\""),
        (b"r", b"r\""),
        (b"u", b"u\""),
        (b"b", b"b\""),
        (b"f", b"f\""),
        (b"br", b"br\""),
        (b"rb", b"br\""),
        (b"fr", b"fr\""),
        (b"rf", b"fr\""),
        (b"t", b"t\""),
        (b"tr", b"tr\""),
        (b"rt", b"tr\""),
    ];
    let prefix = if let Some(rest) = bytes.strip_suffix(b"\"\"\"") {
        rest
    } else if let Some(rest) = bytes.strip_suffix(b"'''") {
        rest
    } else if let Some(rest) = bytes.strip_suffix(b"\"") {
        rest
    } else {
        bytes.strip_suffix(b"'")?
    };
    PREFIXES
        .iter()
        .find_map(|&(raw, canonical)| prefix.eq_ignore_ascii_case(raw).then_some(canonical))
}

/// tree-sitter leaf kinds that name a value-level identifier (variable, function, field,
/// property). Type and namespace names are deliberately excluded: swapping one type name
/// for another (`off_t` -> `__off64_t`) has identical token shape but can change widths
/// or signedness, so it is never treated as a behavior-preserving rename.
fn is_identifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier"
            | "field_identifier"
            | "property_identifier"
            | "shorthand_field_identifier"
            | "shorthand_property_identifier"
    )
}

fn is_identifier_text(bytes: &[u8]) -> bool {
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    (first.is_ascii_alphabetic() || *first == b'_')
        && rest.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Returns `true` when `after` is `before` under a consistent one-to-one identifier
/// renaming that renames every occurrence of each renamed token and permutes nothing.
pub(crate) fn events_are_rename_only(before: &[AstEvent<'_>], after: &[AstEvent<'_>]) -> bool {
    if before.len() != after.len() {
        return false;
    }
    let mut before_counts: HashMap<&[u8], usize> = HashMap::new();
    let mut after_counts: HashMap<&[u8], usize> = HashMap::new();
    let mut changed_counts: HashMap<&[u8], usize> = HashMap::new();
    let mut forward: HashMap<&[u8], &[u8]> = HashMap::new();
    let mut reverse: HashMap<&[u8], &[u8]> = HashMap::new();

    for (left, right) in before.iter().zip(after) {
        match (left, right) {
            (AstEvent::Enter(a), AstEvent::Enter(b)) => {
                if a != b {
                    return false;
                }
            }
            (AstEvent::Exit, AstEvent::Exit) => {}
            (AstEvent::Leaf(kind_a, text_a), AstEvent::Leaf(kind_b, text_b)) => {
                if kind_a != kind_b {
                    return false;
                }
                let is_ident = is_identifier_kind(kind_a)
                    && is_identifier_text(text_a)
                    && is_identifier_text(text_b);
                if is_ident {
                    *before_counts.entry(text_a).or_default() += 1;
                    *after_counts.entry(text_b).or_default() += 1;
                }
                if text_a == text_b {
                    continue;
                }
                if !is_ident {
                    return false;
                }
                if forward
                    .insert(text_a, text_b)
                    .is_some_and(|prev| prev != *text_b)
                    || reverse
                        .insert(text_b, text_a)
                        .is_some_and(|prev| prev != *text_a)
                {
                    return false;
                }
                *changed_counts.entry(text_a).or_default() += 1;
            }
            _ => return false,
        }
    }

    // Every occurrence of a renamed token must change, and every occurrence of its new
    // spelling must come from it; otherwise two old names merged or one name split.
    for (old, new) in &forward {
        let Some(&changed) = changed_counts.get(old) else {
            return false;
        };
        if before_counts.get(old) != Some(&changed) || after_counts.get(new) != Some(&changed) {
            return false;
        }
    }

    if forward.is_empty() {
        // Identical structure: nothing was renamed.
        return false;
    }

    // Reject permutations: following the mapping from any token must never return to it.
    for start in forward.keys() {
        let mut current = *start;
        let mut steps = 0usize;
        while let Some(next) = forward.get(current) {
            current = next;
            steps += 1;
            if current == *start || steps > 64 {
                return false;
            }
        }
    }
    true
}

fn normalize_leaf_token<'a>(
    node: Node<'_>,
    kind: &'static str,
    bytes: &'a [u8],
    lang: Language,
) -> (&'static str, &'a [u8]) {
    match lang {
        Language::Python => {
            if kind == "string_start"
                && let Some(norm) = canonical_python_string_start(bytes)
            {
                return ("string_start", norm);
            }
            if kind == "string_end" && matches!(bytes, b"'" | b"\"" | b"'''" | b"\"\"\"") {
                return ("string_end", b"\"");
            }
        }
        Language::JavaScript | Language::TypeScript | Language::Tsx => {
            if matches!(kind, "'" | "\"") && node.parent().is_some_and(|p| p.kind() == "string") {
                return ("\"", b"\"");
            }
        }
        Language::Rust
        | Language::Go
        | Language::C
        | Language::Cpp
        | Language::Java
        | Language::CSharp => {}
    }
    (kind, bytes)
}

fn collect_ast_events<'a>(
    node: Node<'a>,
    source: &'a [u8],
    lang: Language,
    out: &mut Vec<(AstEvent<'a>, bool)>,
) {
    let kind = node.kind();
    if is_comment_kind(kind) {
        return;
    }
    if node.child_count() == 0 {
        let bytes = source
            .get(node.start_byte()..node.end_byte())
            .unwrap_or(&[]);
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let (norm_kind, norm_bytes) = normalize_leaf_token(node, kind, bytes, lang);
        let in_py_tuple =
            lang == Language::Python && node.parent().is_some_and(|p| p.kind() == "tuple");
        out.push((AstEvent::Leaf(norm_kind, norm_bytes), in_py_tuple));
        return;
    }
    if is_transparent_parens(kind) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(child.kind(), "(" | ")") {
                continue;
            }
            collect_ast_events(child, source, lang, out);
        }
        return;
    }
    out.push((AstEvent::Enter(kind), false));
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_ast_events(child, source, lang, out);
    }
    out.push((AstEvent::Exit, false));
}

fn semantic_tokens_with_lines<'a>(
    root: Node<'a>,
    source: &'a [u8],
    lang: Language,
) -> Vec<SemanticToken<'a>> {
    let mut raw = Vec::new();
    collect_semantic_tokens_with_lines(root, source, lang, &mut raw);
    let mut tokens = Vec::with_capacity(raw.len());
    for idx in 0..raw.len() {
        let Some(tok) = raw.get(idx) else {
            continue;
        };
        if tok.kind == ","
            && !tok.in_py_tuple
            && raw
                .get(idx + 1)
                .is_some_and(|next_t| matches!(next_t.kind, ")" | "]" | "}"))
        {
            continue;
        }
        tokens.push(SemanticToken {
            kind: tok.kind,
            bytes: tok.bytes,
            line: tok.line,
            in_py_tuple: tok.in_py_tuple,
        });
    }
    tokens
}

fn collect_semantic_tokens_with_lines<'a>(
    node: Node<'a>,
    source: &'a [u8],
    lang: Language,
    out: &mut Vec<SemanticToken<'a>>,
) {
    let kind = node.kind();
    if is_comment_kind(kind) {
        return;
    }
    if node.child_count() == 0 {
        let bytes = source
            .get(node.start_byte()..node.end_byte())
            .unwrap_or(&[]);
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let Ok(row) = u32::try_from(node.start_position().row) else {
            return;
        };
        let Ok(line) = LineNumber::new(row.saturating_add(1)) else {
            return;
        };
        let (norm_kind, norm_bytes) = normalize_leaf_token(node, kind, bytes, lang);
        let in_py_tuple =
            lang == Language::Python && node.parent().is_some_and(|p| p.kind() == "tuple");
        out.push(SemanticToken {
            kind: norm_kind,
            bytes: norm_bytes,
            line,
            in_py_tuple,
        });
        return;
    }
    if is_transparent_parens(kind) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(child.kind(), "(" | ")") {
                continue;
            }
            collect_semantic_tokens_with_lines(child, source, lang, out);
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_semantic_tokens_with_lines(child, source, lang, out);
    }
}

fn is_transparent_parens(kind: &str) -> bool {
    kind == "parenthesized_expression"
}

fn count_source_lines(blob: &[u8]) -> Option<std::num::NonZeroU32> {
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
    std::num::NonZeroU32::new(u32::try_from(total).ok()?)
}

fn clamp_range_to_file(range: LineRange, max_lines: std::num::NonZeroU32) -> LineRange {
    let max_ln = LineNumber::from_non_zero(max_lines);
    let start = range.start().min(max_ln);
    let end = range.end().min(max_ln).max(start);
    LineRange::new(start, end).unwrap_or_else(|_| LineRange::single(max_ln))
}

fn is_comment_kind(kind: &str) -> bool {
    matches!(
        kind,
        "comment" | "line_comment" | "block_comment" | "doc_comment"
    )
}

/// Returns `true` when non-empty `before` and `after` differ solely in ASCII whitespace.
#[must_use]
pub fn is_whitespace_only_equivalent(before: &[u8], after: &[u8]) -> bool {
    !before.is_empty() && !after.is_empty() && whitespace_only_equivalent(before, after)
}

fn whitespace_only_equivalent(before: &[u8], after: &[u8]) -> bool {
    let left = before.iter().copied().filter(|b| !b.is_ascii_whitespace());
    let right = after.iter().copied().filter(|b| !b.is_ascii_whitespace());
    left.eq(right)
}

/// Slices raw UTF-8/byte source lines for the inclusive 1-indexed `span`.
#[must_use]
pub fn slice_line_span(source: &[u8], span: LineRange) -> &[u8] {
    slice_lines(source, span)
}

fn slice_lines(source: &[u8], span: LineRange) -> &[u8] {
    let start_line = span.start().get() as usize;
    let end_line = span.end().get() as usize;
    let mut current_line = 1usize;
    let mut start_byte = 0usize;
    let mut end_byte = source.len();
    for (idx, &byte) in source.iter().enumerate() {
        if byte == b'\n' {
            if current_line == end_line {
                end_byte = idx + 1;
                break;
            }
            current_line += 1;
            if current_line == start_line {
                start_byte = idx + 1;
            }
        }
    }
    source.get(start_byte..end_byte).unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_impl_methods_and_enclosing() -> Result<()> {
        let src = b"\
pub struct Router {
    base: usize,
}

impl Router {
    pub fn resolve(&self, x: usize) -> usize {
        self.base + x
    }
}
";
        let syms = extract_symbols(src, Language::Rust)?;
        assert!(syms.iter().any(|s| s.qualified_name == "Router::resolve"));
        let enc = enclosing_symbol(src, Language::Rust, LineNumber::new(7)?)?;
        assert_eq!(
            enc.as_ref().map(|s| s.qualified_name.as_str()),
            Some("Router::resolve")
        );
        Ok(())
    }

    #[test]
    fn extracts_python_ts_go_c_symbols() -> Result<()> {
        let py = b"class Parser:\n    def parse(self, s):\n        return s\n";
        let py_enc = enclosing_symbol(py, Language::Python, LineNumber::new(3)?)?;
        assert_eq!(
            py_enc.as_ref().map(|s| s.qualified_name.as_str()),
            Some("Parser.parse")
        );

        let ts = b"class Cache {\n  get(k: string): number {\n    return k.length;\n  }\n}\nconst make = (x: number) => x + 1;\n";
        let ts_syms = extract_symbols(ts, Language::TypeScript)?;
        assert!(ts_syms.iter().any(|s| s.qualified_name == "Cache.get"));
        assert!(ts_syms.iter().any(|s| s.qualified_name == "make"));

        let go = b"package p\ntype Server struct{}\nfunc (s *Server) Handle(x int) int {\n\treturn x\n}\n";
        let go_enc = enclosing_symbol(go, Language::Go, LineNumber::new(4)?)?;
        assert_eq!(
            go_enc.as_ref().map(|s| s.qualified_name.as_str()),
            Some("Server.Handle")
        );

        let c = b"int compute(int *ptr) {\n    return *ptr;\n}\n";
        let c_enc = enclosing_symbol(c, Language::C, LineNumber::new(2)?)?;
        assert_eq!(
            c_enc.as_ref().map(|s| s.qualified_name.as_str()),
            Some("compute")
        );
        Ok(())
    }

    #[test]
    fn extracts_cpp_java_csharp_and_disambiguates_dot_h() -> Result<()> {
        let cpp = b"\
namespace net {
template <typename T>
class Cache {
public:
    T get(int key);
};
template <typename T>
T Cache<T>::get(int key) {
    return T{};
}
}
";
        let cpp_syms = extract_symbols(cpp, Language::Cpp)?;
        assert!(cpp_syms.iter().any(|s| s.qualified_name == "net::Cache"));
        let get_sym = cpp_syms
            .iter()
            .find(|s| s.qualified_name == "net::Cache::get")
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing net::Cache::get".to_owned(),
            })?;
        assert_eq!(get_sym.kind, SymbolKind::Method);
        // Template declaration line (line 7) is included in span.
        assert_eq!(get_sym.span.start().get(), 7);

        let cpp_header = RepoPath::parse("include/cache.h")?;
        let c_header = RepoPath::parse("include/ring.h")?;
        assert_eq!(resolve_language(&cpp_header, cpp), Some(Language::Cpp));
        assert_eq!(
            resolve_language(&c_header, b"struct ring { int n; };\n"),
            Some(Language::C)
        );

        let java = b"\
public class Billing {
    public record Invoice(int total) {
        public Invoice {
            if (total < 0) throw new IllegalArgumentException();
        }
    }
    public int sum(int a, int b) {
        return a + b;
    }
}
";
        let java_syms = extract_symbols(java, Language::Java)?;
        assert!(java_syms.iter().any(|s| s.qualified_name == "Billing.sum"));
        assert!(
            java_syms
                .iter()
                .any(|s| s.qualified_name == "Billing.Invoice")
        );

        let cs = b"\
namespace App.Core;

public class Router {
    public int Resolve(string path) {
        return path.Length;
    }
}
";
        let cs_syms = extract_symbols(cs, Language::CSharp)?;
        assert!(
            cs_syms
                .iter()
                .any(|s| s.qualified_name == "App.Core.Router.Resolve"),
            "got {:?}",
            cs_syms
                .iter()
                .map(|s| &s.qualified_name)
                .collect::<Vec<_>>()
        );
        // File-scoped namespace spans the rest of the file, not just its declaration line.
        let ns_sym = cs_syms
            .iter()
            .find(|s| s.qualified_name == "App.Core")
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing App.Core".to_owned(),
            })?;
        assert_eq!(ns_sym.span.start().get(), 1);
        assert_eq!(ns_sym.span.end().get(), 8);
        Ok(())
    }

    #[test]
    fn classifies_cpp_namespace_functions_and_inline_methods() -> Result<()> {
        // Free functions inside a namespace are functions; inline class members are methods.
        let cpp_scope = b"\
namespace net {
void helper() {
}
class Cache {
public:
    void put() {}
};
}
";
        let scope_syms = extract_symbols(cpp_scope, Language::Cpp)?;
        let helper = scope_syms
            .iter()
            .find(|s| s.qualified_name == "net::helper")
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing net::helper".to_owned(),
            })?;
        assert_eq!(helper.kind, SymbolKind::Function);
        let put = scope_syms
            .iter()
            .find(|s| s.qualified_name == "net::Cache::put")
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing net::Cache::put".to_owned(),
            })?;
        assert_eq!(put.kind, SymbolKind::Method);
        Ok(())
    }

    #[test]
    fn csharp_file_scoped_namespace_symbol_equivalence_covers_governed_body() -> Result<()> {
        let before = b"\
using System;
namespace App.Core;
public class Router { public int Dispatch() { return 1; } }
";
        let comment_only = b"\
using System;
namespace App.Core;
// comment inside governed region
public class Router { public int Dispatch() { return 1; /* ok */ } }
";
        let using_changed = b"\
using System.IO;
namespace App.Core;
public class Router { public int Dispatch() { return 1; } }
";
        let body_changed = b"\
using System;
namespace App.Core;
public class Router { public int Dispatch() { return 2; } }
";
        let added_class = b"\
using System;
namespace App.Core;
public class Router { public int Dispatch() { return 1; } }
public class Extra {}
";
        let ns_sym = find_symbol_by_name(before, Language::CSharp, "App.Core", "App.Core")?
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing App.Core".to_owned(),
            })?;
        assert_eq!(ns_sym.kind, SymbolKind::Module);
        assert!(is_symbol_cosmetic_equivalent(
            before,
            comment_only,
            Language::CSharp,
            &ns_sym
        )?);
        assert!(is_symbol_cosmetic_equivalent(
            before,
            using_changed,
            Language::CSharp,
            &ns_sym
        )?);
        assert!(!is_symbol_cosmetic_equivalent(
            before,
            body_changed,
            Language::CSharp,
            &ns_sym
        )?);
        assert!(!is_symbol_cosmetic_equivalent(
            before,
            added_class,
            Language::CSharp,
            &ns_sym
        )?);
        Ok(())
    }

    #[test]
    fn cpp_template_symbol_equivalence_includes_template_header() -> Result<()> {
        let before = b"\
template <typename T = int>
T clamp(T v) { return v; }
";
        let header_comment = b"\
template <typename T = int> /* default int */
T clamp(T v) { return v; }
";
        let header_changed = b"\
template <typename T = long>
T clamp(T v) { return v; }
";
        let sym =
            find_symbol_by_name(before, Language::Cpp, "clamp", "clamp")?.ok_or_else(|| {
                CauseError::ParseError {
                    context: "test",
                    detail: "missing clamp".to_owned(),
                }
            })?;
        assert!(is_symbol_cosmetic_equivalent(
            before,
            header_comment,
            Language::Cpp,
            &sym
        )?);
        assert!(!is_symbol_cosmetic_equivalent(
            before,
            header_changed,
            Language::Cpp,
            &sym
        )?);
        Ok(())
    }

    #[test]
    fn detects_ast_cosmetic_equivalence() -> Result<()> {
        let before = b"fn divide(a: i32, b: i32) -> i32 { a / b }\n";
        let formatted = b"// doc comment\nfn divide(\n    a: i32,\n    b: i32,\n) -> i32 {\n    a / b // inline\n}\n";
        let logic_change = b"fn divide(a: i32, b: i32) -> i32 { a / (b + 1) }\n";

        assert!(is_ast_cosmetic_equivalent(
            before,
            formatted,
            Language::Rust
        )?);
        assert!(!is_ast_cosmetic_equivalent(
            before,
            logic_change,
            Language::Rust
        )?);
        Ok(())
    }

    #[test]
    fn detects_symbol_level_cosmetic_equivalence() -> Result<()> {
        let before = b"fn foo() -> i32 { 1 }\nfn bar() -> i32 { 2 }\n";
        let other_changed = b"fn foo() -> i32 { 1 }\nfn bar() -> i32 { 999 }\n";
        let foo_changed = b"fn foo() -> i32 { 42 }\nfn bar() -> i32 { 2 }\n";

        let foo_sym =
            find_symbol_by_name(before, Language::Rust, "foo", "foo")?.ok_or_else(|| {
                CauseError::ParseError {
                    context: "test",
                    detail: "missing foo".to_owned(),
                }
            })?;
        assert!(is_symbol_cosmetic_equivalent(
            before,
            other_changed,
            Language::Rust,
            &foo_sym
        )?);
        assert!(!is_symbol_cosmetic_equivalent(
            before,
            foo_changed,
            Language::Rust,
            &foo_sym
        )?);
        Ok(())
    }

    #[test]
    fn syntax_error_falls_back_conservatively() -> Result<()> {
        let before = b"fn broken( { let x = 1; }\n";
        let comment_diff = b"fn broken( { /* hi */ let x = 1; }\n";
        let space_diff = b"fn  broken(\n  { let x=1; }\n";
        assert!(!is_ast_cosmetic_equivalent(
            before,
            comment_diff,
            Language::Rust
        )?);
        assert!(is_ast_cosmetic_equivalent(
            before,
            space_diff,
            Language::Rust
        )?);
        Ok(())
    }

    #[test]
    fn cosmetic_parens_precedence_and_python_tuple_semantics() -> Result<()> {
        // Prettier wrapping return expression in parens is cosmetic.
        let ts_before = b"function f(k: string) { return k.length + 1; }\n";
        let ts_after = b"function f(\n  k: string,\n) {\n  return (\n    k.length + 1\n  );\n}\n";
        assert!(is_ast_cosmetic_equivalent(
            ts_before,
            ts_after,
            Language::TypeScript
        )?);

        // Mapping line 5 (`k.length + 1`) back across reformat lands on line 1.
        let mapped = map_cosmetic_line_range(
            ts_before,
            ts_after,
            Language::TypeScript,
            LineRange::single(LineNumber::new(5)?),
        )?;
        assert_eq!(mapped, Some(LineRange::single(LineNumber::new(1)?)));

        // Precedence changes are NEVER cosmetic.
        let prec_a = b"function f(a: number, b: number, c: number) { return (a + b) * c; }\n";
        let prec_b = b"function f(a: number, b: number, c: number) { return a + b * c; }\n";
        assert!(!is_ast_cosmetic_equivalent(
            prec_a,
            prec_b,
            Language::TypeScript
        )?);

        // Python 1-element tuple trailing comma is semantic, NOT cosmetic.
        let py_scalar = b"x = (1)\n";
        let py_tuple = b"x = (1,)\n";
        assert!(!is_ast_cosmetic_equivalent(
            py_scalar,
            py_tuple,
            Language::Python
        )?);
        Ok(())
    }

    #[test]
    fn generic_impl_types_are_simplified() -> Result<()> {
        let src = b"impl<T> Cache<T> {\n    fn get(&self) -> T {\n        todo!()\n    }\n}\n";
        let syms = extract_symbols(src, Language::Rust)?;
        assert!(
            syms.iter().any(|s| s.qualified_name == "Cache::get"),
            "expected Cache::get, got {:?}",
            syms.iter().map(|s| &s.qualified_name).collect::<Vec<_>>()
        );
        assert_eq!(simplify_type_name("Cache<T>"), "Cache");
        assert_eq!(simplify_type_name("&'a mut Ring<A, B>"), "'a mut Ring");
        assert_eq!(simplify_type_name("*Server[int]"), "Server");
        Ok(())
    }

    #[test]
    fn dereference_lines_are_not_cosmetic_comments() {
        assert!(!is_line_cosmetic_only("*ptr = 0;", Some(Language::Rust)));
        assert!(!is_line_cosmetic_only(
            "    *count += 1;",
            Some(Language::C)
        ));
        assert!(is_line_cosmetic_only(" * continuation", Some(Language::C)));
        assert!(is_line_cosmetic_only("*/", Some(Language::Rust)));
        assert!(is_line_cosmetic_only("// note", Some(Language::Go)));
        assert!(is_line_cosmetic_only("# note", Some(Language::Python)));
    }

    #[test]
    fn extracts_js_test_callback_symbols_and_slice_lookup() -> Result<()> {
        let src = b"\
describe('timer   lifecycle', () => {
  it.only('cleans up', () => {
    const ok = true;
  });
  await asyncTest('Gate Q: timer cleanup', async () => {
    stop();
  });
  test(`template ${dynamic}`, () => {
    ignored();
  });
});
";
        let syms = extract_symbols(src, Language::JavaScript)?;
        assert!(
            syms.iter()
                .any(|s| s.qualified_name == "describe:timer lifecycle")
        );
        assert!(
            syms.iter()
                .any(|s| s.qualified_name == "describe:timer lifecycle.it:cleans up")
        );
        assert!(syms.iter().any(
            |s| s.qualified_name == "describe:timer lifecycle.asyncTest:Gate Q: timer cleanup"
        ));
        assert!(
            !syms
                .iter()
                .any(|s| s.name.starts_with("test:") && s.name.contains("template"))
        );
        let enc = enclosing_symbol_in(&syms, LineNumber::new(6)?);
        assert_eq!(
            enc.as_ref().map(|s| s.qualified_name.as_str()),
            Some("describe:timer lifecycle.asyncTest:Gate Q: timer cleanup")
        );
        Ok(())
    }

    fn parsed(src: &[u8], lang: Language) -> Result<ParsedFile> {
        let path = RepoPath::parse("src/sample.c")?;
        ParsedFile::parse(&path, src.to_vec(), Some(lang))?.ok_or_else(|| CauseError::ParseError {
            context: "test",
            detail: "source did not parse".to_owned(),
        })
    }

    #[test]
    fn rename_only_peel_accepts_consistent_identifier_sweeps() -> Result<()> {
        let before = parsed(
            b"int f(EVP_MD *md) {\n    int n = EVP_MD_size(md);\n    return EVP_MD_size(md) + n;\n}\n",
            Language::C,
        )?;
        let after = parsed(
            b"int f(EVP_MD *md) {\n    int n = EVP_MD_get_size(md);\n    return EVP_MD_get_size(md) + n;\n}\n",
            Language::C,
        )?;
        assert!(before.is_rename_only_equivalent(&after));
        assert!(!before.is_ast_cosmetic_equivalent(&after)?);
        // Reversed direction is equally a rename sweep.
        assert!(after.is_rename_only_equivalent(&before));

        // Comments and formatting noise on top of the rename do not matter.
        let noisy = parsed(
            b"int f(EVP_MD *md) {\n    /* size */ int n = EVP_MD_get_size(md);\n    return EVP_MD_get_size(md) + n;\n}\n",
            Language::C,
        )?;
        assert!(before.is_rename_only_equivalent(&noisy));
        Ok(())
    }

    #[test]
    fn rename_only_peel_rejects_partial_merges_swaps_and_semantic_edits() -> Result<()> {
        let base = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n += size(b);\n    return n;\n}\n",
            Language::C,
        )?;
        // Partial rename: one occurrence of `size` changes, another does not.
        let partial = parsed(
            b"int f(int a, int b) {\n    int n = get_size(a);\n    n += size(b);\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&partial));
        // Merge: two distinct names collapse into one.
        let merged = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n += size(a);\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&merged));
        // Permutation: `a` and `b` swap names.
        let swapped = parsed(
            b"int f(int b, int a) {\n    int n = size(b);\n    n += size(a);\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&swapped));
        // Non-identifier leaves changed: operator, literal, string.
        let operator = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n -= size(b);\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&operator));
        let literal = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n += size(b) + 1;\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&literal));
        // Structural change: an extra statement.
        let extra = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n += size(b);\n    n++;\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&extra));
        // A type-name swap has the same token shape as a rename but may change widths or
        // signedness, so it must not be peeled through.
        let type_before = parsed(
            b"int f(off_t off_in) {\n    return off_in;\n}\n",
            Language::C,
        )?;
        let type_after = parsed(
            b"int f(__off64_t off_in) {\n    return off_in;\n}\n",
            Language::C,
        )?;
        assert!(!type_before.is_rename_only_equivalent(&type_after));
        // Pure formatting/comment change is not a rename.
        let comment = parsed(
            b"int f(int a, int b) {\n    // note\n    int n = size(a);\n    n += size(b);\n    return n;\n}\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&comment));
        assert!(base.is_ast_cosmetic_equivalent(&comment)?);
        // String content changes stay semantic even when identifiers inside move.
        let text_before = parsed(b"const char *n = \"size\";\nreturn size(n);\n", Language::C)?;
        let text_after = parsed(
            b"const char *n = \"length\";\nreturn size(n);\n",
            Language::C,
        )?;
        assert!(!text_before.is_rename_only_equivalent(&text_after));
        // Unparseable input with a real edit is never peeled.
        let broken = parsed(
            b"int f(int a, int b) {\n    int n = size(a);\n    n += size(b);\n    return n + 1;\n",
            Language::C,
        )?;
        assert!(!base.is_rename_only_equivalent(&broken));
        // ...but a rename inside a file that does not parse cleanly still is.
        let broken_before = parsed(b"int f( {\n    return size(a);\n", Language::C)?;
        let broken_after = parsed(b"int f( {\n    return get_size(a);\n", Language::C)?;
        assert!(broken_before.is_rename_only_equivalent(&broken_after));
        Ok(())
    }

    #[test]
    fn quote_normalization_peels_black_and_prettier_only() -> Result<()> {
        // Python black: single <-> double and triple quotes are cosmetic.
        assert!(is_ast_cosmetic_equivalent(
            b"def f():\n    return 'hello'\n",
            b"def f():\n    return \"hello\"\n",
            Language::Python
        )?);
        assert!(is_ast_cosmetic_equivalent(
            b"msg = '''multi'''\n",
            b"msg = \"\"\"multi\"\"\"\n",
            Language::Python
        )?);
        assert!(is_ast_cosmetic_equivalent(
            b"s = f'val={x}'\n",
            b"s = f\"val={x}\"\n",
            Language::Python
        )?);
        // Prefix case and rb/rf ordering are normalized by black/ruff.
        assert!(is_ast_cosmetic_equivalent(
            b"s = RF'val={x}'\n",
            b"s = rf\"val={x}\"\n",
            Language::Python
        )?);
        assert!(is_ast_cosmetic_equivalent(
            b"s = R'raw'\n",
            b"s = r\"raw\"\n",
            Language::Python
        )?);
        assert!(is_ast_cosmetic_equivalent(
            b"s = rb'raw'\n",
            b"s = br\"raw\"\n",
            Language::Python
        )?);
        // Different Python string prefixes stay semantic.
        assert!(!is_ast_cosmetic_equivalent(
            b"s = b'raw'\n",
            b"s = 'raw'\n",
            Language::Python
        )?);
        assert!(!is_ast_cosmetic_equivalent(
            b"s = r'raw'\n",
            b"s = 'raw'\n",
            Language::Python
        )?);
        // Real string content change stays non-cosmetic.
        assert!(!is_ast_cosmetic_equivalent(
            b"s = 'hello'\n",
            b"s = \"world\"\n",
            Language::Python
        )?);

        // JS/TS prettier: single <-> double quotes are cosmetic, template literals are not.
        assert!(is_ast_cosmetic_equivalent(
            b"const s = 'hello';\n",
            b"const s = \"hello\";\n",
            Language::JavaScript
        )?);
        assert!(is_ast_cosmetic_equivalent(
            b"const s: string = 'hello';\n",
            b"const s: string = \"hello\";\n",
            Language::TypeScript
        )?);
        assert!(!is_ast_cosmetic_equivalent(
            b"const s = 'hello';\n",
            b"const s = `hello`;\n",
            Language::JavaScript
        )?);

        // Rust and C keep char vs string quotes semantic.
        assert!(!is_ast_cosmetic_equivalent(
            b"fn f() { let x = 'a'; }\n",
            b"fn f() { let x = \"a\"; }\n",
            Language::Rust
        )?);
        assert!(!is_ast_cosmetic_equivalent(
            b"int f() { return 'a'; }\n",
            b"int f() { return \"a\"; }\n",
            Language::C
        )?);
        Ok(())
    }

    #[test]
    fn preprocessor_and_shebang_are_not_cosmetic_when_lang_unknown() {
        assert!(!is_line_cosmetic_only("#define _GNU_SOURCE", None));
        assert!(!is_line_cosmetic_only("#include <stdio.h>", None));
        assert!(!is_line_cosmetic_only("#ifdef HAVE_FOO", None));
        assert!(!is_line_cosmetic_only("#ifndef BAR", None));
        assert!(!is_line_cosmetic_only("#endif", None));
        assert!(!is_line_cosmetic_only("#if defined(FOO)", None));
        assert!(!is_line_cosmetic_only("#if(x)", None));
        assert!(!is_line_cosmetic_only("#else", None));
        assert!(!is_line_cosmetic_only("#undef FOO", None));
        assert!(!is_line_cosmetic_only("#error \"boom\"", None));
        assert!(!is_line_cosmetic_only("#warning later", None));
        assert!(!is_line_cosmetic_only("#line 42", None));
        assert!(!is_line_cosmetic_only("#pragma once", None));
        assert!(!is_line_cosmetic_only("#!/bin/sh", None));
        assert!(is_line_cosmetic_only("# regular shell comment", None));
        assert!(is_line_cosmetic_only("# if shell comment", None));
        assert!(is_line_cosmetic_only("   # indented comment", None));
    }

    #[test]
    fn parsed_file_matches_standalone_ast_and_range_mapping() -> Result<()> {
        let path = RepoPath::parse("src/sample.py")?;
        let before = b"def calc(x):\n    msg = 'ok'\n    return x + 1\n".to_vec();
        let after =
            b"def calc(\n    x,\n):\n    msg = \"ok\"  # black\n    return x + 1\n".to_vec();
        let logic = b"def calc(x):\n    msg = 'ok'\n    return x + 2\n".to_vec();

        let pb = ParsedFile::parse(&path, before.clone(), None)?.ok_or_else(|| {
            CauseError::ParseError {
                context: "test",
                detail: "missing parsed before".to_owned(),
            }
        })?;
        let pa =
            ParsedFile::parse(&path, after.clone(), Some(pb.language()))?.ok_or_else(|| {
                CauseError::ParseError {
                    context: "test",
                    detail: "missing parsed after".to_owned(),
                }
            })?;
        let pl = ParsedFile::parse(&path, logic, Some(pb.language()))?.ok_or_else(|| {
            CauseError::ParseError {
                context: "test",
                detail: "missing parsed logic".to_owned(),
            }
        })?;

        assert!(pb.is_ast_cosmetic_equivalent(&pa)?);
        assert!(!pb.is_ast_cosmetic_equivalent(&pl)?);

        let sym = pb
            .find_symbol("calc", "calc")
            .ok_or_else(|| CauseError::ParseError {
                context: "test",
                detail: "missing calc".to_owned(),
            })?
            .clone();
        assert!(pb.is_symbol_cosmetic_equivalent(&pa, &sym)?);
        assert!(!pb.is_symbol_cosmetic_equivalent(&pl, &sym)?);

        let line5 = LineRange::single(LineNumber::new(5)?);
        assert_eq!(
            pb.map_cosmetic_line_range(&pa, line5)?,
            map_cosmetic_line_range(&before, &after, Language::Python, line5)?
        );
        Ok(())
    }
}
