//! MCP tool schemas, strict parameter validation, and tool dispatch.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::adjudicate::{
    AdjudicateConfig, CurlHttpTransport, GhPrContext, LlmProvider, adjudicate_with_transport,
    resolve_provider_and_key,
};
use crate::candidates::CandidateConfig;
use crate::check::check_diff_risk;
use crate::error::{CauseError, Result};
use crate::git::{CachingGit, CliGit, GitRepo};
use crate::mcp::McpServeOptions;
use crate::notes::{
    CAUSE_NOTES_REF, EvidenceTier, evaluate_save_note_gate, load_causal_note,
    load_reconciled_graph, report_evidence_tier, save_causal_note,
};
use crate::query::{blame_line_cause, file_causal_history};
use crate::ranking::{analyze_commit, apply_adjudication};
use crate::schema::capabilities_document;
use crate::types::{Confidence, REPORT_SCHEMA_VERSION, RepoPath};
use crate::verify::{VerifyConfig, verify_standalone};
use crate::worktree::ShellReproRunner;

type RpcErr = (i32, String);

const DEFAULT_ANALYZE_TOP: usize = 3;
const MAX_ANALYZE_TOP: usize = 20;
const DEFAULT_HISTORY_LIMIT: usize = 50;
const MAX_HISTORY_LIMIT: usize = 500;
const DEFAULT_VERIFY_TIMEOUT: u64 = 60;
const MAX_VERIFY_TIMEOUT: u64 = 600;

pub(super) fn list_tools(allow_exec: bool) -> Vec<Value> {
    let mut tools = vec![
        analyze_descriptor(),
        blame_descriptor(),
        check_descriptor(),
        history_descriptor(),
        notes_descriptor(),
        capabilities_descriptor(),
    ];
    if allow_exec {
        tools.push(verify_descriptor());
    }
    tools
}

pub(super) fn handle_tool_call(
    params: Option<&Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Value, RpcErr> {
    let obj = params
        .and_then(Value::as_object)
        .ok_or_else(|| (-32602, "tools/call params must be an object".to_owned()))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "tools/call requires string 'name'".to_owned()))?;
    let empty = Map::new();
    let args = match obj.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err((
                -32602,
                "tools/call 'arguments' must be an object".to_owned(),
            ));
        }
    };
    let result = match name {
        "git_cause_analyze" => call_analyze(args, opts)?,
        "git_cause_blame" => call_blame(args, opts)?,
        "git_cause_check" => call_check(args, opts)?,
        "git_cause_history" => call_history(args, opts)?,
        "git_cause_notes" => call_notes(args, opts)?,
        "git_cause_capabilities" => call_capabilities(args, opts)?,
        "git_cause_verify" if opts.allow_exec => call_verify(args, opts)?,
        "git_cause_verify" => {
            return Err((
                -32602,
                "git_cause_verify is disabled unless server starts with --allow-exec".to_owned(),
            ));
        }
        _ => return Err((-32602, format!("unknown tool: {name}"))),
    };
    Ok(match result {
        Ok(value) => tool_ok(&value),
        Err(err) => tool_error(&err),
    })
}

fn call_analyze(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(
        args,
        &[
            "rev",
            "repo",
            "top",
            "explain",
            "adjudicate",
            "save_note",
            "min_confidence",
            "min_tier",
            "require_verified",
        ],
    )?;
    let rev = req_str(args, "rev")?.to_owned();
    let repo_dir = repo_path(args, opts)?;
    let top = opt_usize_clamped(args, "top", DEFAULT_ANALYZE_TOP, MAX_ANALYZE_TOP)?;
    let explain = opt_bool(args, "explain", false)?;
    let adjudicate = opt_bool(args, "adjudicate", false)?;
    let save_note = opt_bool(args, "save_note", false)?;
    let min_confidence = opt_confidence(args, "min_confidence")?;
    let min_tier = opt_tier(args, "min_tier")?;
    let require_verified = opt_bool(args, "require_verified", false)?;

    let params = AnalyzeParams {
        repo_dir,
        rev,
        top,
        explain,
        adjudicate,
        save_note,
        min_confidence: min_confidence.or_else(|| save_note.then_some(Confidence::Medium)),
        min_tier,
        require_verified,
    };
    Ok(exec_analyze(&params))
}

#[allow(clippy::struct_excessive_bools)]
struct AnalyzeParams {
    repo_dir: PathBuf,
    rev: String,
    top: usize,
    explain: bool,
    adjudicate: bool,
    save_note: bool,
    min_confidence: Option<Confidence>,
    min_tier: Option<EvidenceTier>,
    require_verified: bool,
}

fn exec_analyze(params: &AnalyzeParams) -> Result<Value> {
    let repo_dir: &Path = &params.repo_dir;
    let cli_git = CliGit::discover(repo_dir)?;
    let repo_root = cli_git.repo_root().to_path_buf();
    let git = CachingGit::new(cli_git);
    let mut report = analyze_commit(&git, &params.rev, &CandidateConfig::default())?;
    if params.adjudicate {
        let adj_cfg = AdjudicateConfig {
            provider: LlmProvider::Auto,
            model: None,
            api_base: None,
            max_candidates: 3,
            timeout: Duration::from_secs(60),
            fetch_pr: false,
            failure_context: None,
        };
        let transport = CurlHttpTransport;
        let pr_ctx = GhPrContext::new(&repo_root);
        let outcome = resolve_provider_and_key(&adj_cfg).and_then(|(provider, key)| {
            adjudicate_with_transport(
                &git,
                &report,
                &adj_cfg,
                provider,
                key.as_deref(),
                &transport,
                adj_cfg.fetch_pr.then_some(&pr_ctx),
            )
        });
        match outcome {
            Ok(adj) => report = apply_adjudication(report, adj),
            Err(err) => {
                let warn = format!("LLM adjudication failed: {err}");
                if !report.warnings.contains(&warn) {
                    report.warnings.push(warn);
                }
            }
        }
    }
    let note_saved = maybe_save_mcp_note(&git, &mut report, params)?;
    let total_candidates = report.candidates.len();
    let evidence_tier = report_evidence_tier(&report);
    let mut value = serde_json::to_value(&report)?;
    if let Some(map) = value.as_object_mut() {
        map.insert("total_candidates".to_owned(), json!(total_candidates));
        map.insert("evidence_tier".to_owned(), json!(evidence_tier.as_str()));
        map.insert("note_saved".to_owned(), json!(note_saved));
        if let Some(Value::Array(cands)) = map.get_mut("candidates") {
            cands.truncate(params.top);
            if !params.explain {
                for cand in cands {
                    if let Some(c_obj) = cand.as_object_mut() {
                        c_obj.remove("breakdown");
                    }
                }
            }
        }
    }
    Ok(value)
}

fn maybe_save_mcp_note(
    git: &impl GitRepo,
    report: &mut crate::ranking::CauseReport,
    params: &AnalyzeParams,
) -> Result<bool> {
    if !params.save_note {
        return Ok(false);
    }
    match evaluate_save_note_gate(
        report,
        params.min_confidence,
        params.min_tier,
        params.require_verified,
    ) {
        Ok(_) => {
            let _ = save_causal_note(git, report)?;
            Ok(true)
        }
        Err(warn) => {
            if !report.warnings.contains(&warn) {
                report.warnings.push(warn);
            }
            Ok(false)
        }
    }
}

fn call_blame(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["target", "rev", "repo", "trace"])?;
    let target = req_str(args, "target")?.to_owned();
    let rev = opt_str(args, "rev")?.unwrap_or("HEAD").to_owned();
    let repo_dir = repo_path(args, opts)?;
    let trace = opt_bool(args, "trace", true)?;
    Ok((|| {
        let git = CachingGit::new(CliGit::discover(&repo_dir)?);
        let report = blame_line_cause(&git, &rev, &target, trace, &CandidateConfig::default())?;
        Ok(serde_json::to_value(&report)?)
    })())
}

fn call_check(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["range", "repo", "trace"])?;
    let range = opt_str(args, "range")?.unwrap_or("HEAD~1..HEAD").to_owned();
    let repo_dir = repo_path(args, opts)?;
    let trace = opt_bool(args, "trace", false)?;
    Ok((|| {
        let git = CachingGit::new(CliGit::discover(&repo_dir)?);
        let report = check_diff_risk(&git, &range, trace, &CandidateConfig::default())?;
        Ok(serde_json::to_value(&report)?)
    })())
}

fn call_history(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["file", "rev", "limit", "repo"])?;
    let file = req_str(args, "file")?.to_owned();
    let rev = opt_str(args, "rev")?.unwrap_or("HEAD").to_owned();
    let limit = opt_usize_clamped(args, "limit", DEFAULT_HISTORY_LIMIT, MAX_HISTORY_LIMIT)?;
    let repo_dir = repo_path(args, opts)?;
    Ok((|| {
        let git = CachingGit::new(CliGit::discover(&repo_dir)?);
        let path = RepoPath::parse(&file)?;
        let report = file_causal_history(&git, &rev, &path, limit)?;
        Ok(serde_json::to_value(&report)?)
    })())
}

fn call_notes(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["action", "rev", "repo"])?;
    let action = req_str(args, "action")?;
    if !matches!(action, "list" | "show") {
        return Err((-32602, "notes 'action' must be 'list' or 'show'".to_owned()));
    }
    let action = action.to_owned();
    let rev = opt_str(args, "rev")?.unwrap_or("HEAD").to_owned();
    let repo_dir = repo_path(args, opts)?;
    Ok((|| {
        let git = CachingGit::new(CliGit::discover(&repo_dir)?);
        if action == "list" {
            let graph = load_reconciled_graph(&git, &rev, 500)?;
            Ok(json!({
                "schema_version": REPORT_SCHEMA_VERSION,
                "notes": graph.notes(),
            }))
        } else {
            let commit = git.resolve_commit(&rev)?;
            let note = load_causal_note(&git, &commit)?;
            Ok(json!({
                "schema_version": REPORT_SCHEMA_VERSION,
                "rev": commit.as_str(),
                "found": note.is_some(),
                "note": note,
            }))
        }
    })())
}

fn call_capabilities(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["repo"])?;
    let repo_dir = repo_path(args, opts)?;
    let mut caps = capabilities_document();
    if let Some(map) = caps.as_object_mut() {
        let git_ok = map.get("git_version").is_some_and(Value::is_string);
        let notes_count = CliGit::discover(&repo_dir)
            .ok()
            .and_then(|git| git.list_notes(CAUSE_NOTES_REF).ok())
            .map(|items| items.len());
        map.insert("git_version_ok".to_owned(), json!(git_ok));
        map.insert("mcp_allow_exec".to_owned(), json!(opts.allow_exec));
        map.insert("notes_count".to_owned(), json!(notes_count));
    }
    Ok(Ok(caps))
}

fn call_verify(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Result<Value>, RpcErr> {
    check_allowed_keys(args, &["repro", "bad", "good", "repo", "timeout"])?;
    let repro = req_str(args, "repro")?.to_owned();
    let bad = opt_str(args, "bad")?.unwrap_or("HEAD").to_owned();
    let good = opt_str(args, "good")?.map(str::to_owned);
    let repo_dir = repo_path(args, opts)?;
    let timeout = opt_u64_clamped(args, "timeout", DEFAULT_VERIFY_TIMEOUT, MAX_VERIFY_TIMEOUT)?;
    Ok((|| {
        let cli_git = CliGit::discover(&repo_dir)?;
        let repo_root = cli_git.repo_root().to_path_buf();
        let git = CachingGit::new(cli_git);
        let runner = ShellReproRunner::new(repro, Duration::from_secs(timeout));
        let cfg = VerifyConfig {
            timeout: Duration::from_secs(timeout),
            good_rev: good,
            ..VerifyConfig::default()
        };
        let report = verify_standalone(&git, &repo_root, &bad, &runner, &cfg)?;
        Ok(serde_json::to_value(&report)?)
    })())
}

fn check_allowed_keys(
    args: &Map<String, Value>,
    allowed: &[&str],
) -> std::result::Result<(), RpcErr> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err((-32602, format!("unexpected argument '{key}'")));
        }
    }
    Ok(())
}

fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> std::result::Result<&'a str, RpcErr> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                -32602,
                format!("argument '{key}' must be a non-empty string"),
            )
        })
}

fn opt_str<'a>(
    args: &'a Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<&'a str>, RpcErr> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err((-32602, format!("argument '{key}' must be a string"))),
    }
}

fn opt_bool(
    args: &Map<String, Value>,
    key: &str,
    default: bool,
) -> std::result::Result<bool, RpcErr> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err((-32602, format!("argument '{key}' must be a boolean"))),
    }
}

fn opt_usize_clamped(
    args: &Map<String, Value>,
    key: &str,
    default: usize,
    max: usize,
) -> std::result::Result<usize, RpcErr> {
    let val = opt_u64_clamped(args, key, default as u64, max as u64)?;
    Ok(usize::try_from(val).unwrap_or(max))
}

fn opt_u64_clamped(
    args: &Map<String, Value>,
    key: &str,
    default: u64,
    max: u64,
) -> std::result::Result<u64, RpcErr> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(num)) => num.as_u64().map(|n| n.clamp(1, max)).ok_or_else(|| {
            (
                -32602,
                format!("argument '{key}' must be a non-negative integer"),
            )
        }),
        Some(_) => Err((-32602, format!("argument '{key}' must be an integer"))),
    }
}

fn opt_confidence(
    args: &Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<Confidence>, RpcErr> {
    match opt_str(args, key)? {
        None => Ok(None),
        Some("low") => Ok(Some(Confidence::Low)),
        Some("medium") => Ok(Some(Confidence::Medium)),
        Some("high") => Ok(Some(Confidence::High)),
        Some(other) => Err((
            -32602,
            format!("invalid {key} '{other}': expected low, medium, or high"),
        )),
    }
}

fn opt_tier(
    args: &Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<EvidenceTier>, RpcErr> {
    opt_str(args, key)?.map_or(Ok(None), |raw| match raw.replace('-', "_").as_str() {
        "heuristic_low" => Ok(Some(EvidenceTier::HeuristicLow)),
        "heuristic_medium" => Ok(Some(EvidenceTier::HeuristicMedium)),
        "llm_adjudicated" => Ok(Some(EvidenceTier::LlmAdjudicated)),
        "deterministic_high" => Ok(Some(EvidenceTier::DeterministicHigh)),
        "verified_revert" => Ok(Some(EvidenceTier::VerifiedRevert)),
        "verified_bisect" => Ok(Some(EvidenceTier::VerifiedBisect)),
        "verified_bisect_revert" => Ok(Some(EvidenceTier::VerifiedBisectRevert)),
        _ => Err((-32602, format!("invalid {key} '{raw}'"))),
    })
}

fn repo_path(
    args: &Map<String, Value>,
    opts: &McpServeOptions,
) -> std::result::Result<PathBuf, RpcErr> {
    Ok(opt_str(args, "repo")?.map_or_else(|| opts.default_repo.clone(), PathBuf::from))
}

fn tool_ok(value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value
    })
}

fn tool_error(err: &CauseError) -> Value {
    let payload = json!({
        "error": {
            "code": err.code(),
            "message": err.to_string(),
            "hint": err.hint()
        }
    });
    let text = serde_json::to_string(&payload)
        .unwrap_or_else(|_| "{\"error\":{\"code\":\"serialization_error\"}}".to_owned());
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": text }]
    })
}

fn analyze_descriptor() -> Value {
    json!({
        "name": "git_cause_analyze",
        "description": "Trace a fix commit back to its most likely bug-introducing commit(s) using deterministic symbol lineage, AST cosmetic peel-through, and optional LLM adjudication or proof-of-evidence gated note saving.",
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": false,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["rev"],
            "properties": {
                "rev": { "type": "string", "description": "Fix commit revision to analyze." },
                "repo": { "type": "string", "description": "Path inside target git repository." },
                "top": { "type": "integer", "minimum": 1, "maximum": 20, "description": "Maximum candidates returned (default 3)." },
                "explain": { "type": "boolean", "description": "Include per-rule score breakdown arrays (default false)." },
                "adjudicate": { "type": "boolean", "description": "Run optional LLM adjudication on surviving candidates." },
                "save_note": { "type": "boolean", "description": "Persist verdict in refs/notes/cause if PoE gates pass." },
                "min_confidence": { "type": "string", "enum": ["low", "medium", "high"], "description": "Minimum confidence required to save note (default medium when save_note is true)." },
                "min_tier": { "type": "string", "description": "Minimum monotonic evidence tier required to save note." },
                "require_verified": { "type": "boolean", "description": "Require repro verification before saving note." }
            }
        }
    })
}

fn blame_descriptor() -> Value {
    json!({
        "name": "git_cause_blame",
        "description": "Lineage-aware causal blame answering which commit last touched a line and which commit introduced the defect.",
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["target"],
            "properties": {
                "target": { "type": "string", "description": "Target <path>:<line> specification." },
                "rev": { "type": "string", "description": "Revision to blame (default HEAD)." },
                "repo": { "type": "string", "description": "Path inside target git repository." },
                "trace": { "type": "boolean", "description": "Run live deterministic trace when no cached note exists (default true)." }
            }
        }
    })
}

fn check_descriptor() -> Value {
    json!({
        "name": "git_cause_check",
        "description": "Flag diff hunks touching prior bug-fix commits, known defect origins, or hotspot symbols.",
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "range": { "type": "string", "description": "Diff range A..B, A...B, or single rev (default HEAD~1..HEAD)." },
                "repo": { "type": "string", "description": "Path inside target git repository." },
                "trace": { "type": "boolean", "description": "Run live deterministic trace on unrecorded fix commits (default false)." }
            }
        }
    })
}

fn history_descriptor() -> Value {
    json!({
        "name": "git_cause_history",
        "description": "List accumulated causal links and defect hotspots for a repository-relative file.",
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["file"],
            "properties": {
                "file": { "type": "string", "description": "Repository-relative file path." },
                "rev": { "type": "string", "description": "Revision to query from (default HEAD)." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum file commits scanned (default 50)." },
                "repo": { "type": "string", "description": "Path inside target git repository." }
            }
        }
    })
}

fn notes_descriptor() -> Value {
    json!({
        "name": "git_cause_notes",
        "description": "List reconciled refs/notes/cause entries or inspect a single commit's causal note.",
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {
                "action": { "type": "string", "enum": ["list", "show"], "description": "Notes query mode." },
                "rev": { "type": "string", "description": "Revision to reconcile against or inspect (default HEAD)." },
                "repo": { "type": "string", "description": "Path inside target git repository." }
            }
        }
    })
}

fn capabilities_descriptor() -> Value {
    json!({
        "name": "git_cause_capabilities",
        "description": "Inspect runtime git/curl/gh/LLM availability and MCP execution flags without exposing secret values.",
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "repo": { "type": "string", "description": "Optional repository directory to count refs/notes/cause entries." }
            }
        }
    })
}

fn verify_descriptor() -> Value {
    json!({
        "name": "git_cause_verify",
        "description": "Run DAG bisection and revert verification for a failing shell repro command in a throwaway worktree (requires --allow-exec).",
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        },
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["repro"],
            "properties": {
                "repro": { "type": "string", "description": "Shell command reproducing failure (0=pass, 125=skip, non-zero=fail)." },
                "bad": { "type": "string", "description": "Failing commit revision (default HEAD)." },
                "good": { "type": "string", "description": "Optional known-good ancestor revision." },
                "repo": { "type": "string", "description": "Path inside target git repository." },
                "timeout": { "type": "integer", "minimum": 1, "maximum": 600, "description": "Per-probe timeout in seconds (default 60)." }
            }
        }
    })
}
