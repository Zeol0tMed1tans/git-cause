//! `git-cause`: deterministic causal attribution over git history.
//!
//! Pairs hardened `git` plumbing queries with multi-language tree-sitter
//! symbol lineage and AST cosmetic-equivalence filtering, benchmarked head-to-head
//! against plain `git blame`.

pub mod adjudicate;
pub mod baseline;
pub mod bisect;
pub mod candidates;
pub mod check;
pub mod cli;
pub mod diff;
pub mod error;
pub mod eval;
pub mod git;
pub mod mcp;
pub mod metadata;
pub mod notes;
pub mod output;
pub mod query;
pub mod ranking;
pub mod schema;
pub mod seed;
pub mod symbols;
pub mod types;
pub mod verify;
pub mod worktree;
