# git-cause

Deterministic causal attribution over git history.

Given a fix commit (or just a failing test command), `git-cause` traces back to the commit(s) that truly introduced the underlying behavior—without inspecting the fix commit's message or trailers (zero benchmark leakage)—optionally confirms ground truth in a throwaway git worktree via DAG bisection and candidate reverts, optionally adjudicates the final surviving candidates with a BYO-key LLM, and persists the causal graph in `refs/notes/cause`.

## Installation

```sh
# Prebuilt binary (shell installer generated on every GitHub Release tag)
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Zeol0tMed1tans/git-cause/releases/latest/download/git-cause-installer.sh | sh

# Personal Homebrew tap (once published)
brew tap Zeol0tMed1tans/tap && brew install git-cause

# From crates.io or local checkout
cargo install git-cause
cargo install --path .

# Optionally expose the bundled coding agent skill (SKILL.md) globally
ln -s "$(pwd)/.agents/skills/git-cause" ~/.agents/skills/git-cause
```

Installing `git-cause` on your `PATH` enables native `git cause ...` invocation. The workspace skill at `.agents/skills/git-cause/SKILL.md` guides coding agents through `capabilities`, `schema`, `--agent` compact JSON output, exit codes (`0`/`1`/`2`/`3`/`4`), `check`/`risk`, throwaway-worktree verification, and `refs/notes/cause` queries.

## Quick Start

```sh
# 1. Trace a fix commit back to the commit that introduced the defect
git cause analyze <fix-rev> --explain

# 2. Trace a line past formatting/refactor commits (and any recorded causal notes)
git cause why src/ranking.rs:42

# 3. Verify ground truth in a throwaway worktree via DAG bisect + candidate revert
git cause verify --repro "cargo test my_regression" --bad HEAD --good <ancestor>
```

### AI IDE / Agent Setup (MCP)

```sh
# Auto-detect and register the zero-dependency stdio MCP server (or pass --project / --all)
git cause mcp install
git cause mcp status
```

The MCP server exposes `git_cause_analyze`, `git_cause_blame`, `git_cause_check`, `git_cause_history`, `git_cause_notes`, and `git_cause_capabilities` by default; `git_cause_verify` is opt-in via `--allow-exec`.

## Causal Attribution & Symbol Lineage

- **Validated domain core**: `CommitId`, `RepoPath`, `LineNumber`, `LineRange`, and finite clamped `Score` invariants; `#![forbid(unsafe_code)]`; zero `unwrap`/`expect`/`panic`/indexing.
- **Hardened `git` adapter**: Overrides user git config (`core.quotePath=false`, `color.ui=never`, `--no-ext-diff`, `--no-textconv`, `--diff-algorithm=histogram`) and caches commit metadata, blobs, and numstats per run.
- **Multi-language tree-sitter symbol lineage**: Rust, Python, TypeScript, TSX, JavaScript, Go, C, C++ (with `.h` C-vs-C++ disambiguation), Java, and C# (including file-scoped namespaces).
- **AST cosmetic peel-through & memoization**: Peels `git blame` past formatting sweeps (`rustfmt`, `prettier`, `black`, `gofmt`, including Python/JS/TS string quote-delimiter rewrites), inline comment edits, and pure renames by verifying semantic token-stream equality via memoized `ParsedFile` syntax trees (falling back conservatively on syntax errors).
- **Generated-artifact filtering & multi-seed normalization**: Automatically skips generated/bundled files (`dist/`, `build/`, lockfiles, `*.map`, minified/oversized blobs) whenever primary source files changed, recognizes JS/TS test-callback blocks (`describe`/`it`/`test`/`asyncTest`), accounts for root-commit breadth (`git diff-tree --root --numstat`), and normalizes multi-seed scores so bulk initial imports do not saturate into ties.
- **Pure-addition recovery**: Recovers candidate causes for fixes that only add lines (0 deleted lines) via enclosing symbol history (`git log -L`) and narrow context anchors.
- **Squash-merge awareness**: Extracts PR numbers and embedded SHAs, marks squash attribution as coarse, and caps confidence below `high` with an explicit warning.
- **Head-to-head benchmark harness**: Mines `Fixes:` / `This reverts commit` trailers (or loads a JSON manifest) and compares `git-cause` against plain `git blame`.

## Worktree Bisect & Revert Verification

- **RAII throwaway worktree**: Detached `git worktree` in a temp directory that never mutates your primary checkout, index, or `HEAD`, and always cleans up on exit or drop.
- **Timeout-safe repro runner**: Captures combined stdout/stderr to a temp file (no pipe-buffer deadlock on large output) with per-probe timeout and `git bisect` exit-code semantics (`0` = pass, `125` = skip, non-zero = fail).
- **Pure DAG bisection**: Deterministic balance-maximizing binary search over `git rev-list --parents` (handles diamond merges, skipped/untestable commits, exponential backoff, candidate-parent fast path, and root-commit bugs).
- **Candidate-revert confirmation**: Attempts clean `git revert --no-commit` of the top candidates (handling conflicts gracefully) and fuses verified ground truth into `CauseReport` scores and confidence.

## LLM Adjudication & Persistent Causal Graph

- **BYO-key & local-CLI LLM adjudicator**: Supports Anthropic (`ANTHROPIC_API_KEY`), OpenAI / local Ollama (`OPENAI_API_KEY` or `--api-base`), Gemini (`GEMINI_API_KEY`) over secret-safe `curl` (`0o600` header tempfile, keys never on argv), and local Claude Code CLI (`--provider claude-cli`, also `Auto` fallback when signed in, running isolated with `--safe-mode --no-session-persistence --tools ""`). Enforces zero fix-message leakage, frames untrusted repository text in `<untrusted_repo_data>` tags (escaping closing tags), rejects hallucinated SHAs, verifies cited evidence is grounded in the accused candidate's packet, and downgrades ungrounded or uncited `introduced` verdicts to `cannot_tell`.
- **Persistent causal graph (`refs/notes/cause`)**: Stores human-readable trailers (including monotonic `Evidence-Tier`) + structured JSON on fix commits via `--save-note`, with lazy `git patch-id --stable` and metadata fallback reconciliation across rebases/amends. Proof-of-evidence persistence gates refuse abstentions by default and enforce optional `--min-confidence <low|medium|high>`, `--min-tier <tier>`, and `--require-verified` flags without discarding the report.
- **Causal `blame`, `history` & PR/CI `check` queries**: `blame <file:line>` (alias `why`) answers "line came from X, defect introduced by Y"; `history <file>` lists accumulated causal links and hotspots; `check <range>` (alias `risk`) flags diffs touching prior fixes, defect origins, hotspot symbols, or unrecorded `fix:` commits with optional `--fail-on` CI exit code `4`.

## Public OSS Benchmark

Deterministic mode (no LLM, no repro execution, zero fix-message leakage) evaluated on **359 uncherry-picked developer-labeled OSS cases** across **8 language families and 15 repositories** (frozen 60/40 Tune/Holdout split in `benchmarks/splits/holdout_v1.json`; full tables in [`benchmarks/README.md`](benchmarks/README.md)):

| Slice | Cases | `git-cause` Top-1 | Plain Blame Top-1 | `git-cause` Top-3 / Top-5 | Plain Blame Top-3 / Top-5 | `git-cause` MRR | Plain Blame MRR | Pure-Add Top-1 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **All languages** | **359** | **256 (71.3%)** | 229 (63.8%) | **83.3% / 85.8%** | 68.5% / 69.6% | **0.778** | 0.663 | **26/40 (65.0%)** vs 1/40 |
| **Tune split** | **219** | **157 (71.7%)** | 137 (62.6%) | **81.7% / 85.4%** | 67.6% / 69.4% | **0.779** | 0.654 | **17/24 (70.8%)** vs 1/24 |
| **Holdout split** | **140** | **99 (70.7%)** | 92 (65.7%) | **85.7% / 86.4%** | 70.0% / 70.0% | **0.777** | 0.677 | **9/16 (56.2%)** vs 0/16 |
| **Full `axboe/liburing` (C)** | **209** | **164 (78.5%)** | 146 (69.9%) | **89.0% / 90.0%** | 72.7% / 72.7% | **0.839** | 0.713 | **18/28 (64.3%)** vs 1/28 |
| **Non-C subtotal** (7 languages) | **145** | **88 (60.7%)** | 79 (54.5%) | **74.5% / 79.3%** | 62.1% / 64.8% | **0.686** | 0.587 | **8/12 (66.7%)** vs 0/12 |

Head-to-head Top-1 across all 359 cases: **39 `git-cause` wins, 12 plain `git blame` wins, 217 tie-hits, 91 tie-misses** (2 abstentions vs. 40; absent candidates cut **41 → 34**; total runtime **573.8s**). `git-cause` leads or ties plain `git blame` on Top-1 across all 8 language families.

Adding zero-leakage **LLM adjudication** (`--adjudicate-top 5`, Gemini Flash over prioritized redacted `AdjudicationPacket`s replayed through `git-cause`'s guardrails and scorer):
- **Stratified all-language sample (`n=30`)**: Top-1 **22/30 (73.3%) → 25/30 (83.3%)** vs. plain blame **20/30 (66.7%)**, Top-5 **28/30 (93.3%)**, MRR **0.800 → 0.869** (**5W / 0L**, 4 flipped → `#1`, 1 regressed).
- **Holdout contested sample (`n=22`, label-blind)**: Top-1 **10/22 (45.5%) → 14/22 (63.6%)** vs. plain blame **8/22 (36.4%)**, MRR **0.570 → 0.689** (**7W / 1L**, pure-add **4/5** vs 0/5, 5 flipped → `#1`, 1 regressed).

Full per-language tables, LLM adjudication methodology, and honest caveats are documented in [`benchmarks/README.md`](benchmarks/README.md). Reproduce via `./benchmarks/run_public_bench.sh` and `./benchmarks/run_multilang_bench.sh` (raw JSON committed under `benchmarks/results/`).

**Security-fix benchmark (470 developer-SHA cases + 206 external manual CVE cases)**:
- Developer-SHA `v2` corpus across 11 C projects (81 CVE-tagged, frozen 60/40 split `benchmarks/splits/security_holdout_v2.json`, bootstrap 95% CIs): Top-1 **270/470 (57.4% [52.8, 62.1])** vs. plain blame **209 (44.5%)**, Top-3 **364 (77.4%)**, Top-5 **393 (83.6%)**, MRR **0.690** vs. **0.491**, **80 W / 19 L** head-to-head, pure-addition **41/81 (50.6%)** vs. **0/81**, CVE-tagged **42/81 (51.9%, MRR 0.615)** vs. **32/81 (0.447)**. Preserved `v1` (`n=228`): **132/228 (57.9%)** Top-1, **0.694** MRR (`add_only` **26/43**).
- Independent external manual CVE benchmark (`XSecLab-UTD/D-SZZ`, `tcpdump` + `vim`, aggregate metrics only): Top-1 **88/206 (42.7%)** vs. plain blame **71 (34.5%)**, Top-3 **144 (69.9%)**, MRR **0.586** vs. **0.421**, **32 W / 15 L**, pure-addition **13/35 (37.1%) Top-1 / 29/35 (82.9%) Top-3** vs. **0/35**.
- Leakage audit & message-visibility ablation: LORO Tune shadow classifier (`n=158`) lifts AUC **0.6924 → 0.8993** (`+0.2069`) from metadata to message-blind packets vs. **0.9083** (`+0.0090`) with SHA-redacted fix messages; 30-case paired Flash packet replay reaches **24/30 (80.0%, MRR 0.847, 4W/0L)** message-blind and **26/30 (86.7%, MRR 0.884, 6W/0L)** with SHA-redacted fix messages (**0** grounding false downgrades). Details and caveats: [`benchmarks/README.md`](benchmarks/README.md#security-fix-benchmark-470-developer-sha-cases--206-manual-cve-cases).

## Agent / CLI Contract

- **Default output is unchanged**: human-readable text on a TTY and when piped. Pass `--json` on any report subcommand for compact single-line JSON carrying `"schema_version": 1`.
- **Opt-in auto-JSON for agents**: `--agent` emits compact JSON for every subcommand; `GIT_CAUSE_FORMAT=auto` emits compact JSON only when stdout is not a TTY. `--text` overrides both; `--quiet` drops supplementary confirmations (such as the `Saved note` line).
- **Machine-readable contracts**: `git-cause schema --json` documents every subcommand, report envelope, and exit code; `git-cause capabilities --json` reports git/curl/gh availability and which LLM key variables are set (booleans only, never values).
- **Exit codes**: `0` ok, `1` runtime error, `2` usage error, `3` abstention or no result (`analyze` confidence `abstain`, `blame` with no `defect_commit`, empty `history`/`notes list`, or `notes show` without a note), `4` risk threshold exceeded (`check`/`risk --fail-on`).
- **Structured errors**: in JSON mode errors are written to stderr as `{"error":{"code":"snake_case","message":"...","hint":"... or null"}}`.

## Usage

```sh
cargo build --release

# Analyze a fix commit with per-rule score breakdowns
./target/release/git-cause analyze <rev> --explain
./target/release/git-cause analyze <rev> --json
./target/release/git-cause analyze <rev> --agent          # compact JSON for scripts/LLMs

# Inspect the machine-readable CLI contract and runtime capabilities
./target/release/git-cause schema --json
./target/release/git-cause capabilities --json

# Analyze a fix commit with throwaway-worktree verification
./target/release/git-cause analyze <rev> --repro "cargo test my_regression" --explain
./target/release/git-cause analyze <rev> --repro "./repro.sh" --good <ancestor> --timeout 60 --json

# Locate a failing test's introducing commit with no fix commit yet
./target/release/git-cause verify --repro "./repro.sh" --bad HEAD --good <ancestor>

# Adjudicate surviving candidates with BYO LLM key or local claude CLI and persist causal note
./target/release/git-cause analyze <rev> --adjudicate --provider anthropic --save-note
./target/release/git-cause analyze <rev> --adjudicate --provider claude-cli --adjudicate-top 5 --save-note
./target/release/git-cause analyze <rev> --adjudicate --api-base http://127.0.0.1:11434 --model llama3 --save-note

# Query accumulated causal graph and check PR/CI diff risk
./target/release/git-cause blame src/ranking.rs:42
./target/release/git-cause history src/ranking.rs
./target/release/git-cause check main...HEAD --fail-on medium
./target/release/git-cause risk HEAD~1..HEAD --trace --agent
./target/release/git-cause notes list
./target/release/git-cause notes show <rev>

# Benchmark git-cause vs. plain git blame on Fixes:/revert history or a JSON manifest
./target/release/git-cause bench --repo . --max-cases 50
./target/release/git-cause bench --manifest cases.json --adjudicate --provider claude-cli --adjudicate-top 5 --json

# Inspect tree-sitter symbols extracted from a file at a revision
./target/release/git-cause symbols src/ranking.rs --rev HEAD
```
