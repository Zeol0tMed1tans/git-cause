---
name: git-cause
description: >-
  Trace bug-introducing commits and perform causal git archaeology using the
  `git-cause` CLI. Use when asked "who broke this", "which commit introduced
  this bug", why `git blame` points at the wrong commit, why a line or
  behavior was written that way, to investigate a regression, to bisect or
  revert-verify a failing test in a throwaway worktree, to check PR/diff
  regression risk, or to query/persist `refs/notes/cause` history.
---

# git-cause

Use `git-cause` (or `git cause` if installed on `PATH`) for deterministic causal attribution across 10 languages (Rust, Python, TypeScript, TSX, JavaScript, Go, C, C++, Java, C#). Always pass `--agent` so stdout is compact single-line JSON (`schema_version: 1`) and errors are structured JSON on stderr (`{"error":{"code","message","hint"}}`).

## Workflow

If `git_cause_*` MCP tools (`git_cause_analyze`, `git_cause_blame`, `git_cause_check`, `git_cause_history`, `git_cause_notes`, `git_cause_capabilities`) are registered in your toolset, call them directly (`git_cause_verify` requires `--allow-exec`). Otherwise use the CLI with `--agent` below, or register the stdio server once with `git-cause mcp install`.

1. **Discover environment & contract** (once per session):
   ```sh
   git-cause capabilities --agent
   git-cause schema --agent
   ```
   `capabilities` reports git/curl/gh availability, supported languages, and boolean LLM key presence (never values).

2. **Attribute a fix commit (deterministic analysis & worktree verification)**:
   ```sh
   git-cause analyze <rev> --agent
   ```
   Inspect `confidence`, `abstain_reason`, `candidates`, and `warnings`. When you have a failing repro/test command (exit `0` = pass, `125` = skip, non-zero = fail), confirm ground truth in a throwaway worktree:
   ```sh
   git-cause analyze <rev> --repro "<cmd>" --agent
   ```
   No fix commit yet? Locate the introducing commit directly:
   ```sh
   git-cause verify --repro "<cmd>" --bad HEAD --agent
   ```

3. **Check PR / CI diff regression risk**:
   ```sh
   git-cause check main...HEAD --fail-on medium --agent
   git-cause risk HEAD~1..HEAD --trace --agent
   ```
   Flags hunks touching prior recorded fix lines, known defect origins, hotspot symbols in `refs/notes/cause`, or unrecorded `fix:`/`Fixes:` commits (with optional live `--trace`).

4. **Handle exit codes explicitly**:
   - `0`: attributed verdict, clean diff, or non-empty result.
   - `1`: runtime error — read JSON `error.code`, `error.message`, and `error.hint` on stderr.
   - `2`: usage error — fix CLI flags per `git-cause schema --agent`.
   - `3`: abstain or no result (e.g. `root_commit`, `no_substantive_diff`, no `defect_commit`, empty `history`/`notes list`, missing note). Report abstention honestly instead of guessing.
   - `4`: `check`/`risk` exceeded `--fail-on` threshold.

5. **Optional LLM adjudication & causal graph persistence**:
   Only run `--adjudicate` when `capabilities` shows an API key is set, `claude_cli_available` is `true` (installed and authenticated, via `--provider claude-cli`), or a local `--api-base` endpoint is requested; `--adjudicate` degrades to a warning on failure so deterministic evidence is preserved.
   ```sh
   git-cause analyze <rev> --adjudicate --save-note --min-confidence medium --agent
   git-cause analyze <rev> --repro "<cmd>" --save-note --require-verified --agent
   git-cause analyze <rev> --adjudicate --provider claude-cli --adjudicate-top 5 --agent
   git-cause why <file:line> --trace --agent
   git-cause history <file> --agent
   git-cause notes list --agent
   ```

6. **Validation**:
   Report the top candidate SHA, confidence tier, cited deterministic evidence (`breakdown` / `evidence`), verification verdict (bisect/revert), and any caveats (e.g. `is_coarse_squash` or `stale` note resolution).
